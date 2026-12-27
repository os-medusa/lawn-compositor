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

#[path = "support/xwm_wire.rs"]
mod xwm_wire;
use xwm_wire::{begin, begin_limit};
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
            move |replaced| {
                assert!(!replaced);
                s.set(true);
            }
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
            move |replaced| {
                assert!(!replaced);
                mark.set(true);
            }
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
        Rc::new(move |replaced| {
            assert!(!replaced);
            saved.set(saved.get() + 1);
        }),
    );
    manager.set_timestamp(222);
    manager.discover(123).unwrap().unwrap();
    let drive = || {
        p.drain(
            |event| {
                manager.event(event);
                Ok(())
            },
            || {},
        )
        .unwrap();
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
    // Both exact native MIME spellings must produce ordinary X UTF8/TEXT
    // conversion with the same byte-exact INCR handshake.
    native_wayland_text_export(b"text/plain;charset=utf-8");
    native_wayland_text_export(b"text/plain;charset=UTF-8");
}
fn native_wayland_text_export(mime: &'static [u8]) {
    use lawn_compositor::{
        clipboard::selection::{DataSource, DataSourceDelegate, SelectionController},
        xwayland::{
            selection_bridge::{Atoms, Kind, OwnerState},
            selection_exports::Exports,
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{fs::File, os::fd::OwnedFd};
    struct WaylandSource {
        mime: &'static [u8],
        bytes: Vec<u8>,
    }
    impl DataSourceDelegate for WaylandSource {
        fn send(&self, mime: &[u8], fd: OwnedFd) {
            assert_eq!(mime, self.mime);
            let bytes = self.bytes.clone();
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
    let source = DataSource::new(Rc::new(WaylandSource {
        mime,
        bytes: payload,
    }));
    source.offer(mime);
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
    if mime == b"text/plain;charset=UTF-8" {
        // An explicit X target is not overwritten by an uppercase-only
        // fallback. Adding a previously accepted canonical/plain MIME
        // preserves the original override behavior instead.
        let explicit = DataSource::new(Rc::new(WaylandSource {
            mime,
            bytes: vec![],
        }));
        explicit.offer(mime);
        explicit.offer(b"UTF8_STRING");
        let mut aliases = std::collections::BTreeMap::from([(atoms.utf8, b"UTF8_STRING".to_vec())]);
        atoms.export_text_aliases(&explicit, &mut aliases);
        assert_eq!(aliases[&atoms.utf8], b"UTF8_STRING");
        assert_eq!(aliases[&atoms.text], mime);
        explicit.offer(b"text/plain");
        atoms.export_text_aliases(&explicit, &mut aliases);
        assert_eq!(aliases[&atoms.utf8], mime);
        explicit.offer(b"text/plain;charset=utf-8");
        atoms.export_text_aliases(&explicit, &mut aliases);
        assert_eq!(aliases[&atoms.utf8], b"text/plain;charset=utf-8");
    }
    exports.set_timestamp(time);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X owner failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        pump.drain(|e| exports.event(e).map(|_| ()), || {}).unwrap();
        ev.dispatch().unwrap();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(exports.pending(), 0);
    close.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn native_wayland_selection_exports_ignore_cancelled_requestor_reply_after_reuse() {
    use lawn_compositor::{
        clipboard::selection::{DataSource, DataSourceDelegate, SelectionController},
        xwayland::{
            selection_bridge::{Atoms, Kind, OwnerState},
            selection_exports::Exports,
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{fs::File, os::fd::OwnedFd};
    struct Source(&'static [u8]);
    impl DataSourceDelegate for Source {
        fn send(&self, mime: &[u8], fd: OwnedFd) {
            assert_eq!(mime, b"text/plain;charset=utf-8");
            File::from(fd).write_all(self.0).unwrap();
        }
    }
    let atoms = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (old_pending, wait_old) = mpsc::channel();
    let (done, wait) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let payload = b"new \0selection UTF-8 \xc3\xa9";
    let server = thread::spawn(move || {
        begin(&mut peer);
        let word = |s: &[u8], i: usize| u32::from_ne_bytes(s[i..i + 4].try_into().unwrap());
        let mut seq = 0u16;
        let mut old: Option<u16> = None;
        let mut old_failed = false;
        let mut mask_seen = false;
        let mut data_seen = false;
        loop {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq = seq.wrapping_add(1);
            let mut r = vec![0; u16::from_ne_bytes([h[2], h[3]]) as usize * 4];
            r[..4].copy_from_slice(&h);
            peer.read_exact(&mut r[4..]).unwrap();
            match h[0] {
                QUERY_EXTENSION_REQUEST => {
                    let mut reply = QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: false,
                        major_opcode: 0,
                        first_event: 0,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec();
                    reply.resize(32, 0);
                    peer.write_all(&reply).unwrap();
                }
                GET_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(word(&r, 4), 201);
                    if let Some(old_seq) = old.take() {
                        assert!(old_failed);
                        // The requestor/window identity is reused after the
                        // first transfer was cancelled. The server's old
                        // BadWindow reply cannot cancel or enable the new one.
                        let mut error = [0u8; 32];
                        error[1] = 3;
                        error[2..4].copy_from_slice(&old_seq.to_ne_bytes());
                        error[4..8].copy_from_slice(&201u32.to_ne_bytes());
                        error[10] = GET_WINDOW_ATTRIBUTES_REQUEST;
                        peer.write_all(&error).unwrap();
                        let reply = GetWindowAttributesReply {
                            sequence: seq,
                            length: 3,
                            class: WindowClass::INPUT_OUTPUT,
                            your_event_mask: EventMask::ENTER_WINDOW,
                            ..Default::default()
                        }
                        .serialize();
                        peer.write_all(&reply).unwrap();
                    } else {
                        old = Some(seq);
                        old_pending.send(()).unwrap();
                    }
                }
                CHANGE_WINDOW_ATTRIBUTES_REQUEST => {
                    assert!(old_failed);
                    assert!(!mask_seen);
                    assert_eq!(word(&r, 4), 201);
                    assert_eq!(
                        word(&r, 12),
                        u32::from(
                            EventMask::ENTER_WINDOW
                                | EventMask::PROPERTY_CHANGE
                                | EventMask::STRUCTURE_NOTIFY
                        )
                    );
                    mask_seen = true;
                }
                CHANGE_PROPERTY_REQUEST => {
                    assert!(mask_seen);
                    assert!(!data_seen);
                    assert_eq!(
                        (word(&r, 4), word(&r, 8), word(&r, 12)),
                        (201, atoms.text, atoms.utf8)
                    );
                    assert_eq!(r[16], 8);
                    assert_eq!(word(&r, 20) as usize, payload.len());
                    assert_eq!(&r[24..24 + payload.len()], payload);
                    data_seen = true;
                }
                SEND_EVENT_REQUEST => {
                    assert_eq!(r[12], SELECTION_NOTIFY_EVENT);
                    assert_eq!(
                        (word(&r, 20), word(&r, 24), word(&r, 28)),
                        (201, atoms.clipboard, atoms.text)
                    );
                    if word(&r, 16) == 10 {
                        assert_eq!(word(&r, 32), 0);
                        assert!(!old_failed);
                        old_failed = true;
                    } else {
                        assert_eq!(word(&r, 16), 20);
                        assert_eq!(
                            word(&r, 32),
                            atoms.text,
                            "old X error must not fail the new paste"
                        );
                        assert!(old_failed && data_seen);
                        done.send(()).unwrap();
                        keep.recv_timeout(Duration::from_secs(5)).unwrap();
                        break;
                    }
                }
                op => panic!("unexpected outgoing reuse request {op}"),
            }
        }
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let ctl = SelectionController::new();
    let owner = Rc::new(OwnerState::default());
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
    let source = DataSource::new(Rc::new(Source(b"obsolete selection")));
    source.offer(b"text/plain;charset=utf-8");
    assert!(ctl.set_source(Some(source.clone())));
    atoms.export_text_aliases(&source, &mut exports.targets.borrow_mut());
    exports.set_timestamp(1);
    let request = |time| SelectionRequestEvent {
        response_type: SELECTION_REQUEST_EVENT,
        sequence: 0,
        time,
        owner: 200,
        requestor: 201,
        selection: atoms.clipboard,
        target: atoms.text,
        property: atoms.text,
    };
    assert!(exports.request(request(10)).unwrap());
    wait_old.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(exports.pending(), 1);
    // Source bridge's lock path cancels all outgoing transfers before a
    // new selection request can be admitted by an unblocked controller.
    ctl.set_isolated(true);
    exports.cancel_all();
    assert_eq!(exports.pending(), 0);
    ctl.set_isolated(false);
    let replacement = DataSource::new(Rc::new(Source(payload)));
    replacement.offer(b"text/plain;charset=utf-8");
    assert!(ctl.set_source(Some(replacement.clone())));
    exports.targets.borrow_mut().clear();
    atoms.export_text_aliases(&replacement, &mut exports.targets.borrow_mut());
    assert!(exports.request(request(20)).unwrap());
    assert_eq!(exports.pending(), 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X requestor reuse fixture failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        pump.drain(|e| exports.event(e).map(|_| ()), || {}).unwrap();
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
    SelectiveDuringDiscovery,
    PasswordHint,
    Refused,
    ReplacedDuringInstall,
    ReplacedBeforeOwnership,
}
fn native_manager_save(case: SaveCase) {
    use lawn_compositor::core::main_loop::MainLoop;
    use lawn_compositor::{
        clipboard::{
            selection::{SelectionController, create_selection_pipe},
            stored_source::StoredSource,
        },
        xwayland::{
            native_selection::SelectionBridge,
            selection_bridge::{ATOM_NAMES, Atoms, Kind},
        },
    };
    use std::{cell::Cell, collections::BTreeMap, fs::File};
    use x11rb::protocol::xfixes;
    let a = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (sent, wait) = mpsc::channel();
    let (replace_now, replace_wait) = mpsc::channel();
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
        names.insert(b"application/other-format".to_vec(), 206);
        let mut held_discovery = None;
        let mut held_export = None;
        let mut export_delayed = false;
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
                    if name == b"application/native-replacement"
                        && let Some(held) = held_export.take()
                    {
                        // If the broken implementation leaves the obsolete
                        // save pending, release its delayed reply in FIFO
                        // order so the unrelated ownership claim can expose
                        // the false-success acknowledgement deterministically.
                        write_msg(&mut peer, reply(held, 1));
                    }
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
                    if case == SaveCase::ReplacedBeforeOwnership
                        && save_sent
                        && asked_for_data
                        && !export_delayed
                    {
                        // The save's source is installed, but its actual X
                        // ownership barrier has not completed. Replace the
                        // selection on the real compositor-side controller.
                        held_export = Some(seq);
                        export_delayed = true;
                        replace_now.send(()).unwrap();
                    } else if case == SaveCase::SelectiveDuringDiscovery
                        && require_save
                        && !save_sent
                    {
                        // The owner asks us to persist a subset while its TARGETS
                        // are resolving. Hold the import barrier until we see the
                        // manager's property read, then reply in X request order.
                        held_discovery = Some(seq);
                    } else {
                        write_msg(&mut peer, reply(seq, 1));
                    }
                    if require_save && !save_sent {
                        save_sent = true;
                        write_msg(
                            &mut peer,
                            SelectionRequestEvent {
                                response_type: SELECTION_REQUEST_EVENT,
                                sequence: if held_discovery.is_some() {
                                    seq.wrapping_sub(1)
                                } else {
                                    seq
                                },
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
                    if w == 410 && case == SaveCase::SelectiveDuringDiscovery {
                        write_msg(&mut peer, reply(held_discovery.take().unwrap(), 1));
                    }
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
                        if case == SaveCase::SelectiveDuringDiscovery {
                            list.push(206);
                        }
                        make(
                            AtomEnum::ATOM.into(),
                            32,
                            list.into_iter().flat_map(u32::to_ne_bytes).collect(),
                        );
                    } else {
                        assert!(matches!(
                            case,
                            SaveCase::Success
                                | SaveCase::SelectiveDuringDiscovery
                                | SaveCase::ReplacedDuringInstall
                                | SaveCase::ReplacedBeforeOwnership
                        ));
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
                    assert_eq!(
                        ok,
                        matches!(case, SaveCase::Success | SaveCase::SelectiveDuringDiscovery)
                    );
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
    let replacement = StoredSource::new();
    let replacement_source = replacement.data_source();
    replacement_source.offer(b"application/native-replacement");
    replacement.payloads.borrow_mut().insert(
        b"application/native-replacement".to_vec(),
        Rc::from(&b"new native selection"[..]),
    );
    let _replace_during_install = (case == SaveCase::ReplacedDuringInstall).then(|| {
        let weak = Rc::downgrade(&ctl);
        let source = replacement_source.clone();
        let count = Cell::new(0);
        ctl.selection_changed.connect(move |_| {
            count.set(count.get() + 1);
            // First selection is the imported X proxy. The second is the
            // saved source. Replace it synchronously during notification:
            // SelectionController::set_source must return rejected/stale.
            if count.get() == 2 {
                assert!(weak.upgrade().unwrap().set_source(Some(source.clone())));
            }
        })
    });
    let bridge = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Clipboard, &ctl);
    let routed = bridge.clone();
    let _driver = lawn_compositor::xwayland::xwm_loop::XwmLoop::attach(
        pump.clone(),
        ev.clone(),
        move |e| routed.event(e).map(|_| ()),
        || {},
        |err| panic!("unexpected private connection failure: {err}"),
    )
    .unwrap();
    bridge.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X manager fixture failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        pump.connection().flush().unwrap();
        ev.dispatch().unwrap();
        if case == SaveCase::ReplacedBeforeOwnership && replace_wait.try_recv().is_ok() {
            assert!(ctl.set_source(Some(replacement_source.clone())));
        }
        assert!(Instant::now() < deadline, "manager save timeout");
        thread::yield_now();
    }
    assert!(bridge.window() != 0);
    if matches!(case, SaveCase::Success | SaveCase::SelectiveDuringDiscovery) {
        let source = ctl.source().unwrap();
        assert!(!source.supports(b"application/other-format"));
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
    if matches!(
        case,
        SaveCase::ReplacedDuringInstall | SaveCase::ReplacedBeforeOwnership
    ) {
        let current = ctl.source().expect("replacement must remain current");
        assert!(Rc::ptr_eq(&current, &replacement_source));
        assert!(!current.supports(b"text/plain"));
        let (rd, wr) = create_selection_pipe().unwrap();
        current.send(b"application/native-replacement", wr);
        let mut got = Vec::new();
        let mut file = File::from(rd);
        loop {
            ev.dispatch().unwrap();
            match file.read_to_end(&mut got) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline);
        }
        assert_eq!(got, b"new native selection");
    }
    close.send(()).unwrap();
    server.join().unwrap();
}
#[test]
fn native_manager_acknowledges_saved_aliases_only_after_selection_ownership() {
    native_manager_save(SaveCase::Success);
}
#[test]
fn native_manager_waits_for_requested_targets_during_owner_discovery() {
    native_manager_save(SaveCase::SelectiveDuringDiscovery);
}
#[test]
fn native_manager_never_acknowledges_replaced_saved_source() {
    native_manager_save(SaveCase::ReplacedDuringInstall);
    native_manager_save(SaveCase::ReplacedBeforeOwnership);
}

#[test]
fn native_manager_rejects_failed_conversion_and_password_hints() {
    native_manager_save(SaveCase::Refused);
    native_manager_save(SaveCase::PasswordHint);
}

#[test]
fn external_x_owner_invalidates_old_export_before_targets_reply() {
    use lawn_compositor::{
        clipboard::{selection::SelectionController, stored_source::StoredSource},
        xwayland::{
            native_selection::SelectionBridge,
            selection_bridge::{ATOM_NAMES, Atoms, Kind},
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use x11rb::protocol::xfixes;

    let atoms = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let primary = u32::from(AtomEnum::PRIMARY);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (done, wait) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut window = 0;
        let word = |b: &[u8], i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().unwrap());
        let short = |b: &[u8], i: usize| u16::from_ne_bytes(b[i..i + 2].try_into().unwrap());
        let msg = |p: &mut UnixStream, mut b: Vec<u8>| {
            b.resize(b.len().max(32).next_multiple_of(4), 0);
            p.write_all(&b).unwrap();
        };
        loop {
            let mut h = [0; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let mut r = vec![0; short(&h, 2) as usize * 4];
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
                    let atom = if name == b"application/old" {
                        400
                    } else {
                        101 + ATOM_NAMES.iter().position(|n| *n == name).unwrap() as u32
                    };
                    msg(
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
                GET_INPUT_FOCUS_REQUEST => msg(&mut peer, reply(seq, 1)),
                CREATE_WINDOW_REQUEST => {
                    if window == 0 {
                        window = word(&r, 4);
                    }
                }
                150 => assert_eq!(word(&r, 8), primary),
                SET_SELECTION_OWNER_REQUEST => {
                    assert_eq!((word(&r, 4), word(&r, 8)), (window, primary));
                    msg(
                        &mut peer,
                        xfixes::SelectionNotifyEvent {
                            response_type: 84,
                            subtype: xfixes::SelectionEvent::SET_SELECTION_OWNER,
                            sequence: seq,
                            window,
                            owner: 410,
                            selection: primary,
                            timestamp: 211,
                            selection_timestamp: 211,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                CONVERT_SELECTION_REQUEST => {
                    assert_eq!((word(&r, 8), word(&r, 12)), (primary, atoms.targets));
                    // Hold the new owner's TARGETS reply. The old controller
                    // source has not been replaced yet, but its native export
                    // must no longer expose application/old.
                    msg(
                        &mut peer,
                        SelectionRequestEvent {
                            response_type: SELECTION_REQUEST_EVENT,
                            sequence: seq,
                            time: 211,
                            owner: window,
                            requestor: 411,
                            selection: primary,
                            target: 400,
                            property: 401,
                        }
                        .serialize()
                        .to_vec(),
                    );
                }
                SEND_EVENT_REQUEST => {
                    assert_eq!(r[12], SELECTION_NOTIFY_EVENT);
                    assert_eq!((word(&r, 28), word(&r, 32)), (400, 0));
                    done.send(()).unwrap();
                    break;
                }
                other => panic!("old native export was not retired: X request {other}"),
            }
        }
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let ctl = SelectionController::new();
    let stored = StoredSource::new();
    let source = stored.data_source();
    source.offer(b"application/old");
    assert!(ctl.set_source(Some(source.clone())));
    let bridge = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Primary, &ctl);
    let routed = bridge.clone();
    let _driver = lawn_compositor::xwayland::xwm_loop::XwmLoop::attach(
        pump.clone(),
        ev.clone(),
        move |e| routed.event(e).map(|_| ()),
        || {},
        |err| panic!("unexpected private connection failure: {err}"),
    )
    .unwrap();
    bridge.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match wait.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Disconnected) => panic!("X owner failed"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        ev.dispatch().unwrap();
        pump.connection().flush().unwrap();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert!(Rc::ptr_eq(&ctl.source().unwrap(), &source));
    close.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn lock_then_unlock_requeries_actual_x_owner_without_reexporting_old_proxy() {
    primary_import_lifecycle(false);
}

#[test]
fn native_import_reentrant_replacement_reexports_current_selection() {
    primary_import_lifecycle(true);
}

fn primary_import_lifecycle(replace_during_import: bool) {
    use lawn_compositor::{
        clipboard::{selection::SelectionController, stored_source::StoredSource},
        xwayland::{
            native_selection::SelectionBridge,
            selection_bridge::{ATOM_NAMES, Atoms, Kind},
        },
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{cell::Cell, collections::BTreeMap};
    use x11rb::protocol::xfixes;
    let a = Atoms::from_replies([101, 102, 103, 104, 105, 106, 107, 108, 109, 110]);
    let primary = u32::from(AtomEnum::PRIMARY);
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (close, keep) = mpsc::channel();
    let (owned, ownership) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut window = 0;
        let mut queries = 0;
        let mut discoveries = 0;
        let mut last_named = 0;
        let mut replacement_interned = false;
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
                    let atom = if replace_during_import && name == b"application/replacement" {
                        assert_eq!(last_named, 1);
                        replacement_interned = true;
                        400
                    } else {
                        101 + ATOM_NAMES
                            .iter()
                            .position(|n| *n == name)
                            .expect("old proxy must not be exported")
                            as u32
                    };
                    msg(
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
                    assert!(
                        replace_during_import,
                        "must neither clear somebody else's selection nor export stale source"
                    );
                    assert!(replacement_interned);
                    assert_ne!(window, 0);
                    assert_eq!(
                        (word(&r, 4), word(&r, 8), word(&r, 12)),
                        (window, primary, 0)
                    );
                    owned.send(()).unwrap();
                    break;
                }
                other => panic!("unexpected request {other}"),
            }
        }
        assert_eq!(
            (queries, discoveries),
            if replace_during_import {
                (1, 1)
            } else {
                (3, 2)
            }
        );
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let pump = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let ctl = SelectionController::new();
    let replacement = StoredSource::new();
    let replacement_source = replacement.data_source();
    replacement_source.offer(b"application/replacement");
    let _replace = replace_during_import.then(|| {
        let weak = Rc::downgrade(&ctl);
        let replacement = replacement_source.clone();
        let once = Cell::new(false);
        ctl.selection_changed.connect(move |_| {
            if !once.replace(true) {
                let ctl = weak.upgrade().unwrap();
                assert!(ctl.source().unwrap().supports(b"application/old"));
                assert!(ctl.set_source(Some(replacement.clone())));
            }
        })
    });
    let bridge = SelectionBridge::new(pump.clone(), ev.clone(), 1, Kind::Primary, &ctl);
    let routed = bridge.clone();
    let _driver = lawn_compositor::xwayland::xwm_loop::XwmLoop::attach(
        pump.clone(),
        ev.clone(),
        move |e| routed.event(e).map(|_| ()),
        || {},
        |err| panic!("unexpected private connection failure: {err}"),
    )
    .unwrap();
    bridge.start().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let drive = || {
        ev.dispatch().unwrap();
        pump.connection().flush().unwrap();
        assert!(Instant::now() < end);
        thread::yield_now();
    };
    while ctl.source().is_none() {
        drive();
    }
    if replace_during_import {
        assert!(Rc::ptr_eq(&ctl.source().unwrap(), &replacement_source));
        loop {
            match ownership.try_recv() {
                Ok(()) => break,
                Err(mpsc::TryRecvError::Disconnected) => panic!("replacement ownership missing"),
                Err(mpsc::TryRecvError::Empty) => drive(),
            }
        }
        assert!(Rc::ptr_eq(&ctl.source().unwrap(), &replacement_source));
        close.send(()).unwrap();
        server.join().unwrap();
        return;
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

#[test]
fn event_then_fifo_then_roots_then_queued_phase_uses_distinct_budgets_and_no_new_fd_edge() {
    use lawn_compositor::xwayland::xwm_replies::EventDrain;
    use std::cell::Cell;
    use x11rb::protocol::Event;
    fn property(n: u32, sequence: u16) -> Vec<u8> {
        let mut b = PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence,
            window: 1,
            atom: n,
            time: 10,
            state: Property::NEW_VALUE,
        }
        .serialize()
        .to_vec();
        b.resize(32, 0);
        b
    }
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (release, gate) = mpsc::channel();
    let (sent, ready) = mpsc::channel();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0;
        focus_request(&mut peer, &mut seq);
        let batch = (0..256)
            .flat_map(|n| property(n, seq.wrapping_sub(1)))
            .collect::<Vec<_>>();
        peer.write_all(&batch).unwrap();
        sent.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(5)).unwrap();
        // A reply is followed by a packet larger than libxcb’s single-read buffer.
        // A later barrier reads through that packet without dispatching the events.
        let mut batch = (256..512)
            .flat_map(|n| property(n, seq))
            .collect::<Vec<_>>();
        let mut xge = vec![0; 40];
        xge[0] = GE_GENERIC_EVENT;
        xge[1] = 231;
        xge[2..4].copy_from_slice(&seq.to_ne_bytes());
        xge[4..8].copy_from_slice(&2u32.to_ne_bytes());
        xge[32..].copy_from_slice(b"XGE data");
        batch.splice(0..0, xge);
        batch.splice(0..0, reply(seq, 42));
        peer.write_all(&batch).unwrap();
        sent.send(()).unwrap();
        let barrier = focus_request(&mut peer, &mut seq);
        peer.write_all(&reply(barrier, 43)).unwrap();
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let p = NativeConnection::connect(app).unwrap().into_pump();
    let marks = Rc::new(RefCell::new(Vec::new()));
    let record = marks.clone();
    p.reply(
        |c| c.get_input_focus(),
        move |r| {
            assert_eq!(r.unwrap().focus, 42);
            record.borrow_mut().push("reply");
        },
    )
    .unwrap();
    p.connection().flush().unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let next = Cell::new(0);
    let xge = Cell::new(false);
    let events = |e: &Event| {
        assert_eq!(
            p.drain(|_| panic!("recursive event"), || panic!("recursive roots"))
                .unwrap(),
            EventDrain::default()
        );
        match e {
            Event::PropertyNotify(e) => {
                let n = next.get();
                assert_eq!(e.atom, n);
                if n == 0 {
                    marks.borrow_mut().push("event");
                }
                next.set(n + 1);
                if n == 255 {
                    release.send(()).unwrap();
                    ready.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
            Event::Unknown(b) => {
                assert_eq!(b.len(), 40);
                assert_eq!(&b[32..], b"XGE data");
                assert_eq!(next.get(), 256);
                assert!(!xge.replace(true));
                marks.borrow_mut().push("queued");
            }
            e => panic!("unhandled {e:?}"),
        }
        Ok(())
    };
    assert_eq!(
        p.drain(events, || {
            // Test-only foreign read forces the whole packet behind the reply
            // into libxcb; this neither drains nor dispatches any events.
            assert_eq!(
                p.connection()
                    .get_input_focus()
                    .unwrap()
                    .reply()
                    .unwrap()
                    .focus,
                43
            );
            marks.borrow_mut().push("roots")
        })
        .unwrap(),
        EventDrain {
            events: 256,
            replies: 1,
            queued: 256,
            reschedule: true
        }
    );
    assert_eq!(*marks.borrow(), ["event", "reply", "roots", "queued"]);
    assert_eq!(next.get(), 511);
    // No further traffic: remaining buffered event still delivered on reschedule.
    assert_eq!(
        p.drain(events, || {}).unwrap(),
        EventDrain {
            events: 1,
            replies: 0,
            queued: 0,
            reschedule: false
        }
    );
    assert_eq!(next.get(), 512);
    close.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn native_prepare_hook_delivers_already_buffered_events_and_hup_disables_watch() {
    use lawn_compositor::xwayland::xwm_loop::XwmLoop;
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::cell::Cell;
    use x11rb::protocol::Event;
    let (app, mut peer) = UnixStream::pair().unwrap();
    let (close, keep) = mpsc::channel();
    let server = thread::spawn(move || {
        begin(&mut peer);
        let seq = focus_request(&mut peer, &mut 0);
        let mut wire = PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: seq,
            window: 20,
            atom: 21,
            time: 22,
            state: Property::DELETE,
        }
        .serialize()
        .to_vec();
        wire.resize(32, 0);
        wire.extend(reply(seq, 55));
        peer.write_all(&wire).unwrap();
        keep.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let p = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    // A foreign bridge already performed a read. No readable bytes on the
    // socket remain; the native event loop's *prepare* hook is necessary.
    assert_eq!(
        p.connection()
            .get_input_focus()
            .unwrap()
            .reply()
            .unwrap()
            .focus,
        55
    );
    let ev = EventLoop::new().unwrap();
    let count = Rc::new(Cell::new(0));
    let hits = count.clone();
    let failures = Rc::new(Cell::new(0));
    let errors = failures.clone();
    let stack = XwmLoop::attach(
        p,
        ev.clone(),
        move |e| {
            assert!(matches!(e,Event::PropertyNotify(e) if e.atom==21));
            hits.set(hits.get() + 1);
            Ok(())
        },
        || {},
        move |_| errors.set(errors.get() + 1),
    )
    .unwrap();
    ev.dispatch().unwrap();
    assert_eq!(count.get(), 1);
    close.send(()).unwrap();
    server.join().unwrap();
    ev.dispatch().unwrap();
    ev.dispatch().unwrap();
    assert_eq!(failures.get(), 1, "no retry loop on terminal HUP");
    drop(stack);
    ev.dispatch().unwrap();
    assert_eq!(count.get(), 1);
}

mod startup {
    use super::*;
    use lawn_compositor::xwayland::{
        root_cursor::update_root_cursor,
        xwm_start::{Capabilities, Startup},
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use x11rb::protocol::{render, res, sync, xfixes};
    pub(super) fn read(peer: &mut UnixStream) -> Option<Vec<u8>> {
        let mut h = [0; 4];
        if peer.read_exact(&mut h).is_err() {
            return None;
        }
        let n = usize::from(u16::from_ne_bytes(h[2..4].try_into().unwrap())) * 4;
        let mut b = vec![0; n];
        b[..4].copy_from_slice(&h);
        peer.read_exact(&mut b[4..]).unwrap();
        Some(b)
    }
    pub(super) fn u16_at(v: &[u8], i: usize) -> u16 {
        u16::from_ne_bytes(v[i..i + 2].try_into().unwrap())
    }
    pub(super) fn word(v: &[u8], i: usize) -> u32 {
        u32::from_ne_bytes(v[i..i + 4].try_into().unwrap())
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Complete,
        NoComposite,
        OldXfixes,
        OldRes,
    }
    fn peer(mut peer: UnixStream, mode: Mode) {
        begin_limit(&mut peer, 32); // 128-byte request: a 24px cursor occupies one row per request.
        let mut seq = 0u16;
        let mut rows = 0;
        let mut resources = vec![];
        let mut order = vec![];
        while let Some(r) = read(&mut peer) {
            seq = seq.wrapping_add(1);
            let data = match r[0] {
                QUERY_EXTENSION_REQUEST => {
                    let n = usize::from(u16_at(&r, 4));
                    let (op, first_event) = match &r[8..8 + n] {
                        b"Composite" if mode != Mode::NoComposite => (130, 0),
                        b"RENDER" => (131, 0),
                        b"SHAPE" => (132, 69),
                        b"SYNC" => (133, 72),
                        b"X-Resource" => (134, 0),
                        b"XFIXES" => (135, 86),
                        _ => (0, 0),
                    };
                    QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: op != 0,
                        major_opcode: op,
                        first_event,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec()
                }
                131 if r[1] == render::QUERY_PICT_FORMATS_REQUEST => {
                    let d = render::Directformat {
                        red_shift: 16,
                        red_mask: 255,
                        green_shift: 8,
                        green_mask: 255,
                        blue_shift: 0,
                        blue_mask: 255,
                        alpha_shift: 24,
                        alpha_mask: 255,
                    };
                    let valid = render::Pictforminfo {
                        id: 12,
                        type_: render::PictType::DIRECT,
                        depth: 32,
                        direct: d,
                        colormap: 0,
                    };
                    let list = vec![
                        render::Pictforminfo {
                            id: 10,
                            depth: 24,
                            ..valid
                        },
                        render::Pictforminfo {
                            id: 11,
                            direct: render::Directformat { alpha_mask: 0, ..d },
                            ..valid
                        },
                        valid,
                        render::Pictforminfo { id: 13, ..valid },
                    ];
                    let mut reply = render::QueryPictFormatsReply {
                        sequence: seq,
                        length: 0,
                        num_depths: 0,
                        num_visuals: 0,
                        formats: list,
                        screens: vec![],
                        subpixels: vec![],
                    };
                    reply.length = ((reply.serialize().len() - 32) / 4) as u32;
                    reply.serialize()
                }
                133 => {
                    assert_eq!(r[1], sync::INITIALIZE_REQUEST);
                    assert_eq!(&r[4..6], &[3, 1]);
                    sync::InitializeReply {
                        sequence: seq,
                        length: 0,
                        major_version: 3,
                        minor_version: 1,
                    }
                    .serialize()
                    .to_vec()
                }
                134 => {
                    assert_eq!(r[1], res::QUERY_VERSION_REQUEST);
                    assert_eq!(&r[4..6], &[1, 2]);
                    res::QueryVersionReply {
                        sequence: seq,
                        length: 0,
                        server_major: 1,
                        server_minor: if mode == Mode::OldRes { 1 } else { 2 },
                    }
                    .serialize()
                    .to_vec()
                }
                135 => {
                    assert_eq!(r[1], xfixes::QUERY_VERSION_REQUEST);
                    assert_eq!((word(&r, 4), word(&r, 8)), (5, 0));
                    xfixes::QueryVersionReply {
                        sequence: seq,
                        length: 0,
                        major_version: if mode == Mode::OldXfixes { 1 } else { 5 },
                        minor_version: 0,
                    }
                    .serialize()
                    .to_vec()
                }
                CREATE_PIXMAP_REQUEST => {
                    assert_eq!(r[1], 32);
                    assert_eq!((word(&r, 8), u16_at(&r, 12), u16_at(&r, 14)), (1, 24, 24));
                    resources.push(word(&r, 4));
                    order.push("pixmap");
                    continue;
                }
                CREATE_GC_REQUEST => {
                    assert_eq!(word(&r, 8), resources[0]);
                    resources.push(word(&r, 4));
                    order.push("gc");
                    continue;
                }
                PUT_IMAGE_REQUEST => {
                    assert_eq!(r.len(), 120);
                    assert_eq!(r[1], u8::from(ImageFormat::Z_PIXMAP));
                    assert_eq!((word(&r, 4), word(&r, 8)), (resources[0], resources[1]));
                    assert_eq!(
                        (u16_at(&r, 12), u16_at(&r, 14), u16_at(&r, 18), r[21]),
                        (24, 1, rows, 32)
                    );
                    rows += 1;
                    continue;
                }
                131 if r[1] == render::CREATE_PICTURE_REQUEST => {
                    assert_eq!(rows, 24);
                    assert_eq!(word(&r, 8), resources[0]);
                    assert_eq!(word(&r, 12), 12);
                    resources.push(word(&r, 4));
                    order.push("picture");
                    continue;
                }
                131 if r[1] == render::CREATE_CURSOR_REQUEST => {
                    assert_eq!(word(&r, 8), resources[2]);
                    assert_eq!((u16_at(&r, 12), u16_at(&r, 14)), (1, 1));
                    resources.push(word(&r, 4));
                    order.push("cursor");
                    continue;
                }
                CHANGE_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(
                        (word(&r, 4), word(&r, 8), word(&r, 12)),
                        (1, u32::from(CW::CURSOR), resources[3])
                    );
                    order.push("install");
                    continue;
                }
                FREE_CURSOR_REQUEST => {
                    assert_eq!(word(&r, 4), resources[3]);
                    order.push("-cursor");
                    continue;
                }
                131 if r[1] == render::FREE_PICTURE_REQUEST => {
                    assert_eq!(word(&r, 4), resources[2]);
                    order.push("-picture");
                    continue;
                }
                FREE_GC_REQUEST => {
                    assert_eq!(word(&r, 4), resources[1]);
                    order.push("-gc");
                    continue;
                }
                FREE_PIXMAP_REQUEST => {
                    assert_eq!(word(&r, 4), resources[0]);
                    order.push("-pixmap");
                    continue;
                }
                GET_INPUT_FOCUS_REQUEST => reply(seq, 60),
                _ => panic!("unexpected XWM start opcode {:?}", &r[..4]),
            };
            let mut data = data;
            data.resize(data.len().max(32), 0);
            peer.write_all(&data).unwrap();
        }
        if mode == Mode::Complete {
            assert_eq!(
                order,
                [
                    "pixmap", "gc", "picture", "cursor", "install", "-cursor", "-picture", "-gc",
                    "-pixmap"
                ]
            );
        }
    }
    fn run(mode: Mode) {
        let (app, server) = UnixStream::pair().unwrap();
        let thread = thread::spawn(move || peer(server, mode));
        let ev = EventLoop::new().unwrap();
        let result = Rc::new(RefCell::new(None));
        let dst = result.clone();
        let main = thread::current().id();
        let token = Startup::start(app, &ev, move |r| {
            assert_eq!(thread::current().id(), main);
            *dst.borrow_mut() = Some(r)
        })
        .unwrap();
        let limit = Instant::now() + Duration::from_secs(5);
        while result.borrow().is_none() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < limit);
            thread::yield_now();
        }
        let r = result.borrow_mut().take().unwrap();
        drop(token);
        if matches!(mode, Mode::Complete | Mode::OldRes) {
            let connected = r.unwrap();
            assert_eq!(
                connected.capabilities,
                Capabilities {
                    root: 1,
                    cursor_format: 12,
                    shape_event: 69,
                    sync_event: 72,
                    client_pids: mode != Mode::OldRes,
                    xfixes_event: 86
                }
            );
            let p = connected.native.into_pump();
            if mode == Mode::Complete {
                lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
                    std::env::current_exe().unwrap(),
                ]);
                update_root_cursor(p.connection(), 1, 12, 24, 1., "test").unwrap();
                lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![]);
            }
            assert_eq!(
                p.connection()
                    .get_input_focus()
                    .unwrap()
                    .reply()
                    .unwrap()
                    .focus,
                60
            );
        } else {
            assert!(r.is_err());
        }
        thread.join().unwrap();
    }
    #[test]
    fn worker_checks_required_extensions_and_root_cursor_wire_upload() {
        run(Mode::Complete);
    }
    #[test]
    fn worker_rejects_absent_composite_or_old_xfixes_but_res_is_optional() {
        run(Mode::NoComposite);
        run(Mode::OldXfixes);
        run(Mode::OldRes);
    }
    #[test]
    fn dropping_partial_handshake_interrupts_worker_and_removes_callback() {
        let (app, mut peer) = UnixStream::pair().unwrap();
        let ev = EventLoop::new().unwrap();
        let token = Startup::start(app, &ev, |_| panic!("cancelled startup callback")).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut handshake = [0; 12];
        peer.read_exact(&mut handshake).unwrap();
        drop(token);
        let mut b = [0; 1];
        assert_eq!(peer.read(&mut b).unwrap(), 0);
        ev.dispatch().unwrap();
    }
}

mod claim {
    use super::{
        startup::{read, u16_at, word},
        *,
    };
    use lawn_compositor::xwayland::{
        xwm_claim::ClaimedRoot, xwm_loop::XwmLoop, xwm_resources::Resources,
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{cell::Cell, collections::BTreeMap};
    use x11rb::protocol::composite;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Ok,
        DenyRedirect,
        MissingOwner,
    }
    fn xsettings(b: &[u8], serial: u32) {
        assert_eq!(b[0], u8::from(cfg!(target_endian = "big")));
        assert_eq!((word(b, 4), word(b, 8)), (serial, 5));
        let mut at = 12;
        let mut ints = BTreeMap::new();
        let mut strings = BTreeMap::new();
        for _ in 0..5 {
            let ty = b[at];
            let len = u16_at(b, at + 2) as usize;
            at += 4;
            let key = &b[at..at + len];
            at += len.next_multiple_of(4);
            assert_eq!(word(b, at), serial);
            at += 4;
            let value = word(b, at);
            at += 4;
            if ty == 1 {
                let n = value as usize;
                strings.insert(key, &b[at..at + n]);
                at += n.next_multiple_of(4);
            } else {
                assert_eq!(ty, 0);
                ints.insert(key, value);
            }
        }
        assert_eq!(at, b.len());
        assert_eq!(
            strings.get(b"Gtk/CursorThemeName".as_slice()),
            Some(&b"fixture".as_slice())
        );
        let dpi = if serial == 1 { 120 } else { 240 };
        let scale = if serial == 1 { 1 } else { 2 };
        assert_eq!(ints[b"Gdk/WindowScalingFactor".as_slice()], scale);
        assert_eq!(ints[b"Gdk/UnscaledDPI".as_slice()], dpi * 1024 / scale);
        assert_eq!(ints[b"Xft/DPI".as_slice()], dpi * 1024);
        assert_eq!(
            ints[b"Gtk/CursorThemeSize".as_slice()],
            if serial == 1 { 30 } else { 60 }
        );
    }
    fn serve(mut peer: UnixStream, mode: Mode) {
        begin(&mut peer);
        let mut seq = 0u16;
        let mut names = BTreeMap::<u32, String>::new();
        let mut support = 0;
        let mut claims = vec![];
        let mut properties = vec![];
        let mut root_props = 0;
        let mut xrm = 0;
        let mut redirects = 0;
        let mut serial = 0;
        while let Some(r) = read(&mut peer) {
            seq = seq.wrapping_add(1);
            let data = match r[0] {
                QUERY_EXTENSION_REQUEST => {
                    let n = u16_at(&r, 4) as usize;
                    let ok = &r[8..8 + n] == b"Composite";
                    QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: ok,
                        major_opcode: if ok { 130 } else { 0 },
                        first_event: 0,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec()
                }
                INTERN_ATOM_REQUEST => {
                    let n = u16_at(&r, 4) as usize;
                    let k = 1000 + names.len() as u32;
                    names.insert(k, String::from_utf8(r[8..8 + n].to_vec()).unwrap());
                    InternAtomReply {
                        sequence: seq,
                        length: 0,
                        atom: k,
                    }
                    .serialize()
                    .to_vec()
                }
                GET_INPUT_FOCUS_REQUEST => reply(seq, 1),
                CHANGE_WINDOW_ATTRIBUTES_REQUEST => {
                    assert_eq!(word(&r, 4), 1);
                    assert_eq!(word(&r, 8), u32::from(CW::EVENT_MASK));
                    assert_eq!(
                        word(&r, 12),
                        u32::from(
                            EventMask::SUBSTRUCTURE_REDIRECT
                                | EventMask::SUBSTRUCTURE_NOTIFY
                                | EventMask::STRUCTURE_NOTIFY
                        )
                    );
                    continue;
                }
                130 => {
                    assert_eq!(r[1], composite::REDIRECT_SUBWINDOWS_REQUEST);
                    assert_eq!(word(&r, 4), 1);
                    assert_eq!(r[8], u8::from(composite::Redirect::MANUAL));
                    redirects += 1;
                    if mode != Mode::DenyRedirect {
                        continue;
                    }
                    let mut err = vec![0; 32];
                    err[1] = 10;
                    err[2..4].copy_from_slice(&seq.to_ne_bytes());
                    err[8..10].copy_from_slice(&(r[1] as u16).to_ne_bytes());
                    err[10] = 130;
                    err
                }
                CREATE_WINDOW_REQUEST => {
                    support = word(&r, 4);
                    assert_eq!(word(&r, 8), 1);
                    assert_eq!(u16_at(&r, 22), u16::from(WindowClass::INPUT_ONLY));
                    continue;
                }
                CHANGE_PROPERTY_REQUEST => {
                    let win = word(&r, 4);
                    let atom = word(&r, 8);
                    let ty = word(&r, 12);
                    let n = word(&r, 20) as usize;
                    if atom == u32::from(AtomEnum::RESOURCE_MANAGER) {
                        assert_eq!((win, ty, r[16]), (1, u32::from(AtomEnum::STRING), 8));
                        xrm += 1;
                        let expected = if xrm == 1 {
                            b"Xft.dpi:\t120\nXcursor.theme:\tfixture\nXcursor.size:\t30\n"
                                .as_slice()
                        } else {
                            b"Foreign.key:\t\xff\nXft.dpi.extra: retained\nXft.dpi:\t240\nXcursor.theme:\tfixture\nXcursor.size:\t60\n".as_slice()
                        };
                        assert_eq!(&r[24..24 + n], expected);
                        continue;
                    }
                    let name = names[&atom].as_str();
                    properties.push((win, name.to_owned()));
                    match name {
                        "_NET_SUPPORTING_WM_CHECK" => {
                            assert!(win == 1 || win == support);
                            assert_eq!((ty, word(&r, 24)), (u32::from(AtomEnum::WINDOW), support))
                        }
                        "_NET_WM_NAME" => {
                            assert_eq!(names[&ty], "UTF8_STRING");
                            assert_eq!(&r[24..24 + n], b"Cutefish")
                        }
                        "_XSETTINGS_SETTINGS" => {
                            assert_eq!((win, ty), (support, atom));
                            serial += 1;
                            xsettings(&r[24..24 + n], serial)
                        }
                        "_NET_SUPPORTED" => {
                            assert_eq!(ty, u32::from(AtomEnum::ATOM));
                            assert_eq!(n, 27);
                            assert_eq!(names[&word(&r, 24)], "_NET_SUPPORTING_WM_CHECK");
                            assert_eq!(names[&word(&r, 24 + (n - 1) * 4)], "_NET_WM_DESKTOP");
                        }
                        "_NET_DESKTOP_GEOMETRY"
                        | "_NET_WORKAREA"
                        | "_NET_NUMBER_OF_DESKTOPS"
                        | "_NET_CURRENT_DESKTOP"
                        | "_NET_CLIENT_LIST"
                        | "_NET_CLIENT_LIST_STACKING"
                        | "_NET_ACTIVE_WINDOW" => {
                            assert_eq!(win, 1);
                            let expect: &[u32] = match name {
                                "_NET_DESKTOP_GEOMETRY" => &[1500, 1200],
                                "_NET_WORKAREA" => &[15, 30, 1470, 1140],
                                "_NET_NUMBER_OF_DESKTOPS" => &[1],
                                "_NET_CURRENT_DESKTOP" => &[0],
                                "_NET_CLIENT_LIST" => &[301, 302],
                                "_NET_CLIENT_LIST_STACKING" => &[302, 301],
                                _ => &[301],
                            };
                            let is_window = [
                                "_NET_CLIENT_LIST",
                                "_NET_CLIENT_LIST_STACKING",
                                "_NET_ACTIVE_WINDOW",
                            ]
                            .contains(&name);
                            assert_eq!(
                                ty,
                                u32::from(if is_window {
                                    AtomEnum::WINDOW
                                } else {
                                    AtomEnum::CARDINAL
                                })
                            );
                            assert_eq!(n, expect.len());
                            assert_eq!(
                                (0..n).map(|i| word(&r, 24 + i * 4)).collect::<Vec<_>>(),
                                expect
                            );
                            root_props += 1;
                        }
                        _ => panic!("unexpected property {name}"),
                    }
                    continue;
                }
                SET_SELECTION_OWNER_REQUEST => {
                    assert_eq!(word(&r, 4), support);
                    assert_eq!(word(&r, 12), 0);
                    let name = names[&word(&r, 8)].clone();
                    if name == "WM_S0" {
                        assert_eq!((serial, xrm), (1, 1));
                    }
                    claims.push(name);
                    continue;
                }
                SEND_EVENT_REQUEST => {
                    assert_eq!(word(&r, 4), 1);
                    assert_eq!(word(&r, 8), u32::from(EventMask::STRUCTURE_NOTIFY));
                    assert_eq!(r[12], CLIENT_MESSAGE_EVENT);
                    assert_eq!(names[&word(&r, 20)], "MANAGER");
                    assert_eq!(names[&word(&r, 28)], *claims.last().unwrap());
                    assert_eq!(word(&r, 32), support);
                    continue;
                }
                GET_SELECTION_OWNER_REQUEST => {
                    let name = names[&word(&r, 4)].as_str();
                    GetSelectionOwnerReply {
                        sequence: seq,
                        length: 0,
                        owner: if mode == Mode::MissingOwner && name == "WM_S0" {
                            400
                        } else {
                            support
                        },
                    }
                    .serialize()
                    .to_vec()
                }
                GET_PROPERTY_REQUEST => {
                    assert_eq!(word(&r, 4), 1);
                    assert_eq!(word(&r, 8), u32::from(AtomEnum::RESOURCE_MANAGER));
                    assert_eq!(word(&r, 20), 65536);
                    let bytes=b"Foreign.key:\t\xff\nXft.dpi:\t100\nXft.dpi.extra: retained\n\nXcursor.theme: old\nXcursor.size:\t17\n".to_vec();
                    GetPropertyReply {
                        format: 8,
                        sequence: seq,
                        length: bytes.len().div_ceil(4) as u32,
                        type_: AtomEnum::STRING.into(),
                        bytes_after: 0,
                        value_len: bytes.len() as u32,
                        value: bytes,
                    }
                    .serialize()
                }
                op => panic!("unexpected claim opcode {op}"),
            };
            let mut data = data;
            data.resize(data.len().max(32).next_multiple_of(4), 0);
            peer.write_all(&data).unwrap();
        }
        assert_eq!(redirects, 1);
        assert_eq!(root_props, if mode == Mode::Ok { 7 } else { 0 });
        assert_eq!(claims, ["_XSETTINGS_S0", "WM_S0", "_NET_WM_CM_S0"]);
        assert_eq!(xrm, if mode == Mode::Ok { 2 } else { 1 });
        assert!(
            properties.contains(&(1, "_NET_SUPPORTING_WM_CHECK".into()))
                && properties.contains(&(support, "_NET_SUPPORTING_WM_CHECK".into()))
        );
    }
    fn run(mode: Mode) {
        let (app, peer) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || serve(peer, mode));
        let p = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
        let ev = EventLoop::new().unwrap();
        let claimed = Rc::new(Cell::new(None));
        let done = claimed.clone();
        let resources = Rc::new(RefCell::new(Resources::default()));
        {
            let mut s = resources.borrow_mut();
            s.scale = 1.25;
            s.cursor_theme = "fixture".into();
        }
        lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
            std::env::current_exe().unwrap(),
        ]);
        let driver = XwmLoop::attach(
            p.clone(),
            ev.clone(),
            |_| Ok(()),
            || {},
            |e| panic!("bad connection: {e}"),
        )
        .unwrap();
        let root =
            ClaimedRoot::start(&p, 1, 0, resources.clone(), move |r| done.set(Some(r))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while claimed.get().is_none() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(claimed.get(), Some(mode == Mode::Ok));
        if mode == Mode::Ok {
            resources.borrow_mut().scale = 2.5;
            resources
                .borrow()
                .publish(
                    &p,
                    1,
                    root.support(),
                    Some(root.atom("_XSETTINGS_SETTINGS")),
                    0,
                    true,
                )
                .unwrap();
            while p.pending() > 0 {
                ev.dispatch().unwrap();
                assert!(Instant::now() < deadline);
            }
        }
        if mode == Mode::Ok {
            use lawn_compositor::{
                compositor::fence_watch::SurfaceDispatcher,
                scene::scene::Scene,
                wm::window_manager::{WindowInit, WindowManager},
                xwayland::xwm_roots::RootProperties,
            };
            use lawn_toolkit::base::geometry::{Rect, Size};
            let scene = Scene::default();
            let surfaces = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
            let manager = WindowManager::new(surfaces.clone(), ev.clone(), None);
            let a = surfaces
                .mutate(|t| {
                    manager.set_output_bounds(t, Rect::new(-1000, -100, 1000, 800));
                    manager.set_work_area(t, Rect::new(-990, -80, 980, 760));
                    let id = t.create_surface();
                    manager
                        .create_window(
                            t,
                            Some(id),
                            WindowInit {
                                requested_size: Size::new(50, 50),
                                ..Default::default()
                            },
                        )
                        .unwrap()
                })
                .unwrap();
            let b = surfaces
                .mutate(|t| {
                    let id = t.create_surface();
                    manager
                        .create_window(
                            t,
                            Some(id),
                            WindowInit {
                                requested_size: Size::new(50, 50),
                                ..Default::default()
                            },
                        )
                        .unwrap()
                })
                .unwrap();
            surfaces.mutate(|t| a.activate(t)).unwrap();
            let props = RootProperties::default();
            assert!(props.changed(&manager));
            props
                .write(
                    p.connection(),
                    &root,
                    &manager,
                    1.5,
                    &[(302, 2, b), (301, 1, a)],
                )
                .unwrap();
            p.connection().flush().unwrap();
            assert!(!props.changed(&manager));
            surfaces.mutate(|t| manager.shutdown(t)).unwrap();
        }
        drop((root, driver, p));
        server.join().unwrap();
        lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![]);
    }
    #[test]
    fn root_claim_order_and_runtime_resource_merge_match_x11_protocol() {
        run(Mode::Ok);
    }
    #[test]
    fn failed_checked_redirect_or_other_owner_never_confirms_source_root_claim() {
        run(Mode::DenyRedirect);
        run(Mode::MissingOwner);
    }
}

#[test]
fn async_xres_preserves_complete_clients_and_lazy_stop_requires_two_consecutive_idle_replies() {
    use lawn_compositor::xwayland::{
        xwm_clients::{IdleMonitor, client_pid, clients},
        xwm_loop::XwmLoop,
    };
    use lawn_toolkit::base::event_loop::EventLoop;
    use std::{
        cell::Cell,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    let (app, mut peer) = UnixStream::pair().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let done_queries = Rc::new(Cell::new(0));
    let server = thread::spawn(move || {
        begin(&mut peer);
        let mut seq = 0u16;
        while let Some(r) = startup::read(&mut peer) {
            seq = seq.wrapping_add(1);
            let out = match r[0] {
                QUERY_EXTENSION_REQUEST => {
                    let n = startup::u16_at(&r, 4) as usize;
                    let yes = &r[8..8 + n] == b"X-Resource";
                    QueryExtensionReply {
                        sequence: seq,
                        length: 0,
                        present: yes,
                        major_opcode: if yes { 144 } else { 0 },
                        first_event: 0,
                        first_error: 0,
                    }
                    .serialize()
                    .to_vec()
                }
                144 => {
                    let n = startup::word(&r, 4);
                    assert_eq!(r[1], 4);
                    let mut body = vec![];
                    let mut entries = 0;
                    let mut entry = |client: u32, mask: u32, data: Option<u32>| {
                        entries += 1;
                        body.extend(client.to_ne_bytes());
                        body.extend(mask.to_ne_bytes());
                        body.extend((if data.is_some() { 4u32 } else { 0 }).to_ne_bytes());
                        if let Some(v) = data {
                            body.extend(v.to_ne_bytes())
                        }
                    };
                    let invalid = if n == 1 {
                        assert_eq!((startup::word(&r, 8), startup::word(&r, 12)), (429, 2));
                        entry(256, 2, Some(123));
                        false
                    } else {
                        assert_eq!(n, 2);
                        assert_eq!([8, 12, 16, 20].map(|i| startup::word(&r, i)), [0, 1, 0, 2]);
                        match counted.fetch_add(1, Ordering::SeqCst) {
                            0 => {
                                entry(0, 2, Some(100));
                                entry(0x20_0000, 2, Some(200));
                                entry(56, 1, None);
                                entry(41, 2, Some(123));
                                entry(41, 1, None);
                                true
                            }
                            1 | 3 => {
                                entry(41, 2, Some(123));
                                false
                            } // only background
                            2 => {
                                entry(56, 1, None);
                                false
                            } // unknown PID is busy
                            _ => false,
                        }
                    };
                    if invalid {
                        entries += 1;
                        body.extend(12345u32.to_ne_bytes());
                        body.extend(2u32.to_ne_bytes());
                        body.extend(8u32.to_ne_bytes());
                    } // incomplete final record
                    let mut out = vec![0; 32];
                    out[0] = 1;
                    out[2..4].copy_from_slice(&seq.to_ne_bytes());
                    out[4..8].copy_from_slice(&((body.len() / 4) as u32).to_ne_bytes());
                    out[8..12].copy_from_slice(&(entries as u32).to_ne_bytes());
                    out.extend(body);
                    out
                }
                _ => panic!("unexpected XRes opcode {}", r[0]),
            };
            let mut out = out;
            out.resize(out.len().max(32), 0);
            peer.write_all(&out).unwrap();
        }
    });
    let p = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
    let ev = EventLoop::new().unwrap();
    let driver = XwmLoop::attach(
        p.clone(),
        ev.clone(),
        |_| Ok(()),
        || {},
        |e| panic!("XCB error {e}"),
    )
    .unwrap();
    clients(&p, false, |_| panic!("no X-Resource 1.2")).unwrap();
    let d = done_queries.clone();
    client_pid(&p, 429, move |pid| {
        assert_eq!(pid, 123);
        d.set(d.get() + 1)
    })
    .unwrap();
    let d = done_queries.clone();
    clients(&p, true, move |pids| {
        assert_eq!(pids, [123, 0]);
        d.set(d.get() + 1)
    })
    .unwrap();
    p.connection().flush().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while done_queries.get() < 2 {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    let stops = Rc::new(Cell::new(0));
    let hh = stops.clone();
    let pp = p.clone();
    let idle = IdleMonitor::start(
        p.clone(),
        &ev,
        true,
        8,
        Some(Rc::new(|pid| pid == 123)),
        move || {
            // A zero timer, outside the XWM drain (a recursive drain would omit roots).
            let outer = Cell::new(false);
            pp.drain(|_| Ok(()), || outer.set(true)).unwrap();
            assert!(outer.get());
            hh.set(hh.get() + 1);
        },
    )
    .unwrap();
    while stops.get() == 0 {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    assert_eq!(stops.get(), 1);
    assert!(requests.load(Ordering::SeqCst) >= 5);
    drop((idle, driver, p));
    server.join().unwrap();
}
