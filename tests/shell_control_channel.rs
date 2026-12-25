// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! The source manual/shell_session_launcher sendFd framing, using only
//! anonymous socketpairs and a controlled owned-FD sink. No Wayland trusted
//! client adoption, external launcher, connection path or actual desktop.
use lawn_compositor::{
    core::compositor_options::CompositorOptions,
    wayland::shell_control_channel::ShellControlChannel,
};
use lawn_toolkit::base::event_loop::EventLoop;
use rustix::{
    io::{FdFlags, fcntl_getfd},
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
};
use std::{
    cell::RefCell,
    collections::HashSet,
    io::{self, IoSlice, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::{UnixDatagram, UnixStream},
    },
    rc::{Rc, Weak},
    time::Duration,
};

fn options(configured: bool) -> CompositorOptions {
    let args = if configured {
        vec![
            "cutefish-compositor",
            "--shell-control-socket",
            "inherited-session-only",
        ]
    } else {
        vec!["cutefish-compositor"]
    };
    CompositorOptions::parse(&args, false).unwrap()
}
fn identity(peer: &UnixStream) -> (u64, u64) {
    let stat = rustix::fs::fstat(peer).unwrap();
    (stat.st_dev as u64, stat.st_ino as u64)
}
fn send_rights(socket: &UnixStream, payload: u8, fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len()))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
    Ok(sendmsg(
        socket,
        &[IoSlice::new(&[payload])],
        &mut control,
        SendFlags::NOSIGNAL,
    )?)
}
fn read_eof(mut peer: &UnixStream) {
    peer.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let mut b = [0_u8];
    assert_eq!(
        peer.read(&mut b).unwrap(),
        0,
        "owned rights or control watch were leaked"
    );
}
struct Fixture {
    channel: Rc<ShellControlChannel>,
    event_loop: Rc<EventLoop>,
    allowed: Rc<RefCell<HashSet<(u64, u64)>>>,
    received: Rc<RefCell<Vec<OwnedFd>>>,
}
impl Fixture {
    fn new(receiver: bool) -> Self {
        let event_loop = EventLoop::new().unwrap();
        let allowed = Rc::new(RefCell::new(HashSet::new()));
        let received = Rc::new(RefCell::new(Vec::new()));
        let check = allowed.clone();
        let sink = received.clone();
        let receiver = receiver
            .then(|| Box::new(move |fd| sink.borrow_mut().push(fd)) as Box<dyn Fn(OwnedFd)>);
        let channel = ShellControlChannel::configured(
            &options(true),
            &event_loop,
            move |peer| check.borrow().contains(&identity(peer)),
            receiver,
        )
        .unwrap();
        Self {
            channel,
            event_loop,
            allowed,
            received,
        }
    }
    fn connect(&self) -> (UnixStream, (u64, u64)) {
        let (accepted, peer) = UnixStream::pair().unwrap();
        let id = identity(&accepted);
        self.allowed.borrow_mut().insert(id);
        self.channel.adopt_control(accepted).unwrap();
        (peer, id)
    }
    fn pump(&self) {
        for _ in 0..10 {
            self.event_loop.dispatch().unwrap();
        }
    }
}
#[test]
fn explicit_source_option_and_authorized_preopened_peer_required() {
    let event_loop = EventLoop::new().unwrap();
    assert!(
        ShellControlChannel::configured(
            &options(false),
            &event_loop,
            |_| panic!("disabled gate invoked"),
            None
        )
        .is_none()
    );
    let f = Fixture::new(true);
    let (peer, _) = f.connect();
    assert!(f.channel.connected());
    let (untrusted, untrusted_peer) = UnixStream::pair().unwrap();
    assert_eq!(
        f.channel.adopt_control(untrusted).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    read_eof(&untrusted_peer);
    assert!(f.channel.connected());
    let (wrong, _) = UnixDatagram::pair().unwrap();
    let fd: OwnedFd = wrong.into();
    assert_eq!(
        f.channel
            .adopt_control(UnixStream::from(fd))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    let (right, remote) = UnixStream::pair().unwrap();
    assert_eq!(send_rights(&peer, b'S', &[right.as_fd()]).unwrap(), 1);
    drop(right);
    f.pump();
    assert_eq!(f.received.borrow().len(), 1);
    drop(f.received.borrow_mut().pop());
    read_eof(&remote);
}
#[test]
fn source_single_byte_ignores_payload_and_transfers_cloexec_owned_descriptor() {
    let f = Fixture::new(true);
    let (mut peer, _) = f.connect();
    peer.write_all(b"payload-is-not-a-command").unwrap();
    for _ in 0..32 {
        f.pump();
    }
    assert!(f.received.borrow().is_empty());
    assert!(f.channel.connected());
    let (right, mut remote) = UnixStream::pair().unwrap();
    assert_eq!(send_rights(&peer, b'X', &[right.as_fd()]).unwrap(), 1);
    drop(right);
    f.pump();
    let fd = f.received.borrow_mut().pop().expect("one forwarded right");
    assert!(fcntl_getfd(&fd).unwrap().contains(FdFlags::CLOEXEC));
    let mut passed = UnixStream::from(fd);
    passed
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    remote.write_all(b"local-data").unwrap();
    let mut bytes = [0_u8; 10];
    passed.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"local-data");
    drop(passed);
    read_eof(&remote);
}
#[test]
fn source_multiple_rights_keep_first_close_every_other_including_truncated() {
    let f = Fixture::new(true);
    let (peer, _) = f.connect();
    let mut passed = Vec::new();
    let mut remote = Vec::new();
    for _ in 0..8 {
        let (a, b) = UnixStream::pair().unwrap();
        passed.push(a);
        remote.push(b);
    }
    let fds = passed.iter().map(AsFd::as_fd).collect::<Vec<_>>();
    assert_eq!(send_rights(&peer, b'S', &fds).unwrap(), 1);
    drop(fds);
    drop(passed);
    f.pump();
    assert_eq!(f.received.borrow().len(), 1);
    for extra in &remote[1..] {
        read_eof(extra);
    }
    let mut received = UnixStream::from(f.received.borrow_mut().pop().unwrap());
    remote[0].write_all(b"1").unwrap();
    let mut value = [0];
    received
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    received.read_exact(&mut value).unwrap();
    assert_eq!(value, [b'1']);
    drop(received);
    read_eof(&remote[0]);
}
#[test]
fn source_second_session_replaces_first_and_eof_allows_reconnect() {
    let f = Fixture::new(true);
    let (previous, _) = f.connect();
    let (pending, remote) = UnixStream::pair().unwrap();
    send_rights(&previous, b'S', &[pending.as_fd()]).unwrap();
    drop(pending);
    let (current, _) = f.connect();
    f.pump();
    assert!(f.received.borrow().is_empty());
    read_eof(&remote);
    assert!(f.channel.connected());
    let (right, remote) = UnixStream::pair().unwrap();
    send_rights(&current, b'S', &[right.as_fd()]).unwrap();
    drop(right);
    f.pump();
    assert_eq!(f.received.borrow().len(), 1);
    drop(f.received.borrow_mut().pop());
    read_eof(&remote);
    drop(current);
    f.pump();
    assert!(!f.channel.connected());
    let (fresh, _) = f.connect();
    assert!(f.channel.connected());
    drop(fresh);
    f.pump();
    assert!(!f.channel.connected());
}
#[test]
fn owner_revocation_closes_pending_rights_without_forwarding_and_shutdown_is_terminal() {
    let f = Fixture::new(true);
    let (peer, id) = f.connect();
    let (right, remote) = UnixStream::pair().unwrap();
    f.allowed.borrow_mut().remove(&id);
    send_rights(&peer, b'S', &[right.as_fd()]).unwrap();
    drop(right);
    f.pump();
    assert!(!f.channel.connected());
    assert!(f.received.borrow().is_empty());
    read_eof(&remote);
    let (peer, _) = f.connect();
    f.channel.shutdown();
    assert!(!f.channel.connected());
    read_eof(&peer);
    let (new, remote) = UnixStream::pair().unwrap();
    f.allowed.borrow_mut().insert(identity(&new));
    assert_eq!(
        f.channel.adopt_control(new).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    read_eof(&remote);
}
#[test]
fn source_absent_receiver_closes_received_right_and_drop_closes_watch() {
    let f = Fixture::new(false);
    let (peer, _) = f.connect();
    let (right, remote) = UnixStream::pair().unwrap();
    send_rights(&peer, b'S', &[right.as_fd()]).unwrap();
    drop(right);
    f.pump();
    read_eof(&remote);
    assert!(f.channel.connected());
    let ev = f.event_loop.clone();
    drop(f);
    ev.dispatch().unwrap();
    read_eof(&peer);
}
#[test]
fn reentrant_receiver_shutdown_leaves_no_stale_watch_or_queued_rights() {
    let event_loop = EventLoop::new().unwrap();
    let (accepted, peer) = UnixStream::pair().unwrap();
    let id = identity(&accepted);
    let owner = Rc::new(RefCell::new(Weak::<ShellControlChannel>::new()));
    let owner_for_sink = owner.clone();
    let channel = ShellControlChannel::configured(
        &options(true),
        &event_loop,
        move |socket| identity(socket) == id,
        Some(Box::new(move |owned| {
            drop(owned);
            owner_for_sink.borrow().upgrade().unwrap().shutdown();
        })),
    )
    .unwrap();
    owner.replace(Rc::downgrade(&channel));
    channel.adopt_control(accepted).unwrap();
    let (a, a_remote) = UnixStream::pair().unwrap();
    let (b, b_remote) = UnixStream::pair().unwrap();
    send_rights(&peer, b'S', &[a.as_fd()]).unwrap();
    send_rights(&peer, b'S', &[b.as_fd()]).unwrap();
    drop(a);
    drop(b);
    for _ in 0..8 {
        event_loop.dispatch().unwrap();
    }
    assert!(!channel.connected());
    read_eof(&a_remote);
    read_eof(&b_remote);
}
