// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in the LICENSE file.
#[path = "support/xwm_wire.rs"]
mod xwm_wire;
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wm::{window::Window as WmWindow, window_manager::WindowManager},
    xwayland::{
        xwm_claim::ClaimedRoot,
        xwm_geometry::Coordinates,
        xwm_replies::ReplyPump,
        xwm_resources::Resources,
        xwm_setup::{ClientWindows, XwmSetup},
        xwm_start::Capabilities,
    },
};
use lawn_toolkit::base::geometry::{Point, Rect};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    errors::ConnectionError,
    protocol::{Event, xfixes, xproto::*},
    x11_utils::Serialize,
};
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_ne_bytes(b[i..i + 4].try_into().unwrap())
}
fn short(b: &[u8], i: usize) -> u16 {
    u16::from_ne_bytes(b[i..i + 2].try_into().unwrap())
}
#[derive(Debug, Default)]
struct XState {
    seq: u16,
    names: BTreeMap<u32, Vec<u8>>,
    owners: BTreeMap<u32, u32>,
    listens: BTreeMap<u32, u32>,
    claims: Vec<Vec<u8>>,
    root_geom: Vec<[u32; 2]>,
    xrm: Vec<u8>,
    dnd: u32,
}
#[derive(Default)]
struct Windows {
    ordinary: Cell<usize>,
    scale: Cell<Option<(Point, f64)>>,
}
impl ClientWindows for Windows {
    fn window_for_surface(&self, _: SurfaceId) -> u32 {
        panic!("no registered ordinary X11 windows in this fixture")
    }
    fn root_entries(&self) -> Vec<(u32, u64, Rc<WmWindow>)> {
        vec![]
    }
    fn event(
        &self,
        e: &Event,
        _: &Rc<ReplyPump>,
        _: &ClaimedRoot,
        c: &Capabilities,
    ) -> Result<(), ConnectionError> {
        if matches!(e,Event::PropertyNotify(n) if n.window==9090) {
            assert_eq!(c.root, 1);
            self.ordinary.set(self.ordinary.get() + 1);
        }
        Ok(())
    }
    fn scale_changed(&self, c: &Coordinates) {
        self.scale.set(Some((c.origin, c.scale)));
    }
}
fn server(mut peer: UnixStream, st: Arc<Mutex<XState>>, deny: bool) {
    xwm_wire::begin(&mut peer);
    loop {
        let mut h = [0; 4];
        if let Err(e) = peer.read_exact(&mut h) {
            assert!(matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ));
            break;
        }
        let mut r = vec![0; usize::from(short(&h, 2)) * 4];
        r[..4].copy_from_slice(&h);
        peer.read_exact(&mut r[4..]).unwrap();
        let mut st = st.lock().unwrap();
        st.seq = st.seq.wrapping_add(1);
        let seq = st.seq;
        let mut data = match h[0] {
            QUERY_EXTENSION_REQUEST => {
                let n = &r[8..8 + usize::from(short(&r, 4))];
                let (op, base) = match n {
                    b"Composite" => (130, 0),
                    b"XFIXES" => (131, 84),
                    _ => (0, 0),
                };
                QueryExtensionReply {
                    sequence: seq,
                    length: 0,
                    present: op != 0,
                    major_opcode: op,
                    first_event: base,
                    first_error: 0,
                }
                .serialize()
                .to_vec()
            }
            130 => {
                assert_eq!((r[1], word(&r, 4)), (2, 1));
                continue;
            }
            131 if h[1] == 0 => xfixes::QueryVersionReply {
                sequence: seq,
                length: 0,
                major_version: 5,
                minor_version: 0,
            }
            .serialize()
            .to_vec(),
            131 => {
                assert_eq!(h[1], 2);
                st.listens.insert(word(&r, 8), word(&r, 4));
                continue;
            }
            INTERN_ATOM_REQUEST => {
                let name = &r[8..8 + usize::from(short(&r, 4))];
                let atom = st
                    .names
                    .iter()
                    .find_map(|(&k, v)| (v == name).then_some(k))
                    .unwrap_or_else(|| {
                        let k = 1000 + st.names.len() as u32;
                        st.names.insert(k, name.to_vec());
                        k
                    });
                InternAtomReply {
                    sequence: seq,
                    length: 0,
                    atom,
                }
                .serialize()
                .to_vec()
            }
            GET_INPUT_FOCUS_REQUEST => GetInputFocusReply {
                sequence: seq,
                length: 0,
                revert_to: InputFocus::NONE,
                focus: 1,
            }
            .serialize()
            .to_vec(),
            CREATE_WINDOW_REQUEST | CHANGE_WINDOW_ATTRIBUTES_REQUEST | DESTROY_WINDOW_REQUEST => {
                continue;
            }
            SET_SELECTION_OWNER_REQUEST => {
                let a = word(&r, 8);
                let n = st.names[&a].clone();
                st.claims.push(n);
                st.owners.insert(a, word(&r, 4));
                continue;
            }
            GET_SELECTION_OWNER_REQUEST => {
                let a = word(&r, 4);
                let o = if deny && st.names.get(&a).is_some_and(|n| n == b"WM_S0") {
                    402
                } else {
                    *st.owners.get(&a).unwrap_or(&0)
                };
                GetSelectionOwnerReply {
                    sequence: seq,
                    length: 0,
                    owner: o,
                }
                .serialize()
                .to_vec()
            }
            SEND_EVENT_REQUEST => {
                assert_eq!(r[12], CLIENT_MESSAGE_EVENT);
                continue;
            }
            GET_PROPERTY_REQUEST => {
                assert_eq!(
                    (word(&r, 4), word(&r, 8)),
                    (1, u32::from(AtomEnum::RESOURCE_MANAGER))
                );
                let b = st.xrm.clone();
                GetPropertyReply {
                    format: 8,
                    sequence: seq,
                    length: b.len().div_ceil(4) as u32,
                    type_: AtomEnum::STRING.into(),
                    bytes_after: 0,
                    value_len: b.len() as u32,
                    value: b,
                }
                .serialize()
            }
            CHANGE_PROPERTY_REQUEST => {
                let (w, a) = (word(&r, 4), word(&r, 8));
                if a == u32::from(AtomEnum::RESOURCE_MANAGER) {
                    let n = word(&r, 20) as usize;
                    st.xrm = r[24..24 + n].to_vec();
                } else if st.names.get(&a).is_some_and(|v| v == b"XdndAware") {
                    assert_eq!(word(&r, 24), 5);
                    st.dnd = w;
                } else if st
                    .names
                    .get(&a)
                    .is_some_and(|v| v == b"_NET_DESKTOP_GEOMETRY")
                {
                    st.root_geom.push([word(&r, 24), word(&r, 28)]);
                }
                continue;
            }
            op => panic!("unknown private request {op}"),
        };
        data.resize(data.len().max(32).next_multiple_of(4), 0);
        peer.write_all(&data).unwrap();
    }
}
fn exercise(seat: bool, deny: bool) {
    // No user/system icon-theme lookup; unknown theme is reported as requested.
    lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
        std::env::current_exe().unwrap(),
    ]);
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop().clone();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let wm = WindowManager::new(tree.clone(), ev.clone(), seat.then(Seat::new));
    tree.mutate(|t| wm.set_output_bounds(t, Rect::new(-300, 30, 400, 300)))
        .unwrap();
    let (app, peer) = UnixStream::pair().unwrap();
    let mut send = peer.try_clone().unwrap();
    let s = Arc::new(Mutex::new(XState::default()));
    let thread_state = s.clone();
    let worker = thread::spawn(move || server(peer, thread_state, deny));
    let windows = Rc::new(Windows::default());
    let init = Rc::new(Cell::new(None));
    let done = init.clone();
    let setup = XwmSetup::start(
        app,
        ev.clone(),
        wm.clone(),
        tree.clone(),
        windows.clone(),
        Rc::new(RefCell::new(Resources::default())),
        move |ok| done.set(Some(ok)),
        |e| panic!("unexpected private HUP {e}"),
    )
    .unwrap();
    let wait = |line: u32, pred: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !pred() {
            ev.dispatch().unwrap();
            thread::yield_now();
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timeout at line {line}, peer: {:?}",
                s.lock().unwrap()
            );
        }
    };
    wait(line!(), &|| init.get().is_some());
    assert_eq!(setup.root_claimed(), !deny);
    if !deny {
        wait(line!(), &|| {
            let s = s.lock().unwrap();
            s.root_geom.contains(&[400, 300]) && (!seat || s.listens.len() == 4 && s.dnd != 0)
        });
        let ss = s.lock().unwrap();
        assert_eq!(
            &ss.claims[..3],
            &[
                b"_XSETTINGS_S0".to_vec(),
                b"WM_S0".to_vec(),
                b"_NET_WM_CM_S0".to_vec()
            ]
        );
        if seat {
            for win in ss.listens.values() {
                assert!(setup.owns_bridge_window(*win));
            }
            assert!(setup.owns_bridge_window(ss.dnd));
        } else {
            assert_eq!(ss.listens.len(), 0);
            assert_eq!(ss.dnd, 0);
        }
        let mut event = PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: ss.seq,
            window: 9090,
            atom: 33,
            time: 800,
            state: Property::NEW_VALUE,
        }
        .serialize()
        .to_vec();
        event.resize(32, 0);
        send.write_all(&event).unwrap();
        drop(ss);
        wait(line!(), &|| windows.ordinary.get() == 1);
        setup.set_scale(1.5).unwrap();
        wait(line!(), &|| {
            s.lock().unwrap().root_geom.contains(&[600, 450])
        });
        assert_eq!(windows.scale.get(), Some((Point::new(-300, 30), 1.5)));
        setup.set_cursor_theme("test", 18).unwrap();
        wait(line!(), &|| {
            String::from_utf8_lossy(&s.lock().unwrap().xrm).contains("Xcursor.theme:\ttest")
        });
    } else {
        assert!(s.lock().unwrap().listens.is_empty());
    }
    drop(setup);
    drop(send);
    worker.join().unwrap();
    lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![]);
}
#[test]
fn single_private_socket_owns_root_loop_and_all_three_native_bridges() {
    exercise(true, false);
}
#[test]
fn root_without_a_seat_sends_no_selection_registrations() {
    exercise(false, false);
}
#[test]
fn failed_root_claim_does_not_start_any_bridge() {
    exercise(true, true);
}

mod epoch {
    use super::*;
    use lawn_compositor::{
        wayland::protocols::ProtocolState,
        xwayland::{
            server_epoch::{Notifications, ServerEpoch},
            xwayland_server::{Options, SessionFiles},
        },
    };
    use std::{
        fs,
        os::{
            fd::{AsFd, FromRawFd},
            unix::fs::{OpenOptionsExt, PermissionsExt},
        },
        path::{Path, PathBuf},
    };
    use wayland_client::{
        Connection, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_registry,
    };
    use wayland_protocols::xwayland::shell::v1::client::xwayland_shell_v1;
    struct Wl;
    impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for Wl {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    wayland_client::delegate_noop!(Wl:ignore xwayland_shell_v1::XwaylandShellV1);
    const MODE: &str = "LAWN_EPOCH_PRIVATE_FIXTURE";
    fn from_env(name: &str) -> i32 {
        let fd: i32 = std::env::var(name).unwrap().parse().unwrap();
        assert!(fd > 2);
        fd
    }
    #[allow(unsafe_code)]
    fn child(mode: &str) {
        // Only a fresh, explicitly launched test binary enters here. These
        // distinct descriptors are inherited once and owned by the fixture.
        let (wm, wayland, mut display, mut ctl) = unsafe {
            (
                UnixStream::from_raw_fd(from_env("LAWN_EPOCH_WM")),
                UnixStream::from_raw_fd(from_env("WAYLAND_SOCKET")),
                fs::File::from_raw_fd(from_env("LAWN_EPOCH_DISPLAY")),
                UnixStream::from_raw_fd(from_env("LAWN_EPOCH_CONTROL")),
            )
        };
        display
            .write_all(if mode == "bad" { b"bad\n" } else { b"38\n" })
            .unwrap();
        drop(display);
        if mode == "bad" {
            let _ = ctl.read(&mut [0u8; 1]);
            return;
        }
        let xs = Arc::new(Mutex::new(XState::default()));
        let state = xs.clone();
        let _wire = thread::spawn(move || server(wm, state, false));
        let limit = Instant::now() + Duration::from_secs(3);
        while xs.lock().unwrap().dnd == 0 {
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < limit);
        }
        ctl.write_all(b"R").unwrap();
        let mut b = [0];
        if ctl.read_exact(&mut b).is_err() {
            return;
        }
        assert_eq!(b, *b"B");
        let conn = Connection::from_socket(wayland).unwrap();
        let (g, mut q) = registry_queue_init::<Wl>(&conn).unwrap();
        let _shell: xwayland_shell_v1::XwaylandShellV1 = g.bind(&q.handle(), 1..=1, ()).unwrap();
        q.roundtrip(&mut Wl).unwrap();
        let _ = ctl.read(&mut b);
    }
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn quoted(s: &Path) -> String {
        format!("'{}'", s.to_str().unwrap().replace('\'', "'\\''"))
    }
    fn launch_case(mode: &str, lazy: bool) {
        let directory = Folder(std::env::temp_dir().join(format!(
            "lawn-xwm-epoch-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        let dir = &directory.0;
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let files = SessionFiles::create(dir).unwrap();
        let script = dir.join("private-protocol-test");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script)
            .unwrap();
        writeln!(f,"#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do case \"$1\" in -wm) export LAWN_EPOCH_WM=\"$2\"; shift;; -displayfd) export LAWN_EPOCH_DISPLAY=\"$2\"; shift;; -listenfd) export LAWN_EPOCH_CONTROL=\"$2\"; shift;; esac; shift; done\nexport {MODE}={mode}\nexec {} --exact epoch::eager_display_waits_for_root_and_private_shell_before_publishing --nocapture",quoted(&std::env::current_exe().unwrap())).unwrap();
        drop(f);
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let scene = Scene::default();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let srv = ProtocolState::create_server(tree.clone(), false).unwrap();
        srv.start_on(&ev).unwrap();
        let wm = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
        tree.mutate(|t| wm.set_output_bounds(t, Rect::new(0, 0, 400, 300)))
            .unwrap();
        let (mut control, child_ctrl) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        let events = Rc::new(RefCell::new(vec![]));
        let e = events.clone();
        let es = events.clone();
        let ef = events.clone();
        let ready = dir.join("ready.json");
        let private = windows_for_epoch();
        let epoch = ServerEpoch::launch(
            srv.clone(),
            wm,
            tree,
            ev.clone(),
            Options {
                executable: script,
                readiness_file: ready.clone(),
                lazy,
                timeout_ms: if mode == "timeout" { 500 } else { 5000 },
                ..Default::default()
            },
            files.authority(),
            if lazy { ":38" } else { "" },
            &[child_ctrl.as_fd()],
            Default::default(),
            move |association, pid| {
                assert!(pid.is_some());
                assert_eq!(association.borrow().pending_count(), 0);
                private
            },
            Notifications {
                ready: Box::new(move || e.borrow_mut().push("ready".into())),
                started: Box::new(move || es.borrow_mut().push("started".into())),
                failure: Box::new(move |err| ef.borrow_mut().push(err)),
                idle: Box::new(|| panic!("not configured")),
                background_client: None,
            },
        )
        .unwrap();
        drop(child_ctrl);
        let wait = |condition: &mut dyn FnMut() -> bool| {
            let limit = Instant::now() + Duration::from_secs(7);
            while !condition() {
                ev.dispatch().unwrap();
                thread::yield_now();
                assert!(
                    Instant::now() < limit,
                    "epoch timeout, source notifications: {:?}",
                    events.borrow()
                );
            }
        };
        if mode == "bad" || mode == "timeout" {
            wait(&mut || !events.borrow().is_empty());
            assert_eq!(
                events.borrow().as_slice(),
                [if mode == "bad" {
                    "malformed displayfd response"
                } else {
                    "startup timeout"
                }]
            );
            assert!(!ready.exists() && !epoch.is_ready());
            epoch.stop();
            assert!(epoch.pid().is_none());
        } else {
            let mut status = [0u8; 1];
            wait(&mut || match control.read(&mut status) {
                Ok(1) => true,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
                other => panic!("private control: {other:?}"),
            });
            assert_eq!(status, *b"R");
            assert_eq!(epoch.display(), ":38");
            assert!(!epoch.is_ready());
            assert!(events.borrow().is_empty() && !ready.exists());
            control.write_all(b"B").unwrap();
            wait(&mut || epoch.is_ready());
            if lazy {
                assert_eq!(events.borrow().as_slice(), ["started"]);
                assert!(!ready.exists());
            } else {
                assert_eq!(events.borrow().as_slice(), ["ready", "started"]);
                let json = fs::read_to_string(&ready).unwrap();
                assert!(
                    json.contains("\":38\"") && json.contains(files.authority().to_str().unwrap())
                );
                assert_eq!(
                    fs::metadata(&ready).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            assert!(epoch.pid().is_some());
            let id = epoch.client().unwrap().id();
            epoch.set_scale(1.75).unwrap();
            assert_eq!(srv.client_scale(&id), 1.75);
            epoch.set_cursor_theme("private", 12).unwrap();
            epoch.stop();
            epoch.stop();
            assert!(!epoch.is_ready() && epoch.pid().is_none() && epoch.client().is_none());
            for _ in 0..3 {
                ev.dispatch().unwrap();
            }
            assert_eq!(events.borrow().len(), if lazy { 1 } else { 2 });
        }
    }
    fn windows_for_epoch() -> Rc<dyn ClientWindows> {
        Rc::new(Windows::default())
    }
    #[test]
    fn eager_display_waits_for_root_and_private_shell_before_publishing() {
        if let Ok(mode) = std::env::var(MODE) {
            child(&mode);
            return;
        }
        launch_case("ok", false);
    }
    #[test]
    fn lazy_running_epoch_keeps_prepublished_display_and_signals_only_started() {
        launch_case("ok", true);
    }
    #[test]
    fn malformed_or_unbound_child_never_publishes_and_is_reaped() {
        launch_case("bad", false);
        launch_case("timeout", false);
    }

    #[allow(unsafe_code)]
    fn supervised_child() {
        let scratch = PathBuf::from(std::env::var_os("LAWN_SUPERVISED_DIR").unwrap());
        // Dedicated child fixture; the source exec inherited these three fds.
        let (wm, wayland, mut disp) = unsafe {
            (
                UnixStream::from_raw_fd(from_env("LAWN_EPOCH_WM")),
                UnixStream::from_raw_fd(from_env("WAYLAND_SOCKET")),
                fs::File::from_raw_fd(from_env("LAWN_EPOCH_DISPLAY")),
            )
        };
        let pid = std::process::id();
        let auth = std::env::var("LAWN_SUPERVISED_AUTH").unwrap();
        let previous = std::env::var("LAWN_SUPERVISED_PREVIOUS").unwrap_or_default();
        fs::write(
            scratch.join(format!("child-{pid}")),
            format!("{auth}\n{previous}\n"),
        )
        .unwrap();
        disp.write_all(b"81\n").unwrap();
        drop(disp);
        let xs = Arc::new(Mutex::new(XState::default()));
        let _wire = thread::spawn(move || server(wm, xs, false));
        let conn = Connection::from_socket(wayland).unwrap();
        let (g, mut q) = registry_queue_init::<Wl>(&conn).unwrap();
        let _shell: xwayland_shell_v1::XwaylandShellV1 = g.bind(&q.handle(), 1..=1, ()).unwrap();
        q.roundtrip(&mut Wl).unwrap();
        let go = scratch.join(format!("exit-{pid}"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !go.is_file() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        // The child closes all three channels together, as an Xwayland exit would;
        // std::process::exit is restricted to this test-only subprocess branch.
        std::process::exit(0)
    }

    #[test]
    fn supervisor_restarts_once_on_same_display_and_authority_then_cleans_up() {
        use lawn_compositor::xwayland::server_session::{Callbacks, ServerSession};
        if std::env::var_os("LAWN_SUPERVISED_DIR").is_some() {
            supervised_child();
            return;
        }
        let folder = Folder(std::env::temp_dir().join(format!(
            "lawn-xwm-outer-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        let dir = &folder.0;
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let wrapper = dir.join("owned-synthetic-child");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&wrapper)
            .unwrap();
        writeln!(file,"#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do case \"$1\" in -wm) export LAWN_EPOCH_WM=\"$2\"; shift;; -displayfd) export LAWN_EPOCH_DISPLAY=\"$2\"; shift;; -auth) export LAWN_SUPERVISED_AUTH=\"$2\"; shift;; :*) export LAWN_SUPERVISED_PREVIOUS=\"$1\";; esac; shift; done\nexport LAWN_SUPERVISED_DIR={}\nexec {} --exact epoch::supervisor_restarts_once_on_same_display_and_authority_then_cleans_up --nocapture",quoted(dir),quoted(&std::env::current_exe().unwrap())).unwrap();
        drop(file);
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let scene = Scene::default();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let server = ProtocolState::create_server(tree.clone(), false).unwrap();
        server.start_on(&ev).unwrap();
        let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
        let events = Rc::new(RefCell::new(Vec::new()));
        let r = events.clone();
        let s = events.clone();
        let f = events.clone();
        let session = ServerSession::new(
            server.clone(),
            manager,
            tree,
            ev.clone(),
            Box::new(|_, pid, _, _| {
                assert!(pid.is_some());
                windows_for_epoch()
            }),
            Callbacks {
                ready: Box::new(move || r.borrow_mut().push("ready".into())),
                started: Box::new(move || s.borrow_mut().push("started".into())),
                stopping: Box::new(|| panic!("not an idle stop")),
                failure: Box::new(move |e| f.borrow_mut().push(e)),
                background_client: None,
            },
        );
        let readiness = dir.join("ready");
        assert!(session.start_at(
            Options {
                executable: wrapper,
                readiness_file: readiness.clone(),
                restart_limit: 1,
                timeout_ms: 5000,
                ..Default::default()
            },
            dir
        ));
        let drive = |wait: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(7);
            while !wait() {
                ev.dispatch().unwrap();
                thread::yield_now();
                assert!(
                    Instant::now() < end,
                    "supervisor timeout {:?}",
                    events.borrow()
                );
            }
        };
        drive(&|| session.is_ready());
        let auth = session.authority().unwrap();
        let original = fs::read(&auth).unwrap();
        let first = session.process_id().unwrap();
        assert_eq!(session.display(), ":81");
        assert!(session.is_published());
        assert_eq!(&*events.borrow(), &["ready", "started"]);
        assert_eq!(
            fs::read_to_string(dir.join(format!("child-{first}"))).unwrap(),
            format!("{}\n\n", auth.display())
        );
        fs::write(dir.join(format!("exit-{first}")), []).unwrap();
        drive(&|| events.borrow().len() >= 4);
        let second = session.process_id().unwrap();
        assert_ne!(first, second);
        assert_eq!(session.display(), ":81");
        assert_eq!(session.authority().unwrap(), auth);
        assert_eq!(fs::read(&auth).unwrap(), original);
        assert_eq!(
            fs::read_to_string(dir.join(format!("child-{second}"))).unwrap(),
            format!("{}\n:81\n", auth.display())
        );
        assert_eq!(&*events.borrow(), &["ready", "started", "ready", "started"]);
        fs::write(dir.join(format!("exit-{second}")), []).unwrap();
        drive(&|| !session.error().is_empty());
        let error = session.error();
        assert!(
            [
                "Wayland connection lost",
                "XWM connection lost",
                "Xwayland exited"
            ]
            .contains(&error.as_str()),
            "{error}"
        );
        assert_eq!(events.borrow().len(), 5);
        assert!(session.authority().is_none() && !auth.exists() && !readiness.exists());
        assert_eq!(session.display(), "");
        assert!(!session.is_published() && !session.is_ready() && session.process_id().is_none());
        for _ in 0..4 {
            ev.dispatch().unwrap();
        }
        assert_eq!(events.borrow().len(), 5);
        session.stop();
    }
}
