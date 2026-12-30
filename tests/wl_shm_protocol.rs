// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, surface::SurfaceBuffer},
    core::main_loop::MainLoop,
    render::{sync_fence::SyncFence, texture::PixelFormat},
    wayland::{
        protocols::{ProtocolState, wl_shm::create_shm_global},
        server::Server,
    },
};
use lawn_toolkit::base::geometry::Size;
use std::{
    fs::File,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle, WEnum,
    backend::WaylandError,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
#[derive(Default)]
struct ClientState {
    formats: Vec<wl_shm::Format>,
    releases: u32,
    frames: Vec<u32>,
    preferred_scales: Vec<u32>,
    output_events: Vec<OutputEvent>,
    presentation_clock: Option<u32>,
    presentation_events: Vec<FeedbackEvent>,
    surface_outputs: Vec<bool>,
    input: Vec<InputEvent>,
    pointer_ext: Vec<PointerExtEvent>,
    capture_events: Vec<CaptureEvent>,
    background_caps: Vec<u32>,
    primary_events: Vec<PrimaryEvent>,
    primary_offer: Option<primary_offer::ZwpPrimarySelectionOfferV1>,
    data_events: Vec<DataEvent>,
    data_selection: Option<wl_data_offer::WlDataOffer>,
    data_drag: Option<wl_data_offer::WlDataOffer>,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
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
impl wayland_client::Dispatch<wl_shm::WlShm, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format {
            format: WEnum::Value(format),
        } = event
        {
            state.formats.push(format);
        }
    }
}
impl wayland_client::Dispatch<wl_shm_pool::WlShmPool, ()> for ClientState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl wayland_client::Dispatch<wl_buffer::WlBuffer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            state.releases += 1;
        }
    }
}
struct Fixture {
    _main: MainLoop,
    server: Rc<Server<ProtocolState>>,
}
impl Fixture {
    fn new(rgb10: bool) -> Self {
        let main = MainLoop::new().unwrap();
        let surfaces = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(surfaces, rgb10).unwrap();
        create_shm_global(&server.handle());
        Self {
            _main: main,
            server,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn pump(&self) {
        self.server.dispatch(Duration::ZERO).unwrap();
        self.server.flush().unwrap();
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "real SHM protocol deadline");
            self.pump();
            thread::yield_now();
        }
    }
    fn buffers(&self) -> Vec<Rc<dyn SurfaceBuffer>> {
        self.server
            .with_state(|s| s.buffers().into_iter().map(|(_, b)| b).collect())
            .unwrap()
    }
}
fn file(size: u64) -> File {
    let fd = rustix::fs::memfd_create("lawn-shm-wire", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let file = File::from(fd);
    file.set_len(size).unwrap();
    file
}
#[test]
fn real_shm_formats_pool_resize_buffer_outlives_pool_and_native_release() {
    let fixture = Fixture::new(true);
    let peer = fixture.peer();
    let (backed, ready) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (destroyed, done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        f.set_len(8192).unwrap();
        pool.resize(8192);
        f.write_at(&[11, 22, 33, 44], 4096).unwrap();
        let buffer = pool.create_buffer(4096, 1, 1, 4, wl_shm::Format::Argb8888, &q.handle(), ());
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        backed.send(state.formats.clone()).unwrap();
        permit.recv().unwrap();
        while state.releases == 0 {
            q.blocking_dispatch(&mut state).unwrap();
        }
        assert_eq!(state.releases, 1);
        buffer.destroy();
        q.roundtrip(&mut state).unwrap();
        destroyed.send(()).unwrap();
    });
    let formats = fixture.recv(&ready);
    let expected = if cfg!(target_endian = "little") {
        vec![
            wl_shm::Format::Xrgb8888,
            wl_shm::Format::Argb8888,
            wl_shm::Format::Xrgb2101010,
        ]
    } else {
        vec![wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888]
    };
    assert_eq!(formats, expected);
    assert_eq!(
        fixture.server.with_state(|s| s.shm_pool_count()).unwrap(),
        0
    );
    let buffer = fixture.buffers().pop().unwrap();
    assert_eq!(buffer.size(), Size::new(1, 1));
    assert_eq!(buffer.stride(), 4);
    assert_eq!(buffer.format(), PixelFormat::Bgra8888);
    assert_eq!(
        buffer.with_pixel_access(&mut |ptr, len| {
            assert_eq!(len, 4);
            // Copy only while actual guarded mapping is borrowed.
            #[allow(unsafe_code)]
            unsafe {
                let mut bytes = [0u8; 4];
                std::ptr::copy_nonoverlapping(ptr, bytes.as_mut_ptr(), 4);
                assert_eq!(bytes, [11, 22, 33, 44]);
            }
        }),
        Some(true)
    );
    buffer.buffer().on_attach(false);
    buffer.buffer().on_contents_consumed(SyncFence::default());
    go.send(()).unwrap();
    fixture.recv(&done);
    assert!(fixture.buffers().is_empty());
    // A compositor reference can survive the client destroying its native
    // wl_buffer. The release/fault callbacks have both been cleared.
    buffer.buffer().on_detach(false);
    buffer.buffer().on_attach(false);
    buffer.buffer().on_contents_consumed(SyncFence::default());
    buffer.buffer().report_fault();
    client.join().unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Invalid {
    Unsupported,
    Disabled10,
    Geometry,
    Shrink,
    ShortFd,
}
fn protocol_error(error: WaylandError) -> u32 {
    match error {
        WaylandError::Protocol(error) => error.code,
        other => panic!("expected protocol error, got {other:?}"),
    }
}
#[test]
fn original_invalid_format_geometry_resize_and_fd_post_fatal_wire_errors() {
    for case in [
        Invalid::Unsupported,
        Invalid::Disabled10,
        Invalid::Geometry,
        Invalid::Shrink,
        Invalid::ShortFd,
    ] {
        let fixture = Fixture::new(false);
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state.formats,
                [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888]
            );
            let f = file(4096);
            let pool = shm.create_pool(
                f.as_fd(),
                if matches!(case, Invalid::ShortFd) {
                    8192
                } else {
                    4096
                },
                &q.handle(),
                (),
            );
            match case {
                Invalid::Unsupported => {
                    pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Rgb565, &q.handle(), ());
                }
                Invalid::Disabled10 => {
                    pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb2101010, &q.handle(), ());
                }
                Invalid::Geometry => {
                    pool.create_buffer(4092, 2, 1, 8, wl_shm::Format::Argb8888, &q.handle(), ());
                }
                Invalid::Shrink => {
                    pool.resize(2048);
                }
                Invalid::ShortFd => {}
            }
            // A fatal protocol error may be returned via event queue; the
            // connection retains the actual native protocol error record.
            let _ = q.roundtrip(&mut state).unwrap_err();
            tx.send(protocol_error(
                conn.protocol_error().map(WaylandError::Protocol).unwrap(),
            ))
            .unwrap();
        });
        let actual = fixture.recv(&rx);
        let expected = match case {
            Invalid::Unsupported | Invalid::Disabled10 => {
                wayland_server::protocol::wl_shm::Error::InvalidFormat
            }
            Invalid::Geometry => wayland_server::protocol::wl_shm::Error::InvalidStride,
            _ => wayland_server::protocol::wl_shm::Error::InvalidFd,
        };
        assert_eq!(actual, expected as u32, "{case:?}");
        client.join().unwrap();
        fixture.pump();
        assert!(fixture.buffers().is_empty());
        assert_eq!(fixture.server.tracked_client_count(), 0);
    }
}

#[test]
fn real_backing_file_fault_reports_invalid_fd_once_through_existing_guard() {
    let fixture = Fixture::new(false);
    let peer = fixture.peer();
    let f = file(8192);
    let sender = f.try_clone().unwrap();
    let (ready, received) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        let pool = shm.create_pool(sender.as_fd(), 8192, &q.handle(), ());
        let _buffer = pool.create_buffer(4096, 1, 1, 4, wl_shm::Format::Xrgb8888, &q.handle(), ());
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        ready.send(()).unwrap();
        permit.recv().unwrap();
        let _ = q.roundtrip(&mut state).unwrap_err();
        tx.send(conn.protocol_error().unwrap().code).unwrap();
    });
    fixture.recv(&received);
    let buffer = fixture.buffers().pop().unwrap();
    f.set_len(0).unwrap();
    let ok = buffer.with_pixel_access(&mut |ptr, _| {
        // This is the same real truncated mmap read as the source guard.
        #[allow(unsafe_code)]
        unsafe {
            std::hint::black_box(std::ptr::read_volatile(ptr));
        }
    });
    assert_eq!(ok, Some(false));
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        wayland_server::protocol::wl_shm::Error::InvalidFd as u32
    );
    client.join().unwrap();
    fixture.pump();
    assert_eq!(fixture.server.tracked_client_count(), 0);
}

#[cfg(target_endian = "little")]
#[test]
fn packed_rgb10_is_captured_when_native_pool_is_created() {
    let fixture = Fixture::new(true);
    let peer = fixture.peer();
    let (created, first) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (published, second) = mpsc::channel();
    let (continue_test, next) = mpsc::channel();
    let (error, done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        assert!(state.formats.contains(&wl_shm::Format::Xrgb2101010));
        let f = file(4096);
        let old = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        created.send(()).unwrap();
        permit.recv().unwrap();
        let _buffer = old.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb2101010, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        published.send(()).unwrap();
        next.recv().unwrap();
        let new = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        new.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb2101010, &q.handle(), ());
        let _ = q.roundtrip(&mut state).unwrap_err();
        error.send(conn.protocol_error().unwrap().code).unwrap();
    });
    fixture.recv(&first);
    fixture
        .server
        .with_state_mut(|s| s.set_packed_rgb10_shm(false))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&second);
    assert_eq!(fixture.buffers()[0].format(), PixelFormat::Xrgb2101010);
    continue_test.send(()).unwrap();
    assert_eq!(
        fixture.recv(&done),
        wayland_server::protocol::wl_shm::Error::InvalidFormat as u32
    );
    client.join().unwrap();
    fixture.pump();
    assert!(fixture.buffers().is_empty());
}

macro_rules! empty_dispatch {
    ($iface:path, $event:path) => {
        impl wayland_client::Dispatch<$iface, ()> for ClientState {
            fn event(
                _: &mut Self,
                _: &$iface,
                _: $event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
empty_dispatch!(wl_compositor::WlCompositor, wl_compositor::Event);
impl wayland_client::Dispatch<wl_surface::WlSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { .. } => state.surface_outputs.push(true),
            wl_surface::Event::Leave { .. } => state.surface_outputs.push(false),
            _ => {}
        }
    }
}
empty_dispatch!(wl_region::WlRegion, wl_region::Event);
impl wayland_client::Dispatch<wl_callback::WlCallback, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.frames.push(callback_data);
        }
    }
}

#[test]
fn real_surface_uses_same_shm_buffer_scaled_region_snapshot_and_frame_callback() {
    use lawn_compositor::{
        scene::{node::NodeView, scene::Scene},
        wayland::protocols::wl_compositor::create_compositor_global,
    };
    use lawn_toolkit::base::geometry::{Point, Rect};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let surfaces =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(surfaces.clone(), false).unwrap();
    create_shm_global(&server.handle());
    create_compositor_global(&server.handle());
    let fixture = Fixture {
        _main: main,
        server,
    };
    let (accepted, peer) = UnixStream::pair().unwrap();
    let id = fixture.server.insert_client(accepted).unwrap().id();
    fixture.server.set_client_scale(&id, 2.);
    fixture
        .server
        .set_client_surfaces_initially_hidden(&id, true);
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let region = comp.create_region(&q.handle(), ());
        region.add(1, 1, 9, 9);
        surface.set_opaque_region(Some(&region));
        surface.set_input_region(Some(&region));
        region.subtract(1, 1, 9, 9);
        region.destroy();
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        let buffer = pool.create_buffer(0, 40, 20, 160, wl_shm::Format::Argb8888, &q.handle(), ());
        pool.destroy();
        surface.attach(Some(&buffer), 2, 4);
        surface.damage(0, 0, 40, 20);
        let _frame = surface.frame(&q.handle(), ());
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        assert!(state.frames.is_empty());
        ready.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.frames, [123]);
        surface.destroy();
        buffer.destroy();
        q.roundtrip(&mut state).unwrap();
        done.send(()).unwrap();
    });
    fixture.recv(&rx);
    let mapped = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces())
        .unwrap();
    assert_eq!(mapped.len(), 1);
    let surface = mapped[0];
    surfaces.read(|tree| {
        let s = tree.surface(surface).unwrap();
        assert_eq!(s.buffer_size(), Size::new(40, 20));
        assert_eq!(s.content_size(), Size::new(20, 10));
        assert_eq!(s.offset(), Point::new(1, 2));
        assert_eq!(s.opaque_region().rects(), &[Rect::new(1, 1, 4, 4)]);
        assert_eq!(s.input_region().unwrap().rects(), &[Rect::new(0, 0, 5, 5)]);
        assert!(tree.is_hidden(surface));
        assert_eq!(
            tree.surface_node(surface)
                .unwrap()
                .with(NodeView::parent)
                .flatten(),
            None
        );
        assert_eq!(s.committed_frame_callback_count(), 1);
    });
    surfaces
        .mutate(|tree| {
            tree.frame_submitted(surface, 0);
            tree.surface_mut(surface).unwrap().frame_drawn(123, 0);
        })
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&finished);
    assert!(surfaces.read(|tree| tree.surface(surface).is_none()));
    assert!(
        fixture
            .server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
    client.join().unwrap();
}

#[test]
fn real_surface_invalid_scale_and_transform_post_original_errors() {
    use lawn_compositor::wayland::protocols::wl_compositor::create_compositor_global;
    use wayland_client::Proxy;
    for bad_scale in [true, false] {
        let fixture = Fixture::new(false);
        create_compositor_global(&fixture.server.handle());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            if bad_scale {
                surface.set_buffer_scale(0);
            } else {
                surface
                    .send_request(wl_surface::Request::SetBufferTransform {
                        transform: WEnum::Unknown(99),
                    })
                    .unwrap();
            }
            let mut state = ClientState::default();
            let _ = q.roundtrip(&mut state).unwrap_err();
            tx.send(conn.protocol_error().unwrap().code).unwrap();
        });
        assert_eq!(
            fixture.recv(&rx),
            if bad_scale {
                wayland_server::protocol::wl_surface::Error::InvalidScale as u32
            } else {
                wayland_server::protocol::wl_surface::Error::InvalidTransform as u32
            }
        );
        client.join().unwrap();
        fixture.pump();
        assert!(
            fixture
                .server
                .with_state(|s| s.surface_resources.surfaces().is_empty())
                .unwrap()
        );
    }
}

#[test]
fn real_frame_cancel_destroys_native_callback_without_done() {
    use lawn_compositor::wayland::protocols::wl_compositor::create_compositor_global;
    use wayland_client::Proxy;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    let (accepted, peer) = UnixStream::pair().unwrap();
    let native = fixture.server.insert_client(accepted).unwrap();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let frame = surface.frame(&q.handle(), ());
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        ready.send(frame.id().protocol_id()).unwrap();
        permit.recv().unwrap();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        done.send(state.frames).unwrap();
    });
    let callback_id = fixture.recv(&rx);
    let callback = native
        .object_from_protocol_id::<wayland_server::protocol::wl_callback::WlCallback>(
            &fixture.server.handle(),
            callback_id,
        )
        .unwrap();
    use wayland_server::Resource;
    let weak = callback.downgrade();
    assert!(weak.upgrade().is_ok());
    go.send(()).unwrap();
    assert!(fixture.recv(&finished).is_empty());
    assert!(weak.upgrade().is_err());
    assert!(
        fixture
            .server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
    client.join().unwrap();
}

#[test]
fn native_dispatch_waits_for_outer_tree_and_shutdown_defers_surface_destruction() {
    use lawn_compositor::wayland::protocols::wl_compositor::create_compositor_global;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let _frame = surface.frame(&q.handle(), ());
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        ready.send(()).unwrap();
        permit.recv().unwrap();
    });
    let (dispatcher, resources) = fixture
        .server
        .with_state(|s| (s.surfaces.clone(), s.surface_resources.clone()))
        .unwrap();
    dispatcher
        .mutate(|_| {
            assert_eq!(
                fixture.server.dispatch(Duration::ZERO).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        })
        .unwrap();
    fixture.recv(&rx);
    let id = resources.surfaces()[0];
    dispatcher
        .mutate(|tree| {
            assert!(tree.surface(id).is_some());
            fixture.server.shutdown().unwrap();
            assert!(tree.surface(id).is_some()); // native destructor queued
            assert_eq!(resources.surfaces(), [id]);
        })
        .unwrap();
    assert!(dispatcher.read(|tree| tree.surface(id).is_none()));
    assert!(resources.surfaces().is_empty());
    go.send(()).unwrap();
    client.join().unwrap();
}

use wayland_client::protocol::{wl_subcompositor, wl_subsurface};
empty_dispatch!(wl_subcompositor::WlSubcompositor, wl_subcompositor::Event);
empty_dispatch!(wl_subsurface::WlSubsurface, wl_subsurface::Event);

#[test]
fn original_native_subsurface_sync_desync_position_stacking_and_inert_roles() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
    };
    use lawn_toolkit::base::geometry::Point;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_subcompositor_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let sub: wl_subcompositor::WlSubcompositor = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let mut state = ClientState::default();
        let p = comp.create_surface(&q.handle(), ());
        let a = comp.create_surface(&q.handle(), ());
        let b = comp.create_surface(&q.handle(), ());
        let sa = sub.get_subsurface(&a, &p, &q.handle(), ());
        let sb = sub.get_subsurface(&b, &a, &q.handle(), ());
        sb.set_desync();
        b.set_buffer_scale(3);
        b.commit();
        sa.set_position(30, 40);
        a.commit();
        let mut step = |n: u32| {
            q.roundtrip(&mut state).unwrap();
            ready.send(n).unwrap();
            permit.recv().unwrap();
        };
        step(0);
        p.commit();
        step(1);
        a.set_buffer_scale(2);
        a.commit();
        step(2);
        sa.set_desync();
        step(3);
        sa.set_sync();
        b.set_buffer_scale(4);
        b.commit();
        step(4);
        sa.place_below(&p);
        p.commit();
        step(5);
        // wl_surface.commit in Wayland 1.25 captures only direct child
        // CUs. A's empty commit now captures B's pending SCU; it remains
        // unapplied until P commits the resulting graph.
        a.commit();
        step(6);
        sa.place_above(&p);
        p.commit();
        step(7);
        p.destroy();
        step(8);
        sa.set_position(1, 2);
        sa.set_desync();
        step(9);
        a.destroy();
        sa.set_sync();
        sa.destroy();
        b.destroy();
        sb.destroy();
        step(10);
    });
    let (dispatcher, resources) = fixture
        .server
        .with_state(|s| (s.surfaces.clone(), s.surface_resources.clone()))
        .unwrap();
    assert_eq!(fixture.recv(&rx), 0);
    let ids = resources.surfaces();
    let (p, a, b) = (ids[0], ids[1], ids[2]);
    for step in 0..=10 {
        if step != 0 {
            assert_eq!(fixture.recv(&rx), step);
        }
        dispatcher.read(|tree| {
            let scale = |id| tree.surface(id).unwrap().mapping().buffer_scale;
            match step {
                0 => {
                    assert_eq!(scale(b), 1);
                    assert_eq!(tree.position(a), Some(Point::default()));
                    assert!(tree.is_synchronized(b));
                    assert_eq!(tree.parent_surface(a), Some(p));
                }
                1 => {
                    assert_eq!(scale(b), 3);
                    assert_eq!(tree.position(a), Some(Point::new(30, 40)));
                }
                2 => assert_eq!(scale(a), 1),
                3 => assert_eq!(scale(a), 2),
                4 => assert_eq!(scale(b), 3),
                5 | 6 => {
                    assert_eq!(scale(b), 3);
                    assert_eq!(
                        tree.sub_surface_stack(p)
                            .unwrap()
                            .iter()
                            .map(|e| e.surface)
                            .collect::<Vec<_>>(),
                        [a, p]
                    );
                }
                7 => {
                    assert_eq!(scale(b), 4);
                    assert_eq!(
                        tree.sub_surface_stack(p)
                            .unwrap()
                            .iter()
                            .map(|e| e.surface)
                            .collect::<Vec<_>>(),
                        [p, a]
                    );
                }
                8 => {
                    assert!(tree.surface(p).is_none());
                    assert_eq!(tree.parent_surface(a), None);
                }
                9 => assert!(tree.surface(a).is_some()),
                10 => {
                    assert!(tree.surface(a).is_none() && tree.surface(b).is_none());
                    assert!(resources.surfaces().is_empty());
                }
                _ => unreachable!(),
            }
        });
        go.send(()).unwrap();
    }
    client.join().unwrap();
}
#[test]
fn live_commit_slots_follow_cached_children_and_isolate_connections() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
    };
    let main = MainLoop::new().unwrap();
    let tree = SurfaceDispatcher::new(main.event_loop().clone());
    let server =
        ProtocolState::create_server_with_cu_limit(tree, false, 2.try_into().unwrap()).unwrap();
    create_compositor_global(&server.handle());
    create_subcompositor_global(&server.handle());
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let survivor = fixture.peer();
    let (done, result) = mpsc::channel();
    let clients = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let handle = q.handle();
        let comp: wl_compositor::WlCompositor = globals.bind(&handle, 4..=4, ()).unwrap();
        let sub: wl_subcompositor::WlSubcompositor = globals.bind(&handle, 1..=1, ()).unwrap();
        let parent = comp.create_surface(&handle, ());
        let a = comp.create_surface(&handle, ());
        let b = comp.create_surface(&handle, ());
        let _a_role = sub.get_subsurface(&a, &parent, &handle, ());
        let _b_role = sub.get_subsurface(&b, &parent, &handle, ());
        let mut state = ClientState::default();
        // Repeatedly compact A, then publish through P. Neither compaction
        // nor publication may leak a reservation.
        for _ in 0..3 {
            a.commit();
            a.commit();
            parent.commit();
        }
        a.commit();
        b.commit();
        q.roundtrip(&mut state).unwrap();

        let other = Connection::from_socket(survivor).unwrap();
        let (globals, mut other_q) = registry_queue_init::<ClientState>(&other).unwrap();
        let comp2: wl_compositor::WlCompositor =
            globals.bind(&other_q.handle(), 4..=4, ()).unwrap();
        let surface = comp2.create_surface(&other_q.handle(), ());
        surface.commit();
        other_q.roundtrip(&mut ClientState::default()).unwrap();
        // Destroying A returns one slot, also usable by a different surface.
        a.destroy();
        let c = comp.create_surface(&handle, ());
        let _c_role = sub.get_subsurface(&c, &parent, &handle, ());
        c.commit();
        q.roundtrip(&mut state).unwrap();
        // Both remaining slots are cached; they still count.
        parent.commit();
        q.roundtrip(&mut state).unwrap_err();
        let error = conn.protocol_error().unwrap();
        assert_eq!(
            (error.object_interface.as_str(), error.object_id, error.code),
            ("wl_display", 1, 2)
        );
        surface.commit();
        other_q.roundtrip(&mut ClientState::default()).unwrap();
        done.send(()).unwrap();
        other
    });
    fixture.recv(&result);
    let _survivor = clients.join().unwrap();
    fixture.pump();
    assert_eq!(
        fixture
            .server
            .with_state(|s| s.surface_resources.surfaces().len())
            .unwrap(),
        1
    );
}

#[test]
fn original_eight_invalid_relationships_post_specific_native_object_error() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
    };
    use wayland_client::Proxy;
    for case in 0..8 {
        let fixture = Fixture::new(false);
        create_compositor_global(&fixture.server.handle());
        create_subcompositor_global(&fixture.server.handle());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let sub: wl_subcompositor::WlSubcompositor =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let p = comp.create_surface(&q.handle(), ());
            let a = comp.create_surface(&q.handle(), ());
            let b = comp.create_surface(&q.handle(), ());
            let sa = sub.get_subsurface(&a, &p, &q.handle(), ());
            let expected_id = if case < 4 {
                sub.id().protocol_id()
            } else {
                sa.id().protocol_id()
            };
            match case {
                0 => {
                    sub.get_subsurface(&p, &p, &q.handle(), ());
                }
                1 => {
                    sub.get_subsurface(&a, &b, &q.handle(), ());
                }
                2 => {
                    sub.get_subsurface(&p, &a, &q.handle(), ());
                }
                3 => {
                    sub.get_subsurface(&b, &a, &q.handle(), ());
                    sub.get_subsurface(&p, &b, &q.handle(), ());
                }
                4 => sa.place_above(&a),
                5 => sa.place_below(&a),
                6 => sa.place_above(&b),
                7 => sa.place_below(&b),
                _ => unreachable!(),
            }
            let mut state = ClientState::default();
            let _ = q.roundtrip(&mut state).unwrap_err();
            let err = conn.protocol_error().unwrap();
            tx.send((err.code, err.object_interface, err.object_id, expected_id))
                .unwrap();
        });
        let (code, interface, id, expected_id) = fixture.recv(&rx);
        assert_eq!(code, 0, "case {case}");
        assert_eq!(
            interface,
            if case < 4 {
                "wl_subcompositor"
            } else {
                "wl_subsurface"
            },
            "case {case}"
        );
        assert_eq!(id, expected_id, "case {case}");
        client.join().unwrap();
        fixture.pump();
        assert!(
            fixture
                .server
                .with_state(|s| s.surface_resources.surfaces().is_empty())
                .unwrap()
        );
    }
}

use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
empty_dispatch!(wp_viewporter::WpViewporter, wp_viewporter::Event);
empty_dispatch!(wp_viewport::WpViewport, wp_viewport::Event);

#[test]
fn original_viewport_discovery_pending_state_manager_lifetime_and_recreation() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wp_viewporter::create_viewporter_global,
    };
    use lawn_toolkit::base::geometry::RectF;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_viewporter_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_viewporter::WpViewporter = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let viewport = manager.get_viewport(&surface, &q.handle(), ());
        let f = file(400 * 200 * 4);
        let pool = shm.create_pool(f.as_fd(), 400 * 200 * 4, &q.handle(), ());
        let buffer =
            pool.create_buffer(0, 400, 200, 1600, wl_shm::Format::Argb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.set_buffer_scale(2);
        viewport.set_source(25., 10., 100., 50.);
        viewport.set_destination(200, 100);
        let mut state = ClientState::default();
        let mut step = |n: u32| {
            q.roundtrip(&mut state).unwrap();
            ready.send(n).unwrap();
            permit.recv().unwrap();
        };
        step(0);
        surface.commit();
        step(1);
        manager.destroy();
        viewport.set_destination(-1, -1);
        surface.commit();
        step(2);
        viewport.set_source(-1., -1., -1., -1.);
        viewport.set_destination(80, 30);
        surface.commit();
        step(3);
        surface.commit();
        step(4);
        viewport.destroy();
        step(5);
        surface.commit();
        step(6);
        surface.destroy();
        buffer.destroy();
        pool.destroy();
        step(7);
    });
    let (dispatcher, resources) = fixture
        .server
        .with_state(|s| (s.surfaces.clone(), s.surface_resources.clone()))
        .unwrap();
    assert_eq!(fixture.recv(&rx), 0);
    let id = resources.surfaces()[0];
    for step in 0..=7 {
        if step > 0 {
            assert_eq!(fixture.recv(&rx), step);
        }
        dispatcher.read(|tree| {
            if step == 7 {
                assert!(tree.surface(id).is_none());
                return;
            }
            let s = tree.surface(id).unwrap();
            let mapping = s.mapping();
            assert_eq!(s.has_viewport(), step < 5);
            match step {
                0 => {
                    assert_eq!(mapping.crop, None);
                    assert_eq!(mapping.viewport, None);
                    assert!(!tree.has_role(id));
                }
                1 => {
                    assert_eq!(mapping.crop, Some(RectF::new(25., 10., 100., 50.)));
                    assert_eq!(s.content_size(), Size::new(200, 100));
                }
                2 => {
                    assert!(mapping.crop.is_some());
                    assert_eq!(s.content_size(), Size::new(100, 50));
                }
                3 | 4 | 5 => {
                    assert_eq!(mapping.crop, None);
                    assert_eq!(s.content_size(), Size::new(80, 30));
                }
                6 => {
                    assert_eq!(mapping.viewport, None);
                    assert_eq!(s.content_size(), Size::new(200, 100));
                }
                _ => unreachable!(),
            }
        });
        go.send(()).unwrap();
    }
    client.join().unwrap();
}

#[test]
fn original_viewport_bad_values_duplicate_no_surface_and_application_errors() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
        wp_viewporter::create_viewporter_global,
    };
    use wayland_client::Proxy;
    use wayland_protocols::wp::viewporter::server::{
        wp_viewport as viewport_error, wp_viewporter as manager_error,
    };
    for case in 0..16 {
        let fixture = Fixture::new(false);
        create_compositor_global(&fixture.server.handle());
        create_subcompositor_global(&fixture.server.handle());
        create_viewporter_global(&fixture.server.handle());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let manager: wp_viewporter::WpViewporter =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let sub: wl_subcompositor::WlSubcompositor =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let viewport = manager.get_viewport(&surface, &q.handle(), ());
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            let expected_id = if case == 0 {
                manager.id().protocol_id()
            } else {
                viewport.id().protocol_id()
            };
            match case {
                0 => {
                    manager.get_viewport(&surface, &q.handle(), ());
                }
                1 => viewport.set_source(-1., 0., 10., 10.),
                2 => viewport.set_source(0., -0.25, 10., 10.),
                3 => viewport.set_source(0., 0., 0., 1.),
                4 => viewport.set_source(0., 0., 1., -1.),
                5 => viewport.set_source(-1., -1., -1., 1.),
                6 => viewport.set_destination(-1, 3),
                7 => viewport.set_destination(3, -1),
                8 => viewport.set_destination(0, 3),
                9 => viewport.set_destination(3, 0),
                10 => {
                    viewport.set_source(0.25, 0.5, 5.5, 8.);
                    q.roundtrip(&mut state).unwrap(); // only invalid at application
                    surface.commit();
                }
                11 | 14 | 15 => {
                    let f = file(16 * 8 * 4);
                    let pool = shm.create_pool(f.as_fd(), 16 * 8 * 4, &q.handle(), ());
                    let buffer =
                        pool.create_buffer(0, 16, 8, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
                    surface.attach(Some(&buffer), 0, 0);
                    let parent = comp.create_surface(&q.handle(), ());
                    let _role = (case == 14 || case == 15)
                        .then(|| sub.get_subsurface(&surface, &parent, &q.handle(), ()));
                    viewport.set_source(10., 0., 7., 8.);
                    q.roundtrip(&mut state).unwrap();
                    surface.commit();
                    if case == 14 || case == 15 {
                        q.roundtrip(&mut state).unwrap();
                        if case == 15 {
                            // 1.25 wl_surface.commit admits the whole CU
                            // graph, not just the latest cached snapshot.
                            // viewporter 1.45 checks each CU's non-NULL
                            // buffer-relative source on application; a later
                            // valid SCU cannot erase the invalid predecessor.
                            viewport.set_source(1., 1., 10., 5.);
                            viewport.set_destination(30, 20);
                            surface.commit();
                            q.roundtrip(&mut state).unwrap();
                        }
                        parent.commit();
                    }
                }
                12 | 13 => {
                    surface.destroy();
                    q.roundtrip(&mut state).unwrap();
                    if case == 12 {
                        viewport.set_source(-1., -1., -1., -1.);
                    } else {
                        viewport.set_destination(-1, -1);
                    }
                }
                _ => unreachable!(),
            }
            let _ = q.roundtrip(&mut state).unwrap_err();
            let error = conn.protocol_error().unwrap();
            tx.send((
                error.code,
                error.object_interface,
                error.object_id,
                expected_id,
            ))
            .unwrap();
        });
        let (code, interface, id, expected_id) = fixture.recv(&rx);
        let expected = match case {
            0 => manager_error::Error::ViewportExists as u32,
            10 => viewport_error::Error::BadSize as u32,
            11 | 14 | 15 => viewport_error::Error::OutOfBuffer as u32,
            12 | 13 => viewport_error::Error::NoSurface as u32,
            _ => viewport_error::Error::BadValue as u32,
        };
        assert_eq!(code, expected, "case {case}");
        assert_eq!(
            interface,
            if case == 0 {
                "wp_viewporter"
            } else {
                "wp_viewport"
            },
            "case {case}"
        );
        assert_eq!(id, expected_id, "case {case}");
        client.join().unwrap();
        fixture.pump();
    }
}
#[test]
fn viewport_valid_cached_commits_and_recreation() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
        wp_viewporter::create_viewporter_global,
    };
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_subcompositor_global(&fixture.server.handle());
    create_viewporter_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_viewporter::WpViewporter = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let sub: wl_subcompositor::WlSubcompositor = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let parent = comp.create_surface(&q.handle(), ());
        let surface = comp.create_surface(&q.handle(), ());
        let role = sub.get_subsurface(&surface, &parent, &q.handle(), ());
        let viewport = manager.get_viewport(&surface, &q.handle(), ());
        let f = file(16 * 8 * 4);
        let pool = shm.create_pool(f.as_fd(), 16 * 8 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 16, 8, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        viewport.set_source(0., 0., 16., 8.);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap(); // first valid SCU is not yet applied
        viewport.set_source(1., 1., 10., 5.);
        viewport.set_destination(30, 20);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(0).unwrap();
        permit.recv().unwrap();
        parent.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(1).unwrap();
        permit.recv().unwrap();
        viewport.destroy();
        let viewport = manager.get_viewport(&surface, &q.handle(), ());
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(2).unwrap();
        permit.recv().unwrap();
        parent.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(3).unwrap();
        permit.recv().unwrap();
        role.set_desync();
        viewport.set_destination(25, 11);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(4).unwrap();
        permit.recv().unwrap();
    });
    assert_eq!(fixture.recv(&rx), 0);
    let (dispatcher, resources) = fixture
        .server
        .with_state(|s| (s.surfaces.clone(), s.surface_resources.clone()))
        .unwrap();
    let id = resources.surfaces()[1];
    for step in 0..=4 {
        if step > 0 {
            assert_eq!(fixture.recv(&rx), step);
        }
        dispatcher.read(|tree| {
            let surface = tree.surface(id).unwrap();
            let size = surface.content_size();
            match step {
                0 => assert!(size.is_empty()),
                1 | 2 => assert_eq!(size, Size::new(30, 20)),
                3 => assert_eq!(size, Size::new(16, 8)),
                4 => assert_eq!(size, Size::new(25, 11)),
                _ => unreachable!(),
            }
        });
        go.send(()).unwrap();
    }
    client.join().unwrap();
}

#[test]
fn original_viewport_effective_attach_scale_transform_one_snapshot() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wp_viewporter::create_viewporter_global,
    };
    use wayland_client::protocol::wl_output;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_viewporter_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (error, done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_viewporter::WpViewporter = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let viewport = manager.get_viewport(&surface, &q.handle(), ());
        let f = file(400 * 200 * 4);
        let pool = shm.create_pool(f.as_fd(), 400 * 200 * 4, &q.handle(), ());
        let small = pool.create_buffer(0, 4, 4, 16, wl_shm::Format::Argb8888, &q.handle(), ());
        let big = pool.create_buffer(0, 400, 200, 1600, wl_shm::Format::Argb8888, &q.handle(), ());
        surface.attach(Some(&small), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        surface.attach(Some(&big), 0, 0);
        surface.set_buffer_scale(2);
        surface.set_buffer_transform(wl_output::Transform::_90);
        viewport.set_source(25.25, 10.5, 74.75, 189.5);
        viewport.set_destination(200, 100);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(()).unwrap();
        permit.recv().unwrap();
        viewport.set_source(25.25, 10.5, 75., 189.5);
        surface.commit();
        let _ = q.roundtrip(&mut state).unwrap_err();
        error.send(conn.protocol_error().unwrap().code).unwrap();
    });
    fixture.recv(&rx);
    fixture
        .server
        .with_state(|s| {
            let id = s.surface_resources.surfaces()[0];
            s.surfaces.read(|tree| {
                assert_eq!(
                    tree.surface(id).unwrap().content_size(),
                    Size::new(200, 100)
                )
            });
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&done),
        wayland_protocols::wp::viewporter::server::wp_viewport::Error::OutOfBuffer as u32
    );
    client.join().unwrap();
}
#[test]
fn original_viewport_null_buffer_remaps_and_destination_uses_client_scale() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wp_viewporter::create_viewporter_global,
    };
    use lawn_toolkit::base::geometry::RectF;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_viewporter_global(&fixture.server.handle());
    let (s, peer) = UnixStream::pair().unwrap();
    let id = fixture.server.insert_client(s).unwrap().id();
    fixture.server.set_client_scale(&id, 2.);
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_viewporter::WpViewporter = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let viewport = manager.get_viewport(&surface, &q.handle(), ());
        viewport.set_source(100., 100., 10., 10.);
        viewport.set_destination(50, 50);
        surface.commit();
        let f = file(200 * 200 * 4);
        let pool = shm.create_pool(f.as_fd(), 200 * 200 * 4, &q.handle(), ());
        let buffer =
            pool.create_buffer(0, 200, 200, 800, wl_shm::Format::Argb8888, &q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        ready.send(0).unwrap();
        permit.recv().unwrap();
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(1).unwrap();
        permit.recv().unwrap();
        surface.attach(None, 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        ready.send(2).unwrap();
        permit.recv().unwrap();
    });
    for step in 0..=2 {
        assert_eq!(fixture.recv(&rx), step);
        fixture
            .server
            .with_state(|s| {
                let id = s.surface_resources.surfaces()[0];
                s.surfaces.read(|tree| {
                    let surface = tree.surface(id).unwrap();
                    assert_eq!(
                        surface.mapping().crop,
                        Some(RectF::new(100., 100., 10., 10.))
                    );
                    assert_eq!(surface.mapping().viewport, Some(Size::new(25, 25)));
                    if step == 1 {
                        assert_eq!(surface.content_size(), Size::new(25, 25));
                    } else {
                        assert!(surface.content_size().is_empty());
                    }
                });
            })
            .unwrap();
        go.send(()).unwrap();
    }
    client.join().unwrap();
}

use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
empty_dispatch!(
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_manager_v1::Event
);
impl wayland_client::Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scales.push(scale);
        }
    }
}
#[test]
fn original_fractional_scale_initial_unmapped_live_views_and_manager_lifetime() {
    use lawn_compositor::{
        compositor::{output::OutputView, output_scale::OutputScale},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wp_fractional_scale::create_fractional_scale_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, Rect};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    dispatcher
        .mutate(|tree| tree.set_output_scale(OutputScale::from_numerator(180).unwrap()))
        .unwrap();
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    create_fractional_scale_global(&server.handle());
    let sync = lawn_compositor::core::scene_sync::SceneSync::new(
        dispatcher.clone(),
        &server,
        main.event_loop(),
    );
    let weak = Rc::downgrade(&sync);
    scene.root().set_change_callback(Some(Rc::new(move || {
        if let Some(sync) = weak.upgrade() {
            sync.schedule();
        }
    })));
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let (send, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let extension = manager.get_fractional_scale(&surface, &q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        manager.destroy();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        let f = file(60 * 20 * 4);
        let pool = shm.create_pool(f.as_fd(), 60 * 20 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 60, 20, 240, wl_shm::Format::Argb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        extension.destroy();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        let manager: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let extension = manager.get_fractional_scale(&surface, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        extension.destroy();
        q.roundtrip(&mut state).unwrap();
        send.send(state.preferred_scales).unwrap();
    });
    assert_eq!(fixture.recv(&rx), [180]);
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    assert!(dispatcher.read(|t| t.surface(id).unwrap().has_fractional_scale()));
    let views = vec![
        OutputView {
            id: "left".into(),
            bounds: Rect::new(-100, 0, 100, 100),
            scale: OutputScale::from_numerator(150).unwrap(),
            wayland_name: "L".into(),
        },
        OutputView {
            id: "right".into(),
            bounds: Rect::new(0, 0, 100, 100),
            scale: OutputScale::from_numerator(240).unwrap(),
            wayland_name: "R".into(),
        },
    ];
    dispatcher
        .mutate(|tree| assert!(tree.set_output_views(views.clone())))
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240]);
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240]);
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(id, Some(&scene.root().reference()));
            tree.set_surface_position(id, Point::new(-20, 0));
            assert_eq!(tree.preferred_scale_for(Some(id)), 240);
        })
        .unwrap();
    fixture._main.event_loop().dispatch().unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240]);
    dispatcher
        .mutate(|tree| {
            tree.set_surface_position(id, Point::new(-80, 0));
        })
        .unwrap();
    fixture._main.event_loop().dispatch().unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240, 150]);
    assert_eq!(
        dispatcher.read(|t| t.surface(id).unwrap().mapping().buffer_scale),
        1
    );
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240, 150]);
    assert!(!dispatcher.read(|t| t.surface(id).unwrap().has_fractional_scale()));
    dispatcher
        .mutate(|tree| {
            tree.set_output_views(Vec::new());
            tree.set_output_scale(OutputScale::from_numerator(210).unwrap());
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240, 150, 210]);
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240, 150, 210]);
    assert!(dispatcher.read(|t| t.surface(id).is_none()));
    dispatcher
        .mutate(|tree| {
            tree.set_output_scale(OutputScale::from_numerator(240).unwrap());
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [180, 240, 150, 210]);
    client.join().unwrap();
}
#[test]
fn original_fractional_scale_duplicate_posts_manager_error() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global,
        wp_fractional_scale::create_fractional_scale_global,
    };
    use wayland_client::Proxy;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_fractional_scale_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let manager: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let _extension = manager.get_fractional_scale(&surface, &q.handle(), ());
        manager.get_fractional_scale(&surface, &q.handle(), ());
        let mut state = ClientState::default();
        let _ = q.roundtrip(&mut state).unwrap_err();
        let error = conn.protocol_error().unwrap();
        tx.send((
            error.code,
            error.object_id,
            error.object_interface,
            manager.id().protocol_id(),
        ))
        .unwrap();
    });
    let (code, id, interface, expected) = fixture.recv(&rx);
    assert_eq!(code, 0);
    assert_eq!(id, expected);
    assert_eq!(interface, "wp_fractional_scale_manager_v1");
    client.join().unwrap();
}

#[test]
fn original_fractional_scale_child_created_before_parent_role_gets_recommendation() {
    use lawn_compositor::{
        compositor::output_scale::OutputScale,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
            wp_fractional_scale::create_fractional_scale_global,
            wp_viewporter::create_viewporter_global,
        },
    };
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_subcompositor_global(&fixture.server.handle());
    create_fractional_scale_global(&fixture.server.handle());
    create_viewporter_global(&fixture.server.handle());
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let sub: wl_subcompositor::WlSubcompositor = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let view: wp_viewporter::WpViewporter = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let parent = comp.create_surface(&q.handle(), ());
        let child = comp.create_surface(&q.handle(), ());
        let extension = manager.get_fractional_scale(&child, &q.handle(), ());
        let viewport = view.get_viewport(&child, &q.handle(), ());
        let role = sub.get_subsurface(&child, &parent, &q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(state.preferred_scales.clone()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(state.preferred_scales).unwrap();
        extension.destroy();
        viewport.destroy();
        role.destroy();
        child.destroy();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
    });
    assert_eq!(fixture.recv(&rx), [120]);
    fixture
        .server
        .with_state(|s| {
            s.surfaces
                .mutate(|tree| tree.set_output_scale(OutputScale::from_numerator(180).unwrap()))
                .unwrap()
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [120, 180]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !client.is_finished() {
        assert!(Instant::now() < deadline, "peer teardown deadline");
        fixture.pump();
        thread::yield_now();
    }
    client.join().unwrap();
}

use wayland_client::protocol::wl_output;
#[derive(Clone, Debug, PartialEq, Eq)]
enum OutputEvent {
    Geometry(i32, i32, i32, i32, String, String),
    Mode(u32, i32, i32, i32),
    Scale(i32),
    Name(String),
    Description(String),
    Done,
    XdgPosition(i32, i32),
    XdgSize(i32, i32),
    XdgName(String),
    XdgDescription(String),
    XdgDone,
}
impl wayland_client::Dispatch<wl_output::WlOutput, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wl_output::Event::Geometry {
                x,
                y,
                physical_width,
                physical_height,
                make,
                model,
                ..
            } => OutputEvent::Geometry(x, y, physical_width, physical_height, make, model),
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => OutputEvent::Mode(flags.into(), width, height, refresh),
            wl_output::Event::Scale { factor } => OutputEvent::Scale(factor),
            wl_output::Event::Name { name } => OutputEvent::Name(name),
            wl_output::Event::Description { description } => OutputEvent::Description(description),
            wl_output::Event::Done => OutputEvent::Done,
            _ => return,
        };
        state.output_events.push(event);
    }
}
#[test]
fn original_native_output_metrics_versions_updates_and_scaled_client() {
    use lawn_compositor::compositor::{
        output::{Output, OutputTransform, Subpixel},
        output_scale::OutputScale,
    };
    use lawn_toolkit::base::geometry::Point;
    for version in 1..=4 {
        let fixture = Fixture::new(false);
        let mut metrics = Output {
            position: Point::new(20, 30),
            physical_size_mm: Size::new(600, 340),
            pixel_size: Size::new(1920, 1080),
            make: "Medusa".into(),
            model: "Panel".into(),
            refresh_milli_hz: 60000,
            preferred: true,
            subpixel: Subpixel::HorizontalRgb,
            scale: OutputScale::from_numerator(180).unwrap(),
            name: "Lawn-1".into(),
            description: "Display".into(),
            transform: OutputTransform::Rotate90,
            ..Output::default()
        };
        let registry = fixture.server.with_state(|s| s.outputs.clone()).unwrap();
        let id = registry.create(
            &fixture.server.handle(),
            metrics.clone(),
            fixture._main.event_loop(),
        );
        let (s, peer) = UnixStream::pair().unwrap();
        let client_id = fixture.server.insert_client(s).unwrap().id();
        fixture.server.set_client_scale(&client_id, 2.0);
        fixture
            .server
            .set_output_origin(&client_id, Some(Rc::new(|| Point::new(5, 10))));
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let _output: wl_output::WlOutput =
                globals.bind(&q.handle(), version..=version, ()).unwrap();
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.output_events)).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send(state.output_events).unwrap();
            permit.recv().unwrap();
        });
        let mut expected = vec![
            OutputEvent::Geometry(30, 40, 600, 340, "Medusa".into(), "Panel".into()),
            OutputEvent::Mode(3, 1920, 1080, 60000),
        ];
        if version >= 2 {
            expected.push(OutputEvent::Scale(2));
        }
        if version >= 4 {
            expected.push(OutputEvent::Name("Lawn-1".into()));
            expected.push(OutputEvent::Description("Display".into()));
        }
        if version >= 2 {
            expected.push(OutputEvent::Done);
        }
        assert_eq!(fixture.recv(&rx), expected, "version {version}");
        let mut bound = 0;
        registry.for_each_output_binding(&client_id, &metrics.presentation, |resource| {
            bound += 1;
            assert_eq!(
                registry.output_name_from_resource(&resource).as_deref(),
                Some("Lawn-1")
            );
        });
        assert_eq!(bound, 1);
        metrics.position = Point::new(30, 50);
        metrics.scale = OutputScale::from_numerator(120).unwrap();
        metrics.preferred = false;
        metrics.refresh_milli_hz = 75000;
        assert!(registry.update(&fixture.server, id, metrics));
        go.send(()).unwrap();
        let mut updated = vec![
            OutputEvent::Geometry(50, 80, 600, 340, "Medusa".into(), "Panel".into()),
            OutputEvent::Mode(1, 1920, 1080, 75000),
        ];
        if version >= 2 {
            updated.push(OutputEvent::Scale(1));
            updated.push(OutputEvent::Done);
        }
        assert_eq!(fixture.recv(&rx), updated, "version {version}");
        go.send(()).unwrap();
        client.join().unwrap();
    }
}
#[test]
fn original_native_output_membership_moved_surface_and_withdrawal_grace() {
    use lawn_compositor::{
        compositor::output::Output, scene::scene::Scene,
        wayland::protocols::wl_compositor::create_compositor_global,
    };
    use lawn_toolkit::base::geometry::Point;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let registry = server.with_state(|s| s.outputs.clone()).unwrap();
    let id = registry.create(
        &server.handle(),
        Output {
            pixel_size: Size::new(100, 100),
            name: "test-output".into(),
            ..Output::default()
        },
        main.event_loop(),
    );
    let sync = lawn_compositor::core::scene_sync::SceneSync::new(
        dispatcher.clone(),
        &server,
        main.event_loop(),
    );
    sync.set_output_globals(vec![id]);
    let weak = Rc::downgrade(&sync);
    scene.root().set_change_callback(Some(Rc::new(move || {
        if let Some(sync) = weak.upgrade() {
            sync.schedule();
        }
    })));
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let output: wl_output::WlOutput = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let stale = globals
            .contents()
            .clone_list()
            .iter()
            .find(|g| g.interface == "wl_output")
            .unwrap()
            .name;
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(20 * 20 * 4);
        let pool = shm.create_pool(f.as_fd(), 20 * 20 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 20, 20, 80, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        for _ in 0..4 {
            q.roundtrip(&mut state).unwrap();
            tx.send(state.surface_outputs.clone()).unwrap();
            permit.recv().unwrap();
        }
        let count = state.output_events.len();
        let late: wl_output::WlOutput = globals.registry().bind(stale, 4, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.output_events.len(), count); // withdrawn, not yet destroyed, stays inert
        tx.send(state.surface_outputs.clone()).unwrap();
        permit.recv().unwrap();
        late.release();
        output.release();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(state.surface_outputs).unwrap();
    });
    assert!(fixture.recv(&rx).is_empty());
    let resources = fixture
        .server
        .with_state(|s| s.surface_resources.clone())
        .unwrap();
    let surface = resources.surfaces()[0];
    dispatcher
        .mutate(|tree| tree.reparent_surface_node(surface, Some(&scene.root().reference())))
        .unwrap();
    fixture._main.event_loop().dispatch().unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [true]);
    dispatcher
        .mutate(|tree| tree.set_surface_position(surface, Point::new(200, 200)))
        .unwrap();
    fixture._main.event_loop().dispatch().unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [true, false]);
    dispatcher
        .mutate(|tree| tree.set_surface_position(surface, Point::new(10, 10)))
        .unwrap();
    fixture._main.event_loop().dispatch().unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [true, false, true]);
    assert!(registry.remove(&fixture.server.handle(), id).unwrap());
    assert!(registry.contains(id) && registry.metrics(id).is_none());
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [true, false, true, false]);
    let deadline = Instant::now() + Duration::from_secs(4);
    while registry.contains(id) {
        assert!(Instant::now() < deadline, "output grace timer");
        fixture._main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(10));
    }
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [true, false, true, false]);
    client.join().unwrap();
}

#[test]
fn original_native_output_display_teardown_retires_retained_capture_sources() {
    use lawn_compositor::compositor::output::Output;
    use std::cell::Cell;

    let fixture = Fixture::new(false);
    let registry = fixture.server.with_state(|s| s.outputs.clone()).unwrap();
    let outputs = (0..3)
        .map(|i| Output {
            name: format!("teardown-{i}"),
            pixel_size: Size::new(100, 100),
            ..Output::default()
        })
        .collect::<Vec<_>>();
    let ids = outputs
        .iter()
        .map(|output| {
            registry.create(
                &fixture.server.handle(),
                output.clone(),
                fixture._main.event_loop(),
            )
        })
        .collect::<Vec<_>>();
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let bound = globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
            .map(|g| {
                globals
                    .registry()
                    .bind::<wl_output::WlOutput, _, _>(g.name, 4, &q.handle(), ())
            })
            .collect::<Vec<_>>();
        assert_eq!(bound.len(), 3);
        q.roundtrip(&mut ClientState::default()).unwrap();
        ready.send(()).unwrap();
        permit.recv().unwrap();
    });
    fixture.recv(&rx);
    let sources = outputs
        .iter()
        .map(|output| {
            let mut source = None;
            registry.for_each_output_binding(&client_id, &output.presentation, |resource| {
                source = registry.capture_source(&resource);
            });
            source.unwrap()
        })
        .collect::<Vec<_>>();
    assert!(sources.iter().all(|s| s.active.get()));
    let removed_count = Rc::new(Cell::new(0));
    let _removed = sources[0].changed.connect({
        let count = removed_count.clone();
        move |_| count.set(count.get() + 1)
    });
    assert!(registry.remove(&fixture.server.handle(), ids[0]).unwrap());
    assert!(!sources[0].active.get());
    assert_eq!(removed_count.get(), 1);

    let retired_count = Rc::new(Cell::new(0));
    let subscriptions = sources[1..]
        .iter()
        .map(|source| {
            let all = sources.iter().map(Rc::downgrade).collect::<Vec<_>>();
            let registry = registry.clone();
            let ids = ids.clone();
            let count = retired_count.clone();
            source.changed.connect(move |_| {
                assert!(all.iter().all(|s| !s.upgrade().unwrap().active.get()));
                assert!(ids.iter().all(|id| !registry.contains(*id)));
                count.set(count.get() + 1);
            })
        })
        .collect::<Vec<_>>();
    // Destroy the actual native server while the client still holds its
    // wl_output objects and the host retains the output capture references.
    drop(fixture.server);
    assert!(
        sources.iter().all(|s| !s.active.get()),
        "display teardown leaves no active capture source"
    );
    assert_eq!(retired_count.get(), 2);
    assert_eq!(removed_count.get(), 1, "withdrawal is not notified twice");
    drop(subscriptions);
    go.send(()).unwrap();
    client.join().unwrap();
}

use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
empty_dispatch!(
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_manager_v1::Event
);
impl wayland_client::Dispatch<zxdg_output_v1::ZxdgOutputV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => OutputEvent::XdgPosition(x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                OutputEvent::XdgSize(width, height)
            }
            zxdg_output_v1::Event::Name { name } => OutputEvent::XdgName(name),
            zxdg_output_v1::Event::Description { description } => {
                OutputEvent::XdgDescription(description)
            }
            zxdg_output_v1::Event::Done => OutputEvent::XdgDone,
            _ => return,
        };
        state.output_events.push(event);
    }
}
#[test]
fn original_xdg_output_versions_logical_metrics_and_exact_done_order() {
    use lawn_compositor::{
        compositor::{output::Output, output_scale::OutputScale},
        wayland::protocols::wl_output::create_xdg_output_manager_global,
    };
    use lawn_toolkit::base::geometry::Point;
    for core_version in [1, 2, 4] {
        for xdg_version in 1..=3 {
            let fixture = Fixture::new(false);
            create_xdg_output_manager_global(&fixture.server.handle());
            let registry = fixture.server.with_state(|s| s.outputs.clone()).unwrap();
            let mut metrics = Output {
                pixel_size: Size::new(1920, 1080),
                position: Point::new(20, 30),
                physical_size_mm: Size::new(600, 340),
                make: "Medusa".into(),
                model: "Panel".into(),
                description: "Core description".into(),
                name: "Test-1".into(),
                refresh_milli_hz: 60000,
                scale: OutputScale::from_numerator(180).unwrap(),
                ..Output::default()
            };
            let id = registry.create(
                &fixture.server.handle(),
                metrics.clone(),
                fixture._main.event_loop(),
            );
            let (s, peer) = UnixStream::pair().unwrap();
            let client_id = fixture.server.insert_client(s).unwrap().id();
            fixture.server.set_client_scale(&client_id, 2.0);
            fixture
                .server
                .set_output_origin(&client_id, Some(Rc::new(|| Point::new(5, 10))));
            let (tx, rx) = mpsc::channel();
            let (go, permit) = mpsc::channel();
            let client = thread::spawn(move || {
                let conn = Connection::from_socket(peer).unwrap();
                let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
                let output: wl_output::WlOutput = globals
                    .bind(&q.handle(), core_version..=core_version, ())
                    .unwrap();
                let manager: zxdg_output_manager_v1::ZxdgOutputManagerV1 = globals
                    .bind(&q.handle(), xdg_version..=xdg_version, ())
                    .unwrap();
                let mut state = ClientState::default();
                q.roundtrip(&mut state).unwrap();
                state.output_events.clear();
                let a = manager.get_xdg_output(&output, &q.handle(), ());
                let b = manager.get_xdg_output(&output, &q.handle(), ());
                manager.destroy();
                q.roundtrip(&mut state).unwrap();
                tx.send(std::mem::take(&mut state.output_events)).unwrap();
                permit.recv().unwrap();
                q.roundtrip(&mut state).unwrap();
                tx.send(std::mem::take(&mut state.output_events)).unwrap();
                permit.recv().unwrap();
                a.destroy();
                q.roundtrip(&mut state).unwrap();
                tx.send(std::mem::take(&mut state.output_events)).unwrap();
                permit.recv().unwrap();
                if core_version >= 3 {
                    output.release();
                }
                q.roundtrip(&mut state).unwrap();
                tx.send(std::mem::take(&mut state.output_events)).unwrap();
                permit.recv().unwrap();
                q.roundtrip(&mut state).unwrap();
                tx.send(std::mem::take(&mut state.output_events)).unwrap();
                permit.recv().unwrap();
                b.destroy();
                q.roundtrip(&mut state).unwrap();
            });
            let mut initial = Vec::new();
            for _ in 0..2 {
                initial.extend([
                    OutputEvent::XdgPosition(30, 40),
                    OutputEvent::XdgSize(2560, 1440),
                ]);
                if xdg_version >= 2 {
                    initial.extend([
                        OutputEvent::XdgName("Test-1".into()),
                        OutputEvent::XdgDescription("Panel".into()),
                    ]);
                }
                if xdg_version < 3 || core_version < 2 {
                    initial.push(OutputEvent::XdgDone);
                }
                if core_version >= 2 {
                    initial.push(OutputEvent::Done);
                }
            }
            assert_eq!(
                fixture.recv(&rx),
                initial,
                "core {core_version} xdg {xdg_version}"
            );
            metrics.position = Point::new(30, 50);
            metrics.scale = OutputScale::from_numerator(120).unwrap();
            registry.update(&fixture.server, id, metrics.clone());
            go.send(()).unwrap();
            let mut update = vec![
                OutputEvent::Geometry(50, 80, 600, 340, "Medusa".into(), "Panel".into()),
                OutputEvent::Mode(1, 1920, 1080, 60000),
            ];
            if core_version >= 2 {
                update.push(OutputEvent::Scale(1));
            }
            for _ in 0..2 {
                update.extend([
                    OutputEvent::XdgPosition(50, 80),
                    OutputEvent::XdgSize(3840, 2160),
                ]);
                if xdg_version < 3 || core_version < 2 {
                    update.push(OutputEvent::XdgDone);
                }
            }
            if core_version >= 2 {
                update.push(OutputEvent::Done);
            }
            assert_eq!(
                fixture.recv(&rx),
                update,
                "core {core_version} xdg {xdg_version} update"
            );
            go.send(()).unwrap();
            assert!(fixture.recv(&rx).is_empty());
            go.send(()).unwrap();
            assert!(fixture.recv(&rx).is_empty());
            metrics.position = Point::new(40, 60);
            registry.update(&fixture.server, id, metrics);
            go.send(()).unwrap();
            let mut remaining = Vec::new();
            if core_version < 3 {
                remaining.extend([
                    OutputEvent::Geometry(70, 100, 600, 340, "Medusa".into(), "Panel".into()),
                    OutputEvent::Mode(1, 1920, 1080, 60000),
                ]);
                if core_version >= 2 {
                    remaining.push(OutputEvent::Scale(1));
                }
                remaining.extend([
                    OutputEvent::XdgPosition(70, 100),
                    OutputEvent::XdgSize(3840, 2160),
                ]);
                if xdg_version < 3 || core_version < 2 {
                    remaining.push(OutputEvent::XdgDone);
                }
                if core_version >= 2 {
                    remaining.push(OutputEvent::Done);
                }
            }
            assert_eq!(fixture.recv(&rx), remaining);
            go.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !client.is_finished() {
                assert!(Instant::now() < deadline);
                fixture.pump();
                thread::yield_now();
            }
            client.join().unwrap();
        }
    }
}

#[test]
fn original_xdg_output_withdrawn_binding_and_released_core_stay_inert() {
    use lawn_compositor::{
        compositor::output::Output, wayland::protocols::wl_output::create_xdg_output_manager_global,
    };
    let fixture = Fixture::new(false);
    create_xdg_output_manager_global(&fixture.server.handle());
    let registry = fixture.server.with_state(|s| s.outputs.clone()).unwrap();
    let id = registry.create(
        &fixture.server.handle(),
        Output {
            pixel_size: Size::new(100, 100),
            ..Output::default()
        },
        fixture._main.event_loop(),
    );
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let output: wl_output::WlOutput = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let manager: zxdg_output_manager_v1::ZxdgOutputManagerV1 =
            globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let name = globals
            .contents()
            .clone_list()
            .iter()
            .find(|g| g.interface == "wl_output")
            .unwrap()
            .name;
        let extension = manager.get_xdg_output(&output, &q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.output_events)).unwrap();
        permit.recv().unwrap();
        let late: wl_output::WlOutput = globals.registry().bind(name, 4, &q.handle(), ());
        let late_ext = manager.get_xdg_output(&late, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.output_events)).unwrap();
        permit.recv().unwrap();
        // After actual 3s global destruction, the previously bound cores
        // still accept association requests but produce no xdg metrics.
        let after = manager.get_xdg_output(&output, &q.handle(), ());
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.output_events)).unwrap();
        permit.recv().unwrap();
        output.release();
        late.release();
        q.roundtrip(&mut state).unwrap();
        extension.destroy();
        after.destroy();
        late_ext.destroy();
        manager.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(state.output_events).unwrap();
    });
    assert!(fixture.recv(&rx).contains(&OutputEvent::XdgSize(100, 100)));
    assert!(registry.remove(&fixture.server.handle(), id).unwrap());
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [OutputEvent::Done]); // source inert core binding still receives done for xdg association
    let deadline = Instant::now() + Duration::from_secs(4);
    while registry.contains(id) {
        assert!(Instant::now() < deadline);
        fixture.pump();
        fixture._main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(10));
    }
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    client.join().unwrap();
}

use lawn_compositor::{
    backend::drm::presentation_tracker::{
        PresentationCommitState, PresentationTimestamp, PresentationTracker,
    },
    render::refresh_mode::RefreshMode,
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
#[derive(Clone, Debug, PartialEq, Eq)]
enum FeedbackEvent {
    SyncOutput(u32, u32),
    Presented(u32, [u32; 7]),
    Discarded(u32),
}
impl wayland_client::Dispatch<wp_presentation::WpPresentation, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock = Some(clk_id);
        }
    }
}
impl wayland_client::Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32>
    for ClientState
{
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        let event = match event {
            wp_presentation_feedback::Event::SyncOutput { output } => {
                FeedbackEvent::SyncOutput(*tag, output.id().protocol_id())
            }
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => FeedbackEvent::Presented(
                *tag,
                [
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    refresh,
                    seq_hi,
                    seq_lo,
                    flags.into(),
                ],
            ),
            wp_presentation_feedback::Event::Discarded => FeedbackEvent::Discarded(*tag),
            _ => return,
        };
        state.presentation_events.push(event);
    }
}
fn presentation_fixture() -> (Fixture, lawn_compositor::compositor::output::Output) {
    use lawn_compositor::{
        compositor::output::Output,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wp_presentation::create_presentation_global,
        },
    };
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_presentation_global(&fixture.server.handle());
    let output = Output {
        pixel_size: Size::new(1920, 1080),
        refresh_milli_hz: 75000,
        ..Output::default()
    };
    fixture
        .server
        .with_state(|s| {
            s.outputs.create(
                &fixture.server.handle(),
                output.clone(),
                fixture._main.event_loop(),
            )
        })
        .unwrap();
    (fixture, output)
}
fn current_feedback(
    fixture: &Fixture,
) -> Rc<lawn_compositor::render::presentation::PresentationContent> {
    fixture
        .server
        .with_state(|s| {
            let id = s.surface_resources.surfaces()[0];
            s.surfaces.read(|tree| {
                tree.surface(id)
                    .unwrap()
                    .presentation_content()
                    .unwrap()
                    .clone()
            })
        })
        .unwrap()
}
fn presentation_stamp(seconds: u32, microseconds: u32) -> Option<PresentationTimestamp> {
    let observed = i64::from(seconds) * 1_000_000_000 + i64::from(microseconds) * 1_000;
    PresentationTimestamp::from_drm(seconds, microseconds, observed, observed, None)
}

#[test]
fn original_presentation_exact_wire_high_words_multiple_bindings_and_manager_destroy() {
    use lawn_compositor::render::presentation::PresentationResult;
    use wayland_client::Proxy;
    let (fixture, output) = presentation_fixture();
    let peer = fixture.peer();
    let (ready, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (tx, done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_presentation::WpPresentation =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let first: wl_output::WlOutput = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        let _a = manager.feedback(&surface, &q.handle(), 1);
        let _b = manager.feedback(&surface, &q.handle(), 2);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.presentation_clock, Some(libc::CLOCK_MONOTONIC as u32));
        manager.destroy();
        let late: wl_output::WlOutput = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        q.roundtrip(&mut state).unwrap();
        assert!(state.presentation_events.is_empty());
        ready
            .send((first.id().protocol_id(), late.id().protocol_id()))
            .unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(state.presentation_events).unwrap();
    });
    let (first, late) = fixture.recv(&rx);
    let content = current_feedback(&fixture);
    let result = PresentationResult {
        presented: true,
        seconds: (7u64 << 32) | 123,
        nanoseconds: 456789000,
        refresh: 13333333,
        sequence: (9u64 << 32) | 42,
        flags: 31,
        output: Some(output.presentation.clone()),
    };
    content.complete(&result);
    assert!(!content.is_pending());
    content.complete(&result);
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&done),
        [
            FeedbackEvent::SyncOutput(1, first),
            FeedbackEvent::SyncOutput(1, late),
            FeedbackEvent::Presented(1, [7, 123, 456789000, 13333333, 9, 42, 15]),
            FeedbackEvent::SyncOutput(2, first),
            FeedbackEvent::SyncOutput(2, late),
            FeedbackEvent::Presented(2, [7, 123, 456789000, 13333333, 9, 42, 15])
        ]
    );
    client.join().unwrap();
}
#[test]
fn original_presentation_separate_commits_superseded_and_late_destroy() {
    use lawn_compositor::render::presentation::PresentationSubmission;
    let (fixture, output) = presentation_fixture();
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_presentation::WpPresentation =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        let mut state = ClientState::default();
        let qh = q.handle();
        let mut step = |n: u32| {
            q.roundtrip(&mut state).unwrap();
            tx.send((n, std::mem::take(&mut state.presentation_events)))
                .unwrap();
            permit.recv().unwrap();
        };
        let _a = manager.feedback(&surface, &qh, 1);
        surface.commit();
        step(0);
        let _b = manager.feedback(&surface, &qh, 2);
        surface.commit();
        step(1);
        let _c = manager.feedback(&surface, &qh, 3);
        surface.commit();
        step(2);
        step(3); // A completed by actual DRM tracker's token
        surface.destroy();
        step(4); // discard current even though submitted
        step(5); // late completion must not duplicate
    });
    assert_eq!(fixture.recv(&rx), (0, Vec::new()));
    let mut tracker = PresentationTracker::default();
    let content = current_feedback(&fixture);
    let mut submission = PresentationSubmission::default();
    submission.add(Some(&content), false);
    drop(content);
    tracker.submitted(
        1,
        submission,
        PresentationCommitState::new(RefreshMode::Fixed, 75., Some(output.presentation.clone())),
    );
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), (1, Vec::new()));
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), (2, vec![FeedbackEvent::Discarded(2)]));
    assert!(tracker.complete(1, presentation_stamp(123, 456789), 42, false));
    let content = current_feedback(&fixture);
    let mut submission = PresentationSubmission::default();
    submission.add(Some(&content), false);
    drop(content);
    tracker.submitted(
        2,
        submission,
        PresentationCommitState::new(RefreshMode::Fixed, 75., Some(output.presentation.clone())),
    );
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        (
            3,
            vec![FeedbackEvent::Presented(
                1,
                [0, 123, 456789000, 13333333, 0, 42, 7]
            )]
        )
    );
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), (4, vec![FeedbackEvent::Discarded(3)]));
    assert!(tracker.complete(2, presentation_stamp(123, 456789), 43, false));
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), (5, Vec::new()));
    go.send(()).unwrap();
    client.join().unwrap();
}

#[test]
fn presentation_v1_refresh_and_output_belong_to_accepted_frame_token() {
    use lawn_compositor::{
        compositor::output::Output, render::presentation::PresentationSubmission,
    };
    use wayland_client::Proxy;

    let (fixture, fixed_output) = presentation_fixture();
    let variable_output = Output {
        name: "variable-fixture".into(),
        pixel_size: Size::new(1920, 1080),
        refresh_milli_hz: 120000,
        ..Output::default()
    };
    fixture
        .server
        .with_state(|state| {
            state.outputs.create(
                &fixture.server.handle(),
                variable_output.clone(),
                fixture._main.event_loop(),
            );
        })
        .unwrap();
    let peer = fixture.peer();
    let (ports, port_ids) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let qh = q.handle();
        let mut state = ClientState::default();
        let mut fixed = None;
        let mut variable = None;
        let mut bindings = Vec::new();
        for global in globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
        {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, &qh, ());
            q.roundtrip(&mut state).unwrap();
            let id = output.id().protocol_id();
            if state
                .output_events
                .contains(&OutputEvent::Name("variable-fixture".into()))
            {
                assert!(
                    state
                        .output_events
                        .contains(&OutputEvent::Mode(1, 1920, 1080, 120000))
                );
                variable = Some(id);
            } else {
                assert!(
                    state
                        .output_events
                        .contains(&OutputEvent::Mode(1, 1920, 1080, 75000))
                );
                fixed = Some(id);
            }
            state.output_events.clear();
            bindings.push(output);
        }
        assert_eq!(bindings.len(), 2);
        ports.send((fixed.unwrap(), variable.unwrap())).unwrap();

        let comp: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let manager: wp_presentation::WpPresentation = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = comp.create_surface(&qh, ());
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &qh, ());
        let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        for tag in 1..=4 {
            let _feedback = manager.feedback(&surface, &qh, tag);
            surface.commit();
            q.roundtrip(&mut state).unwrap();
            assert!(state.presentation_events.is_empty());
            tx.send(Vec::new()).unwrap();
            permit.recv().unwrap();
        }
        q.roundtrip(&mut state).unwrap();
        assert!(
            state.output_events.is_empty(),
            "feedback must not change nominal wl_output modes"
        );
        tx.send(state.presentation_events).unwrap();
    });

    let (fixed_id, variable_id) = fixture.recv(&port_ids);
    let mut tracker = PresentationTracker::default();
    // Four accepted-transaction fixtures, with the actual wire commit's
    // participation retained by the real tracker. No native VRR is enabled.
    for (token, mode, output) in [
        (1, Some(RefreshMode::Fixed), &fixed_output),
        (2, Some(RefreshMode::Variable), &variable_output),
        (3, Some(RefreshMode::Fixed), &variable_output),
        (4, None, &fixed_output),
    ] {
        assert!(fixture.recv(&rx).is_empty());
        let mut submission = PresentationSubmission::default();
        submission.add(Some(&current_feedback(&fixture)), token == 2);
        tracker.submitted(
            token,
            submission,
            PresentationCommitState::from_accepted(
                mode,
                f64::from(output.refresh_milli_hz) / 1000.,
                Some(output.presentation.clone()),
            ),
        );
        if token != 4 {
            go.send(()).unwrap();
        }
    }
    // New variable flip arrives before the older fixed one. Actual event
    // timestamps and flags survive independently of the next fixed mode.
    assert!(tracker.complete(2, presentation_stamp(124, 1000), 43, true));
    assert!(tracker.complete(1, presentation_stamp(123, 2000), 42, false));
    assert!(tracker.complete(4, presentation_stamp(126, 4000), 45, true));
    assert!(tracker.complete(3, presentation_stamp(125, 3000), 44, true));
    assert!(!tracker.complete(2, presentation_stamp(127, 5000), 46, false));
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [
            FeedbackEvent::SyncOutput(2, variable_id),
            FeedbackEvent::Presented(2, [0, 124, 1000000, 0, 0, 43, 14]),
            FeedbackEvent::SyncOutput(1, fixed_id),
            FeedbackEvent::Presented(1, [0, 123, 2000000, 13333333, 0, 42, 7]),
            FeedbackEvent::SyncOutput(4, fixed_id),
            FeedbackEvent::Presented(4, [0, 126, 4000000, 0, 0, 45, 6]),
            FeedbackEvent::SyncOutput(3, variable_id),
            FeedbackEvent::Presented(3, [0, 125, 3000000, 16666667, 0, 44, 6]),
        ]
    );
    client.join().unwrap();
}

#[test]
fn original_presentation_other_clients_output_and_released_binding_never_sync() {
    use lawn_compositor::render::presentation::PresentationResult;
    let (fixture, output) = presentation_fixture();
    let other = fixture.peer();
    let (ready_other, rx_other) = mpsc::channel();
    let (go_other, permit_other) = mpsc::channel();
    let other_client = thread::spawn(move || {
        let conn = Connection::from_socket(other).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let _output: wl_output::WlOutput = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        ready_other.send(()).unwrap();
        permit_other.recv().unwrap();
    });
    fixture.recv(&rx_other);
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (done, rx_done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_presentation::WpPresentation =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let released: wl_output::WlOutput = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        released.release();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        let _feedback = manager.feedback(&surface, &q.handle(), 1);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        done.send(state.presentation_events).unwrap();
    });
    fixture.recv(&rx);
    current_feedback(&fixture).complete(&PresentationResult {
        presented: true,
        seconds: 12,
        nanoseconds: 34,
        sequence: 99,
        output: Some(output.presentation),
        ..PresentationResult::default()
    });
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx_done),
        [FeedbackEvent::Presented(1, [0, 12, 34, 0, 0, 99, 0])]
    );
    client.join().unwrap();
    go_other.send(()).unwrap();
    other_client.join().unwrap();
}

#[test]
fn original_presentation_proxy_drop_and_client_disconnect_before_late_completion() {
    use lawn_compositor::render::presentation::PresentationSubmission;
    use wayland_client::Proxy;
    use wayland_server::Resource;
    let (fixture, output) = presentation_fixture();
    let (s, peer) = UnixStream::pair().unwrap();
    let native = fixture.server.insert_client(s).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: wp_presentation::WpPresentation =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(4096);
        let pool = shm.create_pool(f.as_fd(), 4096, &q.handle(), ());
        let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        let feedback = manager.feedback(&surface, &q.handle(), 1);
        let id = feedback.id().protocol_id();
        drop(feedback);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(id).unwrap();
        permit.recv().unwrap();
    });
    let id = fixture.recv(&rx);
    let resource=native.object_from_protocol_id::<wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::WpPresentationFeedback>(&fixture.server.handle(),id).unwrap();
    let weak = resource.downgrade();
    assert!(weak.upgrade().is_ok()); // dropping local proxy is not a native request
    let mut tracker = PresentationTracker::default();
    let mut submission = PresentationSubmission::default();
    let content = current_feedback(&fixture);
    submission.add(Some(&content), false);
    tracker.submitted(
        1,
        submission,
        PresentationCommitState::new(RefreshMode::Fixed, 75., Some(output.presentation.clone())),
    );
    go.send(()).unwrap();
    client.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while fixture.server.tracked_client_count() != 0 {
        assert!(Instant::now() < deadline);
        fixture.pump();
        thread::yield_now();
    }
    assert!(weak.upgrade().is_err());
    assert!(!content.is_pending());
    assert!(tracker.complete(1, presentation_stamp(123, 456789), 42, false));
}

use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch};
#[derive(Clone, Debug, PartialEq)]
enum InputEvent {
    Name(String),
    Caps(u32),
    Keymap,
    Repeat(i32, i32),
    KEnter(u32, Vec<u8>),
    KLeave(u32),
    Key(u32, u32, u32, bool),
    Mods(u32, u32, u32, u32),
    PEnter(u32, f64, f64),
    PLeave,
    Motion(u32, f64, f64),
    Button(u32, u32, u32, bool),
    AxisSource(u32),
    Axis(u32, u32, f64),
    Discrete(u32, i32),
    Value120(u32, i32),
    Stop(u32, u32),
    PFrame,
    Down(u32, u32, i32, f64, f64),
    Up(u32, u32, i32),
    TouchMotion(u32, i32, f64, f64),
    TFrame,
    Cancel,
}
macro_rules! input_dispatch {
    ($module:ident,$ty:ident, $ev:ident, $body:expr) => {
        impl wayland_client::Dispatch<$module::$ty, ()> for ClientState {
            fn event(
                state: &mut Self,
                _: &$module::$ty,
                $ev: $module::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let Some(event) = $body {
                    state.input.push(event);
                }
            }
        }
    };
}
input_dispatch!(
    wl_seat,
    WlSeat,
    event,
    match event {
        wl_seat::Event::Name { name } => Some(InputEvent::Name(name)),
        wl_seat::Event::Capabilities { capabilities } =>
            Some(InputEvent::Caps(capabilities.into())),
        _ => None,
    }
);
input_dispatch!(
    wl_keyboard,
    WlKeyboard,
    event,
    match event {
        wl_keyboard::Event::Keymap { format, fd, size } => {
            use std::io::Read;
            let mut bytes = Vec::new();
            File::from(fd).read_to_end(&mut bytes).unwrap();
            assert_eq!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1));
            assert_eq!(bytes.len(), size as usize);
            assert_eq!(bytes.last(), Some(&0));
            assert!(
                std::str::from_utf8(&bytes)
                    .unwrap()
                    .starts_with("xkb_keymap")
            );
            Some(InputEvent::Keymap)
        }
        wl_keyboard::Event::RepeatInfo { rate, delay } => Some(InputEvent::Repeat(rate, delay)),
        wl_keyboard::Event::Enter { serial, keys, .. } => Some(InputEvent::KEnter(serial, keys)),
        wl_keyboard::Event::Leave { serial, .. } => Some(InputEvent::KLeave(serial)),
        wl_keyboard::Event::Key {
            serial,
            time,
            key,
            state,
        } => Some(InputEvent::Key(
            serial,
            time,
            key,
            state == WEnum::Value(wl_keyboard::KeyState::Pressed)
        )),
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => Some(InputEvent::Mods(
            mods_depressed,
            mods_latched,
            mods_locked,
            group
        )),
        _ => None,
    }
);
input_dispatch!(
    wl_pointer,
    WlPointer,
    event,
    match event {
        wl_pointer::Event::Enter {
            serial,
            surface_x,
            surface_y,
            ..
        } => Some(InputEvent::PEnter(serial, surface_x, surface_y)),
        wl_pointer::Event::Leave { .. } => Some(InputEvent::PLeave),
        wl_pointer::Event::Motion {
            time,
            surface_x,
            surface_y,
        } => Some(InputEvent::Motion(time, surface_x, surface_y)),
        wl_pointer::Event::Button {
            serial,
            time,
            button,
            state,
        } => Some(InputEvent::Button(
            serial,
            time,
            button,
            state == WEnum::Value(wl_pointer::ButtonState::Pressed)
        )),
        wl_pointer::Event::AxisSource { axis_source } =>
            Some(InputEvent::AxisSource(axis_source.into())),
        wl_pointer::Event::Axis { time, axis, value } =>
            Some(InputEvent::Axis(time, axis.into(), value)),
        wl_pointer::Event::AxisDiscrete { axis, discrete } =>
            Some(InputEvent::Discrete(axis.into(), discrete)),
        wl_pointer::Event::AxisValue120 { axis, value120 } =>
            Some(InputEvent::Value120(axis.into(), value120)),
        wl_pointer::Event::AxisStop { time, axis } => Some(InputEvent::Stop(time, axis.into())),
        wl_pointer::Event::Frame => Some(InputEvent::PFrame),
        _ => None,
    }
);
input_dispatch!(
    wl_touch,
    WlTouch,
    event,
    match event {
        wl_touch::Event::Down {
            serial,
            time,
            id,
            x,
            y,
            ..
        } => Some(InputEvent::Down(serial, time, id, x, y)),
        wl_touch::Event::Up { serial, time, id } => Some(InputEvent::Up(serial, time, id)),
        wl_touch::Event::Motion { time, id, x, y } => Some(InputEvent::TouchMotion(time, id, x, y)),
        wl_touch::Event::Frame => Some(InputEvent::TFrame),
        wl_touch::Event::Cancel => Some(InputEvent::Cancel),
        _ => None,
    }
);

#[test]
fn real_seat_keymap_input_serials_cursor_and_versioned_wheel() {
    use lawn_compositor::{
        input::{
            evdev_codes as ev,
            seat::Seat,
            types::{ButtonFlag, KeyRepeatSettings},
        },
        scene::scene::Scene,
        wayland::{
            protocols::{wl_compositor::create_compositor_global, wl_seat::create_seat_global},
            serial_tracker::EventType,
        },
    };
    use lawn_toolkit::base::geometry::PointF;
    for version in [3, 4, 7, 8] {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        let seat = Seat::new();
        seat.set_key_repeat_settings(KeyRepeatSettings {
            enabled: true,
            delay: Duration::from_millis(500),
            interval: Duration::from_millis(2000),
        });
        create_seat_global(&server, seat.clone()).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let (s, peer) = UnixStream::pair().unwrap();
        let client_id = fixture.server.insert_client(s).unwrap().id();
        fixture.server.set_client_scale(&client_id, 2.);
        fixture.server.set_cursor_scale(&client_id, 1.5);
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&q.handle(), version..=version, ()).unwrap();
            let keyboard = seat.get_keyboard(&q.handle(), ());
            let pointer = seat.get_pointer(&q.handle(), ());
            let touch = seat.get_touch(&q.handle(), ());
            let surface = comp.create_surface(&q.handle(), ());
            let cursor = comp.create_surface(&q.handle(), ());
            let f = file(80 * 80 * 4);
            let pool = shm.create_pool(f.as_fd(), 80 * 80 * 4, &q.handle(), ());
            let buffer =
                pool.create_buffer(0, 80, 80, 320, wl_shm::Format::Xrgb8888, &q.handle(), ());
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.input)).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            let enter = state
                .input
                .iter()
                .find_map(|e| {
                    if let InputEvent::PEnter(s, ..) = e {
                        Some(*s)
                    } else {
                        None
                    }
                })
                .unwrap();
            pointer.set_cursor(enter.wrapping_add(100), Some(&cursor), 3, 3);
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.input)).unwrap();
            permit.recv().unwrap();
            pointer.set_cursor(enter, Some(&cursor), 3, 3);
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.input)).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.input)).unwrap();
            permit.recv().unwrap();
            if version >= 3 {
                keyboard.release();
                pointer.release();
                touch.release();
            }
            if version >= 5 {
                seat.release();
            }
            surface.destroy();
            cursor.destroy();
            buffer.destroy();
            pool.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(Vec::new()).unwrap();
        });
        let init = fixture.recv(&rx);
        assert_eq!(
            &init[..2],
            &[InputEvent::Name("default".into()), InputEvent::Caps(3)]
        );
        assert!(init.contains(&InputEvent::Keymap));
        assert_eq!(init.contains(&InputEvent::Repeat(1, 500)), version >= 4);
        let resources = fixture
            .server
            .with_state(|s| s.surface_resources.clone())
            .unwrap();
        let ids = resources.surfaces();
        let (surface, cursor) = dispatcher
            .mutate(|tree| {
                let surface = *ids
                    .iter()
                    .find(|&&id| tree.surface(id).unwrap().has_contents())
                    .unwrap();
                let cursor = *ids.iter().find(|&&id| id != surface).unwrap();
                tree.reparent_surface_node(surface, Some(&scene.root().reference()));
                seat.set_focused_surface(tree, Some(surface), false);
                seat.set_has_touch(true);
                seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
                seat.on_pointer_motion(tree, 2_000_000, PointF::new(6., 7.), None);
                seat.on_pointer_button(tree, 3_000_000, PointF::new(6., 7.), ev::BTN_LEFT, true);
                seat.route_key(tree, 4_000_000, ev::KEY_A, true);
                seat.on_touch_down(tree, 5_000_000, 9, PointF::new(8., 9.));
                seat.on_touch_frame();
                (surface, cursor)
            })
            .unwrap();
        go.send(()).unwrap();
        let events = fixture.recv(&rx);
        assert!(events.contains(&InputEvent::Caps(7)), "{events:?}");
        let enter = events
            .iter()
            .find_map(|e| match e {
                InputEvent::PEnter(s, 8., 10.) => Some(*s),
                _ => None,
            })
            .unwrap();
        let button = events
            .iter()
            .find_map(|e| match e {
                InputEvent::Button(s, 3, ev::BTN_LEFT, true) => Some(*s),
                _ => None,
            })
            .unwrap();
        let key = events
            .iter()
            .find_map(|e| match e {
                InputEvent::Key(s, 4, ev::KEY_A, true) => Some(*s),
                _ => None,
            })
            .unwrap();
        let touch = events
            .iter()
            .find_map(|e| match e {
                InputEvent::Down(s, 5, 9, 16., 18.) => Some(*s),
                _ => None,
            })
            .unwrap();
        assert!(events.contains(&InputEvent::Motion(2, 12., 14.)));
        assert!(events.contains(&InputEvent::TFrame));
        assert_eq!(
            fixture.server.serial_tracker().event_type(enter),
            Some(EventType::PointerEnter)
        );
        assert_eq!(
            fixture.server.serial_tracker().event_type(button),
            Some(EventType::PointerLeftButtonDown)
        );
        assert_eq!(
            fixture.server.serial_tracker().event_type(touch),
            Some(EventType::TouchDown)
        );
        let recipient = fixture.server.recipient(&client_id).unwrap();
        for serial in [enter, button, key, touch] {
            assert!(seat.selection().authorize(recipient, serial));
        }
        assert_eq!(
            seat.drag_serial(Some(surface), button),
            ButtonFlag::LeftButton as u32
        );
        assert!(!dispatcher.mutate(|tree| tree.has_role(cursor)).unwrap());
        go.send(()).unwrap();
        fixture.recv(&rx);
        assert!(dispatcher.mutate(|tree| tree.has_role(cursor)).unwrap());
        dispatcher
            .mutate(|tree| {
                seat.on_pointer_button(tree, 6_000_000, PointF::new(6., 7.), ev::BTN_LEFT, false);
                seat.route_key(tree, 7_000_000, ev::KEY_A, false);
                seat.route_touch_motion(tree, 8_000_000, 9, PointF::new(10., 11.));
                seat.on_touch_up(tree, 9_000_000, 9);
                seat.on_touch_frame();
                for i in 0..4 {
                    seat.on_pointer_axis(
                        tree,
                        (10 + i) * 1_000_000,
                        PointF::new(6., 7.),
                        PointF::new(0., 2.5),
                        true,
                    );
                }
                for (i, amount) in [2.5, -2.5, -2.5, -2.5, -2.5].into_iter().enumerate() {
                    seat.on_pointer_axis(
                        tree,
                        (14 + i as i64) * 1_000_000,
                        PointF::new(6., 7.),
                        PointF::new(0., amount),
                        true,
                    );
                }
                seat.on_pointer_axis_stop(tree, 19_000_000, PointF::new(6., 7.));
                seat.set_focused_surface(tree, None, false);
            })
            .unwrap();
        go.send(()).unwrap();
        let events = fixture.recv(&rx);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, InputEvent::Button(_, 6, ev::BTN_LEFT, false)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, InputEvent::Key(_, 7, ev::KEY_A, false)))
        );
        assert!(events.contains(&InputEvent::TouchMotion(8, 9, 20., 22.)));
        assert!(events.iter().any(|e| matches!(e, InputEvent::Up(_, 9, 9))));
        assert!(events.iter().any(|e| matches!(e, InputEvent::KLeave(_))));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, InputEvent::Value120(0, 30)))
                .count(),
            if version >= 8 { 5 } else { 0 }
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, InputEvent::Discrete(0, 1)))
                .count(),
            if version == 7 { 1 } else { 0 }
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, InputEvent::Stop(19, _)))
                .count(),
            if version >= 5 { 2 } else { 0 }
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, InputEvent::Value120(0, -30)))
                .count(),
            if version >= 8 { 4 } else { 0 }
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, InputEvent::Discrete(0, -1)))
                .count(),
            if version == 7 { 1 } else { 0 }
        );
        for event in &events {
            if version < 5 {
                assert!(!matches!(
                    event,
                    InputEvent::PFrame | InputEvent::AxisSource(_) | InputEvent::Discrete(..)
                ));
            }
        }
        go.send(()).unwrap();
        fixture.recv(&rx);
        client.join().unwrap();
    }
}

#[test]
fn real_seat_focus_is_per_client_touch_stays_on_source_and_children_outlive_seat() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    seat.set_has_touch(true);
    create_seat_global(&server, seat.clone()).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let mut clients = Vec::new();
    for _ in 0..2 {
        let (s, peer) = UnixStream::pair().unwrap();
        let id = fixture.server.insert_client(s).unwrap().id();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
            let keyboard = seat.get_keyboard(&q.handle(), ());
            let pointer = seat.get_pointer(&q.handle(), ());
            let touch = seat.get_touch(&q.handle(), ());
            let surface = comp.create_surface(&q.handle(), ());
            let f = file(20 * 20 * 4);
            let pool = shm.create_pool(f.as_fd(), 20 * 20 * 4, &q.handle(), ());
            let buffer =
                pool.create_buffer(0, 20, 20, 80, wl_shm::Format::Xrgb8888, &q.handle(), ());
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            let mut state = ClientState::default();
            for i in 0..3 {
                q.roundtrip(&mut state).unwrap();
                if i == 0 {
                    seat.release();
                }
                tx.send(std::mem::take(&mut state.input)).unwrap();
                permit.recv().unwrap();
            }
            surface.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.input)).unwrap();
            keyboard.release();
            pointer.release();
            touch.release();
            buffer.destroy();
            pool.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(Vec::new()).unwrap();
        });
        assert!(fixture.recv(&rx).contains(&InputEvent::Caps(7)));
        clients.push((id, go, rx, task));
    }
    let resources = fixture
        .server
        .with_state(|s| s.surface_resources.clone())
        .unwrap();
    let ids: Vec<_> = clients
        .iter()
        .map(|(client, _, _, _)| {
            use wayland_server::Resource;
            resources
                .surfaces()
                .into_iter()
                .find(|id| {
                    resources
                        .resource_for_surface(*id)
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == *client
                })
                .unwrap()
        })
        .collect();
    dispatcher
        .mutate(|tree| {
            for (i, &id) in ids.iter().enumerate() {
                tree.reparent_surface_node(id, Some(&scene.root().reference()));
                tree.set_surface_position(id, Point::new((i * 40) as i32, 0));
            }
            seat.set_focused_surface(tree, Some(ids[0]), false);
            seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
            seat.route_key(tree, 2_000_000, ev::KEY_A, true);
            seat.on_touch_down(tree, 3_000_000, 11, PointF::new(4., 5.));
            seat.on_touch_frame();
        })
        .unwrap();
    for (_, go, _, _) in &clients {
        go.send(()).unwrap();
    }
    let first = fixture.recv(&clients[0].2);
    assert!(
        first
            .iter()
            .any(|e| matches!(e, InputEvent::Key(_, 2, ev::KEY_A, true)))
    );
    let old_serial = first
        .iter()
        .find_map(|e| match e {
            InputEvent::PEnter(s, 4., 5.) => Some(*s),
            _ => None,
        })
        .unwrap();
    assert!(
        first
            .iter()
            .any(|e| matches!(e, InputEvent::Down(_, 3, 11, 4., 5.)))
    );
    assert!(fixture.recv(&clients[1].2).is_empty());
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(ids[1]), false);
            seat.on_pointer_motion(tree, 4_000_000, PointF::new(45., 6.), None);
            seat.route_touch_motion(tree, 5_000_000, 11, PointF::new(45., 6.));
            seat.on_touch_frame();
            seat.route_key(tree, 6_000_000, ev::KEY_A, false);
            seat.on_touch_cancel(tree);
        })
        .unwrap();
    for (_, go, _, _) in &clients {
        go.send(()).unwrap();
    }
    let first = fixture.recv(&clients[0].2);
    let second = fixture.recv(&clients[1].2);
    assert!(first.contains(&InputEvent::PLeave));
    assert!(first.contains(&InputEvent::TouchMotion(5, 11, 45., 6.)));
    assert!(first.contains(&InputEvent::Cancel));
    assert!(!first.iter().any(|e| matches!(e, InputEvent::Key(_, 6, ..))));
    assert!(
        second
            .iter()
            .any(|e| matches!(e,InputEvent::KEnter(_,keys) if keys == &ev::KEY_A.to_ne_bytes()))
    );
    let new_serial = second
        .iter()
        .find_map(|e| match e {
            InputEvent::PEnter(s, 5., 6.) => Some(*s),
            _ => None,
        })
        .unwrap();
    assert!(
        second
            .iter()
            .any(|e| matches!(e, InputEvent::Key(_, 6, ev::KEY_A, false)))
    );
    assert!(
        !second
            .iter()
            .any(|e| matches!(e, InputEvent::TouchMotion(..) | InputEvent::Cancel))
    );
    let r0 = fixture.server.recipient(&clients[0].0).unwrap();
    let r1 = fixture.server.recipient(&clients[1].0).unwrap();
    assert!(!seat.selection().authorize(r0, old_serial));
    assert!(!seat.selection().authorize(r1, old_serial));
    assert!(seat.selection().authorize(r1, new_serial));
    for (_, go, _, _) in &clients {
        go.send(()).unwrap();
    }
    let _ = fixture.recv(&clients[0].2);
    let last = fixture.recv(&clients[1].2);
    // The source clears focus when the actual surface disappears; the native
    // resource may already be inert, so no synthetic leave is sent.
    assert!(
        last.is_empty()
            || last.iter().all(|e| matches!(
                e,
                InputEvent::KLeave(_) | InputEvent::PLeave | InputEvent::PFrame
            ))
    );
    assert_eq!(seat.focused_surface(), None);
    for (_, _, rx, task) in clients {
        fixture.recv(&rx);
        task.join().unwrap();
    }
}

use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1 as primary_manager,
    zwp_primary_selection_device_v1 as primary_device,
    zwp_primary_selection_offer_v1 as primary_offer,
    zwp_primary_selection_source_v1 as primary_source,
};
#[derive(Clone, Debug, PartialEq, Eq)]
enum PrimaryEvent {
    Offer,
    Mime(String),
    Selected(bool),
    Send(String),
    Cancelled,
}
input_dispatch!(
    primary_manager,
    ZwpPrimarySelectionDeviceManagerV1,
    event,
    match event {
        _ => None,
    }
);
impl wayland_client::Dispatch<primary_device::ZwpPrimarySelectionDeviceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &primary_device::ZwpPrimarySelectionDeviceV1,
        event: primary_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            primary_device::Event::DataOffer { .. } => {
                state.primary_events.push(PrimaryEvent::Offer)
            }
            primary_device::Event::Selection { id } => {
                state
                    .primary_events
                    .push(PrimaryEvent::Selected(id.is_some()));
                state.primary_offer = id;
            }
            _ => {}
        }
    }
    wayland_client::event_created_child!(ClientState,primary_device::ZwpPrimarySelectionDeviceV1,[
        0 => (primary_offer::ZwpPrimarySelectionOfferV1, ())
    ]);
}
impl wayland_client::Dispatch<primary_offer::ZwpPrimarySelectionOfferV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &primary_offer::ZwpPrimarySelectionOfferV1,
        event: primary_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let primary_offer::Event::Offer { mime_type } = event {
            state.primary_events.push(PrimaryEvent::Mime(mime_type));
        }
    }
}
impl wayland_client::Dispatch<primary_source::ZwpPrimarySelectionSourceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &primary_source::ZwpPrimarySelectionSourceV1,
        event: primary_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            primary_source::Event::Send { mime_type, fd } => {
                use std::io::Write;
                File::from(fd).write_all(b"primary\x00selection").unwrap();
                state.primary_events.push(PrimaryEvent::Send(mime_type));
            }
            primary_source::Event::Cancelled => state.primary_events.push(PrimaryEvent::Cancelled),
            _ => {}
        }
    }
}
#[test]
fn real_primary_selection_native_source_offer_fd_focus_and_device_lifetime() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            primary_selection::create_primary_selection_global,
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
        },
    };
    use std::io::Read;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_primary_selection_global(&server, &seat).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    let (tx, rx) = mpsc::channel();
    let (serial_tx, serial_rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let kb = seat.get_keyboard(&q.handle(), ());
        let manager: primary_manager::ZwpPrimarySelectionDeviceManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let dev = manager.get_device(&seat, &q.handle(), ());
        let bad = manager.create_source(&q.handle(), ());
        bad.offer("text/plain".into());
        dev.set_selection(Some(&bad), 0);
        let source = manager.create_source(&q.handle(), ());
        source.offer("text/plain".into());
        source.offer("text/plain".into());
        source.offer("application/octet-stream".into());
        let stale = manager.create_source(&q.handle(), ());
        stale.offer("text/plain".into());
        manager.destroy();
        let surface = comp.create_surface(&q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.primary_events, [PrimaryEvent::Cancelled]);
        state.primary_events.clear();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        let enter = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::KEnter(s, _) => Some(*s),
                _ => None,
            })
            .unwrap();
        assert_eq!(state.primary_events, [PrimaryEvent::Selected(false)]);
        state.primary_events.clear();
        let press = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::Key(s, 1, ev::KEY_A, true) => Some(*s),
                _ => None,
            })
            .unwrap();
        let newer = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::Key(s, 3, ev::KEY_C, true) => Some(*s),
                _ => None,
            })
            .unwrap();
        serial_tx.send(newer).unwrap();
        permit.recv().unwrap();
        dev.set_selection(Some(&source), press);
        q.roundtrip(&mut state).unwrap();
        assert_eq!(
            state.primary_events,
            [
                PrimaryEvent::Offer,
                PrimaryEvent::Mime("text/plain".into()),
                PrimaryEvent::Mime("application/octet-stream".into()),
                PrimaryEvent::Selected(true)
            ]
        );
        let old = state.primary_offer.clone().unwrap();
        state.primary_events.clear();
        dev.set_selection(Some(&stale), enter);
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.primary_events, [PrimaryEvent::Cancelled]);
        stale.destroy();
        let receive = |q: &mut wayland_client::EventQueue<ClientState>,
                       state: &mut ClientState,
                       offer: &primary_offer::ZwpPrimarySelectionOfferV1,
                       mime: &str| {
            let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
            offer.receive(mime.to_owned(), write.as_fd());
            drop(write);
            q.roundtrip(state).unwrap();
            q.roundtrip(state).unwrap();
            let mut bytes = Vec::new();
            File::from(read).read_to_end(&mut bytes).unwrap();
            bytes
        };
        assert_eq!(
            receive(&mut q, &mut state, &old, "text/plain"),
            b"primary\x00selection"
        );
        assert!(receive(&mut q, &mut state, &old, "missing").is_empty());
        assert!(
            state
                .primary_events
                .contains(&PrimaryEvent::Send("text/plain".into()))
        );
        state.primary_events.clear();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.primary_events, [PrimaryEvent::Selected(false)]);
        state.primary_events.clear();
        assert!(receive(&mut q, &mut state, &old, "text/plain").is_empty());
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(
            state.primary_events,
            [
                PrimaryEvent::Offer,
                PrimaryEvent::Mime("text/plain".into()),
                PrimaryEvent::Mime("application/octet-stream".into()),
                PrimaryEvent::Selected(true)
            ]
        );
        let new = state.primary_offer.clone().unwrap();
        assert!(receive(&mut q, &mut state, &old, "text/plain").is_empty());
        assert_eq!(
            receive(&mut q, &mut state, &new, "text/plain"),
            b"primary\x00selection"
        );
        dev.destroy();
        q.roundtrip(&mut state).unwrap();
        assert!(receive(&mut q, &mut state, &new, "text/plain").is_empty());
        old.destroy();
        new.destroy();
        source.destroy();
        bad.destroy();
        kb.release();
        seat.release();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    fixture.recv(&rx);
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(id), false);
            seat.route_key(tree, 1_000_000, ev::KEY_A, true);
            seat.route_key(tree, 2_000_000, ev::KEY_A, false);
            seat.route_key(tree, 3_000_000, ev::KEY_C, true);
            seat.route_key(tree, 4_000_000, ev::KEY_C, false);
        })
        .unwrap();
    go.send(()).unwrap();
    let newer = fixture.recv(&serial_rx);
    assert!(
        seat.selection()
            .authorize(fixture.server.recipient(&client_id).unwrap(), newer)
    );
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(seat.primary_selection().source().is_some());
    assert!(seat.selection().source().is_none());
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, None, false))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(id), false))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    client.join().unwrap();
    assert!(seat.primary_selection().source().is_none());
}

use wayland_client::protocol::{
    wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
};
#[derive(Clone, Debug, PartialEq)]
enum DataEvent {
    Offer,
    Mime(String),
    Selection(bool),
    Send(String),
    Cancelled,
    Target(Option<String>),
    SourceAction(u32),
    SourceActions(u32),
    OfferAction(u32),
    DropPerformed,
    Finished,
    Enter(u32, f64, f64, bool),
    Motion(u32, f64, f64),
    Leave,
    Drop,
}
input_dispatch!(
    wl_data_device_manager,
    WlDataDeviceManager,
    event,
    match event {
        _ => None,
    }
);
impl wayland_client::Dispatch<wl_data_device::WlDataDevice, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { .. } => state.data_events.push(DataEvent::Offer),
            wl_data_device::Event::Selection { id } => {
                state.data_events.push(DataEvent::Selection(id.is_some()));
                state.data_selection = id;
            }
            wl_data_device::Event::Enter {
                serial, x, y, id, ..
            } => {
                state
                    .data_events
                    .push(DataEvent::Enter(serial, x, y, id.is_some()));
                state.data_drag = id;
            }
            wl_data_device::Event::Motion { time, x, y } => {
                state.data_events.push(DataEvent::Motion(time, x, y))
            }
            wl_data_device::Event::Leave => state.data_events.push(DataEvent::Leave),
            wl_data_device::Event::Drop => state.data_events.push(DataEvent::Drop),
            _ => {}
        }
    }
    wayland_client::event_created_child!(ClientState,wl_data_device::WlDataDevice,[
        0 => (wl_data_offer::WlDataOffer, ())
    ]);
}
impl wayland_client::Dispatch<wl_data_offer::WlDataOffer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                state.data_events.push(DataEvent::Mime(mime_type))
            }
            wl_data_offer::Event::SourceActions { source_actions } => state
                .data_events
                .push(DataEvent::SourceActions(source_actions.into())),
            wl_data_offer::Event::Action { dnd_action } => state
                .data_events
                .push(DataEvent::OfferAction(dnd_action.into())),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<wl_data_source::WlDataSource, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                use std::io::Write;
                File::from(fd).write_all(b"clipboard\x00data").unwrap();
                state.data_events.push(DataEvent::Send(mime_type));
            }
            wl_data_source::Event::Cancelled => state.data_events.push(DataEvent::Cancelled),
            wl_data_source::Event::Target { mime_type } => {
                state.data_events.push(DataEvent::Target(mime_type))
            }
            wl_data_source::Event::Action { dnd_action } => state
                .data_events
                .push(DataEvent::SourceAction(dnd_action.into())),
            wl_data_source::Event::DndDropPerformed => {
                state.data_events.push(DataEvent::DropPerformed)
            }
            wl_data_source::Event::DndFinished => state.data_events.push(DataEvent::Finished),
            _ => {}
        }
    }
}
fn receive_data(
    q: &mut wayland_client::EventQueue<ClientState>,
    state: &mut ClientState,
    offer: &wl_data_offer::WlDataOffer,
    mime: &str,
) -> Vec<u8> {
    use std::io::Read;
    let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
    offer.receive(mime.into(), write.as_fd());
    drop(write);
    q.roundtrip(state).unwrap();
    q.roundtrip(state).unwrap();
    let mut bytes = Vec::new();
    File::from(read).read_to_end(&mut bytes).unwrap();
    bytes
}
#[test]
fn real_wl_data_device_selection_versions_focus_and_stale_native_offers() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    for version in [1, 2, 3] {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let seat = Seat::new();
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
            let kb = seat.get_keyboard(&q.handle(), ());
            let manager: wl_data_device_manager::WlDataDeviceManager =
                globals.bind(&q.handle(), version..=version, ()).unwrap();
            let dev = manager.get_data_device(&seat, &q.handle(), ());
            let refused = manager.create_data_source(&q.handle(), ());
            refused.offer("bad".into());
            dev.set_selection(Some(&refused), 0);
            let source = manager.create_data_source(&q.handle(), ());
            source.offer("text/plain".into());
            source.offer("text/plain".into());
            source.offer("opaque format".into());
            let surface = comp.create_surface(&q.handle(), ());
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.data_events, [DataEvent::Cancelled]);
            state.data_events.clear();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            let serial = state
                .input
                .iter()
                .find_map(|e| match e {
                    InputEvent::KEnter(s, _) => Some(*s),
                    _ => None,
                })
                .unwrap();
            assert_eq!(state.data_events, [DataEvent::Selection(false)]);
            state.data_events.clear();
            dev.set_selection(Some(&source), serial);
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state.data_events,
                [
                    DataEvent::Offer,
                    DataEvent::Mime("text/plain".into()),
                    DataEvent::Mime("opaque format".into()),
                    DataEvent::Selection(true)
                ]
            );
            let first = state.data_selection.clone().unwrap();
            state.data_events.clear();
            // Repeated GTK set_selection of the used source is ignored.
            dev.set_selection(Some(&source), serial);
            q.roundtrip(&mut state).unwrap();
            assert!(state.data_events.is_empty());
            assert_eq!(
                receive_data(&mut q, &mut state, &first, "opaque format"),
                b"clipboard\x00data"
            );
            assert_eq!(
                receive_data(&mut q, &mut state, &first, "text/plain"),
                b"clipboard\x00data"
            );
            assert!(receive_data(&mut q, &mut state, &first, "unknown").is_empty());
            // A late second device gets an independently owned offer immediately.
            state.data_events.clear();
            let late = manager.get_data_device(&seat, &q.handle(), ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state.data_events,
                [
                    DataEvent::Offer,
                    DataEvent::Mime("text/plain".into()),
                    DataEvent::Mime("opaque format".into()),
                    DataEvent::Selection(true)
                ]
            );
            let second = state.data_selection.clone().unwrap();
            if version >= 2 {
                late.release();
                q.roundtrip(&mut state).unwrap();
                assert!(receive_data(&mut q, &mut state, &second, "text/plain").is_empty());
            }
            assert_eq!(
                receive_data(&mut q, &mut state, &first, "text/plain"),
                b"clipboard\x00data"
            );
            state.data_events.clear();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            // Unlike primary selection, original wl_data_device sends no null event on focus loss.
            assert!(state.data_events.is_empty());
            assert!(receive_data(&mut q, &mut state, &first, "text/plain").is_empty());
            state.data_events.clear();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            let expected = if version == 1 { 2 } else { 1 };
            assert_eq!(
                state
                    .data_events
                    .iter()
                    .filter(|e| matches!(e, DataEvent::Selection(true)))
                    .count(),
                expected
            );
            let fresh = state.data_selection.clone().unwrap();
            assert!(receive_data(&mut q, &mut state, &first, "text/plain").is_empty());
            assert_eq!(
                receive_data(&mut q, &mut state, &fresh, "text/plain"),
                b"clipboard\x00data"
            );
            state.data_events.clear();
            source.destroy();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state
                    .data_events
                    .iter()
                    .filter(|e| matches!(e, DataEvent::Selection(false)))
                    .count(),
                expected
            );
            assert!(receive_data(&mut q, &mut state, &fresh, "text/plain").is_empty());
            first.destroy();
            second.destroy();
            fresh.destroy();
            refused.destroy();
            if version >= 2 {
                dev.release();
            }
            kb.release();
            seat.release();
            surface.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
        });
        fixture.recv(&rx);
        let id = fixture
            .server
            .with_state(|s| s.surface_resources.surfaces()[0])
            .unwrap();
        dispatcher
            .mutate(|t| seat.set_focused_surface(t, Some(id), false))
            .unwrap();
        go.send(()).unwrap();
        fixture.recv(&rx);
        assert!(seat.selection().source().is_some());
        dispatcher
            .mutate(|t| seat.set_focused_surface(t, None, false))
            .unwrap();
        go.send(()).unwrap();
        fixture.recv(&rx);
        assert!(seat.selection().source().is_some());
        dispatcher
            .mutate(|t| seat.set_focused_surface(t, Some(id), false))
            .unwrap();
        go.send(()).unwrap();
        fixture.recv(&rx);
        client.join().unwrap();
        assert!(seat.selection().source().is_none());
    }
}

#[derive(Debug)]
enum DragCommand {
    Sync,
    Start(u32),
    SetSelection(u32),
    ReceiveSelection,
    DestroySource,
    Accept(u32),
    Receive,
    Finish,
    Release,
    Stop,
}
struct DragResponse {
    input: Vec<InputEvent>,
    data: Vec<DataEvent>,
    read: Option<std::os::fd::OwnedFd>,
}
fn drag_peer(
    fixture: &Fixture,
    version: u32,
) -> (
    wayland_server::backend::ClientId,
    mpsc::Sender<DragCommand>,
    Receiver<DragResponse>,
    thread::JoinHandle<()>,
) {
    let (s, peer) = UnixStream::pair().unwrap();
    let id = fixture.server.insert_client(s).unwrap().id();
    let (commands, cmd) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let touch = seat.get_touch(&q.handle(), ());
        let manager: wl_data_device_manager::WlDataDeviceManager =
            globals.bind(&q.handle(), version..=version, ()).unwrap();
        let dev = manager.get_data_device(&seat, &q.handle(), ());
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(20 * 20 * 4);
        let pool = shm.create_pool(f.as_fd(), 20 * 20 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 20, 20, 80, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        let mut source: Option<wl_data_source::WlDataSource> = None;
        let mut released = false;
        let mut read = None;
        let mut stop = false;
        loop {
            q.roundtrip(&mut state).unwrap();
            tx.send(DragResponse {
                input: std::mem::take(&mut state.input),
                data: std::mem::take(&mut state.data_events),
                read: read.take(),
            })
            .unwrap();
            if stop {
                break;
            }
            match cmd.recv().unwrap() {
                DragCommand::Sync => {}
                DragCommand::Start(serial) => {
                    if let Some(source) = source.take() {
                        source.destroy();
                    }
                    let new = manager.create_data_source(&q.handle(), ());
                    new.offer("text/plain".into());
                    if version >= 3 {
                        new.set_actions(
                            wl_data_device_manager::DndAction::Copy
                                | wl_data_device_manager::DndAction::Move,
                        );
                    }
                    dev.start_drag(Some(&new), &surface, None, serial);
                    source = Some(new);
                }
                DragCommand::SetSelection(serial) => {
                    if let Some(source) = source.take() {
                        source.destroy();
                    }
                    let new = manager.create_data_source(&q.handle(), ());
                    new.offer("text/plain".into());
                    dev.set_selection(Some(&new), serial);
                    source = Some(new);
                }
                DragCommand::ReceiveSelection => {
                    let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
                    state
                        .data_selection
                        .as_ref()
                        .unwrap()
                        .receive("text/plain".into(), w.as_fd());
                    drop(w);
                    read = Some(r);
                }
                DragCommand::DestroySource => {
                    if let Some(source) = source.take() {
                        source.destroy();
                    }
                }
                DragCommand::Accept(serial) => {
                    let offer = state.data_drag.as_ref().unwrap();
                    offer.accept(serial, Some("text/plain".into()));
                    if version >= 3 {
                        offer.set_actions(
                            wl_data_device_manager::DndAction::Copy
                                | wl_data_device_manager::DndAction::Move,
                            wl_data_device_manager::DndAction::Move,
                        );
                    }
                }
                DragCommand::Receive => {
                    let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
                    state
                        .data_drag
                        .as_ref()
                        .unwrap()
                        .receive("text/plain".into(), w.as_fd());
                    drop(w);
                    read = Some(r);
                }
                DragCommand::Finish => {
                    let offer = state.data_drag.take().unwrap();
                    if version >= 3 {
                        offer.finish();
                    }
                    offer.destroy();
                }
                DragCommand::Release => {
                    dev.release();
                    released = true;
                }
                DragCommand::Stop => {
                    if !released && version >= 2 {
                        dev.release();
                    }
                    if let Some(offer) = state.data_drag.take() {
                        offer.destroy();
                    }
                    if let Some(source) = source.take() {
                        source.destroy();
                    }
                    pointer.release();
                    touch.release();
                    seat.release();
                    surface.destroy();
                    buffer.destroy();
                    pool.destroy();
                    stop = true;
                }
            }
        }
    });
    fixture.recv(&rx);
    (id, commands, rx, task)
}
#[test]
fn real_wl_data_device_cross_client_pointer_and_touch_drag_drop_finish() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    use std::io::Read;
    use wayland_server::Resource;
    for (version, touch) in [(2, false), (3, false), (3, true)] {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        let seat = Seat::new();
        seat.set_has_touch(true);
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let a = drag_peer(&fixture, version);
        let b = drag_peer(&fixture, version);
        let resources = fixture
            .server
            .with_state(|s| s.surface_resources.clone())
            .unwrap();
        let ids: Vec<_> = [&a.0, &b.0]
            .into_iter()
            .map(|owner| {
                resources
                    .surfaces()
                    .into_iter()
                    .find(|id| {
                        resources
                            .resource_for_surface(*id)
                            .unwrap()
                            .client()
                            .unwrap()
                            .id()
                            == *owner
                    })
                    .unwrap()
            })
            .collect();
        dispatcher
            .mutate(|tree| {
                for (i, &id) in ids.iter().enumerate() {
                    tree.reparent_surface_node(id, Some(&scene.root().reference()));
                    tree.set_surface_position(id, Point::new((i * 40) as i32, 0));
                }
            })
            .unwrap();
        // A drag without a pressed pointer/touch serial cancels but doesn't
        // disconnect or change the regular selection.
        a.1.send(DragCommand::Start(0)).unwrap();
        assert!(fixture.recv(&a.2).data.contains(&DataEvent::Cancelled));
        assert!(!seat.drag().active());
        dispatcher
            .mutate(|tree| {
                if touch {
                    seat.on_touch_down(tree, 1_000_000, 17, PointF::new(4., 5.));
                    seat.on_touch_frame();
                } else {
                    seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
                    seat.on_pointer_button(
                        tree,
                        2_000_000,
                        PointF::new(4., 5.),
                        ev::BTN_LEFT,
                        true,
                    );
                }
            })
            .unwrap();
        a.1.send(DragCommand::Sync).unwrap();
        let a_input = fixture.recv(&a.2).input;
        let serial = a_input
            .iter()
            .find_map(|e| match e {
                InputEvent::Down(s, 1, 17, 4., 5.) if touch => Some(*s),
                InputEvent::Button(s, 2, ev::BTN_LEFT, true) if !touch => Some(*s),
                _ => None,
            })
            .unwrap();
        a.1.send(DragCommand::Start(serial)).unwrap();
        let start = fixture.recv(&a.2).data;
        assert!(
            start
                .iter()
                .any(|e| matches!(e, DataEvent::Enter(_, 4., 5., true))),
            "{start:?}"
        );
        assert!(seat.drag().active());
        assert_eq!(seat.drag().origin(), Some(ids[0]));
        dispatcher
            .mutate(|tree| {
                if touch {
                    seat.route_touch_motion(tree, 3_000_000, 17, PointF::new(45., 6.));
                } else {
                    seat.on_pointer_motion(tree, 3_000_000, PointF::new(45., 6.), None);
                }
            })
            .unwrap();
        a.1.send(DragCommand::Sync).unwrap();
        let from = fixture.recv(&a.2).data;
        assert!(from.contains(&DataEvent::Leave));
        b.1.send(DragCommand::Sync).unwrap();
        let events = fixture.recv(&b.2).data;
        assert!(
            events.starts_with(&[DataEvent::Offer, DataEvent::Mime("text/plain".into())]),
            "{events:?}"
        );
        let enter = events
            .iter()
            .find_map(|e| match e {
                DataEvent::Enter(s, 5., 6., true) => Some(*s),
                _ => None,
            })
            .unwrap();
        assert!(events.contains(&DataEvent::Motion(3, 5., 6.)));
        assert_eq!(events.contains(&DataEvent::SourceActions(3)), version >= 3);
        b.1.send(DragCommand::Accept(enter)).unwrap();
        let accepted = fixture.recv(&b.2).data;
        if version >= 3 {
            assert!(accepted.contains(&DataEvent::OfferAction(2)));
        }
        a.1.send(DragCommand::Sync).unwrap();
        let feedback = fixture.recv(&a.2).data;
        assert!(
            feedback.contains(&DataEvent::Target(Some("text/plain".into()))),
            "{feedback:?}"
        );
        assert_eq!(feedback.contains(&DataEvent::SourceAction(2)), version >= 3);
        // Actual binary FD forwarding between two distinct real clients.
        b.1.send(DragCommand::Receive).unwrap();
        let mut read = File::from(fixture.recv(&b.2).read.unwrap());
        a.1.send(DragCommand::Sync).unwrap();
        assert!(
            fixture
                .recv(&a.2)
                .data
                .contains(&DataEvent::Send("text/plain".into()))
        );
        let mut bytes = Vec::new();
        read.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"clipboard\x00data");
        assert!(seat.drag().target_accepts_drop());
        dispatcher
            .mutate(|tree| {
                if touch {
                    seat.on_touch_up(tree, 4_000_000, 17);
                } else {
                    seat.on_pointer_button(
                        tree,
                        4_000_000,
                        PointF::new(45., 6.),
                        ev::BTN_LEFT,
                        false,
                    );
                }
            })
            .unwrap();
        b.1.send(DragCommand::Sync).unwrap();
        let dropped = fixture.recv(&b.2).data;
        assert_eq!(dropped, [DataEvent::Drop, DataEvent::Leave]);
        a.1.send(DragCommand::Sync).unwrap();
        let src = fixture.recv(&a.2).data;
        assert_eq!(src.contains(&DataEvent::DropPerformed), version >= 3);
        assert!(!seat.drag().active());
        b.1.send(DragCommand::Finish).unwrap();
        fixture.recv(&b.2);
        a.1.send(DragCommand::Sync).unwrap();
        let finished = fixture.recv(&a.2).data;
        assert_eq!(finished.contains(&DataEvent::Finished), version >= 3);
        assert!(!finished.contains(&DataEvent::Cancelled));
        for (_, commands, rx, task) in [a, b] {
            commands.send(DragCommand::Stop).unwrap();
            fixture.recv(&rx);
            task.join().unwrap();
        }
    }
}

#[test]
fn real_wl_data_device_source_and_selection_offer_errors_have_exact_objects() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    use wayland_client::Proxy;
    use wl_data_device_manager::DndAction as A;
    for case in 0..9 {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let seat = Seat::new();
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
            let keyboard = seat.get_keyboard(&q.handle(), ());
            let manager: wl_data_device_manager::WlDataDeviceManager =
                globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let dev = manager.get_data_device(&seat, &q.handle(), ());
            let source = manager.create_data_source(&q.handle(), ());
            source.offer("text/plain".into());
            let surface = comp.create_surface(&q.handle(), ());
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            tx.send((0, String::new(), 0, 0)).unwrap();
            permit.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            let serial = state
                .input
                .iter()
                .find_map(|e| match e {
                    InputEvent::KEnter(s, _) => Some(*s),
                    _ => None,
                })
                .unwrap();
            let expected_id;
            match case {
                0 => {
                    expected_id = source.id().protocol_id();
                    source.set_actions(A::from_bits_retain(8));
                }
                1 => {
                    expected_id = source.id().protocol_id();
                    source.set_actions(A::Copy);
                    source.set_actions(A::Move);
                }
                2 => {
                    expected_id = source.id().protocol_id();
                    source.set_actions(A::Copy);
                    dev.set_selection(Some(&source), serial);
                }
                3 => {
                    expected_id = dev.id().protocol_id();
                    dev.start_drag(Some(&source), &surface, None, 0);
                    q.roundtrip(&mut state).unwrap();
                    assert!(state.data_events.contains(&DataEvent::Cancelled));
                    dev.start_drag(Some(&source), &surface, None, 0);
                }
                _ => {
                    dev.set_selection(Some(&source), serial);
                    q.roundtrip(&mut state).unwrap();
                    let offer = state.data_selection.clone().unwrap();
                    expected_id = offer.id().protocol_id();
                    match case {
                        4 => offer.finish(),
                        5 => offer.set_actions(A::Copy, A::Copy),
                        6 => offer.set_actions(A::from_bits_retain(8), A::empty()),
                        7 => offer.set_actions(A::Copy, A::Move),
                        8 => offer.set_actions(A::Copy | A::Move, A::Copy | A::Move),
                        _ => unreachable!(),
                    }
                }
            }
            let _ = q.roundtrip(&mut state).unwrap_err();
            let error = conn.protocol_error().unwrap();
            tx.send((
                error.code,
                error.object_interface,
                error.object_id,
                expected_id,
            ))
            .unwrap();
            drop(keyboard);
        });
        fixture.recv(&rx);
        let id = fixture
            .server
            .with_state(|s| s.surface_resources.surfaces()[0])
            .unwrap();
        dispatcher
            .mutate(|t| seat.set_focused_surface(t, Some(id), false))
            .unwrap();
        go.send(()).unwrap();
        let (code, interface, id, expected_id) = fixture.recv(&rx);
        let (expected_code, expected_interface) = match case {
            0 => (
                wl_data_source::Error::InvalidActionMask as u32,
                "wl_data_source",
            ),
            1 | 2 => (
                wl_data_source::Error::InvalidSource as u32,
                "wl_data_source",
            ),
            3 => (wl_data_device::Error::UsedSource as u32, "wl_data_device"),
            4 => (wl_data_offer::Error::InvalidFinish as u32, "wl_data_offer"),
            5 => (wl_data_offer::Error::InvalidOffer as u32, "wl_data_offer"),
            6 => (
                wl_data_offer::Error::InvalidActionMask as u32,
                "wl_data_offer",
            ),
            7 | 8 => (wl_data_offer::Error::InvalidAction as u32, "wl_data_offer"),
            _ => unreachable!(),
        };
        assert_eq!(
            (code, interface.as_str(), id),
            (expected_code, expected_interface, expected_id),
            "case {case}"
        );
        client.join().unwrap();
    }
}

#[test]
fn real_wl_data_device_drag_origin_release_cancels_and_invalidates_target() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    use std::io::Read;
    use wayland_server::Resource;
    for destroy_source in [false, true] {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        let seat = Seat::new();
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let a = drag_peer(&fixture, 3);
        let b = drag_peer(&fixture, 3);
        let resources = fixture
            .server
            .with_state(|s| s.surface_resources.clone())
            .unwrap();
        let ids: Vec<_> = [&a.0, &b.0]
            .into_iter()
            .map(|owner| {
                resources
                    .surfaces()
                    .into_iter()
                    .find(|id| {
                        resources
                            .resource_for_surface(*id)
                            .unwrap()
                            .client()
                            .unwrap()
                            .id()
                            == *owner
                    })
                    .unwrap()
            })
            .collect();
        dispatcher
            .mutate(|tree| {
                for (i, &id) in ids.iter().enumerate() {
                    tree.reparent_surface_node(id, Some(&scene.root().reference()));
                    tree.set_surface_position(id, Point::new((i * 40) as i32, 0));
                }
                seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
                seat.on_pointer_button(tree, 2_000_000, PointF::new(4., 5.), ev::BTN_LEFT, true);
            })
            .unwrap();
        a.1.send(DragCommand::Sync).unwrap();
        let serial = fixture
            .recv(&a.2)
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::Button(s, 2, ev::BTN_LEFT, true) => Some(*s),
                _ => None,
            })
            .unwrap();
        a.1.send(DragCommand::Start(serial)).unwrap();
        fixture.recv(&a.2);
        assert!(seat.drag().active());
        dispatcher
            .mutate(|tree| seat.on_pointer_motion(tree, 3_000_000, PointF::new(45., 6.), None))
            .unwrap();
        b.1.send(DragCommand::Sync).unwrap();
        let enter = fixture
            .recv(&b.2)
            .data
            .iter()
            .find_map(|e| match e {
                DataEvent::Enter(s, 5., 6., true) => Some(*s),
                _ => None,
            })
            .unwrap();
        b.1.send(DragCommand::Accept(enter)).unwrap();
        fixture.recv(&b.2);
        assert!(seat.drag().target_accepts_drop());
        a.1.send(if destroy_source {
            DragCommand::DestroySource
        } else {
            DragCommand::Release
        })
        .unwrap();
        let a_events = fixture.recv(&a.2).data;
        assert_eq!(a_events.contains(&DataEvent::Cancelled), !destroy_source);
        assert!(!seat.drag().active());
        assert!(!seat.drag().busy());
        b.1.send(DragCommand::Sync).unwrap();
        assert!(fixture.recv(&b.2).data.contains(&DataEvent::Leave));
        b.1.send(DragCommand::Receive).unwrap();
        let mut fd = File::from(fixture.recv(&b.2).read.unwrap());
        let mut bytes = Vec::new();
        fd.read_to_end(&mut bytes).unwrap();
        assert!(bytes.is_empty());
        dispatcher
            .mutate(|tree| {
                seat.on_pointer_button(tree, 4_000_000, PointF::new(45., 6.), ev::BTN_LEFT, false)
            })
            .unwrap();
        for (_, commands, rx, task) in [a, b] {
            commands.send(DragCommand::Stop).unwrap();
            fixture.recv(&rx);
            task.join().unwrap();
        }
    }
}

#[test]
fn real_wl_data_device_cross_client_selection_focus_serial_and_fd_security() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    use std::io::Read;
    use wayland_server::Resource;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_data_device_manager_global(&server, &seat).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let a = drag_peer(&fixture, 3);
    let b = drag_peer(&fixture, 3);
    let resources = fixture
        .server
        .with_state(|s| s.surface_resources.clone())
        .unwrap();
    let ids: Vec<_> = [&a.0, &b.0]
        .into_iter()
        .map(|owner| {
            resources
                .surfaces()
                .into_iter()
                .find(|id| {
                    resources
                        .resource_for_surface(*id)
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == *owner
                })
                .unwrap()
        })
        .collect();
    dispatcher
        .mutate(|tree| {
            for (i, &id) in ids.iter().enumerate() {
                tree.reparent_surface_node(id, Some(&scene.root().reference()));
                tree.set_surface_position(id, Point::new((i * 40) as i32, 0));
            }
            seat.set_focused_surface(tree, Some(ids[0]), false);
            seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
        })
        .unwrap();
    a.1.send(DragCommand::Sync).unwrap();
    let serial = fixture
        .recv(&a.2)
        .input
        .iter()
        .find_map(|e| match e {
            InputEvent::PEnter(s, 4., 5.) => Some(*s),
            _ => None,
        })
        .unwrap();
    a.1.send(DragCommand::SetSelection(serial)).unwrap();
    assert!(
        fixture
            .recv(&a.2)
            .data
            .contains(&DataEvent::Selection(true))
    );
    let source = seat.selection().source().unwrap();
    b.1.send(DragCommand::Sync).unwrap();
    assert!(fixture.recv(&b.2).data.is_empty());
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(ids[1]), false);
            seat.on_pointer_motion(tree, 2_000_000, PointF::new(45., 6.), None);
        })
        .unwrap();
    b.1.send(DragCommand::Sync).unwrap();
    let events = fixture.recv(&b.2);
    let new_serial = events
        .input
        .iter()
        .find_map(|e| match e {
            InputEvent::PEnter(s, 5., 6.) => Some(*s),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        events.data,
        [
            DataEvent::Offer,
            DataEvent::Mime("text/plain".into()),
            DataEvent::Selection(true)
        ]
    );
    b.1.send(DragCommand::SetSelection(serial)).unwrap();
    assert!(fixture.recv(&b.2).data.contains(&DataEvent::Cancelled));
    assert!(Rc::ptr_eq(&seat.selection().source().unwrap(), &source));
    a.1.send(DragCommand::ReceiveSelection).unwrap();
    let old = fixture.recv(&a.2);
    assert!(!old.data.iter().any(|e| matches!(e, DataEvent::Send(_))));
    let mut bytes = Vec::new();
    File::from(old.read.unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.is_empty());
    b.1.send(DragCommand::ReceiveSelection).unwrap();
    let new = fixture.recv(&b.2);
    a.1.send(DragCommand::Sync).unwrap();
    assert!(
        fixture
            .recv(&a.2)
            .data
            .contains(&DataEvent::Send("text/plain".into()))
    );
    File::from(new.read.unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"clipboard\x00data");
    b.1.send(DragCommand::SetSelection(new_serial)).unwrap();
    assert!(
        fixture
            .recv(&b.2)
            .data
            .contains(&DataEvent::Selection(true))
    );
    assert!(!Rc::ptr_eq(&seat.selection().source().unwrap(), &source));
    a.1.send(DragCommand::Sync).unwrap();
    assert!(fixture.recv(&a.2).data.contains(&DataEvent::Cancelled));
    for (_, commands, rx, task) in [a, b] {
        commands.send(DragCommand::Stop).unwrap();
        fixture.recv(&rx);
        task.join().unwrap();
    }
}

#[test]
fn real_wl_data_device_manager_refuses_a_different_native_seat() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global, wl_seat::create_seat_global,
        },
    };
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    let first = Seat::new();
    let second = Seat::new();
    create_seat_global(&server, first.clone()).unwrap();
    create_seat_global(&server, second.clone()).unwrap();
    create_data_device_manager_global(&server, &first).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let names: Vec<_> = globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_seat")
            .map(|g| g.name)
            .collect();
        assert_eq!(names.len(), 2);
        let first: wl_seat::WlSeat = globals.registry().bind(names[0], 8, &q.handle(), ());
        let second: wl_seat::WlSeat = globals.registry().bind(names[1], 8, &q.handle(), ());
        let k1 = first.get_keyboard(&q.handle(), ());
        let k2 = second.get_keyboard(&q.handle(), ());
        let manager: wl_data_device_manager::WlDataDeviceManager =
            globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let correct = manager.get_data_device(&first, &q.handle(), ());
        let wrong = manager.get_data_device(&second, &q.handle(), ());
        let bad = manager.create_data_source(&q.handle(), ());
        bad.offer("text/plain".into());
        let good = manager.create_data_source(&q.handle(), ());
        good.offer("text/plain".into());
        let surface = comp.create_surface(&q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        let serial = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::KEnter(s, _) => Some(*s),
                _ => None,
            })
            .unwrap();
        assert!(state.data_events.is_empty());
        wrong.set_selection(Some(&bad), serial);
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.data_events, [DataEvent::Cancelled]);
        state.data_events.clear();
        state.input.clear();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.data_events, [DataEvent::Selection(false)]);
        let serial = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::KEnter(s, _) => Some(*s),
                _ => None,
            })
            .unwrap();
        state.data_events.clear();
        correct.set_selection(Some(&good), serial);
        q.roundtrip(&mut state).unwrap();
        assert_eq!(
            state.data_events,
            [
                DataEvent::Offer,
                DataEvent::Mime("text/plain".into()),
                DataEvent::Selection(true)
            ]
        );
        tx.send(()).unwrap();
        permit.recv().unwrap();
        correct.release();
        wrong.release();
        good.destroy();
        bad.destroy();
        k1.release();
        k2.release();
        first.release();
        second.release();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    fixture.recv(&rx);
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|t| second.set_focused_surface(t, Some(id), false))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(first.selection().source().is_none());
    assert!(second.selection().source().is_none());
    dispatcher
        .mutate(|t| {
            second.set_focused_surface(t, None, false);
            first.set_focused_surface(t, Some(id), false);
        })
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(first.selection().source().is_some());
    assert!(second.selection().source().is_none());
    go.send(()).unwrap();
    fixture.recv(&rx);
    client.join().unwrap();
}

use lawn_compositor::input::pointer_gesture_delegate::GestureType;
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1 as shape_device, wp_cursor_shape_manager_v1 as shape_manager,
    },
    pointer_gestures::zv1::client::{
        zwp_pointer_gesture_hold_v1 as gesture_hold, zwp_pointer_gesture_pinch_v1 as gesture_pinch,
        zwp_pointer_gesture_swipe_v1 as gesture_swipe, zwp_pointer_gestures_v1 as gesture_manager,
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1 as relative_manager,
        zwp_relative_pointer_v1 as relative_pointer,
    },
};
#[derive(Clone, Debug, PartialEq)]
enum PointerExtEvent {
    Relative(u32, u32, f64, f64, f64, f64),
    Begin(GestureType, u32, u32, u32),
    Swipe(u32, f64, f64),
    Pinch(u32, f64, f64, f64, f64),
    End(GestureType, u32, u32, bool),
}
input_dispatch!(
    relative_manager,
    ZwpRelativePointerManagerV1,
    event,
    match event {
        _ => None,
    }
);
input_dispatch!(
    gesture_manager,
    ZwpPointerGesturesV1,
    event,
    match event {
        _ => None,
    }
);
input_dispatch!(
    shape_manager,
    WpCursorShapeManagerV1,
    event,
    match event {
        _ => None,
    }
);
input_dispatch!(
    shape_device,
    WpCursorShapeDeviceV1,
    event,
    match event {
        _ => None,
    }
);
impl wayland_client::Dispatch<relative_pointer::ZwpRelativePointerV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &relative_pointer::ZwpRelativePointerV1,
        e: relative_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let relative_pointer::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = e
        {
            s.pointer_ext.push(PointerExtEvent::Relative(
                utime_hi, utime_lo, dx, dy, dx_unaccel, dy_unaccel,
            ));
        }
    }
}
impl wayland_client::Dispatch<gesture_swipe::ZwpPointerGestureSwipeV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &gesture_swipe::ZwpPointerGestureSwipeV1,
        e: gesture_swipe::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            gesture_swipe::Event::Begin {
                serial,
                time,
                fingers,
                ..
            } => s.pointer_ext.push(PointerExtEvent::Begin(
                GestureType::Swipe,
                serial,
                time,
                fingers,
            )),
            gesture_swipe::Event::Update { time, dx, dy } => {
                s.pointer_ext.push(PointerExtEvent::Swipe(time, dx, dy))
            }
            gesture_swipe::Event::End {
                serial,
                time,
                cancelled,
            } => s.pointer_ext.push(PointerExtEvent::End(
                GestureType::Swipe,
                serial,
                time,
                cancelled != 0,
            )),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<gesture_pinch::ZwpPointerGesturePinchV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &gesture_pinch::ZwpPointerGesturePinchV1,
        e: gesture_pinch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            gesture_pinch::Event::Begin {
                serial,
                time,
                fingers,
                ..
            } => s.pointer_ext.push(PointerExtEvent::Begin(
                GestureType::Pinch,
                serial,
                time,
                fingers,
            )),
            gesture_pinch::Event::Update {
                time,
                dx,
                dy,
                scale,
                rotation,
            } => s
                .pointer_ext
                .push(PointerExtEvent::Pinch(time, dx, dy, scale, rotation)),
            gesture_pinch::Event::End {
                serial,
                time,
                cancelled,
            } => s.pointer_ext.push(PointerExtEvent::End(
                GestureType::Pinch,
                serial,
                time,
                cancelled != 0,
            )),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<gesture_hold::ZwpPointerGestureHoldV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &gesture_hold::ZwpPointerGestureHoldV1,
        e: gesture_hold::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            gesture_hold::Event::Begin {
                serial,
                time,
                fingers,
                ..
            } => s.pointer_ext.push(PointerExtEvent::Begin(
                GestureType::Hold,
                serial,
                time,
                fingers,
            )),
            gesture_hold::Event::End {
                serial,
                time,
                cancelled,
            } => s.pointer_ext.push(PointerExtEvent::End(
                GestureType::Hold,
                serial,
                time,
                cancelled != 0,
            )),
            _ => {}
        }
    }
}
#[test]
fn real_relative_pointer_and_gestures_scale_time_and_resource_lifetime() {
    use lawn_compositor::wayland::serial_tracker::EventType;
    use lawn_compositor::{
        input::{
            pointer_gesture_delegate::GestureUpdate, relative_pointer_delegate::RelativeMotion,
            seat::Seat,
        },
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            zwp_pointer_gestures::create_pointer_gestures_global,
            zwp_relative_pointer_manager::create_relative_pointer_manager_global,
        },
    };
    use lawn_toolkit::base::geometry::PointF;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_relative_pointer_manager_global(&server.handle());
    create_pointer_gestures_global(&server.handle());
    let fixture = Fixture {
        _main: main,
        server,
    };
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    fixture.server.set_client_scale(&client_id, 2.);
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let relative: relative_manager::ZwpRelativePointerManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let a = relative.get_relative_pointer(&pointer, &q.handle(), ());
        let b = relative.get_relative_pointer(&pointer, &q.handle(), ());
        relative.destroy();
        let gestures: gesture_manager::ZwpPointerGesturesV1 =
            globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let swipe = gestures.get_swipe_gesture(&pointer, &q.handle(), ());
        let pinch = gestures.get_pinch_gesture(&pointer, &q.handle(), ());
        let hold = gestures.get_hold_gesture(&pointer, &q.handle(), ());
        gestures.release();
        let surface = comp.create_surface(&q.handle(), ());
        let f = file(40 * 40 * 4);
        let pool = shm.create_pool(f.as_fd(), 40 * 40 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 40, 40, 160, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(Vec::new()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.pointer_ext)).unwrap();
        a.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(Vec::new()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.pointer_ext)).unwrap();
        // During the hold, destroying the actual focused surface cancels
        // the gesture. Linked extension objects remain until their own destroy.
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.pointer_ext)).unwrap();
        permit.recv().unwrap();
        pointer.release();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.pointer_ext)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.pointer_ext)).unwrap();
        b.destroy();
        swipe.destroy();
        pinch.destroy();
        hold.destroy();
        seat.release();
        buffer.destroy();
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(Vec::new()).unwrap();
    });
    fixture.recv(&rx);
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    let motion = RelativeMotion {
        delta: PointF::new(1.25, -2.5),
        unaccelerated: PointF::new(3., -4.),
    };
    let usec = 0x1_0000_0012i64;
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(id, Some(&scene.root().reference()));
            seat.on_pointer_motion(tree, usec * 1000, PointF::new(4., 5.), Some(&motion));
            // A same-position relative event is still delivered, a zero delta is not.
            seat.on_pointer_motion(tree, (usec + 1) * 1000, PointF::new(4., 5.), Some(&motion));
            seat.on_pointer_motion(
                tree,
                (usec + 2) * 1000,
                PointF::new(4., 5.),
                Some(&RelativeMotion::default()),
            );
            seat.on_pointer_gesture_begin(
                tree,
                2_000_000,
                PointF::new(4., 5.),
                GestureType::Swipe,
                3,
            );
            seat.on_pointer_gesture_update(
                3_000_000,
                GestureType::Swipe,
                &GestureUpdate {
                    delta: PointF::new(2., -3.),
                    ..Default::default()
                },
            );
            seat.on_pointer_gesture_end(4_000_000, GestureType::Swipe, false);
            seat.on_pointer_gesture_begin(
                tree,
                5_000_000,
                PointF::new(4., 5.),
                GestureType::Pinch,
                2,
            );
            seat.on_pointer_gesture_update(
                6_000_000,
                GestureType::Pinch,
                &GestureUpdate {
                    delta: PointF::new(-1., 4.),
                    scale: 1.25,
                    rotation: 15.,
                    ..Default::default()
                },
            );
            seat.on_pointer_gesture_end(7_000_000, GestureType::Pinch, true);
        })
        .unwrap();
    go.send(()).unwrap();
    let events = fixture.recv(&rx);
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == PointerExtEvent::Relative(1, 0x12, 2.5, -5., 3., -4.))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == PointerExtEvent::Relative(1, 0x13, 2.5, -5., 3., -4.))
            .count(),
        2
    );
    assert!(events.contains(&PointerExtEvent::Swipe(3, 4., -6.)));
    assert!(events.contains(&PointerExtEvent::Pinch(6, -2., 8., 1.25, 15.)));
    let gestures: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            PointerExtEvent::Begin(k, s, t, f) => {
                assert_eq!(
                    fixture.server.serial_tracker().event_type(*s),
                    Some(EventType::OtherEvent)
                );
                Some((*k, *t, *f as i32))
            }
            PointerExtEvent::End(k, s, t, c) => {
                assert_eq!(
                    fixture.server.serial_tracker().event_type(*s),
                    Some(EventType::OtherEvent)
                );
                Some((*k, *t, -i32::from(*c)))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        gestures,
        [
            (GestureType::Swipe, 2, 3),
            (GestureType::Swipe, 4, 0),
            (GestureType::Pinch, 5, 2),
            (GestureType::Pinch, 7, -1)
        ]
    );
    // Wait until client roundtrip has processed destruction of one delegate.
    assert!(fixture.recv(&rx).is_empty());
    dispatcher
        .mutate(|tree| {
            seat.on_pointer_motion(tree, (usec + 3) * 1000, PointF::new(5., 6.), Some(&motion));
            seat.on_pointer_gesture_begin(
                tree,
                8_000_000,
                PointF::new(5., 6.),
                GestureType::Hold,
                4,
            );
            seat.on_pointer_gesture_update(9_000_000, GestureType::Hold, &GestureUpdate::default());
        })
        .unwrap();
    go.send(()).unwrap();
    let events = fixture.recv(&rx);
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == PointerExtEvent::Relative(1, 0x15, 2.5, -5., 3., -4.))
            .count(),
        1
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PointerExtEvent::Begin(GestureType::Hold, _, 8, 4)))
    );
    let cancelled = fixture.recv(&rx);
    assert!(
        cancelled
            .iter()
            .any(|e| matches!(e, PointerExtEvent::End(GestureType::Hold, _, _, true))),
        "{cancelled:?}"
    );
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    dispatcher
        .mutate(|tree| {
            seat.on_pointer_motion(tree, 10_000_000, PointF::new(5., 6.), Some(&motion));
            seat.on_pointer_gesture_begin(
                tree,
                11_000_000,
                PointF::new(5., 6.),
                GestureType::Swipe,
                3,
            );
        })
        .unwrap();
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    fixture.recv(&rx);
    client.join().unwrap();
}

#[test]
fn real_cursor_shape_replaces_surface_hide_checks_serial_and_validates_inert_device() {
    use lawn_compositor::{
        input::{cursor_shape::CursorShape, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            cursor_shape::create_cursor_shape_global, wl_compositor::create_compositor_global,
            wl_seat::create_seat_global,
        },
    };
    use lawn_toolkit::base::geometry::PointF;
    use wayland_client::Proxy;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_cursor_shape_global(&server.handle());
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let compositor: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let manager: shape_manager::WpCursorShapeManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let shape = manager.get_pointer(&pointer, &q.handle(), ());
        manager.destroy();
        let surface = compositor.create_surface(&q.handle(), ());
        let cursor = compositor.create_surface(&q.handle(), ());
        let f = file(20 * 20 * 4);
        let pool = shm.create_pool(f.as_fd(), 20 * 20 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 20, 20, 80, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        let serial = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::PEnter(s, _, _) => Some(*s),
                _ => None,
            })
            .unwrap();
        pointer.set_cursor(serial, Some(&cursor), 2, 3);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        shape.set_shape(serial.wrapping_add(99), shape_device::Shape::Text);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        shape.set_shape(serial, shape_device::Shape::Text);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        pointer.set_cursor(serial, None, 0, 0);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        shape.set_shape(serial, shape_device::Shape::ZoomOut);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        shape.set_shape(serial, shape_device::Shape::Copy); // old serial after leave
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        let newest = state
            .input
            .iter()
            .rev()
            .find_map(|e| match e {
                InputEvent::PEnter(s, _, _) => Some(*s),
                _ => None,
            })
            .unwrap();
        assert_ne!(newest, serial);
        shape.set_shape(serial, shape_device::Shape::Copy);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        shape.set_shape(newest, shape_device::Shape::Copy);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        pointer.release();
        q.roundtrip(&mut state).unwrap();
        shape.set_shape(newest, shape_device::Shape::Wait);
        q.roundtrip(&mut state).unwrap();
        tx.send((0, String::new(), 0, 0)).unwrap();
        permit.recv().unwrap();
        // Validate unknown shape before testing inert-pointer lifetime.
        shape
            .send_request(shape_device::Request::SetShape {
                serial: newest,
                shape: WEnum::Unknown(35),
            })
            .unwrap();
        let _ = q.roundtrip(&mut state).unwrap_err();
        let err = conn.protocol_error().unwrap();
        tx.send((
            err.code,
            err.object_interface,
            err.object_id,
            shape.id().protocol_id(),
        ))
        .unwrap();
    });
    fixture.recv(&rx);
    let ids = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces())
        .unwrap();
    let (surface, cursor) = dispatcher
        .mutate(|tree| {
            let surface = *ids
                .iter()
                .find(|&&id| tree.surface(id).unwrap().has_contents())
                .unwrap();
            let cursor = *ids.iter().find(|&&id| id != surface).unwrap();
            tree.reparent_surface_node(surface, Some(&scene.root().reference()));
            seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
            (surface, cursor)
        })
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(seat.has_client_cursor());
    assert!(dispatcher.mutate(|t| t.has_role(cursor)).unwrap());
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(seat.has_client_cursor());
    assert_eq!(seat.client_cursor_shape(), None);
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(!seat.has_client_cursor());
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Text));
    assert!(dispatcher.mutate(|t| t.has_role(cursor)).unwrap());
    assert!(!dispatcher.read(|t| t.auxiliary_role_active(
        cursor,
        lawn_compositor::compositor::sub_surface::AuxiliaryRoleKind::Cursor
    )));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(seat.has_client_cursor_request());
    assert_eq!(seat.client_cursor_shape(), None);
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::ZoomOut));
    dispatcher
        .mutate(|t| seat.on_pointer_motion(t, 2_000_000, PointF::new(100., 100.), None))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(!seat.has_client_cursor_request());
    dispatcher
        .mutate(|t| seat.on_pointer_motion(t, 3_000_000, PointF::new(4., 5.), None))
        .unwrap();
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(!seat.has_client_cursor_request());
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(seat.client_cursor_shape(), Some(CursorShape::Copy));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(!seat.has_client_cursor_request());
    assert!(dispatcher.mutate(|t| t.is_mapped(surface)).unwrap());
    go.send(()).unwrap();
    let (code, interface, id, expected) = fixture.recv(&rx);
    assert_eq!(
        (code, interface.as_str(), id),
        (
            shape_device::Error::InvalidShape as u32,
            "wp_cursor_shape_device_v1",
            expected
        )
    );
    client.join().unwrap();
}

use wayland_protocols::wp::{
    keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1 as shortcut_manager,
        zwp_keyboard_shortcuts_inhibitor_v1 as shortcut_inhibitor,
    },
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1 as confined_pointer, zwp_locked_pointer_v1 as locked_pointer,
        zwp_pointer_constraints_v1 as constraint_manager,
    },
};
#[derive(Clone, Debug, PartialEq, Eq)]
enum CaptureEvent {
    Locked,
    Unlocked,
    Confined,
    Unconfined,
    Active,
    Inactive,
}
input_dispatch!(
    constraint_manager,
    ZwpPointerConstraintsV1,
    event,
    match event {
        _ => None,
    }
);
input_dispatch!(
    shortcut_manager,
    ZwpKeyboardShortcutsInhibitManagerV1,
    event,
    match event {
        _ => None,
    }
);
impl wayland_client::Dispatch<locked_pointer::ZwpLockedPointerV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &locked_pointer::ZwpLockedPointerV1,
        e: locked_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            locked_pointer::Event::Locked => s.capture_events.push(CaptureEvent::Locked),
            locked_pointer::Event::Unlocked => s.capture_events.push(CaptureEvent::Unlocked),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<confined_pointer::ZwpConfinedPointerV1, ()> for ClientState {
    fn event(
        s: &mut Self,
        _: &confined_pointer::ZwpConfinedPointerV1,
        e: confined_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            confined_pointer::Event::Confined => s.capture_events.push(CaptureEvent::Confined),
            confined_pointer::Event::Unconfined => s.capture_events.push(CaptureEvent::Unconfined),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<shortcut_inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()>
    for ClientState
{
    fn event(
        s: &mut Self,
        _: &shortcut_inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        e: shortcut_inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            shortcut_inhibitor::Event::Active => s.capture_events.push(CaptureEvent::Active),
            shortcut_inhibitor::Event::Inactive => s.capture_events.push(CaptureEvent::Inactive),
            _ => {}
        }
    }
}
#[test]
fn real_pointer_lock_commit_hint_region_shortcut_break_and_release() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            zwp_keyboard_shortcuts_inhibit_manager::create_keyboard_shortcuts_inhibit_manager_global,
            zwp_pointer_constraints::create_pointer_constraints_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF, Rect};
    use std::cell::Cell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_pointer_constraints_global(&server, &seat).unwrap();
    create_keyboard_shortcuts_inhibit_manager_global(&server, &seat).unwrap();
    let warped = Rc::new(Cell::new(None));
    let w = warped.clone();
    seat.pointer_constraints()
        .set_warp(Some(Rc::new(move |_, pos| w.set(Some(pos)))));
    let fixture = Fixture {
        _main: main,
        server,
    };
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    fixture.server.set_client_scale(&client_id, 2.);
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let compositor: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let constraints: constraint_manager::ZwpPointerConstraintsV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let shortcuts: shortcut_manager::ZwpKeyboardShortcutsInhibitManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&q.handle(), ());
        let region = compositor.create_region(&q.handle(), ());
        region.add(0, 0, 20, 20);
        let lock = constraints.lock_pointer(
            &surface,
            &pointer,
            Some(&region),
            constraint_manager::Lifetime::Persistent,
            &q.handle(),
            (),
        );
        let inhibitor = shortcuts.inhibit_shortcuts(&surface, &seat, &q.handle(), ());
        constraints.destroy();
        shortcuts.destroy();
        region.destroy();
        let f = file(40 * 40 * 4);
        let pool = shm.create_pool(f.as_fd(), 40 * 40 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 40, 40, 160, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        let region = compositor.create_region(&q.handle(), ());
        region.add(3, 5, 19, 17);
        lock.set_region(Some(&region));
        lock.set_cursor_position_hint(12., 16.);
        region.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        lock.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        inhibitor.destroy();
        pointer.release();
        seat.release();
        buffer.destroy();
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(Vec::new()).unwrap();
    });
    assert!(fixture.recv(&rx).is_empty());
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(id, Some(&scene.root().reference()));
            tree.set_surface_position(id, Point::new(10, 20));
            seat.set_focused_surface(tree, Some(id), false);
            seat.update_cursor_position(tree, PointF::new(14., 25.));
            seat.on_pointer_motion(tree, 1_000_000, PointF::new(14., 25.), None);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [CaptureEvent::Active, CaptureEvent::Locked]
    );
    assert!(seat.pointer_constraints().is_locked() && seat.shortcuts_inhibition().is_active());
    let before = seat.pointer_constraints().active().unwrap();
    assert_eq!(
        before.region().unwrap().bounding_rect(),
        Rect::new(0, 0, 10, 10)
    );
    assert_eq!(before.cursor_position_hint(), None);
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert_eq!(
        before.region().unwrap().bounding_rect(),
        Rect::new(0, 0, 10, 10)
    );
    assert_eq!(before.cursor_position_hint(), None);
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert_eq!(
        before.region().unwrap().bounding_rect(),
        Rect::new(1, 2, 10, 9)
    );
    assert_eq!(before.cursor_position_hint(), Some(PointF::new(6., 8.)));
    dispatcher
        .mutate(|tree| assert!(seat.break_input_capture(tree)))
        .unwrap();
    assert_eq!(warped.get(), Some(PointF::new(16., 28.)));
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [CaptureEvent::Inactive, CaptureEvent::Unlocked]
    );
    assert!(!seat.pointer_constraints().is_locked() && !seat.shortcuts_inhibition().is_active());
    dispatcher
        .mutate(|tree| {
            seat.on_pointer_button(tree, 2_000_000, PointF::new(14., 25.), ev::BTN_LEFT, true);
            seat.on_pointer_button(tree, 3_000_000, PointF::new(14., 25.), ev::BTN_LEFT, false);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [CaptureEvent::Active, CaptureEvent::Locked]
    );
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert!(!seat.pointer_constraints().is_locked() && seat.shortcuts_inhibition().is_active());
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, None, false))
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Inactive]);
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(id), false))
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Active]);
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Inactive]);
    fixture.recv(&rx);
    client.join().unwrap();
    assert!(!seat.shortcuts_inhibition().is_active());
}

#[test]
fn real_pointer_confinement_oneshot_commit_null_region_and_recreation() {
    use lawn_compositor::{
        input::{evdev_codes as ev, seat::Seat},
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            zwp_pointer_constraints::create_pointer_constraints_global,
        },
    };
    use lawn_toolkit::base::geometry::{PointF, Rect};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_pointer_constraints_global(&server, &seat).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    fixture.server.set_client_scale(&client_id, 2.);
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let manager: constraint_manager::ZwpPointerConstraintsV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let region = comp.create_region(&q.handle(), ());
        region.add(0, 0, 20, 20);
        let old = manager.confine_pointer(
            &surface,
            &pointer,
            Some(&region),
            constraint_manager::Lifetime::Oneshot,
            &q.handle(),
            (),
        );
        region.destroy();
        let f = file(40 * 40 * 4);
        let pool = shm.create_pool(f.as_fd(), 40 * 40 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 40, 40, 160, wl_shm::Format::Xrgb8888, &q.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        old.set_region(None);
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        // The consumed oneshot native resource remains alive but is defunct.
        let new = manager.lock_pointer(
            &surface,
            &pointer,
            None,
            constraint_manager::Lifetime::Persistent,
            &q.handle(),
            (),
        );
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        pointer.release();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        permit.recv().unwrap();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.capture_events)).unwrap();
        old.destroy();
        new.destroy();
        manager.destroy();
        seat.release();
        buffer.destroy();
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(Vec::new()).unwrap();
    });
    assert!(fixture.recv(&rx).is_empty());
    let id = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|tree| {
            tree.reparent_surface_node(id, Some(&scene.root().reference()));
            seat.set_focused_surface(tree, Some(id), false);
            seat.update_cursor_position(tree, PointF::new(4., 5.));
            seat.on_pointer_motion(tree, 1_000_000, PointF::new(4., 5.), None);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Confined]);
    let confined = seat.pointer_constraints().active().unwrap();
    assert_eq!(
        confined.region().unwrap().bounding_rect(),
        Rect::new(0, 0, 10, 10)
    );
    let clamp = |n: f64| PointF::new(n - 1. / 256., n - 1. / 256.);
    assert_eq!(
        dispatcher
            .mutate(|tree| seat.pointer_constraints().confine(
                tree,
                PointF::new(4., 5.),
                PointF::new(100., 100.)
            ))
            .unwrap(),
        clamp(10.)
    );
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert!(confined.region().is_some());
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert!(confined.region().is_none());
    assert_eq!(
        dispatcher
            .mutate(|tree| seat.pointer_constraints().confine(
                tree,
                PointF::new(4., 5.),
                PointF::new(100., 100.)
            ))
            .unwrap(),
        clamp(20.)
    );
    dispatcher
        .mutate(|tree| assert!(seat.break_input_capture(tree)))
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Unconfined]);
    assert!(seat.pointer_constraints().active().is_none());
    assert_eq!(confined.constrained_surface(), None);
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    dispatcher
        .mutate(|tree| {
            seat.on_pointer_button(tree, 2_000_000, PointF::new(4., 5.), ev::BTN_LEFT, true);
            seat.on_pointer_button(tree, 3_000_000, PointF::new(4., 5.), ev::BTN_LEFT, false);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [CaptureEvent::Locked]);
    assert!(seat.pointer_constraints().is_locked());
    // The source constraint belongs to the seat and surface, not the pointer.
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    go.send(()).unwrap();
    let events = fixture.recv(&rx);
    assert_eq!(events, [CaptureEvent::Unlocked]);
    fixture.recv(&rx);
    client.join().unwrap();
    assert!(seat.pointer_constraints().active().is_none());
}
#[test]
fn real_pointer_constraint_and_shortcut_duplicate_errors_are_on_manager() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            zwp_keyboard_shortcuts_inhibit_manager::create_keyboard_shortcuts_inhibit_manager_global,
            zwp_pointer_constraints::create_pointer_constraints_global,
        },
    };
    use wayland_client::Proxy;
    for case in 0..3 {
        let shortcut = case == 1;
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher, false).unwrap();
        create_compositor_global(&server.handle());
        let seat = Seat::new();
        create_seat_global(&server, seat.clone()).unwrap();
        create_pointer_constraints_global(&server, &seat).unwrap();
        create_keyboard_shortcuts_inhibit_manager_global(&server, &seat).unwrap();
        let fixture = Fixture {
            _main: main,
            server,
        };
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
            let pointer = seat.get_pointer(&q.handle(), ());
            let surface = comp.create_surface(&q.handle(), ());
            let expected = if shortcut {
                let manager: shortcut_manager::ZwpKeyboardShortcutsInhibitManagerV1 =
                    globals.bind(&q.handle(), 1..=1, ()).unwrap();
                manager.inhibit_shortcuts(&surface, &seat, &q.handle(), ());
                manager.inhibit_shortcuts(&surface, &seat, &q.handle(), ());
                manager.id().protocol_id()
            } else {
                let manager: constraint_manager::ZwpPointerConstraintsV1 =
                    globals.bind(&q.handle(), 1..=1, ()).unwrap();
                if case == 2 {
                    let _: locked_pointer::ZwpLockedPointerV1 = manager
                        .send_constructor(
                            constraint_manager::Request::LockPointer {
                                surface: surface.clone(),
                                pointer: pointer.clone(),
                                region: None,
                                lifetime: WEnum::Unknown(7),
                            },
                            q.handle()
                                .make_data::<locked_pointer::ZwpLockedPointerV1, _>(()),
                        )
                        .unwrap();
                } else {
                    manager.lock_pointer(
                        &surface,
                        &pointer,
                        None,
                        constraint_manager::Lifetime::Persistent,
                        &q.handle(),
                        (),
                    );
                    manager.confine_pointer(
                        &surface,
                        &pointer,
                        None,
                        constraint_manager::Lifetime::Oneshot,
                        &q.handle(),
                        (),
                    );
                }
                manager.id().protocol_id()
            };
            let mut state = ClientState::default();
            let _ = q.roundtrip(&mut state).unwrap_err();
            let err = conn.protocol_error().unwrap();
            tx.send((err.code, err.object_interface, err.object_id, expected))
                .unwrap();
        });
        let (code, interface, id, expected) = fixture.recv(&rx);
        let (expected_code, expected_interface) = if shortcut {
            (
                shortcut_manager::Error::AlreadyInhibited as u32,
                "zwp_keyboard_shortcuts_inhibit_manager_v1",
            )
        } else {
            (
                constraint_manager::Error::AlreadyConstrained as u32,
                "zwp_pointer_constraints_v1",
            )
        };
        assert_eq!(
            (code, interface.as_str(), id),
            (expected_code, expected_interface, expected)
        );
        client.join().unwrap();
    }
}

mod ext_background_effect_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/ext-background-effect-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/ext-background-effect-v1.xml");
}
use ext_background_effect_wire::{
    ext_background_effect_manager_v1 as background_manager,
    ext_background_effect_surface_v1 as background_effect,
};
impl wayland_client::Dispatch<background_manager::ExtBackgroundEffectManagerV1, ()>
    for ClientState
{
    fn event(
        s: &mut Self,
        _: &background_manager::ExtBackgroundEffectManagerV1,
        e: background_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let background_manager::Event::Capabilities { flags } = e;
        s.background_caps.push(flags.into());
    }
}
impl wayland_client::Dispatch<background_effect::ExtBackgroundEffectSurfaceV1, ()> for ClientState {
    fn event(
        _: &mut Self,
        _: &background_effect::ExtBackgroundEffectSurfaceV1,
        _: background_effect::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
#[test]
fn real_background_effect_native_region_commit_resize_recreate_and_destroy() {
    use lawn_compositor::wayland::protocols::{
        ext_background_effect::create_background_effect_global,
        wl_compositor::create_compositor_global,
    };
    use lawn_toolkit::base::geometry::Rect;
    let fixture = Fixture::new(false);
    create_compositor_global(&fixture.server.handle());
    create_background_effect_global(&fixture.server.handle());
    let (s, peer) = UnixStream::pair().unwrap();
    let client_id = fixture.server.insert_client(s).unwrap().id();
    fixture.server.set_client_scale(&client_id, 2.);
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let compositor: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let manager: background_manager::ExtBackgroundEffectManagerV1 =
            globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&q.handle(), ());
        let effect = manager.get_background_effect(&surface, &q.handle(), ());
        let region = compositor.create_region(&q.handle(), ());
        region.add(-4, -4, 16, 16);
        region.add(20, 20, 30, 30);
        effect.set_blur_region(Some(&region));
        region.add(0, 0, 100, 100);
        region.destroy();
        let f = file(40 * 40 * 4);
        let pool = shm.create_pool(f.as_fd(), 40 * 40 * 4, &q.handle(), ());
        let large = pool.create_buffer(0, 40, 40, 160, wl_shm::Format::Xrgb8888, &q.handle(), ());
        let small = pool.create_buffer(0, 16, 16, 160, wl_shm::Format::Xrgb8888, &q.handle(), ());
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.background_caps, [1]);
        tx.send(()).unwrap();
        permit.recv().unwrap();
        surface.attach(Some(&large), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        surface.attach(Some(&small), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        surface.attach(Some(&large), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        effect.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        let effect = manager.get_background_effect(&surface, &q.handle(), ());
        manager.destroy();
        let region = compositor.create_region(&q.handle(), ());
        region.add(3, 5, 19, 17);
        effect.set_blur_region(Some(&region));
        region.destroy();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        effect.set_blur_region(None);
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        effect.destroy();
        surface.destroy();
        large.destroy();
        small.destroy();
        pool.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    fixture.recv(&rx);
    let (dispatcher, id) = fixture
        .server
        .with_state(|s| (s.surfaces.clone(), s.surface_resources.surfaces()[0]))
        .unwrap();
    let rect = || dispatcher.read(|tree| tree.surface(id).unwrap().background_blur_rect());
    assert!(rect().is_empty());
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(0, 0, 20, 20));
    assert!(dispatcher.read(|tree| tree.surface(id).unwrap().background_blur_is_region()));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(0, 0, 6, 6));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(0, 0, 20, 20));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(0, 0, 20, 20)); // destroy is pending
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(rect().is_empty());
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(1, 2, 10, 9));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(rect(), Rect::new(1, 2, 10, 9));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(rect().is_empty());
    go.send(()).unwrap();
    fixture.recv(&rx);
    client.join().unwrap();
}
#[test]
fn real_background_effect_duplicate_and_destroyed_surface_errors() {
    use lawn_compositor::wayland::protocols::{
        ext_background_effect::create_background_effect_global,
        wl_compositor::create_compositor_global,
    };
    use wayland_client::Proxy;
    for duplicate in [false, true] {
        let fixture = Fixture::new(false);
        create_compositor_global(&fixture.server.handle());
        create_background_effect_global(&fixture.server.handle());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let mgr: background_manager::ExtBackgroundEffectManagerV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let effect = mgr.get_background_effect(&surface, &q.handle(), ());
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            let expected = if duplicate {
                mgr.get_background_effect(&surface, &q.handle(), ());
                mgr.id().protocol_id()
            } else {
                surface.destroy();
                q.roundtrip(&mut state).unwrap();
                effect.set_blur_region(None);
                effect.id().protocol_id()
            };
            let _ = q.roundtrip(&mut state).unwrap_err();
            let err = conn.protocol_error().unwrap();
            tx.send((err.code, err.object_interface, err.object_id, expected))
                .unwrap();
        });
        let (code, interface, id, expected) = fixture.recv(&rx);
        assert_eq!(
            (code, interface.as_str(), id),
            (
                0,
                if duplicate {
                    "ext_background_effect_manager_v1"
                } else {
                    "ext_background_effect_surface_v1"
                },
                expected
            )
        );
        client.join().unwrap();
    }
}

#[test]
fn native_surface_invalid_size_rejects_requested_attachment_and_cached_scale_changes() {
    use lawn_compositor::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_subcompositor::create_subcompositor_global,
    };
    for case in 0..3 {
        let fixture = Fixture::new(false);
        create_compositor_global(&fixture.server.handle());
        create_subcompositor_global(&fixture.server.handle());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let sub: wl_subcompositor::WlSubcompositor =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let parent = comp.create_surface(&q.handle(), ());
            let surface = comp.create_surface(&q.handle(), ());
            let _role = (case == 2).then(|| sub.get_subsurface(&surface, &parent, &q.handle(), ()));
            let f = file(5 * 3 * 4);
            let pool = shm.create_pool(f.as_fd(), 5 * 3 * 4, &q.handle(), ());
            let buffer = pool.create_buffer(0, 5, 3, 20, wl_shm::Format::Xrgb8888, &q.handle(), ());
            let mut state = ClientState::default();
            surface.attach(Some(&buffer), 0, 0);
            if case != 0 {
                // A scale-only commit must validate the previous wire
                // attachment, even if the synchronized child is unapplied.
                surface.commit();
                q.roundtrip(&mut state).unwrap();
            }
            surface.set_buffer_scale(2);
            surface.commit();
            let _ = q.roundtrip(&mut state).unwrap_err();
            tx.send(conn.protocol_error().unwrap().code).unwrap();
        });
        assert_eq!(
            fixture.recv(&rx),
            wayland_server::protocol::wl_surface::Error::InvalidSize as u32
        );
        client.join().unwrap();
    }
}

#[test]
fn native_cursor_role_survives_detach_and_applied_buffer_offset_moves_hotspot() {
    use lawn_compositor::{
        compositor::sub_surface::AuxiliaryRoleKind,
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::{
            wl_compositor::create_compositor_global, wl_seat::create_seat_global,
            wl_subcompositor::create_subcompositor_global,
        },
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_subcompositor_global(&server.handle());
    create_shm_global(&server.handle());
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
    };
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (error, done) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&q.handle(), 8..=8, ()).unwrap();
        let sub: wl_subcompositor::WlSubcompositor = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let pointer = seat.get_pointer(&q.handle(), ());
        let root = comp.create_surface(&q.handle(), ());
        let cursor = comp.create_surface(&q.handle(), ());
        let f = file(20 * 20 * 4 + 4 * 4 * 4);
        let pool = shm.create_pool(f.as_fd(), 20 * 20 * 4 + 4 * 4 * 4, &q.handle(), ());
        let buffer = pool.create_buffer(0, 20, 20, 80, wl_shm::Format::Xrgb8888, &q.handle(), ());
        let icon = pool.create_buffer(
            20 * 20 * 4,
            4,
            4,
            16,
            wl_shm::Format::Xrgb8888,
            &q.handle(),
            (),
        );
        root.attach(Some(&buffer), 0, 0);
        root.commit();
        let mut state = ClientState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(0).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        let serial = state
            .input
            .iter()
            .find_map(|e| match e {
                InputEvent::PEnter(serial, _, _) => Some(*serial),
                _ => None,
            })
            .unwrap();
        pointer.set_cursor(serial, Some(&cursor), 2, 3);
        cursor.attach(Some(&icon), 1, 2);
        cursor.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(1).unwrap();
        permit.recv().unwrap();
        pointer.set_cursor(serial, None, 0, 0);
        q.roundtrip(&mut state).unwrap();
        tx.send(2).unwrap();
        permit.recv().unwrap();
        pointer.set_cursor(serial, Some(&cursor), 2, 3);
        q.roundtrip(&mut state).unwrap();
        tx.send(3).unwrap();
        permit.recv().unwrap();
        pointer.set_cursor(serial, None, 0, 0);
        sub.get_subsurface(&cursor, &root, &q.handle(), ());
        let _ = q.roundtrip(&mut state).unwrap_err();
        error.send(conn.protocol_error().unwrap().code).unwrap();
    });
    assert_eq!(fixture.recv(&rx), 0);
    let ids = fixture
        .server
        .with_state(|s| s.surface_resources.surfaces())
        .unwrap();
    let root = ids[0];
    let cursor = ids[1];
    dispatcher
        .mutate(|t| {
            t.reparent_surface_node(root, Some(&scene.root().reference()));
            seat.on_pointer_motion(t, 1_000_000, PointF::new(4., 5.), None);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), 1);
    dispatcher.read(|t| {
        assert!(t.auxiliary_role_active(cursor, AuxiliaryRoleKind::Cursor));
        assert_eq!(t.position(cursor), Some(Point::new(3, 4)));
    });
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), 2);
    dispatcher.read(|t| {
        assert!(t.has_role(cursor));
        assert!(!t.auxiliary_role_active(cursor, AuxiliaryRoleKind::Cursor));
    });
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), 3);
    dispatcher.read(|t| {
        assert!(t.auxiliary_role_active(cursor, AuxiliaryRoleKind::Cursor));
        assert_eq!(t.position(cursor), Some(Point::new(2, 2)));
    });
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&done),
        wayland_server::protocol::wl_subcompositor::Error::BadSurface as u32
    );
    client.join().unwrap();
}
