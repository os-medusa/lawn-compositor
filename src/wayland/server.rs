// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/server.cc
//           chromium/src/components/exo/wayland/wayland_watcher.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original Wayland transport attached to the existing native Toolkit loop.
//! Uses Smithay's wayland-rs Display/socket/resource ownership, not a second
//! compositor, Seat or SHM implementation. The aggregate readiness fd carries
//! both native Display and listening sockets, just like wl_event_loop_get_fd.
use super::{
    client_tracker::{ClientTracker, InputEvidenceScope},
    serial_tracker::SerialTracker,
};
use crate::{
    clipboard::selection::Recipient,
    compositor::sub_surface::{NativeCuBudget, NativeCuSlot},
    core::client_work::ClientWorkScope,
};
use lawn_toolkit::base::{auto_reset::ScopeGuard, event_loop::EventLoop, geometry::Point};
use rustix::{event::epoll, time::Timespec};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    net::Shutdown,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};
use wayland_server::{
    Client, Display, DisplayHandle, ListeningSocket,
    backend::{ClientData, ClientId, DisconnectReason},
};

/// Only the named listener owns filesystem cleanup. A session generation
/// owns merely a duplicate of the supervisor's open listening descriptor.
enum ServerListener {
    Named(ListeningSocket),
    Inherited(UnixListener),
}
impl ServerListener {
    fn accept(&self) -> io::Result<Option<UnixStream>> {
        match self {
            Self::Named(socket) => socket.accept(),
            Self::Inherited(socket) => match socket.accept() {
                Ok((stream, _)) => Ok(Some(stream)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(error) => Err(error),
            },
        }
    }
}
struct LoopHook {
    event_loop: Weak<EventLoop>,
    watch: u64,
    prepare: u64,
}
impl Drop for LoopHook {
    fn drop(&mut self) {
        if let Some(event_loop) = self.event_loop.upgrade() {
            event_loop.remove_prepare_hook(self.prepare);
            event_loop.unwatch(self.watch);
        }
    }
}
#[derive(Default)]
struct ClientSettings {
    commit_slots: Rc<NativeCuBudget>,
    initially_hidden: bool,
    output_origin: Option<Rc<dyn Fn() -> Point>>,
    scale: Option<f64>,
    cursor_scale: Option<f64>,
}
struct ClientWrite {
    fd: UnixStream,
    watched: bool,
}
/// Typed display-to-server association replaces the global map of raw
/// wl_display pointers. It never prolongs the server's lifetime.
pub struct DisplayReference<S: 'static> {
    owner: Weak<Server<S>>,
}
impl<S: 'static> DisplayReference<S> {
    pub fn handle(&self) -> Option<DisplayHandle> {
        self.owner.upgrade().map(|server| server.handle())
    }
    pub fn server(&self) -> Option<Rc<Server<S>>> {
        self.owner.upgrade()
    }
}

/// Generic dispatch state is the application's actual protocol state. Native
/// callbacks receive &mut S from wayland-rs; they must not reborrow it through
/// a global pointer. The immutable transport handle is separately available.
pub struct Server<S: 'static> {
    // Display drops before the tracker/settings, while child resources die.
    display: RefCell<Display<S>>,
    tracker: ClientTracker,
    serial_tracker: SerialTracker,
    state: RefCell<S>,
    display_handle: DisplayHandle,
    epoll: std::os::fd::OwnedFd,
    sockets: RefCell<Vec<ServerListener>>,
    socket_name: RefCell<String>,
    hook: RefCell<Option<LoopHook>>,
    settings: RefCell<HashMap<ClientId, ClientSettings>>,
    writes: RefCell<HashMap<ClientId, ClientWrite>>,
    // A revoked client's tracker entry disappears before native cleanup.
    // Retain exact pending IDs until cleanup or ordered terminal shutdown.
    disconnected: RefCell<Vec<ClientId>>,
    closed: Cell<bool>,
    dispatching: Cell<bool>,
    flushing: Cell<bool>,
    flush_requested: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
    dispatch_guard: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    after_dispatch: RefCell<Vec<Box<dyn FnOnce()>>>,
}
impl<S: 'static> Server<S> {
    pub fn new(state: S) -> io::Result<Rc<Self>> {
        let display = Display::<S>::new().map_err(io::Error::other)?;
        let display_handle = display.handle();
        // Same source default, so a GTK client can process bursts without
        // being disconnected at the backend's usual 4KiB output limit.
        display_handle
            .backend_handle()
            .set_default_max_buffer_size(1024 * 1024);
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        epoll::add(
            &epoll,
            &display,
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )?;
        let tracker = ClientTracker::new();
        let serial_tracker = SerialTracker::new(tracker.clone());
        Ok(Rc::new(Self {
            display: RefCell::new(display),
            tracker,
            serial_tracker,
            state: RefCell::new(state),
            display_handle,
            epoll,
            sockets: RefCell::default(),
            socket_name: RefCell::default(),
            hook: RefCell::default(),
            settings: RefCell::default(),
            writes: RefCell::default(),
            disconnected: RefCell::default(),
            closed: Cell::new(false),
            dispatching: Cell::new(false),
            flushing: Cell::new(false),
            flush_requested: Cell::new(false),
            last_error: RefCell::default(),
            dispatch_guard: RefCell::default(),
            after_dispatch: RefCell::default(),
        }))
    }
    pub fn display(self: &Rc<Self>) -> DisplayReference<S> {
        DisplayReference {
            owner: Rc::downgrade(self),
        }
    }
    pub fn handle(&self) -> DisplayHandle {
        self.display_handle.clone()
    }
    pub fn file_descriptor(&self) -> BorrowedFd<'_> {
        self.epoll.as_fd()
    }
    pub fn socket_name(&self) -> String {
        self.socket_name.borrow().clone()
    }
    /// Use the session runtime directory. Tests use the explicit private
    /// directory variant without changing process-global environment.
    pub fn add_socket(&self, name: &str) -> io::Result<()> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|s| !s.is_empty())
            .ok_or(io::ErrorKind::NotFound)?;
        self.add_socket_in(Path::new(&dir), name)
    }
    pub fn add_socket_in(&self, runtime_dir: &Path, name: &str) -> io::Result<()> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.hook.borrow().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Wayland transport already started",
            ));
        }
        if !runtime_dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bind = |name: &str| {
            let path = PathBuf::from(runtime_dir).join(name);
            ListeningSocket::bind_absolute(path)
        };
        let (socket, name) = if name.is_empty() {
            let mut found = None;
            for index in 0..32 {
                let name = format!("wayland-{index}");
                match bind(&name) {
                    Ok(socket) => {
                        found = Some((socket, name));
                        break;
                    }
                    Err(wayland_server::BindError::AlreadyInUse) => continue,
                    Err(other) => return Err(io::Error::other(other)),
                }
            }
            found.ok_or(io::ErrorKind::AddrInUse)?
        } else {
            (bind(name).map_err(io::Error::other)?, name.to_owned())
        };
        epoll::add(
            &self.epoll,
            &socket,
            epoll::EventData::new_u64(1),
            epoll::EventFlags::IN,
        )?;
        self.sockets
            .borrow_mut()
            .push(ServerListener::Named(socket));
        *self.socket_name.borrow_mut() = name;
        Ok(())
    }
    /// Adopt an already-bound, nonblocking listener without unlinking its
    /// address. Both paths feed the same display and client tracker.
    pub fn add_inherited_socket(&self, name: &str, socket: UnixListener) -> io::Result<()> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if name.is_empty() || self.hook.borrow().is_some() || !self.sockets.borrow().is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        socket.set_nonblocking(true)?;
        epoll::add(
            &self.epoll,
            &socket,
            epoll::EventData::new_u64(1),
            epoll::EventFlags::IN,
        )?;
        self.sockets
            .borrow_mut()
            .push(ServerListener::Inherited(socket));
        *self.socket_name.borrow_mut() = name.to_owned();
        Ok(())
    }
    pub fn start(self: &Rc<Self>) -> io::Result<()> {
        let event_loop = EventLoop::current().ok_or(io::ErrorKind::NotConnected)?;
        self.start_on(&event_loop)
    }
    pub fn start_on(self: &Rc<Self>, event_loop: &Rc<EventLoop>) -> io::Result<()> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.hook.borrow().is_some() {
            return Ok(());
        }
        let weak = Rc::downgrade(self);
        let watch = event_loop.watch(&self.epoll, libc::EPOLLIN as u32, move |_, _| {
            if let Some(server) = weak.upgrade() {
                if let Err(error) = server.dispatch(Duration::ZERO).and_then(|_| server.flush()) {
                    if error.kind() != io::ErrorKind::WouldBlock {
                        *server.last_error.borrow_mut() = Some(error);
                    }
                }
            }
        })?;
        let weak = Rc::downgrade(self);
        let prepare = event_loop.add_prepare_hook(move |_| {
            if let Some(server) = weak.upgrade() {
                if let Err(error) = server.flush() {
                    *server.last_error.borrow_mut() = Some(error);
                }
            }
        });
        *self.hook.borrow_mut() = Some(LoopHook {
            event_loop: Rc::downgrade(event_loop),
            watch,
            prepare,
        });
        Ok(())
    }
    pub fn stop(&self) {
        self.hook.borrow_mut().take();
    }
    pub fn last_error(&self) -> Option<io::Error> {
        self.last_error.borrow_mut().take()
    }
    pub fn insert_client(&self, stream: UnixStream) -> io::Result<Client> {
        self.insert_client_with_data(stream, Arc::new(()), InputEvidenceScope::Ordinary)
    }
    /// The real native insertion owner supplies an immutable disposition.
    /// No client request or later supervisor promotion can change it.
    pub(crate) fn insert_client_with_data(
        &self,
        stream: UnixStream,
        data: Arc<dyn ClientData>,
        input_evidence: InputEvidenceScope,
    ) -> io::Result<Client> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        // The Rust backend polls readable sockets. A close-on-exec dup is
        // watched only on EAGAIN so pending output wakes the existing loop
        // when a slow client starts reading, matching libwayland's watcher.
        let fd = stream.try_clone()?;
        let credentials = rustix::net::sockopt::socket_peercred(&stream).ok();
        let client = self.handle().insert_client(
            stream,
            self.tracker
                .client_data_with_credentials(data, credentials, input_evidence),
        )?;
        self.writes
            .borrow_mut()
            .insert(client.id(), ClientWrite { fd, watched: false });
        Ok(client)
    }
    // The core display is not a generated server Resource. Post the protocol
    // error on object 1 before waking teardown, even if the peer is idle.
    pub(super) fn reject_client(&self, client: ClientId, code: u32, reason: &std::ffi::CStr) {
        let handle = self.display_handle.backend_handle();
        if let Ok(display) = handle.object_for_protocol_id(
            client.clone(),
            &wayland_server::protocol::__interfaces::WL_DISPLAY_INTERFACE,
            1,
        ) {
            handle.post_error(display, code, reason.to_owned());
        }
        self.disconnect_client(client);
    }
    /// Close an intentionally revoked connection, even when its peer is idle.
    /// A Rust wayland-backend kill marks the client dead immediately but
    /// defers object/socket destruction until dispatch sees readiness.
    /// The caller owns this exact Server's connection lease; a ClientId is
    /// backend-scoped and must not be taken from another Display.
    pub(super) fn disconnect_client(&self, client: ClientId) {
        // Release the exact server-owned duplicate before backend cleanup.
        // Otherwise a killed fd removed in a different epoll batch can keep
        // delivering HUP on the backend's old registration indefinitely.
        let write = self.writes.borrow_mut().remove(&client);
        if let Some(write) = &write
            && write.watched
        {
            let _ = epoll::delete(&self.epoll, &write.fd);
        }
        if !self.is_client_destroyed(&client) {
            self.display_handle
                .backend_handle()
                .kill_client(client.clone(), DisconnectReason::ConnectionClosed);
            self.disconnected.borrow_mut().push(client);
        }
        // No display/state borrow or synchronous dispatch is needed here.
        // Shutdown affects every alias of the accepted endpoint and wakes
        // normal dispatch even when the child's endpoint was transferred.
        if let Some(write) = write {
            let _ = write.fd.shutdown(Shutdown::Both);
        }
    }

    fn remove_dead_clients(&self) {
        let handle = self.display_handle.backend_handle();
        self.disconnected
            .borrow_mut()
            .retain(|client| handle.get_client_data(client.clone()).is_ok());
        self.settings
            .borrow_mut()
            .retain(|client, _| !self.tracker.is_client_destroyed(client));
        self.writes.borrow_mut().retain(|client, write| {
            if self.tracker.is_client_destroyed(client) {
                if write.watched {
                    let _ = epoll::delete(&self.epoll, &write.fd);
                }
                false
            } else {
                true
            }
        });
    }
    fn watch_write(&self, client: &ClientId, watch: bool) -> io::Result<()> {
        if let Some(write) = self.writes.borrow_mut().get_mut(client) {
            if watch && !write.watched {
                epoll::add(
                    &self.epoll,
                    &write.fd,
                    epoll::EventData::new_u64(2),
                    epoll::EventFlags::OUT,
                )?;
                write.watched = true;
            } else if !watch && write.watched {
                epoll::delete(&self.epoll, &write.fd)?;
                write.watched = false;
            }
        }
        Ok(())
    }
    /// Preserve queued native requests during reentrant scene operations.
    pub fn set_dispatch_guard(&self, guard: impl Fn() -> bool + 'static) {
        *self.dispatch_guard.borrow_mut() = Some(Rc::new(guard));
    }
    /// The Rust backend installs data for a client-created object only after
    /// its request returns. A destructor event on that *new* object inside
    /// the creating callback removes the not-yet-initialized slot. Complete
    /// such events after native request dispatch and before the next flush.
    pub(crate) fn after_dispatch(&self, callback: impl FnOnce() + 'static) {
        if self.closed.get() {
            return;
        }
        if self.dispatching.get() {
            self.after_dispatch.borrow_mut().push(Box::new(callback));
        } else {
            callback();
        }
    }
    pub fn dispatch(&self, timeout: Duration) -> io::Result<usize> {
        if self.closed.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.dispatching.get() || self.flushing.get() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let guard = self.dispatch_guard.borrow().clone();
        if guard.is_some_and(|guard| !guard()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut display = self
            .display
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        self.dispatching.set(true);
        let dispatching = ScopeGuard::new(|| self.dispatching.set(false));
        let _client_work = ClientWorkScope::new();
        let timeout = Timespec {
            tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        let mut events = Vec::with_capacity(8);
        match epoll::wait(
            &self.epoll,
            rustix::buffer::spare_capacity(&mut events),
            Some(&timeout),
        ) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        // Native socket API is nonblocking; accept until empty. Same one
        // Display and client tracker are used for all listening sockets.
        for socket in self.sockets.borrow().iter() {
            while let Some(stream) = socket.accept()? {
                self.insert_client(stream)?;
            }
        }
        let result = display.dispatch_clients(&mut state);
        drop(display);
        drop(state);
        drop(dispatching);
        let completions = std::mem::take(&mut *self.after_dispatch.borrow_mut());
        for complete in completions {
            complete();
        }
        self.remove_dead_clients();
        if self.flush_requested.replace(false) {
            self.flush()?;
        }
        result
    }
    /// Check live client identity before flushing each client. During an
    /// object destruction callback record the request and flush as soon as
    /// native dispatch releases its borrow, not through a second backend lock.
    pub fn flush(&self) -> io::Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        if self.dispatching.get() || self.flushing.get() {
            self.flush_requested.set(true);
            return Ok(());
        }
        self.flushing.set(true);
        let _flush = ScopeGuard::new(|| self.flushing.set(false));
        self.flush_requested.set(false);
        let mut handle = self.display_handle.backend_handle();
        for client in self.tracker.clients() {
            if !self.tracker.is_client_destroyed(&client) {
                match handle.flush(Some(client.clone())) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        self.watch_write(&client, true)?
                    }
                    // Source does not abort a different client's flush due
                    // to a disconnected or otherwise failed recipient.
                    _ => self.watch_write(&client, false)?,
                }
            }
        }
        self.remove_dead_clients();
        Ok(())
    }
    pub fn flush_client(&self, client: &ClientId) -> io::Result<()> {
        if self.closed.get() || self.is_client_destroyed(client) {
            return Ok(());
        }
        if self.dispatching.get() || self.flushing.get() {
            self.flush_requested.set(true);
            return Ok(());
        }
        self.flushing.set(true);
        let _flush = ScopeGuard::new(|| self.flushing.set(false));
        let mut handle = self.display_handle.backend_handle();
        match handle.flush(Some(client.clone())) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.watch_write(client, true),
            _ => self.watch_write(client, false),
        }
    }
    pub fn shutdown(&self) -> io::Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        if self.dispatching.get() || self.flushing.get() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut display = self
            .display
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        self.closed.set(true);
        self.after_dispatch.borrow_mut().clear();
        self.stop();
        self.serial_tracker.shutdown();
        self.sockets.borrow_mut().clear();
        self.writes.borrow_mut().clear();
        let mut clients = self.tracker.clients();
        let handle = self.display_handle.backend_handle();
        for id in &clients {
            handle.kill_client(id.clone(), DisconnectReason::ConnectionClosed);
        }
        // If the supervisor just dropped its last lease, the tracker is
        // already empty but that backend client can still own objects.
        clients.append(&mut *self.disconnected.borrow_mut());
        // The Rust backend's single client dispatch drains pending
        // destructors even if the client has just been marked killed.
        let _client_work = ClientWorkScope::new();
        for id in clients {
            let _ = display.backend().dispatch_single_client(&mut state, id);
        }
        self.settings.borrow_mut().clear();
        Ok(())
    }
    pub fn serial_tracker(&self) -> &SerialTracker {
        &self.serial_tracker
    }
    pub fn tracked_client_count(&self) -> usize {
        self.tracker.tracked_client_count()
    }
    pub fn is_client_destroyed(&self, client: &ClientId) -> bool {
        self.tracker.is_client_destroyed(client)
    }
    pub fn recipient(&self, client: &ClientId) -> Option<Recipient> {
        self.tracker.recipient(client)
    }
    pub(crate) fn ordinary_input_evidence(&self, client: &Client) -> bool {
        self.tracker.ordinary_input_evidence(client)
    }
    /// Only used to record ordinary selection evidence. Recipient identity
    /// itself remains unchanged for all existing protocol/lifetime uses.
    pub(crate) fn ordinary_input_recipient(&self, client: &Client) -> Option<Recipient> {
        self.ordinary_input_evidence(client)
            .then(|| self.recipient(&client.id()))
            .flatten()
    }
    pub fn clients(&self) -> Vec<ClientId> {
        self.tracker.clients()
    }
    pub fn with_state<R>(&self, read: impl FnOnce(&S) -> R) -> io::Result<R> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        Ok(read(&state))
    }
    pub fn with_state_mut<R>(&self, edit: impl FnOnce(&mut S) -> R) -> io::Result<R> {
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        Ok(edit(&mut state))
    }
    fn update_client(&self, client: &ClientId, f: impl FnOnce(&mut ClientSettings)) {
        if !self.is_client_destroyed(client) {
            f(self
                .settings
                .borrow_mut()
                .entry(client.clone())
                .or_default());
        }
    }
    pub(super) fn reserve_commit_slot(
        &self,
        client: &ClientId,
        limit: std::num::NonZeroUsize,
    ) -> Option<NativeCuSlot> {
        let mut slot = None;
        self.update_client(client, |settings| {
            slot = settings.commit_slots.reserve(limit)
        });
        slot
    }
    pub fn set_client_surfaces_initially_hidden(&self, client: &ClientId, hidden: bool) {
        self.update_client(client, |s| s.initially_hidden = hidden);
    }
    pub fn client_surfaces_initially_hidden(&self, client: &ClientId) -> bool {
        !self.is_client_destroyed(client)
            && self
                .settings
                .borrow()
                .get(client)
                .is_some_and(|s| s.initially_hidden)
    }
    pub fn set_output_origin(&self, client: &ClientId, origin: Option<Rc<dyn Fn() -> Point>>) {
        self.update_client(client, |s| s.output_origin = origin);
    }
    pub fn output_origin(&self, client: &ClientId) -> Point {
        if self.is_client_destroyed(client) {
            return Point::default();
        }
        let origin = self
            .settings
            .borrow()
            .get(client)
            .and_then(|s| s.output_origin.clone());
        origin.map(|f| f()).unwrap_or_default()
    }
    pub fn set_client_scale(&self, client: &ClientId, scale: f64) {
        self.update_client(client, |s| s.scale = (scale != 1.0).then_some(scale));
    }
    pub fn client_scale(&self, client: &ClientId) -> f64 {
        if self.is_client_destroyed(client) {
            return 1.0;
        }
        self.settings
            .borrow()
            .get(client)
            .and_then(|s| s.scale)
            .unwrap_or(1.0)
    }
    pub fn set_cursor_scale(&self, client: &ClientId, scale: f64) {
        self.update_client(client, |s| s.cursor_scale = (scale > 0.0).then_some(scale));
    }
    pub fn cursor_scale(&self, client: &ClientId) -> f64 {
        if self.is_client_destroyed(client) {
            return 1.0;
        }
        let scale = self
            .settings
            .borrow()
            .get(client)
            .and_then(|s| s.cursor_scale);
        scale.unwrap_or_else(|| self.client_scale(client))
    }
}
impl<S: 'static> Drop for Server<S> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
