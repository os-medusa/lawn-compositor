//! Source native CompositorShell scene-change, seat and secure-presentation
//! observers around the actual bound DRM output runtimes.
use crate::{
    backend::{
        drm::{
            amdgpu_boost::AmdgpuBoost, drm_output_frames::OutputFrameEvent,
            drm_output_runtime::DrmOutputRuntime,
        },
        input::libinput_backend::LibinputBackend,
        session::session::Session,
    },
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        client_work::ClientWorkScope,
        scene_sync::SceneSync,
        session_policies::{GpuSleepPolicy, SecurePresentationRuntime, SecureScanoutPolicy},
    },
    display::{
        display_manager::DisplayManager,
        native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
    },
    input::input_manager::InputManager,
    render::output_scheduler::Reason,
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
    /// Deliver the third failure of the exact current route, never a
    /// connector-name-only receipt from a retired or replaced output.
    pub hdr_render_failed: Signal<(u64, Weak<NativeBoundHead>)>,
    topology_epoch: Cell<u64>,
    // Secure presentation receipts belong to the exact completed bindFrames
    // epoch. A monitor invalidation leaves the old subscriptions alive until
    // reprobe, but cannot admit a late flip from those routes.
    secure_bound_topology: Cell<Option<u64>>,
    context: NativeSessionContext,
    boost: Weak<AmdgpuBoost>,
    _secure_policy: Rc<SecureScanoutPolicy>,
    _sleep_policy: Rc<GpuSleepPolicy>,
    subscriptions: RefCell<Vec<Subscription>>,
    head_subscriptions: RefCell<Vec<Subscription>>,
    capture_owner: RefCell<Option<Weak<crate::core::capture_runtime::CaptureRuntime>>>,
    stopped: Cell<bool>,
    terminal_pending: Cell<bool>,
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
            hdr_render_failed: Signal::default(),
            topology_epoch: Cell::new(0),
            secure_bound_topology: Cell::new(None),
            context,
            boost: boost.map_or_else(Weak::new, Rc::downgrade),
            _secure_policy: secure_policy,
            _sleep_policy: sleep_policy,
            subscriptions: RefCell::default(),
            head_subscriptions: RefCell::default(),
            capture_owner: Default::default(),
            stopped: Cell::new(false),
            terminal_pending: Cell::new(false),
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
                        head.output
                            .runtime
                            .schedule_demand_check(Reason::Scene, compositor_change);
                    }
                }
            })));
        // A source request_frame() is a clock edge, for example the first
        // WM animation tick before any pixels change. Keep it independent
        // of ordinary damage hints so gating cannot freeze an animation.
        let weak = Rc::downgrade(&this);
        this.context
            .scene
            .root()
            .set_frame_requested_callback(Some(Rc::new(move || {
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
    fn revoke_vrr_bound_topology(&self) {
        // Logical withdrawal only; monitor/VT edges may have made KMS
        // unavailable already. The driver must not perform an extra ioctl
        // here or claim that an inherited property is now physically off.
        for head in self.outputs.heads() {
            head.output.runtime.set_vrr_topology_allowed(false);
        }
    }
    fn vrr_bound_head_current(&self, head: &Rc<NativeBoundHead>, topology: u64) -> bool {
        !self.is_stopped()
            && self.secure_bound_topology.get() == Some(topology)
            && self.topology_epoch.get() == topology
            && self.context.session.seat_active()
            && self.context.seat.is_active()
            && self
                .outputs
                .heads()
                .iter()
                .any(|current| Rc::ptr_eq(current, head))
    }
    fn seed_vrr_bound_topology(&self, topology: u64) {
        for head in self.outputs.heads() {
            if !self.vrr_bound_head_current(&head, topology) {
                return;
            }
            // Newly bound native heads also need the current source sleep,
            // secure and seat admission. The independent native mapping
            // and acknowledged fixed-route proof remain driver-owned.
            head.output
                .runtime
                .set_vrr_session_allowed(self.context.session.allows_supervised_shell());
            if !self.vrr_bound_head_current(&head, topology) {
                return;
            }
            head.output.runtime.set_vrr_topology_allowed(true);
        }
    }
    /// Source bindFrames subscriptions track the actual head lifetime.
    pub fn rebind_head_subscriptions(self: &Rc<Self>) {
        self.secure_bound_topology.set(None);
        self.revoke_vrr_bound_topology();
        self.context.session.withdraw_route_presentations();
        self.head_subscriptions.borrow_mut().clear();
        if self.is_stopped() {
            return;
        }
        if let Some(boost) = self.boost.upgrade() {
            boost.clear_pressure();
        }
        let topology = self.topology_epoch.get();
        for (source, head) in self.outputs.heads().into_iter().enumerate() {
            let weak = Rc::downgrade(self);
            let route_head = Rc::downgrade(&head);
            let secure = head
                .output
                .binding
                .securely_presented
                .connect(move |output| {
                    if let (Some(this), Some(head)) = (weak.upgrade(), route_head.upgrade()) {
                        let session = this.context.session.clone();
                        let output = output.clone();
                        let epoch = session.transition_epoch();
                        if !this.secure_route_current(&head, topology, epoch) {
                            return;
                        }
                        let weak = Rc::downgrade(&this);
                        let head = Rc::downgrade(&head);
                        this.context.compositor.mutate_when_idle(move |tree| {
                            let (Some(this), Some(head)) = (weak.upgrade(), head.upgrade()) else {
                                return;
                            };
                            // Real secure page-flip publication, never the
                            // separate positively dark route acknowledgement.
                            if this.secure_route_current(&head, topology, epoch)
                                && head.output.binding.model().display_id == output
                                && head.output.runtime.last_presented_visible_secure()
                            {
                                session.notify_output_presented_for_epoch_in_tree(
                                    tree, &output, epoch,
                                );
                                // The privacy barrier may just have advanced
                                // Locking -> Locked, invalidating this frame.
                                // Await a fresh credential image in that phase.
                                if this.secure_route_current(&head, topology, epoch)
                                    && head.output.binding.model().display_id == output
                                    && head.output.runtime.last_presented_visible_secure()
                                {
                                    session.set_auth_ui_presented(true);
                                }
                            }
                        });
                    }
                });
            let weak = Rc::downgrade(self);
            let event_head = Rc::downgrade(&head);
            let boost = head.output.runtime.events().connect(move |event| {
                let Some(this) = weak.upgrade() else { return };
                match event {
                    OutputFrameEvent::DeadlinePressure(pressured)
                        if !this.is_stopped()
                            && this.topology_epoch.get() == topology
                            && this.secure_bound_topology.get() == Some(topology)
                            && event_head.upgrade().is_some_and(|head| {
                                this.outputs
                                    .heads()
                                    .get(source)
                                    .is_some_and(|current| Rc::ptr_eq(current, &head))
                            }) =>
                    {
                        // Invalidation clears pressure before asynchronous
                        // reprobe retires the old subscriptions. Only the
                        // exact established head/index can contribute fresh
                        // pressure after that boundary.
                        if let Some(boost) = this.boost.upgrade() {
                            boost.observe_deadline_pressure(source as u64, pressured);
                        }
                    }
                    OutputFrameEvent::HdrRenderFailed
                        if !this.is_stopped()
                            && this.topology_epoch.get() == topology
                            && this.secure_bound_topology.get() == Some(topology) =>
                    {
                        // The existing head may still emit failures while
                        // reprobe is pending. Its subscription belongs to
                        // the old binding, not to a newly invalidated epoch.
                        this.hdr_render_failed.emit((topology, event_head.clone()));
                    }
                    OutputFrameEvent::SecureDarkChanged => {
                        let Some(head) = event_head.upgrade() else {
                            return;
                        };
                        this.observe_secure_dark_change(&head, topology);
                    }
                    OutputFrameEvent::Discarded { .. } => this.withdraw_unseen_auth_ui(),
                    _ => {}
                }
            });
            let weak = Rc::downgrade(self);
            let fatal = head
                .output
                .runtime
                .fatal_renderer_withdrawn()
                .connect(move |fault| {
                    if let Some(this) = weak.upgrade() {
                        // A route proof-watch failure must stop issuing frames
                        // before callbacks from this synchronous stop.
                        let _ = fault;
                        // The emitter has released its driver/host borrows. Stop
                        // synchronously: quit alone leaves the rest of the ready
                        // input/Wayland callback batch able to run.
                        this.stop();
                        this.invalidate_capture_outputs();
                    }
                });
            self.head_subscriptions
                .borrow_mut()
                .extend([secure, boost, fatal]);
        }
        if self.context.session.is_blocked() {
            // Rebinding discards old route credits. Retained heads must also
            // produce a fresh secure frame after the new subscription exists.
            self.outputs.withdraw_secure_presentation();
        }
        if !self.is_stopped() && self.topology_epoch.get() == topology {
            self.secure_bound_topology.set(Some(topology));
            self.seed_vrr_bound_topology(topology);
            // A positively dark retained head cannot produce a page flip.
            // Admit that current proof after the new binding, not before.
            self.acknowledge_secure_dark_outputs();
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
                    // Capture no longer also broadcasts a surface repaint.
                    // Preserve source scene/membership synchronization and
                    // use the shared actual output-local demand probe.
                    if let Some(sync) = &runtime.context.scene_sync {
                        sync.schedule();
                    }
                    for head in runtime.outputs.heads() {
                        head.output.runtime.schedule_demand_check(
                            crate::render::output_scheduler::Reason::Scene,
                            true,
                        );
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
    /// Revalidate the source's posted HDR notification at execution, not
    /// only at emission: a successful frame, route replacement, seat loss
    /// or topology invalidation makes the previous receipt obsolete.
    pub fn hdr_failure_current(&self, epoch: u64, head: &Rc<NativeBoundHead>) -> io::Result<bool> {
        if self.is_stopped()
            || epoch != self.topology_epoch.get()
            || self.secure_bound_topology.get() != Some(epoch)
            || !self.context.seat.is_active()
            || !self.context.session.seat_active()
            || !self
                .outputs
                .heads()
                .iter()
                .any(|current| Rc::ptr_eq(current, head))
        {
            return Ok(false);
        }
        head.output.runtime.hdr_render_failure_pending()
    }
    pub fn topology_epoch(&self) -> u64 {
        self.topology_epoch.get()
    }
    /// A configuration may run in a secured or sleeping phase (e.g. to
    /// park a head), but may never carry authority *across* such a phase,
    /// VT turnover or a head rebind. An invalidated set of heads must await
    /// its completed bind before a fresh request can take a new snapshot.
    pub fn configuration_authority(&self) -> impl Fn() -> bool + '_ {
        let topology = self.topology_epoch();
        let phase = self.context.session.transition_epoch();
        move || {
            !self.is_stopped()
                && self.secure_bound_topology.get() == Some(topology)
                && self.topology_epoch() == topology
                && self.context.session.transition_epoch() == phase
                && self.context.session.seat_active()
                && self.context.seat.is_active()
        }
    }
    pub(crate) fn owns_configuration_session(&self, session: &Rc<SessionController>) -> bool {
        Rc::ptr_eq(&self.context.session, session)
    }
    pub(crate) fn invalidate_capture_outputs(&self) {
        // Release the owner slot borrow before retiring pending capture frames.
        let capture = self.capture_owner.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(capture) = capture {
            capture.manager.invalidate_output_generation();
        }
    }
    pub fn invalidate_outputs(&self) {
        self.secure_bound_topology.set(None);
        self.revoke_vrr_bound_topology();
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
    /// Prime a scene frame on the current heads, including hotplug replacements.
    /// Unlike the old source boost hint, a gesture is not evidence of missed
    /// GPU deadlines and never grants a performance-profile boost.
    pub(crate) fn warm_up_gesture_outputs(&self) {
        if self.is_stopped()
            || !self.context.seat.is_active()
            || !self.context.session.seat_active()
            || self.context.session.is_blocked()
            || self.context.session.is_sleeping()
        {
            return;
        }
        for head in self.outputs.heads() {
            head.output.runtime.warm_up();
        }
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
    fn secure_route_current(&self, head: &Rc<NativeBoundHead>, topology: u64, epoch: u64) -> bool {
        !self.is_stopped()
            && self.secure_bound_topology.get() == Some(topology)
            && self.topology_epoch.get() == topology
            && self.context.session.transition_epoch() == epoch
            && self.context.session.is_blocked()
            && self.context.session.seat_active()
            && self.context.seat.is_active()
            && self
                .outputs
                .heads()
                .iter()
                .any(|current| Rc::ptr_eq(current, head))
    }
    fn withdraw_unseen_auth_ui(&self) {
        if self.context.session.auth_ui_presented()
            && !self
                .outputs
                .heads()
                .iter()
                .any(|head| head.output.runtime.last_presented_visible_secure())
        {
            self.context.session.invalidate_auth_ui();
        }
    }
    /// The event itself conveys no authority. Sample the exact live head in
    /// this session phase now, then repeat that observation just before use.
    /// In particular a later visible secure frame cannot stand in for dark.
    fn observe_secure_dark_change(self: &Rc<Self>, head: &Rc<NativeBoundHead>, topology: u64) {
        let epoch = self.context.session.transition_epoch();
        if !self.secure_route_current(head, topology, epoch)
            || !head.output.runtime.secure_route_confirmed_dark()
        {
            return;
        }
        self.withdraw_unseen_auth_ui();
        if !matches!(
            self.context.session.state(),
            SessionState::Locking | SessionState::Unlocking
        ) {
            return;
        }
        let id = head.output.binding.model().display_id;
        let weak = Rc::downgrade(self);
        let head = Rc::downgrade(head);
        // Secure policy can detach synchronously inside set_state's observer
        // loop. Never complete that same transition on its callback stack.
        self.context.window_manager.event_loop().post(move |_| {
            let Some(this) = weak.upgrade() else { return };
            this.acknowledge_route_when_idle(
                head,
                id,
                topology,
                epoch,
                DrmOutputRuntime::secure_route_confirmed_dark,
            );
        });
    }
    pub fn acknowledge_secure_dark_outputs(self: &Rc<Self>) {
        let topology = self.topology_epoch.get();
        let epoch = self.context.session.transition_epoch();
        for head in self.outputs.heads() {
            if self.secure_route_current(&head, topology, epoch)
                && head.output.runtime.last_presented_secure()
            {
                let id = head.output.binding.model().display_id;
                self.acknowledge_route_when_idle(
                    Rc::downgrade(&head),
                    id,
                    topology,
                    epoch,
                    DrmOutputRuntime::last_presented_secure,
                );
            }
        }
    }
    fn acknowledge_route_when_idle(
        self: &Rc<Self>,
        head: Weak<NativeBoundHead>,
        id: String,
        topology: u64,
        epoch: u64,
        has_proof: fn(&DrmOutputRuntime) -> bool,
    ) {
        let weak = Rc::downgrade(self);
        self.context.compositor.mutate_when_idle(move |tree| {
            let (Some(this), Some(head)) = (weak.upgrade(), head.upgrade()) else {
                return;
            };
            // The observed physical fact and route identity must both survive
            // deferral. A dark acknowledgement never grants credential input.
            if this.secure_route_current(&head, topology, epoch)
                && head.output.binding.model().display_id == id
                && has_proof(&head.output.runtime)
            {
                this.context
                    .session
                    .notify_output_presented_for_epoch_in_tree(tree, &id, epoch);
            }
        });
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped.get() || self.terminal_pending.get()
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.secure_bound_topology.set(None);
        self.revoke_vrr_bound_topology();
        self.context.scene.root().set_change_callback(None);
        self.context.scene.root().set_frame_requested_callback(None);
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
        if self.is_stopped() || self.context.session.seat_active() == active {
            return;
        }
        // On resume, an awake session alone does not prove its old route.
        // Withdraw before notifying observers on either physical seat edge.
        self.secure_bound_topology.set(None);
        self.revoke_vrr_bound_topology();
        // Revoke application controls and authentication proof before the
        // asynchronous output/input reconfiguration of a normal seat edge.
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
/// A typed callback factory and context travel together for initial,
// alternative and reprobed outputs. A matching Rust renderer type alone
// does not authorize an output belonging to a different Rc owner.
use crate::{
    backend::drm::{
        native_backend_device::SessionDrmFd,
        native_backend_startup::{NativeBackendStartup, NativeRendererOwner, PreparedBackendHead},
        scene_output_host::{
            CompositedTarget, GbmCompositedTarget, NativeFrameRenderer, SceneDrawCallbacks,
        },
    },
    compositor::output::Output,
    core::capture_runtime::CaptureRuntime,
    display::{
        native_initial_outputs::{
            NativeInitialDependencies, PreparedNativeHead, bind_initial_native_outputs,
            bind_prepared_heads, bind_reprobe_native_outputs,
        },
        native_scene_output::SceneOutputContext,
        output_frame_binding::FrameTokens,
    },
    render::{
        capture_renderer::CaptureRenderer, color_transform::ColorTransform,
        egl_renderer::EglRenderer,
    },
};

type NativeDrawCallbacks<R> = Box<dyn FnMut(&Output) -> SceneDrawCallbacks<R>>;
type EglPreparedHead = PreparedNativeHead<GbmCompositedTarget<SessionDrmFd>>;
enum NativeDrawState {
    Egl {
        context: SceneOutputContext<EglRenderer>,
        callbacks: RefCell<NativeDrawCallbacks<EglRenderer>>,
    },
}
pub struct NativeBackendSession {
    pub runtime: Rc<NativeSessionRuntime>,
    pub backend: NativeBackendStartup,
    pub experimental_hdr_requested: bool,
    draw: NativeDrawState,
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

fn egl_heads(heads: Vec<PreparedBackendHead>) -> io::Result<Vec<EglPreparedHead>> {
    heads
        .into_iter()
        .map(|head| match head {
            PreparedBackendHead::Egl(head) => Ok(head),
        })
        .collect()
}

impl NativeBackendSession {
    /// Bind the existing native EGL source startup outputs. Renderer
    /// selection and the native EGL owner share this typed factory.
    pub fn bind(
        mut backend: NativeBackendStartup,
        dependencies: NativeBackendSessionDependencies,
        instance: &str,
        persistent_keys: &[String],
        experimental_hdr_enabled: bool,
        initial_color: ColorTransform,
        callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<EglRenderer> + 'static,
    ) -> io::Result<Self> {
        let renderer = match &backend.renderer {
            NativeRendererOwner::Egl(renderer) => renderer.clone(),
        };
        let heads = egl_heads(std::mem::take(&mut backend.heads))?;
        let (outputs, context, callbacks) = Self::bind_initial_typed(
            &dependencies,
            renderer,
            heads,
            instance,
            persistent_keys,
            experimental_hdr_enabled,
            initial_color,
            Box::new(callbacks),
        )?;
        Self::finish_binding(
            backend,
            dependencies,
            outputs,
            experimental_hdr_enabled,
            NativeDrawState::Egl {
                context,
                callbacks: RefCell::new(callbacks),
            },
        )
    }

    /// Common real source scene/runtime binding. No modeset, protocol
    /// advertisement or logical device selection occurs here.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn bind_initial_typed<R, T>(
        d: &NativeBackendSessionDependencies,
        renderer: Rc<RefCell<R>>,
        heads: Vec<PreparedNativeHead<T, R>>,
        instance: &str,
        persistent_keys: &[String],
        experimental_hdr_enabled: bool,
        initial_color: ColorTransform,
        mut callbacks: NativeDrawCallbacks<R>,
    ) -> io::Result<(
        Rc<NativeInitialOutputs>,
        SceneOutputContext<R>,
        NativeDrawCallbacks<R>,
    )>
    where
        R: NativeFrameRenderer,
        T: CompositedTarget<R> + 'static,
    {
        let context = SceneOutputContext {
            renderer,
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
        let mut callbacks: NativeDrawCallbacks<R> = Box::new(move |model| {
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
            heads,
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
        Ok((outputs, context, callbacks))
    }

    fn finish_binding(
        backend: NativeBackendStartup,
        d: NativeBackendSessionDependencies,
        outputs: Rc<NativeInitialOutputs>,
        experimental_hdr_requested: bool,
        draw: NativeDrawState,
    ) -> io::Result<Self> {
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
            experimental_hdr_requested,
            draw,
        })
    }

    fn verify_capture(
        capture: &CaptureRuntime,
        dependencies: &NativeBackendSessionDependencies,
    ) -> io::Result<()> {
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
        Ok(())
    }

    fn capture_callbacks<R: NativeFrameRenderer + CaptureRenderer>(
        capture: &Rc<CaptureRuntime>,
        mut callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<R> + 'static,
    ) -> impl FnMut(&Output) -> SceneDrawCallbacks<R> + 'static {
        let weak = Rc::downgrade(capture);
        move |model| {
            let draw = callbacks(model);
            if let Some(capture) = weak.upgrade() {
                capture.draw_callbacks_for(draw)
            } else {
                draw
            }
        }
    }

    /// Existing EGL capture startup, same privacy gate and native importer.
    pub fn bind_with_capture(
        backend: NativeBackendStartup,
        dependencies: NativeBackendSessionDependencies,
        instance: &str,
        persistent_keys: &[String],
        experimental_hdr_enabled: bool,
        initial_color: ColorTransform,
        capture: &Rc<CaptureRuntime>,
        callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<EglRenderer> + 'static,
    ) -> io::Result<Self> {
        Self::verify_capture(capture, &dependencies)?;
        let bound = Self::bind(
            backend,
            dependencies,
            instance,
            persistent_keys,
            experimental_hdr_enabled,
            initial_color,
            Self::capture_callbacks(capture, callbacks),
        )?;
        let context = match &bound.draw {
            NativeDrawState::Egl { context, .. } => context,
        };
        let renderer = context
            .renderer
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        capture.set_renderer_for(Some(&*renderer));
        drop(renderer);
        bound.runtime.attach_capture_owner(Some(capture))?;
        Ok(bound)
    }

    pub fn bind_reprobe_heads(
        &self,
        heads: Vec<PreparedBackendHead>,
        identity: &mut crate::display::display_identity::DisplayIdentity,
        hardware: &crate::display::display_types::HardwareSnapshot,
        experimental_hdr_enabled: bool,
        color_transform: ColorTransform,
    ) -> io::Result<(
        Vec<Rc<NativeBoundHead>>,
        crate::display::display_types::HardwareSnapshot,
    )> {
        match &self.draw {
            NativeDrawState::Egl { context, callbacks } => {
                let heads = egl_heads(heads)?;
                let mut callbacks = callbacks
                    .try_borrow_mut()
                    .map_err(|_| io::ErrorKind::WouldBlock)?;
                bind_reprobe_native_outputs(
                    heads,
                    context,
                    identity,
                    &hardware.compositor_instance_id,
                    hardware.topology_generation.wrapping_add(1),
                    experimental_hdr_enabled,
                    self.runtime.session_blocked(),
                    color_transform,
                    &mut *callbacks,
                )
            }
        }
    }

    pub fn bind_alternative_heads(
        &self,
        heads: Vec<PreparedBackendHead>,
        models: &[Output],
        experimental_hdr_enabled: bool,
        color_transform: ColorTransform,
    ) -> io::Result<Vec<Rc<NativeBoundHead>>> {
        if heads.len() != models.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bound = match &self.draw {
            NativeDrawState::Egl { context, callbacks } => {
                let heads = egl_heads(heads)?;
                let mut callbacks = callbacks
                    .try_borrow_mut()
                    .map_err(|_| io::ErrorKind::WouldBlock)?;
                bind_prepared_heads(
                    heads,
                    models,
                    context,
                    experimental_hdr_enabled,
                    self.runtime.session_blocked(),
                    color_transform,
                    &mut *callbacks,
                )
            }
        }?;
        Ok(bound.into_iter().map(Rc::new).collect())
    }

    pub fn invalidate_route_recovery(&self) {
        self.runtime.invalidate_outputs();
        let manager = &self.runtime.context.manager;
        if let Some(hardware) = manager.hardware() {
            manager.clear_applied(hardware.topology_generation);
        }
    }
}
