// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source native CompositorShell scene-change, seat and secure-presentation
//! observers around the actual bound DRM output runtimes.
use crate::{
    backend::{
        drm::{amdgpu_boost::AmdgpuBoost, drm_output_frames::OutputFrameEvent},
        input::libinput_backend::LibinputBackend,
        session::session::Session,
    },
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        client_work::ClientWorkScope,
        scene_sync::SceneSync,
        session_policies::{GpuSleepPolicy, SecurePresentationRuntime, SecureScanoutPolicy},
    },
    display::{display_manager::DisplayManager, native_initial_outputs::NativeInitialOutputs},
    input::input_manager::InputManager,
    scene::scene::Scene,
    session::{session_controller::SessionController, session_state::SessionState},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
};

pub struct NativeSessionContext {
    pub seat: Rc<dyn Session>,
    pub session: Rc<SessionController>,
    pub manager: Rc<DisplayManager>,
    pub compositor: SurfaceDispatcher,
    pub scene: Rc<Scene>,
    pub window_manager: Rc<WindowManager>,
    pub input: Rc<InputManager>,
    pub input_backend: Option<Rc<LibinputBackend>>,
    pub scene_sync: Option<Rc<SceneSync>>,
}
pub struct NativeSessionRuntime {
    pub outputs: Rc<NativeInitialOutputs>,
    pub outputs_invalidated: Signal<()>,
    topology_epoch: Cell<u64>,
    context: NativeSessionContext,
    boost: Weak<AmdgpuBoost>,
    _secure_policy: Rc<SecureScanoutPolicy>,
    _sleep_policy: Rc<GpuSleepPolicy>,
    subscriptions: RefCell<Vec<Subscription>>,
    head_subscriptions: RefCell<Vec<Subscription>>,
    capture_owner: RefCell<Option<Weak<crate::core::capture_runtime::CaptureRuntime>>>,
    stopped: Cell<bool>,
}
impl NativeSessionRuntime {
    pub fn attach(
        outputs: Rc<NativeInitialOutputs>,
        context: NativeSessionContext,
        boost: Option<&Rc<AmdgpuBoost>>,
    ) -> Rc<Self> {
        context.session.set_seat_active(context.seat.is_active());
        let secure_policy = SecureScanoutPolicy::new(&context.session);
        let runtime: Rc<dyn SecurePresentationRuntime> = outputs.clone();
        secure_policy.set_runtime(Some(&runtime));
        let sleep_policy = GpuSleepPolicy::new(&context.session);
        sleep_policy.set_boost(boost);
        if let Some(boost) = boost {
            boost.set_active(context.seat.is_active());
            boost.set_sleeping(context.session.is_sleeping());
        }
        if let Some(applied) = context.manager.applied() {
            let session = context.session.clone();
            context.compositor.mutate_when_idle(move |tree| {
                session.set_display_configuration_in_tree(tree, &applied)
            });
        }
        let this = Rc::new(Self {
            outputs,
            outputs_invalidated: Signal::default(),
            topology_epoch: Cell::new(0),
            context,
            boost: boost.map_or_else(Weak::new, Rc::downgrade),
            _secure_policy: secure_policy,
            _sleep_policy: sleep_policy,
            subscriptions: RefCell::default(),
            head_subscriptions: RefCell::default(),
            capture_owner: Default::default(),
            stopped: Cell::new(false),
        });
        let weak = Rc::downgrade(&this);
        this.context
            .scene
            .root()
            .set_change_callback(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    if let Some(sync) = &this.context.scene_sync {
                        sync.schedule();
                    }
                    let compositor_change = !ClientWorkScope::active()
                        || this.context.window_manager.event_handler().is_dragging();
                    for head in this.outputs.heads() {
                        head.output.runtime.schedule_scene_change(compositor_change);
                    }
                }
            })));
        let weak = Rc::downgrade(&this);
        let seat_change = this.context.seat.active_changed().connect(move |active| {
            if let Some(this) = weak.upgrade() {
                this.seat_active_changed(active);
            }
        });
        this.subscriptions.borrow_mut().push(seat_change);
        let weak = Rc::downgrade(&this);
        let secure_outputs = this.context.manager.displays_changed.connect(move |_| {
            if let Some(this) = weak.upgrade() {
                let session = this.context.session.clone();
                let applied = this.context.manager.applied();
                this.context.compositor.mutate_when_idle(move |tree| {
                    if let Some(applied) = applied {
                        session.set_display_configuration_in_tree(tree, &applied);
                    } else {
                        session.set_outputs_in_tree(tree, Vec::new());
                    }
                });
            }
        });
        this.subscriptions.borrow_mut().push(secure_outputs);

        this.rebind_head_subscriptions();
        if let Some(sync) = &this.context.scene_sync {
            let weak = Rc::downgrade(sync);
            let repaint = this.context.compositor.read(|tree| {
                tree.repaint_needed.connect(move |_| {
                    if let Some(sync) = weak.upgrade() {
                        sync.schedule();
                    }
                })
            });
            this.subscriptions.borrow_mut().push(repaint);
        }
        this
    }
    /// Source bindFrames subscriptions track the actual head lifetime.
    pub fn rebind_head_subscriptions(self: &Rc<Self>) {
        self.context.session.withdraw_route_presentations();
        self.head_subscriptions.borrow_mut().clear();
        if let Some(boost) = self.boost.upgrade() {
            boost.clear_pressure();
        }
        for (source, head) in self.outputs.heads().into_iter().enumerate() {
            let weak = Rc::downgrade(self);
            let route = head.output.runtime.downgrade();
            let secure = head
                .output
                .binding
                .securely_presented
                .connect(move |output| {
                    if let Some(this) = weak.upgrade() {
                        let session = this.context.session.clone();
                        let output = output.clone();
                        let epoch = session.transition_epoch();
                        let topology = this.topology_epoch.get();
                        let weak = Rc::downgrade(&this);
                        let route = route.clone();
                        this.context.compositor.mutate_when_idle(move |tree| {
                            let Some(this) = weak.upgrade() else {
                                return;
                            };
                            if topology != this.topology_epoch.get()
                                || epoch != session.transition_epoch()
                                || !this.context.seat.is_active()
                            {
                                return;
                            }
                            // Real secure page-flip publication, never the
                            // separate positively dark route acknowledgement.
                            let configured = route
                                .upgrade()
                                .is_some_and(|runtime| runtime.last_presented_visible_secure());
                            if configured {
                                session.notify_output_presented_for_epoch_in_tree(
                                    tree, &output, epoch,
                                );
                                // The privacy barrier may just have advanced
                                // Locking -> Locked, invalidating this frame.
                                // Await a fresh credential image in that phase.
                                if epoch == session.transition_epoch() {
                                    session.set_auth_ui_presented(true);
                                }
                            }
                        });
                    }
                });
            let weak = Rc::downgrade(self);
            let boost = head.output.runtime.events().connect(move |event| {
                let Some(this) = weak.upgrade() else { return };
                match event {
                    OutputFrameEvent::DeadlinePressure(pressured) => {
                        if let Some(boost) = this.boost.upgrade() {
                            boost.observe_deadline_pressure(source as u64, pressured);
                        }
                    }
                    OutputFrameEvent::Discarded { .. }
                        if this.context.session.auth_ui_presented()
                            && !this.outputs.heads().iter().any(|head| {
                                head.output.runtime.last_presented_visible_secure()
                            }) =>
                    {
                        // A lost flip can make the previously lit secure
                        // route unknown/dark. Do not keep accepting secrets.
                        this.context.session.invalidate_auth_ui();
                    }
                    _ => {}
                }
            });
            self.head_subscriptions.borrow_mut().extend([secure, boost]);
        }
        if self.context.session.is_blocked() {
            // Rebinding discards old route credits. Retained heads must also
            // produce a fresh secure frame after the new subscription exists.
            self.outputs.withdraw_secure_presentation();
        }
        if let Some(owner) = self
            .capture_owner
            .borrow()
            .as_ref()
            .and_then(|owner| owner.upgrade())
        {
            owner.bind_output_frames(
                self.outputs
                    .heads()
                    .into_iter()
                    .map(|head| head.output.binding.clone()),
            );
        }
    }
    /// Explicit attachment only after the source capture owner and its gated
    /// draw callbacks have been installed. Native default never calls this.
    pub fn attach_capture_owner(
        self: &Rc<Self>,
        owner: Option<&Rc<crate::core::capture_runtime::CaptureRuntime>>,
    ) -> io::Result<()> {
        if owner.is_some_and(|owner| {
            !owner.matches(
                &self.context.session,
                &self.context.scene,
                &self.context.compositor,
            )
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Capture owner belongs to a different native session",
            ));
        }
        if let Some(previous) = self
            .capture_owner
            .borrow_mut()
            .take()
            .and_then(|o| o.upgrade())
        {
            previous.observe_display_changes(None);
            previous.bind_output_frames(std::iter::empty());
            previous.set_output_repaint(None);
        }
        self.capture_owner.replace(owner.map(Rc::downgrade));
        if let Some(owner) = owner {
            owner.observe_display_changes(Some(&self.context.manager));
            let weak = Rc::downgrade(self);
            owner.set_output_repaint(Some(Rc::new(move || {
                if let Some(runtime) = weak.upgrade() {
                    for head in runtime.outputs.heads() {
                        head.output.runtime.schedule_scene_change(true);
                    }
                }
            })));
            owner.bind_output_frames(
                self.outputs
                    .heads()
                    .into_iter()
                    .map(|head| head.output.binding.clone()),
            );
        }
        Ok(())
    }
    pub fn topology_epoch(&self) -> u64 {
        self.topology_epoch.get()
    }
    pub(crate) fn invalidate_capture_outputs(&self) {
        // Release the owner slot borrow before retiring pending capture frames.
        let capture = self.capture_owner.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(capture) = capture {
            capture.manager.invalidate_output_generation();
        }
    }
    pub fn invalidate_outputs(&self) {
        // The immediate monitor edge must invalidate even if the coalesced
        // reprobe ultimately restores exactly the same output name/geometry.
        self.invalidate_capture_outputs();
        self.context.session.withdraw_route_presentations();
        if let Some(boost) = self.boost.upgrade() {
            boost.clear_pressure();
        }
        self.topology_epoch
            .set(self.topology_epoch.get().wrapping_add(1));
        self.outputs_invalidated.emit(());
    }
    pub fn has_native_input(&self) -> bool {
        self.context.input_backend.is_some()
    }
    pub fn session_blocked(&self) -> bool {
        self.context.session.is_blocked()
    }
    pub fn lock_for_power(&self) -> io::Result<()> {
        self.context.compositor.mutate(|tree| {
            // Already-blocked sessions can complete their secure transition,
            // but never report successful locking when no auth owner exists.
            if !self.context.session.is_blocked()
                && !self.context.session.request_lock_in_tree(tree)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Lock unavailable: no trusted authentication owner",
                ));
            }
            if let Some(secure) = self.context.session.secure_container() {
                secure.finish_transition();
            }
            Ok(())
        })?
    }
    pub fn retire_closing(&self) {
        self.context.scene.retire_closing();
    }
    pub fn acknowledge_secure_dark_outputs(&self) {
        if !self.context.session.is_blocked() {
            return;
        }
        for head in self.outputs.heads() {
            if head.output.runtime.last_presented_secure() {
                let id = head.output.binding.model().display_id;
                let session = self.context.session.clone();
                let epoch = session.transition_epoch();
                self.context.compositor.mutate_when_idle(move |tree| {
                    session.notify_output_presented_for_epoch_in_tree(tree, &id, epoch)
                });
            }
        }
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.context.scene.root().set_change_callback(None);
        if let Some(sync) = &self.context.scene_sync {
            sync.stop();
        }
        self.head_subscriptions.borrow_mut().clear();
        self.subscriptions.borrow_mut().clear();
        self.context.session.set_seat_active(false);
        if let Some(input) = &self.context.input_backend {
            input.set_active(false);
        }
        if let Some(boost) = self.boost.upgrade() {
            boost.set_active(false);
        }
        for head in self.outputs.heads() {
            head.output.runtime.disable();
        }
    }
    fn seat_active_changed(&self, active: bool) {
        if self.context.session.seat_active() == active {
            return;
        }
        // Revoke application controls and authentication proof before the
        // asynchronous output/input reconfiguration of this seat edge.
        self.context.session.set_seat_active(active);
        if let Some(boost) = self.boost.upgrade() {
            boost.set_active(active);
        }
        if active {
            // Source output reprobe/transaction listener handles re-enable.
            self.invalidate_outputs();
        } else {
            for head in self.outputs.heads() {
                head.output.runtime.disable();
            }
            let seat = self.context.input.seat().clone();
            let scene = self.context.scene.clone();
            self.context.compositor.mutate_when_idle(move |tree| {
                seat.drag().cancel(tree);
                scene.retire_closing();
            });
        }
        if let Some(input) = &self.context.input_backend {
            input.set_active(active);
        }
    }
}
impl Drop for NativeSessionRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The source backend is retained until after the output/session runtime.
type NativeDrawCallbacks = Box<
    dyn FnMut(
        &crate::compositor::output::Output,
    ) -> crate::backend::drm::scene_output_host::SceneDrawCallbacks,
>;
pub struct NativeBackendSession {
    pub runtime: Rc<NativeSessionRuntime>,
    pub backend: crate::backend::drm::native_backend_startup::NativeBackendStartup,
    pub experimental_hdr_requested: bool,
    output_context: crate::display::native_scene_output::SceneOutputContext,
    callbacks: RefCell<NativeDrawCallbacks>,
}
pub struct NativeBackendSessionDependencies {
    pub session: Rc<SessionController>,
    pub manager: Rc<DisplayManager>,
    pub compositor: SurfaceDispatcher,
    pub scene: Rc<Scene>,
    pub window_manager: Rc<WindowManager>,
    pub input: Rc<InputManager>,
    pub cursor: Rc<crate::cursor::cursor::Cursor>,
    pub event_loop: Rc<lawn_toolkit::base::event_loop::EventLoop>,
    pub scene_sync: Option<Rc<SceneSync>>,
}
impl NativeBackendSession {
    /// Bind the source startup outputs, session and native input. Native
    /// display transaction/application and global installation are separate
    /// source phases; this function does not modeset or advertise them.
    pub fn bind(
        mut backend: crate::backend::drm::native_backend_startup::NativeBackendStartup,
        dependencies: NativeBackendSessionDependencies,
        instance: &str,
        persistent_keys: &[String],
        experimental_hdr_enabled: bool,
        initial_color: crate::render::color_transform::ColorTransform,
        mut callbacks: impl FnMut(
            &crate::compositor::output::Output,
        ) -> crate::backend::drm::scene_output_host::SceneDrawCallbacks
        + 'static,
    ) -> std::io::Result<Self> {
        use crate::display::{
            native_initial_outputs::{NativeInitialDependencies, bind_initial_native_outputs},
            native_scene_output::SceneOutputContext,
            output_frame_binding::FrameTokens,
        };
        let d = dependencies;
        let context = SceneOutputContext {
            renderer: backend.renderer.clone(),
            scene: d.scene.clone(),
            manager: d.manager.clone(),
            compositor: d.compositor.clone(),
            tokens: Rc::new(FrameTokens::default()),
            event_loop: d.event_loop.clone(),
        };
        let secure = d
            .session
            .secure_container()
            .map(|container| Rc::downgrade(&container));
        let session = Rc::downgrade(&d.session);
        let mut callbacks: NativeDrawCallbacks = Box::new(move |model| {
            let mut callbacks = callbacks(model);
            let ui_session = session.clone();
            callbacks.auth_ui_required = Some(Rc::new(move || {
                ui_session.upgrade().is_some_and(|session| {
                    matches!(session.state(), SessionState::Login | SessionState::Locked)
                        && !session.is_sleeping()
                })
            }));
            let secure = secure.clone();
            callbacks.secure_content_settled = Some(Rc::new(move |time| {
                secure
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .is_none_or(|container| container.is_settled(time))
            }));
            callbacks
        });
        let outputs = Rc::new(bind_initial_native_outputs(
            std::mem::take(&mut backend.heads),
            NativeInitialDependencies {
                context: &context,
                input: &d.input,
                window_manager: &d.window_manager,
                cursor: &d.cursor,
            },
            instance,
            persistent_keys,
            experimental_hdr_enabled,
            d.session.is_blocked(),
            initial_color,
            &mut callbacks,
        )?);
        let input_backend = LibinputBackend::create(
            backend.session.clone(),
            d.input.clone(),
            d.compositor.clone(),
            d.event_loop.clone(),
        );
        if input_backend.is_none() {
            crate::core::logging::cf_input().log(crate::core::logging::LogLevel::Warning, |log| {
                log.append("Continuing without input devices");
            });
        }
        let runtime = NativeSessionRuntime::attach(
            outputs,
            NativeSessionContext {
                seat: backend.session.clone(),
                session: d.session,
                manager: d.manager,
                compositor: d.compositor,
                scene: d.scene,
                window_manager: d.window_manager,
                input: d.input,
                input_backend,
                scene_sync: d.scene_sync,
            },
            backend.primary.boost_handle(),
        );
        Ok(Self {
            runtime,
            backend,
            experimental_hdr_requested: experimental_hdr_enabled,
            output_context: context,
            callbacks: RefCell::new(callbacks),
        })
    }
    /// Native startup with an explicitly registered source capture owner.
    /// Keep the owner alive for the shell lifetime. The same callback factory
    /// is reused for initial and reprobed outputs; set the native renderer's
    /// advertised DMA-BUF constraints before clients can bind.
    pub fn bind_with_capture(
        backend: crate::backend::drm::native_backend_startup::NativeBackendStartup,
        dependencies: NativeBackendSessionDependencies,
        instance: &str,
        persistent_keys: &[String],
        experimental_hdr_enabled: bool,
        initial_color: crate::render::color_transform::ColorTransform,
        capture: &Rc<crate::core::capture_runtime::CaptureRuntime>,
        mut callbacks: impl FnMut(
            &crate::compositor::output::Output,
        ) -> crate::backend::drm::scene_output_host::SceneDrawCallbacks
        + 'static,
    ) -> io::Result<Self> {
        if !capture.matches(
            &dependencies.session,
            &dependencies.scene,
            &dependencies.compositor,
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Capture owner does not belong to the native session",
            ));
        }
        let weak = Rc::downgrade(capture);
        let bound = Self::bind(
            backend,
            dependencies,
            instance,
            persistent_keys,
            experimental_hdr_enabled,
            initial_color,
            move |model| {
                let draw = callbacks(model);
                if let Some(capture) = weak.upgrade() {
                    capture.draw_callbacks(draw)
                } else {
                    draw
                }
            },
        )?;
        capture.set_renderer(Some(&bound.output_context.renderer.borrow()));
        bound.runtime.attach_capture_owner(Some(capture))?;
        Ok(bound)
    }
    pub fn bind_reprobe_heads(
        &self,
        heads: Vec<
            crate::display::native_initial_outputs::PreparedNativeHead<
                crate::backend::drm::scene_output_host::GbmCompositedTarget<
                    crate::backend::drm::native_backend_device::SessionDrmFd,
                >,
            >,
        >,
        identity: &mut crate::display::display_identity::DisplayIdentity,
        hardware: &crate::display::display_types::HardwareSnapshot,
        experimental_hdr_enabled: bool,
        color_transform: crate::render::color_transform::ColorTransform,
    ) -> io::Result<(
        Vec<Rc<crate::display::native_initial_outputs::NativeBoundHead>>,
        crate::display::display_types::HardwareSnapshot,
    )> {
        let mut callbacks = self
            .callbacks
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        crate::display::native_initial_outputs::bind_reprobe_native_outputs(
            heads,
            &self.output_context,
            identity,
            &hardware.compositor_instance_id,
            hardware.topology_generation.wrapping_add(1),
            experimental_hdr_enabled,
            self.runtime.session_blocked(),
            color_transform,
            &mut *callbacks,
        )
    }
    pub fn bind_alternative_heads(
        &self,
        heads: Vec<
            crate::display::native_initial_outputs::PreparedNativeHead<
                crate::backend::drm::scene_output_host::GbmCompositedTarget<
                    crate::backend::drm::native_backend_device::SessionDrmFd,
                >,
            >,
        >,
        models: &[crate::compositor::output::Output],
        experimental_hdr_enabled: bool,
        color_transform: crate::render::color_transform::ColorTransform,
    ) -> io::Result<Vec<Rc<crate::display::native_initial_outputs::NativeBoundHead>>> {
        let mut callbacks = self
            .callbacks
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if heads.len() != models.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        crate::display::native_initial_outputs::bind_prepared_heads(
            heads,
            models,
            &self.output_context,
            experimental_hdr_enabled,
            self.runtime.session_blocked(),
            color_transform,
            &mut *callbacks,
        )
        .map(|heads| heads.into_iter().map(Rc::new).collect())
    }
    pub fn invalidate_route_recovery(&self) {
        self.runtime.invalidate_outputs();
        if let Some(hardware) = self.output_context.manager.hardware() {
            self.output_context
                .manager
                .clear_applied(hardware.topology_generation);
        }
    }
}
