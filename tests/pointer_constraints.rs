// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{
        pointer_constraint_delegate::{ConstraintKind, PointerConstraintDelegate},
        pointer_constraints::{PointerConstraintSeat, PointerConstraints},
        session_gate::SessionGate,
    },
    render::texture::PixelFormat,
    scene::{node::NodeRef, scene::Scene},
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[allow(unsafe_code)]
fn buffer() -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"constraints-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(40000).unwrap();
    let pool = ShmPool::create(file.into(), 40000).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(100, 100), 0, 400, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
#[derive(Default)]
struct Gate(Cell<bool>);
impl SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        self.0.get()
    }
    fn input_root(&self) -> Option<NodeRef> {
        None
    }
    fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
        !self.0.get()
    }
    fn allows_activation(&self) -> bool {
        !self.0.get()
    }
}
#[derive(Default)]
struct SeatView {
    shutdown: Cell<bool>,
    drag: Cell<bool>,
    gate: Gate,
    pointer: Cell<Option<SurfaceId>>,
    focus: Cell<Option<SurfaceId>>,
    cursor: Cell<PointF>,
}
impl PointerConstraintSeat for SeatView {
    fn was_shutdown(&self) -> bool {
        self.shutdown.get()
    }
    fn drag_grabs_input(&self) -> bool {
        self.drag.get()
    }
    fn session_restricts_input(&self) -> bool {
        self.gate.restricts_input()
    }
    fn pointer_focus(&self) -> Option<SurfaceId> {
        self.pointer.get()
    }
    fn focused_surface(&self) -> Option<SurfaceId> {
        self.focus.get()
    }
    fn cursor_position(&self) -> PointF {
        self.cursor.get()
    }
}
struct Delegate {
    surface: Cell<Option<SurfaceId>>,
    kind: ConstraintKind,
    persistent: bool,
    region: RefCell<Option<Region>>,
    hint: Cell<Option<PointF>>,
    events: RefCell<Vec<&'static str>>,
}
impl PointerConstraintDelegate for Delegate {
    fn kind(&self) -> ConstraintKind {
        self.kind
    }
    fn on_constraint_activated(&self) {
        self.events.borrow_mut().push("active");
    }
    fn on_already_constrained(&self) {
        self.events.borrow_mut().push("duplicate");
    }
    fn on_constraint_broken(&self) {
        self.events.borrow_mut().push("broken");
    }
    fn on_defunct(&self) {
        self.events.borrow_mut().push("defunct");
    }
    fn is_persistent(&self) -> bool {
        self.persistent
    }
    fn constrained_surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    fn region(&self) -> Option<Region> {
        self.region.borrow().clone()
    }
    fn cursor_position_hint(&self) -> Option<PointF> {
        self.hint.get()
    }
}
fn delegate(surface: Option<SurfaceId>, kind: ConstraintKind, persistent: bool) -> Rc<Delegate> {
    Rc::new(Delegate {
        surface: Cell::new(surface),
        kind,
        persistent,
        region: RefCell::default(),
        hint: Cell::new(None),
        events: RefCell::default(),
    })
}
struct Fixture {
    _scene: Scene,
    tree: SurfaceHierarchy,
    id: SurfaceId,
    _buffer: Rc<dyn SurfaceBuffer>,
    seat: Rc<SeatView>,
    constraints: Rc<PointerConstraints>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let id = tree.create_surface();
        let b = buffer();
        tree.set_surface_position(id, Point::new(100, 200));
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        tree.commit(id);
        let seat = Rc::new(SeatView::default());
        seat.pointer.set(Some(id));
        seat.focus.set(Some(id));
        seat.cursor.set(p(110., 210.));
        Self {
            _scene: scene,
            tree,
            id,
            _buffer: b,
            seat,
            constraints: PointerConstraints::new(),
        }
    }
    fn add(&mut self, d: &Rc<Delegate>) -> bool {
        let erased: Rc<dyn PointerConstraintDelegate> = d.clone();
        self.constraints
            .add(&mut self.tree, self.seat.as_ref(), &erased)
    }
    fn remove(&mut self, d: &Rc<Delegate>) {
        let erased: Rc<dyn PointerConstraintDelegate> = d.clone();
        self.constraints
            .remove(&mut self.tree, self.seat.as_ref(), &erased);
    }
    fn update(&mut self) {
        self.constraints.update(&mut self.tree, self.seat.as_ref());
    }
}
#[test]
fn source_constraints_activate_only_with_focus_region_and_gate() {
    let mut f = Fixture::new();
    let d = delegate(Some(f.id), ConstraintKind::Lock, true);
    *d.region.borrow_mut() = Some(Region::from(Rect::new(20, 20, 40, 40)));
    assert!(f.add(&d));
    assert!(!f.constraints.is_locked());
    f.seat.cursor.set(p(125., 225.));
    f.seat.focus.set(None);
    f.update();
    assert!(!f.constraints.is_locked());
    f.seat.focus.set(Some(f.id));
    f.seat.gate.0.set(true);
    f.update();
    assert!(!f.constraints.is_locked());
    f.seat.gate.0.set(false);
    f.seat.drag.set(true);
    f.update();
    assert!(!f.constraints.is_locked());
    f.seat.drag.set(false);
    f.update();
    assert!(f.constraints.is_locked());
    // Active constraints do not require the pointer to reenter when a region changes.
    f.seat.cursor.set(p(100., 200.));
    f.update();
    assert!(f.constraints.is_locked());
    f.tree.set_hidden(f.id, true);
    f.update();
    assert!(!f.constraints.is_locked());
    assert_eq!(*d.events.borrow(), ["active", "broken"]);
}
#[test]
fn source_user_break_persists_until_a_click_on_constrained_surface() {
    let mut f = Fixture::new();
    let d = delegate(Some(f.id), ConstraintKind::Confine, true);
    assert!(f.add(&d));
    let n = Rc::new(Cell::new(0));
    let count = n.clone();
    let _sub = f
        .constraints
        .active_changed
        .connect(move |_| count.set(count.get() + 1));
    assert!(
        f.constraints
            .break_by_user_action(&mut f.tree, f.seat.as_ref())
    );
    f.update();
    assert!(f.constraints.active().is_none());
    f.constraints
        .on_pointer_pressed(&mut f.tree, f.seat.as_ref(), None);
    assert!(f.constraints.active().is_none());
    f.constraints
        .on_pointer_pressed(&mut f.tree, f.seat.as_ref(), Some(f.id));
    assert!(f.constraints.active().is_some());
    assert_eq!(*d.events.borrow(), ["active", "broken", "active"]);
    assert_eq!(n.get(), 2);
}
#[test]
fn source_confinement_clips_to_effective_region_and_slides_nearest_rectangle() {
    let mut f = Fixture::new();
    let d = delegate(Some(f.id), ConstraintKind::Confine, true);
    *d.region.borrow_mut() = Some(Region::from_rects(&[
        Rect::new(0, 0, 20, 20),
        Rect::new(40, 0, 20, 20),
    ]));
    assert!(f.add(&d));
    assert_eq!(
        f.constraints.confine(&f.tree, p(110., 210.), p(145., 215.)),
        p(145., 215.)
    );
    assert_eq!(
        f.constraints.confine(&f.tree, p(110., 210.), p(135., 215.)),
        p(120. - 1. / 256., 215.)
    );
    assert_eq!(
        f.constraints.confine(&f.tree, p(148., 208.), p(131., 240.)),
        p(140., 220. - 1. / 256.)
    );
    f.tree
        .set_external_input_region(f.id, Some(Region::from(Rect::new(0, 0, 15, 15))));
    assert_eq!(
        f.constraints.confine(&f.tree, p(110., 210.), p(145., 215.)),
        p(115. - 1. / 256., 215. - 1. / 256.)
    );
    f.tree
        .set_external_input_region(f.id, Some(Region::default()));
    assert_eq!(
        f.constraints.confine(&f.tree, p(110., 210.), p(145., 215.)),
        p(110., 210.)
    );
}
#[test]
fn source_lock_hint_warps_on_removal_and_break_even_if_warp_reenters() {
    let mut f = Fixture::new();
    let d = delegate(Some(f.id), ConstraintKind::Lock, true);
    d.hint.set(Some(p(7.5, 8.25)));
    assert!(f.add(&d));
    let points = Rc::new(RefCell::new(Vec::new()));
    let seen = points.clone();
    let weak = Rc::downgrade(&f.constraints);
    let seat = f.seat.clone();
    f.constraints.set_warp(Some(Rc::new(move |tree, location| {
        seen.borrow_mut().push(location);
        seat.cursor.set(location);
        if let Some(c) = weak.upgrade() {
            c.update(tree, seat.as_ref());
        }
    })));
    f.remove(&d);
    assert_eq!(*points.borrow(), [p(107.5, 208.25)]);
    assert!(f.constraints.active().is_none());
    assert_eq!(*d.events.borrow(), ["active"]); // client destruction is not a broken event
    assert!(f.add(&d));
    f.seat.pointer.set(None);
    f.update();
    assert_eq!(*points.borrow(), [p(107.5, 208.25), p(107.5, 208.25)]);
    assert_eq!(*d.events.borrow(), ["active", "active", "broken"]);
}
#[test]
fn source_duplicate_oneshot_and_surface_destruction_notifications() {
    let mut f = Fixture::new();
    let missing = delegate(None, ConstraintKind::Lock, true);
    assert!(!f.add(&missing));
    assert_eq!(*missing.events.borrow(), ["defunct"]);
    let first = delegate(Some(f.id), ConstraintKind::Lock, false);
    let other = delegate(Some(f.id), ConstraintKind::Confine, true);
    assert!(f.add(&first));
    assert!(!f.add(&other));
    assert_eq!(*other.events.borrow(), ["duplicate", "defunct"]);
    f.seat.pointer.set(None);
    f.update();
    assert_eq!(*first.events.borrow(), ["active", "broken", "defunct"]);
    f.seat.pointer.set(Some(f.id));
    let persistent = delegate(Some(f.id), ConstraintKind::Confine, true);
    assert!(f.add(&persistent));
    f.tree.destroy_surface(f.id);
    assert!(f.constraints.active().is_none());
    assert_eq!(*persistent.events.borrow(), ["active", "broken", "defunct"]);
    f.constraints.shutdown(&mut f.tree);
    assert_eq!(*persistent.events.borrow(), ["active", "broken", "defunct"]);
}

#[test]
fn source_pointer_constraint_accepts_focused_root_for_its_subsurface_not_other_window() {
    let mut f = Fixture::new();
    let child = f.tree.create_surface();
    let role = f.tree.create_subsurface(child, f.id).unwrap();
    f.tree.set_position(role, Point::new(5, 5));
    let b = buffer();
    f.tree
        .surface_mut(child)
        .unwrap()
        .attach(Some(&b), Point::default());
    f.tree.commit(child);
    f.tree.commit(f.id);
    f.seat.pointer.set(Some(child));
    let d = delegate(Some(child), ConstraintKind::Confine, true);
    assert!(f.add(&d));
    assert!(f.constraints.active().is_some());
    let other = f.tree.create_surface();
    f.seat.focus.set(Some(other));
    f.update();
    assert!(f.constraints.active().is_none());
    assert_eq!(*d.events.borrow(), ["active", "broken"]);
}
