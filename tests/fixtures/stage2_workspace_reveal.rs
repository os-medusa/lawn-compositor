//! Observe real XDG/SHM client storage across a nonanimated WM desk switch.
//! The native output uses actual software EGL and recording KMS, not scanout.
use super::{EglTarget, NativeRuntimeFixture, Observation, Reason, SIZE, no_color_config, quiesce};
use lawn_compositor::{
    backend::drm::scene_output_host::{SceneDrawCallbacks, SceneDrawSettings},
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputView},
    },
    core::main_loop::MainLoop,
    display::{
        display_manager::DisplayManager,
        native_scene_output::{SceneOutputBinding, SceneOutputContext},
        output_frame_binding::FrameTokens,
    },
    input::seat::Seat,
    render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    },
    scene::scene::Scene,
    wayland::{
        protocols::{
            ProtocolState, wl_compositor::create_compositor_global, wl_shm::create_shm_global,
            xdg_shell::create_xdg_shell_global,
        },
        server::Server,
    },
    wm::{
        desks::{DesksCreationRemovalSource, DesksSwitchSource},
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::RefCell,
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const SIDE: i32 = 16;
fn bounds() -> Rect {
    Rect::new(12, 10, SIDE, SIDE)
}
fn patch_rect() -> Rect {
    Rect::new(7, 7, 1, 1)
}
fn full_rect() -> Rect {
    Rect::new(0, 0, SIDE, SIDE)
}
type Bgra = [u8; 4];
const RED: Bgra = [0, 0, 255, 255];
const GREEN: Bgra = [0, 255, 0, 255];
const BLUE: Bgra = [255, 0, 0, 255];
const YELLOW: Bgra = [0, 255, 255, 255];

fn argb([b, g, r, a]: Bgra) -> u32 {
    u32::from_be_bytes([a, r, g, b])
}

// IDs belong to individual requests, not reusable native protocol object IDs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Receipts {
    releases: Vec<u32>,
    callbacks: Vec<u32>,
}
#[derive(Default)]
struct ClientState {
    configure: Option<u32>,
    receipts: Receipts,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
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
macro_rules! ignore_events {
    ($module:ident, $resource:ident) => {
        impl Dispatch<$module::$resource, ()> for ClientState {
            fn event(
                _: &mut Self,
                _: &$module::$resource,
                _: $module::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
ignore_events!(wl_compositor, WlCompositor);
ignore_events!(wl_surface, WlSurface);
ignore_events!(wl_shm, WlShm);
ignore_events!(wl_shm_pool, WlShmPool);
ignore_events!(xdg_toplevel, XdgToplevel);
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientState {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configure = Some(serial);
            surface.ack_configure(serial);
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, u32> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.receipts.releases.push(*tag);
        }
    }
}
impl Dispatch<wl_callback::WlCallback, u32> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.receipts.callbacks.push(*tag);
        }
    }
}
#[derive(Clone, Copy)]
struct Frame {
    tag: u32,
    background: Bgra,
    patch: Option<Bgra>,
    damage: Rect,
}
impl Frame {
    fn full(tag: u32, background: Bgra) -> Self {
        Self {
            tag,
            background,
            patch: None,
            damage: full_rect(),
        }
    }
}
enum Command {
    Commit(Frame),
    Poll,
    Stop,
}
struct Peer {
    commands: mpsc::Sender<Command>,
    reports: mpsc::Receiver<Receipts>,
    join: thread::JoinHandle<()>,
}
impl Peer {
    fn start(server: &Rc<Server<ProtocolState>>, title: &'static str, initial: Bgra) -> Self {
        let (s, c) = UnixStream::pair().unwrap();
        server.insert_client(s).unwrap();
        let (commands, requests) = mpsc::channel();
        let (report, reports) = mpsc::channel();
        let join = thread::spawn(move || {
            let connection = Connection::from_socket(c).unwrap();
            let (globals, mut queue) = registry_queue_init::<ClientState>(&connection).unwrap();
            let qh = queue.handle();
            let comp: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 6..=6, ()).unwrap();
            let surface = comp.create_surface(&qh, ());
            let xdg = base.get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, ());
            top.set_title(title.into());
            surface.commit();
            let mut state = ClientState::default();
            queue.roundtrip(&mut state).unwrap();
            assert!(state.configure.is_some());
            let mut buffers = Vec::new();
            let mut commit = |frame: Frame| {
                let mut pixels = frame.background.repeat((SIDE * SIDE) as usize);
                if let Some(pixel) = frame.patch {
                    let patch = patch_rect();
                    let offset = ((patch.y() * SIDE + patch.x()) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&pixel);
                }
                let mut file = File::from(
                    rustix::fs::memfd_create(
                        "workspace-reveal-shm",
                        rustix::fs::MemfdFlags::CLOEXEC,
                    )
                    .unwrap(),
                );
                file.write_all(&pixels).unwrap();
                let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, &qh, ());
                let buffer = pool.create_buffer(
                    0,
                    SIDE,
                    SIDE,
                    SIDE * 4,
                    wl_shm::Format::Argb8888,
                    &qh,
                    frame.tag,
                );
                pool.destroy();
                surface.attach(Some(&buffer), 0, 0);
                surface.damage_buffer(
                    frame.damage.x(),
                    frame.damage.y(),
                    frame.damage.width(),
                    frame.damage.height(),
                );
                surface.frame(&qh, frame.tag);
                surface.commit();
                buffers.push(buffer);
            };
            commit(Frame::full(0, initial));
            queue.roundtrip(&mut state).unwrap();
            report.send(state.receipts.clone()).unwrap();
            loop {
                match requests.recv().unwrap() {
                    Command::Commit(frame) => commit(frame),
                    Command::Poll => {}
                    Command::Stop => break,
                }
                queue.roundtrip(&mut state).unwrap();
                report.send(state.receipts.clone()).unwrap();
            }
            drop(commit);
            for buffer in buffers {
                buffer.destroy();
            }
            top.destroy();
            xdg.destroy();
            surface.destroy();
            queue.roundtrip(&mut state).unwrap();
            report.send(state.receipts).unwrap();
        });
        Self {
            commands,
            reports,
            join,
        }
    }
    fn receive(
        &self,
        server: &Rc<Server<ProtocolState>>,
        output: &NativeRuntimeFixture,
    ) -> Receipts {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match self.reports.try_recv() {
                Ok(report) => return report,
                Err(mpsc::TryRecvError::Disconnected) => panic!("workspace wire peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "workspace wire peer timeout");
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            output.main.event_loop().dispatch().unwrap();
            thread::yield_now();
        }
    }
    fn command(
        &self,
        command: Command,
        server: &Rc<Server<ProtocolState>>,
        output: &NativeRuntimeFixture,
    ) -> Receipts {
        self.commands.send(command).unwrap();
        self.receive(server, output)
    }
}

#[test]
fn native_workspace_reveal_copies_latest_deferred_shm_and_delivers_callbacks() {
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(
        compositor.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let model = Output {
        name: "workspace-reveal".into(),
        display_id: "workspace-reveal".into(),
        pixel_size: SIZE,
        ..Default::default()
    };
    compositor
        .mutate(|tree| {
            wm.set_output_bounds(tree, model.logical_bounds());
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                bounds: model.logical_bounds(),
                scale: model.scale,
            }]);
        })
        .unwrap();
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    create_xdg_shell_global(&server, &wm, Duration::from_secs(2)).unwrap();
    let context = EglContext::create_surfaceless(8).unwrap();
    let observed = Rc::new(Observation::default());
    let (output, _binding) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |driver, event_loop| {
            let bound = SceneOutputBinding::new(
                driver.without_plane_promotion(),
                EglTarget {
                    context: context.clone(),
                    target: Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
                    )),
                    observed: observed.clone(),
                    samples: [(16, 18), (19, 17)], // outside, inside the one-pixel patch
                },
                &SceneOutputContext {
                    renderer: Rc::new(RefCell::new(EglRenderer::new(context.clone()))),
                    scene: scene.clone(),
                    manager: Rc::new(DisplayManager::default()),
                    compositor: compositor.clone(),
                    tokens: Rc::new(FrameTokens::default()),
                    event_loop,
                },
                model,
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        });
    // Same independent source scene-demand and explicit-clock routes as the
    // native session. No synthetic frame dispatch or manual reveal wake.
    let weak = output.runtime.downgrade();
    scene.root().set_change_callback(Some(Rc::new(move || {
        if let Some(output) = weak.upgrade() {
            output.schedule_demand_check(Reason::Scene, false);
        }
    })));
    let weak = output.runtime.downgrade();
    scene
        .root()
        .set_frame_requested_callback(Some(Rc::new(move || {
            if let Some(output) = weak.upgrade() {
                output.schedule_scene_change(false);
            }
        })));
    let outputs = [output];
    let output = &outputs[0];
    assert!(output.runtime.enable().unwrap());
    output.flip(1, 1);
    quiesce(&outputs);
    let desk_a = wm.desks().active_desk();
    let find = |title| {
        wm.windows()
            .into_iter()
            .find(|w| w.title() == title)
            .expect("mapped real XDG window")
    };
    let place = |window: &Rc<lawn_compositor::wm::window::Window>| {
        let surface = window.root_surface().unwrap();
        compositor
            .mutate(|tree| {
                window.set_decorated(tree, false);
                window.set_bounds(tree, bounds());
                assert_eq!(window.content_bounds(), bounds());
                assert_eq!(
                    tree.surface(surface).unwrap().content_size(),
                    bounds().size()
                );
                assert_eq!(
                    tree.surface_node(surface)
                        .unwrap()
                        .with(|n| n.absolute_geometry()),
                    Some(bounds())
                );
            })
            .unwrap();
        surface
    };
    let pixels = || *observed.pixels.borrow().last().unwrap();
    let uploads = || compositor.read(|tree| tree.texture_upload_work());
    let stats = || output.runtime.inspect(|d| d.statistics()).unwrap();
    let poll = |peer: &Peer| peer.command(Command::Poll, &server, output);
    let a = Peer::start(&server, "hidden workspace A", RED);
    a.receive(&server, output);
    let wa = find("hidden workspace A");
    let aid = place(&wa);
    quiesce(&outputs);
    assert_eq!(pixels(), [argb(RED); 2]);
    assert_eq!(
        poll(&a),
        Receipts {
            releases: vec![0],
            callbacks: vec![0]
        }
    );
    assert_eq!(wm.desks().desk_of(&wa).unwrap().id(), desk_a.id());

    let desk_b = wm
        .desks()
        .new_desk(DesksCreationRemovalSource::Keyboard, "visible workspace B")
        .unwrap();
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_b, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    assert_eq!(wm.desks().active_desk().id(), desk_b.id());
    assert!(wa.is_desk_hidden());
    let b = Peer::start(&server, "visible workspace B", BLUE);
    b.receive(&server, output);
    let wb = find("visible workspace B");
    let bid = place(&wb);
    assert_eq!(wm.desks().desk_of(&wb).unwrap().id(), desk_b.id());
    quiesce(&outputs);
    assert_eq!(pixels(), [argb(BLUE); 2]);
    assert_eq!(
        poll(&b),
        Receipts {
            releases: vec![0],
            callbacks: vec![0]
        }
    );
    assert_eq!(uploads().pending, 0);
    let baseline = uploads().copied_storage_transactions_accepted;
    assert!(
        compositor.read(|tree| !tree.effectively_visible(aid) && tree.effectively_visible(bid))
    );

    // First A changes the entire frame; later valid partial damage changes
    // just the same one pixel. The final buffer retains the unchanged green
    // background. Every fresh B commit independently drives real native work.
    let changes = [
        Frame::full(1, GREEN),
        Frame {
            tag: 2,
            background: GREEN,
            patch: Some(BLUE),
            damage: patch_rect(),
        },
        Frame {
            tag: 3,
            background: GREEN,
            patch: Some(YELLOW),
            damage: patch_rect(),
        },
    ];
    for (hidden, visible) in changes.into_iter().zip([YELLOW, RED, BLUE]) {
        let tag = hidden.tag;
        let before = uploads();
        a.command(Command::Commit(hidden), &server, output);
        quiesce(&outputs);
        assert_eq!(
            uploads().copied_storage_transactions_accepted,
            before.copied_storage_transactions_accepted
        );
        assert_eq!(uploads().pending, 1);
        assert_eq!(
            poll(&a),
            Receipts {
                releases: (0..tag).collect(),
                callbacks: vec![0]
            }
        );
        assert!(compositor.read(|tree| tree.can_defer_texture_upload(aid)));
        let before_frame = stats();
        let before_begins = observed.begins.get();
        b.command(Command::Commit(Frame::full(tag, visible)), &server, output);
        quiesce(&outputs);
        assert_eq!(pixels(), [argb(visible); 2]);
        assert!(observed.begins.get() > before_begins);
        let after_frame = stats();
        assert!(
            after_frame.kms_commits > before_frame.kms_commits
                && after_frame.unique_completions > before_frame.unique_completions
        );
        assert_eq!(
            uploads().copied_storage_transactions_accepted,
            baseline + u64::from(tag)
        );
        assert_eq!(uploads().pending, 1);
        assert_eq!(
            poll(&b),
            Receipts {
                releases: (0..=tag).collect(),
                callbacks: (0..=tag).collect()
            }
        );
        assert_eq!(
            poll(&a),
            Receipts {
                releases: (0..tag).collect(),
                callbacks: vec![0]
            }
        );
        compositor.read(|tree| {
            assert!(!tree.effectively_visible(aid));
            assert_eq!(
                tree.surface(aid).unwrap().committed_frame_callback_count(),
                tag as usize
            );
            assert_eq!(
                tree.surface(aid).unwrap().in_flight_frame_callback_count(),
                0
            );
        });
    }
    assert!(uploads().deferral_decisions > 0);

    let before_reveal = uploads();
    let old_frames = observed.pixels.borrow().len();
    let before_frame = stats();
    // Actual nonanimated desk activation is the sole reveal trigger. A has
    // no new attach, damage, callback request or manually scheduled frame.
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_a, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    assert_eq!(wm.desks().active_desk().id(), desk_a.id());
    assert!(!wa.is_desk_hidden());
    assert!(wb.is_desk_hidden());
    assert!(
        compositor.read(|tree| tree.effectively_visible(aid) && !tree.effectively_visible(bid))
    );
    quiesce(&outputs);
    let frames = observed.pixels.borrow();
    assert!(
        frames.len() > old_frames,
        "desk change must execute real native rendering"
    );
    assert_eq!(
        frames[old_frames],
        [argb(GREEN), argb(YELLOW)],
        "first revealed frame needs the latest whole backing, not stale red outside the patch"
    );
    assert_eq!(*frames.last().unwrap(), [argb(GREEN), argb(YELLOW)]);
    drop(frames);
    let after_frame = stats();
    assert!(
        after_frame.kms_commits > before_frame.kms_commits
            && after_frame.unique_completions > before_frame.unique_completions
    );
    assert_eq!(
        uploads().copied_storage_transactions_accepted,
        before_reveal.copied_storage_transactions_accepted + 1
    );
    assert_eq!(uploads().pending, 0);
    let expected = Receipts {
        releases: (0..=3).collect(),
        callbacks: (0..=3).collect(),
    };
    assert_eq!(poll(&a), expected);
    assert_eq!(poll(&b), expected);
    compositor.read(|tree| {
        assert_eq!(
            tree.surface(aid).unwrap().committed_frame_callback_count(),
            0
        );
        assert_eq!(
            tree.surface(aid).unwrap().in_flight_frame_callback_count(),
            0
        );
    });
    let settled = uploads();
    quiesce(&outputs);
    assert_eq!(poll(&a), expected);
    assert_eq!(poll(&b), expected);
    assert_eq!(
        uploads(),
        settled,
        "quiet follow-up performs no duplicate upload"
    );
    for peer in [a, b] {
        peer.command(Command::Stop, &server, output);
        peer.join.join().unwrap();
    }
    quiesce(&outputs);
}
