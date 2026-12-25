// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! ShellControlChannel's FD-only session transport. The host must explicitly
//! enable the source option and give us an already-connected, authenticated
//! session socket. No named listener or trusted Wayland adoption is performed
//! here; that remains the session/security owner's responsibility.
use crate::core::compositor_options::CompositorOptions;
use lawn_toolkit::base::event_loop::EventLoop;
use rustix::{
    io::{Errno, FdFlags, fcntl_getfd, fcntl_setfd},
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SocketType, recvmsg,
        sockopt,
    },
};
use std::{
    cell::{Cell, RefCell},
    io::{self, IoSliceMut},
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::net::UnixStream},
    rc::{Rc, Weak},
};

enum Receive {
    Descriptor(OwnedFd),
    Retry,
    Closed,
}
fn receive_fd(socket: &UnixStream) -> Receive {
    // One payload byte, ignored. The kernel requires a byte to carry rights on
    // SOCK_STREAM. Keep only the first descriptor and own/close every extra.
    // The kernel closes rights that did not fit the ancillary buffer.
    let mut byte = [0_u8; 1];
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut control);
    let result = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut byte)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    );
    match result {
        Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK || e == Errno::INTR => {
            return Receive::Retry;
        }
        Err(_) => return Receive::Closed,
        Ok(message) if message.bytes == 0 => return Receive::Closed,
        Ok(_) => {}
    }
    let mut first = None;
    for message in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(rights) = message {
            for fd in rights {
                if first.is_none() {
                    first = Some(fd);
                }
                // `OwnedFd` closes extra rights immediately, including those
                // received in a padded header or truncated multi-rights send.
            }
        }
    }
    first.map_or(Receive::Retry, Receive::Descriptor)
}

struct Control {
    socket: Rc<UnixStream>,
    watch: u64,
    generation: u64,
}
type Authorizer = Box<dyn Fn(&UnixStream) -> bool>;
type Receiver = Box<dyn Fn(OwnedFd)>;

pub struct ShellControlChannel {
    event_loop: Weak<EventLoop>,
    authorize: Authorizer,
    receiver: Option<Receiver>,
    control: RefCell<Option<Control>>,
    generation: Cell<u64>,
    closed: Cell<bool>,
}
impl ShellControlChannel {
    /// No source `--shell-control-socket` option, no owner. A configured
    /// channel still accepts only peers explicitly authorized by the injected
    /// session owner. Do not use an unconditional or UID-only authorizer.
    pub fn configured(
        options: &CompositorOptions,
        event_loop: &Rc<EventLoop>,
        authorize: impl Fn(&UnixStream) -> bool + 'static,
        receiver: Option<Box<dyn Fn(OwnedFd)>>,
    ) -> Option<Rc<Self>> {
        if options.shell_control_socket.is_empty() {
            return None;
        }
        Some(Rc::new(Self {
            event_loop: Rc::downgrade(event_loop),
            authorize: Box::new(authorize),
            receiver,
            control: RefCell::default(),
            generation: Cell::new(0),
            closed: Cell::new(false),
        }))
    }
    /// Source onAcceptReady, with a pre-opened connected Unix stream supplied
    /// by the trusted session transport. Replacement revokes the old watch
    /// and socket before the new one is watched. A rejected peer never evicts
    /// an existing trusted session. No connect/listen/bind/path operations.
    pub fn adopt_control(self: &Rc<Self>, socket: UnixStream) -> io::Result<()> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let event_loop = self
            .event_loop
            .upgrade()
            .ok_or(io::ErrorKind::NotConnected)?;
        if sockopt::socket_domain(&socket)? != AddressFamily::UNIX
            || sockopt::socket_type(&socket)? != SocketType::STREAM
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control peer must be a connected UNIX stream",
            ));
        }
        socket.peer_addr()?;
        if !(self.authorize)(&socket) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        socket.set_nonblocking(true)?;
        fcntl_setfd(&socket, fcntl_getfd(&socket)? | FdFlags::CLOEXEC)?;
        let generation = self
            .generation
            .get()
            .checked_add(1)
            .ok_or_else(|| io::Error::other("control generation exhausted"))?;
        self.generation.set(generation);
        self.close_control();
        let socket = Rc::new(socket);
        let weak = Rc::downgrade(self);
        let watch = event_loop.watch(socket.as_ref(), libc::EPOLLIN as u32, move |_, _| {
            if let Some(channel) = weak.upgrade() {
                channel.on_control_ready(generation);
            }
        })?;
        self.control.replace(Some(Control {
            socket,
            watch,
            generation,
        }));
        Ok(())
    }
    fn socket_for(&self, generation: u64) -> Option<Rc<UnixStream>> {
        self.control
            .borrow()
            .as_ref()
            .filter(|c| c.generation == generation)
            .map(|c| c.socket.clone())
    }
    fn on_control_ready(&self, generation: u64) {
        let Some(socket) = self.socket_for(generation) else {
            return;
        };
        // Revalidate the owner's permission before receiving new rights. The
        // callback may itself revoke/replace this peer, so recheck generation.
        if !(self.authorize)(&socket) {
            self.close_if_current(generation);
            return;
        }
        if self.closed.get() || self.socket_for(generation).is_none() {
            return;
        }
        match receive_fd(&socket) {
            Receive::Retry => {}
            Receive::Closed => self.close_if_current(generation),
            Receive::Descriptor(fd) => {
                if let Some(receiver) = self.receiver.as_ref() {
                    receiver(fd);
                }
                // With no receiver, drop the owned descriptor as in source.
            }
        }
    }
    fn close_if_current(&self, generation: u64) {
        if self.socket_for(generation).is_some() {
            self.close_control();
        }
    }
    fn close_control(&self) {
        let old = self.control.borrow_mut().take();
        if let Some(old) = old {
            if let Some(event_loop) = self.event_loop.upgrade() {
                event_loop.unwatch(old.watch);
            }
            // Unwatch closes its duplicated descriptor; then close ours.
            drop(old);
        }
    }
    pub fn connected(&self) -> bool {
        self.control.borrow().is_some()
    }
    /// Terminal owner teardown. EOF only closes the current control peer,
    /// while shutdown prevents any later privileged session handoff.
    pub fn shutdown(&self) {
        self.closed.set(true);
        self.close_control();
    }
}
impl Drop for ShellControlChannel {
    fn drop(&mut self) {
        self.shutdown();
    }
}
