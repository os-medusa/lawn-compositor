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
        seat::Seat, seat_observer::SeatObserver, touch::Touch, touch_delegate::TouchDelegate,
        types::Timestamp,
    },
    scene::scene::Scene,
    session::{session_controller::SessionController, session_state::SessionState},
    shell::{
        shell_drag::{ShellDrag, ShellDragHost, ShellDragSource, ShellDropTarget},
        shell_touch::{ShellTouch, ShellTouchWindow},
        shell_window_surface::ShellWindowSurface,
    },
    wayland::{
        protocols::{
            ProtocolState, wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            wl_shm::create_shm_global,
        },
        server::Server,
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
        drag::COPY_ACTION,
        embedded_window::EmbeddedWindow,
    },
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::{Rc, Weak},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface, wl_touch,
    },
};
use wayland_server::Resource;
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
fn ns(ms: i64) -> i64 {
    ms * 1_000_000
}

#[derive(Clone, Debug, PartialEq)]
enum Event {
    Down(Timestamp, i32, PointF),
    Move(Timestamp, i32, PointF),
    Up(Timestamp, i32),
    Cancel,
}
struct Host {
    id: SurfaceId,
    native: Weak<RefCell<ShellWindowSurface>>,
    native_available: Cell<bool>,
    embedded: Rc<RefCell<EmbeddedWindow>>,
    events: RefCell<Vec<Event>>,
    down_hook: RefCell<Option<Box<dyn FnOnce()>>>,
    #[cfg(feature = "gpui-content")]
    mapper: RefCell<lawn_compositor::toolkit::gpui_touch_input::GpuiTouchInput>,
    #[cfg(feature = "gpui-content")]
    platform_touches: RefCell<Vec<gpui::TouchEvent>>,
}
impl Host {
    fn new(native: &Rc<RefCell<ShellWindowSurface>>) -> Rc<Self> {
        Rc::new(Self {
            id: native.borrow().surface(),
            native: Rc::downgrade(native),
            native_available: Cell::new(true),
            embedded: native.borrow().embedded_window().clone(),
            events: RefCell::default(),
            down_hook: RefCell::default(),
            #[cfg(feature = "gpui-content")]
            mapper: RefCell::default(),
            #[cfg(feature = "gpui-content")]
            platform_touches: RefCell::default(),
        })
    }
    fn take(&self) -> Vec<Event> {
        self.events.take()
    }
    #[cfg(feature = "gpui-content")]
    fn platform(&self, input: gpui::PlatformInput) {
        let gpui::PlatformInput::Touch(event) = input else {
            panic!("actual raw GPUI touch only")
        };
        self.platform_touches.borrow_mut().push(event);
    }
}
impl ShellTouchWindow for Host {
    fn surface(&self) -> SurfaceId {
        self.id
    }
    fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>> {
        &self.embedded
    }
    fn native_window(&self) -> Option<Rc<RefCell<ShellWindowSurface>>> {
        self.native_available
            .get()
            .then(|| self.native.upgrade())
            .flatten()
    }
    fn touch_down(&self, timestamp: Timestamp, id: i32, location: PointF) {
        self.events
            .borrow_mut()
            .push(Event::Down(timestamp, id, location));
        #[cfg(feature = "gpui-content")]
        {
            let input = self
                .mapper
                .borrow_mut()
                .down(timestamp, id, location)
                .unwrap();
            self.platform(input);
        }
        let hook = self.down_hook.take();
        if let Some(hook) = hook {
            hook();
        }
    }
    fn touch_motion(&self, timestamp: Timestamp, id: i32, location: PointF) {
        self.events
            .borrow_mut()
            .push(Event::Move(timestamp, id, location));
        #[cfg(feature = "gpui-content")]
        {
            let input = self
                .mapper
                .borrow_mut()
                .motion(timestamp, id, location)
                .unwrap();
            self.platform(input);
        }
    }
    fn touch_up(&self, timestamp: Timestamp, id: i32) {
        self.events.borrow_mut().push(Event::Up(timestamp, id));
        #[cfg(feature = "gpui-content")]
        {
            let input = self.mapper.borrow_mut().up(timestamp, id).unwrap();
            self.platform(input);
        }
    }
    fn touch_cancel(&self) {
        self.events.borrow_mut().push(Event::Cancel);
        #[cfg(feature = "gpui-content")]
        {
            let inputs = self.mapper.borrow_mut().cancel();
            assert!(
                !inputs.is_empty(),
                "only actual outstanding source contacts cancel"
            );
            for input in inputs {
                self.platform(input);
            }
        }
    }
}
impl ShellDragHost for Host {
    fn window_exists(&self, id: SurfaceId) -> bool {
        id == self.id && self.native.upgrade().is_some()
    }
    fn target_for_surface(&self, _: SurfaceId) -> Option<Rc<dyn ShellDropTarget>> {
        None
    }
    fn modifiers(&self) -> u32 {
        0
    }
}
fn shell(
    tree: &mut SurfaceHierarchy,
    dispatcher: &SurfaceDispatcher,
    manager: &Rc<WindowManager>,
    token: u64,
    rect: Rect,
) -> Rc<RefCell<ShellWindowSurface>> {
    let mut native = ShellWindowSurface::new(
        tree,
        dispatcher.clone(),
        manager.clone(),
        token,
        WindowRole::Picker,
    )
    .unwrap();
    native.set_geometry(tree, rect);
    let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(Bitmap::new(
        rect.width(),
        rect.height(),
        Format::Argb32Premultiplied,
    ));
    native.set_buffer(tree, buffer, &Region::default());
    native.show(tree);
    assert!(tree.is_mapped(native.surface()));
    assert_eq!(native.drawn_bounds(), rect);
    Rc::new(RefCell::new(native))
}

// Actual independent Wayland touch client over an isolated socketpair. It
// stays live across the shell owner's selective cancellation.
#[derive(Default)]
struct WireState(Vec<Event>);
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for WireState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
wayland_client::delegate_noop!(WireState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(WireState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(WireState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(WireState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(WireState: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(WireState: ignore wl_seat::WlSeat);
impl wayland_client::Dispatch<wl_touch::WlTouch, ()> for WireState {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wl_touch::Event::Down { time, id, x, y, .. } => {
                Event::Down(ns(i64::from(time)), id, p(x, y))
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                Event::Move(ns(i64::from(time)), id, p(x, y))
            }
            wl_touch::Event::Up { time, id, .. } => Event::Up(ns(i64::from(time)), id),
            wl_touch::Event::Cancel => Event::Cancel,
            _ => return,
        };
        state.0.push(event);
    }
}
fn recv<T>(server: &Rc<Server<ProtocolState>>, rx: &Receiver<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match rx.try_recv() {
            Ok(v) => return v,
            Err(mpsc::TryRecvError::Disconnected) => panic!("touch peer failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        assert!(Instant::now() < deadline, "isolated touch wire deadline");
        server.dispatch(Duration::ZERO).unwrap();
        server.flush().unwrap();
        thread::yield_now();
    }
}
fn wire_peer(peer: UnixStream, commands: Receiver<bool>, out: mpsc::Sender<Vec<Event>>) {
    let conn = Connection::from_socket(peer).unwrap();
    let (globals, mut queue) = registry_queue_init::<WireState>(&conn).unwrap();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 8..=8, ()).unwrap();
    let touch = seat.get_touch(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    const BYTES: i32 = 80 * 80 * 4;
    let fd = rustix::fs::memfd_create("lawn-touch-peer", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let file = File::from(fd);
    file.set_len(BYTES as u64).unwrap();
    let pool = shm.create_pool(file.as_fd(), BYTES, &qh, ());
    let buffer = pool.create_buffer(0, 80, 80, 320, wl_shm::Format::Xrgb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    let mut state = WireState::default();
    queue.roundtrip(&mut state).unwrap();
    out.send(std::mem::take(&mut state.0)).unwrap();
    while commands.recv().unwrap_or(false) {
        queue.roundtrip(&mut state).unwrap();
        out.send(std::mem::take(&mut state.0)).unwrap();
    }
    touch.release();
    surface.destroy();
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(&mut state).unwrap();
    out.send(Vec::new()).unwrap();
}

// A second native Touch is installed after ShellTouch to prove that the
// deferred retirement checks *all* actual delegates, even late ones using
// the same surface. No protocol or production owner is fabricated.
struct SiblingTouch {
    surface: Cell<Option<SurfaceId>>,
    events: RefCell<Vec<Event>>,
    accept_hook: RefCell<Option<Box<dyn FnOnce()>>>,
    down_hook: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl SiblingTouch {
    fn new(surface: Option<SurfaceId>) -> Rc<Self> {
        Rc::new(Self {
            surface: Cell::new(surface),
            events: RefCell::default(),
            accept_hook: RefCell::default(),
            down_hook: RefCell::default(),
        })
    }
}
impl TouchDelegate for SiblingTouch {
    fn on_touch_destroying(&self, _: &Touch) {}
    fn can_accept_touch_events_for_surface(&self, id: SurfaceId) -> bool {
        if self.surface.get() != Some(id) {
            return false;
        }
        if let Some(hook) = self.accept_hook.take() {
            hook();
        }
        true
    }
    fn on_touch_down(&self, _: SurfaceId, t: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(Event::Down(t, id, l));
        if let Some(hook) = self.down_hook.take() {
            hook();
        }
    }
    fn on_touch_motion(&self, t: Timestamp, id: i32, l: PointF) {
        self.events.borrow_mut().push(Event::Move(t, id, l));
    }
    fn on_touch_up(&self, t: Timestamp, id: i32) {
        self.events.borrow_mut().push(Event::Up(t, id));
    }
    fn on_touch_frame(&self) {}
    fn on_touch_cancel(&self) {
        self.events.borrow_mut().push(Event::Cancel);
    }
}

#[test]
fn native_shell_touch_preserves_contact_ownership_and_retires_only_own_grants() {
    use Event::*;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 600));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    seat.set_has_touch(true);
    let session = SessionController::new(None, None, SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    manager.set_session_gate(Some(session.clone()));
    let (native_a, native_b, owner) = dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, Rect::new(0, 0, 800, 600));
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
            let owner = ShellTouch::new(tree, &dispatcher, &seat, &session).unwrap();
            assert_eq!(
                ShellTouch::new(tree, &dispatcher, &seat, &session)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
            let other = SessionController::new(None, None, SessionState::Active);
            assert_eq!(
                ShellTouch::new(tree, &dispatcher, &seat, &other)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            (a, b, owner)
        })
        .unwrap();
    let a = Host::new(&native_a);
    let b = Host::new(&native_b);
    let host_a: Rc<dyn ShellTouchWindow> = a.clone();
    let host_b: Rc<dyn ShellTouchWindow> = b.clone();

    let foreign_scene = Scene::default();
    let foreign_dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), foreign_scene.root());
    let foreign_manager = WindowManager::new(
        foreign_dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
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
    assert_eq!(foreign.borrow().surface(), a.id);
    let foreign_host: Rc<dyn ShellTouchWindow> = Host::new(&foreign);
    dispatcher
        .mutate(|tree| {
            assert_eq!(
                owner
                    .register(tree, &foreign.borrow(), &foreign_host)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            let forged: Rc<dyn ShellTouchWindow> = Rc::new(Host {
                id: a.id,
                native: Rc::downgrade(&native_a),
                native_available: Cell::new(true),
                embedded: b.embedded.clone(),
                events: RefCell::default(),
                down_hook: RefCell::default(),
                #[cfg(feature = "gpui-content")]
                mapper: RefCell::default(),
                #[cfg(feature = "gpui-content")]
                platform_touches: RefCell::default(),
            });
            assert_eq!(
                owner
                    .register(tree, &native_a.borrow(), &forged)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        })
        .unwrap();
    foreign_dispatcher
        .mutate(|tree| {
            assert_eq!(
                owner
                    .register(tree, &native_a.borrow(), &host_a)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        })
        .unwrap();

    let down = |ms, id, x, y| {
        dispatcher
            .mutate(|tree| seat.on_touch_down(tree, ns(ms), id, p(x, y)))
            .unwrap()
    };
    let motion = |ms, id, x, y| {
        dispatcher
            .mutate(|tree| seat.route_touch_motion(tree, ns(ms), id, p(x, y)))
            .unwrap()
    };
    let up = |ms, id| {
        dispatcher
            .mutate(|tree| seat.on_touch_up(tree, ns(ms), id))
            .unwrap()
    };
    let grant = |surface, id| {
        dispatcher.read(|tree| seat.touch_point_on(tree, Some(surface), Some(id)).is_some())
    };
    let drag = ShellDrag::new(
        main.event_loop(),
        dispatcher.clone(),
        seat.clone(),
        a.clone(),
    );
    let reject_drag = || {
        let finished = Rc::new(Cell::new(None));
        dispatcher.read(|tree| {
            let finished = finished.clone();
            assert!(drag.start(
                tree,
                a.id,
                ShellDragSource {
                    mime_types: vec![b"text/plain".to_vec()],
                    actions: COPY_ACTION,
                    icon: None,
                    icon_scale: 1.,
                    hot_spot: PointF::default(),
                    data: None,
                    on_finished: Some(Box::new(move |action| finished.set(Some(action)))),
                }
            ));
        });
        main.event_loop().dispatch().unwrap();
        assert_eq!(finished.get(), Some(0));
        assert!(!seat.drag().busy());
    };

    // Source hit before the actual host is mounted cannot become a new
    // editor's drag authorization; an eventual Up is never replayed.
    down(1, 1, 120., 130.);
    assert!(grant(a.id, 1));
    dispatcher
        .mutate(|tree| {
            owner.register(tree, &native_a.borrow(), &host_a).unwrap();
            owner.register(tree, &native_b.borrow(), &host_b).unwrap();
            owner.register(tree, &native_a.borrow(), &host_a).unwrap();
            let duplicate: Rc<dyn ShellTouchWindow> = Host::new(&native_a);
            assert_eq!(
                owner
                    .register(tree, &native_a.borrow(), &duplicate)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
        })
        .unwrap();
    assert!(!grant(a.id, 1));
    reject_drag();
    up(2, 1);
    assert!(a.take().is_empty());

    // Independent live Wayland seat resource installed after our shell owner.
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    create_seat_global(&server, seat.clone()).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    let client_id = server.insert_client(stream).unwrap().id();
    let (tx, commands) = mpsc::channel();
    let (out, rx) = mpsc::channel();
    let worker = thread::spawn(move || wire_peer(peer, commands, out));
    assert!(recv(&server, &rx).is_empty());
    let resources = server.with_state(|s| s.surface_resources.clone()).unwrap();
    let external = resources
        .surfaces()
        .into_iter()
        .find(|id| {
            resources
                .resource_for_surface(*id)
                .unwrap()
                .client()
                .unwrap()
                .id()
                == client_id
        })
        .unwrap();
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(external, Some(&scene.root().reference()));
            tree.set_surface_position(external, Point::new(600, 100));
            assert!(tree.is_mapped(external));
        })
        .unwrap();
    let wire = || {
        tx.send(true).unwrap();
        recv(&server, &rx)
    };

    down(3, 2, 120., 130.);
    down(4, 3, 125., 135.);
    down(5, 4, 420., 130.);
    down(6, 5, 610., 120.);
    seat.on_touch_frame();
    assert_eq!(
        a.take(),
        [Down(ns(3), 2, p(20., 30.)), Down(ns(4), 3, p(25., 35.))]
    );
    assert_eq!(b.take(), [Down(ns(5), 4, p(20., 30.))]);
    assert_eq!(wire(), [Down(ns(6), 5, p(10., 20.))]);
    #[cfg(feature = "gpui-content")]
    {
        let touches = a.platform_touches.borrow();
        assert_eq!(touches.len(), 2);
        assert_ne!(touches[0].id, touches[1].id);
        assert_eq!(touches[0].phase, gpui::TouchPhase::Started);
        assert_eq!(
            touches[0].position,
            gpui::point(gpui::px(20.), gpui::px(30.))
        );
        assert!(
            touches
                .iter()
                .all(|t| t.force.is_none() && t.predicted_position.is_none())
        );
    }
    assert!(grant(a.id, 2) && grant(a.id, 3) && grant(b.id, 4) && grant(external, 5));

    // Real source touch grab survives ordinary keyboard focus change and
    // moving from one window's geometry into another.
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(external), false))
        .unwrap();
    motion(7, 2, 425., 145.);
    motion(8, 4, 125., 140.);
    up(9, 3);
    seat.on_touch_frame();
    assert_eq!(a.take(), [Move(ns(7), 2, p(325., 45.)), Up(ns(9), 3)]);
    assert_eq!(b.take(), [Move(ns(8), 4, p(-275., 40.))]);
    assert!(wire().is_empty());

    // Native shell session revocation cancels only its own contact stream.
    // The other actual Wayland client retains its touch/DnD grant.
    session.set_sleeping(true);
    assert_eq!(a.take(), [Cancel]);
    assert_eq!(b.take(), [Cancel]);
    assert!(!grant(a.id, 2) && !grant(b.id, 4));
    #[cfg(feature = "gpui-content")]
    {
        let touches = a.platform_touches.borrow();
        assert_eq!(touches.len(), 5);
        assert_eq!(touches[2].phase, gpui::TouchPhase::Moved);
        assert_eq!(touches[2].id, touches[0].id);
        assert_eq!(touches[3].phase, gpui::TouchPhase::Ended);
        assert_eq!(touches[3].id, touches[1].id);
        assert_eq!(touches[4].phase, gpui::TouchPhase::Cancelled);
        assert_eq!(touches[4].id, touches[0].id);
        assert_eq!(touches[4].position, touches[2].position);
        assert_eq!(touches[4].timestamp, touches[2].timestamp);
    }
    assert!(grant(external, 5));
    assert!(wire().is_empty());
    reject_drag();
    down(10, 6, 125., 130.);
    assert!(!grant(a.id, 6));
    assert!(a.take().is_empty());

    let sibling = SiblingTouch::new(Some(a.id));
    let sibling_touch = Touch::new_for_seat(&seat, sibling.clone());
    // Sleep withdraws global ordinary input; neither registered host nor
    // a later recipient gets a *new* contact on the sleeping seat.
    down(11, 7, 130., 140.);
    assert!(sibling.events.take().is_empty() && a.take().is_empty());
    assert!(!grant(a.id, 7));
    up(11, 7);
    assert!(sibling.events.take().is_empty());

    // Local host identity can disappear while the global seat is awake.
    // Keep the registration to exercise deferred retirement, not unregister.
    // A later real Touch accepting the same slot must retain that exact grant.
    session.set_sleeping(false);
    a.native_available.set(false);
    sibling.surface.set(None);
    down(11, 7, 130., 140.);
    assert!(!grant(a.id, 7));
    assert!(a.take().is_empty() && sibling.events.take().is_empty());
    reject_drag();
    up(11, 7);

    sibling.surface.set(Some(a.id));
    down(11, 7, 130., 140.);
    assert_eq!(sibling.events.take(), [Down(ns(11), 7, p(30., 40.))]);
    assert!(grant(a.id, 7));
    assert!(a.take().is_empty());
    up(12, 7);
    assert_eq!(sibling.events.take(), [Up(ns(12), 7)]);

    // Reconcile a locally lost native identity *inside* the first owner's
    // Down. Invoke the existing observer boundary directly: neither the
    // session epoch nor Seat's actual touch capability changes in this
    // fixture. The already admitted shell contact must be cancelled; the
    // deferred retire_touch_points_for cleanup must not erase a later
    // legitimate owner's claim on that exact source slot.
    for later_owner in [false, true] {
        a.native_available.set(true);
        sibling.surface.set(later_owner.then_some(a.id));
        let epoch = session.transition_epoch();
        let host = Rc::downgrade(&a);
        let shell_owner = owner.clone();
        let same_seat = seat.clone();
        a.down_hook.replace(Some(Box::new(move || {
            host.upgrade().unwrap().native_available.set(false);
            shell_owner.on_capabilities_changed(&same_seat);
        })));
        down(12, 8, 135., 140.);
        assert_eq!(session.transition_epoch(), epoch);
        assert!(seat.has_touch() && session.allows_supervised_shell());
        assert_eq!(a.take(), [Down(ns(12), 8, p(35., 40.)), Cancel]);
        if later_owner {
            assert_eq!(sibling.events.take(), [Down(ns(12), 8, p(35., 40.))]);
        } else {
            assert!(sibling.events.take().is_empty());
        }
        assert_eq!(grant(a.id, 8), later_owner);
        up(12, 8);
        assert!(a.take().is_empty());
        if later_owner {
            assert_eq!(sibling.events.take(), [Up(ns(12), 8)]);
        } else {
            assert!(sibling.events.take().is_empty());
        }
        assert!(!grant(a.id, 8));
    }

    a.native_available.set(true);
    // The first owner has actually received Down, but a later recipient
    // cannot create a new contact after the global authority is withdrawn.
    let sleep = session.clone();
    a.down_hook
        .replace(Some(Box::new(move || sleep.set_sleeping(true))));
    down(12, 8, 135., 140.);
    assert_eq!(a.take(), [Down(ns(12), 8, p(35., 40.)), Cancel]);
    assert!(sibling.events.take().is_empty());
    assert!(!grant(a.id, 8));
    up(12, 8);
    assert!(sibling.events.take().is_empty() && a.take().is_empty());
    session.set_sleeping(false);
    down(12, 8, 135., 140.);
    assert_eq!(a.take(), [Down(ns(12), 8, p(35., 40.))]);
    assert_eq!(sibling.events.take(), [Down(ns(12), 8, p(35., 40.))]);
    assert!(grant(a.id, 8));
    up(12, 8);
    assert_eq!(a.take(), [Up(ns(12), 8)]);
    assert_eq!(sibling.events.take(), [Up(ns(12), 8)]);
    dispatcher
        .mutate(|tree| sibling_touch.shutdown(tree))
        .unwrap();

    session.set_sleeping(false);
    up(13, 2);
    up(14, 4);
    up(15, 6);
    assert!(a.take().is_empty() && b.take().is_empty());
    motion(16, 5, 415., 135.);
    up(17, 5);
    seat.on_touch_frame();
    assert_eq!(wire(), [Move(ns(16), 5, p(-185., 35.)), Up(ns(17), 5)]);
    assert!(!grant(external, 5));

    // Weak host disappearance (not native surface destruction) cancels the
    // remaining shell stream, once per surviving window, at a safe boundary.
    down(18, 2, 130., 140.);
    down(19, 4, 430., 145.);
    assert_eq!(a.take(), [Down(ns(18), 2, p(30., 40.))]);
    assert_eq!(b.take(), [Down(ns(19), 4, p(30., 45.))]);
    drop(drag); // do not retain the old actual host via ShellDrag's host Rc
    let weak_a = Rc::downgrade(&a);
    drop(host_a);
    drop(a);
    assert!(weak_a.upgrade().is_none());
    motion(20, 4, 440., 150.);
    assert_eq!(b.take(), [Cancel]);
    let a = Host::new(&native_a);
    let host_a: Rc<dyn ShellTouchWindow> = a.clone();
    assert!(!grant(a.id, 2) && !grant(b.id, 4));
    dispatcher
        .mutate(|tree| owner.register(tree, &native_a.borrow(), &host_a))
        .unwrap()
        .unwrap();
    up(21, 2);
    up(22, 4);
    assert!(a.take().is_empty() && b.take().is_empty());
    down(23, 2, 135., 145.); // same raw slot, new real contact lifetime
    down(24, 3, 140., 150.);
    down(25, 4, 435., 150.);
    assert_eq!(
        a.take(),
        [Down(ns(23), 2, p(35., 45.)), Down(ns(24), 3, p(40., 50.))]
    );
    assert_eq!(b.take(), [Down(ns(25), 4, p(35., 50.))]);

    // Source capability withdrawal and native surface lifetime both cancel
    // once per actual host, not once per finger.
    seat.set_has_touch(false);
    assert_eq!(a.take(), [Cancel]);
    assert_eq!(b.take(), [Cancel]);
    assert!(!grant(a.id, 2) && !grant(a.id, 3) && !grant(b.id, 4));
    up(26, 2);
    up(27, 3);
    up(28, 4);
    seat.set_has_touch(true);
    down(29, 2, 135., 145.);
    down(30, 4, 435., 150.);
    assert_eq!(a.take(), [Down(ns(29), 2, p(35., 45.))]);
    assert_eq!(b.take(), [Down(ns(30), 4, p(35., 50.))]);
    #[cfg(feature = "gpui-content")]
    {
        // Same source slot 2 after capability cancel, same actual host,
        // but never reuse the GPUI contact lifetime ID.
        let touches = a.platform_touches.borrow();
        assert_eq!(touches.last().unwrap().phase, gpui::TouchPhase::Started);
        assert_ne!(touches.last().unwrap().id, touches[0].id);
        assert!(
            touches
                .iter()
                .filter(|t| t.phase == gpui::TouchPhase::Started)
                .map(|t| t.id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == 3
        );
    }
    session.set_seat_active(false);
    assert_eq!(a.take(), [Cancel]);
    assert_eq!(b.take(), [Cancel]);
    assert!(!grant(a.id, 2) && !grant(b.id, 4));
    up(30, 2);
    up(30, 4);
    session.set_seat_active(true);
    down(30, 2, 135., 145.);
    down(30, 4, 435., 150.);
    assert_eq!(a.take(), [Down(ns(30), 2, p(35., 45.))]);
    assert_eq!(b.take(), [Down(ns(30), 4, p(35., 50.))]);
    drop(native_b); // exact native source surface destroys its Touch observer
    assert_eq!(a.take(), [Cancel]);
    assert_eq!(b.take(), [Cancel]);
    assert!(!grant(a.id, 2) && !grant(b.id, 4));
    up(31, 2);
    up(32, 4);
    down(33, 2, 135., 145.);
    assert_eq!(a.take(), [Down(ns(33), 2, p(35., 45.))]);
    dispatcher
        .mutate(|tree| owner.unregister(tree, &host_a))
        .unwrap();
    assert_eq!(a.take(), [Cancel]);
    assert!(!grant(a.id, 2));
    up(34, 2);
    dispatcher.mutate(|tree| owner.shutdown(tree)).unwrap();
    assert!(a.take().is_empty());

    tx.send(false).unwrap();
    assert!(recv(&server, &rx).is_empty());
    worker.join().unwrap();
}

#[test]
fn native_touch_down_stops_later_wire_grant_when_sleep_begins() {
    assert_touch_down_rechecks_seat_epoch(false, false);
}

#[test]
fn native_touch_down_stops_later_wire_grant_when_sleep_begins_and_ends() {
    assert_touch_down_rechecks_seat_epoch(true, false);
}

#[test]
fn native_touch_down_rechecks_epoch_after_recipient_accept_callback() {
    assert_touch_down_rechecks_seat_epoch(true, true);
}

fn assert_touch_down_rechecks_seat_epoch(wake_in_callback: bool, revoke_during_accept: bool) {
    use Event::*;
    use lawn_compositor::wayland::serial_tracker::EventType;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 600));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    seat.set_has_touch(true);
    let session = SessionController::new(None, None, SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    let first = SiblingTouch::new(None);
    let _first_touch = Touch::new_for_seat(&seat, first.clone());

    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    create_seat_global(&server, seat.clone()).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    let client = server.insert_client(stream).unwrap();
    let (tx, commands) = mpsc::channel();
    let (out, rx) = mpsc::channel();
    let worker = thread::spawn(move || wire_peer(peer, commands, out));
    assert!(recv(&server, &rx).is_empty());
    let resources = server.with_state(|s| s.surface_resources.clone()).unwrap();
    let external = resources
        .surfaces()
        .into_iter()
        .find(|id| {
            resources
                .resource_for_surface(*id)
                .unwrap()
                .client()
                .unwrap()
                .id()
                == client.id()
        })
        .unwrap();
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(external, Some(&scene.root().reference()));
            tree.set_surface_position(external, Point::new(100, 100));
            assert!(tree.is_mapped(external));
        })
        .unwrap();
    let wire = || {
        tx.send(true).unwrap();
        recv(&server, &rx)
    };
    let down = |time, id| {
        dispatcher
            .mutate(|tree| seat.on_touch_down(tree, ns(time), id, p(110., 120.)))
            .unwrap()
    };
    let up = |time, id| {
        dispatcher
            .mutate(|tree| seat.on_touch_up(tree, ns(time), id))
            .unwrap()
    };
    let grant = |id| {
        dispatcher.read(|tree| {
            seat.touch_point_on(tree, Some(external), Some(id))
                .is_some()
        })
    };

    let time = 1;
    first.surface.set(Some(external));
    let state = session.clone();
    let hook = Box::new(move || {
        state.set_sleeping(true);
        if wake_in_callback {
            state.set_sleeping(false);
        }
    });
    if revoke_during_accept {
        first.accept_hook.replace(Some(hook));
    } else {
        first.down_hook.replace(Some(hook));
    }
    let serials = server.serial_tracker();
    let before = serials.next_serial(EventType::OtherEvent);
    down(time, 1);
    let after = serials.next_serial(EventType::OtherEvent);
    assert_eq!(
        (after.wrapping_sub(before), wire()),
        (1, Vec::new()),
        "late wire recipient must not mint input serial or receive Down"
    );
    if revoke_during_accept {
        assert!(first.events.take().is_empty());
        assert!(
            !grant(1),
            "unclaimed hit must not authorize another operation"
        );
    } else {
        assert_eq!(first.events.take(), [Down(ns(time), 1, p(10., 20.))]);
        assert!(
            grant(1),
            "already admitted first owner retains its exact contact until cleanup"
        );
    }
    up(time + 1, 1);
    if revoke_during_accept {
        assert!(first.events.take().is_empty());
    } else {
        assert_eq!(first.events.take(), [Up(ns(time + 1), 1)]);
    }
    assert!(wire().is_empty() && !grant(1));

    // Independent fresh awake event; first delegate is now ineligible,
    // and the actual wire resource obtains one serial and one contact.
    session.set_sleeping(false);
    first.surface.set(None);
    let before = serials.next_serial(EventType::OtherEvent);
    down(time + 2, 2);
    let after = serials.next_serial(EventType::OtherEvent);
    assert_eq!(after, before.wrapping_add(2));
    assert_eq!(
        serials.event_type(before.wrapping_add(1)),
        Some(EventType::TouchDown)
    );
    assert_eq!(wire(), [Down(ns(time + 2), 2, p(10., 20.))]);
    assert!(grant(2));
    up(time + 3, 2);
    assert_eq!(wire(), [Up(ns(time + 3), 2)]);
    assert!(!grant(2));
    tx.send(false).unwrap();
    assert!(recv(&server, &rx).is_empty());
    worker.join().unwrap();
}
