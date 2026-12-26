// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmOutput scheduling and KMS frame submission/retirement
//! orchestration. Drawing itself is supplied by the original renderer host;
//! this module owns no alternate scene or renderer.
use super::{
    composited_buffer::CompositedBuffer,
    drm_cursor::DrmCursor,
    drm_framebuffer::PropertyBlob,
    drm_output_configuration::{ConfigurationRoute, PreparedOutputRequest},
    drm_properties::make_hdr10_metadata,
    frame_plan::{FrameDemand, FramePlan, PresentRoute},
    page_flip_events::{DrmPageFlipSource, PageFlipEvent},
    presentation_tracker::PresentationCommitState,
    scanout_controller::{PlaneContent, ScanoutController},
    scene_output_host::{
        CompositedTarget, FrameReadiness, NativeFrameRenderer, PreparedCompositedTarget,
    },
    submitted_frame::{CompositedFrameStorage, OutputFrames, SubmittedFrame},
};
use crate::render::{
    color_transform::ColorTransform,
    cursor_sink::CursorImage,
    output_scheduler::{Duration, OutputScheduler, Reason, SECOND, Time},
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
    pub retry: bool,
    pub force_full_repaint: bool,
    pub previous_composited: PlaneContent,
    /// Effective native output mode, not the requested display setting.
    pub hdr_active: bool,
    /// Source encoded-value tint only when KMS cannot apply it.
    pub software_tint: ColorTransform,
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
        aimed_ns: u64,
    },
    Discarded {
        frame: u64,
    },
    ImagePresented {
        frame: u64,
        monotonic_ns: u64,
    },
    Presented {
        frame: u64,
        time_ms: u32,
    },
    CompositorFrameDrawn,
    /// True only on a matching measured missed deadline; false withdraws
    /// an earlier pressure streak. Ordinary frames emit no extra event.
    DeadlinePressure(bool),
    HdrRenderFailed,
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
    acquires: Vec<Rc<SyncFence>>,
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
    recovering_flip: bool,
    configuring: bool,
    retiring: bool,
    force_frame: bool,
    full_repaint_query: Option<Rc<dyn Fn() -> bool>>,
    retry_full_repaint: bool,
    compositor_change: bool,
    last_deadline_pressure: bool,
    // Backend support is a one-way construction restriction; topology
    // publication may only change the requested direct/overlay policy.
    backend_plane_promotion: bool,
    direct_scanout: bool,
    secure_scanout: bool,
    color_transform: ColorTransform,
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
            recovering_flip: false,
            configuring: false,
            retiring: false,
            force_frame: true,
            full_repaint_query: None,
            retry_full_repaint: false,
            compositor_change: false,
            last_deadline_pressure: false,
            backend_plane_promotion: true,
            direct_scanout: true,
            secure_scanout: false,
            color_transform: ColorTransform::default(),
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
    pub(crate) fn renderer_issue_gate(&self) -> Rc<Cell<bool>> {
        self.renderer_issue.clone()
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
        format!(
            "Output scheduling {:?} duration-ms {} process-CPU-ms {} refresh-Hz {} pacing-Hz {} period-ns {} renders {} KMS-commits {} normal-commits {} unique-completions {} missed-slots {} late-demand {} requests {} coalesced {} failures {} stale-completions {} skipped {} direct-scanout-frames {} overlay-frames {} plane-test-failures {} scanout-import-failures {} hardware-cursor {} last-kernel-sequence {} last-kernel-time-ms {} draw-budget-ms {} slowest-draw-ms {} reasons startup/resume/scene/surface/decoration {} {} {} {} {} plan-idle {} plan-callback-only {} plan-present {} plan-force-upgrade {} plan-callback-fallback {} plan-scene-damage {} plan-feedback {} plan-producer {} plan-capture {} queued-accepted {} pending-current {} pending-limit {} pending-high-water {} timed-draws {} demand-probes {} demand-suppressed {} demand-conservative {} adaptive-queue-enabled {} adaptive-healthy-samples {} adaptive-downshifts {} adaptive-upshifts {}",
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
        )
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
        self.accepted_refresh_mode
    }
    /// The shared scheduler follows only an acknowledged property. On an
    /// unknown route its conservative fixed pacing is internal, not a
    /// claim that the driver is physically producing fixed refresh.
    pub(crate) fn acknowledge_fixed_refresh(&mut self) {
        self.accepted_refresh_mode = self.controller.fixed_refresh_after_modeset();
        self.scheduler.set_refresh_mode(RefreshMode::Fixed);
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
        self.configuring = false;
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
        self.configuration_requests(
            device_key,
            prepared.primary(),
            prepared.mode_blob_id(),
            prepared.hdr_blob_id(),
            prepared.enabled(),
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
    ) {
        debug_assert!(self.configuring);
        self.timeout_deadline = None;
        self.scheduler.suspend();
        self.frames.discard_queued();
        for frame in std::mem::take(&mut self.outstanding) {
            self.events.push(OutputFrameEvent::Discarded { frame });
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
        if !self.enabled || self.blanked || self.hdr_active() {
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
        if was_hdr && !self.hdr_active() {
            self.controller.set_color_transform(self.color_transform);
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
        if successful_group && !self.blanked {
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
        }
    }
    /// Source native output owns the hardware cursor and informs the atomic
    /// controller before the first modeset.
    pub fn install_cursor(&mut self, cursor: Option<DrmCursor>) {
        if let Some(old) = self.cursor.take() {
            old.borrow_mut().hide();
        }
        self.cursor = cursor.map(|cursor| Rc::new(RefCell::new(cursor)));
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
        self.cursor.as_ref().is_some_and(|cursor| {
            cursor.try_borrow_mut().is_ok_and(|mut cursor| {
                cursor.set_image(image.pixels, image.size, image.stride, image.hotspot)
            })
        })
    }
    pub fn hide_cursor(&mut self) {
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().hide();
        }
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
                && self.refresh_hz.is_finite()
                && self.refresh_hz > 0.0,
        );
    }
    pub fn set_secure_scanout(&mut self, enabled: bool) {
        if self.secure_scanout == enabled {
            return;
        }
        self.secure_scanout = enabled;
        self.sync_adaptive_queue_depth();
        self.withdraw_secure_presentation();
    }
    pub fn withdraw_secure_presentation(&mut self) {
        self.frames.withdraw_secure();
        self.force_frame = true;
        self.schedule_frame(Reason::Scene, false);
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
            self.controller.set_color_transform(self.color_transform);
        }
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
        if self.controller.set_color_transform(transform) {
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
    pub fn schedule_frame(&mut self, reason: Reason, full_repaint: bool) {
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
        self.scheduler.request(reason, full_repaint || scene_full);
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
    /// Snapshot the just-acknowledged native route before a subsequent
    /// config/model replacement or deferred page flip can change it.
    fn presentation_commit_state(&self) -> PresentationCommitState {
        PresentationCommitState::from_accepted(
            self.accepted_refresh_mode,
            self.refresh_hz,
            self.presentation_output.clone(),
        )
    }
    fn aimed_ns(&self) -> u64 {
        // Variable/unknown refresh cannot promise a predicted presentation
        // timestamp. Source capture already treats zero as waiting for the
        // matching actual flip.
        if self.accepted_refresh_mode != Some(RefreshMode::Fixed) {
            return 0;
        }
        self.scheduler.aimed_presentation_time().unwrap_or(0) as u64
    }
    fn commit(&mut self, planes: &[PlaneContent], modeset: bool, frame: u64) -> Option<SyncFence> {
        // A nested seat-disable or permanent renderer withdrawal can
        // occur during a render callback. Never issue another KMS commit.
        if !self.renderer_issue.get()
            || !(self.session_active)()
            || !self.backend_allows_planes(planes)
        {
            return None;
        }
        let mut fence = SyncFence::default();
        let incoming = self.incoming.clone();
        let ready = self.event_ready.clone();
        let token = self.source.submit(
            move |event| {
                incoming.borrow_mut().push_back((frame, event));
                if let Some(ready) = &ready {
                    ready();
                }
            },
            |token| {
                self.controller.commit(
                    planes,
                    modeset,
                    Some(token),
                    self.mode_blob,
                    if modeset { None } else { Some(&mut fence) },
                    self.secure_scanout,
                    self.hdr_metadata.or(self.clear_inherited_hdr.then_some(0)),
                )
            },
        )?;
        self.counters.kms_commits = self.counters.kms_commits.saturating_add(1);
        if !modeset {
            self.counters.normal_commits = self.counters.normal_commits.saturating_add(1);
        }
        self.tokens.insert(
            frame,
            FlipToken {
                cookie: token,
                acquires: planes
                    .iter()
                    .filter_map(|plane| plane.acquire_fence.clone())
                    .collect(),
            },
        );
        if let Some(cursor) = &self.cursor {
            cursor.borrow_mut().set_flip_pending(true);
        }
        if self.timeout_deadline.is_none() {
            self.timeout_deadline = Some((self.now)() + self.flip_timeout);
        }
        if modeset {
            // Native blocking modeset used the fixed request and has
            // actually succeeded. An ordinary flip cannot establish an
            // optional property that was not written by that request.
            self.acknowledge_fixed_refresh();
            self.clear_inherited_hdr = false;
            if self.hdr_metadata == Some(0) {
                self.hdr_metadata = None;
            }
        }
        if self.hdr_active() {
            self.hdr_failures = 0;
        }
        Some(fence)
    }
    pub fn enable(&mut self, host: &mut (impl OutputDrawHost + ?Sized)) -> bool {
        if self.retiring || !self.renderer_issue.get() {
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
            let frame = self.scheduler.begin();
            if frame == 0 || self.commit(&retained, true, frame).is_none() {
                self.scheduler.suspend();
                return false;
            }
            let presentation = self.presentation_commit_state();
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
        let frame = self.scheduler.begin();
        if frame == 0 || !self.render_frame(frame, true, host) {
            if frame != 0 {
                self.discard(frame);
            }
            self.enabled = false;
            self.scheduler.suspend();
            return false;
        }
        self.route_proof = RouteProof::Configured;
        self.recovering_flip = false;
        self.scheduler.submitted(frame);
        self.events.push(OutputFrameEvent::Drawn {
            frame,
            aimed_ns: self.aimed_ns(),
        });
        true
    }
    fn report_deadline_pressure(&mut self, pressured: bool) {
        let previous = std::mem::replace(&mut self.last_deadline_pressure, pressured);
        if pressured || previous {
            self.events
                .push(OutputFrameEvent::DeadlinePressure(pressured));
        }
    }
    fn discard(&mut self, frame: u64) {
        self.report_deadline_pressure(false);
        self.outstanding.retain(|f| *f != frame);
        self.events.push(OutputFrameEvent::Discarded { frame });
    }
    fn attempt(
        &mut self,
        frame: u64,
        modeset: bool,
        allow_promotion: bool,
        retry: bool,
        prepared: &mut bool,
        host: &mut (impl OutputDrawHost + ?Sized),
    ) -> bool {
        if !self.enabled || self.blanked || !self.renderer_issue.get() || !(self.session_active)() {
            return false;
        }
        let blended = self.blends_color_transform();
        let request = DrawRequest {
            mode_blob: self.mode_blob,
            frame,
            sample_time: self.scheduler.sample_time(),
            period: self.scheduler.period(),
            modeset,
            allow_promotion,
            secure_scanout: self.secure_scanout,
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
        let result = host.render_attempt(request, prepared, &mut self.controller);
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
        let fence = if queue {
            SyncFence::default()
        } else {
            let Some(fence) = self.commit(&result.planes, modeset, frame) else {
                host.finish_attempt();
                return false;
            };
            fence
        };
        // Capture the exact atomic acknowledgement before external host
        // callbacks. A queued frame gets no snapshot until its own commit.
        let presentation = (!queue).then(|| self.presentation_commit_state());
        // Source counts accepted render plans, including accepted queue
        // reservations. A later discard does not fabricate a completion.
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
            self.counters.queued_accepted = self.counters.queued_accepted.saturating_add(1);
            if let Some(stale) = self.frames.queue(submitted) {
                self.discard(stale);
                self.scheduler.failed(stale);
            }
        } else if modeset {
            self.retire_previous_tokens(Some(frame));
            self.frames.modeset_committed(
                submitted,
                presentation.expect("accepted modeset owns presentation state"),
            );
        } else {
            self.frames.committed(
                submitted,
                fence,
                presentation.expect("accepted flip owns presentation state"),
            );
        }
        host.finish_attempt();
        true
    }
    fn render_frame(
        &mut self,
        frame: u64,
        modeset: bool,
        host: &mut (impl OutputDrawHost + ?Sized),
    ) -> bool {
        let mut prepared = false;
        let promotion =
            self.plane_promotion_enabled() && !self.hdr_active() && !self.secure_scanout;
        if self.attempt(frame, modeset, promotion, false, &mut prepared, host) {
            return true;
        }
        if !self.plane_promotion_enabled()
            || self.hdr_active()
            || !self.enabled
            || host.fatal_error().is_some()
            || host.retry_waiting()
        {
            return false;
        }
        self.attempt(frame, modeset, false, true, &mut prepared, host)
    }
    pub fn wakeup(&mut self, host: &mut (impl OutputDrawHost + ?Sized)) {
        if !self.renderer_issue.get() {
            return;
        }
        let frame = self.scheduler.begin();
        if frame == 0 {
            return;
        }
        let compositor_change = std::mem::take(&mut self.compositor_change);
        let sample_time = self.scheduler.sample_time();
        let mut plan = host.plan_frame(sample_time);
        if !self.renderer_issue.get()
            || (host.requires_native_readiness() && host.fatal_error().is_some())
        {
            self.discard(frame);
            self.scheduler.failed(frame);
            return;
        }
        if self.force_frame {
            if !matches!(plan, FramePlan::Present(_)) {
                self.counters.frame_plans.forced_upgrade =
                    self.counters.frame_plans.forced_upgrade.saturating_add(1);
            }
            plan = plan.force();
        }
        match plan {
            FramePlan::Idle => {
                self.counters.frame_plans.idle = self.counters.frame_plans.idle.saturating_add(1);
                self.report_deadline_pressure(false);
                self.scheduler.skipped(frame);
                return;
            }
            FramePlan::CallbacksOnly if host.dispatch_callbacks_only(sample_time) => {
                // No presentation event, GPU draw, or atomic submission.
                self.counters.frame_plans.callbacks_only =
                    self.counters.frame_plans.callbacks_only.saturating_add(1);
                self.report_deadline_pressure(false);
                self.scheduler.skipped(frame);
                return;
            }
            FramePlan::CallbacksOnly => {
                self.counters.frame_plans.callback_fallback = self
                    .counters
                    .frame_plans
                    .callback_fallback
                    .saturating_add(1);
            }
            FramePlan::Present(_) => {}
        }
        self.counters.frame_plans.record_present(plan);
        // A positively dark route is a valid secure recovery result, but
        // the next image must establish a new KMS mode (not re-use old FBs).
        let modeset = self.route_proof == RouteProof::ConfirmedDark;
        if self.render_frame(frame, modeset, host) {
            self.route_proof = RouteProof::Configured;
            self.force_frame = false;
            self.retry_full_repaint = false;
            self.scheduler
                .submitted_with_compositor_work(frame, compositor_change);
            self.events.push(OutputFrameEvent::Drawn {
                frame,
                aimed_ns: self.aimed_ns(),
            });
            if compositor_change {
                self.events.push(OutputFrameEvent::CompositorFrameDrawn);
            }
        } else {
            self.discard(frame);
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
        let fence = if self.enabled && !self.blanked {
            self.commit(queued.planes(), false, frame)
        } else {
            None
        };
        if let Some(fence) = fence {
            let presentation = self.presentation_commit_state();
            self.frames.committed(queued, fence, presentation);
        } else {
            drop(queued);
            self.discard(frame);
            self.scheduler.failed(frame);
            if self.enabled && !self.blanked {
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
        self.tokens.remove(&frame);
        if !self.unsynced
            && event.sequence == 0
            && self.last_sequence == 0
            && self.completions > 0
            && !self.flip_times_mark_refresh
        {
            self.unsynced = true;
            self.scheduler.set_period(frame_period(self.pacing_rate()));
            self.sync_adaptive_queue_depth();
        }
        self.frames
            .complete_presentation(frame, event, self.monotonic, self.unsynced);
        self.completions = self.completions.saturating_add(1);
        self.last_sequence = event.sequence;
        let time_ms = event
            .seconds
            .wrapping_mul(1000)
            .wrapping_add(event.microseconds / 1000);
        self.counters.last_kernel_time_ms = time_ms;
        let presented = (self.monotonic && event.microseconds < 1_000_000)
            .then_some(i64::from(event.seconds) * SECOND + i64::from(event.microseconds) * 1000);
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
        self.finish_flip(frame, time_ms, presented);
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
    fn finish_flip(&mut self, frame: u64, time_ms: u32, presented: Option<Time>) {
        self.timeout_deadline = (!self.tokens.is_empty()).then(|| (self.now)() + self.flip_timeout);
        // Release deferred cursor only on a matching observed flip.
        if self.tokens.is_empty() {
            self.settle_cursor_flip();
        }
        if let Some(done) = self.frames.pending_drawn_time(frame) {
            self.scheduler.drawn(frame, done);
        }
        if self.frames.advance_scanout(frame) {
            self.commit_queued();
        }
        let paced_stamp = if self.unsynced { None } else { presented };
        let pressured = self
            .scheduler
            .compositor_deadline_pressure(frame, paced_stamp);
        if self.scheduler.complete(frame, paced_stamp) {
            self.report_deadline_pressure(pressured);
            self.outstanding.retain(|f| *f != frame);
            self.events.push(OutputFrameEvent::ImagePresented {
                frame,
                monotonic_ns: presented.unwrap_or(0) as u64,
            });
            self.events
                .push(OutputFrameEvent::Presented { frame, time_ms });
        }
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
        if !self.recovering_flip {
            self.report_deadline_pressure(false);
            self.recovering_flip = true;
            self.route_proof = RouteProof::Unknown;
            self.frames.withdraw_secure();
            self.scheduler.suspend();
            // Feedback is invalidated immediately, but scanout/pending
            // buffers are retained until KMS confirms a replacement.
            self.frames.abandon_presentation();
            if let Some(queued) = self.frames.discard_queued() {
                self.discard(queued);
            }
            for frame in std::mem::take(&mut self.outstanding) {
                self.events.push(OutputFrameEvent::Discarded { frame });
            }
        }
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
            if self.controller.disable(self.hdr_active().then_some(0)) {
                self.acknowledge_fixed_refresh();
                self.retire_previous_tokens(None);
                self.frames.release_scanout_buffers();
                self.frames.confirm_route_dark();
                self.hide_cursor();
                self.finish_recovery(RouteProof::ConfirmedDark);
            } else {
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
        if self.renderer_issue.get() && self.enabled && (self.session_active)() && !self.blanked {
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
        self.accepted_refresh_mode = None;
        self.timeout_deadline = None;
        self.scheduler.suspend();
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
        self.accepted_refresh_mode = None;
        self.timeout_deadline = None;
        self.scheduler.suspend();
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
            self.events.push(OutputFrameEvent::Discarded { frame });
        }
        self.retire_previous_tokens(None);
        self.frames.release_scanout_buffers();
        if dark_proven {
            self.frames.confirm_route_dark();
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
        self.report_deadline_pressure(false);
        let session_active = (self.session_active)();
        if !session_active {
            self.accepted_refresh_mode = None;
            self.scheduler.set_refresh_mode(RefreshMode::Fixed);
        }
        self.timeout_deadline = None;
        self.scheduler.suspend();
        self.frames.discard_queued();
        for frame in std::mem::take(&mut self.outstanding) {
            self.events.push(OutputFrameEvent::Discarded { frame });
        }
        // Once an outstanding frame has been discarded for a seat/power
        // transition, never publish its delayed presentation feedback.
        self.frames.abandon_presentation();
        let needs_disable = self.enabled || self.frames.retained_planes().is_some();
        if needs_disable {
            self.route_proof = RouteProof::Unknown;
            self.accepted_refresh_mode = None;
            if session_active && self.controller.disable(self.hdr_active().then_some(0)) {
                self.acknowledge_fixed_refresh();
                self.retire_previous_tokens(None);
                self.frames.release_scanout_buffers();
                self.frames.confirm_route_dark();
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
