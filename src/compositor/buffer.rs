// SPDX-FileCopyrightText: 2015 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Upstream: chromium/src/components/exo/buffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original Buffer lifetime/release and ShmBuffer. DMA-BUF storage,
//! texture and scanout accessors are ported separately.
//! Buffer clones share state like std::shared_ptr<Buffer> in Cutefish.

use super::shm_pool::ShmPool;
use crate::render::{sync_fence::SyncFence, texture::PixelFormat};
use lawn_toolkit::base::geometry::Size;
use std::{
    cell::{Ref, RefCell},
    rc::Rc,
};

/// Identity of a client release timeline, replacing the source's opaque pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimelineId(u64);

impl TimelineId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }
}

/// Must be signalled exactly once on every path; an invalid fence is finished.
pub trait BufferRelease {
    fn signal(&self, fence: SyncFence);

    fn timeline(&self) -> Option<TimelineId> {
        None
    }

    fn timeline_point(&self) -> u64 {
        0
    }
}

struct State {
    release_callback: Option<Rc<dyn Fn()>>,
    fault_callback: Option<Rc<dyn Fn()>>,
    acquire_fence: SyncFence,
    releases: Vec<Rc<dyn BufferRelease>>,
    consumed_fence: SyncFence,
    scanout_count: u32,
    attach_count: u32,
    cached_attach_count: u32,
    pending_copies: u32,
    contents_in_use: bool,
    released: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            release_callback: None,
            fault_callback: None,
            acquire_fence: SyncFence::default(),
            releases: Vec::new(),
            consumed_fence: SyncFence::default(),
            scanout_count: 0,
            attach_count: 0,
            cached_attach_count: 0,
            pending_copies: 0,
            contents_in_use: false,
            released: true,
        }
    }
}

struct Inner {
    retains_client_storage: bool,
    state: RefCell<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // A buffer destroyed mid-frame still owes its explicit releases.
        for release in std::mem::take(&mut self.state.get_mut().releases) {
            release.signal(SyncFence::default());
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
            }),
        }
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
        state.attach_count += 1;
        if cached {
            state.cached_attach_count += 1;
        }
        state.contents_in_use = true;
        state.released = false;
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

    pub fn acquire_fence(&self) -> Ref<'_, SyncFence> {
        Ref::map(self.inner.state.borrow(), |state| &state.acquire_fence)
    }

    pub fn set_acquire_fence(&self, fence: SyncFence) {
        self.inner.state.borrow_mut().acquire_fence = fence;
    }

    pub fn add_release(&self, release: Rc<dyn BufferRelease>) {
        if let Some(timeline) = release.timeline() {
            let mut superseded = Vec::new();
            {
                let mut state = self.inner.state.borrow_mut();
                let mut i = 0;
                while i < state.releases.len() {
                    if state.releases[i].timeline() == Some(timeline)
                        && state.releases[i].timeline_point() <= release.timeline_point()
                    {
                        superseded.push(state.releases.remove(i));
                    } else {
                        i += 1;
                    }
                }
            }
            // Release may re-enter; never hold a mutable state borrow while
            // invoking the external callback.
            for old in superseded {
                old.signal(SyncFence::default());
            }
        }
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
        self.inner.state.borrow().released
    }

    fn signal_releases(&self, fence: &SyncFence) {
        // Move first: signalling may destroy client objects and re-enter.
        let releases = std::mem::take(&mut self.inner.state.borrow_mut().releases);
        for release in releases {
            release.signal(fence.duplicate());
        }
    }

    fn add_consumed_fence(&self, fence: SyncFence) {
        if fence.is_signaled() {
            return;
        }
        let mut state = self.inner.state.borrow_mut();
        let mut fences = Vec::with_capacity(2);
        if !state.consumed_fence.is_signaled() {
            fences.push(std::mem::take(&mut state.consumed_fence));
        }
        fences.push(fence);
        state.consumed_fence = SyncFence::merge(fences);
    }

    fn maybe_release(&self) {
        let completion = {
            let mut state = self.inner.state.borrow_mut();
            if state.released
                || state.contents_in_use
                || state.cached_attach_count != 0
                || state.scanout_count != 0
                || state.pending_copies != 0
            {
                return;
            }
            if state.attach_count > 0 && self.retains_client_storage() {
                return;
            }
            state.released = true;
            std::mem::take(&mut state.consumed_fence)
        };

        // Explicit sync first: a client using it may never look at wl_buffer.release.
        self.signal_releases(&completion);
        let callback = {
            let mut state = self.inner.state.borrow_mut();
            state.acquire_fence.reset();
            state.release_callback.clone()
        };
        if let Some(callback) = callback {
            callback();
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
