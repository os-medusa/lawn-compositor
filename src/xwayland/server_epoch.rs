// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD license in LICENSE.
//! One XwaylandServer::launch/publish/teardown(true) generation. The enclosing
//! session retains its authority, published display, paths, and listen fds across
//! restarts. This owner never binds listeners or changes the process environment.
use super::{
    fd_watch::FdWatch,
    launch::{LaunchChannels, write_readiness},
    server_client::ServerClient,
    server_process::ServerProcess,
    surface_association::SurfaceAssociation,
    xwayland_server::{DisplayReadiness, Options},
    xwm_clients::IdleMonitor,
    xwm_resources::Resources,
    xwm_setup::{ClientWindows, XwmSetup},
};
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    wayland::{protocols::ProtocolState, server::Server},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
pub struct Notifications {
    pub ready: Box<dyn Fn()>,
    pub started: Box<dyn Fn()>,
    pub failure: Box<dyn Fn(String)>,
    pub idle: Box<dyn Fn()>,
    pub background_client: Option<Rc<dyn Fn(i32) -> bool>>,
}
/// A reserved display name belongs to the outer session; each child must
/// separately confirm its own displayfd and XWM handshake.
#[derive(Default)]
struct StartupReadiness {
    displayfd: Cell<bool>,
    xwm: Cell<bool>,
}
impl StartupReadiness {
    fn confirmed(&self, shell_bound: bool) -> bool {
        self.displayfd.get() && self.xwm.get() && shell_bound
    }
}
pub struct ServerEpoch {
    weak: std::rc::Weak<Self>,
    options: Options,
    authority: PathBuf,
    display: RefCell<String>,
    resources: Rc<RefCell<Resources>>,
    client: RefCell<Option<Rc<ServerClient>>>,
    xwm: RefCell<Option<Rc<XwmSetup>>>,
    process: Rc<ServerProcess>,
    read_watch: RefCell<Option<FdWatch>>,
    parser: RefCell<DisplayReadiness>,
    startup_timeout: Rc<Timer>,
    deferred: Rc<Timer>,
    pending_error: RefCell<String>,
    idle: RefCell<Option<Rc<IdleMonitor>>>,
    startup: StartupReadiness,
    ready: Cell<bool>,
    stopping: Cell<bool>,
    notifications: Notifications,
}
impl ServerEpoch {
    pub fn launch(
        server: Rc<Server<ProtocolState>>,
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        options: Options,
        authority: &Path,
        previous_display: &str,
        listen: &[BorrowedFd<'_>],
        resources: Rc<RefCell<Resources>>,
        window_owner: impl FnOnce(Rc<RefCell<SurfaceAssociation>>, Option<u32>) -> Rc<dyn ClientWindows>,
        notifications: Notifications,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let w = weak.clone();
            let process = ServerProcess::with_sink(ev.clone(), true, move |err| {
                if let Some(s) = w.upgrade() {
                    s.defer(err);
                }
            });
            let timeout = Timer::new(&ev);
            timeout.set_single_shot(true);
            let w = weak.clone();
            timeout.on_timeout(move |_| {
                if let Some(s) = w.upgrade() {
                    s.fail("startup timeout".into());
                }
            });
            let deferred = Timer::new(&ev);
            deferred.set_single_shot(true);
            let w = weak.clone();
            deferred.on_timeout(move |_| {
                if let Some(s) = w.upgrade() {
                    let e = std::mem::take(&mut *s.pending_error.borrow_mut());
                    s.fail(e);
                }
            });
            Self {
                weak: weak.clone(),
                options,
                authority: authority.into(),
                display: RefCell::new(previous_display.into()),
                resources,
                client: Default::default(),
                xwm: Default::default(),
                process,
                read_watch: Default::default(),
                parser: Default::default(),
                startup_timeout: timeout,
                deferred,
                pending_error: Default::default(),
                idle: Default::default(),
                startup: StartupReadiness::default(),
                ready: false.into(),
                stopping: false.into(),
                notifications,
            }
        });
        let start = || -> io::Result<()> {
            let ch = LaunchChannels::new()
                .map_err(|_| io::Error::other("cannot create Xwayland channels"))?;
            let w = Rc::downgrade(&this);
            let lost = Rc::downgrade(&this);
            let client = {
                let res = this.resources.borrow();
                ServerClient::adopt(
                    ch.wayland.try_clone()?,
                    server,
                    &ev,
                    &manager,
                    res.scale,
                    res.cursor_size,
                    &res.cursor_theme,
                    move || {
                        if let Some(s) = w.upgrade() {
                            s.publish();
                        }
                    },
                    move |error| {
                        if let Some(s) = lost.upgrade() {
                            s.defer(error.into());
                        }
                    },
                )
                .map_err(|_| io::Error::other("cannot adopt Wayland channel"))?
            };
            let assoc = client.association.clone();
            *this.client.borrow_mut() = Some(client);
            // std duplicates no live fds into the child except its designated inherited
            // ends; an exec failure is already submitted to the common deferred timer.
            let _ = this
                .process
                .spawn(&this.options, &ch, authority, previous_display, listen);
            let windows = window_owner(assoc, this.process.pid());
            // Filter the server itself from resource-client PID attribution.
            windows.set_server_pid(this.process.pid());
            if let Some(directory) = authority.parent() {
                windows.set_icon_directory(directory)?;
            }
            let LaunchChannels {
                wm,
                display_read,
                wayland,
                wayland_child,
                wm_child,
                display_write,
            } = ch;
            drop((wayland, wayland_child, wm_child, display_write));
            let weak = Rc::downgrade(&this);
            let watch = FdWatch::new(
                ev.clone(),
                Rc::new(display_read),
                libc::EPOLLIN as u32,
                Rc::new(move || {
                    if let Some(s) = weak.upgrade() {
                        s.read_display();
                    }
                }),
            );
            watch.set_enabled(true)?;
            *this.read_watch.borrow_mut() = Some(watch);
            let w = Rc::downgrade(&this);
            let failed = w.clone();
            *this.xwm.borrow_mut() = Some(XwmSetup::start(
                wm,
                ev,
                manager,
                tree,
                windows,
                this.resources.clone(),
                move |ok| {
                    if let Some(s) = w.upgrade() {
                        if !ok {
                            s.defer("XWM initialization failed".into());
                        } else {
                            s.startup.xwm.set(true);
                            s.publish();
                        }
                    }
                },
                move |_| {
                    if let Some(s) = failed.upgrade() {
                        s.defer("XWM connection lost".into());
                    }
                },
            )?);
            this.startup_timeout
                .start_with(Duration::from_millis(this.options.timeout_ms.max(0) as u64))?;
            Ok(())
        };
        if let Err(err) = start() {
            this.fail(err.to_string());
            return Err(err);
        }
        Ok(this)
    }
    fn read_display(&self) {
        let read = {
            let watch = self.read_watch.borrow();
            let Some(w) = watch.as_ref() else { return };
            self.parser
                .borrow_mut()
                .read_display(w, &self.display.borrow())
        };
        match read {
            Err(e) => self.fail(e.into()),
            Ok(None) => {}
            Ok(Some(d)) => {
                self.display.replace(d);
                self.startup.displayfd.set(true);
                self.read_watch.borrow_mut().take();
                self.publish();
            }
        }
    }
    fn publish(&self) {
        if self.stopping.get()
            || self.ready.get()
            || !self.startup.confirmed(
                self.client
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| c.shell_bound()),
            )
            || self.display.borrow().is_empty()
        {
            return;
        }
        if !self.options.lazy && !self.options.readiness_file.as_os_str().is_empty() {
            // Never publish a lossy XAUTHORITY path through the Rust JSON API.
            let Some(auth) = self.authority.to_str() else {
                self.fail("cannot publish readiness file".into());
                return;
            };
            if let Err(e) =
                write_readiness(&self.options.readiness_file, &self.display.borrow(), auth)
            {
                self.fail(e.into());
                return;
            }
        }
        self.startup_timeout.stop();
        self.ready.set(true);
        if !self.options.lazy {
            (self.notifications.ready)();
        }
        (self.notifications.started)();
        if self.options.lazy
            && self.options.idle_exit_ms > 0
            && let Some(x) = self.xwm.borrow().clone()
        {
            // Idle is only a request to the enclosing owner: it invokes source stopIdle,
            // which preserves the session and rearms its existing listener.
            let w = self.weak.clone();
            if let Ok(m) = x.idle_monitor(
                self.options.idle_exit_ms,
                self.notifications.background_client.clone(),
                move || {
                    if let Some(s) = w.upgrade() {
                        (s.notifications.idle)();
                    }
                },
            ) {
                self.idle.replace(m);
            }
        }
    }
    fn defer(&self, e: String) {
        if self.stopping.get() || self.deferred.is_active() {
            return;
        }
        self.pending_error.replace(e);
        let _ = self.deferred.start_with(Duration::ZERO);
    }
    fn fail(&self, e: String) {
        if self.stopping.get() {
            return;
        }
        self.stop();
        (self.notifications.failure)(e);
    }
    pub fn display(&self) -> String {
        self.display.borrow().clone()
    }
    pub fn is_ready(&self) -> bool {
        self.ready.get()
    }
    pub fn pid(&self) -> Option<u32> {
        self.process.pid()
    }
    pub fn client(&self) -> Option<wayland_server::Client> {
        self.client.borrow().as_ref().and_then(|c| c.client())
    }
    pub fn set_scale(&self, scale: f64) -> io::Result<()> {
        let (size, theme) = {
            let r = self.resources.borrow();
            if scale <= 0. || r.scale == scale {
                return Ok(());
            };
            (r.cursor_size, r.cursor_theme.clone())
        };
        if let Some(c) = self.client.borrow().as_ref() {
            c.apply_scale(scale, size, &theme)?;
        }
        if let Some(x) = self.xwm.borrow().as_ref() {
            x.set_scale(scale)?;
        } else {
            self.resources.borrow_mut().scale = scale;
        }
        Ok(())
    }
    pub fn set_cursor_theme(&self, theme: &str, size: i32) -> io::Result<()> {
        if let Some(c) = self.client.borrow().as_ref() {
            c.apply_cursor_scale(self.resources.borrow().scale, size, theme);
        }
        if let Some(x) = self.xwm.borrow().as_ref() {
            x.set_cursor_theme(theme, size)?;
        } else {
            let mut r = self.resources.borrow_mut();
            r.cursor_theme = theme.into();
            r.cursor_size = size;
        }
        Ok(())
    }
    pub fn stop(&self) {
        if self.stopping.replace(true) {
            return;
        }
        self.startup_timeout.stop();
        self.deferred.stop();
        self.idle.borrow_mut().take();
        self.pending_error.borrow_mut().clear();
        self.ready.set(false);
        self.startup.xwm.set(false);
        self.startup.displayfd.set(false);
        self.read_watch.borrow_mut().take();
        self.xwm.borrow_mut().take();
        if let Some(c) = self.client.borrow_mut().take() {
            c.stop();
        }
        self.process.stop_process();
    }
}
impl Drop for ServerEpoch {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::StartupReadiness;

    #[test]
    fn every_generation_requires_all_three_handshakes_in_any_order() {
        // The display name can already be reserved (lazy or restarted).
        // It never substitutes for this child's successful displayfd parse.
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let gate = StartupReadiness::default();
            let mut shell_bound = false;
            assert!(!gate.confirmed(shell_bound));
            for (i, event) in order.into_iter().enumerate() {
                match event {
                    0 => gate.displayfd.set(true),
                    1 => gate.xwm.set(true),
                    2 => shell_bound = true,
                    _ => unreachable!(),
                }
                assert_eq!(gate.confirmed(shell_bound), i == 2);
            }
        }
        let restarted = StartupReadiness::default();
        restarted.xwm.set(true);
        assert!(!restarted.confirmed(true));
    }
}
