// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Adapted lifetime assertions from the pinned tests/buffer_test.cpp,
// itself adapted from Chromium exo. Actual Surface/SHM uploads are pending.

use lawn_compositor::{compositor::buffer::Buffer, render::sync_fence::SyncFence};
use std::{cell::Cell, rc::Rc};

fn release_counter(buffer: &Buffer) -> Rc<Cell<usize>> {
    let releases = Rc::new(Cell::new(0));
    buffer.set_release_callback({
        let count = releases.clone();
        move || count.set(count.get() + 1)
    });
    releases
}

#[test]
fn a_new_buffer_owes_no_release_and_attach_does_not_release() {
    let buffer = Buffer::new(false);
    let releases = release_counter(&buffer);
    assert_eq!(buffer.attach_count(), 0);
    assert!(buffer.is_released());
    assert!(!buffer.contents_in_use());
    buffer.on_attach(false);
    assert_eq!(buffer.attach_count(), 1);
    assert!(buffer.contents_in_use());
    assert_eq!(releases.get(), 0);
}

#[test]
fn copied_contents_are_released_once_uploaded_and_retained_wait_for_detach() {
    let copied = Buffer::new(false);
    let retained = Buffer::new(true);
    let c = release_counter(&copied);
    let r = release_counter(&retained);
    for buffer in [&copied, &retained] {
        buffer.on_attach(false);
        buffer.on_contents_consumed(SyncFence::default());
    }
    assert_eq!(c.get(), 1);
    assert_eq!(r.get(), 0);
    assert_eq!(copied.attach_count(), 1);
    assert!(copied.is_released());
    copied.on_contents_consumed(SyncFence::default());
    assert_eq!(c.get(), 1);
    retained.on_detach(false);
    assert_eq!(r.get(), 1);
}

#[test]
fn recomitting_same_buffer_owes_another_release() {
    let buffer = Buffer::new(false);
    let releases = release_counter(&buffer);
    buffer.on_attach(false);
    buffer.on_contents_consumed(SyncFence::default());
    assert_eq!(releases.get(), 1);
    // Original Surface attaches again before detaching the old reference.
    buffer.on_attach(false);
    buffer.on_detach(false);
    assert_eq!(buffer.attach_count(), 1);
    assert!(!buffer.is_released());
    buffer.on_contents_consumed(SyncFence::default());
    assert_eq!(releases.get(), 2);
}

#[test]
fn shared_software_buffer_waits_for_every_pending_copy_or_detach() {
    let buffer = Buffer::new(false);
    let releases = release_counter(&buffer);
    buffer.on_attach(false);
    buffer.on_copy_queued();
    buffer.on_attach(false);
    buffer.on_copy_queued();
    buffer.on_contents_consumed(SyncFence::default());
    buffer.on_copy_finished();
    assert_eq!(releases.get(), 0);
    assert!(!buffer.is_released());
    buffer.on_contents_consumed(SyncFence::default());
    buffer.on_copy_finished();
    assert_eq!(releases.get(), 1);

    buffer.on_attach(false);
    buffer.on_detach(false);
    buffer.on_copy_queued();
    buffer.on_attach(false);
    buffer.on_detach(false);
    buffer.on_copy_queued();
    buffer.on_contents_consumed(SyncFence::default());
    buffer.on_copy_finished();
    assert_eq!(releases.get(), 1);
    // Supersession/detach finishes the other pending copy.
    buffer.on_detach(false);
    buffer.on_copy_finished();
    assert_eq!(releases.get(), 2);
}

#[test]
fn cached_subsurface_attachment_prevents_early_release() {
    let buffer = Buffer::new(false);
    let releases = release_counter(&buffer);
    buffer.on_attach(false);
    buffer.on_attach(true);
    buffer.on_contents_consumed(SyncFence::default());
    assert_eq!(releases.get(), 0);
    buffer.on_detach(true);
    assert_eq!(releases.get(), 1);
}

#[test]
fn fault_callback_is_one_shot() {
    let buffer = Buffer::new(false);
    let faults = Rc::new(Cell::new(0));
    buffer.set_fault_callback({
        let faults = faults.clone();
        move || faults.set(faults.get() + 1)
    });
    buffer.report_fault();
    buffer.report_fault();
    assert_eq!(faults.get(), 1);
}

#[test]
fn acquire_snapshot_is_not_retargeted_on_reattach() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let buffer = Buffer::new(true);
    let (a, mut a_peer) = UnixStream::pair().unwrap();
    let (b, _b_peer) = UnixStream::pair().unwrap();
    buffer.set_acquire_fence(SyncFence::new(a.into()));
    let first = buffer.acquire_fence();
    buffer.set_acquire_fence(SyncFence::new(b.into()));
    let second = buffer.acquire_fence();
    assert_ne!(first.get(), second.get());
    a_peer.write_all(&[1]).unwrap();
    assert!(first.is_signaled());
    assert!(!second.is_signaled());
}
