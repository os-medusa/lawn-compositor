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
    shape: bool,
    rectangles: usize,
    shape_subscription: BTreeMap<u32, bool>,
    masks: BTreeMap<u32, EventMask>,
    configs: Vec<(u32, [i32; 4])>,
    killed: Vec<u32>,
    inject_error: Option<(Vec<u8>, u8)>,
    injected: usize,
    startup_gate: Option<Arc<std::sync::atomic::AtomicBool>>,
    geometry_queries: usize,
    extended: bool,
    pids: BTreeMap<u32, u32>,
    counter_sets: Vec<(u32, u32)>,
    alarm_create: Vec<(u32, u32, u32)>,
    alarm_change: Vec<(u32, u32)>,
    alarm_destroy: Vec<u32>,
    managed_configs: Vec<(u32, [i32; 4])>,
    messages: Vec<(u32, u32, [u32; 5])>,
    focus: Vec<(u32, u32)>,
    written: Vec<(u32, u32, Vec<u32>)>,
    props: BTreeMap<(u32, u32), (u8, u32, Vec<u8>)>,
    reads: Vec<(u32, u32, u32)>,
    maps: Vec<u32>,
    frame_extents: Vec<(u32, [u32; 4])>,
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
                    b"SHAPE" if st.shape => (132, 88),
                    b"SYNC" if st.extended => (133, 90),
                    b"X-Resource" if st.extended => (134, 0),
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
            GET_WINDOW_ATTRIBUTES_REQUEST => {
                let id = word(&r, 4);
                GetWindowAttributesReply {
                    sequence: seq,
                    length: 3,
                    class: WindowClass::INPUT_OUTPUT,
                    your_event_mask: *st.masks.get(&id).unwrap_or(&EventMask::STRUCTURE_NOTIFY),
                    ..Default::default()
                }
                .serialize()
                .to_vec()
            }
            CHANGE_WINDOW_ATTRIBUTES_REQUEST => {
                st.masks.insert(word(&r, 4), EventMask::from(word(&r, 12)));
                continue;
            }
            GET_GEOMETRY_REQUEST => {
                st.geometry_queries += 1;
                GetGeometryReply {
                    depth: 24,
                    sequence: seq,
                    length: 0,
                    root: 1,
                    x: -32,
                    y: 18,
                    width: 120,
                    height: 80,
                    border_width: 0,
                }
                .serialize()
                .to_vec()
            }
            133 => {
                use x11rb::protocol::sync;
                match r[1] {
                    sync::INITIALIZE_REQUEST => sync::InitializeReply {
                        sequence: seq,
                        length: 0,
                        major_version: 3,
                        minor_version: 1,
                    }
                    .serialize()
                    .to_vec(),
                    sync::SET_COUNTER_REQUEST => {
                        st.counter_sets.push((word(&r, 4), word(&r, 12)));
                        continue;
                    }
                    sync::CREATE_ALARM_REQUEST => {
                        assert_eq!(word(&r, 8), 63);
                        st.alarm_create
                            .push((word(&r, 4), word(&r, 12), word(&r, 24)));
                        continue;
                    }
                    sync::CHANGE_ALARM_REQUEST => {
                        st.alarm_change.push((word(&r, 4), word(&r, 16)));
                        continue;
                    }
                    sync::DESTROY_ALARM_REQUEST => {
                        st.alarm_destroy.push(word(&r, 4));
                        continue;
                    }
                    _ => panic!("unexpected SYNC request"),
                }
            }
            134 => {
                use x11rb::protocol::res;
                match r[1] {
                    res::QUERY_VERSION_REQUEST => res::QueryVersionReply {
                        sequence: seq,
                        length: 0,
                        server_major: 1,
                        server_minor: 2,
                    }
                    .serialize()
                    .to_vec(),
                    res::QUERY_CLIENT_IDS_REQUEST => {
                        let id = word(&r, 8);
                        let pid = st.pids.get(&id).copied();
                        let mut out = vec![0u8; 32];
                        out[0] = 1;
                        out[2..4].copy_from_slice(&seq.to_ne_bytes());
                        if let Some(pid) = pid {
                            out[4..8].copy_from_slice(&4u32.to_ne_bytes());
                            out[8..12].copy_from_slice(&1u32.to_ne_bytes());
                            for w in [id, 2, 4, pid] {
                                out.extend(w.to_ne_bytes())
                            }
                        }
                        out
                    }
                    _ => panic!("unexpected XRes request"),
                }
            }
            SET_INPUT_FOCUS_REQUEST => {
                st.focus.push((word(&r, 4), word(&r, 8)));
                continue;
            }
            CONFIGURE_WINDOW_REQUEST => {
                let mask = short(&r, 8);
                if mask == u16::from(ConfigWindow::STACK_MODE) {
                    assert_eq!(word(&r, 12), u32::from(StackMode::ABOVE));
                    continue;
                }
                if mask == 31 {
                    assert_eq!(word(&r, 28), 0);
                    st.managed_configs
                        .push((word(&r, 4), [12, 16, 20, 24].map(|i| word(&r, i) as i32)));
                    continue;
                }
                assert_eq!(short(&r, 8), 15);
                st.configs
                    .push((word(&r, 4), [12, 16, 20, 24].map(|i| word(&r, i) as i32)));
                continue;
            }
            KILL_CLIENT_REQUEST => {
                st.killed.push(word(&r, 4));
                continue;
            }
            132 => {
                use x11rb::protocol::shape;
                match r[1] {
                    shape::SELECT_INPUT_REQUEST => {
                        st.shape_subscription.insert(word(&r, 4), r[8] != 0);
                        continue;
                    }
                    shape::QUERY_EXTENTS_REQUEST => shape::QueryExtentsReply {
                        sequence: seq,
                        bounding_shaped: true,
                        ..Default::default()
                    }
                    .serialize()
                    .to_vec(),
                    shape::GET_RECTANGLES_REQUEST => {
                        st.rectangles += 1;
                        let (x, y, width, height) = if r[8] == u8::from(shape::SK::BOUNDING) {
                            (0, 0, 15, 20)
                        } else {
                            (5, 3, 15, 5)
                        };
                        shape::GetRectanglesReply {
                            sequence: seq,
                            length: 2,
                            ordering: ClipOrdering::UNSORTED,
                            rectangles: vec![Rectangle {
                                x,
                                y,
                                width,
                                height,
                            }],
                        }
                        .serialize()
                    }
                    other => panic!("unexpected shape request {other}"),
                }
            }
            CREATE_WINDOW_REQUEST | DESTROY_WINDOW_REQUEST => {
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
                // A source XWM only treats an error as initialization failure
                // when dispatched before the ownership reply. Drive that exact
                // interleaving rather than racing the peer and the reply FIFO.
                if st.names.get(&a).is_some_and(|v| v == b"WM_S0")
                    && let Some(gate) = st.startup_gate.take()
                {
                    let mut marker = PropertyNotifyEvent {
                        response_type: PROPERTY_NOTIFY_EVENT,
                        sequence: seq,
                        window: 9090,
                        atom: 1,
                        time: 0,
                        state: Property::NEW_VALUE,
                    }
                    .serialize()
                    .to_vec();
                    marker.resize(32, 0);
                    peer.write_all(&marker).unwrap();
                    let until = Instant::now() + Duration::from_secs(5);
                    while !gate.load(std::sync::atomic::Ordering::Acquire) {
                        thread::yield_now();
                        assert!(Instant::now() < until);
                    }
                }
                GetSelectionOwnerReply {
                    sequence: seq,
                    length: 0,
                    owner: o,
                }
                .serialize()
                .to_vec()
            }
            SEND_EVENT_REQUEST => {
                if r[12] == CLIENT_MESSAGE_EVENT {
                    st.messages.push((
                        word(&r, 16),
                        word(&r, 20),
                        [24, 28, 32, 36, 40].map(|i| word(&r, i)),
                    ));
                } else {
                    assert_eq!(r[12], CONFIGURE_NOTIFY_EVENT);
                }
                continue;
            }
            MAP_WINDOW_REQUEST => {
                st.maps.push(word(&r, 4));
                continue;
            }
            GET_PROPERTY_REQUEST => {
                let (w, a) = (word(&r, 4), word(&r, 8));
                let (format, type_, b) = if (w, a) == (1, u32::from(AtomEnum::RESOURCE_MANAGER)) {
                    (8, AtomEnum::STRING.into(), st.xrm.clone())
                } else {
                    st.reads.push((w, a, word(&r, 20)));
                    st.props.get(&(w, a)).cloned().unwrap_or_default()
                };
                GetPropertyReply {
                    format,
                    sequence: seq,
                    length: b.len().div_ceil(4) as u32,
                    type_,
                    bytes_after: 0,
                    value_len: if format == 0 {
                        0
                    } else {
                        (b.len() * 8 / usize::from(format)) as u32
                    },
                    value: b,
                }
                .serialize()
            }
            CHANGE_PROPERTY_REQUEST => {
                let (w, a) = (word(&r, 4), word(&r, 8));
                if st
                    .inject_error
                    .as_ref()
                    .is_some_and(|(name, _)| st.names.get(&a) == Some(name))
                {
                    let (_, code) = st.inject_error.take().unwrap();
                    let mut err = [0u8; 32];
                    err[1] = code;
                    err[2..4].copy_from_slice(&seq.to_ne_bytes());
                    err[4..8].copy_from_slice(&w.to_ne_bytes());
                    err[10] = CHANGE_PROPERTY_REQUEST;
                    peer.write_all(&err).unwrap();
                    st.injected += 1;
                    continue;
                }
                if r[16] == 32 {
                    let n = word(&r, 20) as usize;
                    st.written
                        .push((w, a, (0..n).map(|i| word(&r, 24 + 4 * i)).collect()));
                }
                if st.names.get(&a).is_some_and(|v| v == b"_NET_FRAME_EXTENTS") {
                    assert_eq!(
                        (r[16], word(&r, 12), word(&r, 20)),
                        (32, u32::from(AtomEnum::CARDINAL), 4)
                    );
                    st.frame_extents
                        .push((w, [24, 28, 32, 36].map(|i| word(&r, i))));
                } else if a == u32::from(AtomEnum::RESOURCE_MANAGER) {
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
    use wayland_client::protocol::{wl_buffer, wl_compositor, wl_shm, wl_shm_pool, wl_surface};
    use wayland_protocols::xwayland::shell::v1::client::xwayland_surface_v1;
    wayland_client::delegate_noop!(Wl:ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(Wl:ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(Wl:ignore wl_shm::WlShm);
    wayland_client::delegate_noop!(Wl:ignore wl_shm_pool::WlShmPool);
    wayland_client::delegate_noop!(Wl:ignore wl_buffer::WlBuffer);
    wayland_client::delegate_noop!(Wl:ignore xwayland_surface_v1::XwaylandSurfaceV1);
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
        let xid = 0x400031;
        let xs = Arc::new(Mutex::new(XState {
            extended: true,
            pids: BTreeMap::from([(xid, pid)]),
            ..Default::default()
        }));
        let mut events = wm.try_clone().unwrap();
        let x = xs.clone();
        let _wire = thread::spawn(move || server(wm, x, false));
        let conn = Connection::from_socket(wayland).unwrap();
        let (g, mut q) = registry_queue_init::<Wl>(&conn).unwrap();
        let h = q.handle();
        let shell: xwayland_shell_v1::XwaylandShellV1 = g.bind(&h, 1..=1, ()).unwrap();
        let comp: wl_compositor::WlCompositor = g.bind(&h, 1..=4, ()).unwrap();
        let shm: wl_shm::WlShm = g.bind(&h, 1..=1, ()).unwrap();
        let surface = comp.create_surface(&h, ());
        let role = shell.get_xwayland_surface(&surface, &h, ());
        role.set_serial(73, 0);
        let fd = rustix::fs::memfd_create("lawn-xwm-epoch-only", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let file = std::fs::File::from(fd);
        file.set_len(64 * 32 * 4).unwrap();
        let pool = shm.create_pool(file.as_fd(), 64 * 32 * 4, &h, ());
        let buffer = pool.create_buffer(0, 64, 32, 64 * 4, wl_shm::Format::Argb8888, &h, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        q.roundtrip(&mut Wl).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        while xs.lock().unwrap().dnd == 0 {
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < end)
        }
        let mut send_x = || {
            let mut st = xs.lock().unwrap();
            let atom = |name: &str| {
                st.names
                    .iter()
                    .find(|(_, v)| v.as_slice() == name.as_bytes())
                    .map(|(a, _)| *a)
                    .unwrap()
            };
            let (utf, name, ico, serial) = (
                atom("UTF8_STRING"),
                atom("_NET_WM_NAME"),
                atom("_NET_WM_ICON"),
                atom("WL_SURFACE_SERIAL"),
            );
            st.props
                .insert((xid, name), (8, utf, format!("epoch-{pid}").into_bytes()));
            st.props.insert(
                (xid, ico),
                (
                    32,
                    AtomEnum::CARDINAL.into(),
                    [1u32, 1, 0x80ff4000]
                        .iter()
                        .flat_map(|w| w.to_ne_bytes())
                        .collect(),
                ),
            );
            let seq = st.seq;
            let mut pack = vec![];
            for mut v in [
                CreateNotifyEvent {
                    response_type: CREATE_NOTIFY_EVENT,
                    sequence: 0,
                    parent: 1,
                    window: xid,
                    x: 7,
                    y: 10,
                    width: 64,
                    height: 32,
                    border_width: 0,
                    override_redirect: false,
                }
                .serialize()
                .to_vec(),
                ClientMessageEvent::new(32, xid, serial, [73, 0, 0, 0, 0])
                    .serialize()
                    .to_vec(),
                MapRequestEvent {
                    response_type: MAP_REQUEST_EVENT,
                    sequence: 0,
                    parent: 1,
                    window: xid,
                }
                .serialize()
                .to_vec(),
                MapNotifyEvent {
                    response_type: MAP_NOTIFY_EVENT,
                    sequence: 0,
                    event: 1,
                    window: xid,
                    override_redirect: false,
                }
                .serialize()
                .to_vec(),
            ] {
                v.resize(32, 0);
                v[2..4].copy_from_slice(&seq.to_ne_bytes());
                pack.extend(v);
            }
            events.write_all(&pack).unwrap();
        };
        if previous.is_empty() {
            send_x();
            surface.commit();
            q.roundtrip(&mut Wl).unwrap();
        } else {
            surface.commit();
            q.roundtrip(&mut Wl).unwrap();
            send_x();
        }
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
        lawn_compositor::wayland::protocols::wl_compositor::create_compositor_global(
            &server.handle(),
        );
        lawn_compositor::wayland::protocols::wl_shm::create_shm_global(&server.handle());

        server.start_on(&ev).unwrap();
        let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
        let events = Rc::new(RefCell::new(Vec::new()));
        let r = events.clone();
        let s = events.clone();
        let f = events.clone();
        let session = ServerSession::with_x11_windows(
            server.clone(),
            manager.clone(),
            tree,
            ev.clone(),
            None,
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
        drive(&|| {
            manager
                .windows()
                .iter()
                .any(|w| w.title() == format!("epoch-{first}") && !w.icon_file().is_empty())
        });
        let first_window = manager
            .windows()
            .into_iter()
            .find(|w| w.title() == format!("epoch-{first}"))
            .unwrap();
        assert_eq!(
            first_window.process_id(),
            0,
            "the actual epoch PID is excluded from XRes attribution"
        );
        let icon = PathBuf::from(first_window.icon_file());
        assert_eq!(icon.parent(), auth.parent());
        assert!(icon.is_file());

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
        drive(&|| {
            manager
                .windows()
                .iter()
                .any(|w| w.title() == format!("epoch-{second}") && !w.icon_file().is_empty())
        });
        let second_window = manager
            .windows()
            .into_iter()
            .find(|w| w.title() == format!("epoch-{second}"))
            .unwrap();
        assert_eq!(PathBuf::from(second_window.icon_file()), icon);
        assert_eq!(second_window.process_id(), 0);
        assert!(first_window.is_retired());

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
        assert!(second_window.is_retired() && !icon.exists());
        assert_eq!(session.display(), "");
        assert!(!session.is_published() && !session.is_ready() && session.process_id().is_none());
        for _ in 0..4 {
            ev.dispatch().unwrap();
        }
        assert_eq!(events.borrow().len(), 5);
        session.stop();
    }
}

#[test]
fn ordinary_root_child_association_shape_withdraw_reparent_and_source_configure() {
    use lawn_compositor::{
        compositor::{shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer},
        xwayland::{surface_association::SurfaceAssociation, xwm_windows::X11Windows},
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop().clone();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let wm = WindowManager::new(tree.clone(), ev.clone(), None);
    let surface = tree.mutate(|t| t.create_surface()).unwrap();
    let buf: Rc<dyn SurfaceBuffer> =
        ShellBitmapBuffer::new(Bitmap::new(80, 60, Format::Argb32Premultiplied));
    tree.mutate(|t| {
        t.surface_mut(surface)
            .unwrap()
            .attach(Some(&buf), Point::default());
        t.commit(surface);
    })
    .unwrap();
    let assoc = Rc::new(RefCell::new(SurfaceAssociation::default()));
    let registry = X11Windows::new(wm.clone(), tree.clone(), assoc.clone(), 3);
    let state = Arc::new(Mutex::new(XState {
        shape: true,
        ..Default::default()
    }));
    let (app, peer) = UnixStream::pair().unwrap();
    let app_fin = app.try_clone().unwrap();
    let mut sender = peer.try_clone().unwrap();
    let s = state.clone();
    let worker = thread::spawn(move || server(peer, s, false));
    let ok = Rc::new(Cell::new(None));
    let done = ok.clone();
    let x = XwmSetup::start(
        app,
        ev.clone(),
        wm,
        tree.clone(),
        registry.clone(),
        Default::default(),
        move |v| done.set(Some(v)),
        |e| panic!("{e}"),
    )
    .unwrap();
    let wait = |pred: &dyn Fn() -> bool| {
        let until = Instant::now() + Duration::from_secs(5);
        while !pred() {
            ev.dispatch().unwrap();
            thread::yield_now();
            assert!(Instant::now() < until);
        }
    };
    wait(&|| ok.get() == Some(true));
    let xid = 0x400011;
    let mut emit = |mut v: Vec<u8>| {
        let s = state.lock().unwrap();
        v.resize(32, 0);
        v[2..4].copy_from_slice(&s.seq.to_ne_bytes());
        sender.write_all(&v).unwrap();
    };
    let create = |id| {
        CreateNotifyEvent {
            response_type: CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: 1,
            window: id,
            x: 32,
            y: -8,
            width: 80,
            height: 60,
            border_width: 0,
            override_redirect: false,
        }
        .serialize()
        .to_vec()
    };
    emit(create(xid));
    wait(&|| state.lock().unwrap().rectangles >= 2);
    let serial_atom = state
        .lock()
        .unwrap()
        .names
        .iter()
        .find_map(|(a, n)| (n == b"WL_SURFACE_SERIAL").then_some(*a))
        .unwrap();
    let fix_serial = |serial: u32, client: bool| {
        let mut e = ClientMessageEvent::new(32, xid, serial_atom, [serial, 0, 0, 0, 0]);
        if client {
            e.response_type |= 0x80;
        }
        e.serialize().to_vec()
    };
    assoc.borrow_mut().add_surface(1, surface);
    emit(fix_serial(100, true));
    emit(fix_serial(1, false));
    wait(&|| {
        registry.window_for_surface(surface) == xid
            && tree
                .mutate(|t| {
                    let s = t.surface(surface).unwrap();
                    s.hit_test(Point::new(6, 4))
                        && !s.hit_test(Point::new(16, 4))
                        && !s.hit_test(Point::new(6, 9))
                })
                .unwrap()
    });
    let mask = EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY;
    assert_eq!(state.lock().unwrap().masks[&xid], mask);
    let parent = |parent| {
        ReparentNotifyEvent {
            response_type: REPARENT_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
            parent,
            x: 11,
            y: 12,
            override_redirect: false,
        }
        .serialize()
        .to_vec()
    };
    emit(parent(9));
    wait(&|| {
        registry.window_for_surface(surface) == 0
            && state.lock().unwrap().shape_subscription.get(&xid) == Some(&false)
    });
    assert_eq!(
        state.lock().unwrap().masks[&xid],
        EventMask::STRUCTURE_NOTIFY
    );
    assert!(
        tree.mutate(
            |t| t.is_hidden(surface) && t.surface(surface).unwrap().hit_test(Point::new(30, 30))
        )
        .unwrap()
    );
    emit(parent(1));
    // Do not count the two rectangles queued by adopt itself as the
    // round trip below: those can be requested before Geometry is applied.
    wait(&|| {
        let st = state.lock().unwrap();
        st.geometry_queries == 1 && st.rectangles >= 4
    });
    // Only the width changes. Preserve the server's newly queried origin
    // and height (the values inserted in the other event fields are stale).
    let req = ConfigureRequestEvent {
        response_type: CONFIGURE_REQUEST_EVENT,
        stack_mode: StackMode::ABOVE,
        sequence: 0,
        parent: 1,
        window: xid,
        sibling: 0,
        x: 3,
        y: 4,
        width: 71,
        height: 4,
        border_width: 0,
        value_mask: ConfigWindow::WIDTH,
    };
    // QueryGeometry was sent and a later Shape reply barrier makes its apply observable.
    let marker = state.lock().unwrap().rectangles;
    // Roundtrip on the private connection follows the earlier reply.
    emit(
        x11rb::protocol::shape::NotifyEvent {
            response_type: 88,
            shape_kind: x11rb::protocol::shape::SK::BOUNDING,
            sequence: 0,
            affected_window: xid,
            ..Default::default()
        }
        .serialize()
        .to_vec(),
    );
    wait(&|| state.lock().unwrap().rectangles >= marker + 2);
    emit(req.serialize().to_vec());
    wait(&|| !state.lock().unwrap().configs.is_empty());
    assert_eq!(
        state.lock().unwrap().configs.last().unwrap(),
        &(xid, [-32, 18, 71, 80])
    );
    assoc.borrow_mut().add_surface(2, surface);
    emit(fix_serial(2, false));
    wait(&|| registry.window_for_surface(surface) == xid);
    // At limit, disconnect only the owner of the most windows, never the
    // neighbouring client or the entire server. The synthetic peer just records.
    emit(create(0x400012));
    emit(create(0x600001));
    emit(create(0x400013));
    emit(create(0x400014));
    wait(&|| !state.lock().unwrap().killed.is_empty());
    assert_eq!(state.lock().unwrap().killed, [0x400012]);
    emit(
        DestroyNotifyEvent {
            response_type: DESTROY_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
        }
        .serialize()
        .to_vec(),
    );
    wait(&|| registry.window_for_surface(surface) == 0);
    // End the synthetic request stream, leaving its reply half alive until
    // the peer has replied to all already-issued asynchronous Shape requests.
    app_fin.shutdown(std::net::Shutdown::Write).unwrap();
    worker.join().unwrap();
    drop(x);
    drop(sender);
}

#[test]
fn map_requests_batch_properties_then_present_the_actual_auxiliary_surface() {
    use lawn_compositor::{
        compositor::{shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer},
        xwayland::{surface_association::SurfaceAssociation, xwm_windows::X11Windows},
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop().clone();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let manager = WindowManager::new(tree.clone(), ev.clone(), None);
    let assoc = Rc::new(RefCell::new(SurfaceAssociation::default()));
    let owner = X11Windows::new(manager.clone(), tree.clone(), assoc.clone(), 100);
    let surface = tree.mutate(|t| t.create_surface()).unwrap();
    let buf: Rc<dyn SurfaceBuffer> =
        ShellBitmapBuffer::new(Bitmap::new(80, 60, Format::Argb32Premultiplied));
    tree.mutate(|t| {
        t.surface_mut(surface)
            .unwrap()
            .attach(Some(&buf), Point::default());
        t.commit(surface);
        t.set_hidden(surface, true);
    })
    .unwrap();
    let state = Arc::new(Mutex::new(XState::default()));
    let (app, peer) = UnixStream::pair().unwrap();
    let fin = app.try_clone().unwrap();
    let mut sender = peer.try_clone().unwrap();
    let s = state.clone();
    let worker = thread::spawn(move || server(peer, s, false));
    let ok = Rc::new(Cell::new(None));
    let done = ok.clone();
    let x = XwmSetup::start(
        app,
        ev.clone(),
        manager,
        tree.clone(),
        owner.clone(),
        Default::default(),
        move |v| done.set(Some(v)),
        |e| panic!("{e}"),
    )
    .unwrap();
    let wait = |pred: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred() {
            ev.dispatch().unwrap();
            thread::yield_now();
            assert!(Instant::now() < deadline)
        }
    };
    wait(&|| ok.get() == Some(true));
    let xid = 0x400013;
    let atom = |name: &str| {
        state
            .lock()
            .unwrap()
            .names
            .iter()
            .find(|(_, v)| v.as_slice() == name.as_bytes())
            .map(|(a, _)| *a)
            .unwrap()
    };
    let ty = atom("_NET_WM_WINDOW_TYPE");
    let dnd = atom("_NET_WM_WINDOW_TYPE_DND");
    let popup = atom("_NET_WM_WINDOW_TYPE_POPUP_MENU");
    let serial = atom("WL_SURFACE_SERIAL");
    let ext = atom("_NET_REQUEST_FRAME_EXTENTS");
    let net_name = atom("_NET_WM_NAME");
    let net_state = atom("_NET_WM_STATE");
    let set_type = |v: u32| {
        state.lock().unwrap().props.insert(
            (xid, ty),
            (32, AtomEnum::ATOM.into(), v.to_ne_bytes().to_vec()),
        );
    };
    set_type(dnd);
    let mut emit = |events: Vec<Vec<u8>>| {
        let s = state.lock().unwrap();
        let mut bytes = vec![];
        for mut v in events {
            v.resize(32, 0);
            v[2..4].copy_from_slice(&s.seq.to_ne_bytes());
            bytes.extend(v)
        }
        sender.write_all(&bytes).unwrap()
    };
    let message = |a, serial| {
        ClientMessageEvent::new(32, xid, a, [serial, 0, 0, 0, 0])
            .serialize()
            .to_vec()
    };
    let map = || {
        vec![
            MapRequestEvent {
                response_type: MAP_REQUEST_EVENT,
                sequence: 0,
                parent: 1,
                window: xid,
            }
            .serialize()
            .to_vec(),
            MapNotifyEvent {
                response_type: MAP_NOTIFY_EVENT,
                sequence: 0,
                event: 1,
                window: xid,
                override_redirect: false,
            }
            .serialize()
            .to_vec(),
        ]
    };
    let changed = |a| {
        PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 0,
            window: xid,
            atom: a,
            time: 23,
            state: Property::NEW_VALUE,
        }
        .serialize()
        .to_vec()
    };
    assoc.borrow_mut().add_surface(1, surface);
    emit(vec![
        CreateNotifyEvent {
            response_type: CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: 1,
            window: xid,
            x: 37,
            y: -13,
            width: 80,
            height: 60,
            border_width: 0,
            override_redirect: false,
        }
        .serialize()
        .to_vec(),
        message(serial, 1),
    ]);
    wait(&|| owner.window_for_surface(surface) == xid);
    assert!(tree.mutate(|t| t.is_hidden(surface)).unwrap());
    emit(map());
    wait(&|| {
        tree.mutate(|t| {
            !t.is_hidden(surface) && !t.surface(surface).unwrap().hit_test(Point::new(2, 2))
        })
        .unwrap()
    });
    assert_eq!(
        tree.mutate(|t| t.position(surface)).unwrap(),
        Some(Point::new(37, -13))
    );
    {
        let s = state.lock().unwrap();
        assert_eq!(s.maps, [xid]);
        assert_eq!(s.reads.len(), 32);
        assert!(s.reads.iter().all(|v| v.0 == xid && v.2 == 2048));
    }
    // A property notification cannot change the EWMH role until withdrawal.
    // An unfollowed atom and WM's own _NET_WM_STATE are not re-read.
    set_type(popup);
    emit(vec![
        changed(ty),
        changed(net_state),
        changed(0x5fff),
        changed(net_name),
        message(ext, 0),
        message(ext, 0),
    ]);
    wait(&|| {
        let s = state.lock().unwrap();
        s.frame_extents.len() == 2 && s.reads.len() == 34
    });
    assert_eq!(state.lock().unwrap().frame_extents, [(xid, [0; 4]); 2]);
    let names: Vec<_> = state.lock().unwrap().reads[32..]
        .iter()
        .map(|v| v.1)
        .collect();
    assert_eq!(names, [ty, net_name]);
    assert!(
        !tree
            .mutate(|t| t.surface(surface).unwrap().hit_test(Point::new(2, 2)))
            .unwrap()
    );
    emit(vec![
        UnmapNotifyEvent {
            response_type: UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
            from_configure: false,
        }
        .serialize()
        .to_vec(),
    ]);
    wait(&|| {
        owner.window_for_surface(surface) == 0 && tree.mutate(|t| t.is_hidden(surface)).unwrap()
    });
    assoc.borrow_mut().add_surface(2, surface);
    let mut second = vec![message(serial, 2)];
    second.extend(map());
    emit(second);
    wait(&|| {
        tree.mutate(|t| {
            !t.is_hidden(surface) && t.surface(surface).unwrap().hit_test(Point::new(2, 2))
        })
        .unwrap()
    });
    assert_eq!(state.lock().unwrap().maps, [xid, xid]);
    fin.shutdown(std::net::Shutdown::Write).unwrap();
    worker.join().unwrap();
    drop(x);
}

#[test]
fn managed_toplevel_labels_local_owner_ping_and_acknowledged_resize_are_on_the_wire() {
    use lawn_compositor::{
        compositor::{shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer},
        xwayland::{surface_association::SurfaceAssociation, xwm_windows::X11Windows},
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
        std::env::current_exe().unwrap(),
    ]);
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop().clone();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let manager = WindowManager::new(tree.clone(), ev.clone(), None);
    tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 900, 600)))
        .unwrap();
    let assoc = Rc::new(RefCell::new(SurfaceAssociation::default()));
    let owner = X11Windows::new(manager.clone(), tree.clone(), assoc.clone(), 128);
    // Only this exclusive 0700 directory is ever used by the test icon cache.
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    struct PrivateIcons(std::path::PathBuf);
    impl Drop for PrivateIcons {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!(
        "lawn-xwm-icon-only-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let private = PrivateIcons(dir);
    owner.set_icon_directory(&private.0).unwrap();
    let xid = 0x40008;
    let pid = 424242;
    let testsigs = Rc::new(RefCell::new(vec![]));
    let sig = testsigs.clone();
    owner.set_local_termination_handler(Some(Rc::new(move |p| sig.borrow_mut().push(p))));
    owner.set_ping_timeout(10);
    owner.set_server_pid(Some(515151));
    let surf = tree.mutate(|t| t.create_surface()).unwrap();
    let buf: Rc<dyn SurfaceBuffer> =
        ShellBitmapBuffer::new(Bitmap::new(80, 60, Format::Argb32Premultiplied));
    tree.mutate(|t| {
        t.surface_mut(surf)
            .unwrap()
            .attach(Some(&buf), Point::default());
        t.commit(surf);
        t.set_hidden(surf, true);
    })
    .unwrap();
    let s = Arc::new(Mutex::new(XState {
        extended: true,
        pids: BTreeMap::from([(xid, pid)]),
        ..Default::default()
    }));
    let (app, peer) = UnixStream::pair().unwrap();
    let fin = app.try_clone().unwrap();
    let mut sender = peer.try_clone().unwrap();
    let st = s.clone();
    let worker = thread::spawn(move || server(peer, st, false));
    let ok = Rc::new(Cell::new(None));
    let done = ok.clone();
    let x = XwmSetup::start(
        app,
        ev.clone(),
        manager.clone(),
        tree.clone(),
        owner.clone(),
        Default::default(),
        move |v| done.set(Some(v)),
        |e| panic!("{e}"),
    )
    .unwrap();
    let wait = |tag: &str, pred: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred() {
            ev.dispatch().unwrap();
            thread::yield_now();
            assert!(Instant::now() < deadline, "{tag}");
        }
    };
    wait("ready", &|| ok.get() == Some(true));
    let atom = |name: &str| {
        s.lock()
            .unwrap()
            .names
            .iter()
            .find(|(_, v)| v.as_slice() == name.as_bytes())
            .map(|(a, _)| *a)
            .unwrap()
    };
    let serial = atom("WL_SURFACE_SERIAL");
    let utf = atom("UTF8_STRING");
    let name = atom("_NET_WM_NAME");
    let protocols = atom("WM_PROTOCOLS");
    let del = atom("WM_DELETE_WINDOW");
    let ping = atom("_NET_WM_PING");
    let focus = atom("WM_TAKE_FOCUS");
    let sync = atom("_NET_WM_SYNC_REQUEST");
    let counter = atom("_NET_WM_SYNC_REQUEST_COUNTER");
    let machine = atom("WM_CLIENT_MACHINE");
    let ext = atom("_NET_REQUEST_FRAME_EXTENTS");
    let stamp = atom("_CUTEFISH_FOCUS_TIMESTAMP");
    let icon = atom("_NET_WM_ICON");
    let prop = |key, format, ty, b: Vec<u8>| {
        s.lock().unwrap().props.insert((xid, key), (format, ty, b));
    };
    let words = |v: &[u32]| v.iter().flat_map(|w| w.to_ne_bytes()).collect::<Vec<_>>();
    let first_icon = words(&[1, 1, 0x80ff4000]);
    let second_icon = words(&[1, 1, 0x80ff4000, 2, 1, 0xff00aa11, 0x00001122]);
    prop(icon, 32, AtomEnum::CARDINAL.into(), first_icon.clone());
    prop(name, 8, utf, b"Native title".to_vec());
    prop(
        u32::from(AtomEnum::WM_NAME),
        8,
        u32::from(AtomEnum::STRING),
        b"caf\xe9".to_vec(),
    );
    prop(
        u32::from(AtomEnum::WM_CLASS),
        8,
        u32::from(AtomEnum::STRING),
        b"term\0A\xc8\0".to_vec(),
    );
    prop(
        protocols,
        32,
        u32::from(AtomEnum::ATOM),
        words(&[del, ping, focus, sync]),
    );
    prop(counter, 32, u32::from(AtomEnum::CARDINAL), words(&[55]));
    let mut emit = |events: Vec<Vec<u8>>| {
        let st = s.lock().unwrap();
        let mut pack = vec![];
        for mut v in events {
            v.resize(32, 0);
            v[2..4].copy_from_slice(&st.seq.to_ne_bytes());
            pack.extend(v);
        }
        sender.write_all(&pack).unwrap();
    };
    let msg = |window, a, data| {
        ClientMessageEvent::new(32, window, a, data)
            .serialize()
            .to_vec()
    };
    let changed = |window, a, time| {
        PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 0,
            window,
            atom: a,
            time,
            state: Property::NEW_VALUE,
        }
        .serialize()
        .to_vec()
    };
    assoc.borrow_mut().add_surface(1, surf);
    emit(vec![
        CreateNotifyEvent {
            response_type: CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: 1,
            window: xid,
            x: 5,
            y: 10,
            width: 80,
            height: 60,
            border_width: 0,
            override_redirect: false,
        }
        .serialize()
        .to_vec(),
        msg(xid, serial, [1, 0, 0, 0, 0]),
        MapRequestEvent {
            response_type: MAP_REQUEST_EVENT,
            sequence: 0,
            parent: 1,
            window: xid,
        }
        .serialize()
        .to_vec(),
        MapNotifyEvent {
            response_type: MAP_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
            override_redirect: false,
        }
        .serialize()
        .to_vec(),
    ]);
    wait("real manager window", &|| {
        manager.window_for_root_surface(surf).is_some()
    });
    let win = manager.window_for_root_surface(surf).unwrap();
    assert_eq!(win.title(), "Native title");
    assert_eq!(win.application_id(), "aè");
    assert_eq!(win.process_id(), i64::from(pid));
    assert!(win.is_active());
    wait("counter reset and root activation", &|| {
        let st = s.lock().unwrap();
        st.counter_sets == [(55, 0)]
            && st
                .written
                .iter()
                .any(|(_, a, v)| *a == stamp && v.as_slice() == [xid])
    });
    let support = s
        .lock()
        .unwrap()
        .written
        .iter()
        .find(|(_, a, v)| *a == stamp && v.as_slice() == [xid])
        .unwrap()
        .0;
    emit(vec![changed(support, stamp, 934)]);
    wait("server time forwarded", &|| {
        let st = s.lock().unwrap();
        st.focus.contains(&(xid, 934))
            && st
                .messages
                .iter()
                .any(|(id, _, d)| *id == xid && d[..2] == [focus, 934])
    });
    wait("native PNG cache published to real window", &|| {
        !win.icon_file().is_empty()
    });
    let first_path = std::path::PathBuf::from(win.icon_file());
    assert_eq!(first_path.parent(), Some(private.0.as_path()));
    #[cfg(all(target_endian = "little", target_pointer_width = "64"))]
    assert_eq!(first_path.file_name().unwrap(), "icon-bfff89c2724db41f.png");
    let bitmap = Bitmap::decode(&std::fs::read(&first_path).unwrap());
    assert_eq!(
        (bitmap.width(), bitmap.height(), bitmap.pixel(0, 0)),
        (1, 1, 0x80802000)
    );
    let inode = std::fs::metadata(&first_path).unwrap().ino();
    assert!(s.lock().unwrap().reads.contains(&(xid, icon, 1 << 19)));
    prop(icon, 32, AtomEnum::CARDINAL.into(), second_icon);
    emit(vec![changed(xid, icon, 600)]);
    wait("distinct property bytes pick distinct cache file", &|| {
        !win.icon_file().is_empty() && std::path::Path::new(&win.icon_file()) != first_path
    });
    #[cfg(all(target_endian = "little", target_pointer_width = "64"))]
    assert_eq!(
        std::path::Path::new(&win.icon_file()).file_name().unwrap(),
        "icon-dc4412b79e7f4522.png"
    );
    prop(icon, 8, AtomEnum::STRING.into(), b"not an icon".to_vec());
    emit(vec![changed(xid, icon, 601)]);
    wait("invalid property clears live icon", &|| {
        win.icon_file().is_empty()
    });
    prop(icon, 32, AtomEnum::CARDINAL.into(), first_icon);
    emit(vec![changed(xid, icon, 602)]);
    wait("existing cache reused", &|| {
        std::path::Path::new(&win.icon_file()) == first_path
    });
    assert_eq!(std::fs::metadata(&first_path).unwrap().ino(), inode);
    assert_eq!(std::fs::read_dir(&private.0).unwrap().count(), 2);
    assert!(win.can_gracefully_close());
    assert!(win.request_graceful_close());
    wait("graceful WM_DELETE_WINDOW", &|| {
        s.lock()
            .unwrap()
            .messages
            .iter()
            .any(|(id, _, d)| *id == xid && d[0] == del)
    });
    // An X client without WM_DELETE_WINDOW can still be closed by the local
    // WM's legacy policy, but the external task controller must not kill it.
    prop(
        protocols,
        32,
        u32::from(AtomEnum::ATOM),
        words(&[ping, focus, sync]),
    );
    emit(vec![changed(xid, protocols, 603)]);
    wait("WM_DELETE_WINDOW capability removed", &|| {
        !win.can_gracefully_close()
    });
    assert!(!win.request_graceful_close());
    assert!(s.lock().unwrap().killed.is_empty());
    prop(
        protocols,
        32,
        u32::from(AtomEnum::ATOM),
        words(&[del, ping, focus, sync]),
    );
    emit(vec![changed(xid, protocols, 604)]);
    wait("WM_DELETE_WINDOW capability restored", &|| {
        win.can_gracefully_close()
    });
    assert!(s.lock().unwrap().killed.is_empty());
    let close_count = || {
        s.lock()
            .unwrap()
            .messages
            .iter()
            .filter(|(id, _, d)| *id == xid && d[0] == del)
            .count()
    };
    let prior_close_count = close_count();
    win.request_close();
    wait("WM_DELETE_WINDOW", &|| close_count() > prior_close_count);
    win.ping();
    wait("ping timeout", &|| !win.is_responsive());
    assert!(!win.request_graceful_close());
    assert!(!win.can_gracefully_close());
    assert!(s.lock().unwrap().killed.is_empty());
    let token = s
        .lock()
        .unwrap()
        .messages
        .iter()
        .find(|(id, _, d)| *id == xid && d[0] == ping)
        .unwrap()
        .2[1];
    emit(vec![msg(1, protocols, [ping, token, xid, 0, 0])]);
    wait("ping answered", &|| win.is_responsive());
    // XKillClient is recorded by the synthetic peer, and an explicit stub records
    // trusted PID termination. No OS signal is emitted, even for the positive path.
    win.kill();
    wait("first XKillClient", &|| s.lock().unwrap().killed.len() == 1);
    assert_eq!(testsigs.borrow().as_slice(), [pid]);
    prop(
        machine,
        8,
        u32::from(AtomEnum::STRING),
        b"not-this-fixture.invalid".to_vec(),
    );
    s.lock().unwrap().props.remove(&(xid, name));
    let geometry_count = s.lock().unwrap().managed_configs.len();
    emit(vec![changed(xid, machine, 1), changed(xid, name, 2)]);
    wait("latin1 fallback", &|| win.title() == "café");
    assert_eq!(s.lock().unwrap().managed_configs.len(), geometry_count);
    win.kill();
    wait("remote XKillClient without host signal", &|| {
        s.lock().unwrap().killed.len() == 2
    });
    assert_eq!(testsigs.borrow().as_slice(), [pid]);
    // Late WM_CLIENT_LEADER replies supplement an empty WM_CLASS; later
    // changes on the tracked group leader refresh the child's label only.
    let leader = 0x60042;
    let leader_atom = atom("WM_CLIENT_LEADER");
    s.lock().unwrap().props.insert(
        (leader, AtomEnum::WM_CLASS.into()),
        (8, AtomEnum::STRING.into(), b"group\0LE\xc8D\0".to_vec()),
    );
    prop(
        AtomEnum::WM_CLASS.into(),
        8,
        AtomEnum::STRING.into(),
        b"term\0\0".to_vec(),
    );
    prop(leader_atom, 32, AtomEnum::WINDOW.into(), words(&[leader]));
    emit(vec![
        CreateNotifyEvent {
            response_type: CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: 1,
            window: leader,
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            border_width: 0,
            override_redirect: false,
        }
        .serialize()
        .to_vec(),
        changed(xid, AtomEnum::WM_CLASS.into(), 10),
        changed(xid, leader_atom, 11),
    ]);
    wait("late leader class", &|| win.application_id() == "leèd");
    s.lock().unwrap().props.insert(
        (leader, AtomEnum::WM_CLASS.into()),
        (8, AtomEnum::STRING.into(), b"group\0NEW\0".to_vec()),
    );
    emit(vec![changed(leader, AtomEnum::WM_CLASS.into(), 12)]);
    wait("updated leader class", &|| win.application_id() == "new");
    assert_eq!(s.lock().unwrap().managed_configs.len(), geometry_count);
    let alarm_event = |alarm| {
        x11rb::protocol::sync::AlarmNotifyEvent {
            response_type: 91,
            alarm,
            ..Default::default()
        }
        .serialize()
        .to_vec()
    };
    let initial = win.bounds();
    tree.mutate(|t| win.set_bounds(t, Rect::new(initial.x(), initial.y(), 130, 77)))
        .unwrap();
    wait("real XSync request and first configure", &|| {
        let st = s.lock().unwrap();
        !st.alarm_create.is_empty()
            && st
                .messages
                .iter()
                .any(|(_, _, d)| d[0] == sync && d[2] == 1)
            && st.managed_configs.iter().any(|(_, b)| b[2..] == [130, 77])
    });
    let alarm = s.lock().unwrap().alarm_create[0].0;
    tree.mutate(|t| win.set_bounds(t, Rect::new(initial.x(), initial.y(), 160, 88)))
        .unwrap();
    // A frame-extents request must respond even though unchanged, but it must
    // not send the next resize until the first counter was reached.
    let n = s.lock().unwrap().frame_extents.len();
    emit(vec![msg(xid, ext, [0; 5])]);
    wait("extents response", &|| {
        s.lock().unwrap().frame_extents.len() > n
    });
    assert!(
        !s.lock()
            .unwrap()
            .managed_configs
            .iter()
            .any(|(_, b)| b[2..] == [160, 88])
    );
    emit(vec![alarm_event(alarm)]);
    wait("second resize", &|| {
        let st = s.lock().unwrap();
        st.alarm_change.contains(&(alarm, 2))
            && st.managed_configs.iter().any(|(_, b)| b[2..] == [160, 88])
    });
    // Applying a new X11 scale resynchronizes the same managed logical window.
    // It still respects the current outstanding resize, rather than skipping
    // the alarm and advertising the new X buffer size early.
    x.set_scale(2.).unwrap();
    emit(vec![alarm_event(alarm)]);
    wait("scaled X geometry", &|| {
        s.lock()
            .unwrap()
            .managed_configs
            .iter()
            .any(|(_, v)| v[2..] == [320, 176])
    });
    // Withdrawing a managed window retires this WM handle, not the XID.
    // A shell component may still hold the old Rc when the X client remaps.
    emit(vec![
        alarm_event(alarm),
        UnmapNotifyEvent {
            response_type: UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
            from_configure: false,
        }
        .serialize()
        .to_vec(),
    ]);
    wait("managed window withdrawn", &|| win.is_retired());
    assert!(!win.can_close());
    let actions = || {
        let st = s.lock().unwrap();
        (
            st.messages
                .iter()
                .filter(|(id, _, d)| *id == xid && (d[0] == ping || d[0] == del))
                .count(),
            st.killed.len(),
        )
    };
    let before = actions();
    win.ping();
    win.request_close();
    win.kill(); // The X11 peer and process-termination sink are fixtures.
    let n = s.lock().unwrap().frame_extents.len();
    emit(vec![msg(xid, ext, [0; 5])]);
    wait("withdrawn XID still answers frame extents", &|| {
        s.lock().unwrap().frame_extents.len() > n
    });
    assert_eq!(actions(), before);
    assert_eq!(testsigs.borrow().as_slice(), [pid]);
    emit(vec![
        DestroyNotifyEvent {
            response_type: DESTROY_NOTIFY_EVENT,
            sequence: 0,
            event: 1,
            window: xid,
        }
        .serialize()
        .to_vec(),
    ]);
    wait("window and XSync alarm retired", &|| {
        manager.window_for_root_surface(surf).is_none()
            && s.lock().unwrap().alarm_destroy.contains(&alarm)
    });
    fin.shutdown(std::net::Shutdown::Write).unwrap();
    worker.join().unwrap();
    drop(x);
}

#[test]
fn unchecked_x11_startup_errors_except_badwindow_veto_the_checked_root_claim() {
    for code in [WINDOW_ERROR, ALLOC_ERROR] {
        lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
            std::env::current_exe().unwrap(),
        ]);
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let scene = Scene::default();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let windows = Rc::new(Windows::default());
        let st = Arc::new(Mutex::new(XState {
            startup_gate: Some(gate.clone()),
            inject_error: Some((b"_NET_WM_NAME".to_vec(), code)),
            ..Default::default()
        }));
        let (app, peer) = UnixStream::pair().unwrap();
        let fin = app.try_clone().unwrap();
        let s = st.clone();
        let worker = thread::spawn(move || server(peer, s, false));
        let ready = Rc::new(Cell::new(None));
        let result = ready.clone();
        let x = XwmSetup::start(
            app,
            ev.clone(),
            manager,
            tree,
            windows.clone(),
            Default::default(),
            move |ok| result.set(Some(ok)),
            |err| panic!("unexpected connection loss {err}"),
        )
        .unwrap();
        let wait = |pred: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pred() {
                ev.dispatch().unwrap();
                thread::yield_now();
                assert!(Instant::now() < deadline)
            }
        };
        wait(&|| windows.ordinary.get() != 0);
        if code == ALLOC_ERROR {
            wait(&|| ready.get() == Some(false));
        } else {
            assert!(ready.get().is_none());
        }
        gate.store(true, std::sync::atomic::Ordering::Release);
        wait(&|| ready.get().is_some());
        let expected = code == WINDOW_ERROR;
        assert_eq!(st.lock().unwrap().injected, 1);
        assert_eq!(ready.get(), Some(expected), "startup X11 error {code}");
        if expected {
            wait(&|| st.lock().unwrap().dnd != 0);
            st.lock().unwrap().inject_error = Some((b"_NET_ACTIVE_WINDOW".to_vec(), ALLOC_ERROR));
            x.write_roots().unwrap();
            wait(&|| st.lock().unwrap().injected == 2);
            for _ in 0..3 {
                ev.dispatch().unwrap();
            }
            assert!(x.root_claimed());
        } else {
            for _ in 0..5 {
                ev.dispatch().unwrap();
            }
            assert!(!x.root_claimed());
            assert!(st.lock().unwrap().listens.is_empty());
        }
        fin.shutdown(std::net::Shutdown::Write).unwrap();
        worker.join().unwrap();
        drop(x);
    }
}
