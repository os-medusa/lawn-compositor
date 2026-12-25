// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Original GtkMenuTest scenarios over exact typed GTK D-Bus interface/signatures.
use lawn_compositor::{
    compositor::menu_model::{GtkMenuAddress, MenuItem, MenuModel, MenuRole, MenuToggle},
    shell::menubar::{dbus_menu::Properties, gtk_menu::GtkMenu},
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop};
use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::zvariant::{OwnedValue, Signature, Structure, Value};
type Menus = Vec<(u32, u32, Vec<Properties>)>;
type Desc = (bool, Signature, Vec<OwnedValue>);
fn val<T: Into<Value<'static>>>(v: T) -> OwnedValue {
    OwnedValue::try_from(v.into()).unwrap()
}
fn props(label: &'static str, action: &'static str) -> Properties {
    let mut p = Properties::from([("label".into(), val(label))]);
    if !action.is_empty() {
        p.insert("action".into(), val(action));
    }
    p
}
fn link(g: u32, m: u32) -> OwnedValue {
    OwnedValue::try_from(Structure::from((g, m))).unwrap()
}
fn submenu(label: &'static str, g: u32) -> Properties {
    let mut p = props(label, "");
    p.insert(":submenu".into(), link(g, 0));
    p
}
#[derive(Default)]
struct MenuState {
    menus: Menus,
    starts: Vec<u32>,
    ends: Vec<u32>,
}
#[derive(Clone)]
struct ExportMenus(Arc<Mutex<MenuState>>);
#[zbus::interface(name = "org.gtk.Menus")]
impl ExportMenus {
    fn start(&self, groups: Vec<u32>) -> Menus {
        let mut s = self.0.lock().unwrap();
        s.starts.extend(groups.iter().copied());
        s.menus
            .iter()
            .filter(|(g, _, _)| groups.contains(g))
            .cloned()
            .collect()
    }
    fn end(&self, groups: Vec<u32>) {
        self.0.lock().unwrap().ends.extend(groups);
    }
}
#[derive(Default)]
struct ActionState {
    described: HashMap<String, Desc>,
    called: Vec<(String, Vec<OwnedValue>)>,
    set: Vec<(String, bool)>,
}
#[derive(Clone)]
struct ExportActions(Arc<Mutex<ActionState>>);
#[zbus::interface(name = "org.gtk.Actions")]
impl ExportActions {
    fn describe_all(&self) -> HashMap<String, Desc> {
        self.0.lock().unwrap().described.clone()
    }
    fn activate(&self, action_name: String, parameter: Vec<OwnedValue>, platform_data: Properties) {
        assert!(platform_data.is_empty());
        self.0.lock().unwrap().called.push((action_name, parameter));
    }
    fn set_state(&self, action_name: String, value: OwnedValue, platform_data: Properties) {
        assert!(platform_data.is_empty());
        self.0
            .lock()
            .unwrap()
            .set
            .push((action_name, bool::try_from(value).unwrap()));
    }
}
fn description(enabled: bool, sig: &str, state: Vec<OwnedValue>) -> Desc {
    (enabled, Signature::try_from(sig).unwrap(), state)
}
struct F {
    ev: Rc<EventLoop>,
    menu: Option<Rc<GtkMenu>>,
    menubar: ExportMenus,
    app_menu: ExportMenus,
    app: ExportActions,
    win: ExportActions,
    exporter: Connection,
}
impl F {
    fn new(
        menus: Menus,
        app_menu: Menus,
        app: HashMap<String, Desc>,
        win: HashMap<String, Desc>,
    ) -> Self {
        let ev = EventLoop::new().unwrap();
        let menubar = ExportMenus(Arc::new(Mutex::new(MenuState {
            menus,
            ..Default::default()
        })));
        let app_menu = ExportMenus(Arc::new(Mutex::new(MenuState {
            menus: app_menu,
            ..Default::default()
        })));
        let app = ExportActions(Arc::new(Mutex::new(ActionState {
            described: app,
            ..Default::default()
        })));
        let win = ExportActions(Arc::new(Mutex::new(ActionState {
            described: win,
            ..Default::default()
        })));
        let (client, exporter) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let exp = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.20")
                .unwrap()
                .serve_at("/menubar", menubar.clone())
                .unwrap()
                .serve_at("/appmenu", app_menu.clone())
                .unwrap()
                .serve_at("/app", app.clone())
                .unwrap()
                .serve_at("/win", win.clone())
                .unwrap()
                .build()
                .await
                .unwrap();
            let cli = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.21")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(cli), Connection::from_native(exp))
        });
        let addr = GtkMenuAddress {
            bus_name: ":1.20".into(),
            menubar_path: "/menubar".into(),
            app_menu_path: "/appmenu".into(),
            application_path: "/app".into(),
            window_path: "/win".into(),
        };
        let menu = GtkMenu::new(&ev, &client, addr);
        Self {
            ev,
            menu: Some(menu),
            menubar,
            app_menu,
            app,
            win,
            exporter,
        }
    }
    fn m(&self) -> &GtkMenu {
        self.menu.as_ref().unwrap()
    }
    fn wait(&self, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            self.ev.dispatch().unwrap();
            assert!(
                Instant::now() < end,
                "timeout; starts {:?}",
                self.menubar.0.lock().unwrap().starts
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn emit<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, p: &str, iface: &str, b: &B) {
        async_io::block_on(self.exporter.emit_signal(p, iface, "Changed", b)).unwrap();
    }
    fn entry(&self, id: i32, label: &str) -> Option<MenuItem> {
        self.m().item(id)?.children.into_iter().find_map(|id| {
            self.m()
                .item(id)
                .filter(|it| !it.separator && it.label == label)
        })
    }
    fn labels(&self, id: i32) -> Vec<String> {
        self.m()
            .item(id)
            .unwrap()
            .children
            .into_iter()
            .map(|id| {
                let it = self.m().item(id).unwrap();
                if it.separator { "-".into() } else { it.label }
            })
            .collect()
    }
}
#[test]
fn gtk_menus_actions_sections_radio_namespace_shortcut_and_changes() {
    let mut new = props("_New", "app.new");
    new.insert("accel".into(), val("<Primary><Shift>n"));
    let mut small = props("Small", "win.size");
    small.insert("target".into(), val("small"));
    let mut large = props("Large", "win.size");
    large.insert("target".into(), val("large"));
    let mut missing = props("Missing", "app.missing");
    missing.insert("hidden-when".into(), val("action-missing"));
    let menus = vec![
        (0, 0, vec![submenu("_File", 1), submenu("_View", 2)]),
        (
            1,
            0,
            vec![new, Properties::from([(":section".into(), link(1, 1))])],
        ),
        (1, 1, vec![props("_Quit", "app.quit")]),
        (
            2,
            0,
            vec![
                props("Wrap", "win.wrap"),
                small,
                large,
                missing,
                Properties::from([
                    (":section".into(), link(2, 1)),
                    ("action-namespace".into(), val("win")),
                ]),
            ],
        ),
        (2, 1, vec![props("Zoom", "zoom")]),
    ];
    let f = F::new(
        menus,
        vec![(0, 0, vec![props("_About", "app.about")])],
        HashMap::from([
            ("new".into(), description(true, "", vec![])),
            ("quit".into(), description(false, "", vec![])),
            ("about".into(), description(true, "", vec![])),
        ]),
        HashMap::from([
            ("wrap".into(), description(true, "", vec![val(true)])),
            ("size".into(), description(true, "s", vec![val("large")])),
            ("zoom".into(), description(true, "", vec![])),
        ]),
    );
    f.wait(|| f.m().root().children_loaded && f.m().root().children.len() == 3);
    let starts = f.menubar.0.lock().unwrap().starts.clone();
    for g in [0, 1, 2] {
        assert!(starts.contains(&g));
    }
    let app = f.m().item(f.m().root().children[0]).unwrap();
    assert_eq!(app.role, MenuRole::Application);
    assert_eq!(f.labels(app.id), vec!["_About"]);
    let file = f.entry(0, "_File").unwrap();
    assert!(file.has_submenu && file.children_loaded);
    assert_eq!(f.labels(file.id), vec!["_New", "-", "_Quit", "-"]);
    let new = f.entry(file.id, "_New").unwrap();
    assert_eq!(new.shortcut, vec![vec!["Control", "Shift", "n"]]);
    assert!(new.enabled);
    let quit = f.entry(file.id, "_Quit").unwrap();
    assert!(!quit.enabled);
    let view = f.entry(0, "_View").unwrap();
    let wrap = f.entry(view.id, "Wrap").unwrap();
    assert_eq!((wrap.toggle, wrap.toggle_state), (MenuToggle::Checkmark, 1));
    let small = f.entry(view.id, "Small").unwrap();
    assert_eq!((small.toggle, small.toggle_state), (MenuToggle::Radio, 0));
    assert_eq!(f.entry(view.id, "Large").unwrap().toggle_state, 1);
    assert!(!f.entry(view.id, "Missing").unwrap().visible);
    let zoom = f.entry(view.id, "Zoom").unwrap();
    assert!(zoom.enabled);
    for id in [small.id, zoom.id, new.id] {
        f.m().activate(id);
    }
    f.wait(|| {
        f.win.0.lock().unwrap().called.len() == 2 && f.app.0.lock().unwrap().called.len() == 1
    });
    let call = f
        .win
        .0
        .lock()
        .unwrap()
        .called
        .iter()
        .find(|(k, _)| k == "size")
        .unwrap()
        .1[0]
        .try_clone()
        .unwrap();
    assert_eq!(String::try_from(call).unwrap(), "small");
    f.emit(
        "/app",
        "org.gtk.Actions",
        &(
            Vec::<String>::new(),
            HashMap::from([("quit", true)]),
            Properties::new(),
            HashMap::<String, Desc>::new(),
        ),
    );
    f.wait(|| f.m().item(quit.id).unwrap().enabled);
    f.emit(
        "/menubar",
        "org.gtk.Menus",
        &vec![(1u32, 1u32, 0u32, 1u32, vec![props("E_xit", "app.quit")])],
    );
    f.wait(|| f.m().item(quit.id).unwrap().label == "E_xit");
    f.menubar
        .0
        .lock()
        .unwrap()
        .menus
        .push((3, 0, vec![props("_Contents", "app.help")]));
    f.emit(
        "/menubar",
        "org.gtk.Menus",
        &vec![(0u32, 0u32, 2u32, 0u32, vec![submenu("_Help", 3)])],
    );
    f.wait(|| {
        f.entry(0, "_Help")
            .is_some_and(|it| it.children_loaded && it.children.len() == 1)
    });
    assert!(
        !f.entry(f.entry(0, "_Help").unwrap().id, "_Contents")
            .unwrap()
            .enabled
    );
}
#[test]
fn opened_submenu_action_changes_and_end_unsubscribes_groups() {
    use std::cell::Cell;
    let mut recent = submenu("Open _Recent", 1);
    recent.insert("submenu-action".into(), val("app.recent"));
    let mut f = F::new(
        vec![(0, 0, vec![recent]), (1, 0, vec![])],
        vec![],
        HashMap::from([("recent".into(), description(true, "", vec![val(false)]))]),
        HashMap::new(),
    );
    f.wait(|| f.m().root().children.len() == 1);
    let id = f.m().root().children[0];
    let done = Rc::new(Cell::new(false));
    let d = done.clone();
    let _sub = f.m().signals().menu_updated.connect(move |which| {
        if which == id {
            d.set(true)
        }
    });
    f.m().about_to_show(id);
    f.wait(|| {
        f.app
            .0
            .lock()
            .unwrap()
            .set
            .contains(&("recent".into(), true))
            && done.get()
    });
    f.m().closed(id);
    f.wait(|| {
        f.app
            .0
            .lock()
            .unwrap()
            .set
            .contains(&("recent".into(), false))
    });
    f.menu.take();
    f.wait(|| {
        f.menubar.0.lock().unwrap().ends.len() == 2 && f.app_menu.0.lock().unwrap().ends.len() == 1
    });
}
