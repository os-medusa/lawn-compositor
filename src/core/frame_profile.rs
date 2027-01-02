//! Finite, opt-in frame capture. The render loop never writes the file or waits
//! for the exporter. All timestamps are Linux CLOCK_MONOTONIC, not GPU time.
use std::{
    env,
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

use rustix::time::{ClockId, clock_gettime};

const CAPACITY: usize = 32_768;
static RECORDER: CaptureState = CaptureState::new();
static CONFIGURED: AtomicBool = AtomicBool::new(false);
static CONFIGURATION: OnceLock<()> = OnceLock::new();

#[path = "frame_profile_control.rs"]
mod control;

/// True when the process was configured to capture, including a delayed start.
pub fn configured() -> bool {
    CONFIGURED.load(Ordering::Relaxed)
}

#[inline]
pub fn enabled() -> bool {
    generation() != 0
}

/// Zero is inactive; nonzero identities never repeat within this process.
#[inline]
pub fn generation() -> u64 {
    RECORDER.generation()
}

pub fn monotonic_ns() -> i64 {
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(t.tv_nsec)
}

#[derive(Clone, Copy)]
enum Kind {
    Instant,
    Transaction(u64),
    Counter(u64),
    Span(i64),
}

struct Event {
    name: &'static str,
    output: u64,
    frame: u64,
    ns: i64,
    kind: Kind,
}

struct Recorder {
    generation: u64,
    start: i64,
    deadline: i64,
    events: Vec<Event>,
    capacity: usize,
}

impl Recorder {
    fn new(generation: u64, start: i64, duration: Duration, capacity: usize) -> Self {
        Self {
            generation,
            start,
            deadline: start.saturating_add(duration.as_nanos() as i64),
            events: Vec::with_capacity(capacity),
            capacity,
        }
    }
}

// One atomic word tags lost-event accounting with the generation. A hook
// contending at stop cannot increment the next capture's count.
struct CaptureState {
    active: AtomicU64,
    slot: Mutex<Option<Recorder>>,
}

impl CaptureState {
    const fn new() -> Self {
        Self {
            active: AtomicU64::new(0),
            slot: Mutex::new(None),
        }
    }

    #[inline]
    fn generation(&self) -> u64 {
        self.active.load(Ordering::Relaxed) >> 32
    }

    fn start(&self, recorder: Recorder) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        assert!(slot.is_none() && self.generation() == 0);
        assert!((1..=u32::MAX as u64).contains(&recorder.generation));
        let generation = recorder.generation;
        *slot = Some(recorder);
        self.active.store(generation << 32, Ordering::Release);
    }

    fn dropped(&self, generation: u64) {
        let mut word = self.active.load(Ordering::Relaxed);
        while word >> 32 == generation && word as u32 != u32::MAX {
            match self.active.compare_exchange_weak(
                word,
                word + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => word = current,
            }
        }
    }

    fn record(&self, generation: u64, event: Event) {
        // Check the generation again while holding the slot. Even a receipt
        // dated during a successor capture may belong to an earlier frame.
        if generation == 0 || generation != self.generation() {
            return;
        }
        if let Ok(mut slot) = self.slot.try_lock() {
            let Some(r) = slot.as_mut().filter(|r| r.generation == generation) else {
                return;
            };
            let last = match event.kind {
                Kind::Span(end) if end < event.ns => return,
                Kind::Span(end) => end,
                _ => event.ns,
            };
            if event.ns < r.start || last > r.deadline {
                return;
            }
            if r.events.len() < r.capacity {
                r.events.push(event);
                return;
            }
        }
        self.dropped(generation);
    }

    fn finish(&self) -> (Recorder, u64) {
        // Taking the same lock excludes accepted record writers. The atomic
        // swap freezes exactly this generation's contended/full loss count.
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let dropped = self.active.swap(0, Ordering::AcqRel) as u32 as u64;
        (slot.take().expect("active recorder"), dropped)
    }
}

fn emit(generation: u64, name: &'static str, output: u64, frame: u64, ns: i64, kind: Kind) {
    RECORDER.record(
        generation,
        Event {
            name,
            output,
            frame,
            ns,
            kind,
        },
    );
}

#[inline]
pub fn instant(name: &'static str, output: u64, frame: u64) {
    instant_for(generation(), name, output, frame);
}

#[inline]
pub fn instant_for(generation: u64, name: &'static str, output: u64, frame: u64) {
    if generation != 0 {
        emit(
            generation,
            name,
            output,
            frame,
            monotonic_ns(),
            Kind::Instant,
        );
    }
}

/// Only for an existing, positively identified CLOCK_MONOTONIC timestamp.
#[inline]
pub fn instant_at(name: &'static str, output: u64, frame: u64, timestamp_ns: i64) {
    instant_at_for(generation(), name, output, frame, timestamp_ns);
}

#[inline]
pub fn instant_at_for(
    generation: u64,
    name: &'static str,
    output: u64,
    frame: u64,
    timestamp_ns: i64,
) {
    if generation != 0 && timestamp_ns <= monotonic_ns() {
        emit(generation, name, output, frame, timestamp_ns, Kind::Instant);
    }
}

#[inline]
pub fn transaction(name: &'static str, output: u64, frame: u64, cookie: u64) {
    transaction_for(generation(), name, output, frame, cookie);
}

#[inline]
pub fn transaction_for(generation: u64, name: &'static str, output: u64, frame: u64, cookie: u64) {
    if generation != 0 {
        emit(
            generation,
            name,
            output,
            frame,
            monotonic_ns(),
            Kind::Transaction(cookie),
        );
    }
}

/// A dated, previously qualified KMS transaction, never compositor callback time.
#[inline]
pub fn transaction_at(name: &'static str, output: u64, frame: u64, cookie: u64, timestamp_ns: i64) {
    transaction_at_for(generation(), name, output, frame, cookie, timestamp_ns);
}

#[inline]
pub fn transaction_at_for(
    generation: u64,
    name: &'static str,
    output: u64,
    frame: u64,
    cookie: u64,
    timestamp_ns: i64,
) {
    if generation != 0 && timestamp_ns <= monotonic_ns() {
        emit(
            generation,
            name,
            output,
            frame,
            timestamp_ns,
            Kind::Transaction(cookie),
        );
    }
}

#[inline]
pub fn counter(name: &'static str, output: u64, frame: u64, value: u64) {
    counter_for(generation(), name, output, frame, value);
}

#[inline]
pub fn counter_for(generation: u64, name: &'static str, output: u64, frame: u64, value: u64) {
    if generation != 0 {
        emit(
            generation,
            name,
            output,
            frame,
            monotonic_ns(),
            Kind::Counter(value),
        );
    }
}

/// A complete CPU-side elapsed interval (including waits); not CPU utilization.
#[must_use = "bind the guard for the operation being measured"]
pub struct Span(Option<(u64, &'static str, u64, u64, i64)>);

#[inline]
pub fn span(name: &'static str, output: u64, frame: u64) -> Span {
    span_for(generation(), name, output, frame)
}

#[inline]
pub fn span_for(generation: u64, name: &'static str, output: u64, frame: u64) -> Span {
    Span((generation != 0).then(|| (generation, name, output, frame, monotonic_ns())))
}

impl Span {
    /// Do not export an interval invalidated by a reentrant session transition.
    pub fn cancel(mut self) {
        self.0 = None;
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some((generation, name, output, frame, start)) = self.0
            && generation == self::generation()
        {
            emit(
                generation,
                name,
                output,
                frame,
                start,
                Kind::Span(monotonic_ns()),
            );
        }
    }
}

/// Startup owns the lifetime. A completed capture does not need compositor exit.
pub struct Capture {
    stop: Option<Box<dyn FnOnce()>>,
    done: Receiver<()>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
        // A failed or stalled filesystem must not hold session shutdown hostage.
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

fn seconds(
    raw: Option<&OsStr>,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
    message: &'static str,
) -> io::Result<Duration> {
    match raw {
        None => Ok(Duration::from_secs(default)),
        Some(s) => s
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| range.contains(n))
            .map(Duration::from_secs)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, message)),
    }
}

fn create_file(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LAWN_PROFILE_TRACE must be an absolute new file",
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

pub fn from_environment() -> io::Result<Option<Capture>> {
    let trace = env::var_os("LAWN_PROFILE_TRACE");
    let live = match env::var_os("LAWN_PROFILE_CONTROL").as_deref() {
        None => false,
        Some(s) if s == "0" => false,
        Some(s) if s == "1" => true,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "LAWN_PROFILE_CONTROL must be 0 or 1",
            ));
        }
    };
    if trace.is_none() && !live {
        return Ok(None);
    }
    let uid = rustix::process::getuid();
    if uid.is_root()
        || uid != rustix::process::geteuid()
        || rustix::process::getgid() != rustix::process::getegid()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "profiling is only available in an unprivileged user session",
        ));
    }
    if trace.is_some() && live {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose either LAWN_PROFILE_TRACE or LAWN_PROFILE_CONTROL",
        ));
    }
    CONFIGURATION.set(()).map_err(|_| {
        io::Error::new(io::ErrorKind::AlreadyExists, "profiling already configured")
    })?;
    let capture = if live {
        control::listen()?
    } else {
        let duration = seconds(
            env::var_os("LAWN_PROFILE_SECONDS").as_deref(),
            10,
            1..=120,
            "LAWN_PROFILE_SECONDS must be 1..=120",
        )?;
        let delay = seconds(
            env::var_os("LAWN_PROFILE_DELAY_SECONDS").as_deref(),
            0,
            0..=3600,
            "LAWN_PROFILE_DELAY_SECONDS must be 0..=3600",
        )?;
        timed(create_file(Path::new(&trace.unwrap()))?, duration, delay)?
    };
    CONFIGURED.store(true, Ordering::Relaxed);
    Ok(Some(capture))
}

fn timed(file: File, duration: Duration, delay: Duration) -> io::Result<Capture> {
    let (stop, stop_rx) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let recorder = Recorder::new(
        1,
        monotonic_ns() + delay.as_nanos() as i64,
        duration,
        CAPACITY,
    );
    let deadline = recorder.deadline;
    let pending = if delay.is_zero() {
        RECORDER.start(recorder);
        None
    } else {
        Some(recorder)
    };
    if let Err(error) = thread::Builder::new()
        .name("lawn-profile".into())
        .spawn(move || {
            if let Err(error) = export(&RECORDER, pending, deadline, stop_rx, BufWriter::new(file))
            {
                eprintln!("compositor: cannot finish frame profile: {error}");
            }
            let _ = finished.send(());
        })
    {
        if RECORDER.generation() != 0 {
            RECORDER.finish();
        }
        return Err(error);
    }
    Ok(Capture {
        stop: Some(Box::new(move || {
            let _ = stop.send(());
        })),
        done,
    })
}

fn export(
    state: &CaptureState,
    pending: Option<Recorder>,
    deadline: i64,
    stop: Receiver<()>,
    writer: impl Write,
) -> io::Result<()> {
    let wait = |when| {
        let remaining = Duration::from_nanos(i64::max(when - monotonic_ns(), 0) as u64);
        matches!(
            stop.recv_timeout(remaining),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    };
    if let Some(recorder) = pending {
        if !wait(recorder.start) {
            return write_trace(writer, &recorder, 0, recorder.start, "shutdown");
        }
        state.start(recorder);
    }
    let timed_out = wait(deadline);
    finish_trace(
        state,
        writer,
        if timed_out { "duration" } else { "shutdown" },
    )
}

fn finish_trace(state: &CaptureState, writer: impl Write, reason: &str) -> io::Result<()> {
    let (recorder, dropped) = state.finish();
    let end = monotonic_ns().clamp(recorder.start, recorder.deadline);
    write_trace(writer, &recorder, dropped, end, reason)
}

// All event names are source literals. Escape them even if a future hook uses
// quotes or a control character; never serialize environment or window data.
fn string(writer: &mut impl Write, value: &str) -> io::Result<()> {
    write!(writer, "\"")?;
    for c in value.chars() {
        match c {
            '"' => write!(writer, "\\\"")?,
            '\\' => write!(writer, "\\\\")?,
            c if c < ' ' => write!(writer, "\\u{:04x}", c as u32)?,
            c => write!(writer, "{c}")?,
        }
    }
    write!(writer, "\"")
}

fn write_trace(
    mut w: impl Write,
    r: &Recorder,
    dropped: u64,
    end: i64,
    reason: &str,
) -> io::Result<()> {
    write!(w, "{{\"traceEvents\":[")?;
    for (idx, event) in r.events.iter().enumerate() {
        if idx != 0 {
            write!(w, ",")?;
        }
        write!(w, "{{\"name\":")?;
        string(&mut w, event.name)?;
        let (ph, cat) = match event.kind {
            Kind::Span(_) => ("X", "cpu.elapsed"),
            Kind::Counter(_) => ("C", "counter"),
            _ => ("i", "milestone"),
        };
        let relative = event.ns - r.start;
        write!(
            w,
            ",\"cat\":\"{cat}\",\"ph\":\"{ph}\",\"ts\":{}.{:03},\"pid\":1,\"tid\":{}",
            relative / 1000,
            relative % 1000,
            event.output
        )?;
        match event.kind {
            Kind::Span(end) => {
                let dur = end - event.ns;
                write!(w, ",\"dur\":{}.{:03}", dur / 1000, dur % 1000)?;
            }
            Kind::Instant | Kind::Transaction(_) => write!(w, ",\"s\":\"t\"")?,
            _ => (),
        }
        if let Kind::Counter(value) = event.kind {
            // Chrome imports each counter arg as a series; do not turn frame
            // identities into fake counter samples. Counter id separates heads.
            write!(
                w,
                ",\"id\":\"{}\",\"args\":{{\"value\":{value}}},\"lawn\":{{",
                event.output
            )?;
        } else {
            write!(w, ",\"args\":{{")?;
        }
        write!(
            w,
            "\"output\":\"{}\",\"frame\":\"{}\"",
            event.output, event.frame
        )?;
        if let Kind::Transaction(cookie) = event.kind {
            write!(w, ",\"cookie\":\"{cookie}\"")?;
        }
        write!(w, "}}}}")?;
    }
    write!(
        w,
        "],\"displayTimeUnit\":\"ms\",\"lawnProfile\":{{\"version\":1,\"clock\":\"CLOCK_MONOTONIC\",\"originNs\":\"{}\",\"dropped\":{},\"capacity\":{},\"durationUs\":{},\"reason\":\"{}\",\"generation\":\"{}\"}}}}\n",
        r.start,
        dropped,
        r.capacity,
        (end - r.start) / 1000,
        reason,
        r.generation
    )?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn recorder_bounds_contention_and_real_time_range() {
        let state = CaptureState::new();
        state.start(Recorder::new(1, 10_000, Duration::from_nanos(5_000), 2));
        let event = |ns, kind| Event {
            name: "Frame",
            output: 1,
            frame: 2,
            ns,
            kind,
        };
        state.record(1, event(9999, Kind::Instant));
        state.record(1, event(10000, Kind::Span(9999)));
        state.record(1, event(10000, Kind::Span(15001)));
        let lock = state.slot.lock().unwrap();
        state.record(1, event(10000, Kind::Instant)); // cannot wait for a busy recorder
        drop(lock);
        state.record(1, event(10000, Kind::Span(12345)));
        state.record(1, event(15000, Kind::Transaction(u64::MAX)));
        state.record(1, event(15000, Kind::Instant)); // buffer full
        let (r, dropped) = state.finish();
        assert_eq!(r.events.len(), 2);
        let mut out = Vec::new();
        write_trace(&mut out, &r, dropped, 15000, "duration").unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("\"dur\":2.345"));
        assert!(out.contains("\"ts\":5.000"));
        assert!(out.contains("\"cookie\":\"18446744073709551615\""));
        assert!(out.contains("\"dropped\":2"));
    }

    #[test]
    fn shutdown_before_delayed_capture_exports_an_empty_trace() {
        let r = Recorder::new(
            1,
            monotonic_ns() + 60_000_000_000,
            Duration::from_secs(1),
            4,
        );
        let state = CaptureState::new();
        let deadline = r.deadline;
        let (stop, worker) = mpsc::channel();
        stop.send(()).unwrap();
        let mut bytes = Vec::new();
        export(&state, Some(r), deadline, worker, &mut bytes).unwrap();
        let trace = std::str::from_utf8(&bytes).unwrap();
        assert!(trace.contains("\"traceEvents\":[]"));
        assert!(trace.contains("\"durationUs\":0,\"reason\":\"shutdown\""));
        assert_eq!(state.generation(), 0);
    }

    #[test]
    fn stale_hook_cannot_write_or_charge_loss_to_successor() {
        let state = CaptureState::new();
        let event = || Event {
            name: "late",
            output: 1,
            frame: 1,
            ns: 20,
            kind: Kind::Instant,
        };
        state.start(Recorder::new(1, 10, Duration::from_nanos(5), 1));
        state.dropped(1);
        assert_eq!(state.finish().1, 1);
        state.start(Recorder::new(2, 20, Duration::from_nanos(10), 1));
        state.record(1, event());
        state.dropped(1);
        state.record(0, event());
        state.record(2, event());
        let (r, dropped) = state.finish();
        assert_eq!(r.events.len(), 1);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn create_private_file_and_refuse_existing_or_symlink_leaf() {
        let dir = env::temp_dir().join(format!("lawn-frame-profile-test-{}", std::process::id()));
        fs::DirBuilder::new().create(&dir).unwrap();
        let trace = dir.join("capture");
        create_file(&trace).unwrap();
        assert_eq!(
            fs::metadata(&trace).unwrap().permissions().mode() & 0o077,
            0
        );
        fs::write(&trace, "before").unwrap();
        assert_eq!(
            create_file(&trace).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let link = dir.join("link");
        symlink(&trace, &link).unwrap();
        assert_eq!(
            create_file(&link).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&trace).unwrap(), b"before");
        fs::remove_file(link).unwrap();
        fs::remove_file(trace).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
