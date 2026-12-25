// SPDX-License-Identifier: BSD-3-Clause
//! Actual non-rendering session owners shared by the compositor. The
//! optional external shell uses narrowly supervised private connections;
//! renderer/UI services are not claimed without their real presenter.
use super::{
    external_shell::ExternalShell,
    logging::{LogLevel, cf_wayland},
    process_environment::{child_environment, session_environment},
    wayland_initialization::WaylandInitialization,
};
use crate::{
    accelerators::{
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
    wayland::protocols::{global_menu::GlobalMenuRuntime, xdg_activation::XdgActivation},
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
    global_menu: RefCell<Option<Rc<GlobalMenuRuntime>>>,
    mpris: RefCell<Option<Rc<MprisManager>>>,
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
            global_menu: Default::default(),
            mpris: Default::default(),
            applications: Default::default(),
            debug: Default::default(),
            input_method: Default::default(),
            saver: Default::default(),
            bound: false.into(),
            started: false.into(),
            stopped: false.into(),
        })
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
    /// Register source services against the already-existing owner graph.
    /// None of these registrations advertises UI which cannot be shown.
    pub fn bind(
        self: &Rc<Self>,
        wayland: &WaylandInitialization,
        windows: &Rc<WindowManager>,
        session: &Rc<SessionController>,
        tree: &SurfaceDispatcher,
        screensaver: &Rc<ScreenSaverService>,
        launch_input_method: bool,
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
            debug.set_memory_stats(Some(Rc::new(|| {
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
            })));
            if self.bus.is_some() && !debug.register_service() {
                warn("Window diagnostics service unavailable");
            }
            self.debug.replace(Some(debug));
        }

        if launch_input_method && let Some(bus) = self.bus.clone() {
            let settings = wayland.restricted.input_method.settings().clone();
            if settings.register_with_bus(&self.ev, bus) {
                self.input_method.replace(Some(settings));
            }
        }
        if self.native && !self.login {
            self.external.set_supervised_connections(
                wayland.restricted.privileged.supervised_shell_connections(),
            );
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

    pub fn start_after_listen(
        &self,
        socket: String,
        x11: Option<(String, PathBuf)>,
    ) -> io::Result<()> {
        if self.stopped.get() || !self.bound.get() || socket.is_empty() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.started.replace(true) {
            return Ok(());
        }
        self.launch.socket.replace(Some(socket.clone()));
        self.launch.x11.replace(x11);
        if self.native && !self.login {
            // The supervisor gives only verified installed components their
            // own narrow private Wayland endpoints, never parent X11 state.
            // Absent packages and user-owned ordinary clients remain normal.
            self.external.plan_start(
                &self.ev,
                &self.bindir,
                session_environment(child_environment(), OsStr::new(&socket), None, ""),
            );
            if self.bus.is_some() {
                self.mpris
                    .replace(Some(MprisManager::new(&self.ev, self.bus.clone())));
            }
        }
        Ok(())
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.launch.socket.take();
        self.launch.x11.take();
        self.launch.activation.take();
        self.launcher.shutdown();
        if let Some(menu) = self.global_menu.take() {
            menu.shutdown();
        }
        self.external.stop();
        self.mpris.take();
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
