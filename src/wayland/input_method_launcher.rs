// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{client_tracker::TrackedClientData, server::Server};
use crate::core::{main_loop::main_loop, process_environment::child_environment};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    process::{INHERITED_FD, Process},
    signal::Signal,
    timer::Timer,
};
use rustix::event::{EventfdFlags, eventfd};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    rc::{Rc, Weak as RcWeak},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use wayland_server::{
    Client,
    backend::{ClientData, ClientId, DisconnectReason},
};
const MAX_FAILURES: u32 = 5;
const STABLE_UPTIME: Duration = Duration::from_secs(60);
const TERMINATE_TIMEOUT: Duration = Duration::from_secs(3);
const FINISH_WAIT: Duration = Duration::from_millis(500);

struct Trusted {
    client: Mutex<Option<ClientId>>,
    // Native ClientData must be Send+Sync; revoke immediately and wake
    // the existing compositor loop for its process/timer callbacks.
    wake: OwnedFd,
}
#[derive(Clone)]
pub struct InputMethodGate(Arc<Trusted>);
impl InputMethodGate {
    pub fn is_input_method(&self, client: &Client) -> bool {
        let Some(data) = client
            .get_data::<TrackedClientData>()
            .and_then(|d| d.inner_data().downcast_ref::<Connection>())
        else {
            return false;
        };
        data.gate.ptr_eq(&Arc::downgrade(&self.0))
            && self.0.client.lock().unwrap().as_ref() == Some(&client.id())
    }
}
struct Connection {
    gate: Weak<Trusted>,
}
impl ClientData for Connection {
    fn initialized(&self, id: ClientId) {
        if let Some(gate) = self.gate.upgrade() {
            *gate.client.lock().unwrap() = Some(id);
        }
    }
    fn disconnected(&self, id: ClientId, _: DisconnectReason) {
        if let Some(gate) = self.gate.upgrade() {
            let mut client = gate.client.lock().unwrap();
            if client.as_ref() == Some(&id) {
                client.take();
                drop(client);
                let _ = rustix::io::write(&gate.wake, &1u64.to_ne_bytes());
            }
        }
    }
}
struct Child {
    process: Rc<Process>,
    program: String,
    kill: Rc<Timer>,
}
pub struct InputMethodLauncher<S: 'static> {
    event_loop: Rc<EventLoop>,
    server: RcWeak<Server<S>>,
    gate: InputMethodGate,
    wake_watch: Cell<u64>,
    client: RefCell<Option<ClientId>>,
    command: RefCell<Vec<String>>,
    environment: RefCell<Vec<(OsString, OsString)>>,
    children: RefCell<Vec<Child>>,
    process: RefCell<Option<Rc<Process>>>,
    restart_timer: Rc<Timer>,
    uptime: Cell<Option<Instant>>,
    restart_delay: Cell<u64>,
    failures: Cell<u32>,
    pending_restart: Cell<bool>,
    pub running_changed: Signal<()>,
}
impl<S: 'static> InputMethodLauncher<S> {
    pub fn new(server: &Rc<Server<S>>, event_loop: Option<&Rc<EventLoop>>) -> io::Result<Rc<Self>> {
        let event_loop = event_loop
            .cloned()
            .or_else(main_loop)
            .ok_or(io::ErrorKind::NotConnected)?;
        let gate = InputMethodGate(Arc::new(Trusted {
            client: Mutex::new(None),
            wake: eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?,
        }));
        let restart_timer = Timer::new(&event_loop);
        restart_timer.set_single_shot(true);
        // Install the watch after allocation; Cell stores its id for Drop.
        let launcher = Rc::new(Self {
            event_loop: event_loop.clone(),
            server: Rc::downgrade(server),
            gate,
            wake_watch: Cell::new(0),
            client: RefCell::default(),
            command: RefCell::default(),
            environment: RefCell::new(child_environment()),
            children: RefCell::default(),
            process: RefCell::default(),
            restart_timer,
            uptime: Cell::new(None),
            restart_delay: Cell::new(1000),
            failures: Cell::new(0),
            pending_restart: Cell::new(false),
            running_changed: Signal::default(),
        });
        let weak = Rc::downgrade(&launcher);
        launcher.restart_timer.on_timeout(move |_| {
            if let Some(launcher) = weak.upgrade() {
                if !launcher.children.borrow().is_empty() {
                    launcher.pending_restart.set(true);
                } else {
                    launcher.start();
                }
            }
        });
        let weak = Rc::downgrade(&launcher);
        let watch =
            event_loop.watch(&launcher.gate.0.wake, libc::EPOLLIN as u32, move |_, _| {
                if let Some(launcher) = weak.upgrade() {
                    launcher.handle_connection_lost();
                }
            })?;
        launcher.wake_watch.set(watch);
        Ok(launcher)
    }
    pub fn gate(&self) -> InputMethodGate {
        self.gate.clone()
    }
    pub fn is_input_method(&self, client: &Client) -> bool {
        self.gate.is_input_method(client)
    }
    pub fn is_running(&self) -> bool {
        self.gate.0.client.lock().unwrap().is_some()
    }
    pub fn process_id(&self) -> u32 {
        self.process
            .borrow()
            .as_ref()
            .and_then(|p| p.pid())
            .unwrap_or(0)
    }
    pub fn set_environment(&self, environment: Vec<(OsString, OsString)>) {
        self.environment.replace(environment);
    }
    pub fn set_restart_delay(&self, milliseconds: u64) {
        self.restart_delay.set(milliseconds);
    }
    pub fn set_command(self: &Rc<Self>, command: Vec<String>) {
        self.handle_connection_lost();
        if *self.command.borrow() == command
            && (self.is_running() || self.restart_timer.is_active() || self.pending_restart.get())
        {
            return;
        }
        self.stop();
        self.command.replace(command);
        self.failures.set(0);
        if self.command.borrow().is_empty() {
            return;
        }
        if !self.children.borrow().is_empty() {
            self.pending_restart.set(true);
            return;
        }
        self.start();
    }
    pub fn restart(self: &Rc<Self>) {
        if self.command.borrow().is_empty() {
            return;
        }
        self.stop();
        self.failures.set(0);
        if !self.children.borrow().is_empty() {
            self.pending_restart.set(true);
            return;
        }
        self.start();
    }
    fn start(self: &Rc<Self>) {
        if self.command.borrow().is_empty() || self.client.borrow().is_some() {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let Ok((server_stream, peer)) = UnixStream::pair() else {
            return;
        };
        let Ok(client) = server.insert_client_with_data(
            server_stream,
            Arc::new(Connection {
                gate: Arc::downgrade(&self.gate.0),
            }),
        ) else {
            return;
        };
        self.client.replace(Some(client.id()));
        let command = self.command.borrow().clone();
        let process = Process::new(&self.event_loop);
        let kill = Timer::new(&self.event_loop);
        let mut environment = self.environment.borrow().clone();
        environment.retain(|(key, _)| key != "WAYLAND_SOCKET");
        environment.push(("WAYLAND_SOCKET".into(), INHERITED_FD.to_string().into()));
        process.set_environment(environment);
        process.set_output_forwarded(true);
        process.set_oom_protection_dropped(true);
        let weak = Rc::downgrade(self);
        process.on_finished(move |process, code, _| {
            if let Some(launcher) = weak.upgrade() {
                launcher.forget(process, code);
            }
        });
        self.uptime.set(Some(Instant::now()));
        let started = process
            .set_inherited_fd(Some(peer.as_fd()))
            .and_then(|_| process.start(&command[0], &command[1..]));
        // Toolkit duplicates the inherited fd in its options; clear that
        // duplicate as well as the initial peer so child exit closes it.
        let _ = process.set_inherited_fd(None);
        drop(peer);
        if let Err(error) = started {
            eprintln!("Cannot start input method {}: {error}", command[0]);
            self.destroy_connection();
            return;
        }
        self.process.replace(Some(process.clone()));
        self.children.borrow_mut().push(Child {
            process,
            program: command[0].clone(),
            kill,
        });
        self.running_changed.emit(());
    }
    fn destroy_connection(&self) -> bool {
        let Some(id) = self.client.borrow_mut().take() else {
            return false;
        };
        // Disconnect callbacks from an intentional stop must not count as
        // failures. Revoke before native destruction.
        self.gate.0.client.lock().unwrap().take();
        if let Some(server) = self.server.upgrade() {
            server
                .handle()
                .backend_handle()
                .kill_client(id, DisconnectReason::ConnectionClosed);
        }
        true
    }
    fn stop(&self) {
        self.pending_restart.set(false);
        self.restart_timer.stop();
        if self.destroy_connection() {
            self.running_changed.emit(());
        }
        self.terminate_process();
    }
    fn terminate_process(&self) {
        if let Some(process) = self.process.borrow_mut().take() {
            for child in self.children.borrow().iter() {
                if Rc::ptr_eq(&child.process, &process) {
                    Self::terminate(child);
                }
            }
        }
    }
    fn terminate(child: &Child) {
        if !child.process.is_running() {
            return;
        }
        child.process.terminate();
        child.kill.set_single_shot(true);
        let process = Rc::downgrade(&child.process);
        child.kill.on_timeout(move |_| {
            if let Some(process) = process.upgrade() {
                process.kill();
            }
        });
        let _ = child.kill.start_with(TERMINATE_TIMEOUT);
    }
    fn forget(self: &Rc<Self>, process: &Process, code: i32) {
        if self
            .process
            .borrow()
            .as_ref()
            .is_some_and(|p| std::ptr::eq(p.as_ref(), process))
        {
            self.process.borrow_mut().take();
        }
        let removed = {
            let mut children = self.children.borrow_mut();
            children
                .iter()
                .position(|c| std::ptr::eq(c.process.as_ref(), process))
                .map(|index| children.remove(index))
        };
        let Some(child) = removed else {
            return;
        };
        eprintln!("Input method process {} exited with {code}", child.program);
        child.kill.stop();
        self.event_loop.post(move |_| drop(child));
        if self.children.borrow().is_empty()
            && self.pending_restart.replace(false)
            && !self.command.borrow().is_empty()
        {
            self.start();
        }
    }
    fn handle_connection_lost(self: &Rc<Self>) {
        let mut data = [0u8; 8];
        let _ = rustix::io::read(&self.gate.0.wake, &mut data);
        if self.gate.0.client.lock().unwrap().is_some() || self.client.borrow_mut().take().is_none()
        {
            return;
        }
        self.running_changed.emit(());
        self.terminate_process();
        if self
            .uptime
            .get()
            .is_some_and(|start| start.elapsed() >= STABLE_UPTIME)
        {
            self.failures.set(0);
        }
        let failures = self.failures.get() + 1;
        self.failures.set(failures);
        if failures > MAX_FAILURES {
            return;
        }
        let delay = self
            .restart_delay
            .get()
            .saturating_mul(1u64 << (failures - 1));
        let _ = self.restart_timer.start_with(Duration::from_millis(delay));
    }
}
impl<S: 'static> Drop for InputMethodLauncher<S> {
    fn drop(&mut self) {
        self.stop();
        self.event_loop.unwatch(self.wake_watch.get());
        for child in self.children.get_mut().iter() {
            child.process.on_finished(|_, _, _| {});
            if !child
                .process
                .wait_for_finished(FINISH_WAIT)
                .unwrap_or(false)
            {
                child.process.kill();
            }
            let _ = child.process.wait_for_finished(FINISH_WAIT);
        }
    }
}
