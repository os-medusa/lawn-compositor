//! Ordinary same-name source replacement through actual FileWatch delivery.
//! The matching existing visual loader shares the new decoded picture and
//! software EGL texture; everything is synthetic, not an authentication or
//! physical-session/display qualification.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
    core::{
        main_loop::MainLoop,
        shell_layers::ShellLayers,
        wallpaper_runtime::{WallpaperDependencies, WallpaperRuntime},
    },
    decoration::decoration_theme::Theme,
    display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
    input::{input_manager::InputManager, seat::Seat},
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        gl_texture::GlTexture,
        output_render_context::OutputRenderContext,
        renderer::{Color as RenderColor, Renderer},
    },
    scene::{node::NodeRef, node_behavior::ColorNode, scene::Scene, wallpaper_node::WallpaperNode},
    session::{
        secure_container::SecureContainer, session_controller::SessionController,
        session_state::SessionState,
    },
    shell::wallpaper::wallpaper_cache_files::{cache_key, cached_or_decode, decode},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        uuid::Uuid,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    fs::{self, FileTimes, OpenOptions},
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("lawn-wallpaper-revision-{}", Uuid::generate()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SIZE: Size = Size::new(192, 160);
const C1: u32 = 0xff204060;
const C2: u32 = 0xff805020;
const C3: u32 = 0xff206080;
const RED: u32 = 0xffff0000;
const FALLBACK: &str = "#112233";

fn write_png(path: &Path, argb: u32) {
    let mut image = Bitmap::new(SIZE.width, SIZE.height, Format::Argb32Premultiplied);
    image.fill(argb);
    assert!(image.save_png(path));
}
fn write_settings(path: &Path, image: &Path) {
    fs::write(
        path,
        format!(
            "[Appearance]\nBackgroundType=0\nWallpaper={}\nBackgroundColor={FALLBACK}\n",
            image.to_str().unwrap()
        ),
    )
    .unwrap();
}
fn until(main: &MainLoop, predicate: impl Fn() -> bool, description: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < deadline, "{description}");
        thread::sleep(Duration::from_millis(2));
    }
}
fn visual_wallpaper_node(secure: &SecureContainer) -> NodeRef {
    let shields = secure.shield_container().with(|n| n.children()).unwrap();
    assert_eq!(shields.len(), 1);
    let children = shields[0].with(|n| n.children()).unwrap();
    assert_eq!(
        children.len(),
        1,
        "unanimated reconstruction has one wallpaper"
    );
    children[0].clone()
}

#[test]
fn ordinary_same_path_file_watch_converges_on_the_new_shared_picture() {
    let tmp = Temp::new();
    let a = tmp.0.join("A.png");
    let b = tmp.0.join("B.png");
    let services = tmp.0.join("services.conf");
    let disk_cache = tmp.0.join("cache");
    write_png(&a, C1);
    write_png(&b, C3);
    write_settings(&services, &a);
    let key1 = cache_key(&a, SIZE);
    assert!(!key1.is_empty());
    assert_eq!(decode(&a, SIZE).pixel(8, 144), C1);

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
        cache_directory: disk_cache.clone(),
        services_settings: services.clone(),
        shell_settings: tmp.0.join("shell.conf"),
        managed_root: tmp.0.join("heic"),
        location_settings: tmp.0.join("wallpaper.conf"),
    })
    .unwrap();
    let mut models = [Output {
        name: "wallpaper-revision".into(),
        model: "wallpaper-revision-fixture".into(),
        pixel_size: SIZE,
        physical_size_mm: SIZE,
        refresh_milli_hz: 60_000,
        preferred: true,
        ..Default::default()
    }];
    tree.mutate(|t| {
        windows.set_output_bounds(t, Rect::from(SIZE));
        assert!(initialize_virtual(
            &display,
            &mut models,
            "wallpaper-revision-test",
            &[],
            t,
            &input
        ));
        let patch = ColorNode::create(
            RenderColor {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
            "synthetic ordinary foreground",
        );
        patch.set_geometry(Rect::new(64, 112, 32, 32));
        layers
            .surfaces
            .with(|p| p.add_child(patch).unwrap())
            .unwrap();
    })
    .unwrap();
    let applied = display.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 1);
    let logical = &applied.logical_displays[0];
    assert_eq!(logical.bounds, Rect::from(SIZE));
    assert_eq!(logical.scale, OutputScale::default());
    assert_eq!(logical.destinations.len(), 1);
    let desktop_name = logical.wayland_name.clone();
    let secure_name = logical.destinations[0].value().to_owned();
    session.set_display_configuration(&applied);
    until(
        &main,
        || owner.wallpaper.is_ready() && owner.wallpaper.is_judged() && secure.is_wallpaper_ready(),
        "initial shared wallpaper did not load",
    );
    let desktop = owner.wallpaper.node(&desktop_name).unwrap();
    let desktop_picture = || {
        desktop
            .with(|n| n.behavior::<WallpaperNode>().unwrap().picture())
            .flatten()
            .unwrap()
    };
    let old_picture = desktop_picture();
    assert_eq!(old_picture.size(), SIZE);
    assert_eq!(old_picture.image().pixel(8, 144), C1);
    let old_visual = visual_wallpaper_node(&secure);
    let check_old_shared = || {
        assert_eq!(owner.wallpaper.node(&desktop_name).unwrap(), desktop);
        assert_eq!(owner.wallpaper.background().path, a);
        assert_eq!(secure.picture(), a);
        assert!(Rc::ptr_eq(&old_picture, &desktop_picture()));
        assert!(Rc::ptr_eq(
            &old_picture,
            &secure.wallpaper_picture(&secure_name).unwrap()
        ));
        assert!(Rc::ptr_eq(
            &old_picture,
            &owner.wallpaper.cache().cached(&a, SIZE).unwrap()
        ));
        assert_eq!(session.state(), SessionState::Active);
    };
    check_old_shared();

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
    let pixels = |renderer: &mut EglRenderer| {
        let frame = renderer.capture_frame(|r| scene.render(r));
        assert_eq!(frame.size(), SIZE);
        [frame.pixel(8, 144), frame.pixel(80, 128)]
    };
    assert_eq!(pixels(&mut renderer), [C1, RED]);
    assert!(
        old_picture.image().is_null(),
        "actual paint consumed the CPU image"
    );
    let old_texture = old_picture
        .texture(&mut renderer)
        .expect("actual retained GL texture");
    let old_gl_name = old_texture.downcast_ref::<GlTexture>().unwrap().name();
    let check_old_texture = |renderer: &mut EglRenderer| {
        assert!(old_picture.image().is_null());
        let texture = old_picture.texture(renderer).unwrap();
        assert!(Rc::ptr_eq(&old_texture, &texture));
        assert_eq!(
            texture.downcast_ref::<GlTexture>().unwrap().name(),
            old_gl_name
        );
    };

    // Subscribe only after the initial load. No explicit visual refresh is
    // invoked until a real filesystem event has retired the old node.
    let loaded = Rc::new(Cell::new(0));
    let changes = Rc::new(Cell::new(0));
    let _loaded = secure.wallpaper_loaded.connect({
        let count = loaded.clone();
        move |_| count.set(count.get() + 1)
    });
    let _changes = owner.wallpaper.background_changed.connect({
        let count = changes.clone();
        move |_| count.set(count.get() + 1)
    });
    let replacement = tmp.0.join("replacement.png");
    write_png(&replacement, C2);
    let modified = fs::metadata(&a).unwrap().modified().unwrap();
    OpenOptions::new()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    fs::rename(&replacement, &a).unwrap();
    let key2 = cache_key(&a, SIZE);
    assert!(!key2.is_empty());
    assert_ne!(
        key1, key2,
        "disk cache recognizes the same path's new version"
    );
    assert_eq!(decode(&a, SIZE).pixel(8, 144), C2, "fresh real PNG content");
    assert_eq!(a.metadata().unwrap().modified().unwrap(), modified);
    // No explicit desktop Appearance refresh before the actual watch
    // proves new revision admission by both existing visual owners.
    until(
        &main,
        || {
            loaded.get() > 0
                && changes.get() > 0
                && !old_visual.is_alive()
                && secure.is_wallpaper_ready()
                && owner.wallpaper.is_ready()
                && owner.wallpaper.is_judged()
                && !Rc::ptr_eq(&desktop_picture(), &old_picture)
                && secure
                    .wallpaper_picture(&secure_name)
                    .is_some_and(|p| Rc::ptr_eq(&p, &desktop_picture()))
        },
        "same-path watch did not converge on the replacement picture",
    );
    assert_eq!(changes.get(), 1, "one ordinary source revision");
    let replacement_visual = visual_wallpaper_node(&secure);
    assert_ne!(old_visual, replacement_visual);
    assert!(replacement_visual.is_alive());
    let replacement_picture = desktop_picture();
    assert!(Rc::ptr_eq(
        &replacement_picture,
        &owner.wallpaper.cache().cached(&a, SIZE).unwrap()
    ));
    assert_eq!(cached_or_decode(&a, SIZE, &disk_cache).pixel(8, 144), C2);
    assert_eq!(pixels(&mut renderer), [C2, RED]);
    let replacement_texture = replacement_picture.texture(&mut renderer).unwrap();
    assert_ne!(
        old_gl_name,
        replacement_texture
            .downcast_ref::<GlTexture>()
            .unwrap()
            .name(),
    );
    assert!(!Rc::ptr_eq(&old_texture, &replacement_texture));
    check_old_texture(&mut renderer);

    // Identical current Appearance data is an equal revision observation;
    // it must not re-decode, replace the current texture, or emit another
    // ordinary source change.
    owner
        .wallpaper
        .apply_appearance_properties(0, a.to_str().unwrap(), FALLBACK);
    assert_eq!(changes.get(), 1);
    assert!(Rc::ptr_eq(&replacement_picture, &desktop_picture()));
    assert!(Rc::ptr_eq(
        &replacement_texture,
        &replacement_picture.texture(&mut renderer).unwrap()
    ));

    // Purely synthetic visual cover, as in the existing continuity fixture.
    // The isolated controller stays Active; these are not authentication or
    // presentation-security assertions.
    let cover = |shown| {
        tree.mutate(|_| {
            secure.set_covered(shown, false);
            secure.set_blocked(shown);
        })
        .unwrap();
        assert_eq!(session.state(), SessionState::Active);
    };
    cover(true);
    assert_eq!(pixels(&mut renderer), [C2, C2]);
    assert!(Rc::ptr_eq(
        &replacement_picture,
        &secure.wallpaper_picture(&secure_name).unwrap()
    ));
    cover(false);
    assert_eq!(pixels(&mut renderer), [C2, RED]);

    // Missing ordinary source retains its positively shown pixels; a
    // recreated file under the same live parent must become a new revision.
    // The existing matching visual owner retains its own fallback policy;
    // only convergence after recreation is required here.
    let recreated = tmp.0.join("recreated.png");
    write_png(&recreated, C2);
    let before_missing = changes.get();
    fs::remove_file(&a).unwrap();
    until(
        &main,
        || changes.get() > before_missing && owner.wallpaper.is_ready(),
        "missing same-name source did not settle",
    );
    assert!(owner.wallpaper.cache().cached(&a, SIZE).is_none());
    assert!(Rc::ptr_eq(&replacement_picture, &desktop_picture()));
    assert_eq!(pixels(&mut renderer), [C2, RED]);
    let before_recreate = changes.get();
    fs::rename(&recreated, &a).unwrap();
    until(
        &main,
        || {
            changes.get() > before_recreate
                && owner.wallpaper.is_ready()
                && owner.wallpaper.is_judged()
                && secure.is_wallpaper_ready()
                && !Rc::ptr_eq(&replacement_picture, &desktop_picture())
                && secure
                    .wallpaper_picture(&secure_name)
                    .is_some_and(|p| Rc::ptr_eq(&p, &desktop_picture()))
        },
        "recreated selected file did not converge",
    );
    let recreated_picture = desktop_picture();
    let recreated_visual = visual_wallpaper_node(&secure);
    assert_eq!(pixels(&mut renderer), [C2, RED]);
    assert!(Rc::ptr_eq(
        &recreated_picture,
        &owner.wallpaper.cache().cached(&a, SIZE).unwrap()
    ));
    eprintln!(
        "same_path_file_watch=C2 ordinary=true shared_visual=true old_texture_retained=true equal_observation_coalesced=true missing_recreated=true source_changes={}",
        changes.get()
    );

    // Positive control: a unique new path with coherent private appearance
    // inputs causes the same actual owners and renderer to use new pixels.
    let new_settings = tmp.0.join("replacement.conf");
    write_settings(&new_settings, &b);
    let before_control = loaded.get();
    let before_control_changes = changes.get();
    fs::rename(&new_settings, &services).unwrap();
    owner
        .wallpaper
        .apply_appearance_properties(0, b.to_str().unwrap(), FALLBACK);
    until(
        &main,
        || {
            owner.wallpaper.is_ready()
                && owner.wallpaper.is_judged()
                && secure.is_wallpaper_ready()
                && owner.wallpaper.background().path == b
                && secure.picture() == b
                && !Rc::ptr_eq(&recreated_picture, &desktop_picture())
                && secure
                    .wallpaper_picture(&secure_name)
                    .is_some_and(|p| Rc::ptr_eq(&p, &desktop_picture()))
                && loaded.get() > before_control
                && !recreated_visual.is_alive()
        },
        "unique-path positive control did not converge",
    );
    assert!(changes.get() > before_control_changes);
    let new_picture = desktop_picture();
    assert!(!Rc::ptr_eq(&old_picture, &new_picture));
    assert!(!Rc::ptr_eq(&recreated_picture, &new_picture));
    assert!(Rc::ptr_eq(
        &new_picture,
        &owner.wallpaper.cache().cached(&b, SIZE).unwrap()
    ));
    assert_eq!(decode(&b, SIZE).pixel(8, 144), C3);
    assert_eq!(pixels(&mut renderer), [C3, RED]);
    assert!(new_picture.image().is_null());
    let new_texture = new_picture.texture(&mut renderer).unwrap();
    assert!(!Rc::ptr_eq(&old_texture, &new_texture));
    let new_gl_name = new_texture.downcast_ref::<GlTexture>().unwrap().name();
    assert_ne!(old_gl_name, new_gl_name);
    cover(true);
    assert_eq!(pixels(&mut renderer), [C3, C3]);
    assert!(Rc::ptr_eq(
        &new_picture,
        &secure.wallpaper_picture(&secure_name).unwrap()
    ));
    assert!(Rc::ptr_eq(
        &new_texture,
        &new_picture.texture(&mut renderer).unwrap()
    ));
    cover(false);
    assert_eq!(pixels(&mut renderer), [C3, RED]);
    assert_eq!(session.state(), SessionState::Active);
    eprintln!(
        "diagnostic=unique_path_control disk_pixel={C3:#010x} rendered_ordinary={C3:#010x} rendered_visual={C3:#010x} wallpaper_loaded={} desktop_background_changes={} new_picture=true new_texture=true session=unchanged_active",
        loaded.get(),
        changes.get()
    );
    renderer.cancel_frame();
    owner.shutdown();
}
