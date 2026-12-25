// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Synthetic levels, isolated D-Bus, no user's device or input state.
use lawn_compositor::{
    core::{
        look::{ModulesStyle, OsdPosition, ShellStyle},
        main_loop::MainLoop,
    },
    shell::osd::{
        level_track::LevelTrack,
        native,
        osd::{BarItems, Item, Kind, Level, Osd, Output, PATH, SERVICE},
        osd_levels::OsdLevels,
    },
};
use lawn_toolkit::{
    base::{dbus::Connection, geometry::Rect, signal::Signal},
    ui::{frame_client::FrameClients, geometry::SizeF},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
#[derive(Default)]
struct Report {
    volume: Cell<f64>,
    muted: Cell<bool>,
    microphone_muted: Cell<bool>,
    brightness: Cell<i32>,
    keyboard: Cell<i32>,
    maximum: Cell<i32>,
    available: Cell<bool>,
}
#[derive(Clone, Debug, PartialEq)]
enum Set {
    Volume(f64),
    Muted(bool),
    MicrophoneMuted(bool),
    Brightness(i32),
    Keyboard(i32),
}
struct Levels {
    report: Report,
    requests: RefCell<Vec<Set>>,
    changed: Signal<()>,
    firmware: Signal<()>,
}
impl Levels {
    fn new() -> Rc<Self> {
        let s = Rc::new(Self {
            report: Report::default(),
            requests: Default::default(),
            changed: Default::default(),
            firmware: Default::default(),
        });
        s.report.available.set(true);
        s.report.volume.set(0.36);
        s.report.brightness.set(63);
        s.report.keyboard.set(1);
        s.report.maximum.set(3);
        s
    }
    fn apply(&self) {
        for set in self.requests.take() {
            match set {
                Set::Volume(v) => self.report.volume.set(v),
                Set::Muted(v) => self.report.muted.set(v),
                Set::MicrophoneMuted(v) => self.report.microphone_muted.set(v),
                Set::Brightness(v) => self.report.brightness.set(v),
                Set::Keyboard(v) => self.report.keyboard.set(v),
            }
        }
        self.changed.emit(());
    }
}
impl OsdLevels for Levels {
    fn has_sink(&self) -> bool {
        self.report.available.get()
    }
    fn sink_name(&self) -> String {
        "Synthetic Speakers".into()
    }
    fn volume(&self) -> f64 {
        self.report.volume.get()
    }
    fn muted(&self) -> bool {
        self.report.muted.get()
    }
    fn set_volume(&self, v: f64) {
        self.requests.borrow_mut().push(Set::Volume(v));
    }
    fn set_muted(&self, v: bool) {
        self.requests.borrow_mut().push(Set::Muted(v));
    }
    fn has_microphone(&self) -> bool {
        self.report.available.get()
    }
    fn microphone_volume(&self) -> f64 {
        0.5
    }
    fn microphone_muted(&self) -> bool {
        self.report.microphone_muted.get()
    }
    fn set_microphone_muted(&self, v: bool) {
        self.requests.borrow_mut().push(Set::MicrophoneMuted(v));
    }
    fn brightness_enabled(&self) -> bool {
        self.report.available.get()
    }
    fn brightness(&self) -> i32 {
        self.report.brightness.get()
    }
    fn set_brightness(&self, v: i32) {
        self.requests.borrow_mut().push(Set::Brightness(v));
    }
    fn keyboard_maximum(&self) -> i32 {
        self.report.maximum.get()
    }
    fn keyboard_brightness(&self) -> i32 {
        self.report.keyboard.get()
    }
    fn set_keyboard_brightness(&self, v: i32) {
        self.requests.borrow_mut().push(Set::Keyboard(v));
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
    fn keyboard_changed_by_firmware(&self) -> &Signal<()> {
        &self.firmware
    }
}
struct Fixture {
    main: MainLoop,
    _frames: FrameClients,
    levels: Rc<Levels>,
    osd: Rc<Osd>,
}
impl Fixture {
    fn new(style: ShellStyle, bus: Option<Connection>) -> Self {
        let main = MainLoop::new().unwrap();
        let frames = FrameClients::new(|| {});
        let levels = Levels::new();
        let osd = Osd::new(
            main.event_loop(),
            bus,
            levels.clone(),
            style,
            frames.clone(),
            82,
        )
        .unwrap();
        osd.set_output(Some(Output {
            screen: Rect::new(0, 0, 1440, 960),
            work_area: Rect::new(0, 32, 1440, 840),
            bar_covered: false,
        }));
        Self {
            main,
            _frames: frames,
            levels,
            osd,
        }
    }
    fn wait(&self, p: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(6);
        while !p() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
fn near(v: f64, e: f64) {
    assert!((v - e).abs() < 1e-9, "{v} != {e}");
}
#[test]
fn exact_levels_async_settle_mute_and_applied_layout() {
    let f = Fixture::new(ShellStyle::default(), None);
    let o = &f.osd;
    assert!(!o.is_shown());
    assert!(!o.register_service());
    o.follow_keyboard_layout("us");
    o.keyboard_layout_changed("us");
    assert!(!o.is_shown());
    o.volume_up();
    assert!(o.is_shown());
    near(o.volume(), 0.4);
    assert_eq!(o.geometry(), Rect::new(580, 38, 280, 54));
    near(o.track.position(), 0.4);
    near(o.track.drawn_position(), 0.4);
    assert_eq!(o.icon_name(), "audio-volume-medium-symbolic.svg");
    o.volume_up();
    near(o.volume(), 0.44);
    near(f.levels.report.volume.get(), 0.36);
    o.toggle_mute();
    assert!(o.muted());
    assert_eq!(o.track.position(), 0.);
    o.volume_down();
    near(o.volume(), 0.44);
    o.volume_up();
    assert!(!o.muted());
    near(o.volume(), 0.48);
    f.levels.apply();
    o.brightness_up();
    assert_eq!(o.brightness(), 69.);
    assert_eq!(o.kind(), Kind::Brightness);
    o.keyboard_brightness_up();
    assert_eq!(o.keyboard_brightness(), 2);
    assert_eq!(o.steps(), 3);
    assert_eq!(o.step_position(3), 1.);
    f.levels.apply();
    f.levels.firmware.emit(());
    assert_eq!(o.kind(), Kind::KeyboardBrightness);
    o.keyboard_layout_changed("us-intl");
    assert_eq!(o.kind(), Kind::KeyboardLayout);
    assert_eq!(o.layout_label(), "US-INTL");
    o.volume_up();
    o.keyboard_layout_changed("us-intl");
    assert_eq!(o.kind(), Kind::Volume);
    f.wait(|| !o.is_shown());
    f.levels.report.volume.set(1.5);
    o.volume_up();
    assert_eq!(o.volume(), 1.5);
    assert_eq!(o.position(), 1.);
    o.volume_down();
    near(o.volume(), 1.48);
    // No acknowledgement: after source settle timer, reported value wins.
    f.wait(|| o.volume() == 1.5);
}
#[derive(Default)]
struct Bar {
    lit: Cell<Option<Item>>,
    open_volume: Cell<bool>,
}
impl BarItems for Bar {
    fn bar_geometry(&self) -> Option<Rect> {
        Some(Rect::new(0, 0, 1440, 32))
    }
    fn level_anchor(&self, item: Item) -> Option<Rect> {
        Some(match item {
            Item::Sound => Rect::new(1220, 0, 40, 32),
            Item::ControlCenter => Rect::new(1380, 0, 50, 32),
            Item::KeyboardLayout => Rect::new(1180, 0, 40, 32),
        })
    }
    fn show_level(&self, item: Option<Item>) {
        self.lit.set(item);
    }
    fn shows_level_controls(&self, l: Level) -> bool {
        l == Level::Volume && self.open_volume.get()
    }
}
#[test]
fn hung_osd_anchor_fullscreen_slider_and_bar_lifetime() {
    let mut style = ShellStyle::default();
    style.osd.position = OsdPosition::BarItem;
    style.control_center.modules = ModulesStyle::Separate;
    let f = Fixture::new(style, None);
    let o = &f.osd;
    let bar = Rc::new(Bar::default());
    let b: Rc<dyn BarItems> = bar.clone();
    o.set_bar_items(Some(&b));
    o.volume_up();
    assert_eq!(o.geometry(), Rect::new(1094, 38, 292, 64));
    assert_eq!(bar.lit.get(), Some(Item::Sound));
    assert!(o.accepts_input());
    assert_eq!(o.module_title(), "Synthetic Speakers");
    o.set_hovered(true);
    o.moved(0.75);
    near(o.volume(), 0.75);
    let dots = o.dot_rects(
        lawn_toolkit::ui::geometry::RectF {
            x: 0.,
            y: 0.,
            width: 200.,
            height: 22.,
        },
        1.,
        true,
    );
    assert_eq!(dots.len(), 26);
    assert_eq!(dots[0].x, 1.);
    assert_eq!(dots[25].x, 197.);
    let end = Instant::now() + Duration::from_millis(1600);
    while Instant::now() < end {
        f.main.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(o.is_shown());
    o.set_hovered(false);
    o.set_output(Some(Output {
        screen: Rect::new(0, 0, 1440, 960),
        work_area: Rect::new(0, 32, 1440, 840),
        bar_covered: true,
    }));
    assert_eq!(o.geometry(), Rect::new(574, 38, 292, 64));
    bar.open_volume.set(true);
    o.volume_up();
    assert!(!o.is_shown());
    o.brightness_up();
    assert!(o.is_shown());
    o.set_bar_items(None);
    assert!(!o.is_shown());
}
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
#[test]
fn service_only_uses_fixture_levels_and_exact_methods() {
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };
    let (server, client) = async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let s = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let c = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(s), Connection::from_native(c))
    });
    let f = Fixture::new(ShellStyle::default(), Some(server));
    assert!(f.osd.register_service());
    assert!(f.osd.register_service());
    let worker = std::thread::spawn(move || {
        async_io::block_on(async {
            let p = client.proxy(":1.10", PATH, SERVICE);
            p.call::<_, ()>("brightnessDown", &()).await.unwrap();
            p.call::<_, ()>("toggleMicrophoneMute", &()).await.unwrap();
        })
    });
    f.wait(|| worker.is_finished());
    worker.join().unwrap();
    assert_eq!(f.osd.brightness(), 56.);
    assert!(f.osd.microphone_muted());
    assert_eq!(f.osd.icon_name(), "microphone-muted.svg");
    assert!(f.osd.is_shown());
}
#[test]
fn level_track_retargets_native_animation_and_line_geometry() {
    let frames = FrameClients::new(|| {});
    let t = LevelTrack::new(Some(&frames));
    t.set_position(0.2);
    near(t.drawn_position(), 0.2);
    t.set_geometry(
        SizeF {
            width: 200.,
            height: 22.,
        },
        1.25,
    );
    t.set_animated(true);
    t.set_position(1.);
    frames.tick(1_000_000_000);
    frames.tick(1_060_000_000);
    near(t.drawn_position(), 0.9);
    t.set_position(0.);
    frames.tick(1_080_000_000);
    near(t.drawn_position(), 0.9);
    frames.tick(1_200_000_000);
    near(t.drawn_position(), 0.);
    assert_eq!(t.knob_rect().width, 22.);
    t.set_line(true);
    near(t.fill_end(0.333), 66.4);
    assert_eq!(t.knob_rect().x, 0.);
    assert_eq!(t.knob_rect().height, 12.);
}
#[test]
fn native_osd_role_input_shadow_blur_and_hiding() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer,
        },
        input::seat::Seat,
        scene::scene::Scene,
        wm::{
            types::{FocusPolicy, WindowRole},
            window_manager::WindowManager,
        },
    };
    use lawn_toolkit::{
        base::region::Region,
        ui::bitmap::{Bitmap, Format},
    };
    let f = Fixture::new(ShellStyle::default(), None);
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(d.clone(), f.main.event_loop().clone(), Some(seat.clone()));
    let mut window = d
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960));
            native::create_window(t, d.clone(), manager.clone(), 20).unwrap()
        })
        .unwrap();
    let id = window.surface();
    f.osd.volume_up();
    d.mutate(|t| {
        window.set_size(t, f.osd.size());
        let buffer: Rc<dyn SurfaceBuffer> =
            ShellBitmapBuffer::new(Bitmap::new(280, 54, Format::Argb32Premultiplied));
        window.set_buffer(t, buffer, &Region::default());
        native::apply_presentation(t, &mut window, &f.osd, false, None);
        let w = window.window().unwrap();
        assert_eq!(w.role(), WindowRole::Osd);
        assert_eq!(w.focus_policy(), FocusPolicy::NoFocus);
        assert_eq!(window.geometry(), Rect::new(580, 38, 280, 54));
        assert!(seat.focused_surface().is_none());
        let s = t.surface(id).unwrap();
        assert!(s.input_region().unwrap().is_empty());
        assert!(s.casts_shadow());
        assert!(s.glass().enabled);
        assert_eq!(s.background_blur_radius(), 18);
        assert_eq!(s.background_blur_rect(), Rect::new(0, 0, 280, 54));
    })
    .unwrap();
    f.wait(|| !f.osd.is_shown());
    d.mutate(|t| {
        native::apply_presentation(t, &mut window, &f.osd, false, None);
        assert!(window.window().is_none());
    })
    .unwrap();
}

#[test]
fn presence_drives_native_hung_surface_and_does_not_retain_a_dead_bar() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer,
        },
        core::look::{PresenceSpring, PresenceStyle},
        scene::scene::Scene,
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::{
        base::{geometry::RectF, region::Region},
        ui::bitmap::{Bitmap, Format},
    };
    let mut style = ShellStyle::default();
    style.osd.position = OsdPosition::BarItem;
    style.control_center.modules = ModulesStyle::Separate;
    style.osd.presence = Some(PresenceStyle {
        open: PresenceSpring {
            stiffness: 12.,
            duration: 300.,
        },
        close: PresenceSpring {
            stiffness: 12.,
            duration: 300.,
        },
        ..Default::default()
    });
    let f = Fixture::new(style.clone(), None);
    let o = &f.osd;
    let bar = Rc::new(Bar::default());
    let b: Rc<dyn BarItems> = bar.clone();
    o.set_bar_items(Some(&b));
    o.volume_up();
    assert!(o.is_shown());
    assert_eq!(o.presence().value, 0.);
    let frames = &f._frames;
    frames.tick(1_000_000_000);
    frames.tick(
        1_000_000_000 + (style.osd.presence.as_ref().unwrap().open.duration / 2. * 1e6) as u64,
    );
    assert!(o.presence().value > 0. && o.presence().value < 1.);
    frames.tick(
        1_000_000_000 + (style.osd.presence.as_ref().unwrap().open.duration * 1e6) as u64 + 1000,
    );
    assert_eq!(o.presence().value, 1.);
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(d.clone(), f.main.event_loop().clone(), None);
    let mut window = d
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960));
            native::create_window(t, d.clone(), manager.clone(), 30).unwrap()
        })
        .unwrap();
    let id = window.surface();
    let module = RectF::new(0., 0., 292., 64.);
    d.mutate(|t| {
        window.set_size(t, o.size());
        let buffer: Rc<dyn SurfaceBuffer> =
            ShellBitmapBuffer::new(Bitmap::new(292, 64, Format::Argb32Premultiplied));
        window.set_buffer(t, buffer, &Region::default());
        native::apply_presentation(t, &mut window, o, false, Some(module));
        let s = t.surface(id).unwrap();
        assert!(!s.casts_shadow());
        assert!(s.input_region().is_none());
        assert_eq!(s.background_blur_items().len(), 1);
    })
    .unwrap();
    o.dismiss();
    assert!(o.is_closing());
    assert!(o.is_shown());
    assert!(!o.accepts_input());
    d.mutate(|t| {
        native::apply_presentation(t, &mut window, o, false, Some(module));
        assert!(t.surface(id).unwrap().input_region().unwrap().is_empty());
        assert!(window.shown());
    })
    .unwrap();
    frames.tick(3_000_000_000);
    frames.tick(
        3_000_000_000 + (style.osd.presence.as_ref().unwrap().close.duration * 1e6) as u64 + 1000,
    );
    f.wait(|| !o.is_shown());
    o.volume_up();
    assert!(o.is_shown());
    drop(b);
    drop(bar);
    o.set_bar_items(None);
    assert!(!o.is_shown());
}
