// SPDX-FileCopyrightText: 2015 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Upstream: chromium/src/components/exo/buffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original Buffer lifetime/release and ShmBuffer. DMA-BUF storage,
//! texture and scanout accessors are ported separately.
//! Buffer clones share state like std::shared_ptr<Buffer> in Cutefish.

use super::shm_pool::ShmPool;
use crate::render::{
    sync_fence::{FenceStatus, SyncFence},
    texture::PixelFormat,
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Size};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

/// Identity of a client release timeline, replacing the source's opaque pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimelineId(u64);

impl TimelineId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }
}

/// Acceptance includes installing a still-pending covering fence. It is not
/// proof that the GPU has stopped reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseDelivery {
    Accepted,
    NotConfirmed,
}

/// Complete only when the fence proves all reads have finished. An uncertain
/// completion is not a release permission; native adapters must reject it.
pub trait BufferRelease {
    fn signal(&self, fence: SyncFence) -> ReleaseDelivery;

    fn timeline(&self) -> Option<TimelineId> {
        None
    }

    fn timeline_point(&self) -> u64 {
        0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReleaseState {
    Held,
    Delivering,
    Released,
    Faulted,
}

struct State {
    release_callback: Option<Rc<dyn Fn()>>,
    fault_callback: Option<Rc<dyn Fn()>>,
    acquire_fence: Rc<SyncFence>,
    releases: Vec<Rc<dyn BufferRelease>>,
    consumed_fence: SyncFence,
    scanout_count: u32,
    attach_count: u32,
    cached_attach_count: u32,
    pending_copies: u32,
    sampled_count: u32,
    capture_write_active: bool,
    usage_epoch: u64,
    contents_in_use: bool,
    release: ReleaseState,
}

impl Default for State {
    fn default() -> Self {
        Self {
            release_callback: None,
            fault_callback: None,
            acquire_fence: Rc::new(SyncFence::default()),
            releases: Vec::new(),
            consumed_fence: SyncFence::default(),
            scanout_count: 0,
            attach_count: 0,
            cached_attach_count: 0,
            pending_copies: 0,
            sampled_count: 0,
            capture_write_active: false,
            usage_epoch: 0,
            contents_in_use: false,
            release: ReleaseState::Released,
        }
    }
}

struct Inner {
    retains_client_storage: bool,
    state: RefCell<State>,
    completion_loop: RefCell<Weak<EventLoop>>,
    completion_watches: RefCell<Vec<u64>>,
    completion_failure_reported: Cell<bool>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(ev) = self.completion_loop.get_mut().upgrade() {
            for id in self.completion_watches.get_mut().drain(..) {
                ev.unwatch(id);
            }
        }
        let state = self.state.get_mut();
        let proof = if state.scanout_count != 0
            || state.pending_copies != 0
            || state.sampled_count != 0
            || state.capture_write_active
        {
            SyncFence::uncertain()
        } else {
            match state.consumed_fence.status() {
                FenceStatus::Signaled => SyncFence::default(),
                FenceStatus::Pending if state.consumed_fence.is_valid() => {
                    state.consumed_fence.duplicate()
                }
                _ => SyncFence::uncertain(),
            }
        };
        // Prevent release-object destructors from converting unresolved GPU
        // storage into an empty/signaled timeline point on teardown.
        for release in std::mem::take(&mut state.releases) {
            release.signal(proof.duplicate());
        }
    }
}

#[derive(Clone)]
pub struct Buffer {
    inner: Rc<Inner>,
}

impl Buffer {
    /// As in the original virtual retainsClientStorage(), this property is
    /// false for copied SHM and true for retained/client-backed GPU buffers.
    pub fn new(retains_client_storage: bool) -> Self {
        Self {
            inner: Rc::new(Inner {
                retains_client_storage,
                state: RefCell::new(State::default()),
                completion_loop: RefCell::new(
                    EventLoop::current()
                        .as_ref()
                        .map(Rc::downgrade)
                        .unwrap_or_default(),
                ),
                completion_watches: RefCell::default(),
                completion_failure_reported: Cell::new(false),
            }),
        }
    }

    /// The protocol owner may install the exact compositor loop before
    /// attaching a client buffer; standalone model fixtures can poll manually.
    pub fn set_completion_event_loop(&self, ev: &Rc<EventLoop>) {
        self.disarm_completion_watches();
        self.inner.completion_loop.replace(Rc::downgrade(ev));
        self.maybe_release();
    }

    pub fn retains_client_storage(&self) -> bool {
        self.inner.retains_client_storage
    }

    pub fn set_release_callback(&self, callback: impl Fn() + 'static) {
        self.inner.state.borrow_mut().release_callback = Some(Rc::new(callback));
    }

    pub fn clear_release_callback(&self) {
        self.inner.state.borrow_mut().release_callback = None;
    }

    pub fn set_fault_callback(&self, callback: impl Fn() + 'static) {
        self.inner.state.borrow_mut().fault_callback = Some(Rc::new(callback));
    }

    pub fn clear_fault_callback(&self) {
        self.inner.state.borrow_mut().fault_callback = None;
    }

    pub fn report_fault(&self) {
        let callback = self.inner.state.borrow_mut().fault_callback.take();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub fn on_attach(&self, cached: bool) {
        let mut state = self.inner.state.borrow_mut();
        state.usage_epoch = state
            .usage_epoch
            .checked_add(1)
            .expect("buffer usage epoch exhausted");
        state.attach_count += 1;
        if cached {
            state.cached_attach_count += 1;
        }
        state.contents_in_use = true;
        if state.release == ReleaseState::Released {
            state.release = ReleaseState::Held;
        }
    }

    pub fn on_detach(&self, cached: bool) {
        {
            let mut state = self.inner.state.borrow_mut();
            if state.attach_count == 0 {
                eprintln!("Buffer detached more often than attached");
                return;
            }
            state.attach_count -= 1;
            if cached {
                state.cached_attach_count = state.cached_attach_count.wrapping_sub(1);
            }
            if state.attach_count == 0 {
                state.contents_in_use = false;
            }
        }
        self.maybe_release();
    }

    pub fn on_contents_consumed(&self, fence: SyncFence) {
        self.inner.state.borrow_mut().contents_in_use = false;
        self.add_consumed_fence(fence);
        self.maybe_release();
    }

    pub fn on_copy_queued(&self) {
        self.inner.state.borrow_mut().pending_copies += 1;
    }

    pub fn on_copy_finished(&self) {
        {
            let mut state = self.inner.state.borrow_mut();
            if state.pending_copies == 0 {
                eprintln!("Buffer copy finished without a queued copy");
                return;
            }
            state.pending_copies -= 1;
        }
        self.maybe_release();
    }

    /// Immutable acquire snapshot for this commit, unaffected by later
    /// reattachments of the same wl_buffer.
    pub fn acquire_fence(&self) -> Rc<SyncFence> {
        self.inner.state.borrow().acquire_fence.clone()
    }

    pub fn set_acquire_fence(&self, fence: SyncFence) {
        self.inner.state.borrow_mut().acquire_fence = Rc::new(fence);
    }

    /// A native sampling/snapshot owner holds this claim until it can prove
    /// all GPU readers have finished or transfer a real completion fence.
    pub fn lease_sampled(&self) -> SampledBufferLease {
        let mut state = self.inner.state.borrow_mut();
        state.sampled_count = state
            .sampled_count
            .checked_add(1)
            .expect("sample claim exhaustion");
        SampledBufferLease {
            buffer: Some(self.clone()),
            capture_write: false,
        }
    }

    /// An image-copy destination is an exclusive writer, not a reader of a
    /// surface attachment. Refuse known compositor users and incomplete
    /// release dependencies before touching the client's storage.
    pub(crate) fn try_lease_capture_write(&self) -> Option<SampledBufferLease> {
        let mut state = self.inner.state.borrow_mut();
        if state.release != ReleaseState::Released
            || state.contents_in_use
            || state.attach_count != 0
            || state.cached_attach_count != 0
            || state.scanout_count != 0
            || state.pending_copies != 0
            || state.sampled_count != 0
            || state.capture_write_active
            || state.consumed_fence.status() != FenceStatus::Signaled
        {
            return None;
        }
        state.sampled_count = 1;
        state.capture_write_active = true;
        Some(SampledBufferLease {
            buffer: Some(self.clone()),
            capture_write: true,
        })
    }

    /// A client may not attach the capture destination as a surface until
    /// this writer has actually retired, even after destroying a frame.
    pub(crate) fn capture_write_active(&self) -> bool {
        self.inner.state.borrow().capture_write_active
    }

    fn sampled_finished(&self, fence: SyncFence, capture_write: bool) {
        {
            let mut state = self.inner.state.borrow_mut();
            debug_assert!(state.sampled_count > 0);
            state.sampled_count -= 1;
            if capture_write && fence.is_signaled() {
                state.capture_write_active = false;
            }
        }
        self.add_consumed_fence(fence);
        self.maybe_release();
    }

    pub fn add_release(&self, release: Rc<dyn BufferRelease>) {
        // A newer timeline point cannot complete an older reader early.
        // Keep both release objects alive and transfer the same complete
        // dependency set when all readers have retired.
        self.inner.state.borrow_mut().releases.push(release);
    }

    pub fn pending_release_count(&self) -> usize {
        self.inner.state.borrow().releases.len()
    }

    pub fn on_scanout_acquired(&self) {
        self.inner.state.borrow_mut().scanout_count += 1;
    }

    pub fn on_scanout_released(&self, fence: SyncFence) {
        let last = {
            let mut state = self.inner.state.borrow_mut();
            if state.scanout_count == 0 {
                eprintln!("Buffer left scanout more often than it entered it");
                return;
            }
            state.scanout_count -= 1;
            state.scanout_count == 0
        };
        self.add_consumed_fence(fence);
        if last {
            self.maybe_release();
        }
    }

    pub fn attach_count(&self) -> u32 {
        self.inner.state.borrow().attach_count
    }

    pub fn contents_in_use(&self) -> bool {
        self.inner.state.borrow().contents_in_use
    }

    pub fn is_released(&self) -> bool {
        self.inner.state.borrow().release == ReleaseState::Released
    }

    fn add_consumed_fence(&self, fence: SyncFence) {
        if fence.is_signaled() {
            return;
        }
        let mut state = self.inner.state.borrow_mut();
        state.consumed_fence =
            SyncFence::merge(vec![std::mem::take(&mut state.consumed_fence), fence]);
    }

    fn disarm_completion_watches(&self) {
        let watches = std::mem::take(&mut *self.inner.completion_watches.borrow_mut());
        if let Some(ev) = self.inner.completion_loop.borrow().upgrade() {
            for id in watches {
                ev.unwatch(id);
            }
        }
    }

    fn report_completion_failure(&self) {
        if !self.inner.completion_failure_reported.replace(true) {
            eprintln!("Client buffer completion is unproven; withholding release");
        }
    }

    fn watch_completion(&self) {
        let Some(ev) = self.inner.completion_loop.borrow().upgrade() else {
            // Non-native models can drive poll_completion() explicitly.
            return;
        };
        let mut watches = Vec::new();
        {
            let state = self.inner.state.borrow();
            for fd in state.consumed_fence.pending_fds() {
                // The loop holds this exact buffer owner until the completion
                // event, even after the protocol resource has disconnected.
                // The buffer itself holds only a weak loop reference.
                let buffer = self.clone();
                match ev.watch(fd, libc::EPOLLIN as u32, move |_, _| {
                    buffer.poll_completion()
                }) {
                    Ok(id) => watches.push(id),
                    Err(_) => {
                        for id in watches {
                            ev.unwatch(id);
                        }
                        self.report_completion_failure();
                        return;
                    }
                }
            }
        }
        if watches.is_empty() {
            // Dependencies can finish between the initial check and watch
            // registration. Re-evaluate once, not via a busy repeating timer.
            let status = self.inner.state.borrow().consumed_fence.status();
            if status != FenceStatus::Pending {
                self.maybe_release();
            } else {
                self.report_completion_failure();
            }
        } else {
            self.inner.completion_watches.replace(watches);
        }
    }

    pub fn poll_completion(&self) {
        self.maybe_release();
    }

    fn maybe_release(&self) {
        self.disarm_completion_watches();
        // A callback may poll or reattach this buffer. Deliver outside the
        // borrow, then re-evaluate eligibility for the *current* use.
        let mut delivered_epoch = None;
        loop {
            let mut state = self.inner.state.borrow_mut();
            if state.release != ReleaseState::Held
                || state.contents_in_use
                || state.cached_attach_count != 0
                || state.scanout_count != 0
                || state.pending_copies != 0
                || state.sampled_count != 0
                || state.capture_write_active
                || (state.attach_count > 0 && self.retains_client_storage())
            {
                return;
            }
            let status = state.consumed_fence.status();
            let delivered = delivered_epoch == Some(state.usage_epoch);
            if !delivered && !state.releases.is_empty() {
                let proof = match status {
                    FenceStatus::Signaled => Some(SyncFence::default()),
                    FenceStatus::Failed => Some(SyncFence::uncertain()),
                    FenceStatus::Pending if state.consumed_fence.is_valid() => {
                        Some(state.consumed_fence.duplicate())
                    }
                    FenceStatus::Pending => None,
                };
                if let Some(proof) = proof {
                    let releases = std::mem::take(&mut state.releases);
                    delivered_epoch = Some(state.usage_epoch);
                    state.release = ReleaseState::Delivering;
                    drop(state);
                    let mut accepted = true;
                    // Do not short-circuit: all committed points are owed the
                    // original proof, including when one target failed.
                    for release in releases {
                        if release.signal(proof.duplicate()) == ReleaseDelivery::NotConfirmed {
                            accepted = false;
                        }
                    }
                    if !accepted {
                        // The protocol fault is deferred. Neither a nested
                        // poll nor a reattach can grant reuse in the interim.
                        self.inner.state.borrow_mut().release = ReleaseState::Faulted;
                        return;
                    }
                    self.inner.state.borrow_mut().release = ReleaseState::Held;
                    continue;
                }
            }
            match status {
                FenceStatus::Signaled => {
                    state.release = ReleaseState::Released;
                    state.consumed_fence.reset();
                    state.acquire_fence = Rc::new(SyncFence::default());
                    let callback = state.release_callback.clone();
                    drop(state);
                    if let Some(callback) = callback {
                        callback();
                    }
                }
                FenceStatus::Pending => {
                    if delivered && state.release_callback.is_none() && state.releases.is_empty() {
                        // Explicit-only transfer. The real pending dependency
                        // stays with the buffer and still excludes writers.
                        state.release = ReleaseState::Released;
                        state.acquire_fence = Rc::new(SyncFence::default());
                    } else {
                        drop(state);
                        self.watch_completion();
                    }
                }
                FenceStatus::Failed => self.report_completion_failure(),
            }
            return;
        }
    }
}

/// Unique per-sample/client-storage claim. An accidental drop is not GPU
/// completion: the buffer is quarantined until the owning session retires.
pub struct SampledBufferLease {
    buffer: Option<Buffer>,
    capture_write: bool,
}
impl SampledBufferLease {
    #[cfg(feature = "blik")]
    pub(super) fn duplicate_reader(&self) -> Self {
        assert!(!self.capture_write);
        self.buffer
            .as_ref()
            .expect("live sample claim")
            .lease_sampled()
    }
    pub fn complete(mut self, fence: SyncFence) {
        if let Some(buffer) = self.buffer.take() {
            buffer.sampled_finished(fence, self.capture_write);
        }
    }
}
impl Drop for SampledBufferLease {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            buffer.sampled_finished(SyncFence::uncertain(), self.capture_write);
        }
    }
}

/// The pool and lifetime state stay alive after the wl_shm_pool is destroyed.
#[derive(Clone)]
pub struct ShmBuffer {
    pool: Rc<ShmPool>,
    buffer: Buffer,
    size: Size,
    offset: i32,
    stride: i32,
    format: PixelFormat,
}

impl ShmBuffer {
    // Only ShmPool::create_buffer calls this after validating the layout.
    pub(super) fn new(
        pool: Rc<ShmPool>,
        size: Size,
        offset: i32,
        stride: i32,
        format: PixelFormat,
    ) -> Self {
        Self {
            pool,
            buffer: Buffer::new(false),
            size,
            offset,
            stride,
            format,
        }
    }

    pub fn pool(&self) -> &Rc<ShmPool> {
        &self.pool
    }
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn offset(&self) -> i32 {
        self.offset
    }
    pub fn stride(&self) -> i32 {
        self.stride
    }
    pub fn format(&self) -> PixelFormat {
        self.format
    }

    /// Includes padding between rows, but not after the last row.
    pub fn span(&self) -> usize {
        self.stride as usize * (self.size.height as usize - 1) + self.size.width as usize * 4
    }

    /// Native upload seam, matching beginPixelAccess / pixels / endPixelAccess.
    /// The fault callback is invoked once, after leaving the native access guard.
    pub fn with_pixel_access<T>(&self, read: impl FnOnce(*const u8, usize) -> T) -> (T, bool) {
        let (result, ok) = self
            .pool
            .with_access(|ptr, _| read(ptr.wrapping_add(self.offset as usize), self.span()));
        if !ok {
            self.buffer.report_fault();
        }
        (result, ok)
    }

    pub fn copy_pixels(&self, output: &mut [u8]) -> bool {
        if output.len() != self.span() {
            return false;
        }
        let ok = self
            .pool
            .copy(self.offset as usize, output)
            .unwrap_or(false);
        if !ok {
            self.buffer.report_fault();
        }
        ok
    }
}

#[cfg(test)]
mod capture_write_tests {
    use super::*;
    #[cfg(feature = "blik")]
    #[test]
    fn duplicate_sample_readers_release_out_of_order_and_uncertain_drop_quarantines() {
        let buffer = Buffer::new(true);
        buffer.on_attach(false);
        let scene = buffer.lease_sampled();
        let older = scene.duplicate_reader();
        let newer = scene.duplicate_reader();
        buffer.on_detach(false);
        scene.complete(SyncFence::default());
        newer.complete(SyncFence::default());
        assert!(!buffer.is_released());
        older.complete(SyncFence::default());
        assert!(buffer.is_released());

        buffer.on_attach(false);
        let scene = buffer.lease_sampled();
        let failed = scene.duplicate_reader();
        buffer.on_detach(false);
        scene.complete(SyncFence::default());
        drop(failed);
        assert!(!buffer.is_released());
    }
    #[test]
    fn destination_requires_no_other_compositor_users_and_real_completion() {
        let buffer = Buffer::new(true);
        buffer.on_attach(false);
        assert!(buffer.try_lease_capture_write().is_none());
        buffer.on_detach(false);
        let sampled = buffer.lease_sampled();
        assert!(buffer.try_lease_capture_write().is_none());
        sampled.complete(SyncFence::default());
        buffer.on_scanout_acquired();
        assert!(buffer.try_lease_capture_write().is_none());
        buffer.on_scanout_released(SyncFence::default());
        buffer.on_copy_queued();
        assert!(buffer.try_lease_capture_write().is_none());
        buffer.on_copy_finished();
        let writer = buffer.try_lease_capture_write().unwrap();
        assert!(buffer.capture_write_active());
        assert!(buffer.try_lease_capture_write().is_none());
        writer.complete(SyncFence::default());
        assert!(!buffer.capture_write_active());
        let writer = buffer.try_lease_capture_write().unwrap();
        writer.complete(SyncFence::uncertain());
        assert!(buffer.capture_write_active());
        assert!(buffer.try_lease_capture_write().is_none());
    }
}
