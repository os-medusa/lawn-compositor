// SPDX-FileCopyrightText: 2015 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Source: tests/sync_fence_test.cpp at Medusa's pinned Cutefish revision.
// Socketpairs stand in for the original pollable pipe fixture, not sync_files.

use lawn_compositor::{
    compositor::buffer::{Buffer, BufferRelease, TimelineId},
    render::sync_fence::SyncFence,
};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::Mutex,
};

static LOCK: Mutex<()> = Mutex::new(());

struct FakeFence {
    writer: UnixStream,
    fence: Option<SyncFence>,
}
impl FakeFence {
    fn new() -> Self {
        let (reader, writer) = UnixStream::pair().unwrap();
        Self {
            writer,
            fence: Some(SyncFence::new(reader.into())),
        }
    }
    fn take(&mut self) -> SyncFence {
        self.fence.take().unwrap()
    }
    fn signal(&mut self) {
        self.writer.write_all(&[1]).unwrap();
    }
}

#[derive(Default)]
struct RecordingRelease {
    signals: Cell<usize>,
    received: RefCell<Vec<SyncFence>>,
    timeline: Option<TimelineId>,
    point: u64,
}
impl BufferRelease for RecordingRelease {
    fn signal(&self, fence: SyncFence) {
        self.signals.set(self.signals.get() + 1);
        self.received.borrow_mut().push(fence);
    }
    fn timeline(&self) -> Option<TimelineId> {
        self.timeline
    }
    fn timeline_point(&self) -> u64 {
        self.point
    }
}

#[test]
fn an_invalid_fence_is_already_signalled_and_duplicates_as_invalid() {
    let _guard = LOCK.lock().unwrap();
    let fence = SyncFence::default();
    assert!(!fence.is_valid());
    assert!(fence.is_signaled());
    assert!(fence.wait(0));
    assert!(!fence.duplicate().is_valid());
    assert!(fence.signal_time_ns().is_none());
}

#[test]
fn pending_fence_and_duplicate_share_signal_but_not_fd() {
    let _guard = LOCK.lock().unwrap();
    let mut source = FakeFence::new();
    let fence = source.take();
    let copy = fence.duplicate();
    assert!(fence.is_valid());
    assert!(copy.is_valid());
    assert_ne!(copy.get(), fence.get());
    assert!(!fence.is_signaled());
    assert!(!copy.is_signaled());
    assert!(fence.signal_time_ns().is_none());
    source.signal();
    assert!(fence.is_signaled());
    assert!(copy.is_signaled());
    // A pollable socket is still not a sync_file.
    assert!(fence.signal_time_ns().is_none());
}

#[test]
fn merging_nothing_or_one_fence_keeps_original_semantics() {
    let _guard = LOCK.lock().unwrap();
    assert!(!SyncFence::merge(vec![SyncFence::default(), SyncFence::default()]).is_valid());
    let mut source = FakeFence::new();
    let merged = SyncFence::merge(vec![SyncFence::default(), source.take()]);
    assert!(merged.is_valid());
    assert!(!merged.is_signaled());
    source.signal();
    assert!(merged.is_signaled());
}

#[test]
fn native_merge_ioctl_fallback_keeps_first_pending_fence() {
    let _guard = LOCK.lock().unwrap();
    let mut first = FakeFence::new();
    let mut second = FakeFence::new();
    second.signal();
    // Socket descriptors do not implement SYNC_IOC_MERGE. Exercise the
    // source's wait fallback on the already-signalled second descriptor.
    let merged = SyncFence::merge(vec![first.take(), second.take()]);
    assert!(!merged.is_signaled());
    first.signal();
    assert!(merged.is_signaled());
}

#[test]
fn the_acquire_fence_travels_with_the_buffer() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let mut source = FakeFence::new();
    assert!(!buffer.acquire_fence().is_valid());
    buffer.set_acquire_fence(source.take());
    assert!(buffer.acquire_fence().is_valid());
    assert!(!buffer.acquire_fence().is_signaled());
    source.signal();
    assert!(buffer.acquire_fence().is_signaled());
}

#[test]
fn release_points_signalled_when_released_and_reset_acquire_fence() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let release = Rc::new(RecordingRelease::default());
    let mut acquire = FakeFence::new();
    buffer.set_acquire_fence(acquire.take());
    buffer.add_release(release.clone());
    buffer.on_attach(false);
    assert_eq!(release.signals.get(), 0);
    buffer.on_detach(false);
    assert_eq!(release.signals.get(), 1);
    assert_eq!(buffer.pending_release_count(), 0);
    assert!(!buffer.acquire_fence().is_valid());
}

#[test]
fn release_is_never_dropped_when_last_buffer_reference_goes_away() {
    let _guard = LOCK.lock().unwrap();
    let release = Rc::new(RecordingRelease::default());
    {
        let buffer = Buffer::new(true);
        buffer.add_release(release.clone());
        buffer.on_attach(false);
        let clone = buffer.clone();
        drop(buffer);
        assert_eq!(release.signals.get(), 0);
        drop(clone);
    }
    assert_eq!(release.signals.get(), 1);
    assert!(!release.received.borrow()[0].is_valid());
}

#[test]
fn a_buffer_on_a_plane_is_not_released_until_scanout_completion() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let release = Rc::new(RecordingRelease::default());
    buffer.add_release(release.clone());
    buffer.on_attach(false);
    buffer.on_scanout_acquired();
    buffer.on_detach(false);
    assert_eq!(release.signals.get(), 0);
    assert!(!buffer.is_released());
    let mut completion = FakeFence::new();
    buffer.on_scanout_released(completion.take());
    assert_eq!(release.signals.get(), 1);
    assert!(buffer.is_released());
    assert!(release.received.borrow()[0].is_valid());
    assert!(!release.received.borrow()[0].is_signaled());
    completion.signal();
    assert!(release.received.borrow()[0].is_signaled());
}

#[test]
fn buffer_kept_on_plane_does_not_collect_signalled_fds_per_flip() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    buffer.on_attach(false);
    buffer.on_scanout_acquired();
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let before = count();
    for _ in 0..64 {
        buffer.on_scanout_acquired();
        let mut out = FakeFence::new();
        out.signal();
        buffer.on_scanout_released(out.take());
    }
    assert_eq!(count(), before);
}

#[test]
fn pending_out_fence_outlives_signalled_ones() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let release = Rc::new(RecordingRelease::default());
    buffer.add_release(release.clone());
    let mut pending = FakeFence::new();
    buffer.on_attach(false);
    buffer.on_scanout_acquired();
    buffer.on_scanout_acquired();
    buffer.on_scanout_released(pending.take());
    buffer.on_scanout_acquired();
    let mut landed = FakeFence::new();
    landed.signal();
    buffer.on_scanout_released(landed.take());
    buffer.on_detach(false);
    buffer.on_scanout_released(SyncFence::default());
    assert_eq!(release.signals.get(), 1);
    assert!(!release.received.borrow()[0].is_signaled());
    pending.signal();
    assert!(release.received.borrow()[0].is_signaled());
}

#[test]
fn buffer_on_several_planes_and_two_surfaces_waits_for_all() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let first = Rc::new(RecordingRelease::default());
    let second = Rc::new(RecordingRelease::default());
    buffer.add_release(first.clone());
    buffer.add_release(second.clone());
    buffer.on_attach(false);
    buffer.on_attach(false);
    buffer.on_scanout_acquired();
    buffer.on_scanout_acquired();
    buffer.on_detach(false);
    buffer.on_detach(false);
    buffer.on_scanout_released(SyncFence::default());
    assert_eq!(first.signals.get(), 0);
    buffer.on_scanout_released(SyncFence::default());
    assert_eq!(first.signals.get(), 1);
    assert_eq!(second.signals.get(), 1);
}

#[test]
fn newer_release_point_on_same_timeline_signals_superseded_one() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(true);
    let timeline = TimelineId::new(7);
    let old = Rc::new(RecordingRelease {
        timeline: Some(timeline),
        point: 2,
        ..Default::default()
    });
    let next = Rc::new(RecordingRelease {
        timeline: Some(timeline),
        point: 3,
        ..Default::default()
    });
    buffer.add_release(old.clone());
    buffer.add_release(next.clone());
    assert_eq!(old.signals.get(), 1);
    assert_eq!(next.signals.get(), 0);
    assert_eq!(buffer.pending_release_count(), 1);
    buffer.on_attach(false);
    buffer.on_detach(false);
    assert_eq!(old.signals.get(), 1);
    assert_eq!(next.signals.get(), 1);
}

#[test]
fn explicit_release_is_signalled_before_wl_buffer_release_callback() {
    let _guard = LOCK.lock().unwrap();
    let buffer = Buffer::new(false);
    let release = Rc::new(RecordingRelease::default());
    let called = Rc::new(Cell::new(false));
    buffer.add_release(release.clone());
    buffer.set_release_callback({
        let release = release.clone();
        let called = called.clone();
        move || {
            assert_eq!(release.signals.get(), 1);
            called.set(true);
        }
    });
    buffer.on_attach(false);
    buffer.on_contents_consumed(SyncFence::default());
    assert!(called.get());
}

#[test]
fn signalling_a_release_can_reenter_buffer_without_losing_new_release() {
    let _guard = LOCK.lock().unwrap();
    struct Reenter {
        buffer: Buffer,
        follow: Rc<RecordingRelease>,
        calls: Cell<usize>,
    }
    impl BufferRelease for Reenter {
        fn signal(&self, _: SyncFence) {
            self.calls.set(self.calls.get() + 1);
            self.buffer.add_release(self.follow.clone());
        }
    }
    let buffer = Buffer::new(true);
    let follow = Rc::new(RecordingRelease::default());
    let reenter = Rc::new(Reenter {
        buffer: buffer.clone(),
        follow: follow.clone(),
        calls: Cell::new(0),
    });
    buffer.add_release(reenter.clone());
    buffer.on_attach(false);
    buffer.on_detach(false);
    assert_eq!(reenter.calls.get(), 1);
    assert_eq!(follow.signals.get(), 0);
    assert_eq!(buffer.pending_release_count(), 1);
    buffer.on_attach(false);
    buffer.on_detach(false);
    assert_eq!(follow.signals.get(), 1);
}
