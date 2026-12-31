//! Original drm_backend.cpp pageFlipHandler/retainFlipEvent/handleEvents.
//! drm-rs 0.14.1 PageFlipEvent (and Smithay's notifier) omit user_data.
//! The original output identifies a completion by its exact submitted
//! token, even after suspend/resume. Keep one reader on this file instead
//! of guessing by CRTC or competing with a Smithay notifier.
use crate::core::logging::{LogLevel, cf_drm};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    io,
    num::NonZeroU32,
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFlipEvent {
    pub token: u64,
    pub seconds: u32,
    pub microseconds: u32,
    pub sequence: u32,
    pub crtc_id: u32,
}
const HEADER: usize = std::mem::size_of::<drm_ffi::drm_event>();
const VBLANK: usize = std::mem::size_of::<drm_ffi::drm_event_vblank>();
const _: () = {
    assert!(HEADER == 8);
    assert!(VBLANK == 32);
    assert!(std::mem::offset_of!(drm_ffi::drm_event_vblank, user_data) == 8);
    assert!(std::mem::offset_of!(drm_ffi::drm_event_vblank, tv_sec) == 16);
    assert!(std::mem::offset_of!(drm_ffi::drm_event_vblank, tv_usec) == 20);
    assert!(std::mem::offset_of!(drm_ffi::drm_event_vblank, sequence) == 24);
    assert!(std::mem::offset_of!(drm_ffi::drm_event_vblank, crtc_id) == 28);
};

/// Kernel reads deliver complete events. Validate lengths and every fixed
/// offset before decoding native-endian values; skip unrelated event types
/// as the source's page-flip-only drmEventContext did. A malformed batch is
/// untrusted as a whole; no callback is dispatched from its valid-looking prefix.
pub fn parse_page_flips(mut bytes: &[u8]) -> io::Result<Vec<PageFlipEvent>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid DRM event length");
    let mut result = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < HEADER {
            return Err(invalid());
        }
        let word = |offset: usize| {
            u32::from_ne_bytes(
                bytes[offset..offset + 4]
                    .try_into()
                    .expect("validated record"),
            )
        };
        let kind = word(0);
        let length = word(4) as usize;
        if length < HEADER || length > bytes.len() {
            return Err(invalid());
        }
        if kind == drm_ffi::DRM_EVENT_FLIP_COMPLETE {
            if length < VBLANK {
                return Err(invalid());
            }
            result.push(PageFlipEvent {
                token: u64::from_ne_bytes(bytes[8..16].try_into().expect("validated record")),
                seconds: word(16),
                microseconds: word(20),
                sequence: word(24),
                crtc_id: word(28),
            });
        }
        bytes = &bytes[length..];
    }
    Ok(result)
}

pub fn read_page_flips(fd: BorrowedFd<'_>) -> io::Result<Vec<PageFlipEvent>> {
    let mut buffer = [0u8; 4096];
    let count = rustix::io::read(fd, &mut buffer[..]).map_err(io::Error::from)?;
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "DRM event file closed",
        ));
    }
    parse_page_flips(&buffer[..count])
}

thread_local! {
    static READERS:RefCell<BTreeSet<RawFd>>=const {RefCell::new(BTreeSet::new())};
}
struct ReaderIdentity(RawFd);
impl ReaderIdentity {
    fn claim(fd: BorrowedFd<'_>) -> io::Result<Self> {
        let raw = fd.as_raw_fd();
        if !READERS.with(|set| set.borrow_mut().insert(raw)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "DRM file already has an event reader",
            ));
        }
        Ok(Self(raw))
    }
}
impl Drop for ReaderIdentity {
    fn drop(&mut self) {
        READERS.with(|set| set.borrow_mut().remove(&self.0));
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CrtcReporting {
    Required,
    LegacyOptional,
}
impl CrtcReporting {
    pub(super) fn from_capability(cap: io::Result<u64>) -> Self {
        match cap {
            Ok(0) => Self::LegacyOptional,
            // Older kernels reject GET_CAP for an unknown capability.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Self::LegacyOptional,
            _ => Self::Required,
        }
    }
}
struct Completion {
    crtc: NonZeroU32,
    callback: Box<dyn FnOnce(PageFlipEvent)>,
}
struct Inner {
    // Retain the actual file owner; Smithay's DrmDeviceFd implements AsFd.
    fd: Rc<dyn AsFd>,
    _identity: ReaderIdentity,
    event_loop: Rc<EventLoop>,
    watch: Cell<Option<u64>>,
    removed: Cell<bool>,
    dispatching_batch: Cell<bool>,
    reader_lost: Signal<()>,
    crtc_reporting: CrtcReporting,
    completions: RefCell<BTreeMap<u64, Completion>>,
    last_error: RefCell<Option<io::Error>>,
}
impl Inner {
    fn dispatch(&self, event: PageFlipEvent) {
        // End the map borrow before calling external output code: callbacks
        // can retire other tokens or register another flip.
        let completion = match self.completions.borrow_mut().entry(event.token) {
            Entry::Occupied(entry)
                if event.crtc_id == entry.get().crtc.get()
                    || (event.crtc_id == 0
                        && self.crtc_reporting == CrtcReporting::LegacyOptional) =>
            {
                entry.remove()
            }
            _ => return,
        };
        (completion.callback)(event);
    }
    fn ready(&self) {
        if self.watch.get().is_none() {
            return;
        }
        match read_page_flips(self.fd.as_fd()) {
            Ok(events) => {
                // A completion may reenter epoll and encounter EOF while this
                // batch still owns valid, undelivered records. Revoke issue
                // at the error, but notify only after the outer batch drains.
                let nested = self.dispatching_batch.replace(true);
                for event in events {
                    self.dispatch(event)
                }
                self.dispatching_batch.set(nested);
                if !nested && self.watch.get().is_none() && !self.removed.get() {
                    self.reader_lost.emit(());
                }
            }
            Err(error) => self.read_failed(error),
        }
    }
    fn read_failed(&self, error: io::Error) {
        if matches!(
            error.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        ) {
            return;
        }
        // Revoke event-dependent issue before reporting the loss. It is not
        // proof of physical removal or KMS detachment: keep every completion.
        if let Some(watch) = self.watch.take() {
            self.event_loop.unwatch(watch);
            cf_drm().log(LogLevel::Warning, |log| {
                log.append(&format!("DRM page-flip reader stopped: {error}"));
            });
            *self.last_error.borrow_mut() = Some(error);
            if !self.dispatching_batch.get() {
                self.reader_lost.emit(());
            }
        }
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            self.event_loop.unwatch(watch);
        }
    }
}

/// Sole event source for one DRM file. The existing Toolkit epoll loop is
/// reused; no calloop or second reader of that file is installed.
pub struct DrmPageFlipSource(Rc<Inner>);
/// Read-only admission for one exact reader; not permission to detach the
/// file, retire its completions or change the issuing session generation.
pub(crate) struct PageFlipAdmission(Rc<DrmPageFlipSource>);
impl PageFlipAdmission {
    pub(super) fn for_source(source: &Rc<DrmPageFlipSource>) -> Self {
        Self(source.clone())
    }
    pub(crate) fn available(&self) -> bool {
        self.0.accepts_event_commits()
    }
    pub(crate) fn terminal_loss(&self) -> bool {
        self.0.loss_observable()
    }
    pub(crate) fn same_source(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl DrmPageFlipSource {
    pub fn new(event_loop: Rc<EventLoop>, fd: Rc<dyn AsFd>) -> io::Result<Self> {
        Self::with_crtc_reporting(event_loop, fd, CrtcReporting::Required)
    }
    pub(super) fn with_crtc_reporting(
        event_loop: Rc<EventLoop>,
        fd: Rc<dyn AsFd>,
        crtc_reporting: CrtcReporting,
    ) -> io::Result<Self> {
        let identity = ReaderIdentity::claim(fd.as_fd())?;
        let inner = Rc::new(Inner {
            fd,
            _identity: identity,
            event_loop,
            watch: Cell::new(None),
            removed: Cell::new(false),
            dispatching_batch: Cell::new(false),
            reader_lost: Signal::default(),
            crtc_reporting,
            completions: RefCell::default(),
            last_error: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        let watch =
            inner
                .event_loop
                .watch(inner.fd.as_fd(), libc::EPOLLIN as u32, move |_, _| {
                    if let Some(inner) = weak.upgrade() {
                        inner.ready();
                    }
                })?;
        inner.watch.set(Some(watch));
        Ok(Self(inner))
    }
    /// A newly bound output may already own accepted tokens on this file.
    /// Sampling a terminal state must not race ahead of an outer valid batch.
    pub(super) fn loss_observable(&self) -> bool {
        !self.accepts_event_commits() && !self.is_removed() && !self.0.dispatching_batch.get()
    }
    pub(super) fn reader_lost(&self) -> &Signal<()> {
        &self.0.reader_lost
    }
    /// Tokens never reuse an earlier output address or CRTC. A late record
    /// cannot dispatch to another output after its original owner is gone.
    fn register(&self, crtc: NonZeroU32, callback: impl FnOnce(PageFlipEvent) + 'static) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut token = NEXT.load(Ordering::Relaxed);
        loop {
            let next = token
                .checked_add(1)
                .expect("DRM flip token space exhausted");
            match NEXT.compare_exchange_weak(token, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => token = actual,
            }
        }
        self.0.completions.borrow_mut().insert(
            token,
            Completion {
                crtc,
                callback: Box::new(callback),
            },
        );
        token
    }
    pub fn retire(&self, token: u64) -> bool {
        // C++ kept a retired pointer cookie until delivery. Integer tokens
        // cannot dangle; remove the callback and ignore an eventual stale event.
        let callback = self.0.completions.borrow_mut().remove(&token);
        callback.is_some()
    }
    /// A live watch on this DRM file is required for an event-bearing commit.
    /// Reading the diagnostic does not restore admission. Synchronous detach
    /// does not use this gate: it has its own authority and completion proof.
    pub(super) fn accepts_event_commits(&self) -> bool {
        self.0.watch.get().is_some()
    }
    /// Register one single-CRTC commit. A record for a different CRTC leaves
    /// the cookie live for the matching completion or confirmed retirement.
    pub fn submit(
        &self,
        crtc_id: u32,
        callback: impl FnOnce(PageFlipEvent) + 'static,
        commit: impl FnOnce(u64) -> bool,
    ) -> Option<u64> {
        if !self.accepts_event_commits() {
            return None;
        }
        let token = self.register(NonZeroU32::new(crtc_id)?, callback);
        if commit(token) {
            Some(token)
        } else {
            self.retire(token);
            None
        }
    }
    /// A physically removed device no longer owns any native page flips.
    /// Stop its sole reader before releasing output owners; token IDs are
    /// never reused by the replacement card.
    pub fn stop_removed_device(&self) {
        self.0.removed.set(true);
        if let Some(watch) = self.0.watch.take() {
            self.0.event_loop.unwatch(watch);
        }
        self.0.completions.borrow_mut().clear();
    }
    /// Removal is permanent for this exact reader/DRM file, even if the
    /// same device-node pathname appears again before recovery completes.
    pub fn is_removed(&self) -> bool {
        self.0.removed.get()
    }
    pub fn pending(&self) -> usize {
        self.0.completions.borrow().len()
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.0.last_error.borrow_mut().take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn a_reentrant_terminal_read_reports_once_after_all_previously_decoded_records() {
        let main = crate::core::main_loop::MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let (reader, writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source = Rc::new(DrmPageFlipSource::new(ev.clone(), Rc::new(reader)).unwrap());
        let observed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = source.reader_lost().connect({
            let observed = observed.clone();
            move |_| observed.borrow_mut().push("lost")
        });
        let writer = Rc::new(writer);
        let first = source
            .submit(
                10,
                {
                    let source = Rc::downgrade(&source);
                    let ev = ev.clone();
                    let writer = writer.clone();
                    let observed = observed.clone();
                    move |_| {
                        observed.borrow_mut().push("first");
                        writer.send(&[1, 2, 3]).unwrap();
                        ev.dispatch().unwrap();
                        assert!(!source.upgrade().unwrap().accepts_event_commits());
                        assert!(!source.upgrade().unwrap().loss_observable());
                        assert_eq!(&*observed.borrow(), &["first"]);
                    }
                },
                |_| true,
            )
            .unwrap();
        let second = source
            .submit(
                10,
                {
                    let observed = observed.clone();
                    move |_| observed.borrow_mut().push("second")
                },
                |_| true,
            )
            .unwrap();
        let undelivered = source
            .submit(10, |_| panic!("manufactured completion"), |_| true)
            .unwrap();
        let mut batch = Vec::new();
        for token in [first, second] {
            batch.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
            batch.extend(32_u32.to_ne_bytes());
            batch.extend(token.to_ne_bytes());
            batch.extend([0; 12]);
            batch.extend(10u32.to_ne_bytes());
        }
        writer.send(&batch).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(&*observed.borrow(), &["first", "second", "lost"]);
        assert!(source.loss_observable());
        assert_eq!(source.pending(), 1);
        assert!(!source.is_removed());
        source.0.read_failed(io::ErrorKind::UnexpectedEof.into());
        assert!(source.retire(undelivered));
        source.stop_removed_device();
        assert!(!source.loss_observable());
        assert_eq!(&*observed.borrow(), &["first", "second", "lost"]);
    }

    #[test]
    fn only_a_legacy_file_can_complete_a_known_output_with_an_unlabelled_event() {
        for (cap, accepts_zero) in [
            (Ok(0), true),
            (Err(io::Error::from_raw_os_error(libc::EINVAL)), true),
            (Ok(1), false),
            (Err(io::Error::from_raw_os_error(libc::EIO)), false),
        ] {
            let main = crate::core::main_loop::MainLoop::new().unwrap();
            let (reader, _writer) = UnixDatagram::pair().unwrap();
            let source = DrmPageFlipSource::with_crtc_reporting(
                main.event_loop().clone(),
                Rc::new(reader),
                CrtcReporting::from_capability(cap),
            )
            .unwrap();
            assert!(
                source
                    .submit(0, |_| {}, |_| panic!("commit without target CRTC"))
                    .is_none()
            );
            let seen = Rc::new(Cell::new(false));
            let token = source
                .submit(
                    10,
                    {
                        let seen = seen.clone();
                        move |_| seen.set(true)
                    },
                    |_| true,
                )
                .unwrap();
            let event = PageFlipEvent {
                token,
                seconds: 1,
                microseconds: 0,
                sequence: 1,
                crtc_id: 11,
            };
            source.0.dispatch(event);
            assert!(!seen.get());
            source.0.dispatch(PageFlipEvent {
                crtc_id: 0,
                ..event
            });
            assert_eq!(seen.get(), accepts_zero);
            assert_eq!(source.pending(), usize::from(!accepts_zero));
        }
    }

    #[test]
    fn interrupted_and_would_block_reads_keep_admission_open() {
        let main = crate::core::main_loop::MainLoop::new().unwrap();
        let (reader, _writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source = DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap();
        let _sub = source
            .reader_lost()
            .connect(|_| panic!("transient or explicit removal reported as reader loss"));
        source
            .0
            .read_failed(io::Error::from(io::ErrorKind::Interrupted));
        source.0.ready(); // Real read on the empty socket returns WouldBlock.
        assert!(source.take_error().is_none());
        assert!(source.submit(10, |_| {}, |_| true).is_some());
        source.stop_removed_device();
    }
}
