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
