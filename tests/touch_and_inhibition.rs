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
        hit_test::find_target_surface,
        pointer_constraints::PointerConstraintSeat,
        session_gate::SessionGate,
        shortcuts_inhibition::{ShortcutsInhibition, ShortcutsInhibitorDelegate},
        touch::Touch,
        touch_delegate::TouchDelegate,
        types::Timestamp,
    },
    render::texture::PixelFormat,
    scene::{node::NodeRef, scene::Scene},
};
use lawn_toolkit::base::geometry::{Point, PointF, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"touch-model-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
struct Fixture {
    _scene: Scene,
    tree: SurfaceHierarchy,
    buffers: Vec<Rc<dyn SurfaceBuffer>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let tree = SurfaceHierarchy::with_surface_container(scene.root());
        Self {
            _scene: scene,
            tree,
            buffers: Vec::new(),
        }
    }
    fn map(&mut self, id: SurfaceId, position: Point, size: Size) {
        let b = buffer(size);
        self.tree.set_surface_position(id, position);
        self.tree
            .surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        self.tree.commit(id);
        self.buffers.push(b);
    }
    fn surface(&mut self, x: i32, y: i32) -> SurfaceId {
        let id = self.tree.create_surface();
        self.map(id, Point::new(x, y), Size::new(100, 100));
        id
    }
    fn down(&mut self, touch: &Rc<Touch>, stamp: Timestamp, id: i32, point: PointF) {
        let surface = find_target_surface(&self.tree, point).map(|t| t.surface);
        touch.on_touch_down(&mut self.tree, surface, stamp, id, point);
    }
}
#[derive(Clone, Debug, PartialEq)]
enum TouchEvent {
    Down(SurfaceId, Timestamp, i32, PointF),
    Motion(Timestamp, i32, PointF),
    Up(Timestamp, i32),
    Frame,
    Cancel,
    Destroy,
}
#[derive(Default)]
struct Recorder {
    events: RefCell<Vec<TouchEvent>>,
    acceptable: RefCell<Option<Vec<SurfaceId>>>,
}
impl TouchDelegate for Recorder {
    fn on_touch_destroying(&self, _: &Touch) {
        self.events.borrow_mut().push(TouchEvent::Destroy);
    }
    fn can_accept_touch_events_for_surface(&self, s: SurfaceId) -> bool {
        self.acceptable
            .borrow()
            .as_ref()
            .is_none_or(|ids| ids.contains(&s))
    }
    fn on_touch_down(&self, s: SurfaceId, t: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(TouchEvent::Down(s, t, id, l));
    }
    fn on_touch_up(&self, t: Timestamp, id: i32) {
        self.events.borrow_mut().push(TouchEvent::Up(t, id));
    }
    fn on_touch_motion(&self, t: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(TouchEvent::Motion(t, id, l));
    }
    fn on_touch_frame(&self) {
        self.events.borrow_mut().push(TouchEvent::Frame);
    }
    fn on_touch_cancel(&self) {
        self.events.borrow_mut().push(TouchEvent::Cancel);
    }
}
#[test]
fn original_touch_down_up_frame_only_for_delivered_contacts() {
    use TouchEvent::*;
    let mut f = Fixture::new();
    let s = f.surface(100, 100);
    let r = Rc::new(Recorder::default());
    let t = Touch::new(r.clone());
    f.down(&t, 1, 1, p(10., 10.));
    t.on_touch_frame();
    assert!(r.events.borrow().is_empty());
    f.down(&t, 2, 2, p(120., 110.));
    f.down(&t, 2, 3, p(130., 120.));
    t.on_touch_frame();
    t.on_touch_frame();
    // Repeated contact IDs are ignored and do not request a frame.
    f.down(&t, 3, 2, p(130., 120.));
    t.on_touch_frame();
    t.on_touch_up(&mut f.tree, 4, 2);
    t.on_touch_frame();
    t.on_touch_up(&mut f.tree, 5, 3);
    t.on_touch_frame();
    t.on_touch_up(&mut f.tree, 6, 3);
    t.on_touch_frame();
    assert_eq!(
        *r.events.borrow(),
        [
            Down(s, 2, 2, p(20., 10.)),
            Down(s, 2, 3, p(30., 20.)),
            Frame,
            Up(4, 2),
            Frame,
            Up(5, 3),
            Frame
        ]
    );
    assert!(!t.tracks(2));
    assert!(!t.tracks(3));
    f.tree.destroy_surface(s);
    assert_eq!(r.events.borrow().len(), 7);
}
#[test]
fn original_motion_stays_with_original_surface_even_when_moved() {
    use TouchEvent::*;
    let mut f = Fixture::new();
    let s = f.surface(100, 100);
    let _other = f.surface(300, 100);
    let r = Rc::new(Recorder::default());
    let t = Touch::new(r.clone());
    f.down(&t, 1, 1, p(110., 110.));
    t.on_touch_frame();
    t.on_touch_motion(&f.tree, 2, 1, p(310., 120.));
    t.on_touch_motion(&f.tree, 3, 1, p(50., 60.));
    t.on_touch_frame();
    t.on_touch_motion(&f.tree, 4, 7, p(120., 120.));
    t.on_touch_frame();
    f.tree.set_surface_position(s, Point::new(80, 90));
    t.on_touch_motion(&f.tree, 5, 1, p(110.25, 120.5));
    t.on_touch_frame();
    assert_eq!(
        *r.events.borrow(),
        [
            Down(s, 1, 1, p(10., 10.)),
            Frame,
            Motion(2, 1, p(210., 20.)),
            Motion(3, 1, p(-50., -40.)),
            Frame,
            Motion(5, 1, p(30.25, 30.5)),
            Frame
        ]
    );
}
#[test]
fn original_cancel_and_destroying_any_point_cancels_all_surfaces() {
    use TouchEvent::*;
    let mut f = Fixture::new();
    let a = f.surface(0, 0);
    let b = f.surface(200, 0);
    let r = Rc::new(Recorder::default());
    let t = Touch::new(r.clone());
    f.down(&t, 1, 1, p(10., 10.));
    f.down(&t, 1, 2, p(210., 10.));
    t.on_touch_frame();
    t.on_touch_cancel(&mut f.tree);
    t.on_touch_cancel(&mut f.tree);
    t.on_touch_frame();
    t.on_touch_up(&mut f.tree, 2, 1);
    t.on_touch_motion(&f.tree, 2, 2, p(10., 20.));
    t.on_touch_frame();
    assert_eq!(
        *r.events.borrow(),
        [
            Down(a, 1, 1, p(10., 10.)),
            Down(b, 1, 2, p(10., 10.)),
            Frame,
            Cancel
        ]
    );
    f.down(&t, 3, 3, p(10., 20.));
    f.down(&t, 3, 4, p(210., 20.));
    // Destruction before frame cancels both, suppressing that frame.
    f.tree.destroy_surface(a);
    t.on_touch_frame();
    assert!(!t.tracks(3) && !t.tracks(4));
    assert_eq!(r.events.borrow().last(), Some(&Cancel));
    let len = r.events.borrow().len();
    f.tree.destroy_surface(b);
    assert_eq!(r.events.borrow().len(), len);
}
#[test]
fn original_touch_ownership_subsurface_and_destroy_callback() {
    use TouchEvent::*;
    let mut f = Fixture::new();
    let parent = f.tree.create_surface();
    let child = f.tree.create_surface();
    let role = f.tree.create_subsurface(child, parent).unwrap();
    f.tree.set_position(role, Point::new(50, 60));
    f.map(child, Point::default(), Size::new(40, 40));
    f.map(parent, Point::default(), Size::new(200, 200));
    let r = Rc::new(Recorder::default());
    let t = Touch::new(r.clone());
    *r.acceptable.borrow_mut() = Some(vec![child]);
    f.down(&t, 1, 1, p(10., 10.));
    t.on_touch_frame();
    assert!(r.events.borrow().is_empty());
    f.down(&t, 2, 2, p(60., 70.));
    t.on_touch_frame();
    assert_eq!(*r.events.borrow(), [Down(child, 2, 2, p(10., 10.)), Frame]);
    t.shutdown(&mut f.tree);
    t.shutdown(&mut f.tree);
    f.tree.destroy_surface(child);
    assert_eq!(
        *r.events.borrow(),
        [Down(child, 2, 2, p(10., 10.)), Frame, Destroy]
    );
    drop(t);
    assert_eq!(r.events.borrow().len(), 3);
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
    focus: Cell<Option<SurfaceId>>,
    shutdown: Cell<bool>,
    gate: Gate,
}
impl PointerConstraintSeat for SeatView {
    fn was_shutdown(&self) -> bool {
        self.shutdown.get()
    }
    fn drag_grabs_input(&self) -> bool {
        false
    }
    fn session_restricts_input(&self) -> bool {
        self.gate.restricts_input()
    }
    fn pointer_focus(&self) -> Option<SurfaceId> {
        None
    }
    fn focused_surface(&self) -> Option<SurfaceId> {
        self.focus.get()
    }
    fn cursor_position(&self) -> PointF {
        PointF::default()
    }
}
struct Inhibitor {
    surface: Option<SurfaceId>,
    events: RefCell<Vec<&'static str>>,
}
impl ShortcutsInhibitorDelegate for Inhibitor {
    fn inhibited_surface(&self) -> Option<SurfaceId> {
        self.surface
    }
    fn on_inhibitor_activated(&self) {
        self.events.borrow_mut().push("active");
    }
    fn on_inhibitor_deactivated(&self) {
        self.events.borrow_mut().push("inactive");
    }
}
fn inhibitor(surface: Option<SurfaceId>) -> Rc<Inhibitor> {
    Rc::new(Inhibitor {
        surface,
        events: RefCell::default(),
    })
}
fn add(s: &Rc<ShortcutsInhibition>, f: &mut Fixture, seat: &SeatView, d: &Rc<Inhibitor>) -> bool {
    let erased: Rc<dyn ShortcutsInhibitorDelegate> = d.clone();
    s.add(&mut f.tree, seat, &erased)
}
#[test]
fn original_inhibition_follows_keyboard_focus_and_user_break_needs_click() {
    let mut f = Fixture::new();
    let a = f.surface(0, 0);
    let b = f.surface(200, 0);
    let seat = SeatView::default();
    let s = ShortcutsInhibition::new();
    let d = inhibitor(Some(a));
    seat.focus.set(Some(a));
    assert!(add(&s, &mut f, &seat, &d));
    assert!(s.is_active());
    seat.focus.set(Some(b));
    s.update(&mut f.tree, &seat);
    assert!(!s.is_active());
    seat.focus.set(Some(a));
    s.update(&mut f.tree, &seat);
    assert!(s.is_active());
    assert!(s.break_by_user_action(&mut f.tree, &seat));
    assert!(!s.is_active());
    seat.focus.set(Some(b));
    s.update(&mut f.tree, &seat);
    seat.focus.set(Some(a));
    s.update(&mut f.tree, &seat);
    assert!(!s.is_active());
    s.on_pointer_pressed(&mut f.tree, &seat, Some(b));
    assert!(!s.is_active());
    let child = f.tree.create_surface();
    f.tree.create_subsurface(child, a).unwrap();
    s.on_pointer_pressed(&mut f.tree, &seat, Some(child));
    assert!(s.is_active());
    assert_eq!(
        *d.events.borrow(),
        ["active", "inactive", "active", "inactive", "active"]
    );
    let duplicate = inhibitor(Some(a));
    assert!(!add(&s, &mut f, &seat, &duplicate));
    assert!(duplicate.events.borrow().is_empty());
}
#[test]
fn original_inhibition_secure_gate_shutdown_remove_and_surface_destroy() {
    let mut f = Fixture::new();
    let a = f.surface(0, 0);
    let b = f.surface(200, 0);
    let seat = SeatView::default();
    let s = ShortcutsInhibition::new();
    let d = inhibitor(Some(a));
    let e = inhibitor(Some(b));
    seat.focus.set(Some(a));
    assert!(add(&s, &mut f, &seat, &d));
    assert!(add(&s, &mut f, &seat, &e));
    seat.gate.0.set(true);
    s.update(&mut f.tree, &seat);
    assert!(!s.is_active());
    // Break while no inhibitor is active does not suppress the following focus.
    assert!(!s.break_by_user_action(&mut f.tree, &seat));
    seat.gate.0.set(false);
    s.update(&mut f.tree, &seat);
    assert!(s.is_active());
    seat.focus.set(Some(b));
    s.update(&mut f.tree, &seat);
    assert!(s.is_active());
    assert_eq!(
        *d.events.borrow(),
        ["active", "inactive", "active", "inactive"]
    );
    seat.shutdown.set(true);
    s.update(&mut f.tree, &seat);
    assert!(!s.is_active());
    seat.shutdown.set(false);
    s.update(&mut f.tree, &seat);
    assert!(s.is_active());
    f.tree.destroy_surface(b);
    assert!(!s.is_active());
    assert_eq!(
        *e.events.borrow(),
        ["active", "inactive", "active", "inactive"]
    );
    seat.focus.set(Some(a));
    s.update(&mut f.tree, &seat);
    assert!(s.is_active());
    let erased: Rc<dyn ShortcutsInhibitorDelegate> = d.clone();
    s.remove(&mut f.tree, &erased);
    assert!(!s.is_active());
    assert_eq!(d.events.borrow().last(), Some(&"active"));
    s.shutdown(&mut f.tree);
}
