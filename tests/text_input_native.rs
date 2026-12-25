// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    wayland::protocols::{
        ProtocolState, input_method_relay::InputMethodManager,
        native_text_input_v1::create_text_input_v1_global,
        native_text_input_v3::create_text_input_v3_global, wl_compositor::create_compositor_global,
        wl_seat::create_seat_global,
    },
};
use std::{
    os::unix::net::UnixStream,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::wp::text_input::{
    zv1::client::{zwp_text_input_manager_v1 as manager1, zwp_text_input_v1 as v1},
    zv3::client::{zwp_text_input_manager_v3 as manager3, zwp_text_input_v3 as v3},
};
#[derive(Clone, Debug, Default)]
struct Events {
    v1_enter: u32,
    v1_leave: u32,
    modifier_maps: u32,
    v3_enter: u32,
    v3_leave: u32,
    done: u32,
    serial: u32,
    preedit: u32,
    null_preedit: bool,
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
discard!(manager1::ZwpTextInputManagerV1, manager1::Event);
discard!(manager3::ZwpTextInputManagerV3, manager3::Event);
impl wayland_client::Dispatch<v1::ZwpTextInputV1, ()> for Events {
    fn event(
        s: &mut Self,
        _: &v1::ZwpTextInputV1,
        e: v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            v1::Event::Enter { .. } => s.v1_enter += 1,
            v1::Event::Leave => s.v1_leave += 1,
            v1::Event::ModifiersMap { .. } => s.modifier_maps += 1,
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<v3::ZwpTextInputV3, ()> for Events {
    fn event(
        s: &mut Self,
        _: &v3::ZwpTextInputV3,
        e: v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            v3::Event::Enter { .. } => s.v3_enter += 1,
            v3::Event::Leave { .. } => s.v3_leave += 1,
            v3::Event::Done { serial } => {
                s.done += 1;
                s.serial = serial;
            }
            v3::Event::PreeditString { text, .. } => {
                s.preedit += 1;
                s.null_preedit = text.is_none();
            }
            _ => {}
        }
    }
}
enum Action {
    Sync,
    EnableV3,
    DisableV1,
    CommitV3,
    DestroySurface,
    Exit,
}
#[test]
fn source_native_v1_v3_focus_activation_destruction_and_commit_ack() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let seat = Seat::new();
    create_compositor_global(&server.handle());
    create_seat_global(&server, seat.clone()).unwrap();
    let relay = InputMethodManager::new(&server, seat.clone()).unwrap();
    create_text_input_v1_global(&server, relay.clone()).unwrap();
    create_text_input_v3_global(&server, relay.clone()).unwrap();
    server.start_on(main.event_loop()).unwrap();
    let (accepted, socket) = UnixStream::pair().unwrap();
    server.insert_client(accepted).unwrap();
    let (send, recv) = mpsc::channel();
    let (answer, read) = mpsc::channel();
    let worker = thread::spawn(move || {
        let conn = Connection::from_socket(socket).unwrap();
        let (globals, mut queue) = registry_queue_init::<Events>(&conn).unwrap();
        let qh = queue.handle();
        let mut events = Events::default();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
        let m1: manager1::ZwpTextInputManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let m3: manager3::ZwpTextInputManagerV3 = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let text1 = m1.create_text_input(&qh, ());
        let text3 = m3.get_text_input(&seat, &qh, ());
        text1.activate(&seat, &surface);
        text1.set_surrounding_text("a中b".into(), 4, 4);
        text1.set_content_type(v1::ContentHint::None, v1::ContentPurpose::Date);
        text3.enable();
        text3.commit();
        queue.roundtrip(&mut events).unwrap();
        answer.send(events.clone()).unwrap();
        while let Ok(action) = recv.recv() {
            match action {
                Action::Sync => {}
                Action::EnableV3 => {
                    text3.enable();
                    text3.set_surrounding_text("v3".into(), 2, 2);
                    text3.commit();
                }
                Action::DisableV1 => text1.deactivate(&seat),
                Action::CommitV3 => text3.commit(),
                Action::DestroySurface => surface.destroy(),
                Action::Exit => break,
            }
            queue.roundtrip(&mut events).unwrap();
            answer.send(events.clone()).unwrap();
        }
    });
    let wait = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(event) = read.try_recv() {
                break event;
            }
            assert!(Instant::now() < deadline, "native text-input roundtrip");
            main.event_loop().dispatch().unwrap();
            thread::yield_now();
        }
    };
    let action = |a| {
        send.send(a).unwrap();
        wait()
    };
    let e = wait();
    assert_eq!(e.v1_enter, 0);
    assert_eq!(e.modifier_maps, 1);
    assert_eq!(e.v3_enter, 0);
    assert_eq!(e.done, 1);
    assert_eq!(e.preedit, 0);
    assert!(relay.active_state().is_none());
    let id = server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(id), false))
        .unwrap();
    let e = action(Action::Sync);
    assert_eq!(e.v1_enter, 1);
    assert_eq!(e.v3_enter, 1);
    assert_eq!(
        relay.active_state().unwrap().surrounding.as_deref(),
        Some("a中b")
    );
    assert_eq!(relay.active_state().unwrap().content, Some((0, 10)));
    let e = action(Action::EnableV3);
    assert_eq!(e.serial, 2);
    assert!(e.null_preedit);
    assert_eq!(
        relay.active_state().unwrap().surrounding.as_deref(),
        Some("a中b")
    );
    let e = action(Action::DisableV1);
    assert_eq!(e.v1_leave, 1);
    assert!(relay.active_state().is_none());
    let e = action(Action::EnableV3);
    assert_eq!(e.serial, 3);
    assert_eq!(
        relay.active_state().unwrap().surrounding.as_deref(),
        Some("v3")
    );
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, None, false))
        .unwrap();
    let e = action(Action::Sync);
    assert_eq!(e.v3_leave, 1);
    assert!(relay.active_state().is_none());
    let preedit = e.preedit;
    let e = action(Action::CommitV3);
    assert_eq!(e.serial, 4);
    assert_eq!(e.preedit, preedit);
    dispatcher
        .mutate(|tree| seat.set_focused_surface(tree, Some(id), false))
        .unwrap();
    let e = action(Action::Sync);
    assert_eq!(e.v3_enter, 2);
    assert_eq!(e.v1_enter, 1);
    assert!(relay.active_state().is_none());
    action(Action::EnableV3);
    assert!(relay.active_state().is_some());
    action(Action::DestroySurface);
    assert!(relay.active_state().is_none());
    send.send(Action::Exit).unwrap();
    worker.join().unwrap();
}
