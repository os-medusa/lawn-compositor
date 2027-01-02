//! Original DrmOutput scheduling and KMS frame submission/retirement
//! orchestration. Drawing itself is supplied by the original renderer host;
//! this module owns no alternate scene or renderer.
use super::{
    composited_buffer::CompositedBuffer,
    drm_cursor::DrmCursor,
    drm_framebuffer::{DrmFramebufferImporter, PropertyBlob},
    drm_output_configuration::{ConfigurationRoute, PreparedOutputRequest},
    drm_properties::make_hdr10_metadata,
    frame_plan::{FrameDemand, FramePlan, PresentRoute},
    page_flip_events::{DrmPageFlipSource, PageFlipAdmission, PageFlipEvent},
    presentation_tracker::{PresentationCommitState, PresentationTimestamp},
    primary_damage::QualifiedPrimaryDamage,
    scanout_controller::{PlaneContent, ScanoutController},
    scene_output_host::{
        CompositedTarget, FrameReadiness, NativeFrameRenderer, PreparedCompositedTarget,
    },
    submitted_frame::{CompositedFrameStorage, OutputFrames, SubmittedFrame},
};
use crate::core::frame_profile as profile;
use crate::render::{
    color_transform::ColorTransform,
    cursor_sink::CursorImage,
    gpu_timer::GpuDurationSample,
    output_scheduler::{Duration, OutputScheduler, Reason, SECOND, Time, WakeHint},
    presentation::{PresentationOutput, PresentationSubmission},
    refresh_mode::RefreshMode,
    sync_fence::SyncFence,
};
use lawn_toolkit::base::geometry::{PointF, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    io,
    rc::Rc,
};

pub fn frame_period(hz: f64) -> Duration {
    (1e9 / if hz.is_finite() && hz > 0. { hz } else { 60. })
        .round()
        .max(1.) as Duration
}
pub struct DrawRequest {
    pub mode_blob: u32,
    pub frame: u64,
    pub sample_time: Time,
    pub period: Duration,
    pub modeset: bool,
    pub allow_promotion: bool,
    /// Exact output-owner secure route, including locking/unlocking cover.
    pub secure_scanout: bool,
    /// Exact ordinary capture generation; zero disables any additional queries.
    profile_scope: Option<DrawProfileScope>,
    pub retry: bool,
    pub force_full_repaint: bool,
    pub previous_composited: PlaneContent,
    /// Effective native output mode, not the requested display setting.
    pub hdr_active: bool,
    /// Source encoded-value tint only when KMS cannot apply it.
    pub software_tint: ColorTransform,
}
// Recheck the original shared admission revision at the actual render
// boundary. A reentrant prepare callback may have started a lock transition.
struct DrawProfileScope {
    generation: u64,
    revision: u64,
    gate: Rc<Cell<VrrAdmission>>,
}
impl DrawRequest {
    pub(crate) fn profile_generation(&self) -> u64 {
        self.profile_scope
            .as_ref()
            .filter(|scope| {
                profile::generation() == scope.generation
                    && scope.gate.get().revision == scope.revision
                    && !scope.gate.get().secure
            })
            .map_or(0, |scope| scope.generation)
    }
}

/// The result of source renderAttempt, before acceptance into an output slot.
pub struct PreparedFrame {
    pub planes: Vec<PlaneContent>,
    pub presentation: PresentationSubmission,
    pub composited: Option<Box<dyn CompositedFrameStorage>>,
    pub drawn_at: Option<Time>,
    pub drawn_mark: crate::render::gpu_timer::GpuMark,
    pub drawn_fence: SyncFence,
    pub secure_content: bool,
}
impl PreparedFrame {
    /// Classify the actually prepared plane set, not a speculative geometric
    /// plan. A malformed host result must not enter the KMS/queue owner.
    pub fn execution_route(&self) -> Option<PresentRoute> {
        PresentRoute::from_prepared_planes(&self.planes)
    }
}
/// Native renderer/scene host fills the exact source frame preparation
/// contract; it can keep geometry prepared across a promotion fallback.
pub trait OutputDrawHost {
    fn begin_frame(&mut self, _sample_time: Time) -> bool {
        true
    }
    /// Plan output work before acquiring any render target. Legacy hosts
    /// that actually draw retain their original boolean semantics.
    fn plan_frame(&mut self, sample_time: Time) -> FramePlan {
        FrameDemand {
            scene_damage: self.begin_frame(sample_time),
            ..Default::default()
        }
        .plan(false)
    }
    /// Look ahead without ticking animations, issuing GPU commands or
    /// consuming any request. None means the host cannot certify idleness;
    /// legacy/temporarily busy hosts remain conservatively scheduled.
    fn pending_frame_demand(&self) -> Option<FrameDemand> {
        None
    }
    /// Settle just the required copied-storage claims on the shared
    /// renderer, then return fresh (non-ticking) source demand. No target,
    /// presentation token or KMS transaction belongs to this operation.
    fn prepare_required_copies(&mut self) -> Option<FrameDemand> {
        None
    }
    /// Complete real client frame callbacks without GPU/KMS work.
    fn dispatch_callbacks_only(&mut self, _sample_time: Time) -> bool {
        false
    }
    fn render_attempt(
        &mut self,
        request: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame>;
    fn presentation_submitted(&mut self, _submission: &PresentationSubmission) {}
    fn finish_attempt(&mut self) {}
    fn can_replace_composited_target(&self) -> bool {
        false
    }
    fn replace_composited_target(&mut self, _target: Box<dyn CompositedTarget>) {}
    fn can_replace_prepared_target(&self, target: &PreparedCompositedTarget) -> bool {
        self.can_replace_composited_target() && target.is_legacy_egl()
    }
    fn replace_prepared_target(&mut self, target: PreparedCompositedTarget) {
        // Existing EGL test/legacy hosts keep their exact contract. A native
        // alternative host overrides both type-check and consumption methods.
        let target = target
            .into_typed::<crate::render::egl_renderer::EglRenderer>()
            .unwrap_or_else(|_| unreachable!("prevalidated EGL target changed type"));
        self.replace_composited_target(target);
    }
    fn fatal_error(&self) -> Option<String> {
        None
    }
    fn requires_native_readiness(&self) -> bool {
        false
    }
    fn take_readiness(&mut self) -> FrameReadiness {
        FrameReadiness::default()
    }
    fn retry_waiting(&self) -> bool {
        false
    }
    fn set_reference_white(&mut self, _reference_white: i32) {}
    /// The source retires an untinted swap buffer even when the later
    /// framebuffer acquire or native commit fails.
    fn take_composited_swap(&mut self) -> bool {
        false
    }
    /// True exactly when this render attempt acquired and began the actual
    /// renderer target. A direct plane-only attempt does not open EGL.
    fn take_renderer_begin(&mut self) -> bool {
        false
    }
    /// Internal compositor-owned desk/rotation snapshot. This does not open
    /// a KMS frame, submit callbacks or publish presentation feedback.
    fn capture_transition(
        &mut self,
        _hdr_active: bool,
        _paint: &mut dyn FnMut(&mut dyn NativeFrameRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        None
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFrameEvent {
    Drawn {
        frame: u64,
    },
    Discarded {
        frame: u64,
    },
    ImagePresented {
        frame: u64,
        monotonic_ns: Option<u64>,
    },
    Presented {
        frame: u64,
    },
    CompositorFrameDrawn,
    HdrRenderFailed,
    /// A blocking secure detach succeeded. This is a hint to resample the
    /// live physical route, not a presentation/refresh or credential receipt.
    SecureDarkChanged,
    /// The old hardware cursor is positively hidden/dark after a terminal
    /// failure. Notify the exact live router only after driver borrows end.
    CursorFallbackReady,
}
/// Source prepared configuration owns the exact native mode property blob
/// independently from the previous scanout route. Dropping a failed test
/// destroys only the candidate object.
pub struct ConfigurationReservation {
    mode: smithay::reexports::drm::control::Mode,
    enabled: bool,
    blanked: bool,
    reference_white: i32,
    hdr_peak: Option<u16>,
    mode_blob: Option<PropertyBlob>,
}
impl ConfigurationReservation {
    /// Register the candidate on the same DRM file that owns its mode blob.
    /// A reopened device can reuse both the path and all numeric KMS IDs.
    pub(crate) fn framebuffer_importer(&self) -> Option<DrmFramebufferImporter> {
        self.mode_blob
            .as_ref()
            .map(PropertyBlob::framebuffer_importer)
    }
}
pub struct PreparedDriverConfiguration {
    reservation: ConfigurationReservation,
    hdr_blob: Option<PropertyBlob>,
    buffer: Option<CompositedBuffer>,
}
impl PreparedDriverConfiguration {
    pub fn enabled(&self) -> bool {
        self.reservation.enabled
    }
    pub fn mode(&self) -> smithay::reexports::drm::control::Mode {
        self.reservation.mode
    }
    pub fn primary(&self) -> Option<&PlaneContent> {
        self.buffer.as_ref().map(|buffer| &buffer.primary)
    }
    pub fn mode_blob_id(&self) -> u32 {
        self.reservation
            .mode_blob
            .as_ref()
            .map_or(0, PropertyBlob::id)
    }
    pub fn hdr_blob_id(&self) -> u32 {
        self.hdr_blob.as_ref().map_or(0, PropertyBlob::id)
    }
}
/// Evidence of what the KMS route is doing; logical enablement is not a
/// proof that pixels are dark or safely presented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteProof {
    Unknown,
    ConfirmedDark,
    Configured,
}

/// Common per-output decisions made by the scheduler before either native
/// renderer begins. A present plan is an attempt, not GPU work or a flip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FramePlanStatistics {
    pub idle: u64,
    pub callbacks_only: u64,
    pub copies_only: u64,
    pub present: u64,
    pub forced_upgrade: u64,
    pub callback_fallback: u64,
    pub scene_damage: u64,
    pub feedback: u64,
    pub producer: u64,
    pub capture: u64,
}
impl FramePlanStatistics {
    fn record_present(&mut self, plan: FramePlan) {
        self.present = self.present.saturating_add(1);
        if let FramePlan::Present(demand) = plan {
            self.scene_damage = self
                .scene_damage
                .saturating_add(u64::from(demand.scene_damage));
            self.feedback = self
                .feedback
                .saturating_add(u64::from(demand.presentation_feedback));
            self.producer = self.producer.saturating_add(u64::from(demand.producer));
            self.capture = self.capture.saturating_add(u64::from(demand.capture));
        }
    }
}

/// Source WindowDebug1 output instrumentation. The frame counters refer
/// to actual renderer begins, accepted frame plans and successful *frame
/// submission* KMS commits, not every ioctl (TEST_ONLY, power and grouped
/// configuration are independent operations). Accepted queued plans may
/// subsequently be discarded; only matching unique kernel events complete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputStatistics {
    pub duration_ns: Duration,
    pub process_cpu_ns: Duration,
    pub renders: u64,
    pub kms_commits: u64,
    pub normal_commits: u64,
    pub unique_completions: u64,
    pub direct_scanout_frames: u64,
    pub overlay_frames: u64,
    pub damage_clips_accepted: u64,
    pub plane_test_failures: u64,
    pub scanout_import_failures: u64,
    pub hardware_cursor: bool,
    pub last_kernel_sequence: u32,
    pub last_kernel_time_ms: u32,
    pub frame_plans: FramePlanStatistics,
    pub queued_accepted: u64,
    pub pending_current: usize,
    pub pending_limit: usize,
    pub pending_high_water: usize,
    pub timed_draws: u64,
    pub adaptive_queue_enabled: bool,
    pub adaptive_healthy_samples: u64,
    pub adaptive_downshifts: u64,
    pub adaptive_upshifts: u64,
    pub demand_probes: u64,
    pub demand_suppressed: u64,
    pub demand_conservative: u64,
}
fn process_cpu_now() -> Time {
    let stamp = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    stamp
        .tv_sec
        .saturating_mul(SECOND)
        .saturating_add(stamp.tv_nsec)
}
#[derive(Default)]
struct OutputCounters {
    start: Time,
    cpu_start: Time,
    renders: u64,
    kms_commits: u64,
    normal_commits: u64,
    direct_scanout_frames: u64,
    overlay_frames: u64,
    last_kernel_time_ms: u32,
    frame_plans: FramePlanStatistics,
    queued_accepted: u64,
    demand_probes: u64,
    demand_suppressed: u64,
    demand_conservative: u64,
}
/// Source DrmOutput frame-state core. Native page-flip callbacks queue the
/// exact record; the owning main loop calls dispatch_events outside an
/// output state borrow (including after nested renderer/event processing).
/// Exact successful KMS transaction cookie and its input proof, including
/// a new modeset cookie when existing retained storage is reasserted. A
/// later frame/route cannot substitute an unrelated acquire descriptor.
struct FlipToken {
    cookie: u64,
    // A secure commit must not appear later as ordinary work after unlock.
    profile_generation: u64,
    profile_secure_epoch: u64,
    neutral_color_retry: bool,
    confirms_neutral_color: bool,
    acquires: Vec<Rc<SyncFence>>,
    topology_epoch: u64,
    clock_epoch: u64,
    issued_at: Time,
}
/// Actual monotonic evidence on this exact native route, not a fixed-period
/// prediction. The scheduler's own timing journal still owns pacing.
#[derive(Clone, Copy)]
struct FlipClockObservation {
    topology_epoch: u64,
    clock_epoch: u64,
    timestamp: Option<PresentationTimestamp>,
    sequence: u32,
    proves_refresh: bool,
}

/// Shared synchronous issue admission. A deferred runtime callback cannot
/// leave an old request eligible after sleep, a topology invalidation or a
/// clone/mapping change. This is policy only, never accepted KMS state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct VrrAdmission {
    pub(crate) requested: bool,
    pub(crate) session: bool,
    pub(crate) topology: bool,
    pub(crate) mapping: bool,
    pub(crate) secure: bool,
    secure_epoch: u64,
    topology_epoch: u64,
    request_epoch: u64,
    revision: u64,
}
impl VrrAdmission {
    fn allowed(self) -> bool {
        self.requested && self.session && self.topology && self.mapping && !self.secure
    }
    fn route_request(self) -> (u64, u64) {
        (self.topology_epoch, self.request_epoch)
    }
    fn revise(&mut self) {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("VRR admission revision");
    }
    pub(crate) fn set_requested(&mut self, requested: bool) {
        if self.requested != requested {
            self.requested = requested;
            self.request_epoch = self
                .request_epoch
                .checked_add(1)
                .expect("VRR request epoch");
            self.revise();
        }
    }
    pub(crate) fn set_topology(&mut self, allowed: bool) {
        if self.topology != allowed {
            if !allowed {
                self.topology_epoch = self
                    .topology_epoch
                    .checked_add(1)
                    .expect("VRR topology epoch");
            }
            self.topology = allowed;
            self.revise();
        }
    }
    pub(crate) fn set_session(&mut self, allowed: bool) {
        if self.session != allowed {
            self.session = allowed;
            self.revise();
        }
    }
    pub(crate) fn set_mapping(&mut self, allowed: bool) {
        if self.mapping != allowed {
            self.mapping = allowed;
            self.revise();
        }
    }
    pub(crate) fn set_secure(&mut self, blocked: bool) {
        if self.secure != blocked {
            self.secure = blocked;
            self.secure_epoch = self.secure_epoch.checked_add(1).expect("secure epoch");
            self.revise();
        }
    }
}

// Host callbacks can synchronously change the shared issue gate. A CPU span
// straddling such a transition is not an observation of ordinary work.
struct ProfileSpan {
    elapsed: Option<profile::Span>,
    gate: Rc<Cell<VrrAdmission>>,
    revision: u64,
}
impl Drop for ProfileSpan {
    fn drop(&mut self) {
        if self.gate.get().revision != self.revision
            && let Some(elapsed) = self.elapsed.take()
        {
            elapsed.cancel();
        }
    }
}

#[derive(Clone, Copy)]
struct ProfileDemand {
    serial: u64,
    time: Time,
    generation: u64,
    secure_epoch: u64,
}
impl ProfileDemand {
    fn selected(
        self,
        generation: u64,
        secure_epoch: u64,
        consumed: u64,
        snapshot: u64,
    ) -> Option<Time> {
        (self.generation == generation
            && self.secure_epoch == secure_epoch
            && self.serial > consumed
            && self.serial <= snapshot)
            .then_some(self.time)
    }
}

#[derive(Clone, Copy)]
struct ProfileFrame {
    serial: u64,
    generation: u64,
    secure_epoch: u64,
    demand: Option<Time>,
}
#[derive(Default)]
struct OutputProfile {
    demand: Option<ProfileDemand>,
    // At most the current attempt and the existing bounded queue. Retain
    // entries across scheduler suspension until their owner discards them.
    frames: Vec<ProfileFrame>,
}

struct CommitReceipt {
    fence: SyncFence,
    presentation: PresentationCommitState,
}

pub struct DrmOutputFrames {
    controller: ScanoutController,
    cursor: Option<Rc<RefCell<DrmCursor>>>,
    scheduler: OutputScheduler,
    frames: OutputFrames,
    source: Rc<DrmPageFlipSource>,
    incoming: Rc<RefCell<VecDeque<(u64, PageFlipEvent)>>>,
    event_ready: Option<Rc<dyn Fn()>>,
    tokens: BTreeMap<u64, FlipToken>,
    outstanding: Vec<u64>,
    pub events: Vec<OutputFrameEvent>,
    // Scheduler serials are local to a driver. Do not identify outputs by
    // CRTC alone (multi-device), pointer address, or a reusable connector.
    profile_output: u64,
    profile_private_through: u64,
    profile_frames: Option<Box<OutputProfile>>,
    presentation_output: Option<Rc<PresentationOutput>>,
    now: Rc<dyn Fn() -> Time>,
    session_active: Box<dyn Fn() -> bool>,
    // Separate from physical seat ownership: terminal render withdrawal
    // stops issue, but actual KMS disable may still prove darkness.
    renderer_issue: Rc<Cell<bool>>,
    mode_blob: u32,
    native_mode: Option<smithay::reexports::drm::control::Mode>,
    owned_mode_blob: Option<PropertyBlob>,
    owned_hdr_blob: Option<PropertyBlob>,
    reference_white: i32,
    refresh_hz: f64,
    monotonic: bool,
    flip_times_mark_refresh: bool,
    unsynced: bool,
    adaptive_queue_requested: bool,
    last_sequence: u32,
    completions: u64,
    counters: OutputCounters,
    enabled: bool,
    blanked: bool,
    route_proof: RouteProof,
    // The last actual atomic acknowledgement, never a connector
    // capability or a requested mode. Unknown before initial ownership.
    accepted_refresh_mode: Option<RefreshMode>,
    accepted_refresh_epoch: u64,
    refresh_clock_known: bool,
    vrr_clock_epoch: u64,
    last_flip_clock: Option<FlipClockObservation>,
    vrr_admission: Rc<Cell<VrrAdmission>>,
    vrr_rejected: Option<(u64, u64)>,
    vrr_drain: bool,
    vrr_force_frame: bool,
    recovering_flip: bool,
    configuring: bool,
    retiring: bool,
    force_frame: bool,
    full_repaint_query: Option<Rc<dyn Fn() -> bool>>,
    retry_full_repaint: bool,
    compositor_change: bool,
    // Backend support is a one-way construction restriction; topology
    // publication may only change the requested direct/overlay policy.
    backend_plane_promotion: bool,
    direct_scanout: bool,
    secure_scanout: bool,
    color_transform: ColorTransform,
    cursor_awaits_neutral_crtc: bool,
    untinted_repaints: u32,
    hdr_metadata: Option<u32>,
    clear_inherited_hdr: bool,
    hdr_failures: u32,
    flip_timeout: Duration,
    timeout_deadline: Option<Time>,
}
impl DrmOutputFrames {
    pub fn new(
        controller: ScanoutController,
        source: Rc<DrmPageFlipSource>,
        mode_blob: u32,
        refresh_hz: f64,
        now: impl Fn() -> Time + 'static,
        monotonic: bool,
        flip_times_mark_refresh: bool,
        session_active: impl Fn() -> bool + 'static,
    ) -> Self {
        let now: Rc<dyn Fn() -> Time> = Rc::new(now);
        let mut scheduler = OutputScheduler::new(frame_period(refresh_hz), {
            let now = now.clone();
            move || now()
        })
        .expect("positive mode period");
        scheduler.set_max_pending_frames(2);
        let inherited_hdr_reset = controller.needs_sdr_reset().then_some(0);
        let (device, _, crtc, _) = controller.configuration_identity();
        let frames = OutputFrames::for_route(device.device_id(), crtc);
        let counters = OutputCounters {
            start: now(),
            cpu_start: process_cpu_now(),
            ..Default::default()
        };
        Self {
            controller,
            cursor: None,
            scheduler,
            frames,
            source,
            incoming: Rc::default(),
            event_ready: None,
            tokens: BTreeMap::new(),
            outstanding: Vec::new(),
            events: Vec::new(),
            profile_output: if profile::configured() {
                use std::sync::atomic::{AtomicU64, Ordering};
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            } else {
                0
            },
            profile_private_through: 0,
            profile_frames: profile::configured().then(|| Box::new(OutputProfile::default())),
            presentation_output: None,
            now,
            session_active: Box::new(session_active),
            renderer_issue: Rc::new(Cell::new(true)),
            mode_blob,
            native_mode: None,
            owned_mode_blob: None,
            owned_hdr_blob: None,
            reference_white: 203,
            refresh_hz,
            monotonic,
            flip_times_mark_refresh,
            unsynced: false,
            adaptive_queue_requested: false,
            last_sequence: 0,
            completions: 0,
            counters,
            enabled: false,
            blanked: false,
            route_proof: RouteProof::Unknown,
            accepted_refresh_mode: None,
            accepted_refresh_epoch: 0,
            refresh_clock_known: false,
            vrr_clock_epoch: 0,
            last_flip_clock: None,
            vrr_admission: Rc::new(Cell::new(VrrAdmission::default())),
            vrr_rejected: None,
            vrr_drain: false,
            vrr_force_frame: false,
            recovering_flip: false,
            configuring: false,
            retiring: false,
            force_frame: true,
            full_repaint_query: None,
            retry_full_repaint: false,
            compositor_change: false,
            backend_plane_promotion: true,
            direct_scanout: true,
            secure_scanout: false,
            color_transform: ColorTransform::default(),
            cursor_awaits_neutral_crtc: false,
            untinted_repaints: 0,
            hdr_metadata: inherited_hdr_reset,
            clear_inherited_hdr: inherited_hdr_reset.is_some(),
            hdr_failures: 0,
            flip_timeout: SECOND,
            timeout_deadline: None,
        }
    }
    /// Construct from the typed mode discovered by the actual native backend.
    /// The output creates/destroys its own blob on enable/disable, including
    /// session-loss resume. A borrowed ID passed to new is not destroyed here.
    pub fn new_native(
        controller: ScanoutController,
        source: Rc<DrmPageFlipSource>,
        mode: smithay::reexports::drm::control::Mode,
        now: impl Fn() -> Time + 'static,
        monotonic: bool,
        flip_times_mark_refresh: bool,
        session_active: impl Fn() -> bool + 'static,
    ) -> Self {
        let mut output = Self::new(
            controller,
            source,
            0,
            super::drm_selection::refresh_rate(mode),
            now,
            monotonic,
            flip_times_mark_refresh,
            session_active,
        );
        output.native_mode = Some(mode);
        // One shared native constructor covers both GBM/EGL and Vulkan,
        // including every reprobed/hotplugged output. Preserve the existing
        // fixed bound unless explicitly requested for laptop measurement.
        output.set_adaptive_queue_depth(
            std::env::var_os("LAWN_ADAPTIVE_BUFFERING").as_deref()
                == Some(std::ffi::OsStr::new("1")),
        );
        if std::env::var_os("LAWN_FRAME_TIMING_AUGMENT").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            output.scheduler.set_cost_augmentation(true);
        } else {
            output.set_cost_shadow(
                std::env::var_os("LAWN_FRAME_TIMING_SHADOW").as_deref()
                    == Some(std::ffi::OsStr::new("1")),
            );
        }
        output
    }
    fn create_mode_blob(&mut self) -> bool {
        if let Some(mode) = self.native_mode {
            self.destroy_mode_blob();
            let Some(blob) = self.controller.create_mode_blob(mode) else {
                return false;
            };
            self.mode_blob = blob.id();
            self.owned_mode_blob = Some(blob);
        }
        self.mode_blob != 0
    }
    fn destroy_mode_blob(&mut self) {
        if self.native_mode.is_some() {
            self.owned_mode_blob = None;
            self.mode_blob = 0;
        }
    }
    pub fn now_time(&self) -> Time {
        (self.now)()
    }
    pub fn set_event_ready(&mut self, ready: Option<Rc<dyn Fn()>>) {
        self.event_ready = ready;
    }
    fn has_pending_flip_cookie(&self) -> bool {
        // A blocking modeset can already have installed scanout while a
        // cookie is outstanding solely for its timestamp. That is not an
        // unconfirmed queued replacement of the established scanout.
        self.frames
            .pending_frame()
            .is_some_and(|frame| self.tokens.contains_key(&frame))
    }
    pub(super) fn observe_reader_loss(
        &self,
        notify: impl Fn(()) + 'static,
    ) -> (lawn_toolkit::base::signal::Subscription, bool) {
        let subscription = self.source.reader_lost().connect(notify);
        (
            subscription,
            self.has_pending_flip_cookie() && self.source.loss_observable(),
        )
    }
    /// A guard settles the old binding before reader-loss cleanup may run.
    /// Guard release already wakes the runtime, so no retry timer is needed.
    pub(super) fn reader_loss_deferred(&self) -> bool {
        self.configuring
    }
    /// Losing the reader cannot retire accepted flips. It does make the
    /// speculative queue useless. Keep the existing timeout and all KMS
    /// leases for their normal, separately authorised resolution.
    pub(super) fn quarantine_lost_reader_queue(&mut self) -> bool {
        if self.has_pending_flip_cookie()
            && !self.recovering_flip
            && !self.source.accepts_event_commits()
            && !self.source.is_removed()
            && !self.retiring
            && !self.configuring
            && self.renderer_issue.get()
            && (self.session_active)()
            && self.enabled
            && !self.blanked
            && !self.secure_scanout
            && !self.vrr_admission.get().secure
        {
            self.quarantine_flip();
            return true;
        }
        false
    }
    pub(crate) fn renderer_issue_gate(&self) -> Rc<Cell<bool>> {
        self.renderer_issue.clone()
    }
    pub(crate) fn vrr_admission_gate(&self) -> Rc<Cell<VrrAdmission>> {
        self.vrr_admission.clone()
    }
    /// A real flip cannot authorize pixels from an unproved acquire. This
    /// check runs only for matching incoming cookies on the asynchronous
    /// native renderer path, before presentation or a queued KMS commit.
    pub(crate) fn unproved_native_flip(&self) -> Option<u64> {
        self.incoming.borrow().iter().find_map(|(frame, event)| {
            self.native_flip_acquire_unproved(*frame, event)
                .then_some(*frame)
        })
    }
    fn native_flip_acquire_unproved(&self, frame: u64, event: &PageFlipEvent) -> bool {
        self.tokens.get(&frame).is_some_and(|token| {
            token.cookie == event.token && token.acquires.iter().any(|fence| !fence.is_signaled())
        })
    }
    fn retire_previous_tokens(&mut self, keep: Option<u64>) {
        for (frame, token) in std::mem::take(&mut self.tokens) {
            if keep == Some(frame) {
                self.tokens.insert(frame, token);
            } else {
                self.source.retire(token.cookie);
            }
        }
        self.incoming.borrow_mut().retain(|(frame, event)| {
            self.tokens
                .get(frame)
                .is_some_and(|token| token.cookie == event.token)
        });
        self.frames.abandon_presentation();
        if self.tokens.is_empty() {
            self.timeout_deadline = None;
            self.settle_cursor_flip();
        } else {
            // The kept token belongs to the newly acknowledged replacement,
            // not the already discarded frame's elapsed timeout.
            self.timeout_deadline = Some((self.now)() + self.flip_timeout);
        }
    }
    pub fn take_events(&mut self) -> Vec<OutputFrameEvent> {
        self.sync_cursor_fallback();
        std::mem::take(&mut self.events)
    }
    pub fn scheduler(&self) -> &OutputScheduler {
        &self.scheduler
    }
    pub fn statistics(&self) -> OutputStatistics {
        let c = &self.counters;
        OutputStatistics {
            duration_ns: (self.now)().saturating_sub(c.start).max(0),
            process_cpu_ns: process_cpu_now().saturating_sub(c.cpu_start).max(0),
            renders: c.renders,
            kms_commits: c.kms_commits,
            normal_commits: c.normal_commits,
            unique_completions: self.completions,
            direct_scanout_frames: c.direct_scanout_frames,
            overlay_frames: c.overlay_frames,
            damage_clips_accepted: self.controller.damage_clips_accepted(),
            plane_test_failures: self.controller.test_failures(),
            scanout_import_failures: self.controller.import_failures(),
            hardware_cursor: self.cursor.is_some(),
            last_kernel_sequence: self.last_sequence,
            last_kernel_time_ms: c.last_kernel_time_ms,
            frame_plans: c.frame_plans.clone(),
            queued_accepted: c.queued_accepted,
            pending_current: self.scheduler.pending_frames(),
            pending_limit: self.scheduler.max_pending_frames(),
            pending_high_water: self.scheduler.stats().pending_high_water,
            timed_draws: self.scheduler.stats().timed_draws,
            adaptive_queue_enabled: self.scheduler.adaptive_queue_enabled(),
            adaptive_healthy_samples: self.scheduler.stats().adaptive_healthy_samples,
            adaptive_downshifts: self.scheduler.stats().adaptive_downshifts,
            adaptive_upshifts: self.scheduler.stats().adaptive_upshifts,
            demand_probes: c.demand_probes,
            demand_suppressed: c.demand_suppressed,
            demand_conservative: c.demand_conservative,
        }
    }
    pub fn stats_line(&self, name: &str) -> String {
        let c = self.statistics();
        let s = self.scheduler.stats();
        let mut line = format!(
            "Output scheduling {:?} duration-ms {} process-CPU-ms {} refresh-Hz {} pacing-Hz {} period-ns {} renders {} KMS-commits {} normal-commits {} unique-completions {} missed-slots {} late-demand {} requests {} coalesced {} failures {} stale-completions {} skipped {} direct-scanout-frames {} overlay-frames {} plane-test-failures {} scanout-import-failures {} hardware-cursor {} last-kernel-sequence {} last-kernel-time-ms {} draw-budget-ms {} slowest-draw-ms {} reasons startup/resume/scene/surface/decoration {} {} {} {} {} plan-idle {} plan-callback-only {} plan-copies-only {} plan-present {} plan-force-upgrade {} plan-callback-fallback {} plan-scene-damage {} plan-feedback {} plan-producer {} plan-capture {} queued-accepted {} pending-current {} pending-limit {} pending-high-water {} timed-draws {} demand-probes {} demand-suppressed {} demand-conservative {} adaptive-queue-enabled {} adaptive-healthy-samples {} adaptive-downshifts {} adaptive-upshifts {}",
            name,
            c.duration_ns / 1_000_000,
            c.process_cpu_ns / 1_000_000,
            self.refresh_hz,
            self.pacing_rate(),
            self.scheduler.period(),
            c.renders,
            c.kms_commits,
            c.normal_commits,
            c.unique_completions,
            s.missed,
            s.late_demand,
            s.requests,
            s.coalesced,
            s.failures,
            s.stale_completions,
            s.skips,
            c.direct_scanout_frames,
            c.overlay_frames,
            c.plane_test_failures,
            c.scanout_import_failures,
            c.hardware_cursor,
            c.last_kernel_sequence,
            c.last_kernel_time_ms,
            self.scheduler.draw_budget() as f64 / 1e6,
            self.scheduler.slowest_draw_time() as f64 / 1e6,
            s.reasons[0],
            s.reasons[1],
            s.reasons[2],
            s.reasons[3],
            s.reasons[4],
            c.frame_plans.idle,
            c.frame_plans.callbacks_only,
            c.frame_plans.copies_only,
            c.frame_plans.present,
            c.frame_plans.forced_upgrade,
            c.frame_plans.callback_fallback,
            c.frame_plans.scene_damage,
            c.frame_plans.feedback,
            c.frame_plans.producer,
            c.frame_plans.capture,
            c.queued_accepted,
            c.pending_current,
            c.pending_limit,
            c.pending_high_water,
            c.timed_draws,
            c.demand_probes,
            c.demand_suppressed,
            c.demand_conservative,
            u8::from(c.adaptive_queue_enabled),
            c.adaptive_healthy_samples,
            c.adaptive_downshifts,
            c.adaptive_upshifts,
        );
        line.push_str(&self.scheduler.timing_stats_suffix());
        line.push_str(&format!(
            " damage-clips-accepted {}",
            c.damage_clips_accepted
        ));
        line
    }
    pub(crate) fn note_demand_probes(&mut self, probes: u64, suppressed: u64, conservative: u64) {
        let c = &mut self.counters;
        c.demand_probes = c.demand_probes.saturating_add(probes);
        c.demand_suppressed = c.demand_suppressed.saturating_add(suppressed);
        c.demand_conservative = c.demand_conservative.saturating_add(conservative);
    }
    pub fn frames(&self) -> &OutputFrames {
        &self.frames
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn blanked(&self) -> bool {
        self.blanked
    }
    /// Property-level proof for this exact native route. Runtime policy,
    /// session/clock eligibility and successful VRR TEST_ONLY are separate.
    pub fn supports_vrr_route(&self) -> bool {
        self.controller.supports_vrr_route()
    }
    /// Actual known refresh state of a still-owned native route. Do not
    /// credit an abandoned route or assert an unproved inherited value.
    pub fn accepted_refresh_mode(&self) -> Option<RefreshMode> {
        if self.retiring
            || !self.renderer_issue.get()
            || !(self.session_active)()
            || self.route_proof == RouteProof::Unknown
        {
            return None;
        }
        self.known_refresh_mode()
    }
    pub fn vrr_requested(&self) -> bool {
        self.vrr_admission.get().requested
    }
    pub fn vrr_session_allowed(&self) -> bool {
        self.vrr_admission.get().session
    }
    pub fn vrr_topology_allowed(&self) -> bool {
        self.vrr_admission.get().topology
    }
    pub fn vrr_mapping_allowed(&self) -> bool {
        self.vrr_admission.get().mapping
    }

    fn known_refresh_mode(&self) -> Option<RefreshMode> {
        // An absent CRTC control is legacy fixed, not a variable-capable
        // route whose last acknowledgement can be carried across topology.
        if self.controller.has_vrr_control()
            && self.accepted_refresh_epoch != self.vrr_admission.get().topology_epoch
        {
            return None;
        }
        self.accepted_refresh_mode
    }
    fn vrr_eligible(&self) -> bool {
        self.vrr_admission.get().allowed()
            && self.supports_vrr_route()
            && self.monotonic
            && !self.unsynced
            && self.last_flip_clock.is_some_and(|proof| {
                proof.proves_refresh
                    && proof.topology_epoch == self.vrr_admission.get().topology_epoch
                    && proof.clock_epoch == self.vrr_clock_epoch
            })
            && !self.hdr_active()
            && !self.secure_scanout
            && self.refresh_hz.is_finite()
            && self.refresh_hz > 0.0
            && self.enabled
            && !self.blanked
            && !self.retiring
            && !self.recovering_flip
            && self.renderer_issue.get()
            && (self.session_active)()
            && self.route_proof == RouteProof::Configured
    }
    fn refresh_transition(&self) -> Option<RefreshMode> {
        if !self.enabled
            || self.blanked
            || self.retiring
            || self.recovering_flip
            || !self.renderer_issue.get()
            || !(self.session_active)()
            || self.route_proof != RouteProof::Configured
        {
            return None;
        }
        let known = self.known_refresh_mode();
        let gate = self.vrr_admission.get();
        if self.accepted_refresh_mode == Some(RefreshMode::Variable)
            && (known != Some(RefreshMode::Variable) || !self.vrr_eligible())
        {
            return Some(RefreshMode::Fixed);
        }
        if known.is_none() && gate.topology && self.controller.has_vrr_control() {
            // A retained route cannot re-enable from unknown authority:
            // first acknowledge the same source fixed modeset.
            return Some(RefreshMode::Fixed);
        }
        (known == Some(RefreshMode::Fixed)
            && self.vrr_eligible()
            && self.vrr_rejected != Some(gate.route_request()))
        .then_some(RefreshMode::Variable)
    }
    fn optional_topology_current(&self, topology: Option<u64>) -> bool {
        topology.is_none_or(|epoch| {
            let gate = self.vrr_admission.get();
            gate.topology && gate.topology_epoch == epoch
        })
    }
    fn refresh_drained(&self) -> bool {
        self.tokens.is_empty()
            && self.frames.pending_frame().is_none()
            && self.frames.queued_frame().is_none()
    }
    fn set_vrr_drain(&mut self, drain: bool) {
        if self.vrr_drain != drain {
            self.vrr_drain = drain;
            // Reuse the source queue's non-destructive capacity shrink.
            // No accepted frame or feedback token is discarded to switch
            // refresh mode; restore the source bound/adaptive policy once
            // the transition is acknowledged or no longer requested.
            self.scheduler
                .set_max_pending_frames(if drain { 1 } else { 2 });
            self.sync_adaptive_queue_depth();
        }
    }
    pub(crate) fn reconcile_vrr_admission(&mut self) {
        let transition = self.refresh_transition();
        self.set_vrr_drain(transition.is_some());
        self.sync_refresh_clock_authority();
        if transition.is_none()
            || !self.vrr_admission.get().topology
            || !self.source.accepts_event_commits()
        {
            // An invalidated route cannot owe a new optional modeset.
            // Already-posted scene work can still reach ordinary source
            // planning; don't force pixels solely for stale VRR demand.
            self.vrr_force_frame = false;
        } else if !self.vrr_force_frame {
            self.vrr_force_frame = true;
            self.schedule_frame(Reason::Scene, false);
        }
    }
    fn sync_refresh_clock_authority(&mut self) {
        let known = self.known_refresh_mode();
        let was_known = std::mem::replace(&mut self.refresh_clock_known, known.is_some());
        // Unknown is only a conservative internal fixed fallback. Its
        // previous accepted route cannot seed this scheduler's phase or
        // adaptive history, even if the nominal mode remains Fixed.
        let changed = self
            .scheduler
            .set_refresh_mode(known.unwrap_or(RefreshMode::Fixed));
        if was_known && known.is_none() && !changed {
            self.scheduler.set_period(self.scheduler.period());
        }
    }
    fn invalidate_vrr_clock(&mut self) {
        self.vrr_clock_epoch = self
            .vrr_clock_epoch
            .checked_add(1)
            .expect("VRR native clock epoch");
        self.last_flip_clock = None;
    }
    fn owns_flip_clock(&self, token: &FlipToken) -> bool {
        token.topology_epoch == self.vrr_admission.get().topology_epoch
            && token.clock_epoch == self.vrr_clock_epoch
            && self.renderer_issue.get()
            && (self.session_active)()
            && !self.retiring
            && !self.recovering_flip
            && self.route_proof == RouteProof::Configured
    }

    fn observe_flip_clock(
        &mut self,
        token: &FlipToken,
        event: PageFlipEvent,
    ) -> Option<PresentationTimestamp> {
        if !self.owns_flip_clock(token) {
            return None;
        }
        let gate = self.vrr_admission.get();
        let previous = self.last_flip_clock.filter(|p| {
            p.topology_epoch == gate.topology_epoch && p.clock_epoch == self.vrr_clock_epoch
        });
        if !self.unsynced
            && event.sequence == 0
            && previous.is_some_and(|p| p.sequence == 0)
            && !self.flip_times_mark_refresh
        {
            self.unsynced = true;
            self.scheduler.set_period(frame_period(self.pacing_rate()));
            self.sync_adaptive_queue_depth();
        }
        // The kernel's fake vblank event also supplies monotonic time with
        // sequence zero. Only a known mark-refresh driver or a wrap from
        // this route's previously measured counter can qualify that zero.
        let refresh_sequence = self.flip_times_mark_refresh
            || event.sequence != 0
            || previous.is_some_and(|p| {
                p.proves_refresh
                    && p.sequence != 0
                    && event.sequence.wrapping_sub(p.sequence) < 0x8000_0000
            });
        let last_stamp = previous.and_then(|p| p.timestamp);
        let stamp = if self.monotonic && !self.unsynced && refresh_sequence {
            PresentationTimestamp::from_drm(
                event.seconds,
                event.microseconds,
                token.issued_at,
                (self.now)(),
                last_stamp,
            )
        } else {
            None
        };
        // A bad sample revokes VRR evidence, but must not erase the last
        // valid time and allow a repeated/backwards stamp through next time.
        let proves_refresh = stamp.is_some();
        self.last_flip_clock = Some(FlipClockObservation {
            topology_epoch: gate.topology_epoch,
            clock_epoch: self.vrr_clock_epoch,
            timestamp: stamp.or(last_stamp),
            sequence: event.sequence,
            proves_refresh,
        });
        if !proves_refresh && self.accepted_refresh_mode == Some(RefreshMode::Variable) {
            // A variable-capable control without current presentation
            // clock proof is not a usable route. Fall back once; a real
            // new route or explicit request is required to try again.
            self.vrr_rejected = Some(gate.route_request());
        }
        stamp
    }
    fn acknowledge_refresh(&mut self, mode: Option<RefreshMode>, epoch: u64) {
        // The shared topology latch may have withdrawn the old
        // acknowledgement during the atomic request itself.
        self.sync_refresh_clock_authority();
        self.accepted_refresh_mode = mode;
        self.accepted_refresh_epoch = epoch;
        self.sync_refresh_clock_authority();
        self.set_vrr_drain(false);
        self.vrr_force_frame = false;
    }
    /// A successful fixed property acknowledgement, including grouped
    /// rollback/park. Merely testing/requesting does not call this.
    pub(crate) fn acknowledge_fixed_refresh(&mut self) {
        // The existing tokenless configuration/rollback/recovery owner
        // reasserted a physical mode; old clock evidence cannot cross it.
        self.invalidate_vrr_clock();
        self.acknowledge_refresh(
            self.controller.fixed_refresh_after_modeset(),
            self.vrr_admission.get().topology_epoch,
        );
    }
    pub fn configuration_route(&self) -> ConfigurationRoute {
        let (device, connector, crtc, primary_plane) = self.controller.configuration_identity();
        ConfigurationRoute {
            device: device.device_id(),
            connector,
            crtc,
            primary_plane,
            configuring: self.configuring,
            retiring: self.retiring,
            session_active: (self.session_active)(),
            inherited_hdr: self.clear_inherited_hdr,
            secure_scanout: self.secure_scanout,
            uncertified_secure: self.secure_scanout
                && self.enabled
                && !self.blanked
                && (!self.frames.last_presented_secure()
                    || !self.frames.retained_secure_configuration()),
        }
    }
    /// A normal lit target is a placeholder for an event-bearing scene frame.
    /// Dark and protected configurations have their own completion contracts.
    pub(super) fn configuration_reader(
        &self,
        enabled: bool,
        blanked: bool,
    ) -> Option<PageFlipAdmission> {
        (enabled && !blanked && !self.secure_scanout)
            .then(|| PageFlipAdmission::for_source(&self.source))
    }
    pub fn begin_configuration(&mut self) -> bool {
        if self.configuring
            || self.retiring
            || !self.renderer_issue.get()
            || !(self.session_active)()
        {
            return false;
        }
        self.configuring = true;
        true
    }
    pub fn finish_configuration(&mut self) {
        if std::mem::take(&mut self.configuring) {
            self.protect_without_reader();
        }
    }
    pub fn configuration_valid(&self) -> bool {
        self.configuring && !self.retiring && self.renderer_issue.get() && (self.session_active)()
    }
    pub fn requested_reference_white(&self) -> i32 {
        self.reference_white
    }
    pub fn reserve_configuration(
        &self,
        mode: smithay::reexports::drm::control::Mode,
        enabled: bool,
        blanked: bool,
        reference_white: i32,
        hdr_peak: Option<u16>,
    ) -> Option<ConfigurationReservation> {
        if !self.configuration_valid()
            || !(80..=400).contains(&reference_white)
            || (hdr_peak.is_some() && (!enabled || blanked))
        {
            return None;
        }
        let mode_blob = if enabled {
            let (w, h) = mode.size();
            if w == 0 || h == 0 {
                return None;
            }
            Some(self.controller.create_mode_blob(mode)?)
        } else {
            None
        };
        Some(ConfigurationReservation {
            mode,
            enabled,
            blanked: enabled && blanked,
            reference_white,
            hdr_peak,
            mode_blob,
        })
    }
    pub fn complete_configuration(
        &self,
        reservation: ConfigurationReservation,
        mut buffer: Option<CompositedBuffer>,
    ) -> Option<PreparedDriverConfiguration> {
        if !self.configuration_valid() || reservation.enabled != buffer.is_some() {
            return None;
        }
        if let Some(buffer) = buffer.as_mut() {
            let (_, _, _, plane) = self.controller.configuration_identity();
            let (w, h) = reservation.mode.size();
            buffer.primary.plane_id = plane;
            buffer.primary.display_rect = Rect::from(Size::new(i32::from(w), i32::from(h)));
        }
        let hdr_blob = if let Some(peak) = reservation.hdr_peak {
            let (device, _, _, _) = self.controller.configuration_identity();
            Some(device.create_property_blob(&mut make_hdr10_metadata(peak))?)
        } else {
            None
        };
        Some(PreparedDriverConfiguration {
            reservation,
            hdr_blob,
            buffer,
        })
    }
    pub fn prepared_configuration_requests(
        &self,
        device_key: String,
        prepared: &PreparedDriverConfiguration,
        park_on_compensation: bool,
    ) -> PreparedOutputRequest {
        self.build_configuration_requests(
            device_key,
            prepared.primary(),
            prepared.mode_blob_id(),
            prepared.hdr_blob_id(),
            (prepared.enabled(), prepared.reservation.blanked),
            park_on_compensation,
        )
    }
    /// Source adopts only an acknowledged native output (success or
    /// uncompensated/parked route). Caller performs this for every affected
    /// head before dispatching any queued frame-discarded notifications.
    pub fn adopt_configuration(
        &mut self,
        mut item: PreparedDriverConfiguration,
        successful_group: bool,
        parked: bool,
        may_issue: &dyn Fn() -> bool,
    ) {
        debug_assert!(self.configuring);
        self.timeout_deadline = None;
        self.suspend_profiled();
        self.set_vrr_drain(false);
        self.vrr_force_frame = false;
        self.frames.discard_queued();
        for frame in std::mem::take(&mut self.outstanding) {
            self.record_discard(frame);
        }
        self.retire_previous_tokens(None);
        self.frames.release_scanout_buffers();
        self.destroy_mode_blob();
        let was_hdr = self.hdr_active();
        self.owned_hdr_blob = None;
        if parked {
            item.reservation.enabled = false;
            item.reservation.blanked = false;
            item.reservation.reference_white = self.reference_white;
            item.hdr_blob = None;
            item.buffer = None;
        }
        self.reference_white = item.reservation.reference_white;
        self.hdr_metadata = item.hdr_blob.as_ref().map(PropertyBlob::id);
        self.owned_hdr_blob = item.hdr_blob.take();
        self.clear_inherited_hdr = false;
        self.hdr_failures = 0;
        self.enabled = item.reservation.enabled;
        self.blanked = item.reservation.blanked;
        self.recovering_flip = false;
        self.route_proof = if self.enabled {
            RouteProof::Configured
        } else {
            RouteProof::ConfirmedDark
        };
        // The default grouped candidate and any parked compensation both
        // contain the fixed CRTC property on writable routes. The caller
        // reaches adoption only for an acknowledged real commit.
        self.acknowledge_fixed_refresh();
        // The receipt already decides storage ownership. A legacy cursor
        // ioctl, color preparation or scheduling a fresh frame is new work.
        if !self.enabled {
            self.confirm_cursor_route_dark(may_issue());
        } else if (self.blanked || self.hdr_active()) && may_issue() {
            self.hide_cursor();
        }
        if !self.enabled {
            self.controller.configuration_applied(None);
            self.frames.adopt_configured_scanout(None);
            self.frames.confirm_route_dark();
            return;
        }
        self.native_mode = Some(item.reservation.mode);
        self.mode_blob = item.mode_blob_id();
        self.owned_mode_blob = item.reservation.mode_blob.take();
        let (w, h) = item.reservation.mode.size();
        self.controller
            .configuration_applied(Some(Size::new(i32::from(w), i32::from(h))));
        if was_hdr && !self.hdr_active() && may_issue() {
            self.stage_output_color();
        }
        let buffer = item
            .buffer
            .take()
            .expect("enabled prepared output owns framebuffer");
        let planes = vec![buffer.primary];
        let secure = self.secure_scanout && !planes[0].is_direct_scanout();
        self.frames
            .adopt_configured_scanout(Some(SubmittedFrame::accepted(
                0,
                planes,
                PresentationSubmission::default(),
                Some(buffer.storage),
                secure,
            )));
        self.refresh_hz = super::drm_selection::refresh_rate(item.reservation.mode);
        self.scheduler.set_period(frame_period(self.pacing_rate()));
        if successful_group && !self.blanked && may_issue() {
            self.scheduler.resume();
            self.force_frame = true;
            self.schedule_frame(Reason::Scene, false);
        }
    }
    /// Source candidate and compensation requests for a prepared output.
    /// Its old scanout remains owned until the entire grouped commit resolves.
    pub fn configuration_requests(
        &self,
        device_key: String,
        primary: Option<&PlaneContent>,
        mode_blob: u32,
        hdr_blob: u32,
        enabled: bool,
        park_on_compensation: bool,
    ) -> PreparedOutputRequest {
        self.build_configuration_requests(
            device_key,
            primary,
            mode_blob,
            hdr_blob,
            (enabled, false),
            park_on_compensation,
        )
    }
    fn build_configuration_requests(
        &self,
        device_key: String,
        primary: Option<&PlaneContent>,
        mode_blob: u32,
        hdr_blob: u32,
        (enabled, blanked): (bool, bool),
        park_on_compensation: bool,
    ) -> PreparedOutputRequest {
        let (device, _, _, plane_id) = self.controller.configuration_identity();
        let color_transition =
            hdr_blob != 0 || self.hdr_metadata.is_some() || self.clear_inherited_hdr;
        let candidate = self.controller.build_request(
            primary.map(std::slice::from_ref).unwrap_or_default(),
            true,
            mode_blob,
            !enabled,
            self.secure_scanout,
            color_transition.then_some(hdr_blob),
        );
        let mut old = self.frames.retained_planes().unwrap_or_default().to_vec();
        if !self.enabled && old.is_empty() {
            old.push(PlaneContent {
                plane_id,
                ..Default::default()
            });
        }
        let previous = self.controller.build_request(
            if park_on_compensation { &[] } else { &old },
            true,
            if park_on_compensation {
                0
            } else {
                self.mode_blob
            },
            park_on_compensation || !self.enabled,
            self.secure_scanout,
            color_transition.then_some(if park_on_compensation {
                0
            } else {
                self.hdr_metadata.unwrap_or(0)
            }),
        );
        PreparedOutputRequest {
            device,
            device_key,
            candidate,
            previous,
            inherited: self.clear_inherited_hdr,
            park_on_compensation,
            required_reader: self.configuration_reader(enabled, blanked),
        }
    }
    /// Source native output owns the hardware cursor and informs the atomic
    /// controller before the first modeset.
    pub fn install_cursor(&mut self, cursor: Option<DrmCursor>) {
        if let Some(old) = self.cursor.take() {
            let hidden = old.borrow_mut().hide();
            if !hidden {
                // Never replace a still possible native plane owner.
                self.cursor = Some(old);
                return;
            }
        }
        self.cursor = cursor.map(|mut cursor| {
            if self.cursor_awaits_neutral_crtc {
                cursor.await_neutral_crtc();
            }
            Rc::new(RefCell::new(cursor))
        });
        self.controller.set_hardware_cursor(self.cursor.is_some());
    }
    pub(crate) fn cursor_handle(&self) -> Option<Rc<RefCell<DrmCursor>>> {
        self.cursor.clone()
    }
    pub fn set_cursor_image(&mut self, image: CursorImage<'_>) -> bool {
        if self.retiring
            || self.blanked
            || !self.enabled
            || !self.renderer_issue.get()
            || !(self.session_active)()
        {
            return true;
        }
        if self.hdr_active() {
            return false;
        }
        let accepted = self.cursor.as_ref().is_some_and(|cursor| {
            cursor.try_borrow_mut().is_ok_and(|mut cursor| {
                cursor.set_image(image.pixels, image.size, image.stride, image.hotspot)
            })
        });
        self.sync_cursor_fallback();
        accepted
    }
    pub(crate) fn cursor_fallback_active(&self) -> Option<bool> {
        self.cursor.as_ref()?.try_borrow().ok()?.fallback_active()
    }
    fn sync_cursor_fallback(&mut self) {
        if let Some(cursor) = &self.cursor
            && let Ok(mut cursor) = cursor.try_borrow_mut()
        {
            // Only a positively hidden/dark failed owner allows existing
            // modeset cleanup to clear its old cursor plane. A healthy
            // temporarily blocked owner may resume after a proved new
            // upload, while permanent upload failure stays disabled.
            self.controller
                .set_hardware_cursor(!cursor.fallback_disabled());
            if cursor.take_fallback_ready() {
                self.events.push(OutputFrameEvent::CursorFallbackReady);
            }
        }
    }
    fn confirm_cursor_route_dark(&mut self, may_issue_hide: bool) {
        if let Some(cursor) = &self.cursor {
            let mut cursor = cursor.borrow_mut();
            // Preserve the source's legacy hide attempt on a confirmed
            // disable. If the ioctl rejects an already-dark route, its
            // successful KMS retirement still establishes invisibility.
            if may_issue_hide {
                cursor.hide();
            }
            cursor.confirm_route_dark();
        }
        self.sync_cursor_fallback();
    }
    pub fn hide_cursor(&mut self) {
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().hide();
        }
        self.sync_cursor_fallback();
    }
    pub fn move_cursor(&mut self, position: PointF) {
        if self.retiring || !self.renderer_issue.get() {
            return;
        }
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().move_to(position.to_point());
        }
    }
    pub fn set_presentation_output(&mut self, output: Option<Rc<PresentationOutput>>) {
        self.presentation_output = output;
    }
    /// A backend factory may permanently restrict client-plane promotion
    /// before binding this driver to the output. No topology/settings
    /// setter can grant an unavailable backend ownership capability.
    pub fn without_plane_promotion(mut self) -> Self {
        self.backend_plane_promotion = false;
        self
    }
    pub fn set_direct_scanout(&mut self, enabled: bool) {
        // Mutable topology policy, not a backend capability declaration.
        let previously_allowed = self.plane_promotion_enabled();
        self.direct_scanout = enabled;
        if self.plane_promotion_enabled() == previously_allowed {
            // Unchanged policy, including a backend without promotion
            // support, cannot owe a new display image or a GPU wake.
            return;
        }
        // Source DrmOutput::setDirectScanoutEnabled forces a real frame:
        // otherwise a client buffer can remain on the old primary/overlay
        // plane forever when scene damage has settled. Existing render
        // repair, commit and matching flip retire that actual KMS reader.
        self.force_frame = true;
        self.schedule_frame(Reason::Scene, false);
    }
    /// Effective backend AND topology policy for direct and overlay
    /// promotion. Per-frame color, secure, capture and geometry still apply.
    pub fn plane_promotion_enabled(&self) -> bool {
        self.backend_plane_promotion && self.direct_scanout
    }
    fn backend_allows_planes(&self, planes: &[PlaneContent]) -> bool {
        // Client-backed primary or overlays both require backend support.
        self.backend_plane_promotion || !planes.iter().any(PlaneContent::is_direct_scanout)
    }
    /// Timing-budget comparison only. No changes to output admission.
    pub fn set_cost_shadow(&mut self, enabled: bool) {
        self.scheduler.set_cost_shadow(enabled);
    }
    /// Runtime experiment, bounded by actual native monotonic timing and
    /// the existing two-frame capacity. Secure surfaces retain the source
    /// buffering behavior regardless of desktop preference.
    pub fn set_adaptive_queue_depth(&mut self, requested: bool) {
        self.adaptive_queue_requested = requested;
        self.sync_adaptive_queue_depth();
    }
    fn sync_adaptive_queue_depth(&mut self) {
        self.scheduler.set_adaptive_queue_depth(
            self.adaptive_queue_requested
                && self.monotonic
                && !self.unsynced
                && !self.secure_scanout
                && !self.vrr_drain
                && self.refresh_hz.is_finite()
                && self.refresh_hz > 0.0,
        );
    }
    pub fn set_secure_scanout(&mut self, enabled: bool) {
        let mut gate = self.vrr_admission.get();
        gate.set_secure(enabled);
        self.vrr_admission.set(gate);
        self.apply_secure_scanout(enabled);
    }
    /// Runtime has already latched the latest secure issue policy before
    /// queuing source changes. Draining older visual states must not
    /// overwrite that current shared admission bit.
    pub(crate) fn apply_secure_scanout(&mut self, enabled: bool) {
        if self.secure_scanout == enabled {
            return;
        }
        self.secure_scanout = enabled;
        // Discard/queue/reassert hooks may run after unlock. Do not label an
        // already issued serial as ordinary simply because the gate reopened.
        self.profile_private_through = self.scheduler.last_issued_serial();
        if let Some(profiler) = &mut self.profile_frames {
            profiler.demand = None;
        }
        self.sync_adaptive_queue_depth();
        self.reconcile_vrr_admission();
        self.withdraw_secure_presentation();
    }
    pub fn withdraw_secure_presentation(&mut self) {
        self.frames.withdraw_secure();
        self.force_frame = true;
        if !self.source.accepts_event_commits() && self.secure_route_confirmed_dark() {
            // Each lock/unlock phase has a fresh privacy barrier. An already
            // dark, reader-less head has no flip to offer, and no reason to
            // touch KMS again. Prompt the owner to resample the current fact.
            self.events.push(OutputFrameEvent::SecureDarkChanged);
        } else if !self.protect_without_reader() {
            self.schedule_frame(Reason::Scene, false);
        }
    }
    pub fn route_proof(&self) -> RouteProof {
        self.route_proof
    }
    /// Native renderer readiness requires actual configured composited
    /// storage, not merely a logically enabled head. Unknown/dark routes
    /// cannot establish readiness even if an old scanout lease still exists.
    pub fn configured_composited_output(&self) -> bool {
        (self.session_active)()
            && self.renderer_issue.get()
            && self.enabled()
            && !self.blanked()
            && self.route_proof == RouteProof::Configured
            && self.frames.scanout_composited_primary().is_some()
    }
    pub(crate) fn secure_route_confirmed_dark(&self) -> bool {
        !self.retiring
            && !self.configuring
            && !self.source.is_removed()
            && self.secure_scanout
            && self.vrr_admission.get().secure
            && self.route_proof == RouteProof::ConfirmedDark
            && self.last_presented_secure()
    }
    pub fn last_presented_secure(&self) -> bool {
        (self.session_active)()
            && self.renderer_issue.get()
            && match self.route_proof {
                RouteProof::Unknown => false,
                RouteProof::ConfirmedDark => true,
                RouteProof::Configured => self.blanked || self.frames.last_presented_secure(),
            }
    }
    pub fn set_hdr_metadata(&mut self, metadata: Option<u32>) {
        if !self.renderer_issue.get() {
            return;
        }
        let was_hdr = self.hdr_active();
        self.hdr_metadata = metadata;
        if !was_hdr && self.hdr_active() {
            self.hide_cursor();
        }
        if was_hdr && !self.hdr_active() {
            // The source's SDR output reconfiguration restores the current
            // desired transform on its scanout controller.
            self.stage_output_color();
        }
        self.reconcile_vrr_admission();
    }
    fn await_neutral_cursor_color(&mut self) {
        self.cursor_awaits_neutral_crtc = true;
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().await_neutral_crtc();
        }
    }
    fn stage_output_color(&mut self) -> bool {
        let hardware = self.supports_color_transform();
        let staged = self
            .controller
            .stage_composited_output_color(self.color_transform);
        // Queued (not issued) pixels were prepared for KMS color. Do not
        // attach them to a neutral CRTC after switching to composition.
        // The already submitted flip and all its storage stay untouched.
        if hardware && !self.supports_color_transform() {
            self.await_neutral_cursor_color();
            if let Some(stale) = self.frames.discard_queued() {
                self.discard(stale);
                self.scheduler.failed(stale);
            }
        }
        staged
    }
    pub fn supports_color_transform(&self) -> bool {
        self.controller.supports_color_transform()
    }
    pub fn blends_color_transform(&self) -> bool {
        !self.hdr_active()
            && !self.color_transform.is_identity()
            && !self.supports_color_transform()
    }
    pub fn set_color_transform(&mut self, transform: ColorTransform) {
        if self.retiring || !self.renderer_issue.get() {
            return;
        }
        let changed = transform != self.color_transform;
        let blended = self.blends_color_transform();
        self.color_transform = transform;
        if self.hdr_active() {
            return;
        }
        if self.stage_output_color() {
            if self.enabled && (self.session_active)() {
                self.force_frame = true;
                self.schedule_frame(Reason::Scene, false);
            }
            return;
        }
        if !changed || self.supports_color_transform() {
            return;
        }
        if blended && !self.blends_color_transform() {
            self.untinted_repaints = 4; // source kSwapBuffers
        }
        if self.enabled && (self.session_active)() {
            self.force_frame = true;
            self.schedule_frame(Reason::Scene, false);
        }
    }
    pub fn set_flip_timeout(&mut self, timeout: Duration) {
        if timeout > 0 {
            self.flip_timeout = timeout;
        }
    }
    pub fn flip_timeout_deadline(&self) -> Option<Time> {
        self.timeout_deadline
    }
    pub fn token_for_frame(&self, frame: u64) -> Option<u64> {
        self.tokens.get(&frame).map(|token| token.cookie)
    }
    pub fn pacing_rate(&self) -> f64 {
        if self.unsynced { 60. } else { self.refresh_hz }
    }
    pub fn note_compositor_change(&mut self) {
        self.compositor_change = true;
    }
    pub fn set_full_repaint_query(&mut self, query: Option<Rc<dyn Fn() -> bool>>) {
        self.full_repaint_query = query;
    }
    /// Source scheduleFrame rejects a blanked/retiring output before
    /// evaluating scene work. An ordinary disabled (suspended) output is
    /// different: it still retains scheduler demand for its next enable.
    pub(crate) fn accepts_frame_requests(&self) -> bool {
        self.renderer_issue.get() && !self.retiring && !self.blanked && !self.recovering_flip
    }
    // The gate changes synchronously; application of secure scanout may be deferred.
    // Check both so profiling never observes work in either half of a transition.
    fn trace_generation(&self, frame: u64) -> u64 {
        if self.profile_output == 0 || self.secure_scanout || self.vrr_admission.get().secure {
            return 0;
        }
        let generation = profile::generation();
        if frame == 0 || generation == 0 {
            return generation;
        }
        if frame <= self.profile_private_through {
            return 0;
        }
        self.profile_frame(frame)
            .filter(|mark| {
                mark.generation == generation
                    && mark.secure_epoch == self.vrr_admission.get().secure_epoch
            })
            .map_or(0, |mark| mark.generation)
    }
    fn profile_frame(&self, frame: u64) -> Option<ProfileFrame> {
        self.profile_frames
            .as_ref()?
            .frames
            .iter()
            .find(|mark| mark.serial == frame)
            .copied()
    }
    fn forget_profile_frame(&mut self, frame: u64) {
        if let Some(owner) = &mut self.profile_frames {
            owner.frames.retain(|mark| mark.serial != frame);
        }
    }
    fn trace_instant(&self, name: &'static str, frame: u64) {
        let generation = self.trace_generation(frame);
        if generation != 0 {
            profile::instant_for(generation, name, self.profile_output, frame);
        }
    }
    fn trace_span(&self, name: &'static str, frame: u64) -> Option<ProfileSpan> {
        let generation = self.trace_generation(frame);
        (generation != 0).then(|| ProfileSpan {
            elapsed: Some(profile::span_for(
                generation,
                name,
                self.profile_output,
                frame,
            )),
            revision: self.vrr_admission.get().revision,
            gate: Rc::clone(&self.vrr_admission),
        })
    }
    fn trace_flip_generation(&self, frame: u64, token: &FlipToken) -> u64 {
        let generation = self.trace_generation(0);
        if generation != 0
            && generation == token.profile_generation
            && token.profile_secure_epoch == self.vrr_admission.get().secure_epoch
            && frame > self.profile_private_through
        {
            generation
        } else {
            0
        }
    }
    fn begin_profiled(&mut self, select_demand: bool) -> u64 {
        if self.profile_output == 0 {
            return self.scheduler.begin();
        }
        let generation = self.trace_generation(0);
        let secure_epoch = self.vrr_admission.get().secure_epoch;
        let frame = self.scheduler.begin();
        if frame == 0 {
            return frame;
        }
        let (consumed, snapshot) = self.scheduler.demand_selection();
        if let Some(owner) = &mut self.profile_frames {
            owner.frames.retain(|mark| {
                self.outstanding.contains(&mark.serial) || self.tokens.contains_key(&mark.serial)
            });
            if generation != 0 {
                let demand = select_demand
                    .then(|| {
                        owner.demand.and_then(|demand| {
                            demand.selected(generation, secure_epoch, consumed, snapshot)
                        })
                    })
                    .flatten();
                owner.frames.push(ProfileFrame {
                    serial: frame,
                    generation,
                    secure_epoch,
                    demand,
                });
            }
        }
        frame
    }
    fn suspend_profiled(&mut self) {
        if let Some(owner) = &mut self.profile_frames {
            owner.demand = None;
        }
        self.scheduler.suspend();
    }
    pub fn schedule_frame(&mut self, reason: Reason, full_repaint: bool) {
        self.schedule_frame_with_hint(reason, full_repaint, WakeHint::Unknown);
    }
    pub(crate) fn schedule_frame_with_hint(
        &mut self,
        reason: Reason,
        full_repaint: bool,
        hint: WakeHint,
    ) {
        if !self.accepts_frame_requests() {
            return;
        }
        if matches!(reason, Reason::Startup | Reason::Resume) {
            self.force_frame = true;
        }
        let scene_full = self
            .full_repaint_query
            .as_ref()
            .is_some_and(|query| query());
        // Timestamp the request at actual scheduler admission, not a
        // particular user event or external hierarchy notification.
        let generation = self.trace_generation(0);
        let demand = (generation != 0).then(|| {
            let time = crate::render::output_scheduler::monotonic_now();
            profile::instant_at_for(
                generation,
                match reason {
                    Reason::Startup => "demand.startup",
                    Reason::Resume => "demand.resume",
                    Reason::Scene => "demand.scene",
                    Reason::Surface => "demand.surface",
                    Reason::Decoration => "demand.decoration",
                },
                self.profile_output,
                0,
                time,
            );
            (time, self.vrr_admission.get().secure_epoch)
        });
        if !full_repaint
            && !scene_full
            && !self.force_frame
            && !self.vrr_force_frame
            && !self.retry_full_repaint
        {
            match hint {
                WakeHint::CallbacksOnly => self.scheduler.request_callbacks_only(reason),
                WakeHint::VisualOnly => self.scheduler.request_visual_only(reason),
                WakeHint::Unknown => self.scheduler.request(reason, false),
            }
        } else {
            self.scheduler.request(reason, full_repaint || scene_full);
        }
        if let Some((time, secure_epoch)) = demand
            && let Some(owner) = &mut self.profile_frames
        {
            owner.demand = Some(ProfileDemand {
                generation,
                secure_epoch,
                time,
                serial: self.scheduler.request_serial(),
            });
        }
    }
    pub fn warm_up(&mut self) {
        if self.accepts_frame_requests() {
            self.force_frame = true;
            self.schedule_frame(Reason::Scene, false);
        }
    }
    pub fn hdr_active(&self) -> bool {
        self.hdr_metadata.unwrap_or(0) != 0
    }
    /// The source's posted HDR failure notification is conditional on
    /// the streak still being live; a successful commit or replacement
    /// clears it before the delayed SDR request runs.
    pub(crate) fn hdr_render_failure_pending(&self) -> bool {
        self.hdr_active()
            && self.hdr_failures >= 3
            && !self.retiring
            && self.renderer_issue.get()
            && (self.session_active)()
    }
    fn note_hdr_failure(&mut self) {
        if self.hdr_active() {
            self.hdr_failures += 1;
            if self.hdr_failures == 3 {
                self.events.push(OutputFrameEvent::HdrRenderFailed);
            }
        }
    }
    fn commit(
        &mut self,
        planes: &[PlaneContent],
        modeset: bool,
        frame: u64,
        optional_topology: Option<u64>,
    ) -> Option<CommitReceipt> {
        if !self.optional_topology_current(optional_topology)
            || !self.renderer_issue.get()
            || !(self.session_active)()
            || !self.backend_allows_planes(planes)
        {
            return None;
        }
        let transition = self.refresh_transition();
        // Policy may be revoked inside render callbacks. Never issue an
        // ordinary stale-variable commit; the next real drained source
        // modeset clears the property in the same frame (including secure).
        if !modeset
            && self.accepted_refresh_mode == Some(RefreshMode::Variable)
            && transition == Some(RefreshMode::Fixed)
        {
            self.reconcile_vrr_admission();
            return None;
        }
        let damage = if !modeset
            && optional_topology.is_none()
            && self.route_proof == RouteProof::Configured
            && !self.recovering_flip
            && !self.secure_scanout
            && !self.hdr_active()
            && !self.clear_inherited_hdr
            && self.color_transform.is_identity()
            && self.known_refresh_mode() == Some(RefreshMode::Fixed)
            && !self.force_frame
            && !self.retry_full_repaint
            && transition.is_none()
        {
            self.frames.observed_current_planes().and_then(|previous| {
                QualifiedPrimaryDamage::qualify(previous, planes, self.controller.mode_size())
            })
        } else {
            None
        };
        let refresh = if modeset && optional_topology.is_some() && self.refresh_drained() {
            transition
        } else {
            None
        };
        let expected = self.vrr_admission.get();
        let mut accepted_mode = if modeset {
            self.controller.fixed_refresh_after_modeset()
        } else {
            self.known_refresh_mode()
        };
        let mut accepted_epoch = expected.topology_epoch;
        let output = self.presentation_output.clone();
        let nominal_hz = self.refresh_hz;
        let issue = self.renderer_issue.clone();
        let admission = self.vrr_admission.clone();
        let session_active = &self.session_active;
        // Optional topology proof remains current through both candidate
        // TEST_ONLY and native issue, including the same-prepared fixed
        // fallback. Mandatory startup/recovery modesets carry None.
        let alive = || {
            issue.get()
                && session_active()
                && optional_topology.is_none_or(|epoch| {
                    let gate = admission.get();
                    gate.topology && gate.topology_epoch == epoch
                })
                && self.source.accepts_event_commits()
        };
        let variable_allowed = || {
            alive() && admission.get().allowed() && admission.get().revision == expected.revision
        };
        let mut fence = SyncFence::default();
        let incoming = self.incoming.clone();
        let ready = self.event_ready.clone();
        let was_hardware_color = !self.color_transform.is_identity()
            && !self.hdr_active()
            && self.controller.supports_color_transform();
        let mut issued_at = None;
        let submit_span = self.trace_span("kms.submit_cpu", frame);
        let token = self.source.submit(
            self.controller.crtc_id(),
            move |event| {
                incoming.borrow_mut().push_back((frame, event));
                if let Some(ready) = &ready {
                    ready();
                }
            },
            |token| {
                issued_at = self.controller.commit_for_refresh(
                    planes,
                    modeset,
                    Some(token),
                    self.mode_blob,
                    if modeset { None } else { Some(&mut fence) },
                    self.secure_scanout,
                    self.hdr_metadata.or(self.clear_inherited_hdr.then_some(0)),
                    refresh,
                    damage.as_ref(),
                    self.now.as_ref(),
                    || alive() && (refresh != Some(RefreshMode::Variable) || variable_allowed()),
                );
                if issued_at.is_some() {
                    if refresh == Some(RefreshMode::Variable) {
                        accepted_mode = Some(RefreshMode::Variable);
                    }
                    return true;
                }
                if refresh != Some(RefreshMode::Variable) || !alive() {
                    return false;
                }
                // Optional variable TEST_ONLY or actual commit was refused.
                // Same prepared source planes/token retry the known fixed
                // route. Do not repeatedly test a rejected native route.
                if variable_allowed() {
                    self.vrr_rejected = Some(expected.route_request());
                }
                accepted_epoch = admission.get().topology_epoch;
                accepted_mode = self.controller.fixed_refresh_after_modeset();
                issued_at = self.controller.commit_for_refresh(
                    planes,
                    true,
                    Some(token),
                    self.mode_blob,
                    None,
                    self.secure_scanout,
                    self.hdr_metadata.or(self.clear_inherited_hdr.then_some(0)),
                    None,
                    None,
                    self.now.as_ref(),
                    alive,
                );
                issued_at.is_some()
            },
        );
        drop(submit_span);
        let (token, issued_at) = token.zip(issued_at)?;
        let neutral_color_retry = was_hardware_color && self.blends_color_transform();
        if neutral_color_retry {
            self.await_neutral_cursor_color();
        }
        let profile_generation = self.trace_generation(frame);
        if profile_generation != 0 {
            profile::transaction_for(
                profile_generation,
                if modeset {
                    "kms.modeset_accepted"
                } else {
                    "kms.commit_accepted"
                },
                self.profile_output,
                frame,
                token,
            );
        }
        self.counters.kms_commits = self.counters.kms_commits.saturating_add(1);
        if !modeset {
            self.counters.normal_commits = self.counters.normal_commits.saturating_add(1);
        }
        if modeset && refresh.is_none() {
            // Ordinary startup/retained/dark recovery modeset establishes
            // a new native clock. A pure property transition uses the same
            // CRTC/mode, but still needs its exact new flip for pacing.
            self.invalidate_vrr_clock();
        }
        self.tokens.insert(
            frame,
            FlipToken {
                cookie: token,
                profile_generation,
                profile_secure_epoch: if profile_generation != 0 {
                    self.vrr_admission.get().secure_epoch
                } else {
                    0
                },
                neutral_color_retry,
                // This accepted request cleared the properties or followed
                // an accepted clear on this permanently downgraded CRTC.
                confirms_neutral_color: self.cursor_awaits_neutral_crtc,
                acquires: planes
                    .iter()
                    .filter_map(|plane| plane.acquire_fence.clone())
                    .collect(),
                topology_epoch: accepted_epoch,
                clock_epoch: self.vrr_clock_epoch,
                issued_at,
            },
        );
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().set_flip_pending(true);
        }
        if self.timeout_deadline.is_none() {
            self.timeout_deadline = Some((self.now)() + self.flip_timeout);
        }
        if modeset {
            self.acknowledge_refresh(accepted_mode, accepted_epoch);
            self.clear_inherited_hdr = false;
            if self.hdr_metadata == Some(0) {
                self.hdr_metadata = None;
            }
        }
        if self.hdr_active() {
            self.hdr_failures = 0;
        }
        Some(CommitReceipt {
            fence,
            // Exactly this actual accepted request, even if an invalidation
            // raced after issue. Future route authority is separate.
            presentation: PresentationCommitState::from_accepted(accepted_mode, nominal_hz, output),
        })
    }
    pub fn enable(&mut self, host: &mut (impl OutputDrawHost + ?Sized)) -> bool {
        if self.retiring || !self.renderer_issue.get() {
            return false;
        }
        if !self.source.accepts_event_commits() {
            self.protect_without_reader();
            return false;
        }
        if self.enabled {
            return true;
        }
        if !(self.session_active)() || !self.create_mode_blob() {
            return false;
        }
        // A VT loss invalidates secure presentation. Never reassert desktop
        // scanout solely because an old client/composited frame was retained.
        // In blocked mode, a fresh secure draw performs the blocking modeset.
        if !self.secure_scanout
            && let Some(retained) = self.frames.retained_planes().map(<[PlaneContent]>::to_vec)
        {
            self.scheduler.resume();
            let frame = self.begin_profiled(false);
            let receipt = (frame != 0)
                .then(|| self.commit(&retained, true, frame, None))
                .flatten();
            let Some(receipt) = receipt else {
                self.suspend_profiled();
                return false;
            };
            let presentation = receipt.presentation;
            self.retire_previous_tokens(Some(frame));
            self.frames.resumed_modeset(frame, presentation);
            self.route_proof = RouteProof::Configured;
            self.recovering_flip = false;
            self.enabled = true;
            self.outstanding.push(frame);
            self.scheduler.submitted(frame);
            self.schedule_frame(Reason::Resume, false);
            return true;
        }
        self.enabled = true;
        self.scheduler.resume();
        let frame = self.begin_profiled(false);
        if frame == 0 || !self.render_frame(frame, true, None, host) {
            if frame != 0 {
                self.discard(frame);
            }
            self.protect_without_reader(); // Reader may have failed inside TEST_ONLY.
            self.enabled = false;
            self.suspend_profiled();
            return false;
        }
        self.route_proof = RouteProof::Configured;
        self.recovering_flip = false;
        self.scheduler.submitted(frame);
        self.events.push(OutputFrameEvent::Drawn { frame });
        true
    }
    fn discard(&mut self, frame: u64) {
        self.outstanding.retain(|f| *f != frame);
        self.record_discard(frame);
    }
    fn record_discard(&mut self, frame: u64) {
        self.trace_instant("frame.discarded", frame);
        self.forget_profile_frame(frame);
        self.events.push(OutputFrameEvent::Discarded { frame });
    }
    fn attempt(
        &mut self,
        frame: u64,
        modeset: bool,
        optional_topology: Option<u64>,
        allow_promotion: bool,
        retry: bool,
        prepared: &mut bool,
        host: &mut (impl OutputDrawHost + ?Sized),
    ) -> bool {
        if !self.source.accepts_event_commits()
            || !self.optional_topology_current(optional_topology)
            || !self.enabled
            || self.blanked
            || !self.renderer_issue.get()
            || !(self.session_active)()
        {
            return false;
        }
        let blended = self.blends_color_transform();
        let generation = self.trace_generation(frame);
        let request = DrawRequest {
            mode_blob: self.mode_blob,
            frame,
            sample_time: self.scheduler.sample_time(),
            period: self.scheduler.period(),
            modeset,
            allow_promotion,
            secure_scanout: self.secure_scanout,
            profile_scope: (generation != 0).then(|| DrawProfileScope {
                generation,
                revision: self.vrr_admission.get().revision,
                gate: self.vrr_admission.clone(),
            }),
            retry,
            force_full_repaint: self.retry_full_repaint || retry || self.untinted_repaints > 0,
            hdr_active: self.hdr_active(),
            software_tint: if blended {
                self.color_transform
            } else {
                ColorTransform::default()
            },
            previous_composited: self
                .frames
                .scanout_composited_primary()
                .cloned()
                .unwrap_or_default(),
        };
        let result = {
            let _elapsed = self.trace_span(
                if retry {
                    "frame.render_retry_cpu"
                } else {
                    "frame.render_attempt_cpu"
                },
                frame,
            );
            host.render_attempt(request, prepared, &mut self.controller)
        };
        if host.take_renderer_begin() {
            self.counters.renders = self.counters.renders.saturating_add(1);
        }
        if host.take_composited_swap() {
            if blended {
                self.untinted_repaints = 0;
            } else {
                self.untinted_repaints = self.untinted_repaints.saturating_sub(1);
            }
        }
        if *prepared && !self.outstanding.contains(&frame) {
            self.outstanding.push(frame);
        }
        let Some(result) = result else {
            host.finish_attempt();
            return false;
        };
        if !self.renderer_issue.get()
            || !self.source.accepts_event_commits()
            || (host.requires_native_readiness() && host.fatal_error().is_some())
        {
            // This result may own actual GPU work. Dropping the uncommitted
            // display claim does not retire its independent Vulkan proof.
            host.finish_attempt();
            return false;
        }
        let Some(route) = result.execution_route() else {
            host.finish_attempt();
            return false;
        };
        if !self.backend_allows_planes(&result.planes) {
            // Never accept or queue even a misclassified backend-unsupported
            // client plane. Keep actual GPU retirement independent.
            host.finish_attempt();
            return false;
        }
        let queue = !modeset && self.frames.pending_frame().is_some();
        let receipt = if queue {
            None
        } else {
            let Some(receipt) = self.commit(&result.planes, modeset, frame, optional_topology)
            else {
                host.finish_attempt();
                return false;
            };
            Some(receipt)
        };
        // Exact atomic receipt is frozen before external host callbacks.
        // A queued frame obtains no presentation state until its own commit.
        // Source counts accepted render plans, including accepted queue
        // reservations. A later discard does not fabricate a completion.
        self.trace_instant(
            match route {
                PresentRoute::DirectScanout { .. } => "frame.scanout_direct",
                PresentRoute::Composited => "frame.scanout_composited",
                PresentRoute::CompositedWithOverlays { .. } => "frame.scanout_overlay",
            },
            frame,
        );
        if matches!(route, PresentRoute::DirectScanout { .. }) {
            self.counters.direct_scanout_frames =
                self.counters.direct_scanout_frames.saturating_add(1);
        }
        if route.has_overlays() {
            self.counters.overlay_frames = self.counters.overlay_frames.saturating_add(1);
        }
        host.presentation_submitted(&result.presentation);
        let secure = self.secure_scanout
            && matches!(route, PresentRoute::Composited)
            && result.secure_content;
        let mut submitted = SubmittedFrame::accepted(
            frame,
            result.planes,
            result.presentation,
            result.composited,
            secure,
        );
        submitted.set_drawn(result.drawn_at, result.drawn_fence);
        submitted.set_drawn_mark(result.drawn_mark);
        if queue {
            self.trace_instant("frame.queued", frame);
            self.counters.queued_accepted = self.counters.queued_accepted.saturating_add(1);
            if let Some(stale) = self.frames.queue(submitted) {
                self.discard(stale);
                self.scheduler.failed(stale);
            }
        } else if modeset {
            self.retire_previous_tokens(Some(frame));
            self.frames.modeset_committed(
                submitted,
                receipt
                    .expect("accepted modeset owns presentation state")
                    .presentation,
            );
        } else {
            let receipt = receipt.expect("accepted flip owns presentation state");
            self.frames
                .committed(submitted, receipt.fence, receipt.presentation);
        }
        host.finish_attempt();
        true
    }
    fn render_frame(
        &mut self,
        frame: u64,
        modeset: bool,
        optional_topology: Option<u64>,
        host: &mut (impl OutputDrawHost + ?Sized),
    ) -> bool {
        let mut prepared = false;
        let promotion =
            self.plane_promotion_enabled() && !self.hdr_active() && !self.secure_scanout;
        if self.attempt(
            frame,
            modeset,
            optional_topology,
            promotion,
            false,
            &mut prepared,
            host,
        ) {
            return true;
        }
        if !self.optional_topology_current(optional_topology)
            || !self.plane_promotion_enabled()
            || self.hdr_active()
            || !self.enabled
            || host.fatal_error().is_some()
            || host.retry_waiting()
        {
            return false;
        }
        self.attempt(
            frame,
            modeset,
            optional_topology,
            false,
            true,
            &mut prepared,
            host,
        )
    }
    pub fn wakeup(&mut self, host: &mut (impl OutputDrawHost + ?Sized)) {
        if !self.renderer_issue.get() {
            return;
        }
        self.reconcile_vrr_admission();
        let frame = self.begin_profiled(true);
        if frame == 0 {
            return;
        }
        let compositor_change = std::mem::take(&mut self.compositor_change);
        let sample_time = self.scheduler.sample_time();
        let gate = self.vrr_admission.get();
        let optional_topology =
            (gate.topology && self.refresh_transition().is_some() && self.refresh_drained())
                .then_some(gate.topology_epoch);
        let mut plan = {
            let _elapsed = self.trace_span("frame.plan_cpu", frame);
            host.plan_frame(sample_time)
        };
        if !self.renderer_issue.get()
            || (host.requires_native_readiness() && host.fatal_error().is_some())
        {
            self.discard(frame);
            self.scheduler.failed(frame);
            return;
        }
        if self.vrr_force_frame && optional_topology.is_none() {
            // An accepted older cookie still owns the transition drain.
            // Its matching retirement will rearm this optional demand.
            self.vrr_force_frame = false;
        }
        if self.force_frame
            || (self.vrr_force_frame
                && optional_topology.is_some()
                && self.optional_topology_current(optional_topology))
        {
            if !matches!(plan, FramePlan::Present(_)) {
                self.counters.frame_plans.forced_upgrade =
                    self.counters.frame_plans.forced_upgrade.saturating_add(1);
            }
            plan = plan.force();
        }
        if matches!(plan, FramePlan::CopiesOnly(_)) {
            let demand = {
                let _elapsed = self.trace_span("frame.prepare_copies_cpu", frame);
                host.prepare_required_copies()
            };
            if !self.renderer_issue.get()
                || (host.requires_native_readiness() && host.fatal_error().is_some())
            {
                self.discard(frame);
                self.scheduler.failed(frame);
                return;
            }
            let Some(demand) = demand else {
                // A busy renderer/hierarchy must not release its
                // unfinished claims or invent a real presentation.
                self.scheduler.failed(frame);
                return;
            };
            plan = demand.plan(false);
            if matches!(plan, FramePlan::CopiesOnly(_)) {
                // A release callback can commit a newer required copy.
                // Keep the source request pending with existing backoff.
                self.scheduler.failed(frame);
                return;
            }
            if matches!(plan, FramePlan::Idle | FramePlan::CallbacksOnly) {
                let callbacks = matches!(plan, FramePlan::CallbacksOnly);
                let deferred = callbacks && !self.scheduler.callbacks_only_ready(frame);
                if callbacks && !deferred && !host.dispatch_callbacks_only(sample_time) {
                    self.scheduler.failed(frame);
                    return;
                }
                self.trace_instant("frame.copies_only", frame);
                self.counters.frame_plans.copies_only =
                    self.counters.frame_plans.copies_only.saturating_add(1);
                if callbacks && !deferred {
                    self.scheduler.callbacks_only_completed(frame);
                } else if !callbacks {
                    self.scheduler.skipped(frame);
                }
                return;
            }
            // Newly exposed visual work needs the ordinary Present path.
        }
        match plan {
            FramePlan::Idle => {
                self.trace_instant("frame.idle", frame);
                self.counters.frame_plans.idle = self.counters.frame_plans.idle.saturating_add(1);
                self.scheduler.skipped(frame);
                return;
            }
            FramePlan::CallbacksOnly => {
                if !self.scheduler.callbacks_only_ready(frame) {
                    return;
                }
                if host.dispatch_callbacks_only(sample_time) {
                    // No presentation event, GPU draw, or atomic submission.
                    self.trace_instant("frame.callbacks_only", frame);
                    self.counters.frame_plans.callbacks_only =
                        self.counters.frame_plans.callbacks_only.saturating_add(1);
                    self.scheduler.callbacks_only_completed(frame);
                    return;
                }
                self.counters.frame_plans.callback_fallback = self
                    .counters
                    .frame_plans
                    .callback_fallback
                    .saturating_add(1);
            }
            FramePlan::Present(_) => {}
            FramePlan::CopiesOnly(_) => unreachable!("copy-only work handled above"),
        }
        if self.accepted_refresh_mode == Some(RefreshMode::Variable)
            && !self.vrr_admission.get().topology
        {
            // This previously variable route is no longer known-current.
            // Do not relight it merely because a source hint arrived;
            // rebind requests a genuine fixed image from the new authority.
            self.scheduler.skipped(frame);
            return;
        }
        self.counters.frame_plans.record_present(plan);
        // A positively dark route is a mandatory source recovery modeset.
        // Optional transitions instead retain their captured binding proof.
        let modeset = self.route_proof == RouteProof::ConfirmedDark || optional_topology.is_some();
        if self.render_frame(frame, modeset, optional_topology, host) {
            self.route_proof = RouteProof::Configured;
            self.force_frame = false;
            self.retry_full_repaint = false;
            self.scheduler.submitted(frame);
            self.events.push(OutputFrameEvent::Drawn { frame });
            if compositor_change {
                self.events.push(OutputFrameEvent::CompositorFrameDrawn);
            }
        } else {
            self.discard(frame);
            if self.protect_without_reader() {
                return;
            }
            if !self.source.accepts_event_commits()
                || !self.optional_topology_current(optional_topology)
            {
                // An already prepared target may need future repair, but
                // neither a lost reader nor a withdrawn optional request can
                // retry-force KMS. A fresh actual binding may rearm.
                self.scheduler.skipped(frame);
                self.retry_full_repaint = true;
                self.vrr_force_frame = false;
                self.reconcile_vrr_admission();
                return;
            }
            self.scheduler.failed(frame);
            // Rendering may already have updated the renderer's repair
            // history before the KMS commit failed; the display still owes
            // the image. Keep debt even without another client commit.
            self.force_frame = true;
            self.retry_full_repaint = true;
            self.scheduler.request(Reason::Scene, true);
            self.note_hdr_failure();
        }
    }
    fn commit_queued(&mut self) {
        let Some(queued) = self.frames.take_queued() else {
            return;
        };
        let frame = queued.frame;
        let receipt = if self.enabled && !self.blanked {
            self.commit(queued.planes(), false, frame, None)
        } else {
            None
        };
        if let Some(receipt) = receipt {
            self.frames
                .committed(queued, receipt.fence, receipt.presentation);
        } else {
            drop(queued);
            self.discard(frame);
            self.scheduler.failed(frame);
            if self.protect_without_reader() {
                return;
            }
            if self.enabled && !self.blanked && self.source.accepts_event_commits() {
                self.force_frame = true;
                self.retry_full_repaint = true;
                self.scheduler.request(Reason::Scene, true);
                self.note_hdr_failure();
            }
        }
    }
    /// Native source queues records by the original per-frame token. Calling
    /// this after epoll dispatch does not hold a renderer/client borrow.
    pub fn dispatch_events(&mut self) {
        let _ = self.dispatch_events_checked(false);
    }
    pub(crate) fn dispatch_native_events(&mut self) -> Option<u64> {
        self.dispatch_events_checked(true)
    }
    fn dispatch_events_checked(&mut self, native: bool) -> Option<u64> {
        while self.renderer_issue.get() {
            let next = self.incoming.borrow_mut().pop_front();
            let Some((frame, event)) = next else {
                break;
            };
            // A valid presentation callback can dispatch another native
            // event reentrantly. Validate each matching newly arrived cookie
            // too, not just the queue snapshot taken before this loop.
            if native && self.native_flip_acquire_unproved(frame, &event) {
                self.incoming.borrow_mut().push_front((frame, event));
                return Some(frame);
            }
            self.on_page_flip(frame, event);
        }
        None
    }
    /// Exact accepted page-flip event count, not wake or attempted commit.
    pub(crate) fn confirmed_flip_count(&self) -> u64 {
        self.completions
    }
    fn on_page_flip(&mut self, frame: u64, event: PageFlipEvent) {
        if self
            .tokens
            .get(&frame)
            .is_none_or(|token| token.cookie != event.token)
        {
            return;
        }
        let token = self
            .tokens
            .remove(&frame)
            .expect("matching native flip owner");
        // This is dispatch time, not the time photons reached the display.
        let generation = self.trace_flip_generation(frame, &token);
        if generation != 0 {
            profile::transaction_for(
                generation,
                "kms.flip_dispatched",
                self.profile_output,
                frame,
                token.cookie,
            );
        }
        let presented = self.observe_flip_clock(&token, event);
        self.frames
            .complete_presentation(frame, presented, event.sequence, self.unsynced);
        self.completions = self.completions.saturating_add(1);
        self.last_sequence = event.sequence;
        // Raw kernel counters are diagnostic only; never feed them to clients.
        let time_ms = event
            .seconds
            .wrapping_mul(1000)
            .wrapping_add(event.microseconds / 1000);
        self.counters.last_kernel_time_ms = time_ms;
        if !self.renderer_issue.get() {
            // Actual feedback may synchronously withdraw the session. This
            // already-qualified matching flip can retire previous storage,
            // but must not unblock a deferred cursor upload or new commit.
            self.frames.advance_scanout(frame);
            return;
        }
        if self.recovering_flip {
            // Actual matching late event can prove retirement; feedback was
            // discarded on timeout. Never publish a fake presentation.
            self.frames.advance_scanout(frame);
            if self.tokens.is_empty() && self.frames.pending_frame().is_none() {
                self.finish_recovery(RouteProof::Configured);
            }
            return;
        }
        self.finish_flip(frame, presented, &token);
    }
    fn settle_cursor_flip(&self) {
        if let Some(cursor) = &self.cursor {
            let mut cursor = cursor.borrow_mut();
            if !self.renderer_issue.get() {
                // hide clears both deferred upload and move before releasing
                // the cursor's flip hold. Never relight a withdrawn route.
                cursor.hide();
            }
            cursor.set_flip_pending(false);
        }
    }
    fn finish_flip(
        &mut self,
        frame: u64,
        presented: Option<PresentationTimestamp>,
        token: &FlipToken,
    ) {
        self.timeout_deadline = (!self.tokens.is_empty()).then(|| (self.now)() + self.flip_timeout);
        // Only a cookie issued after the route switched can prove that
        // applying shader gains to the independent cursor plane is safe.
        // A failed clear, stale flip or older in-flight frame cannot.
        if token.confirms_neutral_color
            && self.cursor_awaits_neutral_crtc
            && self.enabled
            && (self.session_active)()
            && self.accepts_frame_requests()
        {
            self.cursor_awaits_neutral_crtc = false;
            let desired = if self.blends_color_transform() {
                self.color_transform
            } else {
                ColorTransform::default()
            };
            if let Some(cursor) = &self.cursor {
                cursor.borrow_mut().observe_neutral_crtc(desired);
            }
        }
        // Release deferred cursor only on a matching observed flip.
        if self.tokens.is_empty() {
            self.settle_cursor_flip();
        }
        // The raw feedback callback may have synchronously invalidated
        // this route after the original timestamp was checked.
        self.sync_refresh_clock_authority();
        // Consume the native query/fence once, irrespective of profiling. A
        // completion is a point on the monotonic timeline, not elapsed GPU time.
        let observed_generation = self.trace_flip_generation(frame, token);
        let (drawn, duration) = self
            .frames
            .pending_profiled_draw_observation(frame, observed_generation);
        let drawn = drawn.filter(|seen| self.scheduler.accept_draw_observation(frame, *seen));
        if self.frames.advance_observed_scanout(frame) {
            self.commit_queued();
        }
        self.sync_refresh_clock_authority();
        let presented = presented.filter(|_| self.owns_flip_clock(token));
        let paced_stamp = presented
            .filter(|_| self.accepted_refresh_mode().is_some())
            .map(PresentationTimestamp::nanos);
        let generation = self.trace_flip_generation(frame, token);
        let output = if generation == 0 {
            0
        } else {
            self.profile_output
        };
        if self
            .scheduler
            .complete_profiled(frame, paced_stamp, output, generation)
        {
            if generation != 0 {
                let mark = drawn.and_then(|draw| {
                    draw.profile_marker(presented.map(PresentationTimestamp::nanos))
                });
                if let Some((name, done)) = mark {
                    profile::instant_at_for(generation, name, output, frame, done);
                }
                if generation == observed_generation
                    && let Some(duration) = duration
                {
                    // A GPU interval needs both the original paired proof and
                    // this accepted draw observation; do not use fallback time.
                    let duration = match duration {
                        GpuDurationSample::Measured(_)
                            if !mark.is_some_and(|(name, _)| name == "gpu.draw_complete") =>
                        {
                            GpuDurationSample::Unavailable
                        }
                        other => other,
                    };
                    duration.emit(generation, output, frame);
                }
                if let Some(stamp) = presented {
                    profile::transaction_at_for(
                        generation,
                        "kms.presented",
                        output,
                        frame,
                        token.cookie,
                        stamp.nanos(),
                    );
                    if let Some(demand) = self.profile_frame(frame).and_then(|mark| mark.demand)
                        && stamp.nanos() >= demand
                    {
                        profile::transaction_at_for(
                            generation,
                            "frame.demand_selected",
                            output,
                            frame,
                            token.cookie,
                            demand,
                        );
                    }
                }
            }
            self.forget_profile_frame(frame);
            self.outstanding.retain(|f| *f != frame);
            self.events.push(OutputFrameEvent::ImagePresented {
                frame,
                monotonic_ns: presented.map(|stamp| stamp.nanos() as u64),
            });
            self.events.push(OutputFrameEvent::Presented { frame });
        }
        // The accepted identity retry preserved the original prepared pixels
        // and presentation cookie; it did not paint the requested tint. If
        // nothing newer is already submitted, wake the *existing* scene
        // after this actual flip even when all clients are idle. Exact token
        // consumption makes this a single repair, not a periodic repaint.
        if token.neutral_color_retry
            && self.blends_color_transform()
            && self.frames.pending_frame().is_none()
            && self.enabled
            && (self.session_active)()
            && self.accepts_frame_requests()
        {
            self.force_frame = true;
            self.schedule_frame(Reason::Scene, true);
        }
        self.reconcile_vrr_admission();
    }
    /// Stop pacing and abandon presentation feedback, not native storage.
    fn quarantine_flip(&mut self) {
        if !self.recovering_flip {
            self.recovering_flip = true;
            self.invalidate_vrr_clock();
            self.route_proof = RouteProof::Unknown;
            self.frames.withdraw_secure();
            self.suspend_profiled();
            // Feedback is invalidated immediately, but scanout/pending
            // buffers are retained until KMS confirms a replacement.
            self.frames.abandon_presentation();
            if let Some(queued) = self.frames.discard_queued() {
                self.discard(queued);
            }
            for frame in std::mem::take(&mut self.outstanding) {
                self.record_discard(frame);
            }
        }
    }

    /// The same tokenless, blocking KMS proof for a timed-out secure flip and
    /// a lock transition which has no usable event reader in the first place.
    fn confirm_secure_dark(&mut self) -> bool {
        let hdr = self.hdr_active().then_some(0);
        let authorized = || {
            self.renderer_issue.get()
                && (self.session_active)()
                && !self.retiring
                && !self.configuring
                && self.vrr_admission.get().secure
                && !self.source.is_removed()
        };
        if !self.controller.disable_while(hdr, authorized) {
            return false;
        }
        self.acknowledge_fixed_refresh();
        self.retire_previous_tokens(None);
        self.frames.release_scanout_buffers();
        self.frames.confirm_route_dark();
        self.confirm_cursor_route_dark(true);
        self.finish_recovery(RouteProof::ConfirmedDark);
        self.events.push(OutputFrameEvent::SecureDarkChanged);
        true
    }

    /// A lock is not allowed to rely on an unobservable event; even an idle
    /// output with no flip timer may still be showing the desktop. Make one
    /// blocking detach attempt on this explicit transition. On refusal, no
    /// dark acknowledgement and no autonomous render/disable retry storm.
    fn protect_without_reader(&mut self) -> bool {
        if self.source.accepts_event_commits()
            || !self.secure_scanout
            || !self.vrr_admission.get().secure
            || self.source.is_removed()
            || self.retiring
            || self.configuring
            || self.blanked
            || self.route_proof == RouteProof::ConfirmedDark
            || !(self.enabled || self.frames.retained_planes().is_some())
        {
            return false;
        }
        self.quarantine_flip();
        // A previously accepted flip already has an authorised recovery timer.
        // Preserve it on refusal; an idle output gets no new timer here.
        if !self.confirm_secure_dark() {
            crate::core::logging::cf_drm().log(crate::core::logging::LogLevel::Warning, |log| {
                log.append("Cannot confirm a dark DRM route after page-flip reader loss");
            });
        }
        true
    }

    /// Only the explicit source timer can abandon a lost flip. Ordinary
    /// elapsed time or an unrelated cookie must never finish another frame.
    pub fn on_flip_timeout(&mut self) {
        if !self.renderer_issue.get() {
            return;
        }
        if self
            .timeout_deadline
            .is_none_or(|deadline| (self.now)() < deadline)
        {
            return;
        }
        if self.tokens.is_empty() {
            return;
        }
        self.quarantine_flip();
        if !(self.session_active)() {
            self.timeout_deadline = None;
            return;
        }
        // Never reassert retained desktop pixels during a blocked transition.
        // A successful blocking disable proves darkness and retirement while
        // keeping the logical head enabled. Re-enable it with a fresh secure
        // render/modeset. On failure retain every possible storage owner and
        // never acknowledge a secure presentation.
        if self.secure_scanout {
            if !self.confirm_secure_dark() {
                self.timeout_deadline = Some((self.now)() + self.flip_timeout);
            }
            return;
        }
        let retained = self.frames.retained_planes().map(<[PlaneContent]>::to_vec);
        // A blocking atomic reassertion proves old scanout retirement
        // without manufacturing a page-flip timestamp. Retain all possible
        // owners even on error. Retry only while an actual fault is pending.
        let recovered = retained.as_ref().is_some_and(|planes| {
            self.backend_allows_planes(planes)
                && self.controller.commit(
                    planes,
                    true,
                    None,
                    self.mode_blob,
                    None,
                    self.secure_scanout,
                    self.hdr_metadata,
                )
        });
        if recovered {
            self.acknowledge_fixed_refresh();
            if let Some(frame) = self.frames.pending_frame() {
                self.frames.advance_scanout(frame);
            }
            self.retire_previous_tokens(None);
            self.finish_recovery(RouteProof::Configured);
        } else {
            self.timeout_deadline = Some((self.now)() + self.flip_timeout);
        }
    }
    fn finish_recovery(&mut self, proof: RouteProof) {
        self.timeout_deadline = None;
        self.recovering_flip = false;
        self.route_proof = proof;
        self.settle_cursor_flip();
        self.force_frame = true;
        self.retry_full_repaint = true;
        if self.renderer_issue.get()
            && self.enabled
            && (self.session_active)()
            && !self.blanked
            && self.source.accepts_event_commits()
        {
            self.scheduler.resume();
            self.schedule_frame(Reason::Scene, true);
        }
    }
    /// Source retirement after the entire replacement topology has been
    /// prepared. A failed atomic retire retains all KMS buffer owners.
    pub fn retire_for_reprobe(&mut self, connector_exists: bool, keep_route: bool) -> bool {
        self.retire_for_reprobe_checked(connector_exists, keep_route)
            .is_ok()
    }
    /// Native ownership needs the difference between an unavailable route
    /// and a rejected KMS retirement. The latter has already stopped this
    /// output and may leave real old scanout storage owned by KMS.
    pub(crate) fn retire_for_reprobe_checked(
        &mut self,
        connector_exists: bool,
        keep_route: bool,
    ) -> io::Result<()> {
        if self.configuring {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.retiring = true;
        self.invalidate_vrr_clock();
        self.accepted_refresh_mode = None;
        self.refresh_clock_known = false;
        self.scheduler.set_refresh_mode(RefreshMode::Fixed);
        self.set_vrr_drain(false);
        self.vrr_force_frame = false;
        self.timeout_deadline = None;
        self.suspend_profiled();
        self.hide_cursor();
        if !(self.session_active)() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        // Preserving a route without an owner transfer is safe only if
        // there is no compositor-owned scanout storage to return. A
        // composited GBM front BO is also a live reader, not just a client FB.
        let preserve = keep_route
            && connector_exists
            && !self.hdr_active()
            && self.frames.retained_planes().is_none();
        if !preserve
            && !self
                .controller
                .retire_for_reprobe(connector_exists, self.hdr_active().then_some(0))
        {
            return Err(io::Error::other(
                "atomic KMS route retirement rejected during reprobe",
            ));
        }
        self.finish_reprobe_retirement(!preserve);
        Ok(())
    }
    /// Source retireDevice: the card is confirmed absent in the primary
    /// resource enumeration. No KMS request is valid or necessary now.
    pub fn retire_removed_device(&mut self) {
        self.retiring = true;
        self.invalidate_vrr_clock();
        self.accepted_refresh_mode = None;
        self.refresh_clock_known = false;
        self.scheduler.set_refresh_mode(RefreshMode::Fixed);
        self.set_vrr_drain(false);
        self.vrr_force_frame = false;
        self.timeout_deadline = None;
        self.suspend_profiled();
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().abandon_removed_device();
        }
        self.finish_reprobe_retirement(true);
    }
    fn finish_reprobe_retirement(&mut self, dark_proven: bool) {
        self.enabled = false;
        self.route_proof = RouteProof::Unknown;
        self.recovering_flip = false;
        self.frames.discard_queued();
        for frame in std::mem::take(&mut self.outstanding) {
            self.record_discard(frame);
        }
        self.retire_previous_tokens(None);
        self.frames.release_scanout_buffers();
        if dark_proven {
            self.frames.confirm_route_dark();
            self.confirm_cursor_route_dark(true);
        }
        self.frames.withdraw_secure();
        self.destroy_mode_blob();
        self.hdr_metadata = None;
        self.owned_hdr_blob = None;
        self.frames.abandon_presentation();
        self.full_repaint_query = None;
        self.event_ready = None;
    }
    pub fn disable(&mut self) {
        self.invalidate_vrr_clock();
        let session_active = (self.session_active)();
        if !session_active {
            self.accepted_refresh_mode = None;
            self.refresh_clock_known = false;
            self.scheduler.set_refresh_mode(RefreshMode::Fixed);
        }
        self.timeout_deadline = None;
        self.suspend_profiled();
        self.set_vrr_drain(false);
        self.vrr_force_frame = false;
        self.frames.discard_queued();
        for frame in std::mem::take(&mut self.outstanding) {
            self.record_discard(frame);
        }
        // Once an outstanding frame has been discarded for a seat/power
        // transition, never publish its delayed presentation feedback.
        self.frames.abandon_presentation();
        let needs_disable = self.enabled || self.frames.retained_planes().is_some();
        if needs_disable {
            self.route_proof = RouteProof::Unknown;
            self.accepted_refresh_mode = None;
            self.refresh_clock_known = false;
            if session_active && self.controller.disable(self.hdr_active().then_some(0)) {
                self.acknowledge_fixed_refresh();
                self.retire_previous_tokens(None);
                self.frames.release_scanout_buffers();
                self.frames.confirm_route_dark();
                self.confirm_cursor_route_dark(true);
                self.hdr_metadata = None;
                self.owned_hdr_blob = None;
                self.route_proof = RouteProof::ConfirmedDark;
                self.recovering_flip = false;
            }
        }
        self.hide_cursor();
        self.enabled = false;
        self.frames.withdraw_secure();
        self.destroy_mode_blob();
    }
}
impl Drop for DrmOutputFrames {
    fn drop(&mut self) {
        self.disable();
        for token in std::mem::take(&mut self.tokens).into_values() {
            self.source.retire(token.cookie);
        }
        // A failed/inactive disable leaves committed frames unproven.
        // SubmittedFrame::drop quarantines those storage owners.
    }
}

#[cfg(test)]
mod profile_demand_tests {
    use super::ProfileDemand;

    #[test]
    fn selects_only_a_request_consumed_by_that_attempt_and_capture() {
        let latest = ProfileDemand {
            serial: 11,
            time: 120,
            generation: 2,
            secure_epoch: 4,
        };
        // Requests 9..11 coalesced; latest accepted request belongs to the
        // real scheduler snapshot, not a time-nearest prepared image.
        assert_eq!(latest.selected(2, 4, 8, 11), Some(120));
        assert_eq!(latest.selected(2, 4, 8, 10), None); // request after begin
        assert_eq!(latest.selected(2, 4, 11, 12), None); // consumed/skipped earlier
        assert_eq!(latest.selected(3, 4, 8, 11), None); // prior capture
        assert_eq!(latest.selected(2, 5, 8, 11), None); // secure transition
    }
}
