//! Original DrmOutput::armWakeup and timer/event ownership on the existing
//! native Toolkit loop. Non-postponable wakeup deadlines, one-shot timeout,
//! and externally visible frame signals after releasing the runtime borrow.
use super::{
    drm_output_frames::{
        DrmOutputFrames, OutputDrawHost, OutputFrameEvent, PreparedDriverConfiguration,
        VrrAdmission,
    },
    frame_plan::FramePlan,
    scene_output_host::{
        CompositedTarget, FrameReadiness, NativeFrameRenderer, PreparedCompositedTarget,
    },
};
use crate::render::{
    color_transform::ColorTransform,
    cursor_sink::{CursorImage, CursorSink},
    output_scheduler::{MILLISECOND, Reason, State as SchedulerState, Time, WakeHint},
    sync_fence::FenceStatus,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::PointF,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell, RefMut},
    collections::{BTreeSet, VecDeque},
    io,
    os::fd::AsRawFd,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

enum CursorChange {
    Hide,
    Move(PointF),
}
enum SecureChange {
    Policy(bool),
    Withdraw,
}
/// A draw that could not proceed may wait on real external/GPU readiness or
/// an actual KMS retirement. Successful asynchronous frames also arm proof
/// watchers to retire native reads, but do not suppress the normal clock.
#[derive(Default)]
struct RenderWaits {
    generation: u64,
    watches: Vec<u64>,
    recheck: Option<u64>,
    recheck_deadline: Option<Instant>,
    posted_recheck: bool,
    retry: bool,
    kms: bool,
}
impl RenderWaits {
    fn blocks_retry(&self) -> bool {
        self.retry
            && (!self.watches.is_empty()
                || self.recheck.is_some()
                || self.posted_recheck
                || self.kms)
    }
    fn cancel_watches(&mut self, event_loop: &EventLoop) {
        for id in self.watches.drain(..) {
            event_loop.unwatch(id);
        }
        if let Some(id) = self.recheck.take() {
            event_loop.stop_timer(id);
        }
        self.posted_recheck = false;
    }
    fn clear(&mut self, event_loop: &EventLoop) {
        self.cancel_watches(event_loop);
        self.generation = self.generation.wrapping_add(1);
        self.recheck_deadline = None;
        self.retry = false;
        self.kms = false;
    }
}
/// Repaint hints can originate inside a mutable scene/Wayland transaction.
/// Coalesce them before looking at the real applied output-local demand.
#[derive(Clone, Copy, Default)]
struct DemandHints {
    reasons: u8,
    compositor_change: bool,
}
impl DemandHints {
    fn insert(&mut self, reason: Reason, compositor_change: bool) {
        self.reasons |= 1 << (reason as usize);
        self.compositor_change |= compositor_change;
    }
    fn contains(self, reason: Reason) -> bool {
        self.reasons & (1 << (reason as usize)) != 0
    }
}

struct Inner {
    driver: RefCell<DrmOutputFrames>,
    host: RefCell<Box<dyn OutputDrawHost>>,
    event_loop: Rc<EventLoop>,
    wakeup: Cell<Option<(u64, Time)>>,
    timeout: Cell<Option<(u64, Time)>>,
    wakeup_due: Cell<bool>,
    timeout_due: Cell<bool>,
    reader_loss_due: Cell<bool>,
    _reader_loss: Subscription,
    disable_requested: Cell<bool>,
    compositor_change_pending: Cell<bool>,
    configuration_release_pending: Cell<bool>,
    native_readiness: bool,
    renderer_issue: Rc<Cell<bool>>,
    vrr_admission: Rc<Cell<VrrAdmission>>,
    vrr_changed: Cell<bool>,
    vrr_reconcile_posted: Cell<bool>,
    terminal_disable_attempted: Cell<bool>,
    render_waits: RefCell<RenderWaits>,
    render_ready: Cell<bool>,
    fatal_render: Cell<bool>,
    pending_render_fault: RefCell<Option<String>>,
    render_prepare_hook: Cell<Option<u64>>,
    // reason, full repaint, positively classified output-local look-ahead
    pending_requests: RefCell<Vec<(Reason, bool, WakeHint)>>,
    demand_hints: Cell<DemandHints>,
    demand_check_posted: Cell<bool>,
    pending_probe_counts: Cell<(u64, u64, u64)>,
    warm_up_pending: Cell<bool>,
    secure_changes: RefCell<VecDeque<SecureChange>>,
    color_changes: RefCell<VecDeque<ColorTransform>>,
    cursor_changes: RefCell<VecDeque<CursorChange>>,
    events: Signal<OutputFrameEvent>,
    fatal_renderer_withdrawn: Signal<String>,
    event_queue: RefCell<VecDeque<OutputFrameEvent>>,
    emitting: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
}
impl Inner {
    fn check_local_demand(self: &Rc<Self>) {
        self.demand_check_posted.set(false);
        let hints = self.demand_hints.take();
        if hints.reasons == 0 || !self.renderer_issue.get() {
            return;
        }
        // A head may have been powered down or retired since the hint
        // was posted. Reuse the driver's source admission, before touching
        // the hierarchy, scene, producer or capture owners.
        let route = self.driver.try_borrow().ok().map(|driver| {
            (
                driver.accepts_frame_requests(),
                driver.scheduler().state() == SchedulerState::Suspended,
            )
        });
        if matches!(route, Some((false, _))) {
            return;
        }
        let suspended = matches!(route, Some((true, true)));
        // A blocked native retry may depend on a client buffer removed or
        // replaced by this mutation. Do not suppress that revalidation,
        // even if a look-ahead would otherwise see no new visible work.
        let retry = self
            .render_waits
            .try_borrow()
            .map_or(true, |waits| waits.retry);
        let demand = if retry || route != Some((true, false)) {
            None
        } else {
            self.host
                .try_borrow()
                .ok()
                .and_then(|host| host.pending_frame_demand())
        };
        let plan = demand.map(|demand| demand.plan(false));
        let suppressed = plan == Some(FramePlan::Idle);
        if !suspended {
            let (probes, skipped, conservative) = self.pending_probe_counts.get();
            self.pending_probe_counts.set((
                probes.saturating_add(1),
                skipped.saturating_add(u64::from(suppressed)),
                conservative.saturating_add(u64::from(demand.is_none())),
            ));
        }
        // A suspended but not blanked/retired head still receives the
        // source's scheduler reason: disabling the clock does not
        // consume its request or applied scene damage. Resuming forces a
        // real frame. There is no reason for the additional viewport
        // demand look-ahead now (the original full-repaint query is kept).
        if !suppressed && self.renderer_issue.get() {
            if hints.compositor_change {
                self.compositor_change_pending.set(true);
            }
            let mut requests = self.pending_requests.borrow_mut();
            for reason in [Reason::Scene, Reason::Surface, Reason::Decoration] {
                if hints.contains(reason) {
                    requests.push((
                        reason,
                        false,
                        plan.map_or(WakeHint::Unknown, FramePlan::wake_hint),
                    ));
                }
            }
        }
        // Even a suppressed probe records diagnostics through the existing
        // driver borrow boundary, without adding scheduler demand or a timer.
        self.service();
    }
    fn stop(&self, timer: &Cell<Option<(u64, Time)>>) {
        if let Some((id, _)) = timer.take() {
            self.event_loop.stop_timer(id);
        }
    }
    fn arm_wakeup(self: &Rc<Self>, deadline: Option<Time>, now: Time) {
        let Some(deadline) = deadline else {
            self.stop(&self.wakeup);
            return;
        };
        // Original damage cannot postpone a timer already armed.
        if self
            .wakeup
            .get()
            .is_some_and(|(_, armed)| deadline >= armed)
        {
            return;
        }
        self.stop(&self.wakeup);
        let remaining = (deadline - now).max(0) / MILLISECOND;
        let weak = Rc::downgrade(self);
        match self.event_loop.start_timer(
            Duration::from_millis(remaining as u64),
            false,
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.wakeup.take();
                    inner.wakeup_due.set(true);
                    inner.service();
                }
            },
        ) {
            Ok(id) => self.wakeup.set(Some((id, deadline))),
            Err(error) => *self.last_error.borrow_mut() = Some(error),
        }
    }
    fn arm_timeout(self: &Rc<Self>, deadline: Option<Time>, now: Time) {
        let Some(deadline) = deadline else {
            self.stop(&self.timeout);
            return;
        };
        if self
            .timeout
            .get()
            .is_some_and(|(_, armed)| deadline == armed)
        {
            return;
        }
        self.stop(&self.timeout);
        let remaining = (deadline - now).max(0);
        let weak = Rc::downgrade(self);
        match self.event_loop.start_timer(
            Duration::from_nanos(remaining as u64),
            false,
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.timeout.take();
                    inner.timeout_due.set(true);
                    inner.service();
                }
            },
        ) {
            Ok(id) => self.timeout.set(Some((id, deadline))),
            Err(error) => *self.last_error.borrow_mut() = Some(error),
        }
    }
    fn drain_secure_changes(self: &Rc<Self>, driver: &mut DrmOutputFrames) {
        let changes = std::mem::take(&mut *self.secure_changes.borrow_mut());
        let changed = !changes.is_empty();
        for change in changes {
            match change {
                SecureChange::Policy(secure) => driver.apply_secure_scanout(secure),
                SecureChange::Withdraw => driver.withdraw_secure_presentation(),
            }
        }
        if changed
            && self.native_readiness
            && self.render_waits.borrow().retry
            && !self.fatal_render.get()
        {
            // Every deferred secure edge, including ones arriving while a
            // frame is recorded, invalidates old source retry debt. The new
            // secure scene gets a fresh FramePlan, while actual GPU reads
            // remain retained by the coordinator until proof.
            self.refresh_retired_route_gpu_work();
        }
    }
    fn render_ready(self: &Rc<Self>, generation: u64) {
        {
            let mut waits = self.render_waits.borrow_mut();
            if waits.generation != generation || self.fatal_render.get() {
                return;
            }
            // Level-triggered fd: discard all old registrations before the
            // next exact proof query. No repeatedly watching a readable fd.
            waits.cancel_watches(&self.event_loop);
            waits.generation = waits.generation.wrapping_add(1);
        }
        self.render_ready.set(true);
        self.service();
    }
    fn record_render_fault(&self, fault: impl Into<String>) {
        if self.native_readiness
            && !self.fatal_render.get()
            && self.pending_render_fault.borrow().is_none()
        {
            self.pending_render_fault.replace(Some(fault.into()));
        }
    }
    fn refresh_render_waits(
        self: &Rc<Self>,
        readiness: FrameReadiness,
        retry: bool,
    ) -> io::Result<()> {
        let mut waits = self.render_waits.borrow_mut();
        waits.cancel_watches(&self.event_loop);
        waits.generation = waits
            .generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("native render watch generation exhausted"))?;
        let generation = waits.generation;
        waits.retry = retry;
        waits.kms = retry && readiness.blocked_on_kms;
        let mut seen = BTreeSet::new();
        let mut proof_ready = false;
        for fence in &readiness.fences {
            match fence.status() {
                FenceStatus::Failed => {
                    return Err(io::Error::other("native render dependency failed"));
                }
                FenceStatus::Signaled => {
                    proof_ready = true;
                    continue;
                }
                FenceStatus::Pending => {}
            }
            // Already-signaled members of a multi-fd dependency must not
            // continually rearm. Any pending member that signals between
            // observation and watch registration triggers level readiness.
            // Recheck the *whole* proof after registration to cover a fence
            // that signaled before pending_fds() yielded its last member.
            for fd in fence.pending_fds() {
                if !seen.insert(fd.as_raw_fd()) {
                    continue;
                }
                let weak = Rc::downgrade(self);
                let id = self
                    .event_loop
                    .watch(fd, libc::EPOLLIN as u32, move |_, _| {
                        if let Some(owner) = weak.upgrade() {
                            owner.render_ready(generation);
                        }
                    })?;
                waits.watches.push(id);
            }
            match fence.status() {
                FenceStatus::Failed => {
                    return Err(io::Error::other(
                        "native render dependency failed while arming",
                    ));
                }
                FenceStatus::Signaled => proof_ready = true,
                FenceStatus::Pending => {}
            }
        }
        if proof_ready {
            waits.posted_recheck = true;
            let weak = Rc::downgrade(self);
            self.event_loop.post(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.render_ready(generation);
                }
            });
        }
        if readiness.needs_recheck {
            // Only an actual outstanding VkFence with already-ready/no
            // exported fd can request this short, bounded proof follow-up.
            // Never rearm an idle timer or invent completion on timeout.
            let now = Instant::now();
            let deadline = *waits
                .recheck_deadline
                .get_or_insert_with(|| now + Duration::from_millis(100));
            if now >= deadline {
                return Err(io::Error::other("native GPU completion remained unproved"));
            }
            let weak = Rc::downgrade(self);
            let delay = Duration::from_millis(1).min(deadline.saturating_duration_since(now));
            waits.recheck = Some(self.event_loop.start_timer(delay, false, move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.render_ready(generation);
                }
            })?);
        } else {
            waits.recheck_deadline = None;
        }
        Ok(())
    }
    fn refresh_retired_route_gpu_work(self: &Rc<Self>) {
        {
            let mut waits = self.render_waits.borrow_mut();
            let deadline = waits.recheck_deadline;
            waits.clear(&self.event_loop);
            // A new scene/route must not reset the bound on the same still
            // unproved GPU submission. Actual proof snapshot below resets
            // it only once no unresolved ready/no-export VkFence remains.
            waits.recheck_deadline = deadline;
        }
        if let Ok(mut host) = self.host.try_borrow_mut() {
            let readiness = host.take_readiness();
            let fault = host.fatal_error();
            drop(host);
            // Route disable/reconfiguration can leave GPU work on a retired
            // pool. Keep real completion observers even if this output will
            // never request another draw; KMS storage remains independent.
            if let Err(error) = self.refresh_render_waits(readiness, false) {
                self.record_render_fault(error.to_string());
            }
            if let Some(fault) = fault {
                self.record_render_fault(fault);
            }
        } else {
            self.render_ready.set(true);
        }
    }
    /// A shared logical device can fail in another head or a Wayland
    /// import after the loop's prepare hook. Check again before consuming a
    /// ready flip or issuing new work, not only when this output draws.
    fn observe_render_fault(&self) -> bool {
        if !self.native_readiness || self.fatal_render.get() {
            return false;
        }
        let fault = self
            .host
            .try_borrow()
            .ok()
            .and_then(|host| host.fatal_error());
        if let Some(fault) = fault {
            self.record_render_fault(fault);
        }
        self.pending_render_fault.borrow().is_some()
    }
    fn must_stop_before_issue(&self) -> bool {
        self.observe_render_fault() || !self.renderer_issue.get()
    }
    fn must_stop_before_flip(&self, driver: &DrmOutputFrames) -> bool {
        if self.must_stop_before_issue() {
            return true;
        }
        if self.native_readiness
            && let Some(frame) = driver.unproved_native_flip()
        {
            // KMS can deliver the ready event before the readiness watch
            // of a failed sync_file runs. Check the exact committed input
            // fence now. Pending/error is not a presentation proof.
            self.record_render_fault(format!(
                "native KMS flip {frame} acquire completion unproved"
            ));
            return true;
        }
        false
    }
    fn check_idle_render_fault(self: &Rc<Self>) {
        if self.observe_render_fault()
            || (!self.renderer_issue.get() && !self.terminal_disable_attempted.get())
        {
            self.service();
        }
    }
    fn service(self: &Rc<Self>) {
        // A scene, presentation or host callback may reenter the loop.
        // Queue requests/records, then drain after the outer draw/commit
        // finishes rather than trying to mutably borrow the output twice.
        let Ok(mut driver) = self.driver.try_borrow_mut() else {
            return;
        };
        let mut fatal = None;
        loop {
            let (probes, suppressed, conservative) = self.pending_probe_counts.take();
            driver.note_demand_probes(probes, suppressed, conservative);
            self.observe_render_fault();
            let pending_fault = self.pending_render_fault.borrow_mut().take();
            if let Some(fault) = pending_fault {
                self.fatal_render.set(true);
                self.renderer_issue.set(false);
                fatal = Some(fault);
            }
            if !self.renderer_issue.get() {
                // Permanent native withdrawal is not a normal VT/power
                // pause. Never reissue, consume a queued flip or restart an
                // idle watch. Keep real KMS disable separate; failure must
                // still leave committed owners in quarantine, not freed.
                let requested = self.disable_requested.replace(false);
                if !self.terminal_disable_attempted.replace(true) || requested {
                    driver.disable();
                    self.render_waits.borrow_mut().clear(&self.event_loop);
                }
                if self.configuration_release_pending.replace(false) {
                    driver.finish_configuration();
                }
                self.render_ready.set(false);
                self.wakeup_due.set(false);
                self.timeout_due.set(false);
                self.compositor_change_pending.set(false);
                self.pending_requests.borrow_mut().clear();
                self.demand_hints.take();
                self.secure_changes.borrow_mut().clear();
                self.vrr_changed.set(false);
                self.color_changes.borrow_mut().clear();
                self.cursor_changes.borrow_mut().clear();
                break;
            }
            if self.configuration_release_pending.replace(false) {
                driver.finish_configuration();
                if self.native_readiness && !self.fatal_render.get() {
                    self.refresh_retired_route_gpu_work();
                }
            }
            if self.disable_requested.replace(false) {
                driver.disable();
                if self.native_readiness && !self.fatal_render.get() {
                    self.refresh_retired_route_gpu_work();
                }
            }
            if self.native_readiness && self.render_ready.replace(false) && !self.fatal_render.get()
            {
                // Reap every actual shared-I/O completion even when this head
                // is idle. Source waits are re-evaluated only by a fresh draw.
                if let Ok(mut host) = self.host.try_borrow_mut() {
                    let retry = self.render_waits.borrow().retry;
                    let readiness = host.take_readiness();
                    let fault = host.fatal_error();
                    drop(host);
                    if let Err(error) = self.refresh_render_waits(readiness, retry) {
                        self.record_render_fault(error.to_string());
                    }
                    if let Some(fault) = fault {
                        self.record_render_fault(fault);
                    }
                    if retry && !self.render_waits.borrow().blocks_retry() {
                        self.wakeup_due.set(true);
                    }
                } else {
                    self.render_ready.set(true);
                    break;
                }
            }
            if self.must_stop_before_issue() {
                continue;
            }
            if self.vrr_changed.replace(false) {
                driver.reconcile_vrr_admission();
            }
            self.drain_secure_changes(&mut driver);
            if self.must_stop_before_flip(&driver) {
                continue;
            }
            let previous_completed = driver.confirmed_flip_count();
            if self.native_readiness {
                if let Some(frame) = driver.dispatch_native_events() {
                    self.record_render_fault(format!(
                        "native KMS flip {frame} acquire completion unproved"
                    ));
                }
            } else {
                driver.dispatch_events();
            }
            // Actual presentation callbacks may have synchronously retired
            // the shared issue gate while the driver was still borrowed.
            if self.must_stop_before_issue() {
                continue;
            }
            if self.native_readiness && driver.confirmed_flip_count() != previous_completed {
                let mut waits = self.render_waits.borrow_mut();
                if waits.kms {
                    waits.kms = false;
                    self.wakeup_due.set(true);
                }
            }
            self.drain_secure_changes(&mut driver);
            if self.vrr_changed.replace(false) {
                driver.reconcile_vrr_admission();
            }
            if self.must_stop_before_issue() {
                continue;
            }
            // All exact events already received have had their ordinary
            // validation and completion path. Never count reader loss as a
            // timeout, presentation, retirement or renderer fault.
            if !driver.reader_loss_deferred()
                && self.reader_loss_due.replace(false)
                && driver.quarantine_lost_reader_queue()
            {
                // Discard callbacks can synchronously change source authority.
                continue;
            }
            let colors = std::mem::take(&mut *self.color_changes.borrow_mut());
            for color in colors {
                driver.set_color_transform(color);
            }
            if self.timeout_due.replace(false) {
                driver.on_flip_timeout();
                if self.native_readiness {
                    let mut waits = self.render_waits.borrow_mut();
                    // Actual timeout/recovery may retire a KMS owner through
                    // synchronous reassertion instead of a page-flip token.
                    // Recheck availability once, never infer retirement.
                    if waits.kms {
                        waits.kms = false;
                        self.wakeup_due.set(true);
                    }
                }
            }
            let cursors = std::mem::take(&mut *self.cursor_changes.borrow_mut());
            for change in cursors {
                match change {
                    CursorChange::Hide => driver.hide_cursor(),
                    CursorChange::Move(position) => driver.move_cursor(position),
                }
            }
            let accepts_requests = driver.accepts_frame_requests();
            if self.compositor_change_pending.replace(false) && accepts_requests {
                driver.note_compositor_change();
            }
            if self.warm_up_pending.replace(false) && !self.fatal_render.get() {
                driver.warm_up();
            }
            let requests = std::mem::take(&mut *self.pending_requests.borrow_mut());
            if self.native_readiness
                && !requests.is_empty()
                && accepts_requests
                && driver.scheduler().state() != SchedulerState::Suspended
                && self.render_waits.borrow().retry
                && !self.fatal_render.get()
            {
                // A new scene transaction can replace/unmap the old source
                // dependency. Re-evaluate instead of freezing a stale frame
                // behind a client fence that no longer belongs to the scene.
                // The coordinator still owns in-flight GPU storage and
                // re-arms its actual proof in the replacement snapshot.
                self.refresh_retired_route_gpu_work();
            }
            if accepts_requests && !self.fatal_render.get() {
                for (reason, full, hint) in requests {
                    driver.schedule_frame_with_hint(reason, full, hint);
                }
            }
            if self.must_stop_before_issue() {
                continue;
            }
            if self.wakeup_due.replace(false)
                && !self.fatal_render.get()
                && !self.render_waits.borrow().blocks_retry()
            {
                if let Ok(mut host) = self.host.try_borrow_mut() {
                    driver.wakeup(host.as_mut());
                    if self.native_readiness {
                        let retry = host.retry_waiting();
                        let readiness = host.take_readiness();
                        let fault = host.fatal_error();
                        drop(host);
                        if let Err(error) = self.refresh_render_waits(readiness, retry) {
                            self.record_render_fault(error.to_string());
                        }
                        if let Some(fault) = fault {
                            self.record_render_fault(fault);
                        }
                    }
                } else {
                    // The caller holding the host will service again on release.
                    self.wakeup_due.set(true);
                    break;
                }
            }
            // A failed native dependency discovered after a draw takes
            // precedence over the second page-flip dispatch of this turn.
            if self.must_stop_before_issue() {
                continue;
            }
            // A secure phase may change in a render callback. Withdraw
            // accepted/pending/queued frame security before processing flips
            // and before emitting any presentation event to the session.
            if self.vrr_changed.replace(false) {
                driver.reconcile_vrr_admission();
            }
            self.drain_secure_changes(&mut driver);
            if self.must_stop_before_flip(&driver) {
                continue;
            }
            let previous_completed = driver.confirmed_flip_count();
            if self.native_readiness {
                if let Some(frame) = driver.dispatch_native_events() {
                    self.record_render_fault(format!(
                        "native KMS flip {frame} acquire completion unproved"
                    ));
                }
            } else {
                driver.dispatch_events();
            }
            // Actual presentation callbacks may have synchronously retired
            // the shared issue gate while the driver was still borrowed.
            if self.must_stop_before_issue() {
                continue;
            }
            if self.native_readiness && driver.confirmed_flip_count() != previous_completed {
                let mut waits = self.render_waits.borrow_mut();
                if waits.kms {
                    waits.kms = false;
                    self.wakeup_due.set(true);
                }
            }
            if !self.disable_requested.get()
                && !self.render_ready.get()
                && self.pending_render_fault.borrow().is_none()
                && (!self.reader_loss_due.get() || driver.reader_loss_deferred())
                && !self.timeout_due.get()
                && !self.wakeup_due.get()
                && !self.compositor_change_pending.get()
                && !self.configuration_release_pending.get()
                && !self.warm_up_pending.get()
                && self.pending_requests.borrow().is_empty()
                && self.pending_probe_counts.get() == (0, 0, 0)
                && self.secure_changes.borrow().is_empty()
                && !self.vrr_changed.get()
                && self.color_changes.borrow().is_empty()
                && self.cursor_changes.borrow().is_empty()
            {
                break;
            }
        }
        let now = driver.now_time();
        let wake = if !self.renderer_issue.get() || self.render_waits.borrow().blocks_retry() {
            None
        } else {
            driver.scheduler().deadline()
        };
        let timeout = if !self.renderer_issue.get() {
            None
        } else {
            driver.flip_timeout_deadline()
        };
        let events = driver.take_events();
        drop(driver);
        self.arm_wakeup(wake, now);
        self.arm_timeout(timeout, now);
        if let Some(fault) = fatal {
            crate::core::logging::cf_drm().log(crate::core::logging::LogLevel::Critical, |log| {
                log.append(&format!("Native renderer stopped: {fault}"));
            });
            self.last_error
                .replace(Some(io::Error::other(fault.clone())));
            // The actual native renderer lost its route. Notify the seat/
            // authentication owner now, not when the event loop eventually
            // sees quit: other ready callbacks in this dispatch may still run.
            // Driver and host borrows are released and fatal_render was set
            // first, so the owner can synchronously stop every output.
            self.fatal_renderer_withdrawn.emit(fault);
            self.event_loop.quit(1);
        }
        self.event_queue.borrow_mut().extend(events);
        if self.emitting.replace(true) {
            return;
        }
        loop {
            let event = self.event_queue.borrow_mut().pop_front();
            let Some(event) = event else {
                break;
            };
            // An earlier accepted draw can expose a failed completion in
            // the same service turn, or a subscriber can initiate terminal
            // withdrawal while this queue is being emitted. Never credit a
            // stale Drawn callback after withdrawal. Preserve real matching
            // presentation records already proved prior to that edge, and
            // always deliver Discarded for the withdrawn frame transaction.
            if !self.renderer_issue.get()
                && matches!(
                    event,
                    OutputFrameEvent::Drawn { .. } | OutputFrameEvent::CompositorFrameDrawn
                )
            {
                continue;
            }
            self.events.emit(event);
        }
        self.emitting.set(false);
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.stop(&self.wakeup);
        self.stop(&self.timeout);
        self.render_waits.get_mut().clear(&self.event_loop);
        if let Some(id) = self.render_prepare_hook.take() {
            self.event_loop.remove_prepare_hook(id);
        }
        // Driver drops after timer cancellation and safely retires tokens.
    }
}

/// Current driver facts used to construct an exact configuration plan. This
/// is not a new route/scanout proof and does not include queued requests.
pub(crate) struct OutputConfigurationFacts {
    pub enabled: bool,
    pub blanked: bool,
    pub hdr_active: bool,
    pub reference_white: i32,
}
impl OutputConfigurationFacts {
    pub(crate) fn read(driver: &DrmOutputFrames) -> Self {
        Self {
            enabled: driver.enabled(),
            blanked: driver.blanked(),
            hdr_active: driver.hdr_active(),
            reference_white: driver.requested_reference_white(),
        }
    }
}

#[derive(Clone)]
pub struct DrmOutputRuntime(Rc<Inner>);
#[derive(Clone)]
pub struct WeakDrmOutputRuntime(Weak<Inner>);
impl WeakDrmOutputRuntime {
    pub fn upgrade(&self) -> Option<DrmOutputRuntime> {
        self.0.upgrade().map(DrmOutputRuntime)
    }
}
impl DrmOutputRuntime {
    pub fn new(
        driver: DrmOutputFrames,
        host: impl OutputDrawHost + 'static,
        event_loop: Rc<EventLoop>,
    ) -> Self {
        let native_readiness = host.requires_native_readiness();
        let renderer_issue = driver.renderer_issue_gate();
        let vrr_admission = driver.vrr_admission_gate();
        let mut reconcile_after_binding = false;
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let (reader_loss, already_lost) = driver.observe_reader_loss({
                let weak = weak.clone();
                move |_| {
                    if let Some(inner) = weak.upgrade() {
                        inner.reader_loss_due.set(true);
                        inner.service();
                    }
                }
            });
            reconcile_after_binding = already_lost;
            Inner {
                driver: RefCell::new(driver),
                host: RefCell::new(Box::new(host)),
                event_loop,
                wakeup: Cell::new(None),
                timeout: Cell::new(None),
                wakeup_due: Cell::new(false),
                timeout_due: Cell::new(false),
                reader_loss_due: Cell::new(false),
                _reader_loss: reader_loss,
                disable_requested: Cell::new(false),
                compositor_change_pending: Cell::new(false),
                configuration_release_pending: Cell::new(false),
                native_readiness,
                renderer_issue,
                vrr_admission,
                vrr_changed: Cell::new(false),
                vrr_reconcile_posted: Cell::new(false),
                terminal_disable_attempted: Cell::new(false),
                render_waits: RefCell::default(),
                render_ready: Cell::new(false),
                fatal_render: Cell::new(false),
                pending_render_fault: RefCell::default(),
                render_prepare_hook: Cell::new(None),
                pending_requests: RefCell::default(),
                demand_hints: Cell::default(),
                demand_check_posted: Cell::new(false),
                pending_probe_counts: Cell::default(),
                warm_up_pending: Cell::new(false),
                secure_changes: RefCell::default(),
                color_changes: RefCell::default(),
                cursor_changes: RefCell::default(),
                events: Signal::default(),
                fatal_renderer_withdrawn: Signal::default(),
                event_queue: RefCell::default(),
                emitting: Cell::new(false),
                last_error: RefCell::default(),
            }
        });
        let weak = Rc::downgrade(&inner);
        inner
            .driver
            .borrow_mut()
            .set_event_ready(Some(Rc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.service();
                }
            })));
        if native_readiness {
            let weak = Rc::downgrade(&inner);
            let id = inner.event_loop.add_prepare_hook(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.check_idle_render_fault();
                }
            });
            inner.render_prepare_hook.set(Some(id));
        }
        if reconcile_after_binding {
            // Let the binding install its frame observers before a missed
            // terminal edge can publish a discarded frame. The weak target
            // is this incarnation, not some later replacement at its path.
            let weak = Rc::downgrade(&inner);
            inner.event_loop.post(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.reader_loss_due.set(true);
                    inner.service();
                }
            });
        }
        Self(inner)
    }
    /// Native startup and readiness must reject a renderer fault even if
    /// EventLoop::run has not started (a previous quit alone isn't proof).
    pub fn fatal_renderer_error(&self) -> Option<String> {
        self.0
            .pending_render_fault
            .borrow()
            .clone()
            .or_else(|| {
                if self.0.fatal_render.get() {
                    Some("native renderer stopped".into())
                } else {
                    None
                }
            })
            .or_else(|| {
                self.0
                    .host
                    .try_borrow()
                    .ok()
                    .and_then(|host| host.fatal_error())
            })
    }
    pub fn downgrade(&self) -> WeakDrmOutputRuntime {
        WeakDrmOutputRuntime(Rc::downgrade(&self.0))
    }
    pub fn enable(&self) -> io::Result<bool> {
        if self.0.observe_render_fault() {
            self.0.service();
            return Err(io::ErrorKind::NotConnected.into());
        }
        if !self.0.renderer_issue.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let result = driver.enable(host.as_mut());
        if self.0.native_readiness {
            let retry = host.retry_waiting();
            let readiness = host.take_readiness();
            let fault = host.fatal_error();
            if let Err(error) = self.0.refresh_render_waits(readiness, retry) {
                self.0.record_render_fault(error.to_string());
            }
            if let Some(fault) = fault {
                self.0.record_render_fault(fault);
            }
        }
        drop(host);
        drop(driver);
        self.0.service();
        Ok(result && self.0.renderer_issue.get())
    }
    pub fn warm_up(&self) {
        // A gesture callback may run inside an output callback. Drain one
        // forced warm-up after the current driver borrow, like a scene request.
        self.0.warm_up_pending.set(true);
        self.0.service();
    }
    /// A broadcast source repaint hint does not establish that this head
    /// needs a frame. Check its applied scene, protocol, producer and
    /// capture demand after the current source transaction ends. Explicit
    /// startup/resume/animation clock requests use the unfiltered APIs.
    pub fn schedule_demand_check(&self, reason: Reason, compositor_change: bool) {
        if !self.0.renderer_issue.get()
            || self
                .0
                .driver
                .try_borrow()
                .is_ok_and(|driver| !driver.accepts_frame_requests())
        {
            // The source never schedules an ordinary frame for a known
            // blanked/retiring route. Avoid even posting a cross-head
            // look-ahead there; a busy driver remains conservative.
            return;
        }
        if matches!(reason, Reason::Startup | Reason::Resume) {
            if compositor_change {
                self.0.compositor_change_pending.set(true);
            }
            self.schedule_frame(reason, false);
            return;
        }
        let mut hints = self.0.demand_hints.get();
        hints.insert(reason, compositor_change);
        self.0.demand_hints.set(hints);
        if !self.0.demand_check_posted.replace(true) {
            let weak = Rc::downgrade(&self.0);
            self.0.event_loop.post(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.check_local_demand();
                }
            });
        }
    }
    pub fn schedule_scene_change(&self, compositor_change: bool) {
        if compositor_change {
            self.0.compositor_change_pending.set(true);
        }
        self.schedule_frame(Reason::Scene, false);
    }
    pub fn schedule_frame(&self, reason: Reason, full_repaint: bool) {
        self.0
            .pending_requests
            .borrow_mut()
            .push((reason, full_repaint, WakeHint::Unknown));
        self.0.service();
    }
    pub fn set_color_transform(&self, transform: ColorTransform) {
        self.0.color_changes.borrow_mut().push_back(transform);
        self.0.service();
    }
    /// Update the exact native issue latch synchronously, but do not enter
    /// a single head's renderer/event callbacks during a cross-head policy
    /// transition. Reconcile using the existing source event loop.
    fn update_vrr_admission(&self, update: impl FnOnce(&mut VrrAdmission)) {
        let old = self.0.vrr_admission.get();
        let mut next = old;
        update(&mut next);
        if old == next {
            return;
        }
        self.0.vrr_admission.set(next);
        self.0.vrr_changed.set(true);
        if !self.0.vrr_reconcile_posted.replace(true) {
            let weak = Rc::downgrade(&self.0);
            self.0.event_loop.post(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.vrr_reconcile_posted.set(false);
                    inner.service();
                }
            });
        }
    }
    pub fn set_vrr_requested(&self, requested: bool) {
        self.update_vrr_admission(|gate| gate.set_requested(requested));
    }
    pub fn set_vrr_session_allowed(&self, allowed: bool) {
        self.update_vrr_admission(|gate| gate.set_session(allowed));
    }
    pub fn set_vrr_topology_allowed(&self, allowed: bool) {
        self.update_vrr_admission(|gate| gate.set_topology(allowed));
    }
    pub fn set_vrr_mapping_allowed(&self, allowed: bool) {
        self.update_vrr_admission(|gate| gate.set_mapping(allowed));
    }
    /// Publication must close all mapping gates before any driver service
    /// callback. Read the exact importer/CRTC identity without servicing it.
    pub(crate) fn vrr_route_identity(
        &self,
    ) -> Option<(crate::render::scanout::ScanoutDeviceId, u32)> {
        let driver = self.0.driver.try_borrow().ok()?;
        let route = driver.configuration_route();
        (!route.retiring && route.crtc != 0).then_some((route.device, route.crtc))
    }
    pub fn set_secure_scanout(&self, secure: bool) {
        self.update_vrr_admission(|gate| gate.set_secure(secure));
        self.0
            .secure_changes
            .borrow_mut()
            .push_back(SecureChange::Policy(secure));
        self.0.service();
    }
    pub fn withdraw_secure_presentation(&self) {
        self.0
            .secure_changes
            .borrow_mut()
            .push_back(SecureChange::Withdraw);
        self.0.service();
    }
    /// A pending policy transition or a reentrant draw cannot certify a
    /// presentation to the session until the output owner has drained it.
    pub fn last_presented_secure(&self) -> bool {
        if !self.0.secure_changes.borrow().is_empty() {
            return false;
        }
        self.0
            .driver
            .try_borrow()
            .is_ok_and(|driver| driver.last_presented_secure())
    }
    /// Positive physical darkness only; an old secure image or a logical
    /// blank flag cannot answer a blocking-detach observation.
    pub(crate) fn secure_route_confirmed_dark(&self) -> bool {
        self.0.secure_changes.borrow().is_empty()
            && self
                .0
                .driver
                .try_borrow()
                .is_ok_and(|driver| driver.secure_route_confirmed_dark())
    }
    pub fn last_presented_visible_secure(&self) -> bool {
        if !self.0.secure_changes.borrow().is_empty() {
            return false;
        }
        self.0.driver.try_borrow().is_ok_and(|driver| {
            driver.enabled()
                && !driver.blanked()
                && driver.route_proof()
                    == crate::backend::drm::drm_output_frames::RouteProof::Configured
                && driver.last_presented_secure()
        })
    }
    /// Read the original third-failure latch without servicing the driver
    /// (which could itself commit a frame and clear the failure streak).
    pub(crate) fn hdr_render_failure_pending(&self) -> io::Result<bool> {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if driver.configuration_route().configuring {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(driver.hdr_render_failure_pending())
    }
    pub fn retire_removed_device(&self) -> io::Result<()> {
        self.update(|driver| driver.retire_removed_device())
    }
    pub fn retire_for_reprobe(&self, connector_exists: bool, keep_route: bool) -> io::Result<bool> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let retired = driver.retire_for_reprobe_checked(connector_exists, keep_route);
        drop(driver);
        self.0.service();
        if self.0.native_readiness {
            // Preserve the specific native ownership failure for the
            // topology/session owner. It must not treat an actual rejected
            // KMS retirement as an ordinary borrowed/stale route retry.
            retired.map(|()| true)
        } else {
            // Source EGL retry/retention semantics remain unchanged.
            Ok(retired.is_ok())
        }
    }
    /// Synchronous logical withdrawal only, safe under an active renderer
    /// or driver borrow. The session owner subsequently disables the actual
    /// route; this does not assert a KMS/GPU retirement proof.
    pub fn withdraw_native_issue(&self) {
        if self.0.native_readiness {
            self.0.renderer_issue.set(false);
        }
    }
    pub fn disable(&self) {
        self.0.disable_requested.set(true);
        self.0.service();
    }
    pub fn configuration_guard(&self) -> io::Result<OutputConfigurationGuard> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.begin_configuration() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "native output configuration unavailable",
            ));
        }
        Ok(OutputConfigurationGuard {
            runtime: self.downgrade(),
        })
    }
    pub fn supports_configuration_target(&self) -> bool {
        self.0
            .host
            .try_borrow()
            .is_ok_and(|host| host.can_replace_composited_target())
    }
    /// Source commits are acknowledged before this ownership swap. No
    /// output event is dispatched here; the group publishes after every
    /// affected output has adopted its new resource owners.
    pub fn adopt_configuration(
        &self,
        prepared: &mut Option<PreparedDriverConfiguration>,
        target: &mut Option<Box<dyn CompositedTarget>>,
        successful_group: bool,
        parked: bool,
        may_issue: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.configuration_route().configuring {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output has no configuration guard",
            ));
        }
        let replace = prepared
            .as_ref()
            .ok_or(io::ErrorKind::InvalidInput)?
            .enabled()
            && !parked;
        if replace && (target.is_none() || !host.can_replace_composited_target()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prepared native target unavailable",
            ));
        }
        // All possible failure checks precede consuming a target or its
        // scanout storage. An acknowledged route cannot lose its new buffer
        // merely because a caller must retry acquiring the runtime borrow.
        driver.adopt_configuration(
            prepared.take().expect("configuration prevalidated"),
            successful_group,
            parked,
            may_issue,
        );
        if replace {
            host.replace_composited_target(target.take().expect("target prevalidated"));
        }
        host.set_reference_white(driver.requested_reference_white());
        Ok(())
    }
    /// Freeze the driver and its current target across grouped native
    /// commit/adoption. The seat/epoch validity predicate is external, so a
    /// nested provider event cannot change the old owner between commit and
    /// adoption. All potentially failing borrows happen before KMS.
    pub(crate) fn lock_configuration(&self) -> io::Result<LockedConfiguration<'_>> {
        let driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.configuration_valid() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(LockedConfiguration { driver, host })
    }
    pub fn publish_configuration_events(&self) {
        self.0.service();
    }
    pub fn update(&self, op: impl FnOnce(&mut DrmOutputFrames)) -> io::Result<()> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        op(&mut driver);
        drop(driver);
        self.0.service();
        Ok(())
    }
    /// Do not call service() from this preflight: a known-unavailable
    /// ordinary configuration must not cancel capture or service other work.
    pub(crate) fn configuration_reader(
        &self,
        enabled: bool,
        blanked: bool,
    ) -> io::Result<Option<super::page_flip_events::PageFlipAdmission>> {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        Ok(driver.configuration_reader(enabled, blanked))
    }
    /// A passive, jointly sampled route/reader proof for a freshly-bound
    /// unlit ordinary output. Never service or acquire a driver here.
    pub(crate) fn disabled_reprobe_reader(
        &self,
    ) -> io::Result<
        Option<(
            super::drm_output_configuration::ConfigurationRoute,
            super::page_flip_events::PageFlipAdmission,
        )>,
    > {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let route = driver.configuration_route();
        let facts = OutputConfigurationFacts::read(&driver);
        if facts.enabled
            || facts.blanked
            || facts.hdr_active
            || route.configuring
            || route.retiring
            || !route.session_active
            || route.secure_scanout
            || route.inherited_hdr
            || !self.0.renderer_issue.get()
        {
            return Ok(None);
        }
        Ok(driver
            .configuration_reader(true, false)
            .map(|reader| (route, reader)))
    }
    /// An initial TEST_ONLY plan reads owned values without draining pending
    /// work. Each such operation still belongs to its original service wake.
    pub(crate) fn peek_configuration_facts(&self) -> io::Result<OutputConfigurationFacts> {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        Ok(OutputConfigurationFacts::read(&driver))
    }
    pub fn inspect<T>(&self, op: impl FnOnce(&DrmOutputFrames) -> T) -> io::Result<T> {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let result = op(&driver);
        drop(driver);
        self.0.service();
        Ok(result)
    }
    /// Capture into compositor-owned texture storage using the actual
    /// current host/target. Off/blanked heads are skipped. A busy, insecure,
    /// unconfigured or failed lit head aborts the snapshot batch.
    pub fn capture_transition(
        &self,
        paint: &mut dyn FnMut(&mut dyn NativeFrameRenderer),
    ) -> io::Result<Option<Box<dyn crate::render::texture::Texture>>> {
        use super::drm_output_frames::RouteProof;
        if !self.0.renderer_issue.get() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.enabled() || driver.blanked() {
            return Ok(None);
        }
        let route = driver.configuration_route();
        if !route.session_active
            || route.secure_scanout
            || route.configuring
            || route.retiring
            || driver.route_proof() != RouteProof::Configured
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        // The current driver owns the acknowledged native transport.
        // Scene settings alone do not track HDR modeset/rollback changes.
        let texture = host.capture_transition(driver.hdr_active(), paint);
        drop(host);
        drop(driver);
        // Snapshot painting is invoked while the hierarchy is already
        // borrowed for a desk operation. Service any deferred frame work
        // after its owner returns, never reenter that transaction inline.
        let weak = Rc::downgrade(&self.0);
        self.0.event_loop.post(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.service();
            }
        });
        if !self.0.renderer_issue.get() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        texture
            .map(Some)
            .ok_or_else(|| io::Error::other("Native transition capture failed"))
    }

    pub fn events(&self) -> &Signal<OutputFrameEvent> {
        &self.0.events
    }
    /// One terminal native-renderer edge, delivered before queued frame
    /// events and before requesting EventLoop exit. Ordinary GLES has no
    /// native readiness/fatal edge.
    pub fn fatal_renderer_withdrawn(&self) -> &Signal<String> {
        &self.0.fatal_renderer_withdrawn
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.0.last_error.borrow_mut().take()
    }
    pub fn wakeup_armed(&self) -> Option<Time> {
        self.0.wakeup.get().map(|(_, deadline)| deadline)
    }
    pub fn timeout_armed(&self) -> Option<Time> {
        self.0.timeout.get().map(|(_, deadline)| deadline)
    }
}

impl CursorSink for DrmOutputRuntime {
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool {
        // Synchronous result is required by the source router. A busy
        // reentrant output cannot certify a hardware upload; use composition.
        self.0
            .driver
            .try_borrow_mut()
            .is_ok_and(|mut driver| driver.set_cursor_image(image))
    }
    fn hardware_cursor_active(&self) -> Option<bool> {
        self.0.driver.try_borrow().ok()?.cursor_fallback_active()
    }
    fn hide_cursor(&self) {
        self.0
            .cursor_changes
            .borrow_mut()
            .push_back(CursorChange::Hide);
        self.0.service();
    }
    fn move_cursor(&self, position: PointF) {
        self.0
            .cursor_changes
            .borrow_mut()
            .push_back(CursorChange::Move(position));
        self.0.service();
    }
}

/// Source AutoReset m_configuring guard; release even on preparation or
/// grouped TEST_ONLY failure without changing the old native scanout.
pub struct OutputConfigurationGuard {
    runtime: WeakDrmOutputRuntime,
}
impl Drop for OutputConfigurationGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.0.configuration_release_pending.set(true);
            runtime.0.service();
        }
    }
}

pub(crate) struct LockedConfiguration<'a> {
    driver: RefMut<'a, DrmOutputFrames>,
    host: RefMut<'a, Box<dyn OutputDrawHost>>,
}
impl LockedConfiguration<'_> {
    pub(crate) fn can_adopt(
        &self,
        enabled: bool,
        target: Option<&PreparedCompositedTarget>,
    ) -> bool {
        !enabled || target.is_some_and(|target| self.host.can_replace_prepared_target(target))
    }
    /// A successfully compensated atomic transaction restored an explicit
    /// fixed CRTC property without replacing the old framebuffer owner.
    pub(crate) fn acknowledge_fixed_refresh(&mut self) {
        self.driver.acknowledge_fixed_refresh();
    }
    pub(crate) fn adopt(
        &mut self,
        prepared: PreparedDriverConfiguration,
        target: Option<PreparedCompositedTarget>,
        successful: bool,
        parked: bool,
        may_issue: &dyn Fn() -> bool,
    ) {
        let replace = prepared.enabled() && !parked;
        debug_assert!(self.can_adopt(replace, target.as_ref()));
        self.driver
            .adopt_configuration(prepared, successful, parked, may_issue);
        if replace {
            self.host
                .replace_prepared_target(target.expect("native target prevalidated"));
        }
        self.host
            .set_reference_white(self.driver.requested_reference_white());
    }
}
