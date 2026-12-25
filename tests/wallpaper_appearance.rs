// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source Wallpaper::followAppearance/reloadAppearance/updateOutputs. No
// user settings, real session bus, or wallpaper changes are performed.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, RenderState, Renderer},
        texture::Texture,
    },
    scene::{
        overview_node::{OverviewNode, desk_bar::OverviewDeskBarNode},
        scene::Scene,
    },
    shell::wallpaper::wallpaper::{Background, Wallpaper},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::{
    base::{
        dbus::Connection,
        file::TemporaryDirectory,
        geometry::{Rect, Size},
    },
    ui::{
        appearance::{INTERFACE, PATH, SERVICE},
        geometry::Color as UiColor,
    },
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};
struct Fixture {
    main: MainLoop,
    scene: Scene,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    dir: TemporaryDirectory,
    wallpaper: Rc<Wallpaper>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let bounds = Rect::new(0, 0, 480, 320);
        scene.set_size(bounds.size());
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        let dir = TemporaryDirectory::new().unwrap();
        let services = dir.path().join("services.conf");
        std::fs::write(
            &services,
            "[Appearance]\nBackgroundType=1\nBackgroundColor=#123456\n",
        )
        .unwrap();
        let wallpaper = dispatcher
            .mutate(|t| {
                manager.set_output_bounds(t, bounds);
                Wallpaper::with_managed_settings(
                    t,
                    main.event_loop(),
                    manager.clone(),
                    dir.path().join("cache"),
                    services,
                    dir.path().join("managed"),
                    dir.path().join("wallpaper.conf"),
                )
            })
            .unwrap();
        Self {
            main,
            scene,
            dispatcher,
            manager,
            dir,
            wallpaper,
        }
    }
    #[track_caller]
    fn until(&self, p: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !p() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end, "isolated Appearance timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn flush(&self) {
        let end = Instant::now() + Duration::from_millis(35);
        while Instant::now() < end {
            self.main.event_loop().dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
#[derive(Default)]
struct ServiceState {
    owner: String,
    kind: i32,
    path: String,
    color: String,
    reads: usize,
}
type Shared = Arc<Mutex<ServiceState>>;
struct Daemon(Shared);
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Daemon {
    fn get_name_owner(&self, name: &str) -> zbus::fdo::Result<String> {
        assert_eq!(name, SERVICE);
        let owner = self.0.lock().unwrap().owner.clone();
        if owner.is_empty() {
            Err(zbus::fdo::Error::NameHasNoOwner(
                "fixture service absent".into(),
            ))
        } else {
            Ok(owner)
        }
    }
}
struct Appearance(Shared);
#[zbus::interface(name = "org.cutefish.Services.Appearance")]
impl Appearance {
    #[zbus(property, name = "backgroundType")]
    fn kind(&self) -> i32 {
        let mut s = self.0.lock().unwrap();
        s.reads += 1;
        s.kind
    }
    #[zbus(property, name = "wallpaper")]
    fn path(&self) -> String {
        self.0.lock().unwrap().path.clone()
    }
    #[zbus(property, name = "backgroundColor")]
    fn color(&self) -> String {
        self.0.lock().unwrap().color.clone()
    }
}
struct Peer {
    state: Shared,
    server: zbus::Connection,
    client: Connection,
}
impl Peer {
    fn new(available: bool) -> Self {
        let state = Shared::default();
        {
            let mut s = state.lock().unwrap();
            s.kind = 1;
            s.color = "#ABCDEF".into();
            if available {
                s.owner = "org.freedesktop.DBus".into();
            }
        }
        let (server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            // zbus treats org.freedesktop.DBus as a special unique name.
            // This single authenticated peer acts as both daemon and service.
            let mut builder = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name("org.freedesktop.DBus")
                .unwrap()
                .serve_at("/org/freedesktop/DBus", Daemon(state.clone()))
                .unwrap();
            if available {
                builder = builder.serve_at(PATH, Appearance(state.clone())).unwrap();
            }
            let server = builder.build().await.unwrap();
            let client = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.56")
                .unwrap()
                .build()
                .await
                .unwrap();
            (server, Connection::from_native(client))
        });
        Self {
            state,
            server,
            client,
        }
    }
    fn changed(&self, member: &str) {
        async_io::block_on(
            self.server
                .emit_signal(None::<&str>, PATH, INTERFACE, member, &()),
        )
        .unwrap();
    }
    fn color(&self, color: &str) {
        self.state.lock().unwrap().color = color.into();
        self.changed("backgroundColorChanged");
    }
    fn appear(&self) {
        async_io::block_on(
            self.server
                .object_server()
                .at(PATH, Appearance(self.state.clone())),
        )
        .unwrap();
        self.state.lock().unwrap().owner = "org.freedesktop.DBus".into();
        async_io::block_on(self.server.emit_signal(
            None::<&str>,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(SERVICE, "", "org.freedesktop.DBus"),
        ))
        .unwrap();
    }
    fn vanish(&self) {
        self.state.lock().unwrap().owner.clear();
        async_io::block_on(self.server.object_server().remove::<Appearance, _>(PATH)).unwrap();
        async_io::block_on(self.server.emit_signal(
            None::<&str>,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(SERVICE, "org.freedesktop.DBus", ""),
        ))
        .unwrap();
    }
}
#[test]
fn source_initial_appearance_before_first_frame_and_native_signals_reload() {
    let f = Fixture::new();
    let peer = Peer::new(true);
    f.wallpaper.follow_appearance(Some(peer.client.clone()));
    assert_eq!(f.wallpaper.background().color, UiColor::rgb(0xabcdef));
    assert_eq!(f.wallpaper.background().kind, 1);
    // Wait for NameOwnerChanged watcher initial read to install owner match.
    f.until(|| peer.state.lock().unwrap().reads >= 2);
    peer.color("#336699");
    f.until(|| f.wallpaper.background().color == UiColor::rgb(0x336699));
    // Framework forwards any of its changed properties through Appearance::changed.
    peer.state.lock().unwrap().color = "#669933".into();
    peer.changed("darkModeChanged");
    f.until(|| f.wallpaper.background().color == UiColor::rgb(0x669933));
    // Separate folder-images signal must not trigger a reload.
    f.flush();
    let reads = peer.state.lock().unwrap().reads;
    peer.changed("wallpaperFolderImagesChanged");
    f.flush();
    assert_eq!(peer.state.lock().unwrap().reads, reads);
    let path = f.dir.path().join("synthetic.png");
    {
        let mut s = peer.state.lock().unwrap();
        s.kind = 0;
        s.path = format!("file://{}", path.display());
    }
    // No real wallpaper file: synthetic path is used and safely fails decode.
    peer.changed("wallpaperChanged");
    f.until(|| f.wallpaper.selection().path == path);
    assert_eq!(f.wallpaper.selection().kind, 0);
    f.wallpaper.follow_appearance(None);
    peer.state.lock().unwrap().kind = 1;
    peer.color("#ff0000");
    f.flush();
    assert_eq!(f.wallpaper.selection().path, path);
}
#[test]
fn source_absent_service_reads_fixture_settings_and_restart_never_blanks_existing_background() {
    let f = Fixture::new();
    let peer = Peer::new(false);
    f.wallpaper.follow_appearance(Some(peer.client.clone()));
    f.until(|| f.wallpaper.background().color == UiColor::rgb(0x123456) && f.wallpaper.is_ready());
    peer.appear();
    f.until(|| f.wallpaper.background().color == UiColor::rgb(0xabcdef));
    peer.vanish();
    f.flush();
    assert_eq!(f.wallpaper.background().color, UiColor::rgb(0xabcdef));
    // Changes from the old owner after it vanished must not refresh/fallback.
    peer.state.lock().unwrap().color = "#AA7733".into();
    peer.changed("backgroundColorChanged");
    f.flush();
    assert_eq!(f.wallpaper.background().color, UiColor::rgb(0xabcdef));
    peer.appear();
    f.until(|| f.wallpaper.background().color == UiColor::rgb(0xaa7733));
}

#[derive(Default)]
struct Frame {
    state: RenderState,
    fills: Vec<Color>,
}
impl Renderer for Frame {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        Size::new(480, 320)
    }
    fn clear(&mut self, _: Color) {}
    fn fill_rect(&mut self, _: Rect, color: Color) {
        self.fills.push(color);
    }
    fn draw_texture(&mut self, _: &dyn Texture, _: Rect, _: f32) {}
    fn draw_texture_mapped(
        &mut self,
        _: &dyn Texture,
        _: Rect,
        _: f32,
        _: &lawn_toolkit::base::transform::AffineTransform,
    ) {
    }
}
#[test]
fn source_overview_wallpaper_nodes_follow_native_output_rebuild_and_drop() {
    let f = Fixture::new();
    let now = Rc::new(Cell::new(1000i64));
    let clock = now.clone();
    let overview = f
        .scene
        .root()
        .add_child(OverviewNode::create(Some(Box::new(move || clock.get()))))
        .unwrap();
    let bar = f
        .scene
        .root()
        .add_child(OverviewDeskBarNode::create(overview.clone()))
        .unwrap();
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_desk_overlays(t, vec![overview.clone(), bar.clone()])
        })
        .unwrap();
    f.manager
        .overview()
        .set_nodes(Some(overview.clone()), Some(bar));
    // Distinct synthetic solid colors let actual OverviewNode backdrop render
    // prove it uses the Wallpaper owner's native node, not simply the scene root.
    let red = Color {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    };
    let green = Color {
        r: 0.,
        g: 1.,
        b: 0.,
        a: 1.,
    };
    f.wallpaper.set_background(Background {
        kind: 1,
        path: Default::default(),
        color: UiColor::rgb(0xff0000),
    });
    let render_overview = |wanted: Color| {
        assert!(
            f.dispatcher
                .mutate(|t| f.manager.overview().enter(t))
                .unwrap()
        );
        let mut frame = Frame::default();
        frame.set_output_context(OutputRenderContext {
            output_id: "fixture".into(),
            logical_viewport: Rect::new(0, 0, 480, 320),
            native_target_size: Size::new(480, 320),
            scale: 1.,
            ..Default::default()
        });
        frame.state.frame_time = now.get() as f64 + 300.;
        overview.with(|n| n.render(&mut frame)).unwrap();
        f.dispatcher
            .mutate(|t| f.manager.overview().exit_immediately(t))
            .unwrap();
        frame.fills.iter().any(|c| {
            (wanted.r > 0. && c.r > 0.4 && c.g == 0. && c.b == 0.)
                || (wanted.g > 0. && c.g > 0.4 && c.r == 0. && c.b == 0.)
        })
    };
    assert!(render_overview(red));
    let old = f.wallpaper.node("").unwrap();
    let output = Output {
        name: "fixture-replacement".into(),
        pixel_size: Size::new(480, 320),
        logical_extent: Size::new(480, 320),
        ..Default::default()
    };
    f.dispatcher
        .mutate(|t| f.wallpaper.set_native_outputs(t, &[(output, true)]))
        .unwrap();
    assert!(old.with(|_| ()).is_none());
    f.wallpaper.set_background(Background {
        kind: 1,
        path: Default::default(),
        color: UiColor::rgb(0x00ff00),
    });
    assert!(render_overview(green));
    // Exit and drop wallpaper: its native node is removed and overview no
    // longer includes a retained old backdrop. Clone owner not needed here.
    let Fixture {
        wallpaper,
        manager,
        dispatcher,
        scene,
        main,
        dir,
    } = f;
    drop(wallpaper);
    assert!(dispatcher.mutate(|t| manager.overview().enter(t)).unwrap());
    let mut frame = Frame::default();
    frame.set_output_context(OutputRenderContext {
        output_id: "fixture".into(),
        logical_viewport: Rect::new(0, 0, 480, 320),
        native_target_size: Size::new(480, 320),
        scale: 1.,
        ..Default::default()
    });
    frame.state.frame_time = now.get() as f64 + 300.;
    overview.with(|n| n.render(&mut frame)).unwrap();
    assert!(
        !frame
            .fills
            .iter()
            .any(|c| c.g > 0.4 && c.r == 0. && c.b == 0.)
    );
    dispatcher
        .mutate(|t| manager.overview().exit_immediately(t))
        .unwrap();
    drop((scene, main, dir));
}
