// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original drm_backend.cpp pageFlipHandler/retainFlipEvent/handleEvents.
//! drm-rs 0.14.1 PageFlipEvent (and Smithay's notifier) omit user_data.
//! The original output identifies a completion by its exact submitted
//! token, even after suspend/resume. Keep one reader on this file instead
//! of guessing by CRTC or competing with a Smithay notifier.
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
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
/// as the source's page-flip-only drmEventContext did.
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
type Completion = Box<dyn FnOnce(PageFlipEvent)>;
struct Inner {
    // Retain the actual file owner; Smithay's DrmDeviceFd implements AsFd.
    fd: Rc<dyn AsFd>,
    _identity: ReaderIdentity,
    event_loop: Rc<EventLoop>,
    watch: Cell<Option<u64>>,
    removed: Cell<bool>,
    completions: RefCell<BTreeMap<u64, Completion>>,
    last_error: RefCell<Option<io::Error>>,
}
impl Inner {
    fn dispatch(&self, event: PageFlipEvent) {
        // End the map borrow before calling external output code: callbacks
        // can retire other tokens or register another flip.
        let callback = self.completions.borrow_mut().remove(&event.token);
        if let Some(callback) = callback {
            callback(event);
        }
    }
    fn ready(&self) {
        match read_page_flips(self.fd.as_fd()) {
            Ok(events) => {
                for event in events {
                    self.dispatch(event)
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => {
                *self.last_error.borrow_mut() = Some(error);
                // Don't spin forever on a removed/hung-up native DRM fd.
                if let Some(watch) = self.watch.take() {
                    self.event_loop.unwatch(watch);
                }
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
impl DrmPageFlipSource {
    pub fn new(event_loop: Rc<EventLoop>, fd: Rc<dyn AsFd>) -> io::Result<Self> {
        let identity = ReaderIdentity::claim(fd.as_fd())?;
        let inner = Rc::new(Inner {
            fd,
            _identity: identity,
            event_loop,
            watch: Cell::new(None),
            removed: Cell::new(false),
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
    /// Tokens never reuse an earlier output address or CRTC. A late record
    /// cannot dispatch to another output after its original owner is gone.
    pub fn register(&self, callback: impl FnOnce(PageFlipEvent) + 'static) -> u64 {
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
        self.0
            .completions
            .borrow_mut()
            .insert(token, Box::new(callback));
        token
    }
    pub fn retire(&self, token: u64) -> bool {
        // C++ kept a retired pointer cookie until delivery. Integer tokens
        // cannot dangle; remove the callback and ignore an eventual stale event.
        let callback = self.0.completions.borrow_mut().remove(&token);
        callback.is_some()
    }
    /// Register the callback before the native atomic commit. On failure
    /// retire the token immediately; successful tokens remain registered.
    pub fn submit(
        &self,
        callback: impl FnOnce(PageFlipEvent) + 'static,
        commit: impl FnOnce(u64) -> bool,
    ) -> Option<u64> {
        if self.0.removed.get() {
            return None;
        }
        let token = self.register(callback);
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
