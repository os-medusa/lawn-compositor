// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Original Cutefish tests/input_test.cpp and tests/touch_test.cpp physical
// input boundary cases with the actual Seat and mutable surface hierarchy.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{
        evdev_codes as ev,
        event_sink::EventSink,
        gesture_filter::GestureFilter,
        input_manager::{DisplayInput, InputManager},
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        pointer_gesture_delegate::{GestureType, GestureUpdate},
        relative_pointer_delegate::{RelativeMotion, RelativePointerDelegate},
        seat::Seat,
        session_gate::SessionGate,
        touch::Touch,
        touch_delegate::TouchDelegate,
        types::{
            ButtonFlags, KeyRepeatSettings, KeyboardModifierLayout, KeyboardModifiers,
            ShortcutConvention, Timestamp,
        },
    },
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeRef},
        scene::Scene,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    rc::Rc,
};
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    let fd =
        rustix::fs::memfd_create("input-manager-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let file = File::from(fd);
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    dispatcher: SurfaceDispatcher,
    seat: Rc<Seat>,
    input: Rc<InputManager>,
    cursor: NodeRef,
    buffers: RefCell<Vec<Rc<dyn SurfaceBuffer>>>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let normal = scene.root().add_child(Node::new("surfaces")).unwrap();
        let cursor = scene.root().add_child(Node::new("cursor")).unwrap();
        let dispatcher = normal
            .with(|n| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), n))
            .unwrap();
        let seat = Seat::new();
        seat.set_cursor_container(Some(cursor.clone()));
        let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
        Self {
            main,
            _scene: scene,
            dispatcher,
            seat,
            input,
            cursor,
            buffers: RefCell::default(),
        }
    }
    fn edit<R>(&self, f: impl FnOnce(&mut SurfaceHierarchy) -> R) -> R {
        self.dispatcher.mutate(f).unwrap()
    }
    fn surface(&self, rect: Rect) -> SurfaceId {
        let b = buffer(rect.size());
        let id = self.edit(|t| {
            let id = t.create_surface();
            t.set_surface_position(id, rect.top_left());
            t.surface_mut(id)
                .unwrap()
                .attach(Some(&b), Point::default());
            t.commit(id);
            id
        });
        self.buffers.borrow_mut().push(b);
        id
    }
    fn pointer(&self, accept: Option<Vec<SurfaceId>>) -> (Rc<Pointer>, Rc<Recorder>) {
        let r = Rc::new(Recorder {
            accept,
            ..Default::default()
        });
        (Pointer::new(&self.seat, r.clone()), r)
    }
    fn touch(&self, accept: Option<Vec<SurfaceId>>) -> (Rc<Touch>, Rc<Recorder>) {
        let r = Rc::new(Recorder {
            accept,
            ..Default::default()
        });
        (Touch::new_for_seat(&self.seat, r.clone()), r)
    }
    fn keyboard(&self, accept: Option<Vec<SurfaceId>>) -> (Rc<Keyboard>, Rc<Recorder>) {
        let r = Rc::new(Recorder {
            accept,
            ..Default::default()
        });
        (self.edit(|t| Keyboard::new(t, &self.seat, r.clone())), r)
    }
    fn focus(&self, id: SurfaceId) {
        self.edit(|t| self.seat.set_focused_surface(t, Some(id), false));
    }
}
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Enter(SurfaceId, PointF, ButtonFlags),
    Leave(SurfaceId),
    Motion(PointF),
    Button(ButtonFlags, bool),
    Scroll,
    Stop,
    Frame,
    Down(SurfaceId, i32, PointF),
    TouchMotion(i32, PointF),
    Up(i32),
    Cancel,
    Key(u32, bool),
    KeyEnter(SurfaceId, Vec<u32>),
    KeyLeave(SurfaceId),
}
#[derive(Default)]
struct Recorder {
    events: RefCell<Vec<Event>>,
    accept: Option<Vec<SurfaceId>>,
}
impl Recorder {
    fn accepts(&self, id: SurfaceId) -> bool {
        self.accept.as_ref().is_none_or(|ids| ids.contains(&id))
    }
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}
impl PointerDelegate for Recorder {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn can_accept_pointer_events_for_surface(&self, id: SurfaceId) -> bool {
        self.accepts(id)
    }
    fn on_pointer_enter(&self, id: SurfaceId, location: PointF, buttons: ButtonFlags) {
        self.events
            .borrow_mut()
            .push(Event::Enter(id, location, buttons));
    }
    fn on_pointer_leave(&self, id: SurfaceId) {
        self.events.borrow_mut().push(Event::Leave(id));
    }
    fn on_pointer_motion(&self, _: Timestamp, location: PointF) {
        self.events.borrow_mut().push(Event::Motion(location));
    }
    fn on_pointer_button(&self, _: Timestamp, buttons: ButtonFlags, p: bool) {
        self.events.borrow_mut().push(Event::Button(buttons, p));
    }
    fn on_pointer_scroll(&self, _: Timestamp, _: PointF, _: bool) {
        self.events.borrow_mut().push(Event::Scroll);
    }
    fn on_finger_scroll_stop(&self, _: Timestamp) {
        self.events.borrow_mut().push(Event::Stop);
    }
    fn on_pointer_frame(&self) {
        self.events.borrow_mut().push(Event::Frame);
    }
}
impl TouchDelegate for Recorder {
    fn on_touch_destroying(&self, _: &Touch) {}
    fn can_accept_touch_events_for_surface(&self, id: SurfaceId) -> bool {
        self.accepts(id)
    }
    fn on_touch_down(&self, s: SurfaceId, _: Timestamp, id: i32, location: PointF) {
        self.events.borrow_mut().push(Event::Down(s, id, location));
    }
    fn on_touch_motion(&self, _: Timestamp, id: i32, location: PointF) {
        self.events
            .borrow_mut()
            .push(Event::TouchMotion(id, location));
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
impl KeyboardDelegate for Recorder {
    fn can_accept_keyboard_events_for_surface(&self, id: SurfaceId) -> bool {
        self.accepts(id)
    }
    fn on_keyboard_enter(&self, id: SurfaceId, keys: &PressedKeys) {
        self.events
            .borrow_mut()
            .push(Event::KeyEnter(id, keys.keys().copied().collect()));
    }
    fn on_keyboard_leave(&self, id: SurfaceId) {
        self.events.borrow_mut().push(Event::KeyLeave(id));
    }
    fn on_keyboard_key(&self, _: Timestamp, code: u32, pressed: bool) -> u32 {
        self.events.borrow_mut().push(Event::Key(code, pressed));
        123
    }
    fn on_keyboard_modifiers(&self, _: KeyboardModifiers) {}
    fn on_key_repeat_settings_changed(&self, _: KeyRepeatSettings) {}
    fn on_keyboard_layout_updated(&self, _: &str) {}
}
#[test]
fn source_bounds_primary_reprobe_shared_edges_and_device_scale() {
    let f = Fixture::new();
    let i = &f.input;
    f.edit(|t| {
        i.set_bounds(t, Size::new(800, 600));
        i.warp_pointer(t, p(400., 300.));
        i.on_pointer_motion(t, 1, p(-1000., -1000.), p(-1000., -1000.));
        assert_eq!(i.pointer_position(), p(0., 0.));
        i.on_pointer_motion(t, 2, p(5000., 5000.), p(5000., 5000.));
        assert_eq!(i.pointer_position(), p(799., 599.));
        i.set_topology(
            t,
            &[Rect::new(-200, 0, 200, 100), Rect::new(0, 0, 300, 200)],
            Rect::new(0, 0, 300, 200),
        );
        assert_eq!(i.pointer_position(), p(150., 100.));
        i.warp_pointer(t, p(-100., 50.));
        i.set_topology(
            t,
            &[Rect::new(-200, 0, 200, 100), Rect::new(0, 0, 400, 300)],
            Rect::new(0, 0, 400, 300),
        );
        assert_eq!(i.pointer_position(), p(-100., 50.));
        i.set_topology(
            t,
            &[Rect::new(-200, 0, 200, 100), Rect::new(0, 40, 300, 200)],
            Rect::default(),
        );
        i.warp_pointer(t, p(-10., 50.));
        i.on_pointer_motion(t, 3, p(20., 0.), p(20., 0.));
        assert_eq!(i.pointer_position(), p(10., 50.));
        i.warp_pointer(t, p(-10., 10.));
        i.on_pointer_motion(t, 4, p(20., 0.), p(20., 0.));
        assert_eq!(i.pointer_position(), p(-1., 10.));
        i.warp_pointer(t, p(150., 500.));
        assert_eq!(i.pointer_position(), p(150., 239.));
        i.set_device_scale(2.);
        i.set_topology(
            t,
            &[Rect::new(0, 0, 100, 100), Rect::new(100, 0, 100, 100)],
            Rect::default(),
        );
        i.warp_pointer(t, p(50., 50.));
        i.on_pointer_motion(t, 5, p(25., 0.), p(25., 0.));
        assert_eq!(i.pointer_position(), p(75., 50.));
        i.set_bounds(t, Size::new(800, 600));
        i.set_device_bounds(Size::new(1600, 1200));
        i.warp_pointer(t, p(50., 50.));
        i.on_pointer_motion(t, 6, p(50., 0.), p(50., 0.));
        assert_eq!(i.pointer_position(), p(75., 50.));
        i.warp_pointer(t, p(5000., 5000.));
        assert_eq!(i.pointer_position(), p(799.5, 599.5));
    });
    let f = Fixture::new();
    let i = &f.input;
    f.edit(|t| {
        i.set_topology(t, &[Rect::new(0, 0, 2160, 1440)], Rect::default());
        assert_eq!(i.pointer_position(), p(1080., 720.));
        i.set_topology(t, &[], Rect::default());
        i.set_topology(t, &[Rect::new(0, 0, 1440, 960)], Rect::default());
        assert_eq!(i.pointer_position(), p(720., 480.));
        i.warp_pointer(t, p(1200., 60.));
        i.set_topology(t, &[Rect::new(0, 0, 1080, 720)], Rect::default());
        assert_eq!(i.pointer_position(), p(900., 45.));
        i.set_topology(t, &[], Rect::default());
        i.set_topology(t, &[Rect::new(0, 0, 1080, 720)], Rect::default());
        assert_eq!(i.pointer_position(), p(900., 45.));
    });
}
#[test]
fn source_normalized_pointer_keeps_desktop_origin_and_current_mode_hits() {
    let f = Fixture::new();
    let i = &f.input;
    f.edit(|t| {
        i.set_device_bounds(Size::new(1920, 1200));
        i.set_device_scale(2.);
        i.set_topology(
            t,
            &[Rect::new(-960, 0, 960, 600), Rect::new(0, 0, 960, 600)],
            Rect::default(),
        );
        i.on_pointer_motion_normalized(t, 1, p(0.25, 0.5));
        assert_eq!(i.pointer_position(), p(-480., 300.));
        i.on_pointer_motion_normalized(t, 2, p(0.75, 0.5));
        assert_eq!(i.pointer_position(), p(480., 300.));
        i.on_pointer_motion_normalized(t, 3, p(1., 1.));
        assert_eq!(i.pointer_position(), p(959., 599.));
    });
    for size in [
        Size::new(1280, 800),
        Size::new(1920, 1200),
        Size::new(960, 600),
        Size::new(1280, 800),
    ] {
        let target = Point::new(size.width * 3 / 4, size.height * 3 / 4);
        let surface = f.surface(Rect::new(target.x - 10, target.y - 10, 20, 20));
        let (_pointer, r) = f.pointer(Some(vec![surface]));
        f.edit(|t| {
            i.set_device_scale(1.);
            i.set_topology(t, &[Rect::from(size)], Rect::default());
            i.on_pointer_motion_normalized(t, 1, p(0.75, 0.75));
            assert_eq!(i.pointer_position(), PointF::from(target));
            i.on_pointer_button(t, 2, ev::BTN_LEFT, true);
            i.on_pointer_button(t, 3, ev::BTN_LEFT, false);
        });
        let e = r.take();
        assert!(e.contains(&Event::Enter(surface, p(10., 10.), 0)));
        assert!(e.contains(&Event::Button(1, true)) && e.contains(&Event::Button(1, false)));
        f.edit(|t| t.destroy_surface(surface));
    }
}
#[test]
fn source_touch_hover_synthesized_motion_and_original_grab() {
    let f = Fixture::new();
    let i = &f.input;
    let (_pointer, r) = f.pointer(None);
    f.edit(|t| {
        i.set_bounds(t, Size::new(800, 600));
        i.on_pointer_motion_absolute(t, 0, p(100., 100.));
    });
    assert!(r.take().is_empty());
    let surface = f.surface(Rect::new(0, 0, 400, 300));
    i.synthesize_motion();
    i.synthesize_motion();
    assert!(r.take().is_empty());
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(
        r.take(),
        vec![Event::Enter(surface, p(100., 100.), 0), Event::Frame]
    );
    f.edit(|t| {
        i.on_touch_down(t, 1, 1, p(0.5, 0.5));
        i.on_touch_up(t, 2, 1);
        i.on_touch_frame(2);
    });
    assert!(f.seat.cursor_hidden_by_touch());
    assert_eq!(r.take(), vec![Event::Leave(surface), Event::Frame]);
    f.edit(|t| i.on_pointer_axis(t, 3, p(0., 10.), true));
    assert!(!f.seat.cursor_hidden_by_touch());
    assert_eq!(
        r.take(),
        vec![
            Event::Enter(surface, p(100., 100.), 0),
            Event::Frame,
            Event::Scroll,
            Event::Frame
        ]
    );
    f.edit(|t| {
        i.on_touch_down(t, 4, 1, p(0.5, 0.5));
        i.on_touch_up(t, 5, 1);
    });
    r.take();
    f.edit(|t| i.on_pointer_button(t, 6, ev::BTN_LEFT, true));
    assert!(!f.seat.cursor_hidden_by_touch());
    assert_eq!(
        r.take(),
        vec![
            Event::Enter(surface, p(100., 100.), 1),
            Event::Frame,
            Event::Button(1, true),
            Event::Frame
        ]
    );
    let _above = f.surface(Rect::new(0, 0, 400, 300));
    i.synthesize_motion();
    f.main.event_loop().dispatch().unwrap();
    assert!(r.take().is_empty());
    f.edit(|t| {
        i.on_touch_down(t, 7, 1, p(0.5, 0.5));
        i.on_touch_up(t, 8, 1);
        i.on_pointer_button(t, 9, ev::BTN_LEFT, false);
    });
    assert!(!f.seat.cursor_hidden_by_touch());
    assert!(!i.is_pointer_button_held());
    assert_eq!(r.take(), vec![Event::Button(1, false), Event::Frame]);
}
#[derive(Default)]
struct TakingSink {
    take_buttons: Cell<bool>,
    take_motion: Cell<bool>,
    take_touch_down: Cell<bool>,
    take_touch_motion: Cell<bool>,
    touch: RefCell<Vec<(i32, &'static str)>>,
    buttons: RefCell<Vec<(u32, bool)>>,
    motions: RefCell<Vec<PointF>>,
    keys: RefCell<Vec<(u32, bool)>>,
}
impl EventSink for TakingSink {
    fn on_pointer_motion(&self, _: Timestamp, p: PointF) -> bool {
        self.motions.borrow_mut().push(p);
        self.take_motion.get()
    }
    fn on_pointer_button(&self, _: Timestamp, _: PointF, button: u32, pressed: bool) -> bool {
        self.buttons.borrow_mut().push((button, pressed));
        self.take_buttons.get()
    }
    fn on_touch_down(&self, _: Timestamp, id: i32, _: PointF) -> bool {
        self.touch.borrow_mut().push((id, "down"));
        self.take_touch_down.get()
    }
    fn on_touch_motion(&self, _: Timestamp, id: i32, _: PointF) -> bool {
        self.touch.borrow_mut().push((id, "motion"));
        self.take_touch_motion.get()
    }
    fn on_touch_up(&self, _: Timestamp, id: i32) -> bool {
        self.touch.borrow_mut().push((id, "up"));
        false
    }
    fn on_key(&self, _: Timestamp, code: u32, pressed: bool) -> bool {
        self.keys.borrow_mut().push((code, pressed));
        true
    }
}
#[test]
fn source_consumed_release_only_completes_original_recipient_and_physical_hold() {
    let f = Fixture::new();
    let i = &f.input;
    let first = f.surface(Rect::new(0, 0, 100, 100));
    let second = f.surface(Rect::new(200, 0, 100, 100));
    let (_a, a) = f.pointer(Some(vec![first]));
    let (_b, b) = f.pointer(Some(vec![second]));
    f.edit(|t| {
        i.on_pointer_motion_absolute(t, 1, p(50., 50.));
        f.seat.set_focused_surface(t, Some(first), false);
        i.on_pointer_button(t, 2, ev::BTN_LEFT, true);
    });
    assert!(i.is_pointer_button_held());
    assert_eq!(f.seat.pressed_buttons(), 1);
    a.take();
    b.take();
    let sink = Rc::new(TakingSink::default());
    sink.take_buttons.set(true);
    let erased: Rc<dyn EventSink> = sink.clone();
    i.set_event_sink(Some(&erased));
    f.edit(|t| {
        i.warp_pointer(t, p(250., 50.));
        i.on_pointer_button(t, 3, ev::BTN_RIGHT, false);
        assert_eq!(f.seat.pressed_buttons(), 1);
        i.on_pointer_button(t, 4, ev::BTN_LEFT, false);
    });
    assert_eq!(a.take(), vec![Event::Button(1, false), Event::Frame]);
    assert!(b.take().is_empty());
    assert_eq!(f.seat.focused_surface(), Some(first));
    assert_eq!(f.seat.pressed_buttons(), 0);
    f.edit(|t| i.on_pointer_button(t, 5, ev::BTN_RIGHT, true));
    assert!(i.is_pointer_button_held());
    assert_eq!(f.seat.pressed_buttons(), 0);
    f.edit(|t| i.on_pointer_button(t, 6, ev::BTN_RIGHT, false));
    assert!(!i.is_pointer_button_held());
}
#[test]
fn source_touch_activity_fallback_consumed_entire_contact_and_late_take() {
    let f = Fixture::new();
    let i = &f.input;
    let surface = f.surface(Rect::new(0, 0, 400, 300));
    let (_touch, r) = f.touch(None);
    let activity = Rc::new(Cell::new(0));
    let a = activity.clone();
    let _sub = i.user_activity.connect(move |_| a.set(a.get() + 1));
    let sink = Rc::new(TakingSink::default());
    let erased: Rc<dyn EventSink> = sink.clone();
    i.set_event_sink(Some(&erased));
    f.edit(|t| {
        i.set_bounds(t, Size::new(800, 600));
        sink.take_touch_down.set(true);
        i.on_touch_down(t, 1, 1, p(0.1, 0.1));
        sink.take_touch_down.set(false);
        i.on_touch_down(t, 1, 2, p(0.2, 0.2));
        i.on_touch_frame(1);
        i.on_touch_motion(t, 2, 1, p(0.3, 0.3));
        i.on_touch_up(t, 3, 1);
        i.on_touch_up(t, 3, 2);
        i.on_touch_frame(3);
        i.on_touch_motion(t, 4, 2, p(0.4, 0.4));
    });
    assert_eq!(activity.get(), 5);
    assert_eq!(
        *sink.touch.borrow(),
        vec![
            (1, "down"),
            (2, "down"),
            (1, "motion"),
            (1, "up"),
            (2, "up")
        ]
    );
    assert_eq!(
        r.take(),
        vec![
            Event::Down(surface, 2, p(160., 120.)),
            Event::Frame,
            Event::Up(2),
            Event::Frame
        ]
    );
    sink.touch.borrow_mut().clear();
    f.edit(|t| {
        i.on_touch_down(t, 5, 3, p(0.1, 0.1));
        i.on_touch_motion(t, 6, 3, p(0.15, 0.1));
        i.on_touch_frame(6);
        sink.take_touch_motion.set(true);
        i.on_touch_motion(t, 7, 3, p(0.2, 0.1));
        sink.take_touch_motion.set(false);
        i.on_touch_motion(t, 8, 3, p(0.25, 0.1));
        i.on_touch_up(t, 9, 3);
        i.on_touch_frame(9);
    });
    assert_eq!(
        r.take(),
        vec![
            Event::Down(surface, 3, p(80., 60.)),
            Event::TouchMotion(3, p(120., 60.)),
            Event::Frame
        ]
    );
    assert_eq!(
        *sink.touch.borrow(),
        vec![
            (3, "down"),
            (3, "motion"),
            (3, "motion"),
            (3, "motion"),
            (3, "up")
        ]
    );
}
struct Gate {
    locked: Cell<bool>,
    sink: Rc<dyn EventSink>,
}
impl SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        self.locked.get()
    }
    fn secure_input(&self) -> Option<Rc<dyn EventSink>> {
        Some(self.sink.clone())
    }
    fn input_root(&self) -> Option<NodeRef> {
        None
    }
    fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
        !self.locked.get()
    }
    fn allows_activation(&self) -> bool {
        !self.locked.get()
    }
}
#[test]
fn source_secure_touch_only_first_contact_and_pointer_no_desktop_fallback() {
    let f = Fixture::new();
    let i = &f.input;
    let surface = f.surface(Rect::new(0, 0, 400, 300));
    let (_touch, r) = f.touch(None);
    let sink = Rc::new(TakingSink::default());
    let erased: Rc<dyn EventSink> = sink.clone();
    let gate = Rc::new(Gate {
        locked: Cell::new(false),
        sink: erased,
    });
    f.edit(|t| {
        f.seat.set_session_gate(Some(gate.clone()));
        i.set_bounds(t, Size::new(800, 600));
        i.on_touch_down(t, 1, 1, p(0.1, 0.1));
        i.on_touch_frame(1);
        gate.locked.set(true);
        i.on_touch_down(t, 2, 2, p(0.5, 0.5));
        i.on_touch_down(t, 2, 3, p(0.6, 0.6));
        i.on_touch_motion(t, 3, 2, p(0.55, 0.5));
        i.on_touch_up(t, 4, 3);
        i.on_touch_up(t, 4, 2);
        i.on_touch_frame(4);
    });
    assert_eq!(
        r.take(),
        vec![
            Event::Down(surface, 1, p(80., 60.)),
            Event::Frame,
            Event::Cancel
        ]
    );
    assert_eq!(sink.motions.borrow().len(), 2);
    assert!((sink.motions.borrow()[1].x - 440.).abs() < 1e-9);
    assert_eq!(sink.motions.borrow()[0], p(400., 300.));
    assert_eq!(
        *sink.buttons.borrow(),
        vec![(ev::BTN_LEFT, true), (ev::BTN_LEFT, false)]
    );
    f.edit(|t| {
        i.on_pointer_motion_absolute(t, 5, p(50., 50.));
        i.on_pointer_button(t, 6, ev::BTN_LEFT, true);
        i.on_pointer_button(t, 7, ev::BTN_LEFT, false);
    });
    assert_eq!(f.seat.pointer_focus(), None);
    assert_eq!(sink.buttons.borrow().len(), 4);
    f.seat.set_session_gate(None);
}
#[test]
fn source_fallback_cursor_tracks_consumed_motion_and_touch_hide() {
    let f = Fixture::new();
    let i = &f.input;
    let fallback = f
        .cursor
        .with(|n| n.add_child(Node::new("fallback")).unwrap())
        .unwrap();
    let sink = Rc::new(TakingSink::default());
    sink.take_motion.set(true);
    let erased: Rc<dyn EventSink> = sink.clone();
    i.set_event_sink(Some(&erased));
    i.set_fallback_cursor(Some(fallback.clone()), Point::new(4, 5));
    f.edit(|t| {
        i.set_bounds(t, Size::new(800, 600));
        i.on_pointer_motion_absolute(t, 1, p(50., 50.));
    });
    assert_eq!(fallback.with(|n| n.position()), Some(Point::new(46, 45)));
    assert_eq!(fallback.with(|n| n.is_visible()), Some(true));
    assert_eq!(f.seat.cursor_position(), p(50., 50.));
    f.edit(|t| {
        i.on_touch_down(t, 2, 1, p(0.5, 0.5));
        i.on_touch_up(t, 3, 1);
    });
    assert_eq!(fallback.with(|n| n.is_visible()), Some(false));
    f.edit(|t| i.on_pointer_motion(t, 4, p(10., 20.), p(10., 20.)));
    assert_eq!(fallback.with(|n| n.position()), Some(Point::new(56, 65)));
    assert_eq!(fallback.with(|n| n.is_visible()), Some(true));
}
#[test]
fn source_positional_key_release_matches_press_and_physical_vt_bypasses_sink() {
    let f = Fixture::new();
    let i = &f.input;
    let surface = f.surface(Rect::new(0, 0, 100, 100));
    let (_keyboard, r) = f.keyboard(None);
    f.focus(surface);
    r.take();
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.edit(|t| i.on_key(t, 1, ev::KEY_LEFTALT, true, KeyboardModifierLayout::Pc));
    assert!(f.seat.pressed_keys().contains_key(&ev::KEY_LEFTMETA));
    f.seat.set_shortcut_convention(ShortcutConvention::Pc);
    f.edit(|t| i.on_key(t, 2, ev::KEY_LEFTALT, false, KeyboardModifierLayout::Apple));
    assert!(f.seat.pressed_keys().is_empty());
    let switched = Rc::new(RefCell::new(Vec::new()));
    let out = switched.clone();
    i.set_vt_switch_handler(Some(Rc::new(move |vt| out.borrow_mut().push(vt))));
    let sink = Rc::new(TakingSink::default());
    let erased: Rc<dyn EventSink> = sink.clone();
    i.set_event_sink(Some(&erased));
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.edit(|t| {
        i.on_key(t, 3, ev::KEY_LEFTCTRL, true, KeyboardModifierLayout::Pc);
        i.on_key(t, 4, ev::KEY_LEFTALT, true, KeyboardModifierLayout::Pc);
        i.on_key(t, 5, ev::KEY_F1 + 3, true, KeyboardModifierLayout::Pc);
        i.on_key(t, 6, ev::KEY_F1 + 3, false, KeyboardModifierLayout::Pc);
        i.on_key(t, 7, ev::KEY_F12, true, KeyboardModifierLayout::Pc);
        i.on_key(t, 8, ev::KEY_F12, false, KeyboardModifierLayout::Pc);
        i.on_key(t, 9, ev::KEY_LEFTALT, false, KeyboardModifierLayout::Pc);
        i.on_key(t, 10, ev::KEY_LEFTCTRL, false, KeyboardModifierLayout::Pc);
    });
    assert_eq!(*switched.borrow(), vec![4, 12]);
    assert!(
        !sink
            .keys
            .borrow()
            .iter()
            .any(|(key, _)| *key == ev::KEY_F1 + 3 || *key == ev::KEY_F12)
    );
    assert!(f.seat.pressed_keys().is_empty());
    assert!(
        !r.take()
            .iter()
            .any(|e| matches!(e,Event::Key(key,_) if *key==ev::KEY_F1+3||*key==ev::KEY_F12))
    );
}
struct Gestures {
    claim: Cell<bool>,
    events: RefCell<Vec<&'static str>>,
}
impl GestureFilter for Gestures {
    fn claim_gesture(&self, _: Timestamp, _: GestureType, _: u32) -> bool {
        self.events.borrow_mut().push("begin");
        self.claim.get()
    }
    fn on_gesture_update(&self, _: Timestamp, _: &GestureUpdate) {
        self.events.borrow_mut().push("update");
    }
    fn on_gesture_end(&self, _: Timestamp, _: bool) {
        self.events.borrow_mut().push("end");
    }
}
#[test]
fn source_gesture_filter_claim_applies_until_end_and_activity() {
    let f = Fixture::new();
    let i = &f.input;
    let filter = Rc::new(Gestures {
        claim: Cell::new(true),
        events: RefCell::default(),
    });
    let erased: Rc<dyn GestureFilter> = filter.clone();
    i.set_gesture_filter(Some(&erased));
    let activity = Rc::new(Cell::new(0));
    let count = activity.clone();
    let _sub = i.user_activity.connect(move |_| count.set(count.get() + 1));
    f.edit(|t| i.on_pointer_gesture_begin(t, 1, GestureType::Swipe, 3));
    filter.claim.set(false);
    i.on_pointer_gesture_update(2, GestureType::Swipe, p(1., 1.), p(1., 1.), 1., 0.);
    i.on_pointer_gesture_end(3, GestureType::Swipe, false);
    f.edit(|t| i.on_pointer_gesture_begin(t, 4, GestureType::Swipe, 3));
    i.on_pointer_gesture_update(5, GestureType::Swipe, p(1., 1.), p(1., 1.), 1., 0.);
    i.on_pointer_gesture_end(6, GestureType::Swipe, false);
    assert_eq!(
        *filter.events.borrow(),
        vec!["begin", "update", "end", "begin"]
    );
    assert_eq!(activity.get(), 6);
}
struct DisplayFixture {
    publishing: Cell<bool>,
    bounds: Cell<Rect>,
}
impl DisplayInput for DisplayFixture {
    fn is_publishing(&self) -> bool {
        self.publishing.get()
    }
    fn desktop_bounds(&self) -> Rect {
        self.bounds.get()
    }
    fn normalized_to_global(&self, p: PointF) -> PointF {
        PointF::new(100. + p.x * 200., 200. + p.y * 100.)
    }
    fn touchscreen_to_global(&self, p: PointF) -> Option<PointF> {
        Some(PointF::new(100. + p.x * 200., 200. + p.y * 100.))
    }
}
#[test]
fn source_display_input_contract_does_not_route_during_reprobe() {
    let f = Fixture::new();
    let i = &f.input;
    let d = Rc::new(DisplayFixture {
        publishing: Cell::new(false),
        bounds: Cell::new(Rect::new(100, 200, 200, 100)),
    });
    let erased: Rc<dyn DisplayInput> = d.clone();
    i.set_display_manager(Some(&erased));
    f.edit(|t| {
        i.set_topology(t, &[d.bounds.get()], Rect::default());
        i.on_pointer_motion_normalized(t, 1, p(0.25, 0.5));
        assert_eq!(i.pointer_position(), p(150., 250.));
        d.publishing.set(true);
        i.on_pointer_motion_normalized(t, 2, p(0.8, 0.8));
        assert_eq!(i.pointer_position(), p(150., 250.));
        d.publishing.set(false);
        d.bounds.set(Rect::default());
        i.on_pointer_motion_normalized(t, 3, p(0.8, 0.8));
        assert_eq!(i.pointer_position(), p(150., 250.));
    });
}

#[derive(Default)]
struct Relative(RefCell<Vec<(Timestamp, RelativeMotion)>>);
impl RelativePointerDelegate for Relative {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn on_pointer_relative_motion(&self, t: Timestamp, m: &RelativeMotion) {
        self.0.borrow_mut().push((t, *m));
    }
}
#[test]
fn source_relative_pointer_scaled_delta_and_raw_motion() {
    let f = Fixture::new();
    let s = f.surface(Rect::new(0, 0, 500, 500));
    let (pointer, _) = f.pointer(Some(vec![s]));
    let relative = Rc::new(Relative::default());
    let erased: Rc<dyn RelativePointerDelegate> = relative.clone();
    pointer.add_relative_pointer_delegate(&erased);
    let i = &f.input;
    f.edit(|t| {
        i.set_bounds(t, Size::new(800, 600));
        i.set_device_scale(2.);
        i.on_pointer_motion_absolute(t, 1, p(200., 200.));
        i.on_pointer_motion(t, 2, p(20., 40.), p(13., 27.));
        i.set_topology(t, &[Rect::new(0, 0, 800, 600)], Rect::default());
        i.warp_pointer(t, p(100., 100.));
        i.on_pointer_motion(t, 3, p(20., 40.), p(13., 27.));
    });
    let events = relative.0.borrow();
    assert!(events.contains(&(
        2,
        RelativeMotion {
            delta: p(10., 20.),
            unaccelerated: p(13., 27.)
        }
    )));
    assert!(events.contains(&(
        3,
        RelativeMotion {
            delta: p(20., 40.),
            unaccelerated: p(13., 27.)
        }
    )));
}

struct FocusChangingSink {
    seat: Rc<Seat>,
    target: SurfaceId,
}
impl EventSink for FocusChangingSink {
    fn key_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        _: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        if code != ev::KEY_A {
            return false;
        }
        if pressed {
            self.seat.set_focused_surface(t, Some(self.target), false);
        }
        true
    }
}
#[test]
fn source_focus_moved_during_consumed_key_keeps_new_client_consistent() {
    let f = Fixture::new();
    let first = f.surface(Rect::new(0, 0, 100, 100));
    let second = f.surface(Rect::new(200, 0, 100, 100));
    let (_keyboard, r) = f.keyboard(None);
    f.focus(first);
    r.take();
    let sink: Rc<dyn EventSink> = Rc::new(FocusChangingSink {
        seat: f.seat.clone(),
        target: second,
    });
    f.input.set_event_sink(Some(&sink));
    f.edit(|t| {
        f.input
            .on_key(t, 1, ev::KEY_A, true, KeyboardModifierLayout::Pc);
        assert_eq!(f.seat.focused_surface(), Some(second));
        f.input
            .on_key(t, 2, ev::KEY_A, false, KeyboardModifierLayout::Pc);
    });
    f.input.set_event_sink(None);
    let events = r.take();
    assert!(!events.contains(&Event::Key(ev::KEY_A, true)));
    let entered_with_a = events
        .iter()
        .any(|e| matches!(e,Event::KeyEnter(id,keys) if *id==second&&keys.contains(&ev::KEY_A)));
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == Event::Key(ev::KEY_A, false))
            .count(),
        usize::from(entered_with_a)
    );
    f.edit(|t| {
        f.input
            .on_key(t, 3, ev::KEY_B, true, KeyboardModifierLayout::Pc);
        f.input
            .on_key(t, 4, ev::KEY_B, false, KeyboardModifierLayout::Pc);
    });
    let events = r.take();
    assert!(
        events.contains(&Event::Key(ev::KEY_B, true))
            && events.contains(&Event::Key(ev::KEY_B, false))
    );
}

struct Constraint {
    surface: SurfaceId,
    kind: lawn_compositor::input::pointer_constraint_delegate::ConstraintKind,
    region: Option<lawn_toolkit::base::region::Region>,
    hint: Option<PointF>,
}
impl lawn_compositor::input::pointer_constraint_delegate::PointerConstraintDelegate for Constraint {
    fn kind(&self) -> lawn_compositor::input::pointer_constraint_delegate::ConstraintKind {
        self.kind
    }
    fn on_constraint_activated(&self) {}
    fn on_already_constrained(&self) {}
    fn on_constraint_broken(&self) {}
    fn on_defunct(&self) {}
    fn is_persistent(&self) -> bool {
        true
    }
    fn constrained_surface(&self) -> Option<SurfaceId> {
        Some(self.surface)
    }
    fn region(&self) -> Option<lawn_toolkit::base::region::Region> {
        self.region.clone()
    }
    fn cursor_position_hint(&self) -> Option<PointF> {
        self.hint
    }
}
#[test]
fn source_input_manager_lock_keeps_relative_motion_and_unlock_warps_to_hint() {
    use lawn_compositor::input::pointer_constraint_delegate::{
        ConstraintKind, PointerConstraintDelegate,
    };
    let f = Fixture::new();
    let surface = f.surface(Rect::new(100, 100, 300, 300));
    let (pointer, _) = f.pointer(Some(vec![surface]));
    f.focus(surface);
    let relative = Rc::new(Relative::default());
    let rel: Rc<dyn RelativePointerDelegate> = relative.clone();
    pointer.add_relative_pointer_delegate(&rel);
    let lock: Rc<dyn PointerConstraintDelegate> = Rc::new(Constraint {
        surface,
        kind: ConstraintKind::Lock,
        region: None,
        hint: Some(p(75., 80.)),
    });
    f.edit(|t| {
        f.input.set_bounds(t, Size::new(800, 600));
        f.input.on_pointer_motion_logical(t, 1, p(150., 150.));
        assert!(f.seat.pointer_constraints().add(t, f.seat.as_ref(), &lock));
        assert!(f.seat.pointer_constraints().is_locked());
        f.input.on_pointer_motion(t, 2, p(50., 30.), p(40., 20.));
        assert_eq!(f.input.pointer_position(), p(150., 150.));
        assert_eq!(f.seat.cursor_position(), p(150., 150.));
        f.seat
            .pointer_constraints()
            .remove(t, f.seat.as_ref(), &lock);
        assert_eq!(f.input.pointer_position(), p(175., 180.));
        assert!(!f.seat.pointer_constraints().is_locked());
    });
    assert!(relative.0.borrow().contains(&(
        2,
        RelativeMotion {
            delta: p(50., 30.),
            unaccelerated: p(40., 20.)
        }
    )));
    let confine: Rc<dyn PointerConstraintDelegate> = Rc::new(Constraint {
        surface,
        kind: ConstraintKind::Confine,
        region: Some(lawn_toolkit::base::region::Region::from(Rect::new(
            0, 0, 50, 50,
        ))),
        hint: None,
    });
    f.edit(|t| {
        f.input.on_pointer_motion_logical(t, 3, p(125., 125.));
        assert!(
            f.seat
                .pointer_constraints()
                .add(t, f.seat.as_ref(), &confine)
        );
        assert!(f.seat.pointer_constraints().active().is_some());
        f.input.on_pointer_motion(t, 4, p(200., 0.), p(200., 0.));
        let x = f.input.pointer_position().x;
        assert!(x > 149. && x < 150.);
        assert_eq!(f.input.pointer_position().y, 125.);
        f.seat
            .pointer_constraints()
            .remove(t, f.seat.as_ref(), &confine);
    });
}

#[test]
fn source_key_release_across_secure_gate_clears_delivered_state_no_normal_sink() {
    let f = Fixture::new();
    let s = f.surface(Rect::new(0, 0, 100, 100));
    let (_keyboard, r) = f.keyboard(None);
    f.focus(s);
    r.take();
    let secure = Rc::new(TakingSink::default());
    let erased: Rc<dyn EventSink> = secure.clone();
    let gate = Rc::new(Gate {
        locked: Cell::new(false),
        sink: erased,
    });
    f.seat.set_session_gate(Some(gate.clone()));
    f.edit(|t| {
        f.input
            .on_key(t, 1, ev::KEY_A, true, KeyboardModifierLayout::Pc)
    });
    assert!(f.seat.client_pressed_keys().contains_key(&ev::KEY_A));
    gate.locked.set(true);
    f.edit(|t| {
        f.input
            .on_key(t, 2, ev::KEY_A, false, KeyboardModifierLayout::Pc);
        f.input
            .on_key(t, 3, ev::KEY_B, true, KeyboardModifierLayout::Pc);
        f.input
            .on_key(t, 4, ev::KEY_B, false, KeyboardModifierLayout::Pc);
    });
    assert!(f.seat.client_pressed_keys().is_empty());
    assert!(f.seat.pressed_keys().is_empty());
    let events = r.take();
    assert!(!events.contains(&Event::Key(ev::KEY_B, true)));
    assert!(!events.contains(&Event::Key(ev::KEY_B, false)));
    assert!(secure.keys.borrow().contains(&(ev::KEY_B, true)));
    assert!(secure.keys.borrow().contains(&(ev::KEY_B, false)));
    gate.locked.set(false);
    f.seat.set_session_gate(None);
    f.edit(|t| {
        f.input
            .on_key(t, 5, ev::KEY_C, true, KeyboardModifierLayout::Pc);
        f.input
            .on_key(t, 6, ev::KEY_C, false, KeyboardModifierLayout::Pc);
    });
    assert!(r.take().contains(&Event::Key(ev::KEY_C, true)));
}
#[test]
fn source_client_cursor_tracks_physical_pointer_when_sink_consumes_motion() {
    let f = Fixture::new();
    let root = f.surface(Rect::new(0, 0, 200, 200));
    let image = f.surface(Rect::new(0, 0, 24, 24));
    let (pointer, rec) = f.pointer(Some(vec![root]));
    let fallback = f
        .cursor
        .with(|n| n.add_child(Node::new("fallback")).unwrap())
        .unwrap();
    f.input
        .set_fallback_cursor(Some(fallback.clone()), Point::default());
    f.edit(|t| {
        f.input.on_pointer_motion_absolute(t, 1, p(50., 50.));
        pointer.set_cursor(t, Some(image), Point::new(4, 5));
    });
    assert!(f.seat.has_client_cursor_request());
    assert_eq!(fallback.with(|n| n.is_visible()), Some(false));
    rec.take();
    let sink = Rc::new(TakingSink::default());
    sink.take_motion.set(true);
    let erased: Rc<dyn EventSink> = sink;
    f.input.set_event_sink(Some(&erased));
    f.edit(|t| f.input.on_pointer_motion_absolute(t, 2, p(300., 300.)));
    assert_eq!(pointer.focused_surface(), Some(root));
    assert!(rec.take().is_empty());
    let node = f.dispatcher.read(|t| t.surface_node(image).unwrap());
    assert_eq!(
        node.with(|n| n.absolute_position()),
        Some(Point::new(296, 295))
    );
    assert_eq!(node.with(|n| n.parent()), Some(Some(f.cursor.clone())));
    f.edit(|t| pointer.set_cursor(t, None, Point::default()));
    assert!(f.seat.has_client_cursor_request());
    assert_eq!(fallback.with(|n| n.is_visible()), Some(false));
    f.edit(|t| {
        pointer.set_cursor(t, Some(image), Point::new(4, 5));
        t.destroy_surface(image);
    });
    assert!(!f.seat.has_client_cursor_request());
    assert_eq!(fallback.with(|n| n.is_visible()), Some(true));
}
