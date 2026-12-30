// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/sub_surface_unittest.cc (SetPosition,
//           PlaceAbove, PlaceBelow, SetCommitBehavior), surface_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SubSurfaceId, SurfaceHierarchy, SurfaceId},
        surface::{SurfaceBuffer, TextureUpdate},
    },
    render::{sync_fence::SyncFence, texture::PixelFormat},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
};

#[allow(unsafe_code)]
fn buffer(w: i32, h: i32) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"subsurface-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let f = unsafe { File::from_raw_fd(fd) };
    f.set_len((w * h * 4) as u64).unwrap();
    let pool = ShmPool::create(f.into(), w * h * 4).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(w, h), 0, w * 4, PixelFormat::Bgrx8888)
            .unwrap(),
    )
}

struct Fixture {
    t: SurfaceHierarchy,
    parent: SurfaceId,
    child: SurfaceId,
    sibling: SurfaceId,
    sub: SubSurfaceId,
    other: SubSurfaceId,
    a: Rc<dyn SurfaceBuffer>,
    b: Rc<dyn SurfaceBuffer>,
}
impl Fixture {
    fn new() -> Self {
        let mut t = SurfaceHierarchy::default();
        let parent = t.create_surface();
        let child = t.create_surface();
        let sibling = t.create_surface();
        let sub = t.create_subsurface(child, parent).unwrap();
        let other = t.create_subsurface(sibling, parent).unwrap();
        Self {
            t,
            parent,
            child,
            sibling,
            sub,
            other,
            a: buffer(16, 16),
            b: buffer(32, 32),
        }
    }
    fn map(&mut self) {
        for s in [self.child, self.sibling, self.parent] {
            self.t
                .surface_mut(s)
                .unwrap()
                .attach(Some(&self.a), Point::default());
            self.t.commit(s);
        }
        for s in [self.child, self.sibling, self.parent] {
            consume(&mut self.t, s);
        }
    }
    fn order(&self) -> Vec<SurfaceId> {
        self.t
            .sub_surface_stack(self.parent)
            .unwrap()
            .iter()
            .map(|e| e.surface)
            .collect()
    }
}

fn consume(t: &mut SurfaceHierarchy, s: SurfaceId) {
    if let TextureUpdate::Upload(upload) = t.surface_mut(s).unwrap().begin_texture_update() {
        assert_eq!(
            upload.buffer().with_pixel_access(&mut |_, _| {}),
            Some(true)
        );
        upload
            .buffer()
            .buffer()
            .on_contents_consumed(SyncFence::default());
    }
}
fn attach(t: &mut SurfaceHierarchy, id: SurfaceId, b: &Rc<dyn SurfaceBuffer>) {
    t.surface_mut(id).unwrap().attach(Some(b), Point::default());
}
fn equals(t: &SurfaceHierarchy, id: SurfaceId, b: &Rc<dyn SurfaceBuffer>) -> bool {
    t.surface(id)
        .unwrap()
        .buffer()
        .is_some_and(|value| Rc::ptr_eq(&value, b))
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
fn synchronized_commit_remains_cached_and_parent_applies_it() {
    let mut f = Fixture::new();
    f.map();
    attach(&mut f.t, f.child, &f.b);
    let s = f.t.surface_mut(f.child).unwrap();
    s.set_buffer_scale(2);
    s.damage(Rect::new(1, 2, 3, 4));
    f.t.commit(f.child);
    assert!(equals(&f.t, f.child, &f.a));
    assert_eq!(f.t.surface(f.child).unwrap().mapping().buffer_scale, 1);
    assert!(f.t.surface(f.child).unwrap().damage_region().is_empty());
    assert!(matches!(
        f.t.surface_mut(f.child).unwrap().begin_texture_update(),
        TextureUpdate::Unchanged
    ));
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.surface(f.child).unwrap().mapping().buffer_scale, 2);
    assert!(
        f.t.surface(f.child)
            .unwrap()
            .damage_region()
            .intersects_rect(Rect::new(0, 0, 16, 16))
    );
    consume(&mut f.t, f.child);
    f.t.surface_mut(f.child)
        .unwrap()
        .damage(Rect::new(1, 2, 3, 4));
    f.t.commit(f.child);
    assert!(f.t.surface(f.child).unwrap().damage_region().is_empty());
    f.t.commit(f.parent);
    assert_eq!(
        f.t.surface(f.child).unwrap().damage_region(),
        Region::from(Rect::new(1, 2, 3, 4))
    );
}

#[test]
fn parent_cannot_apply_uncommitted_pending_state() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.b);
    f.t.surface_mut(f.child).unwrap().set_buffer_scale(2);
    f.t.commit(f.parent);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    assert_eq!(f.t.surface(f.child).unwrap().mapping().buffer_scale, 1);
}

#[test]
fn desynchronized_growth_reaches_parent_hit_region() {
    let mut f = Fixture::new();
    f.map();
    f.t.set_commit_behavior(f.sub, false);
    f.t.set_position(f.sub, Point::new(8, 8));
    f.t.commit(f.parent);
    assert!(
        !f.t.hit_test_region(f.parent)
            .unwrap()
            .contains(Point::new(30, 30))
    );
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert!(
        f.t.hit_test_region(f.parent)
            .unwrap()
            .contains(Point::new(30, 30))
    );
}

#[test]
fn inherited_synchronization_and_sync_to_desync() {
    let mut f = Fixture::new();
    let grandchild = f.t.create_surface();
    let grand = f.t.create_subsurface(grandchild, f.child).unwrap();
    f.t.set_commit_behavior(grand, false);
    assert!(f.t.is_synchronized(grandchild));
    attach(&mut f.t, grandchild, &f.b);
    f.t.commit(grandchild);
    f.t.commit(f.child);
    assert!(!f.t.surface(grandchild).unwrap().has_contents());
    f.t.set_commit_behavior(grand, false);
    assert!(!f.t.surface(grandchild).unwrap().has_contents());
    f.t.set_commit_behavior(f.sub, false);
    assert!(!f.t.is_synchronized(grandchild));
    assert!(equals(&f.t, grandchild, &f.b));
    f.t.set_commit_behavior(f.sub, true);
    attach(&mut f.t, grandchild, &f.a);
    f.t.commit(grandchild);
    assert!(equals(&f.t, grandchild, &f.b));
    f.t.commit(f.parent);
    // Wayland 1.25 CU closure has no edge across the empty C queue.
    assert!(equals(&f.t, grandchild, &f.b));
    f.t.commit(f.child);
    assert!(equals(&f.t, grandchild, &f.b));
    f.t.commit(f.parent);
    assert!(equals(&f.t, grandchild, &f.a));
}

#[test]
fn desync_flushes_cache_but_not_pending() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    attach(&mut f.t, f.child, &f.b);
    f.t.set_commit_behavior(f.sub, false);
    assert!(equals(&f.t, f.child, &f.a));
    f.t.commit(f.child);
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn position_is_parent_commit_state_and_role_recreation_resets() {
    let mut f = Fixture::new();
    f.t.set_position(f.sub, Point::new(10, 10));
    f.t.commit(f.child);
    assert_eq!(f.t.position(f.child), Some(Point::default()));
    f.t.commit(f.parent);
    assert_eq!(f.t.position(f.child), Some(Point::new(10, 10)));
    f.t.set_commit_behavior(f.sub, false);
    f.t.set_position(f.sub, Point::new(20, 20));
    f.t.commit(f.child);
    assert_eq!(f.t.position(f.child), Some(Point::new(10, 10)));
    f.t.commit(f.parent);
    assert_eq!(f.t.position(f.child), Some(Point::new(20, 20)));
    assert!(f.t.moved_ahead_of_content(f.child));
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    assert!(!f.t.moved_ahead_of_content(f.child));
    f.t.destroy_subsurface(f.sub);
    f.sub = f.t.create_subsurface(f.child, f.parent).unwrap();
    f.t.commit(f.parent);
    assert_eq!(f.t.position(f.child), Some(Point::default()));
}

#[test]
fn cached_parent_layout_does_not_read_later_pending_position() {
    let mut f = Fixture::new();
    let root = f.t.create_surface();
    let _parent_sub = f.t.create_subsurface(f.parent, root).unwrap();
    f.t.set_position(f.sub, Point::new(10, 10));
    f.t.commit(f.parent);
    f.t.set_position(f.sub, Point::new(20, 20));
    f.t.commit(root);
    assert_eq!(f.t.position(f.child), Some(Point::new(10, 10)));
    f.t.commit(f.parent);
    f.t.commit(root);
    assert_eq!(f.t.position(f.child), Some(Point::new(20, 20)));
}

#[test]
fn parent_sentinel_and_sibling_stacking_are_pending_until_parent_commit() {
    let mut f = Fixture::new();
    f.map();
    assert!(f.t.place_above(f.other, f.parent));
    assert_eq!(f.order(), vec![f.parent, f.child, f.sibling]);
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.parent, f.sibling, f.child]);
    assert!(f.t.place_below(f.sub, f.parent));
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.child, f.parent, f.sibling]);
    assert!(f.t.place_above(f.sub, f.parent));
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.parent, f.child, f.sibling]);
    assert!(f.t.place_above(f.sub, f.sibling));
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.parent, f.sibling, f.child]);
    assert!(f.t.place_above(f.sub, f.sibling));
    f.t.commit(f.parent);
    assert_eq!(f.order().len(), 3);
    assert!(f.t.place_below(f.other, f.child));
    assert!(f.t.place_below(f.sub, f.parent));
    assert!(f.t.place_below(f.other, f.child));
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.sibling, f.child, f.parent]);
}

#[test]
fn destruction_orphans_role_and_unmaps_descendants() {
    let mut f = Fixture::new();
    f.map();
    let grandchild = f.t.create_surface();
    let _grand = f.t.create_subsurface(grandchild, f.child).unwrap();
    attach(&mut f.t, grandchild, &f.a);
    f.t.commit(grandchild);
    f.t.commit(f.child);
    f.t.commit(f.parent);
    assert!(f.t.effectively_visible(grandchild));
    f.t.destroy_surface(f.parent);
    assert_eq!(f.t.role_parent(f.sub), None);
    assert!(!f.t.is_mapped(f.child));
    assert!(!f.t.effectively_visible(grandchild));
    f.t.set_position(f.sub, Point::new(2, 3));
    f.t.set_commit_behavior(f.sub, false);
    f.t.commit(f.child);
    assert!(!f.t.effectively_visible(f.child));
    f.t.destroy_surface(f.child);
    assert_eq!(f.t.role_surface(f.sub), None);
    f.t.destroy_subsurface(f.sub);
}

#[test]
fn role_destruction_immediately_unmaps_and_can_be_recreated() {
    let mut f = Fixture::new();
    f.map();
    f.t.destroy_subsurface(f.sub);
    assert!(!f.t.is_mapped(f.child));
    assert_eq!(f.order(), vec![f.parent, f.sibling]);
    f.sub = f.t.create_subsurface(f.child, f.parent).unwrap();
    f.t.commit(f.parent);
    assert!(f.t.is_mapped(f.child));
    assert_eq!(f.order().len(), 3);
    f.t.destroy_surface(f.child);
    assert_eq!(f.t.role_surface(f.sub), None);
    f.t.set_commit_behavior(f.sub, false);
    f.t.set_position(f.sub, Point::new(3, 4));
    f.t.commit(f.parent);
    assert_eq!(f.order().len(), 2);
}

#[test]
fn invalid_relationships_and_other_roles() {
    let mut f = Fixture::new();
    assert!(f.t.create_subsurface(f.parent, f.parent).is_none());
    assert!(f.t.create_subsurface(f.parent, f.child).is_none());
    assert!(f.t.create_subsurface(f.child, f.sibling).is_none());
    let unrelated = f.t.create_surface();
    assert!(!f.t.place_above(f.sub, unrelated));
    assert!(!f.t.place_below(f.sub, unrelated));
    assert!(!f.t.place_above(f.sub, f.child));
    assert!(!f.t.place_below(f.sub, f.child));
    let grandchild = f.t.create_surface();
    let _grand = f.t.create_subsurface(grandchild, f.child).unwrap();
    assert!(f.t.create_subsurface(f.parent, grandchild).is_none());
    f.t.set_has_other_role(unrelated, true);
    assert!(f.t.create_subsurface(unrelated, f.parent).is_none());
}

#[test]
fn cached_callbacks_are_presentation_driven_and_cancelled_on_destroy() {
    let mut f = Fixture::new();
    f.map();
    let fired = Rc::new(RefCell::new(Vec::new()));
    let record = || {
        let fired = fired.clone();
        move |t| fired.borrow_mut().push(t)
    };
    f.t.surface_mut(f.child)
        .unwrap()
        .request_frame_callback(record());
    f.t.commit(f.child);
    f.t.frame_submitted(f.child, 0);
    f.t.surface_mut(f.child).unwrap().frame_drawn(1, 0);
    assert!(fired.borrow().is_empty());
    f.t.commit(f.parent);
    assert!(fired.borrow().is_empty());
    f.t.frame_submitted(f.child, 0);
    f.t.surface_mut(f.child).unwrap().frame_drawn(2, 0);
    assert_eq!(*fired.borrow(), vec![Some(2)]);
    f.t.surface_mut(f.child)
        .unwrap()
        .request_frame_callback(record());
    f.t.commit(f.child);
    f.t.destroy_surface(f.child);
    assert_eq!(*fired.borrow(), vec![Some(2), None]);
}

#[test]
fn cached_replacement_and_offset_accumulation() {
    let mut f = Fixture::new();
    let released = Rc::new(Cell::new(0));
    let n = released.clone();
    f.a.buffer()
        .set_release_callback(move || n.set(n.get() + 1));
    f.t.surface_mut(f.child)
        .unwrap()
        .attach(Some(&f.a), Point::new(1, 2));
    f.t.commit(f.child);
    assert_eq!(released.get(), 0);
    assert_eq!(f.a.buffer().attach_count(), 1);
    f.t.surface_mut(f.child)
        .unwrap()
        .attach(Some(&f.b), Point::new(1, 2));
    f.t.commit(f.child);
    assert_eq!(released.get(), 1);
    assert_eq!(f.a.buffer().attach_count(), 0);
    assert_eq!(f.t.surface(f.child).unwrap().offset(), Point::default());
    f.t.commit(f.parent);
    assert_eq!(f.t.surface(f.child).unwrap().offset(), Point::new(2, 4));
    f.t.surface_mut(f.child)
        .unwrap()
        .attach(Some(&f.a), Point::new(1, 2));
    f.t.commit(f.child);
    f.t.commit(f.parent);
    assert_eq!(f.t.surface(f.child).unwrap().offset(), Point::new(3, 6));
    f.t.destroy_surface(f.child);
    assert_eq!(f.a.buffer().attach_count(), 0);
}

#[test]
fn null_parent_unmaps_descendants_and_remap_restores_them() {
    let mut f = Fixture::new();
    f.map();
    assert!(f.t.is_mapped(f.child));
    f.t.surface_mut(f.parent)
        .unwrap()
        .attach(None, Point::default());
    f.t.commit(f.parent);
    assert!(!f.t.is_mapped(f.child));
    assert!(!f.t.effectively_visible(f.sibling));
    attach(&mut f.t, f.parent, &f.a);
    f.t.commit(f.parent);
    assert!(f.t.is_mapped(f.child));
    assert!(f.t.effectively_visible(f.sibling));
    f.t.set_hidden(f.parent, true);
    assert!(!f.t.effectively_visible(f.child));
    assert!(f.t.is_mapped(f.child));
    f.t.set_hidden(f.parent, false);
    assert!(f.t.effectively_visible(f.child));
}

// Original tests/commit_readiness_test.cpp: native pollable socketpair fixtures,
// not a hardware sync_file or an event loop wakeup.
#[test]
fn unrelated_surfaces_and_desync_child_do_not_wait_behind_parent() {
    let mut f = Fixture::new();
    f.t.set_commit_behavior(f.sub, false);
    let mut parent_fence = fenced(&mut f.t, f.parent, &f.a);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.held_commit_count(f.child), 0);
    let other = f.t.create_surface();
    attach(&mut f.t, other, &f.a);
    f.t.commit(other);
    assert!(equals(&f.t, other, &f.a));
    assert_eq!(f.t.held_commit_count(f.parent), 1);
    parent_fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn synchronized_child_commit_waits_for_parent_held_commit() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    let mut parent_fence = fenced(&mut f.t, f.parent, &f.a);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    parent_fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn set_desync_applies_cache_not_captured_by_previous_parent() {
    let mut f = Fixture::new();
    let mut fence = fenced(&mut f.t, f.parent, &f.a);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    f.t.set_commit_behavior(f.sub, false);
    // The older parent request preceded this child CU, so it owns no edge.
    assert!(equals(&f.t, f.child, &f.b));
    assert!(!f.t.is_synchronized(f.child));
    assert!(!f.t.surface(f.parent).unwrap().has_contents());
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.held_commit_count(f.child), 0);
}

#[test]
fn waiting_synchronized_commit_stays_cached_before_set_desync() {
    let mut f = Fixture::new();
    let mut child_fence = fenced(&mut f.t, f.child, &f.b);
    let mut parent_fence = fenced(&mut f.t, f.parent, &f.a);
    f.t.set_commit_behavior(f.sub, false);
    // Effective receipt mode changes immediately; the earlier captured SCU
    // is still ordered behind the parent DCU.
    assert!(!f.t.is_synchronized(f.child));
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    child_fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert_eq!(f.t.held_commit_count(f.child), 1);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    assert!(!f.t.is_synchronized(f.child));
    parent_fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.a));
    assert_eq!(f.t.held_commit_count(f.child), 0);
    assert!(!f.t.is_synchronized(f.child));
}

#[test]
fn child_leaving_tree_stops_waiting() {
    let mut f = Fixture::new();
    f.t.set_commit_behavior(f.sub, false);
    let _fence = fenced(&mut f.t, f.parent, &f.a);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert!(equals(&f.t, f.child, &f.b));
    f.t.destroy_subsurface(f.sub);
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.held_commit_count(f.parent), 1);
}

#[test]
fn held_layout_keeps_snapshot_but_reconciles_destroyed_and_added_roles() {
    let mut f = Fixture::new();
    f.t.set_position(f.sub, Point::new(10, 10));
    let mut fence = fenced(&mut f.t, f.parent, &f.a);
    f.t.set_position(f.sub, Point::new(20, 20));
    f.t.destroy_subsurface(f.other);
    let extra = f.t.create_surface();
    f.t.create_subsurface(extra, f.parent).unwrap();
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert_eq!(f.t.position(f.child), Some(Point::new(10, 10)));
    assert_eq!(f.order(), vec![f.parent, f.child]);
    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.parent, f.child, extra]);
    assert_eq!(f.t.position(f.child), Some(Point::new(20, 20)));
}

#[test]
fn held_parent_layout_does_not_publish_a_recreated_subsurface_role() {
    let mut f = Fixture::new();
    f.map();
    f.t.set_position(f.sub, Point::new(19, 23));
    f.t.set_position(f.other, Point::new(3, 5));
    let mut fence = fenced(&mut f.t, f.parent, &f.b);

    f.t.destroy_subsurface(f.sub);
    let replacement = f.t.create_subsurface(f.child, f.parent).unwrap();
    assert_ne!(replacement, f.sub);
    f.t.set_position(replacement, Point::new(7, 11));
    f.t.set_position(f.other, Point::new(13, 17));
    assert_eq!(f.order(), vec![f.parent, f.sibling]);
    assert_eq!(f.t.position(f.child), Some(Point::default()));

    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    // Own content and the surviving sibling's captured placement still apply.
    assert!(equals(&f.t, f.parent, &f.b));
    assert!(equals(&f.t, f.child, &f.a));
    assert_eq!(f.t.position(f.sibling), Some(Point::new(3, 5)));
    assert_eq!(
        (f.order(), f.t.position(f.child)),
        (vec![f.parent, f.sibling], Some(Point::default()))
    );

    f.t.commit(f.parent);
    assert_eq!(f.order(), vec![f.parent, f.sibling, f.child]);
    assert_eq!(f.t.position(f.child), Some(Point::new(7, 11)));
    assert_eq!(f.t.position(f.sibling), Some(Point::new(13, 17)));
    assert!(equals(&f.t, f.child, &f.a));
}

#[test]
fn destroying_tree_surface_settles_held_buffers_and_callbacks() {
    let mut f = Fixture::new();
    let fired = Rc::new(RefCell::new(Vec::new()));
    let cb = fired.clone();
    f.t.surface_mut(f.parent)
        .unwrap()
        .request_frame_callback(move |t| cb.borrow_mut().push(t));
    let _fence = fenced(&mut f.t, f.parent, &f.a);
    assert_eq!(f.a.buffer().attach_count(), 1);
    assert_eq!(f.t.held_commit_count(f.parent), 1);
    f.t.destroy_surface(f.parent);
    assert_eq!(*fired.borrow(), vec![None]);
    assert_eq!(f.a.buffer().attach_count(), 0);
    assert!(f.a.buffer().is_released());
}

#[test]
fn hiding_parent_discards_applied_unsubmitted_child_feedback() {
    let mut f = Fixture::new();
    f.map();
    let valid = Rc::new(RefCell::new(Vec::new()));
    let v = valid.clone();
    f.t.surface_mut(f.child)
        .unwrap()
        .request_presentation_callback(move |r| v.borrow_mut().push(r.valid()));
    f.t.commit(f.child);
    f.t.commit(f.parent);
    assert!(valid.borrow().is_empty());
    f.t.set_hidden(f.parent, true);
    assert_eq!(*valid.borrow(), vec![false]);
    assert!(!f.t.effectively_visible(f.child));
}

#[test]
fn child_creation_waits_for_parent_state_even_when_child_is_desync() {
    let mut f = Fixture::new();
    f.map();
    let extra = f.t.create_surface();
    let role = f.t.create_subsurface(extra, f.parent).unwrap();
    f.t.set_commit_behavior(role, false);
    attach(&mut f.t, extra, &f.b);
    f.t.commit(extra);
    assert!(!f.t.is_mapped(extra));
    assert!(!f.order().contains(&extra));
    f.t.commit(f.parent);
    assert!(f.t.is_mapped(extra));
    assert!(f.order().contains(&extra));
}

#[test]
fn destroying_subsurface_never_allows_xdg_role() {
    use lawn_compositor::compositor::sub_surface::XdgRoleKind;
    let mut f = Fixture::new();
    f.t.destroy_subsurface(f.sub);
    assert!(!f.t.claim_xdg_role(f.child, XdgRoleKind::Toplevel));
    assert!(f.t.create_subsurface(f.child, f.parent).is_some());
}

#[test]
fn damage_from_earlier_commit_is_not_reannounced() {
    let mut f = Fixture::new();
    f.map();
    f.t.surface_mut(f.parent)
        .unwrap()
        .damage(lawn_toolkit::base::geometry::Rect::new(1, 1, 2, 2));
    f.t.commit(f.parent);
    assert!(
        !f.t.surface(f.parent)
            .unwrap()
            .current_commit_damage()
            .is_empty()
    );
    f.t.commit(f.parent);
    assert!(
        f.t.surface(f.parent)
            .unwrap()
            .current_commit_damage()
            .is_empty()
    );
    assert!(!f.t.surface(f.parent).unwrap().damage_region().is_empty());
}

#[test]
fn visible_null_buffer_commit_requests_repaint_but_unmapped_commit_stays_idle() {
    let mut f = Fixture::new();
    f.map();
    assert!(f.t.effectively_visible(f.parent));
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    let _subscription = f.t.repaint_needed.connect(move |decoration| {
        assert!(!decoration);
        count.set(count.get() + 1);
    });
    f.t.surface_mut(f.parent)
        .unwrap()
        .attach(None, Point::default());
    f.t.commit(f.parent);
    assert!(!f.t.effectively_visible(f.parent));
    assert_eq!(repaints.get(), 1);
    f.t.commit(f.parent);
    assert_eq!(repaints.get(), 1);
}

#[test]
fn actual_applied_parent_commit_requests_one_repaint_not_each_visible_descendant() {
    use lawn_compositor::scene::scene::Scene;

    let scene = Scene::default();
    scene.set_size(Size::new(240, 180));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let mut children = Vec::new();
    let b = buffer(16, 16);
    for index in 0..10 {
        let child = tree.create_surface();
        let role = tree.create_subsurface(child, parent).unwrap();
        tree.set_position(role, Point::new(index * 18, 20));
        attach(&mut tree, child, &b);
        tree.commit(child);
        children.push(child);
    }
    attach(&mut tree, parent, &b);
    tree.commit(parent);
    assert!(tree.effectively_visible(parent));
    assert!(children.iter().all(|&id| tree.effectively_visible(id)));

    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    let _subscription = tree.repaint_needed.connect(move |decoration| {
        assert!(!decoration);
        count.set(count.get() + 1);
    });
    let completed = Rc::new(Cell::new(0));
    let viewport = Rect::from(scene.size());
    for time in 1..=100 {
        let count = completed.clone();
        let surface = tree.surface_mut(parent).unwrap();
        surface.damage(Rect::new(0, 0, 1, 1));
        surface.request_frame_callback(move |when| {
            assert_eq!(when, Some(time));
            count.set(count.get() + 1);
        });
        tree.commit(parent);
        assert_eq!(tree.frame_demands(viewport), (true, false));
        tree.complete_frame_callbacks_for_output(viewport, time);
    }
    assert_eq!(completed.get(), 100);
    assert_eq!(
        repaints.get(),
        100,
        "100 applied parent commits, not 1100 recursive visibility wakes"
    );
}

#[test]
fn aggregate_repaint_keeps_latched_children_callback_only_and_visibility_edges() {
    let mut f = Fixture::new();
    f.map();
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    let _subscription = f.t.repaint_needed.connect(move |decoration| {
        assert!(!decoration);
        count.set(count.get() + 1);
    });

    let callback = Rc::new(Cell::new(None));
    let done = callback.clone();
    f.t.surface_mut(f.child)
        .unwrap()
        .request_frame_callback(move |time| done.set(time));
    f.t.commit(f.child);
    assert_eq!(
        repaints.get(),
        0,
        "cached synchronized state is not visible yet"
    );
    assert_eq!(
        f.t.surface(f.child)
            .unwrap()
            .committed_frame_callback_count(),
        0
    );
    f.t.commit(f.parent);
    assert_eq!(repaints.get(), 1, "one actual parent/child transaction");
    assert_eq!(
        f.t.surface(f.child)
            .unwrap()
            .committed_frame_callback_count(),
        1
    );
    f.t.frame_submitted(f.child, 10);
    f.t.surface_mut(f.child).unwrap().frame_drawn(20, 10);
    assert_eq!(callback.get(), Some(20));

    // Switching a role with no cached state must not request a new frame.
    f.t.set_commit_behavior(f.sub, false);
    assert_eq!(repaints.get(), 1);
    // A genuinely applied desynchronized callback-only transaction does.
    f.t.surface_mut(f.child)
        .unwrap()
        .request_frame_callback(|_| {});
    f.t.commit(f.child);
    assert_eq!(repaints.get(), 2);
    f.t.set_commit_behavior(f.sub, true);
    f.t.surface_mut(f.child)
        .unwrap()
        .damage(Rect::new(1, 1, 2, 2));
    f.t.commit(f.child);
    assert_eq!(repaints.get(), 2);
    f.t.set_commit_behavior(f.sub, false);
    assert_eq!(
        repaints.get(),
        3,
        "actual cached child state applied on desync"
    );

    f.t.set_hidden(f.parent, true);
    assert_eq!(repaints.get(), 4, "explicit visibility withdrawal");
    f.t.commit(f.parent);
    f.t.commit(f.child);
    assert_eq!(repaints.get(), 4, "hidden-to-hidden remains idle");
    f.t.set_hidden(f.parent, false);
    assert_eq!(repaints.get(), 5, "explicit visibility re-admission");
    f.t.surface_mut(f.parent)
        .unwrap()
        .attach(None, Point::default());
    f.t.commit(f.parent);
    assert_eq!(repaints.get(), 6, "visible buffer detach erases old pixels");
    assert!(!f.t.effectively_visible(f.child));
    attach(&mut f.t, f.parent, &f.a);
    f.t.commit(f.parent);
    assert_eq!(repaints.get(), 7, "newly mapped subtree is visible");
    assert!(f.t.effectively_visible(f.child));
}

#[test]
fn veto_that_destroys_parent_does_not_publish_partial_batch() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;

    struct RemoveParent(SurfaceId);
    impl SurfaceObserver for RemoveParent {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(
            &self,
            tree: &mut SurfaceHierarchy,
            _: SurfaceId,
            _: lawn_compositor::compositor::surface_mapping::ViewportError,
        ) -> bool {
            tree.destroy_surface(self.0);
            false
        }
    }

    let mut f = Fixture::new();
    f.map();
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    let _subscription = f.t.repaint_needed.connect(move |decoration| {
        assert!(!decoration);
        count.set(count.get() + 1);
    });
    let observer: Rc<dyn SurfaceObserver> = Rc::new(RemoveParent(f.parent));
    f.t.add_surface_observer(f.child, &observer).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert_eq!(repaints.get(), 0);
    f.t.surface_mut(f.parent)
        .unwrap()
        .damage(Rect::new(1, 1, 2, 2));
    f.t.commit(f.parent);
    assert!(f.t.surface(f.parent).is_none());
    assert_eq!(
        repaints.get(),
        1,
        "destruction alone: the rejected CU graph cannot partially apply"
    );
}

#[test]
fn aggregate_repaint_does_not_schedule_rejected_state() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;

    struct Veto;
    impl SurfaceObserver for Veto {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(
            &self,
            _: &mut SurfaceHierarchy,
            _: SurfaceId,
            _: lawn_compositor::compositor::surface_mapping::ViewportError,
        ) -> bool {
            false
        }
    }
    let mut f = Fixture::new();
    f.map();
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    let _subscription = f.t.repaint_needed.connect(move |decoration| {
        assert!(!decoration);
        count.set(count.get() + 1);
    });
    let observer: Rc<dyn SurfaceObserver> = Rc::new(Veto);
    let observer_id = f.t.add_surface_observer(f.parent, &observer).unwrap();
    attach(&mut f.t, f.parent, &f.b);
    f.t.commit(f.parent);
    assert_eq!(repaints.get(), 0);
    assert!(equals(&f.t, f.parent, &f.a));
    f.t.remove_surface_observer(f.parent, observer_id);
    // Reconsider the retained DCU rather than requiring a later CU to
    // overwrite its rejected state.
    f.t.apply_ready_commits();
    assert_eq!(repaints.get(), 1);
    assert!(equals(&f.t, f.parent, &f.b));
}

#[test]
fn parent_commit_does_not_capture_child_commit_from_its_request_observer() {
    use lawn_compositor::compositor::surface_observer::{ReceivedCommit, SurfaceObserver};
    struct CommitChild(Cell<Option<SurfaceId>>);
    impl SurfaceObserver for CommitChild {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit_requested(&self, tree: &mut SurfaceHierarchy, _: ReceivedCommit) {
            if let Some(child) = self.0.take() {
                tree.commit(child);
            }
        }
    }
    let mut f = Fixture::new();
    f.map();
    attach(&mut f.t, f.child, &f.b);
    let observer: Rc<dyn SurfaceObserver> = Rc::new(CommitChild(Cell::new(Some(f.child))));
    f.t.add_surface_observer(f.parent, &observer).unwrap();
    f.t.commit(f.parent);
    assert!(
        equals(&f.t, f.child, &f.a),
        "the child committed after its parent request began"
    );
    f.t.commit(f.parent);
    assert!(
        equals(&f.t, f.child, &f.b),
        "the next parent commit publishes that child update"
    );
}

#[test]
fn commit_observer_sees_its_own_update_before_a_reentrant_update() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct CommitAgain(Cell<bool>);
    impl SurfaceObserver for CommitAgain {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
            if self.0.replace(false) {
                tree.surface_mut(id).unwrap().set_buffer_scale(2);
                tree.commit(id);
            }
        }
    }
    #[derive(Default)]
    struct RecordScale(RefCell<Vec<i32>>);
    impl SurfaceObserver for RecordScale {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
            self.0
                .borrow_mut()
                .push(tree.surface(id).unwrap().mapping().buffer_scale);
        }
    }
    let mut f = Fixture::new();
    let nested: Rc<dyn SurfaceObserver> = Rc::new(CommitAgain(Cell::new(true)));
    let log = Rc::new(RecordScale::default());
    let reader: Rc<dyn SurfaceObserver> = log.clone();
    f.t.add_surface_observer(f.parent, &nested).unwrap();
    f.t.add_surface_observer(f.parent, &reader).unwrap();
    f.t.commit(f.parent);
    assert_eq!(*log.0.borrow(), [1, 2]);
    assert_eq!(f.t.surface(f.parent).unwrap().mapping().buffer_scale, 2);
}

#[test]
fn attachment_facts_belong_to_observed_commit_even_after_same_surface_reentry() {
    use lawn_compositor::compositor::surface_observer::{
        InstallRoleState, ReceivedCommit, SurfaceObserver,
    };

    #[derive(Default)]
    struct Inspect {
        nested: Cell<bool>,
        request: RefCell<Vec<bool>>,
        published: Rc<RefCell<Vec<bool>>>,
    }
    impl SurfaceObserver for Inspect {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, facts: ReceivedCommit) -> Option<InstallRoleState> {
            let published = self.published.clone();
            Some(InstallRoleState::StateOnly(Box::new(move |_| {
                published.borrow_mut().push(facts.attached_buffer)
            })))
        }
        fn on_surface_commit_requested(&self, t: &mut SurfaceHierarchy, facts: ReceivedCommit) {
            self.request.borrow_mut().push(facts.attached_buffer);
            if !self.nested.replace(true) {
                t.commit(facts.surface); // The newer request has no attach.
                self.request.borrow_mut().push(facts.attached_buffer);
            }
        }
    }
    let mut f = Fixture::new();
    let seen = Rc::new(Inspect::default());
    let observer: Rc<dyn SurfaceObserver> = seen.clone();
    f.t.add_surface_observer(f.parent, &observer).unwrap();
    attach(&mut f.t, f.parent, &f.a);
    f.t.commit(f.parent);
    assert_eq!(*seen.request.borrow(), [true, false, true]);
    assert_eq!(*seen.published.borrow(), [true, false]);
}

#[test]
fn role_capture_precedes_reentrant_request_notification() {
    use lawn_compositor::compositor::surface_observer::{
        InstallRoleState, ReceivedCommit, SurfaceObserver,
    };
    struct Nested(Cell<bool>);
    impl SurfaceObserver for Nested {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit_requested(&self, t: &mut SurfaceHierarchy, facts: ReceivedCommit) {
            if !self.0.replace(true) {
                t.surface_mut(facts.surface).unwrap().set_buffer_scale(2);
                t.commit(facts.surface);
            }
        }
    }
    struct OneShot {
        pending: Cell<Option<u8>>,
        installed: Rc<Cell<Option<u8>>>,
        log: RefCell<Vec<(i32, Option<u8>)>>,
    }
    impl SurfaceObserver for OneShot {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
            let value = self.pending.take()?;
            let installed = self.installed.clone();
            Some(InstallRoleState::StateOnly(Box::new(move |_| {
                installed.set(Some(value))
            })))
        }
        fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
            self.log.borrow_mut().push((
                t.surface(id).unwrap().mapping().buffer_scale,
                self.installed.take(),
            ));
        }
    }
    let mut f = Fixture::new();
    let nested: Rc<dyn SurfaceObserver> = Rc::new(Nested(Cell::new(false)));
    let slot = Rc::new(OneShot {
        pending: Cell::new(Some(7)),
        installed: Default::default(),
        log: Default::default(),
    });
    let observer: Rc<dyn SurfaceObserver> = slot.clone();
    f.t.add_surface_observer(f.parent, &nested).unwrap();
    f.t.add_surface_observer(f.parent, &observer).unwrap();
    attach(&mut f.t, f.parent, &f.a);
    f.t.commit(f.parent);
    assert_eq!(*slot.log.borrow(), [(1, Some(7)), (2, None)]);
    slot.pending.set(Some(9));
    f.t.commit(f.parent);
    assert_eq!(slot.log.borrow().last(), Some(&(2, Some(9))));
}

#[test]
fn reparent_during_publication_cannot_hide_an_older_fenced_commit_in_the_new_root() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct Reparent {
        parent: SurfaceId,
        armed: Cell<bool>,
        older: Rc<dyn SurfaceBuffer>,
        newer: Rc<dyn SurfaceBuffer>,
        fence: RefCell<Option<UnixStream>>,
    }
    impl SurfaceObserver for Reparent {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, child: SurfaceId) {
            if !self.armed.replace(false) {
                return;
            }
            tree.create_subsurface(child, self.parent).unwrap();
            self.fence
                .replace(Some(fenced(tree, self.parent, &self.older)));
            attach(tree, child, &self.newer);
            tree.commit(child);
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let a = buffer(16, 16);
    let b = buffer(32, 32);
    let owner = Rc::new(Reparent {
        parent,
        armed: Cell::new(true),
        older: a.clone(),
        newer: b.clone(),
        fence: Default::default(),
    });
    let observer: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(child, &observer).unwrap();
    attach(&mut tree, child, &a);
    tree.commit(child);
    assert!(equals(&tree, child, &a));
    owner
        .fence
        .borrow_mut()
        .as_mut()
        .unwrap()
        .write_all(&[1])
        .unwrap();
    tree.apply_ready_commits();
    assert!(equals(&tree, parent, &a));
    assert!(
        equals(&tree, child, &a),
        "older parent CU must not gain a later child update"
    );
    tree.commit(parent);
    assert!(equals(&tree, child, &b));
}

// Wayland 1.25.0 protocol/wayland.xml, wl_surface.commit (1539–1571):
// a CU captures only the uncaptured tail SCU of each direct child, and
// predecessor edges select the exact queue prefix, not the latest content.
#[test]
fn independent_child_is_a_content_update_boundary() {
    let mut f = Fixture::new();
    f.map();
    let g = f.t.create_surface();
    f.t.create_subsurface(g, f.child).unwrap();
    f.t.set_commit_behavior(f.sub, false);
    f.t.commit(f.child); // publish the existing G relationship
    attach(&mut f.t, g, &f.b);
    f.t.commit(g);
    assert!(!f.t.surface(g).unwrap().has_contents());
    f.t.commit(f.parent);
    assert!(
        !f.t.surface(g).unwrap().has_contents(),
        "R cannot capture across independent C"
    );
    f.t.commit(f.child);
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn ancestor_cannot_capture_across_empty_intermediate_queue() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    f.t.create_subsurface(g, f.child).unwrap();
    attach(&mut f.t, g, &f.a);
    f.t.commit(g);
    f.map();
    assert!(equals(&f.t, g, &f.a));
    attach(&mut f.t, g, &f.b);
    f.t.commit(g);
    f.t.commit(f.parent);
    assert!(equals(&f.t, g, &f.a), "R has no C update to depend on");
    f.t.commit(f.child);
    assert!(equals(&f.t, g, &f.a));
    f.t.commit(f.parent);
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn captured_child_update_is_not_replaced_by_future_update() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    f.t.create_subsurface(g, f.child).unwrap();
    attach(&mut f.t, g, &f.a);
    f.t.commit(g);
    f.t.commit(f.child); // captures G1
    attach(&mut f.t, g, &f.b);
    f.t.commit(g); // G2 cannot replace the snapshot captured by C1
    assert!(!f.a.buffer().is_released());
    f.t.commit(f.parent);
    assert!(equals(&f.t, g, &f.a));
    f.t.commit(f.child);
    f.t.commit(f.parent);
    assert!(equals(&f.t, g, &f.b));
}

// A pipe provides an actual pollable fence without needing the host's
// permission to create Unix sockets (it is not a physical DRM sync_file).
fn pipe_fenced(
    t: &mut SurfaceHierarchy,
    id: SurfaceId,
    b: &Rc<dyn SurfaceBuffer>,
) -> std::io::PipeWriter {
    let (reader, writer) = std::io::pipe().unwrap();
    attach(t, id, b);
    t.surface_mut(id)
        .unwrap()
        .set_acquire_fence(SyncFence::new(reader.into()));
    t.commit(id);
    writer
}

#[test]
fn sibling_capture_skips_a_tail_owned_by_a_previous_parent() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    let mut old_parent = pipe_fenced(&mut f.t, f.parent, &f.b);

    let new_parent = f.t.create_surface();
    f.t.destroy_subsurface(f.sub);
    f.t.create_subsurface(f.child, new_parent).unwrap();
    let fresh = f.t.create_surface();
    f.t.create_subsurface(fresh, new_parent).unwrap();
    attach(&mut f.t, fresh, &f.b);
    f.t.commit(fresh);
    f.t.commit(new_parent);
    assert!(equals(&f.t, fresh, &f.b));
    assert!(!f.t.surface(f.child).unwrap().has_contents());

    // A claim on the older tail must not bar a newer one on the same child.
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    attach(&mut f.t, fresh, &f.a);
    f.t.commit(fresh);
    f.t.commit(new_parent);
    assert!(equals(&f.t, f.child, &f.b));
    assert!(equals(&f.t, fresh, &f.a));
    old_parent.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.b));
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn blocked_grandchild_captured_by_child_blocks_entire_parent_batch() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    f.t.create_subsurface(g, f.child).unwrap();
    f.map();
    let mut fence = pipe_fenced(&mut f.t, g, &f.b);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    attach(&mut f.t, f.parent, &f.b);
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.a));
    assert!(!f.t.surface(g).unwrap().has_contents());
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.b));
    assert!(equals(&f.t, f.child, &f.b));
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn unrelated_fenced_scu_not_captured_through_empty_middle() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    f.t.create_subsurface(g, f.child).unwrap();
    f.map();
    let mut fence = pipe_fenced(&mut f.t, g, &f.b);
    attach(&mut f.t, f.parent, &f.b);
    f.t.commit(f.parent); // not connected to G1
    assert!(equals(&f.t, f.parent, &f.b), "unrelated SCU cannot block R");
    assert!(!f.t.surface(g).unwrap().has_contents());
    f.t.commit(f.child); // captures G1
    attach(&mut f.t, f.parent, &f.a);
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.parent, &f.b), "captured SCU must block R2");
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn mode_change_does_not_wait_for_uncapturing_older_parent() {
    let mut f = Fixture::new();
    let mut fence = pipe_fenced(&mut f.t, f.parent, &f.a);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    f.t.set_commit_behavior(f.sub, false);
    assert!(!f.t.is_synchronized(f.child));
    assert!(equals(&f.t, f.child, &f.b));
    assert!(!f.t.surface(f.parent).unwrap().has_contents());
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.a));
}

#[test]
fn role_recreation_cannot_retarget_old_capture_to_new_child_update() {
    let mut f = Fixture::new();
    f.map();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    let mut fence = pipe_fenced(&mut f.t, f.parent, &f.b);
    f.t.destroy_subsurface(f.sub);
    let new = f.t.create_subsurface(f.child, f.parent).unwrap();
    f.t.set_position(new, Point::new(18, 20));
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.position(f.child), Some(Point::default()));
    assert!(!f.order().contains(&f.child));
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.child, &f.a));
    assert_eq!(f.t.position(f.child), Some(Point::new(18, 20)));
    assert!(f.order().contains(&f.child));
}

#[test]
fn rejected_child_cannot_expose_a_partial_parent_batch() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct Gate(Cell<bool>);
    impl SurfaceObserver for Gate {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(
            &self,
            _: &mut SurfaceHierarchy,
            _: SurfaceId,
            _: lawn_compositor::compositor::surface_mapping::ViewportError,
        ) -> bool {
            self.0.get()
        }
    }
    let mut f = Fixture::new();
    f.map();
    let gate = Rc::new(Gate(Cell::new(false)));
    let observer: Rc<dyn SurfaceObserver> = gate.clone();
    f.t.add_surface_observer(f.child, &observer).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    attach(&mut f.t, f.parent, &f.b);
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.a));
    gate.0.set(true);
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.b));
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn unclaimed_predecessors_compact_without_losing_callback_or_offset() {
    let mut f = Fixture::new();
    let completed = Rc::new(Cell::new(0));
    for b in [&f.a, &f.b] {
        let count = completed.clone();
        f.t.surface_mut(f.child)
            .unwrap()
            .attach(Some(b), Point::new(1, 2));
        f.t.surface_mut(f.child)
            .unwrap()
            .request_frame_callback(move |_| count.set(count.get() + 1));
        f.t.commit(f.child);
    }
    assert!(f.a.buffer().is_released());
    assert!(!f.b.buffer().is_released());
    assert_eq!(completed.get(), 0);
    assert_eq!(
        f.t.surface(f.child)
            .unwrap()
            .committed_frame_callback_count(),
        0
    );
    f.t.commit(f.parent);
    assert!(equals(&f.t, f.child, &f.b));
    assert_eq!(f.t.surface(f.child).unwrap().offset(), Point::new(2, 4));
    assert_eq!(
        f.t.surface(f.child)
            .unwrap()
            .committed_frame_callback_count(),
        2
    );
    f.t.destroy_surface(f.child);
    assert_eq!(completed.get(), 2);
}

#[test]
fn destroyed_capturing_parent_unblocks_older_scu_then_own_dcu() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    let _fence = std::io::pipe().unwrap();
    attach(&mut f.t, f.parent, &f.a);
    f.t.surface_mut(f.parent)
        .unwrap()
        .set_acquire_fence(SyncFence::new(_fence.0.into()));
    f.t.commit(f.parent);
    f.t.set_commit_behavior(f.sub, false);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    f.t.destroy_surface(f.parent);
    f.t.apply_ready_commits();
    assert!(
        equals(&f.t, f.child, &f.b),
        "the DCU following an orphaned SCU must not deadlock"
    );
}

#[test]
fn publication_observer_sees_entire_captured_batch() {
    use lawn_compositor::{
        compositor::surface_observer::SurfaceObserver,
        render::color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
    };
    struct Witness {
        child: SurfaceId,
        expected: Rc<dyn SurfaceBuffer>,
        observed: Cell<bool>,
    }
    impl SurfaceObserver for Witness {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_color_description_changed(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
            assert!(
                equals(tree, self.child, &self.expected),
                "color observer must not see the parent without captured child pixels"
            );
            self.observed.set(true);
        }
    }
    let mut f = Fixture::new();
    f.map();
    let owner = Rc::new(Witness {
        child: f.child,
        expected: f.b.clone(),
        observed: Cell::new(false),
    });
    let observer: Rc<dyn SurfaceObserver> = owner.clone();
    f.t.add_surface_observer(f.parent, &observer).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    f.t.surface_mut(f.parent)
        .unwrap()
        .set_color_description(ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Pq,
            ..ColorDescription::default()
        });
    f.t.commit(f.parent);
    assert!(owner.observed.get());
}

#[test]
fn synchronized_role_payload_is_not_installed_before_graph_application() {
    use lawn_compositor::compositor::surface_observer::{
        InstallRoleState, ReceivedCommit, SurfaceObserver,
    };
    struct Role(Rc<Cell<usize>>);
    impl SurfaceObserver for Role {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
            let installed = self.0.clone();
            Some(InstallRoleState::StateOnly(Box::new(move |_| {
                installed.set(installed.get() + 1)
            })))
        }
    }
    let mut f = Fixture::new();
    f.map();
    let applied = Rc::new(Cell::new(0));
    let observer: Rc<dyn SurfaceObserver> = Rc::new(Role(applied.clone()));
    f.t.add_surface_observer(f.child, &observer).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert_eq!(
        applied.get(),
        0,
        "pending double-buffered role state must not publish from a cached SCU"
    );
    f.t.commit(f.parent);
    assert_eq!(applied.get(), 1);
    f.t.commit(f.parent);
    assert_eq!(applied.get(), 1);
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn invalid_predecessor_viewport_cannot_be_erased_by_compaction() {
    use lawn_compositor::compositor::{
        surface_mapping::ViewportError, surface_observer::SurfaceObserver,
    };
    use lawn_toolkit::base::geometry::RectF;
    struct Validator(Rc<Cell<ViewportError>>);
    impl SurfaceObserver for Validator {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(
            &self,
            _: &mut SurfaceHierarchy,
            _: SurfaceId,
            viewport: ViewportError,
        ) -> bool {
            self.0.set(viewport);
            viewport == ViewportError::None
        }
    }
    let mut f = Fixture::new();
    f.map();
    let observed = Rc::new(Cell::new(ViewportError::None));
    let validator: Rc<dyn SurfaceObserver> = Rc::new(Validator(observed.clone()));
    let registration = f.t.add_surface_observer(f.child, &validator).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.surface_mut(f.child)
        .unwrap()
        .set_crop(Some(RectF::new(0., 0., 33., 33.)));
    f.t.commit(f.child);
    f.t.surface_mut(f.child).unwrap().set_crop(None);
    f.t.commit(f.child);
    attach(&mut f.t, f.parent, &f.b);
    f.t.commit(f.parent);
    assert_eq!(observed.get(), ViewportError::OutOfBuffer);
    assert!(equals(&f.t, f.parent, &f.a));
    assert!(equals(&f.t, f.child, &f.a));
    // The fake validator can withdraw its obligation; the precise held
    // prefix then remains available for normal positive application.
    f.t.remove_surface_observer(f.child, registration);
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.parent, &f.b));
    assert!(equals(&f.t, f.child, &f.b));
}

#[test]
fn reachable_scu_stays_captured_by_dcu_waiting_behind_older_scu() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    let gr = f.t.create_subsurface(g, f.child).unwrap();
    f.map();
    f.t.commit(f.child); // older SCU is captured by the next R DCU
    let mut fence = pipe_fenced(&mut f.t, f.parent, &f.a);
    f.t.set_commit_behavior(f.sub, false);
    attach(&mut f.t, g, &f.b);
    f.t.commit(g);
    f.t.commit(f.child); // DCU captures G, but is ordered after the older SCU
    f.t.set_commit_behavior(gr, false);
    assert!(!f.t.is_synchronized(g));
    assert!(!f.t.surface(g).unwrap().has_contents());
    // Removing an unrelated surface must not cause the valid external
    // capture to vanish merely because its DCU is not yet a queue head.
    let extra = f.t.create_surface();
    f.t.destroy_surface(extra);
    assert!(!f.t.surface(g).unwrap().has_contents());
    fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn capture_payloads_all_installed_before_first_publication_observer() {
    use lawn_compositor::{
        compositor::surface_observer::{InstallRoleState, ReceivedCommit, SurfaceObserver},
        render::color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
    };
    use std::collections::VecDeque;
    struct Role {
        pending: RefCell<VecDeque<u32>>,
        installed: Rc<RefCell<Vec<u32>>>,
    }
    impl SurfaceObserver for Role {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
            let value = self.pending.borrow_mut().pop_front()?;
            let installed = self.installed.clone();
            Some(InstallRoleState::StateOnly(Box::new(move |_| {
                installed.borrow_mut().push(value)
            })))
        }
    }
    struct Witness {
        installed: Rc<RefCell<Vec<u32>>>,
        observed: Cell<bool>,
        child: SurfaceId,
        buffer: Rc<dyn SurfaceBuffer>,
    }
    impl SurfaceObserver for Witness {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_color_description_changed(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
            assert_eq!(&*self.installed.borrow(), &[1, 2, 3]);
            assert!(equals(t, self.child, &self.buffer));
            self.observed.set(true);
        }
    }
    let mut f = Fixture::new();
    f.map();
    let installed = Rc::new(RefCell::new(Vec::new()));
    let role_child: Rc<dyn SurfaceObserver> = Rc::new(Role {
        pending: RefCell::new(VecDeque::from([1, 2])),
        installed: installed.clone(),
    });
    let role_parent: Rc<dyn SurfaceObserver> = Rc::new(Role {
        pending: RefCell::new(VecDeque::from([3])),
        installed: installed.clone(),
    });
    let witness = Rc::new(Witness {
        installed: installed.clone(),
        observed: Cell::new(false),
        child: f.child,
        buffer: f.b.clone(),
    });
    let erased: Rc<dyn SurfaceObserver> = witness.clone();
    f.t.add_surface_observer(f.parent, &erased).unwrap();
    f.t.add_surface_observer(f.parent, &role_parent).unwrap();
    f.t.add_surface_observer(f.child, &role_child).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    f.t.commit(f.child);
    attach(&mut f.t, f.parent, &f.b);
    f.t.surface_mut(f.parent)
        .unwrap()
        .set_color_description(ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Pq,
            ..ColorDescription::default()
        });
    f.t.commit(f.parent);
    assert!(witness.observed.get());
    f.t.commit(f.parent);
    assert_eq!(&*installed.borrow(), &[1, 2, 3]);
}

#[test]
fn destroying_capture_owner_does_not_release_another_live_dcu_edge() {
    let mut f = Fixture::new();
    let g = f.t.create_surface();
    let gr = f.t.create_subsurface(g, f.child).unwrap();
    f.map();
    let mut c1 = pipe_fenced(&mut f.t, f.child, &f.b);
    f.t.commit(f.parent); // R1 captures blocked C1
    f.t.set_commit_behavior(f.sub, false); // C1 remains captured; future C2 DCU
    attach(&mut f.t, g, &f.b);
    f.t.commit(g);
    f.t.commit(f.child); // C2 captures G1, waits for C1 through predecessor
    f.t.set_commit_behavior(gr, false); // G1 must remain captured by C2
    assert!(!f.t.surface(g).unwrap().has_contents());
    f.t.destroy_surface(f.parent); // only the R1 -> C1 edge is lost
    f.t.apply_ready_commits();
    assert!(
        !f.t.surface(g).unwrap().has_contents(),
        "G1 still belongs to live C2 even while C1 waits"
    );
    assert!(equals(&f.t, f.child, &f.a));
    c1.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.child, &f.b));
    assert!(equals(&f.t, g, &f.b));
}

#[test]
fn synchronized_cache_notifies_active_content_only_after_parent_application() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct Observer {
        actual: RefCell<Vec<Size>>,
        preview: RefCell<Vec<Size>>,
    }
    impl SurfaceObserver for Observer {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
            self.actual
                .borrow_mut()
                .push(t.surface(id).unwrap().buffer_size());
        }
        fn on_surface_cached_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
            self.preview
                .borrow_mut()
                .push(t.surface(id).unwrap().cached_content_size());
        }
    }
    let mut f = Fixture::new();
    f.map();
    let owner = Rc::new(Observer {
        actual: Default::default(),
        preview: Default::default(),
    });
    let observer: Rc<dyn SurfaceObserver> = owner.clone();
    f.t.add_surface_observer(f.child, &observer).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert!(
        owner.actual.borrow().is_empty(),
        "cache notification is not an applied notification"
    );
    assert_eq!(&*owner.preview.borrow(), &[Size::new(32, 32)]);
    f.t.commit(f.parent);
    assert_eq!(&*owner.actual.borrow(), &[Size::new(32, 32)]);
    f.t.commit(f.parent);
    assert_eq!(&*owner.actual.borrow(), &[Size::new(32, 32)]);
}

#[test]
fn removed_post_publish_registration_drops_its_exact_continuation() {
    use lawn_compositor::{
        compositor::surface_observer::{
            InstallRoleState, ObserverId, ReceivedCommit, SurfaceObserver,
        },
        render::color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
    };
    struct Cancellation(Rc<Cell<usize>>);
    impl Drop for Cancellation {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    struct Effect {
        ran: Rc<Cell<usize>>,
        dropped: Rc<Cell<usize>>,
    }
    impl SurfaceObserver for Effect {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
            let ran = self.ran.clone();
            let token = Cancellation(self.dropped.clone());
            Some(InstallRoleState::AfterPublish(Box::new(move |_, _| {
                let _token = token;
                ran.set(ran.get() + 1);
            })))
        }
    }
    struct Retire(SurfaceId, ObserverId);
    impl SurfaceObserver for Retire {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_color_description_changed(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
            t.remove_surface_observer(self.0, self.1);
        }
    }
    let mut f = Fixture::new();
    f.map();
    let ran = Rc::new(Cell::new(0));
    let dropped = Rc::new(Cell::new(0));
    let retired: Rc<dyn SurfaceObserver> = Rc::new(Effect {
        ran: ran.clone(),
        dropped: dropped.clone(),
    });
    let surviving: Rc<dyn SurfaceObserver> = Rc::new(Effect {
        ran: ran.clone(),
        dropped: dropped.clone(),
    });
    let retirement = f.t.add_surface_observer(f.child, &retired).unwrap();
    f.t.add_surface_observer(f.child, &surviving).unwrap();
    let remove: Rc<dyn SurfaceObserver> = Rc::new(Retire(f.child, retirement));
    f.t.add_surface_observer(f.parent, &remove).unwrap();
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    assert_eq!(ran.get(), 0);
    f.t.surface_mut(f.parent)
        .unwrap()
        .set_color_description(ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Pq,
            ..ColorDescription::default()
        });
    f.t.commit(f.parent);
    assert_eq!(
        ran.get(),
        1,
        "the live registration's continuation runs once"
    );
    assert_eq!(
        dropped.get(),
        2,
        "retired continuation is cancelled, not leaked"
    );
    assert!(!f.t.has_surface_observer(f.child, retirement));
}

// Historical roles can make queue eligibility cyclic even though every
// captured CU edge points backwards in receipt order. R owns the old A1/B1
// captures; reparent each surface below the other in sequence, preserving
// the already-captured content CUs (not the vanished placement roles).
fn historical_reparent_cycle(reverse_surface_ids: bool, defer_loss: bool) {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct Record(Rc<RefCell<Vec<(SurfaceId, Size)>>>);
    impl SurfaceObserver for Record {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
            self.0
                .borrow_mut()
                .push((id, t.surface(id).unwrap().buffer_size()));
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let r = tree.create_surface();
    let first = tree.create_surface();
    let second = tree.create_surface();
    let (a, b) = if reverse_surface_ids {
        (second, first)
    } else {
        (first, second)
    };
    let ar = tree.create_subsurface(a, r).unwrap();
    let br = tree.create_subsurface(b, r).unwrap();
    let g = tree.create_surface();
    let a1_pixels = buffer(16, 16);
    let b1_pixels = buffer(17, 17);
    let b2_pixels = buffer(32, 32);
    let a2_pixels = buffer(33, 33);
    let a3_pixels = buffer(48, 48);
    let b3_pixels = buffer(49, 49);
    let g_pixels = buffer(8, 8);
    let log = Rc::new(RefCell::new(Vec::new()));
    let observer: Rc<dyn SurfaceObserver> = Rc::new(Record(log.clone()));
    for id in [a, b, g] {
        tree.add_surface_observer(id, &observer).unwrap();
    }
    let mut a1 = pipe_fenced(&mut tree, a, &a1_pixels);
    attach(&mut tree, b, &b1_pixels);
    tree.commit(b);
    let _r1 = pipe_fenced(&mut tree, r, &a1_pixels); // R1 -> A1, B1
    tree.destroy_subsurface(ar);
    tree.destroy_subsurface(br);
    let b_under_a = tree.create_subsurface(b, a).unwrap();
    let g_under_a = tree.create_subsurface(g, a).unwrap();
    attach(&mut tree, b, &b2_pixels);
    tree.commit(b);
    attach(&mut tree, g, &g_pixels);
    tree.commit(g);
    attach(&mut tree, a, &a2_pixels);
    tree.commit(a); // A2 -> B2, G1
    tree.set_commit_behavior(g_under_a, false); // G1 still belongs to A2
    tree.destroy_subsurface(b_under_a);
    let a_under_b = tree.create_subsurface(a, b).unwrap();
    attach(&mut tree, a, &a3_pixels);
    tree.commit(a);
    attach(&mut tree, b, &b3_pixels);
    tree.commit(b); // B3 -> A3
    tree.destroy_subsurface(a_under_b);
    // In the deferred case the loss was incurred while effectively synced.
    // Its provenance must survive until these new roles lose sync, even
    // though neither fresh X parent CU nor fresh content was submitted.
    let deferred = if defer_loss {
        let x = tree.create_surface();
        Some((
            tree.create_subsurface(a, x).unwrap(),
            tree.create_subsurface(b, x).unwrap(),
        ))
    } else {
        None
    };
    tree.destroy_surface(r); // remove R1: historical wait-cycle remains
    tree.apply_ready_commits();
    // A1 is still fenced. G1 must stay with A2's live edge regardless of
    // whether recovery can expose B's old orphaned prefix independently.
    assert!(!tree.surface(a).unwrap().has_contents());
    assert!(!tree.surface(g).unwrap().has_contents());
    if let Some((ar, br)) = deferred {
        assert!(tree.is_synchronized(a));
        assert!(tree.is_synchronized(b));
        tree.destroy_subsurface(ar);
        tree.set_commit_behavior(br, false);
        assert!(!tree.is_synchronized(a));
        assert!(!tree.is_synchronized(b));
        tree.apply_ready_commits();
        assert!(!tree.surface(g).unwrap().has_contents());
    }
    a1.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    // Positive controls: no stuck queue, no dropped latest content, and the
    // A2->G1 edge is discharged together (the callback sees actual pixels).
    assert!(equals(&tree, a, &a3_pixels));
    assert!(equals(&tree, b, &b3_pixels));
    assert!(equals(&tree, g, &g_pixels));
    assert_eq!(tree.held_commit_count(a), 0);
    assert_eq!(tree.held_commit_count(b), 0);
    assert_eq!(tree.held_commit_count(g), 0);
    assert!(log.borrow().contains(&(g, Size::new(8, 8))));
}

#[test]
fn historical_reparent_cycle_progresses_after_original_capture_owner_is_destroyed() {
    historical_reparent_cycle(false, false);
}

#[test]
fn historical_reparent_cycle_progress_does_not_depend_on_surface_id_order() {
    historical_reparent_cycle(true, false);
}

#[test]
fn historical_capture_loss_is_retained_until_actual_mode_loss() {
    historical_reparent_cycle(true, true);
}

enum LaterCapture {
    Preserve,
    CancelBeforeEarlier,
    CancelAfterEarlier,
}
fn simultaneous_capture_cancellation(later_action: LaterCapture) {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    use std::collections::VecDeque;
    struct AppliedSizes(RefCell<Vec<Size>>);
    impl SurfaceObserver for AppliedSizes {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
            self.0
                .borrow_mut()
                .push(t.surface(id).unwrap().buffer_size());
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let a = tree.create_surface();
    let parents = [
        tree.create_surface(),
        tree.create_surface(),
        tree.create_surface(),
        tree.create_surface(),
    ];
    let pixels = [
        buffer(16, 16),
        buffer(32, 32),
        buffer(48, 48),
        buffer(64, 64),
    ];
    let parent_pixels = buffer(8, 8);
    let frames = Rc::new(RefCell::new(Vec::new()));
    let owner = Rc::new(AppliedSizes(Default::default()));
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(a, &erased).unwrap();
    let mut fences = VecDeque::new();
    for (index, (&p, buf)) in parents.iter().zip(&pixels).enumerate() {
        let role = tree.create_subsurface(a, p).unwrap();
        attach(&mut tree, a, buf);
        let log = frames.clone();
        tree.surface_mut(a)
            .unwrap()
            .request_frame_callback(move |_| log.borrow_mut().push(index));
        tree.commit(a);
        fences.push_back(pipe_fenced(&mut tree, p, &parent_pixels));
        tree.destroy_subsurface(role);
    }
    let mut earlier = fences.pop_front().unwrap();
    let mut later = fences.pop_back();
    drop(fences); // two actual capture-owner cancellations in one pass
    if matches!(later_action, LaterCapture::CancelBeforeEarlier) {
        drop(later.take());
    }
    tree.apply_ready_commits();
    assert!(
        !tree.surface(a).unwrap().has_contents(),
        "earlier live claim still protects A1"
    );
    assert!(owner.0.borrow().is_empty());
    earlier.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    if matches!(later_action, LaterCapture::CancelBeforeEarlier) {
        assert!(equals(&tree, a, &pixels[3]));
        assert_eq!(
            &*owner.0.borrow(),
            &[
                Size::new(16, 16),
                Size::new(32, 32),
                Size::new(48, 48),
                Size::new(64, 64)
            ]
        );
    } else {
        // The later actual DCU owner is structurally viable even while its
        // fence is closed. No marked predecessor may overtake its graph.
        assert!(equals(&tree, a, &pixels[0]));
        assert_eq!(&*owner.0.borrow(), &[Size::new(16, 16)]);
        assert_eq!(tree.surface(a).unwrap().committed_frame_callback_count(), 1);
        assert!(!tree.surface(parents[3]).unwrap().has_contents());
        assert!(!pixels[1].buffer().is_released());
        assert!(!pixels[2].buffer().is_released());
        if matches!(later_action, LaterCapture::Preserve) {
            later.as_mut().unwrap().write_all(&[1]).unwrap();
        } else {
            drop(later.take());
        }
        tree.apply_ready_commits();
        assert!(equals(&tree, a, &pixels[3]));
        if matches!(later_action, LaterCapture::CancelAfterEarlier) {
            assert_eq!(
                &*owner.0.borrow(),
                &[
                    Size::new(16, 16),
                    Size::new(32, 32),
                    Size::new(48, 48),
                    Size::new(64, 64)
                ]
            );
        } else {
            let observed = owner.0.borrow();
            assert_eq!(observed.last(), Some(&Size::new(64, 64)));
            assert!(
                observed[1..].iter().all(|size| *size == Size::new(64, 64)),
                "P3 graph publishes all surviving CUs together"
            );
        }
    }
    assert_eq!(tree.surface(a).unwrap().committed_frame_callback_count(), 4);
    tree.destroy_surface(a);
    assert_eq!(&*frames.borrow(), &[0, 1, 2, 3]);
}
#[test]
fn simultaneous_capture_cancellation_preserves_earlier_and_later_live_cutoffs() {
    simultaneous_capture_cancellation(LaterCapture::Preserve);
}
#[test]
fn lost_capture_debt_survives_later_cover_cancelled_before_earlier_claim() {
    simultaneous_capture_cancellation(LaterCapture::CancelBeforeEarlier);
}
#[test]
fn lost_capture_debt_survives_later_cover_cancelled_after_earlier_claim() {
    simultaneous_capture_cancellation(LaterCapture::CancelAfterEarlier);
}

#[test]
fn exact_recapture_of_deferred_loss_keeps_live_owner_and_reissues_debt_on_cancellation() {
    let mut f = Fixture::new();
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    let _old = pipe_fenced(&mut f.t, f.parent, &f.a);
    f.t.destroy_subsurface(f.sub);
    let x = f.t.create_surface();
    let role = f.t.create_subsurface(f.child, x).unwrap();
    f.t.destroy_surface(f.parent); // lose old exact capture while child is sync
    let new_owner = pipe_fenced(&mut f.t, x, &f.b); // exact tail recaptured
    f.t.set_commit_behavior(role, false);
    f.t.apply_ready_commits();
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    assert!(!f.a.buffer().is_released());
    drop(new_owner); // reacquire lineage on actual loss of the new owner
    f.t.apply_ready_commits();
    assert!(equals(&f.t, f.child, &f.a));
}

fn surviving_unrooted_scu_capture(later_parent_commit: bool) {
    let mut tree = SurfaceHierarchy::default();
    let r = tree.create_surface();
    let x = tree.create_surface();
    let g = tree.create_surface();
    let p = tree.create_surface();
    let xr = tree.create_subsurface(x, r).unwrap();
    let gr = tree.create_subsurface(g, x).unwrap();
    let old = buffer(16, 16);
    let new = buffer(32, 32);
    attach(&mut tree, g, &old);
    tree.commit(g);
    attach(&mut tree, x, &old);
    tree.commit(x);
    let _r1 = pipe_fenced(&mut tree, r, &old);
    tree.destroy_subsurface(gr);
    attach(&mut tree, g, &new);
    tree.commit(g); // independent DCU behind still captured G1
    tree.destroy_subsurface(xr);
    let x_under_p = tree.create_subsurface(x, p).unwrap();
    tree.destroy_surface(r);
    tree.apply_ready_commits();
    // X1 is a surviving exact SCU capture owner, even without its old root.
    // Do not detach X1->G1 to force progress: P owes its own lawful commit
    // (or a later X mode loss), and G2 may not overtake G1.
    assert!(!tree.surface(g).unwrap().has_contents());
    assert!(!tree.surface(x).unwrap().has_contents());
    let unrelated = tree.create_surface();
    tree.destroy_surface(unrelated);
    tree.apply_ready_commits();
    assert!(!tree.surface(g).unwrap().has_contents());
    if later_parent_commit {
        tree.commit(p);
    } else {
        tree.set_commit_behavior(x_under_p, false);
    }
    assert!(equals(&tree, x, &old));
    assert!(equals(&tree, g, &new));
}
#[test]
fn surviving_unrooted_scu_capture_waits_for_lawful_parent_commit() {
    surviving_unrooted_scu_capture(true);
}
#[test]
fn surviving_unrooted_scu_capture_can_progress_after_owner_mode_loss() {
    surviving_unrooted_scu_capture(false);
}

#[test]
fn compacted_owner_retains_distinct_child_claims_and_loss_segments() {
    let mut tree = SurfaceHierarchy::default();
    let r = tree.create_surface();
    let c = tree.create_surface();
    let g = tree.create_surface();
    let z = tree.create_surface();
    let p = tree.create_surface();
    let w = tree.create_surface();
    tree.create_subsurface(c, r).unwrap();
    let g_under_c = tree.create_subsurface(g, c).unwrap();
    let g1 = buffer(16, 16);
    let g2 = buffer(32, 32);
    let other = buffer(8, 8);
    attach(&mut tree, g, &g1);
    tree.commit(g);
    tree.commit(c); // C1 owns exact cutoff G1
    attach(&mut tree, g, &g2);
    tree.commit(g);
    tree.commit(c); // C2 owns exact cutoff G2; C1+C2 may compact
    assert!(
        !g1.buffer().is_released(),
        "compaction must not erase G1's original capture interval"
    );
    assert!(!g2.buffer().is_released());
    assert!(!tree.surface(g).unwrap().has_contents());
    let _r1 = pipe_fenced(&mut tree, r, &other);

    // P0 is an older SCU held by Z1; receipt-time desync makes P1 a DCU
    // that still cannot overtake P0. Its exact capture will name only G2.
    let p_under_z = tree.create_subsurface(p, z).unwrap();
    attach(&mut tree, p, &other);
    tree.commit(p);
    let _z1 = pipe_fenced(&mut tree, z, &other);
    tree.set_commit_behavior(p_under_z, false);
    tree.destroy_subsurface(g_under_c);
    let g_under_p = tree.create_subsurface(g, p).unwrap();
    tree.destroy_surface(c); // owner of two distinct cutoffs disappears
    tree.commit(p); // exact new capture of G2, not the older loss interval G1
    tree.destroy_subsurface(p_under_z);
    let p_under_w = tree.create_subsurface(p, w).unwrap();
    tree.destroy_surface(z); // P0 actual loss while P remains synced under W
    tree.apply_ready_commits();
    assert!(!tree.surface(g).unwrap().has_contents());
    tree.destroy_subsurface(g_under_p); // no parent mode remains for G
    tree.apply_ready_commits();
    // Only G1 is an unsupported independently-mode loss segment. G2 belongs
    // to still-live P1; receipt of G2's exact recapture must not erase G1.
    assert!(equals(&tree, g, &g1));
    assert!(!g2.buffer().is_released());
    assert!(!tree.surface(p).unwrap().has_contents());
    tree.set_commit_behavior(p_under_w, false); // redeem lost P0 and then P1
    tree.apply_ready_commits();
    assert!(equals(&tree, g, &g2));
    assert!(tree.surface(p).unwrap().has_contents());
}

#[test]
fn unrelated_fence_signalled_by_observer_requires_explicit_wake() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;
    struct Signal {
        writer: RefCell<std::io::PipeWriter>,
        waiting: SurfaceId,
    }
    impl SurfaceObserver for Signal {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
            self.writer.borrow_mut().write_all(&[1]).unwrap();
            assert!(!t.surface(self.waiting).unwrap().has_contents());
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let waiting = tree.create_surface();
    let publishing = tree.create_surface();
    let b = buffer(16, 16);
    let writer = pipe_fenced(&mut tree, waiting, &b);
    let observed: Rc<dyn SurfaceObserver> = Rc::new(Signal {
        writer: RefCell::new(writer),
        waiting,
    });
    tree.add_surface_observer(publishing, &observed).unwrap();
    attach(&mut tree, publishing, &b);
    tree.commit(publishing);
    assert!(
        !tree.surface(waiting).unwrap().has_contents(),
        "ordinary commit must not consume an unrelated native wake"
    );
    tree.apply_ready_commits();
    assert!(equals(&tree, waiting, &b));
}

#[test]
fn historical_capture_connects_ordinary_wake_across_current_roots() {
    let mut tree = SurfaceHierarchy::default();
    let r1 = tree.create_surface();
    let r2 = tree.create_surface();
    let child = tree.create_surface();
    let unrelated = tree.create_surface();
    let role = tree.create_subsurface(child, r1).unwrap();
    let b = buffer(16, 16);
    let mut fence = pipe_fenced(&mut tree, child, &b);
    attach(&mut tree, r1, &b);
    tree.commit(r1); // R1 exact captured child CU, blocked
    tree.destroy_subsurface(role);
    tree.create_subsurface(child, r2).unwrap();
    assert!(!tree.surface(r1).unwrap().has_contents());
    assert!(!tree.surface(child).unwrap().has_contents());
    let mut other_fence = pipe_fenced(&mut tree, unrelated, &b);
    fence.write_all(&[1]).unwrap();
    other_fence.write_all(&[1]).unwrap();
    // This is a causally *connected* wake: R1 retains the child CU edge
    // despite its old placement role disappearing and a new current root.
    attach(&mut tree, r2, &b);
    tree.commit(r2);
    assert!(equals(&tree, r1, &b));
    assert!(equals(&tree, child, &b));
    assert!(equals(&tree, r2, &b));
    // This wake accumulated all three historical participants. After their
    // CUs retire, its anchor count exceeds the one remaining active queue,
    // but that queue is not one of the named participants.
    assert!(!tree.surface(unrelated).unwrap().has_contents());
    tree.apply_ready_commits();
    assert!(equals(&tree, unrelated, &b));
}

#[test]
fn request_destruction_releases_captured_child_without_unrelated_wake() {
    use lawn_compositor::compositor::surface_observer::{ReceivedCommit, SurfaceObserver};
    struct Destroy {
        writer: RefCell<std::io::PipeWriter>,
        waiting: SurfaceId,
    }
    impl SurfaceObserver for Destroy {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit_requested(&self, t: &mut SurfaceHierarchy, facts: ReceivedCommit) {
            self.writer.borrow_mut().write_all(&[1]).unwrap();
            t.destroy_surface(facts.surface);
            assert!(!t.surface(self.waiting).unwrap().has_contents());
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let waiting = tree.create_surface();
    let publishing = tree.create_surface();
    let child = tree.create_surface();
    tree.create_subsurface(child, publishing).unwrap();
    let b = buffer(16, 16);
    let writer = pipe_fenced(&mut tree, waiting, &b);
    attach(&mut tree, child, &b);
    tree.commit(child);
    assert!(!tree.surface(child).unwrap().has_contents());
    let observed: Rc<dyn SurfaceObserver> = Rc::new(Destroy {
        writer: RefCell::new(writer),
        waiting,
    });
    tree.add_surface_observer(publishing, &observed).unwrap();
    tree.commit(publishing);
    assert!(tree.surface(publishing).is_none());
    assert!(
        equals(&tree, child, &b),
        "canceled holder releases the captured CU"
    );
    assert!(
        !tree.surface(waiting).unwrap().has_contents(),
        "request cancellation must not consume an unrelated native wake"
    );
    tree.apply_ready_commits();
    assert!(equals(&tree, waiting, &b));
}
