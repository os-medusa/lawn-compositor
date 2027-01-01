//! Source DisplayRuntime owner for the existing display delegate, configure
//! controller, native publication, HDR and Night Light/session callbacks.
use super::{
    callback_native_display_delegate::{
        CallbackNativeDisplayDelegate, ConfigureHandler, PowerHandler,
    },
    display_configuration_controller::DisplayConfigurationController,
    display_identity::DisplayIdentity,
    display_manager::DisplayManager,
    display_preferences::DisplayPreferences,
    display_topology_coordinator::{
        DisplayTopologyCoordinator, ProbeOutcome, source_topology_candidate,
    },
    display_types::{
        AppliedConfiguration, ConfigurationResult, DisplayError, DisplayErrorCode, DisplayId,
        HardwareSnapshot,
    },
    hdr_state::{HdrOutputState, HdrRequestResult},
    native_exact_configuration::{NativeColorPowerPolicy, native_output_states},
    native_fallback_configuration::{can_try_linear_recovery, configure_with_fallback},
    native_hdr_runtime::NativeHdrBackendRef,
    native_output_publisher::{NativeOutputPublisher, NativePublisherContext},
    native_power::reconcile_reprobed_policy,
    native_reprobe_rescue::{ReprobeReceipt, configure_reprobe_rescue},
    native_wake_retry::NativeWakeRetry,
    night_light::NightLight,
};
use crate::{
    backend::drm::{
        drm_hotplug_monitor::DrmHotplugMonitor,
        native_reprobe::{NativePreparedReprobe, ReprobeRetirementFailure},
    },
    core::{
        native_session_runtime::NativeBackendSession, native_wayland_globals::NativeWaylandGlobals,
    },
    input::input_manager::DisplayInput,
    ipc::display_config_service::DisplayConfigService,
    render::color_transform::ColorTransform,
    scene::node::NodeRef,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::base::{
    dbus::Connection,
    event_loop::EventLoop,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    rc::{Rc, Weak},
};
fn busy() -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code: DisplayErrorCode::Busy,
            message: "Native display policy is busy".into(),
            affected_displays: vec![],
        },
        ..Default::default()
    }
}
pub struct NativeDisplayController {
    pub backend: Rc<NativeBackendSession>,
    pub policy: Rc<RefCell<NativeColorPowerPolicy>>,
    pub publisher: Rc<NativeOutputPublisher>,
    pub controller: Rc<DisplayConfigurationController>,
    pub delegate: Rc<CallbackNativeDisplayDelegate>,
    pub night_light: Rc<NightLight>,
    pub globals: NativeWaylandGlobals,
    pub service: Rc<DisplayConfigService>,
    pub topology: Rc<DisplayTopologyCoordinator>,
    identity: RefCell<DisplayIdentity>,
    color_changed: Rc<Signal<()>>,
    _color_notification: Subscription,
    manager: Rc<DisplayManager>,
    session: Rc<SessionController>,
    event_loop: Rc<EventLoop>,
    preferences_path: PathBuf,
    observer: RefCell<Option<Rc<dyn SessionObserver>>>,
    observer_id: Cell<Option<SessionObserverId>>,
    _invalidated: Subscription,
    _hdr_render_failed: Subscription,
    pub hotplug_monitor: Rc<DrmHotplugMonitor>,
    _hotplug_subscriptions: Vec<Subscription>,
    _wake: Rc<NativeWakeRetry>,
    _activity: Subscription,
    _startup_frame: Subscription,
    startup_restore_posted: Cell<bool>,
    pending_color: Cell<Option<ColorTransform>>,
    color_posted: Cell<bool>,
}
struct ColorSessionObserver(Weak<NativeDisplayController>);
impl SessionObserver for ColorSessionObserver {
    fn on_session_state_changed(&self, state: SessionState) {
        if let Some(owner) = self.0.upgrade() {
            owner.secure_changed(state.is_blocked());
            owner.service.ordinary_ui_lifecycle_changed();
        }
    }

    fn on_session_sleeping_changed(&self, _: bool) {
        if let Some(owner) = self.0.upgrade() {
            owner.service.ordinary_ui_lifecycle_changed();
        }
    }

    fn on_session_seat_active_changed(&self, _: bool) {
        if let Some(owner) = self.0.upgrade() {
            owner.service.ordinary_ui_lifecycle_changed();
        }
    }
}
impl NativeDisplayController {
    pub fn new(
        backend: Rc<NativeBackendSession>,
        session: Rc<SessionController>,
        mut publisher_context: NativePublisherContext,
        startup_cover: NodeRef,
        preferences_path: PathBuf,
        login: bool,
    ) -> io::Result<Rc<Self>> {
        let manager = publisher_context.manager.clone();
        let input = publisher_context.input.clone();
        let compositor = publisher_context.compositor.clone();
        if !backend.runtime.owns_configuration_session(&session) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Native display lifecycle owner differs from the backend",
            ));
        }
        if !Rc::ptr_eq(&publisher_context.outputs, &backend.runtime.outputs) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Native publisher must own the backend's actual outputs",
            ));
        }
        let event_loop = publisher_context.event_loop.clone();
        let snapshot = manager.hardware().ok_or(io::ErrorKind::NotFound)?;
        let mut identity = DisplayIdentity::default();
        identity.seed(&snapshot.displays);
        identity.remember_persistent_keys(
            &DisplayPreferences::new(preferences_path.clone()).persistent_keys(),
        );
        let globals = NativeWaylandGlobals::from_backend(
            &publisher_context.server,
            &backend,
            &manager,
            &publisher_context.windows,
        )?;
        // Source enables experimental HDR only after verified color protocol registration.
        let policy = Rc::new(RefCell::new(NativeColorPowerPolicy {
            secure_scanout: session.is_blocked(),
            experimental_hdr_enabled: globals.color_management_enabled(),
            carry_over_while_secure: login,
            ..Default::default()
        }));
        publisher_context.policy = policy.clone();
        // Advisory only: capture the existing weak layer observation before
        // moving the publisher context. Failure does not gate native startup.
        let geometry_observation = publisher_context
            .server
            .with_state(|state| state.layer_geometry_observation())
            .ok()
            .flatten();
        let publisher = NativeOutputPublisher::new(publisher_context);
        publisher.set_startup_cover(startup_cover, !login)?;
        let color_changed: Rc<Signal<()>> = Rc::new(Signal::default());
        let configure: ConfigureHandler = Rc::new({
            let backend = Rc::downgrade(&backend);
            let policy = Rc::downgrade(&policy);
            let manager = manager.clone();
            move |request, mode, operation| {
                let (Some(backend), Some(policy)) = (backend.upgrade(), policy.upgrade()) else {
                    return busy();
                };
                let Ok(mut policy) = policy.try_borrow_mut() else {
                    return busy();
                };
                let Some(hardware) = manager.hardware() else {
                    return ConfigurationResult {
                        error: DisplayError {
                            code: DisplayErrorCode::Unavailable,
                            message: "No hardware snapshot".into(),
                            affected_displays: vec![],
                        },
                        ..Default::default()
                    };
                };
                let revision = manager.applied().map_or(0, |a| a.revision);
                let epoch = backend.runtime.topology_epoch();
                let linear = Cell::new(policy.linear_buffers);
                let alternatives = RefCell::new(policy.route_alternatives.clone());
                let experimental_hdr_enabled = policy.experimental_hdr_enabled;
                let color_transform = policy.color_transform;
                let current = || {
                    operation.is_current()
                        && manager
                            .hardware()
                            .is_some_and(|h| h.topology_generation == hardware.topology_generation)
                        && backend.runtime.topology_epoch() == epoch
                };
                if let Some(result) = configure_reprobe_rescue(
                    &backend.runtime.outputs,
                    || backend.runtime.topology_epoch(),
                    &manager,
                    &mut policy,
                    operation,
                    request,
                    mode,
                    |policy, candidate, phase, proof| {
                        policy.configure_exact(
                            &backend,
                            &manager,
                            candidate,
                            phase,
                            operation,
                            Some(proof),
                        )
                    },
                ) {
                    return result;
                }
                let result = configure_with_fallback(
                    &hardware,
                    revision,
                    request,
                    mode,
                    |candidate, phase| {
                        policy.linear_buffers = linear.get();
                        policy
                            .configure_exact(&backend, &manager, candidate, phase, operation, None)
                    },
                    current,
                    || {
                        // The source first retries with a linear GBM allocation
                        // without changing connector routes. Never replace live targets.
                        let Ok(states) = native_output_states(&backend.runtime.outputs) else {
                            return false;
                        };
                        if !current() {
                            return false;
                        }
                        if can_try_linear_recovery(linear.get(), &states) {
                            linear.set(true);
                            return true;
                        }
                        if !linear.get()
                            || states.is_empty()
                            || states.iter().any(|output| output.enabled)
                        {
                            return false;
                        }
                        let changed = backend.try_next_route_alternative(
                            &mut alternatives.borrow_mut(),
                            experimental_hdr_enabled,
                            color_transform,
                            current,
                        );
                        if changed {
                            linear.set(false);
                        }
                        changed
                    },
                );
                policy.linear_buffers = linear.get();
                policy.route_alternatives = alternatives.into_inner();
                result
            }
        });
        let power_impl: PowerHandler = Rc::new({
            let backend = Rc::downgrade(&backend);
            let policy = Rc::downgrade(&policy);
            let manager = manager.clone();
            let publisher = Rc::downgrade(&publisher);
            let color_changed = color_changed.clone();
            move |displays, state| {
                let (Some(backend), Some(policy)) = (backend.upgrade(), policy.upgrade()) else {
                    return busy();
                };
                let Ok(mut policy) = policy.try_borrow_mut() else {
                    return busy();
                };
                let notifications = Cell::new(0usize);
                let changed = || notifications.set(notifications.get() + 1);
                let result = policy.set_power(&backend, &manager, displays, state, Some(&changed));
                drop(policy);
                if result.succeeded {
                    if let Some(publisher) = publisher.upgrade() {
                        publisher.request_power_color_refresh();
                    }
                }
                for _ in 0..notifications.get() {
                    color_changed.emit(());
                }
                result
            }
        });
        let wake = NativeWakeRetry::new(
            &event_loop,
            Rc::new({
                let policy = Rc::downgrade(&policy);
                move || {
                    let policy = policy.upgrade()?;
                    let policy = policy.try_borrow().ok()?;
                    Some(policy.wake_on_input.iter().cloned().collect())
                }
            }),
            power_impl.clone(),
        );
        let power: PowerHandler = Rc::new({
            let wake = Rc::downgrade(&wake);
            move |displays, state| {
                let result = power_impl(displays, state);
                if result.succeeded {
                    if let Some(wake) = wake.upgrade() {
                        wake.reset_if_empty();
                    }
                }
                result
            }
        });
        let activity = input.user_activity.connect({
            let wake = Rc::downgrade(&wake);
            move |_| {
                if let Some(wake) = wake.upgrade() {
                    wake.activity();
                }
            }
        });
        let display_input: Rc<dyn DisplayInput> = manager.clone();
        input.set_display_manager(Some(&display_input));
        let delegate = CallbackNativeDisplayDelegate::new(
            &event_loop,
            snapshot,
            Some(&session),
            Some(configure),
            Some(power),
        );
        let controller = DisplayConfigurationController::new(
            &event_loop,
            manager.clone(),
            delegate.clone(),
            DisplayPreferences::new(preferences_path.clone()),
        );
        let this = Rc::new_cyclic(|weak: &Weak<Self>| {
            let startup_frame = compositor.frame_started().connect({
                let weak = weak.clone();
                move |_| {
                    if let Some(owner) = weak.upgrade() {
                        owner.startup_frame();
                    }
                }
            });
            let topology = DisplayTopologyCoordinator::new_with_probe(
                &event_loop,
                manager.clone(),
                delegate.clone(),
                controller.clone(),
                Rc::new({
                    let weak = weak.clone();
                    move || weak.upgrade().and_then(|owner| owner.reprobe_existing())
                }),
                DisplayPreferences::new(preferences_path.clone()),
            );
            let invalidated = backend.runtime.outputs_invalidated.connect({
                let topology = Rc::downgrade(&topology);
                move |_| {
                    if let Some(topology) = topology.upgrade() {
                        topology.invalidate();
                    }
                }
            });
            // Like the source's posted hdrRenderFailed notification, never
            // recreate a native target from inside an output draw callback.
            let hdr_render_failed = backend.runtime.hdr_render_failed.connect({
                let weak = weak.clone();
                let event_loop = event_loop.clone();
                move |(epoch, head)| {
                    let weak = weak.clone();
                    event_loop.post(move |_| {
                        if let Some(owner) = weak.upgrade() {
                            owner.recover_failed_hdr(epoch, head);
                        }
                    });
                }
            });
            // The source subscribes to both immediate snapshot invalidation
            // and the monitor's coalesced reprobe event. One monitor covers
            // all devices owned by the primary, avoiding duplicate watchers.
            let monitor = DrmHotplugMonitor::new(&event_loop);
            monitor.set_content_protection_resolver(Some(Rc::new({
                let backend = Rc::downgrade(&backend);
                move |path, id| {
                    let Some(backend) = backend.upgrade() else {
                        return false;
                    };
                    let secondary = backend.backend.secondary_devices();
                    std::iter::once(&backend.backend.primary)
                        .chain(secondary.iter().map(Rc::as_ref))
                        .find(|device| device.path == path)
                        .is_some_and(|device| device.is_content_protection_property(id))
                }
            })));
            let emit_invalidation =
                |runtime: Weak<crate::core::native_session_runtime::NativeSessionRuntime>| {
                    move |_| {
                        if let Some(runtime) = runtime.upgrade() {
                            runtime.invalidate_outputs();
                        }
                    }
                };
            let hotplug_subscriptions = vec![
                monitor
                    .snapshots_invalidated
                    .connect(emit_invalidation(Rc::downgrade(&backend.runtime))),
                monitor
                    .reprobe_requested
                    .connect(emit_invalidation(Rc::downgrade(&backend.runtime))),
            ];
            if !monitor.start() {
                crate::core::logging::cf_drm().log(
                    crate::core::logging::LogLevel::Warning,
                    |log| {
                        log.append("DRM hotplug monitor unavailable");
                    },
                );
            }
            let service = DisplayConfigService::new(
                &event_loop,
                manager.clone(),
                controller.clone(),
                Rc::new({
                    let backend = Rc::downgrade(&backend);
                    move || {
                        backend
                            .upgrade()
                            .is_some_and(|backend| backend.backend.session.is_active())
                    }
                }),
            );
            if let Some(source) = geometry_observation {
                service.attach_geometry_observation(source);
            }
            let color_notification = color_changed.connect({
                let service = Rc::downgrade(&service);
                let feedback = globals
                    .dmabuf
                    .as_ref()
                    .map(|dmabuf| Rc::downgrade(dmabuf.manager()));
                move |_| {
                    if let Some(service) = service.upgrade() {
                        service.notify_output_color_changed(String::new());
                    }
                    if let Some(manager) = feedback.as_ref().and_then(Weak::upgrade) {
                        manager.refresh_scanout_tranches();
                    }
                }
            });
            service.set_hdr_handlers(
                Some(Rc::new({
                    let weak = weak.clone();
                    move |id| {
                        weak.upgrade()
                            .map_or_else(HdrOutputState::default, |owner| owner.hdr_state(id))
                    }
                })),
                Some(Rc::new({
                    let weak = weak.clone();
                    move |id, enabled| {
                        weak.upgrade()
                            .map_or_else(HdrRequestResult::default, |owner| {
                                owner.set_hdr_enabled(id, enabled)
                            })
                    }
                })),
            );
            service.set_night_light_handler(Some(Rc::new({
                let weak = weak.clone();
                move |strength, duration| {
                    if let Some(owner) = weak.upgrade() {
                        owner.night_light.animate_to(strength, i64::from(duration));
                    }
                }
            })));
            let weak = weak.clone();
            let night_light = NightLight::new(
                &event_loop,
                Rc::new(move |transform| {
                    if let Some(owner) = weak.upgrade() {
                        owner.set_color_transform(transform);
                    }
                }),
            );
            Self {
                backend,
                policy,
                publisher,
                controller,
                delegate,
                night_light,
                globals,
                service,
                topology,
                identity: RefCell::new(identity),
                color_changed,
                _color_notification: color_notification,
                manager,
                session,
                event_loop,
                preferences_path,
                observer: RefCell::new(None),
                observer_id: Cell::new(None),
                _invalidated: invalidated,
                _hdr_render_failed: hdr_render_failed,
                hotplug_monitor: monitor,
                _hotplug_subscriptions: hotplug_subscriptions,
                _wake: wake,
                _activity: activity,
                _startup_frame: startup_frame,
                startup_restore_posted: Cell::new(false),
                pending_color: Cell::new(None),
                color_posted: Cell::new(false),
            }
        });
        let observer: Rc<dyn SessionObserver> = Rc::new(ColorSessionObserver(Rc::downgrade(&this)));
        this.observer_id
            .set(Some(this.session.add_observer(&observer)));
        this.observer.replace(Some(observer));
        if !login {
            this.service.attach_ordinary_ui_observation(&this.session);
        }
        Ok(this)
    }
    /// Source initial recovery candidate uses the same preferences and
    /// native topology policy, then the existing display controller runs
    /// TEST_ONLY and commit; publisher is called by applied state only.
    pub fn start_initial(&self) -> io::Result<Option<String>> {
        let hardware = self.manager.hardware().ok_or(io::ErrorKind::NotFound)?;
        if hardware.displays.is_empty() {
            return Ok(None);
        }
        let mut revision = self.manager.applied().map_or(0, |a| a.revision);
        // The source publishes an empty recovery baseline before its first
        // actual configure. Native bind_initial only made provisional models;
        // leaving those nonempty would misclassify saved startup HDR as a
        // fresh enable (and reject the otherwise valid initial request).
        let initial_pending = self
            .policy
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?
            .startup_cover_showing;
        if initial_pending
            && self
                .manager
                .applied()
                .is_none_or(|a| !a.logical_displays.is_empty())
        {
            revision = revision.wrapping_add(1);
            let mut empty = AppliedConfiguration {
                compositor_instance_id: hardware.compositor_instance_id.clone(),
                topology_generation: hardware.topology_generation,
                revision,
                physical_displays: hardware.displays.clone(),
                ..Default::default()
            };
            for physical in &mut empty.physical_displays {
                physical.current_mode = None;
            }
            let mut error = DisplayError::default();
            if !self.manager.install_applied(empty, Some(&mut error)) {
                return Err(io::Error::other(format!(
                    "Native initial display baseline failed: {}",
                    error.message
                )));
            }
        }
        let request = source_topology_candidate(
            &hardware,
            revision,
            None,
            &DisplayPreferences::new(self.preferences_path.clone()),
        );
        Ok(Some(self.controller.restore_startup(&request)))
    }
    fn startup_frame(self: &Rc<Self>) {
        let restore = {
            let Ok(mut policy) = self.policy.try_borrow_mut() else {
                return;
            };
            if policy.startup_cover_showing {
                return;
            }
            std::mem::take(&mut policy.startup_color_pending)
        };
        self.publisher.finish_startup_dock();
        if restore {
            self.post_startup_color_restore();
        }
    }
    fn post_startup_color_restore(self: &Rc<Self>) {
        if self.startup_restore_posted.replace(true) {
            return;
        }
        // The source posts this from beginFrame: restoring HDR may replace
        // this very KMS render target, which is illegal inside its callback.
        let weak = Rc::downgrade(self);
        self.event_loop.post(move |_| {
            let Some(owner) = weak.upgrade() else {
                return;
            };
            owner.startup_restore_posted.set(false);
            if owner.backend.runtime.is_stopped() {
                return;
            }
            let Ok(mut policy) = owner.policy.try_borrow_mut() else {
                owner.post_startup_color_restore();
                return;
            };
            if !owner.controller.can_change_output_color_mode() {
                // Do not replace a target during a new display preview or
                // reprobe. The next source begin-frame retries after that
                // transaction publishes its actual layout.
                policy.startup_color_pending = true;
                return;
            }
            // A lock or Night Light keeps the requested color suspended; the
            // existing source unlock/neutral-transform callbacks restore it.
            let changed = || owner.refresh_color_later();
            policy.restore_suspended_color(&NativeHdrBackendRef {
                backend: &owner.backend,
                manager: &owner.manager,
                color_changed: Some(&changed),
            });
        });
    }

    /// Source current-device reprobe, invoked by the source topology
    /// coordinator after any pending native configuration completes. All
    /// replacement EGL/GBM targets and callback owners are prepared before
    /// retiring a still-working route. The coordinator installs the new
    /// hardware snapshot and empty baseline, then tests/commits its layout.
    pub(super) fn reprobe_existing(&self) -> Option<ProbeOutcome> {
        let hardware = self.manager.hardware()?;
        if self.controller.busy()
            || self.manager.is_publishing()
            || self.backend.runtime.is_stopped()
            || !self.backend.backend.session.is_active()
        {
            return None;
        }
        let mut policy = self.policy.try_borrow_mut().ok()?;
        let refresh = match self.backend.backend.plan_secondary_refresh() {
            Ok(refresh) => refresh,
            Err(_) => {
                drop(policy);
                return None;
            }
        };
        policy.linear_buffers = false;
        policy.route_alternatives.clear();
        self.publisher.withdraw_cursor();
        let old = self.backend.runtime.outputs.heads();
        let old_hdr = old
            .iter()
            .filter_map(|head| {
                head.output
                    .runtime
                    .inspect(|driver| driver.hdr_active())
                    .ok()
                    .filter(|active| *active)
                    .map(|_| DisplayId::new(head.output.binding.model().display_id))
            })
            .collect::<Vec<_>>();
        let removed_head = |head: &super::native_initial_outputs::NativeBoundHead| {
            refresh
                .removed
                .iter()
                .any(|device| device.path.to_string_lossy() == head.device.path)
        };
        let removed_any = old.iter().any(|head| removed_head(head));
        // A physically disappeared card cannot execute KMS requests. Stop
        // its reader first, then release its output owners. The source seat
        // fd stays alive in Rust until the last borrowed owner drops.
        for device in &refresh.removed {
            device.importer.invalidate_removed_device();
            device.page_flips.stop_removed_device();
        }
        for head in old.iter().filter(|head| removed_head(head)) {
            if head.output.runtime.retire_removed_device().is_err() {
                drop(policy);
                self.manager.clear_applied(hardware.topology_generation);
                return None;
            }
        }
        let prepared = match NativePreparedReprobe::prepare(&self.backend, &refresh) {
            Ok(prepared) => prepared,
            Err(error) => {
                crate::core::logging::cf_drm().log(
                    crate::core::logging::LogLevel::Warning,
                    |log| {
                        log.append(&format!("Native reprobe preparation failed: {error}"));
                    },
                );
                drop(policy);
                if removed_any {
                    self.manager.clear_applied(hardware.topology_generation);
                }
                return None;
            }
        };
        let identity = self.identity.borrow().clone();
        let staged = match prepared.stage(&old, removed_head, identity, |heads, identity| {
            self.backend.bind_reprobe_heads(
                heads,
                identity,
                &hardware,
                policy.experimental_hdr_enabled,
                policy.color_transform,
            )
        }) {
            Ok(staged) => staged,
            Err(_) => {
                drop(policy);
                if removed_any {
                    self.manager.clear_applied(hardware.topology_generation);
                }
                return None;
            }
        };
        let current = |epoch| {
            !self.backend.runtime.is_stopped()
                && self.backend.backend.session.is_active()
                && self.backend.runtime.topology_epoch() == epoch
        };
        let retired = match staged.retire(&self.backend.runtime.outputs, current) {
            Ok(retired) => retired,
            Err(failure) => {
                // An irreversible retirement may already have stopped a route
                // even if later KMS work was rejected. Hold unproven owners and
                // never advertise the stale physical layout as applied.
                drop(policy);
                if removed_any || failure == ReprobeRetirementFailure::RetirementStarted {
                    self.manager.clear_applied(hardware.topology_generation);
                }
                return None;
            }
        };
        if !current(retired.epoch) || self.publisher.replace_outputs(retired.replacement).is_err() {
            drop(policy);
            self.manager.clear_applied(hardware.topology_generation);
            return None;
        }
        self.backend
            .backend
            .replace_secondary_devices(retired.secondary_devices);
        self.backend.runtime.rebind_head_subscriptions();
        self.identity.replace(retired.identity);
        reconcile_reprobed_policy(&mut policy, &retired.hardware, &old_hdr);
        drop(policy);
        self._wake.reset_if_empty();
        if !old_hdr.is_empty() {
            self.refresh_color_later();
        }
        // Publication/bind callbacks can supersede the accepted hardware
        // result. Keep that result, but never mint fresh rescue evidence for
        // a replaced native generation.
        let reprobe = (self.backend.runtime.topology_epoch() == retired.epoch
            && self.backend.runtime.configuration_authority()())
        .then(|| {
            ReprobeReceipt::bound(
                &retired.hardware,
                &self.backend.runtime.outputs,
                retired.epoch,
            )
        });
        Some(ProbeOutcome {
            hardware: retired.hardware,
            reprobe,
        })
    }
    /// Register the already-built service on the host's authorized session
    /// bus, after native display initialization as in CompositorShell::initDisplay.
    pub fn register_service(&self, connection: Connection, service_name: &str) -> bool {
        self.service.register_service(connection, service_name)
    }
    pub fn hdr_state(&self, id: &super::display_types::DisplayId) -> HdrOutputState {
        self.policy.try_borrow().map_or_else(
            |_| HdrOutputState {
                detail: "Native display policy is busy".into(),
                ..Default::default()
            },
            |policy| {
                policy.hdr_state(
                    &NativeHdrBackendRef {
                        backend: &self.backend,
                        manager: &self.manager,
                        color_changed: None,
                    },
                    id,
                )
            },
        )
    }
    pub fn set_hdr_enabled(
        &self,
        id: &super::display_types::DisplayId,
        enabled: bool,
    ) -> HdrRequestResult {
        let Ok(mut policy) = self.policy.try_borrow_mut() else {
            return HdrRequestResult {
                accepted: false,
                state: HdrOutputState {
                    detail: "Native display policy is busy".into(),
                    ..Default::default()
                },
            };
        };
        let changed = Cell::new(false);
        let notify = || changed.set(true);
        let result = policy.set_hdr_enabled(
            &NativeHdrBackendRef {
                backend: &self.backend,
                manager: &self.manager,
                color_changed: Some(&notify),
            },
            id,
            enabled,
        );
        drop(policy);
        if changed.get() {
            self.publisher.request_power_color_refresh();
            self.color_changed.emit(());
        }
        result
    }
    fn recover_failed_hdr(
        self: &Rc<Self>,
        epoch: u64,
        receipt: Weak<super::native_initial_outputs::NativeBoundHead>,
    ) {
        let Some(head) = receipt.upgrade() else {
            return;
        };
        let retry = || {
            let weak = Rc::downgrade(self);
            let receipt = receipt.clone();
            self.event_loop.post(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.recover_failed_hdr(epoch, receipt);
                }
            });
        };
        match self.backend.runtime.hdr_failure_current(epoch, &head) {
            Ok(true) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                retry();
                return;
            }
            _ => return,
        }
        let Ok(mut policy) = self.policy.try_borrow_mut() else {
            retry();
            return;
        };
        let id = DisplayId::new(head.output.binding.model().display_id);
        let changed = || self.refresh_color_later();
        let result = policy.hdr_render_failed(
            &NativeHdrBackendRef {
                backend: &self.backend,
                manager: &self.manager,
                color_changed: Some(&changed),
            },
            &id,
        );
        drop(policy);
        if result == Some(false)
            && self.backend.runtime.topology_epoch() == epoch
            && !self.backend.runtime.is_stopped()
            && self.backend.backend.session.is_active()
        {
            // Source invalidateOutputsLater: even when rollback succeeded,
            // SDR could not be established. A RollbackFailed transaction
            // already requested recovery, so avoid double invalidation.
            self.backend.runtime.invalidate_outputs();
        }
    }
    fn refresh_color_later(&self) {
        let publisher = Rc::downgrade(&self.publisher);
        let changed = Rc::downgrade(&self.color_changed);
        self.event_loop.post(move |_| {
            if let Some(publisher) = publisher.upgrade() {
                publisher.request_power_color_refresh();
            }
            if let Some(changed) = changed.upgrade() {
                changed.emit(());
            }
        });
    }
    pub fn set_color_transform(self: &Rc<Self>, transform: ColorTransform) {
        self.pending_color.set(Some(transform));
        self.apply_pending_color();
    }
    fn apply_pending_color(self: &Rc<Self>) {
        let Ok(mut policy) = self.policy.try_borrow_mut() else {
            // The final neutral animation step must not disappear during a
            // native transaction; yield until policy becomes available, keeping
            // the most recent source Night Light transform.
            if !self.color_posted.replace(true) {
                let weak = Rc::downgrade(self);
                self.event_loop.post(move |_| {
                    if let Some(owner) = weak.upgrade() {
                        owner.color_posted.set(false);
                        owner.apply_pending_color();
                    }
                });
            }
            return;
        };
        let Some(transform) = self.pending_color.take() else {
            return;
        };
        let changed = || self.refresh_color_later();
        policy.set_color_transform(
            &NativeHdrBackendRef {
                backend: &self.backend,
                manager: &self.manager,
                color_changed: Some(&changed),
            },
            transform,
        );
    }
    fn secure_changed(self: &Rc<Self>, secure: bool) {
        if let Ok(mut policy) = self.policy.try_borrow_mut() {
            let changed = || self.refresh_color_later();
            policy.set_secure_scanout(
                &NativeHdrBackendRef {
                    backend: &self.backend,
                    manager: &self.manager,
                    color_changed: Some(&changed),
                },
                secure,
            );
        } else {
            // Session policy already applied the secure KMS barrier. Defer
            // its HDR transition until the active transaction releases state.
            let weak = Rc::downgrade(self);
            self.event_loop.post(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.secure_changed(owner.session.is_blocked());
                }
            });
        }
    }
}
impl Drop for NativeDisplayController {
    fn drop(&mut self) {
        if let Some(id) = self.observer_id.take() {
            self.session.remove_observer(id);
        }
        self.service.detach_ordinary_ui_observation();
    }
}
