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
    Control(bool),
    Meta(bool),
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
                TypistAction::Control(pressed) => {
                    keyboard.key(0, ev::KEY_LEFTCTRL, u32::from(pressed))
                }
                TypistAction::Meta(pressed) => {
                    keyboard.key(0, ev::KEY_LEFTMETA, u32::from(pressed))
                }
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

    // Changing the convention while a virtual modifier is pressed must
    // release the same translator key, not its newly remapped counterpart.
    use lawn_compositor::input::types::ShortcutConvention;
    seat.set_shortcut_convention(ShortcutConvention::Pc);
    type_action(TypistAction::Control(true));
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_LEFTCTRL, true))
    );
    seat.set_shortcut_convention(ShortcutConvention::Command);
    type_action(TypistAction::Control(false));
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_LEFTCTRL, false))
    );
    assert!(seat.client_pressed_keys().is_empty());

    // Two original keys can share a mapped code across a convention
    // change. It must stay down until the last virtual key is released.
    seat.set_shortcut_convention(ShortcutConvention::Pc);
    type_action(TypistAction::Control(true));
    let held = app_action(AppCommand::Sync).keys;
    assert_eq!(held.last(), Some(&(ev::KEY_LEFTCTRL, true)));
    seat.set_shortcut_convention(ShortcutConvention::Command);
    type_action(TypistAction::Meta(true));
    type_action(TypistAction::Control(false));
    assert_eq!(app_action(AppCommand::Sync).keys, held);
    assert!(seat.client_pressed_keys().contains_key(&ev::KEY_LEFTCTRL));

    type_action(TypistAction::Hold);
    assert_eq!(
        app_action(AppCommand::Sync).keys.last(),
        Some(&(ev::KEY_LEFTSHIFT, true))
    );
    // Destroying the keyboard after another convention change releases
    // both the regular modifier and the original mapped code.
    seat.set_shortcut_convention(ShortcutConvention::Pc);
    type_action(TypistAction::Destroy);
    let released = app_action(AppCommand::Sync).keys;
    assert!(released.ends_with(&[(ev::KEY_LEFTSHIFT, false), (ev::KEY_LEFTCTRL, false)]));
    assert!(seat.client_pressed_keys().is_empty());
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

#[test]
fn native_shell_keyboard_uses_delivered_seat_and_one_ime_relay() {
    use lawn_compositor::{
        compositor::sub_surface::SurfaceId,
        input::{
            input_manager::InputManager,
            types::{KeyboardModifierLayout, ShortcutConvention},
        },
        session::{session_controller::SessionController, session_state::SessionState},
        shell::{
            shell_keyboard::{ShellKeyboard, ShellKeyboardWindow},
            shell_text_input::ShellTextWindow,
            shell_window_surface::ShellWindowSurface,
        },
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::ui::{
        embedded_host::EmbeddedHost,
        embedded_window::EmbeddedWindow,
        event::{
            CONTROL_MODIFIER, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER, TextInputEvent,
            TextInputState,
        },
    };
    use std::cell::RefCell;

    #[derive(Default)]
    struct ToolkitTextNotifications(Vec<Option<TextInputState>>);
    impl EmbeddedHost for ToolkitTextNotifications {
        type DragSource = ();
        fn text_input_changed(
            &mut self,
            _: &EmbeddedWindow,
            state: Option<&TextInputState>,
            _: bool,
        ) {
            self.0.push(state.cloned());
        }
    }

    // The fixture records at the explicit GPUI host callback boundary. The
    // surface, Toolkit focus state, Seat keyboard and IME transport are real.
    struct HostWindow {
        id: SurfaceId,
        embedded: Rc<RefCell<EmbeddedWindow>>,
        focuses: RefCell<Vec<bool>>,
        modifiers: RefCell<Vec<(u32, bool)>>,
        text_notifications: RefCell<ToolkitTextNotifications>,
        keys: RefCell<Vec<(KeyEvent, bool)>>,
        edits: RefCell<Vec<TextInputEvent>>,
        #[cfg(feature = "gpui-content")]
        seat: Rc<Seat>,
        #[cfg(feature = "gpui-content")]
        platform_inputs: RefCell<Vec<gpui::PlatformInput>>,
    }
    impl ShellTextWindow for HostWindow {
        fn surface(&self) -> SurfaceId {
            self.id
        }
        fn text_input(&self, event: TextInputEvent) {
            self.edits.borrow_mut().push(event);
        }
    }
    impl ShellKeyboardWindow for HostWindow {
        fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>> {
            &self.embedded
        }
        fn keyboard_focus_changed(&self, focused: bool) {
            self.embedded
                .borrow_mut()
                .set_keyboard_focus(&mut *self.text_notifications.borrow_mut(), focused);
            self.focuses.borrow_mut().push(focused);
        }
        fn keyboard_modifiers_changed(&self, modifiers: u32, capslock: bool) {
            self.modifiers.borrow_mut().push((modifiers, capslock));
            #[cfg(feature = "gpui-content")]
            self.platform_inputs.borrow_mut().push(
                lawn_compositor::toolkit::gpui_input::modifiers_input(modifiers, capslock),
            );
        }
        fn key(&self, event: KeyEvent, pressed: bool) {
            #[cfg(feature = "gpui-content")]
            {
                let mapped = {
                    let tracker = self.seat.client_xkb_tracker();
                    lawn_compositor::toolkit::gpui_input::keyboard_input(&event, pressed, &tracker)
                };
                if let Some(input) = mapped {
                    self.platform_inputs.borrow_mut().push(input);
                }
            }
            self.keys.borrow_mut().push((event, pressed));
        }
    }
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    assert!(seat.set_keyboard_layout("us"));
    seat.set_key_repeat_settings(KeyRepeatSettings {
        enabled: false,
        ..Default::default()
    });
    let session = SessionController::new(None, None, SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    manager.set_session_gate(Some(session.clone()));
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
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

    let (native_a, native_b, other) = dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, Rect::new(0, 0, 1280, 720));
            let mut a = ShellWindowSurface::new(
                tree,
                dispatcher.clone(),
                manager.clone(),
                101,
                WindowRole::Picker,
            )
            .unwrap();
            a.set_geometry(tree, Rect::new(30, 30, 700, 500));
            a.show(tree);
            let mut b = ShellWindowSurface::new(
                tree,
                dispatcher.clone(),
                manager.clone(),
                102,
                WindowRole::Picker,
            )
            .unwrap();
            b.set_geometry(tree, Rect::new(50, 60, 700, 500));
            b.show(tree);
            seat.set_focused_surface(tree, Some(a.surface()), true);
            (a, b, tree.create_surface())
        })
        .unwrap();
    let host = |native: &ShellWindowSurface| {
        Rc::new(HostWindow {
            id: native.surface(),
            embedded: native.embedded_window().clone(),
            focuses: RefCell::default(),
            modifiers: RefCell::default(),
            text_notifications: RefCell::default(),
            keys: RefCell::default(),
            edits: RefCell::default(),
            #[cfg(feature = "gpui-content")]
            seat: seat.clone(),
            #[cfg(feature = "gpui-content")]
            platform_inputs: RefCell::default(),
        })
    };
    let a = host(&native_a);
    let b = host(&native_b);
    let host_a: Rc<dyn ShellKeyboardWindow> = a.clone();
    let host_b: Rc<dyn ShellKeyboardWindow> = b.clone();
    let keyboard = dispatcher
        .mutate(|tree| {
            let owner = ShellKeyboard::new(
                tree,
                &dispatcher,
                main.event_loop(),
                &seat,
                &session,
                &relay,
            )
            .unwrap();
            assert_eq!(
                ShellKeyboard::new(
                    tree,
                    &dispatcher,
                    main.event_loop(),
                    &seat,
                    &session,
                    &relay
                )
                .err()
                .unwrap()
                .kind(),
                std::io::ErrorKind::AlreadyExists
            );
            // Source focus precedes the actual host mount. Registration, not a
            // synthetic replay, supplies the one missing focus transition.
            assert!(!a.embedded.borrow().has_keyboard_focus());
            assert!(owner.register(tree, &native_a, &host_b).is_err());
            owner.register(tree, &native_a, &host_a).unwrap();
            owner.register(tree, &native_b, &host_b).unwrap();
            owner.register(tree, &native_a, &host_a).unwrap();
            owner
        })
        .unwrap();
    // Another hierarchy can allocate the identical numeric SurfaceId.
    // Neither its real native wrapper nor its borrowed tree is this owner.
    let foreign_scene = Scene::default();
    let foreign_dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), foreign_scene.root());
    let foreign_manager = WindowManager::new(
        foreign_dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let foreign = foreign_dispatcher
        .mutate(|tree| {
            ShellWindowSurface::new(
                tree,
                foreign_dispatcher.clone(),
                foreign_manager.clone(),
                101,
                WindowRole::Picker,
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(foreign.surface(), native_a.surface());
    let foreign_host: Rc<dyn ShellKeyboardWindow> = host(&foreign);
    dispatcher
        .mutate(|tree| {
            assert_eq!(
                keyboard
                    .register(tree, &foreign, &foreign_host)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidInput
            );
            // Same ID, different actual Toolkit embedded object.
            let forged: Rc<dyn ShellKeyboardWindow> = Rc::new(HostWindow {
                id: native_a.surface(),
                embedded: native_b.embedded_window().clone(),
                focuses: RefCell::default(),
                modifiers: RefCell::default(),
                text_notifications: RefCell::default(),
                keys: RefCell::default(),
                edits: RefCell::default(),
                #[cfg(feature = "gpui-content")]
                seat: seat.clone(),
                #[cfg(feature = "gpui-content")]
                platform_inputs: RefCell::default(),
            });
            assert_eq!(
                keyboard
                    .register(tree, &native_a, &forged)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidInput
            );
        })
        .unwrap();
    foreign_dispatcher
        .mutate(|tree| {
            assert_eq!(
                keyboard
                    .register(tree, &native_a, &host_a)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidInput
            );
            assert_eq!(
                ShellKeyboard::new(
                    tree,
                    &foreign_dispatcher,
                    main.event_loop(),
                    &seat,
                    &session,
                    &relay
                )
                .err()
                .unwrap()
                .kind(),
                std::io::ErrorKind::InvalidInput
            );
        })
        .unwrap();
    assert_eq!(*a.focuses.borrow(), [true]);
    assert_eq!(*a.modifiers.borrow(), [(0, false)]);
    assert!(b.modifiers.borrow().is_empty());
    assert!(a.embedded.borrow().has_keyboard_focus());
    assert!(!b.embedded.borrow().has_keyboard_focus());

    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let key = |stamp, code, pressed| {
        dispatcher
            .mutate(|tree| {
                input.on_key(tree, stamp, code, pressed, KeyboardModifierLayout::Pc);
            })
            .unwrap();
    };
    seat.set_shortcut_convention(ShortcutConvention::Command);
    key(1_000_000, ev::KEY_LEFTALT, true); // physical Command on a PC keyboard
    key(2_000_000, ev::KEY_C, true);
    let command = a
        .keys
        .borrow()
        .iter()
        .find(|(event, down)| *down && event.keycode == ev::KEY_C)
        .unwrap()
        .0
        .clone();
    assert_eq!(
        command.modifiers & (CONTROL_MODIFIER | SUPER_MODIFIER),
        CONTROL_MODIFIER
    );
    assert_eq!(command.text, "c");
    #[cfg(feature = "gpui-content")]
    {
        // The mapper ran synchronously inside the actual source delegated
        // KeyTranslator and reused that exact delivered XKB state.
        let platform = a.platform_inputs.borrow();
        assert!(platform.iter().any(|input| matches!(input,
            gpui::PlatformInput::KeyDown(key) if key.keystroke.key == "c"
                && key.keystroke.modifiers.control && !key.keystroke.modifiers.platform
                && key.keystroke.key_char.is_none()
        )));
        assert!(platform.iter().any(|input| matches!(input,
            gpui::PlatformInput::ModifiersChanged(modifiers) if modifiers.modifiers.control
        )));
        assert!(!platform.iter().any(|input| matches!(input,
            gpui::PlatformInput::KeyDown(key) if key.keystroke.key.starts_with("control")
        )));
    }
    key(3_000_000, ev::KEY_C, false);
    key(4_000_000, ev::KEY_LEFTALT, false);
    seat.set_shortcut_convention(ShortcutConvention::Pc);
    assert!(a.modifiers.borrow().contains(&(CONTROL_MODIFIER, false)));
    assert_eq!(a.modifiers.borrow().last(), Some(&(0, false)));
    // Caps Lock and actual effective modifier changes, not one callback
    // per key. Existing source KeyEvent and native IME remain unchanged.
    let initial = a.modifiers.borrow().len();
    key(4_010_000, ev::KEY_LEFTSHIFT, true);
    key(4_020_000, ev::KEY_A, true);
    key(4_030_000, ev::KEY_A, false);
    key(4_040_000, ev::KEY_LEFTSHIFT, false);
    assert_eq!(
        &a.modifiers.borrow()[initial..],
        &[(SHIFT_MODIFIER, false), (0, false)]
    );
    key(4_050_000, ev::KEY_CAPSLOCK, true);
    key(4_060_000, ev::KEY_CAPSLOCK, false);
    assert_eq!(a.modifiers.borrow().last(), Some(&(0, true)));
    key(4_070_000, ev::KEY_CAPSLOCK, true);
    key(4_080_000, ev::KEY_CAPSLOCK, false);
    assert_eq!(a.modifiers.borrow().last(), Some(&(0, false)));

    // Borrowing focus may intentionally retain a client's logical Keyboard
    // leave state, but must revoke the actual embedded Platform focus.
    let count = a.keys.borrow().len();
    let modifier_count = a.modifiers.borrow().len();
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(other), true))
        .unwrap();
    assert!(!a.embedded.borrow().has_keyboard_focus());
    key(5_000_000, ev::KEY_A, true);
    key(6_000_000, ev::KEY_A, false);
    key(6_010_000, ev::KEY_LEFTSHIFT, true);
    key(6_020_000, ev::KEY_LEFTSHIFT, false);
    assert_eq!(a.keys.borrow().len(), count);
    assert_eq!(a.modifiers.borrow().len(), modifier_count);
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(native_a.surface()), true))
        .unwrap();
    assert_eq!(*a.focuses.borrow(), [true, false, true]);
    assert_eq!(&a.modifiers.borrow()[modifier_count..], &[(0, false)]);

    seat.set_key_repeat_settings(KeyRepeatSettings {
        enabled: true,
        delay: Duration::from_millis(12),
        interval: Duration::from_millis(4),
    });
    let repeated = || {
        a.keys
            .borrow()
            .iter()
            .filter(|(event, pressed)| *pressed && event.keycode == ev::KEY_Z && event.repeat)
            .count()
    };
    key(7_000_000, ev::KEY_Z, true);
    let deadline = Instant::now() + Duration::from_secs(2);
    while repeated() == 0 {
        assert!(
            Instant::now() < deadline,
            "the host-native keyboard must repeat held delivered keys"
        );
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    #[cfg(feature = "gpui-content")]
    assert!(
        a.platform_inputs
            .borrow()
            .iter()
            .any(|input| matches!(input,
                gpui::PlatformInput::KeyDown(key) if key.keystroke.key == "z" && key.is_held
            ))
    );
    key(8_000_000, ev::KEY_Z, false);
    let repeated_before = repeated();
    let end = Instant::now() + Duration::from_millis(30);
    while Instant::now() < end {
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(repeated(), repeated_before);
    seat.set_key_repeat_settings(KeyRepeatSettings {
        enabled: false,
        ..Default::default()
    });

    let state = TextInputState {
        surrounding_text: "abc".into(),
        cursor: 2,
        anchor: 2,
        ..Default::default()
    };
    keyboard.post_text_input(&host_a, Some(state.clone()), false);
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(other), true);
            seat.set_focused_surface(tree, Some(native_a.surface()), true);
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    assert!(
        relay.active().is_none(),
        "deferred IME state cannot cross even an A→other→A focus epoch"
    );
    // Set the actual Toolkit's latch as its platform would, then relay
    // that notification through the source ShellTextInput boundary.
    a.embedded
        .borrow_mut()
        .set_text_input(&mut *a.text_notifications.borrow_mut(), Some(state.clone()));
    assert_eq!(a.text_notifications.borrow().0, [Some(state.clone())]);
    dispatcher
        .mutate(|tree| keyboard.update_text_input(tree, &host_a, Some(&state), false))
        .unwrap();
    assert_eq!(
        relay.active_state().unwrap().surrounding.as_deref(),
        Some("abc")
    );
    let (stream, peer) = UnixStream::pair().unwrap();
    let ime = server.insert_client(stream).unwrap();
    allowed.lock().unwrap().push(ime.id());
    let (it, ir) = mpsc::channel();
    let (out, incoming) = mpsc::channel();
    let worker = thread::spawn(move || ime_worker(peer, ir, out));
    wait(&main, &incoming);
    let ime_action = |action| {
        it.send(action).unwrap();
        wait(&main, &incoming)
    };
    let attached = ime_action(ImeCommand::Attach);
    assert_eq!(attached.activate, 1);
    assert_eq!(ime_action(ImeCommand::Grab).repeat, Some((0, 500)));
    let before = a.keys.borrow().len();
    #[cfg(feature = "gpui-content")]
    let platform_before = a.platform_inputs.borrow().len();
    key(10_000_000, ev::KEY_X, true);
    let grabbed = ime_action(ImeCommand::Sync);
    assert!(
        grabbed
            .grab_keys
            .iter()
            .any(|&(_, code, pressed)| code == ev::KEY_X && pressed)
    );
    assert_eq!(
        a.keys.borrow().len(),
        before,
        "IME capture never duplicates editor input"
    );
    #[cfg(feature = "gpui-content")]
    assert_eq!(a.platform_inputs.borrow().len(), platform_before);
    let captured_index = grabbed
        .grab_keys
        .iter()
        .position(|&(_, code, pressed)| code == ev::KEY_X && pressed)
        .unwrap();
    ime_action(ImeCommand::Forward(captured_index));
    assert_eq!(a.keys.borrow().len(), before + 1);
    assert_eq!(a.keys.borrow().last().unwrap().0.keycode, ev::KEY_X);
    #[cfg(feature = "gpui-content")]
    {
        let platform = a.platform_inputs.borrow();
        assert_eq!(platform.len(), platform_before + 1);
        assert!(
            matches!(platform.last().unwrap(), gpui::PlatformInput::KeyDown(key)
            if key.keystroke.key == "x" && !key.is_held)
        );
    }
    ime_action(ImeCommand::Preedit);
    ime_action(ImeCommand::Commit(attached.ime_serial));
    assert_eq!(a.edits.borrow().last().unwrap().preedit, "你好");
    key(11_000_000, ev::KEY_X, false);
    let after_release = ime_action(ImeCommand::Sync);
    assert!(
        after_release
            .grab_keys
            .iter()
            .any(|&(_, code, pressed)| code == ev::KEY_X && !pressed)
    );
    assert_eq!(a.keys.borrow().len(), before + 1); // no forwarded release yet

    // Expire the real active host without the explicit unregister callback.
    // Native surface/Seat focus survive, so eligibility alone cannot be
    // mistaken for native input-method deactivation.
    let weak_a = Rc::downgrade(&a);
    drop(host_a);
    drop(a);
    assert!(weak_a.upgrade().is_none());
    assert_eq!(seat.focused_surface(), Some(native_a.surface()));
    assert!(relay.active_state().is_none());
    assert!(
        relay.active().is_some(),
        "expired weak window leaves the text ID until reconciliation"
    );
    key(11_100_000, ev::KEY_Y, true);
    key(11_200_000, ev::KEY_Y, false);
    assert!(relay.active().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 1);

    // A replacement on the same native surface must not replay the old
    // forwarded X. The actual Keyboard retained this numeric focus; its
    // pressed-key state can accept a fresh X only if IME reset released it.
    let a = host(&native_a);
    let host_a: Rc<dyn ShellKeyboardWindow> = a.clone();
    dispatcher
        .mutate(|tree| keyboard.register(tree, &native_a, &host_a))
        .unwrap()
        .unwrap();
    assert!(a.keys.borrow().is_empty());
    assert_eq!(*a.modifiers.borrow(), [(0, false)]);
    assert_eq!(
        *a.focuses.borrow(),
        [false, true],
        "replacement host clears stale Toolkit focus before activating"
    );
    assert_eq!(
        a.text_notifications.borrow().0,
        [None],
        "replacing abandoned native focus clears the actual Toolkit field latch"
    );
    a.embedded
        .borrow_mut()
        .set_text_input(&mut *a.text_notifications.borrow_mut(), Some(state.clone()));
    assert_eq!(
        a.text_notifications.borrow().0,
        [None, Some(state.clone())],
        "an equal state is no longer suppressed by the abandoned field latch"
    );
    key(11_300_000, ev::KEY_X, true);
    key(11_400_000, ev::KEY_X, false);
    assert_eq!(
        a.keys
            .borrow()
            .iter()
            .map(|(event, down)| (event.keycode, *down))
            .collect::<Vec<_>>(),
        [(ev::KEY_X, true), (ev::KEY_X, false)]
    );
    let before = a.keys.borrow().len();
    dispatcher
        .mutate(|tree| keyboard.update_text_input(tree, &host_a, Some(&state), false))
        .unwrap();
    assert_eq!(ime_action(ImeCommand::Sync).activate, 2);

    // Sleep/seat authority is independent of WM visual activity and focus
    // identity. It revokes both embedded keyboard focus and native IME.
    let modifier_count = a.modifiers.borrow().len();
    session.set_sleeping(true);
    assert!(!a.embedded.borrow().has_keyboard_focus());
    assert!(relay.active_state().is_none());
    assert_eq!(ime_action(ImeCommand::Sync).deactivate, 2);
    key(11_500_000, ev::KEY_LEFTSHIFT, true);
    key(11_600_000, ev::KEY_LEFTSHIFT, false);
    assert_eq!(a.modifiers.borrow().len(), modifier_count);
    session.set_sleeping(false);
    assert!(a.embedded.borrow().has_keyboard_focus());
    assert_eq!(&a.modifiers.borrow()[modifier_count..], &[(0, false)]);
    assert_eq!(a.keys.borrow().len(), before);
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(native_b.surface()), true);
            keyboard.update_text_input(tree, &host_a, Some(&state), false);
        })
        .unwrap();
    assert!(relay.active_state().is_none());
    assert!(!a.embedded.borrow().has_keyboard_focus());
    assert!(b.embedded.borrow().has_keyboard_focus());
    assert_eq!(*b.modifiers.borrow(), [(0, false)]);
    key(12_000_000, ev::KEY_B, true);
    key(13_000_000, ev::KEY_B, false);
    assert_eq!(b.keys.borrow().len(), 2);
    assert_eq!(b.keys.borrow()[0].0.text, "b");
    dispatcher
        .mutate(|tree| keyboard.unregister(tree, &host_b))
        .unwrap();
    assert!(!b.embedded.borrow().has_keyboard_focus());
    key(14_000_000, ev::KEY_B, true);
    key(15_000_000, ev::KEY_B, false);
    assert_eq!(b.keys.borrow().len(), 2);
    dispatcher
        .mutate(|tree| {
            seat.set_focused_surface(tree, Some(native_a.surface()), false);
            keyboard.shutdown(tree);
        })
        .unwrap();
    assert!(!a.embedded.borrow().has_keyboard_focus());
    it.send(ImeCommand::Exit).unwrap();
    worker.join().unwrap();
}
