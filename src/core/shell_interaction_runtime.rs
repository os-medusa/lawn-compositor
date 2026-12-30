// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source CompositorShell constructor, initKeyboard, initAccelerators and
// SessionTeardown owner registration. No substitute for the unported
// SwitcherView/AuthUi hosts: the shell supplies their existing interfaces.
use super::logging::{LogLevel, cf_input};
use crate::{
    accelerators::{
        configuration::AcceleratorConfiguration,
        controller::CommandContext,
        delegate::{AcceleratorDelegate, DBusAcceleratorDelegate},
        hot_corner_settings::HotCornerSettings,
        runtime::{AuthKeyboardHooks, ShortcutRuntime},
    },
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        event_sink::EventSink,
        input_manager::InputManager,
        key_translator::is_terminal,
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
    },
    session::{
        screen_saver_service::ScreenSaverService, session_controller::SessionController,
        session_teardown::SessionTeardown,
    },
    wayland::security_delegate::ExecutableSecurityDelegate,
    wm::{
        window::Window,
        window_cycle_controller::{WindowCycleController, WindowCycleView},
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, PendingCall, Reply},
    event_loop::EventLoop,
    signal::Subscription,
};
use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};
type Hook = Rc<dyn Fn()>;
type ProcessHook = Rc<dyn Fn(i64)>;
type LaunchHook = Rc<dyn Fn(Vec<String>)>;
type CommandPolicy = Rc<dyn Fn(i64) -> bool>;
#[derive(Clone, Copy, Debug)]
pub struct InteractionMode {
    pub login: bool,
    pub no_drm: bool,
}
impl Default for InteractionMode {
    fn default() -> Self {
        Self {
            login: false,
            no_drm: true,
        }
    }
}
pub struct InteractionSettings {
    pub keyboard: Rc<KeyboardSettings>,
    pub configuration: Rc<RefCell<AcceleratorConfiguration>>,
    pub hot_corners: Rc<HotCornerSettings>,
}
impl InteractionSettings {
    pub fn new(path: Option<PathBuf>, keyboard_file: Option<PathBuf>) -> Self {
        Self {
            keyboard: KeyboardSettings::new(keyboard_file),
            configuration: Rc::new(RefCell::new(AcceleratorConfiguration::new(path.clone()))),
            hot_corners: HotCornerSettings::new(path),
        }
    }
}
/// Only the shell chooses these actual hosts, application launching and bus
/// connections. Defaults have no launcher, no power calls, no SwitcherView.
#[derive(Default)]
pub struct InteractionHooks {
    pub auth_keyboard: AuthKeyboardHooks,
    pub auth_input: Option<Rc<dyn EventSink>>,
    pub switcher_view: Option<Rc<dyn WindowCycleView>>,
    pub switcher_output: Option<Rc<dyn Fn() -> String>>,
    pub accelerator_delegate: Option<Rc<dyn AcceleratorDelegate>>,
    pub launchpad_toggle: Option<Hook>,
    pub launch_command: Option<LaunchHook>,
    pub binds_command: Option<CommandPolicy>,
    pub security: Option<Arc<ExecutableSecurityDelegate>>,
    pub terminate_process: Option<ProcessHook>,
    pub force_quit_process: Option<ProcessHook>,
    pub cursor_reset: Option<Hook>,
    pub capture_abort: Option<Hook>,
    pub idle_inhibit: Option<(Hook, Hook)>,
}
pub struct InteractionDependencies<'a> {
    pub event_loop: &'a Rc<EventLoop>,
    pub tree: SurfaceDispatcher,
    pub manager: &'a Rc<WindowManager>,
    pub input: &'a Rc<InputManager>,
    pub session: &'a Rc<SessionController>,
    /// Must be the same object passed as SessionController's delegate; no duplicate teardown.
    pub teardown: &'a Rc<SessionTeardown>,
    pub mode: InteractionMode,
    pub settings: InteractionSettings,
    pub session_bus: Option<Connection>,
    pub system_bus: Option<Connection>,
    pub hooks: InteractionHooks,
}
/// KeyTranslator runs inside the borrowed SurfaceHierarchy. Resolve the
/// focused surface whenever the hierarchy is accessible; otherwise use the
/// live surface-focus notification (including borrowed picker focus), not the
/// active window. The cached weak result is valid only for that SurfaceId.
struct FocusPolicy {
    tree: SurfaceDispatcher,
    manager: Weak<WindowManager>,
    seat: Weak<Seat>,
    focused: RefCell<Option<(SurfaceId, Weak<Window>)>>,
    command: Option<CommandPolicy>,
    security: RefCell<Option<Arc<ExecutableSecurityDelegate>>>,
    observer: Cell<Option<SeatObserverId>>,
}
impl FocusPolicy {
    fn new(
        tree: SurfaceDispatcher,
        m: &Rc<WindowManager>,
        seat: &Rc<Seat>,
        command: Option<CommandPolicy>,
        security: Option<Arc<ExecutableSecurityDelegate>>,
    ) -> Rc<Self> {
        let f = Rc::new(Self {
            tree,
            manager: Rc::downgrade(m),
            seat: Rc::downgrade(seat),
            focused: Default::default(),
            command,
            security: RefCell::new(security),
            observer: Default::default(),
        });
        let o: Rc<dyn SeatObserver> = f.clone();
        f.observer.set(Some(seat.add_observer(&o)));
        let _ = f.tree.try_read(|t| f.update(t, seat.focused_surface()));
        f
    }
    fn update(&self, t: &SurfaceHierarchy, focused: Option<SurfaceId>) {
        self.focused.replace(focused.and_then(|id| {
            self.manager
                .upgrade()?
                .window_for_surface(t, id)
                .map(|w| (id, w.reference()))
        }));
    }
    fn window(&self) -> Option<Rc<Window>> {
        let m = self.manager.upgrade()?;
        let id = self.seat.upgrade()?.focused_surface()?;
        let current = if let Ok(w) = self.tree.try_read(|t| m.window_for_surface(t, id)) {
            self.focused
                .replace(w.as_ref().map(|w| (id, w.reference())));
            w
        } else {
            // A root remains directly resolvable while the input tree is borrowed.
            m.window_for_root_surface(id).or_else(|| {
                self.focused
                    .borrow()
                    .as_ref()
                    .filter(|(seen, _)| *seen == id)
                    .and_then(|(_, w)| w.upgrade())
            })
        };
        current.filter(|w| !w.is_retired() && m.has_window(w))
    }
    fn binds_for(&self, w: &Window) -> bool {
        if let Some(command) = &self.command {
            command(w.process_id())
        } else {
            self.security
                .borrow()
                .as_ref()
                .is_some_and(|s| s.binds_command_key(w.process_id()))
        }
    }
    fn terminal_focused(&self) -> bool {
        self.window()
            .is_some_and(|w| is_terminal(&w.application_id()) && !self.binds_for(&w))
    }
    fn binds_command(&self) -> bool {
        self.window().is_some_and(|w| self.binds_for(&w))
    }
}
impl SeatObserver for FocusPolicy {
    fn on_surface_focused(
        &self,
        _: &Seat,
        t: &mut SurfaceHierarchy,
        focused: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        self.update(t, focused);
    }
}
impl Drop for FocusPolicy {
    fn drop(&mut self) {
        if let (Some(s), Some(id)) = (self.seat.upgrade(), self.observer.take()) {
            s.remove_observer(id);
        }
    }
}
struct LayoutShare {
    bus: Connection,
    keyboard: Weak<KeyboardSettings>,
    call: RefCell<Option<PendingCall>>,
    subscription: RefCell<Option<Subscription>>,
}
impl LayoutShare {
    fn attach(bus: Connection, k: &Rc<KeyboardSettings>) -> Rc<Self> {
        let owner = Rc::new(Self {
            bus,
            keyboard: Rc::downgrade(k),
            call: Default::default(),
            subscription: Default::default(),
        });
        let w = Rc::downgrade(&owner);
        owner
            .subscription
            .replace(Some(k.layout_changed.connect(move |()| {
                if let Some(o) = w.upgrade() {
                    o.send();
                }
            })));
        owner.send();
        owner
    }
    fn send(&self) {
        let Some(k) = self.keyboard.upgrade() else {
            return;
        };
        self.call.replace(Some(
            self.bus
                .proxy(
                    "org.cutefish.DisplayManager",
                    "/org/cutefish/DisplayManager",
                    "org.cutefish.DisplayManager",
                )
                .call_async(
                    "SetKeyboardLayout",
                    (k.saved_layout(),),
                    |reply: Reply<()>| {
                        if let Err(e) = reply {
                            if e.name != "org.freedesktop.DBus.Error.ServiceUnknown" {
                                cf_input().log(LogLevel::Warning, |l| {
                                    l.append(&format!(
                                        "Cannot hand the keyboard layout to the login screen: {}",
                                        e.message
                                    ));
                                });
                            }
                        }
                    },
                ),
        ));
    }
}
struct ProcessCalls {
    bus: Option<Connection>,
    quit: Option<ProcessHook>,
    force: Option<ProcessHook>,
}
impl ProcessCalls {
    fn call(&self, force: bool, pid: i64) {
        if let Some(h) = if force { &self.force } else { &self.quit } {
            h(pid);
            return;
        }
        // Source calls AppRuntime, which validates executable ownership.
        // Never invoke a local shell or signal a process here.
        if let Some(bus) = &self.bus {
            let proxy = bus.proxy(
                "org.cutefish.AppRuntime",
                "/AppRuntime",
                "org.cutefish.AppRuntime",
            );
            let _ = async_io::block_on(proxy.send(
                if force { "forceQuitByPid" } else { "quitByPid" },
                &(pid as u32,),
            ));
        }
    }
}
pub struct ShellInteractionRuntime {
    pub shortcuts: Rc<ShortcutRuntime>,
    pub cycle: Rc<WindowCycleController>,
    pub screen_saver: Rc<ScreenSaverService>,
    /// None = no injected bus; false indicates at least one original export failed.
    pub services_registered: Option<bool>,
    focus: Rc<FocusPolicy>,
    input: Weak<InputManager>,
    teardown: Weak<SessionTeardown>,
    session: Weak<SessionController>,
    _process_calls: Rc<ProcessCalls>,
    _layout_share: Option<Rc<LayoutShare>>,
    _switcher: Option<Rc<dyn WindowCycleView>>,
    _auth_input: Option<Rc<dyn EventSink>>,
    tree: SurfaceDispatcher,
}
impl ShellInteractionRuntime {
    pub fn attach(d: InteractionDependencies<'_>) -> io::Result<Rc<Self>> {
        let seat = d.input.seat();
        if d.manager.seat().is_none_or(|s| !Rc::ptr_eq(&s, seat)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Shortcut owner must share the actual WindowManager Seat",
            ));
        }
        let h = d.hooks;
        let screensaver =
            ScreenSaverService::new(d.event_loop, d.session.clone(), d.session_bus.clone());
        if let Some((acquire, release)) = h.idle_inhibit {
            screensaver.set_inhibition(Some(acquire), Some(release));
        }
        let saver_registered = d
            .session_bus
            .as_ref()
            .map(|_| screensaver.register_service());
        if let Some(s) = h.auth_input.as_ref() {
            d.session.set_auth_input(Some(s));
        }
        let cycle = WindowCycleController::new(d.manager);
        cycle.set_view(h.switcher_view.as_ref());
        cycle.set_output_resolver(h.switcher_output);
        d.teardown.set_window_cycle(Some(&cycle));
        if let Some(reset) = h.cursor_reset {
            d.teardown.set_cursor_reset(Some(reset));
        }
        if let Some(abort) = h.capture_abort {
            d.teardown.set_capture_abort(Some(abort));
        }
        let focus = FocusPolicy::new(d.tree.clone(), d.manager, seat, h.binds_command, h.security);
        // The executable-based command policy wins over terminal app ID.
        let w = Rc::downgrade(&focus);
        seat.key_translator()
            .set_terminal_provider(Some(Box::new(move || {
                w.upgrade().is_some_and(|f| f.terminal_focused())
            })));
        let w = Rc::downgrade(&focus);
        seat.key_translator()
            .set_command_binding_provider(Some(Box::new(move || {
                w.upgrade().is_some_and(|f| f.binds_command())
            })));
        let processes = Rc::new(ProcessCalls {
            bus: d.session_bus.clone(),
            quit: h.terminate_process,
            force: h.force_quit_process,
        });
        let w = Rc::downgrade(&processes);
        d.manager.set_terminate_process(Some(Rc::new(move |pid| {
            if let Some(p) = w.upgrade() {
                p.call(false, pid)
            }
        })));
        let w = Rc::downgrade(&processes);
        d.manager.set_force_quit_process(Some(Rc::new(move |pid| {
            if let Some(p) = w.upgrade() {
                p.call(true, pid)
            }
        })));
        let delegate = h.accelerator_delegate.unwrap_or_else(|| {
            let bus = d.session_bus.clone();
            let mut delegate = DBusAcceleratorDelegate::with_connection(move || bus.clone());
            delegate.launchpad_toggle = h.launchpad_toggle;
            delegate.launch_command = h.launch_command;
            Rc::new(delegate)
        });
        let keyboard = d.settings.keyboard.clone();
        let shortcuts = ShortcutRuntime::attach(
            d.event_loop,
            d.tree.clone(),
            d.input,
            d.settings.keyboard,
            d.settings.configuration,
            Some(d.settings.hot_corners),
            CommandContext {
                manager: Some(d.manager.clone()),
                cycle: Some(cycle.clone()),
                session: Some(d.session.clone()),
                delegate: Some(delegate),
                // ScreenSaver::lock ultimately makes this same request; use the
                // tree-aware equivalent for the synchronous accelerator event.
                screen_saver_lock: Some(Rc::new({
                    let s = Rc::downgrade(d.session);
                    move |t| {
                        if let Some(s) = s.upgrade() {
                            s.request_lock_in_tree(t);
                        }
                    }
                })),
            },
            d.mode.login,
            d.mode.no_drm,
            h.auth_keyboard,
        );
        let layout = if !d.mode.login && !d.mode.no_drm {
            d.system_bus.map(|b| LayoutShare::attach(b, &keyboard))
        } else {
            None
        };
        // In no-DRM mode Keyboard1 isn't exported and login-layout sharing /
        // NumLock persistence are disabled. ScreenSaver, Shortcuts and the
        // non-login HotCorners retain their source registrations.
        let services_registered = d.session_bus.map(|bus| {
            let saver = saver_registered.unwrap_or(false);
            let shortcuts = shortcuts.register_with_bus(d.event_loop, bus);
            saver && shortcuts
        });
        Ok(Rc::new(Self {
            shortcuts,
            cycle,
            screen_saver: screensaver,
            services_registered,
            focus,
            input: Rc::downgrade(d.input),
            teardown: Rc::downgrade(d.teardown),
            session: Rc::downgrade(d.session),
            _process_calls: processes,
            _layout_share: layout,
            _switcher: h.switcher_view,
            _auth_input: h.auth_input,
            tree: d.tree,
        }))
    }
    /// Wayland security is created later than the input owner in the source.
    pub fn set_security(&self, security: Option<Arc<ExecutableSecurityDelegate>>) {
        self.focus.security.replace(security);
    }
    pub fn focused_window(&self) -> Option<Rc<Window>> {
        self.focus.window()
    }
    pub fn terminal_focused(&self) -> bool {
        self.focus.terminal_focused()
    }
    pub fn binds_command_key(&self) -> bool {
        self.focus.binds_command()
    }
}
impl Drop for ShellInteractionRuntime {
    fn drop(&mut self) {
        if let Some(input) = self.input.upgrade() {
            let filter: Rc<dyn EventSink> = self.shortcuts.filter.clone();
            if input.event_sink().is_some_and(|s| Rc::ptr_eq(&s, &filter)) {
                if let Some(t) = self.teardown.upgrade() {
                    t.set_window_cycle(None);
                }
                if self._auth_input.is_some() {
                    if let Some(s) = self.session.upgrade() {
                        s.set_auth_input(None);
                    }
                }
                let mut tr = input.seat().key_translator();
                tr.set_terminal_provider(None);
                tr.set_command_binding_provider(None);
            }
        }
        let cycle = self.cycle.clone();
        self.tree.mutate_when_idle(move |t| cycle.cancel_cycling(t));
        // Manager process callbacks retain only Weak<ProcessCalls>, so dropping
        // the owner releases its bus/handlers without introducing a local kill.
    }
}
