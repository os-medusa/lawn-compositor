// SPDX-License-Identifier: BSD-3-Clause
//! Actual native scene ownership; no GPUI window, desktop daemon or ambient
//! settings service is created by these tests.
use lawn_compositor::{
    backend::headless::headless_backend::HeadlessBackend,
    compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
    core::{
        main_loop::MainLoop,
        wallpaper_runtime::{WallpaperDependencies, WallpaperRuntime},
    },
    decoration::decoration_theme::Theme,
    display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
    input::{input_manager::InputManager, seat::Seat},
    scene::{scene::Scene, wallpaper_node::WallpaperNode},
    session::{session_controller::SessionController, session_state::SessionState},
    shell::wallpaper::wallpaper::Background,
    wm::window_manager::{WindowInit, WindowManager},
};
use lawn_toolkit::{
    base::{
        geometry::{Point, Rect, Size},
        uuid::Uuid,
    },
    ui::geometry::Color,
};
use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("lawn-wallpaper-runtime-{}", Uuid::generate()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn native_wallpaper_follows_applied_outputs_and_invalidates_internal_desktop_sources() {
    let tmp = Temp::new();
    let services = tmp.0.join("services.conf");
    fs::write(
        &services,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#AAAAAA\n",
    )
    .unwrap();
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(3840, 1080));
    let tree = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let windows = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
    let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
    let display = Rc::new(DisplayManager::default());
    let session = SessionController::new(None, None, SessionState::Active);
    let theme = Rc::new(Theme::default());
    tree.mutate(|t| windows.set_display_manager(t, Some(&display)))
        .unwrap();
    let owner = WallpaperRuntime::attach(WallpaperDependencies {
        event_loop: main.event_loop(),
        compositor: tree.clone(),
        windows: windows.clone(),
        display: display.clone(),
        session: session.clone(),
        theme: theme.clone(),
        appearance_bus: None,
        cache_directory: tmp.0.join("cache"),
        services_settings: services,
        shell_settings: tmp.0.join("shell.conf"),
        managed_root: tmp.0.join("heic"),
        location_settings: tmp.0.join("wallpaper.conf"),
    })
    .unwrap();
    assert!(owner.wallpaper.nodes().is_empty());
    let backend = HeadlessBackend::new(tree.clone(), main.event_loop(), 2);
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    tree.mutate(|t| {
        windows.set_output_bounds(t, Rect::new(0, 0, 3840, 1080));
        assert!(initialize_virtual(
            &display,
            &mut models,
            "wallpaper-runtime-test",
            &[],
            t,
            &input
        ));
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if owner.wallpaper.is_ready() && owner.wallpaper.is_judged() {
            break;
        }
        main.event_loop().dispatch().unwrap();
        assert!(
            Instant::now() < deadline,
            "wallpaper settings did not become ready"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(owner.wallpaper.background().color, Color::rgb(0xaaaaaa));
    assert_eq!(owner.wallpaper.nodes().len(), 2);
    let a = owner.wallpaper.node("Cutefish-1").unwrap();
    let b = owner.wallpaper.node("Cutefish-2").unwrap();
    assert_eq!(a.with(|n| n.geometry()), Some(Rect::new(0, 0, 1920, 1080)));
    assert_eq!(
        b.with(|n| n.geometry()),
        Some(Rect::new(1920, 0, 1920, 1080))
    );
    // Source Wallpaper lowers its nodes behind actual window nodes.
    assert_eq!(scene.root().children().len(), 2);
    assert_eq!(
        a.with(|n| n.behavior::<WallpaperNode>().unwrap().gradient().is_some()),
        Some(true)
    );
    let (before_revision, before) = owner.panel_appearance("Cutefish-1").unwrap();
    assert!(before.wallpaper_valid && before.blur_allowed);
    assert!(
        owner
            .panel_appearance("Cutefish-2")
            .unwrap()
            .1
            .wallpaper_valid
    );
    let w = tree
        .mutate(|t| {
            let w = windows
                .create_window(
                    t,
                    None,
                    WindowInit {
                        requested_size: Size::new(400, 300),
                        output: Rect::new(0, 0, 1920, 1080),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, Rect::new(100, 100, 400, 300));
            w.maximize(t);
            w
        })
        .unwrap();
    assert_eq!(
        a.with(|n| n.behavior::<WallpaperNode>().unwrap().gradient().is_some()),
        Some(false)
    );
    let (max_revision, look) = owner.panel_appearance("Cutefish-1").unwrap();
    assert!(max_revision > before_revision && look.look.maximized && !look.blur_allowed);
    assert_eq!(look.look.fill, lawn_toolkit::ui::geometry::Color::rgb(0));
    assert!(
        !owner
            .panel_appearance("Cutefish-2")
            .unwrap()
            .1
            .look
            .maximized
    );
    tree.mutate(|t| w.restore(t)).unwrap();
    assert_eq!(
        a.with(|n| n.behavior::<WallpaperNode>().unwrap().gradient().is_some()),
        Some(true)
    );

    let source = tree
        .read(|t| owner.desktop_source(t, "Cutefish-2"))
        .unwrap();
    assert_eq!(source.bounds.get(), Rect::new(1920, 0, 1920, 1080));
    assert_eq!(source.rendered_on(), "Cutefish-2");
    assert!(source.active.get());
    session.set_sleeping(true);
    assert!(owner.panel_appearance_snapshot().1.is_empty());
    assert!(!source.active.get());
    assert!(source.node.borrow().is_none());
    assert!(
        tree.read(|t| owner.desktop_source(t, "Cutefish-2"))
            .is_none()
    );
    session.set_sleeping(false);
    let fresh = tree
        .read(|t| owner.desktop_source(t, "Cutefish-2"))
        .unwrap();
    assert!(!Rc::ptr_eq(&source, &fresh));
    let mut changed = display.applied().unwrap();
    changed.revision += 1;
    changed.logical_displays[1].bounds = Rect::new(1920, 0, 1280, 720);
    changed.logical_displays[1].work_area = changed.logical_displays[1].bounds;
    changed.logical_displays[1].scale = OutputScale::from_numerator(180).unwrap();
    assert!(display.install_applied(changed.clone(), None));
    assert_eq!(owner.wallpaper.node("Cutefish-2").unwrap(), b);
    assert_eq!(fresh.bounds.get(), Rect::new(1920, 0, 1280, 720));
    assert_eq!(fresh.scale.get(), 1.5);
    display.clear_applied(changed.topology_generation);
    assert!(owner.wallpaper.nodes().is_empty());
    assert!(!a.is_alive() && !b.is_alive() && !fresh.active.get());
    changed.revision += 1;
    assert!(display.install_applied(changed, None));
    assert_eq!(owner.wallpaper.nodes().len(), 2);
    let c = owner.wallpaper.node("Cutefish-1").unwrap();
    owner.shutdown();
    assert!(!c.is_alive());
    assert!(owner.wallpaper.nodes().is_empty());
    assert!(
        tree.read(|t| owner.desktop_source(t, "Cutefish-1"))
            .is_none()
    );
    owner.wallpaper.set_background(Background {
        kind: 1,
        color: Color::rgb(0xff0000),
        ..Default::default()
    });
    assert!(owner.wallpaper.nodes().is_empty());
}
