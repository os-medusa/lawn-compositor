//! Select the backend explicitly and own its lifetime ahead of the shared
//! active-session scene, seat, WM and Wayland server. Native failure never
//! silently becomes a successful virtual desktop.
use super::{
    capture_runtime::{CaptureDependencies, CaptureRuntime, native_shadow_bounds},
    headless_shell::HeadlessShell,
    idle_inhibition_policy::IdleInhibitionPolicy,
    logging::{LogLevel, cf_drm},
    native_session_runtime::{NativeBackendSession, NativeBackendSessionDependencies},
    scene_sync::SceneSync,
    session_runtime::{RuntimeDependencies, SessionRuntime},
};
use crate::{
    backend::drm::{
        native_backend_device::managed_color_allowed, native_backend_startup::NativeBackendStartup,
        scene_output_host::SceneDrawCallbacks,
    },
    display::{
        display_types::ConfigurationResult, native_display_controller::NativeDisplayController,
        native_exact_configuration::NativeColorPowerPolicy,
        native_output_publisher::NativePublisherContext,
    },
    render::color_transform::ColorTransform,
    shell::screenshot::native_runtime::NativeScreenshotRuntime,
    wayland::protocols::{ProtocolState, display_instance::create_display_instance_global},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    ops::Deref,
    path::{Path, PathBuf},
    rc::Rc,
};

pub struct RuntimeBuilder<'a> {
    dependencies: RuntimeDependencies<'a>,
}
impl<'a> RuntimeBuilder<'a> {
    pub fn new(dependencies: RuntimeDependencies<'a>) -> Self {
        Self { dependencies }
    }
    pub fn build(self) -> io::Result<Runtime> {
        let d = self.dependencies;
        d.options.validate_renderer()?;
        SessionRuntime::validate(&d)?;
        if d.options.no_drm {
            HeadlessShell::new(d).map(Runtime::Headless)
        } else {
            NativeShell::new(d).map(Runtime::Native)
        }
    }
}
pub enum Runtime {
    Headless(HeadlessShell),
    Native(NativeShell),
}
impl Deref for Runtime {
    type Target = SessionRuntime;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Headless(runtime) => &runtime.common,
            Self::Native(runtime) => &runtime.common,
        }
    }
}
impl Runtime {
    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Headless(runtime) if runtime.headless.backend.has_render_hook() => {
                "experimental Vulkan offscreen, no DRM"
            }
            Self::Headless(_) => "no DRM",
            Self::Native(runtime) if runtime.controller.backend.backend.renderer.is_vulkan() => {
                "experimental native DRM Vulkan"
            }
            Self::Native(_) => "native DRM",
        }
    }
    pub fn listen_and_start(&self) -> io::Result<()> {
        match self {
            Self::Headless(runtime) => runtime.listen_and_start(),
            Self::Native(runtime) => runtime.listen_and_start(),
        }
    }
    pub fn shutdown(&self) -> io::Result<()> {
        match self {
            Self::Headless(runtime) => runtime.shutdown(),
            Self::Native(runtime) => runtime.shutdown(),
        }
    }
}

/// Native owners precede the common runtime in destruction order: dependent
/// capture, output bindings, controller and libseat/DRM resources retire while
/// their scene and Wayland state still exist.
pub struct NativeShell {
    display_instance: Option<wayland_server::backend::GlobalId>,
    screenshot: Option<Rc<NativeScreenshotRuntime>>,
    pub controller: Rc<NativeDisplayController>,
    pub capture: Rc<CaptureRuntime>,
    common: SessionRuntime,
    _idle_policy: Rc<IdleInhibitionPolicy>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    service_bus: RefCell<Option<lawn_toolkit::base::dbus::Connection>>,
}
impl Deref for NativeShell {
    type Target = SessionRuntime;
    fn deref(&self) -> &Self::Target {
        &self.common
    }
}
impl NativeShell {
    pub fn new(d: RuntimeDependencies<'_>) -> io::Result<Self> {
        d.options.validate_renderer()?;
        if d.options.no_drm {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native backend cannot be selected with --no-drm",
            ));
        }
        SessionRuntime::validate(&d)?;
        let common = SessionRuntime::new(d.clone())?;
        let hdr_environment = std::env::var_os("CUTEFISH_EXPERIMENTAL_HDR");
        // EGL preserves the source default managed-color probe. Vulkan is
        // currently explicitly SDR; only an affirmative experimental HDR
        // request rejects it, not the ordinary unset environment.
        let hdr_requested =
            if d.options.renderer == super::compositor_options::RendererBackend::Vulkan {
                hdr_environment.as_deref() == Some(std::ffi::OsStr::new("1"))
            } else {
                managed_color_allowed(hdr_environment.as_deref())
            };
        let backend = NativeBackendStartup::open_libseat_with_renderer(
            Some(Path::new(&d.options.drm_device)),
            hdr_requested,
            d.event_loop,
            d.options.renderer,
        )?;
        if let Some(renderer) = backend.renderer.egl() {
            renderer
                .borrow_mut()
                .set_backdrop_scratch_cache_cap(d.options.backdrop_scratch_cache_cap_bytes);
            common.services.set_native_render_memory_stats(&renderer);
        }
        // A native package must actually resolve its installed source artwork.
        // This happens after real seat/device acquisition, but before initial
        // layout, named listener or readiness are published.
        crate::shell::shell_data::validate_packaged_native_assets()?;
        // Reuse the actual protocol capture owner and callback factory. No
        // privileged control grant is fabricated for the unported shell channel.
        let capture = CaptureRuntime::register(CaptureDependencies {
            server: &common.wayland.server,
            restricted: &common.wayland.restricted,
            event_loop: d.event_loop,
            compositor: common.compositor.clone(),
            scene: common.scene.clone(),
            layers: &common.layers,
            session: common.session.clone(),
            teardown: common.teardown.clone(),
            seat: common.seat.clone(),
            windows: common.windows.clone(),
            cursor: Some(common.cursor.clone()),
            control_grants: None,
            shadow_bounds: Some(native_shadow_bounds(&common.decoration.shadows)),
            effects_visible: Some(common.desk_overlays.effects_visible_predicate()),
        })?;
        capture.observe_native_seat(&backend.session);
        let scene_sync = SceneSync::new(
            common.compositor.clone(),
            &common.wayland.server,
            d.event_loop,
        );
        scene_sync.set_input_method(Some(&common.wayland.restricted.input_method));
        let idle_policy = IdleInhibitionPolicy::new(&common.session);
        let inhibition = common.wayland.server.with_state(|s| s.idle_inhibition())?;
        idle_policy.set_inhibition(inhibition.as_ref());
        common.cursor.set_held(true);
        let dependencies = NativeBackendSessionDependencies {
            session: common.session.clone(),
            manager: common.display.clone(),
            compositor: common.compositor.clone(),
            scene: common.scene.clone(),
            window_manager: common.windows.clone(),
            input: common.input.clone(),
            cursor: common.cursor.clone(),
            event_loop: d.event_loop.clone(),
            scene_sync: Some(scene_sync.clone()),
        };
        let native_vulkan = backend.renderer.is_vulkan();
        let backend = Rc::new(if native_vulkan {
            #[cfg(feature = "vulkan")]
            {
                NativeBackendSession::bind_vulkan_with_capture(
                    backend,
                    dependencies,
                    d.instance,
                    d.persistent_keys,
                    ColorTransform::default(),
                    &capture,
                    |_| SceneDrawCallbacks::default(),
                )?
            }
            #[cfg(not(feature = "vulkan"))]
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Vulkan renderer not compiled",
                ));
            }
        } else {
            NativeBackendSession::bind_with_capture(
                backend,
                dependencies,
                d.instance,
                d.persistent_keys,
                hdr_requested,
                ColorTransform::default(),
                &capture,
                |_| SceneDrawCallbacks::default(),
            )?
        });
        let native = Rc::downgrade(&backend.runtime);
        common.set_gesture_warm_up(Some(Rc::new(move || {
            if let Some(runtime) = native.upgrade() {
                runtime.warm_up_gesture_outputs();
            }
        })));
        common.windows.desks().set_tree_screenshotter(Some(
            capture.desk_screenshotter(&backend.runtime.outputs, &common.desk_overlays)?,
        ));
        common.attach_native_auth(backend.runtime.has_native_input())?;
        common
            .services
            .set_native_output_stats(&backend.runtime.outputs);
        let controller = NativeDisplayController::new(
            backend.clone(),
            common.session.clone(),
            NativePublisherContext {
                outputs: backend.runtime.outputs.clone(),
                manager: common.display.clone(),
                // NativeDisplayController replaces this initial policy with
                // its capability-gated (including managed color) policy.
                policy: Rc::new(RefCell::new(NativeColorPowerPolicy::default())),
                compositor: common.compositor.clone(),
                scene: common.scene.clone(),
                input: common.input.clone(),
                windows: common.windows.clone(),
                cursor: common.cursor.clone(),
                scene_sync,
                event_loop: d.event_loop.clone(),
                server: common.wayland.server.clone(),
            },
            common.layers.startup_cover.clone(),
            PathBuf::new(),
            d.options.login,
        )?;
        controller
            .publisher
            .set_vrr_selection(d.options.vrr_outputs.clone());
        let wallpaper = common.wallpaper.as_ref().map(Rc::downgrade);
        controller.publisher.attach_rotation_transition(
            &capture,
            &common.session,
            &common.desk_overlays,
            Rc::new(move || {
                wallpaper
                    .as_ref()
                    .and_then(|wallpaper| wallpaper.upgrade())
                    .is_none_or(|owner| owner.wallpaper.is_ready())
            }),
        )?;
        let screenshot = (!d.options.login).then(|| {
            let owner = NativeScreenshotRuntime::from_display(
                capture.clone(),
                d.event_loop,
                &common.display,
                common.seat.selection(),
                d.shell_settings.to_owned(),
                d.appearance_bus.clone(),
            );
            let weak = Rc::downgrade(&owner);
            common
                .services
                .set_native_screenshot_action(Some(Rc::new(move |action| {
                    if let Some(owner) = weak.upgrade() {
                        owner.shortcut(action);
                    }
                })));
            owner
        });
        // This is the same common server and display manager supplied to
        // the actual native controller above. Register before listening;
        // no independent identity source, protected login or headless path.
        let display_instance = if d.options.login {
            None
        } else {
            common.display.hardware().and_then(|hardware| {
                create_display_instance_global(
                    &common.wayland.server.handle(),
                    &hardware.compositor_instance_id,
                    &hardware.seat_id,
                )
            })
        };
        Ok(Self {
            display_instance,
            screenshot,
            controller,
            capture,
            common,
            _idle_policy: idle_policy,
            started: Cell::new(false),
            stopped: Cell::new(false),
            service_bus: RefCell::new(if d.options.login {
                None
            } else {
                d.appearance_bus
            }),
        })
    }
    pub fn listen_and_start(&self) -> io::Result<()> {
        if self.stopped.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.started.get() {
            return Ok(());
        }
        // This controller deliberately posts its local TEST_ONLY and Commit
        // callbacks to the event loop. Do not open a socket or report ready
        // while an initial layout is still pending, failed or unpublished.
        let completed = Rc::new(RefCell::new(BTreeMap::new()));
        let finished = self.controller.controller.operation_finished.connect({
            let completed = completed.clone();
            move |(token, result)| {
                completed.borrow_mut().insert(token.clone(), result.clone());
            }
        });
        if let Some(token) = self.controller.start_initial()? {
            await_local_initial(
                || completed.borrow_mut().remove(&token),
                || self.controller.backend.backend.event_loop().dispatch(),
            )?;
        }
        drop(finished);
        // A zero-head session is legitimate (hotplug can subsequently recover
        // it), but a rejected configuration with real heads is not.
        if let Some(error) = self.controller.publisher.take_error()
            && error.kind() != io::ErrorKind::WouldBlock
        {
            return Err(error);
        }
        self.controller.publisher.publish()?;
        if self.common.options().login && self.controller.backend.runtime.outputs.heads().is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Native login requires a configured display",
            ));
        }
        // Explicit native Vulkan must qualify an actual lit KMS output,
        // not merely enumerate a physical device or submit an offscreen frame.
        if self.controller.backend.backend.renderer.is_vulkan() {
            let heads = self.controller.backend.runtime.outputs.heads();
            if let Some(error) = self
                .controller
                .backend
                .backend
                .renderer
                .fatal_error()
                .or_else(|| {
                    heads
                        .iter()
                        .find_map(|head| head.output.runtime.fatal_renderer_error())
                })
            {
                return Err(io::Error::other(format!(
                    "Native Vulkan readiness failed: {error}"
                )));
            }
            if !self.controller.backend.backend.session.is_active()
                || self.controller.backend.runtime.is_stopped()
                || !self.common.session.seat_active()
                || !heads.iter().any(|head| {
                    head.output
                        .runtime
                        .inspect(|driver| driver.configured_composited_output())
                        .unwrap_or(false)
                })
            {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "Native Vulkan requires a successfully configured lit output",
                ));
            }
        }
        self.common.cursor.set_held(false);
        self.common
            .listen_and_start_before_children(|| self.register_native_services())?;
        self.started.set(true);
        Ok(())
    }

    fn register_native_services(&self) {
        if let Some(screenshot) = &self.screenshot
            && !screenshot.start(self.service_bus.borrow().clone())
        {
            cf_drm().log(LogLevel::Warning, |log| {
                log.append("Screenshot D-Bus service unavailable; native shortcuts remain local");
            });
        }
        if !self.common.options().display_config_service.is_empty()
            && let Some(connection) = self.service_bus.take()
        {
            if !self
                .controller
                .register_service(connection, &self.common.options().display_config_service)
            {
                cf_drm().log(LogLevel::Warning, |log| {
                    log.append("Display configuration D-Bus service unavailable");
                });
            } else if !self.common.options().login {
                self.common
                    .services
                    .attach_shell_geometry(&self.controller.service);
            }
        }
    }
    pub fn shutdown(&self) -> io::Result<()> {
        if self.stopped.replace(true) {
            return Ok(());
        }
        if let Some(screenshot) = &self.screenshot {
            self.common.services.set_native_screenshot_action(None);
            screenshot.shutdown();
        }
        // Stop capture and native output work before destroying Wayland state.
        let detach = self.controller.backend.runtime.attach_capture_owner(None);
        self.capture.shutdown();
        if let Some(wallpaper) = &self.common.wallpaper {
            wallpaper.shutdown();
        }
        self.controller.backend.runtime.stop();
        self.controller.backend.backend.renderer.retire();
        detach.and(self.common.shutdown())
    }
}
impl Drop for NativeShell {
    fn drop(&mut self) {
        let _ = self.shutdown();
        // The normal shutdown has already closed the client connections.
        // Retire the immutable observation with this native owner, not
        // on output, seat activity or lock-state changes.
        if let Some(global) = self.display_instance.take() {
            let server = &self.common.wayland.server;
            let handle = server.handle();
            if server.tracked_client_count() == 0 {
                handle.remove_global::<ProtocolState>(global);
            } else {
                // Unsuccessful shutdown: withdraw the advertisement, but
                // avoid invalidating an in-flight bind. Server destruction
                // reclaims the inert data.
                handle.disable_global::<ProtocolState>(global);
            }
        }
    }
}

/// The native configuration delegate uses synchronous KMS calls, split into
/// locally posted test/commit turns, not external asynchronous hardware work.
/// With no listener/reader installed yet, pump only a bounded number of local
/// turns. If this contract ever changes, fail readiness rather than busy wait.
fn await_local_initial(
    mut completed: impl FnMut() -> Option<ConfigurationResult>,
    mut dispatch: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    for turn in 0..=4 {
        if let Some(result) = completed() {
            return if result.succeeded {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "Native initial display configuration failed: {}",
                    result.error.message
                )))
            };
        }
        if turn < 4 {
            dispatch()?;
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "Native initial display configuration did not finish",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_kms_failure_and_incomplete_layout_prevent_readiness() {
        let turns = Cell::new(0);
        let result = await_local_initial(
            || {
                (turns.get() == 2).then(|| ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                })
            },
            || {
                turns.set(turns.get() + 1);
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(turns.get(), 2);
        let failure = await_local_initial(
            || Some(ConfigurationResult::default()),
            || panic!("completed synchronously"),
        );
        assert!(
            failure
                .unwrap_err()
                .to_string()
                .starts_with("Native initial display configuration failed")
        );
        let incomplete = await_local_initial(|| None, || Ok(()));
        assert_eq!(incomplete.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}
