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

#[test]
fn native_wallpaper_runtime_retains_single_image_across_visual_overlay_recreation() {
    use lawn_compositor::{
        core::shell_layers::ShellLayers,
        render::{
            egl_context::EglContext,
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            gl_texture::{GlTexture, TextureCount},
            output_render_context::OutputRenderContext,
            renderer::{Color as RenderColor, Renderer},
            texture::PixelFormat,
        },
        scene::node_behavior::ColorNode,
        session::secure_container::SecureContainer,
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    use std::cell::RefCell;

    const SIZE: Size = Size::new(192, 160);
    const WALL: u32 = 0xff204060;
    const RED: u32 = 0xffff0000;
    const GREEN: u32 = 0xff00ff00;
    const BLUE: u32 = 0xff0000ff;
    const YELLOW: u32 = 0xffffff00;

    // All appearance input is supplied by this fixture; no user wallpaper,
    // ambient settings service, actual login, or authentication UI is used.
    let tmp = Temp::new();
    let path = tmp.0.join("synthetic-wallpaper.png");
    let mut image = Bitmap::new(SIZE.width, SIZE.height, Format::Argb32Premultiplied);
    image.fill(WALL);
    assert!(image.save_png(&path));
    drop(image);
    let services = tmp.0.join("services.conf");
    fs::write(
        &services,
        format!(
            "[Appearance]\nBackgroundType=0\nWallpaper={}\nBackgroundColor=#112233\n",
            path.to_str().unwrap()
        ),
    )
    .unwrap();

    let main = MainLoop::new().unwrap();
    let event_loop = main.event_loop();
    let scene = Scene::default();
    scene.set_size(SIZE);
    let layers = ShellLayers::new(&scene).unwrap();
    let tree = layers
        .surfaces
        .with(|node| SurfaceDispatcher::with_surface_container(event_loop.clone(), node))
        .unwrap();
    let seat = Seat::new();
    let windows = WindowManager::new(tree.clone(), event_loop.clone(), Some(seat.clone()));
    let input = InputManager::new(seat, tree.clone(), event_loop.clone());
    let display = Rc::new(DisplayManager::default());
    let theme = Rc::new(Theme::default());
    // The original protected visual subtree is used solely as a scene
    // overlay. The isolated controller remains Active throughout this test;
    // no lock, authorization, presentation or input gate is exercised.
    let secure =
        SecureContainer::with_settings(layers.secure.clone(), event_loop, services.clone());
    let session = SessionController::new(Some(secure.clone()), None, SessionState::Active);
    tree.mutate(|t| windows.set_display_manager(t, Some(&display)))
        .unwrap();
    let owner = WallpaperRuntime::attach(WallpaperDependencies {
        event_loop,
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

    let mut models = [Output {
        name: "wallpaper-continuity".into(),
        model: "wallpaper-continuity-fixture".into(),
        pixel_size: SIZE,
        physical_size_mm: Size::new(192, 160),
        refresh_milli_hz: 60_000,
        preferred: true,
        ..Default::default()
    }];
    tree.mutate(|t| {
        windows.set_output_bounds(t, Rect::from(SIZE));
        assert!(initialize_virtual(
            &display,
            &mut models,
            "wallpaper-continuity-test",
            &[],
            t,
            &input
        ));
    })
    .unwrap();
    let applied = display.applied().expect("applied synthetic display");
    assert_eq!(applied.logical_displays.len(), 1);
    let logical = &applied.logical_displays[0];
    assert_eq!(logical.bounds, Rect::from(SIZE));
    assert_eq!(logical.scale, OutputScale::default());
    assert_eq!(logical.destinations.len(), 1);
    let desktop_name = logical.wayland_name.clone();
    let secure_name = logical.destinations[0].value().to_owned();
    // The actual WallpaperRuntime has already installed its shared loader.
    // Configure the visual output geometry through the existing controller.
    session.set_display_configuration(&applied);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !(owner.wallpaper.is_ready()
        && owner.wallpaper.is_judged()
        && secure.is_wallpaper_ready())
    {
        main.event_loop().dispatch().unwrap();
        assert!(
            Instant::now() < deadline,
            "synthetic desktop and visual overlay are not ready"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let desktop = owner.wallpaper.node(&desktop_name).unwrap();
    let picture = desktop
        .with(|node| node.behavior::<WallpaperNode>().unwrap().picture())
        .flatten()
        .expect("actual desktop wallpaper picture");
    assert_eq!(picture.size(), SIZE);
    assert!(!picture.image().is_null(), "initial real decoded PNG");
    let check_shared_picture = || {
        assert_eq!(owner.wallpaper.node(&desktop_name).unwrap(), desktop);
        let current = desktop
            .with(|node| node.behavior::<WallpaperNode>().unwrap().picture())
            .flatten()
            .unwrap();
        assert!(Rc::ptr_eq(&picture, &current));
        let shared = secure
            .wallpaper_picture(&secure_name)
            .expect("existing shared loader, not the standalone wallpaper");
        assert!(Rc::ptr_eq(&picture, &shared));
        let cached = owner.wallpaper.cache().cached(&path, SIZE).unwrap();
        assert!(Rc::ptr_eq(&picture, &cached));
        assert_eq!(session.state(), SessionState::Active);
    };
    check_shared_picture();

    let color = |argb: u32| RenderColor {
        r: ((argb >> 16) & 0xff) as f32 / 255.,
        g: ((argb >> 8) & 0xff) as f32 / 255.,
        b: (argb & 0xff) as f32 / 255.,
        a: 1.,
    };
    tree.mutate(|_| {
        let node = ColorNode::create(color(RED), "synthetic ordinary foreground");
        node.set_geometry(Rect::new(64, 112, 32, 32));
        layers
            .surfaces
            .with(|parent| parent.add_child(node).unwrap())
            .unwrap();
    })
    .unwrap();
    let visual_overlay = secure.auth_container();
    let insert_marker = |argb| {
        tree.mutate(|_| {
            let marker = ColorNode::create(color(argb), "inert visual test marker");
            marker.set_geometry(Rect::new(16, 112, 16, 16));
            visual_overlay
                .with(|parent| parent.add_child(marker).unwrap())
                .unwrap()
        })
        .unwrap()
    };
    let mut marker = insert_marker(GREEN);
    let mut marker_color = GREEN;

    // Same renderer and EGL context for every full offscreen scene capture.
    // We measure pixels and retained live resource identity, not redraw,
    // physical presentation or animation throughput.
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(SIZE),
        native_target_size: SIZE,
        scale: 1.,
        output_id: desktop_name.clone(),
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let live_count = |label: &'static str| -> TextureCount {
        GlTexture::usage()
            .by_label
            .into_iter()
            .find(|(name, _)| *name == Some(label))
            .map_or_else(TextureCount::default, |(_, count)| count)
    };
    let before = live_count("wallpaper");
    let before_lock = live_count("lock wallpaper");
    let capture_pixels = |renderer: &mut EglRenderer| {
        let frame = renderer.capture_frame(|r| scene.render(r));
        assert_eq!(frame.size(), SIZE);
        // All probes are below the ordinary wallpaper's 96 logical px
        // gradient, including the opaque ordinary and visual marker patches.
        [
            frame.pixel(8, 144),
            frame.pixel(80, 128),
            frame.pixel(24, 120),
        ]
    };
    assert_eq!(capture_pixels(&mut renderer), [WALL, RED, WALL]);
    check_shared_picture();

    // A successful actual paint consumes the decoded CPU bitmap. Only after
    // that paint inspect the retained texture via its existing cache method:
    // this cannot manually create a new wallpaper texture from a null image.
    assert!(picture.image().is_null());
    let texture = picture
        .texture(&mut renderer)
        .expect("retained wallpaper texture");
    let gl = texture
        .downcast_ref::<GlTexture>()
        .expect("real GL texture");
    assert_eq!(texture.format(), PixelFormat::Bgrx8888);
    assert_eq!(texture.metadata().label.get(), Some("wallpaper"));
    assert_eq!(texture.size(), SIZE);
    assert!(Rc::ptr_eq(gl.context(), &context));
    let texture_name = gl.name();
    let retained = live_count("wallpaper");
    assert_eq!(retained.textures, before.textures + 1);
    assert!(retained.bytes > before.bytes);
    assert_eq!(live_count("lock wallpaper"), before_lock);

    let check_retained = |renderer: &mut EglRenderer| {
        check_shared_picture();
        assert!(picture.image().is_null());
        let current = picture
            .texture(renderer)
            .expect("same retained native texture");
        assert!(Rc::ptr_eq(&current, &texture));
        let gl = current.downcast_ref::<GlTexture>().unwrap();
        assert_eq!(gl.name(), texture_name);
        assert_eq!(current.format(), PixelFormat::Bgrx8888);
        assert_eq!(current.metadata().label.get(), Some("wallpaper"));
        assert_eq!(live_count("wallpaper"), retained);
        assert_eq!(live_count("lock wallpaper"), before_lock);
    };

    for replacement in [BLUE, YELLOW] {
        tree.mutate(|_| {
            secure.set_covered(true, false);
            secure.set_blocked(true);
        })
        .unwrap();
        assert_eq!(
            capture_pixels(&mut renderer),
            [WALL, WALL, marker_color],
            "ordinary patch covered by the same wallpaper, inert visual marker visible"
        );
        check_retained(&mut renderer);
        tree.mutate(|_| {
            let removed = visual_overlay
                .with(|parent| parent.remove_child(&marker))
                .flatten()
                .unwrap();
            drop(removed);
        })
        .unwrap();
        assert!(!marker.is_alive(), "old visual marker is gone");
        marker = insert_marker(replacement);
        marker_color = replacement;
        assert_eq!(capture_pixels(&mut renderer), [WALL, WALL, replacement]);
        check_retained(&mut renderer);
        tree.mutate(|_| {
            secure.set_covered(false, false);
            secure.set_blocked(false);
        })
        .unwrap();
        assert_eq!(capture_pixels(&mut renderer), [WALL, RED, WALL]);
        check_retained(&mut renderer);
    }
    renderer.cancel_frame();
    owner.shutdown();
}
