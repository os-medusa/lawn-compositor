// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Authenticated source owner and gated synthetic capture only. All Wayland clients
// are private socketpairs and all pixels come from an independent EGL pbuffer.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::main_loop::MainLoop,
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
    },
    scene::scene::Scene,
    session::{session_controller::SessionController, session_state::SessionState},
    wayland::{
        protocols::{
            ProtocolState,
            image_capture::{Composited, ImageCaptureManager, Painters, buffer_damage},
            wl_shm::create_shm_global,
        },
        server::Server,
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1 as src, ext_output_image_capture_source_manager_v1 as om,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as cm,
        ext_image_copy_capture_session_v1 as sess,
    },
};
#[derive(Default)]
struct State {
    stopped: usize,
    sizes: Vec<(u32, u32)>,
    shm_argb: bool,
    done: usize,
    events: Vec<String>,
    failed: Vec<frame::FailureReason>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore om::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ignore src::ExtImageCaptureSourceV1);
delegate_noop!(State: ignore cm::ExtImageCopyCaptureManagerV1);
impl Dispatch<sess::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &sess::ExtImageCopyCaptureSessionV1,
        event: sess::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            sess::Event::BufferSize { width, height } => s.sizes.push((width, height)),
            sess::Event::ShmFormat { format } => {
                s.shm_argb |= format == wayland_client::WEnum::Value(wl_shm::Format::Argb8888)
            }
            sess::Event::Done => s.done += 1,
            sess::Event::Stopped => s.stopped += 1,
            _ => {}
        }
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &frame::ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame::Event::Transform { .. } => s.events.push("transform".into()),
            frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => s.events.push(format!("damage:{x},{y},{width},{height}")),
            frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => s
                .events
                .push(format!("time:{tv_sec_hi},{tv_sec_lo},{tv_nsec}")),
            frame::Event::Ready => s.events.push("ready".into()),
            frame::Event::Failed { reason } => {
                if let wayland_client::WEnum::Value(v) = reason {
                    s.failed.push(v);
                }
            }
            _ => {}
        }
    }
}
/// EGL setup can take seconds on software/TCG renderers. A prepared
/// renderer lets timed capture tests exercise the actual request lifecycle,
/// without spending their production deadline on unrelated context creation.
struct PreparedCapturePaint {
    renderer: EglRenderer,
    target: Rc<RefCell<EglRenderTarget>>,
}
impl PreparedCapturePaint {
    fn new() -> Self {
        let context = EglContext::create_surfaceless(8).unwrap();
        let size = Size::new(12, 8);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        Self {
            renderer: EglRenderer::new(context),
            target,
        }
    }
}

struct Fixture {
    main: MainLoop,
    _scene: Scene,
    server: Rc<Server<ProtocolState>>,
    manager: Rc<ImageCaptureManager>,
    gate: Rc<SessionController>,
    authorized: Arc<AtomicBool>,
    repaints: Rc<Cell<u32>>,
    output: lawn_compositor::wayland::protocols::wl_output::OutputId,
}
impl Fixture {
    fn new(auth: bool) -> Self {
        Self::with_capture_policy(auth, || true)
    }
    fn with_capture_policy(auth: bool, policy: impl Fn() -> bool + 'static) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(tree, false).unwrap();
        create_shm_global(&server.handle());
        let output = Output {
            pixel_size: Size::new(12, 8),
            name: "capture-test".into(),
            logical_extent: Size::new(12, 8),
            ..Default::default()
        };
        let output = server
            .with_state(|s| {
                s.outputs
                    .create(&server.handle(), output, main.event_loop())
            })
            .unwrap();
        let gate = SessionController::new(None, None, SessionState::Active);
        let granted = Arc::new(AtomicBool::new(auth));
        let allow = granted.clone();
        let repaints = Rc::new(Cell::new(0));
        let repaint = repaints.clone();
        let permission = gate.clone();
        let manager = ImageCaptureManager::new(
            &server,
            main.event_loop(),
            Arc::new(move |_| allow.load(Ordering::SeqCst)),
            Some(Arc::new(|_| true)),
            Rc::new(move || policy() && permission.allows_capture()),
            Rc::new(move || repaint.set(repaint.get() + 1)),
        )
        .unwrap();
        manager.observe_session(gate.clone());
        Self {
            main,
            _scene: scene,
            server,
            manager,
            gate,
            authorized: granted,
            repaints,
            output,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    #[track_caller]
    fn wait<T>(&self, rx: &mpsc::Receiver<T>) -> T {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer gone"),
                _ => {}
            }
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < end, "wire deadline");
        }
    }
    fn paint(&self, generation: u64) {
        self.paint_prepared(generation, &mut PreparedCapturePaint::new());
    }
    fn paint_prepared(&self, generation: u64, paint: &mut PreparedCapturePaint) {
        self.stage(generation, paint);
        self.manager.presented(generation, 1_000_000_023);
    }
    fn stage(&self, generation: u64, paint: &mut PreparedCapturePaint) {
        let PreparedCapturePaint { renderer, target } = paint;
        let size = Size::new(12, 8);
        renderer.set_output_context(OutputRenderContext {
            output_id: "capture-test".into(),
            native_target_size: size,
            logical_viewport: Rect::from(size),
            frame: generation,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        let mut paint = |r: &mut EglRenderer, _: bool| {
            r.clear(Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            });
        };
        self.manager.render_pending(
            renderer,
            &mut Painters {
                scene: &mut paint,
                composited: Some(&|| Composited::Unusable),
                cursors: None,
                cursor_bounds: None,
                root: None,
            },
        );
        assert!(renderer.end_frame(target));
    }
}
struct Peer {
    _globals: GlobalList,
    conn: Connection,
    q: EventQueue<State>,
    state: State,
    session: sess::ExtImageCopyCaptureSessionV1,
    shm: wl_shm::WlShm,
}
impl Peer {
    fn new(stream: UnixStream) -> Self {
        let conn = Connection::from_socket(stream).unwrap();
        let (globals, q) = registry_queue_init::<State>(&conn).unwrap();
        let h = q.handle();
        let output: wl_output::WlOutput = globals.bind(&h, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&h, 1..=1, ()).unwrap();
        let source: om::ExtOutputImageCaptureSourceManagerV1 = globals.bind(&h, 1..=1, ()).unwrap();
        let copy: cm::ExtImageCopyCaptureManagerV1 = globals.bind(&h, 1..=1, ()).unwrap();
        let src = source.create_source(&output, &h, ());
        let session = copy.create_session(&src, cm::Options::empty(), &h, ());
        src.destroy();
        Self {
            _globals: globals,
            conn,
            q,
            state: State::default(),
            session,
            shm,
        }
    }
    fn sync(&mut self) {
        self.q.roundtrip(&mut self.state).unwrap();
    }
    fn buffer(&self, format: wl_shm::Format) -> (File, wl_buffer::WlBuffer) {
        let fd =
            rustix::fs::memfd_create("test-capture-only", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 12 * 8 * 4).unwrap();
        let file = File::from(fd);
        let h = self.q.handle();
        let pool = self.shm.create_pool(file.as_fd(), 12 * 8 * 4, &h, ());
        let buffer = pool.create_buffer(0, 12, 8, 48, format, &h, ());
        pool.destroy();
        (file, buffer)
    }
}
#[test]
fn socketpair_output_capture_shm_pixels_and_event_order() {
    let f = Fixture::new(true);
    let socket = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut p = Peer::new(socket);
        p.sync();
        assert_eq!(p.state.sizes, [(12, 8)]);
        assert!(p.state.shm_argb);
        assert_eq!(p.state.done, 1);
        let (mut file, buffer) = p.buffer(wl_shm::Format::Argb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&buffer);
        r.damage_buffer(0, 0, 12, 8);
        r.capture();
        p.sync();
        tx.send(0).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert!(p.state.events.is_empty());
        assert!(p.state.failed.is_empty());
        tx.send(1).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert_eq!(
            p.state.events,
            ["transform", "damage:0,0,12,8", "time:0,1,23", "ready"]
        );
        let mut data = vec![];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_to_end(&mut data).unwrap();
        assert!(data.chunks_exact(4).all(|p| p == [0, 0, 255, 255]));
        r.destroy();
        p.state.events.clear();
        let retry = p.session.create_frame(&p.q.handle(), ());
        retry.attach_buffer(&buffer);
        retry.capture();
        p.sync();
        tx.send(2).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert!(
            p.state.events.is_empty(),
            "no ready or fabricated time on discard"
        );
        assert_eq!(p.state.failed, [frame::FailureReason::Unknown]);
        retry.destroy();
        buffer.destroy();
        p.session.destroy();
        p.sync();
        tx.send(3).unwrap();
    });
    assert_eq!(f.wait(&rx), 0);
    assert!(f.manager.needs_composition("capture-test"));
    let mut painter = PreparedCapturePaint::new();
    f.stage(7, &mut painter);
    f.manager.presented(6, 999_000_000); // Different generation.
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 1);
    f.manager.presented(7, 1_000_000_023);
    assert!(!f.manager.has_pending("capture-test"));
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 2);
    f.stage(8, &mut painter);
    f.manager.discarded(8);
    f.manager.presented(8, 2_000_000_023); // No resurrection.
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 3);
    worker.join().unwrap();
    assert!(f.repaints.get() >= 2);
}
#[test]
fn socketpair_capture_revocation_and_lock_do_not_produce_pixels() {
    let f = Fixture::new(true);
    let socket = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut p = Peer::new(socket);
        p.sync();
        let (mut file, buffer) = p.buffer(wl_shm::Format::Argb8888);
        for i in 0..2 {
            let r = p.session.create_frame(&p.q.handle(), ());
            r.attach_buffer(&buffer);
            r.capture();
            p.sync();
            tx.send(i).unwrap();
            wait.recv().unwrap();
            p.sync();
            assert_eq!(
                p.state.failed.last(),
                Some(&if i == 0 {
                    frame::FailureReason::Unknown
                } else {
                    frame::FailureReason::Stopped
                })
            );
            assert!(p.state.events.is_empty());
            r.destroy();
            p.sync();
        }
        let mut data = vec![];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_to_end(&mut data).unwrap();
        assert!(data.iter().all(|&b| b == 0));
        tx.send(2).unwrap();
    });
    assert_eq!(f.wait(&rx), 0);
    assert!(f.manager.has_pending("capture-test"));
    assert!(f.gate.request_lock());
    assert!(!f.manager.has_pending("capture-test"));
    assert!(!f.manager.needs_composition("capture-test"));
    f.gate.notify_frame_presented();
    assert!(f.gate.request_unlock());
    f.gate.notify_frame_presented();
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 1);
    f.authorized.store(false, Ordering::SeqCst);
    f.paint(8);
    assert!(!f.manager.has_pending("capture-test"));
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 2);
    worker.join().unwrap();
}
#[test]
fn bindable_does_not_authorize_source_or_session() {
    let f = Fixture::new(false);
    let socket = f.peer();
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut p = Peer::new(socket);
        p.sync();
        assert_eq!(p.state.stopped, 1);
        assert!(p.state.sizes.is_empty());
        let (_, buffer) = p.buffer(wl_shm::Format::Argb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&buffer);
        r.capture();
        p.sync();
        assert_eq!(p.state.failed, [frame::FailureReason::Stopped]);
        tx.send(()).unwrap();
    });
    f.wait(&rx);
    assert!(!f.manager.has_pending("capture-test"));
    worker.join().unwrap();
}
#[test]
fn capture_authority_withdrawn_by_admission_callback_is_not_queued() {
    // An authority provider is callable code. Both sides may report allowed
    // after a generation change, but this request belongs to the old call.
    let on_check = Rc::new(Cell::new(None::<std::rc::Weak<ImageCaptureManager>>));
    let hook = on_check.clone();
    let f = Fixture::with_capture_policy(true, move || {
        if let Some(owner) = hook.take().and_then(|owner| owner.upgrade()) {
            owner.invalidate_output_generation();
        }
        true
    });
    on_check.set(Some(Rc::downgrade(&f.manager)));
    let epoch = f.manager.capture_epoch();
    let stopped = Rc::new(Cell::new(false));
    let result = stopped.clone();
    let _handle = f.manager.capture(
        Some(ImageCaptureManager::output_source("capture-test")),
        false,
        Box::new(move |image, _| {
            assert!(image.is_null());
            assert!(!result.replace(true));
        }),
    );
    assert_ne!(f.manager.capture_epoch(), epoch);
    assert!(f.manager.allowed());
    assert!(!f.manager.has_pending("capture-test"));
    assert_eq!(f.repaints.get(), 0);
    f.main.event_loop().dispatch().unwrap();
    assert!(stopped.get());
}

#[test]
fn capture_protocol_reports_denial_without_waiting_for_a_repaint() {
    // The denied request is terminal, but the session remains live. Check
    // the response with no render while blocked, then retry on the same
    // session with a genuinely new frame after admission has reopened.
    let f = Fixture::new(true);
    let socket = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut p = Peer::new(socket);
        p.sync();
        assert_eq!(p.state.done, 1);
        let (_file, buffer) = p.buffer(wl_shm::Format::Argb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&buffer);
        p.sync();
        tx.send(0).unwrap();
        wait.recv().unwrap();

        r.capture();
        p.sync();
        assert_eq!(p.state.failed, [frame::FailureReason::Unknown]);
        assert_eq!(p.state.stopped, 0);
        assert!(p.state.events.is_empty());
        r.destroy();
        p.sync();
        tx.send(1).unwrap();
        wait.recv().unwrap();

        let fresh = p.session.create_frame(&p.q.handle(), ());
        fresh.attach_buffer(&buffer);
        fresh.capture();
        p.sync();
        tx.send(2).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert_eq!(p.state.failed, [frame::FailureReason::Unknown]);
        assert_eq!(p.state.stopped, 0);
        assert_eq!(
            p.state.events,
            ["transform", "damage:0,0,12,8", "time:0,1,23", "ready"]
        );
        fresh.destroy();
        buffer.destroy();
        p.session.destroy();
        p.sync();
        tx.send(3).unwrap();
    });
    assert_eq!(f.wait(&rx), 0);
    assert!(f.gate.request_lock());
    f.gate.notify_frame_presented();
    assert!(f.gate.request_unlock());
    let before = f.repaints.get();
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 1);
    assert!(!f.manager.has_pending("capture-test"));
    assert_eq!(f.repaints.get(), before);

    f.gate.notify_frame_presented();
    assert_eq!(f.gate.state(), SessionState::Active);
    assert!(!f.manager.has_pending("capture-test"));
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 2);
    assert!(f.manager.has_pending("capture-test"));
    f.paint(11);
    assert!(!f.manager.has_pending("capture-test"));
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 3);
    worker.join().unwrap();
}

#[test]
fn capture_requested_during_unlock_is_rejected_not_replayed_on_active() {
    // In-process request and compositor-owned test pixels only. No client
    // buffer or native output is needed to observe admission.
    let f = Fixture::new(true);
    let source = ImageCaptureManager::output_source("capture-test");
    let results = Rc::new(RefCell::new(Vec::new()));
    let request = || {
        let results = results.clone();
        f.manager.capture(
            Some(source.clone()),
            false,
            Box::new(move |image, _| results.borrow_mut().push(!image.is_null())),
        )
    };

    assert!(f.gate.request_lock());
    f.gate.notify_frame_presented();
    assert!(f.gate.request_unlock());
    assert_eq!(f.gate.state(), SessionState::Unlocking);
    let _denied = request();
    assert!(
        !f.manager.has_pending("capture-test"),
        "blocked request was queued"
    );

    f.gate.notify_frame_presented();
    assert_eq!(f.gate.state(), SessionState::Active);
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(&*results.borrow(), &[false]);
    assert!(!f.manager.has_pending("capture-test"));

    let _fresh = request();
    assert!(f.manager.has_pending("capture-test"));
    f.paint(11);
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(&*results.borrow(), &[false, true]);
}

#[test]
fn internal_posted_image_is_invalidated_by_lock_epoch_and_handle_drop() {
    let f = Fixture::new(true);
    let source = ImageCaptureManager::output_source("capture-test");
    let result = Rc::new(RefCell::new(vec![]));
    let result_clone = result.clone();
    let _h = f.manager.capture(
        Some(source.clone()),
        false,
        Box::new(move |image, _| result_clone.borrow_mut().push(image.is_null())),
    );
    f.paint(11);
    assert!(result.borrow().is_empty());
    assert!(f.gate.request_lock());
    f.gate.notify_frame_presented();
    assert!(f.gate.request_unlock());
    f.gate.notify_frame_presented();
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(&*result.borrow(), &[true]);
    let r = result.clone();
    let h = f.manager.capture(
        Some(source),
        false,
        Box::new(move |image, _| r.borrow_mut().push(image.is_null())),
    );
    drop(h);
    f.paint(12);
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(result.borrow().len(), 1);
}
#[test]
fn source_damage_converts_fractional_native_content_and_rotations() {
    let viewport = Rect::new(-20, 10, 8, 8);
    let region = Region::from(Rect::new(-19, 11, 2, 2));
    let size = Size::new(16, 16);
    assert_eq!(
        buffer_damage(&region, viewport, 1.5, 0, Rect::new(2, 2, 12, 12), size),
        [Rect::new(3, 3, 4, 4)]
    );
    assert_eq!(
        buffer_damage(&region, viewport, 1.5, 1, Rect::new(2, 2, 12, 12), size),
        [Rect::from(size)]
    );
}
#[test]
fn screen_grabber_collects_synthetic_slots_and_abandons_partial_images_on_epoch_change() {
    use lawn_compositor::shell::screenshot::screen_grabber::ScreenGrabber;
    let f = Fixture::new(true);
    let grabber = ScreenGrabber::new(f.main.event_loop(), &f.manager);
    let mut painter = PreparedCapturePaint::new();
    let (tx, rx) = mpsc::channel();
    grabber.grab_outputs(
        &["capture-test".into()],
        false,
        Box::new(move |images| {
            tx.send(images).unwrap();
        }),
    );
    f.paint_prepared(20, &mut painter);
    let images = f.wait(&rx);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].pixel(0, 0), 0xffff0000);
    let (tx, rx) = mpsc::channel();
    grabber.grab_outputs(
        &["capture-test".into(), "missing-output".into()],
        false,
        Box::new(move |images| {
            tx.send(images).unwrap();
        }),
    );
    // Reuse the renderer proven by the first capture. No cold EGL setup
    // may consume the request deadline before the intended epoch change.
    f.paint_prepared(21, &mut painter);
    f.main.event_loop().dispatch().unwrap();
    assert!(rx.try_recv().is_err());
    f.gate.request_lock();
    f.gate.notify_frame_presented();
    f.gate.request_unlock();
    f.gate.notify_frame_presented();
    let images = f.wait(&rx);
    assert_eq!(images.len(), 2);
    assert!(images.iter().all(|image| image.is_null()));
}
#[test]
fn screen_grabber_returns_partial_images_at_deadline_without_epoch_change() {
    use lawn_compositor::shell::screenshot::screen_grabber::{ScreenGrabber, TIMEOUT};
    let f = Fixture::new(true);
    let grabber = ScreenGrabber::new(f.main.event_loop(), &f.manager);
    let mut painter = PreparedCapturePaint::new();
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    grabber.grab_outputs(
        &["capture-test".into(), "missing-output".into()],
        false,
        Box::new(move |images| tx.send((started.elapsed(), images)).unwrap()),
    );
    f.paint_prepared(22, &mut painter);
    let (elapsed, images) = f.wait(&rx);
    assert!(elapsed >= TIMEOUT);
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].pixel(0, 0), 0xffff0000);
    assert!(images[1].is_null());
}
#[test]
fn source_buffer_validation_output_constraints_and_retirement() {
    let f = Fixture::new(true);
    let socket = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut p = Peer::new(socket);
        p.sync();
        let (_, invalid) = p.buffer(wl_shm::Format::Xrgb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&invalid);
        r.capture();
        p.sync();
        tx.send(0).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert_eq!(p.state.failed, [frame::FailureReason::BufferConstraints]);
        r.destroy();
        invalid.destroy();
        p.sync();
        let (_, buffer) = p.buffer(wl_shm::Format::Argb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&buffer);
        r.capture();
        buffer.destroy();
        p.sync();
        tx.send(1).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert_eq!(
            p.state.failed,
            [
                frame::FailureReason::BufferConstraints,
                frame::FailureReason::BufferConstraints
            ]
        );
        r.destroy();
        p.sync();
        let (_, buffer) = p.buffer(wl_shm::Format::Argb8888);
        let r = p.session.create_frame(&p.q.handle(), ());
        r.attach_buffer(&buffer);
        r.capture();
        p.sync();
        tx.send(2).unwrap();
        wait.recv().unwrap();
        p.sync();
        assert_eq!(p.state.sizes, [(12, 8), (10, 6)]);
        assert_eq!(p.state.stopped, 1);
        assert_eq!(p.state.failed.last(), Some(&frame::FailureReason::Stopped));
        assert!(p.state.events.is_empty());
        r.destroy();
        p.sync();
        tx.send(3).unwrap();
    });
    assert_eq!(f.wait(&rx), 0);
    f.paint(31);
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 1);
    f.paint(32);
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 2);
    let outputs = f.server.with_state(|s| s.outputs.clone()).unwrap();
    let mut metrics = outputs.metrics(f.output).unwrap();
    metrics.pixel_size = Size::new(10, 6);
    assert!(outputs.update(&f.server, f.output, metrics));
    assert!(outputs.remove(&f.server.handle(), f.output).unwrap());
    assert!(!f.manager.has_pending("capture-test"));
    go.send(()).unwrap();
    assert_eq!(f.wait(&rx), 3);
    worker.join().unwrap();
}
#[test]
fn source_frame_protocol_errors_are_fatal_and_have_original_codes() {
    for (mode, code) in [(0, 1u32), (1, 2u32), (2, 3u32), (3, 1u32)] {
        let f = Fixture::new(true);
        let socket = f.peer();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut p = Peer::new(socket);
            p.sync();
            let r = p.session.create_frame(&p.q.handle(), ());
            match mode {
                0 => r.capture(),
                1 => r.damage_buffer(-1, 0, 1, 1),
                2 => {
                    let (_, buffer) = p.buffer(wl_shm::Format::Argb8888);
                    r.attach_buffer(&buffer);
                    r.capture();
                    r.damage_buffer(0, 0, 1, 1);
                }
                _ => {
                    let _duplicate = p.session.create_frame(&p.q.handle(), ());
                }
            }
            assert!(p.q.roundtrip(&mut p.state).is_err());
            let err = p
                .conn
                .protocol_error()
                .expect("fatal capture protocol error");
            assert_eq!(err.code, code);
            assert_eq!(
                err.object_interface,
                if mode == 3 {
                    "ext_image_copy_capture_session_v1"
                } else {
                    "ext_image_copy_capture_frame_v1"
                }
            );
            tx.send(()).unwrap();
        });
        f.wait(&rx);
        worker.join().unwrap();
    }
}
