//! Runtime ownership shared by the virtual and native backends.
//! No backend creates a second scene, seat, window manager or Wayland server.
use super::{
    compositor_options::CompositorOptions,
    shell_desks_runtime::ShellDesksRuntime,
    shell_interaction_runtime::{
        InteractionDependencies, InteractionHooks, InteractionMode, InteractionSettings,
        ShellInteractionRuntime,
    },
    shell_layers::ShellLayers,
    wayland_initialization::{WaylandDependencies, WaylandInitialization},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    cursor::cursor::Cursor,
    decoration::runtime::DecorationRuntime,
    display::display_manager::DisplayManager,
    input::{
        event_sink::EventSink,
        gesture_filter::GestureFilter,
        input_manager::{DisplayInput, InputManager},
        input_method_settings::InputMethodSettings,
        seat::Seat,
    },
    scene::scene::Scene,
    session::{
        secure_container::SecureContainer, session_controller::SessionController,
        session_state::SessionState, session_teardown::SessionTeardown, sleep_lock::SleepLock,
    },
    wm::{
        desks::desk_preferences::DeskPreferences,
        gestures::wm_gesture_handler::{OverviewSwipe, WmGestureHandler},
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    io,
    path::Path,
    rc::{Rc, Weak},
};

/// Installed absolute paths and caller-supplied settings follow the source
/// build/runtime rather than trusting a client-supplied application ID.
#[derive(Clone)]
pub struct RuntimeDependencies<'a> {
    pub options: &'a CompositorOptions,
    pub event_loop: &'a Rc<EventLoop>,
    pub input_method_settings: Rc<InputMethodSettings>,
    pub secure_settings: &'a Path,
    pub compositor_settings: &'a Path,
    pub keyboard_settings: &'a Path,
    pub shell_settings: &'a Path,
    pub appearance_bus: Option<Connection>,
    pub dependency_bindir: &'a Path,
    pub portal_backend: &'a Path,
    pub instance: &'a str,
    pub persistent_keys: &'a [String],
}
struct PointerTargets(Weak<InputManager>);
impl WindowManagerObserver for PointerTargets {
    fn on_pointer_targets_changed(&self, _: &mut SurfaceHierarchy) {
        if let Some(input) = self.0.upgrade() {
            input.synthesize_motion();
        }
    }
}
pub struct SessionRuntime {
    pub wayland: WaylandInitialization,
    pub display: Rc<DisplayManager>,
    pub windows: Rc<WindowManager>,
    pub input: Rc<InputManager>,
    pub seat: Rc<Seat>,
    pub session: Rc<SessionController>,
    pub compositor: SurfaceDispatcher,
    pub cursor: Rc<Cursor>,
    pub scene: Rc<Scene>,
    pub layers: ShellLayers,
    pub decoration: Rc<DecorationRuntime>,
    pub desk_overlays: ShellDesksRuntime,
    pub interaction: Rc<ShellInteractionRuntime>,
    pub teardown: Rc<SessionTeardown>,
    pub wallpaper: Option<Rc<super::wallpaper_runtime::WallpaperRuntime>>,
    pub services: Rc<super::session_services_runtime::SessionServicesRuntime>,
    status_host: Option<wayland_server::backend::GlobalId>,
    panel_appearance:
        Option<Rc<crate::wayland::protocols::panel_appearance::PanelAppearanceRuntime>>,
    auth: RefCell<Option<Rc<crate::auth::runtime::AuthRuntime>>>,
    power_button: RefCell<Option<Rc<crate::session::power_button::PowerButton>>>,
    sleep_lock: RefCell<Option<Rc<SleepLock>>>,
    gesture_handler: Option<Rc<WmGestureHandler>>,
    desk_preferences: RefCell<Option<Rc<DeskPreferences>>>,
    options: CompositorOptions,
    event_loop: Rc<EventLoop>,
    xwayland: RefCell<Option<crate::xwayland::runtime::XWaylandRuntime>>,
    listener_ready: Cell<bool>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    _secure_outputs: Option<Subscription>,
    drag_frames: RefCell<Option<[Subscription; 2]>>,
    pointer_observer_id: ManagerObserverId,
    _pointer_observer: Rc<dyn WindowManagerObserver>,
}
impl SessionRuntime {
    pub(crate) fn validate(d: &RuntimeDependencies<'_>) -> io::Result<()> {
        if (d.options.login && d.options.no_drm)
            || d.options.demo_enabled()
            || !d.options.shell_control_socket.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Login needs the native secure display; demo and trusted shell-control require separate owners",
            ));
        }
        Ok(())
    }
    pub(crate) fn new(d: RuntimeDependencies<'_>) -> io::Result<Self> {
        Self::validate(&d)?;
        let scene = Rc::new(Scene::default());
        let layers = ShellLayers::new(&scene)?;
        let compositor = layers
            .surfaces
            .with(|node| SurfaceDispatcher::with_surface_container(d.event_loop.clone(), node))
            .ok_or(io::ErrorKind::NotConnected)?;
        layers
            .input_method
            .with(|node| compositor.mutate(|tree| tree.set_input_method_container(Some(node))))
            .ok_or(io::ErrorKind::NotConnected)??;
        let seat = Seat::new();
        seat.set_drag_icon_container(Some(layers.drag_icons.clone()));
        seat.set_cursor_container(Some(layers.client_cursors.clone()));
        // DragController owns the return/drop snapshots. Like the source
        // compositor, advance them on the actual output clock, and keep
        // requesting that clock even when a first/rounded animation tick
        // has not yet changed pixels. Ordinary damage gating is not a clock.
        let weak_drag = Rc::downgrade(seat.drag());
        let drag_frame = compositor.frame_started().connect(move |time| {
            if let Some(drag) = weak_drag.upgrade() {
                drag.advance_frame(time);
            }
        });
        let root = scene.root().reference();
        let drag_repaint = seat.drag().repaint_requested.connect(move |_| {
            root.with(|node| node.request_frame());
        });
        let windows =
            WindowManager::new(compositor.clone(), d.event_loop.clone(), Some(seat.clone()));
        windows.attach_dock_preferences(d.shell_settings.to_owned());
        let appearance_bus = d.appearance_bus.clone();
        let session_bus = (!d.options.login)
            .then_some(d.appearance_bus.clone())
            .flatten();
        let decoration = DecorationRuntime::with_settings(
            &windows,
            scene.root().reference(),
            d.event_loop,
            d.secure_settings.to_owned(),
            d.appearance_bus,
            "org.cutefish.Services",
        );
        let desk_overlays =
            ShellDesksRuntime::attach(&windows, &layers.surfaces, &decoration.theme)?;
        compositor
            .mutate(|tree| tree.set_extra_visibility(Some(desk_overlays.visibility_predicate())))?;
        let input = InputManager::new(seat.clone(), compositor.clone(), d.event_loop.clone());
        let display = Rc::new(DisplayManager::default());
        let display_input: Rc<dyn DisplayInput> = display.clone();
        input.set_display_manager(Some(&display_input));
        let cursor = layers
            .cursor
            .with(|node| Cursor::new(&seat, node, d.event_loop, 24))
            .ok_or(io::ErrorKind::NotConnected)?;
        let secure = SecureContainer::with_settings(
            layers.secure.clone(),
            d.event_loop,
            d.secure_settings.to_owned(),
        );
        let teardown = SessionTeardown::new(compositor.clone(), &seat, &windows, Some(&input));
        teardown.set_cursor_reset(Some(Rc::new({
            let cursor = Rc::downgrade(&cursor);
            move || {
                if let Some(cursor) = cursor.upgrade() {
                    cursor.refresh();
                }
            }
        })));
        let session = SessionController::new(
            Some(secure),
            Some(teardown.clone()),
            if d.options.login {
                SessionState::Login
            } else if d.options.recovery {
                SessionState::Locked
            } else {
                SessionState::Active
            },
        );
        // Start closed. Only the actual trusted authentication owner can
        // make locking available or authorize an unlock.
        session.set_lock_available(false);
        let secure_outputs = d.options.no_drm.then(|| {
            display.displays_changed.connect({
                let session = Rc::downgrade(&session);
                let display = Rc::downgrade(&display);
                let compositor = compositor.clone();
                move |_| {
                    if let (Some(session), Some(display)) = (session.upgrade(), display.upgrade()) {
                        let applied = display.applied();
                        compositor.mutate_when_idle(move |tree| {
                            if let Some(applied) = applied {
                                session.set_display_configuration_in_tree(tree, &applied);
                            } else {
                                session.set_outputs_in_tree(tree, vec![]);
                            }
                        });
                    }
                }
            })
        });
        seat.set_session_gate(Some(session.clone()));
        windows.set_session_gate(Some(session.clone()));
        let wallpaper = if d.options.no_drm {
            None
        } else {
            Some(super::wallpaper_runtime::WallpaperRuntime::attach(
                super::wallpaper_runtime::WallpaperDependencies {
                    event_loop: d.event_loop,
                    compositor: compositor.clone(),
                    windows: windows.clone(),
                    display: display.clone(),
                    session: session.clone(),
                    theme: decoration.theme.clone(),
                    appearance_bus,
                    cache_directory: Default::default(),
                    services_settings: d.secure_settings.to_owned(),
                    shell_settings: d.shell_settings.to_owned(),
                    managed_root: Default::default(),
                    location_settings: Default::default(),
                },
            )?)
        };
        let system_bus = (!d.options.no_drm && !d.options.login)
            .then(|| Connection::system().ok())
            .flatten();
        let sink: Rc<dyn EventSink> = windows.clone();
        windows.overview().set_next(Some(&sink));
        let overview: Rc<dyn EventSink> = windows.overview().clone();
        input.set_event_sink(Some(&overview));
        // Use the real native compositor-owned switcher texture; the pinned
        // Toolkit has no current-context GPUI embedded GPU implementation.
        // A weak callback invalidates the existing scene node after icon
        // worker completion. No external shell or alternative WM is started.
        let switcher_view: Option<Rc<dyn crate::wm::window_cycle_controller::WindowCycleView>> =
            (!d.options.no_drm && !d.options.login).then(|| {
                let host =
                    crate::switcher::native_content::NativeSwitcherContent::new(d.event_loop);
                let view = crate::switcher::switcher_view::SwitcherView::new(
                    d.event_loop,
                    layers.switcher.clone(),
                    &windows,
                    Some(decoration.theme.clone()),
                    None,
                    crate::switcher::application_info::ApplicationInfoCache::default(),
                    d.secure_settings.to_owned(),
                    Some(host.clone()),
                );
                let weak = Rc::downgrade(&view);
                host.set_changed(Some(Rc::new(move || {
                    if let Some(view) = weak.upgrade() {
                        view.mark_dirty();
                    }
                })));
                view.preload_after(std::time::Duration::from_secs(1));
                view as Rc<dyn crate::wm::window_cycle_controller::WindowCycleView>
            });
        let services = super::session_services_runtime::SessionServicesRuntime::new(
            d.event_loop,
            session_bus.clone(),
            d.dependency_bindir,
            !d.options.no_drm,
            d.options.login,
        );
        let interaction = ShellInteractionRuntime::attach(InteractionDependencies {
            event_loop: d.event_loop,
            tree: compositor.clone(),
            manager: &windows,
            input: &input,
            session: &session,
            teardown: &teardown,
            mode: InteractionMode {
                login: d.options.login,
                no_drm: d.options.no_drm,
            },
            settings: InteractionSettings::new(
                Some(d.compositor_settings.to_owned()),
                Some(d.keyboard_settings.to_owned()),
            ),
            session_bus,
            system_bus: system_bus.clone(),
            hooks: InteractionHooks {
                switcher_view,
                accelerator_delegate: Some(services.accelerator_delegate()),
                ..InteractionHooks::default()
            },
        })?;
        let gesture_handler = (!d.options.login).then(|| {
            let seat = Rc::downgrade(&seat);
            let manager = Rc::downgrade(&windows);
            let overview: Rc<dyn OverviewSwipe> = windows.overview().clone();
            let handler = WmGestureHandler::new(
                windows.desks(),
                compositor.clone(),
                Some(Rc::new(move || {
                    seat.upgrade().is_none_or(|seat| seat.drag().busy())
                        || manager
                            .upgrade()
                            .is_none_or(|wm| wm.event_handler().is_dragging())
                })),
                Some(&overview),
            );
            let filter: Rc<dyn GestureFilter> = handler.clone();
            input.set_gesture_filter(Some(&filter));
            handler
        });
        // Source CompositorShell::init restores the user's workspaces before
        // publishing Wayland, never in the greeter or a no-DRM test session.
        let desk_preferences = if !d.options.no_drm && !d.options.login {
            Some(compositor.mutate(|tree| {
                DeskPreferences::with_file(tree, windows.desks(), d.compositor_settings)
            })?)
        } else {
            None
        };
        let observer: Rc<dyn WindowManagerObserver> =
            Rc::new(PointerTargets(Rc::downgrade(&input)));
        let observer_id = windows.add_observer(&observer);
        let wayland = WaylandInitialization::new(WaylandDependencies {
            options: d.options,
            event_loop: d.event_loop,
            compositor: &compositor,
            seat: &seat,
            input: &input,
            window_manager: &windows,
            display_manager: &display,
            input_method_popup_layer: layers.input_method.clone(),
            input_method_settings: d.input_method_settings,
            dependency_bindir: d.dependency_bindir,
            portal_backend: d.portal_backend,
            packed_rgb10_shm: false,
        })?;
        interaction.set_security(Some(wayland.security.clone()));
        wayland.core.xdg_activation.observe_session(&session);
        let panel_appearance =
            if !d.options.login {
                wallpaper.as_ref().map(|wallpaper| {
                crate::wayland::protocols::panel_appearance::PanelAppearanceRuntime::register(
                    &wayland.server, wallpaper, &session, wayland.restricted.privileged.gate(),
                )
            }).transpose()?
            } else {
                None
            };
        let status_host = if !d.options.login && !d.options.no_drm {
            let global = crate::wayland::protocols::status_host::create_status_host_global(
                &wayland.server,
                windows.status_items(),
                &session,
                wayland.restricted.privileged.gate(),
            )?;
            if let Some(wallpaper) = &wallpaper {
                if let Some(registry) = wayland
                    .server
                    .with_state(|s| s.status_host_global.clone())?
                {
                    registry.follow_appearance(wallpaper);
                }
            }
            Some(global)
        } else {
            None
        };
        services.bind(
            &wayland,
            &windows,
            &session,
            &compositor,
            &interaction.screen_saver,
        )?;
        Ok(Self {
            wayland,
            display,
            windows,
            input,
            seat,
            session,
            compositor,
            cursor,
            scene,
            layers,
            decoration,
            desk_overlays,
            interaction,
            teardown,
            wallpaper,
            services,
            panel_appearance,
            status_host,
            auth: RefCell::new(None),
            power_button: RefCell::new(None),
            sleep_lock: RefCell::new(None),
            gesture_handler,
            desk_preferences: RefCell::new(desk_preferences),
            options: d.options.clone(),
            event_loop: d.event_loop.clone(),
            xwayland: RefCell::new(None),
            listener_ready: Cell::new(false),
            started: Cell::new(false),
            stopped: Cell::new(false),
            _secure_outputs: secure_outputs,
            drag_frames: RefCell::new(Some([drag_frame, drag_repaint])),
            pointer_observer_id: observer_id,
            _pointer_observer: observer,
        })
    }
    /// Native input must exist before starting a trusted login/lock owner.
    /// An ordinary compositing session without input can still run, but cannot
    /// promise an accessible lock screen. A greeter must fail closed.
    pub(crate) fn attach_native_auth(&self, input_available: bool) -> io::Result<()> {
        if (self.options.login || self.options.recovery) && !input_available {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Secure startup requires a working input backend",
            ));
        }
        let auth = if !input_available {
            super::logging::cf_wayland().log(super::logging::LogLevel::Warning, |l| {
                l.append("Trusted lock owner unavailable: no native input backend");
            });
            None
        } else if self.options.login {
            let ev = self.event_loop.clone();
            Some(crate::auth::runtime::AuthRuntime::attach_login(
                &self.event_loop,
                &self.session,
                self.compositor.clone(),
                &self.seat,
                Rc::new(move || ev.quit(0)),
            )?)
        } else {
            match crate::auth::runtime::AuthRuntime::attach_lock(
                &self.event_loop,
                &self.session,
                self.compositor.clone(),
                &self.seat,
            ) {
                Ok(auth) => Some(auth),
                Err(error) if self.options.recovery => return Err(error),
                Err(error) => {
                    super::logging::cf_wayland().log(super::logging::LogLevel::Warning, |l| {
                        l.append(&format!("Trusted lock owner unavailable: {error}"));
                    });
                    None
                }
            }
        };
        self.auth.replace(auth);
        // Sleep is a native session property, not an auth UI property.
        // Retain its independently observable lifecycle even when ordinary
        // compositor startup explicitly continues without lock support.
        if let Ok(bus) = Connection::system() {
            if self.sleep_lock.borrow().is_none() {
                let monitor = SleepLock::start_native(&self.event_loop, &self.session, bus.clone());
                if monitor.is_none() {
                    super::logging::cf_wayland().log(super::logging::LogLevel::Warning, |l| {
                        l.append("Native sleep notification subscription unavailable");
                    });
                }
                self.sleep_lock.replace(monitor);
            }
            if self.auth.borrow().is_some()
                && self.session.lock_available()
                && !self.options.login
                && self.power_button.borrow().is_none()
            {
                let button = crate::session::power_button::PowerButton::new(
                    &self.event_loop,
                    self.session.clone(),
                    self.input.event_sink(),
                    Some(bus),
                );
                if button.start() {
                    let sink: Rc<dyn EventSink> = button.clone();
                    self.input.set_event_sink(Some(&sink));
                    self.power_button.replace(Some(button));
                }
            }
        } else {
            super::logging::cf_wayland().log(super::logging::LogLevel::Warning, |l| {
                l.append("Cannot follow logind's PrepareForSleep: no system bus");
            });
        }
        Ok(())
    }

    pub(crate) fn set_gesture_warm_up(&self, warm_up: Option<Rc<dyn Fn()>>) {
        if let Some(handler) = &self.gesture_handler {
            handler.set_warm_up(warm_up);
        }
    }

    pub(crate) fn options(&self) -> &CompositorOptions {
        &self.options
    }
    pub(crate) fn listen_and_start(&self) -> io::Result<()> {
        self.listen_and_start_before_children(|| {})
    }

    /// The native owner may finish registering its existing services after
    /// the listener is live, before selecting and posting any Shell child.
    pub(crate) fn listen_and_start_before_children(
        &self,
        before_children: impl FnOnce(),
    ) -> io::Result<()> {
        if self.stopped.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.started.get() {
            return Ok(());
        }
        // The native greeter is compositor-owned and never requires an
        // application socket. Do not expose normal desktop globals or launch
        // application children in the pre-login session.
        if self.options.login {
            self.started.set(true);
            return Ok(());
        }
        if !self.listener_ready.get() {
            self.wayland.listen_and_start()?;
            let xwayland = crate::xwayland::runtime::XWaylandRuntime::start(
                &self.options,
                self.wayland.server.clone(),
                self.windows.clone(),
                self.compositor.clone(),
                self.event_loop.clone(),
                &self.cursor,
                &self.display,
                &self.wayland.restricted.input_method,
            );
            self.xwayland.replace(Some(xwayland));
            before_children();
            self.listener_ready.set(true);
        }
        let x11 = self
            .xwayland
            .borrow()
            .as_ref()
            .and_then(|owner| owner.display());
        self.services
            .start_after_listen(self.wayland.server.socket_name(), x11)?;
        // An unsuccessful preflight must not mark the session as started.
        // Existing listener/registered services survive an explicit owner
        // retry; no second listener or mixed Shell plan is created.
        self.started.set(true);
        Ok(())
    }
    pub(crate) fn shutdown(&self) -> io::Result<()> {
        if self.stopped.replace(true) {
            return Ok(());
        }
        // Disconnect the output clock before Wayland/Seat retire their
        // surfaces and the detached animation snapshots.
        drop(self.drag_frames.take());
        if let Some(global) = &self.status_host {
            if let Ok(Some(registry)) = self
                .wayland
                .server
                .with_state(|s| s.status_host_global.clone())
            {
                registry.shutdown();
            }
            self.wayland
                .server
                .handle()
                .remove_global::<crate::wayland::protocols::ProtocolState>(global.clone());
        }
        if let Some(panel) = &self.panel_appearance {
            panel.shutdown();
        }
        self.services.stop();
        if let Some(xwayland) = self.xwayland.take() {
            xwayland.stop();
        }
        self.input.set_event_sink(None);
        self.power_button.take();
        self.sleep_lock.take();
        self.input.set_gesture_filter(None);
        self.set_gesture_warm_up(None);
        self.desk_preferences.take();
        if let Some(auth) = self.auth.take() {
            auth.shutdown();
        }
        if let Some(wallpaper) = &self.wallpaper {
            wallpaper.shutdown();
        }
        self.windows.overview().set_next(None);
        self.windows.remove_observer(self.pointer_observer_id);
        self.scene.root().set_change_callback(None);
        let wayland_result = self.wayland.shutdown();
        let session_result = self.compositor.mutate(|tree| {
            self.interaction.cycle.cancel_cycling(tree);
            self.seat.shutdown(tree);
        });
        wayland_result.and(session_result)
    }
}

impl Drop for SessionRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
#[path = "session_runtime_desks_tests.rs"]
mod desks_tests;
