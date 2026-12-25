// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Real in-process peers and test-only desktop entries/process resolver.
use super::*;
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    scene::scene::Scene,
    shell::common::{process_info::ProcessCommand, wm_task_windows::WmTaskWindows},
    shell::notification::notifications::{Files, Notifications},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{desktop_entry::DesktopEntry, file::TemporaryDirectory};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};
struct Authority {
    owner: Arc<AtomicBool>,
    lookups: Arc<AtomicU32>,
    checks: Arc<AtomicU32>,
}
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    #[zbus(name = "GetConnectionUnixProcessID")]
    fn get_connection_unix_process_id(&self, name: &str) -> u32 {
        assert_eq!(name, ":1.61");
        self.lookups.fetch_add(1, Ordering::SeqCst);
        7123
    }
    fn name_has_owner(&self, name: &str) -> bool {
        assert_eq!(name, ":1.61");
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.owner.load(Ordering::SeqCst)
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
struct Apps {
    owner: DesktopEntryPtr,
    helper: DesktopEntryPtr,
    changed: Signal<()>,
}
impl Applications for Apps {
    fn is_loading(&self) -> bool {
        false
    }
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
        [self.owner.clone(), self.helper.clone()]
            .into_iter()
            .find(|e| e.id == id)
    }
    fn by_path(&self, _: &Path) -> Option<DesktopEntryPtr> {
        None
    }
    fn resolve_window(
        &self,
        app: &str,
        class: &str,
        exe: &str,
        name: &str,
    ) -> Option<DesktopEntryPtr> {
        assert!(app.is_empty());
        assert!(class.is_empty());
        assert_eq!(exe, "/synthetic/chat-helper");
        assert_eq!(name, "chat-helper");
        Some(self.helper.clone())
    }
    fn applications(&self) -> Vec<DesktopEntryPtr> {
        vec![self.owner.clone()]
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
fn until(ev: &EventLoop, p: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(6);
    while !p() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end, "timeout");
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
fn sender_pid_resolves_visible_owner_and_relaunches_only_gone_sender() {
    let ev = EventLoop::new().unwrap();
    let tmp = TemporaryDirectory::new().unwrap();
    let dir = tmp.path();
    let marker = dir.join("arg");
    let program = dir.join("synthetic-app");
    // Tiny fixture-owned executable only writes the argument to its own temp
    // directory, never launches a user's installed application or uses network.
    fs::write(
        &program,
        format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let apps: Rc<dyn Applications> = Rc::new(Apps {
        owner: Rc::new(DesktopEntry {
            id: "org.example.Chat".into(),
            name: "Chat".into(),
            icon: "chat-icon".into(),
            entry_type: "Application".into(),
            exec: format!("{} %u", program.display()),
            ..Default::default()
        }),
        helper: Rc::new(DesktopEntry {
            id: "org.example.Chat.Helper".into(),
            name: "Helper".into(),
            no_display: true,
            entry_type: "Application".into(),
            ..Default::default()
        }),
        changed: Signal::default(),
    });
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let wm = WindowManager::new(tree.clone(), ev.clone(), None);
    let windows = tree.mutate(|t| WmTaskWindows::new(t, wm.clone())).unwrap();
    let tasks = TaskManager::new(
        windows,
        apps.clone(),
        Some(Rc::new(|pid| {
            assert_eq!(pid, 7123);
            ProcessCommand {
                program: "/synthetic/chat-helper".into(),
                name: "chat-helper".into(),
            }
        })),
        Some(Rc::new(|_| 0)),
    );
    let owner = Arc::new(AtomicBool::new(true));
    let lookups = Arc::new(AtomicU32::new(0));
    let checks = Arc::new(AtomicU32::new(0));
    let (bus, client) = async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.60")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.61")
            .unwrap()
            .serve_at(
                "/org/freedesktop/DBus",
                Authority {
                    owner: owner.clone(),
                    lookups: lookups.clone(),
                    checks: checks.clone(),
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    });
    let n = Notifications::with_authority(
        &ev,
        Some(bus),
        ":1.61".into(),
        apps,
        Some(tasks),
        Files {
            settings: dir.join("shell.conf"),
            history: dir.join("history"),
            images: dir.join("images"),
        },
        Some(Rc::new(ApplicationLauncher::new(&ev, None))),
    );
    assert!(n.register_services());
    let wire_client = client.clone();
    let caller = std::thread::spawn(move || {
        async_io::block_on(async {
            let hints = Hints::from([(
                RELAUNCH_HINT.into(),
                OwnedValue::from(zbus::zvariant::Str::from("id /#")),
            )]);
            let actions = vec!["reply now", "Reply"];
            wire_client
                .proxy(":1.60", PATH, SERVICE)
                .call::<_, u32>(
                    "Notify",
                    &("", 0u32, "", "Synthetic", "body", actions, hints, -1i32),
                )
                .await
                .unwrap()
        })
    });
    until(&ev, || caller.is_finished() && n.banners().count() == 1);
    let id = caller.join().unwrap();
    let note = n.banners().notifications()[0].clone();
    assert_eq!(
        (note.desktop_entry, note.app_name, note.app_icon),
        ("org.example.Chat".into(), "Chat".into(), "chat-icon".into())
    );
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    n.banners().invoke_action(id, "reply now");
    until(&ev, || {
        checks.load(Ordering::SeqCst) == 1 && n.server().calls.borrow().is_empty()
    });
    assert!(!marker.exists());
    owner.store(false, Ordering::SeqCst);
    n.banners().invoke_action(id, "reply now");
    until(&ev, || {
        marker.exists()
            && fs::read_to_string(&marker).ok().as_deref()
                == Some("cutefish-notification:id%20%2F%23?action=reply%20now")
    });
    assert_eq!(checks.load(Ordering::SeqCst), 2);
}
