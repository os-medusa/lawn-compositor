// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::wayland::protocols::{
    input_method::{EditError, MethodState, input_popup_position},
    text_input::{
        TextInputEdit, TextInputState, valid_cursor_rectangle, valid_ime_offset, valid_ime_text,
    },
    text_input_v3::{ApplyCommit, TextInputV3State},
    zwp_text_input_v1::{content_hint, content_purpose, edit_deletion, edit_styles, modifiers_map},
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use wayland_protocols::wp::text_input::zv1::server::zwp_text_input_v1::PreeditStyle;
#[test]
fn source_text_input_v3_double_buffer_and_stale_method_serial() {
    let mut t = TextInputV3State::default();
    let mut m = MethodState::default();
    t.enable();
    assert_eq!(t.commit(false, false, false), ApplyCommit::None);
    assert_eq!(t.serial(), 1);
    t.focus_changed(true);
    t.enable();
    t.pending_mut().set_surrounding("a中b".into(), 4, 4);
    assert_eq!(t.state().surrounding, None);
    assert_eq!(t.commit(true, false, false), ApplyCommit::Activate);
    m.activate();
    m.done();
    assert_eq!(t.state().surrounding.as_deref(), Some("a中b"));
    m.set_preedit("你好".into(), 6, 6).unwrap();
    assert!(m.current_preedit().preedit.is_empty());
    let edit = m.commit(true, m.serial(), t.state()).unwrap();
    assert_eq!(edit.preedit, "你好");
    m.set_deletion(3, 1);
    m.set_commit("世界".into()).unwrap();
    let edit = m.commit(true, m.serial(), t.state()).unwrap();
    assert_eq!(edit.deletion, Some((3, 1)));
    assert_eq!(edit.commit.as_deref(), Some("世界"));
    assert!(edit.preedit.is_empty());
    assert!(m.current_preedit().preedit.is_empty());
    let stale = m.serial();
    assert_eq!(t.commit(true, true, false), ApplyCommit::StateChanged);
    m.done();
    m.set_commit("stale".into()).unwrap();
    assert!(m.commit(true, stale, t.state()).is_none());
    assert_eq!(m.commit(true, m.serial(), t.state()).unwrap().commit, None);
    t.focus_changed(false);
    m.deactivate();
    m.done();
    m.set_commit("wrong focus".into()).unwrap();
    assert!(m.commit(false, m.serial(), t.state()).is_none());
    t.focus_changed(true);
    assert_eq!(t.state().surrounding, None);
    assert_eq!(t.commit(true, false, false), ApplyCommit::Deactivate);
}
#[test]
fn source_acknowledgement_repeats_preedit_and_focus_clears_pending() {
    let mut t = TextInputV3State::default();
    let mut m = MethodState::default();
    t.focus_changed(true);
    t.enable();
    assert_eq!(t.commit(true, false, false), ApplyCommit::Activate);
    assert_eq!(t.serial(), 1);
    m.activate();
    m.done();
    assert!(m.current_preedit().preedit.is_empty());
    t.pending_mut().set_rectangle(10, 20, 2, 15);
    assert_eq!(t.commit(true, true, false), ApplyCommit::StateChanged);
    assert_eq!(t.serial(), 2);
    m.done();
    m.set_preedit("ni".into(), 2, 2).unwrap();
    m.commit(true, m.serial(), t.state()).unwrap();
    t.pending_mut().set_rectangle(12, 20, 2, 15);
    assert_eq!(t.commit(true, true, false), ApplyCommit::StateChanged);
    assert_eq!(t.serial(), 3);
    m.done();
    assert_eq!(m.current_preedit().preedit, "ni");
    t.focus_changed(false);
    assert_eq!(t.commit(false, false, false), ApplyCommit::None);
    assert_eq!(t.serial(), 4);
    assert!(!t.attached());
}
#[test]
fn source_second_v3_cannot_replace_active_text_and_disable_is_committed() {
    let mut t = TextInputV3State::default();
    t.focus_changed(true);
    t.enable();
    t.pending_mut().set_surrounding("other".into(), 5, 5);
    assert_eq!(t.commit(true, false, true), ApplyCommit::None);
    assert_eq!(t.state().surrounding, None);
    t.enable();
    assert_eq!(t.commit(true, false, false), ApplyCommit::Activate);
    t.pending_mut().cause = 1;
    assert_eq!(t.commit(true, true, false), ApplyCommit::StateChanged);
    assert_eq!(t.state().cause, 1);
    assert_eq!(t.commit(true, true, false), ApplyCommit::StateChanged);
    assert_eq!(t.state().cause, 0);
    t.disable();
    assert_eq!(t.commit(true, true, false), ApplyCommit::Deactivate);
    assert_eq!(t.state(), &TextInputState::default());
}
#[test]
fn source_invalid_requests_and_utf8_boundaries() {
    let mut s = TextInputState::default();
    let mut m = MethodState::default();
    assert!(valid_ime_text(&"a".repeat(4000)));
    assert!(!valid_ime_text(&"a".repeat(4001)));
    assert!(!valid_ime_offset("中", 1));
    assert!(!valid_ime_offset("中", -1));
    assert!(valid_ime_offset("中", 3));
    s.set_surrounding("中".into(), 1, 0);
    assert_eq!(s.surrounding, None);
    assert!(!s.set_rectangle(10, 20, -1, 15));
    assert!(!valid_cursor_rectangle(i32::MAX, 0, 1, 1));
    s.set_surrounding("a中b".into(), 4, 4);
    assert_eq!(s.surrounding.as_deref(), Some("a中b"));
    assert!(s.set_rectangle(10, 20, 2, 15));
    assert!(!s.set_rectangle(10, 20, -1, 15));
    assert_eq!(s.rectangle, Some(Rect::new(10, 20, 2, 15)));
    assert_eq!(
        m.set_commit("x".repeat(4001)),
        Err(EditError::InvalidCommitText)
    );
    assert_eq!(
        m.set_preedit("中".into(), 1, 3),
        Err(EditError::InvalidPreeditTextOrOffsets)
    );
    assert!(m.set_preedit("".into(), -1, -1).is_ok());
    m.set_deletion(1, 1);
    m.set_commit("ignored".into()).unwrap();
    assert!(m.commit(true, 0, &s).is_none());
    assert_eq!(m.commit(true, 0, &s), Some(TextInputEdit::default()));
}
#[test]
fn source_v1_mapping_and_edit_style() {
    let mut s = TextInputState::default();
    s.set_surrounding("a中b".into(), 4, 4);
    assert_eq!(content_hint(u32::MAX), 0x3ff);
    assert_eq!(content_purpose(9), 10);
    assert_eq!(content_purpose(12), 13);
    assert_eq!(content_purpose(999), 0);
    assert_eq!(
        modifiers_map(),
        b"Shift\0Lock\0Control\0Mod1\0Mod2\0Mod3\0Mod4\0Mod5\0"
    );
    let edit = TextInputEdit {
        deletion: Some((3, 1)),
        commit: Some("世界".into()),
        preedit: "你好".into(),
        begin: 3,
        end: 6,
    };
    assert_eq!(edit_deletion(&s, &edit), Some((1, 4)));
    assert_eq!(
        edit_styles(&edit),
        vec![
            (0, 6, PreeditStyle::Underline),
            (3, 3, PreeditStyle::Highlight)
        ]
    );
    assert!(edit_styles(&TextInputEdit::default()).is_empty());
}
#[test]
fn source_popup_position_cases() {
    let area = Rect::new(0, 0, 1000, 800);
    let size = Size::new(300, 120);
    for (caret, size, area, expected) in [
        (Rect::new(100, 100, 2, 15), size, area, Point::new(100, 115)),
        (Rect::new(100, 700, 2, 15), size, area, Point::new(100, 580)),
        (Rect::new(900, 100, 2, 15), size, area, Point::new(700, 115)),
        (
            Rect::new(100, 300, 2, 15),
            Size::new(300, 500),
            area,
            Point::new(100, 300),
        ),
        (
            Rect::new(100, 400, 2, 15),
            Size::new(300, 500),
            area,
            Point::new(100, 0),
        ),
        (
            Rect::new(900, 800, 2, 15),
            size,
            Rect::default(),
            Point::new(900, 815),
        ),
        (
            Rect::new(900, 800, 2, 15),
            Size::default(),
            area,
            Point::new(900, 815),
        ),
    ] {
        assert_eq!(input_popup_position(caret, size, area), expected);
    }
}

// Only test fixture globals. Production text-input globals are deliberately
// not registered until the native relay, focus, and role lifecycle exist.
mod wire {
    use super::*;
    use lawn_compositor::wayland::server::Server;
    use std::{
        os::unix::net::UnixStream,
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_registry, wl_seat as client_seat},
    };
    use wayland_protocols::wp::text_input::{
        zv1::client::{
            zwp_text_input_manager_v1 as client_manager1, zwp_text_input_v1 as client_v1,
        },
        zv3::client::{
            zwp_text_input_manager_v3 as client_manager3, zwp_text_input_v3 as client_v3,
        },
    };
    use wayland_protocols::wp::text_input::{
        zv1::server::{
            zwp_text_input_manager_v1::{self, ZwpTextInputManagerV1},
            zwp_text_input_v1::{self, ZwpTextInputV1},
        },
        zv3::server::{
            zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
            zwp_text_input_v3::{self, ZwpTextInputV3},
        },
    };
    use wayland_server::protocol::wl_seat::{self, WlSeat};
    use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};
    struct Fixture;
    macro_rules! global {
        ($interface:ty) => {
            impl GlobalDispatch<$interface, ()> for Fixture {
                fn bind(
                    _: &mut Self,
                    _: &DisplayHandle,
                    _: &Client,
                    resource: New<$interface>,
                    _: &(),
                    init: &mut DataInit<'_, Self>,
                ) {
                    init.init(resource, ());
                }
            }
        };
    }
    global!(WlSeat);
    global!(ZwpTextInputManagerV1);
    global!(ZwpTextInputManagerV3);
    impl Dispatch<WlSeat, ()> for Fixture {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WlSeat,
            _: wl_seat::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTextInputManagerV3, ()> for Fixture {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTextInputManagerV3,
            request: zwp_text_input_manager_v3::Request,
            _: &(),
            _: &DisplayHandle,
            init: &mut DataInit<'_, Self>,
        ) {
            if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
                let r = init.init(id, ());
                let mut t = TextInputV3State::default();
                t.focus_changed(true);
                t.enable();
                t.commit(true, false, false);
                t.acknowledge(&r, &TextInputEdit::default());
                t.send_edit(
                    &r,
                    &TextInputEdit {
                        deletion: Some((3, 1)),
                        commit: Some("世界".into()),
                        preedit: "你好".into(),
                        begin: 3,
                        end: 6,
                    },
                );
                t.focus_changed(false);
                t.commit(false, false, false);
                t.acknowledge(&r, &TextInputEdit::default());
            }
        }
    }
    impl Dispatch<ZwpTextInputManagerV1, ()> for Fixture {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTextInputManagerV1,
            request: zwp_text_input_manager_v1::Request,
            _: &(),
            _: &DisplayHandle,
            init: &mut DataInit<'_, Self>,
        ) {
            if let zwp_text_input_manager_v1::Request::CreateTextInput { id } = request {
                let r = init.init(id, ());
                let mut s = TextInputState::default();
                s.set_surrounding("a中b".into(), 4, 4);
                r.modifiers_map(modifiers_map());
                lawn_compositor::wayland::protocols::zwp_text_input_v1::send_edit(
                    &r,
                    &s,
                    42,
                    &TextInputEdit {
                        deletion: Some((3, 1)),
                        commit: Some("世界".into()),
                        preedit: "你好".into(),
                        begin: 3,
                        end: 6,
                    },
                );
            }
        }
    }
    impl Dispatch<ZwpTextInputV1, ()> for Fixture {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTextInputV1,
            _: zwp_text_input_v1::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTextInputV3, ()> for Fixture {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &ZwpTextInputV3,
            _: zwp_text_input_v3::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    #[derive(Default)]
    struct Events {
        v1: Vec<client_v1::Event>,
        v3: Vec<client_v3::Event>,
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
    discard!(client_seat::WlSeat, client_seat::Event);
    discard!(
        client_manager1::ZwpTextInputManagerV1,
        client_manager1::Event
    );
    discard!(
        client_manager3::ZwpTextInputManagerV3,
        client_manager3::Event
    );
    impl wayland_client::Dispatch<client_v1::ZwpTextInputV1, ()> for Events {
        fn event(
            state: &mut Self,
            _: &client_v1::ZwpTextInputV1,
            event: client_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            state.v1.push(event);
        }
    }
    impl wayland_client::Dispatch<client_v3::ZwpTextInputV3, ()> for Events {
        fn event(
            state: &mut Self,
            _: &client_v3::ZwpTextInputV3,
            event: client_v3::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            state.v3.push(event);
        }
    }
    #[test]
    fn native_v1_and_v3_edit_wire_order_null_and_serials() {
        let server = Server::new(Fixture).unwrap();
        let handle = server.handle();
        handle.create_global::<Fixture, WlSeat, _>(1, ());
        handle.create_global::<Fixture, ZwpTextInputManagerV1, _>(1, ());
        handle.create_global::<Fixture, ZwpTextInputManagerV3, _>(1, ());
        let (accepted, socket) = UnixStream::pair().unwrap();
        server.insert_client(accepted).unwrap();
        let worker = thread::spawn(move || {
            let connection = Connection::from_socket(socket).unwrap();
            let (globals, mut queue) = registry_queue_init::<Events>(&connection).unwrap();
            let qh = queue.handle();
            let seat: client_seat::WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
            let manager1: client_manager1::ZwpTextInputManagerV1 =
                globals.bind(&qh, 1..=1, ()).unwrap();
            let manager3: client_manager3::ZwpTextInputManagerV3 =
                globals.bind(&qh, 1..=1, ()).unwrap();
            let _t1 = manager1.create_text_input(&qh, ());
            let _t3 = manager3.get_text_input(&seat, &qh, ());
            let mut events = Events::default();
            queue.roundtrip(&mut events).unwrap();
            use client_v3::Event as V3;
            assert!(matches!(&events.v3[..],[
                V3::PreeditString{text:None,cursor_begin:0,cursor_end:0},V3::Done{serial:1},
                V3::DeleteSurroundingText{before_length:3,after_length:1},
                V3::CommitString{text:Some(commit)},V3::PreeditString{text:Some(preedit),cursor_begin:3,cursor_end:6},
                V3::Done{serial:1},V3::Done{serial:2}
            ] if commit=="世界"&&preedit=="你好"));
            use client_v1::Event as V1;
            assert!(matches!(&events.v1[..],[
                V1::ModifiersMap{map},V1::DeleteSurroundingText{index:1,length:4},V1::CommitString{serial:42,text},
                V1::PreeditStyling{index:0,length:6,..},V1::PreeditStyling{index:3,length:3,..},
                V1::PreeditCursor{index:3},V1::PreeditString{serial:42,text:preedit,commit}
            ] if *map==modifiers_map()&&text=="世界"&&preedit=="你好"&&commit.is_empty()));
        });
        let end = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() {
            assert!(Instant::now() < end, "wire test deadline");
            server.dispatch(Duration::from_millis(2)).unwrap();
            server.flush().unwrap();
        }
        worker.join().unwrap();
    }
}
