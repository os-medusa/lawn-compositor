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
        seat::{Seat, TouchPoint},
        seat_observer::SeatObserver,
        session_gate::SessionGate,
        touch::Touch,
        touch_delegate::TouchDelegate,
        types::Timestamp,
    },
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeRef},
        scene::Scene,
    },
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
    let fd = unsafe { libc::memfd_create(c"seat-touch-test".as_ptr(), libc::MFD_CLOEXEC) };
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
#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Down(SurfaceId, i32, PointF),
    Motion(i32, PointF),
    Up(i32),
    Frame,
    Cancel,
    Destroy,
}
type MotionHook = Rc<dyn Fn(i32)>;
#[derive(Default)]
struct Recorder {
    events: RefCell<Vec<Event>>,
    accept: RefCell<Option<Vec<SurfaceId>>>,
    motion_hook: RefCell<Option<MotionHook>>,
}
impl TouchDelegate for Recorder {
    fn on_touch_destroying(&self, _: &Touch) {
        self.events.borrow_mut().push(Event::Destroy);
    }
    fn can_accept_touch_events_for_surface(&self, s: SurfaceId) -> bool {
        self.accept
            .borrow()
            .as_ref()
            .is_none_or(|ids| ids.contains(&s))
    }
    fn on_touch_down(&self, s: SurfaceId, _: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(Event::Down(s, id, l));
    }
    fn on_touch_motion(&self, _: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(Event::Motion(id, l));
        let hook = self.motion_hook.borrow().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }
    fn on_touch_up(&self, _: Timestamp, id: i32) {
        self.events.borrow_mut().push(Event::Up(id));
    }
    fn on_touch_cancel(&self) {
        self.events.borrow_mut().push(Event::Cancel);
    }
    fn on_touch_frame(&self) {
        self.events.borrow_mut().push(Event::Frame);
    }
}
impl Recorder {
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}
struct Fixture {
    scene: Scene,
    tree: Rc<RefCell<SurfaceHierarchy>>,
    seat: Rc<Seat>,
    buffers: Vec<Rc<dyn SurfaceBuffer>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let normal = scene.root().add_child(Node::new("normal")).unwrap();
        let tree = normal
            .with(SurfaceHierarchy::with_surface_container)
            .unwrap();
        Self {
            scene,
            tree: Rc::new(RefCell::new(tree)),
            seat: Seat::new(),
            buffers: Vec::new(),
        }
    }
    fn map(&mut self, id: SurfaceId, x: i32, y: i32, w: i32, h: i32) {
        let b = buffer(Size::new(w, h));
        let mut tree = self.tree.borrow_mut();
        tree.set_surface_position(id, Point::new(x, y));
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        tree.commit(id);
        self.buffers.push(b);
    }
    fn surface(&mut self, x: i32, y: i32) -> SurfaceId {
        let s = self.tree.borrow_mut().create_surface();
        self.map(s, x, y, 100, 100);
        s
    }
    fn touch(&self, accept: Option<Vec<SurfaceId>>) -> (Rc<Touch>, Rc<Recorder>) {
        let r = Rc::new(Recorder::default());
        *r.accept.borrow_mut() = accept;
        (Touch::new_for_seat(&self.seat, r.clone()), r)
    }
    fn down(&self, time: Timestamp, id: i32, x: f64, y: f64) {
        self.seat
            .on_touch_down(&mut self.tree.borrow_mut(), time, id, p(x, y));
    }
    fn motion(&self, time: Timestamp, id: i32, x: f64, y: f64) {
        self.seat
            .on_touch_motion(&self.tree.borrow(), time, id, p(x, y));
    }
    fn up(&self, time: Timestamp, id: i32) {
        self.seat.on_touch_up(&mut self.tree.borrow_mut(), time, id);
    }
    fn point(&self, root: SurfaceId, contact: Option<i32>) -> Option<TouchPoint> {
        self.seat
            .touch_point_on(&self.tree.borrow(), Some(root), contact)
    }
}
#[test]
fn original_seat_routes_touch_to_target_once_and_frames_per_client() {
    use Event::*;
    let mut f = Fixture::new();
    let a = f.surface(100, 100);
    let b = f.surface(300, 100);
    let (_a, first) = f.touch(Some(vec![a]));
    let (_b, second) = f.touch(Some(vec![b]));
    f.down(1, 1, 10., 10.);
    f.seat.on_touch_frame();
    assert!(first.take().is_empty() && second.take().is_empty());
    f.down(2, 2, 120., 110.);
    f.down(2, 3, 320., 120.);
    f.seat.on_touch_frame();
    assert_eq!(first.take(), [Down(a, 2, p(20., 10.)), Frame]);
    assert_eq!(second.take(), [Down(b, 3, p(20., 20.)), Frame]);
    f.motion(3, 2, 310., 120.);
    f.seat.on_touch_frame();
    assert_eq!(first.take(), [Motion(2, p(210., 20.)), Frame]);
    assert!(second.take().is_empty());
    f.up(4, 2);
    f.seat.on_touch_frame();
    assert_eq!(first.take(), [Up(2), Frame]);
    assert_eq!(f.point(a, Some(2)), None);
}
#[test]
fn original_seat_finds_newest_point_on_root_and_dispatched_contact() {
    let mut f = Fixture::new();
    let parent = f.tree.borrow_mut().create_surface();
    let child = f.tree.borrow_mut().create_surface();
    let role = f
        .tree
        .borrow_mut()
        .create_subsurface(child, parent)
        .unwrap();
    f.tree.borrow_mut().set_position(role, Point::new(50, 60));
    f.map(child, 0, 0, 40, 40);
    f.map(parent, 0, 0, 200, 200);
    let (_touch, r) = f.touch(None);
    f.down(1, 10, 60., 70.);
    f.down(2, 11, 10., 20.);
    assert_eq!(
        f.point(parent, None),
        Some(TouchPoint {
            id: 11,
            location: p(10., 20.)
        })
    );
    assert_eq!(
        f.point(parent, Some(10)),
        Some(TouchPoint {
            id: 10,
            location: p(60., 70.)
        })
    );
    assert_eq!(
        f.point(child, None),
        Some(TouchPoint {
            id: 10,
            location: p(60., 70.)
        })
    );
    let picked = Rc::new(RefCell::new(Vec::new()));
    let out = picked.clone();
    let seat = f.seat.clone();
    let tree = f.tree.clone();
    *r.motion_hook.borrow_mut() = Some(Rc::new(move |_| {
        out.borrow_mut()
            .push(seat.touch_point_on(&tree.borrow(), Some(parent), None));
    }));
    f.motion(3, 10, 65., 75.);
    assert_eq!(
        *picked.borrow(),
        [Some(TouchPoint {
            id: 10,
            location: p(65., 75.)
        })]
    );
    assert_eq!(
        f.point(parent, None),
        Some(TouchPoint {
            id: 11,
            location: p(10., 20.)
        })
    );
    f.tree.borrow_mut().destroy_surface(child);
    assert_eq!(f.point(child, Some(10)), None);
}
#[test]
fn original_taking_one_contact_cancels_its_clients_and_orphan_contacts_only() {
    use Event::*;
    let mut f = Fixture::new();
    let a = f.surface(0, 0);
    let b = f.surface(200, 0);
    let (ta, first) = f.touch(Some(vec![a]));
    let (tb, second) = f.touch(Some(vec![b]));
    f.down(1, 1, 10., 10.);
    f.down(1, 2, 20., 20.);
    f.down(1, 3, 210., 10.);
    f.seat.on_touch_frame();
    first.take();
    second.take();
    f.seat.take_touch_point(&mut f.tree.borrow_mut(), 1);
    assert_eq!(first.take(), [Cancel]);
    assert!(second.take().is_empty());
    assert!(!ta.tracks(1) && !ta.tracks(2) && tb.tracks(3));
    assert_eq!(f.point(a, None), None);
    assert_eq!(
        f.point(b, None),
        Some(TouchPoint {
            id: 3,
            location: p(210., 10.)
        })
    );
    f.seat.on_touch_cancel(&mut f.tree.borrow_mut());
    assert_eq!(second.take(), [Cancel]);
    assert_eq!(f.point(b, None), None);
}
struct Gate {
    root: NodeRef,
    allowed: SurfaceId,
}
impl SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        true
    }
    fn input_root(&self) -> Option<NodeRef> {
        Some(self.root.clone())
    }
    fn allows_focus(&self, s: Option<SurfaceId>) -> bool {
        s == Some(self.allowed)
    }
    fn allows_activation(&self) -> bool {
        false
    }
}
#[test]
fn source_restricted_touch_uses_only_secure_tree_and_shutdown_unregisters_device() {
    use Event::*;
    let mut f = Fixture::new();
    let normal = f.surface(0, 0);
    let secure = f.scene.root().add_child(Node::new("secure")).unwrap();
    let locked = f.surface(0, 0);
    f.tree
        .borrow_mut()
        .reparent_surface_node(locked, Some(&secure));
    f.seat.set_session_gate(Some(Rc::new(Gate {
        root: secure,
        allowed: locked,
    })));
    let (_desktop, desktop) = f.touch(Some(vec![normal]));
    let (lock, r) = f.touch(Some(vec![locked]));
    f.down(1, 1, 20., 20.);
    f.seat.on_touch_frame();
    assert!(desktop.take().is_empty());
    assert_eq!(r.take(), [Down(locked, 1, p(20., 20.)), Frame]);
    assert_eq!(f.point(normal, None), None);
    assert_eq!(
        f.point(locked, None),
        Some(TouchPoint {
            id: 1,
            location: p(20., 20.)
        })
    );
    lock.shutdown(&mut f.tree.borrow_mut());
    assert_eq!(r.take(), [Destroy]);
    f.down(2, 2, 30., 30.);
    f.seat.on_touch_frame();
    assert!(r.take().is_empty());
}
struct Capabilities(Cell<usize>);
impl SeatObserver for Capabilities {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_capabilities_changed(&self, _: &Seat) {
        self.0.set(self.0.get() + 1);
    }
}
#[test]
fn source_touch_capability_only_notifies_changes_and_shutdown_stops_routing() {
    let mut f = Fixture::new();
    let _s = f.surface(0, 0);
    let cap = Rc::new(Capabilities(Cell::new(0)));
    let erased: Rc<dyn SeatObserver> = cap.clone();
    f.seat.add_observer(&erased);
    assert!(!f.seat.has_touch());
    f.seat.set_has_touch(true);
    f.seat.set_has_touch(true);
    f.seat.set_has_touch(false);
    assert_eq!(cap.0.get(), 2);
    let (_t, r) = f.touch(None);
    f.seat.shutdown(&mut f.tree.borrow_mut());
    f.down(1, 1, 20., 20.);
    f.motion(2, 1, 30., 30.);
    f.up(3, 1);
    f.seat.on_touch_frame();
    assert!(r.take().is_empty());
}
