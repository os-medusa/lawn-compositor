// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original GLES disjoint-timer timestamp queries. A mark returns the
//! query name to its pool on Drop, even if the GPU has not reached it;
//! resolution never blocks on an unavailable query.
#![allow(unsafe_code)]
use super::{
    egl_context::EglContext,
    output_scheduler::{Time, monotonic_now},
};
use glow::HasContext;
use std::{cell::RefCell, num::NonZeroU32, rc::Rc};

const TIMESTAMP_EXT: u32 = 0x8e28;
const QUERY_RESULT_EXT: u32 = 0x8866;
const QUERY_RESULT_AVAILABLE_EXT: u32 = 0x8867;
const GPU_DISJOINT_EXT: u32 = 0x8fbb;
type Gen = unsafe extern "system" fn(i32, *mut u32);
type Get32 = unsafe extern "system" fn(u32, u32, *mut u32);
type Get64 = unsafe extern "system" fn(u32, u32, *mut u64);
type Counter = unsafe extern "system" fn(u32, u32);

trait Queries {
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
}
impl Drop for Pool {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                for query in self.idle.get_mut().drain(..) {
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

#[derive(Default)]
pub struct GpuMark {
    pool: Option<Rc<Pool>>,
    query: Option<NonZeroU32>,
}
impl GpuMark {
    pub fn is_valid(&self) -> bool {
        self.query.is_some()
    }
    /// Resolve only once the EXT query reports available. The original
    /// renderer selects its owning current context before this read.
    pub fn reached(&self) -> Option<Time> {
        let pool = self.pool.as_ref()?;
        let query = self.query?;
        let _scope = pool.context.scoped_current().ok()?;
        let gl = pool.context.gl()?;
        if !pool.queries.ready(query) {
            return None;
        }
        let reached = pool.queries.result(query);
        if pool.queries.disjoint(gl) {
            return None;
        }
        let gpu_now = pool.queries.gpu_now(gl);
        let cpu_now = monotonic_now();
        calibrate(reached, gpu_now, cpu_now)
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
    }
    impl Queries for Rc<Recording> {
        fn generate(&self) -> Option<NonZeroU32> {
            let n = self.generated.get() + 1;
            self.generated.set(n);
            NonZeroU32::new(n)
        }
        fn counter(&self, _: NonZeroU32) {
            self.issued.set(self.issued.get() + 1);
        }
        fn ready(&self, _: NonZeroU32) -> bool {
            self.ready.get()
        }
        fn result(&self, _: NonZeroU32) -> u64 {
            self.reads.set(self.reads.get() + 1);
            1000
        }
        fn disjoint(&self, _: &glow::Context) -> bool {
            self.disjoint.get()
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
                })),
            },
            record,
        )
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
