// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Native Vulkan target adapter for the existing scene/KMS frame owner.
//! The renderer records into a uniquely reserved modifier image. Only a
//! positively issued, bridge-complete primary buffer may enter the existing
//! SubmittedFrame ledger; this adapter never performs a DRM commit.

use super::{
    composited_buffer::CompositedBuffer,
    scene_output_host::{CompositedTarget, DrawCompletion, FrameFinish, FrameReadiness},
    vulkan_scanout::{GpuCompletionWatch, ScanoutError, VulkanScanoutPool},
};
use crate::render::{
    vulkan_device::{VulkanDevice, VulkanError},
    vulkan_renderer::VulkanRenderer,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VulkanRouteFault {
    GpuCompletionUnproved(String),
    RendererRejected,
    NativeSubmission(String),
    NativeHandoff(String),
}
impl std::fmt::Display for VulkanRouteFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GpuCompletionUnproved(error) => {
                write!(f, "Vulkan GPU completion unproved: {error}")
            }
            Self::RendererRejected => f.write_str("Vulkan renderer rejected native frame"),
            Self::NativeSubmission(error) => write!(f, "Vulkan native submission failed: {error}"),
            Self::NativeHandoff(error) => write!(f, "Vulkan native handoff failed: {error}"),
        }
    }
}

/// Strong pool ownership outlives individual output targets. A completed
/// issuing command on an idle head must be reaped before another head needs
/// the same exclusive FOREIGN storage. Retired pools stay in this list until
/// real GPU proof, independent of whether a KMS storage claim survives.
struct PoolRegistry<T> {
    pools: RefCell<Vec<Rc<T>>>,
}
impl<T> Default for PoolRegistry<T> {
    fn default() -> Self {
        Self {
            pools: RefCell::default(),
        }
    }
}
impl<T> PoolRegistry<T> {
    fn add(&self, pool: Rc<T>) -> bool {
        let mut pools = self.pools.borrow_mut();
        if pools.iter().any(|other| Rc::ptr_eq(other, &pool)) {
            return false;
        }
        pools.push(pool);
        true
    }
    fn snapshot(&self) -> Vec<Rc<T>> {
        self.pools.borrow().clone()
    }
    fn prune(&self, retired_and_drained: impl Fn(&T) -> bool) {
        // Drop actual pool resources outside the RefCell borrow. The
        // retained snapshots also keep in-flight callbacks reentry-safe.
        let mut removed = Vec::new();
        self.pools.borrow_mut().retain(|pool| {
            if retired_and_drained(pool) {
                removed.push(pool.clone());
                false
            } else {
                true
            }
        });
        drop(removed);
    }
}

struct ReapGuard<'a>(&'a Cell<bool>);
impl Drop for ReapGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// One coordinator per exact logical device, shared by every native output
/// target on it. No extra device/queue, no idle clock, no display promotion.
/// The native runtime owns readiness watches and calls reap_completed() on
/// real completion, output events and before rendering any head. In the
/// initial mode a fatal fault stops this native device; there is no live
/// handoff to another renderer with unretired storage.
pub struct VulkanPoolCoordinator {
    device: Rc<VulkanDevice>,
    pools: PoolRegistry<VulkanScanoutPool>,
    accepting: Cell<bool>,
    reaping: Cell<bool>,
    fatal: RefCell<Option<VulkanRouteFault>>,
    terminal: Signal<()>,
    _device_poisoned: Subscription,
}
impl VulkanPoolCoordinator {
    pub fn new(device: Rc<VulkanDevice>) -> Rc<Self> {
        let coordinator = Rc::new_cyclic(|this: &Weak<Self>| {
            let weak = this.clone();
            let poisoned = device.poisoned_signal().connect(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.fail(VulkanRouteFault::GpuCompletionUnproved(
                        "logical device poisoned".into(),
                    ));
                }
            });
            Self {
                device,
                pools: PoolRegistry::default(),
                accepting: Cell::new(true),
                reaping: Cell::new(false),
                fatal: RefCell::default(),
                terminal: Signal::default(),
                _device_poisoned: poisoned,
            }
        });
        if coordinator.device.is_poisoned() {
            coordinator.fail(VulkanRouteFault::GpuCompletionUnproved(
                "logical device poisoned".into(),
            ));
        }
        coordinator
    }
    /// One terminal edge for the shared logical device even if all outputs
    /// are removed, or an actual buffer import fails outside a draw. Slots
    /// may still be borrowed by the issuer; listeners must withdraw only
    /// synchronous logical authority and defer full route retirement.
    pub(crate) fn terminal(&self) -> &Signal<()> {
        &self.terminal
    }
    /// Actual native owner still admits new GPU work. A retained capture
    /// receipt is not permission to issue after route withdrawal or during
    /// a reentrant completed-resource callback.
    pub(crate) fn allows_native_issue(&self) -> bool {
        self.accepting.get() && !self.reaping.get() && self.fatal_error().is_none()
    }
    pub fn fatal_error(&self) -> Option<VulkanRouteFault> {
        self.fatal.borrow().clone().or_else(|| {
            // A Wayland DMA-BUF import can lose the shared VkDevice even
            // when no output is currently drawing. The runtime must see
            // that terminal condition without waiting for another frame.
            self.device
                .is_poisoned()
                .then(|| VulkanRouteFault::GpuCompletionUnproved("logical device poisoned".into()))
        })
    }
    pub fn fail(&self, fault: VulkanRouteFault) {
        // Preserve the first exact cause; no future issue after a fault.
        let first = {
            let mut fatal = self.fatal.borrow_mut();
            if fatal.is_none() {
                *fatal = Some(fault);
                true
            } else {
                false
            }
        };
        self.retire_all();
        if first {
            self.terminal.emit(());
        }
    }
    fn register(&self, pool: Rc<VulkanScanoutPool>) -> Result<(), ScanoutError> {
        if !self.accepting.get() || pool.is_retired() {
            return Err(ScanoutError::Retired);
        }
        if self.device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        if !Rc::ptr_eq(pool.device(), &self.device) {
            return Err(ScanoutError::Invalid("foreign logical device pool"));
        }
        // This synchronous FramePlan seam cannot park a drawn frame and
        // later submit it under a different surface/output transaction.
        // Native async handoff therefore requires the actual property.
        if !pool.supports_explicit_scanout() {
            return Err(ScanoutError::Unavailable(
                "primary plane has no IN_FENCE_FD",
            ));
        }
        if !self.pools.add(pool) {
            return Err(ScanoutError::Invalid("pool already has a target"));
        }
        Ok(())
    }
    /// Nonblocking, exact issuing proof. Always reap all registered heads,
    /// not merely the head that is requesting another scene render.
    pub fn reap_completed(&self) -> Result<usize, ScanoutError> {
        if self.reaping.replace(true) {
            // Resource retirement may synchronously notify client owners.
            // A reentrant callback cannot itself reuse a half-retired pool.
            return Ok(0);
        }
        let _guard = ReapGuard(&self.reaping);
        let mut reaped = 0;
        for pool in self.pools.snapshot() {
            let result = pool.reap_completed().and_then(|count| {
                // Also detects unknown queue work with no stored submission.
                pool.gpu_work_idle()?;
                Ok(count)
            });
            match result {
                Ok(count) => reaped += count,
                Err(error) => {
                    self.fail(VulkanRouteFault::GpuCompletionUnproved(error.to_string()));
                    return Err(error);
                }
            }
        }
        self.pools
            .prune(|pool| pool.is_retired() && pool.gpu_work_idle().unwrap_or(false));
        Ok(reaped)
    }
    /// Register each actual pending fd with the existing event loop as a
    /// one-shot readiness source; afterwards reap and take a fresh snapshot.
    /// If a payload was already ready (or not exportable) but its VkFence was
    /// not completed, needs_recheck is true. Recheck only real outstanding
    /// GPU work, with a bounded runtime failure path; never poll while idle.
    pub fn completion_watch(&self) -> GpuCompletionWatch {
        let mut watch = GpuCompletionWatch::default();
        for pool in self.pools.snapshot() {
            let mut own = pool.completion_watch();
            watch.fences.append(&mut own.fences);
            watch.needs_recheck |= own.needs_recheck;
        }
        watch
    }
    /// Withdraw all future native work. Existing direct KMS references remain
    /// in SubmittedFrame, and these pools retain exact GPU submissions.
    pub fn retire_all(&self) {
        self.accepting.set(false);
        for pool in self.pools.snapshot() {
            pool.retire();
        }
    }
    /// Nonblocking proof for backend withdrawal, NOT proof of KMS retirement.
    /// The runtime must still use its existing confirmed-dark/retirement
    /// ledger before any new renderer may become the output owner.
    pub fn drain_gpu_work(&self) -> Result<bool, ScanoutError> {
        if self.accepting.get() {
            return Err(ScanoutError::Invalid(
                "retire Vulkan output pools before draining",
            ));
        }
        if self.reaping.get() {
            return Ok(false);
        }
        self.reap_completed()?;
        if self.device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        for pool in self.pools.snapshot() {
            if !pool.gpu_work_idle()? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Actual source scene target bound to an output's unique modifier pool.
/// Every successful finish returns the same frame's buffer and its real
/// primary acquire fence; the independent drawn fence is timing only.
pub struct VulkanCompositedTarget {
    pool: Rc<VulkanScanoutPool>,
    coordinator: Rc<VulkanPoolCoordinator>,
    slot_exhausted: bool,
}
impl VulkanCompositedTarget {
    pub fn new(
        pool: Rc<VulkanScanoutPool>,
        coordinator: Rc<VulkanPoolCoordinator>,
    ) -> Result<Self, ScanoutError> {
        coordinator.register(pool.clone())?;
        Ok(Self {
            pool,
            coordinator,
            slot_exhausted: false,
        })
    }
    pub fn coordinator(&self) -> &Rc<VulkanPoolCoordinator> {
        &self.coordinator
    }
    fn finish_native(&mut self, renderer: &mut VulkanRenderer, secure: bool) -> FrameFinish {
        if !self.coordinator.accepting.get() || self.pool.is_retired() {
            renderer.cancel_frame();
            return rejected_frame();
        }
        if self.coordinator.reaping.replace(true) {
            renderer.cancel_frame();
            return rejected_frame();
        }
        // prepare() may itself reap a submission, releasing sample claims.
        // Block recursive reuse/drain until all completion owners are dropped.
        let _guard = ReapGuard(&self.coordinator.reaping);
        let mut issued = match renderer.finish_scanout_frame() {
            Ok(issued) => issued,
            Err(ScanoutError::Vulkan(error)) if error.is_retryable_gpu_dependency() => {
                // No native command was issued. A fresh scene attempt may
                // retry when the actual source/storage dependency completes.
                return rejected_frame();
            }
            Err(error) => {
                // A retained KMS-owned client plane is impossible under
                // the current composition-only native capability. It is
                // not a GPU-fence retry. No command was authorized for that
                // storage; let the existing terminal route owner retire it.
                self.coordinator
                    .fail(VulkanRouteFault::NativeSubmission(error.to_string()));
                return rejected_frame();
            }
        };
        // Secure content may authorize credential input after the matching
        // KMS flip. A pending IN_FENCE could fail later, so first prove this
        // exact issuing command. Ordinary presentation remains asynchronous.
        let prepared = if secure {
            issued.prepare_secure(Duration::from_millis(100))
        } else {
            issued.prepare()
        };
        match prepared {
            Ok(Some(prepared)) => FrameFinish {
                swapped: true, // actual queue submit + native buffer handoff, no EGL claim
                buffer: Some(prepared.composited),
                completion: DrawCompletion {
                    drawn_fence: prepared.drawn_fence,
                    ..Default::default()
                },
            },
            Ok(None) => {
                // A real primary IN_FENCE_FD was required on registration.
                // Missing/partial bridge proof cannot be published now; the
                // display transaction cannot be resurrected under a new token.
                // Drop only its never-committed display claim. The shared
                // owner keeps its actual GPU sample/slot proof alive.
                self.coordinator
                    .fail(VulkanRouteFault::NativeHandoff(if secure {
                        "secure GPU completion not proved before deadline".into()
                    } else {
                        "native primary or sampled reservation proof incomplete".into()
                    }));
                rejected_frame()
            }
            Err(error) => {
                self.coordinator
                    .fail(VulkanRouteFault::NativeHandoff(error.to_string()));
                rejected_frame()
            }
        }
    }
}
fn rejected_frame() -> FrameFinish {
    FrameFinish {
        swapped: false,
        buffer: None,
        completion: DrawCompletion::default(),
    }
}
impl CompositedTarget<VulkanRenderer> for VulkanCompositedTarget {
    fn capture_transition(
        &mut self,
        renderer: &mut VulkanRenderer,
        output: crate::render::output_render_context::OutputRenderContext,
        paint: &mut dyn FnMut(&mut VulkanRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        // The existing DrmOutputRuntime host already requires active,
        // configured unblocked route and CaptureRuntime owns privacy.
        // Don't touch the KMS pool or re-enter its completion owner here.
        if !self.coordinator.accepting.get()
            || self.coordinator.reaping.get()
            || self.pool.is_retired()
            || !Rc::ptr_eq(renderer.device(), self.pool.device())
        {
            return None;
        }
        let texture = match renderer.capture_transition_texture(output, paint) {
            Ok(texture) => texture,
            Err(error) => {
                // Ordinary denied/unready snapshots use the existing
                // no-animation fallback. A timeout/terminal device failure
                // carries useful diagnostics without per-frame rejection spam.
                if matches!(&error, VulkanError::Timeout) || renderer.device().is_poisoned() {
                    crate::core::logging::cf_render().log(
                        crate::core::logging::LogLevel::Warning,
                        |log| {
                            log.append(&format!("Native Vulkan desk transition rejected: {error}"));
                        },
                    );
                }
                return None;
            }
        };
        if !self.coordinator.accepting.get() || self.pool.is_retired() {
            return None;
        }
        Some(texture)
    }

    fn fatal_error(&self) -> Option<String> {
        self.coordinator
            .fatal_error()
            .map(|fault| fault.to_string())
    }
    fn readiness(&self) -> FrameReadiness {
        // This method is also the native readiness callback's actual proof
        // collection path. Merely observing a signaled SYNC_FD without
        // reaping its real VkFence would retain the client claim forever.
        // The coordinator reaps all heads, even with no fresh output draw.
        if self.coordinator.reap_completed().is_err() {
            // The exact coordinator fault is visible through fatal_error().
            return FrameReadiness::default();
        }
        let watch = self.coordinator.completion_watch();
        FrameReadiness {
            fences: watch.fences,
            needs_recheck: watch.needs_recheck,
            blocked_on_kms: self.slot_exhausted && self.pool.blocked_on_display(),
        }
    }
    fn begin(&mut self, renderer: &mut VulkanRenderer) -> bool {
        self.slot_exhausted = false;
        // Do not acquire from a reentrant buffer-release callback, or after
        // a route/device fault. No frame is owed or declared drawn here.
        if !self.coordinator.accepting.get() || self.coordinator.reaping.get() {
            return false;
        }
        if self.coordinator.reap_completed().is_err() {
            return false;
        }
        // Reaping can retire a route from synchronous owner callbacks.
        if !self.coordinator.accepting.get() {
            return false;
        }
        // acquire() also checks its pool's exact completion; guard any
        // late completion callback occurring after the shared poll above.
        if self.coordinator.reaping.replace(true) {
            return false;
        }
        let _guard = ReapGuard(&self.coordinator.reaping);
        let slot = match self.pool.acquire() {
            Ok(Some(slot)) => slot,
            Ok(None) => {
                self.slot_exhausted = true;
                return false; // legitimate backpressure, keep damage debt
            }
            Err(error) => {
                self.coordinator
                    .fail(VulkanRouteFault::NativeSubmission(error.to_string()));
                return false;
            }
        };
        if !self.coordinator.accepting.get() || self.pool.is_retired() {
            // No GPU work was issued. The unique recording reservation is
            // safely cancelled by dropping it.
            return false;
        }
        let began = renderer.begin_scanout_frame(slot);
        if !began && !renderer.retryable_frame_failure() {
            self.coordinator.fail(VulkanRouteFault::RendererRejected);
        }
        began
    }
    fn finish(&mut self, renderer: &mut VulkanRenderer) -> (bool, Option<CompositedBuffer>) {
        let finished = self.finish_native(renderer, false);
        (finished.swapped, finished.buffer)
    }
    fn finish_with_completion(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
        self.finish_native(renderer, false)
    }
    fn finish_secure_with_completion(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
        self.finish_native(renderer, true)
    }
}
impl Drop for VulkanCompositedTarget {
    fn drop(&mut self) {
        // This only withdraws future work for this pool. The coordinator and
        // existing SubmittedFrame owners are separate strong references.
        self.pool.retire();
    }
}

#[cfg(test)]
mod tests {
    use super::{PoolRegistry, ReapGuard};
    use std::{cell::Cell, rc::Rc};

    #[test]
    #[ignore = "requires an actual Vulkan device; software Vulkan suffices for this signal test"]
    fn device_poison_withdraws_shared_terminal_authority_without_any_output() {
        use super::{VulkanDevice, VulkanPoolCoordinator, VulkanRouteFault};
        use crate::{
            input::{event_sink::EventSink, session_gate::SessionGate},
            session::{session_controller::SessionController, session_state::SessionState},
        };
        struct SecureSink;
        impl EventSink for SecureSink {}

        let device = VulkanDevice::open_offscreen().unwrap();
        let owner = VulkanPoolCoordinator::new(device.clone());
        let locked = SessionController::new(None, None, SessionState::Locked);
        locked.set_auth_ui_presented(true);
        let sink: Rc<dyn EventSink> = Rc::new(SecureSink);
        locked.set_auth_input(Some(&sink));
        let active = SessionController::new(None, None, SessionState::Active);
        let count = Rc::new(Cell::new(0));
        let _terminal = owner.terminal().connect({
            let weak = Rc::downgrade(&owner);
            let count = count.clone();
            let locked = locked.clone();
            let active = active.clone();
            move |_| {
                let owner = weak.upgrade().unwrap();
                assert!(owner.fatal_error().is_some());
                assert!(!owner.accepting.get());
                locked.withdraw_terminal_renderer_authority();
                active.withdraw_terminal_renderer_authority();
                count.set(count.get() + 1);
            }
        });
        assert!(locked.auth_ui_presented());
        assert!(locked.secure_input().is_some());
        assert!(!active.restricts_input());
        assert!(active.allows_focus(None) && active.allows_activation());
        assert!(active.allows_direct_scanout());
        assert!(active.allows_supervised_shell());
        assert!(active.allows_capture());
        let locked_epoch = locked.transition_epoch();
        let active_epoch = active.transition_epoch();
        // Inject the same one-way poison transition that real VkResult
        // device loss produces, not a fake Vulkan submission or KMS event.
        device.poison();
        assert!(!locked.auth_ui_presented());
        assert!(locked.secure_input().is_none());
        assert!(active.restricts_input());
        assert!(!active.allows_focus(None) && !active.allows_activation());
        assert!(!active.allows_direct_scanout());
        assert!(!active.allows_supervised_shell());
        assert!(!active.allows_capture());
        assert_ne!(locked.transition_epoch(), locked_epoch);
        assert_ne!(active.transition_epoch(), active_epoch);
        assert_eq!(count.get(), 1);
        // The next raw seat notification cannot resurrect a terminal owner.
        locked.set_seat_active(true);
        active.set_seat_active(true);
        assert!(!locked.seat_active() && !active.seat_active());
        let first = owner.fatal_error().unwrap();
        owner.fail(VulkanRouteFault::RendererRejected);
        device.poison();
        assert_eq!(owner.fatal_error(), Some(first));
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn registry_reaps_idle_heads_and_holds_retired_pending_pool() {
        #[derive(Default)]
        struct Head {
            retired: Cell<bool>,
            proved: Cell<bool>,
            visits: Cell<usize>,
        }
        let registry = PoolRegistry::<Head>::default();
        let idle_a = Rc::new(Head::default());
        let requesting_b = Rc::new(Head::default());
        let weak_a = Rc::downgrade(&idle_a);
        assert!(registry.add(idle_a.clone()));
        assert!(registry.add(requesting_b.clone()));
        assert!(!registry.add(requesting_b.clone()));
        // Head A is withdrawn while GPU proof is still owed. No new work
        // there, but dropping its target must not release sample ownership.
        idle_a.retired.set(true);
        drop(idle_a);
        registry.prune(|head| head.retired.get() && head.proved.get());
        assert!(weak_a.upgrade().is_some());
        for head in registry.snapshot() {
            head.visits.set(head.visits.get() + 1);
            head.proved.set(true); // actual issuing proof in production
        }
        assert_eq!(weak_a.upgrade().unwrap().visits.get(), 1);
        assert_eq!(requesting_b.visits.get(), 1);
        registry.prune(|head| head.retired.get() && head.proved.get());
        assert!(weak_a.upgrade().is_none());
        assert_eq!(registry.snapshot().len(), 1);
    }
    #[test]
    fn reaping_owner_blocks_reentry_until_scope_exit() {
        let reaping = Cell::new(false);
        assert!(!reaping.replace(true));
        {
            let _guard = ReapGuard(&reaping);
            assert!(reaping.replace(true));
            assert!(reaping.get());
        }
        assert!(!reaping.get());
    }
}
