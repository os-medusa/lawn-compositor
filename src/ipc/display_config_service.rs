// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/cros_display_config.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
#![allow(non_snake_case)] // Preserve source D-Bus argument names in introspection.
use super::{
    display_dbus_types as wire,
    local_dispatch::{LocalEndpoint, LocalProxy},
};
use crate::{
    display::{
        display_configuration_controller::DisplayConfigurationController,
        display_manager::DisplayManager,
        display_types::*,
        hdr_state::{HdrOutputState, HdrRequestResult},
        native_display_delegate::PowerState,
        night_light_policy::{NightLightChangeError, NightLightConfig, NightLightState},
    },
    session::session_controller::SessionController,
    wayland::protocols::layer_shell::{
        LayerGeometryObservation, LayerGeometrySample, SettledRestingGeometry,
    },
};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Match, MatchRule, Object},
    event_loop::{EventLoop, LoopHandle},
    json::Value,
    signal::{Signal, Subscription},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fmt,
    rc::{Rc, Weak},
    sync::{
        Arc, Weak as SyncWeak,
        atomic::{AtomicBool, Ordering},
    },
};
use zbus::{
    message::Header,
    names::ErrorName,
    object_server::{ResponseDispatchNotifier, SignalEmitter},
};
pub const SERVICE: &str = "ru.medusium.lawn.DisplayConfig";
pub const PATH: &str = "/ru/medusium/lawn/DisplayConfig";
pub const INTERFACE: &str = "ru.medusium.lawn.DisplayConfig1";
const UNAUTHORIZED: &str = "ru.medusium.lawn.DisplayConfig1.Error.Unauthorized";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const STALE: &str = "ru.medusium.lawn.DisplayConfig1.Error.StaleConfiguration";
#[derive(Debug, Clone)]
pub struct ServiceError {
    pub name: &'static str,
    pub message: String,
}
impl ServiceError {
    fn new(name: &'static str, message: &str) -> Self {
        Self {
            name,
            message: message.into(),
        }
    }
    fn unavailable() -> Self {
        Self::new(
            "org.freedesktop.DBus.Error.Failed",
            "Display service is unavailable",
        )
    }
}
impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}
impl std::error::Error for ServiceError {}
impl zbus::DBusError for ServiceError {
    fn create_reply(&self, call: &Header<'_>) -> zbus::Result<zbus::Message> {
        zbus::Message::error(call, self.name())?.build(&(self.message.as_str(),))
    }
    fn name(&self) -> ErrorName<'_> {
        ErrorName::try_from(self.name).expect("source error name")
    }
    fn description(&self) -> Option<&str> {
        Some(&self.message)
    }
}
type Result<T> = std::result::Result<T, ServiceError>;
pub type NightLightHandler = Rc<dyn Fn(f64, u32)>;
pub type NightLightRead = Rc<dyn Fn() -> NightLightState>;
pub type NightLightConfigure =
    Rc<dyn Fn(u64, NightLightConfig) -> std::result::Result<u64, NightLightChangeError>>;
type NightLightWire = (
    String,
    String,
    u64,
    bool,
    bool,
    bool,
    u32,
    u32,
    u32,
    u32,
    bool,
    u32,
    u32,
    u32,
    u32,
);
pub type ReadHdr = Rc<dyn Fn(&DisplayId) -> HdrOutputState>;
pub type WriteHdr = Rc<dyn Fn(&DisplayId, bool) -> HdrRequestResult>;

/// Private publication state for advisory resting geometry, owned by the
/// existing service. Never a second display manager or a configuration token.
enum GeometryPhase {
    Unavailable,
    Pending,
    Ready(SettledRestingGeometry),
}
struct GeometryPublication {
    revision: u64,
    phase: GeometryPhase,
    source: Option<LayerGeometryObservation>,
    subscription: Subscription,
    prepare: Option<u64>,
}
impl Default for GeometryPublication {
    fn default() -> Self {
        Self {
            revision: 1,
            phase: GeometryPhase::Unavailable,
            source: None,
            subscription: Subscription::default(),
            prepare: None,
        }
    }
}
impl GeometryPublication {
    fn advance_revision(&mut self) {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("geometry revision exhaustion");
    }
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GeometrySnapshot {
    pub revision: u64,
    pub ready: Option<SettledRestingGeometry>,
}

/// Ordinary UI observation only. The opaque private session stamp is read
/// solely to detect real lifecycle changes; no secure/route epoch is exported.
struct OrdinaryUiSource {
    session: Weak<SessionController>,
    instance: String,
    seat: String,
    lifecycle_stamp: u64,
}

#[derive(Default)]
struct OrdinaryUiPublication {
    source: Option<OrdinaryUiSource>,
    revision: u64,
    hint_queued: bool,
    exhausted: bool,
}

impl OrdinaryUiPublication {
    fn advance(&mut self) {
        if let Some(next) = self.revision.checked_add(1) {
            self.revision = next;
        } else {
            // Observation exhaustion must not change the session or its
            // lock/presentation policy. Withhold this read-only observation.
            self.exhausted = true;
            self.source = None;
        }
    }
}

/// Wire values are advisory, not admission, input, visibility or presentation
/// receipts. Unknown also covers an unavailable native observation.
#[repr(u32)]
enum OrdinaryUiStatus {
    Unknown = 0,
    CoveredOrInactive = 1,
    OrdinaryCurrentAdvisory = 2,
}

type OrdinaryUiLifecycle = (String, String, u64, u32);

/// The actual registered production bus endpoint, not an endpoint supplied
/// by a client or selected by a second connection.
struct PublisherRegistration {
    bus_guid: String,
    unique_owner: String,
    live: Arc<AtomicBool>,
    ready: SyncWeak<AtomicBool>,
}

/// Kept by the existing owner watcher. Never reset to live on reacquisition.
struct PublisherWatch {
    live: Arc<AtomicBool>,
    unique_owner: String,
    wake: LoopHandle,
}
impl PublisherWatch {
    fn observe_owner_change(&self, name: &str, old: &str, new: &str) {
        if (name == SERVICE || name == self.unique_owner)
            && old == self.unique_owner
            && new != self.unique_owner
        {
            self.invalidate();
        }
    }

    fn invalidate(&self) -> bool {
        if !self.live.swap(false, Ordering::AcqRel) {
            return false;
        }
        // Wake the existing owner loop once so its normal prepare hooks
        // reconcile the terminal observation even when the scene is idle.
        // The posted task carries no authority, service or role state.
        let _ = self.wake.post(|_| {});
        true
    }
}
impl Drop for PublisherWatch {
    fn drop(&mut self) {
        self.invalidate();
    }
}

/// Negative lifetime observation for an original native registration
/// while the Shell plan waits for the actual ordinary session to become
/// active. It has no labels, active lifecycle proof, bus owner API or
/// operation/role grant. The strict publisher observation is still required.
pub(crate) struct DisplayConfigRegistrationLifetime {
    service: Weak<DisplayConfigService>,
    session: Weak<SessionController>,
    registration: SyncWeak<AtomicBool>,
    terminal: Cell<bool>,
}

impl DisplayConfigRegistrationLifetime {
    pub(crate) fn registration_live(&self) -> bool {
        if self.terminal.get() {
            return false;
        }
        let current = self
            .service
            .upgrade()
            .zip(self.session.upgrade())
            .is_some_and(|(service, session)| {
                service
                    .publisher
                    .borrow()
                    .as_ref()
                    .is_some_and(|registration| {
                        SyncWeak::ptr_eq(&self.registration, &Arc::downgrade(&registration.live))
                            && service.publisher_registration_live(registration, &session)
                    })
            });
        if !current {
            self.terminal.set(true);
        }
        current
    }

    /// Compare only with an independently obtained strict active observation;
    /// the pending registration witness cannot produce one.
    pub(crate) fn matches_active(&self, active: &DisplayConfigPublisherObservation) -> bool {
        self.registration_live()
            && Weak::ptr_eq(&self.service, &active.service)
            && Weak::ptr_eq(&self.session, &active.session)
            && SyncWeak::ptr_eq(&self.registration, &active.registration)
            && active.is_current()
    }
}

/// Advisory correlation only: no service connection, authority, role grant
/// or session owner is retained by this observation.
#[derive(Clone)]
pub(crate) struct DisplayConfigPublisherObservation {
    service: Weak<DisplayConfigService>,
    session: Weak<SessionController>,
    registration: SyncWeak<AtomicBool>,
    bus_guid: String,
    unique_owner: String,
    instance: String,
    seat: String,
    lifecycle_revision: u64,
    terminal: Rc<Cell<bool>>,
    registration_terminal: Rc<Cell<bool>>,
}

impl DisplayConfigPublisherObservation {
    pub(crate) fn bus_guid(&self) -> &str {
        &self.bus_guid
    }
    pub(crate) fn unique_owner(&self) -> &str {
        &self.unique_owner
    }
    pub(crate) fn instance(&self) -> &str {
        &self.instance
    }
    pub(crate) fn seat(&self) -> &str {
        &self.seat
    }
    pub(crate) fn lifecycle_revision(&self) -> u64 {
        self.lifecycle_revision
    }

    /// The original registered service is still locally live, irrespective
    /// of ordinary lifecycle revisions or an in-progress display publication.
    /// Retaining this witness is not scope, admission or a role grant. The
    /// actual role/session owner independently checks its own lifecycle.
    pub(crate) fn registration_live(&self) -> bool {
        if self.registration_terminal.get() {
            return false;
        }
        let current = self
            .service
            .upgrade()
            .zip(self.session.upgrade())
            .is_some_and(|(service, session)| {
                let publisher = service.publisher.borrow();
                publisher.as_ref().is_some_and(|registration| {
                    SyncWeak::ptr_eq(&self.registration, &Arc::downgrade(&registration.live))
                        && registration.bus_guid == self.bus_guid
                        && registration.unique_owner == self.unique_owner
                        && service.publisher_registration_live(registration, &session)
                })
            });
        if !current {
            self.registration_terminal.set(true);
        }
        current
    }

    /// Never refresh this particular observation after source loss. A new
    /// current owner-turn read may create a distinct observation.
    pub(crate) fn is_current(&self) -> bool {
        if self.terminal.get() || !self.registration_live() {
            self.terminal.set(true);
            return false;
        }
        let current = self.service.upgrade().is_some_and(|service| {
            service
                .read_ordinary_ui(|instance, seat, revision, status| {
                    matches!(status, OrdinaryUiStatus::OrdinaryCurrentAdvisory)
                        && self.instance == instance
                        && self.seat == seat
                        && self.lifecycle_revision == revision
                })
                .is_ok_and(|current| current)
        }) && self.registration_live();
        if !current {
            self.terminal.set(true);
        }
        current
    }
}

pub struct DisplayConfigService {
    manager: Rc<DisplayManager>,
    controller: Rc<DisplayConfigurationController>,
    session_active: Rc<dyn Fn() -> bool>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    connection: RefCell<Option<Connection>>,
    service_name: RefCell<String>,
    object: RefCell<Option<Object<WireService>>>,
    owner_changes: RefCell<Match>,
    publisher: RefCell<Option<PublisherRegistration>>,
    _subscriptions: Vec<Subscription>,
    night_light: RefCell<Option<NightLightHandler>>,
    night_light_read: RefCell<Option<NightLightRead>>,
    night_light_configure: RefCell<Option<NightLightConfigure>>,
    read_hdr: RefCell<Option<ReadHdr>>,
    write_hdr: RefCell<Option<WriteHdr>>,
    geometry: RefCell<GeometryPublication>,
    geometry_loop: Weak<EventLoop>,
    geometry_published: Signal<u64>,
    ordinary_ui: RefCell<OrdinaryUiPublication>,
    #[cfg(test)]
    geometry_prepare_calls: std::cell::Cell<usize>,
}
fn unavailable_hdr() -> HdrOutputState {
    HdrOutputState {
        detail: "HDR is unavailable on this backend".into(),
        ..Default::default()
    }
}
fn object<const N: usize>(items: [(&str, Value); N]) -> Value {
    Value::object(
        items
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}
fn text(value: impl Into<String>) -> Value {
    Value::String(value.into())
}
fn number(value: i32) -> Value {
    Value::Number(f64::from(value))
}
impl DisplayConfigService {
    pub fn new(
        ev: &Rc<EventLoop>,
        manager: Rc<DisplayManager>,
        controller: Rc<DisplayConfigurationController>,
        session_active: Rc<dyn Fn() -> bool>,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak: &Weak<Self>| {
            let w = weak.clone();
            let changed = manager
                .displays_changed
                .connect(move |(generation, revision)| {
                    if let Some(this) = w.upgrade() {
                        this.emit("StateChanged", &(generation, revision));
                    }
                });
            // Every accepted native install has a real uncertain publication
            // interval, even if its final geometry is byte-identical; withdraw
            // that observation conservatively. Direct record_hdr_preference
            // only emits displays_changed and changes correlation, not the
            // resting geometry epoch. Do not infer this for a whole modeset
            // or an HDR operation that actually installs configuration.
            let w = weak.clone();
            let geometry_dirty = manager.display_change_started.connect(move |_| {
                if let Some(this) = w.upgrade() {
                    this.invalidate_geometry();
                }
            });
            let w = weak.clone();
            let preview = controller
                .preview_changed
                .connect(move |(token, deadline)| {
                    if let Some(this) = w.upgrade() {
                        this.emit(
                            "PreviewChanged",
                            &wire::preview_changed(&this.manager, token, deadline),
                        );
                    }
                });
            let w = weak.clone();
            let operation = controller
                .operation_finished
                .connect(move |(token, result)| {
                    if let Some(this) = w.upgrade() {
                        this.emit(
                            "OperationFinished",
                            &wire::operation_finished(&this.manager, token, result),
                        );
                    }
                });
            // Publish one invalidation hint for each existing quiescent
            // source-cache observation. The signal contains no geometry and
            // does not create a second layout or revision owner.
            let geometry_published = Signal::default();
            let w = weak.clone();
            let geometry_signal = geometry_published.connect(move |revision: u64| {
                if let Some(this) = w.upgrade() {
                    this.emit("UsableGeometryInvalidated", &(revision,));
                }
            });
            Self {
                manager,
                controller,
                session_active,
                endpoint: RefCell::default(),
                connection: RefCell::default(),
                service_name: RefCell::default(),
                object: RefCell::default(),
                owner_changes: RefCell::default(),
                publisher: RefCell::default(),
                _subscriptions: vec![changed, preview, operation, geometry_dirty, geometry_signal],
                night_light: RefCell::default(),
                night_light_read: RefCell::default(),
                night_light_configure: RefCell::default(),
                read_hdr: RefCell::default(),
                write_hdr: RefCell::default(),
                geometry: RefCell::default(),
                geometry_loop: Rc::downgrade(ev),
                geometry_published,
                ordinary_ui: RefCell::default(),
                #[cfg(test)]
                geometry_prepare_calls: std::cell::Cell::new(0),
            }
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this
    }
    /// Native wiring attaches the one existing layer registry, outside the
    /// Wayland server's state borrow. Missing/lost owner stays unavailable.
    pub(crate) fn attach_geometry_observation(self: &Rc<Self>, source: LayerGeometryObservation) {
        if self.geometry.borrow().source.is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let Some(subscription) = source.on_invalidated(move |_| {
            if let Some(service) = weak.upgrade() {
                service.invalidate_geometry();
            }
        }) else {
            return;
        };
        {
            let mut geometry = self.geometry.borrow_mut();
            geometry.source = Some(source);
            geometry.subscription = subscription;
        }
        self.invalidate_geometry();
    }

    fn invalidate_geometry(self: &Rc<Self>) {
        let Some(ev) = self.geometry_loop.upgrade() else {
            return;
        };
        {
            let mut geometry = self.geometry.borrow_mut();
            if geometry.source.is_none() || matches!(geometry.phase, GeometryPhase::Pending) {
                return;
            }
            geometry.advance_revision();
            geometry.phase = GeometryPhase::Pending;
            // A real source transition invalidates even an ABA that settles
            // to byte-identical geometry. Coalesce the entire pending burst.
            let weak = Rc::downgrade(self);
            geometry.prepare = Some(ev.add_prepare_hook(move |event_loop| {
                if let Some(service) = weak.upgrade() {
                    service.prepare_geometry(event_loop);
                }
            }));
        }
        // Wake once, not on every source event. A nested dispatch may still
        // be busy; its outer normal prepare runs the retained one-shot hook.
        ev.post(|_| {});
    }

    fn prepare_geometry(&self, ev: &EventLoop) {
        #[cfg(test)]
        self.geometry_prepare_calls
            .set(self.geometry_prepare_calls.get() + 1);
        let (source, revision) = {
            let geometry = self.geometry.borrow();
            if !matches!(geometry.phase, GeometryPhase::Pending) {
                return;
            }
            (geometry.source.clone(), geometry.revision)
        };
        // Sampling is pure. Neither Busy nor true lack of proof is permission
        // to reflow. Busy retains the hook without a new post or timer.
        let phase = match source.map_or(LayerGeometrySample::Unavailable, |source| {
            source.sample_for(&self.manager)
        }) {
            LayerGeometrySample::Busy => return,
            LayerGeometrySample::Unavailable => GeometryPhase::Unavailable,
            LayerGeometrySample::Ready(value) => GeometryPhase::Ready(value),
        };
        let (hook, published_revision) = {
            let mut geometry = self.geometry.borrow_mut();
            if geometry.revision != revision || !matches!(geometry.phase, GeometryPhase::Pending) {
                return;
            }
            geometry.advance_revision();
            geometry.phase = phase;
            (geometry.prepare.take(), geometry.revision)
        };
        if let Some(hook) = hook {
            ev.remove_prepare_hook(hook);
        }
        // Not a legacy StateChanged. The existing cache observer emits the
        // additive wire hint after the guard/update, never from reflow.
        self.geometry_published.emit(published_revision);
    }

    /// The caller receives current correlation metadata only while the exact
    /// published rows and owner are still proven. Pending is explicitly
    /// unavailable at its own revision. A transient mismatch at a Ready
    /// revision is a read failure, not a contradictory revisioned snapshot.
    /// No reflow, deferred drain, extra eventfd wake or publication on read.
    pub(crate) fn geometry_snapshot(&self) -> Result<GeometrySnapshot> {
        let geometry = self.geometry.borrow();
        let ready = match &geometry.phase {
            GeometryPhase::Pending => None,
            GeometryPhase::Unavailable => {
                if geometry.source.as_ref().is_some_and(|source| {
                    matches!(
                        source.sample_for(&self.manager),
                        LayerGeometrySample::Ready(_)
                    )
                }) {
                    return Err(ServiceError::unavailable());
                }
                None
            }
            GeometryPhase::Ready(published) => {
                let Some(source) = geometry.source.as_ref() else {
                    return Err(ServiceError::unavailable());
                };
                match source.sample_for(&self.manager) {
                    LayerGeometrySample::Ready(current) if published.same_geometry(&current) => {
                        Some(current)
                    }
                    _ => return Err(ServiceError::unavailable()),
                }
            }
        };
        Ok(GeometrySnapshot {
            revision: geometry.revision,
            ready,
        })
    }

    /// Maintenance of a previously qualified Wayland publisher. A source
    /// edge leaves Ready and advances the revision *before* the next
    /// publication. Do not clone/sample its rows on every loop iteration.
    pub(crate) fn retains_geometry_revision(&self, revision: u64) -> bool {
        let geometry = self.geometry.borrow();
        geometry.revision == revision
            && matches!(geometry.phase, GeometryPhase::Ready(_))
            && geometry
                .source
                .as_ref()
                .is_some_and(|source| source.retains_settlement(&self.manager))
    }

    pub(crate) fn on_geometry_published(&self, callback: impl Fn(u64) + 'static) -> Subscription {
        self.geometry_published.connect(callback)
    }

    /// Attach only from the existing native display owner after it has
    /// verified the SessionController belongs to its backend. No login or
    /// headless owner attaches this observation. Never rebind an old service.
    pub(crate) fn attach_ordinary_ui_observation(&self, session: &Rc<SessionController>) {
        if self.object.borrow().is_some() {
            return;
        }
        let Some(hardware) = self.manager.hardware() else {
            return;
        };
        if hardware.compositor_instance_id.is_empty() || hardware.seat_id.is_empty() {
            return;
        }
        let mut observation = self.ordinary_ui.borrow_mut();
        if observation.revision != 0 || observation.exhausted {
            return;
        }
        observation.source = Some(OrdinaryUiSource {
            session: Rc::downgrade(session),
            instance: hardware.compositor_instance_id,
            seat: hardware.seat_id,
            lifecycle_stamp: session.last_lifecycle_transition(),
        });
        observation.advance();
    }

    /// Existing session observer calls this after a real state/sleep/seat
    /// edge. The source stamp is never exposed or used to grant anything.
    pub(crate) fn ordinary_ui_lifecycle_changed(self: &Rc<Self>) {
        {
            let mut observation = self.ordinary_ui.borrow_mut();
            let Some(source) = observation.source.as_mut() else {
                return;
            };
            let Some(session) = source.session.upgrade() else {
                return;
            };
            let stamp = session.last_lifecycle_transition();
            if stamp == source.lifecycle_stamp {
                return;
            }
            source.lifecycle_stamp = stamp;
            observation.advance();
        }
        self.queue_ordinary_ui_hint();
    }

    /// Retire the weak observation when its native owner is dropped.
    pub(crate) fn detach_ordinary_ui_observation(self: &Rc<Self>) {
        {
            let mut observation = self.ordinary_ui.borrow_mut();
            if observation.source.take().is_none() {
                return;
            }
            observation.advance();
        }
        self.queue_ordinary_ui_hint();
    }

    fn queue_ordinary_ui_hint(self: &Rc<Self>) {
        let Some(ev) = self.geometry_loop.upgrade() else {
            return;
        };
        {
            let mut observation = self.ordinary_ui.borrow_mut();
            if observation.hint_queued {
                return;
            }
            observation.hint_queued = true;
        }
        // Coalesce through the existing owner event loop. Never emit on the
        // lock/sleep/seat callback stack, and never include the state/reason.
        let weak = Rc::downgrade(self);
        ev.post(move |_| {
            if let Some(service) = weak.upgrade() {
                let revision = {
                    let mut observation = service.ordinary_ui.borrow_mut();
                    observation.hint_queued = false;
                    observation.revision
                };
                service.emit("OrdinaryUiLifecycleInvalidated", &(revision,));
            }
        });
    }

    /// Passive owner-turn read: no state changes, wake, or security effects.
    fn ordinary_ui_lifecycle(&self) -> Result<OrdinaryUiLifecycle> {
        self.read_ordinary_ui(|instance, seat, revision, status| {
            (instance.into(), seat.into(), revision, status as u32)
        })
    }

    fn read_ordinary_ui<T>(
        &self,
        read: impl FnOnce(&str, &str, u64, OrdinaryUiStatus) -> T,
    ) -> Result<T> {
        let observation = self.ordinary_ui.borrow();
        if observation.exhausted {
            return Err(ServiceError::unavailable());
        }
        let Some(source) = observation.source.as_ref() else {
            return Ok(read(
                "",
                "",
                observation.revision,
                OrdinaryUiStatus::Unknown,
            ));
        };
        let session = source
            .session
            .upgrade()
            .ok_or_else(ServiceError::unavailable)?;
        if session.last_lifecycle_transition() != source.lifecycle_stamp
            || self.manager.is_publishing()
        {
            return Err(ServiceError::unavailable());
        }
        if !self
            .manager
            .hardware_identity_matches(&source.instance, &source.seat)
        {
            return Err(ServiceError::unavailable());
        }
        // Observe the existing native owner's condition only. Neither
        // result can authorize an external client's role or prove visibility.
        let status = if session.allows_supervised_shell() {
            OrdinaryUiStatus::OrdinaryCurrentAdvisory
        } else {
            OrdinaryUiStatus::CoveredOrInactive
        };
        Ok(read(
            &source.instance,
            &source.seat,
            observation.revision,
            status,
        ))
    }

    /// Actual registration/owner liveness only. Do not sample display
    /// geometry or the ordinary lifecycle revision here: those can be
    /// temporarily unavailable during legitimate native reflow.
    fn publisher_registration_live(
        &self,
        registration: &PublisherRegistration,
        session: &Rc<SessionController>,
    ) -> bool {
        if self.service_name.borrow().as_str() != SERVICE
            || self.object.borrow().is_none()
            || self.endpoint.borrow().is_none()
            || self.geometry_loop.upgrade().is_none()
            || self.owner_changes.borrow().is_null()
            || !registration.live.load(Ordering::Acquire)
            || !registration
                .ready
                .upgrade()
                .is_some_and(|ready| ready.load(Ordering::Acquire))
        {
            return false;
        }
        let connection = self.connection.borrow();
        let Some(native) = connection.as_ref().map(Connection::native) else {
            return false;
        };
        native.is_bus()
            && !native.is_closed()
            && native.server_guid().as_str() == registration.bus_guid
            && native
                .unique_name()
                .is_some_and(|owner| owner.as_str() == registration.unique_owner)
            && self
                .ordinary_ui
                .borrow()
                .source
                .as_ref()
                .is_some_and(|source| Weak::ptr_eq(&source.session, &Rc::downgrade(session)))
            && registration.live.load(Ordering::Acquire)
            && !native.is_closed()
    }

    /// Observe the exact registered native lifetime only, including a
    /// genuinely inactive/locked session. This does not return or weaken
    /// an active publisher observation.
    pub(crate) fn registration_lifetime(
        self: &Rc<Self>,
        session: &Rc<SessionController>,
    ) -> Option<DisplayConfigRegistrationLifetime> {
        let publisher = self.publisher.borrow();
        let registration = publisher.as_ref()?;
        if !self.publisher_registration_live(registration, session) {
            return None;
        }
        Some(DisplayConfigRegistrationLifetime {
            service: Rc::downgrade(self),
            session: Rc::downgrade(session),
            registration: Arc::downgrade(&registration.live),
            terminal: Cell::new(false),
        })
    }

    /// Read the original production registration on the compositor owner
    /// turn. No bus method, new connection, session admission, or external
    /// identity lookup. The consumer still verifies actual name ownership.
    pub(crate) fn publisher_observation(
        self: &Rc<Self>,
        session: &Rc<SessionController>,
    ) -> Option<DisplayConfigPublisherObservation> {
        let publisher = self.publisher.borrow();
        let registration = publisher.as_ref()?;
        if !self.publisher_registration_live(registration, session) {
            return None;
        }
        // Existing owner checks lifecycle stamp, stable hardware, advisory
        // instance/seat and ordinary awake/owned-seat state.
        let (instance, seat, lifecycle_revision, status) = self.ordinary_ui_lifecycle().ok()?;
        if status != OrdinaryUiStatus::OrdinaryCurrentAdvisory as u32
            || instance.is_empty()
            || seat.is_empty()
            || !self.publisher_registration_live(registration, session)
        {
            return None;
        }
        Some(DisplayConfigPublisherObservation {
            service: Rc::downgrade(self),
            session: Rc::downgrade(session),
            registration: Arc::downgrade(&registration.live),
            bus_guid: registration.bus_guid.clone(),
            unique_owner: registration.unique_owner.clone(),
            instance,
            seat,
            lifecycle_revision,
            terminal: Rc::new(Cell::new(false)),
            registration_terminal: Rc::new(Cell::new(false)),
        })
    }

    pub fn register_service(&self, connection: Connection, service_name: &str) -> bool {
        self.register_service_inner(connection, service_name, "org.freedesktop.DBus")
    }
    // The nonproduction authority address is only used by the authenticated
    // in-process peer tests. Production always queries dbus-daemon.
    fn register_service_inner(
        &self,
        connection: Connection,
        service_name: &str,
        authority: &str,
    ) -> bool {
        if service_name.is_empty() || self.object.borrow().is_some() {
            return false;
        }
        let proxy = self.endpoint.borrow().as_ref().unwrap().proxy();
        // zbus requires publishing before RequestName. Keep the transient
        // unique-name endpoint closed until ownership and the disconnect
        // watcher are established, including calls already in flight on a
        // failed registration.
        let ready = Arc::new(AtomicBool::new(false));
        let interface = WireService {
            local: proxy.clone(),
            connection: connection.clone(),
            authority: authority.into(),
            ready: ready.clone(),
        };
        let Ok(object) = async_io::block_on(Object::publish(&connection, PATH, interface)) else {
            return false;
        };
        // The same owner-change stream must already be subscribed when
        // RequestName succeeds: an immediate replacement/loss cannot fall
        // between registration and the watcher.
        let rule = MatchRule {
            sender: authority.into(),
            path: "/org/freedesktop/DBus".into(),
            interface: "org.freedesktop.DBus".into(),
            member: "NameOwnerChanged".into(),
            ..Default::default()
        };
        let Ok(mut stream) = async_io::block_on(connection.subscribe(&rule)) else {
            let _ = async_io::block_on(object.unpublish());
            return false;
        };
        let native = connection.native();
        let publisher = if service_name == SERVICE
            && authority == "org.freedesktop.DBus"
            && native.is_bus()
            && let Some(unique_name) = native.unique_name()
        {
            Some(PublisherRegistration {
                bus_guid: native.server_guid().to_string(),
                unique_owner: unique_name.as_str().to_owned(),
                live: Arc::new(AtomicBool::new(true)),
                ready: Arc::downgrade(&ready),
            })
        } else {
            None
        };
        // The watcher owns a terminal drop guard even if its task is
        // cancelled before it first polls the stream. This flag is solely
        // for publisher observation; the existing wire dispatch policy
        // and owner-disconnect effects remain separate.
        let watch = publisher.as_ref().map(|publisher| PublisherWatch {
            live: publisher.live.clone(),
            unique_owner: publisher.unique_owner.clone(),
            wake: self
                .geometry_loop
                .upgrade()
                .map(|ev| ev.handle())
                .unwrap_or_default(),
        });
        // Start draining the bounded existing stream before RequestName:
        // a full queue must not delay the reply on zbus' shared reader.
        // Until registration succeeds, only observe ownership; no controller
        // effects are posted from the transient, closed endpoint.
        let callback_ready = ready.clone();
        let slot = connection.spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Ok((name, old_owner, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                else {
                    if let Some(watch) = &watch {
                        watch.invalidate();
                    }
                    continue;
                };
                if let Some(watch) = &watch {
                    watch.observe_owner_change(&name, &old_owner, &new_owner);
                }
                if callback_ready.load(Ordering::Acquire)
                    && !old_owner.is_empty()
                    && new_owner.is_empty()
                {
                    proxy.post(move |service| service.controller.owner_disconnected(&name));
                }
            }
            drop(watch);
        });
        if !async_io::block_on(connection.request_name(service_name)).unwrap_or(false) {
            drop(slot);
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.connection.replace(Some(connection));
        self.object.replace(Some(object));
        self.service_name.replace(service_name.into());
        self.publisher.replace(publisher);
        drop(self.owner_changes.replace(slot));
        ready.store(true, Ordering::Release);
        true
    }
    pub fn set_night_light_handler(&self, handler: Option<NightLightHandler>) {
        self.night_light.replace(handler);
    }
    pub(crate) fn set_night_light_configuration_handlers(
        &self,
        read: NightLightRead,
        configure: NightLightConfigure,
    ) {
        self.night_light_read.replace(Some(read));
        self.night_light_configure.replace(Some(configure));
    }
    fn night_light_state(&self) -> NightLightWire {
        let identity = self
            .manager
            .hardware()
            .map(|hardware| (hardware.compositor_instance_id, hardware.seat_id));
        let (instance, seat) = identity.unwrap_or_default();
        let snapshot = if instance.is_empty() || seat.is_empty() {
            NightLightState::default()
        } else {
            self.night_light_read
                .borrow()
                .clone()
                .map_or_else(NightLightState::default, |read| read())
        };
        (
            instance,
            seat,
            snapshot.revision,
            snapshot.available,
            snapshot.can_configure,
            snapshot.config.enabled,
            snapshot.config.mode,
            snapshot.config.kelvin,
            snapshot.config.start_minute,
            snapshot.config.end_minute,
            snapshot.active,
            snapshot.target_kelvin,
            snapshot.status,
            snapshot.supported_outputs,
            snapshot.requested_outputs,
        )
    }
    fn configure_night_light(
        &self,
        instance: &str,
        revision: u64,
        config: NightLightConfig,
    ) -> Result<u64> {
        if !config.valid() {
            return Err(ServiceError::new(
                INVALID_ARGS,
                "Invalid Night Light preference",
            ));
        }
        if instance.is_empty()
            || self
                .manager
                .hardware()
                .is_none_or(|hardware| hardware.compositor_instance_id != instance)
        {
            return Err(ServiceError::new(STALE, "Night Light owner changed"));
        }
        let handler = self
            .night_light_configure
            .borrow()
            .clone()
            .ok_or_else(ServiceError::unavailable)?;
        handler(revision, config).map_err(|error| match error {
            NightLightChangeError::Stale => {
                ServiceError::new(STALE, "Night Light preference changed")
            }
            NightLightChangeError::Invalid => {
                ServiceError::new(INVALID_ARGS, "Invalid Night Light preference")
            }
            NightLightChangeError::Unavailable => ServiceError::new(
                UNAUTHORIZED,
                "Night Light cannot be configured in the current display and session state",
            ),
            NightLightChangeError::Persistence => ServiceError::new(
                "org.freedesktop.DBus.Error.Failed",
                "Could not save Night Light preference",
            ),
        })
    }
    pub(crate) fn notify_night_light_changed(&self, revision: u64) {
        self.emit("NightLightChanged", &(revision,));
    }
    pub fn set_hdr_handlers(&self, read: Option<ReadHdr>, write: Option<WriteHdr>) {
        self.read_hdr.replace(read);
        self.write_hdr.replace(write);
    }
    fn read_hdr(&self, id: &DisplayId) -> HdrOutputState {
        let read = self.read_hdr.borrow().clone();
        read.map_or_else(unavailable_hdr, |read| read(id))
    }
    fn emit<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, member: &str, body: &B) {
        let connection = self.connection.borrow().clone();
        if let Some(connection) = connection {
            // Source emits the synchronous rejection/result before method reply.
            let _ = async_io::block_on(connection.emit_signal(PATH, INTERFACE, member, body));
        }
    }
    pub fn notify_output_color_changed(&self, id: String) {
        self.emit("OutputColorChanged", &(id,));
    }
    fn reject(&self, code: DisplayErrorCode, message: &str) -> String {
        let token = format!("rejected-{}", Uuid::generate());
        let result = ConfigurationResult {
            error: DisplayError {
                code,
                message: message.into(),
                affected_displays: vec![],
            },
            ..Default::default()
        };
        self.emit(
            "OperationFinished",
            &wire::operation_finished(&self.manager, token.clone(), result),
        );
        token
    }
    fn authorize(&self, uid: Option<u32>, require_active: bool) -> Result<()> {
        if require_active && !(self.session_active)() {
            return Err(ServiceError::new(
                UNAUTHORIZED,
                "The graphical session is inactive",
            ));
        }
        if uid != Some(rustix::process::getuid().as_raw()) {
            return Err(ServiceError::new(
                UNAUTHORIZED,
                "The caller does not own this user session",
            ));
        }
        Ok(())
    }
    fn set_power(&self, values: Vec<String>, state: u32) -> String {
        let state = match state {
            0 => PowerState::On,
            1 => PowerState::Off,
            2 => PowerState::Suspend,
            _ => {
                return self.reject(
                    DisplayErrorCode::UnsupportedProperty,
                    "The display power state is invalid",
                );
            }
        };
        self.controller.set_power(
            &values.into_iter().map(DisplayId::new).collect::<Vec<_>>(),
            state,
        )
    }
    fn docked_lid(&self, closed: bool) -> String {
        let Some(hardware) = self.manager.hardware() else {
            return self.reject(
                DisplayErrorCode::Unavailable,
                "Display hardware is unavailable",
            );
        };
        let applied = self.manager.applied();
        if closed && applied.is_none() {
            return self.reject(DisplayErrorCode::Busy, "A display change is in progress");
        }
        let mut internal = vec![];
        let mut usable_external = false;
        for physical in &hardware.displays {
            if physical.connection_type == DisplayConnectionType::Internal {
                internal.push(physical.session_id.clone());
            } else if closed && let Some(applied) = &applied {
                usable_external |= applied
                    .logical_displays
                    .iter()
                    .any(|logical| logical.has_destination(&physical.session_id));
            }
        }
        // Ordinary SetDisplayPower([]) deliberately means every display.
        // Docked mode must never forward this empty target list.
        if internal.is_empty() {
            return self.reject(
                DisplayErrorCode::UnsupportedProperty,
                "No internal display is available for docked mode",
            );
        }
        if closed && !usable_external {
            return self.reject(
                DisplayErrorCode::NoEnabledOutput,
                "No active external display is available for docked mode",
            );
        }
        self.controller.set_power(
            &internal,
            if closed {
                PowerState::Off
            } else {
                PowerState::On
            },
        )
    }
    fn get_hdr_state(&self) -> Vec<wire::HdrState> {
        self.manager.hardware().map_or(vec![], |hardware| {
            hardware
                .displays
                .iter()
                .map(|output| {
                    wire::hdr_to_wire(&output.session_id, &self.read_hdr(&output.session_id))
                })
                .collect()
        })
    }
    fn get_output_color_state(&self) -> String {
        let hardware = self.manager.hardware();
        let requested = self.controller.current_request();
        let mut outputs = vec![];
        if let Some(hardware) = &hardware {
            for output in &hardware.displays {
                let state = self.read_hdr(&output.session_id);
                let legacy = wire::hdr_to_wire(&output.session_id, &state);
                let color = requested
                    .as_ref()
                    .and_then(|requested| {
                        requested
                            .displays
                            .iter()
                            .find(|request| request.display == output.session_id)
                    })
                    .and_then(|request| request.color)
                    .unwrap_or(output.color);
                outputs.push(object([
                    ("id", text(output.session_id.value())),
                    ("connector", text(&output.connector_name)),
                    ("supported", Value::Bool(state.supported)),
                    ("requested", Value::Bool(state.requested || color.hdr)),
                    ("active", Value::Bool(state.active)),
                    ("status", text(legacy.4)),
                    ("reason", text(&state.detail)),
                    ("referenceWhite", number(color.reference_white)),
                    (
                        "effectiveReferenceWhite",
                        if state.active {
                            number(state.reference_white)
                        } else {
                            Value::Null
                        },
                    ),
                    (
                        "scanoutBitsPerChannel",
                        if state.scanout_bits_per_channel != 0 {
                            number(state.scanout_bits_per_channel)
                        } else {
                            Value::Null
                        },
                    ),
                    ("linkBitsPerChannel", Value::Null),
                    (
                        "targetPeakLuminance",
                        if state.peak_luminance != 0 {
                            number(state.peak_luminance)
                        } else {
                            Value::Null
                        },
                    ),
                    (
                        "outputEncoding",
                        text(if state.active {
                            "BT.2020 RGB / ST 2084 (PQ)"
                        } else {
                            "SDR"
                        }),
                    ),
                    ("iccSelectable", Value::Bool(false)),
                ]));
            }
        }
        object([
            ("version", number(1)),
            (
                "instance",
                text(
                    hardware
                        .as_ref()
                        .map_or("", |h| h.compositor_instance_id.as_str()),
                ),
            ),
            (
                "generation",
                text(
                    hardware
                        .as_ref()
                        .map_or(0, |h| h.topology_generation)
                        .to_string(),
                ),
            ),
            (
                "revision",
                text(self.manager.applied().map_or(0, |a| a.revision).to_string()),
            ),
            ("outputs", Value::Array(outputs)),
        ])
        .serialize(true)
    }
    fn preview_output_color(
        &self,
        owner: String,
        instance: String,
        generation: u64,
        revision: u64,
        value: String,
        hdr: bool,
        white: i32,
    ) -> Result<String> {
        if value.is_empty() || !(80..=400).contains(&white) {
            return Err(ServiceError::new(
                INVALID_ARGS,
                "Specify an output and reference white of 80–400 cd/m²",
            ));
        }
        self.controller
            .preview_color(
                &DisplayConfigurationBase {
                    compositor_instance_id: instance,
                    topology_generation: generation,
                    applied_revision: revision,
                },
                &owner,
                DisplayId::new(value),
                OutputColorSettings {
                    hdr,
                    reference_white: white,
                },
            )
            .map_err(|err| {
                ServiceError::new(
                    if err.code == DisplayErrorCode::StaleConfiguration {
                        STALE
                    } else {
                        INVALID_ARGS
                    },
                    &err.message,
                )
            })
    }
    fn set_hdr_enabled(&self, value: String, enabled: bool) -> Result<(bool, wire::HdrState)> {
        if value.is_empty() {
            return Err(ServiceError::new(
                INVALID_ARGS,
                "Specify one physical display ID",
            ));
        }
        let id = DisplayId::new(value);
        let Some(hardware) = self
            .manager
            .hardware()
            .filter(|h| h.displays.iter().any(|output| output.session_id == id))
        else {
            return Err(ServiceError::new(
                INVALID_ARGS,
                "The physical display ID is not present",
            ));
        };
        if !self.controller.can_change_output_color_mode() {
            let mut state = self.read_hdr(&id);
            state.detail =
                "A display configuration, preview, or topology change is in progress".into();
            return Ok((false, wire::hdr_to_wire(&id, &state)));
        }
        let revision = self.manager.applied().map_or(0, |a| a.revision);
        let write = self.write_hdr.borrow().clone();
        let result = write.map_or_else(
            || HdrRequestResult {
                accepted: false,
                state: unavailable_hdr(),
            },
            |write| write(&id, enabled),
        );
        if result.accepted {
            self.controller
                .record_hdr_preference(&hardware, revision, &id, enabled);
        }
        Ok((result.accepted, wire::hdr_to_wire(&id, &result.state)))
    }
}
impl Drop for DisplayConfigService {
    fn drop(&mut self) {
        let geometry = self.geometry.get_mut();
        geometry.subscription.reset();
        if let (Some(ev), Some(hook)) = (self.geometry_loop.upgrade(), geometry.prepare.take()) {
            ev.remove_prepare_hook(hook);
        }
        if let Some(publisher) = self.publisher.get_mut().take() {
            publisher.live.store(false, Ordering::Release);
        }
        self.owner_changes.get_mut().reset();
        self.endpoint.get_mut().take();
        if let Some(connection) = self.connection.get_mut().take() {
            let name = self.service_name.get_mut().clone();
            if !name.is_empty() {
                let _ = async_io::block_on(connection.release_name(&name));
            }
        }
    }
}
struct WireService {
    local: LocalProxy<DisplayConfigService>,
    connection: Connection,
    authority: String,
    ready: Arc<AtomicBool>,
}
impl WireService {
    async fn dispatch<R: Send + 'static>(
        &self,
        action: impl FnOnce(Rc<DisplayConfigService>) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        if !self.ready.load(Ordering::Acquire) {
            return Err(ServiceError::unavailable());
        }
        self.local
            .call(action)
            .await
            .ok_or_else(ServiceError::unavailable)?
    }
    async fn authorized<R: Send + 'static>(
        &self,
        header: Header<'_>,
        require_active: bool,
        action: impl FnOnce(Rc<DisplayConfigService>, String) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        if !self.ready.load(Ordering::Acquire) {
            return Err(ServiceError::unavailable());
        }
        if require_active {
            self.dispatch(|service| {
                if (service.session_active)() {
                    Ok(())
                } else {
                    Err(ServiceError::new(
                        UNAUTHORIZED,
                        "The graphical session is inactive",
                    ))
                }
            })
            .await?;
        }
        let sender = header
            .sender()
            .map_or(String::new(), |name| name.as_str().to_string());
        let bus = self.connection.proxy(
            &self.authority,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        );
        let uid = if sender.is_empty() {
            None
        } else {
            bus.call::<_, u32>("GetConnectionUnixUser", &(sender.as_str(),))
                .await
                .ok()
        };
        self.dispatch(move |service| {
            service.authorize(uid, require_active)?;
            action(service, sender)
        })
        .await
    }
}
#[allow(non_snake_case)]
#[zbus::interface(name = "ru.medusium.lawn.DisplayConfig1")]
impl WireService {
    #[zbus(out_args(
        "instanceId",
        "seatId",
        "topologyGeneration",
        "appliedRevision",
        "physicalDisplays",
        "logicalDisplays",
        "placements",
        "previewToken",
        "previewDeadlineMs"
    ))]
    async fn get_state(
        &self,
    ) -> Result<(
        String,
        String,
        u64,
        u64,
        Vec<wire::PhysicalDisplay>,
        Vec<wire::LogicalDisplay>,
        Vec<wire::Placement>,
        String,
        u64,
    )> {
        self.dispatch(|service| Ok(wire::get_state(&service.manager, &service.controller)))
            .await
    }
    #[zbus(out_args(
        "instanceId",
        "seatId",
        "geometryRevision",
        "topologyGeneration",
        "appliedRevision",
        "available",
        "outputs"
    ))]
    async fn get_usable_geometry(
        &self,
    ) -> Result<(String, String, u64, u64, u64, bool, Vec<wire::UsableOutput>)> {
        // Same read-only local dispatch as GetState. No layout, publication,
        // authority change, extra wake or notification from this getter.
        self.dispatch(|service| {
            service
                .geometry_snapshot()
                .map(wire::usable_geometry_to_wire)
        })
        .await
    }
    #[zbus(out_args("instanceId", "seatId", "lifecycleRevision", "status"))]
    async fn get_ordinary_ui_lifecycle(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(String, String, u64, u32)> {
        // Existing same-user authorization, without requiring an active
        // session for this strictly read-only withholding observation.
        self.authorized(header, false, |service, _| service.ordinary_ui_lifecycle())
            .await
    }
    #[zbus(out_args("operationToken"))]
    async fn test_configuration(
        &self,
        instanceId: String,
        topologyGeneration: u64,
        appliedRevision: u64,
        displays: Vec<wire::DisplayRequest>,
        primary: String,
        placements: Vec<wire::Placement>,
        mirrorGroups: wire::MirrorGroups,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        let request = wire::from_wire((
            instanceId,
            topologyGeneration,
            appliedRevision,
            displays,
            primary,
            placements,
            mirrorGroups,
        ));
        self.authorized(header, true, move |service, _| {
            Ok(service.controller.test(&request))
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn apply_configuration(
        &self,
        instanceId: String,
        topologyGeneration: u64,
        appliedRevision: u64,
        displays: Vec<wire::DisplayRequest>,
        primary: String,
        placements: Vec<wire::Placement>,
        mirrorGroups: wire::MirrorGroups,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        let request = wire::from_wire((
            instanceId,
            topologyGeneration,
            appliedRevision,
            displays,
            primary,
            placements,
            mirrorGroups,
        ));
        self.authorized(header, true, move |service, owner| {
            Ok(service.controller.apply(&request, &owner, 15000))
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn set_configuration(
        &self,
        instanceId: String,
        topologyGeneration: u64,
        appliedRevision: u64,
        displays: Vec<wire::DisplayRequest>,
        primary: String,
        placements: Vec<wire::Placement>,
        mirrorGroups: wire::MirrorGroups,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        let request = wire::from_wire((
            instanceId,
            topologyGeneration,
            appliedRevision,
            displays,
            primary,
            placements,
            mirrorGroups,
        ));
        self.authorized(header, true, move |service, owner| {
            Ok(service.controller.apply(&request, &owner, 0))
        })
        .await
    }
    async fn confirm_configuration(
        &self,
        previewToken: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<()> {
        self.authorized(header, true, move |service, owner| {
            service.controller.confirm(&previewToken, &owner);
            Ok(())
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn confirm_configuration_with_result(
        &self,
        previewToken: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        self.authorized(header, true, move |service, owner| {
            Ok(service.controller.confirm(&previewToken, &owner))
        })
        .await
    }
    async fn revert_configuration(
        &self,
        previewToken: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<()> {
        self.authorized(header, true, move |service, owner| {
            service.controller.revert(&previewToken, &owner);
            Ok(())
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn revert_configuration_with_result(
        &self,
        previewToken: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        self.authorized(header, true, move |service, owner| {
            Ok(service.controller.revert(&previewToken, &owner))
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn set_display_power(
        &self,
        displayIds: Vec<String>,
        state: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        self.authorized(header, true, move |service, _| {
            Ok(service.set_power(displayIds, state))
        })
        .await
    }
    #[zbus(out_args("operationToken"))]
    async fn set_docked_lid_closed(
        &self,
        closed: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        self.authorized(header, true, move |service, _| {
            Ok(service.docked_lid(closed))
        })
        .await
    }
    #[zbus(out_args(
        "instance",
        "seat",
        "revision",
        "available",
        "canConfigure",
        "enabled",
        "mode",
        "kelvin",
        "startMinute",
        "endMinute",
        "active",
        "targetKelvin",
        "status",
        "supportedOutputs",
        "requestedOutputs"
    ))]
    async fn get_night_light_state(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(
        String,
        String,
        u64,
        bool,
        bool,
        bool,
        u32,
        u32,
        u32,
        u32,
        bool,
        u32,
        u32,
        u32,
        u32,
    )> {
        self.authorized(header, false, |service, _| Ok(service.night_light_state()))
            .await
    }
    #[zbus(out_args("revision"))]
    async fn set_night_light_configuration(
        &self,
        instance: String,
        revision: u64,
        enabled: bool,
        mode: u32,
        kelvin: u32,
        startMinute: u32,
        endMinute: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<u64> {
        self.authorized(header, true, move |service, _| {
            service.configure_night_light(
                &instance,
                revision,
                NightLightConfig {
                    enabled,
                    mode,
                    kelvin,
                    start_minute: startMinute,
                    end_minute: endMinute,
                },
            )
        })
        .await
    }
    async fn set_night_light(
        &self,
        strength: f64,
        durationMs: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<()> {
        self.authorized(header, false, move |service, _| {
            if !strength.is_finite() {
                return Err(ServiceError::new(
                    INVALID_ARGS,
                    "The strength is not a number",
                ));
            }
            let handler = service.night_light.borrow().clone();
            let handler = handler.ok_or_else(ServiceError::unavailable)?;
            handler(strength.clamp(0., 1.), durationMs);
            Ok(())
        })
        .await
    }
    #[zbus(out_args("json"))]
    async fn get_output_color_state(&self) -> Result<String> {
        self.dispatch(|service| Ok(service.get_output_color_state()))
            .await
    }
    #[zbus(out_args("operationToken"))]
    async fn preview_output_color(
        &self,
        instance: String,
        generation: u64,
        revision: u64,
        id: String,
        enabled: bool,
        referenceWhite: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String> {
        self.authorized(header, true, move |service, owner| {
            service.preview_output_color(
                owner,
                instance,
                generation,
                revision,
                id,
                enabled,
                referenceWhite,
            )
        })
        .await
    }
    #[zbus(out_args("outputs"))]
    async fn get_hdr_state(&self) -> Result<Vec<wire::HdrState>> {
        self.dispatch(|service| Ok(service.get_hdr_state())).await
    }
    #[zbus(out_args("accepted", "output"))]
    async fn set_hdr_enabled(
        &self,
        physicalDisplayId: String,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(ResponseDispatchNotifier<bool>, wire::HdrState)> {
        let id = physicalDisplayId.clone();
        let (accepted, output) = self
            .authorized(header, true, move |service, _| {
                service.set_hdr_enabled(physicalDisplayId, enabled)
            })
            .await?;
        // Source replies before emitting OutputColorChanged. zbus's native
        // notifier wraps the bool without changing its D-Bus type or the
        // method's two individually named output arguments.
        let (response, dispatched) = ResponseDispatchNotifier::new(accepted);
        if accepted {
            let local = self.local.clone();
            self.connection
                .native()
                .executor()
                .spawn(
                    async move {
                        dispatched.await;
                        local.post(move |service| service.notify_output_color_changed(id));
                    },
                    "display-hdr-reply-signal",
                )
                .detach();
        }
        Ok((response, output))
    }
    #[zbus(signal)]
    async fn output_color_changed(emitter: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn usable_geometry_invalidated(
        emitter: &SignalEmitter<'_>,
        geometryRevision: u64,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn ordinary_ui_lifecycle_invalidated(
        emitter: &SignalEmitter<'_>,
        lifecycleRevision: u64,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn night_light_changed(emitter: &SignalEmitter<'_>, revision: u64) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn state_changed(
        emitter: &SignalEmitter<'_>,
        topologyGeneration: u64,
        appliedRevision: u64,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn operation_finished(
        emitter: &SignalEmitter<'_>,
        operationToken: &str,
        succeeded: bool,
        degraded: bool,
        errorCode: u32,
        errorMessage: &str,
        affectedDisplayIds: Vec<String>,
        topologyGeneration: u64,
        appliedRevision: u64,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn preview_changed(
        emitter: &SignalEmitter<'_>,
        previewToken: &str,
        deadlineMs: u64,
        topologyGeneration: u64,
        appliedRevision: u64,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod publisher_observation_tests {
    use super::*;

    fn watch() -> (PublisherWatch, Arc<AtomicBool>) {
        let live = Arc::new(AtomicBool::new(true));
        (
            PublisherWatch {
                live: live.clone(),
                unique_owner: ":1.23".into(),
                wake: LoopHandle::default(),
            },
            live,
        )
    }

    #[test]
    fn exact_own_name_loss_is_terminal_even_on_replacement() {
        let (watch, live) = watch();
        watch.observe_owner_change(SERVICE, "", ":1.23"); // RequestName
        watch.observe_owner_change("example.other", ":1.23", "");
        watch.observe_owner_change(SERVICE, ":1.22", ":1.23");
        assert!(live.load(Ordering::Acquire));
        watch.observe_owner_change(SERVICE, ":1.23", ":1.24");
        assert!(!live.load(Ordering::Acquire));
        watch.observe_owner_change(SERVICE, ":1.24", ":1.23");
        assert!(!live.load(Ordering::Acquire));
    }

    #[test]
    fn own_unique_name_loss_is_terminal() {
        let (watch, live) = watch();
        watch.observe_owner_change(":1.22", ":1.22", "");
        assert!(live.load(Ordering::Acquire));
        watch.observe_owner_change(":1.23", ":1.23", "");
        assert!(!live.load(Ordering::Acquire));
    }

    #[test]
    fn labels_and_live_watcher_are_not_a_publisher_without_original_owners() {
        let (_watch, live) = watch();
        let observed = DisplayConfigPublisherObservation {
            service: Weak::new(),
            session: Weak::new(),
            registration: Arc::downgrade(&live),
            bus_guid: "0123456789abcdef0123456789abcdef".into(),
            unique_owner: ":1.23".into(),
            instance: "test-instance".into(),
            seat: "seat0".into(),
            lifecycle_revision: 1,
            terminal: Rc::new(Cell::new(false)),
            registration_terminal: Rc::new(Cell::new(false)),
        };
        let clone = observed.clone();
        assert!(live.load(Ordering::Acquire));
        assert!(!observed.registration_live());
        assert!(clone.registration_terminal.get());
        assert!(!clone.registration_live());
        assert!(!observed.is_current());
        assert!(clone.terminal.get());
        assert!(!clone.is_current());
    }

    #[test]
    fn repeated_terminal_notifications_advance_once() {
        let (watch, live) = watch();
        assert!(watch.invalidate());
        assert!(!live.load(Ordering::Acquire));
        assert!(!watch.invalidate());
        assert!(!watch.invalidate());
    }

    #[test]
    fn watcher_cancellation_or_stream_end_invalidates_registration() {
        let (watch, live) = watch();
        drop(watch);
        assert!(!live.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[path = "display_config_service_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
mod pending_registration_lifetime_tests {
    use super::*;

    #[test]
    fn absent_original_registration_is_terminal_not_pending_readiness() {
        let missing = DisplayConfigRegistrationLifetime {
            service: Weak::new(),
            session: Weak::new(),
            registration: SyncWeak::new(),
            terminal: Cell::new(false),
        };
        assert!(!missing.registration_live());
        assert!(missing.terminal.get());
        assert!(!missing.registration_live());
    }
}
