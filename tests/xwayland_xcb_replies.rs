// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Real libxcb and x11rb, communicating only with an isolated socketpair fixture.
use lawn_compositor::xwayland::xwm_replies::{Drain, NativeConnection, ReplyPump};
use std::{
    cell::RefCell,
    io::{Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use x11rb::{connection::Connection, protocol::xproto::*, x11_utils::Serialize};

fn begin(peer: &mut UnixStream) {
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = [0u8; 12];
    peer.read_exact(&mut req).unwrap();
    assert_eq!(u16::from_ne_bytes([req[2], req[3]]), 11);
    let name = u16::from_ne_bytes([req[6], req[7]]) as usize;
    let data = u16::from_ne_bytes([req[8], req[9]]) as usize;
    let skip = name.next_multiple_of(4) + data.next_multiple_of(4);
    peer.read_exact(&mut vec![0; skip]).unwrap();
    let mut setup = Setup {
        status: 1,
        protocol_major_version: 11,
        resource_id_base: 0x20_0000,
        resource_id_mask: 0x1f_ffff,
        maximum_request_length: 65535,
        min_keycode: 8,
        max_keycode: 255,
        roots: vec![Screen {
            root: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    setup.length = ((setup.serialize().len() - 8) / 4) as u16;
    peer.write_all(&setup.serialize()).unwrap();
}
fn focus_request(peer: &mut UnixStream, seq: &mut u16) -> u16 {
    loop {
        let mut h = [0u8; 4];
        peer.read_exact(&mut h).unwrap();
        *seq = seq.wrapping_add(1);
        let len = u16::from_ne_bytes([h[2], h[3]]) as usize * 4;
        let mut rest = vec![0; len - 4];
        peer.read_exact(&mut rest).unwrap();
        if h[0] == GET_INPUT_FOCUS_REQUEST {
            return *seq;
        }
        assert_eq!(h[0], QUERY_EXTENSION_REQUEST);
        let reply = QueryExtensionReply {
            sequence: *seq,
            length: 0,
            present: false,
            major_opcode: 0,
            first_event: 0,
            first_error: 0,
        };
        let mut r = reply.serialize().to_vec();
        r.resize(32, 0);
        peer.write_all(&r).unwrap();
    }
}
fn reply(seq: u16, focus: u32) -> Vec<u8> {
    let mut r = GetInputFocusReply {
        sequence: seq,
        length: 0,
        revert_to: InputFocus::NONE,
        focus,
    }
    .serialize()
    .to_vec();
    r.resize(32, 0);
    r
}
fn poll_until(p: &ReplyPump, num: usize) -> Drain {
    let end = Instant::now() + Duration::from_secs(4);
    let mut total = 0;
    loop {
        let d = p.drain_replies();
        total += d.delivered;
        if total >= num {
            return d;
        }
        assert!(Instant::now() < end);
        thread::yield_now();
    }
}
#[test]
fn fifo_does_not_wait_for_reply_and_callbacks_are_reentrant() {
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (advance, wait) = mpsc::channel();
    let (sent, ready) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0;
        let first = focus_request(&mut peer, &mut seq);
        let second = focus_request(&mut peer, &mut seq);
        sent.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        peer.write_all(&reply(first, 41)).unwrap();
        sent.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        let third = focus_request(&mut peer, &mut seq);
        peer.write_all(&reply(second, 42)).unwrap();
        let mut error = [0u8; 32];
        error[1] = 2;
        error[2..4].copy_from_slice(&third.to_ne_bytes());
        error[10] = GET_INPUT_FOCUS_REQUEST;
        peer.write_all(&error).unwrap();
        sent.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    // The handshake is done on the worker, but the FIFO stores the original
    // non-Send compositor callbacks only after returning to its owning thread.
    let connection = thread::spawn(move || NativeConnection::connect(app).unwrap())
        .join()
        .unwrap();
    let p = Rc::new(connection.into_pump());
    let results = Rc::new(RefCell::new(Vec::new()));
    let nested = Rc::downgrade(&p);
    let values = results.clone();
    p.reply(
        |c| c.get_input_focus(),
        move |r| {
            values.borrow_mut().push(r.map(|v| v.focus));
            let p = nested.upgrade().unwrap();
            assert_eq!(p.drain_replies(), Drain::default());
            let v = values.clone();
            p.reply(
                |c| c.get_input_focus(),
                move |r| v.borrow_mut().push(r.map(|v| v.focus)),
            )
            .unwrap();
            p.connection().flush().unwrap();
        },
    )
    .unwrap();
    let values = results.clone();
    p.reply(
        |c| c.get_input_focus(),
        move |r| values.borrow_mut().push(r.map(|v| v.focus)),
    )
    .unwrap();
    p.connection().flush().unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(p.pending(), 2);
    assert_eq!(p.drain_replies(), Drain::default());
    advance.send(()).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    poll_until(&p, 1);
    assert_eq!(*results.borrow(), [Some(41)]);
    assert_eq!(p.pending(), 2);
    advance.send(()).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    poll_until(&p, 2);
    assert_eq!(*results.borrow(), [Some(41), Some(42), None]);
    assert_eq!(p.pending(), 0);
    advance.send(()).unwrap();
    server.join().unwrap();
}
#[test]
fn original_256_reply_budget_schedules_remainder() {
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (replied, wait) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0;
        let mut bytes = vec![];
        for i in 0..257 {
            let n = focus_request(&mut peer, &mut seq);
            bytes.extend(reply(n, 1000 + i));
        }
        peer.write_all(&bytes).unwrap();
        replied.send(()).unwrap();
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let p = NativeConnection::connect(app).unwrap().into_pump();
    let values = Rc::new(RefCell::new(Vec::new()));
    for _ in 0..257 {
        let v = values.clone();
        p.reply(
            |c| c.get_input_focus(),
            move |r| v.borrow_mut().push(r.unwrap().focus),
        )
        .unwrap();
    }
    p.connection().flush().unwrap();
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        p.drain_replies(),
        Drain {
            delivered: 256,
            reschedule: true
        }
    );
    assert_eq!(
        p.drain_replies(),
        Drain {
            delivered: 1,
            reschedule: false
        }
    );
    assert_eq!(*values.borrow(), (1000..1257).collect::<Vec<_>>());
    close.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn targets_wire_names_barrier_prefers_utf8_and_stale_owner_does_not_install() {
    use lawn_compositor::{
        clipboard::selection::{SelectionController, create_selection_pipe},
        xwayland::{
            selection_bridge::{Atoms, OwnerState, Receive},
            selection_import::resolve_targets,
        },
    };
    use std::{cell::Cell, fs::File};
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (finish, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut barriers = 0;
        while barriers < 2 {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let n = u16::from_ne_bytes([h[2], h[3]]) as usize * 4;
            let mut rest = vec![0; n - 4];
            peer.read_exact(&mut rest).unwrap();
            let mut answer = match h[0] {
                QUERY_EXTENSION_REQUEST => QueryExtensionReply {
                    sequence: seq,
                    length: 0,
                    present: false,
                    major_opcode: 0,
                    first_event: 0,
                    first_error: 0,
                }
                .serialize()
                .to_vec(),
                GET_ATOM_NAME_REQUEST => {
                    let atom = u32::from_ne_bytes(rest[..4].try_into().unwrap());
                    let name = &match atom {
                        105 => b"UTF8_STRING".as_slice(),
                        106 => b"TEXT",
                        150 => b"text/plain;charset=utf-8",
                        151 => b"text/plain;charset=UTF-8",
                        152 => b"text/plain",
                        _ => panic!("unexpected target"),
                    };
                    GetAtomNameReply {
                        sequence: seq,
                        length: name.len().div_ceil(4) as u32,
                        name: name.to_vec(),
                    }
                    .serialize()
                }
                GET_INPUT_FOCUS_REQUEST => {
                    barriers += 1;
                    reply(seq, 1)
                }
                _ => panic!("unexpected request {}", h[0]),
            };
            answer.resize(answer.len().max(32).next_multiple_of(4), 0);
            peer.write_all(&answer).unwrap();
        }
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let p = NativeConnection::connect(app).unwrap().into_pump();
    let owner = Rc::new(OwnerState::default());
    let ctl = SelectionController::new();
    let atoms = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let receive: Rc<Receive> = Rc::new(move |target, fd, _| {
        if target == atoms.utf8 {
            File::from(fd)
                .write_all(b"owner serves UTF8_STRING")
                .unwrap();
        }
    });
    let a = owner.discover(&ctl, &receive, 0).unwrap();
    let words = [atoms.targets, atoms.utf8, 150, 151, atoms.text, 152];
    let bytes = words.into_iter().flat_map(u32::to_ne_bytes).collect();
    let property = GetPropertyReply {
        format: 32,
        sequence: 1,
        length: words.len() as u32,
        type_: AtomEnum::ATOM.into(),
        bytes_after: 0,
        value_len: words.len() as u32,
        value: bytes,
    };
    let stale = Rc::new(Cell::new(false));
    let s = stale.clone();
    assert!(
        resolve_targets(
            &p,
            &owner,
            &a,
            &ctl,
            owner.generation(),
            atoms,
            &property,
            move || s.set(true)
        )
        .unwrap()
    );
    let b = owner.discover(&ctl, &receive, 1).unwrap();
    let installed = Rc::new(Cell::new(false));
    let mark = installed.clone();
    assert!(
        resolve_targets(
            &p,
            &owner,
            &b,
            &ctl,
            owner.generation(),
            atoms,
            &property,
            move || mark.set(true)
        )
        .unwrap()
    );
    poll_until(&p, 12);
    assert!(!stale.get());
    assert!(installed.get());
    assert!(Rc::ptr_eq(&ctl.source().unwrap(), &b.source));
    for mime in [
        b"text/plain".as_slice(),
        b"text/plain;charset=utf-8",
        b"text/plain;charset=UTF-8",
    ] {
        let (rd, wr) = create_selection_pipe().unwrap();
        ctl.source().unwrap().send(mime, wr);
        let mut text = vec![];
        File::from(rd).read_to_end(&mut text).unwrap();
        assert_eq!(text, b"owner serves UTF8_STRING");
    }
    finish.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn dropping_connection_discards_pending_reply_and_closes_private_fd() {
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (saw_request, wait) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0;
        focus_request(&mut peer, &mut seq);
        saw_request.send(()).unwrap();
        let mut byte = [0; 1];
        assert_eq!(
            peer.read(&mut byte).unwrap(),
            0,
            "last XCB owner must close the FD"
        );
    });
    let p = NativeConnection::connect(app).unwrap().into_pump();
    let guard = Rc::new(());
    let weak = Rc::downgrade(&guard);
    p.reply(
        |c| c.get_input_focus(),
        move |_| {
            drop(guard);
            panic!("callback must not run after owner destruction");
        },
    )
    .unwrap();
    p.connection().flush().unwrap();
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(p.pending(), 1);
    assert!(weak.upgrade().is_some());
    drop(p);
    assert!(weak.upgrade().is_none());
    server.join().unwrap();
}

#[test]
fn real_xowner_targets_incr_and_backpressure_deliver_into_wayland_selection_fd() {
    use lawn_compositor::{
        clipboard::selection::{SelectionController, create_selection_pipe},
        xwayland::{
            selection_bridge::{Atoms, Kind, OwnerState},
            selection_requests::Requestors,
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::cell::Cell;
    let atoms = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let payload = (0..65_545usize)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let bytes = payload.clone();
    let (app, mut peer) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        let get32 = |s: &[u8], i| u32::from_ne_bytes(s[i..i + 4].try_into().unwrap());
        begin(&mut peer);
        let mut seq = 0u16;
        let mut windows = vec![];
        let mut closed = vec![];
        let mut chunks = 0u8;
        let mut deletes = 0;
        while closed.len() < 2 {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let len = u16::from_ne_bytes([h[2], h[3]]) as usize * 4;
            let mut r = vec![0; len];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            let answer: Option<Vec<u8>> = match h[0] {
                QUERY_EXTENSION_REQUEST => Some(
                    QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: false,
                        major_opcode: 0,
                        first_event: 0,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec(),
                ),
                CREATE_WINDOW_REQUEST => {
                    let w = get32(&r, 4);
                    assert!(!windows.contains(&w));
                    windows.push(w);
                    None
                }
                CONVERT_SELECTION_REQUEST => {
                    let w = get32(&r, 4);
                    let target = get32(&r, 12);
                    assert_eq!(get32(&r, 8), atoms.clipboard);
                    assert_eq!(get32(&r, 16), atoms.property);
                    assert_eq!(
                        target,
                        if w == windows[0] {
                            atoms.targets
                        } else {
                            atoms.utf8
                        }
                    );
                    let time = if w == windows[0] { 123 } else { 222 };
                    assert_eq!(get32(&r, 20), time);
                    Some(
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: seq,
                            time,
                            requestor: w,
                            selection: atoms.clipboard,
                            target,
                            property: atoms.property,
                        }
                        .serialize()
                        .to_vec(),
                    )
                }
                GET_PROPERTY_REQUEST => {
                    let w = get32(&r, 4);
                    assert_eq!(get32(&r, 8), atoms.property);
                    assert_eq!(get32(&r, 20), 65_536 / 4);
                    let (ty, f, after, data) = if w == windows[0] {
                        (
                            u32::from(AtomEnum::ATOM),
                            32,
                            0,
                            [atoms.targets, atoms.utf8, 150]
                                .into_iter()
                                .flat_map(u32::to_ne_bytes)
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        assert_eq!(w, windows[1]);
                        chunks += 1;
                        match chunks {
                            1 => {
                                assert_eq!(get32(&r, 16), 0);
                                (
                                    atoms.incr,
                                    32,
                                    0,
                                    (bytes.len() as u32).to_ne_bytes().to_vec(),
                                )
                            }
                            2 => {
                                assert_eq!(deletes, 1);
                                assert_eq!(get32(&r, 16), 0);
                                (atoms.utf8, 8, 9, bytes[..65_536].to_vec())
                            }
                            3 => {
                                assert_eq!(get32(&r, 16), 16_384);
                                (atoms.utf8, 8, 0, bytes[65_536..].to_vec())
                            }
                            4 => {
                                assert_eq!(deletes, 2);
                                assert_eq!(get32(&r, 16), 0);
                                (atoms.utf8, 8, 0, vec![])
                            }
                            _ => panic!("unexpected chunk"),
                        }
                    };
                    let count = (data.len() * 8 / f as usize) as u32;
                    Some(
                        GetPropertyReply {
                            format: f,
                            sequence: seq,
                            length: data.len().div_ceil(4) as u32,
                            type_: ty,
                            bytes_after: after,
                            value_len: count,
                            value: data,
                        }
                        .serialize(),
                    )
                }
                GET_ATOM_NAME_REQUEST => {
                    let name = if get32(&r, 4) == atoms.utf8 {
                        b"UTF8_STRING".as_slice()
                    } else {
                        b"text/plain;charset=utf-8"
                    };
                    Some(
                        GetAtomNameReply {
                            sequence: seq,
                            length: name.len().div_ceil(4) as u32,
                            name: name.to_vec(),
                        }
                        .serialize(),
                    )
                }
                GET_INPUT_FOCUS_REQUEST => Some(reply(seq, 1)),
                DELETE_PROPERTY_REQUEST => {
                    let w = get32(&r, 4);
                    assert_eq!(w, windows[1]);
                    assert_eq!(get32(&r, 8), atoms.property);
                    deletes += 1;
                    Some(
                        PropertyNotifyEvent {
                            response_type: PROPERTY_NOTIFY_EVENT,
                            sequence: seq,
                            window: w,
                            atom: atoms.property,
                            time: 222,
                            state: Property::NEW_VALUE,
                        }
                        .serialize()
                        .to_vec(),
                    )
                }
                DESTROY_WINDOW_REQUEST => {
                    closed.push(get32(&r, 4));
                    None
                }
                other => panic!("unexpected X11 request {other}"),
            };
            if let Some(mut ans) = answer {
                ans.resize(ans.len().max(32).next_multiple_of(4), 0);
                peer.write_all(&ans).unwrap();
            }
        }
        assert_eq!(windows, closed);
        assert_eq!(chunks, 4);
        assert_eq!(deletes, 2);
    });
    let p = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ctl = SelectionController::new();
    let owner = Rc::new(OwnerState::default());
    let ev = EventLoop::new().unwrap();
    let save_next = Rc::new(Cell::new(0));
    let saved = save_next.clone();
    let manager = Requestors::new(
        p.clone(),
        owner.clone(),
        &ctl,
        ev.clone(),
        1,
        atoms,
        Kind::Clipboard,
        Rc::new(|| 0),
        Rc::new(move || saved.set(saved.get() + 1)),
    );
    manager.set_timestamp(222);
    manager.discover(123).unwrap().unwrap();
    let drive = || {
        while let Some(event) = p.connection().poll_for_event().unwrap() {
            manager.event(&event);
        }
        p.drain_replies();
        ev.dispatch().unwrap();
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while ctl.source().is_none() {
        drive();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(save_next.get(), 1);
    let (old_reader, old_writer) = create_selection_pipe().unwrap();
    assert!(
        manager
            .receive(
                atoms.utf8,
                old_writer,
                owner.generation() - 1,
                Some(Box::new(|_| panic!("rejected before transfer"))),
                0
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(rustix::io::read(&old_reader, &mut [0; 1]).unwrap(), 0);
    assert_eq!(manager.pending(), 0);
    let (rd, wr) = create_selection_pipe().unwrap();
    ctl.source().unwrap().send(b"text/plain", wr);
    assert_eq!(manager.pending(), 1);
    let mut collected = vec![];
    let mut buf = [0; 4096];
    loop {
        // Once complete there are still buffered bytes, but no need to dispatch
        // against a fixture which may already have closed its connection.
        if manager.pending() != 0 {
            drive();
        }
        match rustix::io::read(&rd, &mut buf[..]) {
            Ok(0) => break,
            Ok(n) => collected.extend_from_slice(&buf[..n]),
            Err(rustix::io::Errno::AGAIN) => thread::yield_now(),
            other => panic!("{other:?}"),
        }
        assert!(Instant::now() < deadline);
    }
    assert_eq!(manager.pending(), 0);
    assert_eq!(collected, payload);
    drop(manager);
    assert!(ctl.source().is_none());
    server.join().unwrap();
}

#[test]
fn native_wayland_selection_exports_incr_and_preserves_requestor_subscriptions() {
    use lawn_compositor::{
        clipboard::selection::{DataSource, DataSourceDelegate, SelectionController},
        xwayland::{
            selection_bridge::{Atoms, Kind, OwnerState},
            selection_exports::Exports,
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{fs::File, os::fd::OwnedFd};
    struct WaylandSource(Vec<u8>);
    impl DataSourceDelegate for WaylandSource {
        fn send(&self, mime: &[u8], fd: OwnedFd) {
            assert_eq!(mime, b"text/plain;charset=utf-8");
            let bytes = self.0.clone();
            thread::spawn(move || File::from(fd).write_all(&bytes).unwrap());
        }
    }
    let atoms = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let time = u32::MAX - 10;
    let payload = (0..65_545usize)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let bytes = payload.clone();
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (done, wait) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let get = |s: &[u8], i: usize| u32::from_ne_bytes(s[i..i + 4].try_into().unwrap());
        let mut seq = 0u16;
        let mut mask_seen = false;
        let mut incr_seen = false;
        let mut got = vec![];
        let mut notices = vec![];
        let mut metadata = 0;
        for (target, property, t) in [
            (atoms.targets, 225, 0),
            (atoms.timestamp, 226, 0),
            (atoms.text, 227, time - 1),
            (atoms.text, 0, 2),
        ] {
            let mut msg = SelectionRequestEvent {
                response_type: SELECTION_REQUEST_EVENT,
                sequence: 0,
                time: t,
                owner: 200,
                requestor: 201,
                selection: atoms.clipboard,
                target,
                property,
            }
            .serialize()
            .to_vec();
            msg.resize(32, 0);
            peer.write_all(&msg).unwrap();
        }
        loop {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let len = u16::from_ne_bytes([h[2], h[3]]) as usize * 4;
            let mut r = vec![0; len];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            match h[0] {
                QUERY_EXTENSION_REQUEST => {
                    let mut ans = QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: false,
                        major_opcode: 0,
                        first_event: 0,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec();
                    ans.resize(32, 0);
                    peer.write_all(&ans).unwrap();
                }
                GET_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(get(&r, 4), 201);
                    let ans = GetWindowAttributesReply {
                        sequence: seq,
                        length: 3,
                        class: WindowClass::INPUT_OUTPUT,
                        your_event_mask: EventMask::ENTER_WINDOW,
                        ..Default::default()
                    }
                    .serialize();
                    peer.write_all(&ans).unwrap();
                }
                CHANGE_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(get(&r, 4), 201);
                    assert_eq!(
                        get(&r, 12),
                        u32::from(
                            EventMask::ENTER_WINDOW
                                | EventMask::PROPERTY_CHANGE
                                | EventMask::STRUCTURE_NOTIFY
                        )
                    );
                    mask_seen = true;
                }
                CHANGE_PROPERTY_REQUEST => {
                    assert_eq!(get(&r, 4), 201);
                    let prop = get(&r, 8);
                    let ty = get(&r, 12);
                    let count = get(&r, 20) as usize;
                    if prop == 225 {
                        metadata += 1;
                        assert_eq!(ty, u32::from(AtomEnum::ATOM));
                        assert_eq!(r[16], 32);
                        assert_eq!(count, 4);
                        assert_eq!(
                            [get(&r, 24), get(&r, 28), get(&r, 32), get(&r, 36)],
                            [atoms.targets, atoms.timestamp, atoms.utf8, atoms.text]
                        );
                        continue;
                    }
                    if prop == 226 {
                        metadata += 1;
                        assert_eq!(ty, u32::from(AtomEnum::INTEGER));
                        assert_eq!(get(&r, 24), time);
                        continue;
                    }
                    assert!(mask_seen);
                    assert_eq!(prop, atoms.text);
                    if !incr_seen {
                        assert_eq!(ty, atoms.incr);
                        assert_eq!(r[16], 32);
                        assert_eq!(get(&r, 24), 65536);
                        incr_seen = true;
                    } else {
                        assert_eq!(ty, atoms.utf8);
                        assert_eq!(r[16], 8);
                        if count == 0 {
                            break;
                        }
                        got.extend_from_slice(&r[24..24 + count]);
                    }
                    let mut msg = PropertyNotifyEvent {
                        response_type: PROPERTY_NOTIFY_EVENT,
                        sequence: seq,
                        window: 201,
                        atom: atoms.text,
                        time: 2,
                        state: Property::DELETE,
                    }
                    .serialize()
                    .to_vec();
                    msg.resize(32, 0);
                    peer.write_all(&msg).unwrap();
                }
                SEND_EVENT_REQUEST => {
                    assert_eq!(r[12], SELECTION_NOTIFY_EVENT);
                    notices.push((get(&r, 28), get(&r, 32)));
                }
                opcode => panic!("unexpected X request {opcode}"),
            }
        }
        assert_eq!(metadata, 2);
        assert!(incr_seen);
        assert_eq!(got, bytes);
        assert_eq!(
            notices,
            [
                (atoms.targets, 225),
                (atoms.timestamp, 226),
                (atoms.text, 0),
                (atoms.text, atoms.text)
            ]
        );
        done.send(()).unwrap();
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let owner = Rc::new(OwnerState::default());
    let ctl = SelectionController::new();
    let source = DataSource::new(Rc::new(WaylandSource(payload)));
    source.offer(b"text/plain;charset=utf-8");
    ctl.set_source(Some(source.clone()));
    let exports = Exports::new(
        ev.clone(),
        pump.clone(),
        &ctl,
        owner,
        atoms,
        Kind::Clipboard,
        200,
        Rc::new(|| 0),
    );
    atoms.export_text_aliases(&source, &mut exports.targets.borrow_mut());
    exports.set_timestamp(time);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X owner failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        while let Some(e) = pump.connection().poll_for_event().unwrap() {
            exports.event(&e).unwrap();
        }
        pump.drain_replies();
        ev.dispatch().unwrap();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(exports.pending(), 0);
    close.send(()).unwrap();
    server.join().unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveCase {
    Success,
    PasswordHint,
    Refused,
}
fn native_manager_save(case: SaveCase) {
    use lawn_compositor::core::main_loop::MainLoop;
    use lawn_compositor::{
        clipboard::selection::{SelectionController, create_selection_pipe},
        xwayland::{
            native_selection::SelectionBridge,
            selection_bridge::{ATOM_NAMES, Atoms, Kind},
        },
    };
    use std::{collections::BTreeMap, fs::File};
    use x11rb::protocol::xfixes;
    let a = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (sent, wait) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut win = 0;
        let mut requestors = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (i, n) in ATOM_NAMES.into_iter().enumerate() {
            names.insert(n.to_vec(), 101 + i as u32);
        }
        names.insert(b"x-kde-passwordManagerHint".to_vec(), 205);
        let mut offered = false;
        let mut require_save = false;
        let mut save_sent = false;
        let mut clipboard_owned = false;
        let mut asked_for_data = false;
        let word = |b: &[u8], i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().unwrap());
        let short = |b: &[u8], i: usize| u16::from_ne_bytes(b[i..i + 2].try_into().unwrap());
        fn write_msg(p: &mut UnixStream, mut bytes: Vec<u8>) {
            bytes.resize(bytes.len().max(32).next_multiple_of(4), 0);
            p.write_all(&bytes).unwrap();
        }
        loop {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq = seq.wrapping_add(1);
            let len = short(&h, 2) as usize * 4;
            let mut r = vec![0; len];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            match h[0] {
                QUERY_EXTENSION_REQUEST => {
                    let n = &r[8..8 + short(&r, 4) as usize];
                    let present = n == b"XFIXES";
                    write_msg(
                        &mut peer,
                        QueryExtensionReply {
                            sequence: seq,
                            length: 0,
                            present,
                            major_opcode: if present { 150 } else { 0 },
                            first_event: if present { 84 } else { 0 },
                            first_error: 0,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                INTERN_ATOM_REQUEST => {
                    let name = &r[8..8 + short(&r, 4) as usize];
                    let mut fresh = 300 + names.len() as u32;
                    let atom = *names.entry(name.into()).or_insert_with(|| {
                        fresh += 1;
                        fresh
                    });
                    write_msg(
                        &mut peer,
                        InternAtomReply {
                            sequence: seq,
                            length: 0,
                            atom,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                GET_INPUT_FOCUS_REQUEST => {
                    write_msg(&mut peer, reply(seq, 1));
                    if require_save && !save_sent {
                        save_sent = true;
                        write_msg(
                            &mut peer,
                            SelectionRequestEvent {
                                response_type: SELECTION_REQUEST_EVENT,
                                sequence: seq,
                                time: 210,
                                owner: win,
                                requestor: 410,
                                selection: a.clipboard_manager,
                                target: a.save_targets,
                                property: 280,
                            }
                            .serialize()
                            .to_vec(),
                        );
                    }
                }
                CREATE_WINDOW_REQUEST => {
                    if win == 0 {
                        win = word(&r, 4);
                    }
                }
                150 => {
                    assert_eq!(h[1], xfixes::SELECT_SELECTION_INPUT_REQUEST);
                    assert_eq!(word(&r, 4), win);
                }
                SET_SELECTION_OWNER_REQUEST => {
                    let owner = word(&r, 4);
                    let sel = word(&r, 8);
                    assert_eq!(owner, win);
                    if sel == a.clipboard {
                        clipboard_owned = true;
                    } else {
                        assert_eq!(sel, a.clipboard_manager);
                    }
                    write_msg(
                        &mut peer,
                        xfixes::SelectionNotifyEvent {
                            response_type: 84,
                            subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                            sequence: seq,
                            window: win,
                            owner: win,
                            selection: sel,
                            timestamp: 195,
                            selection_timestamp: 195,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                GET_SELECTION_OWNER_REQUEST => {
                    assert_eq!(word(&r, 4), a.clipboard);
                    write_msg(
                        &mut peer,
                        GetSelectionOwnerReply {
                            sequence: seq,
                            length: 0,
                            owner: 410,
                        }
                        .serialize()
                        .to_vec(),
                    );
                    if !offered {
                        offered = true;
                        write_msg(
                            &mut peer,
                            xfixes::SelectionNotifyEvent {
                                response_type: 84,
                                subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                                sequence: seq,
                                window: win,
                                owner: 410,
                                selection: a.clipboard,
                                timestamp: 200,
                                selection_timestamp: 200,
                            }
                            .serialize()
                            .to_vec(),
                        );
                    }
                }
                CONVERT_SELECTION_REQUEST => {
                    let w = word(&r, 4);
                    let target = word(&r, 12);
                    assert_eq!(word(&r, 8), a.clipboard);
                    assert_eq!(word(&r, 16), a.property);
                    assert_eq!(word(&r, 20), 200);
                    requestors.insert(w, target);
                    if target != a.targets {
                        assert_eq!(target, a.utf8);
                        assert!(case != SaveCase::PasswordHint);
                        asked_for_data = true;
                    }
                    let refused = case == SaveCase::Refused && target == a.utf8;
                    write_msg(
                        &mut peer,
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: seq,
                            time: 200,
                            requestor: w,
                            selection: a.clipboard,
                            target,
                            property: if refused { 0 } else { a.property },
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                GET_PROPERTY_REQUEST => {
                    let w = word(&r, 4);
                    let prop = word(&r, 8);
                    let mut make = |ty: u32, format: u8, data: Vec<u8>| {
                        let count = data.len() * 8 / format as usize;
                        write_msg(
                            &mut peer,
                            GetPropertyReply {
                                format,
                                sequence: seq,
                                length: data.len().div_ceil(4) as u32,
                                type_: ty,
                                bytes_after: 0,
                                value_len: count as u32,
                                value: data,
                            }
                            .serialize(),
                        );
                    };
                    if w == 410 {
                        assert_eq!(prop, 280);
                        assert_eq!(word(&r, 20), 128);
                        make(AtomEnum::ATOM.into(), 32, a.utf8.to_ne_bytes().into());
                    } else if requestors[&w] == a.targets {
                        assert_eq!(prop, a.property);
                        let mut list = vec![a.targets, a.utf8];
                        if case == SaveCase::PasswordHint {
                            list.push(205);
                        }
                        make(
                            AtomEnum::ATOM.into(),
                            32,
                            list.into_iter().flat_map(u32::to_ne_bytes).collect(),
                        );
                    } else {
                        assert!(case == SaveCase::Success);
                        make(a.utf8, 8, b"persisted UTF-8".to_vec());
                    }
                }
                GET_ATOM_NAME_REQUEST => {
                    let id = word(&r, 4);
                    let name = names.iter().find(|(_, v)| **v == id).unwrap().0.clone();
                    if id == a.utf8 || id == 205 {
                        require_save = true;
                    }
                    write_msg(
                        &mut peer,
                        GetAtomNameReply {
                            sequence: seq,
                            length: name.len().div_ceil(4) as u32,
                            name,
                        }
                        .serialize(),
                    );
                }
                DESTROY_WINDOW_REQUEST => {}
                SEND_EVENT_REQUEST => {
                    assert_eq!(r[12], SELECTION_NOTIFY_EVENT);
                    assert_eq!(
                        (word(&r, 20), word(&r, 24), word(&r, 28)),
                        (410, a.clipboard_manager, a.save_targets)
                    );
                    let ok = word(&r, 32) == 280;
                    assert_eq!(ok, case == SaveCase::Success);
                    assert_eq!(
                        clipboard_owned, ok,
                        "SAVE_TARGETS ack must follow X ownership"
                    );
                    assert_eq!(asked_for_data, case != SaveCase::PasswordHint);
                    sent.send(()).unwrap();
                    keep.recv_timeout(Duration::from_secs(5)).unwrap();
                    break;
                }
                op => panic!("unexpected manager request {}", op),
            }
        }
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let main_loop = MainLoop::new().unwrap();
    let ev = main_loop.event_loop().clone();
    let ctl = SelectionController::new();
    let bridge = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Clipboard, &ctl);
    bridge.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X manager fixture failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        while let Some(e) = pump.connection().poll_for_event().unwrap() {
            bridge.event(&e).unwrap();
        }
        pump.drain_replies();
        pump.connection().flush().unwrap();
        ev.dispatch().unwrap();
        assert!(Instant::now() < deadline, "manager save timeout");
        thread::yield_now();
    }
    assert!(bridge.window() != 0);
    if case == SaveCase::Success {
        let source = ctl.source().unwrap();
        for mime in [
            b"text/plain".as_slice(),
            b"text/plain;charset=UTF-8",
            b"text/plain;charset=utf-8",
        ] {
            let (rd, wr) = create_selection_pipe().unwrap();
            source.send(mime, wr);
            let mut got = vec![];
            let mut file = File::from(rd);
            loop {
                ev.dispatch().unwrap();
                match file.read_to_end(&mut got) {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => panic!("{e}"),
                };
                assert!(Instant::now() < deadline);
            }
            assert_eq!(got, b"persisted UTF-8");
        }
    }
    close.send(()).unwrap();
    server.join().unwrap();
}
#[test]
fn native_manager_acknowledges_saved_aliases_only_after_selection_ownership() {
    native_manager_save(SaveCase::Success);
}
#[test]
fn native_manager_rejects_failed_conversion_and_password_hints() {
    native_manager_save(SaveCase::Refused);
    native_manager_save(SaveCase::PasswordHint);
}

#[test]
fn lock_then_unlock_requeries_actual_x_owner_without_reexporting_old_proxy() {
    use lawn_compositor::{
        clipboard::selection::SelectionController,
        xwayland::{
            native_selection::SelectionBridge,
            selection_bridge::{ATOM_NAMES, Atoms, Kind},
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::collections::BTreeMap;
    use x11rb::protocol::xfixes;
    let a = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let primary = u32::from(AtomEnum::PRIMARY);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut window = 0;
        let mut queries = 0;
        let mut discoveries = 0;
        let mut last_named = 0;
        let mut requests = BTreeMap::new();
        let word = |b: &[u8], i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().unwrap());
        let short = |b: &[u8], i: usize| u16::from_ne_bytes(b[i..i + 2].try_into().unwrap());
        fn msg(p: &mut UnixStream, mut b: Vec<u8>) {
            b.resize(b.len().max(32).next_multiple_of(4), 0);
            p.write_all(&b).unwrap();
        }
        loop {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let len = short(&h, 2) as usize * 4;
            let mut r = vec![0; len];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            match h[0] {
                QUERY_EXTENSION_REQUEST => {
                    let yes = &r[8..8 + short(&r, 4) as usize] == b"XFIXES";
                    msg(
                        &mut peer,
                        QueryExtensionReply {
                            sequence: seq,
                            length: 0,
                            present: yes,
                            major_opcode: if yes { 150 } else { 0 },
                            first_event: if yes { 84 } else { 0 },
                            first_error: 0,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                INTERN_ATOM_REQUEST => {
                    let name = &r[8..8 + short(&r, 4) as usize];
                    let idx = ATOM_NAMES
                        .iter()
                        .position(|n| *n == name)
                        .expect("old proxy must not be exported");
                    msg(
                        &mut peer,
                        InternAtomReply {
                            sequence: seq,
                            length: 0,
                            atom: 101 + idx as u32,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                GET_INPUT_FOCUS_REQUEST => {
                    msg(&mut peer, reply(seq, 1));
                    if last_named == 2 {
                        break;
                    }
                }
                CREATE_WINDOW_REQUEST => {
                    if window == 0 {
                        window = word(&r, 4);
                    }
                }
                150 => assert_eq!(word(&r, 8), primary),
                GET_SELECTION_OWNER_REQUEST => {
                    queries += 1;
                    assert_eq!(word(&r, 4), primary);
                    let xowner = if queries == 1 { 410 } else { 411 };
                    msg(
                        &mut peer,
                        GetSelectionOwnerReply {
                            sequence: seq,
                            length: 0,
                            owner: xowner,
                        }
                        .serialize()
                        .to_vec(),
                    );
                    if queries <= 2 {
                        let timestamp = if queries == 1 { 211 } else { 225 };
                        msg(
                            &mut peer,
                            xfixes::SelectionNotifyEvent {
                                response_type: 84,
                                subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                                sequence: seq,
                                window,
                                owner: xowner,
                                selection: primary,
                                timestamp,
                                selection_timestamp: timestamp,
                            }
                            .serialize()
                            .to_vec(),
                        );
                    }
                }
                CONVERT_SELECTION_REQUEST => {
                    discoveries += 1;
                    let w = word(&r, 4);
                    assert_eq!(word(&r, 8), primary);
                    assert_eq!(word(&r, 12), a.targets);
                    let expected = if discoveries == 1 { 211 } else { 0 };
                    assert_eq!(word(&r, 20), expected);
                    requests.insert(w, discoveries);
                    msg(
                        &mut peer,
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: seq,
                            time: expected,
                            requestor: w,
                            selection: primary,
                            target: a.targets,
                            property: a.property,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                GET_PROPERTY_REQUEST => {
                    let n = requests[&word(&r, 4)];
                    msg(
                        &mut peer,
                        GetPropertyReply {
                            format: 32,
                            sequence: seq,
                            length: 1,
                            type_: AtomEnum::ATOM.into(),
                            bytes_after: 0,
                            value_len: 1,
                            value: (300u32 + n).to_ne_bytes().into(),
                        }
                        .serialize(),
                    );
                }
                GET_ATOM_NAME_REQUEST => {
                    let n = word(&r, 4) - 300;
                    last_named = n;
                    let name = if n == 1 {
                        b"application/old".as_slice()
                    } else {
                        b"application/new"
                    };
                    msg(
                        &mut peer,
                        GetAtomNameReply {
                            sequence: seq,
                            length: name.len().div_ceil(4) as u32,
                            name: name.into(),
                        }
                        .serialize(),
                    );
                }
                DESTROY_WINDOW_REQUEST => {}
                SET_SELECTION_OWNER_REQUEST => {
                    panic!("must neither clear somebody else's selection nor export stale source")
                }
                other => panic!("unexpected request {other}"),
            }
        }
        assert_eq!((queries, discoveries), (3, 2));
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let ctl = SelectionController::new();
    let bridge = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Primary, &ctl);
    bridge.start().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let drive = || {
        while let Some(e) = pump.connection().poll_for_event().unwrap() {
            bridge.event(&e).unwrap();
        }
        pump.drain_replies();
        ev.dispatch().unwrap();
        pump.connection().flush().unwrap();
        assert!(Instant::now() < end);
        thread::yield_now();
    };
    while ctl.source().is_none() {
        drive();
    }
    let old = ctl.source().unwrap();
    assert!(old.supports(b"application/old"));
    let g = bridge.generation();
    ctl.set_isolated(true);
    while bridge.timestamp() != 225 || pump.pending() != 0 {
        drive();
    }
    assert!(bridge.generation() > g);
    assert!(ctl.source().is_none());
    ctl.set_isolated(false);
    assert!(
        ctl.source().is_none(),
        "old proxy must be discarded before async owner lookup"
    );
    while ctl.source().is_none() {
        drive();
    }
    let new = ctl.source().unwrap();
    assert!(!Rc::ptr_eq(&old, &new));
    assert!(new.supports(b"application/new"));
    assert!(!new.supports(b"application/old"));
    close.send(()).unwrap();
    server.join().unwrap();
}
