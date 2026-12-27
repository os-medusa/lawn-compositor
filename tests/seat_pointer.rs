// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    core::client_work::ClientWorkScope,
    input::{
        cursor_shape::CursorShape,
        evdev_codes as ev,
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        pointer_gesture_delegate::{GestureType, GestureUpdate, PointerGestureDelegate},
        relative_pointer_delegate::{RelativeMotion, RelativePointerDelegate},
        seat::Seat,
        session_gate::SessionGate,
        types::{ButtonFlags, Timestamp},
    },
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        scene::Scene,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, RectF, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Enter(SurfaceId, PointF, ButtonFlags),
    Leave(SurfaceId),
    Motion(Timestamp, PointF),
    Button(Timestamp, ButtonFlags, bool),
    Scroll(Timestamp, PointF, bool),
    Stop(Timestamp),
    Frame,
    Destroy,
}
type ButtonHook = Rc<dyn Fn(bool)>;
#[derive(Default)]
struct Recorder {
    events: RefCell<Vec<Event>>,
    acceptable: RefCell<Option<Vec<SurfaceId>>>,
    hook: RefCell<Option<ButtonHook>>,
}
impl PointerDelegate for Recorder {
    fn on_pointer_destroying(&self, _: &Pointer) {
        self.events.borrow_mut().push(Event::Destroy);
    }
    fn can_accept_pointer_events_for_surface(&self, s: SurfaceId) -> bool {
        self.acceptable
            .borrow()
            .as_ref()
            .is_none_or(|ids| ids.contains(&s))
    }
    fn on_pointer_enter(&self, s: SurfaceId, l: PointF, b: ButtonFlags) {
        self.events.borrow_mut().push(Event::Enter(s, l, b));
    }
    fn on_pointer_leave(&self, s: SurfaceId) {
        self.events.borrow_mut().push(Event::Leave(s));
    }
    fn on_pointer_motion(&self, t: Timestamp, l: PointF) {
        self.events.borrow_mut().push(Event::Motion(t, l));
    }
    fn on_pointer_button(&self, t: Timestamp, b: ButtonFlags, pressed: bool) {
        self.events.borrow_mut().push(Event::Button(t, b, pressed));
        let hook = self.hook.borrow().clone();
        if let Some(hook) = hook {
            hook(pressed);
        }
    }
    fn on_pointer_scroll(&self, t: Timestamp, offset: PointF, discrete: bool) {
        self.events
            .borrow_mut()
            .push(Event::Scroll(t, offset, discrete));
    }
    fn on_finger_scroll_stop(&self, t: Timestamp) {
        self.events.borrow_mut().push(Event::Stop(t));
    }
    fn on_pointer_frame(&self) {
        self.events.borrow_mut().push(Event::Frame);
    }
}
impl Recorder {
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"seat-pointer-test".as_ptr(), libc::MFD_CLOEXEC) };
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
    normal: NodeRef,
    cursor: NodeRef,
    seat: Rc<Seat>,
    buffers: Vec<Rc<dyn SurfaceBuffer>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let normal = scene.root().add_child(Node::new("normal")).unwrap();
        let cursor = scene.root().add_child(Node::new("cursor")).unwrap();
        let tree = normal
            .with(SurfaceHierarchy::with_surface_container)
            .unwrap();
        let seat = Seat::new();
        seat.set_cursor_container(Some(cursor.clone()));
        Self {
            _scene: scene,
            tree,
            normal,
            cursor,
            seat,
            buffers: Vec::new(),
        }
    }
    fn map(&mut self, id: SurfaceId, pos: Point, size: Size) {
        let b = buffer(size);
        self.tree.set_surface_position(id, pos);
        self.tree
            .surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        self.tree.commit(id);
        self.buffers.push(b);
    }
    fn surface(&mut self, x: i32, y: i32, w: i32, h: i32) -> SurfaceId {
        let s = self.tree.create_surface();
        self.map(s, Point::new(x, y), Size::new(w, h));
        s
    }
    fn pointer(&self, acceptable: Option<Vec<SurfaceId>>) -> (Rc<Pointer>, Rc<Recorder>) {
        let r = Rc::new(Recorder::default());
        *r.acceptable.borrow_mut() = acceptable;
        (Pointer::new(&self.seat, r.clone()), r)
    }
    fn motion(&mut self, t: Timestamp, x: f64, y: f64) {
        self.seat.update_cursor_position(&mut self.tree, p(x, y));
        self.seat.begin_pointer_motion();
        self.seat
            .on_pointer_motion(&mut self.tree, t, p(x, y), None);
        self.seat.end_pointer_motion();
    }
    fn button(&mut self, t: Timestamp, x: f64, y: f64, button: u32, pressed: bool) {
        self.seat
            .on_pointer_button(&mut self.tree, t, p(x, y), button, pressed);
    }
}
#[test]
fn original_pointer_enter_motion_leave_and_viewport_local_coordinates() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface(100, 100, 400, 200);
    let surface = f.tree.surface_mut(s).unwrap();
    surface.set_buffer_scale(2);
    surface.set_crop(Some(RectF::new(25., 10., 100., 50.)));
    surface.set_viewport(Some(Size::new(200, 100)));
    f.tree.commit(s);
    let (pointer, r) = f.pointer(None);
    f.motion(1, 10., 10.);
    assert!(r.take().is_empty());
    f.motion(2, 120., 110.);
    assert_eq!(r.take(), [Enter(s, p(20., 10.), 0), Frame]);
    f.motion(3, 130.5, 115.25);
    assert_eq!(r.take(), [Motion(3, p(30.5, 15.25)), Frame]);
    f.motion(4, 130.5, 115.25);
    assert!(r.take().is_empty());
    f.motion(5, 300., 200.);
    assert_eq!(r.take(), [Leave(s), Frame]);
    assert_eq!(pointer.focused_surface(), None);
}
#[test]
fn original_mouse_motion_hit_tests_once_for_all_resource_handlers() {
    struct Count(Rc<Cell<usize>>);
    impl NodeBehavior for Count {
        fn accepts_input(&self, _: PointF) -> bool {
            self.0.set(self.0.get() + 1);
            true
        }
    }
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 100, 100);
    let node = f.tree.surface_node(s).unwrap();
    let counter = Rc::new(Cell::new(0));
    let container = Node::with_behavior("counter", Rc::new(Count(counter.clone())));
    let owner = f.normal.with(|n| n.remove_child(&node)).flatten().unwrap();
    container.add_child(owner).unwrap();
    f.normal.with(|n| n.add_child(container).unwrap());
    let (_one, a) = f.pointer(None);
    let (_two, b) = f.pointer(None);
    f.motion(1, 20., 20.);
    assert_eq!(counter.get(), 1);
    assert_eq!(a.take(), b.take());
}
#[test]
fn original_grab_local_motion_and_every_button_release() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface(100, 100, 50, 40);
    let other = f.surface(0, 0, 80, 80);
    let (first, r) = f.pointer(Some(vec![s]));
    let (second, b) = f.pointer(Some(vec![other]));
    f.motion(1, 120., 110.);
    r.take();
    b.take();
    f.button(2, 120., 110., ev::BTN_LEFT, true);
    assert_eq!(f.seat.pointer_grab_surface(), Some(s));
    assert_eq!(r.take(), [Button(2, 1, true), Frame]);
    f.motion(3, 10., 20.);
    assert_eq!(r.take(), [Motion(3, p(-90., -80.)), Frame]);
    assert!(b.take().is_empty());
    assert_eq!(first.focused_surface(), Some(s));
    assert_eq!(second.focused_surface(), None);
    f.button(4, 10., 20., ev::BTN_RIGHT, true);
    f.button(5, 10., 20., ev::BTN_RIGHT, false);
    assert_eq!(f.seat.pointer_grab_surface(), Some(s));
    f.button(6, 10., 20., ev::BTN_LEFT, false);
    assert_eq!(f.seat.pointer_grab_surface(), None);
    assert_eq!(f.seat.pressed_buttons(), 0);
    assert_eq!(
        r.take(),
        [
            Button(4, 2, true),
            Frame,
            Button(5, 2, false),
            Frame,
            Button(6, 1, false),
            Frame
        ]
    );
    f.motion(7, 11., 20.);
    assert_eq!(r.take(), [Leave(s), Frame]);
    assert_eq!(b.take(), [Enter(other, p(11., 20.), 0), Frame]);
}
#[test]
fn original_enter_reports_buttons_held_and_paired_release_only_delivered_flags() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 100, 100);
    let other = f.surface(200, 0, 100, 100);
    let (_a, r) = f.pointer(Some(vec![s]));
    let (_b, b) = f.pointer(Some(vec![other]));
    f.seat.update_pointer_button_state(ev::BTN_RIGHT, true);
    f.motion(1, 50., 50.);
    assert_eq!(r.take(), [Enter(s, p(50., 50.), 2), Frame]);
    f.button(2, 50., 50., ev::BTN_LEFT, true);
    r.take();
    // Consumed release must not retarget, or release a button this client never received.
    f.seat.release_pointer_button(&mut f.tree, 3, ev::BTN_RIGHT);
    assert!(r.take().is_empty());
    f.seat.release_pointer_button(&mut f.tree, 4, ev::BTN_LEFT);
    assert_eq!(r.take(), [Button(4, 1, false), Frame]);
    assert!(b.take().is_empty());
    f.seat.release_pointer_button(&mut f.tree, 5, ev::BTN_LEFT);
    assert!(r.take().is_empty());
    assert_eq!(f.seat.pressed_buttons(), 0);
}
#[test]
fn original_client_cursor_role_hotspot_surface_detach_and_explicit_hide() {
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 200, 200);
    let image = f.surface(0, 0, 24, 24);
    let (pointer, r) = f.pointer(None);
    pointer.set_cursor(&mut f.tree, Some(image), Point::new(4, 4));
    assert!(pointer.cursor_surface().is_none());
    assert!(!pointer.has_cursor_request());
    f.motion(1, 50., 60.);
    r.take();
    pointer.set_cursor(&mut f.tree, Some(image), Point::new(4, 4));
    assert_eq!(pointer.focused_surface(), Some(s));
    assert_eq!(pointer.cursor_surface(), Some(image));
    assert!(f.tree.has_role(image));
    assert_eq!(f.tree.position(image), Some(Point::new(46, 56)));
    let node = f.tree.surface_node(image).unwrap();
    assert_eq!(node.with(NodeView::parent), Some(Some(f.cursor.clone())));
    assert!(f.tree.create_subsurface(image, s).is_none());
    f.seat.update_cursor_position(&mut f.tree, p(100.25, 90.75));
    assert_eq!(f.tree.position(image), Some(Point::new(96, 87)));
    assert!(r.take().is_empty()); // physical cursor positioning does not send client motion
    pointer.set_cursor(&mut f.tree, None, Point::default());
    assert!(pointer.has_cursor_request());
    assert!(f.seat.has_client_cursor_request());
    assert!(!f.seat.has_client_cursor());
    assert!(f.tree.has_role(image));
    assert!(!f.tree.auxiliary_role_active(
        image,
        lawn_compositor::compositor::sub_surface::AuxiliaryRoleKind::Cursor
    ));
    assert_eq!(node.with(NodeView::parent), Some(None));
    assert!(node.is_alive());
    pointer.set_cursor_shape(&mut f.tree, CursorShape::Text);
    assert_eq!(f.seat.client_cursor_shape(), Some(CursorShape::Text));
    pointer.set_cursor(&mut f.tree, Some(image), Point::new(1, 2));
    assert!(f.seat.client_cursor_shape().is_none());
    f.motion(2, 250., 250.);
    assert!(pointer.cursor_surface().is_none());
    assert!(!f.seat.has_client_cursor_request());
    assert_eq!(node.with(NodeView::parent), Some(None));
}
#[test]
fn original_cursor_surface_with_role_is_rejected_and_destruction_clears_request() {
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 100, 100);
    let child = f.tree.create_surface();
    let _role = f.tree.create_subsurface(child, s).unwrap();
    let (pointer, _) = f.pointer(None);
    f.motion(1, 50., 50.);
    pointer.set_cursor(&mut f.tree, Some(child), Point::default());
    assert!(pointer.cursor_surface().is_none());
    let image = f.surface(300, 300, 24, 24);
    pointer.set_cursor(&mut f.tree, Some(image), Point::default());
    assert!(f.seat.has_client_cursor_request());
    f.tree.destroy_surface(image);
    assert!(!f.seat.has_client_cursor_request());
    assert!(pointer.cursor_surface().is_none());
    f.button(2, 50., 50., ev::BTN_LEFT, true);
    f.tree.destroy_surface(s);
    assert_eq!(f.seat.pointer_grab_surface(), None);
    assert_eq!(f.seat.pointer_focus(), None);
}
#[test]
fn cursor_surface_motion_damages_scene_as_client_work_without_leaking_scope() {
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 200, 200);
    let image = f.surface(300, 300, 24, 24);
    let (pointer, r) = f.pointer(None);
    f.motion(1, 50., 60.);
    assert_eq!(pointer.focused_surface(), Some(s));
    pointer.set_cursor(&mut f.tree, Some(image), Point::new(4, 4));
    r.take();

    // Native output scheduling observes this same root change callback.
    let changes = Rc::new(RefCell::new(Vec::new()));
    f._scene.root().set_change_callback(Some(Rc::new({
        let changes = changes.clone();
        move || changes.borrow_mut().push(ClientWorkScope::active())
    })));
    f.seat.update_cursor_position(&mut f.tree, p(100.25, 90.75));
    assert_eq!(f.tree.position(image), Some(Point::new(96, 87)));
    assert!(r.take().is_empty());
    assert!(
        !changes.borrow().is_empty(),
        "cursor still damages its output"
    );
    assert!(changes.borrow().iter().all(|&client| client));
    assert!(!ClientWorkScope::active());

    // A following ordinary compositor mutation keeps its own attribution.
    changes.borrow_mut().clear();
    f.tree.set_surface_position(s, Point::new(20, 30));
    assert!(!changes.borrow().is_empty());
    assert!(changes.borrow().iter().all(|&client| !client));
}
#[derive(Default)]
struct Relative(RefCell<Vec<(Timestamp, RelativeMotion)>>);
impl RelativePointerDelegate for Relative {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn on_pointer_relative_motion(&self, t: Timestamp, m: &RelativeMotion) {
        self.0.borrow_mut().push((t, *m));
    }
}
#[derive(Clone, Debug, PartialEq)]
enum GestureEvent {
    Begin(SurfaceId, u32),
    Update(GestureUpdate),
    End(bool),
}
struct Gesture {
    kind: GestureType,
    events: RefCell<Vec<GestureEvent>>,
}
impl PointerGestureDelegate for Gesture {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn gesture_type(&self) -> GestureType {
        self.kind
    }
    fn on_pointer_gesture_begin(&self, _: Timestamp, s: SurfaceId, f: u32) {
        self.events.borrow_mut().push(GestureEvent::Begin(s, f));
    }
    fn on_pointer_gesture_update(&self, _: Timestamp, u: &GestureUpdate) {
        self.events.borrow_mut().push(GestureEvent::Update(*u));
    }
    fn on_pointer_gesture_end(&self, _: Timestamp, c: bool) {
        self.events.borrow_mut().push(GestureEvent::End(c));
    }
}
#[test]
fn source_relative_motion_at_stationary_edge_and_gesture_lifetime() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface(0, 0, 100, 100);
    let (pointer, r) = f.pointer(None);
    let relative = Rc::new(Relative::default());
    let erased: Rc<dyn RelativePointerDelegate> = relative.clone();
    pointer.add_relative_pointer_delegate(&erased);
    let gesture = Rc::new(Gesture {
        kind: GestureType::Pinch,
        events: RefCell::default(),
    });
    let erased: Rc<dyn PointerGestureDelegate> = gesture.clone();
    pointer.add_gesture_delegate(&erased);
    f.motion(1, 50., 50.);
    r.take();
    let motion = RelativeMotion {
        delta: p(4., 3.),
        unaccelerated: p(2., 1.),
    };
    f.seat
        .on_pointer_motion(&mut f.tree, 2, p(50., 50.), Some(&motion));
    assert_eq!(r.take(), [Frame]);
    assert_eq!(*relative.0.borrow(), [(2, motion)]);
    f.seat
        .on_pointer_axis(&mut f.tree, 3, p(50., 50.), p(0., 10.), true);
    f.seat.on_pointer_axis_stop(&mut f.tree, 4, p(50., 50.));
    assert_eq!(
        r.take(),
        [Scroll(3, p(0., 10.), true), Frame, Stop(4), Frame]
    );
    f.seat
        .on_pointer_gesture_begin(&mut f.tree, 5, p(50., 50.), GestureType::Pinch, 2);
    let update = GestureUpdate {
        delta: p(1., 1.),
        scale: 1.5,
        rotation: 10.,
        ..Default::default()
    };
    f.seat
        .on_pointer_gesture_update(6, GestureType::Pinch, &update);
    f.seat
        .on_pointer_gesture_update(6, GestureType::Swipe, &update);
    f.motion(7, 200., 200.);
    assert_eq!(
        *gesture.events.borrow(),
        [
            GestureEvent::Begin(s, 2),
            GestureEvent::Update(update),
            GestureEvent::End(true)
        ]
    );
}
#[test]
fn source_paired_release_can_request_destruction_without_a_trailing_frame() {
    use Event::*;
    let mut f = Fixture::new();
    let _s = f.surface(0, 0, 100, 100);
    let (pointer, r) = f.pointer(None);
    f.motion(1, 50., 50.);
    f.button(2, 50., 50., ev::BTN_LEFT, true);
    r.take();
    let weak = Rc::downgrade(&pointer);
    *r.hook.borrow_mut() = Some(Rc::new(move |pressed| {
        if !pressed {
            if let Some(pointer) = weak.upgrade() {
                pointer.request_destroy();
            }
        }
    }));
    f.seat.release_pointer_button(&mut f.tree, 3, ev::BTN_LEFT);
    assert_eq!(r.take(), [Button(3, 1, false), Destroy]);
    assert_eq!(f.seat.pressed_buttons(), 0);
    assert_eq!(f.seat.pointer_focus(), None);
}
struct Gate {
    root: NodeRef,
    surface: SurfaceId,
}
impl SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        true
    }
    fn input_root(&self) -> Option<NodeRef> {
        Some(self.root.clone())
    }
    fn allows_focus(&self, surface: Option<SurfaceId>) -> bool {
        surface == Some(self.surface)
    }
    fn allows_activation(&self) -> bool {
        false
    }
}
#[test]
fn restricted_pointer_root_and_button_grab_never_target_desktop() {
    let mut f = Fixture::new();
    let desktop = f.surface(0, 0, 200, 200);
    let secure = f._scene.root().add_child(Node::new("secure")).unwrap();
    let lock = f.surface(0, 0, 200, 200);
    f.tree.reparent_surface_node(lock, Some(&secure));
    f.seat.set_session_gate(Some(Rc::new(Gate {
        root: secure,
        surface: lock,
    })));
    let (_a, a) = f.pointer(Some(vec![desktop]));
    let (b, events) = f.pointer(Some(vec![lock]));
    f.motion(1, 30., 30.);
    f.button(2, 30., 30., ev::BTN_LEFT, true);
    assert!(a.take().is_empty());
    assert_eq!(b.focused_surface(), Some(lock));
    assert_eq!(f.seat.pointer_grab_surface(), Some(lock));
    assert!(
        events
            .take()
            .iter()
            .any(|e| matches!(e, Event::Button(2, 1, true)))
    );
}

#[test]
fn actual_seat_pointer_focus_activates_source_constraint_and_user_break() {
    use lawn_compositor::input::pointer_constraint_delegate::{
        ConstraintKind, PointerConstraintDelegate,
    };
    use lawn_toolkit::base::region::Region;
    struct Lock(SurfaceId, RefCell<Vec<&'static str>>);
    impl PointerConstraintDelegate for Lock {
        fn kind(&self) -> ConstraintKind {
            ConstraintKind::Lock
        }
        fn on_constraint_activated(&self) {
            self.1.borrow_mut().push("lock");
        }
        fn on_already_constrained(&self) {}
        fn on_constraint_broken(&self) {
            self.1.borrow_mut().push("broken");
        }
        fn on_defunct(&self) {}
        fn is_persistent(&self) -> bool {
            true
        }
        fn constrained_surface(&self) -> Option<SurfaceId> {
            Some(self.0)
        }
        fn region(&self) -> Option<Region> {
            None
        }
        fn cursor_position_hint(&self) -> Option<PointF> {
            None
        }
    }
    let mut f = Fixture::new();
    let id = f.surface(0, 0, 100, 100);
    let (_pointer, _) = f.pointer(None);
    f.seat.set_focused_surface(&mut f.tree, Some(id), false);
    let lock = Rc::new(Lock(id, RefCell::default()));
    let erased: Rc<dyn PointerConstraintDelegate> = lock.clone();
    assert!(
        f.seat
            .pointer_constraints()
            .add(&mut f.tree, f.seat.as_ref(), &erased)
    );
    assert!(!f.seat.pointer_constraints().is_locked());
    f.motion(1, 30., 30.);
    assert!(f.seat.pointer_constraints().is_locked());
    assert!(f.seat.break_input_capture(&mut f.tree));
    assert!(!f.seat.pointer_constraints().is_locked());
    f.motion(2, 30., 30.);
    assert!(!f.seat.pointer_constraints().is_locked());
    f.button(3, 30., 30., ev::BTN_LEFT, true);
    assert!(f.seat.pointer_constraints().is_locked());
    assert_eq!(*lock.1.borrow(), ["lock", "broken", "lock"]);
}
