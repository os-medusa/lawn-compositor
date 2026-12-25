// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Original CompositorShell no-DRM construction order. This owner keeps
//! the ported Wayland, scene and headless clock alive together; unported
//! login/authentication, shell UI and services are not claimed here.
use super::{
    compositor_options::CompositorOptions,
    compositor_shell::{HeadlessDependencies, HeadlessInitialization, init_headless},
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
        input_manager::{DisplayInput, InputManager},
        input_method_settings::InputMethodSettings,
        seat::Seat,
    },
    scene::scene::Scene,
    session::{
        secure_container::SecureContainer, session_controller::SessionController,
        session_state::SessionState, session_teardown::SessionTeardown,
    },
    wm::{
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop, signal::Subscription};
use std::{
    io,
    path::Path,
    rc::{Rc, Weak},
};

/// Installed absolute paths and caller-supplied settings follow the source
/// build/runtime rather than trusting a client-supplied application ID.
pub struct HeadlessShellDependencies<'a> {
    pub options: &'a CompositorOptions,
    pub event_loop: &'a Rc<EventLoop>,
    pub input_method_settings: Rc<InputMethodSettings>,
    pub secure_settings: &'a Path,
    pub compositor_settings: &'a Path,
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
pub struct HeadlessShell {
    pub wayland: WaylandInitialization,
    pub headless: HeadlessInitialization,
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
    _secure_outputs: Subscription,
    pointer_observer_id: ManagerObserverId,
    _pointer_observer: Rc<dyn WindowManagerObserver>,
}
impl HeadlessShell {
    pub fn new(d: HeadlessShellDependencies<'_>) -> io::Result<Self> {
        if !d.options.no_drm
            || d.options.login
            || d.options.demo_enabled()
            || !d.options.shell_control_socket.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Only the ported no-DRM active-session startup is supported by this owner",
            ));
        }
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
        let windows =
            WindowManager::new(compositor.clone(), d.event_loop.clone(), Some(seat.clone()));
        windows.attach_dock_preferences(d.shell_settings.to_owned());
        let session_bus = d.appearance_bus.clone();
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
        let session =
            SessionController::new(Some(secure), Some(teardown.clone()), SessionState::Active);
        let secure_outputs = display.displays_changed.connect({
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
        });
        seat.set_session_gate(Some(session.clone()));
        windows.set_session_gate(Some(session.clone()));
        let sink: Rc<dyn EventSink> = windows.clone();
        windows.overview().set_next(Some(&sink));
        let overview: Rc<dyn EventSink> = windows.overview().clone();
        input.set_event_sink(Some(&overview));
        let interaction = ShellInteractionRuntime::attach(InteractionDependencies {
            event_loop: d.event_loop,
            tree: compositor.clone(),
            manager: &windows,
            input: &input,
            session: &session,
            teardown: &teardown,
            mode: InteractionMode::default(),
            settings: InteractionSettings::new(Some(d.compositor_settings.to_owned())),
            session_bus,
            system_bus: None,
            hooks: InteractionHooks::default(),
        })?;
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
        let headless = init_headless(
            HeadlessDependencies {
                event_loop: d.event_loop,
                scene: &scene,
                compositor: &compositor,
                window_manager: &windows,
                input_manager: &input,
                cursor: &cursor,
                session: &session,
                server: &wayland.server,
                display_manager: &display,
                input_method: Some(&wayland.restricted.input_method),
            },
            d.options.headless_outputs,
            d.instance,
            d.persistent_keys,
        )?;
        Ok(Self {
            wayland,
            headless,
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
            _secure_outputs: secure_outputs,
            pointer_observer_id: observer_id,
            _pointer_observer: observer,
        })
    }
    pub fn listen_and_start(&self) -> io::Result<()> {
        self.wayland.listen_and_start()
    }
    pub fn shutdown(&self) -> io::Result<()> {
        self.input.set_event_sink(None);
        self.windows.overview().set_next(None);
        self.windows.remove_observer(self.pointer_observer_id);
        self.scene.root().set_change_callback(None);
        self.wayland.shutdown()?;
        self.compositor.mutate(|tree| {
            self.interaction.cycle.cancel_cycling(tree);
            self.seat.shutdown(tree);
        })?;
        Ok(())
    }
}
