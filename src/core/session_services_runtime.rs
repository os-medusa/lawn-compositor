//! Actual non-rendering session owners shared by the compositor. The
//! optional external shell uses narrowly supervised private connections;
//! renderer/UI services are not claimed without their real presenter.
#[cfg(not(feature = "unified-shell-candidate"))]
use super::external_shell::ShellLaunchMode;
#[cfg(feature = "unified-shell-candidate")]
use super::pending_unified_shell::PendingUnifiedShell;
use super::{
    external_shell::ExternalShell,
    logging::{LogLevel, cf_wayland},
    process_environment::{child_environment, session_environment},
    wayland_initialization::WaylandInitialization,
};
use crate::{
    accelerators::{
        accelerator::{Accelerator, CONTROL, KeyState, META, SHIFT},
        actions::Action,
        delegate::{AcceleratorDelegate, DBusAcceleratorDelegate, DelegateCall},
    },
    compositor::fence_watch::SurfaceDispatcher,
    display::native_initial_outputs::NativeInitialOutputs,
    input::input_method_settings::InputMethodSettings,
    session::{
        applications_service::ApplicationsService, screen_saver_service::ScreenSaverService,
        session_controller::SessionController, window_debug_service::WindowDebugService,
    },
    shell::{
        common::app_launcher::ApplicationLauncher,
        menubar::mpris::{MprisManager, MprisPlayer},
    },
    wayland::protocols::{
        global_menu::GlobalMenuRuntime, layer_shell::PassiveShellSession,
        xdg_activation::XdgActivation,
    },
    wm::{quit_all::QuitAll, window_manager::WindowManager},
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop};
use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

fn warn(message: &str) {
    cf_wayland().log(LogLevel::Warning, |log| {
        log.append(message);
    });
}

fn process_memory_stats() -> Vec<String> {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .into_iter()
        .flat_map(|status| {
            status
                .lines()
                .filter(|line| {
                    ["VmRSS:", "VmSize:", "VmData:", "Threads:"]
                        .iter()
                        .any(|prefix| line.starts_with(prefix))
                })
                .map(|line| format!("Compositor process {line}"))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Default)]
struct LaunchContext {
    socket: RefCell<Option<String>>,
    x11: RefCell<Option<(String, PathBuf)>>,
    session: RefCell<Weak<SessionController>>,
    activation: RefCell<Option<(SurfaceDispatcher, Rc<XdgActivation>)>>,
}
impl LaunchContext {
    fn admitted(&self) -> bool {
        self.socket
            .borrow()
            .as_ref()
            .is_some_and(|socket| !socket.is_empty())
            && self
                .session
                .borrow()
                .upgrade()
                .is_some_and(|session| !session.is_blocked() && !session.is_sleeping())
    }
    fn token(&self) -> String {
        if !self.admitted() {
            return String::new();
        }
        let Some((tree, activation)) = self.activation.borrow().clone() else {
            return String::new();
        };
        tree.mutate(|tree| activation.create_shell_token(tree))
            .unwrap_or_default()
    }
    fn environment(&self, token: &str) -> Option<Vec<(OsString, OsString)>> {
        if !self.admitted() {
            return None;
        }
        let socket = self.socket.borrow();
        let socket = socket.as_ref()?;
        let x11 = self.x11.borrow();
        // A terminal XWayland failure withdraws its private authority. Don't
        // offer stale X11 endpoints to newly launched applications.
        let x = x11
            .as_ref()
            .filter(|(_, auth)| auth.is_file())
            .map(|(display, auth)| (OsStr::new(display), auth.as_os_str()));
        Some(session_environment(
            child_environment(),
            OsStr::new(socket),
            x,
            token,
        ))
    }
}

/// A public accelerator mapping is configurable without capture authority.
/// Only the original explicit screenshot gestures authorize pixels. An
/// ordinary key rebound to a screenshot action (or Print rebound to clipboard)
/// cannot silently gain access. The trusted settings grant for custom capture
/// shortcuts is not implemented yet.
fn trusted_screenshot_action(action: Action, key: Accelerator) -> Option<Action> {
    use Action::*;
    use xkbcommon::xkb::keysyms::{
        KEY_3, KEY_4, KEY_5, KEY_Escape as KEY_ESCAPE, KEY_Print as KEY_PRINT,
    };
    if key.key_state != KeyState::Pressed {
        return None;
    }
    const COMMAND_SHIFT: u32 = META | SHIFT;
    const CLIPBOARD: u32 = CONTROL | META | SHIFT;
    const COMMAND_CONTROL: u32 = CONTROL | META;
    match (action, key.keysym, key.modifiers()) {
        // Original Print opens the toolbar. This physical key alone has the
        // intentional temporary full-screen fallback, not another action.
        (StartCaptureMode, KEY_PRINT, 0) => Some(TakeScreenshot),
        (TakeScreenshot, KEY_PRINT, SHIFT)
        | (TakeScreenshot, KEY_3, COMMAND_SHIFT)
        | (TakeScreenshotToClipboard, KEY_3, CLIPBOARD)
        | (TakePartialScreenshot, KEY_PRINT, COMMAND_SHIFT)
        | (TakePartialScreenshot, KEY_4, COMMAND_SHIFT)
        | (TakePartialScreenshotToClipboard, KEY_4, CLIPBOARD)
        | (StartCaptureMode, KEY_5, COMMAND_SHIFT)
        | (StopScreenRecording, KEY_ESCAPE, COMMAND_CONTROL) => Some(action),
        _ => None,
    }
}

struct SessionDelegate {
    owner: Weak<SessionServicesRuntime>,
    legacy: DBusAcceleratorDelegate,
}
impl AcceleratorDelegate for SessionDelegate {
    fn invoke(&self, action: Action) {
        use Action::*;
        let Some(owner) = self.owner.upgrade().filter(|owner| !owner.stopped.get()) else {
            return;
        };
        // The public Accelerator.perform entry point cannot create a trusted
        // screenshot action. Never forward capture to a well-known bus name.
        if action.is_screenshot() {
            return;
        }
        if action == ToggleAppList {
            owner.toggle_selected_launcher();
            return;
        }
        let media: Option<fn(&MprisPlayer)> = match action {
            MediaPlayPause => Some(MprisPlayer::play_pause),
            MediaPause => Some(MprisPlayer::pause),
            MediaPrevious => Some(MprisPlayer::previous),
            MediaNext => Some(MprisPlayer::next),
            MediaStop => Some(MprisPlayer::stop),
            _ => None,
        };
        if let Some(media) = media
            && let Some(player) = owner
                .mpris
                .borrow()
                .as_ref()
                .and_then(|manager| manager.current())
        {
            media(&player);
            return;
        }
        if let Some(call) = DelegateCall::for_action(action)
            && let Some(bus) = owner.bus.clone()
        {
            // Source one-way dispatch, but never block the input/render loop
            // on session-bus transport/broker readiness.
            bus.clone()
                .native()
                .executor()
                .spawn(
                    async move {
                        let _ = call.send(&bus).await;
                    },
                    "lawn-session-shortcut",
                )
                .detach();
        }
    }
    fn invoke_key(&self, action: Action, key: Accelerator) {
        if !action.is_screenshot() {
            self.invoke(action);
            return;
        }
        let Some(owner) = self
            .owner
            .upgrade()
            .filter(|owner| owner.launch.admitted() && !owner.login && !owner.stopped.get())
        else {
            return;
        };
        let Some(action) = trusted_screenshot_action(action, key) else {
            return;
        };
        if let Some(screenshot) = owner.screenshot.borrow().clone() {
            screenshot(action);
        }
    }
    fn run_command(&self, command: &str) {
        if self
            .owner
            .upgrade()
            .is_some_and(|owner| !owner.stopped.get())
        {
            self.legacy.run_command(command);
        }
    }
}

pub struct SessionServicesRuntime {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    bindir: PathBuf,
    native: bool,
    login: bool,
    launch: Rc<LaunchContext>,
    launcher: Rc<ApplicationLauncher>,
    external: Rc<ExternalShell>,
    launcher_request: RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    global_menu: RefCell<Option<Rc<GlobalMenuRuntime>>>,
    passive_shell: RefCell<Option<Rc<PassiveShellSession>>>,
    #[cfg(feature = "unified-shell-candidate")]
    candidate_geometry_source:
        RefCell<Option<Weak<crate::ipc::display_config_service::DisplayConfigService>>>,
    #[cfg(feature = "unified-shell-candidate")]
    pending_unified_shell: RefCell<Option<Rc<PendingUnifiedShell>>>,
    mpris: RefCell<Option<Rc<MprisManager>>>,
    screenshot: RefCell<Option<Rc<dyn Fn(Action)>>>,
    applications: RefCell<Option<Rc<ApplicationsService>>>,
    debug: RefCell<Option<Rc<WindowDebugService>>>,
    input_method: RefCell<Option<Rc<InputMethodSettings>>>,
    saver: RefCell<Weak<ScreenSaverService>>,
    bound: Cell<bool>,
    started: Cell<bool>,
    stopped: Cell<bool>,
}
impl SessionServicesRuntime {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        bindir: &Path,
        native: bool,
        login: bool,
    ) -> Rc<Self> {
        let launch = Rc::new(LaunchContext::default());
        let token = Rc::downgrade(&launch);
        let env = Rc::downgrade(&launch);
        let launcher = Rc::new(ApplicationLauncher::with_session_environment(
            ev,
            Some(Rc::new(move || {
                token.upgrade().map_or_else(String::new, |s| s.token())
            })),
            Rc::new(move |token| env.upgrade()?.environment(token)),
        ));
        // Real native sessions reuse the existing AppRuntime. Explicit
        // no-DRM diagnostics never ask a parent's AppRuntime to launch apps.
        if native
            && !login
            && let Some(bus) = bus.clone()
        {
            launcher.attach(bus);
        }
        Rc::new(Self {
            ev: ev.clone(),
            bus,
            bindir: bindir.into(),
            native,
            login,
            launch,
            launcher,
            external: Rc::new(ExternalShell::default()),
            launcher_request: RefCell::new(Some(Default::default())),
            global_menu: Default::default(),
            passive_shell: Default::default(),
            #[cfg(feature = "unified-shell-candidate")]
            candidate_geometry_source: Default::default(),
            #[cfg(feature = "unified-shell-candidate")]
            pending_unified_shell: Default::default(),
            mpris: Default::default(),
            screenshot: Default::default(),
            applications: Default::default(),
            debug: Default::default(),
            input_method: Default::default(),
            saver: Default::default(),
            bound: false.into(),
            started: false.into(),
            stopped: false.into(),
        })
    }
    pub fn set_native_screenshot_action(&self, action: Option<Rc<dyn Fn(Action)>>) {
        if self.native && !self.login && !self.stopped.get() {
            self.screenshot.replace(action);
        }
    }
    pub fn accelerator_delegate(self: &Rc<Self>) -> Rc<dyn AcceleratorDelegate> {
        let bus = self.bus.clone();
        let weak = Rc::downgrade(self);
        let mut legacy = DBusAcceleratorDelegate::with_connection(move || bus.clone());
        legacy.launch_command =
            Some(Rc::new(move |command| {
                let Some(owner) = weak.upgrade().filter(|owner| {
                    owner.launch.admitted() && !owner.login && !owner.stopped.get()
                }) else {
                    return;
                };
                // Shortcut callbacks may still hold the mutable surface tree.
                // Defer until it can mint the real trusted activation token.
                let weak = Rc::downgrade(&owner);
                owner.ev.post(move |_| {
                    if let Some(owner) = weak.upgrade().filter(|owner| {
                        owner.launch.admitted() && !owner.login && !owner.stopped.get()
                    }) {
                        owner.launcher.launch_command(&command, "", "", |started| {
                            if !started {
                                warn("Application launch failed or was not confirmed");
                            }
                        });
                    }
                });
            }));
        Rc::new(SessionDelegate {
            owner: Rc::downgrade(self),
            legacy,
        })
    }
    /// Super uses the same preference and D-Bus routing as the Dock. Only an
    /// active native user session may initiate this ordinary (unprivileged)
    /// window; neither the input thread nor the renderer waits for D-Bus.
    fn toggle_selected_launcher(&self) {
        use lawn_launcher_selection::{self as prefs, bus::Dispatch};
        use std::sync::{Arc, atomic::Ordering};
        if !self.native || self.login || self.stopped.get() {
            return;
        }
        let Some(session) = self
            .launch
            .session
            .borrow()
            .upgrade()
            .filter(|s| s.allows_supervised_shell() && self.launch.admitted())
        else {
            return;
        };
        let (Some(bus), Some(lifetime)) =
            (self.bus.clone(), self.launcher_request.borrow().clone())
        else {
            return;
        };
        if lifetime.swap(true, Ordering::AcqRel) {
            return;
        }
        let gate = session.launcher_epoch_guard();
        let live = Arc::downgrade(&lifetime);
        bus.clone()
            .native()
            .executor()
            .spawn(
                async move {
                    let allowed = || live.strong_count() != 0 && gate();
                    let outcome: Result<(), String> = async {
                        if !allowed() {
                            return Ok(());
                        }
                        let selected = prefs::read().map_err(|e| e.to_string())?;
                        match prefs::bus::toggle(bus.native(), selected, &allowed)
                            .await
                            .map_err(|e| e.to_string())?
                        {
                            Dispatch::Sent => Ok(()),
                            Dispatch::UninstalledDefault => {
                                // Transitional only: never auto-start Cutefish or turn an
                                // explicit selection, timeout or broken provider into a
                                // second UI. Address only an already registered owner.
                                let daemon = bus.proxy(
                                    "org.freedesktop.DBus",
                                    "/org/freedesktop/DBus",
                                    "org.freedesktop.DBus",
                                );
                                let unique = daemon
                                    .call::<_, String>("GetNameOwner", &("org.cutefish.Launchpad",))
                                    .await
                                    .map_err(|e| e.to_string())?;
                                if !allowed() {
                                    return Ok(());
                                }
                                if !unique.starts_with(':') {
                                    return Err("invalid legacy launcher owner".into());
                                }
                                bus.proxy(&unique, "/Launchpad", "org.cutefish.Launchpad")
                                    .call::<_, ()>("toggle", &())
                                    .await
                                    .map_err(|e| e.to_string())
                            }
                        }
                    }
                    .await;
                    if let Some(done) = live.upgrade() {
                        done.store(false, Ordering::Release);
                    }
                    if let Err(error) = outcome
                        && allowed()
                    {
                        warn(&format!("Selected Lawn launcher unavailable: {error}"));
                    }
                },
                "lawn-selected-launcher",
            )
            .detach();
    }
    /// Register source services against the already-existing owner graph.
    /// None of these registrations advertises UI which cannot be shown.
    pub fn bind(
        self: &Rc<Self>,
        wayland: &WaylandInitialization,
        windows: &Rc<WindowManager>,
        session: &Rc<SessionController>,
        tree: &SurfaceDispatcher,
        screensaver: &Rc<ScreenSaverService>,
    ) -> io::Result<()> {
        if self.stopped.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.bound.replace(true) {
            return Ok(());
        }
        self.launch.session.replace(Rc::downgrade(session));
        self.launch
            .activation
            .replace(Some((tree.clone(), wayland.core.xdg_activation.clone())));
        let allow = {
            let weak = Rc::downgrade(session);
            Rc::new(move || {
                weak.upgrade()
                    .is_some_and(|s| !s.is_blocked() && !s.is_sleeping())
            }) as Rc<dyn Fn() -> bool>
        };

        if !self.login {
            let manager = Rc::downgrade(windows);
            let dispatcher = tree.clone();
            let ending = Rc::new(move |ending| {
                let manager = manager.clone();
                dispatcher.mutate_when_idle(move |tree| {
                    if let Some(manager) = manager.upgrade() {
                        manager.dock_layout().set_session_ending(tree, ending);
                    }
                });
            });
            let quit = QuitAll::new(windows, None);
            let applications = ApplicationsService::new(
                &self.ev,
                quit,
                tree.clone(),
                Some(ending),
                self.bus.clone(),
            );
            applications.set_admission(Some(allow.clone()));
            if self.bus.is_some() && !applications.register_service() {
                warn("Applications service unavailable");
            }
            self.applications.replace(Some(applications));

            let debug = WindowDebugService::new(&self.ev, windows.clone(), self.bus.clone());
            debug.set_read_only(true);
            debug.set_window_read_admission(Some(allow));
            if self.native {
                let server = Rc::downgrade(&wayland.server);
                let gate = wayland.restricted.privileged.gate();
                let session = Rc::downgrade(session);
                debug.set_supervised_layers(Rc::new(move || {
                    let Some((server, session)) = server.upgrade().zip(session.upgrade()) else {
                        return Default::default();
                    };
                    server
                        .with_state(|state| state.supervised_layer_windows(&gate, &session))
                        .unwrap_or_default()
                }));
            }
            debug.set_memory_stats(Some(Rc::new(process_memory_stats)));
            if self.bus.is_some() && !debug.register_service() {
                warn("Window diagnostics service unavailable");
            }
            self.debug.replace(Some(debug));
        }

        if let (Some(settings), Some(bus)) = (
            wayland.restricted.input_method.configurable_settings(),
            self.bus.clone(),
        ) {
            if settings.register_with_bus(&self.ev, bus) {
                self.input_method.replace(Some(settings.clone()));
            }
        }
        if self.native && !self.login {
            self.external.set_supervised_connections(
                wayland.restricted.privileged.supervised_shell_connections(),
            );
            if let Ok(Some(owner)) = wayland
                .server
                .with_state(|state| state.install_passive_shell_session(session))
            {
                self.passive_shell.replace(Some(owner));
            }
            match GlobalMenuRuntime::register(
                &wayland.server,
                &self.ev,
                windows,
                session,
                wayland.restricted.privileged.gate(),
                self.bus.clone(),
            ) {
                Ok(runtime) => {
                    self.global_menu.replace(Some(runtime));
                }
                Err(error) => warn(&format!(
                    "External Panel global-menu bridge unavailable: {error}"
                )),
            }
            // The native Wayland and ScreenSaver protocol owners share
            // exactly one counter. Existing IdleInhibitionPolicy ignores
            // it while locked; every cookie releases on shutdown.
            let acquire = Rc::downgrade(&wayland.core.idle_inhibition);
            let release = acquire.clone();
            screensaver.set_inhibition(
                Some(Rc::new(move || {
                    if let Some(i) = acquire.upgrade() {
                        i.acquire();
                    }
                })),
                Some(Rc::new(move || {
                    if let Some(i) = release.upgrade() {
                        i.release();
                    }
                })),
            );
            self.saver.replace(Rc::downgrade(screensaver));
        }
        Ok(())
    }

    /// Actual native frame and scheduler counters, not estimated watts.
    /// Every head's live driver supplies the same source stats line.
    pub fn set_native_output_stats(&self, outputs: &Rc<NativeInitialOutputs>) {
        let Some(debug) = self.debug.borrow().clone() else {
            return;
        };
        let outputs = Rc::downgrade(outputs);
        debug.set_output_stats(Some(Rc::new(move || {
            let Some(outputs) = outputs.upgrade() else {
                return vec![];
            };
            outputs
                .heads()
                .into_iter()
                .filter_map(|head| {
                    let model = head.output.binding.model();
                    head.output
                        .runtime
                        .inspect(|driver| driver.stats_line(&model.name))
                        .ok()
                })
                .collect()
        })));
    }

    /// Source window diagnostics: retain no renderer owner and report the
    /// actual backdrop estimates alongside the process diagnostics.
    pub fn set_native_render_memory_stats(
        &self,
        renderer: &Rc<RefCell<crate::render::egl_renderer::EglRenderer>>,
    ) {
        let Some(debug) = self.debug.borrow().clone() else {
            return;
        };
        let renderer = Rc::downgrade(renderer);
        debug.set_memory_stats(Some(Rc::new(move || {
            let mut lines = process_memory_stats();
            if let Some(renderer) = renderer.upgrade()
                && let Ok(renderer) = renderer.try_borrow()
            {
                let stats = renderer.backdrop_memory_stats();
                lines.push(format!(
                    "backdrop owned estimate bytes: scratch={} mask={} kept={} opaque={}",
                    stats.scratch_bytes, stats.mask_bytes, stats.kept_bytes, stats.opaque_bytes,
                ));
                lines.push(format!(
                    "backdrop scratch cap: bytes={} last_frame_bytes={} protected_overage_bytes={} last_frame_evicted_sets={} last_frame_evicted_bytes={} total_evicted_sets={} total_evicted_bytes={}",
                    stats.scratch_cap_bytes, stats.frame_scratch_bytes, stats.frame_protected_overage_bytes,
                    stats.frame_cap_evictions, stats.frame_cap_evicted_bytes, stats.cap_evictions, stats.cap_evicted_bytes,
                ));
            }
            lines
        })));
    }

    pub(crate) fn attach_shell_geometry(
        &self,
        service: &Rc<crate::ipc::display_config_service::DisplayConfigService>,
    ) {
        if !self.stopped.get()
            && self.native
            && !self.login
            && let Some(owner) = self.passive_shell.borrow().as_ref()
        {
            owner.attach_geometry_service(service);
            #[cfg(feature = "unified-shell-candidate")]
            if self.candidate_geometry_source.borrow().is_none() {
                self.candidate_geometry_source
                    .replace(Some(Rc::downgrade(service)));
            }
        }
    }

    pub fn start_after_listen(
        &self,
        socket: String,
        x11: Option<(String, PathBuf)>,
    ) -> io::Result<()> {
        if self.stopped.get() || !self.bound.get() || socket.is_empty() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.started.get() {
            return Ok(());
        }
        if self.native && !self.login {
            // The supervisor gives only verified installed components their
            // own narrow private Wayland endpoints, never parent X11 state.
            // Absent packages and user-owned ordinary clients remain normal.
            // Change the owner-selected mode only together with the complete
            // native GPUI/role route; installing lawn-shell is not a switch.
            let environment =
                session_environment(child_environment(), OsStr::new(&socket), None, "");
            #[cfg(not(feature = "unified-shell-candidate"))]
            {
                self.external.plan_start_mode(
                    ShellLaunchMode::Separate,
                    &self.ev,
                    &self.bindir,
                    environment,
                )?;
                self.external
                    .log_separate_startup(&self.bindir, self.passive_shell.borrow().as_ref());
            }
            #[cfg(feature = "unified-shell-candidate")]
            {
                // One candidate plan, never a parallel or fallback separate
                // shell. The actual native owner may still be Locked here;
                // defer until the same original registration is genuinely
                // active without delaying the compositor listener.
                let original = self
                    .passive_shell
                    .borrow()
                    .clone()
                    .zip(self.launch.session.borrow().upgrade())
                    .zip(
                        self.candidate_geometry_source
                            .borrow()
                            .as_ref()
                            .and_then(Weak::upgrade),
                    );
                let result = original
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))
                    .and_then(|((owner, session), service)| {
                        PendingUnifiedShell::install(
                            &self.ev,
                            &self.external,
                            &owner,
                            &session,
                            &service,
                            &self.bindir,
                            environment,
                        )
                    });
                match result {
                    Ok(pending) => {
                        self.pending_unified_shell.replace(Some(pending));
                    }
                    Err(error) => warn(&format!(
                        "Unified candidate unavailable: {error}; no separate shell selected"
                    )),
                }
            }
            if self.bus.is_some() {
                self.mpris
                    .replace(Some(MprisManager::new(&self.ev, self.bus.clone())));
            }
        }
        self.launch.socket.replace(Some(socket));
        self.launch.x11.replace(x11);
        self.started.set(true);
        Ok(())
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        #[cfg(feature = "unified-shell-candidate")]
        if let Some(pending) = self.pending_unified_shell.take() {
            pending.cancel();
        }
        self.launcher_request.take();
        self.launch.socket.take();
        self.launch.x11.take();
        self.launch.activation.take();
        self.launcher.shutdown();
        if let Some(menu) = self.global_menu.take() {
            menu.shutdown();
        }
        if let Some(owner) = self.passive_shell.take() {
            owner.shutdown();
        }
        self.external.stop();
        self.mpris.take();
        self.screenshot.take();
        self.debug.take();
        self.applications.take();
        if let Some(settings) = self.input_method.take() {
            settings.unregister_service();
        }
        if let Some(saver) = self.saver.borrow().upgrade() {
            saver.clear_inhibition();
        }
    }
}
impl Drop for SessionServicesRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod screenshot_shortcut_tests {
    use super::*;
    use crate::{
        accelerators::{
            configuration::{AcceleratorConfiguration, ConfigResult},
            controller::{AcceleratorController, CommandContext},
            service::AcceleratorService,
        },
        core::main_loop::MainLoop,
        scene::scene::Scene,
        session::session_state::SessionState,
    };
    use xkbcommon::xkb::keysyms::{KEY_3, KEY_5, KEY_Print, KEY_a};

    #[test]
    fn native_action_is_local_key_bound_and_only_print_uses_toolbar_fallback() {
        let main = MainLoop::new().unwrap();
        let runtime =
            SessionServicesRuntime::new(main.event_loop(), None, Path::new("/unused"), true, false);
        let session = SessionController::new(None, None, SessionState::Active);
        runtime
            .launch
            .socket
            .replace(Some("isolated-fixture".into()));
        runtime.launch.session.replace(Rc::downgrade(&session));
        let actions = Rc::new(RefCell::new(Vec::new()));
        runtime.set_native_screenshot_action(Some(Rc::new({
            let actions = actions.clone();
            move |action| actions.borrow_mut().push(action)
        })));
        let delegate = runtime.accelerator_delegate();
        delegate.invoke(Action::TakeScreenshot);
        delegate.invoke(Action::StartCaptureMode);
        assert!(actions.borrow().is_empty());

        // The ordinary public Accelerator.perform path and arbitrary user
        // mappings are not trusted. A malicious settings override can create
        // the same action for an ordinary letter, but cannot authorize pixels.
        let temp = lawn_toolkit::base::file::temporary_directory(
            &std::env::temp_dir(),
            "lawn-capture-key-",
        )
        .unwrap();
        let mut config = AcceleratorConfiguration::new(Some(temp.path().join("accelerators.conf")));
        config.initialize();
        let letter = Accelerator::new(KEY_a, 0);
        assert_eq!(
            config.add(Action::TakeScreenshotToClipboard.id(), letter),
            ConfigResult::Success
        );
        let controller = AcceleratorController::new(
            Rc::new(RefCell::new(config)),
            CommandContext {
                session: Some(session.clone()),
                delegate: Some(delegate.clone()),
                ..Default::default()
            },
        );
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let service = AcceleratorService::new(controller.clone(), None, dispatcher.clone());
        assert!(!service.perform(&Action::TakeScreenshotToClipboard.name()));
        assert!(
            dispatcher
                .mutate(|tree| controller.process(tree, letter))
                .unwrap()
        );
        delegate.invoke_key(
            Action::TakeScreenshotToClipboard,
            Accelerator::new(KEY_Print, 0),
        );
        delegate.invoke_key(
            Action::TakeScreenshot,
            Accelerator::at(KEY_Print, 99, SHIFT, KeyState::Released),
        );
        assert!(actions.borrow().is_empty());
        delegate.invoke_key(Action::StartCaptureMode, Accelerator::new(KEY_Print, 0));
        delegate.invoke_key(Action::TakeScreenshot, Accelerator::new(KEY_Print, SHIFT));
        delegate.invoke_key(
            Action::TakePartialScreenshot,
            Accelerator::new(KEY_Print, SHIFT | META),
        );
        delegate.invoke_key(
            Action::StartCaptureMode,
            Accelerator::new(KEY_5, SHIFT | META),
        );
        delegate.invoke_key(
            Action::TakeScreenshotToClipboard,
            Accelerator::new(KEY_3, CONTROL | META | SHIFT),
        );
        assert_eq!(
            *actions.borrow(),
            [
                Action::TakeScreenshot,
                Action::TakeScreenshot,
                Action::TakePartialScreenshot,
                Action::StartCaptureMode,
                Action::TakeScreenshotToClipboard
            ]
        );
        assert!(session.request_lock());
        delegate.invoke_key(Action::TakeScreenshot, Accelerator::new(KEY_Print, SHIFT));
        assert_eq!(actions.borrow().len(), 5);
    }
}
