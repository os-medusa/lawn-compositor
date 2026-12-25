// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{evdev_codes as ev, seat::Seat, types::KeyRepeatSettings},
    scene::{node::Node, scene::Scene},
    wayland::protocols::{
        ProtocolState,
        input_method_relay::InputMethodManager,
        native_input_method_v2::{Authorizer, create_input_method_v2_global},
        native_text_input_v3::create_text_input_v3_global,
        virtual_keyboard::create_virtual_keyboard_v1_global,
        wl_compositor::create_compositor_global,
        wl_seat::create_seat_global,
        wl_shm::create_shm_global,
    },
};
use lawn_toolkit::base::geometry::{Point, Rect};
use std::{
    fs::File,
    io::Read,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Proxy, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3 as text_manager, zwp_text_input_v3 as text,
};
use wayland_server::{Resource, backend::ClientId};

mod im {
    #![allow(
        dead_code,
        unused_imports,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::wp::text_input::zv3::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::wp::text_input::zv3::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/input-method-unstable-v2.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/input-method-unstable-v2.xml");
}
mod vk {
    #![allow(
        dead_code,
        unused_imports,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/virtual-keyboard-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/virtual-keyboard-unstable-v1.xml");
}
use im::{
    zwp_input_method_keyboard_grab_v2 as grab, zwp_input_method_manager_v2 as method_manager,
    zwp_input_method_v2 as method, zwp_input_popup_surface_v2 as popup,
};
use vk::{
    zwp_virtual_keyboard_manager_v1 as keyboard_manager, zwp_virtual_keyboard_v1 as keyboard,
};

#[derive(Clone, Debug, Default)]
struct Events {
    enter: u32,
    leave: u32,
    done: u32,
    text_serial: u32,
    text_id: u32,
    preedit: Option<String>,
    commit: Option<String>,
    deletion: Option<(u32, u32)>,
    activate: u32,
    deactivate: u32,
    unavailable: u32,
    ime_serial: u32,
    surrounding: Option<String>,
    popup_rect: Option<Rect>,
    grab_keys: Vec<(u32, u32, bool)>,
    keys: Vec<(u32, bool)>,
    repeat: Option<(i32, i32)>,
    keymap: Vec<u8>,
    modifiers: u32,
    saw_method: bool,
    saw_virtual: bool,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for Events {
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
macro_rules! discard {
    ($interface:ty,$event:ty) => {
        impl wayland_client::Dispatch<$interface, ()> for Events {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: $event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
discard!(wl_compositor::WlCompositor, wl_compositor::Event);
discard!(wl_surface::WlSurface, wl_surface::Event);
discard!(wl_seat::WlSeat, wl_seat::Event);
discard!(wl_shm::WlShm, wl_shm::Event);
discard!(wl_shm_pool::WlShmPool, wl_shm_pool::Event);
discard!(wl_buffer::WlBuffer, wl_buffer::Event);
discard!(text_manager::ZwpTextInputManagerV3, text_manager::Event);
discard!(
    method_manager::ZwpInputMethodManagerV2,
    method_manager::Event
);
discard!(
    keyboard_manager::ZwpVirtualKeyboardManagerV1,
    keyboard_manager::Event
);
discard!(keyboard::ZwpVirtualKeyboardV1, keyboard::Event);
impl wayland_client::Dispatch<text::ZwpTextInputV3, ()> for Events {
    fn event(
        s: &mut Self,
        _: &text::ZwpTextInputV3,
        e: text::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            text::Event::Enter { .. } => s.enter += 1,
            text::Event::Leave { .. } => s.leave += 1,
            text::Event::Done { serial } => {
                s.done += 1;
                s.text_serial = serial;
            }
            text::Event::PreeditString { text, .. } => s.preedit = text,
            text::Event::CommitString { text } => s.commit = text,
            text::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => s.deletion = Some((before_length, after_length)),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<method::ZwpInputMethodV2, ()> for Events {
    fn event(
        s: &mut Self,
        _: &method::ZwpInputMethodV2,
        e: method::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            method::Event::Activate => s.activate += 1,
            method::Event::Deactivate => s.deactivate += 1,
            method::Event::Done => s.ime_serial += 1,
            method::Event::Unavailable => s.unavailable += 1,
            method::Event::SurroundingText { text, .. } => s.surrounding = Some(text),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<popup::ZwpInputPopupSurfaceV2, ()> for Events {
    fn event(
        s: &mut Self,
        _: &popup::ZwpInputPopupSurfaceV2,
        e: popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let popup::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = e;
        s.popup_rect = Some(Rect::new(x, y, width, height));
    }
}
impl wayland_client::Dispatch<grab::ZwpInputMethodKeyboardGrabV2, ()> for Events {
    fn event(
        s: &mut Self,
        _: &grab::ZwpInputMethodKeyboardGrabV2,
        e: grab::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            grab::Event::Keymap { fd, size, .. } => {
                let mut bytes = vec![];
                File::from(fd).read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes.len(), size as usize);
                s.keymap = bytes;
            }
            grab::Event::RepeatInfo { rate, delay } => s.repeat = Some((rate, delay)),
            grab::Event::Modifiers { .. } => s.modifiers += 1,
            grab::Event::Key {
                time, key, state, ..
            } => s.grab_keys.push((
                time,
                key,
                state == WEnum::Value(wl_keyboard::KeyState::Pressed),
            )),
        }
    }
}
impl wayland_client::Dispatch<wl_keyboard::WlKeyboard, ()> for Events {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        e: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { key, state, .. } = e {
            s.keys
                .push((key, state == WEnum::Value(wl_keyboard::KeyState::Pressed)));
        }
    }
}
fn file(bytes: &[u8]) -> File {
    use std::io::{Seek, SeekFrom, Write};
    let fd = rustix::fs::memfd_create("lawn-ime-fixture", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let mut f = File::from(fd);
    f.write_all(bytes).unwrap();
    f.seek(SeekFrom::Start(0)).unwrap();
    f
}
enum AppCommand {
    Sync,
    Enable,
    Commit,
    Disable,
    Exit,
}
enum ImeCommand {
    Sync,
    Attach,
    Duplicate,
    Preedit,
    Commit(u32),
    Replace,
    Stale(u32),
    Popup,
    Grab,
    RestoreKeymap(Vec<u8>),
    Forward(usize),
    ForwardRaw(u32, u32, bool),
    DestroyMethod,
    Exit,
}
fn app_worker(socket: UnixStream, recv: mpsc::Receiver<AppCommand>, answer: mpsc::Sender<Events>) {
    let conn = Connection::from_socket(socket).unwrap();
    let (globals, mut queue) = registry_queue_init::<Events>(&conn).unwrap();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
    let tm: text_manager::ZwpTextInputManagerV3 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut events = Events {
        saw_method: globals
            .bind::<method_manager::ZwpInputMethodManagerV2, _, _>(&qh, 1..=1, ())
            .is_ok(),
        saw_virtual: globals
            .bind::<keyboard_manager::ZwpVirtualKeyboardManagerV1, _, _>(&qh, 1..=1, ())
            .is_ok(),
        ..Default::default()
    };
    let _key = seat.get_keyboard(&qh, ());
    let _surface = compositor.create_surface(&qh, ());
    let text = tm.get_text_input(&seat, &qh, ());
    events.text_id = text.id().protocol_id();
    text.enable();
    text.commit();
    queue.roundtrip(&mut events).unwrap();
    answer.send(events.clone()).unwrap();
    while let Ok(action) = recv.recv() {
        match action {
            AppCommand::Sync => {}
            AppCommand::Enable => {
                text.enable();
                text.set_surrounding_text("a中b".into(), 4, 4);
                text.set_cursor_rectangle(100, 700, 2, 15);
                text.commit();
            }
            AppCommand::Commit => text.commit(),
            AppCommand::Disable => {
                text.disable();
                text.commit();
            }
            AppCommand::Exit => break,
        }
        queue.roundtrip(&mut events).unwrap();
        answer.send(events.clone()).unwrap();
    }
}
fn ime_worker(socket: UnixStream, recv: mpsc::Receiver<ImeCommand>, answer: mpsc::Sender<Events>) {
    let conn = Connection::from_socket(socket).unwrap();
    let (globals, mut queue) = registry_queue_init::<Events>(&conn).unwrap();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let mm: method_manager::ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, ()).unwrap();
    let km: keyboard_manager::ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut events = Events {
        saw_method: true,
        saw_virtual: true,
        ..Default::default()
    };
    let mut method: Option<method::ZwpInputMethodV2> = None;
    let mut _popup = None;
    let mut _grab = None;
    let mut virtual_key: Option<keyboard::ZwpVirtualKeyboardV1> = None;
    let mut _surface = None;
    let mut _buffer = None;
    queue.roundtrip(&mut events).unwrap();
    answer.send(events.clone()).unwrap();
    while let Ok(action) = recv.recv() {
        match action {
            ImeCommand::Sync => {}
            ImeCommand::Attach => {
                method = Some(mm.get_input_method(&seat, &qh, ()));
            }
            ImeCommand::Duplicate => {
                let dup = mm.get_input_method(&seat, &qh, ());
                queue.roundtrip(&mut events).unwrap();
                dup.destroy();
            }
            ImeCommand::Preedit => method
                .as_ref()
                .unwrap()
                .set_preedit_string("你好".into(), 6, 6),
            ImeCommand::Commit(serial) => method.as_ref().unwrap().commit(serial),
            ImeCommand::Replace => {
                let m = method.as_ref().unwrap();
                m.delete_surrounding_text(3, 1);
                m.commit_string("世界".into());
                m.commit(events.ime_serial);
            }
            ImeCommand::Stale(serial) => {
                let m = method.as_ref().unwrap();
                m.commit_string("stale".into());
                m.commit(serial);
            }
            ImeCommand::Popup => {
                let s = compositor.create_surface(&qh, ());
                _popup = Some(
                    method
                        .as_ref()
                        .unwrap()
                        .get_input_popup_surface(&s, &qh, ()),
                );
                let f = file(&vec![0u8; 300 * 120 * 4]);
                let pool = shm.create_pool(f.as_fd(), 300 * 120 * 4, &qh, ());
                let b = pool.create_buffer(0, 300, 120, 1200, wl_shm::Format::Argb8888, &qh, ());
                pool.destroy();
                s.attach(Some(&b), 0, 0);
                s.commit();
                _surface = Some(s);
                _buffer = Some(b);
            }
            ImeCommand::Grab => {
                _grab = Some(method.as_ref().unwrap().grab_keyboard(&qh, ()));
                queue.roundtrip(&mut events).unwrap();
                assert!(!events.keymap.is_empty());
                let v = km.create_virtual_keyboard(&seat, &qh, ());
                let f = file(&events.keymap);
                v.keymap(1, f.as_fd(), events.keymap.len() as u32);
                virtual_key = Some(v);
            }
            ImeCommand::RestoreKeymap(bytes) => {
                let f = file(&bytes);
                virtual_key
                    .as_ref()
                    .unwrap()
                    .keymap(1, f.as_fd(), bytes.len() as u32);
            }
            ImeCommand::Forward(index) => {
                let (time, key, pressed) = events.grab_keys[index];
                virtual_key
                    .as_ref()
                    .unwrap()
                    .key(time, key, u32::from(pressed));
            }
            ImeCommand::ForwardRaw(time, key, pressed) => {
                virtual_key
                    .as_ref()
                    .unwrap()
                    .key(time, key, u32::from(pressed))
            }
            ImeCommand::DestroyMethod => {
                method.take().unwrap().destroy();
            }
            ImeCommand::Exit => break,
        }
        queue.roundtrip(&mut events).unwrap();
        answer.send(events.clone()).unwrap();
    }
}
fn wait(main: &MainLoop, rx: &mpsc::Receiver<Events>) -> Events {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match rx.try_recv() {
            Ok(e) => return e,
            Err(mpsc::TryRecvError::Disconnected) => panic!("wire client disconnected"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        assert!(Instant::now() < deadline, "IME native roundtrip deadline");
        main.event_loop().dispatch().unwrap();
        thread::yield_now();
    }
}
#[test]
fn native_authorized_ime_edits_popup_and_grab_forwarding() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let layer = scene.root().add_child(Node::new("input-method")).unwrap();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let seat = Seat::new();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    create_seat_global(&server, seat.clone()).unwrap();
    let relay = InputMethodManager::new(&server, seat.clone()).unwrap();
    relay.set_popup_layer(layer.clone());
    relay.set_placement_area(Rc::new(|_| Rect::new(0, 0, 1000, 800)));
    create_text_input_v3_global(&server, relay.clone()).unwrap();
    let allowed = Arc::new(Mutex::new(Vec::<ClientId>::new()));
    let authorize: Authorizer = Arc::new({
        let allowed = allowed.clone();
        move |c| allowed.lock().unwrap().contains(&c.id())
    });
    create_input_method_v2_global(&server, relay.clone(), authorize.clone()).unwrap();
    create_virtual_keyboard_v1_global(&server, relay.clone(), authorize, Arc::new(|_| false))
        .unwrap();
    server.start_on(main.event_loop()).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    let app = server.insert_client(stream).unwrap();
    let (at, ar) = mpsc::channel();
    let (aout, ain) = mpsc::channel();
    let app_thread = thread::spawn(move || app_worker(peer, ar, aout));
    let a = wait(&main, &ain);
    assert!(!a.saw_method && !a.saw_virtual);
    assert_eq!(a.enter, 0);
    assert_eq!(a.done, 1);
    let app_surface = server
        .with_state(|s| {
            s.surface_resources
                .surfaces()
                .into_iter()
                .find(|id| {
                    s.surface_resources
                        .resource_for_surface(*id)
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == app.id()
                })
                .unwrap()
        })
        .unwrap();
    dispatcher
        .mutate(|t| seat.set_focused_surface(t, Some(app_surface), false))
        .unwrap();
    let app_action = |a| {
        at.send(a).unwrap();
        wait(&main, &ain)
    };
    let a = app_action(AppCommand::Enable);
    assert_eq!(a.enter, 1);
    assert_eq!(a.text_serial, 2);
    let (stream, peer) = UnixStream::pair().unwrap();
    let ime = server.insert_client(stream).unwrap();
    allowed.lock().unwrap().push(ime.id());
    let (it, ir) = mpsc::channel();
    let (iout, iin) = mpsc::channel();
    let ime_thread = thread::spawn(move || ime_worker(peer, ir, iout));
    assert!(wait(&main, &iin).saw_method);
    let ime_action = |a| {
        it.send(a).unwrap();
        wait(&main, &iin)
    };
    let i = ime_action(ImeCommand::Attach);
    assert_eq!(i.activate, 1);
    assert_eq!(i.surrounding.as_deref(), Some("a中b"));
    assert_eq!(i.ime_serial, 1);
    assert_eq!(ime_action(ImeCommand::Duplicate).unavailable, 1);
    ime_action(ImeCommand::Preedit);
    assert!(app_action(AppCommand::Sync).preedit.is_none());
    ime_action(ImeCommand::Commit(1));
    assert_eq!(
        app_action(AppCommand::Sync).preedit.as_deref(),
        Some("你好")
    );
    ime_action(ImeCommand::Replace);
    let a = app_action(AppCommand::Sync);
    assert_eq!(a.commit.as_deref(), Some("世界"));
    assert_eq!(a.deletion, Some((3, 1)));
    assert!(a.preedit.is_none());
    app_action(AppCommand::Commit);
    let i = ime_action(ImeCommand::Sync);
    assert_eq!(i.ime_serial, 2);
    ime_action(ImeCommand::Stale(1));
    assert_eq!(app_action(AppCommand::Sync).commit.as_deref(), Some("世界"));
    let i = ime_action(ImeCommand::Popup);
    assert_eq!(i.popup_rect, Some(Rect::new(0, 120, 2, 15)));
    let popup_surface = server
        .with_state(|s| {
            s.surface_resources
                .surfaces()
                .into_iter()
                .find(|id| *id != app_surface)
                .unwrap()
        })
        .unwrap();
    dispatcher.read(|t| {
        assert!(t.has_role(popup_surface));
        assert!(!t.is_hidden(popup_surface));
        let node = t.surface_node(popup_surface).unwrap();
        assert_eq!(node.with(|n| n.parent()).flatten(), Some(layer.clone()));
        assert_eq!(
            node.with(|n| n.absolute_position()),
            Some(Point::new(100, 580))
        );
    });
    let i = ime_action(ImeCommand::Grab);
    assert!(!i.keymap.is_empty());
    assert!(i.repeat.is_some());
    assert!(relay.grabs_keyboard());
    let stale_keymap = i.keymap.clone();
    assert!(seat.set_keyboard_layout("de"));
    let new_keymap = ime_action(ImeCommand::Sync).keymap;
    assert_ne!(new_keymap, stale_keymap);
    ime_action(ImeCommand::RestoreKeymap(stale_keymap));
    seat.set_key_repeat_settings(KeyRepeatSettings {
        enabled: true,
        delay: Duration::from_millis(350),
        interval: Duration::from_millis(25),
    });
    assert_eq!(ime_action(ImeCommand::Sync).repeat, Some((40, 350)));
    seat.on_key(10_000_000, ev::KEY_A, true);
    let i = ime_action(ImeCommand::Sync);
    assert_eq!(i.grab_keys, vec![(10, ev::KEY_A, true)]);
    assert!(app_action(AppCommand::Sync).keys.is_empty());
    ime_action(ImeCommand::Forward(0));
    assert_eq!(app_action(AppCommand::Sync).keys, vec![(ev::KEY_A, true)]);
    ime_action(ImeCommand::ForwardRaw(11, ev::KEY_A, false));
    ime_action(ImeCommand::ForwardRaw(12, ev::KEY_A, true));
    assert_eq!(
        app_action(AppCommand::Sync).keys,
        vec![(ev::KEY_A, true), (ev::KEY_A, false), (ev::KEY_A, true)]
    );
    seat.on_key(15_000_000, ev::KEY_A, false);
    let i = ime_action(ImeCommand::Sync);
    assert_eq!(i.grab_keys[1], (15, ev::KEY_A, false));
    ime_action(ImeCommand::Forward(1));
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_A, false))
    );
    // A forwarded press is explicitly released on disable, and its later
    // physical release must not be delivered to the application twice.
    seat.on_key(20_000_000, ev::KEY_B, true);
    let i = ime_action(ImeCommand::Sync);
    let last = i.grab_keys.len() - 1;
    ime_action(ImeCommand::Forward(last));
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_B, true))
    );
    app_action(AppCommand::Disable);
    let events = app_action(AppCommand::Sync);
    assert_eq!(events.keys.last(), Some(&(ev::KEY_B, false)));
    seat.on_key(21_000_000, ev::KEY_B, false);
    assert_eq!(app_action(AppCommand::Sync).keys, events.keys);
    let i = ime_action(ImeCommand::Sync);
    assert_eq!(i.deactivate, 1);
    assert!(!relay.grabs_keyboard());
    dispatcher.read(|t| {
        assert!(t.is_hidden(popup_surface));
        assert!(
            t.surface_node(popup_surface)
                .unwrap()
                .with(|n| n.parent())
                .flatten()
                .is_none()
        );
    });
    ime_action(ImeCommand::DestroyMethod);
    app_action(AppCommand::Enable);
    ime_action(ImeCommand::Attach);
    assert_eq!(ime_action(ImeCommand::Sync).activate, 2);
    seat.set_session_gate(Some(Rc::new(Gate)));
    let serial = ime_action(ImeCommand::Sync).ime_serial;
    ime_action(ImeCommand::Stale(serial));
    assert_eq!(app_action(AppCommand::Sync).commit.as_deref(), Some("世界"));
    assert!(!relay.grabs_keyboard());
    dispatcher
        .mutate(|t| seat.set_focused_surface(t, None, false))
        .unwrap();
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 2);
    seat.set_session_gate(None);
    it.send(ImeCommand::Exit).unwrap();
    at.send(AppCommand::Exit).unwrap();
    ime_thread.join().unwrap();
    app_thread.join().unwrap();
}

struct Gate;
impl lawn_compositor::input::session_gate::SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        true
    }
    fn input_root(&self) -> Option<lawn_compositor::scene::node::NodeRef> {
        None
    }
    fn allows_focus(&self, _: Option<lawn_compositor::compositor::sub_surface::SurfaceId>) -> bool {
        false
    }
    fn allows_activation(&self) -> bool {
        false
    }
}
enum TypistAction {
    Paste,
    Blocked,
    Hold,
    Destroy,
    Exit,
}
#[test]
fn native_virtual_typist_visibility_key_convention_restriction_and_release() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let seat = Seat::new();
    seat.set_shortcut_convention(lawn_compositor::input::types::ShortcutConvention::Command);
    create_compositor_global(&server.handle());
    create_seat_global(&server, seat.clone()).unwrap();
    let relay = InputMethodManager::new(&server, seat.clone()).unwrap();
    create_text_input_v3_global(&server, relay.clone()).unwrap();
    let typed = Arc::new(Mutex::new(Vec::<ClientId>::new()));
    let typists: Authorizer = Arc::new({
        let typed = typed.clone();
        move |c| typed.lock().unwrap().contains(&c.id())
    });
    create_input_method_v2_global(&server, relay.clone(), Arc::new(|_| false)).unwrap();
    create_virtual_keyboard_v1_global(&server, relay, Arc::new(|_| false), typists).unwrap();
    server.start_on(main.event_loop()).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    server.insert_client(stream).unwrap();
    let (at, ar) = mpsc::channel();
    let (aout, ain) = mpsc::channel();
    let app_thread = thread::spawn(move || app_worker(peer, ar, aout));
    let a = wait(&main, &ain);
    assert!(!a.saw_method && !a.saw_virtual);
    let surface = server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|t| seat.set_focused_surface(t, Some(surface), false))
        .unwrap();
    let app_action = |a| {
        at.send(a).unwrap();
        wait(&main, &ain)
    };
    app_action(AppCommand::Sync);
    let (stream, peer) = UnixStream::pair().unwrap();
    let typist = server.insert_client(stream).unwrap();
    typed.lock().unwrap().push(typist.id());
    let (tt, tr) = mpsc::channel();
    let (tout, tin) = mpsc::channel();
    let typist_thread = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut queue) = registry_queue_init::<Events>(&conn).unwrap();
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
        assert!(
            globals
                .bind::<method_manager::ZwpInputMethodManagerV2, _, _>(&qh, 1..=1, ())
                .is_err()
        );
        let manager: keyboard_manager::ZwpVirtualKeyboardManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        let bytes = b"xkb_keymap {};\0";
        let f = file(bytes);
        keyboard.keymap(1, f.as_fd(), bytes.len() as u32);
        let mut events = Events::default();
        queue.roundtrip(&mut events).unwrap();
        tout.send(events.clone()).unwrap();
        while let Ok(action) = tr.recv() {
            match action {
                TypistAction::Paste => {
                    keyboard.key(0, ev::KEY_LEFTCTRL, 1);
                    keyboard.key(0, ev::KEY_V, 1);
                    keyboard.key(0, ev::KEY_V, 0);
                    keyboard.key(0, ev::KEY_LEFTCTRL, 0);
                }
                TypistAction::Blocked => {
                    keyboard.key(0, ev::KEY_A, 1);
                    keyboard.key(0, ev::KEY_A, 0);
                }
                TypistAction::Hold => keyboard.key(0, ev::KEY_LEFTSHIFT, 1),
                TypistAction::Destroy => keyboard.destroy(),
                TypistAction::Exit => break,
            }
            queue.roundtrip(&mut events).unwrap();
            tout.send(events.clone()).unwrap();
        }
    });
    wait(&main, &tin);
    let type_action = |a| {
        tt.send(a).unwrap();
        wait(&main, &tin)
    };
    type_action(TypistAction::Paste);
    let original = app_action(AppCommand::Sync).keys;
    assert_eq!(
        original,
        vec![
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTCTRL, false)
        ]
    );
    seat.set_session_gate(Some(Rc::new(Gate)));
    type_action(TypistAction::Blocked);
    assert_eq!(app_action(AppCommand::Sync).keys, original);
    seat.set_session_gate(None);
    type_action(TypistAction::Hold);
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_LEFTSHIFT, true))
    );
    type_action(TypistAction::Destroy);
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_LEFTSHIFT, false))
    );
    tt.send(TypistAction::Exit).unwrap();
    at.send(AppCommand::Exit).unwrap();
    typist_thread.join().unwrap();
    app_thread.join().unwrap();
}

// The test executable acts as the source launched-client test helper when
// explicitly selected by the host fixture. No actual desktop IME is used.
#[test]
fn launched_registry_helper() {
    if std::env::var_os("LAWN_IME_FIXTURE").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let log = std::env::var_os("LAWN_IME_LOG").expect("fixture output");
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut queue) = registry_queue_init::<Events>(&conn).unwrap();
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
    let mm: method_manager::ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, ()).unwrap();
    let _method = mm.get_input_method(&seat, &qh, ());
    let _km: keyboard_manager::ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut events = Events::default();
    queue.roundtrip(&mut events).unwrap();
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    writeln!(
        f,
        "ime:{}:{}",
        std::env::var("DISPLAY").unwrap_or_else(|_| "-".into()),
        std::env::var("XAUTHORITY").unwrap_or_else(|_| "-".into())
    )
    .unwrap();
    while queue.blocking_dispatch(&mut events).is_ok() {}
}
#[test]
fn native_protocol_globals_launched_identity_settings_restart_and_shutdown() {
    use lawn_compositor::{
        input::input_method_settings::InputMethodSettings,
        wayland::input_method_globals::InputMethodGlobals,
    };
    use std::{cell::Cell, ffi::OsStr, fs, path::PathBuf};
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let directory =
        TempDir(std::env::temp_dir().join(format!("lawn-ime-globals-{}", std::process::id())));
    fs::create_dir(&directory.0).unwrap();
    let apps = directory.0.join("apps");
    fs::create_dir(&apps).unwrap();
    let log = directory.0.join("log");
    // The fixture paths are /tmp and the cargo test executable, and contain
    // no shell metacharacters. Quote paths inside the source desktop Exec
    // double-quoted argument using single-quotes only for /bin/sh.
    let executable = std::env::current_exe().unwrap();
    let command = format!(
        "/bin/sh -c \"LAWN_IME_FIXTURE=1 LAWN_IME_LOG='{}' exec '{}' --exact launched_registry_helper --nocapture\"",
        log.display(),
        executable.display()
    );
    fs::write(apps.join("ime.desktop"),format!("[Desktop Entry]\nType=Application\nX-KDE-Wayland-VirtualKeyboard=true\nExec={command}\n")).unwrap();
    let settings = Rc::new(InputMethodSettings::new(
        Some(directory.0.join("compositor.conf")),
        vec![apps],
    ));
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let popup = scene.root().add_child(Node::new("ime popup")).unwrap();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_compositor_global(&server.handle());
    server.start_on(main.event_loop()).unwrap();
    let globals = InputMethodGlobals::register(
        &server,
        seat,
        popup,
        None,
        Arc::new(|_| false),
        settings.clone(),
        true,
        "ime.desktop".into(),
    )
    .unwrap();
    let changes = Rc::new(Cell::new(0));
    let _subscription = settings.running_changed.connect({
        let c = changes.clone();
        move |_| c.set(c.get() + 1)
    });
    let lines = || {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let until = |condition: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            main.event_loop().dispatch().unwrap();
            if condition() {
                return;
            }
            assert!(
                Instant::now() < end,
                "IME host launch deadline: {:?}",
                lines()
            );
            thread::sleep(Duration::from_millis(2));
        }
    };
    assert!(!settings.running());
    assert!(settings.input_method().is_empty());
    globals.start_input_method();
    globals.start_input_method();
    until(&|| lines() == ["ime:-:-"]);
    assert!(settings.running());
    assert_eq!(settings.input_method(), "ime.desktop");
    assert_eq!(changes.get(), 1);
    assert!(globals.launcher().process_id() > 0);
    globals.set_input_method_x11_display(OsStr::new(":7"), OsStr::new("/tmp/fixture-auth"));
    until(&|| lines() == ["ime:-:-", "ime::7:/tmp/fixture-auth"]);
    assert!(settings.running());
    assert_eq!(changes.get(), 3);
    // Ordinary clients never see the privileged globals, though text-input
    // itself is available.
    let (stream, peer) = UnixStream::pair().unwrap();
    let app = server.insert_client(stream).unwrap();
    let (at, ar) = mpsc::channel();
    let (aout, ain) = mpsc::channel();
    let app_thread = thread::spawn(move || app_worker(peer, ar, aout));
    let a = wait(&main, &ain);
    assert!(!a.saw_method && !a.saw_virtual);
    let text_id = a.text_id;
    let interface=wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ZwpTextInputV3::interface();
    let backend = server.handle().backend_handle().clone();
    assert!(
        backend
            .object_for_protocol_id(app.id(), interface, text_id)
            .is_ok()
    );
    // Change the persisted selection, which stops the launched child.
    assert!(settings.set_input_method(""));
    until(&|| !settings.running());
    assert_eq!(changes.get(), 4);
    globals.shutdown();
    globals.shutdown();
    until(&|| {
        backend
            .object_for_protocol_id(app.id(), interface, text_id)
            .is_err()
    });
    // A native client may still be connected, but its IME resources are
    // retired and future globals no longer advertised.
    at.send(AppCommand::Exit).unwrap();
    app_thread.join().unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    server.insert_client(stream).unwrap();
    let (answer, read) = mpsc::channel();
    let worker = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, queue) = registry_queue_init::<Events>(&conn).unwrap();
        let qh = queue.handle();
        let visible = globals
            .bind::<text_manager::ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ())
            .is_ok();
        answer.send(visible).unwrap();
    });
    let until = Instant::now() + Duration::from_secs(5);
    let visible = loop {
        if let Ok(v) = read.try_recv() {
            break v;
        }
        assert!(Instant::now() < until);
        main.event_loop().dispatch().unwrap();
    };
    assert!(!visible);
    worker.join().unwrap();
}

#[test]
fn embedded_shell_text_input_reuses_toolkit_state_and_native_relay() {
    use lawn_compositor::{
        compositor::sub_surface::SurfaceId,
        shell::shell_text_input::{ShellTextInput, ShellTextWindow},
    };
    use lawn_toolkit::ui::{
        embedded_host::EmbeddedHost,
        embedded_window::EmbeddedWindow,
        event::{TextInputEvent, TextInputState, TextPurpose},
        geometry::RectF,
    };
    use std::cell::RefCell;
    struct Window {
        surface: SurfaceId,
        edits: RefCell<Vec<TextInputEvent>>,
    }
    impl ShellTextWindow for Window {
        fn surface(&self) -> SurfaceId {
            self.surface
        }
        fn text_input(&self, event: TextInputEvent) {
            self.edits.borrow_mut().push(event);
        }
    }
    struct Host {
        dispatcher: SurfaceDispatcher,
        input: Rc<ShellTextInput>,
        window: Rc<dyn ShellTextWindow>,
    }
    impl EmbeddedHost for Host {
        type DragSource = ();
        fn text_input_changed(
            &mut self,
            _: &EmbeddedWindow,
            state: Option<&TextInputState>,
            from_input_method: bool,
        ) {
            self.dispatcher
                .mutate(|tree| {
                    self.input
                        .update(tree, Some(&self.window), state, from_input_method)
                })
                .unwrap();
        }
    }
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let seat = Seat::new();
    create_seat_global(&server, seat.clone()).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let relay = InputMethodManager::new(&server, seat.clone()).unwrap();
    let allowed = Arc::new(Mutex::new(Vec::<ClientId>::new()));
    let authorize: Authorizer = Arc::new({
        let allowed = allowed.clone();
        move |c| allowed.lock().unwrap().contains(&c.id())
    });
    create_input_method_v2_global(&server, relay.clone(), authorize.clone()).unwrap();
    create_virtual_keyboard_v1_global(&server, relay.clone(), authorize, Arc::new(|_| false))
        .unwrap();
    server.start_on(main.event_loop()).unwrap();
    let surface = dispatcher
        .mutate(|tree| {
            let surface = tree.create_surface();
            seat.set_focused_surface(tree, Some(surface), false);
            surface
        })
        .unwrap();
    let window = Rc::new(Window {
        surface,
        edits: RefCell::default(),
    });
    let text_window: Rc<dyn ShellTextWindow> = window.clone();
    let input = ShellTextInput::new(&relay);
    let mut host = Host {
        dispatcher: dispatcher.clone(),
        input: input.clone(),
        window: text_window.clone(),
    };
    let mut embedded = EmbeddedWindow::new(1);
    embedded.set_keyboard_focus(&mut host, true);
    let mut state = TextInputState {
        surrounding_text: "a中b".into(),
        cursor: 4,
        anchor: 4,
        cursor_rectangle: RectF {
            x: 10.25,
            y: 20.75,
            width: 0.1,
            height: 9.5,
        },
        purpose: TextPurpose::Email,
        hints: 77,
    };
    embedded.set_text_input(&mut host, Some(state.clone()));
    let actual = relay.active_state().unwrap();
    assert_eq!(actual.surrounding.as_deref(), Some("a中b"));
    assert_eq!(actual.rectangle, Some(Rect::new(10, 20, 1, 11)));
    assert_eq!(actual.content, Some((0, 6)));
    assert_eq!(actual.cause, 1);
    let (stream, peer) = UnixStream::pair().unwrap();
    let ime = server.insert_client(stream).unwrap();
    allowed.lock().unwrap().push(ime.id());
    let (it, ir) = mpsc::channel();
    let (out, incoming) = mpsc::channel();
    let worker = thread::spawn(move || ime_worker(peer, ir, out));
    wait(&main, &incoming);
    let ime_action = |a| {
        it.send(a).unwrap();
        wait(&main, &incoming)
    };
    let i = ime_action(ImeCommand::Attach);
    assert_eq!(i.activate, 1);
    assert_eq!(i.surrounding.as_deref(), Some("a中b"));
    ime_action(ImeCommand::Preedit);
    ime_action(ImeCommand::Commit(i.ime_serial));
    assert_eq!(window.edits.borrow().last().unwrap().preedit, "你好");
    assert_eq!(
        window.edits.borrow().last().unwrap().preedit_cursor_begin,
        6
    );
    ime_action(ImeCommand::Replace);
    let edit = window.edits.borrow().last().unwrap().clone();
    assert_eq!(edit.commit, "世界");
    assert_eq!((edit.delete_before, edit.delete_after), (3, 1));
    assert_eq!(edit.preedit_cursor_begin, -1);
    embedded.mark_input_method_cause();
    state.surrounding_text = "世界".into();
    state.cursor = 6;
    state.anchor = 6;
    embedded.set_text_input(&mut host, Some(state.clone()));
    assert_eq!(relay.active_state().unwrap().cause, 0);
    assert_eq!(ime_action(ImeCommand::Sync).activate, 1);
    embedded.set_keyboard_focus(&mut host, false);
    assert!(relay.active_state().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 1);
    embedded.set_keyboard_focus(&mut host, true);
    embedded.set_text_input(&mut host, Some(state.clone()));
    assert_eq!(ime_action(ImeCommand::Sync).activate, 2);
    // Losing actual Seat focus clears the shell context before further
    // Toolkit state can activate an unfocused window.
    let other = dispatcher
        .mutate(|tree| {
            let id = tree.create_surface();
            seat.set_focused_surface(tree, Some(id), false);
            id
        })
        .unwrap();
    assert!(relay.active_state().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 2);
    state.purpose = TextPurpose::Password;
    embedded.set_text_input(&mut host, Some(state.clone()));
    assert!(relay.active_state().is_none());
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(surface), false))
        .unwrap();
    state.cursor_rectangle.width = 0.0;
    embedded.set_text_input(&mut host, Some(state.clone()));
    assert_eq!(relay.active_state().unwrap().content, Some((0, 8)));
    assert_eq!(ime_action(ImeCommand::Sync).activate, 3);
    input.window_destroying(&text_window);
    assert!(relay.active_state().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 3);
    // The same actual internal surface can subsequently own a new field.
    state.cursor_rectangle.x = 11.0;
    embedded.set_text_input(&mut host, Some(state));
    assert_eq!(ime_action(ImeCommand::Sync).activate, 4);
    assert_ne!(surface, other);
    // Resource-less text object destruction still deactivates the native
    // method even though its weak pointer can no longer upgrade.
    drop(host);
    drop(input);
    assert!(relay.active_state().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 4);
    it.send(ImeCommand::Exit).unwrap();
    worker.join().unwrap();
}
