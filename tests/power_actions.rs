// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// All power requests are directed into synthetic private D-Bus peers.
// Never invoke the user's Session or ScreenSaver service.
use lawn_compositor::shell::menubar::power_actions::{Action, PowerActions};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[derive(Clone)]
struct Session(Arc<Mutex<Vec<&'static str>>>);
#[zbus::interface(name = "org.cutefish.Session")]
impl Session {
    #[zbus(name = "logout")]
    fn logout(&self) {
        self.0.lock().unwrap().push("logout");
    }
    #[zbus(name = "reboot")]
    fn reboot(&self) {
        self.0.lock().unwrap().push("reboot");
    }
    #[zbus(name = "powerOff")]
    fn power_off(&self) {
        self.0.lock().unwrap().push("powerOff");
    }
    #[zbus(name = "suspend")]
    fn suspend(&self) {
        self.0.lock().unwrap().push("suspend");
    }
}
#[derive(Clone)]
struct Saver(Arc<Mutex<Vec<&'static str>>>);
#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl Saver {
    fn lock(&self) {
        self.0.lock().unwrap().push("Lock");
    }
}
#[test]
fn requests_confirm_only_and_clear_pending_on_next_event_loop_turn() {
    let ev = EventLoop::new().unwrap();
    let calls = Arc::new(Mutex::new(vec![]));
    let logged = calls.clone();
    let (client, _server) = async_io::block_on(async {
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
            .serve_at("/Session", Session(logged.clone()))
            .unwrap()
            .serve_at("/ScreenSaver", Saver(logged))
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(client),
            Connection::from_native(server),
        )
    });
    let power = PowerActions::new(&ev, Some(client));
    let changes = Rc::new(RefCell::new(vec![]));
    let w = Rc::downgrade(&power);
    let c = changes.clone();
    let _sub = power
        .pending_changed
        .connect(move |_| c.borrow_mut().push(w.upgrade().unwrap().pending()));
    let wait = |condition: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !condition() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end, "calls {:?}", calls.lock().unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    power.request(Action::Shutdown);
    assert_eq!(power.pending(), Action::Shutdown);
    assert!(calls.lock().unwrap().is_empty());
    power.cancel();
    assert_eq!(power.pending(), Action::Shutdown);
    wait(&|| power.pending() == Action::None);
    assert!(calls.lock().unwrap().is_empty());
    power.request(Action::Reboot);
    power.confirm();
    assert_eq!(power.pending(), Action::Reboot);
    wait(&|| power.pending() == Action::None && calls.lock().unwrap().contains(&"reboot"));
    power.request(Action::Logout);
    power.confirm();
    wait(&|| power.pending() == Action::None && calls.lock().unwrap().contains(&"logout"));
    power.suspend();
    power.lock_screen();
    wait(&|| calls.lock().unwrap().contains(&"suspend") && calls.lock().unwrap().contains(&"Lock"));
    assert!(!calls.lock().unwrap().contains(&"powerOff"));
    assert_eq!(
        &*changes.borrow(),
        &[
            Action::Shutdown,
            Action::None,
            Action::Reboot,
            Action::None,
            Action::Logout,
            Action::None
        ]
    );
}
