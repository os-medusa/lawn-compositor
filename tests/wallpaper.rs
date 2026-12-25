// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::renderer::{Color, set_opaque_backdrop},
    scene::{scene::Scene, wallpaper_node::WallpaperNode, wallpaper_picture::WallpaperPicture},
    shell::{
        menubar::menu_bar_backdrop::MenuBarBackdrop,
        wallpaper::wallpaper::{Background, Wallpaper},
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        uuid::Uuid,
    },
    ui::{
        bitmap::{Bitmap, Format},
        geometry::Color as UiColor,
    },
};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    main: MainLoop,
    scene: Scene,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 144, 96)))
            .unwrap();
        let directory =
            std::env::temp_dir().join(format!("lawn-native-wallpaper-{}", Uuid::generate()));
        fs::create_dir(&directory).unwrap();
        Self {
            main,
            scene,
            dispatcher,
            manager,
            directory,
        }
    }
    fn wallpaper(&self) -> Rc<Wallpaper> {
        self.dispatcher
            .mutate(|t| {
                Wallpaper::new(
                    t,
                    self.main.event_loop(),
                    self.manager.clone(),
                    self.directory.join("cache"),
                )
            })
            .unwrap()
    }
    fn picture(&self, name: &str, color: u32) -> PathBuf {
        let path = self.directory.join(name);
        let mut image = Bitmap::new(64, 64, Format::Argb32Premultiplied);
        image.fill(color);
        assert!(image.save_png(&path));
        path
    }
    fn until(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
fn picture(wallpaper: &Wallpaper, name: &str) -> Option<Rc<WallpaperPicture>> {
    wallpaper
        .node(name)?
        .with(|node| node.behavior::<WallpaperNode>().unwrap().picture())
        .flatten()
}
#[test]
fn source_native_wallpaper_keeps_old_picture_until_judgement_and_uses_real_mode_pixels() {
    let f = Fixture::new();
    let wallpaper = f.wallpaper();
    let fallback = wallpaper.node("").unwrap();
    assert_eq!(f.scene.root().children().first(), Some(&fallback));
    let output = Output {
        name: "edp".into(),
        pixel_size: Size::new(217, 145),
        logical_extent: Size::new(145, 97),
        scale: OutputScale::from_numerator(180).unwrap(),
        ..Default::default()
    };
    f.dispatcher
        .mutate(|t| wallpaper.set_native_outputs(t, &[(output, true)]))
        .unwrap();
    assert!(!fallback.is_alive());
    let node = wallpaper.node("edp").unwrap();
    assert_eq!(
        node.with(|node| node.geometry().size()).unwrap(),
        Size::new(145, 97)
    );
    let bar = Rc::new(MenuBarBackdrop::default());
    bar.follow(Some(&wallpaper));
    assert!(!bar.is_valid());
    let dark = f.picture("dark.png", 0xff202020);
    wallpaper.set_background(Background {
        path: dark,
        ..Default::default()
    });
    assert!(!wallpaper.is_ready());
    f.until(|| wallpaper.is_judged() && wallpaper.is_ready());
    let dark = picture(&wallpaper, "edp").unwrap();
    assert_eq!(dark.size(), Size::new(217, 145));
    assert_eq!(dark.bar_rows(), 48);
    assert!(wallpaper.style().use_light_foreground);
    assert!(!wallpaper.style().gradient_visible);
    assert!(bar.is_valid() && bar.use_light_foreground());
    let judged = Rc::new(RefCell::new(None));
    let _sub = wallpaper.judgement_changed.connect({
        let weak = Rc::downgrade(&wallpaper);
        let judged = judged.clone();
        move |_| {
            if let Some(wallpaper) = weak.upgrade() {
                judged.replace(picture(&wallpaper, "edp"));
            }
        }
    });
    let mid = f.picture("mid.png", 0xffaaaaaa);
    wallpaper.set_background(Background {
        path: mid,
        ..Default::default()
    });
    assert!(Rc::ptr_eq(&dark, &picture(&wallpaper, "edp").unwrap()));
    assert!(!wallpaper.is_ready());
    f.until(|| wallpaper.is_ready() && !wallpaper.style().use_light_foreground);
    let mid = picture(&wallpaper, "edp").unwrap();
    assert!(!Rc::ptr_eq(&dark, &mid));
    assert!(Rc::ptr_eq(&mid, judged.borrow().as_ref().unwrap()));
    assert_eq!(bar.mean_color(), UiColor::rgb(0xaaaaaa));
    assert!(
        node.with(|node| node
            .behavior::<WallpaperNode>()
            .unwrap()
            .gradient()
            .is_some())
            .unwrap()
    );
    wallpaper.set_gradient_suppressed(true);
    assert!(
        node.with(|node| node
            .behavior::<WallpaperNode>()
            .unwrap()
            .gradient()
            .is_none())
            .unwrap()
    );
    wallpaper.set_gradient_suppressed(false);
    set_opaque_backdrop(Some(Color {
        r: 0.9,
        g: 0.9,
        b: 0.9,
        a: 1.,
    }));
    wallpaper.theme_changed();
    assert!(
        node.with(|node| node
            .behavior::<WallpaperNode>()
            .unwrap()
            .gradient()
            .is_none())
            .unwrap()
    );
    set_opaque_backdrop(None);
    wallpaper.theme_changed();
    assert!(
        node.with(|node| node
            .behavior::<WallpaperNode>()
            .unwrap()
            .gradient()
            .is_some())
            .unwrap()
    );
    wallpaper.set_background(Background {
        path: f.directory.join("missing.png"),
        ..Default::default()
    });
    f.until(|| wallpaper.is_ready());
    assert!(Rc::ptr_eq(&mid, &picture(&wallpaper, "edp").unwrap()));
    assert_eq!(bar.mean_color(), UiColor::rgb(0xaaaaaa));
    bar.follow(None);
    wallpaper.set_background(Background {
        kind: 1,
        color: UiColor::rgb(0x101820),
        ..Default::default()
    });
    assert_eq!(bar.mean_color(), UiColor::rgb(0xaaaaaa));
    f.dispatcher
        .mutate(|t| {
            f.manager.set_output_bounds(t, Rect::default());
            wallpaper.set_native_outputs(t, &[]);
        })
        .unwrap();
    assert!(!node.is_alive());
    assert!(wallpaper.nodes().is_empty());
}
#[test]
fn source_wallpaper_first_unreadable_uses_opaque_background_and_native_fallback() {
    let f = Fixture::new();
    let wallpaper = f.wallpaper();
    let node = wallpaper.node("").unwrap();
    wallpaper.set_background(Background {
        path: f.directory.join("missing.png"),
        color: UiColor::rgb(0x336699),
        ..Default::default()
    });
    f.until(|| wallpaper.is_ready());
    assert!(picture(&wallpaper, "").is_none());
    assert!(!wallpaper.is_judged());
    let color = node
        .with(|node| node.behavior::<WallpaperNode>().unwrap().color())
        .unwrap();
    assert_eq!(
        color,
        Color {
            r: 0x33 as f32 / 255.,
            g: 0x66 as f32 / 255.,
            b: 0x99 as f32 / 255.,
            a: 1.
        }
    );
    wallpaper.set_background(Background {
        kind: 1,
        color: UiColor {
            r: 100,
            g: 50,
            b: 25,
            a: 128,
        },
        ..Default::default()
    });
    assert!(wallpaper.is_ready() && wallpaper.is_judged());
    let color = node
        .with(|node| node.behavior::<WallpaperNode>().unwrap().color())
        .unwrap();
    assert_eq!(
        color,
        Color {
            r: 100. / 255. * (128. / 255.),
            g: 50. / 255. * (128. / 255.),
            b: 25. / 255. * (128. / 255.),
            a: 1.
        }
    );
    drop(wallpaper);
    assert!(!node.is_alive());
}

#[test]
fn source_wallpaper_settings_fallback_and_live_property_precedence() {
    let f = Fixture::new();
    let settings = f.directory.join("services.conf");
    fs::write(&settings,"[Appearance]\nBackgroundType=1\nWallpaper=file:///tmp/lawn%20wallpaper.png\nBackgroundColor=#123\n").unwrap();
    let wallpaper = f
        .dispatcher
        .mutate(|t| {
            Wallpaper::with_settings(
                t,
                f.main.event_loop(),
                f.manager.clone(),
                f.directory.join("cache"),
                settings.clone(),
            )
        })
        .unwrap();
    wallpaper.appearance_unavailable();
    f.until(|| wallpaper.is_ready() && wallpaper.is_judged());
    assert_eq!(
        wallpaper.background(),
        Background {
            kind: 1,
            path: PathBuf::from("/tmp/lawn wallpaper.png"),
            color: UiColor::rgb(0x112233)
        }
    );
    fs::write(
        &settings,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#FFFFFF\n",
    )
    .unwrap();
    wallpaper.appearance_unavailable();
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(wallpaper.background().color, UiColor::rgb(0x112233));
    wallpaper.apply_appearance_properties(1, "file:///tmp/new%20picture.png", "#80112233");
    assert_eq!(
        wallpaper.background(),
        Background {
            kind: 1,
            path: PathBuf::from("/tmp/new picture.png"),
            color: UiColor::from_argb(0x80112233)
        }
    );
    wallpaper.appearance_unavailable();
    assert_eq!(wallpaper.background().color, UiColor::from_argb(0x80112233));
    wallpaper.apply_appearance_properties(1, "/tmp/literal", "#-12");
    assert_eq!(wallpaper.background().color, UiColor::rgb(0));
    // If the settings worker has been launched, an explicit color still wins.
    let second = f
        .dispatcher
        .mutate(|t| {
            Wallpaper::with_settings(
                t,
                f.main.event_loop(),
                f.manager.clone(),
                f.directory.join("other-cache"),
                settings.clone(),
            )
        })
        .unwrap();
    second.appearance_unavailable();
    second.set_background(Background {
        kind: 1,
        color: UiColor::rgb(0x334455),
        ..Default::default()
    });
    let end = Instant::now() + Duration::from_millis(40);
    while Instant::now() < end {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(second.background().color, UiColor::rgb(0x334455));
}
