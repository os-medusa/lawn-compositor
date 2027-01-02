//! Original GLES disjoint-timer timestamp queries. A mark returns the
//! query name to its pool on Drop, even if the GPU has not reached it;
//! resolution never blocks on an unavailable query.
#![allow(unsafe_code)]
use super::{
    egl_context::EglContext,
    output_scheduler::{Time, monotonic_now},
};
use crate::core::frame_profile as profile;
use glow::HasContext;
use std::{
    cell::{Cell, RefCell},
    num::NonZeroU32,
    rc::Rc,
};

const MAX_PROFILE_START_QUERIES: usize = 8;
const QUERY_COUNTER_BITS_EXT: u32 = 0x8864;
const TIMESTAMP_EXT: u32 = 0x8e28;
const QUERY_RESULT_EXT: u32 = 0x8866;
const QUERY_RESULT_AVAILABLE_EXT: u32 = 0x8867;
const GPU_DISJOINT_EXT: u32 = 0x8fbb;
type Gen = unsafe extern "system" fn(i32, *mut u32);
type Get32 = unsafe extern "system" fn(u32, u32, *mut u32);
type Get64 = unsafe extern "system" fn(u32, u32, *mut u64);
type Counter = unsafe extern "system" fn(u32, u32);
type GetQuery = unsafe extern "system" fn(u32, u32, *mut i32);

trait Queries {
    fn timestamp_bits(&self, _: &EglContext) -> i32 {
        0
    }
    fn profile_healthy(&self, context: &EglContext) -> bool {
        context.profile_timer_healthy()
    }
    fn generate(&self) -> Option<NonZeroU32>;
    fn counter(&self, query: NonZeroU32);
    fn ready(&self, query: NonZeroU32) -> bool;
    fn result(&self, query: NonZeroU32) -> u64;
    fn disjoint(&self, gl: &glow::Context) -> bool;
    fn gpu_now(&self, gl: &glow::Context) -> i64;
    fn delete(&self, gl: &glow::Context, query: NonZeroU32);
}
struct NativeQueries {
    generate_fn: Gen,
    get32: Get32,
    get64: Get64,
    counter: Counter,
}
impl NativeQueries {
    fn load(context: &EglContext) -> Option<Self> {
        if !context.supports_gl("GL_EXT_disjoint_timer_query")
            || !context.info().version.starts_with("OpenGL ES 3")
        {
            return None;
        }
        // SAFETY: exact official EXT signatures; all four are required by
        // the source, and resolved from the native EGL loader.
        Some(unsafe {
            Self {
                generate_fn: std::mem::transmute::<extern "system" fn(), Gen>(
                    context.proc_address("glGenQueriesEXT")?,
                ),
                get32: std::mem::transmute::<extern "system" fn(), Get32>(
                    context.proc_address("glGetQueryObjectuivEXT")?,
                ),
                get64: std::mem::transmute::<extern "system" fn(), Get64>(
                    context.proc_address("glGetQueryObjectui64vEXT")?,
                ),
                counter: std::mem::transmute::<extern "system" fn(), Counter>(
                    context.proc_address("glQueryCounterEXT")?,
                ),
            }
        })
    }
}
impl Queries for NativeQueries {
    fn timestamp_bits(&self, context: &EglContext) -> i32 {
        let Some(proc) = context.proc_address("glGetQueryivEXT") else {
            return 0;
        };
        let get: GetQuery = unsafe { std::mem::transmute(proc) };
        let mut bits = 0;
        unsafe { get(TIMESTAMP_EXT, QUERY_COUNTER_BITS_EXT, &mut bits) };
        bits
    }
    fn generate(&self) -> Option<NonZeroU32> {
        let mut name = 0;
        unsafe {
            (self.generate_fn)(1, &mut name);
        }
        NonZeroU32::new(name)
    }
    fn counter(&self, query: NonZeroU32) {
        unsafe {
            (self.counter)(query.get(), TIMESTAMP_EXT);
        }
    }
    fn ready(&self, query: NonZeroU32) -> bool {
        let mut ready = 0;
        unsafe {
            (self.get32)(query.get(), QUERY_RESULT_AVAILABLE_EXT, &mut ready);
        }
        ready != 0
    }
    fn result(&self, query: NonZeroU32) -> u64 {
        let mut ns = 0;
        unsafe {
            (self.get64)(query.get(), QUERY_RESULT_EXT, &mut ns);
        }
        ns
    }
    fn disjoint(&self, gl: &glow::Context) -> bool {
        unsafe { gl.get_parameter_i32(GPU_DISJOINT_EXT) != 0 }
    }
    fn gpu_now(&self, gl: &glow::Context) -> i64 {
        unsafe { gl.get_parameter_i64(TIMESTAMP_EXT) }
    }
    fn delete(&self, gl: &glow::Context, query: NonZeroU32) {
        // GLES3 EXT timer queries share the native query object namespace.
        // Last pool owner may retire them even when the renderer is gone.
        unsafe {
            gl.delete_query(glow::NativeQuery(query));
        }
    }
}
struct Pool {
    context: Rc<EglContext>,
    queries: Box<dyn Queries>,
    idle: RefCell<Vec<NonZeroU32>>,
    profile_idle: RefCell<Vec<NonZeroU32>>,
    profile_allocated: Cell<usize>,
    profile_support: Cell<Option<bool>>,
}
impl Drop for Pool {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                for query in self
                    .idle
                    .get_mut()
                    .drain(..)
                    .chain(self.profile_idle.get_mut().drain(..))
                {
                    self.queries.delete(gl, query);
                }
            }
        }
    }
}
fn calibrate(gpu_reached: u64, gpu_now: i64, cpu_now: Time) -> Option<Time> {
    // Source samples GPU clock and real monotonic CPU clock together.
    // Checked arithmetic rejects pathological native values without wrap.
    let reached = i64::try_from(gpu_reached).ok()?;
    cpu_now.checked_sub(gpu_now.checked_sub(reached)?)
}

/// A start marker for one accepted ordinary composition attempt. Never shared
/// with other draws or reused as a completion query.
#[derive(Default)]
pub struct GpuProfileStart {
    generation: u64,
    state: StartState,
}

#[derive(Default)]
enum StartState {
    #[default]
    Disabled,
    Unsupported,
    Unavailable,
    Query(StartQuery),
}

struct StartQuery {
    pool: Rc<Pool>,
    query: NonZeroU32,
    epoch: u64,
    issued_at: Time,
}
impl Drop for StartQuery {
    fn drop(&mut self) {
        self.pool.profile_idle.borrow_mut().push(self.query);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GpuDurationSample {
    Measured(u64),
    Unsupported,
    Unavailable,
}

impl GpuDurationSample {
    pub(crate) fn emit(self, generation: u64, output: u64, frame: u64) {
        match self {
            Self::Measured(ns) => {
                profile::counter_for(generation, "gpu.render_elapsed_ns", output, frame, ns)
            }
            Self::Unsupported => {
                profile::instant_for(generation, "gpu.timer_unsupported", output, frame)
            }
            Self::Unavailable => {
                profile::instant_for(generation, "gpu.timer_sample_unavailable", output, frame)
            }
        }
    }
}

impl GpuProfileStart {
    pub fn unsupported(generation: u64) -> Self {
        Self {
            generation,
            state: StartState::Unsupported,
        }
    }

    fn sample_for(&self, generation: u64) -> Option<GpuDurationSample> {
        if generation == 0 || generation != self.generation {
            return None;
        }
        match self.state {
            StartState::Disabled => None,
            StartState::Unsupported => Some(GpuDurationSample::Unsupported),
            StartState::Unavailable | StartState::Query(_) => Some(GpuDurationSample::Unavailable),
        }
    }
}

#[derive(Default)]
pub struct GpuMark {
    pool: Option<Rc<Pool>>,
    query: Option<NonZeroU32>,
    profile_start: GpuProfileStart,
}
impl GpuMark {
    pub fn is_valid(&self) -> bool {
        self.query.is_some()
    }
    /// Resolve only once the EXT query reports available. The original
    /// renderer selects its owning current context before this read.
    pub fn reached(&self) -> Option<Time> {
        self.observe_for(0).0
    }

    pub fn attach_profile_start(&mut self, start: GpuProfileStart) {
        self.profile_start = start;
    }

    /// Keep the scheduler's existing observation independent. Read the
    /// additional start result only for the same current capture and only
    /// when BOTH queries are ready; consume disjoint once for this context.
    pub(crate) fn observe_for(&self, generation: u64) -> (Option<Time>, Option<GpuDurationSample>) {
        self.observe(if generation != 0 && profile::generation() == generation {
            generation
        } else {
            0
        })
    }
    fn observe(&self, generation: u64) -> (Option<Time>, Option<GpuDurationSample>) {
        let status = self.profile_start.sample_for(generation);
        let Some(pool) = self.pool.as_ref() else {
            return (None, status);
        };
        let Some(query) = self.query else {
            return (None, status);
        };
        let Ok(_scope) = pool.context.scoped_current() else {
            return (None, status);
        };
        let Some(gl) = pool.context.gl() else {
            return (None, status);
        };
        if !pool.queries.ready(query) {
            return (None, status);
        }

        let start = match (&self.profile_start.state, status) {
            (StartState::Query(start), Some(_))
                if Rc::ptr_eq(&start.pool, pool)
                    && start.epoch == pool.context.timer_epoch()
                    && pool.queries.profile_healthy(&pool.context)
                    && pool.queries.ready(start.query) =>
            {
                Some((start, pool.queries.result(start.query)))
            }
            _ => None,
        };
        let reached = pool.queries.result(query);
        let disjoint = pool.queries.disjoint(gl);
        pool.context.observe_timer_disjoint(disjoint);
        if disjoint {
            return (None, status);
        }
        let gpu_now = pool.queries.gpu_now(gl);
        let cpu_now = monotonic_now();
        let calibrated = calibrate(reached, gpu_now, cpu_now);
        let duration = start.and_then(|(start, begin)| {
            let elapsed = reached.checked_sub(begin)?;
            let wall_bound = u64::try_from(cpu_now.checked_sub(start.issued_at)?).ok()?;
            // Equal timestamps on tile-based hardware may not resolve any work.
            (begin != 0
                && elapsed != 0
                && elapsed <= wall_bound
                && start.epoch == pool.context.timer_epoch()
                && !pool.context.observed_loss()
                && pool.queries.profile_healthy(&pool.context)
                && calibrated.is_some_and(|done| start.issued_at <= done && done <= cpu_now))
            .then_some(GpuDurationSample::Measured(elapsed))
        });
        (calibrated, duration.or(status))
    }
}
impl Drop for GpuMark {
    fn drop(&mut self) {
        if let (Some(pool), Some(query)) = (&self.pool, self.query.take()) {
            pool.idle.borrow_mut().push(query);
        }
    }
}

pub struct GpuTimer {
    pool: Option<Rc<Pool>>,
}
impl GpuTimer {
    pub fn new(context: Rc<EglContext>) -> Self {
        // Source samples extension support when constructed, so a context
        // without GL strings (ordinary unbound GBM context) stays disabled.
        Self {
            pool: NativeQueries::load(&context).map(|queries| {
                Rc::new(Pool {
                    context,
                    queries: Box::new(queries),
                    idle: RefCell::default(),
                    profile_idle: RefCell::default(),
                    profile_allocated: Cell::new(0),
                    profile_support: Cell::new(None),
                })
            }),
        }
    }
    pub fn available(&self) -> bool {
        self.pool.is_some()
    }
    pub fn mark(&self) -> GpuMark {
        let Some(pool) = self.pool.as_ref().filter(|p| p.context.is_current()) else {
            return GpuMark::default();
        };
        let name = pool
            .idle
            .borrow_mut()
            .pop()
            .or_else(|| pool.queries.generate());
        let Some(query) = name else {
            return GpuMark::default();
        };
        pool.queries.counter(query);
        GpuMark {
            pool: Some(pool.clone()),
            query: Some(query),
            profile_start: GpuProfileStart::default(),
        }
    }
    pub(crate) fn profile_start(&self, generation: u64) -> GpuProfileStart {
        if generation == 0 || profile::generation() != generation {
            return GpuProfileStart::default();
        }
        self.begin_profile_probe(generation)
    }
    fn begin_profile_probe(&self, generation: u64) -> GpuProfileStart {
        let unavailable = || GpuProfileStart {
            generation,
            state: StartState::Unavailable,
        };
        let Some(pool) = self.pool.as_ref() else {
            return GpuProfileStart::unsupported(generation);
        };
        if !pool.context.is_current() || pool.context.observed_loss() {
            return unavailable();
        }
        // Never clear the EXT disjoint flag here: an earlier in-flight end
        // query might need that evidence. Wait for the existing timer read
        // to establish a known context epoch instead.
        let epoch = pool.context.timer_epoch();
        let supported = pool.profile_support.get().unwrap_or_else(|| {
            // Narrow, wrapping timestamp counters cannot reliably establish
            // a duration for arbitrary queued frames.
            let supported = pool.queries.timestamp_bits(&pool.context) == 64;
            pool.profile_support.set(Some(supported));
            supported
        });
        if !supported {
            return GpuProfileStart::unsupported(generation);
        }
        if epoch == 0 || epoch == u64::MAX || !pool.queries.profile_healthy(&pool.context) {
            return unavailable();
        }
        let name = pool.profile_idle.borrow_mut().pop().or_else(|| {
            let count = pool.profile_allocated.get();
            if count == MAX_PROFILE_START_QUERIES {
                return None;
            }
            let query = pool.queries.generate()?;
            pool.profile_allocated.set(count + 1);
            Some(query)
        });
        let Some(query) = name else {
            return unavailable();
        };
        let issued_at = monotonic_now();
        pool.queries.counter(query);
        GpuProfileStart {
            generation,
            state: StartState::Query(StartQuery {
                pool: pool.clone(),
                query,
                epoch,
                issued_at,
            }),
        }
    }

    pub fn reached(&self, mark: &GpuMark) -> Option<Time> {
        if !self
            .pool
            .as_ref()
            .zip(mark.pool.as_ref())
            .is_some_and(|(a, b)| Rc::ptr_eq(a, b))
        {
            return None;
        }
        mark.reached()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::drm::{
            presentation_tracker::PresentationCommitState,
            scanout_controller::PlaneContent,
            submitted_frame::{OutputFrames, SubmittedFrame},
        },
        render::{
            presentation::PresentationSubmission, refresh_mode::RefreshMode, sync_fence::SyncFence,
        },
    };
    use std::cell::Cell;
    #[derive(Default)]
    struct Recording {
        generated: Cell<u32>,
        issued: Cell<u32>,
        ready: Cell<bool>,
        reads: Cell<u32>,
        disjoint: Cell<bool>,
        deleted: Cell<u32>,
        bits: Cell<i32>,
        healthy: Cell<bool>,
        unavailable: Cell<u32>,
        results: RefCell<std::collections::BTreeMap<u32, u64>>,
    }
    impl Queries for Rc<Recording> {
        fn timestamp_bits(&self, _: &EglContext) -> i32 {
            self.bits.get()
        }
        fn profile_healthy(&self, _: &EglContext) -> bool {
            self.healthy.get()
        }
        fn generate(&self) -> Option<NonZeroU32> {
            let n = self.generated.get() + 1;
            self.generated.set(n);
            NonZeroU32::new(n)
        }
        fn counter(&self, _: NonZeroU32) {
            self.issued.set(self.issued.get() + 1);
        }
        fn ready(&self, query: NonZeroU32) -> bool {
            self.ready.get() && self.unavailable.get() != query.get()
        }
        fn result(&self, query: NonZeroU32) -> u64 {
            self.reads.set(self.reads.get() + 1);
            self.results
                .borrow()
                .get(&query.get())
                .copied()
                .unwrap_or(1000)
        }
        fn disjoint(&self, _: &glow::Context) -> bool {
            self.disjoint.replace(false)
        }
        fn gpu_now(&self, _: &glow::Context) -> i64 {
            2000
        }
        fn delete(&self, _: &glow::Context, _: NonZeroU32) {
            self.deleted.set(self.deleted.get() + 1);
        }
    }
    fn recording() -> (GpuTimer, Rc<Recording>) {
        let context = EglContext::create_surfaceless(8).unwrap();
        let record = Rc::new(Recording::default());
        (
            GpuTimer {
                pool: Some(Rc::new(Pool {
                    context,
                    queries: Box::new(record.clone()),
                    idle: RefCell::default(),
                    profile_idle: RefCell::default(),
                    profile_allocated: Cell::new(0),
                    profile_support: Cell::new(None),
                })),
            },
            record,
        )
    }
    fn profile_recording() -> (GpuTimer, Rc<Recording>) {
        let (timer, record) = recording();
        record.bits.set(64);
        record.healthy.set(true);
        record.ready.set(true);
        // The scheduler's ordinary completion must establish the disjoint epoch.
        assert!(timer.mark().reached().is_some());
        (timer, record)
    }
    fn recorded_pair(timer: &GpuTimer, record: &Recording) -> (GpuMark, u32) {
        let mut start = timer.begin_profile_probe(7);
        let StartState::Query(query) = &mut start.state else {
            panic!("start missing")
        };
        query.issued_at = monotonic_now() - 1_000_000;
        let start_name = query.query.get();
        let mut end = timer.mark();
        record.results.borrow_mut().insert(start_name, 1000);
        record
            .results
            .borrow_mut()
            .insert(end.query.unwrap().get(), 1500);
        end.attach_profile_start(start);
        (end, start_name)
    }
    #[test]
    fn profile_pair_reads_both_ready_queries_and_never_relabels_another_capture() {
        let (timer, record) = profile_recording();
        let (mark, _) = recorded_pair(&timer, &record);
        let before = record.reads.get();
        assert_eq!(mark.observe(8).1, None);
        assert_eq!(record.reads.get() - before, 1);
        let before = record.reads.get();
        let (point, duration) = mark.observe(7);
        assert!(point.is_some());
        assert_eq!(duration, Some(GpuDurationSample::Measured(500)));
        assert_eq!(record.reads.get() - before, 2);
    }
    #[test]
    fn profile_pair_rejects_unready_or_disjoint_and_preserves_scheduler_read() {
        let (timer, record) = profile_recording();
        let (mark, start) = recorded_pair(&timer, &record);
        let before = record.reads.get();
        record.ready.set(false);
        assert_eq!(
            mark.observe(7),
            (None, Some(GpuDurationSample::Unavailable))
        );
        assert_eq!(record.reads.get(), before);
        record.ready.set(true);
        record.unavailable.set(start);
        assert!(mark.observe(7).0.is_some());
        assert_eq!(record.reads.get() - before, 1);
        record.unavailable.set(0);
        // Another ordinary mark consumes the destructive disjoint flag.
        record.disjoint.set(true);
        let other = timer.mark();
        assert_eq!(other.reached(), None);
        let before = record.reads.get();
        assert_eq!(mark.observe(7).1, Some(GpuDurationSample::Unavailable));
        assert_eq!(record.reads.get() - before, 1);
    }
    #[test]
    fn profile_pair_rejects_wrong_context_reset_and_reversed_timestamps() {
        let (timer, record) = profile_recording();
        let (mark, start) = recorded_pair(&timer, &record);
        record.healthy.set(false);
        assert_eq!(mark.observe(7).1, Some(GpuDurationSample::Unavailable));
        record.healthy.set(true);
        record.results.borrow_mut().insert(start, 1600);
        assert_eq!(mark.observe(7).1, Some(GpuDurationSample::Unavailable));
        record.results.borrow_mut().insert(start, 1000);

        // Two pools associated with the same GL context must not exchange
        // start/end query objects, even if their generation matches.
        let pool = timer.pool.as_ref().unwrap();
        let mut other = GpuTimer {
            pool: Some(Rc::new(Pool {
                context: pool.context.clone(),
                queries: Box::new(record.clone()),
                idle: RefCell::default(),
                profile_idle: RefCell::default(),
                profile_allocated: Cell::new(0),
                profile_support: Cell::new(None),
            })),
        };
        let mut end = other.mark();
        end.attach_profile_start(timer.begin_profile_probe(7));
        assert_eq!(end.observe(7).1, Some(GpuDurationSample::Unavailable));
        // Keep the owner through the native read; no query reuse in another pool.
        drop(end);
        drop(other.pool.take());
    }
    #[test]
    fn profile_start_has_explicit_support_and_bounded_extra_queries() {
        let (timer, record) = recording();
        assert_eq!(
            timer.begin_profile_probe(7).sample_for(7),
            Some(GpuDurationSample::Unsupported)
        );
        assert_eq!(record.issued.get(), 0);

        let (timer, record) = profile_recording();
        let allocated = record.generated.get();
        let starts: Vec<_> = (0..MAX_PROFILE_START_QUERIES)
            .map(|_| timer.begin_profile_probe(7))
            .collect();
        assert!(
            starts
                .iter()
                .all(|start| matches!(start.state, StartState::Query(_)))
        );
        assert_eq!(
            record.generated.get() - allocated,
            MAX_PROFILE_START_QUERIES as u32
        );
        assert!(matches!(
            timer.begin_profile_probe(7).state,
            StartState::Unavailable
        ));
        drop(starts);
        assert!(matches!(
            timer.begin_profile_probe(7).state,
            StartState::Query(_)
        ));
        assert_eq!(
            record.generated.get() - allocated,
            MAX_PROFILE_START_QUERIES as u32
        );
    }

    #[test]
    fn timestamp_calibration_is_source_signed_monotonic_nanoseconds() {
        assert_eq!(calibrate(80, 100, 200), Some(180));
        assert_eq!(calibrate(110, 100, 200), Some(210));
        assert_eq!(calibrate(u64::MAX, 0, 0), None);
        assert_eq!(calibrate(0, i64::MIN, i64::MAX), None);
    }
    #[test]
    fn query_not_ready_disjoint_pool_reuse_and_retirement() {
        let (timer, record) = recording();
        let first = timer.mark();
        assert!(first.is_valid());
        assert_eq!(timer.reached(&first), None);
        assert_eq!(record.reads.get(), 0);
        drop(first); // allowed to reissue a still in-flight counter
        let second = timer.mark();
        assert_eq!(record.generated.get(), 1);
        assert_eq!(record.issued.get(), 2);
        record.ready.set(true);
        record.disjoint.set(true);
        assert_eq!(timer.reached(&second), None);
        assert_eq!(record.reads.get(), 1);
        record.disjoint.set(false);
        let before = monotonic_now();
        let reached = timer.reached(&second).unwrap();
        assert!(reached >= before - 1000 && reached <= monotonic_now());
        drop(timer);
        assert_eq!(record.deleted.get(), 0);
        drop(second);
        assert_eq!(record.deleted.get(), 1);
    }
    #[test]
    fn submitted_frame_resolves_mark_once_before_advance() {
        let (timer, record) = recording();
        let mark = timer.mark();
        let mut frame = SubmittedFrame::accepted(
            42,
            vec![PlaneContent::default()],
            PresentationSubmission::default(),
            None,
            false,
        );
        frame.set_drawn(None, SyncFence::default());
        frame.set_drawn_mark(mark);
        let mut frames = OutputFrames::default();
        frames.committed(
            frame,
            SyncFence::default(),
            PresentationCommitState::new(RefreshMode::Fixed, 60., None),
        );
        assert_eq!(frames.pending_drawn_time(41), None);
        assert_eq!(record.reads.get(), 0);
        record.ready.set(true);
        assert!(frames.pending_drawn_time(42).is_some());
        assert_eq!(frames.pending_drawn_time(42), None);
        assert_eq!(record.reads.get(), 1);
        assert!(frames.advance_scanout(42));
        let next = timer.mark();
        assert!(next.is_valid());
        assert_eq!(record.generated.get(), 1);
    }
    #[test]
    fn actual_mesa_extension_gate_and_native_query_if_available() {
        let context = EglContext::create_surfaceless(8).unwrap();
        let timer = GpuTimer::new(context.clone());
        if !context.supports_gl("GL_EXT_disjoint_timer_query") {
            assert!(!timer.available());
        }
        let mark = timer.mark();
        if timer.available() {
            assert!(mark.is_valid());
            let _ = context.finish();
            // A real native counter can still be disjoint; never require it
            // on this software-only host or manufacture a timestamp.
            if let Some(time) = timer.reached(&mark) {
                assert!(time <= monotonic_now() + 1_000_000);
            }
        } else {
            assert!(!mark.is_valid());
            assert_eq!(timer.reached(&mark), None);
        }
    }
}
