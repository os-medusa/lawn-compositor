// SPDX-License-Identifier: BSD-3-Clause
// Shared private socketpair X11 handshake. Does not bind a named socket.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};
use x11rb::{
    protocol::xproto::{Screen, Setup},
    x11_utils::Serialize,
};
pub fn begin(peer: &mut UnixStream) {
    begin_limit(peer, 65535)
}
pub fn begin_limit(peer: &mut UnixStream, maximum_request_length: u16) {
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
        maximum_request_length,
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
