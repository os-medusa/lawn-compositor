// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Synthetic native socketpair regressions of data_control_protocol_test.cpp.
use lawn_compositor::{
    clipboard::selection::{DataSource, DataSourceDelegate},
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wayland::{
        protocols::{
            ProtocolState,
            data_control::{Authorize, create_data_control_globals},
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global,
            wl_seat::create_seat_global,
        },
        server::Server,
    },
};
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    rc::Rc,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
        wl_registry, wl_seat, wl_surface,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1 as ed, ext_data_control_manager_v1 as em,
    ext_data_control_offer_v1 as eo, ext_data_control_source_v1 as es,
};
mod wlr_protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlr-data-control-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/wlr-data-control-unstable-v1.xml");
}
use wlr_protocol::{
    zwlr_data_control_device_v1 as wd, zwlr_data_control_manager_v1 as wm,
    zwlr_data_control_offer_v1 as wo, zwlr_data_control_source_v1 as ws,
};
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Offer(bool),
    Mime(bool, String),
    Selection(bool, u32, bool, bool),
    Cancelled(bool),
    Finished(bool, u32),
}
#[derive(Default)]
struct State {
    events: Vec<Event>,
    e_regular: Option<eo::ExtDataControlOfferV1>,
    e_primary: Option<eo::ExtDataControlOfferV1>,
    w_regular: Option<wo::ZwlrDataControlOfferV1>,
    w_primary: Option<wo::ZwlrDataControlOfferV1>,
    regular: Option<wl_data_offer::WlDataOffer>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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
macro_rules! no_events {
    ($m:ident,$r:ident) => {
        impl Dispatch<$m::$r, ()> for State {
            fn event(
                _: &mut Self,
                _: &$m::$r,
                _: $m::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
no_events!(wl_seat, WlSeat);
no_events!(wl_compositor, WlCompositor);
no_events!(wl_surface, WlSurface);
no_events!(wl_data_device_manager, WlDataDeviceManager);
no_events!(wl_data_offer, WlDataOffer);
no_events!(wl_data_source, WlDataSource);
impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            state.regular = id;
        }
    }
    wayland_client::event_created_child!(State,wl_data_device::WlDataDevice,[0=>(wl_data_offer::WlDataOffer,())]);
}
macro_rules! client_wire {
    ($m:ident,$mt:ident,$d:ident,$dt:ident,$s:ident,$st:ident,$o:ident,$ot:ident,$ext:expr,$regular:ident,$primary:ident)=>{
        no_events!($m,$mt);
        impl Dispatch<$d::$dt,()> for State{
            #[allow(unreachable_patterns)] // local wlr enum is exhaustive, pinned ext is not
            fn event(state:&mut Self,r:&$d::$dt,event:$d::Event,_:&(),_:&Connection,_:&QueueHandle<Self>){
                let dev=r.id().protocol_id();
                match event{
                    $d::Event::DataOffer{..}=>state.events.push(Event::Offer($ext)),
                    $d::Event::Selection{id}=>{state.events.push(Event::Selection($ext,dev,false,id.is_some()));state.$regular=id;}
                    $d::Event::PrimarySelection{id}=>{state.events.push(Event::Selection($ext,dev,true,id.is_some()));state.$primary=id;}
                    $d::Event::Finished=>state.events.push(Event::Finished($ext,dev)),
                    _=>{}
                }
            }
            wayland_client::event_created_child!(State,$d::$dt,[0=>($o::$ot,())]);
        }
        impl Dispatch<$o::$ot,()> for State {
            #[allow(irrefutable_let_patterns)]
            fn event(state:&mut Self,_:&$o::$ot,event:$o::Event,_:&(),_:&Connection,_:&QueueHandle<Self>){
                if let $o::Event::Offer{mime_type}=event{state.events.push(Event::Mime($ext,mime_type));}
            }
        }
        impl Dispatch<$s::$st,()> for State {
            #[allow(unreachable_patterns)]
            fn event(state:&mut Self,_:&$s::$st,event:$s::Event,_:&(),_:&Connection,_:&QueueHandle<Self>){
                match event{
                    $s::Event::Send{mime_type,fd}=>{
                        let bytes:&[u8]=if mime_type=="image/png"{b"PNG\0bytes"}else if $ext{b"ext\0data"}else{b"wlr\0data"};
                        File::from(fd).write_all(bytes).unwrap();
                    }
                    $s::Event::Cancelled=>state.events.push(Event::Cancelled($ext)),
                    _=>{}
                }
            }
        }
    };
}
client_wire!(
    em,
    ExtDataControlManagerV1,
    ed,
    ExtDataControlDeviceV1,
    es,
    ExtDataControlSourceV1,
    eo,
    ExtDataControlOfferV1,
    true,
    e_regular,
    e_primary
);
client_wire!(
    wm,
    ZwlrDataControlManagerV1,
    wd,
    ZwlrDataControlDeviceV1,
    ws,
    ZwlrDataControlSourceV1,
    wo,
    ZwlrDataControlOfferV1,
    false,
    w_regular,
    w_primary
);
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    seat: Rc<Seat>,
    server: Rc<Server<ProtocolState>>,
}
impl Fixture {
    fn new(authorize: Authorize) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(tree.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let seat = Seat::new();
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        create_data_control_globals(&server, &seat, authorize).unwrap();
        Self {
            _main: main,
            _scene: scene,
            tree,
            seat,
            server,
        }
    }
    fn allow() -> Self {
        Self::new(Arc::new(|_| true))
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn tick(&self) {
        self.server.dispatch(Duration::ZERO).unwrap();
        self.server.flush().unwrap();
        thread::yield_now();
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer failed"),
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(Instant::now() < end, "wire deadline");
                    self.tick();
                }
            }
        }
    }
    fn drain(&self) {
        let end = Instant::now() + Duration::from_secs(5);
        while self.server.tracked_client_count() != 0 {
            assert!(Instant::now() < end);
            self.tick();
        }
    }
    fn focus(&self, focused: bool) {
        let surface = self
            .server
            .with_state(|s| s.surface_resources.surfaces()[0])
            .unwrap();
        self.tree
            .mutate(|t| {
                self.seat
                    .set_focused_surface(t, focused.then_some(surface), false)
            })
            .unwrap();
    }
}
struct Peer {
    globals: GlobalList,
    q: EventQueue<State>,
    s: State,
    seat: wl_seat::WlSeat,
}
impl Peer {
    fn new(stream: UnixStream) -> Self {
        let conn = Connection::from_socket(stream).unwrap();
        let (globals, q) = registry_queue_init::<State>(&conn).unwrap();
        let seat = globals.bind(&q.handle(), 7..=7, ()).unwrap();
        Self {
            globals,
            q,
            s: State::default(),
            seat,
        }
    }
    fn sync(&mut self) {
        self.q.roundtrip(&mut self.s).unwrap();
    }
    fn checkpoint(&mut self, tx: &mpsc::Sender<()>, go: &Receiver<()>) {
        self.sync();
        tx.send(()).unwrap();
        go.recv().unwrap();
    }
    fn ext(&self) -> em::ExtDataControlManagerV1 {
        self.globals.bind(&self.q.handle(), 1..=1, ()).unwrap()
    }
    fn wlr(&self, version: u32) -> wm::ZwlrDataControlManagerV1 {
        self.globals
            .bind(&self.q.handle(), version..=version, ())
            .unwrap()
    }
    fn read(&mut self, receive: impl FnOnce(BorrowedFd<'_>)) -> Vec<u8> {
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
        rustix::fs::fcntl_setfl(&read, rustix::fs::OFlags::NONBLOCK).unwrap();
        receive(write.as_fd());
        drop(write);
        self.sync();
        self.sync();
        let mut data = Vec::new();
        File::from(read).read_to_end(&mut data).unwrap();
        data
    }
}
struct Synthetic;
impl DataSourceDelegate for Synthetic {
    fn send(&self, _: &[u8], fd: OwnedFd) {
        File::from(fd).write_all(b"original\0data").unwrap();
    }
}
#[test]
fn native_data_control_protocols_share_selection_without_focus_and_invalidate_old_offers() {
    let f = Fixture::allow();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let ext = c.ext();
        let wlr = c.wlr(2);
        let e = ext.get_data_device(&c.seat, &c.q.handle(), ());
        let w = wlr.get_data_device(&c.seat, &c.q.handle(), ());
        let comp: wl_compositor::WlCompositor = c.globals.bind(&c.q.handle(), 4..=4, ()).unwrap();
        let _surface = comp.create_surface(&c.q.handle(), ());
        let regular: wl_data_device_manager::WlDataDeviceManager =
            c.globals.bind(&c.q.handle(), 3..=3, ()).unwrap();
        let _regular = regular.get_data_device(&c.seat, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.s.events,
            [
                Event::Selection(true, e.id().protocol_id(), false, false),
                Event::Selection(true, e.id().protocol_id(), true, false),
                Event::Selection(false, w.id().protocol_id(), false, false),
                Event::Selection(false, w.id().protocol_id(), true, false)
            ]
        );
        c.sync();
        let old = c.s.e_regular.clone().unwrap();
        let older = c.s.w_regular.clone().unwrap();
        assert_eq!(
            c.read(|fd| old.receive("text/plain".into(), fd)),
            b"original\0data"
        );
        assert_eq!(
            c.read(|fd| older.receive("text/plain".into(), fd)),
            b"original\0data"
        );
        assert!(c.read(|fd| old.receive("unknown".into(), fd)).is_empty());
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(c.s.regular.is_some());
        c.checkpoint(&tx, &permit);
        c.sync();
        assert_eq!(
            c.read(|fd| old.receive("text/plain".into(), fd)),
            b"original\0data"
        );
        let src = ext.create_data_source(&c.q.handle(), ());
        src.offer("text/plain".into());
        src.offer("image/png".into());
        e.set_selection(Some(&src));
        c.sync();
        assert!(c.read(|fd| old.receive("text/plain".into(), fd)).is_empty());
        assert!(
            c.read(|fd| older.receive("text/plain".into(), fd))
                .is_empty()
        );
        let current = c.s.w_regular.clone().unwrap();
        assert_eq!(
            c.read(|fd| current.receive("image/png".into(), fd)),
            b"PNG\0bytes"
        );
        c.checkpoint(&tx, &permit);
        c.sync();
        let standard = c.s.regular.clone().unwrap();
        assert_eq!(
            c.read(|fd| standard.receive("text/plain".into(), fd)),
            b"ext\0data"
        );
        w.set_selection(None);
        c.sync();
        assert!(c.s.e_regular.is_none());
        assert!(c.s.w_regular.is_none());
        assert!(c.s.regular.is_none());
        assert!(c.s.events.contains(&Event::Cancelled(true)));
        assert!(
            c.read(|fd| current.receive("text/plain".into(), fd))
                .is_empty()
        );
        src.destroy();
        e.destroy();
        w.destroy();
        ext.destroy();
        wlr.destroy();
        c.sync();
    });
    f.recv(&rx);
    let s = DataSource::new(Rc::new(Synthetic));
    s.offer("text/plain");
    f.seat.selection().set_source(Some(s));
    go.send(()).unwrap();
    f.recv(&rx);
    f.focus(true);
    go.send(()).unwrap();
    f.recv(&rx);
    f.focus(false);
    go.send(()).unwrap();
    f.recv(&rx);
    f.focus(true);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    assert!(f.seat.selection().source().is_none());
}
#[test]
fn native_data_control_primary_separate_wlr_v1_and_device_lifetime() {
    let f = Fixture::allow();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let e = c.ext();
        let w = c.wlr(2);
        let w1 = c.wlr(1);
        let ed = e.get_data_device(&c.seat, &c.q.handle(), ());
        let wd = w.get_data_device(&c.seat, &c.q.handle(), ());
        let v1 = w1.get_data_device(&c.seat, &c.q.handle(), ());
        c.sync();
        let version_one = v1.id().protocol_id();
        assert!(
            c.s.events
                .contains(&Event::Selection(false, version_one, false, false))
        );
        assert!(
            !c.s.events
                .iter()
                .any(|e| matches!(e,Event::Selection(false,id,true,_) if *id==version_one))
        );
        let s = w.create_data_source(&c.q.handle(), ());
        s.offer("text/plain".into());
        wd.set_primary_selection(Some(&s));
        c.sync();
        assert!(c.s.e_regular.is_none());
        assert!(c.s.w_regular.is_none());
        let old = c.s.e_primary.clone().unwrap();
        let current = c.s.w_primary.clone().unwrap();
        assert_eq!(
            c.read(|fd| old.receive("text/plain".into(), fd)),
            b"wlr\0data"
        );
        assert!(
            !c.s.events
                .iter()
                .any(|e| matches!(e,Event::Selection(false,id,true,_) if *id==version_one))
        );
        ed.destroy();
        c.sync();
        assert!(c.read(|fd| old.receive("text/plain".into(), fd)).is_empty());
        assert_eq!(
            c.read(|fd| current.receive("text/plain".into(), fd)),
            b"wlr\0data"
        );
        wd.set_primary_selection(None);
        c.sync();
        assert!(c.s.w_primary.is_none());
        assert!(c.s.events.contains(&Event::Cancelled(false)));
        assert!(
            c.read(|fd| current.receive("text/plain".into(), fd))
                .is_empty()
        );
        s.destroy();
        wd.destroy();
        v1.destroy();
        e.destroy();
        w.destroy();
        w1.destroy();
        c.sync();
    });
    f.drain();
    client.join().unwrap();
    assert!(f.seat.primary_selection().source().is_none());
}
#[test]
fn native_data_control_used_source_and_late_formats_have_source_error_code() {
    for ext in [true, false] {
        for late in [true, false] {
            let f = Fixture::allow();
            let peer = f.peer();
            let client = thread::spawn(move || {
                let mut c = Peer::new(peer);
                if ext {
                    let m = c.ext();
                    let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                    let s = m.create_data_source(&c.q.handle(), ());
                    s.offer("text/plain".into());
                    d.set_selection(Some(&s));
                    c.sync();
                    if late {
                        s.offer("text/html".into());
                    } else {
                        d.set_primary_selection(Some(&s));
                    }
                } else {
                    let m = c.wlr(2);
                    let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                    let s = m.create_data_source(&c.q.handle(), ());
                    s.offer("text/plain".into());
                    d.set_selection(Some(&s));
                    c.sync();
                    if late {
                        s.offer("text/html".into());
                    } else {
                        d.set_primary_selection(Some(&s));
                    }
                }
                match c.q.roundtrip(&mut c.s) {
                    Err(wayland_client::DispatchError::Backend(
                        wayland_client::backend::WaylandError::Protocol(e),
                    )) => assert_eq!(e.code, 1),
                    other => panic!("expected used-source error {other:?}"),
                }
            });
            f.drain();
            client.join().unwrap();
        }
    }
}
#[test]
fn native_data_control_authorization_is_separate_and_rechecked_at_bind() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for ext in [true, false] {
        let allow = Arc::new(AtomicBool::new(true));
        let policy = allow.clone();
        let f = Fixture::new(Arc::new(move |_| policy.load(Ordering::SeqCst)));
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Peer::new(peer);
            c.checkpoint(&tx, &permit);
            if ext {
                let _m = c.ext();
            } else {
                let _m = c.wlr(2);
            }
            assert!(c.q.roundtrip(&mut c.s).is_err());
        });
        f.recv(&rx);
        allow.store(false, Ordering::SeqCst);
        go.send(()).unwrap();
        f.drain();
        client.join().unwrap();
        let peer = f.peer();
        let client = thread::spawn(move || {
            let c = Peer::new(peer);
            let e = c
                .globals
                .bind::<em::ExtDataControlManagerV1, _, _>(&c.q.handle(), 1..=1, ());
            let w = c
                .globals
                .bind::<wm::ZwlrDataControlManagerV1, _, _>(&c.q.handle(), 1..=2, ());
            assert!(e.is_err() && w.is_err());
        });
        f.drain();
        client.join().unwrap();
    }
}
#[test]
fn native_data_control_finished_on_controller_shutdown_invalidates_offer() {
    let f = Fixture::allow();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let e = c.ext();
        let d = e.get_data_device(&c.seat, &c.q.handle(), ());
        let src = e.create_data_source(&c.q.handle(), ());
        src.offer("text/plain".into());
        d.set_selection(Some(&src));
        c.sync();
        let old = c.s.e_regular.clone().unwrap();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(
            c.s.events
                .contains(&Event::Finished(true, d.id().protocol_id()))
        );
        assert!(c.s.events.contains(&Event::Cancelled(true)));
        assert!(c.read(|fd| old.receive("text/plain".into(), fd)).is_empty());
        d.destroy();
        src.destroy();
        e.destroy();
        c.sync();
    });
    f.recv(&rx);
    f.seat.selection().shutdown();
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}

#[test]
fn native_data_control_cross_client_ext_wlr_binary_fd_and_destroyed_device() {
    for ext_source in [true, false] {
        let f = Fixture::allow();
        let owner_peer = f.peer();
        let (owner_tx, owner_rx) = mpsc::channel();
        let (owner_go, owner_permit) = mpsc::channel();
        let owner = thread::spawn(move || {
            let mut c = Peer::new(owner_peer);
            if ext_source {
                let m = c.ext();
                let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                let s = m.create_data_source(&c.q.handle(), ());
                s.offer("image/png".into());
                d.set_selection(Some(&s));
                c.checkpoint(&owner_tx, &owner_permit);
                c.checkpoint(&owner_tx, &owner_permit);
                s.destroy();
                d.destroy();
                m.destroy();
                c.sync();
            } else {
                let m = c.wlr(2);
                let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                let s = m.create_data_source(&c.q.handle(), ());
                s.offer("image/png".into());
                d.set_selection(Some(&s));
                c.checkpoint(&owner_tx, &owner_permit);
                c.checkpoint(&owner_tx, &owner_permit);
                s.destroy();
                d.destroy();
                m.destroy();
                c.sync();
            }
        });
        f.recv(&owner_rx);
        let reader_peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut c = Peer::new(reader_peer);
            macro_rules! receive {
                ($offer:expr,$d:expr) => {
                    let old = $offer;
                    let (read, write) =
                        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
                    rustix::fs::fcntl_setfl(&read, rustix::fs::OFlags::NONBLOCK).unwrap();
                    old.receive("image/png".into(), write.as_fd());
                    drop(write);
                    c.sync();
                    tx.send(read).unwrap();
                    permit.recv().unwrap();
                    $d.destroy();
                    c.sync();
                    let (read, write) =
                        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
                    rustix::fs::fcntl_setfl(&read, rustix::fs::OFlags::NONBLOCK).unwrap();
                    old.receive("image/png".into(), write.as_fd());
                    drop(write);
                    c.sync();
                    tx.send(read).unwrap();
                    permit.recv().unwrap();
                    old.destroy();
                    c.sync();
                };
            }
            if ext_source {
                let m = c.wlr(2);
                let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                c.sync();
                receive!(c.s.w_regular.clone().unwrap(), d);
                m.destroy();
            } else {
                let m = c.ext();
                let d = m.get_data_device(&c.seat, &c.q.handle(), ());
                c.sync();
                receive!(c.s.e_regular.clone().unwrap(), d);
                m.destroy();
            }
            c.sync();
        });
        let read = f.recv(&rx);
        owner_go.send(()).unwrap();
        f.recv(&owner_rx);
        let mut bytes = Vec::new();
        File::from(read).read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"PNG\0bytes");
        go.send(()).unwrap();
        let stale = f.recv(&rx);
        let mut bytes = Vec::new();
        File::from(stale).read_to_end(&mut bytes).unwrap();
        assert!(bytes.is_empty());
        go.send(()).unwrap();
        owner_go.send(()).unwrap();
        f.drain();
        owner.join().unwrap();
        reader.join().unwrap();
        assert!(f.seat.selection().source().is_none());
    }
}
#[test]
fn native_data_control_invalid_other_seat_device_is_finished_and_inert() {
    let f = Fixture::allow();
    let other = Seat::new();
    create_seat_global(&f.server, other.clone()).unwrap();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let seats = c.globals.contents().with_list(|globals| {
            globals
                .iter()
                .filter(|g| g.interface == "wl_seat")
                .map(|g| g.name)
                .collect::<Vec<_>>()
        });
        assert_eq!(seats.len(), 2);
        let other: wl_seat::WlSeat = c.globals.registry().bind(seats[1], 7, &c.q.handle(), ());
        let e = c.ext();
        let w = c.wlr(2);
        let ed = e.get_data_device(&other, &c.q.handle(), ());
        let wd = w.get_data_device(&other, &c.q.handle(), ());
        c.sync();
        assert_eq!(
            c.s.events,
            [
                Event::Finished(true, ed.id().protocol_id()),
                Event::Finished(false, wd.id().protocol_id())
            ]
        );
        let s = e.create_data_source(&c.q.handle(), ());
        s.offer("text/plain".into());
        ed.set_selection(Some(&s));
        let t = w.create_data_source(&c.q.handle(), ());
        t.offer("text/plain".into());
        wd.set_primary_selection(Some(&t));
        c.sync();
        assert_eq!(c.s.events.len(), 2);
        s.destroy();
        t.destroy();
        ed.destroy();
        wd.destroy();
        other.release();
        e.destroy();
        w.destroy();
        c.sync();
    });
    f.drain();
    client.join().unwrap();
    assert!(f.seat.selection().source().is_none());
    assert!(other.primary_selection().source().is_none());
}

// Copy and restore actual MIME bytes over an anonymous peer connection; only
// the fixture's own Seat, compositor and private temporary history are used.
#[test]
fn shell_clipboard_history_captures_and_restores_a_native_peer_selection() {
    use lawn_compositor::shell::clipboard::{
        clipboard_history::ClipboardHistory, clipboard_monitor::ENTRY_TYPE,
        clipboard_store::DEFAULT_LIMIT,
    };
    use lawn_toolkit::base::file::TemporaryDirectory;
    let f = Fixture::allow();
    let dir = TemporaryDirectory::new().unwrap();
    let history = ClipboardHistory::new(
        f._main.event_loop(),
        None,
        f.seat.selection(),
        dir.path().join("history"),
        DEFAULT_LIMIT,
    );
    let peer = f.peer();
    let (tx, go) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let m = c.ext();
        let d = m.get_data_device(&c.seat, &c.q.handle(), ());
        let src = m.create_data_source(&c.q.handle(), ());
        src.offer("text/plain".into());
        src.offer("image/png".into());
        d.set_selection(Some(&src));
        while go.try_recv().is_err() {
            c.sync();
        }
        c.sync();
        let offer = c.s.e_regular.clone().unwrap();
        assert!(c.s.events.contains(&Event::Cancelled(true)));
        let restored = c.read(|fd| offer.receive("text/plain".into(), fd));
        assert_eq!(restored, b"ext\0data");
        assert_eq!(c.read(|fd| offer.receive("TEXT".into(), fd)), restored);
        assert_eq!(
            c.read(|fd| offer.receive("application/x-cutefish-clipboard".into(), fd)),
            b"1"
        );
        d.destroy();
        src.destroy();
        m.destroy();
        c.sync();
    });
    let end = Instant::now() + Duration::from_secs(8);
    while history.model().count() == 0 {
        f.tick();
        f._main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    assert_eq!(history.model().detail(0).as_bytes(), b"ext\0data");
    history.copy(0);
    while !f
        .seat
        .selection()
        .source()
        .is_some_and(|s| s.supports(ENTRY_TYPE))
    {
        f.tick();
        f._main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    tx.send(()).unwrap();
    while !client.is_finished() {
        f.tick();
        f._main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    client.join().unwrap();
    assert_eq!(history.model().count(), 1);
}

#[test]
fn data_control_revocation_stops_existing_offers_and_mutations_for_both_protocols() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let allowed = Arc::new(AtomicBool::new(true));
    let policy = allowed.clone();
    let f = Fixture::new(Arc::new(move |_| policy.load(Ordering::SeqCst)));
    let s = DataSource::new(Rc::new(Synthetic));
    s.offer("text/plain");
    f.seat.selection().set_source(Some(s));
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Peer::new(peer);
        let ext = c.ext();
        let wlr = c.wlr(2);
        let e = ext.get_data_device(&c.seat, &c.q.handle(), ());
        let w = wlr.get_data_device(&c.seat, &c.q.handle(), ());
        c.sync();
        let eo = c.s.e_regular.clone().unwrap();
        let wo = c.s.w_regular.clone().unwrap();
        assert_eq!(
            c.read(|fd| eo.receive("text/plain".into(), fd)),
            b"original\0data"
        );
        c.checkpoint(&tx, &permit);
        assert!(c.read(|fd| eo.receive("text/plain".into(), fd)).is_empty());
        assert!(c.read(|fd| wo.receive("text/plain".into(), fd)).is_empty());
        e.set_selection(None);
        w.set_selection(None);
        c.sync();
        assert!(
            c.s.events
                .contains(&Event::Finished(true, e.id().protocol_id()))
        );
        assert!(
            c.s.events
                .contains(&Event::Finished(false, w.id().protocol_id()))
        );
        c.checkpoint(&tx, &permit);
        assert!(c.read(|fd| eo.receive("text/plain".into(), fd)).is_empty());
        assert!(c.read(|fd| wo.receive("text/plain".into(), fd)).is_empty());
        c.sync();
    });
    f.recv(&rx);
    allowed.store(false, Ordering::SeqCst);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.seat.selection().source().is_some());
    allowed.store(true, Ordering::SeqCst);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
