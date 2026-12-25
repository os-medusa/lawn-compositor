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

// Exact tiny synthetic JPEG fixtures from the pinned Medusa source regression.
const WARM_JPEG: &str = "ffd8ffe000104a46494600010100000100010000ffdb00430002020202020102020202030202030306040303030307050504060807090808070808090a0d0b090a0c0a08080b0f0b0c0d0e0e0f0e090b1011100e110d0e0e0effdb004301020303030303070404070e0908090e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0effc00011080018002003011100021101031101ffc4001500010100000000000000000000000000000008ffc40014100100000000000000000000000000000000ffc400160101010100000000000000000000000000000809ffc40014110100000000000000000000000000000000ffda000c03010002110311003f0095d39b68000000000000000007ffd9";
const COOL_JPEG: &str = "ffd8ffe000104a46494600010100000100010000ffdb00430002020202020102020202030202030306040303030307050504060807090808070808090a0d0b090a0c0a08080b0f0b0c0d0e0e0f0e090b1011100e110d0e0e0effdb004301020303030303070404070e0908090e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0effc00011080018002003011100021101031101ffc4001500010100000000000000000000000000000009ffc40014100100000000000000000000000000000000ffc400160101010100000000000000000000000000000709ffc40014110100000000000000000000000000000000ffda000c03010002110311003f0098ed8048c00000000000000007ffd9";
const COVER_JPEG: &str = "ffd8ffe000104a46494600010100000100010000ffdb00430002020202020102020202030202030306040303030307050504060807090808070808090a0d0b090a0c0a08080b0f0b0c0d0e0e0f0e090b1011100e110d0e0e0effdb004301020303030303070404070e0908090e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0effc00011080018002003011100021101031101ffc4001500010100000000000000000000000000000005ffc40014100100000000000000000000000000000000ffc400160101010100000000000000000000000000000809ffc40014110100000000000000000000000000000000ffda000c03010002110311003f00b094d98e00000000000000003fffd9";

fn jpeg_bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
fn bundle(f: &Fixture, id: char, rules: &str, corrupt: bool) -> PathBuf {
    let id: String = std::iter::repeat_n(id, 64).collect();
    let dir = f.directory.join("managed").join(&id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".medusa-heic-v1"), format!("{id}\n")).unwrap();
    fs::write(
        dir.join("asset.tsv"),
        format!("MEDUSA_HEIC\t1\nv\t0\tstill-0000.jpg\nv\t1\tstill-0001.jpg\nd\t0\n{rules}"),
    )
    .unwrap();
    fs::write(dir.join("still-0000.jpg"), jpeg_bytes(WARM_JPEG)).unwrap();
    fs::write(
        dir.join("still-0001.jpg"),
        if corrupt {
            b"not a JPEG".to_vec()
        } else {
            jpeg_bytes(COOL_JPEG)
        },
    )
    .unwrap();
    let cover = dir.join("cover.jpg");
    fs::write(&cover, jpeg_bytes(COVER_JPEG)).unwrap();
    cover
}
fn managed_wallpaper(f: &Fixture) -> Rc<Wallpaper> {
    f.dispatcher
        .mutate(|t| {
            Wallpaper::with_managed_settings(
                t,
                f.main.event_loop(),
                f.manager.clone(),
                f.directory.join("cache"),
                f.directory.join("services.conf"),
                f.directory.join("managed"),
                f.directory.join("wallpaper.conf"),
            )
        })
        .unwrap()
}
fn shown_channel(wallpaper: &Wallpaper, channel: usize) -> bool {
    if !wallpaper.is_ready() {
        return false;
    }
    let Some(picture) = picture(wallpaper, "") else {
        return false;
    };
    let strip = picture.bar_strip();
    if strip.is_null() {
        return false;
    }
    let pixel = strip.pixel(0, 0);
    let rgb = [(pixel >> 16) & 255, (pixel >> 8) & 255, pixel & 255];
    rgb[channel] > 150
        && rgb
            .iter()
            .enumerate()
            .all(|(index, value)| index == channel || *value < 90)
}
#[test]
fn source_managed_phase_shared_loader_fallback_and_file_watch() {
    use lawn_toolkit::ui::theme::Theme;
    let f = Fixture::new();
    let cover = bundle(&f, 'a', "a\tlight\t0\na\tdark\t1\n", false);
    let corrupt = bundle(&f, 'd', "a\tlight\t0\na\tdark\t1\n", true);
    let wallpaper = managed_wallpaper(&f);
    let notices = Rc::new(RefCell::new(Vec::new()));
    let recorded = notices.clone();
    let _subscription = wallpaper
        .shared_picture_changed
        .connect(move |path| recorded.borrow_mut().push(path));
    wallpaper.set_background(Background {
        path: cover.clone(),
        ..Default::default()
    });
    let shared = Rc::new(RefCell::new(None));
    let target = shared.clone();
    let size = Size::new(144, 96);
    let _request = wallpaper.load_picture(&cover, size, size, move |picture| {
        *target.borrow_mut() = picture
    });
    f.until(|| shown_channel(&wallpaper, 0) && shared.borrow().is_some());
    assert!(Rc::ptr_eq(
        &shared.borrow().clone().unwrap(),
        &picture(&wallpaper, "").unwrap()
    ));
    assert_eq!(wallpaper.selection().path, cover);
    assert_eq!(
        wallpaper.background().path,
        cover.with_file_name("still-0000.jpg")
    );
    wallpaper.set_sleeping(true);
    wallpaper.set_theme(&Theme::dark());
    assert_eq!(
        wallpaper.background().path,
        cover.with_file_name("still-0000.jpg")
    );
    wallpaper.set_sleeping(false);
    f.until(|| shown_channel(&wallpaper, 2));
    assert_eq!(
        wallpaper.background().path,
        cover.with_file_name("still-0001.jpg")
    );
    fs::remove_file(cover.with_file_name("still-0001.jpg")).unwrap();
    f.until(|| shown_channel(&wallpaper, 1));
    assert_eq!(wallpaper.background().path, cover);
    fs::write(
        cover.with_file_name("still-0001.jpg"),
        jpeg_bytes(COOL_JPEG),
    )
    .unwrap();
    f.until(|| shown_channel(&wallpaper, 2));
    wallpaper.set_background(Background {
        path: corrupt.clone(),
        ..Default::default()
    });
    let fallback = Rc::new(RefCell::new(None));
    let target = fallback.clone();
    let _request = wallpaper.load_picture(&corrupt, size, size, move |picture| {
        *target.borrow_mut() = picture
    });
    f.until(|| shown_channel(&wallpaper, 1) && fallback.borrow().is_some());
    assert!(Rc::ptr_eq(
        &fallback.borrow().clone().unwrap(),
        &picture(&wallpaper, "").unwrap()
    ));
    assert_eq!(wallpaper.background().path, corrupt);
    assert_eq!(wallpaper.selection().path, corrupt);
    wallpaper.theme_changed(); // no retry within the failed phase
    assert_eq!(wallpaper.background().path, corrupt);
    fs::write(
        corrupt.with_file_name("still-0001.jpg"),
        jpeg_bytes(COOL_JPEG),
    )
    .unwrap();
    f.until(|| shown_channel(&wallpaper, 2));
    assert!(
        notices
            .borrow()
            .iter()
            .all(|path| path == &cover || path == &corrupt)
    );
    let plain = f.directory.join("plain.jpg");
    fs::write(&plain, jpeg_bytes(WARM_JPEG)).unwrap();
    wallpaper.set_background(Background {
        path: plain.clone(),
        ..Default::default()
    });
    f.until(|| shown_channel(&wallpaper, 0));
    wallpaper.set_theme(&Theme::light());
    assert_eq!(wallpaper.background().path, plain);
    assert_eq!(wallpaper.selection().path, plain);
}

#[test]
fn source_managed_local_location_watch_and_resume() {
    let f = Fixture::new();
    let location = f.directory.join("wallpaper.conf");
    fs::write(&location, "[WallpaperSolar]\n").unwrap();
    let cover = bundle(&f, 'c', "t\t0\t0\ns\t45\t120\t1\n", false);
    let wallpaper = managed_wallpaper(&f);
    wallpaper.set_background(Background {
        path: cover.clone(),
        ..Default::default()
    });
    f.until(|| shown_channel(&wallpaper, 0));
    wallpaper.set_sleeping(true);
    fs::write(
        &location,
        "[WallpaperSolar]\nLatitude=54.25\nLongitude=68.75\n",
    )
    .unwrap();
    // Deliver the watcher while sleeping. Source defers selection to resume.
    for _ in 0..8 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(
        wallpaper.background().path,
        cover.with_file_name("still-0000.jpg")
    );
    wallpaper.set_sleeping(false);
    f.until(|| shown_channel(&wallpaper, 2));
    fs::write(&location, "[WallpaperSolar]\n").unwrap();
    f.until(|| shown_channel(&wallpaper, 0));
    assert_eq!(wallpaper.selection().path, cover);
}

#[test]
fn source_secure_shield_shared_desktop_still_updates_without_rebuilding_auth() {
    use lawn_compositor::session::{
        secure_container::{SecureContainer, SecureOutput},
        session_controller::SessionController,
        session_state::SessionState,
    };
    use lawn_toolkit::ui::theme::Theme;
    let f = Fixture::new();
    let cover = bundle(&f, 'e', "a\tlight\t0\na\tdark\t1\n", false);
    let settings = f.directory.join("services.conf");
    fs::write(
        &settings,
        format!(
            "[Appearance]\nBackgroundType=0\nWallpaper={}\n",
            cover.display()
        ),
    )
    .unwrap();
    let wallpaper = managed_wallpaper(&f);
    wallpaper.set_background(Background {
        path: cover.clone(),
        ..Default::default()
    });
    let root = f
        .scene
        .root()
        .add_child(lawn_compositor::scene::node::Node::new("secure"))
        .unwrap();
    let secure = SecureContainer::with_settings(root.clone(), f.main.event_loop(), settings);
    let session = SessionController::new(Some(secure.clone()), None, SessionState::Active);
    wallpaper.follow_session(Some(&session));
    session.set_outputs(vec![SecureOutput {
        name: "panel".into(),
        bounds: Rect::new(0, 0, 144, 96),
        scale: 1.,
        primary: true,
        pixel_size: Size::new(144, 96),
    }]);
    assert!(session.request_lock());
    secure.finish_transition();
    session.notify_output_presented("panel");
    assert_eq!(session.state(), SessionState::Locked);
    let auth = secure.auth_container();
    let auth_child = auth
        .with(|node| {
            node.add_child(lawn_compositor::scene::node::Node::new("auth-child-test"))
                .unwrap()
        })
        .unwrap();
    let shield = secure
        .shield_container()
        .with(|node| node.children()[0].clone())
        .unwrap();
    let first_node = shield.with(|node| node.children()[0].clone()).unwrap();
    let shares = |channel| {
        shown_channel(&wallpaper, channel)
            && secure.is_wallpaper_ready()
            && secure
                .wallpaper_picture("panel")
                .zip(picture(&wallpaper, ""))
                .is_some_and(|(a, b)| Rc::ptr_eq(&a, &b))
    };
    f.until(|| shares(0));
    assert!(secure.wallpaper_image("panel").is_null());
    session.set_sleeping(true);
    wallpaper.set_theme(&Theme::dark());
    assert_eq!(
        wallpaper.background().path,
        cover.with_file_name("still-0000.jpg")
    );
    session.set_sleeping(false);
    f.until(|| shares(2));
    assert_eq!(session.state(), SessionState::Locked);
    assert_eq!(secure.picture(), cover);
    assert_eq!(
        shield.with(|n| n.children()[0].clone()).unwrap(),
        first_node
    );
    assert!(auth_child.is_alive());
    assert!(root.with(|n| n.is_visible()).unwrap());
    fs::remove_file(cover.with_file_name("still-0001.jpg")).unwrap();
    f.until(|| shares(1));
    assert_eq!(secure.picture(), cover);
    assert_eq!(
        shield.with(|n| n.children()[0].clone()).unwrap(),
        first_node
    );
    assert!(session.request_unlock());
    secure.finish_transition();
    session.notify_output_presented("panel");
    assert_eq!(session.state(), SessionState::Active);
    assert!(!root.with(|n| n.is_visible()).unwrap());
    wallpaper.follow_session(None);
    assert!(secure.picture_loader().is_none());
}

#[test]
fn source_secure_shield_account_crossfade_and_locked_settings_follow() {
    use lawn_compositor::session::secure_container::{SecureContainer, SecureOutput};
    let f = Fixture::new();
    let alice = f.directory.join("alice.conf");
    let bob = f.directory.join("bob.conf");
    fs::write(
        &alice,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#ff0000\n",
    )
    .unwrap();
    fs::write(
        &bob,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#0000ff\n",
    )
    .unwrap();
    let root = f
        .scene
        .root()
        .add_child(lawn_compositor::scene::node::Node::new("secure"))
        .unwrap();
    let secure = SecureContainer::with_settings(root.clone(), f.main.event_loop(), alice.clone());
    assert!(!secure.is_wallpaper_ready());
    let output = SecureOutput {
        name: "panel".into(),
        bounds: Rect::new(0, 0, 144, 96),
        scale: 1.75,
        primary: true,
        pixel_size: Size::new(251, 169),
    };
    secure.set_outputs(vec![output.clone()]);
    f.until(|| secure.is_wallpaper_ready());
    assert_eq!(secure.wallpaper_image("panel").size(), Size::new(251, 169));
    assert_eq!(secure.wallpaper_image("panel").pixel(0, 0), 0xffff0000);
    let shield = secure
        .shield_container()
        .with(|n| n.children()[0].clone())
        .unwrap();
    secure.set_settings_file(bob.clone(), true);
    assert_eq!(shield.with(|n| n.children().len()).unwrap(), 2);
    assert_eq!(secure.wallpaper_image("panel").pixel(0, 0), 0xffff0000);
    f.until(|| shield.with(|n| n.children().len()) == Some(1) && secure.is_wallpaper_ready());
    assert_eq!(secure.wallpaper_image("panel").pixel(0, 0), 0xff0000ff);
    secure.set_blocked(true);
    fs::write(
        &bob,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#00ff00\n",
    )
    .unwrap();
    for _ in 0..8 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(secure.wallpaper_image("panel").pixel(0, 0), 0xff0000ff);
    secure.set_blocked(false);
    f.until(|| {
        secure.is_wallpaper_ready() && secure.wallpaper_image("panel").pixel(0, 0) == 0xff00ff00
    });
    secure.set_outputs(vec![SecureOutput {
        pixel_size: Size::default(),
        ..output
    }]);
    f.until(|| secure.is_wallpaper_ready());
    assert_eq!(secure.wallpaper_image("panel").size(), Size::new(252, 168));
    secure.set_settings_file(alice, false);
    assert_eq!(shield.with(|n| n.children().len()).unwrap(), 1);
    assert!(!secure.is_wallpaper_ready());
    f.until(|| secure.is_wallpaper_ready());
    assert_eq!(secure.wallpaper_image("panel").pixel(0, 0), 0xffff0000);
}

#[test]
fn source_shell_applied_mirror_uses_single_desktop_picture_and_shared_secure_pixels() {
    use lawn_compositor::{
        compositor::output_scale::OutputScale,
        display::display_types::{
            AppliedConfiguration, DisplayId, DisplayMode, DisplaySnapshot, LogicalDisplay,
        },
        session::{
            secure_container::SecureContainer, session_controller::SessionController,
            session_state::SessionState,
        },
    };
    let f = Fixture::new();
    let image = f.picture("mirror.png", 0xff112233);
    let settings = f.directory.join("mirror.conf");
    fs::write(
        &settings,
        format!(
            "[Appearance]\nBackgroundType=0\nWallpaper={}\n",
            image.display()
        ),
    )
    .unwrap();
    let wallpaper = f.wallpaper();
    wallpaper.set_background(Background {
        path: image,
        ..Default::default()
    });
    let root = f
        .scene
        .root()
        .add_child(lawn_compositor::scene::node::Node::new("secure"))
        .unwrap();
    let secure = SecureContainer::with_settings(root, f.main.event_loop(), settings);
    let session = SessionController::new(Some(secure.clone()), None, SessionState::Active);
    wallpaper.follow_session(Some(&session));
    let panel = DisplayId::new("panel");
    let mirror = DisplayId::new("mirror");
    let physical = |id: DisplayId, pixels| DisplaySnapshot {
        session_id: id,
        current_mode: Some(DisplayMode {
            pixel_size: pixels,
            ..Default::default()
        }),
        ..Default::default()
    };
    let logical = LogicalDisplay {
        id: panel.clone(),
        destinations: vec![panel.clone(), mirror.clone()],
        wayland_name: "WL-1".into(),
        bounds: Rect::new(0, 0, 123, 83),
        scale: OutputScale::from_numerator(210).unwrap(),
        primary: true,
        ..Default::default()
    };
    let applied = AppliedConfiguration {
        physical_displays: vec![
            physical(panel, Size::new(215, 145)),
            physical(mirror, Size::new(192, 108)),
        ],
        logical_displays: vec![logical],
        ..Default::default()
    };
    f.dispatcher
        .mutate(|t| wallpaper.set_display_configuration(t, Some(&applied)))
        .unwrap();
    session.set_display_configuration(&applied);
    f.until(|| wallpaper.is_ready() && secure.is_wallpaper_ready());
    assert_eq!(wallpaper.nodes().len(), 1);
    assert!(wallpaper.node("").is_none());
    let picture = picture(&wallpaper, "WL-1").unwrap();
    assert_eq!(picture.size(), Size::new(215, 145));
    assert!(Rc::ptr_eq(
        &picture,
        &secure.wallpaper_picture("panel").unwrap()
    ));
    assert!(Rc::ptr_eq(
        &picture,
        &secure.wallpaper_picture("mirror").unwrap()
    ));
    f.dispatcher
        .mutate(|t| wallpaper.set_display_configuration(t, None))
        .unwrap();
    assert!(wallpaper.node("WL-1").is_none() && wallpaper.node("").is_some());
}
