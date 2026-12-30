// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Adapted from the original tests/commit_readiness_test.cpp.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    core::{client_work::ClientWorkScope, main_loop::MainLoop},
    render::{sync_fence::SyncFence, texture::PixelFormat},
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::{cell::Cell, io::Write, os::unix::net::UnixStream, rc::Rc};

#[allow(unsafe_code)]
fn buffer() -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"fence-watch-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(4096).unwrap();
    let pool = ShmPool::create(file.into(), 4096).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(16, 16), 0, 64, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
fn attach(t: &mut SurfaceHierarchy, id: SurfaceId, b: &Rc<dyn SurfaceBuffer>) {
    t.surface_mut(id).unwrap().attach(Some(b), Point::default());
}
fn fenced(t: &mut SurfaceHierarchy, id: SurfaceId, b: &Rc<dyn SurfaceBuffer>) -> UnixStream {
    let (reader, writer) = UnixStream::pair().unwrap();
    attach(t, id, b);
    t.surface_mut(id)
        .unwrap()
        .set_acquire_fence(SyncFence::new(reader.into()));
    t.commit(id);
    writer
}

#[test]
fn desynchronized_child_progresses_while_epoll_wake_later_applies_held_parent() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (p, c, mut w) = dispatcher
        .mutate(|t| {
            let p = t.create_surface();
            let c = t.create_surface();
            let sub = t.create_subsurface(c, p).unwrap();
            t.set_commit_behavior(sub, false);
            let w = fenced(t, p, &b);
            attach(t, c, &b);
            t.commit(c);
            (p, c, w)
        })
        .unwrap();
    assert_eq!(dispatcher.watch_count(), 1);
    dispatcher.read(|t| {
        assert!(!t.surface(p).unwrap().has_contents());
        assert!(t.surface(c).unwrap().has_contents());
        assert!(!t.is_mapped(c));
    });
    main.event_loop().dispatch().unwrap();
    w.write_all(&[1]).unwrap();
    main.event_loop().dispatch().unwrap();
    dispatcher.read(|t| {
        assert!(t.surface(p).unwrap().has_contents());
        assert!(t.surface(c).unwrap().has_contents());
        assert_eq!(t.held_commit_count(c), 0);
    });
    assert_eq!(dispatcher.watch_count(), 0);
    assert!(dispatcher.take_error().is_none());
}

#[test]
fn newer_signalled_fence_unwatches_while_older_blocks_without_busy_loop() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let a = buffer();
    let b = buffer();
    let (s, mut first, mut second) = dispatcher
        .mutate(|t| {
            let s = t.create_surface();
            (s, fenced(t, s, &a), fenced(t, s, &b))
        })
        .unwrap();
    assert_eq!(dispatcher.watch_count(), 2);
    main.event_loop().dispatch().unwrap();
    second.write_all(&[1]).unwrap();
    main.event_loop().dispatch().unwrap();
    assert_eq!(dispatcher.watch_count(), 1);
    for _ in 0..4 {
        main.event_loop().dispatch().unwrap();
    }
    assert_eq!(dispatcher.watch_count(), 1);
    dispatcher.read(|t| assert_eq!(t.held_commit_count(s), 2));
    first.write_all(&[1]).unwrap();
    main.event_loop().dispatch().unwrap();
    dispatcher.read(|t| {
        assert_eq!(t.held_commit_count(s), 0);
        assert!(Rc::ptr_eq(&t.surface(s).unwrap().buffer().unwrap(), &b));
    });
    assert_eq!(dispatcher.watch_count(), 0);
}

#[test]
fn removal_posts_unblock_to_native_loop_and_other_root_remains_blocked() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (parent, child, role, _writer) = dispatcher
        .mutate(|t| {
            let parent = t.create_surface();
            let child = t.create_surface();
            let role = t.create_subsurface(child, parent).unwrap();
            let writer = fenced(t, parent, &b);
            attach(t, child, &b);
            t.commit(child);
            (parent, child, role, writer)
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    dispatcher.mutate(|t| t.destroy_subsurface(role)).unwrap();
    assert!(!dispatcher.read(|t| t.surface(child).unwrap().has_contents()));
    main.event_loop().dispatch().unwrap();
    assert!(dispatcher.read(|t| t.surface(child).unwrap().has_contents()));
    assert_eq!(dispatcher.read(|t| t.held_commit_count(parent)), 1);
    assert_eq!(dispatcher.watch_count(), 1);
}

#[test]
fn destroying_held_surface_removes_watch_and_cancels_once() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let cancelled = Rc::new(Cell::new(0));
    let cb = cancelled.clone();
    let (s, mut w) = dispatcher
        .mutate(|t| {
            let s = t.create_surface();
            t.surface_mut(s)
                .unwrap()
                .request_frame_callback(move |time| {
                    assert!(time.is_none());
                    cb.set(cb.get() + 1);
                });
            (s, fenced(t, s, &b))
        })
        .unwrap();
    assert_eq!(dispatcher.watch_count(), 1);
    dispatcher.mutate(|t| t.destroy_surface(s)).unwrap();
    assert_eq!(dispatcher.watch_count(), 0);
    assert_eq!(cancelled.get(), 1);
    assert_eq!(b.buffer().attach_count(), 0);
    let _ = w.write_all(&[1]);
    main.event_loop().dispatch().unwrap();
    assert_eq!(cancelled.get(), 1);
}

#[test]
fn fence_callback_scopes_client_work_when_superseding_buffer() {
    let main_loop = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main_loop.event_loop().clone());
    let a = buffer();
    let b = buffer();
    let released = Rc::new(Cell::new(false));
    let r = released.clone();
    a.buffer().set_release_callback(move || {
        assert!(ClientWorkScope::active());
        r.set(true);
    });
    let (_s, mut w) = dispatcher
        .mutate(|t| {
            let s = t.create_surface();
            attach(t, s, &a);
            t.commit(s);
            (s, fenced(t, s, &b))
        })
        .unwrap();
    assert!(!released.get());
    main_loop.event_loop().dispatch().unwrap();
    w.write_all(&[1]).unwrap();
    main_loop.event_loop().dispatch().unwrap();
    assert!(released.get());
    assert!(!ClientWorkScope::active());
}

#[test]
fn fence_signalled_between_commit_and_watch_registration_is_not_lost() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (_writer, s) = dispatcher
        .mutate(|t| {
            let s = t.create_surface();
            let mut writer = fenced(t, s, &b);
            assert!(!t.surface(s).unwrap().has_contents());
            writer.write_all(&[1]).unwrap();
            (writer, s)
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    assert!(dispatcher.read(|t| t.surface(s).unwrap().has_contents()));
    assert_eq!(dispatcher.watch_count(), 0);
}

#[test]
fn multi_fence_waits_for_every_dependency_and_registers_every_fd() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (reader_a, mut writer_a) = UnixStream::pair().unwrap();
    let (reader_b, mut writer_b) = UnixStream::pair().unwrap();
    let id = dispatcher
        .mutate(|t| {
            let id = t.create_surface();
            attach(t, id, &b);
            t.surface_mut(id)
                .unwrap()
                .set_acquire_fence(SyncFence::merge(vec![
                    SyncFence::new(reader_a.into()),
                    SyncFence::new(reader_b.into()),
                ]));
            t.commit(id);
            id
        })
        .unwrap();
    assert_eq!(dispatcher.watch_count(), 2);
    writer_a.write_all(&[1]).unwrap();
    main.event_loop().dispatch().unwrap();
    assert!(!dispatcher.read(|t| t.surface(id).unwrap().has_contents()));
    assert_eq!(dispatcher.watch_count(), 1);
    writer_b.write_all(&[1]).unwrap();
    main.event_loop().dispatch().unwrap();
    assert!(dispatcher.read(|t| t.surface(id).unwrap().has_contents()));
    assert_eq!(dispatcher.watch_count(), 0);
}

#[test]
fn errored_pending_fence_does_not_apply_content_or_block_next_commit() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let a = buffer();
    let b = buffer();
    let (id, writer) = dispatcher
        .mutate(|t| {
            let id = t.create_surface();
            let writer = fenced(t, id, &a);
            attach(t, id, &b);
            t.commit(id);
            (id, writer)
        })
        .unwrap();
    assert!(!dispatcher.read(|t| t.surface(id).unwrap().has_contents()));
    drop(writer); // strict HUP failure, never positive completion
    main.event_loop().dispatch().unwrap();
    dispatcher.read(|t| {
        assert_eq!(t.held_commit_count(id), 0);
        assert!(Rc::ptr_eq(&t.surface(id).unwrap().buffer().unwrap(), &b));
    });
    assert_eq!(a.buffer().attach_count(), 0);
    assert_eq!(dispatcher.watch_count(), 0);
}

// Dedicated native event loop, without timers, fence FDs, or other event sources.
fn native_work_pending(main: &MainLoop) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let fd = main.event_loop().fd();
    let mut watch = [PollFd::new(&fd, PollFlags::IN)];
    poll(
        &mut watch,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    )
    .unwrap()
        != 0
}

#[test]
fn prepared_synchronized_child_does_not_post_a_sweep_for_unrelated_edits() {
    let main = MainLoop::new().unwrap();
    let d = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (p, c, u) = d
        .mutate(|t| {
            let p = t.create_surface();
            let c = t.create_surface();
            let u = t.create_surface();
            t.create_subsurface(c, p).unwrap();
            attach(t, c, &b);
            t.commit(c);
            attach(t, p, &b);
            t.commit(p);
            assert!(t.is_mapped(c));
            t.surface_mut(c).unwrap().set_buffer_scale(2);
            t.commit(c);
            (p, c, u)
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    assert_eq!(d.watch_count(), 0);
    for scale in [2, 1, 2] {
        d.mutate(|t| t.surface_mut(u).unwrap().set_buffer_scale(scale))
            .unwrap();
        assert!(
            !native_work_pending(&main),
            "an unclaimed, already prepared sync update waits for its parent, not the event loop"
        );
    }
    d.read(|t| assert_eq!(t.surface(c).unwrap().mapping().buffer_scale, 1));
    d.mutate(|t| t.commit(p)).unwrap();
    d.read(|t| assert_eq!(t.surface(c).unwrap().mapping().buffer_scale, 2));
}

#[test]
fn deferred_role_destruction_wakes_a_prepared_child_without_any_fence() {
    let main = MainLoop::new().unwrap();
    let d = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (c, role) = d
        .mutate(|t| {
            let p = t.create_surface();
            let c = t.create_surface();
            let role = t.create_subsurface(c, p).unwrap();
            attach(t, c, &b);
            t.commit(c);
            (c, role)
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    assert_eq!(d.watch_count(), 0);
    // Use the deferred-edit entry point without an outer borrow: the edit
    // completes now, so the only posted task can be its advance.
    d.mutate_when_idle(move |t| t.destroy_subsurface(role));
    d.read(|t| assert!(!t.surface(c).unwrap().has_contents()));
    assert!(native_work_pending(&main));
    main.event_loop().dispatch().unwrap();
    d.read(|t| assert!(t.surface(c).unwrap().has_contents()));
    assert!(!native_work_pending(&main));
}

#[test]
fn nested_fence_dispatch_sleeps_until_the_outer_read_releases_the_hierarchy() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (surface, mut writer) = dispatcher
        .mutate(|tree| {
            let surface = tree.create_surface();
            (surface, fenced(tree, surface, &b))
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();

    dispatcher.read(|tree| {
        writer.write_all(&[1]).unwrap();
        main.event_loop().dispatch().unwrap();
        assert_eq!(dispatcher.watch_count(), 0);
        assert!(!tree.surface(surface).unwrap().has_contents());
        assert!(
            !native_work_pending(&main),
            "retry spins under the outer borrow"
        );
    });

    assert!(native_work_pending(&main));
    main.event_loop().dispatch().unwrap();
    assert!(dispatcher.read(|tree| tree.surface(surface).unwrap().has_contents()));
    assert!(!native_work_pending(&main));
}
