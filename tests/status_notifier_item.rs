// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Source SystemTrayTest icon preference, pixel bounds and menu/activation wire.
use lawn_compositor::{
    compositor::menu_model::MenuModel,
    shell::menubar::{
        dbus_menu::{Layout, Properties},
        status_notifier_item::StatusNotifierItem,
    },
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop};
use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};
const PATH: &str = "/StatusNotifierItem";
const INTERFACE: &str = "org.kde.StatusNotifierItem";
type Pixmap = (i32, i32, Vec<u8>);
struct Data {
    icon: String,
    theme: String,
    menu: OwnedObjectPath,
    calls: Vec<String>,
}
struct Item(Arc<Mutex<Data>>);
#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn id(&self) -> &str {
        "fake"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Example"
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        self.0.lock().unwrap().icon.clone()
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        self.0.lock().unwrap().theme.clone()
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        vec![
            (
                2,
                2,
                vec![
                    255, 255, 0, 0, 128, 255, 255, 255, 255, 255, 0, 0, 255, 255, 0, 0,
                ],
            ),
            (5, 5, vec![0, 0, 0, 0]),
            (4097, 1, vec![0; 8]),
        ]
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        ("".into(), vec![], "Tip".into(), "ignored".into())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        self.0.lock().unwrap().menu.clone()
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
    fn scroll(&self, delta: i32, orientation: String) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("Scroll {delta} {orientation}"));
    }
    fn context_menu(&self, x: i32, y: i32) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("ContextMenu {x} {y}"));
    }
}
struct ExportMenu(Arc<Mutex<Data>>);
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl ExportMenu {
    fn get_layout(&self, id: i32, depth: i32, _p: Vec<String>) -> (u32, Layout) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("GetLayout {id} {depth}"));
        let child = OwnedValue::try_from(Structure::from((
            1i32,
            Properties::from([
                (
                    "label".into(),
                    OwnedValue::try_from(Value::from("_File")).unwrap(),
                ),
                (
                    "children-display".into(),
                    OwnedValue::try_from(Value::from("submenu")).unwrap(),
                ),
            ]),
            Vec::<OwnedValue>::new(),
        )))
        .unwrap();
        (1, (id, Properties::new(), vec![child]))
    }
    fn about_to_show(&self, id: i32) -> bool {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("AboutToShow {id}"));
        false
    }
}
struct F {
    ev: Rc<EventLoop>,
    item: Rc<StatusNotifierItem>,
    data: Arc<Mutex<Data>>,
    server: Connection,
}
impl F {
    fn new(icon: &str, theme: &str, menu: &str, exists: Rc<dyn Fn(&str, &str) -> bool>) -> Self {
        let ev = EventLoop::new().unwrap();
        let data = Arc::new(Mutex::new(Data {
            icon: icon.into(),
            theme: theme.into(),
            menu: OwnedObjectPath::try_from(menu).unwrap(),
            calls: Vec::new(),
        }));
        let d = data.clone();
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
                .serve_at(PATH, Item(d.clone()))
                .unwrap()
                .serve_at("/MenuBar", ExportMenu(d))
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
            (
                Connection::from_native(client),
                Connection::from_native(server),
            )
        });
        let item = StatusNotifierItem::new(
            &ev,
            Some(client),
            ":1.20/StatusNotifierItem".into(),
            None,
            exists,
        );
        Self {
            ev,
            item,
            data,
            server,
        }
    }
    fn wait(&self, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            self.ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn changed(&self) {
        async_io::block_on(self.server.emit_signal(PATH, INTERFACE, "NewIcon", &())).unwrap();
    }
}
#[test]
fn source_pixmaps_bounded_network_argb_and_activation_geometry() {
    let f = F::new(
        "known-icon",
        "/nonexistent/icons/",
        "/NO_DBUSMENU",
        Rc::new(|n, _| n == "known-icon-symbolic"),
    );
    let i = &f.item;
    f.wait(|| !i.pixmaps().is_empty());
    assert_eq!(i.title(), "Example");
    assert_eq!(i.tool_tip(), "Tip");
    assert_eq!(i.icon_name(), "known-icon-symbolic");
    assert_eq!(i.icon_theme_path(), "/nonexistent/icons");
    assert!(i.menu().is_none());
    assert_eq!(i.pixmaps().len(), 1);
    assert_eq!(i.pixmaps()[0].pixel(0, 0), 0xffff0000);
    assert_eq!(i.pixmaps()[0].pixel(1, 0), 0x80808080);
    i.activate(12, 34);
    i.secondary_activate(56, 78);
    i.scroll(120, "vertical");
    i.request_context_menu(1, 2);
    f.wait(|| f.data.lock().unwrap().calls.len() >= 4);
    let calls = &f.data.lock().unwrap().calls;
    for c in [
        "Activate 12 34",
        "SecondaryActivate 56 78",
        "Scroll 120 vertical",
        "ContextMenu 1 2",
    ] {
        assert!(calls.contains(&c.into()));
    }
}
struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn source_icon_directory_first_new_icon_and_menu_import() {
    let d = Dir(std::env::temp_dir().join(format!("lawn-tray-icons-{}", std::process::id())));
    fs::create_dir(&d.0).unwrap();
    let icon = d.0.join("app_tray_mono.png");
    fs::write(&icon, b"png").unwrap();
    let f = F::new(
        "app_tray_mono",
        &format!("{}/", d.0.display()),
        "/MenuBar",
        Rc::new(|n, _| n == "app_tray_mono" || n == "other"),
    );
    f.wait(|| !f.item.title().is_empty());
    assert_eq!(f.item.icon_name(), icon.to_string_lossy());
    f.data.lock().unwrap().icon = "other".into();
    f.changed();
    f.wait(|| f.item.icon_name() == "other");
    let m = f.item.menu().unwrap();
    m.prepare(0);
    f.wait(|| {
        m.root().children_loaded
            && f.data
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|s| s == "AboutToShow 0")
    });
    assert_eq!(m.item(1).unwrap().label, "_File");
}
