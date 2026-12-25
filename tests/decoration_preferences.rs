// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    core::{look::Look, main_loop::MainLoop},
    decoration::{
        caption_button::{CaptionButton, CaptionButtonType},
        decoration_theme::{Theme, ThemeObserver},
        theme_preferences::ThemePreferences,
    },
    wm::shadow_types::ShadowElevation,
};
use lawn_toolkit::base::{geometry::Rect, uuid::Uuid};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
#[test]
fn caption_button_notifies_only_changed_state() {
    let mut b = CaptionButton::new(CaptionButtonType::Close);
    let r = Rect::new(1, 2, 3, 4);
    b.set_geometry(r);
    assert_eq!(b.geometry(), r);
    assert!(b.set_hovered(true));
    assert!(!b.set_hovered(true));
    assert!(b.is_hovered());
    assert!(b.set_pressed(true));
    assert!(!b.set_pressed(true));
    assert!(b.is_pressed());
    assert!(b.set_hovered(false));
    assert!(b.set_pressed(false));
}
struct Count(Cell<u32>);
impl ThemeObserver for Count {
    fn on_theme_changed(&self) {
        self.0.set(self.0.get() + 1);
    }
}
#[test]
fn the_look_sets_dock_and_osd_shadows_exactly() {
    let theme = Theme::default();
    let count = Rc::new(Count(Cell::new(0)));
    let observer: Rc<dyn ThemeObserver> = count.clone();
    theme.add_observer(&observer);
    let strength = |el| theme.metrics().shadow_for(el)[0].opacity / 0.22;
    assert!((strength(ShadowElevation::Dock) - 0.25).abs() < 1e-6);
    assert!((strength(ShadowElevation::Osd) - 0.7).abs() < 1e-6);
    let mut look = Look::default();
    look.style.dock.shadow = Some(0.5);
    look.style.osd.shadow = Some(1.2);
    theme.set_look(look.clone());
    assert_eq!(count.0.get(), 1);
    assert_eq!(theme.look(), look);
    assert!((strength(ShadowElevation::Dock) - 0.5).abs() < 1e-6);
    assert!((strength(ShadowElevation::Osd) - 1.2).abs() < 1e-6);
    assert!((strength(ShadowElevation::Popup) - 0.7).abs() < 1e-6);
    theme.set_look(look);
    assert_eq!(count.0.get(), 1);
    theme.set_look(Look::default());
    assert_eq!(count.0.get(), 2);
    theme.remove_observer(&observer);
}
#[test]
fn preferences_defaults_and_atomic_file_replacement() {
    let main = MainLoop::new().unwrap();
    let theme = Rc::new(Theme::default());
    let dir = std::env::temp_dir().join(format!("lawn-deco-{}", Uuid::generate()));
    let path = dir.join("services.conf");
    let p = ThemePreferences::with_settings(
        &theme,
        main.event_loop(),
        path.clone(),
        None,
        "org.cutefish.Services",
    );
    assert_eq!(theme.metrics().text_pixel_size, 12);
    assert!(!theme.dark_mode());
    let temp = path.with_extension("tmp");
    std::fs::write(&temp,"[Appearance]\nDarkMode=true\nReduceTransparency=true\nColoredWindowControls=true\nAccentColor=3\nFontSize=13.5\n").unwrap();
    std::fs::rename(temp, &path).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while !theme.dark_mode() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(theme.reduce_transparency());
    assert!(theme.colored_window_controls());
    assert_eq!(theme.accent_color(), 3);
    assert_eq!(theme.metrics().text_pixel_size, 18);
    p.set_caption_point_size(-1.);
    assert_eq!(theme.metrics().text_pixel_size, 18);
    drop(p);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_appearance_signals_and_async_property_have_original_signatures() {
    use lawn_toolkit::base::dbus::Connection;
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };
    struct Appearance(Arc<AtomicU32>);
    #[zbus::interface(name = "org.cutefish.Services.Appearance")]
    impl Appearance {
        #[zbus(property, name = "systemFontPointSize")]
        fn caption(&self) -> f64 {
            f64::from(self.0.load(Ordering::Relaxed)) / 2.
        }
    }
    let points = Arc::new(AtomicU32::new(27));
    let prop = points.clone();
    let (server, client) = async_io::block_on(async move {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .serve_at("/org/cutefish/Services/Appearance", Appearance(prop))
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    });
    // The synthetic provider must remain connected even after the
    // preferences owner unsubscribes. This real property round-trip also
    // establishes the already-published peer before signal subscription.
    let ready = async_io::block_on(server.native().call_method(
        Some(":1.11"),
        "/org/cutefish/Services/Appearance",
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &("org.cutefish.Services.Appearance", "systemFontPointSize"),
    ))
    .unwrap();
    let v: zbus::zvariant::OwnedValue = ready.body().deserialize().unwrap();
    assert_eq!(f64::try_from(v).unwrap(), 13.5);
    let main = MainLoop::new().unwrap();
    let theme = Rc::new(Theme::default());
    let dir = std::env::temp_dir().join(format!("lawn-deco-bus-{}", Uuid::generate()));
    let p = ThemePreferences::with_settings(
        &theme,
        main.event_loop(),
        dir.join("services.conf"),
        Some(server.clone()),
        ":1.11",
    );
    let wait = |condition: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(2);
        while !condition() {
            main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let signal = |name: &str, value: bool| {
        async_io::block_on(client.emit_signal(
            "/org/cutefish/Services/Appearance",
            "org.cutefish.Services.Appearance",
            name,
            &(value,),
        ))
        .unwrap()
    };
    signal("darkModeChanged", true);
    signal("reduceTransparencyChanged", true);
    signal("coloredWindowControlsChanged", true);
    wait(&|| theme.dark_mode() && theme.reduce_transparency() && theme.colored_window_controls());
    async_io::block_on(client.emit_signal(
        "/org/cutefish/Services/Appearance",
        "org.cutefish.Services.Appearance",
        "accentColorChanged",
        &(3i32,),
    ))
    .unwrap();
    wait(&|| theme.accent_color() == 3);
    async_io::block_on(client.emit_signal(
        "/org/cutefish/Services/Appearance",
        "org.cutefish.Services.Appearance",
        "systemFontPointSizeChanged",
        &(),
    ))
    .unwrap();
    wait(&|| theme.metrics().text_pixel_size == 18);
    points.store(33, Ordering::Relaxed);
    async_io::block_on(client.emit_signal(
        "/org/cutefish/Services/Appearance",
        "org.cutefish.Services.Appearance",
        "systemFontPointSizeChanged",
        &(),
    ))
    .unwrap();
    wait(&|| theme.metrics().text_pixel_size == 22);
    drop(p);
    signal("darkModeChanged", false);
    for _ in 0..5 {
        main.event_loop().dispatch().unwrap();
    }
    assert!(theme.dark_mode());
    std::fs::remove_dir_all(dir).unwrap();
}
