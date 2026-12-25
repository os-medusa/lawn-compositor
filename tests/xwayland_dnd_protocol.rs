// Copyright 2014 The Chromium Authors
// Use of this source code is governed by the BSD license in LICENSE.chromium.
// Upstream: chromium/src/ui/base/x/x11_drag_drop_client.cc, 7acd40ddefff49c9d36144999aafdbb674dbd07a
// Real libxcb and real DragController on two mapped, SHM-backed compositor surfaces.
#[path = "support/xwm_wire.rs"]
mod xwm_wire;
use lawn_compositor::{
    clipboard::selection::{DataSource, DataSourceDelegate, create_selection_pipe},
    compositor::{
        fence_watch::SurfaceDispatcher, shm_pool::ShmPool, sub_surface::SurfaceId,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{drag::DragOffer, evdev_codes as ev, seat::Seat, types::button_flag_from_evdev},
    render::texture::PixelFormat,
    scene::scene::Scene,
    xwayland::{
        dnd_bridge::{DndBridge, Geometry},
        xwm_loop::XwmLoop,
        xwm_replies::{NativeConnection, ReplyPump},
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Size};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{xfixes, xproto::*},
    x11_utils::Serialize,
};
const XWIN: u32 = 455;
const PROXY: u32 = 456;
fn word(r: &[u8], idx: usize) -> u32 {
    u32::from_ne_bytes(r[idx..idx + 4].try_into().unwrap())
}
fn short(r: &[u8], idx: usize) -> u16 {
    u16::from_ne_bytes(r[idx..idx + 2].try_into().unwrap())
}
struct Wire {
    client_write: UnixStream,
    writer: Arc<Mutex<UnixStream>>,
    seq: Arc<AtomicU16>,
    result: mpsc::Receiver<(String, Vec<u32>)>,
    atoms: Arc<Mutex<BTreeMap<String, u32>>>,
    thread: Option<thread::JoinHandle<()>>,
}
fn fix(seq: u16, window: u32, owner: u32, selection: u32) -> Vec<u8> {
    let mut e = xfixes::SelectionNotifyEvent {
        response_type: 86,
        subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
        sequence: seq,
        window,
        owner,
        selection,
        timestamp: 555,
        selection_timestamp: 555,
    }
    .serialize()
    .to_vec();
    e.resize(32, 0);
    e
}
impl Wire {
    fn new(proxy_valid: bool, version: u32) -> (Self, UnixStream) {
        let (app, mut socket) = UnixStream::pair().unwrap();
        let w = Arc::new(Mutex::new(socket.try_clone().unwrap()));
        let writer = w.clone();
        let id = Arc::new(AtomicU16::new(0));
        let seq = id.clone();
        let (obs, events) = mpsc::channel();
        let atoms = Arc::new(Mutex::new(BTreeMap::<String, u32>::new()));
        let map = atoms.clone();
        let worker = thread::spawn(move || {
            xwm_wire::begin(&mut socket);
            let mut selection_window = 0;
            let mut owner_now = 0;
            let mut incoming_payload = None;
            loop {
                let mut h = [0; 4];
                if socket.read_exact(&mut h).is_err() {
                    break;
                };
                let num = seq.fetch_add(1, Ordering::SeqCst) + 1;
                let n = short(&h, 2) as usize * 4;
                let mut r = vec![0; n];
                r[..4].copy_from_slice(&h);
                socket.read_exact(&mut r[4..]).unwrap();
                let mut names = map.lock().unwrap();
                let name = |id| {
                    names
                        .iter()
                        .find(|(_, v)| **v == id)
                        .map(|(k, _)| k.clone())
                        .unwrap_or_default()
                };
                let reply = match r[0] {
                    QUERY_EXTENSION_REQUEST => {
                        let has = &r[8..8 + short(&r, 4) as usize] == b"XFIXES";
                        QueryExtensionReply {
                            sequence: num,
                            length: 0,
                            present: has,
                            major_opcode: if has { 131 } else { 0 },
                            first_event: if has { 86 } else { 0 },
                            first_error: 0,
                        }
                        .serialize()
                        .to_vec()
                    }
                    INTERN_ATOM_REQUEST => {
                        let key =
                            String::from_utf8(r[8..8 + short(&r, 4) as usize].to_vec()).unwrap();
                        let next = 1000 + names.len() as u32;
                        let atom = *names.entry(key).or_insert(next);
                        InternAtomReply {
                            sequence: num,
                            length: 0,
                            atom,
                        }
                        .serialize()
                        .to_vec()
                    }
                    GET_SELECTION_OWNER_REQUEST => GetSelectionOwnerReply {
                        sequence: num,
                        length: 0,
                        owner: owner_now,
                    }
                    .serialize()
                    .to_vec(),
                    GET_INPUT_FOCUS_REQUEST => GetInputFocusReply {
                        sequence: num,
                        length: 0,
                        revert_to: InputFocus::NONE,
                        focus: 1,
                    }
                    .serialize()
                    .to_vec(),
                    131 => {
                        assert_eq!(r[1], xfixes::SELECT_SELECTION_INPUT_REQUEST);
                        selection_window = word(&r, 4);
                        continue;
                    }
                    CREATE_WINDOW_REQUEST
                    | DESTROY_WINDOW_REQUEST
                    | CHANGE_WINDOW_ATTRIBUTES_REQUEST
                    | DELETE_PROPERTY_REQUEST => continue,
                    SET_SELECTION_OWNER_REQUEST => {
                        let owner = word(&r, 4);
                        owner_now = owner;
                        let selection = word(&r, 8);
                        assert_eq!(name(selection), "XdndSelection");
                        if owner != 0 {
                            fix(num, selection_window, owner, selection)
                        } else {
                            continue;
                        }
                    }
                    CHANGE_PROPERTY_REQUEST => {
                        let atom = name(word(&r, 8));
                        let count = word(&r, 20) as usize;
                        if r[16] == 32 {
                            obs.send((atom, (0..count).map(|i| word(&r, 24 + 4 * i)).collect()))
                                .unwrap();
                        }
                        continue;
                    }
                    CONFIGURE_WINDOW_REQUEST => {
                        assert_eq!(
                            (word(&r, 20), word(&r, 24), word(&r, 28)),
                            (1024, 768, u32::from(StackMode::ABOVE))
                        );
                        continue;
                    }
                    MAP_WINDOW_REQUEST => {
                        obs.send(("map".into(), vec![word(&r, 4)])).unwrap();
                        continue;
                    }
                    UNMAP_WINDOW_REQUEST => {
                        obs.send(("unmap".into(), vec![word(&r, 4)])).unwrap();
                        continue;
                    }
                    SEND_EVENT_REQUEST => {
                        assert_eq!(r[12], CLIENT_MESSAGE_EVENT);
                        let mut vals = vec![word(&r, 4), word(&r, 16)];
                        vals.extend((0..5).map(|i| word(&r, 24 + i * 4)));
                        obs.send((name(word(&r, 20)), vals)).unwrap();
                        continue;
                    }
                    GET_PROPERTY_REQUEST => {
                        let name = name(word(&r, 8));
                        let win = word(&r, 4);
                        let (t, format, data) = if name == "XdndProxy" {
                            assert!(win == PROXY || win == XWIN);
                            (
                                u32::from(AtomEnum::WINDOW),
                                32,
                                (if win == PROXY && !proxy_valid {
                                    XWIN
                                } else {
                                    PROXY
                                })
                                .to_ne_bytes()
                                .to_vec(),
                            )
                        } else if name == "XdndAware" {
                            assert_eq!(win, if proxy_valid { PROXY } else { XWIN });
                            (
                                u32::from(AtomEnum::ATOM),
                                32,
                                version.to_ne_bytes().to_vec(),
                            )
                        } else if name == "_CUTEFISH_SELECTION" {
                            let (window, ty) = incoming_payload.unwrap();
                            assert_eq!(win, window);
                            (ty, 8, b"actual-X-drag".to_vec())
                        } else {
                            panic!("unexpected property {name}")
                        };
                        GetPropertyReply {
                            sequence: num,
                            length: data.len().div_ceil(4) as u32,
                            format,
                            type_: t,
                            bytes_after: 0,
                            value_len: data.len() as u32 / (u32::from(format) / 8),
                            value: data,
                        }
                        .serialize()
                    }
                    GET_ATOM_NAME_REQUEST => {
                        let s = name(word(&r, 4));
                        assert!(!s.is_empty());
                        GetAtomNameReply {
                            sequence: num,
                            length: s.len().div_ceil(4) as u32,
                            name: s.into_bytes(),
                        }
                        .serialize()
                    }
                    CONVERT_SELECTION_REQUEST => {
                        let (requestor, selection, target, property, time) = (
                            word(&r, 4),
                            word(&r, 8),
                            word(&r, 12),
                            word(&r, 16),
                            word(&r, 20),
                        );
                        assert_eq!(name(target), "UTF8_STRING");
                        assert_eq!(name(selection), "XdndSelection");
                        assert_eq!(time, 808);
                        incoming_payload = Some((requestor, target));
                        obs.send(("convert".into(), vec![time])).unwrap();
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: num,
                            time,
                            requestor,
                            selection,
                            target,
                            property,
                        }
                        .serialize()
                        .to_vec()
                    }
                    op => panic!("unexpected XDND op {op}"),
                };
                drop(names);
                let mut bytes = reply;
                bytes.resize(bytes.len().max(32).next_multiple_of(4), 0);
                writer.lock().unwrap().write_all(&bytes).unwrap();
            }
        });
        (
            Self {
                client_write: app.try_clone().unwrap(),
                writer: w,
                seq: id,
                result: events,
                atoms,
                thread: Some(worker),
            },
            app,
        )
    }
    fn atom(&self, n: &str) -> u32 {
        self.atoms.lock().unwrap()[n]
    }
    fn inject(&self, mut data: Vec<u8>) {
        data.resize(data.len().max(32), 0);
        data[2..4].copy_from_slice(&self.seq.load(Ordering::SeqCst).to_ne_bytes());
        self.writer.lock().unwrap().write_all(&data).unwrap();
    }
    fn message(&self, window: u32, name: &str, d: [u32; 5]) {
        self.inject(
            ClientMessageEvent::new(32, window, self.atom(name), d)
                .serialize()
                .to_vec(),
        )
    }
    fn owner(&self, window: u32, owner: u32) {
        self.inject(fix(0, window, owner, self.atom("XdndSelection")))
    }
    fn close(&mut self) {
        // FIN is queued after all complete X11 requests. Keep the response
        // direction open until the peer drained the requests and exited.
        self.client_write
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        self.thread.take().unwrap().join().unwrap();
    }
}
struct Fixture {
    wire: Wire,
    main: MainLoop,
    _scene: Scene,
    surfaces: SurfaceDispatcher,
    seat: Rc<Seat>,
    b: Rc<DndBridge>,
    _pump: Rc<ReplyPump>,
    _driver: Rc<XwmLoop>,
    _buf: Rc<dyn SurfaceBuffer>,
    wl: SurfaceId,
    x: SurfaceId,
    observed: RefCell<Vec<(String, Vec<u32>)>>,
}
impl Fixture {
    fn new() -> Self {
        Self::target(true, 7)
    }
    fn target(proxy_valid: bool, version: u32) -> Self {
        let (wire, app) = Wire::new(proxy_valid, version);
        let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let scene = Scene::default();
        let surfaces = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let seat = Seat::new();
        let mem =
            rustix::fs::memfd_create(c"xdnd-fixture", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let file = File::from(mem);
        file.set_len(40000).unwrap();
        let pool = ShmPool::create(file.into(), 40000).unwrap();
        let buf: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(Size::new(100, 100), 0, 400, PixelFormat::Bgra8888)
                .unwrap(),
        );
        let surface = |x| {
            surfaces
                .mutate(|t| {
                    let id = t.create_surface();
                    t.set_surface_position(id, Point::new(x, 0));
                    t.surface_mut(id)
                        .unwrap()
                        .attach(Some(&buf), Point::default());
                    t.commit(id);
                    id
                })
                .unwrap()
        };
        let wl = surface(0);
        let x = surface(200);
        let b = DndBridge::new(
            pump.clone(),
            ev.clone(),
            1,
            surfaces.clone(),
            seat.clone(),
            Geometry {
                window_for_surface: Rc::new(move |s| if s == x { XWIN } else { 0 }),
                to_root: Rc::new(|p| p + Point::new(1, 2)),
                from_root: Rc::new(|p| p - Point::new(1, 2)),
                root_size: Rc::new(|| Size::new(1024, 768)),
            },
        );
        let route = b.clone();
        let driver = XwmLoop::attach(
            pump.clone(),
            ev,
            move |e| route.event(e).map(|_| ()),
            || {},
            |e| panic!("wire failed {e}"),
        )
        .unwrap();
        b.start().unwrap();
        let f = Self {
            wire,
            main,
            _scene: scene,
            surfaces,
            seat,
            b,
            _pump: pump,
            _driver: driver,
            _buf: buf,
            wl,
            x,
            observed: Default::default(),
        };
        f.until(|| f.b.proxy() != 0);
        f
    }
    fn finish(&mut self) {
        // Finishing a drag can still queue a GetSelectionOwner. Do not destroy
        // the X server immediately after observing the Wayland finish signal.
        let done = Rc::new(Cell::new(false));
        let mark = done.clone();
        self._pump
            .reply(
                |c| c.get_input_focus(),
                move |r| {
                    assert!(
                        r.is_some(),
                        "the private X server must answer the final barrier"
                    );
                    mark.set(true);
                },
            )
            .unwrap();
        self._pump.connection().flush().unwrap();
        self.until(|| done.get() && self._pump.pending() == 0);
        self.wire.close();
    }
    fn step(&self) {
        self.main.event_loop().dispatch().unwrap();
        self.observed
            .borrow_mut()
            .extend(self.wire.result.try_iter());
        thread::yield_now();
    }
    fn until(&self, mut predicate: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !predicate() {
            self.step();
            assert!(
                Instant::now() < end,
                "XDND fixture timeout; {:?}",
                self.observed.borrow()
            )
        }
    }
    fn expect(&self, name: &str) -> Vec<u32> {
        self.until(|| self.observed.borrow().iter().any(|(k, _)| k == name));
        let mut obs = self.observed.borrow_mut();
        let at = obs.iter().position(|(k, _)| k == name).unwrap();
        obs.remove(at).1
    }
    fn motion(&self, x: f64, y: f64) {
        self.surfaces
            .mutate(|t| self.seat.on_pointer_motion(t, 1, PointF::new(x, y), None))
            .unwrap()
    }
    fn press(&self, x: f64, y: f64) {
        self.surfaces
            .mutate(|t| {
                self.seat
                    .on_pointer_button(t, 1, PointF::new(x, y), ev::BTN_LEFT, true)
            })
            .unwrap()
    }
}
struct Source {
    finished: Cell<bool>,
    cancelled: Cell<bool>,
}
impl DataSourceDelegate for Source {
    fn send(&self, _: &[u8], _: OwnedFd) {}
    fn finished(&self) {
        self.finished.set(true)
    }
    fn cancelled(&self) {
        self.cancelled.set(true)
    }
}
#[test]
fn native_wayland_drag_resolves_proxy_coalesces_positions_and_finishes() {
    let mut f = Fixture::new();
    f.motion(10., 20.);
    f.press(10., 20.);
    let rec = Rc::new(Source {
        finished: false.into(),
        cancelled: false.into(),
    });
    let src = DataSource::new(rec.clone());
    for n in [
        "text/plain",
        "text/html",
        "application/foo",
        "application/bar",
    ] {
        src.offer(n);
    }
    let drag = f.seat.drag();
    assert!(
        f.surfaces
            .mutate(|t| drag.start(
                t,
                f.wl,
                None,
                Some(src),
                7,
                button_flag_from_evdev(ev::BTN_LEFT)
            ))
            .unwrap()
    );
    f.motion(212., 24.);
    let enter = f.expect("XdndEnter");
    assert_eq!(enter[..2], [PROXY, XWIN]);
    let source = enter[2];
    assert!(f.b.owns(source) && f.b.owns(f.b.proxy()));
    assert_eq!(enter[3], 5 << 24 | 1);
    assert_eq!(&enter[4..], &[0, 0, 0]);
    let types = f.expect("XdndTypeList");
    assert_eq!(types.len(), 4);
    let pos = f.expect("XdndPosition");
    assert_eq!(pos[4], 213 << 16 | 26);
    assert_eq!(pos[5], 555);
    assert_eq!(pos[6], f.wire.atom("XdndActionCopy"));
    f.motion(216., 25.);
    f.motion(226., 30.);
    f.wire.message(
        source,
        "XdndStatus",
        [XWIN, 3, 0, 0, f.wire.atom("XdndActionCopy")],
    );
    let next = f.expect("XdndPosition");
    assert_eq!(next[4], 227 << 16 | 32);
    f.wire.message(
        source,
        "XdndStatus",
        [XWIN, 3, 0, 0, f.wire.atom("XdndActionCopy")],
    );
    f.until(|| drag.target_accepts_drop());
    f.surfaces.mutate(|t| drag.perform_drop(t)).unwrap();
    let drop = f.expect("XdndDrop");
    assert_eq!(&drop[..5], &[PROXY, XWIN, source, 0, 555]);
    assert!(!rec.finished.get());
    f.wire.message(
        source,
        "XdndFinished",
        [XWIN, 1, f.wire.atom("XdndActionCopy"), 0, 0],
    );
    f.until(|| rec.finished.get());
    assert!(!rec.cancelled.get());
    f.finish();
}
#[test]
fn native_x11_drag_imports_utf8_and_converts_at_the_drop_not_motion_time() {
    let mut f = Fixture::new();
    let drag = f.seat.drag().clone();
    let offer = Rc::new(RefCell::new(None::<Rc<DragOffer>>));
    let dst = offer.clone();
    let wl = f.wl;
    let dd = drag.clone();
    let _entered = drag.entered.connect(move |(s, _)| {
        if s == wl {
            if let Some(o) = dd.create_offer(false) {
                o.set_actions(1, 1);
                o.accept(Some(b"text/plain"));
                *dst.borrow_mut() = Some(o);
            }
        }
    });
    f.motion(210., 15.);
    f.press(210., 15.);
    assert_eq!(f.seat.pointer_grab_surface(), Some(f.x));
    f.motion(12., 15.);
    f.wire.owner(0, XWIN);
    assert_eq!(f.expect("map"), [f.b.proxy()]);
    f.wire.message(
        f.b.proxy(),
        "XdndEnter",
        [XWIN, 5 << 24, f.wire.atom("UTF8_STRING"), 0, 0],
    );
    f.wire.message(
        f.b.proxy(),
        "XdndPosition",
        [XWIN, 0, 13 << 16 | 17, 707, f.wire.atom("XdndActionCopy")],
    );
    f.until(|| offer.borrow().is_some() && drag.is_external());
    let o = offer.borrow().clone().unwrap();
    assert_eq!(
        o.formats(),
        &[b"text/plain;charset=utf-8".to_vec(), b"text/plain".to_vec()]
    );
    let mut status = f.expect("XdndStatus");
    while status[3] & 1 == 0 {
        status = f.expect("XdndStatus")
    }
    assert_eq!(status[6], f.wire.atom("XdndActionCopy"));
    f.wire
        .message(f.b.proxy(), "XdndDrop", [XWIN, 0, 808, 0, 0]);
    f.until(|| !drag.active());
    let (read, fd) = create_selection_pipe().unwrap();
    o.receive(b"text/plain", fd);
    assert_eq!(f.expect("convert"), [808]);
    let mut file = File::from(read);
    let mut out = Vec::new();
    f.until(|| {
        let mut buf = [0; 64];
        match file.read(&mut buf) {
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                n == 0
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(e) => panic!("{e}"),
        }
    });
    assert_eq!(out, b"actual-X-drag");
    assert!(o.finish());
    let msg = f.expect("XdndFinished");
    assert_eq!(
        &msg[..5],
        &[XWIN, XWIN, f.b.proxy(), 1, f.wire.atom("XdndActionCopy")]
    );
    f.finish();
}

#[test]
fn legacy_v3_falls_back_from_stale_proxy_and_finished_carries_no_success_or_action_bits() {
    let mut f = Fixture::target(false, 3);
    f.motion(12., 14.);
    f.press(12., 14.);
    let rec = Rc::new(Source {
        finished: false.into(),
        cancelled: false.into(),
    });
    let src = DataSource::new(rec.clone());
    src.offer("text/plain");
    let drag = f.seat.drag();
    assert!(
        f.surfaces
            .mutate(|t| drag.start(
                t,
                f.wl,
                None,
                Some(src),
                1,
                button_flag_from_evdev(ev::BTN_LEFT)
            ))
            .unwrap()
    );
    f.motion(220., 22.);
    let e = f.expect("XdndEnter");
    let source = e[2];
    assert_eq!(&e[..2], &[XWIN, XWIN]);
    assert_eq!(e[3], 3 << 24);
    assert_eq!(e[4], f.wire.atom("text/plain"));
    f.expect("XdndPosition");
    f.wire.message(
        source,
        "XdndStatus",
        [XWIN, 1, 0, 0, f.wire.atom("XdndActionLink")],
    );
    f.until(|| drag.target_accepts_drop());
    f.surfaces.mutate(|t| drag.perform_drop(t)).unwrap();
    f.expect("XdndDrop");
    f.wire.message(source, "XdndFinished", [XWIN, 0, 0, 0, 0]);
    f.until(|| rec.finished.get());
    assert!(!rec.cancelled.get());
    f.finish();
}
