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
fn set_desync_applies_the_cache_in_order() {
    let mut f = Fixture::new();
    let mut fence = fenced(&mut f.t, f.parent, &f.a);
    attach(&mut f.t, f.child, &f.b);
    f.t.commit(f.child);
    f.t.set_commit_behavior(f.sub, false);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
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
    attach(&mut f.t, f.child, &f.a);
    f.t.commit(f.child);
    child_fence.write_all(&[1]).unwrap();
    f.t.apply_ready_commits();
    assert_eq!(f.t.held_commit_count(f.child), 2);
    assert!(!f.t.surface(f.child).unwrap().has_contents());
    assert!(f.t.is_synchronized(f.child));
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
fn aggregate_repaint_preserves_applied_parent_when_child_observer_destroys_it() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;

    struct RemoveParent(SurfaceId);
    impl SurfaceObserver for RemoveParent {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) -> bool {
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
        2,
        "one independent destruction wake and the already applied parent transaction"
    );
}

#[test]
fn aggregate_repaint_does_not_schedule_rejected_state() {
    use lawn_compositor::compositor::surface_observer::SurfaceObserver;

    struct Veto;
    impl SurfaceObserver for Veto {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_state_applying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) -> bool {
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
    f.t.commit(f.parent);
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
            Some(Box::new(move |_, _| {
                published.borrow_mut().push(facts.attached_buffer)
            }))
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
            Some(Box::new(move |_, _| installed.set(Some(value))))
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
