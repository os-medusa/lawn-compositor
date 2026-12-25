// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source menubar_test.cpp DBusMenuTest; in-process authenticated zbus peers.
use lawn_compositor::{
    compositor::menu_model::{MenuModel, MenuToggle},
    shell::menubar::dbus_menu::{DBusMenu, INTERFACE, Layout, Properties},
};
use lawn_toolkit::{
    base::{dbus::Connection, event_loop::EventLoop},
    ui::bitmap::{Bitmap, Format},
};
use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::zvariant::{OwnedValue, Structure, Value};
fn prop<T: Into<Value<'static>>>(k: &str, v: T) -> (String, OwnedValue) {
    (k.into(), OwnedValue::try_from(v.into()).unwrap())
}
fn child(id: i32, p: Properties) -> OwnedValue {
    OwnedValue::try_from(Structure::from((id, p, Vec::<OwnedValue>::new()))).unwrap()
}
fn sub(id: i32, name: &'static str) -> OwnedValue {
    child(
        id,
        Properties::from([prop("label", name), prop("children-display", "submenu")]),
    )
}
fn layout(id: i32, children: Vec<OwnedValue>) -> Layout {
    (id, Properties::new(), children)
}
#[derive(Default)]
struct State {
    layouts: HashMap<i32, Layout>,
    calls: Vec<String>,
}
#[derive(Clone)]
struct Exporter(Arc<Mutex<State>>);
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Exporter {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _properties: Vec<String>,
    ) -> (u32, Layout) {
        let mut s = self.0.lock().unwrap();
        s.calls
            .push(format!("GetLayout {parent_id} {recursion_depth}"));
        let v = s
            .layouts
            .get(&parent_id)
            .map(|(_, _, c)| c.iter().map(|v| v.try_clone().unwrap()).collect())
            .unwrap_or_default();
        (1, layout(parent_id, v))
    }
    fn about_to_show(&self, id: i32) -> bool {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("AboutToShow {id}"));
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
struct Authority;
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    fn get_name_owner(&self, name: String) -> String {
        assert_eq!(name, ":1.20");
        name
    }
}
const PATH: &str = "/MenuBar";
struct F {
    ev: Rc<EventLoop>,
    menu: Rc<DBusMenu>,
    state: Arc<Mutex<State>>,
    exporter: Connection,
    client: Connection,
}
impl F {
    fn new(layouts: HashMap<i32, Layout>) -> Self {
        let ev = EventLoop::new().unwrap();
        let state = Arc::new(Mutex::new(State {
            layouts,
            calls: vec![],
        }));
        let exp = Exporter(state.clone());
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
                .serve_at(PATH, exp)
                .unwrap()
                .serve_at("/org/freedesktop/DBus", Authority)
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
        let menu = DBusMenu::new(&ev, &client, ":1.20", PATH);
        Self {
            ev,
            state,
            exporter,
            client,
            menu,
        }
    }
    fn wait(&self, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            self.ev.dispatch().unwrap();
            assert!(
                Instant::now() < end,
                "timeout calls={:?}",
                self.state.lock().unwrap().calls
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn called(&self, k: &str) -> bool {
        self.state.lock().unwrap().calls.iter().any(|x| x == k)
    }
    fn set(&self, id: i32, children: Vec<OwnedValue>) {
        self.state
            .lock()
            .unwrap()
            .layouts
            .insert(id, layout(id, children));
    }
    fn emit<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, m: &str, b: &B) {
        async_io::block_on(self.exporter.emit_signal(PATH, INTERFACE, m, b)).unwrap();
    }
    fn changed(&self, id: i32) {
        self.emit("LayoutUpdated", &(2u32, id));
    }
}
#[test]
fn fetch_one_level_properties_events_and_remove_children() {
    let f = F::new(HashMap::from([
        (0, layout(0, vec![sub(1, "_File"), sub(2, "_Edit")])),
        (
            1,
            layout(
                1,
                vec![
                    child(
                        10,
                        Properties::from([
                            prop("label", "_Open"),
                            prop("shortcut", vec![vec!["Control", "o"]]),
                        ]),
                    ),
                    child(11, Properties::from([prop("type", "separator")])),
                    child(
                        12,
                        Properties::from([
                            prop("label", "Wrap"),
                            prop("toggle-type", "checkmark"),
                            prop("toggle-state", 1i32),
                            prop("enabled", false),
                        ]),
                    ),
                ],
            ),
        ),
    ]));
    let m = &f.menu;
    f.wait(|| m.root().children_loaded);
    assert_eq!(m.root().children, vec![1, 2]);
    assert_eq!(m.item(1).unwrap().label, "_File");
    assert!(!m.item(1).unwrap().children_loaded);
    m.about_to_show(1);
    f.wait(|| m.item(1).unwrap().children_loaded && f.called("Event 1 opened"));
    assert!(f.called("GetLayout 0 1") && f.called("AboutToShow 1"));
    assert_eq!(m.item(10).unwrap().shortcut, vec![vec!["Control", "o"]]);
    assert!(m.item(11).unwrap().separator);
    assert_eq!(m.item(12).unwrap().toggle, MenuToggle::Checkmark);
    assert!(!m.item(12).unwrap().enabled);
    f.emit(
        "ItemsPropertiesUpdated",
        &(
            vec![(
                12,
                Properties::from([prop("enabled", true), prop("label", "Wrap Lines")]),
            )],
            vec![(10, vec!["shortcut"])],
        ),
    );
    f.wait(|| m.item(12).unwrap().enabled);
    assert_eq!(m.item(12).unwrap().label, "Wrap Lines");
    assert!(m.item(10).unwrap().shortcut.is_empty());
    m.activate(10);
    m.closed(1);
    f.wait(|| f.called("Event 10 clicked") && f.called("Event 1 closed"));
    f.set(0, vec![sub(2, "_Edit")]);
    f.changed(0);
    f.wait(|| m.item(1).is_none());
    assert!(m.item(10).is_none());
}
#[test]
fn whole_layout_resets_defaults_but_preserves_type_and_breaks_cycles() {
    let f = F::new(HashMap::from([(
        0,
        layout(
            0,
            vec![child(
                1,
                Properties::from([
                    prop("label", "_Open"),
                    prop("enabled", false),
                    prop("shortcut", vec![vec!["Control", "o"]]),
                    prop("toggle-type", "radio"),
                    prop("children-display", "submenu"),
                ]),
            )],
        ),
    )]));
    let m = &f.menu;
    f.wait(|| m.item(1).is_some());
    f.set(
        0,
        vec![child(
            1,
            Properties::from([prop("label", "_Open"), prop("toggle-type", "checkmark")]),
        )],
    );
    f.changed(0);
    f.wait(|| m.item(1).unwrap().enabled);
    assert!(m.item(1).unwrap().shortcut.is_empty());
    assert_eq!(m.item(1).unwrap().toggle, MenuToggle::Radio);
    f.set(
        1,
        vec![
            sub(0, "cycle"),
            sub(1, "self"),
            sub(2, "Sub"),
            sub(2, "duplicate"),
        ],
    );
    m.prepare(1);
    f.wait(|| m.item(1).unwrap().children_loaded);
    assert_eq!(m.item(1).unwrap().children, vec![2]);
    f.set(2, vec![sub(1, "ancestor")]);
    m.prepare(2);
    f.wait(|| m.item(2).unwrap().children_loaded);
    assert!(m.item(2).unwrap().children.is_empty());
}
#[test]
fn root_update_refreshes_open_descendants_and_marks_closed_descendant_stale() {
    let f = F::new(HashMap::from([
        (0, layout(0, vec![sub(1, "File"), sub(2, "Edit")])),
        (1, layout(1, vec![sub(10, "Open")])),
        (2, layout(2, vec![sub(20, "Copy")])),
    ]));
    let m = &f.menu;
    f.wait(|| m.root().children_loaded);
    m.about_to_show(1);
    m.prepare(2);
    f.wait(|| m.item(1).unwrap().children_loaded && m.item(2).unwrap().children_loaded);
    f.set(1, vec![sub(11, "New")]);
    f.set(2, vec![sub(21, "Paste")]);
    f.changed(0);
    f.wait(|| m.item(11).is_some() && !m.item(2).unwrap().children_loaded);
    assert!(m.item(10).is_none());
    assert_eq!(m.item(2).unwrap().children, vec![20]);
    m.prepare(2);
    f.wait(|| m.item(21).is_some());
    m.closed(1);
    f.set(1, vec![sub(12, "Close")]);
    f.changed(0);
    f.wait(|| !m.item(1).unwrap().children_loaded);
    assert_eq!(m.item(1).unwrap().children, vec![11]);
    m.prepare(1);
    f.wait(|| m.item(12).is_some());
}
#[test]
fn icon_decode_is_async_bounded_and_utf8_truncation_keeps_boundary() {
    let mut bmp = Bitmap::new(4, 4, Format::Argb32Premultiplied);
    bmp.fill(0xffff0000);
    let png = bmp.encode_png().unwrap();
    let mut huge = png.clone();
    huge[16..20].copy_from_slice(&100000u32.to_be_bytes());
    let f = F::new(HashMap::from([(
        0,
        layout(
            0,
            vec![
                child(
                    1,
                    Properties::from([
                        prop("icon-data", png),
                        prop("label", "ю".repeat(3000) + "-"),
                    ]),
                ),
                child(2, Properties::from([prop("icon-data", huge)])),
            ],
        ),
    )]));
    f.wait(|| f.menu.item(1).and_then(|x| x.icon).is_some());
    let it = f.menu.item(1).unwrap();
    assert_eq!(it.label.len(), 4096);
    let bmp = it.icon.unwrap();
    assert_eq!(bmp.width(), 4);
    assert_eq!(bmp.pixel(1, 1), 0xffff0000);
    assert!(f.menu.item(2).unwrap().icon.is_none());
}

mod application {
    use super::{F, HashMap, PATH, Properties, child, layout, prop, sub};
    use lawn_compositor::{
        compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        shell::common::{
            applications::RegistryApplications, process_info::ProcessCommand,
            task_manager::TaskManager, wm_task_windows::WmTaskWindows,
        },
        wm::{
            window::Window,
            window_manager::{WindowInit, WindowManager},
        },
    };
    use lawn_toolkit::base::{
        application_registry::ApplicationRegistry,
        geometry::{Rect, Size},
    };
    use std::{
        cell::RefCell,
        fs,
        path::PathBuf,
        rc::Rc,
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::{Duration, Instant},
    };
    struct Fixture {
        main: MainLoop,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        _scene: Scene,
        path: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "lawn-task-model-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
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
                .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
                .unwrap();
            let f = Self {
                main,
                dispatcher,
                manager,
                _scene: scene,
                path,
            };
            f.editor("Editor");
            fs::write(
                f.path.join("org.example.Viewer.desktop"),
                "[Desktop Entry]\nType=Application\nName=Viewer\nExec=viewer\n",
            )
            .unwrap();
            f
        }
        fn editor(&self, name: &str) {
            fs::write(self.path.join("org.example.Editor.desktop"),format!("[Desktop Entry]\nType=Application\nName={name}\nExec=editor\nIcon=editor\nStartupWMClass=editor-window\n")).unwrap();
        }
        fn tasks(&self) -> Rc<TaskManager> {
            let registry = ApplicationRegistry::create(
                self.main.event_loop(),
                vec![self.path.clone()],
                vec![],
            );
            let apps =
                RegistryApplications::with_registry(self.main.event_loop(), registry, vec![]);
            let windows = self
                .dispatcher
                .mutate(|t| WmTaskWindows::new(t, self.manager.clone()))
                .unwrap();
            TaskManager::new(
                windows,
                apps,
                Some(Rc::new(|pid| {
                    if pid == 200 {
                        ProcessCommand {
                            program: "/usr/bin/org.example.Editor".into(),
                            name: "org.example.Editor".into(),
                        }
                    } else {
                        ProcessCommand::default()
                    }
                })),
                Some(Rc::new(|pid| match pid {
                    105 => 101,
                    101 => 100,
                    _ => 0,
                })),
            )
        }
        fn open(&self, t: &mut SurfaceHierarchy, app: &str, title: &str, pid: i64) -> Rc<Window> {
            let s = t.create_surface();
            self.manager
                .create_window(
                    t,
                    Some(s),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        application_id: app.into(),
                        title: title.into(),
                        process_id: pid,
                        ..Default::default()
                    },
                )
                .unwrap()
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
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    use lawn_compositor::{
        compositor::surface::MenuAddress, shell::menubar::application_menu::ApplicationMenu,
    };
    #[test]
    fn source_imported_menu_switches_only_when_ready_and_prefetches_without_opening() {
        let wire = F::new(HashMap::from([
            (0, layout(0, vec![sub(1, "_File"), sub(2, "_Edit")])),
            (
                1,
                layout(
                    1,
                    vec![child(10, Properties::from([prop("label", "_Open")]))],
                ),
            ),
            (
                2,
                layout(
                    2,
                    vec![child(20, Properties::from([prop("label", "_Undo")]))],
                ),
            ),
        ]));
        let f = Fixture::new();
        let tasks = f.tasks();
        f.until(|| tasks.is_ready());
        let menu = ApplicationMenu::new(f.main.event_loop(), tasks.clone());
        menu.set_session_bus(Some(wire.client.clone()), None);
        let (editor, viewer) = f
            .dispatcher
            .mutate(|t| {
                let editor = f.open(t, "org.example.Editor", "Draft", 200);
                let viewer = f.open(t, "org.example.Viewer", "Image", 0);
                let source = t
                    .surface_mut(editor.root_surface().unwrap())
                    .unwrap()
                    .add_menu_source();
                t.set_menu_address(
                    editor.root_surface().unwrap(),
                    source,
                    MenuAddress {
                        service: ":1.20".into(),
                        path: PATH.into(),
                    },
                );
                tasks.task_windows().activate(t, viewer.id());
                (editor, viewer)
            })
            .unwrap();
        f.until(|| menu.title() == "Viewer");
        f.until(|| wire.called("GetLayout 1 1") && wire.called("GetLayout 2 1"));
        assert!(wire.called("AboutToShow 1") && wire.called("AboutToShow 2"));
        assert!(
            !wire
                .state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|v| v.starts_with("Event"))
        );
        assert!(menu.menu().is_none());
        f.dispatcher
            .mutate(|t| tasks.task_windows().activate(t, editor.id()))
            .unwrap();
        f.until(|| menu.title() == "Editor" && menu.menu().is_some());
        let imported = menu.menu().unwrap();
        // The wire fixture records GetLayout before delivering its async
        // response. Source menu readiness is the root layout, not every
        // prefetched submenu. Wait for the actual model updates, not just
        // the peer's request count, before checking imported children.
        f.until(|| imported.item(10).is_some() && imported.item(20).is_some());
        assert!(imported.item(10).is_some() && imported.item(20).is_some());
        let activation = Rc::new(RefCell::new(Vec::new()));
        let a = activation.clone();
        let _sub = menu
            .activation_requested
            .connect(move |id| a.borrow_mut().push(id));
        wire.emit("ItemActivationRequested", &(10i32, 0u32));
        wire.emit("ItemActivationRequested", &(1i32, 0u32));
        f.until(|| !activation.borrow().is_empty());
        assert_eq!(&*activation.borrow(), &[1]);
        f.dispatcher
            .mutate(|t| tasks.task_windows().activate(t, viewer.id()))
            .unwrap();
        f.until(|| menu.title() == "Viewer" && menu.menu().is_none());
        f.dispatcher
            .mutate(|t| tasks.task_windows().activate(t, editor.id()))
            .unwrap();
        f.until(|| menu.menu().is_some());
        assert!(Rc::ptr_eq(&menu.menu().unwrap(), &imported));
    }
}

#[test]
fn source_popup_rebind_preserves_open_submenu_and_activates_current_row() {
    use lawn_compositor::shell::menubar::menu_popup::MenuPopup;
    let f = F::new(HashMap::from([
        (0, layout(0, vec![sub(1, "_File")])),
        (
            1,
            layout(
                1,
                vec![
                    sub(10, "_Recent"),
                    child(11, Properties::from([prop("label", "_Quit")])),
                ],
            ),
        ),
        (
            10,
            layout(
                10,
                vec![child(100, Properties::from([prop("label", "Old")]))],
            ),
        ),
    ]));
    f.wait(|| f.menu.root().children_loaded);
    f.menu.prepare(1);
    f.wait(|| f.menu.item(1).unwrap().children_loaded);
    let popup = MenuPopup::new(f.menu.clone(), 1, None);
    let root = popup.menu().clone();
    popup.set_prepared();
    root.on_opened();
    assert_eq!(root.row_ids(), vec![10, 11]);
    let recent = root.child(0).unwrap();
    recent.on_opened();
    f.wait(|| recent.row_ids() == vec![100]);
    assert!(recent.is_open());
    f.wait(|| f.called("Event 10 opened"));
    // Exporter rebuilds a menu and its submenu with entirely new ids.
    f.set(0, vec![sub(21, "_File")]);
    f.set(
        21,
        vec![
            sub(30, "_Recent"),
            child(31, Properties::from([prop("label", "_Quit")])),
        ],
    );
    f.set(
        30,
        vec![child(300, Properties::from([prop("label", "New")]))],
    );
    f.changed(0);
    f.wait(|| f.menu.item(21).is_some());
    popup.rebind(21);
    f.wait(|| root.row_ids() == vec![30, 31] && recent.row_ids() == vec![300]);
    assert!(Rc::ptr_eq(&root.child(0).unwrap(), &recent));
    assert_eq!(recent.id(), 30);
    assert!(root.is_open() && recent.is_open());
    assert_eq!(recent.with_menu(|m| m.items()[0].text.clone()), "New");
    recent.activate_row(0);
    root.activate_row(1);
    f.wait(|| f.called("Event 300 clicked") && f.called("Event 31 clicked"));
    root.on_closed();
    f.wait(|| f.called("Event 30 closed") && f.called("Event 21 closed"));
    assert!(!recent.is_open());
}
