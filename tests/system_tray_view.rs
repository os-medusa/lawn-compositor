// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    compositor::menu_model::MenuModel,
    input::evdev_codes::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT},
    shell::menubar::{
        app_menus_view::MenuChoice,
        bar_item::PointerEvent,
        dbus_menu::{Layout, Properties},
        status_notifier_watcher::StatusNotifierWatcher,
        system_tray_model::SystemTrayModel,
        system_tray_view::*,
    },
};
use lawn_toolkit::{
    base::{dbus::Connection, event_loop::EventLoop},
    ui::{
        bitmap::{Bitmap, Format},
        drag::MOVE_ACTION,
        geometry::{Color, PointF, RectF},
    },
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};

struct Host {
    color: Cell<Color>,
    scale: Cell<f64>,
    drag_accepted: Cell<bool>,
    drag: RefCell<Option<TrayDragSource>>,
    calls: RefCell<Vec<&'static str>>,
    popups: RefCell<Vec<(PointF, Option<RectF>)>>,
    current: RefCell<Option<MenuChoice>>,
    theme_path: RefCell<Option<PathBuf>>,
}
impl Default for Host {
    fn default() -> Self {
        Self {
            color: Cell::new(Color::rgb(0xffffff)),
            scale: Cell::new(1.),
            drag_accepted: Cell::new(true),
            drag: Default::default(),
            calls: Default::default(),
            popups: Default::default(),
            current: Default::default(),
            theme_path: Default::default(),
        }
    }
}
impl SystemTrayHost for Host {
    fn close_panels(&self) {
        self.calls.borrow_mut().push("panels");
    }
    fn close_app_menus(&self) {
        self.calls.borrow_mut().push("apps");
    }
    fn close_popups(&self) {
        self.calls.borrow_mut().push("popups");
    }
    fn has_window(&self) -> bool {
        true
    }
    fn scale(&self) -> f64 {
        self.scale.get()
    }
    fn origin(&self) -> PointF {
        PointF { x: 1024.5, y: 30.5 }
    }
    fn available_geometry(&self) -> Option<RectF> {
        Some(RectF {
            x: 0.,
            y: 32.,
            width: 1000.,
            height: 768.,
        })
    }
    fn text_color(&self) -> Color {
        self.color.get()
    }
    fn icon_theme(&self) -> String {
        "synthetic".into()
    }
    fn resolve_theme_icon(&self, _: &str, _: i32, _: f64) -> Option<PathBuf> {
        self.theme_path.borrow().clone()
    }
    fn popup_at(&self, menu: &MenuChoice, at: PointF, available: Option<RectF>) -> bool {
        self.popups.borrow_mut().push((at, available));
        self.current.replace(Some(menu.clone()));
        true
    }
    fn close_popup(&self, menu: &MenuChoice) {
        self.calls.borrow_mut().push("close");
        if self.current.borrow().as_ref().is_some_and(|m| m.same(menu)) {
            self.current.take();
        }
    }
    fn start_drag(&self, _: &TrayItemView, source: TrayDragSource) -> bool {
        self.calls.borrow_mut().push("drag");
        if self.drag_accepted.get() {
            self.drag.replace(Some(source));
            true
        } else {
            false
        }
    }
}
fn until(ev: &EventLoop, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn pointer(button: u32, x: f64, y: f64) -> PointerEvent {
    PointerEvent {
        position: PointF { x, y },
        button,
        click_count: 1,
    }
}
fn click(view: &Rc<TrayItemView>, button: u32) {
    let p = pointer(button, 20., 16.);
    view.pointer_press(p);
    view.pointer_release(p);
}
fn geometry(width: f64) -> RectF {
    RectF {
        x: 100.,
        y: 0.,
        width,
        height: 32.,
    }
}
fn row_id(i: u32) -> String {
    format!(":1.20/Item{i}")
}
fn blank_tray() -> (
    Rc<EventLoop>,
    Rc<StatusNotifierWatcher>,
    Rc<SystemTrayModel>,
    Rc<Host>,
    Rc<SystemTrayView>,
) {
    let ev = EventLoop::new().unwrap();
    let watcher = StatusNotifierWatcher::new(&ev, None);
    let model = SystemTrayModel::new(&ev, &watcher, None, None, Some(Rc::new(|_, _| false)));
    let host = Rc::new(Host::default());
    let tray = SystemTrayView::new(&ev, model.clone(), host.clone());
    (ev, watcher, model, host, tray)
}
#[test]
fn source_right_to_left_stable_rows_strict_drag_and_toolkit_move_animation() {
    let (ev, watcher, model, host, tray) = blank_tray();
    host.scale.set(2.);
    let count = Rc::new(Cell::new(0));
    let c = count.clone();
    let _sub = tray.count_changed.connect(move |_| c.set(c.get() + 1));
    for i in 0..3 {
        watcher.item_registered.emit(row_id(i));
    }
    let a = tray.item(0).unwrap();
    let b = tray.item(1).unwrap();
    let c = tray.item(2).unwrap();
    assert_eq!(tray.count(), 3);
    assert_eq!(tray.preferred_width(), 120.);
    assert!(tray.clips_children());
    assert!(tray.item(-1).is_none() && tray.item(3).is_none());
    tray.layout(geometry(120.));
    assert_eq!(
        [a.geometry().x, b.geometry().x, c.geometry().x],
        [80., 40., 0.]
    );
    assert_eq!(a.geometry().width, 40.);
    assert_eq!(a.name(), format!("tray:{}", row_id(0)));
    assert_eq!(
        a.icon_rect(),
        RectF {
            x: 12.,
            y: 8.,
            width: 16.,
            height: 16.
        }
    );
    model.at(0).unwrap().changed.emit(());
    assert!(Rc::ptr_eq(&a, &tray.item(0).unwrap()));
    assert_eq!(count.get(), 4);
    assert!(!a.can_drop(&[TRAY_ITEM_MIME]));
    a.pointer_press(pointer(BTN_LEFT, 5., 4.));
    a.pointer_move(pointer(BTN_LEFT, 15., 14.)); // strict greater-than, not Euclidean radius
    assert!(a.is_pressed());
    assert!(tray.dragged_item().is_empty());
    a.pointer_move(pointer(BTN_RIGHT, 30., 14.));
    assert!(tray.dragged_item().is_empty());
    a.pointer_move(pointer(BTN_LEFT, 15.01, 14.));
    assert_eq!(tray.dragged_item(), row_id(0));
    assert!(a.icon_hidden());
    assert!(!a.is_pressed());
    assert!(!a.theme_icon_visible());
    assert!(b.can_drop(&[TRAY_ITEM_MIME]));
    assert!(!b.can_drop(&["text/plain"]));
    {
        let drag = host.drag.borrow();
        let drag = drag.as_ref().unwrap();
        assert_eq!(drag.mime_type, TRAY_ITEM_MIME);
        assert_eq!(drag.data, row_id(0));
        assert_eq!(drag.actions, MOVE_ACTION);
        assert_eq!(drag.hot_spot, PointF { x: 8., y: 8. });
        assert_eq!(drag.icon_scale, 2.);
    }
    c.drag_enter();
    assert_eq!(c.drag_update(), MOVE_ACTION);
    assert_eq!(c.drop_action(), MOVE_ACTION);
    assert!(Rc::ptr_eq(&a, &tray.item(2).unwrap()));
    assert_eq!(model.index_of(a.item_id()), 2);
    tray.layout(geometry(120.));
    assert!(tray.animation_running());
    assert_eq!(
        [a.geometry().x, b.geometry().x, c.geometry().x],
        [80., 40., 0.]
    );
    tray.animation_tick(1000);
    tray.animation_tick(50_001_000);
    assert_eq!(
        [a.geometry().x, b.geometry().x, c.geometry().x],
        [70., 45., 5.]
    );
    tray.animation_tick(100_001_000);
    assert_eq!(
        [a.geometry().x, b.geometry().x, c.geometry().x],
        [40., 60., 20.]
    );
    tray.animation_tick(200_001_000);
    assert_eq!(
        [a.geometry().x, b.geometry().x, c.geometry().x],
        [0., 80., 40.]
    );
    assert!(!tray.animation_running());
    let drag = host.drag.take().unwrap();
    (drag.on_finished)(MOVE_ACTION);
    assert!(tray.dragged_item().is_empty());
    assert!(!a.icon_hidden());
    assert!(!b.can_drop(&[TRAY_ITEM_MIME]));
    a.pointer_release(pointer(BTN_LEFT, 15., 14.)); // drag owned pointer, shouldn't activate
    assert_eq!(&*host.calls.borrow(), &["drag"]);
    host.drag_accepted.set(false);
    a.pointer_press(pointer(BTN_LEFT, 20., 16.));
    a.hold_to_drag();
    assert!(tray.dragged_item().is_empty() && !a.icon_hidden() && !a.is_pressed());
    watcher.item_unregistered.emit(row_id(0));
    assert!(!a.visible());
    watcher.item_registered.emit(row_id(0));
    let newer = tray.item(2).unwrap();
    assert!(!Rc::ptr_eq(&newer, &a));
    ev.dispatch().unwrap();
}
fn pixels(w: i32, h: i32, p: u32) -> Rc<Bitmap<'static>> {
    let mut b = Bitmap::new(w, h, Format::Argb32Premultiplied);
    for y in 0..h {
        for x in 0..w {
            b.set_pixel(x, y, p);
        }
    }
    Rc::new(b)
}
#[test]
fn source_monochrome_pixel_thresholds_pixmap_preference_and_current_color() {
    assert!(!is_monochrome_bitmap(&Bitmap::default()));
    assert!(!is_monochrome_bitmap(&pixels(2, 2, 0xf9808080))); // no alpha >=250
    assert!(is_monochrome_bitmap(&pixels(2, 2, 0xff808080)));
    assert!(is_monochrome_bitmap(&pixels(2, 2, 0xff646464)));
    assert!(!is_monochrome_bitmap(&pixels(2, 2, 0xff64645a))); // saturation >=24
    let mut b = (*pixels(2, 2, 0xff808080)).clone();
    b.set_pixel(1, 0, 0xff888888);
    assert!(is_monochrome_bitmap(&b));
    b.set_pixel(1, 0, 0xff898989);
    assert!(!is_monochrome_bitmap(&b));
    b.set_pixel(1, 0, 0x80800000);
    assert!(is_monochrome_bitmap(&b)); // ignored colored AA
    let choices = vec![
        pixels(64, 64, 0xffff0000),
        pixels(8, 8, 0xff0000ff),
        pixels(20, 16, 0xff00ff00),
        pixels(32, 16, 0xff808080),
        pixels(32, 32, 0xffeeeeee),
    ];
    assert_eq!(pick_pixmap(&choices, 16).pixel(0, 0), 0xff00ff00);
    assert_eq!(pick_pixmap(&choices, 24).pixel(0, 0), 0xff808080); // first equal extent
    assert_eq!(pick_pixmap(&choices, 100).pixel(0, 0), 0xffff0000);
    let (_ev, watcher, _model, host, tray) = blank_tray();
    watcher.item_registered.emit(row_id(0));
    let a = tray.item(0).unwrap();
    a.set_icon("preferred", &choices, "/fallback");
    assert_eq!(a.icon_name(), "preferred");
    assert!(a.theme_icon_visible());
    assert!(a.image().is_null());
    host.scale.set(2.);
    a.set_icon("", &[pixels(32, 32, 0xff646464)], "/fallback");
    assert!(a.monochrome());
    assert!(!a.theme_icon_visible());
    assert_eq!((a.image().width(), a.image().height()), (32, 32));
    assert_eq!(a.image().pixel(0, 0), Color::rgb(0xffffff));
    host.color.set(Color::rgb(0).with_alpha(0.85));
    tray.bar_changed();
    assert_eq!(a.image().pixel(0, 0), host.color.get());
    let ghost = a.drag_image(2.);
    assert_eq!(ghost.pixel(0, 0), host.color.get().argb());
    a.set_icon("", &[pixels(32, 32, 0xffff0000)], "");
    assert!(!a.monochrome());
    assert_eq!(a.image().pixel(0, 0), Color::rgb(0xff0000));
}

#[derive(Default)]
struct WireState {
    calls: Vec<String>,
    is_menu: bool,
    passive: bool,
    delay_ms: u64,
}
struct Item(Arc<Mutex<WireState>>);
#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn id(&self) -> &str {
        "fixture"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Tray Fixture"
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        vec![(1, 1, vec![255, 128, 128, 128])]
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        if self.0.lock().unwrap().passive {
            "Passive"
        } else {
            "Active"
        }
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        self.0.lock().unwrap().is_menu
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from("/MenuBar").unwrap()
    }
    fn activate(&self, x: i32, y: i32) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("Activate {x} {y}"));
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("SecondaryActivate {x} {y}"));
    }
    fn context_menu(&self, x: i32, y: i32) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("ContextMenu {x} {y}"));
    }
}
struct Exporter(Arc<Mutex<WireState>>);
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Exporter {
    fn get_layout(&self, id: i32, depth: i32, _properties: Vec<String>) -> (u32, Layout) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("GetLayout {id} {depth}"));
        let child = OwnedValue::try_from(Structure::from((
            1i32,
            Properties::from([(
                "label".into(),
                OwnedValue::try_from(Value::from("_Open")).unwrap(),
            )]),
            Vec::<OwnedValue>::new(),
        )))
        .unwrap();
        (1, (id, Properties::new(), vec![child]))
    }
    async fn about_to_show(&self, id: i32) -> bool {
        let delay = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(format!("AboutToShow {id}"));
            state.delay_ms
        };
        if delay > 0 {
            async_io::Timer::after(Duration::from_millis(delay)).await;
        }
        false
    }
    fn event(&self, id: i32, event_id: String, data: OwnedValue, timestamp: u32) {
        assert_eq!(String::try_from(data).ok().as_deref(), Some(""));
        assert_eq!(timestamp, 0);
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("Event {id} {event_id}"));
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
struct WireFixture {
    ev: Rc<EventLoop>,
    watcher: Rc<StatusNotifierWatcher>,
    model: Rc<SystemTrayModel>,
    host: Rc<Host>,
    tray: Rc<SystemTrayView>,
    state: Arc<Mutex<WireState>>,
    server: Connection,
    _client: Connection,
}
const ITEM_PATH: &str = "/Item0";
impl WireFixture {
    fn new() -> Self {
        let state = Arc::new(Mutex::new(WireState::default()));
        let (client, server) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let server = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.20")
                .unwrap()
                .serve_at(ITEM_PATH, Item(state.clone()))
                .unwrap()
                .serve_at("/MenuBar", Exporter(state.clone()))
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.21")
                .unwrap()
                .build()
                .await
                .unwrap();
            let ready = client
                .call_method(
                    Some(":1.20"),
                    "/org/lawn/Ready",
                    Some("org.lawn.Ready"),
                    "Ping",
                    &(),
                )
                .await
                .unwrap();
            assert!(ready.body().deserialize::<bool>().unwrap());
            (
                Connection::from_native(client),
                Connection::from_native(server),
            )
        });
        let ev = EventLoop::new().unwrap();
        let watcher = StatusNotifierWatcher::new(&ev, None);
        let model = SystemTrayModel::new(
            &ev,
            &watcher,
            Some(client.clone()),
            None,
            Some(Rc::new(|_, _| false)),
        );
        let host = Rc::new(Host::default());
        let tray = SystemTrayView::new(&ev, model.clone(), host.clone());
        watcher.item_registered.emit(row_id(0));
        until(&ev, || {
            model
                .at(0)
                .unwrap()
                .menu()
                .is_some_and(|menu| menu.item(0).is_some_and(|r| r.children_loaded))
        });
        until(&ev, || !model.at(0).unwrap().pixmaps().is_empty());
        tray.layout(geometry(40.));
        Self {
            ev,
            watcher,
            model,
            host,
            tray,
            state,
            server,
            _client: client,
        }
    }
    fn called(&self, s: &str) -> bool {
        self.state.lock().unwrap().calls.iter().any(|c| c == s)
    }
    fn count(&self, s: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| *c == s)
            .count()
    }
    fn calls_except_layout(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| !c.starts_with("GetLayout"))
            .cloned()
            .collect()
    }
    fn notify(&self) {
        async_io::block_on(self.server.emit_signal(
            ITEM_PATH,
            "org.kde.StatusNotifierItem",
            "NewStatus",
            &(),
        ))
        .unwrap();
    }
    fn pump_for(&self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.ev.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
#[test]
fn source_click_wire_coordinates_and_menu_prepare_once_and_dismiss() {
    let f = WireFixture::new();
    let view = f.tray.item(0).unwrap();
    assert!(view.monochrome() && view.geometry().width == 40.);
    click(&view, BTN_LEFT);
    click(&view, BTN_MIDDLE);
    until(&f.ev, || {
        f.called("Activate 1145 47") && f.called("SecondaryActivate 1145 47")
    });
    click(&view, BTN_RIGHT);
    assert!(view.is_plate_shown());
    until(&f.ev, || {
        f.tray.open_menu().is_some() && f.called("Event 0 opened")
    });
    assert_eq!(
        f.host.popups.borrow().as_slice(),
        &[(PointF { x: 103., y: 38. }, f.host.available_geometry())]
    );
    let menu = f.tray.open_menu().unwrap();
    assert_eq!(menu.row_ids(), vec![1]);
    menu.with_menu(|m| assert_eq!(m.items()[0].text, "Open"));
    f.pump_for(300);
    assert_eq!(f.count("AboutToShow 0"), 1);
    assert_eq!(f.count("Event 0 opened"), 1);
    click(&view, BTN_RIGHT);
    assert!(f.tray.open_menu().is_none() && !view.is_plate_shown());
    until(&f.ev, || f.called("Event 0 closed"));
    assert_eq!(f.count("Event 0 closed"), 1);
    assert_eq!(
        f.calls_except_layout()
            .into_iter()
            .filter(|c| c.starts_with("AboutToShow") || c.starts_with("Event"))
            .collect::<Vec<_>>(),
        vec!["AboutToShow 0", "Event 0 opened", "Event 0 closed"]
    );
    assert_eq!(
        &*f.host.calls.borrow(),
        &["popups", "popups", "panels", "apps", "close"]
    );
    f.state.lock().unwrap().is_menu = true;
    f.notify();
    until(&f.ev, || f.model.at(0).unwrap().item_is_menu());
    click(&view, BTN_LEFT);
    until(&f.ev, || f.tray.open_menu().is_some());
    assert_eq!(f.count("Activate 1145 47"), 1);
    // Native host outside dismissal sends the same close exactly once.
    let menu = f.host.current.take().unwrap();
    menu.closed();
    assert!(!view.is_plate_shown() && f.tray.open_menu().is_none());
}
#[test]
fn source_menu_wait_fallback_retired_rows_and_passive_filter() {
    let f = WireFixture::new();
    let old = f.tray.item(0).unwrap();
    f.state.lock().unwrap().delay_ms = 650;
    let start = Instant::now();
    click(&old, BTN_RIGHT);
    assert!(old.is_plate_shown() && f.tray.open_menu().is_none());
    f.pump_for(100);
    assert!(f.tray.open_menu().is_none()); // delayed exporter, no premature display
    until(&f.ev, || f.tray.open_menu().is_some());
    assert!(start.elapsed() >= MENU_WAIT);
    // Source owner loss detaches menu instead of sending to dead service.
    f.watcher.item_unregistered.emit(row_id(0));
    assert_eq!(f.tray.count(), 0);
    assert!(!old.visible());
    assert!(f.tray.open_menu().is_none() && !old.is_plate_shown());
    f.pump_for(700);
    assert!(f.tray.open_menu().is_none());
    assert_eq!(f.host.popups.borrow().len(), 1);
    assert_eq!(f.count("Event 0 closed"), 0);
    f.watcher.item_registered.emit(row_id(0));
    until(&f.ev, || f.model.at(0).unwrap().menu().is_some());
    let current = f.tray.item(0).unwrap();
    assert!(!Rc::ptr_eq(&old, &current));
    f.state.lock().unwrap().passive = true;
    f.notify();
    until(&f.ev, || f.tray.count() == 0);
    assert_eq!(f.model.count(), 1);
    assert!(!current.visible());
    f.state.lock().unwrap().passive = false;
    f.notify();
    until(&f.ev, || f.tray.count() == 1);
    assert!(!Rc::ptr_eq(&current, &f.tray.item(0).unwrap()));
    let view = f.tray.item(0).unwrap();
    f.tray.layout(geometry(40.)); // original fixture frame() after a new row
    click(&view, BTN_RIGHT);
    assert!(view.is_plate_shown());
    f.tray.close_menu();
    f.pump_for(750);
    assert!(f.tray.open_menu().is_none() && !view.is_plate_shown());
    assert_eq!(f.host.popups.borrow().len(), 1);
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "lawn-tray-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn source_async_icon_probe_uses_toolkit_and_cancels_replaced_job() {
    let f = Directory::new();
    let path = f.0.join("gray.png");
    assert!(pixels(8, 8, 0xffaaaaaa).save_png(&path));
    let (ev, watcher, _model, host, tray) = blank_tray();
    host.theme_path.replace(Some(path.clone()));
    watcher.item_registered.emit(row_id(0));
    let view = tray.item(0).unwrap();
    view.set_icon("sample", &[], "");
    until(&ev, || view.probed_key() == "name:sample");
    assert!(view.monochrome() && view.theme_icon_visible());
    assert_eq!(view.theme_icon_color(), Some(host.color.get()));
    assert!(view.image().is_null());
    let ghost = view.drag_image(1.);
    assert_eq!(ghost.pixel(0, 0), host.color.get().argb());
    view.set_icon(path.to_str().unwrap(), &[], "");
    until(&ev, || !view.image().is_null());
    assert_eq!(view.icon_file(), path.to_str().unwrap());
    assert!(view.monochrome() && !view.theme_icon_visible());
    // Replace before the foreground worker callback can run. Drop cancels
    // the Toolkit Job; old theme classification never changes the new icon.
    view.set_icon("pending", &[], "");
    view.set_icon("", &[pixels(16, 16, 0xffff0000)], "");
    lawn_compositor::shell::common::file_thread::wait_for_file_thread();
    for _ in 0..5 {
        ev.dispatch().unwrap();
    }
    assert!(!view.monochrome() && view.probed_key().is_empty());
    assert_eq!(view.image().pixel(0, 0), Color::rgb(0xff0000));
}
#[test]
fn source_runtime_attaches_tray_to_actual_panel_and_model() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        input::seat::Seat,
        scene::scene::Scene,
        shell::{
            common::{
                applications::RegistryApplications, process_info::ProcessCommand,
                task_manager::TaskManager, wm_task_windows::WmTaskWindows,
            },
            menubar::menu_bar_runtime::MenuBarRuntime,
        },
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::{
        base::{application_registry::ApplicationRegistry, geometry::Rect},
        ui::theme::Theme,
    };
    let f = Directory::new();
    let ev = EventLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let wm = WindowManager::new(dispatcher.clone(), ev.clone(), Some(Seat::new()));
    dispatcher
        .mutate(|t| wm.set_output_bounds(t, Rect::new(0, 0, 800, 600)))
        .unwrap();
    let registry = ApplicationRegistry::create(&ev, vec![f.0.clone()], vec![]);
    let apps = RegistryApplications::with_registry(&ev, registry, vec![]);
    let windows = dispatcher
        .mutate(|t| WmTaskWindows::new(t, wm.clone()))
        .unwrap();
    let tasks = TaskManager::new(
        windows,
        apps,
        Some(Rc::new(|_| ProcessCommand::default())),
        Some(Rc::new(|_| 0)),
    );
    until(&ev, || tasks.is_ready());
    let runtime = dispatcher
        .mutate(|t| {
            MenuBarRuntime::new(
                t,
                &ev,
                dispatcher.clone(),
                wm.clone(),
                tasks,
                57,
                None,
                f.0.join("bar.conf"),
                None,
                Theme::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(runtime.geometry(), Rect::new(0, 0, 800, 32));
    let host = Rc::new(Host::default());
    let frames = Rc::new(Cell::new(0));
    let fc = frames.clone();
    let _frame = runtime
        .frame_requested
        .connect(move |_| fc.set(fc.get() + 1));
    runtime.attach_system_tray_host(Some(host));
    let tray = runtime.system_tray_view().unwrap();
    runtime.menu_bar().watcher().item_registered.emit(row_id(0));
    assert_eq!(runtime.menu_bar().system_tray().count(), 1);
    assert_eq!(tray.count(), 1);
    tray.layout(geometry(40.));
    let before = frames.get();
    tray.changed.emit(());
    assert_eq!(frames.get(), before + 1);
    runtime.attach_system_tray_host(None);
    assert!(runtime.system_tray_view().is_none());
    let before = frames.get();
    tray.changed.emit(());
    assert_eq!(frames.get(), before); // old owner subscription detached
}
