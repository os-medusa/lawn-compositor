// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Wire fixture for the XFixes subscription and normal selection export. Not a live X server.
use lawn_compositor::xwayland::{
    selection_bridge::{Atoms, Kind},
    selection_export::{Outgoing, WriteAction},
};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::net::UnixStream,
    thread,
    time::Duration,
};
use x11rb::{
    protocol::{xfixes, xproto::*},
    rust_connection::{DefaultStream, RustConnection},
    x11_utils::Serialize,
};
#[test]
fn xfixes_registration_and_direct_selection_roundtrip() {
    let (app, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let server = thread::spawn(move || {
        // x11rb owns serialization on the client. This peer performs only the
        // X11 setup exchange, a QueryExtension reply, and records actual requests.
        let mut hello = [0u8; 12];
        peer.read_exact(&mut hello).unwrap();
        assert_eq!(
            hello[0],
            if cfg!(target_endian = "little") {
                b'l'
            } else {
                b'B'
            }
        );
        assert_eq!(u16::from_ne_bytes([hello[2], hello[3]]), 11);
        assert_eq!(&hello[6..10], &[0; 4]);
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
        let mut seq = 0u16;
        let mut messages = vec![];
        loop {
            let mut h = [0u8; 4];
            peer.read_exact(&mut h).unwrap();
            seq += 1;
            let len = u16::from_ne_bytes([h[2], h[3]]) as usize * 4;
            let mut req = vec![0u8; len];
            req[..4].copy_from_slice(&h);
            peer.read_exact(&mut req[4..]).unwrap();
            if h[0] == QUERY_EXTENSION_REQUEST {
                let name_len = u16::from_ne_bytes([req[4], req[5]]) as usize;
                let name = &req[8..8 + name_len];
                let present = name == b"XFIXES";
                assert!(present || name == b"BIG-REQUESTS");
                let reply = QueryExtensionReply {
                    sequence: seq,
                    length: 0,
                    present,
                    major_opcode: if present { 150 } else { 0 },
                    first_event: if present { 84 } else { 0 },
                    first_error: 0,
                };
                let mut r = reply.serialize().to_vec();
                r.resize(32, 0);
                peer.write_all(&r).unwrap();
                continue;
            }
            let done = h[0] == SEND_EVENT_REQUEST;
            messages.push(req);
            if done {
                break;
            }
        }
        messages
    });
    let (stream, _) = DefaultStream::from_unix_stream(app).unwrap();
    let c = RustConnection::connect_to_stream(stream, 0).unwrap();
    let a = Atoms::from_replies([100, 101, 102, 103, 104, 105, 106, 107, 108, 109]);
    a.select_input(&c, Kind::Clipboard, 200).unwrap();
    let req = SelectionRequestEvent {
        response_type: SELECTION_REQUEST_EVENT,
        sequence: 0,
        time: 300,
        owner: 200,
        requestor: 201,
        selection: a.clipboard,
        target: a.text,
        property: 0,
    };
    let (mut out, fd) = Outgoing::new(req, a.text, a.utf8, a.incr).unwrap();
    File::from(fd).write_all(b"text").unwrap();
    assert!(matches!(out.read_pipe(&c), Ok(WriteAction::Finished)));
    let m = server.join().unwrap();
    assert_eq!(
        m.iter().map(|v| (v[0], v[1])).collect::<Vec<_>>(),
        vec![
            (150, xfixes::SELECT_SELECTION_INPUT_REQUEST),
            (150, xfixes::SELECT_SELECTION_INPUT_REQUEST),
            (SET_SELECTION_OWNER_REQUEST, 0),
            (CHANGE_PROPERTY_REQUEST, 0),
            (SEND_EVENT_REQUEST, 0)
        ]
    );
    let word =
        |b: &[u8], offset: usize| u32::from_ne_bytes(b[offset..offset + 4].try_into().unwrap());
    assert_eq!(
        (word(&m[0], 4), word(&m[0], 8), word(&m[0], 12)),
        (200, a.clipboard, 7)
    );
    assert_eq!(
        (word(&m[1], 4), word(&m[1], 8), word(&m[1], 12)),
        (200, a.clipboard_manager, 1)
    );
    assert_eq!(
        (word(&m[2], 4), word(&m[2], 8), word(&m[2], 12)),
        (200, a.clipboard_manager, 0)
    );
    assert_eq!(
        (
            word(&m[3], 4),
            word(&m[3], 8),
            word(&m[3], 12),
            m[3][16],
            &m[3][24..28]
        ),
        (201, a.text, a.utf8, 8, &b"text"[..])
    );
    assert_eq!(m[4][12], SELECTION_NOTIFY_EVENT);
    assert_eq!(
        (
            word(&m[4], 16),
            word(&m[4], 20),
            word(&m[4], 24),
            word(&m[4], 28),
            word(&m[4], 32)
        ),
        (300, 201, a.clipboard, a.text, a.text)
    );
}
