//! Observe real XDG/SHM client storage across ordinary and animated WM desk switches.
//! The native output uses actual software EGL and recording KMS, not scanout.
use super::{
    EglTarget, NativeRuntimeFixture, Observation, Reason, SIZE, dispatch_recorded_outputs,
    no_color_config, quiesce,
};
use lawn_compositor::{
    backend::drm::scene_output_host::{SceneDrawCallbacks, SceneDrawSettings},
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputView},
        output_scale::OutputScale,
        sub_surface::SurfaceId,
    },
    core::{main_loop::MainLoop, shell_desks_runtime::ShellDesksRuntime},
    decoration::decoration_theme::Theme,
    display::{
        display_manager::DisplayManager,
        native_scene_output::{SceneOutputBinding, SceneOutputContext},
        output_frame_binding::FrameTokens,
    },
    input::seat::Seat,
    render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    },
    scene::{desk_switch_node::DeskSwitchNode, scene::Scene},
    wayland::{
        protocols::{
            ProtocolState, wl_compositor::create_compositor_global, wl_shm::create_shm_global,
            xdg_shell::create_xdg_shell_global,
        },
        server::Server,
    },
    wm::{
        desks::{DesksCreationRemovalSource, DesksSwitchSource},
        window::Window,
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    cell::{Cell, RefCell},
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
        Self::start_scaled(server, title, initial, 1, patch_rect())
    }

    fn start_scaled(
        server: &Rc<Server<ProtocolState>>,
        title: &'static str,
        initial: Bgra,
        buffer_scale: i32,
        physical_patch: Rect,
    ) -> Self {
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
            // Preserve the original 1× protocol workload; for the scaled
            // case buffer_scale is applied with the first real attachment.
            if buffer_scale != 1 {
                surface.set_buffer_scale(buffer_scale);
            }
            let mut buffers = Vec::new();
            let mut commit = |frame: Frame| {
                let mut pixels = frame.background.repeat((SIDE * SIDE) as usize);
                if let Some(pixel) = frame.patch {
                    for y in physical_patch.y()..physical_patch.y() + physical_patch.height() {
                        for x in physical_patch.x()..physical_patch.x() + physical_patch.width() {
                            let offset = ((y * SIDE + x) * 4) as usize;
                            pixels[offset..offset + 4].copy_from_slice(&pixel);
                        }
                    }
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

struct WorkspaceFixture<const N: usize> {
    scene: Rc<Scene>,
    compositor: SurfaceDispatcher,
    wm: Rc<WindowManager>,
    server: Rc<Server<ProtocolState>>,
    outputs: [NativeRuntimeFixture; 1],
    observed: Rc<Observation<N>>,
    _binding: SceneOutputBinding,
}

fn workspace_fixture<const N: usize>(
    model: Output,
    samples: [(i32, i32); N],
) -> WorkspaceFixture<N> {
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(model.logical_size());
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(
        compositor.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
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
    let observed = Rc::new(Observation::<N>::default());
    let (output, binding) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |driver, event_loop| {
            let bound = SceneOutputBinding::new(
                driver.without_plane_promotion(),
                EglTarget {
                    context: context.clone(),
                    target: Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
                    )),
                    observed: observed.clone(),
                    samples,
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
    WorkspaceFixture {
        scene,
        compositor,
        wm,
        server,
        outputs,
        observed,
        _binding: binding,
    }
}

fn place(compositor: &SurfaceDispatcher, window: &Rc<Window>, bounds: Rect) -> SurfaceId {
    let surface = window.root_surface().unwrap();
    compositor
        .mutate(|tree| {
            window.set_decorated(tree, false);
            window.set_bounds(tree, bounds);
            assert_eq!(window.content_bounds(), bounds);
            assert_eq!(tree.surface(surface).unwrap().content_size(), bounds.size());
            assert_eq!(
                tree.surface_node(surface)
                    .unwrap()
                    .with(|n| n.absolute_geometry()),
                Some(bounds)
            );
        })
        .unwrap();
    surface
}

#[test]
fn native_workspace_reveal_copies_latest_deferred_shm_and_delivers_callbacks() {
    let WorkspaceFixture {
        compositor,
        wm,
        server,
        outputs,
        observed,
        _binding,
        ..
    } = workspace_fixture(
        Output {
            name: "workspace-reveal".into(),
            display_id: "workspace-reveal".into(),
            pixel_size: SIZE,
            ..Default::default()
        },
        [(16, 18), (19, 17)], // outside, inside the one-pixel patch
    );
    let output = &outputs[0];
    let desk_a = wm.desks().active_desk();
    let find = |title| {
        wm.windows()
            .into_iter()
            .find(|w| w.title() == title)
            .expect("mapped real XDG window")
    };
    let place = |window: &Rc<Window>| place(&compositor, window, bounds());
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

#[test]
fn native_workspace_reveal_coalesces_two_scaled_hidden_clients_independently() {
    const CYAN: Bgra = [255, 255, 0, 255];
    const MAGENTA: Bgra = [255, 0, 255, 255];
    const WHITE: Bgra = [255, 255, 255, 255];
    const BLACK: Bgra = [0, 0, 0, 255];
    const SCALE: i32 = 2;
    let model = Output {
        name: "workspace-reveal-2x".into(),
        display_id: "workspace-reveal-2x".into(),
        pixel_size: SIZE,
        scale: OutputScale::from_numerator(240).unwrap(),
        render_scale: 2.0,
        ..Default::default()
    };
    let viewport = Rect::new(0, 0, 32, 24);
    assert_eq!(model.logical_bounds(), viewport);
    assert_eq!(model.pixel_size, Size::new(64, 48));
    // Each independent 16×16 physical SHM buffer is 8×8 logical at
    // wl_surface.buffer_scale=2. DamageBuffer remains in physical units:
    // [6,10)² buffer pixels is [3,5)² logical, well inside each window.
    let left = Rect::new(2, 3, 8, 8);
    let right = Rect::new(18, 3, 8, 8);
    let physical_patch = Rect::new(6, 6, 4, 4);
    assert!(!left.intersects(right));
    let WorkspaceFixture {
        compositor,
        wm,
        server,
        outputs,
        observed,
        _binding,
        ..
    } = workspace_fixture(
        model,
        // Per window, local physical (4,8) outside and (7,7) inside
        // the patch, clear of the painted rounded-corner highlight.
        // Device positions include the independently placed logical origin.
        [(8, 14), (11, 13), (40, 14), (43, 13)],
    );
    let output = &outputs[0];
    let desk_a = wm.desks().active_desk();
    let find = |title| {
        wm.windows()
            .into_iter()
            .find(|w| w.title() == title)
            .expect("mapped real XDG window")
    };
    let pixels = || *observed.pixels.borrow().last().unwrap();
    let uploads = || compositor.read(|tree| tree.texture_upload_work());
    let stats = || output.runtime.inspect(|d| d.statistics()).unwrap();
    let poll = |peer: &Peer| peer.command(Command::Poll, &server, output);
    let check_mapping = |surface| {
        compositor.read(|tree| {
            let surface = tree.surface(surface).unwrap();
            assert_eq!(surface.mapping().buffer_scale, SCALE);
            assert_eq!(surface.buffer_size(), Size::new(SIDE, SIDE));
            assert_eq!(
                surface.content_size(),
                Size::new(SIDE / SCALE, SIDE / SCALE)
            );
        });
    };
    let initial_receipts = Receipts {
        releases: vec![0],
        callbacks: vec![0],
    };

    // Both eventual hidden windows really map, render and release their
    // initial SHM buffers on the same desk, with distinct physical samples.
    let hidden = [
        ("scaled hidden A", RED, left),
        ("scaled hidden C", BLUE, right),
    ]
    .map(|(title, color, bounds)| {
        let peer = Peer::start_scaled(&server, title, color, SCALE, physical_patch);
        peer.receive(&server, output);
        let window = find(title);
        let surface = place(&compositor, &window, bounds);
        check_mapping(surface);
        assert_eq!(wm.desks().desk_of(&window).unwrap().id(), desk_a.id());
        assert!(compositor.read(|tree| tree.effectively_visible(surface)));
        quiesce(&outputs);
        assert_eq!(poll(&peer), initial_receipts);
        (peer, window, surface)
    });
    assert_eq!(pixels(), [argb(RED), argb(RED), argb(BLUE), argb(BLUE)]);

    let desk_b = wm
        .desks()
        .new_desk(DesksCreationRemovalSource::Keyboard, "scaled visible B")
        .unwrap();
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_b, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    assert_eq!(wm.desks().active_desk().id(), desk_b.id());
    for (_, window, surface) in &hidden {
        assert!(window.is_desk_hidden());
        assert!(!compositor.read(|tree| tree.effectively_visible(*surface)));
    }
    // A third, independent real client on the active desk overlaps the
    // left probe pair only (the hidden clients are on another desk).
    let b = Peer::start_scaled(&server, "scaled visible B", WHITE, SCALE, physical_patch);
    b.receive(&server, output);
    let wb = find("scaled visible B");
    let bid = place(&compositor, &wb, left);
    check_mapping(bid);
    assert_eq!(wm.desks().desk_of(&wb).unwrap().id(), desk_b.id());
    assert!(compositor.read(|tree| tree.effectively_visible(bid)));
    quiesce(&outputs);
    assert_eq!(poll(&b), initial_receipts);
    // The default Scene clear is opaque black; neither stale hidden C
    // sample may survive the actual desk switch.
    assert_eq!(
        pixels(),
        [argb(WHITE), argb(WHITE), argb(BLACK), argb(BLACK)]
    );
    let baseline = uploads();
    assert_eq!(baseline.pending, 0);

    let patch = |tag, background, color| Frame {
        tag,
        background,
        patch: Some(color),
        damage: physical_patch,
    };
    let hidden_updates = [
        [Frame::full(1, GREEN), Frame::full(1, CYAN)],
        [patch(2, GREEN, RED), patch(2, CYAN, MAGENTA)],
        [patch(3, GREEN, YELLOW), patch(3, CYAN, RED)],
    ];
    // Independently exercise correct 2× partial damage on the visible
    // client as well, instead of only observing hidden full-copy debt.
    let visible_updates = [
        Frame::full(1, RED),
        patch(2, RED, MAGENTA),
        patch(3, RED, WHITE),
    ];
    let assert_deferred = |peer: &Peer, surface: SurfaceId, tag: u32| {
        assert_eq!(
            poll(peer),
            Receipts {
                releases: (0..tag).collect(),
                callbacks: vec![0],
            }
        );
        compositor.read(|tree| {
            assert!(tree.can_defer_texture_upload(surface));
            assert!(!tree.effectively_visible(surface));
            assert_eq!(
                tree.surface(surface)
                    .unwrap()
                    .committed_frame_callback_count(),
                tag as usize
            );
            assert_eq!(
                tree.surface(surface)
                    .unwrap()
                    .in_flight_frame_callback_count(),
                0
            );
        });
    };
    for (frames, visible) in hidden_updates.into_iter().zip(visible_updates) {
        let tag = frames[0].tag;
        assert_eq!(visible.tag, tag);
        let before = uploads();
        for (index, ((peer, _, surface), frame)) in hidden.iter().zip(frames).enumerate() {
            assert_eq!(frame.tag, tag);
            peer.command(Command::Commit(frame), &server, output);
            check_mapping(*surface);
            quiesce(&outputs);
            let deferred = uploads();
            assert_eq!(
                deferred.copied_storage_transactions_accepted,
                before.copied_storage_transactions_accepted
            );
            // At most one pending storage transaction per hidden surface,
            // independently coalesced across each client's further attaches.
            assert_eq!(deferred.pending, if tag == 1 { index + 1 } else { 2 });
            assert_deferred(peer, *surface, tag);
        }
        // Every visible buffer is a positive control: normal rendering,
        // actual matching recording-KMS completion, exactly one accepted
        // upload and delivery of that client's own callbacks/releases.
        let before_frame = stats();
        let before_begins = observed.begins.get();
        b.command(Command::Commit(visible), &server, output);
        check_mapping(bid);
        quiesce(&outputs);
        assert_eq!(
            pixels(),
            [
                argb(visible.background),
                argb(visible.patch.unwrap_or(visible.background)),
                argb(BLACK),
                argb(BLACK),
            ],
        );
        assert!(observed.begins.get() > before_begins);
        let after_frame = stats();
        assert!(
            after_frame.kms_commits > before_frame.kms_commits
                && after_frame.unique_completions > before_frame.unique_completions
        );
        assert_eq!(
            uploads().copied_storage_transactions_accepted,
            baseline.copied_storage_transactions_accepted + u64::from(tag)
        );
        assert_eq!(uploads().pending, 2);
        assert_eq!(
            poll(&b),
            Receipts {
                releases: (0..=tag).collect(),
                callbacks: (0..=tag).collect(),
            }
        );
        for (peer, _, surface) in &hidden {
            assert_deferred(peer, *surface, tag);
        }
    }
    assert!(uploads().deferral_decisions > baseline.deferral_decisions);

    let before_reveal = uploads();
    let old_frames = observed.pixels.borrow().len();
    let before_frame = stats();
    // Only the real nonanimated WM desk switch can reveal the two latest
    // backings; no new hidden-client commit or manually forced repaint.
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_a, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    assert_eq!(wm.desks().active_desk().id(), desk_a.id());
    assert!(wb.is_desk_hidden());
    assert!(!compositor.read(|tree| tree.effectively_visible(bid)));
    for (_, window, surface) in &hidden {
        assert!(!window.is_desk_hidden());
        assert!(compositor.read(|tree| tree.effectively_visible(*surface)));
    }
    quiesce(&outputs);
    let expected_pixels = [argb(GREEN), argb(YELLOW), argb(CYAN), argb(RED)];
    let frames = observed.pixels.borrow();
    assert!(frames.len() > old_frames);
    assert_eq!(
        frames[old_frames], expected_pixels,
        "first revealed 2× frame must copy both latest independent whole backings"
    );
    assert_eq!(*frames.last().unwrap(), expected_pixels);
    drop(frames);
    let after_frame = stats();
    assert!(
        after_frame.kms_commits > before_frame.kms_commits
            && after_frame.unique_completions > before_frame.unique_completions
    );
    assert_eq!(
        uploads().copied_storage_transactions_accepted,
        before_reveal.copied_storage_transactions_accepted + 2
    );
    assert_eq!(uploads().pending, 0);
    let expected = Receipts {
        releases: (0..=3).collect(),
        callbacks: (0..=3).collect(),
    };
    for (peer, _, surface) in &hidden {
        assert_eq!(poll(peer), expected);
        compositor.read(|tree| {
            assert_eq!(
                tree.surface(*surface)
                    .unwrap()
                    .committed_frame_callback_count(),
                0
            );
            assert_eq!(
                tree.surface(*surface)
                    .unwrap()
                    .in_flight_frame_callback_count(),
                0
            );
        });
    }
    assert_eq!(poll(&b), expected);
    // Verify actual native rendering used the 2× output context rather
    // than merely requesting a scale in the test model.
    assert!(observed.contexts.borrow().iter().all(|context| {
        context.output_id == "workspace-reveal-2x"
            && context.logical_viewport == viewport
            && context.native_target_size == SIZE
            && context.scale == 2.0
    }));
    let settled = uploads();
    quiesce(&outputs);
    for (peer, _, _) in &hidden {
        assert_eq!(poll(peer), expected);
    }
    assert_eq!(poll(&b), expected);
    assert_eq!(
        uploads(),
        settled,
        "quiet follow-up performs no duplicate upload"
    );

    for peer in hidden.into_iter().map(|(peer, _, _)| peer).chain([b]) {
        peer.command(Command::Stop, &server, output);
        peer.join.join().unwrap();
    }
    quiesce(&outputs);
}

#[test]
fn native_animated_workspace_reveal_keeps_latest_snapshot_then_live_content() {
    const MAGENTA: Bgra = [255, 0, 255, 255];
    let model = Output {
        name: "workspace-reveal-animation".into(),
        display_id: "workspace-reveal-animation".into(),
        pixel_size: SIZE,
        ..Default::default()
    };
    let output_name = model.name.clone();
    let WorkspaceFixture {
        scene,
        compositor,
        wm,
        server,
        outputs,
        observed,
        _binding,
    } = workspace_fixture(model, [(16, 18), (19, 17)]);
    let output = &outputs[0];
    // Exactly the production desk-overlay owner and all-purpose visibility
    // predicate. The ordinary fixtures above remain nonanimated.
    let theme = Rc::new(Theme::default());
    let overlays = ShellDesksRuntime::attach(&wm, &scene.root().reference(), &theme).unwrap();
    compositor
        .mutate(|tree| tree.set_extra_visibility(Some(overlays.visibility_predicate())))
        .unwrap();
    quiesce(&outputs);
    let desk_a = wm.desks().active_desk();
    let target_index = wm.desks().desk_index(&desk_a);
    let find = |title| {
        wm.windows()
            .into_iter()
            .find(|w| w.title() == title)
            .expect("mapped real XDG window")
    };
    let pixels = || *observed.pixels.borrow().last().unwrap();
    let uploads = || compositor.read(|tree| tree.texture_upload_work());
    let stats = || output.runtime.inspect(|d| d.statistics()).unwrap();
    let poll = |peer: &Peer| peer.command(Command::Poll, &server, output);
    let initial = Receipts {
        releases: vec![0],
        callbacks: vec![0],
    };
    let a = Peer::start(&server, "animated hidden A", RED);
    a.receive(&server, output);
    let wa = find("animated hidden A");
    let aid = place(&compositor, &wa, bounds());
    quiesce(&outputs);
    assert_eq!(pixels(), [argb(RED); 2]);
    assert_eq!(poll(&a), initial);
    assert_eq!(wm.desks().desk_of(&wa).unwrap().id(), desk_a.id());

    // First reach B without an animation and settle both initial client buffers.
    let desk_b = wm
        .desks()
        .new_desk(DesksCreationRemovalSource::Keyboard, "animated visible B")
        .unwrap();
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_b, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    let b = Peer::start(&server, "animated visible B", BLUE);
    b.receive(&server, output);
    let wb = find("animated visible B");
    let bid = place(&compositor, &wb, bounds());
    quiesce(&outputs);
    assert_eq!(pixels(), [argb(BLUE); 2]);
    assert_eq!(poll(&b), initial);
    assert_eq!(wm.desks().desk_of(&wb).unwrap().id(), desk_b.id());
    assert_eq!(wm.desks().active_desk().id(), desk_b.id());
    assert!(
        compositor.read(|tree| { !tree.effectively_visible(aid) && tree.effectively_visible(bid) })
    );
    assert!(wm.desks().animation().is_none());
    assert_eq!(uploads().pending, 0);
    let baseline = uploads().copied_storage_transactions_accepted;

    // The public injected outgoing capture callback is the available
    // integration-test seam. It calls the genuine native capture owner on
    // B's already-uploaded texture and paints the supplied covered content.
    // No nested tree borrow or manual texture upload: the private
    // CaptureRuntime multi-head/policy gates are not qualified here.
    let shots = Rc::new(Cell::new(0));
    let paints = Rc::new(Cell::new(0));
    let capture_runtime = output.runtime.downgrade();
    let shot_count = shots.clone();
    let paint_count = paints.clone();
    wm.desks().set_screenshotter(Some(Rc::new(move |paint| {
        let texture = capture_runtime
            .upgrade()
            .unwrap()
            .capture_transition(&mut |renderer| {
                assert_eq!(renderer.state().output_context().output_id, output_name);
                assert_eq!(
                    renderer.state().output_context().logical_viewport,
                    Rect::from(SIZE)
                );
                paint_count.set(paint_count.get() + 1);
                paint(renderer);
            })
            .unwrap()
            .expect("actual outgoing native EGL capture");
        assert_eq!(texture.size(), SIZE);
        shot_count.set(shot_count.get() + 1);
        [(output_name.clone(), Some(texture))].into_iter().collect()
    })));

    #[derive(Clone, Copy, Debug)]
    struct Phase {
        active: bool,
        taken: bool,
        animating: bool,
        tracking: bool,
        desk: i32,
    }
    let phase_of = |switch: &lawn_compositor::scene::node::NodeRef| {
        switch
            .with(|node| {
                let switch = node.behavior::<DeskSwitchNode>().unwrap();
                Phase {
                    active: switch.is_active(),
                    taken: switch.ending_screenshot_taken(),
                    animating: switch.is_animating(),
                    tracking: switch.is_tracking(),
                    desk: switch.most_visible_desk(),
                }
            })
            .unwrap()
    };
    let phases = Rc::new(RefCell::new(Vec::new()));
    let phase_log = phases.clone();
    let switch_node = overlays.switch.clone();
    // Passive read-only state sampled immediately after an actual successful
    // pbuffer frame. Never inspect or mutate the hierarchy from the renderer.
    observed.after_frame.replace(Some(Rc::new(move |index| {
        phase_log.borrow_mut().push((index, phase_of(&switch_node)));
    })));

    // Exercise both native snapshots once, before either client has new damage.
    // With an empty Mesa shader cache the first EGL capture can exceed the real
    // screenshot timeout. Warm-up must still capture and settle cleanly, but
    // only the *second* transition below qualifies animated reveal correctness.
    // No extra client commit, forced wake, synthetic tick or timeout change.
    let warm_first = observed.pixels.borrow().len();
    let warm_stats = stats();
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_a, DesksSwitchSource::DeskSwitchShortcut)
        })
        .unwrap();
    assert_eq!(
        wm.desks().animation().unwrap().ending_desk_index(),
        target_index
    );
    let until = Instant::now() + Duration::from_secs(5);
    while wm.desks().animation().is_some() || phase_of(&overlays.switch).active {
        dispatch_recorded_outputs(&outputs);
        assert!(
            Instant::now() < until,
            "initial native capture did not settle"
        );
        thread::sleep(Duration::from_millis(1));
    }
    quiesce(&outputs);
    {
        let samples = phases.borrow();
        let (index, captured) = samples
            .first()
            .copied()
            .expect("first native warm-up frame");
        assert_eq!(index, warm_first);
        assert!(
            captured.active && captured.taken,
            "expected genuine target capture"
        );
        assert_eq!(observed.pixels.borrow()[index], [argb(BLUE); 2]);
        assert!(!samples.last().unwrap().1.active);
    }
    assert_eq!((shots.get(), paints.get()), (1, 1));
    assert_eq!(wm.desks().active_desk().id(), desk_a.id());
    assert_eq!(pixels(), [argb(RED); 2], "clean target live after warm-up");
    assert!(stats().kms_commits > warm_stats.kms_commits);
    assert!(stats().unique_completions > warm_stats.unique_completions);
    assert_eq!(uploads().pending, 0);
    assert_eq!(uploads().copied_storage_transactions_accepted, baseline);
    assert_eq!(poll(&a), initial);
    assert_eq!(poll(&b), initial);

    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_b, DesksSwitchSource::DeskRestored)
        })
        .unwrap();
    quiesce(&outputs);
    assert_eq!(wm.desks().active_desk().id(), desk_b.id());
    assert!(wm.desks().animation().is_none() && !phase_of(&overlays.switch).active);
    assert!(
        compositor.read(|tree| !tree.effectively_visible(aid) && tree.effectively_visible(bid))
    );
    assert_eq!(
        pixels(),
        [argb(BLUE); 2],
        "clean outgoing live after restore"
    );
    assert_eq!((shots.get(), paints.get()), (1, 1));
    assert_eq!(uploads().pending, 0);
    assert_eq!(uploads().copied_storage_transactions_accepted, baseline);
    assert_eq!(poll(&a), initial);
    assert_eq!(poll(&b), initial);

    // Legal damage: first change the entire hidden backing, then its one
    // pixel. Both updates must wait for reveal; the latest backing retains
    // the new green outside the last physical damage rectangle.
    for frame in [
        Frame::full(1, GREEN),
        Frame {
            tag: 2,
            background: GREEN,
            patch: Some(YELLOW),
            damage: patch_rect(),
        },
    ] {
        a.command(Command::Commit(frame), &server, output);
        quiesce(&outputs);
        assert_eq!(uploads().copied_storage_transactions_accepted, baseline);
        assert_eq!(uploads().pending, 1);
        assert_eq!(
            poll(&a),
            Receipts {
                releases: (0..frame.tag).collect(),
                callbacks: vec![0],
            }
        );
        compositor.read(|tree| {
            assert!(tree.can_defer_texture_upload(aid));
            assert_eq!(
                tree.surface(aid).unwrap().committed_frame_callback_count(),
                frame.tag as usize
            );
            assert_eq!(
                tree.surface(aid).unwrap().in_flight_frame_callback_count(),
                0
            );
        });
    }
    // B is an independent positive control and the actual outgoing
    // snapshot. Its fresh storage is fully accepted before the shortcut.
    let before_b = stats();
    b.command(Command::Commit(Frame::full(1, MAGENTA)), &server, output);
    quiesce(&outputs);
    assert_eq!(pixels(), [argb(MAGENTA); 2]);
    assert_eq!(
        poll(&b),
        Receipts {
            releases: vec![0, 1],
            callbacks: vec![0, 1],
        }
    );
    assert_eq!(
        poll(&a),
        Receipts {
            releases: vec![0, 1],
            callbacks: vec![0],
        }
    );
    assert_eq!(uploads().copied_storage_transactions_accepted, baseline + 1);
    assert_eq!(uploads().pending, 1);
    assert!(stats().unique_completions > before_b.unique_completions);

    // Only the measured transition may satisfy the strict phase/pixel assertions.
    phases.borrow_mut().clear();
    let before_reveal = uploads();
    let before_frame = stats();
    let before_begins = observed.begins.get();
    let old_frames = observed.pixels.borrow().len();
    compositor
        .mutate(|tree| {
            wm.desks()
                .activate_desk(tree, &desk_a, DesksSwitchSource::DeskSwitchShortcut)
        })
        .unwrap();
    // Real DeskAnimation prepares the target behind the retained outgoing
    // strip without drawing, uploading target storage, or issuing KMS yet.
    assert_eq!(wm.desks().active_desk().id(), desk_a.id());
    assert_eq!(
        wm.desks().animation().unwrap().ending_desk_index(),
        target_index
    );
    let launched = phase_of(&overlays.switch);
    assert!(launched.active && !launched.taken && !launched.animating);
    compositor.read(|tree| {
        assert!(tree.effectively_visible(aid) && !tree.effectively_visible(bid));
        // The synchronous outgoing snapshot did not advance either target
        // callback: only the subsequent ordinary native draw may do so.
        assert_eq!(
            tree.surface(aid).unwrap().committed_frame_callback_count(),
            2
        );
        assert_eq!(
            tree.surface(aid).unwrap().in_flight_frame_callback_count(),
            0
        );
    });
    assert_eq!(shots.get(), 2);
    assert_eq!(paints.get(), 2);
    assert_eq!(observed.begins.get(), before_begins);
    assert_eq!(observed.pixels.borrow().len(), old_frames);
    assert_eq!(stats().kms_commits, before_frame.kms_commits);
    assert_eq!(stats().unique_completions, before_frame.unique_completions);
    assert_eq!(uploads().pending, 1);
    assert_eq!(
        uploads().copied_storage_transactions_accepted,
        before_reveal.copied_storage_transactions_accepted
    );

    // Only the native frame clock and actual posted animation callbacks
    // advance the live desk switch. Retire matching recording KMS cookies
    // as in the ordinary tests; no new client commit, forced repaint,
    // synthetic animation-clock advance or finish_now.
    let until = Instant::now() + Duration::from_secs(5);
    let mut observed_capture = false;
    loop {
        dispatch_recorded_outputs(&outputs);
        if !observed_capture
            && phases
                .borrow()
                .iter()
                .any(|(_, phase)| phase.active && phase.taken)
        {
            observed_capture = true;
            // The normal renderer's texture preparation must accept the
            // latest deferred backing before DeskSwitchNode's target shot.
            assert_eq!(
                uploads().copied_storage_transactions_accepted,
                before_reveal.copied_storage_transactions_accepted + 1
            );
            assert_eq!(uploads().pending, 0);
        }
        if wm.desks().animation().is_none() && !phase_of(&overlays.switch).active {
            break;
        }
        assert!(
            Instant::now() < until,
            "real native desk animation did not settle"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        observed_capture,
        "normal native frame must take the target shot"
    );
    quiesce(&outputs);
    let phases = phases.borrow();
    let frames = observed.pixels.borrow();
    let (first_index, first) = phases
        .first()
        .copied()
        .expect("actual first animation frame");
    assert_eq!(first_index, old_frames);
    assert!(first.active && first.taken && !first.animating && !first.tracking);
    assert_eq!(
        frames[first_index],
        [argb(MAGENTA); 2],
        "retained outgoing snapshot covers the activated live desk before motion"
    );
    let moving = phases
        .iter()
        .position(|(_, phase)| phase.active && phase.taken && phase.animating)
        .expect("actual animated native frame, not screenshot-timeout fallback");
    let first_live = phases
        .iter()
        .enumerate()
        .skip(moving + 1)
        .find(|(_, (_, phase))| !phase.active)
        .map(|(index, _)| index)
        .expect("actual first live native frame after animation");
    let (settled_index, settled) = phases[first_live - 1];
    assert!(settled.active && settled.taken && !settled.animating && !settled.tracking);
    assert_eq!(settled.desk, target_index);
    let expected = [argb(GREEN), argb(YELLOW)];
    // While still active the DeskSwitchNode's retained strip covers the
    // live workspace. At its settled position these probes are the actual
    // ending snapshot, not a later live repaint hiding a stale capture.
    assert_eq!(frames[settled_index], expected, "settled target snapshot");
    assert_eq!(
        frames[phases[first_live].0], expected,
        "first inactive live frame"
    );
    assert_eq!(*frames.last().unwrap(), expected);
    drop(frames);
    drop(phases);
    let after_frame = stats();
    assert!(
        after_frame.kms_commits > before_frame.kms_commits
            && after_frame.unique_completions > before_frame.unique_completions
    );
    assert!(wm.desks().animation().is_none());
    assert!(!wa.is_desk_hidden() && wb.is_desk_hidden());
    assert_eq!(
        uploads().copied_storage_transactions_accepted,
        before_reveal.copied_storage_transactions_accepted + 1
    );
    assert_eq!(uploads().pending, 0);
    // During the visible effect a frame callback can be delivered at Drawn;
    // no requirement that it waits for live reveal or physical presentation.
    let expected_a = Receipts {
        releases: vec![0, 1, 2],
        callbacks: vec![0, 1, 2],
    };
    let expected_b = Receipts {
        releases: vec![0, 1],
        callbacks: vec![0, 1],
    };
    assert_eq!(poll(&a), expected_a);
    assert_eq!(poll(&b), expected_b);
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
    let settled_work = uploads();
    quiesce(&outputs);
    assert_eq!(poll(&a), expected_a);
    assert_eq!(poll(&b), expected_b);
    assert_eq!(
        uploads(),
        settled_work,
        "no duplicate texture/callback debt after reveal"
    );
    assert_eq!(shots.get(), 2);
    assert_eq!(paints.get(), 2);

    observed.after_frame.replace(None);
    wm.desks().set_screenshotter(None);
    for peer in [a, b] {
        peer.command(Command::Stop, &server, output);
        peer.join.join().unwrap();
    }
    quiesce(&outputs);
}
