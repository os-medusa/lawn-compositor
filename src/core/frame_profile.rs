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
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use rustix::time::{ClockId, clock_gettime};

const CAPACITY: usize = 32_768;
static RECORDER: OnceLock<Recorder> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// True when the process was configured to capture, including a delayed start.
pub fn configured() -> bool {
    RECORDER.get().is_some()
}

#[inline]
pub fn enabled() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn monotonic_ns() -> i64 {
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
    start: i64,
    deadline: i64,
    events: Mutex<Option<Vec<Event>>>,
    capacity: usize,
    dropped: AtomicU64,
}

impl Recorder {
    fn new(start: i64, duration: Duration, capacity: usize) -> Self {
        Self {
            start,
            deadline: start.saturating_add(duration.as_nanos() as i64),
            events: Mutex::new(Some(Vec::with_capacity(capacity))),
            capacity,
            dropped: AtomicU64::new(0),
        }
    }

    fn record(&self, event: Event) {
        // Kernel receipts can be delivered for frames from before this capture.
        // Reject them rather than moving them to the beginning of the trace.
        let last = match event.kind {
            Kind::Span(end) if end < event.ns => return,
            Kind::Span(end) => end,
            _ => event.ns,
        };
        if event.ns < self.start || last > self.deadline {
            return;
        }
        if let Ok(mut slot) = self.events.try_lock() {
            let Some(events) = slot.as_mut() else { return };
            if events.len() < self.capacity {
                events.push(event);
                return;
            }
        }
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    fn finish(&self) -> (Vec<Event>, u64) {
        // Seal events and snapshot the overflow/contended count before handing
        // the buffer to the exporter. In-flight hooks at the stop boundary can
        // finish after the snapshot; they must not change the exported totals.
        let mut slot = self.events.lock().unwrap_or_else(|e| e.into_inner());
        (
            slot.take().unwrap_or_default(),
            self.dropped.load(Ordering::Relaxed),
        )
    }
}

fn emit(name: &'static str, output: u64, frame: u64, ns: i64, kind: Kind) {
    if let Some(r) = RECORDER.get() {
        r.record(Event {
            name,
            output,
            frame,
            ns,
            kind,
        });
    }
}

#[inline]
pub fn instant(name: &'static str, output: u64, frame: u64) {
    if enabled() {
        emit(name, output, frame, monotonic_ns(), Kind::Instant);
    }
}

/// Only for an existing, positively identified CLOCK_MONOTONIC timestamp.
#[inline]
pub fn instant_at(name: &'static str, output: u64, frame: u64, timestamp_ns: i64) {
    if enabled() && timestamp_ns <= monotonic_ns() {
        emit(name, output, frame, timestamp_ns, Kind::Instant);
    }
}

#[inline]
pub fn transaction(name: &'static str, output: u64, frame: u64, cookie: u64) {
    if enabled() {
        emit(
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
    if enabled() && timestamp_ns <= monotonic_ns() {
        emit(name, output, frame, timestamp_ns, Kind::Transaction(cookie));
    }
}

#[inline]
pub fn counter(name: &'static str, output: u64, frame: u64, value: u64) {
    if enabled() {
        emit(name, output, frame, monotonic_ns(), Kind::Counter(value));
    }
}

/// A complete CPU-side elapsed interval (including waits); not CPU utilization.
#[must_use = "bind the guard for the operation being measured"]
pub struct Span(Option<(&'static str, u64, u64, i64)>);

#[inline]
pub fn span(name: &'static str, output: u64, frame: u64) -> Span {
    Span(enabled().then(|| (name, output, frame, monotonic_ns())))
}

impl Span {
    /// Do not export an interval invalidated by a reentrant session transition.
    pub fn cancel(mut self) {
        self.0 = None;
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some((name, output, frame, start)) = self.0
            && enabled()
        {
            emit(name, output, frame, start, Kind::Span(monotonic_ns()));
        }
    }
}

/// Startup owns the lifetime. A completed capture does not need compositor exit.
pub struct Capture {
    stop: Sender<()>,
    done: Receiver<()>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop.send(());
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
    let Some(path) = env::var_os("LAWN_PROFILE_TRACE") else {
        return Ok(None);
    };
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
    let file = create_file(Path::new(&path))?;
    let (stop, stop_rx) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    RECORDER
        .set(Recorder::new(
            monotonic_ns() + delay.as_nanos() as i64,
            duration,
            CAPACITY,
        ))
        .map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "capture already configured"))?;
    let r = RECORDER.get().unwrap();
    ACTIVE.store(delay.is_zero(), Ordering::Relaxed);
    if let Err(error) = thread::Builder::new()
        .name("lawn-profile".into())
        .spawn(move || {
            if let Err(error) = export(r, &ACTIVE, stop_rx, !delay.is_zero(), BufWriter::new(file))
            {
                eprintln!("compositor: cannot finish frame profile: {error}");
            }
            let _ = finished.send(());
        })
    {
        ACTIVE.store(false, Ordering::Relaxed);
        return Err(error);
    }
    Ok(Some(Capture { stop, done }))
}

fn export(
    r: &Recorder,
    active: &AtomicBool,
    stop: Receiver<()>,
    delayed: bool,
    writer: impl Write,
) -> io::Result<()> {
    let wait = |when| {
        let remaining = Duration::from_nanos(i64::max(when - monotonic_ns(), 0) as u64);
        matches!(
            stop.recv_timeout(remaining),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    };
    let timed_out = if !delayed || wait(r.start) {
        active.store(true, Ordering::Relaxed);
        wait(r.deadline)
    } else {
        false
    };
    active.store(false, Ordering::Relaxed);
    let end = monotonic_ns().clamp(r.start, r.deadline);
    let (events, dropped) = r.finish();
    write_trace(
        writer,
        r,
        &events,
        dropped,
        end,
        if timed_out { "duration" } else { "shutdown" },
    )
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
    events: &[Event],
    dropped: u64,
    end: i64,
    reason: &str,
) -> io::Result<()> {
    write!(w, "{{\"traceEvents\":[")?;
    for (idx, event) in events.iter().enumerate() {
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
        "],\"displayTimeUnit\":\"ms\",\"lawnProfile\":{{\"version\":1,\"clock\":\"CLOCK_MONOTONIC\",\"originNs\":\"{}\",\"dropped\":{},\"capacity\":{},\"durationUs\":{},\"reason\":\"{}\"}}}}\n",
        r.start,
        dropped,
        r.capacity,
        (end - r.start) / 1000,
        reason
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
        let r = Recorder::new(10_000, Duration::from_nanos(5_000), 2);
        let event = |ns, kind| Event {
            name: "Frame",
            output: 1,
            frame: 2,
            ns,
            kind,
        };
        r.record(event(9999, Kind::Instant));
        r.record(event(10000, Kind::Span(9999)));
        r.record(event(10000, Kind::Span(15001)));
        let lock = r.events.lock().unwrap();
        r.record(event(10000, Kind::Instant)); // cannot wait for a busy recorder
        drop(lock);
        r.record(event(10000, Kind::Span(12345)));
        r.record(event(15000, Kind::Transaction(u64::MAX)));
        r.record(event(15000, Kind::Instant)); // buffer full
        let (events, dropped) = r.finish();
        assert_eq!(events.len(), 2);
        let mut out = Vec::new();
        write_trace(&mut out, &r, &events, dropped, 15000, "duration").unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("\"dur\":2.345"));
        assert!(out.contains("\"ts\":5.000"));
        assert!(out.contains("\"cookie\":\"18446744073709551615\""));
        assert!(out.contains("\"dropped\":2"));
    }

    #[test]
    fn shutdown_before_delayed_capture_exports_an_empty_trace() {
        let r = Recorder::new(monotonic_ns() + 60_000_000_000, Duration::from_secs(1), 4);
        let active = AtomicBool::new(false);
        let (stop, worker) = mpsc::channel();
        stop.send(()).unwrap();
        let mut bytes = Vec::new();
        export(&r, &active, worker, true, &mut bytes).unwrap();
        let trace = std::str::from_utf8(&bytes).unwrap();
        assert!(trace.contains("\"traceEvents\":[]"));
        assert!(trace.contains("\"durationUs\":0,\"reason\":\"shutdown\""));
        assert!(!active.load(Ordering::Relaxed));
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
