// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Native Xwm::start/setup owner on one private fd. No listener is opened and
//! no XWayland server is started. The caller supplies the ordinary windows'
//! source state; this setup slice does not substitute a window manager for it.
use super::{
    dnd_bridge::{DndBridge, Geometry},
    native_selection::SelectionBridge,
    selection_bridge::Kind,
    xwm_claim::ClaimedRoot,
    xwm_geometry::Coordinates,
    xwm_loop::XwmLoop,
    xwm_replies::ReplyPump,
    xwm_resources::Resources,
    xwm_roots::RootProperties,
    xwm_start::{Capabilities, Connected, Startup},
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    wm::{
        window::Window as WmWindow,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    io,
    os::unix::net::UnixStream,
    rc::Rc,
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{Event, xproto::Window},
};
/// Operations of the ordinary X11Window collection shared with Xwm::setup.
/// Never infer X window ownership from a foreign wl_surface or a client PID.
pub trait ClientWindows {
    fn set_icon_directory(&self, _directory: &std::path::Path) -> io::Result<()> {
        Ok(())
    }
    fn set_server_pid(&self, _pid: Option<u32>) {}
    fn attached(&self, _owner: std::rc::Weak<XwmSetup>) {}
    fn window_for_surface(&self, surface: SurfaceId) -> Window;
    fn root_entries(&self) -> Vec<(Window, u64, Rc<WmWindow>)>;
    fn event(
        &self,
        event: &Event,
        pump: &Rc<ReplyPump>,
        claim: &ClaimedRoot,
        caps: &Capabilities,
    ) -> Result<(), ConnectionError>;
    fn scale_changed(&self, coordinates: &Coordinates);
}
struct Bridges {
    // Xwm teardown order: cancel DnD, then PRIMARY, then CLIPBOARD.
    dnd: Rc<DndBridge>,
    primary: Rc<SelectionBridge>,
    clipboard: Rc<SelectionBridge>,
}
struct Running {
    driver: RefCell<Option<Rc<XwmLoop>>>,
    bridges: RefCell<Option<Bridges>>,
    claim: RefCell<Option<Rc<ClaimedRoot>>>,
    pump: Rc<ReplyPump>,
    caps: Capabilities,
}
pub struct XwmSetup {
    ev: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    tree: SurfaceDispatcher,
    windows: Rc<dyn ClientWindows>,
    resources: Rc<RefCell<Resources>>,
    roots: RootProperties,
    manager_observer: Cell<Option<ManagerObserverId>>,
    startup: RefCell<Option<Rc<Startup>>>,
    running: RefCell<Option<Rc<Running>>>,
    ready: Cell<bool>,
    initialization_failed: Cell<bool>,
    initialized: RefCell<Option<Box<dyn FnOnce(bool)>>>,
    failed: Box<dyn Fn(io::Error)>,
}
impl XwmSetup {
    pub fn start(
        fd: UnixStream,
        ev: Rc<EventLoop>,
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        windows: Rc<dyn ClientWindows>,
        resources: Rc<RefCell<Resources>>,
        initialized: impl FnOnce(bool) + 'static,
        failed: impl Fn(io::Error) + 'static,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new(Self {
            ev,
            manager,
            tree,
            windows,
            resources,
            roots: Default::default(),
            manager_observer: Default::default(),
            startup: Default::default(),
            running: Default::default(),
            ready: false.into(),
            initialization_failed: false.into(),
            initialized: RefCell::new(Some(Box::new(initialized))),
            failed: Box::new(failed),
        });
        this.windows.attached(Rc::downgrade(&this));
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(this.manager.add_observer(&observer)));
        let weak = Rc::downgrade(&this);
        *this.startup.borrow_mut() = Some(Startup::start(fd, &this.ev, move |result| {
            let Some(this) = weak.upgrade() else { return };
            this.startup.borrow_mut().take();
            if result.and_then(|c| this.connect(c)).is_err() {
                this.initialized(false);
            }
        })?);
        Ok(this)
    }
    fn connect(self: &Rc<Self>, connected: Connected) -> io::Result<()> {
        let r = Rc::new(Running {
            driver: Default::default(),
            bridges: Default::default(),
            claim: Default::default(),
            pump: Rc::new(connected.native.into_pump()),
            caps: connected.capabilities,
        });
        *self.running.borrow_mut() = Some(r.clone());
        let e = Rc::downgrade(self);
        let roots = e.clone();
        let failed = e.clone();
        *r.driver.borrow_mut() = Some(XwmLoop::attach(
            r.pump.clone(),
            self.ev.clone(),
            move |event| {
                if let Some(s) = e.upgrade() {
                    s.event(event)?;
                }
                Ok(())
            },
            move || {
                if let Some(s) = roots.upgrade()
                    && s.ready.get()
                    && s.roots.changed(&s.manager)
                {
                    let _ = s.write_roots();
                }
            },
            move |err| {
                if let Some(s) = failed.upgrade() {
                    (s.failed)(err);
                }
            },
        )?);
        let w = Rc::downgrade(self);
        *r.claim.borrow_mut() = Some(ClaimedRoot::start(
            &r.pump,
            r.caps.root,
            r.caps.cursor_format,
            self.resources.clone(),
            move |ok| {
                if let Some(s) = w.upgrade() {
                    s.claimed(ok);
                }
            },
        )?);
        Ok(())
    }
    fn initialized(&self, ready: bool) {
        self.ready.set(ready);
        let done = self.initialized.borrow_mut().take();
        if let Some(done) = done {
            done(ready);
        }
    }
    pub(super) fn coord(&self) -> Coordinates {
        Coordinates {
            origin: self.manager.output_bounds().top_left(),
            scale: self.resources.borrow().scale,
        }
    }
    fn claimed(self: &Rc<Self>, ok: bool) {
        let ok = ok && !self.initialization_failed.get();
        let Some(r) = self.running.borrow().clone() else {
            return;
        };
        self.ready.set(ok);
        if ok && let Some(seat) = self.manager.seat() {
            let args = |kind, controller| {
                SelectionBridge::new(
                    r.pump.clone(),
                    self.ev.clone(),
                    r.caps.root,
                    kind,
                    controller,
                )
            };
            let clip = seat.selection();
            let primary_selection = seat.primary_selection();
            let clipboard = args(Kind::Clipboard, &clip);
            let primary = args(Kind::Primary, &primary_selection);
            let windows = self.windows.clone();
            let m = self.manager.clone();
            let rs = self.resources.clone();
            let coordinates = Rc::new(move || Coordinates {
                origin: m.output_bounds().top_left(),
                scale: rs.borrow().scale,
            });
            let to = coordinates.clone();
            let from = coordinates.clone();
            let m = self.manager.clone();
            let geom = Geometry {
                window_for_surface: Rc::new(move |s| windows.window_for_surface(s)),
                to_root: Rc::new(move |p| to().to_x(p)),
                from_root: Rc::new(move |p| from().from_x(p)),
                root_size: Rc::new(move || coordinates().size_to_x(m.output_bounds().size())),
            };
            let dnd = DndBridge::new(
                r.pump.clone(),
                self.ev.clone(),
                r.caps.root,
                self.tree.clone(),
                seat,
                geom,
            );
            if clipboard
                .start()
                .and_then(|_| primary.start())
                .and_then(|_| dnd.start())
                .is_err()
            {
                self.initialized(false);
                return;
            }
            *r.bridges.borrow_mut() = Some(Bridges {
                dnd,
                primary,
                clipboard,
            });
        }
        let _ = self.write_roots();
        if ok {
            let _ = self.publish_resources();
        }
        self.initialized(ok);
    }
    pub(super) fn idle_monitor(
        &self,
        idle_ms: i32,
        background: Option<Rc<dyn Fn(i32) -> bool>>,
        stop: impl Fn() + 'static,
    ) -> io::Result<Option<Rc<super::xwm_clients::IdleMonitor>>> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(None);
        };
        Ok(Some(super::xwm_clients::IdleMonitor::start(
            r.pump.clone(),
            &self.ev,
            r.caps.client_pids,
            idle_ms,
            background,
            stop,
        )?))
    }
    pub(super) fn event_loop(&self) -> Rc<EventLoop> {
        self.ev.clone()
    }
    pub(super) fn window_protocol(
        &self,
    ) -> Option<(Rc<ReplyPump>, Rc<ClaimedRoot>, u32, bool, bool)> {
        let r = self.running.borrow().clone()?;
        let c = r.claim.borrow().clone()?;
        Some((
            r.pump.clone(),
            c,
            r.caps.root,
            r.caps.sync_event != 0,
            r.caps.client_pids,
        ))
    }
    pub fn root_claimed(&self) -> bool {
        self.ready.get()
    }
    pub(super) fn owns_dnd_window(&self, id: Window) -> bool {
        self.running
            .borrow()
            .as_ref()
            .is_some_and(|r| r.bridges.borrow().as_ref().is_some_and(|b| b.dnd.owns(id)))
    }
    pub fn owns_bridge_window(&self, id: Window) -> bool {
        id != 0
            && self.running.borrow().as_ref().is_some_and(|r| {
                r.bridges.borrow().as_ref().is_some_and(|b| {
                    b.dnd.owns(id) || b.primary.window() == id || b.clipboard.window() == id
                })
            })
    }
    fn event(&self, event: &Event) -> Result<(), ConnectionError> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(());
        };
        let Some(claim) = r.claim.borrow().clone() else {
            return Ok(());
        };
        if let Some(b) = r.bridges.borrow().as_ref()
            && (b.dnd.event(event)? || b.primary.event(event)? || b.clipboard.event(event)?)
        {
            return Ok(());
        }
        if let Event::Error(error) = event {
            // Other clients can withdraw a window while we have requests in
            // flight. The source ignores BadWindow, whereas any other error
            // before setup completed must keep the XWM from publishing.
            use lawn_toolkit::base::logging::{LogCategory, LogLevel};
            let log = LogCategory::default_category();
            if error.error_code == x11rb::protocol::xproto::WINDOW_ERROR {
                lawn_toolkit::lawn_log!(
                    log,
                    LogLevel::Debug,
                    "XWM request on a destroyed window: major {} minor {} window {}",
                    error.major_opcode,
                    error.minor_opcode,
                    error.bad_value
                );
            } else {
                lawn_toolkit::lawn_log!(
                    log,
                    LogLevel::Warning,
                    "XWM request error {} major {} minor {} sequence {} resource {}",
                    error.error_code,
                    error.major_opcode,
                    error.minor_opcode,
                    r.pump.event_sequence(),
                    error.bad_value
                );
                if !self.ready.get() {
                    self.initialization_failed.set(true);
                    self.initialized(false);
                }
            }
            return Ok(());
        }
        self.windows.event(event, &r.pump, &claim, &r.caps)
    }
    pub fn write_roots(&self) -> Result<(), ConnectionError> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(());
        };
        let Some(claim) = r.claim.borrow().clone() else {
            return Ok(());
        };
        self.roots.write(
            r.pump.connection(),
            &claim,
            &self.manager,
            self.resources.borrow().scale,
            &self.windows.root_entries(),
        )
    }
    fn publish_resources(&self) -> io::Result<()> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(());
        };
        let Some(claim) = r.claim.borrow().clone() else {
            return Ok(());
        };
        self.resources.borrow().publish(
            &r.pump,
            r.caps.root,
            claim.support(),
            Some(claim.atom("_XSETTINGS_SETTINGS")),
            r.caps.cursor_format,
            true,
        )
    }
    pub fn set_cursor_theme(&self, theme: &str, size: i32) -> io::Result<()> {
        {
            let mut r = self.resources.borrow_mut();
            if r.cursor_theme == theme && r.cursor_size == size {
                return Ok(());
            }
            r.cursor_theme = theme.into();
            r.cursor_size = size;
        }
        if self.ready.get() {
            self.publish_resources()?;
        }
        Ok(())
    }
    pub fn set_scale(&self, scale: f64) -> io::Result<()> {
        {
            let mut r = self.resources.borrow_mut();
            if scale <= 0. || scale == r.scale {
                return Ok(());
            }
            r.scale = scale;
        }
        if !self.ready.get() {
            return Ok(());
        }
        self.write_roots().map_err(io::Error::other)?;
        self.publish_resources()?;
        self.windows.scale_changed(&self.coord());
        if let Some(r) = self.running.borrow().as_ref() {
            r.pump.connection().flush().map_err(io::Error::other)?;
        }
        Ok(())
    }
}
impl WindowManagerObserver for XwmSetup {
    fn on_active_window_changed(&self, _: &mut SurfaceHierarchy, _: Option<&WmWindow>) {
        if self.ready.get() {
            let _ = self.write_roots();
        }
    }
}
impl Drop for XwmSetup {
    fn drop(&mut self) {
        if let Some(id) = self.manager_observer.take() {
            self.manager.remove_observer(id);
        }
        if let Some(r) = self.running.get_mut().take() {
            r.driver.borrow_mut().take();
            r.bridges.borrow_mut().take();
        }
        self.startup.get_mut().take();
    }
}
