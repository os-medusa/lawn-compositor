// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shell_buffer::ShellBitmapBuffer,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{
        cursor_shape::CursorShape,
        evdev_codes as ev,
        input_manager::InputManager,
        seat::Seat,
        types::{ButtonFlag, ButtonFlags, KeyboardModifierLayout, Timestamp},
    },
    scene::{node::Node, scene::Scene},
    session::{session_controller::SessionController, session_state::SessionState},
    shell::{
        shell_cursor::ShellCursor,
        shell_pointer::{ShellPointer, ShellPointerWindow},
        shell_window_surface::ShellWindowSurface,
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, Size},
        region::Region,
    },
    ui::{
        bitmap::{Bitmap, Format},
        embedded_window::EmbeddedWindow,
        event::{CONTROL_MODIFIER, CursorShape as ToolkitCursorShape, MouseButton, ScrollEvent},
    },
};
use std::{
    cell::RefCell,
    io,
    rc::{Rc, Weak},
};

#[derive(Clone, Debug, PartialEq)]
enum Event {
    Enter(PointF, ButtonFlags),
    Leave,
    Move(Timestamp, PointF, ButtonFlags, u32),
    Button(Timestamp, PointF, MouseButton, bool, u32),
    Scroll(ScrollEvent),
}
struct Host {
    id: SurfaceId,
    native: Weak<RefCell<ShellWindowSurface>>,
    embedded: Rc<RefCell<EmbeddedWindow>>,
    events: RefCell<Vec<Event>>,
    #[cfg(feature = "gpui-content")]
    seat: Rc<Seat>,
    #[cfg(feature = "gpui-content")]
    session: Rc<SessionController>,
    #[cfg(feature = "gpui-content")]
    mapper: RefCell<lawn_compositor::toolkit::gpui_pointer_input::GpuiPointerInput>,
    #[cfg(feature = "gpui-content")]
    platform: RefCell<Vec<gpui::PlatformInput>>,
}
impl Host {
    fn new(
        native: &Rc<RefCell<ShellWindowSurface>>,
        _seat: &Rc<Seat>,
        _session: &Rc<SessionController>,
    ) -> Rc<Self> {
        Rc::new(Self {
            id: native.borrow().surface(),
            native: Rc::downgrade(native),
            embedded: native.borrow().embedded_window().clone(),
            events: RefCell::default(),
            #[cfg(feature = "gpui-content")]
            seat: _seat.clone(),
            #[cfg(feature = "gpui-content")]
            session: _session.clone(),
            #[cfg(feature = "gpui-content")]
            mapper: RefCell::default(),
            #[cfg(feature = "gpui-content")]
            platform: RefCell::default(),
        })
    }
    fn take(&self) -> Vec<Event> {
        self.events.take()
    }
    #[cfg(feature = "gpui-content")]
    fn flags(&self) -> u32 {
        use lawn_toolkit::ui::event::{ALT_MODIFIER, SHIFT_MODIFIER, SUPER_MODIFIER};
        let xkb = self.seat.client_xkb_tracker();
        [
            ("Shift", SHIFT_MODIFIER),
            ("Control", CONTROL_MODIFIER),
            ("Mod1", ALT_MODIFIER),
            ("Mod4", SUPER_MODIFIER),
        ]
        .into_iter()
        .fold(0, |flags, (name, bit)| {
            flags | if xkb.modifier_active(name) { bit } else { 0 }
        })
    }
    #[cfg(feature = "gpui-content")]
    fn platform(&self, input: Option<gpui::PlatformInput>) {
        self.platform
            .borrow_mut()
            .push(input.expect("actual delivered source pointer event maps"));
    }
}
impl ShellPointerWindow for Host {
    fn surface(&self) -> SurfaceId {
        self.id
    }
    fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>> {
        &self.embedded
    }
    fn native_window(&self) -> Option<Rc<RefCell<ShellWindowSurface>>> {
        self.native.upgrade()
    }
    fn pointer_enter(&self, location: PointF, buttons: ButtonFlags) {
        self.events
            .borrow_mut()
            .push(Event::Enter(location, buttons));
        #[cfg(feature = "gpui-content")]
        {
            let input = self.mapper.borrow_mut().enter(location, self.flags());
            self.platform(input);
        }
    }
    fn pointer_leave(&self) {
        self.events.borrow_mut().push(Event::Leave);
        #[cfg(feature = "gpui-content")]
        {
            let flags = self.flags();
            let input = if self.session.allows_supervised_shell() {
                self.mapper.borrow_mut().leave(flags)
            } else {
                self.mapper.borrow_mut().cancel(flags)
            };
            self.platform(input);
        }
    }
    fn pointer_move(
        &self,
        timestamp: Timestamp,
        location: PointF,
        buttons: ButtonFlags,
        modifiers: u32,
    ) {
        self.events
            .borrow_mut()
            .push(Event::Move(timestamp, location, buttons, modifiers));
        #[cfg(feature = "gpui-content")]
        {
            let input = self
                .mapper
                .borrow_mut()
                .motion(timestamp, location, buttons, modifiers);
            self.platform(input);
        }
    }
    fn pointer_button(
        &self,
        timestamp: Timestamp,
        location: PointF,
        button: MouseButton,
        pressed: bool,
        modifiers: u32,
    ) {
        self.events.borrow_mut().push(Event::Button(
            timestamp, location, button, pressed, modifiers,
        ));
        #[cfg(feature = "gpui-content")]
        {
            let input = self
                .mapper
                .borrow_mut()
                .button(timestamp, location, button, pressed, modifiers, false);
            self.platform(input);
        }
    }
    fn scroll(&self, event: ScrollEvent) {
        self.events.borrow_mut().push(Event::Scroll(event));
        #[cfg(feature = "gpui-content")]
        {
            let input = self.mapper.borrow().scroll(event);
            self.platform(input);
        }
    }
}
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}

fn shell(
    tree: &mut SurfaceHierarchy,
    dispatcher: &SurfaceDispatcher,
    manager: &Rc<WindowManager>,
    token: u64,
    geometry: Rect,
) -> Rc<RefCell<ShellWindowSurface>> {
    let mut native = ShellWindowSurface::new(
        tree,
        dispatcher.clone(),
        manager.clone(),
        token,
        WindowRole::Picker,
    )
    .unwrap();
    native.set_geometry(tree, geometry);
    let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(Bitmap::new(
        geometry.width(),
        geometry.height(),
        Format::Argb32Premultiplied,
    ));
    native.set_buffer(tree, buffer, &Region::default());
    native.show(tree);
    assert!(tree.is_mapped(native.surface()));
    assert_eq!(native.drawn_bounds(), geometry);
    Rc::new(RefCell::new(native))
}

#[test]
fn shell_pointer_uses_real_seat_grabs_cursor_scroll_and_authority() {
    use Event::*;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 600));
    let cursor_layer = scene.root().add_child(Node::new("cursor")).unwrap();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    seat.set_cursor_container(Some(cursor_layer));
    assert!(seat.set_keyboard_layout("us"));
    let session = SessionController::new(None, None, SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    manager.set_session_gate(Some(session.clone()));
    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let (native_a, native_b, _unregistered, pointer) = dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, Rect::new(0, 0, 800, 600));
            input.set_bounds(tree, Size::new(800, 600));
            let a = shell(
                tree,
                &dispatcher,
                &manager,
                101,
                Rect::new(100, 100, 150, 100),
            );
            let b = shell(
                tree,
                &dispatcher,
                &manager,
                102,
                Rect::new(400, 100, 150, 100),
            );
            let c = shell(
                tree,
                &dispatcher,
                &manager,
                103,
                Rect::new(100, 300, 150, 100),
            );
            let pointer =
                ShellPointer::new(tree, &dispatcher, main.event_loop(), &seat, &session).unwrap();
            assert_eq!(
                ShellPointer::new(tree, &dispatcher, main.event_loop(), &seat, &session)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
            let unrelated = SessionController::new(None, None, SessionState::Active);
            assert_eq!(
                ShellPointer::new(tree, &dispatcher, main.event_loop(), &seat, &unrelated)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            (a, b, c, pointer)
        })
        .unwrap();
    let a = Host::new(&native_a, &seat, &session);
    let b = Host::new(&native_b, &seat, &session);
    let host_a: Rc<dyn ShellPointerWindow> = a.clone();
    let host_b: Rc<dyn ShellPointerWindow> = b.clone();

    // An identical numeric SurfaceId in a foreign tree and a different
    // embedded object on a real native surface cannot claim this pointer.
    let foreign_scene = Scene::default();
    let foreign_dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), foreign_scene.root());
    let foreign_seat = Seat::new();
    let foreign_manager = WindowManager::new(
        foreign_dispatcher.clone(),
        main.event_loop().clone(),
        Some(foreign_seat),
    );
    let foreign = foreign_dispatcher
        .mutate(|tree| {
            foreign_manager.set_output_bounds(tree, Rect::new(0, 0, 800, 600));
            shell(
                tree,
                &foreign_dispatcher,
                &foreign_manager,
                101,
                Rect::new(100, 100, 150, 100),
            )
        })
        .unwrap();
    assert_eq!(foreign.borrow().surface(), native_a.borrow().surface());
    let foreign_host: Rc<dyn ShellPointerWindow> = Host::new(&foreign, &seat, &session);
    dispatcher
        .mutate(|tree| {
            assert_eq!(
                pointer
                    .register(tree, &foreign.borrow(), &foreign_host)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            let forged: Rc<dyn ShellPointerWindow> = Rc::new(Host {
                id: a.id,
                native: Rc::downgrade(&native_a),
                embedded: b.embedded.clone(),
                events: RefCell::default(),
                #[cfg(feature = "gpui-content")]
                seat: seat.clone(),
                #[cfg(feature = "gpui-content")]
                session: session.clone(),
                #[cfg(feature = "gpui-content")]
                mapper: RefCell::default(),
                #[cfg(feature = "gpui-content")]
                platform: RefCell::default(),
            });
            assert_eq!(
                pointer
                    .register(tree, &native_a.borrow(), &forged)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            pointer.register(tree, &native_a.borrow(), &host_a).unwrap();
            pointer.register(tree, &native_b.borrow(), &host_b).unwrap();
            pointer.register(tree, &native_a.borrow(), &host_a).unwrap();
            let replacement: Rc<dyn ShellPointerWindow> = Host::new(&native_a, &seat, &session);
            assert_eq!(
                pointer
                    .register(tree, &native_a.borrow(), &replacement)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
        })
        .unwrap();
    foreign_dispatcher
        .mutate(|tree| {
            assert_eq!(
                pointer
                    .register(tree, &native_a.borrow(), &host_a)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        })
        .unwrap();
    assert!(a.take().is_empty() && b.take().is_empty());

    let motion = |ms: i64, x, y| {
        dispatcher
            .mutate(|tree| {
                input.on_pointer_motion_logical(tree, ms * 1_000_000, p(x, y));
            })
            .unwrap()
    };
    let button = |ms: i64, code, down| {
        dispatcher
            .mutate(|tree| {
                input.on_pointer_button(tree, ms * 1_000_000, code, down);
            })
            .unwrap()
    };
    let key = |ms: i64, code, down| {
        dispatcher
            .mutate(|tree| {
                input.on_key(tree, ms * 1_000_000, code, down, KeyboardModifierLayout::Pc);
            })
            .unwrap()
    };

    motion(1, 110., 310.); // actual mapped, but not owned by the embedded host
    assert!(a.take().is_empty() && b.take().is_empty());
    assert_eq!(seat.pointer_focus(), None);
    a.embedded
        .borrow_mut()
        .report_cursor_shape(ToolkitCursorShape::Text);
    b.embedded
        .borrow_mut()
        .report_cursor_shape(ToolkitCursorShape::Blank);
    motion(2, 120., 125.);
    assert_eq!(a.take(), [Enter(p(20., 25.), 0)]);
    #[cfg(feature = "gpui-content")]
    {
        assert!(
            matches!(a.platform.take().as_slice(), [gpui::PlatformInput::MouseMove(event)]
            if event.position == gpui::point(gpui::px(20.),gpui::px(25.))
            && event.pressed_button.is_none())
        );
    }
    assert_eq!(seat.pointer_focus(), Some(a.id));
    main.event_loop().dispatch().unwrap();
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Text));
    // Source custom cursor goes through the actual native cursor Surface
    // rather than a separate Toolkit/GPUI pointer owner.
    dispatcher
        .mutate(|tree| {
            native_a.borrow_mut().set_cursor(
                tree,
                Some(ShellCursor {
                    shape: CursorShape::Crosshair,
                    image: Bitmap::new(16, 16, Format::Argb32Premultiplied),
                    hotspot: Point::new(2, 3),
                    ..Default::default()
                }),
            );
        })
        .unwrap();
    pointer.post_cursor_changed(&host_a);
    main.event_loop().dispatch().unwrap();
    assert!(seat.has_client_cursor());
    assert_eq!(seat.client_cursor_shape(), None);
    dispatcher
        .mutate(|tree| native_a.borrow_mut().set_cursor(tree, None))
        .unwrap();
    pointer.post_cursor_changed(&host_a);
    main.event_loop().dispatch().unwrap();
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Text));
    assert!(!seat.has_client_cursor());
    // Source ShellInput exposes only left/right/middle, not side buttons.
    button(2, ev::BTN_SIDE, true);
    button(2, ev::BTN_SIDE, false);
    assert!(a.take().is_empty());
    #[cfg(feature = "gpui-content")]
    assert!(a.platform.borrow().is_empty());

    key(3, ev::KEY_LEFTCTRL, true);
    button(4, ev::BTN_LEFT, true);
    let left = ButtonFlag::LeftButton as u32;
    assert_eq!(
        a.take(),
        [Button(
            4_000_000,
            p(20., 25.),
            MouseButton::Left,
            true,
            CONTROL_MODIFIER
        )]
    );
    motion(5, 420., 125.); // existing implicit Seat grab still owns A
    assert_eq!(
        a.take(),
        [Move(5_000_000, p(320., 25.), left, CONTROL_MODIFIER)]
    );
    assert_eq!(seat.pointer_grab_surface(), Some(a.id));
    assert!(b.take().is_empty());
    #[cfg(feature = "gpui-content")]
    {
        let inputs = a.platform.take();
        assert!(matches!(inputs.as_slice(),
            [gpui::PlatformInput::MouseDown(down), gpui::PlatformInput::MouseMove(moved)]
            if down.button==gpui::MouseButton::Left && down.click_count==1 && down.modifiers.control
                && moved.pressed_button==Some(gpui::MouseButton::Left)
                && moved.position==gpui::point(gpui::px(320.),gpui::px(25.))
        ));
        assert!(b.platform.borrow().is_empty());
    }
    dispatcher
        .mutate(|tree| {
            input.on_pointer_axis(tree, 6_000_000, p(5., -20.), true);
            input.on_pointer_axis(tree, 7_000_000, p(0.5, -1.25), false);
            input.on_pointer_axis_stop(tree, 8_000_000);
        })
        .unwrap();
    assert_eq!(
        a.take(),
        [
            Scroll(ScrollEvent {
                delta_x: 5.,
                delta_y: -20.,
                value120_x: 60,
                value120_y: -240,
                precise: false,
                stop: false,
                modifiers: CONTROL_MODIFIER,
                time: 6
            }),
            Scroll(ScrollEvent {
                delta_x: 0.5,
                delta_y: -1.25,
                precise: true,
                modifiers: CONTROL_MODIFIER,
                time: 7,
                ..Default::default()
            }),
            Scroll(ScrollEvent {
                precise: true,
                stop: true,
                modifiers: CONTROL_MODIFIER,
                time: 8,
                ..Default::default()
            }),
        ]
    );
    #[cfg(feature = "gpui-content")]
    {
        let inputs = a.platform.take();
        assert!(matches!(inputs.as_slice(),
            [gpui::PlatformInput::Scroll(wheel),gpui::PlatformInput::Scroll(continuous),gpui::PlatformInput::Scroll(stop)]
            if matches!(wheel.delta,gpui::ScrollDelta::Lines(delta) if delta==gpui::point(-1.5,6.))
                && matches!(continuous.delta,gpui::ScrollDelta::Pixels(delta) if delta==gpui::point(gpui::px(-1.5),gpui::px(3.75)))
                && matches!(stop.delta,gpui::ScrollDelta::Pixels(delta) if delta==gpui::point(gpui::px(0.),gpui::px(0.)))
                && stop.touch_phase==gpui::TouchPhase::Ended && stop.source==gpui::ScrollSource::Pointer
        ));
    }
    button(9, ev::BTN_LEFT, false);
    assert_eq!(
        a.take(),
        [Button(
            9_000_000,
            p(320., 25.),
            MouseButton::Left,
            false,
            CONTROL_MODIFIER
        )]
    );
    key(10, ev::KEY_LEFTCTRL, false);
    assert_eq!(seat.pointer_grab_surface(), None);

    // A queued old cursor shape cannot replace B's actual cursor.
    a.embedded
        .borrow_mut()
        .report_cursor_shape(ToolkitCursorShape::Pointer);
    pointer.post_cursor_changed(&host_a);
    motion(11, 421., 126.);
    assert_eq!(a.take(), [Leave]);
    assert_eq!(b.take(), [Enter(p(21., 26.), 0)]);
    #[cfg(feature = "gpui-content")]
    {
        assert!(matches!(a.platform.take().as_slice(),
            [gpui::PlatformInput::MouseUp(up),gpui::PlatformInput::MouseExited(exit)]
            if up.button==gpui::MouseButton::Left && up.click_count==1 && exit.pressed_button.is_none()
        ));
        assert!(
            matches!(b.platform.take().as_slice(),[gpui::PlatformInput::MouseMove(moved)]
                if moved.position==gpui::point(gpui::px(21.),gpui::px(26.)) && moved.pressed_button.is_none()
            )
        );
    }
    main.event_loop().dispatch().unwrap();
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Hidden));
    pointer.post_cursor_changed(&host_a);
    main.event_loop().dispatch().unwrap();
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Hidden));

    // Session revoke interrupts B's old press without delivering a release
    // into a resumed/new editor, or retaining a client cursor.
    button(12, ev::BTN_RIGHT, true);
    assert_eq!(
        b.take(),
        [Button(12_000_000, p(21., 26.), MouseButton::Right, true, 0)]
    );
    session.set_sleeping(true);
    assert_eq!(b.take(), [Leave]);
    assert_eq!(seat.pointer_focus(), None);
    assert_eq!(seat.client_cursor_shape(), None);
    button(13, ev::BTN_RIGHT, false);
    assert!(b.take().is_empty());
    #[cfg(feature = "gpui-content")]
    assert!(matches!(b.platform.take().as_slice(),
        [gpui::PlatformInput::MouseDown(down),gpui::PlatformInput::MouseExited(exit)]
        if down.button==gpui::MouseButton::Right && exit.pressed_button==Some(gpui::MouseButton::Right)
    ));
    session.set_sleeping(false);
    motion(14, 422., 127.);
    assert_eq!(b.take(), [Enter(p(22., 27.), 0)]);

    // Dead weak host is not kept alive by the source Pointer. Replacement
    // on the same actual native surface gets no replay and no orphan release.
    button(15, ev::BTN_MIDDLE, true);
    assert_eq!(
        b.take(),
        [Button(
            15_000_000,
            p(22., 27.),
            MouseButton::Middle,
            true,
            0
        )]
    );
    let weak_b = Rc::downgrade(&b);
    drop(host_b);
    drop(b);
    assert!(weak_b.upgrade().is_none());
    let b = Host::new(&native_b, &seat, &session);
    let host_b: Rc<dyn ShellPointerWindow> = b.clone();
    dispatcher
        .mutate(|tree| pointer.register(tree, &native_b.borrow(), &host_b))
        .unwrap()
        .unwrap();
    assert!(b.take().is_empty());
    assert_eq!(seat.pointer_focus(), None);
    button(16, ev::BTN_MIDDLE, false);
    // Native focus may re-enter for the actual release at this position, but
    // the unheld button is not dispatched to the fresh mount.
    assert_eq!(b.take(), [Enter(p(22., 27.), 0)]);
    #[cfg(feature = "gpui-content")]
    assert!(
        matches!(b.platform.take().as_slice(),[gpui::PlatformInput::MouseMove(moved)]
            if moved.pressed_button.is_none()
        )
    ); // no orphan MouseUp into the replacement
    motion(17, 423., 128.);
    assert_eq!(b.take(), [Move(17_000_000, p(23., 28.), 0, 0)]);
    button(18, ev::BTN_MIDDLE, true);
    button(19, ev::BTN_MIDDLE, false);
    assert_eq!(
        b.take(),
        [
            Button(18_000_000, p(23., 28.), MouseButton::Middle, true, 0),
            Button(19_000_000, p(23., 28.), MouseButton::Middle, false, 0),
        ]
    );

    dispatcher
        .mutate(|tree| pointer.unregister(tree, &host_b))
        .unwrap();
    assert_eq!(b.take(), [Leave]);
    motion(20, 424., 129.);
    assert!(b.take().is_empty());
    motion(21, 120., 126.);
    assert_eq!(a.take(), [Enter(p(20., 26.), 0)]);
    #[cfg(feature = "gpui-content")]
    {
        // Actual native InputManager delivers samples with real timestamp
        // differences, even when the test pumps them back-to-back. The
        // native GPUI click count uses those times, not test wall time.
        a.platform.take();
        button(1000, ev::BTN_LEFT, true);
        button(1001, ev::BTN_LEFT, false);
        motion(1398, 125., 131.); // inclusive 5 logical px on each axis
        button(1399, ev::BTN_LEFT, true);
        button(1400, ev::BTN_LEFT, false);
        button(1799, ev::BTN_LEFT, true); // strict 400ms is not a double-click
        button(1800, ev::BTN_LEFT, false);
        let events = a.platform.take();
        let counts = events
            .iter()
            .filter_map(|event| match event {
                gpui::PlatformInput::MouseDown(event) => Some(event.click_count),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(counts, [1, 2, 1]);
        a.take();
    }
    dispatcher.mutate(|tree| pointer.shutdown(tree)).unwrap();
    assert_eq!(a.take(), [Leave]);
    main.event_loop().dispatch().unwrap();
    assert_eq!(seat.pointer_focus(), None);
    assert_eq!(seat.client_cursor_shape(), None);
    motion(1801, 121., 127.);
    assert!(a.take().is_empty());
}
