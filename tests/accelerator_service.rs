// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source tests/accelerator_test.cpp accelerator_service cases.
use lawn_compositor::{
    accelerators::{
        accelerator::*,
        actions::Action::{self, *},
        configuration::AcceleratorConfiguration,
        controller::{AcceleratorController, CommandContext},
        filter::uses_positional_shortcuts,
        service::AcceleratorService,
    },
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{seat::Seat, types::ShortcutConvention},
    scene::scene::Scene,
    wm::window_manager::{WindowInit, WindowManager},
};
use lawn_toolkit::base::{
    dbus::Connection,
    geometry::{Rect, Size},
    json::Value,
    uuid::Uuid,
};
use std::{
    cell::RefCell,
    fs,
    future::Future,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use xkbcommon::xkb::keysyms::*;
struct F {
    main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    path: PathBuf,
    seat: Rc<Seat>,
    wm: Rc<WindowManager>,
    c: Rc<AcceleratorController>,
    s: Rc<AcceleratorService>,
}
impl F {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let wm = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let path =
            std::env::temp_dir().join(format!("lawn-shortcuts-service-{}.conf", Uuid::generate()));
        let mut cfg = AcceleratorConfiguration::new(Some(path.clone()));
        cfg.initialize();
        let c = AcceleratorController::new(
            Rc::new(RefCell::new(cfg)),
            CommandContext {
                manager: Some(wm.clone()),
                ..Default::default()
            },
        );
        let s = AcceleratorService::new(c.clone(), Some(&seat), tree.clone());
        Self {
            main,
            _scene: scene,
            tree,
            path,
            seat,
            wm,
            c,
            s,
        }
    }
    fn run<T: Send + 'static>(&self, future: impl Future<Output = T> + Send + 'static) -> T {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || tx.send(async_io::block_on(future)).unwrap());
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            match rx.try_recv() {
                Ok(v) => {
                    worker.join().unwrap();
                    return v;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("bus task exited"),
                Err(_) => (),
            }
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < limit, "private bus timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Drop for F {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
fn json(s: &str) -> Value {
    Value::parse(s).unwrap()
}
fn r(s: String) -> String {
    json(&s)["result"].as_str("").into()
}
#[test]
fn validates_confirms_resets_and_reports_conflicts() {
    let f = F::new();
    let s = &f.s;
    let max = "toggle-maximized";
    for (n, k, sym, m, want) in [
        (max, 37, 0, 0, "missing-modifier"),
        (max, 37, 0, SHIFT, "shift-only-not-allowed"),
        (max, 42, 0, META, "key-not-allowed"),
        (max, 0, KEY_Caps_Lock, META, "reserved-key-not-allowed"),
        ("no-such", 37, 0, META, "not-found"),
    ] {
        assert_eq!(r(s.add(n, k, sym, m)), want);
    }
    let conflict = json(&s.add(max, 108, 0, META));
    assert_eq!(conflict["result"].as_str(""), "conflict-can-override");
    assert_eq!(conflict["conflictAction"].as_str(""), "window-minimize");
    assert_eq!(r(s.add(max, 108, 0, META)), "success");
    assert_eq!(
        f.c.action(Accelerator::new(KEY_Down, META)),
        Some(ToggleMaximized)
    );
    assert_eq!(r(s.add(max, 103, 0, META)), "conflict");
    assert_eq!(
        r(s.add(max, 37, 0, CONTROL | ALT)),
        "non-meta-accelerator-warning"
    );
    assert_eq!(r(s.add(max, 37, 0, CONTROL | ALT)), "success");
    assert_eq!(
        r(s.add(max, 36, 0, CONTROL | ALT)),
        "non-meta-accelerator-warning"
    );
    s.prevent(true, "");
    assert!(f.c.should_prevent_processing());
    s.prevent(false, "");
    assert_eq!(
        r(s.add(max, 36, 0, CONTROL | ALT)),
        "non-meta-accelerator-warning"
    );
    assert_eq!(r(s.add(max, 36, 0, CONTROL | ALT)), "success");
    f.c.configuration
        .borrow_mut()
        .set_convention(ShortcutConvention::Command);
    assert_eq!(
        r(s.add("toggle-app-list", 37, 0, META)),
        "non-meta-accelerator-warning"
    );
    assert_eq!(
        r(s.add("toggle-app-list", 37, 0, CONTROL | META)),
        "success"
    );
    let custom = json(&s.custom("", "Launcher", "fixture"));
    let slot = custom["action"].as_str("");
    assert_eq!(r(s.add(slot, 37, 0, CONTROL | ALT)), "success");
    assert_eq!(r(s.remove_custom(slot)), "success");
    f.c.configuration
        .borrow_mut()
        .set_convention(ShortcutConvention::Pc);
    assert_eq!(r(s.add(max, 44, 0, META)), "maximum-accelerators-reached");
    assert_eq!(r(s.remove(max, KEY_j, CONTROL | ALT)), "success");
    assert_eq!(r(s.add(max, 0, KEY_X, META)), "success");
    assert_eq!(json(&s.describe(2, KEY_exclam))["keyText"].as_str(""), "1");
    assert_eq!(r(s.replace(max, KEY_x, META, 0, KEY_p, META)), "success");
    assert_eq!(r(s.restore_default(max)), "success");
    assert!(!s.has_custom_accelerators());
}
#[test]
fn positional_recording_stores_us_symbol_and_meta_release_is_preserved() {
    let f = F::new();
    assert!(f.seat.set_keyboard_layout("de"));
    assert!(uses_positional_shortcuts(&f.seat.xkb_tracker()));
    f.c.set_positional_lookup(true);
    assert_eq!(r(f.s.add("window-minimize", 53, 0, META)), "success");
    assert_eq!(
        f.c.action(Accelerator::new(KEY_slash, META)),
        Some(WindowMinimize)
    );
    assert_eq!(json(&f.s.describe(53, 0))["keyName"].as_str(""), "slash");
    assert_eq!(r(f.s.remove("toggle-app-list", KEY_Super_L, 0)), "success");
    assert!(
        f.c.action(Accelerator::at(KEY_Super_L, 0, 0, KeyState::Released))
            .is_none()
    );
    assert_eq!(r(f.s.add("toggle-app-list", 125, 0, 0)), "success");
    assert_eq!(
        f.c.action(Accelerator::at(KEY_Super_L, 0, 0, KeyState::Released)),
        Some(ToggleAppList)
    );
}
#[test]
fn lists_source_default_shapes_and_free_slots_are_hidden() {
    let f = F::new();
    let list = json(&f.s.accelerators());
    let find = |v: &Value, n: &str| {
        v["actions"]
            .to_array()
            .iter()
            .find(|a| a["name"].as_str("") == n)
            .cloned()
            .unwrap()
    };
    let overview = find(&list, "toggle-overview");
    assert_eq!(overview["defaults"].size(), 2);
    assert_eq!(
        overview["defaults"].to_array()[0]["keyName"].as_str(""),
        "Tab"
    );
    assert_eq!(
        overview["defaults"].to_array()[1]["keysym"].to_int(0),
        KEY_XF86LaunchA as i64
    );
    let app = find(&list, "toggle-app-list");
    assert_eq!(
        app["defaults"].to_array()[0]["keyState"].as_str(""),
        "released"
    );
    assert_eq!(list["actions"].size(), Action::all().count() - 32);
    assert_eq!(r(f.s.custom("", "", " \t\n")), "invalid-command");
    assert_eq!(r(f.s.custom("", "", "helper")), "success");
    let list = json(&f.s.accelerators());
    let entry = find(&list, "custom-0");
    assert_eq!(entry["custom"]["name"].as_str(""), "helper");
    assert_eq!(entry["custom"]["command"].as_str(""), "helper");
}
#[test]
fn service_performs_in_process_window_action() {
    let f = F::new();
    f.tree
        .mutate(|t| {
            f.wm.set_output_bounds(t, Rect::new(0, 0, 1000, 800));
            let root = t.create_surface();
            f.wm.create_window(
                t,
                Some(root),
                WindowInit {
                    requested_size: Size::new(300, 200),
                    ..Default::default()
                },
            )
            .unwrap();
        })
        .unwrap();
    assert!(!f.s.perform("no-such"));
    assert!(f.s.perform("toggle-show-desktop"));
    assert!(f.wm.show_desktop().is_active());
    f.s.prevent(true, "");
    assert!(!f.s.perform("toggle-show-desktop"));
    assert!(f.wm.show_desktop().is_active());
}
// The peer is an isolated in-process copy of the D-Bus authority. No sockets
// or external daemons, session access, or simulated desktop action is needed.
#[derive(Debug)]
struct Authority;
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    fn get_name_owner(&self, name: &str) -> String {
        name.to_string()
    }
}
#[derive(Debug)]
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
fn peer() -> (Connection, Connection) {
    async_io::block_on(async {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name("org.freedesktop.DBus")
            .unwrap()
            .serve_at("/org/freedesktop/DBus", Authority)
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    })
}
const KI: &str = "org.cutefish.Shortcuts1";
const KP: &str = "/org/cutefish/Shortcuts1";
#[test]
fn isolated_wire_and_name_owner_changed_lifts_only_matching_recorder() {
    let (conn, client) = peer();
    let f = F::new();
    assert!(f.s.register_with_bus(f.main.event_loop(), conn));
    let c = client.clone();
    let list: String = f.run(async move {
        c.proxy(":1.10", KP, KI)
            .call("accelerators", &())
            .await
            .unwrap()
    });
    assert!(json(&list)["actions"].size() > 40);
    let c = client.clone();
    let xml: String = f.run(async move {
        c.proxy(":1.10", KP, "org.freedesktop.DBus.Introspectable")
            .call("Introspect", &())
            .await
            .unwrap()
    });
    for k in [
        "preventProcessingAccelerators",
        "oldKeysym",
        "oldModifiers",
        "acceleratorsChanged",
    ] {
        assert!(xml.contains(k));
    }
    let c = client.clone();
    f.run(async move {
        c.proxy(":1.10", KP, KI)
            .call::<_, ()>("preventProcessingAccelerators", &(true,))
            .await
            .unwrap()
    });
    assert!(f.c.should_prevent_processing());
    f.s.prevent(true, ":1.77");
    let c = client.clone();
    f.run(async move {
        c.emit_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(":1.76", ":1.76", ""),
        )
        .await
        .unwrap()
    });
    let deadline = Instant::now() + Duration::from_millis(15);
    while Instant::now() < deadline {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(f.c.should_prevent_processing());
    let c = client.clone();
    f.run(async move {
        c.emit_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(":1.77", ":1.77", ""),
        )
        .await
        .unwrap()
    });
    let limit = Instant::now() + Duration::from_secs(4);
    while f.c.should_prevent_processing() {
        assert!(Instant::now() < limit, "recorder loss did not unblock");
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
}
