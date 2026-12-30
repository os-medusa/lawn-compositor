// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    clipboard::selection::{DataSource, DataSourceDelegate, create_selection_pipe},
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{AuxiliaryRoleKind, SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{
        cursor_shape::CursorShape,
        drag::DragOfferState,
        drag_controller::DragWindowDelegate,
        evdev_codes as ev,
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        seat::Seat,
        touch::Touch,
        touch_delegate::TouchDelegate,
        types::{ButtonFlags, ShortcutConvention, Timestamp, button_flag_from_evdev},
    },
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeRef, NodeView},
        scene::Scene,
        surface_node::SurfaceNode,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Size};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
};

fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"drag-test".as_ptr(), libc::MFD_CLOEXEC) };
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
    icon_layer: NodeRef,
    seat: Rc<Seat>,
    buffers: Vec<Rc<dyn SurfaceBuffer>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let normal = scene.root().add_child(Node::new("normal")).unwrap();
        let icon_layer = scene.root().add_child(Node::new("drag icon")).unwrap();
        let tree = normal
            .with(SurfaceHierarchy::with_surface_container)
            .unwrap();
        let seat = Seat::new();
        seat.set_drag_icon_container(Some(icon_layer.clone()));
        Self {
            _scene: scene,
            tree,
            icon_layer,
            seat,
            buffers: Vec::new(),
        }
    }
    fn surface(&mut self, x: i32, y: i32) -> SurfaceId {
        let b = buffer(Size::new(100, 100));
        let id = self.tree.create_surface();
        self.tree.set_surface_position(id, Point::new(x, y));
        self.tree
            .surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        self.tree.commit(id);
        self.buffers.push(b);
        id
    }
    fn unmap(&mut self, id: SurfaceId) {
        self.tree
            .surface_mut(id)
            .unwrap()
            .attach(None, Point::default());
        self.tree.commit(id);
    }
    fn motion(&mut self, time: Timestamp, x: f64, y: f64) {
        self.seat
            .on_pointer_motion(&mut self.tree, time, p(x, y), None);
    }
    fn button(&mut self, time: Timestamp, x: f64, y: f64, pressed: bool) {
        self.seat
            .on_pointer_button(&mut self.tree, time, p(x, y), ev::BTN_LEFT, pressed);
    }
    fn start(
        &mut self,
        a: SurfaceId,
        icon: Option<SurfaceId>,
        source: Option<Rc<DataSource>>,
    ) -> bool {
        self.seat.drag().start(
            &mut self.tree,
            a,
            icon,
            source,
            7,
            button_flag_from_evdev(ev::BTN_LEFT),
        )
    }
}
#[derive(Debug, PartialEq)]
enum SourceEvent {
    Target(Option<Vec<u8>>),
    Action(u32),
    Performed,
    Finished,
    Cancelled,
}
type Hook = Box<dyn Fn()>;
#[derive(Default)]
struct SourceRecorder {
    events: RefCell<Vec<SourceEvent>>,
    action_hook: RefCell<Option<Hook>>,
}
impl DataSourceDelegate for SourceRecorder {
    fn send(&self, _: &[u8], _: OwnedFd) {}
    fn target(&self, m: Option<&[u8]>) {
        self.events
            .borrow_mut()
            .push(SourceEvent::Target(m.map(|m| m.to_vec())));
    }
    fn action(&self, a: u32) {
        self.events.borrow_mut().push(SourceEvent::Action(a));
        let hook = self.action_hook.borrow_mut().take();
        if let Some(hook) = hook {
            hook();
        }
    }
    fn drop_performed(&self) {
        self.events.borrow_mut().push(SourceEvent::Performed);
    }
    fn finished(&self) {
        self.events.borrow_mut().push(SourceEvent::Finished);
    }
    fn cancelled(&self) {
        self.events.borrow_mut().push(SourceEvent::Cancelled);
    }
}
fn source() -> (Rc<DataSource>, Rc<SourceRecorder>) {
    let d = Rc::new(SourceRecorder::default());
    let s = DataSource::new(d.clone());
    s.offer("text/plain");
    (s, d)
}
#[derive(Debug, PartialEq)]
enum Ptr {
    Enter(SurfaceId),
    Leave(SurfaceId),
    Motion,
    Button(bool),
}
#[derive(Default)]
struct PtrRecorder(RefCell<Vec<Ptr>>);
impl PointerDelegate for PtrRecorder {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn can_accept_pointer_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_pointer_enter(&self, s: SurfaceId, _: PointF, _: ButtonFlags) {
        self.0.borrow_mut().push(Ptr::Enter(s));
    }
    fn on_pointer_leave(&self, s: SurfaceId) {
        self.0.borrow_mut().push(Ptr::Leave(s));
    }
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) {
        self.0.borrow_mut().push(Ptr::Motion);
    }
    fn on_pointer_button(&self, _: Timestamp, _: ButtonFlags, b: bool) {
        self.0.borrow_mut().push(Ptr::Button(b));
    }
    fn on_pointer_scroll(&self, _: Timestamp, _: PointF, _: bool) {}
    fn on_finger_scroll_stop(&self, _: Timestamp) {}
    fn on_pointer_frame(&self) {}
}

#[test]
fn pointer_drag_has_real_grab_target_local_motion_icon_role_and_cleared_focus_release() {
    let mut f = Fixture::new();
    let origin = f.surface(0, 0);
    let target = f.surface(200, 0);
    let icon = f.surface(500, 500);
    let (s, d) = source();
    let ptr = Rc::new(PtrRecorder::default());
    let _pointer = Pointer::new(&f.seat, ptr.clone());
    f.motion(1, 20., 30.);
    f.button(2, 20., 30., true);
    f.seat
        .record_drag_serial(7, button_flag_from_evdev(ev::BTN_LEFT));
    let drag = f.seat.drag().clone();
    let entered = Rc::new(RefCell::new(Vec::new()));
    let out = entered.clone();
    let _enter = drag.entered.connect(move |e| out.borrow_mut().push(e));
    let moves = Rc::new(RefCell::new(Vec::new()));
    let out = moves.clone();
    let _move = drag.moved.connect(move |e| out.borrow_mut().push(e));
    assert!(f.start(origin, Some(icon), Some(s.clone())));
    assert!(drag.grabs_input() && drag.busy());
    assert_eq!(f.seat.drag_serial(Some(origin), 7), 0);
    assert_eq!(f.seat.pointer_focus(), None);
    assert_eq!(drag.target(), Some(origin));
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::NoDrop));
    assert!(f.tree.has_role(icon));
    let node = f.tree.surface_node(icon).unwrap();
    assert_eq!(
        node.with(NodeView::parent).flatten(),
        Some(f.icon_layer.clone())
    );
    assert_eq!(node.with(NodeView::position), Some(Point::new(20, 30)));
    drag.set_icon_opacity(&mut f.tree, 0.4);
    assert_eq!(
        node.with(|n| n.behavior::<SurfaceNode>().unwrap().alpha()),
        Some(0.4)
    );
    let stale = drag.create_offer(false).unwrap();
    stale.accept(Some(b"text/plain"));
    stale.set_actions(1, 1);
    f.motion(3, 220.25, 32.5);
    assert_eq!(stale.state(), DragOfferState::Cancelled);
    assert_eq!(drag.target(), Some(target));
    assert_eq!(
        *entered.borrow(),
        [(origin, p(20., 30.)), (target, p(20.25, 32.5))]
    );
    assert_eq!(moves.borrow().last(), Some(&(3, p(20.25, 32.5))));
    let selected = drag.create_offer(false).unwrap();
    selected.accept(Some(b"text/plain"));
    selected.set_actions(3, 2);
    assert!(drag.target_accepts_drop());
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::Move));
    let ignored = drag.create_offer(false).unwrap();
    assert!(drag.target_accepts_drop());
    let dropped = Rc::new(Cell::new(false));
    let seen = dropped.clone();
    let _drop = drag.dropped.connect(move |offer| {
        seen.set(true);
        assert!(offer.finish());
    });
    f.button(4, 220.25, 32.5, false);
    assert!(dropped.get());
    assert_eq!(selected.state(), DragOfferState::Finished);
    assert_eq!(ignored.state(), DragOfferState::Cancelled);
    assert!(!drag.active() && !drag.busy() && !s.alive());
    assert_eq!(f.seat.cursor_override(), None);
    assert!(f.tree.has_role(icon)); // role is permanent, active use ended
    assert!(
        !f.tree
            .auxiliary_role_active(icon, AuxiliaryRoleKind::DragIcon)
    );
    assert!(
        !f.tree
            .can_assign_auxiliary_role(icon, AuxiliaryRoleKind::Cursor)
    );
    assert_eq!(node.with(NodeView::parent).flatten(), None);
    assert_eq!(
        node.with(|n| n.behavior::<SurfaceNode>().unwrap().alpha()),
        Some(1.0)
    );
    assert_eq!(f.seat.pressed_buttons(), 0);
    assert_eq!(f.seat.pointer_focus(), Some(target));
    let events = ptr.0.borrow();
    // Source Pointer::clearFocus resets its deliveredButtons set. The
    // originating press was sent, but release must not leak to the new or
    // unfocused client; the Seat still clears the physical grab.
    assert!(events.contains(&Ptr::Button(true)));
    assert!(!events.contains(&Ptr::Button(false)));
    assert!(
        d.events
            .borrow()
            .ends_with(&[SourceEvent::Performed, SourceEvent::Finished])
    );
}

#[test]
fn target_unmap_and_origin_destroy_cancel_real_scene_drag_once() {
    let mut f = Fixture::new();
    let origin = f.surface(0, 0);
    let target = f.surface(200, 0);
    let (s, d) = source();
    f.motion(1, 20., 20.);
    assert!(f.start(origin, None, Some(s.clone())));
    f.motion(2, 210., 10.);
    let drag = f.seat.drag().clone();
    let offer = drag.create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(1, 1);
    f.unmap(target);
    assert!(drag.active());
    assert_eq!(drag.target(), None);
    assert_eq!(offer.state(), DragOfferState::Cancelled);
    f.unmap(origin);
    assert!(drag.active()); // hiding an origin is not destroying it
    f.tree.destroy_surface(origin);
    assert!(!drag.busy());
    assert!(!s.alive());
    assert_eq!(
        d.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, SourceEvent::Cancelled))
            .count(),
        1
    );
}

#[test]
fn modifier_preference_and_escape_cancel_source_are_routed_through_real_xkb_seat() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let (s, d) = source();
    f.motion(1, 5., 5.);
    assert!(f.start(o, None, Some(s.clone())));
    let drag = f.seat.drag().clone();
    let offer = drag.create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(3, 2);
    f.seat.route_key(&mut f.tree, 2, ev::KEY_LEFTCTRL, true);
    assert_eq!(offer.action(), 1);
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::Copy));
    f.seat.route_key(&mut f.tree, 3, ev::KEY_LEFTCTRL, false);
    assert_eq!(offer.action(), 2);
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.seat.route_key(&mut f.tree, 4, ev::KEY_LEFTALT, true);
    assert_eq!(offer.action(), 1);
    f.seat.route_key(&mut f.tree, 5, ev::KEY_LEFTALT, false);
    f.seat.route_key(&mut f.tree, 6, ev::KEY_ESC, true);
    assert!(!drag.busy());
    assert_eq!(offer.state(), DragOfferState::Cancelled);
    assert!(f.seat.key_suppressed(ev::KEY_ESC));
    f.seat.route_key(&mut f.tree, 7, ev::KEY_ESC, false);
    assert!(!f.seat.key_suppressed(ev::KEY_ESC));
    assert!(!s.alive());
    assert!(d.events.borrow().ends_with(&[SourceEvent::Cancelled]));
}

#[test]
fn source_invalidation_inside_feedback_revokes_offer_before_scene_cleanup() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let icon = f.surface(500, 500);
    let (s, d) = source();
    f.motion(1, 20., 20.);
    assert!(f.start(o, Some(icon), Some(s.clone())));
    let drag = f.seat.drag().clone();
    let offer = drag.create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    let weak = Rc::downgrade(&s);
    *d.action_hook.borrow_mut() = Some(Box::new(move || weak.upgrade().unwrap().invalidate()));
    offer.set_actions(1, 1);
    assert!(!drag.active());
    assert!(drag.busy()); // hierarchy queued to be detached at adapter boundary
    assert_eq!(offer.state(), DragOfferState::Cancelled);
    let (r, w) = create_selection_pipe().unwrap();
    offer.receive("text/plain", w);
    assert_eq!(rustix::io::read(r, &mut [0u8][..]).unwrap(), 0);
    drag.flush_pending(&mut f.tree);
    assert!(!drag.busy());
    assert!(f.tree.has_role(icon)); // role is permanent, active use ended
    assert!(
        !f.tree
            .auxiliary_role_active(icon, AuxiliaryRoleKind::DragIcon)
    );
    assert!(
        !f.tree
            .can_assign_auxiliary_role(icon, AuxiliaryRoleKind::Cursor)
    );
    assert_eq!(f.seat.cursor_override(), None);
}

#[derive(Default)]
struct TouchRecorder {
    down: Cell<u32>,
    cancel: Cell<u32>,
    motion: Cell<u32>,
    up: Cell<u32>,
}
impl TouchDelegate for TouchRecorder {
    fn on_touch_destroying(&self, _: &Touch) {}
    fn can_accept_touch_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_touch_down(&self, _: SurfaceId, _: Timestamp, _: i32, _: PointF) {
        self.down.set(self.down.get() + 1);
    }
    fn on_touch_motion(&self, _: Timestamp, _: i32, _: PointF) {
        self.motion.set(self.motion.get() + 1);
    }
    fn on_touch_up(&self, _: Timestamp, _: i32) {
        self.up.set(self.up.get() + 1);
    }
    fn on_touch_cancel(&self) {
        self.cancel.set(self.cancel.get() + 1);
    }
    fn on_touch_frame(&self) {}
}
#[test]
fn touch_drag_cancels_client_points_blocks_new_down_follows_only_selected_touch() {
    let mut f = Fixture::new();
    let origin = f.surface(0, 0);
    let target = f.surface(200, 0);
    let events = Rc::new(TouchRecorder::default());
    let _touch = Touch::new_for_seat(&f.seat, events.clone());
    f.seat.on_touch_down(&mut f.tree, 1, 9, p(10., 10.));
    let point = f.seat.touch_point_on(&f.tree, Some(origin), None).unwrap();
    let (s, _) = source();
    let drag = f.seat.drag().clone();
    assert!(drag.start_touch(
        &mut f.tree,
        origin,
        None,
        Some(s.clone()),
        1,
        point.id,
        point.location
    ));
    assert_eq!(events.cancel.get(), 1);
    f.seat.on_touch_down(&mut f.tree, 2, 10, p(20., 20.));
    assert_eq!(events.down.get(), 1);
    f.motion(3, 210., 10.);
    assert_eq!(drag.target(), Some(origin));
    f.seat.route_touch_motion(&mut f.tree, 4, 10, p(210., 10.));
    assert_eq!(drag.target(), Some(origin));
    f.seat.route_touch_motion(&mut f.tree, 5, 9, p(210., 10.));
    assert_eq!(drag.target(), Some(target));
    let offer = drag.create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(1, 1);
    f.seat.on_touch_up(&mut f.tree, 6, 9);
    assert!(!drag.busy());
    assert_eq!(offer.state(), DragOfferState::Dropped);
    assert!(offer.finish());
    assert_eq!(events.motion.get(), 0);
    assert_eq!(events.up.get(), 0);
}

#[derive(Default)]
struct WindowRecorder {
    ended: RefCell<Vec<bool>>,
    targets: RefCell<Vec<(Option<SurfaceId>, bool)>>,
    locations: RefCell<Vec<PointF>>,
}
impl DragWindowDelegate for WindowRecorder {
    fn drag_moved(&self, p: PointF) {
        self.locations.borrow_mut().push(p);
    }
    fn drag_target_changed(&self, target: Option<SurfaceId>, accepted: bool) {
        self.targets.borrow_mut().push((target, accepted));
    }
    fn drag_ended(&self, released: bool) {
        self.ended.borrow_mut().push(released);
    }
}
#[test]
fn window_drop_without_destination_reports_performed_then_cancel_and_external_is_not_grab() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    f.motion(1, 10., 10.);
    let (s, d) = source();
    assert!(f.start(o, None, Some(s)));
    let drag = f.seat.drag().clone();
    let window = Rc::new(WindowRecorder::default());
    let erased: Rc<dyn DragWindowDelegate> = window.clone();
    drag.set_window_delegate(Some(&erased));
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::Grabbing));
    f.motion(2, 400., 400.);
    drag.perform_drop(&mut f.tree);
    assert_eq!(*window.ended.borrow(), [true]);
    assert!(
        d.events
            .borrow()
            .ends_with(&[SourceEvent::Performed, SourceEvent::Cancelled])
    );
    let (s, d) = source();
    assert!(drag.start_external(&mut f.tree, o, s, 1));
    assert!(drag.is_external() && !drag.grabs_input());
    assert_eq!(f.seat.cursor_override(), None);
    f.seat.route_key(&mut f.tree, 3, ev::KEY_ESC, true);
    assert!(drag.active());
    drag.cancel(&mut f.tree);
    assert!(d.events.borrow().ends_with(&[SourceEvent::Cancelled]));
}

struct Restricted;
impl lawn_compositor::input::session_gate::SessionGate for Restricted {
    fn restricts_input(&self) -> bool {
        true
    }
    fn input_root(&self) -> Option<NodeRef> {
        None
    }
    fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
        false
    }
    fn allows_activation(&self) -> bool {
        false
    }
}

#[test]
fn secure_gate_revokes_active_transfer_and_shutdown_cancels_remaining_drag() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let icon = f.surface(500, 500);
    let (s, d) = source();
    f.motion(1, 10., 10.);
    assert!(f.start(o, Some(icon), Some(s.clone())));
    let drag = f.seat.drag().clone();
    let selected = drag.create_offer(false).unwrap();
    selected.accept(Some(b"text/plain"));
    selected.set_actions(1, 1);
    f.seat.set_session_gate(Some(Rc::new(Restricted)));
    assert!(!drag.active());
    assert_eq!(selected.state(), DragOfferState::Cancelled);
    f.motion(2, 20., 20.);
    assert!(!drag.busy());
    assert!(f.tree.has_role(icon)); // role is permanent, active use ended
    assert!(
        !f.tree
            .auxiliary_role_active(icon, AuxiliaryRoleKind::DragIcon)
    );
    assert!(
        !f.tree
            .can_assign_auxiliary_role(icon, AuxiliaryRoleKind::Cursor)
    );
    assert!(!s.alive());
    assert_eq!(
        d.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, SourceEvent::Cancelled))
            .count(),
        1
    );
    let (s, d) = source();
    assert!(!f.start(o, Some(icon), Some(s.clone())));
    assert!(s.alive() && !s.used());
    f.seat.set_session_gate(None);
    assert!(f.start(o, Some(icon), Some(s.clone())));
    f.seat.shutdown(&mut f.tree);
    assert!(!drag.busy());
    assert!(f.tree.has_role(icon)); // role is permanent, active use ended
    assert!(
        !f.tree
            .auxiliary_role_active(icon, AuxiliaryRoleKind::DragIcon)
    );
    assert!(
        !f.tree
            .can_assign_auxiliary_role(icon, AuxiliaryRoleKind::Cursor)
    );
    assert!(!s.alive());
    assert_eq!(
        d.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, SourceEvent::Cancelled))
            .count(),
        1
    );
}

#[test]
fn invalidating_selected_offer_falls_back_to_last_still_eligible_destination() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    f.motion(1, 10., 10.);
    let (s, _) = source();
    assert!(f.start(o, None, Some(s)));
    let drag = f.seat.drag().clone();
    let first = drag.create_offer(false).unwrap();
    first.accept(Some(b"text/plain"));
    first.set_actions(1, 1);
    let second = drag.create_offer(false).unwrap();
    second.accept(Some(b"text/plain"));
    second.set_actions(2, 2);
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::Move));
    second.invalidate();
    assert!(drag.target_accepts_drop());
    assert_eq!(f.seat.cursor_override(), Some(CursorShape::Copy));
    drag.perform_drop(&mut f.tree);
    assert_eq!(first.state(), DragOfferState::Dropped);
    assert!(first.finish());
}

#[derive(Default)]
struct SnapshotTexture(lawn_compositor::render::texture::TextureMetadata);
impl lawn_compositor::render::texture::Texture for SnapshotTexture {
    fn size(&self) -> Size {
        Size::new(100, 100)
    }
    fn metadata(&self) -> &lawn_compositor::render::texture::TextureMetadata {
        &self.0
    }
}
fn attach_snapshot(
    tree: &SurfaceHierarchy,
    icon: SurfaceId,
) -> Rc<dyn lawn_compositor::render::texture::Texture> {
    let texture: Rc<dyn lawn_compositor::render::texture::Texture> =
        Rc::new(SnapshotTexture::default());
    let t = texture.clone();
    tree.surface_node(icon).unwrap().with(|node| {
        SurfaceNode::set_texture(
            node,
            Some(lawn_compositor::scene::surface_node::SurfaceTexture::Texture(t)),
        )
    });
    texture
}
fn alpha(node: &NodeRef) -> f32 {
    node.with(|n| n.behavior::<SurfaceNode>().unwrap().alpha())
        .unwrap()
}
fn icon_children(f: &Fixture) -> Vec<NodeRef> {
    f.icon_layer.with(NodeView::children).unwrap()
}

#[test]
fn source_return_home_moves_actual_texture_to_retained_scene_node() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let icon = f.surface(500, 500);
    let texture = attach_snapshot(&f.tree, icon);
    let (s, _) = source();
    f.motion(1, 10., 10.);
    assert!(f.start(o, Some(icon), Some(s.clone())));
    let drag = f.seat.drag().clone();
    drag.set_returns_home(true);
    drag.set_home(p(25., 35.));
    drag.set_icon_opacity(&mut f.tree, 0.4);
    f.motion(2, 210., 110.);
    let returned = Rc::new(Cell::new(0));
    let count = returned.clone();
    let _returned = drag.returned.connect(move |_| count.set(count.get() + 1));
    let frames = Rc::new(Cell::new(0));
    let count = frames.clone();
    let _frame = drag
        .repaint_requested
        .connect(move |_| count.set(count.get() + 1));
    drag.advance_frame(1000.); // before this snapshot exists
    drag.cancel(&mut f.tree);
    assert!(drag.is_returning());
    assert!(!drag.active() && !drag.busy());
    assert!(f.tree.has_role(icon)); // role is permanent, active use ended
    assert!(
        !f.tree
            .auxiliary_role_active(icon, AuxiliaryRoleKind::DragIcon)
    );
    assert!(
        !f.tree
            .can_assign_auxiliary_role(icon, AuxiliaryRoleKind::Cursor)
    );
    assert!(
        f.tree
            .surface_node(icon)
            .unwrap()
            .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().is_none())
            .unwrap()
    );
    let snapshots = icon_children(&f);
    assert_eq!(snapshots.len(), 1);
    let snapshot = snapshots[0].clone();
    assert!(
        snapshot
            .with(
                |node| match node.behavior::<SurfaceNode>().unwrap().texture().unwrap() {
                    lawn_compositor::scene::surface_node::SurfaceTexture::Texture(t) =>
                        Rc::ptr_eq(&t, &texture),
                    _ => false,
                }
            )
            .unwrap()
    );
    assert_eq!(
        snapshot.with(NodeView::position),
        Some(Point::new(210, 110))
    );
    assert!((alpha(&snapshot) - 0.4).abs() < 0.001);
    drag.advance_frame(1000.);
    drag.advance_frame(1125.);
    let c = lawn_compositor::scene::motion::ACCEL_20_DECEL_100;
    let eased = lawn_compositor::scene::motion::cubic_bezier(c.x1, c.y1, c.x2, c.y2, 0.5);
    let pos = Point::new(
        210 + (-185. * eased).round() as i32,
        110 + (-75. * eased).round() as i32,
    );
    assert_eq!(snapshot.with(NodeView::position), Some(pos));
    assert!((alpha(&snapshot) - (0.4 + 0.6 * eased as f32)).abs() < 0.001);
    // A slower output can report an older sample after the faster head.
    let requests = frames.get();
    for sample in [1050., 1125.] {
        drag.advance_frame(sample);
        assert_eq!(snapshot.with(NodeView::position), Some(pos));
        assert_eq!(frames.get(), requests);
    }
    drag.advance_frame(1250.);
    assert_eq!(snapshot.with(NodeView::position), Some(Point::new(25, 35)));
    assert!((alpha(&snapshot) - 1.).abs() < 0.001);
    assert!(!drag.is_returning());
    assert_eq!(returned.get(), 1);
    assert!(frames.get() >= 3);
    assert!(snapshot.is_alive()); // source retains returned icon until releaseReturn
    drag.release_return();
    assert!(!snapshot.is_alive());
    assert!(icon_children(&f).is_empty());
    assert_eq!(returned.get(), 1);
}
#[test]
fn source_vanish_shrinks_actual_texture_about_centre_and_finishes_at_200ms() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let icon = f.surface(500, 500);
    let _texture = attach_snapshot(&f.tree, icon);
    let (s, _) = source();
    f.motion(1, 20., 30.);
    assert!(f.start(o, Some(icon), Some(s)));
    let drag = f.seat.drag().clone();
    drag.set_icon_opacity(&mut f.tree, 0.75);
    drag.set_vanishes_on_drop(true);
    let offer = drag.create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(1, 1);
    drag.perform_drop(&mut f.tree);
    assert!(drag.is_vanishing());
    assert!(offer.finish());
    let snapshot = icon_children(&f)[0].clone();
    drag.advance_frame(1000.);
    drag.advance_frame(1100.);
    let c = lawn_compositor::scene::motion::ACCEL_20_DECEL_100;
    let left = 1. - lawn_compositor::scene::motion::cubic_bezier(c.x1, c.y1, c.x2, c.y2, 0.5);
    let expected = lawn_toolkit::base::geometry::Rect::from_edges(
        (70. - 50. * left).round() as i32,
        (80. - 50. * left).round() as i32,
        (70. + 50. * left).round() as i32,
        (80. + 50. * left).round() as i32,
    );
    assert_eq!(snapshot.with(NodeView::geometry), Some(expected));
    assert!((alpha(&snapshot) - 0.75 * left as f32).abs() < 0.001);
    for sample in [1050., 1100.] {
        drag.advance_frame(sample);
        assert_eq!(snapshot.with(NodeView::geometry), Some(expected));
    }
    drag.advance_frame(1199.);
    assert!(drag.is_vanishing());
    drag.advance_frame(1200.);
    assert!(!drag.is_vanishing());
    assert!(!snapshot.is_alive());
    assert!(icon_children(&f).is_empty());
}
#[test]
fn source_return_without_texture_signals_after_ended_and_new_drag_releases_previous_snapshot() {
    let mut f = Fixture::new();
    let o = f.surface(0, 0);
    let icon = f.surface(500, 500);
    f.motion(1, 5., 5.);
    let drag = f.seat.drag().clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    let _ended = drag.ended.connect(move |_| log.borrow_mut().push("ended"));
    let log = events.clone();
    let _returned = drag
        .returned
        .connect(move |_| log.borrow_mut().push("returned"));
    assert!(f.start(o, Some(icon), None));
    drag.set_returns_home(true);
    drag.cancel(&mut f.tree);
    assert_eq!(*events.borrow(), ["ended", "returned"]);
    let _texture = attach_snapshot(&f.tree, icon);
    assert!(f.start(o, Some(icon), None));
    drag.set_returns_home(true);
    drag.cancel(&mut f.tree);
    assert!(drag.is_returning());
    let snapshot = icon_children(&f)[0].clone();
    assert!(f.start(o, None, None));
    assert!(!drag.is_returning() && !snapshot.is_alive());
    f.seat.shutdown(&mut f.tree);
    assert!(icon_children(&f).is_empty());
}
