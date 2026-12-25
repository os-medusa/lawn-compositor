// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Original CompositorShell no-DRM construction order. This owner keeps
//! the ported Wayland, scene and headless clock alive together; unported
//! login/authentication, shell UI and services are not claimed here.
use super::{
    compositor_options::CompositorOptions,
    compositor_shell::{HeadlessDependencies, HeadlessInitialization, init_headless},
    wayland_initialization::{WaylandDependencies, WaylandInitialization},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    cursor::cursor::Cursor,
    display::display_manager::DisplayManager,
    input::{
        event_sink::EventSink,
        input_manager::{DisplayInput, InputManager},
        input_method_settings::InputMethodSettings,
        seat::Seat,
    },
    scene::{node::Node, scene::Scene},
    session::{session_controller::SessionController, session_state::SessionState},
    wm::{
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::event_loop::EventLoop;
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
        let compositor =
            SurfaceDispatcher::with_surface_container(d.event_loop.clone(), scene.root());
        let seat = Seat::new();
        let windows =
            WindowManager::new(compositor.clone(), d.event_loop.clone(), Some(seat.clone()));
        let input = InputManager::new(seat.clone(), compositor.clone(), d.event_loop.clone());
        let display = Rc::new(DisplayManager::default());
        let display_input: Rc<dyn DisplayInput> = display.clone();
        input.set_display_manager(Some(&display_input));
        let session = SessionController::new(None, None, SessionState::Active);
        seat.set_session_gate(Some(session.clone()));
        windows.set_session_gate(Some(session.clone()));
        let sink: Rc<dyn EventSink> = windows.clone();
        input.set_event_sink(Some(&sink));
        let observer: Rc<dyn WindowManagerObserver> =
            Rc::new(PointerTargets(Rc::downgrade(&input)));
        let observer_id = windows.add_observer(&observer);
        let popup = scene
            .root()
            .add_child(Node::new("input-method-popup"))
            .map_err(|_| io::Error::other("could not create input-method popup layer"))?;
        let cursor = Cursor::new(&seat, scene.root(), d.event_loop, 24);
        let wayland = WaylandInitialization::new(WaylandDependencies {
            options: d.options,
            event_loop: d.event_loop,
            compositor: &compositor,
            seat: &seat,
            input: &input,
            window_manager: &windows,
            display_manager: &display,
            input_method_popup_layer: popup,
            input_method_settings: d.input_method_settings,
            dependency_bindir: d.dependency_bindir,
            portal_backend: d.portal_backend,
            packed_rgb10_shm: false,
        })?;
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
            pointer_observer_id: observer_id,
            _pointer_observer: observer,
        })
    }
    pub fn listen_and_start(&self) -> io::Result<()> {
        self.wayland.listen_and_start()
    }
    pub fn shutdown(&self) -> io::Result<()> {
        self.input.set_event_sink(None);
        self.windows.remove_observer(self.pointer_observer_id);
        self.scene.root().set_change_callback(None);
        self.wayland.shutdown()?;
        self.compositor.mutate(|tree| self.seat.shutdown(tree))?;
        Ok(())
    }
}
