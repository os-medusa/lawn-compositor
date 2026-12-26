// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Experimental Vulkan output target pool. No WSI, no second KMS owner, no
//! GBM surface front-lock pretending that a Vulkan draw performed an EGL swap.
//! Every output image is a real exportable modifier allocation imported once
//! by the existing DRM framebuffer importer. A slot cannot be reused until
//! both its exact issuing Vulkan submission has completed and the existing
//! SubmittedFrame owner retires its independent scanout-storage claim.
#![allow(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

use super::{
    composited_buffer::CompositedBuffer,
    drm_framebuffer::{DrmFramebuffer, FramebufferInfo},
    drm_plane::DrmPlane,
    native_backend_device::{NativeBackendDevice, SessionDrmFd},
    scanout_controller::PlaneContent,
    submitted_frame::CompositedFrameStorage,
};
use crate::render::{
    damage::{BufferDamageHistory, physical_damage_region},
    dmabuf::DmaBufAttributes,
    output_render_context::OutputRenderContext,
    scanout::ScanoutDeviceId,
    sync_fence::{FenceStatus, SyncFence},
    texture::Texture,
    vulkan_device::{VulkanCommand, VulkanDevice, VulkanError, VulkanFenceProof, VulkanSubmission},
    vulkan_dmabuf::{ExternalImage, ImageOrigin, InteropError, NativeInterop},
    vulkan_sync_fd::{
        CompletionSemaphore, ExportedCompletion, ReservationAccess, attach_reservation_completion,
        preflight_owned_reservation,
    },
};
use ash::vk;
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use smithay::backend::allocator::Modifier;
use std::{
    any::Any,
    cell::{Cell, RefCell},
    os::fd::AsFd,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub enum ScanoutError {
    Interop(InteropError),
    Vulkan(VulkanError),
    Invalid(&'static str),
    Unavailable(&'static str),
    Retired,
    Quarantined,
}
impl From<InteropError> for ScanoutError {
    fn from(error: InteropError) -> Self {
        Self::Interop(error)
    }
}
impl From<VulkanError> for ScanoutError {
    fn from(error: VulkanError) -> Self {
        Self::Vulkan(error)
    }
}
impl std::fmt::Display for ScanoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interop(error) => write!(f, "{error}"),
            Self::Vulkan(error) => write!(f, "{error}"),
            Self::Invalid(reason) => write!(f, "invalid Vulkan scanout: {reason}"),
            Self::Unavailable(reason) => write!(f, "Vulkan scanout unavailable: {reason}"),
            Self::Retired => f.write_str("Vulkan scanout route retired"),
            Self::Quarantined => f.write_str("Vulkan scanout completion unproved"),
        }
    }
}
impl std::error::Error for ScanoutError {}
type Result<T> = std::result::Result<T, ScanoutError>;

/// The actual output-local scene generation stored in a slot after a
/// positively accepted GPU command. This is NOT a reusable-content claim:
/// the slot's existing GPU and display ledger must also retire the exact
/// issuing ticket before the content stamp can be consulted again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ContentStamp {
    epoch: u64,
    serial: u64,
}

/// Common buffer-age history, scoped to one native output pool. New scene
/// damage is recorded separately from repairing an older slot's contents.
pub(crate) struct NativeDamageHistory {
    history: BufferDamageHistory,
    context: Option<OutputRenderContext>,
    epoch: Option<u64>,
    serial: u64,
}
impl Default for NativeDamageHistory {
    fn default() -> Self {
        Self {
            history: BufferDamageHistory::default(),
            context: None,
            epoch: Some(0),
            serial: 0,
        }
    }
}
pub(crate) struct NativeRepair {
    epoch: Option<u64>,
    before: u64,
    base: Option<ContentStamp>,
    damage: Region,
    repaint: Rect,
    preserve: bool,
    safe_contents: bool,
}
impl NativeRepair {
    pub(crate) fn repaint(&self) -> Rect {
        self.repaint
    }
    pub(crate) fn preserves_contents(&self) -> bool {
        self.preserve
    }
}
impl NativeDamageHistory {
    pub(crate) fn invalidate(&mut self) {
        self.history.reset();
        self.context = None;
        self.serial = 0;
        // Never wrap and match an ancient content receipt. Exhaustion
        // permanently returns this pool to full repaint.
        self.epoch = self.epoch.and_then(|epoch| epoch.checked_add(1));
    }
    pub(crate) fn prepare(
        &mut self,
        base: Option<ContentStamp>,
        ctx: &OutputRenderContext,
        damage: &Region,
        size: Size,
        safe: bool,
    ) -> NativeRepair {
        let mut context = ctx.clone();
        context.frame = 0; // frame token is not a layout or color change
        if !safe || self.context.as_ref() != Some(&context) || self.serial == u64::MAX {
            self.invalidate();
            self.context = Some(context);
        }
        let full = Rect::from(size);
        let damage = if !safe || self.serial == 0 || self.epoch.is_none() {
            Region::from(full)
        } else {
            physical_damage_region(damage, ctx, size)
        };
        let age = base
            .filter(|stamp| Some(stamp.epoch) == self.epoch && safe)
            .and_then(|stamp| self.serial.checked_sub(stamp.serial))
            .and_then(|age| age.checked_add(1))
            .and_then(|age| i32::try_from(age).ok())
            .unwrap_or(0);
        let repair = self
            .history
            .repair_region(&damage, age, full)
            .bounding_rect();
        // This initial native path supports one exact conservative
        // rectangle, only ordinary scene writes. Empty/unknown history or
        // a full repair follows the already proven full-render path.
        let preserve =
            age > 0 && !repair.is_empty() && repair != full && full.contains_rect(repair);
        NativeRepair {
            epoch: self.epoch,
            before: self.serial,
            base,
            damage,
            repaint: if preserve { repair } else { full },
            preserve,
            safe_contents: safe,
        }
    }
    pub(crate) fn current(&self, plan: &NativeRepair, base: Option<ContentStamp>) -> bool {
        self.epoch == plan.epoch
            && self.serial == plan.before
            && (!plan.preserve || (plan.base == base && base.is_some()))
    }
    /// Accept only actual queue work; reuse still independently requires
    /// the issuing slot's GPU fence and display claim to retire.
    pub(crate) fn accepted(
        &mut self,
        plan: NativeRepair,
        base: Option<ContentStamp>,
    ) -> Option<ContentStamp> {
        if !self.current(&plan, base) || !plan.safe_contents {
            // A forced/secure/effect/capture pass is never the base of
            // a later partial frame, even when its full image succeeded.
            self.invalidate();
            return None;
        }
        let epoch = self.epoch?;
        let Some(serial) = self.serial.checked_add(1) else {
            self.invalidate();
            return None;
        };
        self.history.presented_region(plan.damage);
        self.serial = serial;
        Some(ContentStamp { epoch, serial })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ticket(u64);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Free(ImageOrigin),
    Recording {
        ticket: Ticket,
        origin: ImageOrigin,
    },
    Issuing(Ticket),
    InFlight {
        ticket: Ticket,
        gpu_done: bool,
        display_claim: bool,
    },
    Quarantined,
}
#[derive(Debug)]
struct Ledger {
    phase: Phase,
    next: u64,
    content: Option<ContentStamp>,
}
impl Default for Ledger {
    fn default() -> Self {
        Self {
            phase: Phase::Free(ImageOrigin::NewlyAllocated),
            next: 0,
            content: None,
        }
    }
}
impl Ledger {
    fn reserve(&mut self) -> Option<(Ticket, ImageOrigin)> {
        let Phase::Free(origin) = self.phase else {
            return None;
        };
        let Some(next) = self.next.checked_add(1) else {
            self.phase = Phase::Quarantined;
            return None;
        };
        self.next = next;
        let ticket = Ticket(next);
        self.phase = Phase::Recording { ticket, origin };
        Some((ticket, origin))
    }
    /// Merely abandoning command recording with no queue submit is safe. A
    /// cancelled/rejected submission is never routed through this transition.
    fn cancel_recording(&mut self, ticket: Ticket) {
        if let Phase::Recording {
            ticket: current,
            origin,
        } = self.phase
            && current == ticket
        {
            self.phase = Phase::Free(origin);
        }
    }
    fn start_issue(&mut self, ticket: Ticket) -> bool {
        if matches!(self.phase, Phase::Recording { ticket: current, .. } if current == ticket) {
            self.phase = Phase::Issuing(ticket);
            true
        } else {
            false
        }
    }
    fn issued(&mut self, ticket: Ticket) -> bool {
        if self.phase != Phase::Issuing(ticket) {
            return false;
        }
        // An IssuedSlot now reserves one eventual display handoff. A prepared
        // frame rejected by KMS may release it; GPU proof remains independent.
        self.phase = Phase::InFlight {
            ticket,
            gpu_done: false,
            display_claim: true,
        };
        true
    }
    fn gpu_completed(&mut self, ticket: Ticket) -> bool {
        let Phase::InFlight {
            ticket: current,
            gpu_done,
            display_claim,
        } = self.phase
        else {
            return false;
        };
        if current != ticket || gpu_done {
            return false;
        }
        self.phase = if display_claim {
            Phase::InFlight {
                ticket,
                gpu_done: true,
                display_claim: true,
            }
        } else {
            Phase::Free(ImageOrigin::Foreign)
        };
        true
    }
    fn release_display(&mut self, ticket: Ticket) {
        let Phase::InFlight {
            ticket: current,
            gpu_done,
            display_claim,
        } = self.phase
        else {
            return;
        };
        if current != ticket || !display_claim {
            return;
        }
        self.phase = if gpu_done {
            Phase::Free(ImageOrigin::Foreign)
        } else {
            Phase::InFlight {
                ticket,
                gpu_done: false,
                display_claim: false,
            }
        };
    }
    fn gpu_done(&self, ticket: Ticket) -> bool {
        matches!(self.phase, Phase::InFlight { ticket: current, gpu_done: true, .. } if current == ticket)
    }
    fn can_handoff(&self, ticket: Ticket) -> bool {
        matches!(self.phase, Phase::InFlight { ticket: current, display_claim: true, .. } if current == ticket)
    }
    fn free(&self) -> bool {
        matches!(self.phase, Phase::Free(_))
    }
    fn display_blocking(&self) -> bool {
        matches!(
            self.phase,
            Phase::InFlight {
                gpu_done: true,
                display_claim: true,
                ..
            }
        )
    }
    fn quarantine(&mut self, ticket: Ticket) {
        if matches!(self.phase, Phase::Issuing(current) | Phase::InFlight { ticket: current, .. } if current == ticket)
        {
            self.phase = Phase::Quarantined;
        }
    }
}

struct InFlight {
    ticket: Ticket,
    submission: VulkanSubmission,
    // Independent sync_file used only to wake the native owner, which must
    // poll the actual VkFence before recycling. It is not the KMS lease.
    wake: Option<SyncFence>,
}
struct Slot {
    // Drop FB first, then exported FD, then Vulkan allocation. Every KMS
    // lease holds this entire allocation and exact importer alive.
    framebuffer: DrmFramebuffer,
    attrs: DmaBufAttributes,
    image: Rc<ExternalImage>,
    ledger: RefCell<Ledger>,
    submission: RefCell<Option<InFlight>>,
    route_active: Rc<Cell<bool>>,
    seat_fd: SessionDrmFd,
}
impl Slot {
    fn route_live(&self) -> bool {
        if !self.seat_fd.session_active() {
            self.route_active.set(false);
        }
        self.route_active.get()
    }
    /// Credential/secure frame handoff only: positively wait on this exact
    /// issuing ticket's VkFence, bounded by the caller's single deadline.
    /// A sync_file alone (even signaled) is not the required GPU proof.
    /// No queue/device idle, no cross-ticket success, no KMS retirement.
    fn wait_secure_gpu(&self, ticket: Ticket, budget: Duration) -> Result<bool> {
        if self.ledger.borrow().gpu_done(ticket) {
            return Ok(true);
        }
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or(ScanoutError::Invalid("secure completion deadline"))?;
        let wake = {
            let mut pending = self.submission.borrow_mut();
            let Some(issued) = pending.as_mut().filter(|issued| issued.ticket == ticket) else {
                return Err(ScanoutError::Quarantined);
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            match issued
                .submission
                .wait(remaining.as_nanos().min(u128::from(u64::MAX)) as u64)
            {
                Ok(false) => return Ok(false),
                Ok(true) => issued.wake.as_ref().map(SyncFence::duplicate),
                Err(error) => {
                    self.ledger.borrow_mut().quarantine(ticket);
                    self.route_active.set(false);
                    // The actual submission remains retained on error.
                    return Err(error.into());
                }
            }
        };
        // A positive VkFence is necessary but do not contradict a failed
        // or still-pending exported proof. Use only the remaining budget.
        if let Some(wake) = wake
            && wake.status() == FenceStatus::Pending
        {
            let left = deadline.saturating_duration_since(Instant::now());
            let millis = left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
            let _ = wake.wait(millis);
        }
        self.reap()?;
        Ok(self.ledger.borrow().gpu_done(ticket))
    }

    /// No blocking wait; a signaled sync_file alone is not substituted for
    /// this exact issuing command's VulkanSubmission fence completion.
    fn reap(&self) -> Result<bool> {
        let result = {
            let mut pending = self.submission.borrow_mut();
            let Some(issued) = pending.as_mut() else {
                return Ok(false);
            };
            let wake_status = issued.wake.as_ref().map(SyncFence::status);
            if wake_status == Some(FenceStatus::Failed) {
                self.ledger.borrow_mut().quarantine(issued.ticket);
                self.route_active.set(false);
                return Err(ScanoutError::Quarantined);
            }
            match issued.submission.poll() {
                Ok(false) => return Ok(false),
                // A VkFence is the necessary issuing submission proof. If
                // the independent exported payload still has pending kernel
                // status, hold storage until both agree, never recycle on
                // one early/contradictory observation.
                Ok(true) if wake_status == Some(FenceStatus::Pending) => return Ok(false),
                Ok(true) => Ok(pending.take().expect("completed submission exists")),
                Err(error) => Err((issued.ticket, error)),
            }
        };
        match result {
            Ok(issued) => {
                let completed = self.ledger.borrow_mut().gpu_completed(issued.ticket);
                // Drop proven VkSubmission/retained resources outside RefCell.
                drop(issued);
                Ok(completed)
            }
            Err((ticket, error)) => {
                self.ledger.borrow_mut().quarantine(ticket);
                self.route_active.set(false);
                // Keep the real submission and resources; its own Drop also
                // quarantines work when no completion can be proven.
                Err(error.into())
            }
        }
    }
}

/// One fixed native primary-plane target pool. A new layout/device creates a
/// different pool; retiring this pool never recycles old storage by token.
pub struct VulkanScanoutPool {
    device: Rc<VulkanDevice>,
    device_id: ScanoutDeviceId,
    primary_plane: u32,
    has_in_fence: bool,
    active: Rc<Cell<bool>>,
    slots: Vec<Rc<Slot>>,
    damage: Rc<RefCell<NativeDamageHistory>>,
}
/// An event-loop snapshot of real outstanding submissions. Pending sync_file
/// fds may be registered for one-shot readiness. A completion already
/// signaled (or no export available) can still need a subsequent VkFence poll;
/// do not subscribe repeatedly to an already-ready descriptor. A bounded
/// recheck is only justified while an actual submission remains outstanding.
#[derive(Default)]
pub struct GpuCompletionWatch {
    pub fences: Vec<SyncFence>,
    pub needs_recheck: bool,
}
impl VulkanScanoutPool {
    /// The device/FB importer come from the same actual native backend owner.
    /// All slots use one negotiated explicit modifier; no legacy implicit
    /// modifier, foreign software device, CPU copy or assumed AddFB2 success.
    /// Real atomic TEST_ONLY/commit still belongs to DrmOutputFrames.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: Rc<VulkanDevice>,
        native: &NativeBackendDevice,
        plane: &DrmPlane,
        crtc_index: i32,
        size: Size,
        fourcc: u32,
        usage: vk::ImageUsageFlags,
        count: usize,
        require_linear_blit_source: bool,
    ) -> Result<Self> {
        if size.is_empty()
            || !(2..=3).contains(&count)
            || !usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            || (require_linear_blit_source && !usage.contains(vk::ImageUsageFlags::TRANSFER_SRC))
        {
            return Err(ScanoutError::Invalid(
                "extent, required attachment/transfer usage or slot count",
            ));
        }
        if !native.fd().session_active() {
            return Err(ScanoutError::Unavailable("native seat inactive"));
        }
        if plane.id == 0
            || plane.plane_type != drm_ffi::DRM_PLANE_TYPE_PRIMARY
            || !plane.can_use_for_crtc(crtc_index)
        {
            return Err(ScanoutError::Invalid("not the actual CRTC primary plane"));
        }
        if !DrmPlane::REQUIRED_PROPERTIES
            .iter()
            .all(|name| plane.properties.id(name) != 0)
        {
            return Err(ScanoutError::Unavailable(
                "primary plane properties missing",
            ));
        }
        let interop = NativeInterop::new(device.clone(), native.fd().as_fd())?;
        let active = Rc::new(Cell::new(true));
        let mut candidates = plane.formats.get(&fourcc).cloned().unwrap_or_default();
        candidates.retain(|&modifier| modifier != u64::from(Modifier::Invalid));
        // Let Vulkan choose the modifier from the complete explicit KMS
        // allowlist; numeric order (often linear==0) is not a performance
        // preference. On genuine AddFB2 failure try another eligible modifier.
        let mut dedup = std::collections::BTreeSet::new();
        candidates.retain(|modifier| dedup.insert(*modifier));
        while !candidates.is_empty() {
            let first = match interop.allocate_export(size, fourcc, &candidates, usage) {
                Ok(image) => image,
                Err(InteropError::Unsupported(_))
                | Err(InteropError::Vk(vk::Result::ERROR_FORMAT_NOT_SUPPORTED)) => break,
                Err(error) => return Err(error.into()),
            };
            let modifier = first.modifier();
            if !candidates.contains(&modifier) {
                return Err(ScanoutError::Invalid("unapproved export modifier"));
            }
            candidates.retain(|candidate| *candidate != modifier);
            let mut first = Some(first);
            let mut slots = Vec::with_capacity(count);
            let mut unsupported = false;
            for _ in 0..count {
                let image = if let Some(image) = first.take() {
                    image
                } else {
                    match interop.allocate_export(size, fourcc, &[modifier], usage) {
                        Ok(image) => image,
                        Err(InteropError::Unsupported(_))
                        | Err(InteropError::Vk(vk::Result::ERROR_FORMAT_NOT_SUPPORTED)) => {
                            unsupported = true;
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    }
                };
                if require_linear_blit_source && !image.supports_linear_blit_source() {
                    // Native backdrop uses a real linear blit from the current
                    // attachment. Try another approved modifier rather than
                    // making a target that fails on the first visible effect.
                    unsupported = true;
                    break;
                }
                let attrs = image.export_attributes()?;
                if attrs.modifier() != modifier || attrs.format() != fourcc || attrs.size() != size
                {
                    return Err(ScanoutError::Invalid(
                        "Vulkan export changed negotiated layout",
                    ));
                }
                // Do not report native readiness on drivers/kernels where
                // the actual implicit DMA-BUF fence bridge is unavailable.
                // These are real newly allocated compositor-owned handles;
                // no client reservation or prior KMS/GPU owner is touched.
                preflight_owned_reservation(&attrs)?;
                let Some(framebuffer) = native.importer.from_dma_buf(&attrs) else {
                    unsupported = true;
                    break;
                };
                let info = framebuffer.info();
                if !matches_framebuffer(info, size, fourcc, modifier)
                    || framebuffer.device_id() != native.importer.device_id()
                {
                    return Err(ScanoutError::Invalid(
                        "foreign or mismatched KMS framebuffer",
                    ));
                }
                slots.push(Rc::new(Slot {
                    framebuffer,
                    attrs,
                    image,
                    ledger: RefCell::default(),
                    submission: RefCell::default(),
                    route_active: active.clone(),
                    seat_fd: native.fd().clone(),
                }));
            }
            if !unsupported && slots.len() == count {
                return Ok(Self {
                    device,
                    device_id: native.importer.device_id(),
                    primary_plane: plane.id,
                    has_in_fence: plane.properties.id("IN_FENCE_FD") != 0,
                    active,
                    slots,
                    damage: Rc::new(RefCell::new(NativeDamageHistory::default())),
                });
            }
        }
        Err(ScanoutError::Unavailable(
            "no Vulkan export modifier accepted by actual DRM importer",
        ))
    }
    pub fn device_id(&self) -> ScanoutDeviceId {
        self.device_id
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.device
    }
    pub fn supports_explicit_scanout(&self) -> bool {
        self.has_in_fence
    }
    pub fn is_retired(&self) -> bool {
        !self.active.get()
    }
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }
    pub fn available_slots(&self) -> usize {
        if !self.active.get() || self.device.is_poisoned() || !self.slots[0].route_live() {
            return 0;
        }
        self.slots
            .iter()
            .filter(|slot| slot.ledger.borrow().free())
            .count()
    }
    /// True only when every candidate slot has positive GPU retirement but
    /// still belongs to the existing display ledger. In this case an actual
    /// matching KMS retirement, not a renderer timer, can free capacity.
    pub fn blocked_on_display(&self) -> bool {
        self.active.get()
            && !self.device.is_poisoned()
            && self.slots[0].route_live()
            && self.slots.iter().all(|slot| {
                slot.submission.borrow().is_none() && slot.ledger.borrow().display_blocking()
            })
    }
    /// Driver wakeup/real frame request can call this nonblocking check. No
    /// periodic timer is introduced when there is no actual queued GPU work.
    pub fn reap_completed(&self) -> Result<usize> {
        let mut count = 0;
        for slot in &self.slots {
            count += usize::from(slot.reap()?);
        }
        Ok(count)
    }
    /// Readiness snapshot after reaping. A sync_file can signal between
    /// reaping and registering its watch; retain either its actual fd or an
    /// explicit outstanding recheck, never silently lose that work.
    pub fn completion_watch(&self) -> GpuCompletionWatch {
        let mut watch = GpuCompletionWatch::default();
        for slot in &self.slots {
            let flight = slot.submission.borrow();
            let Some(flight) = flight.as_ref() else {
                continue;
            };
            match flight.wake.as_ref() {
                Some(wake) if wake.status() == FenceStatus::Pending => {
                    watch.fences.push(wake.duplicate());
                }
                _ => watch.needs_recheck = true,
            }
        }
        watch
    }
    /// No actual GPU reference remains for this pool. Note that a displayed
    /// slot may still own its independent KMS claim; this is NOT route-dark
    /// or KMS retirement proof. Unknown queue work must never return true.
    pub fn gpu_work_idle(&self) -> Result<bool> {
        if self.device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        let mut idle = true;
        for slot in &self.slots {
            match slot.ledger.borrow().phase {
                Phase::Quarantined => return Err(ScanoutError::Quarantined),
                Phase::Recording { .. }
                | Phase::Issuing(_)
                | Phase::InFlight {
                    gpu_done: false, ..
                } => idle = false,
                Phase::Free(_) | Phase::InFlight { gpu_done: true, .. } => {}
            }
            idle &= slot.submission.borrow().is_none();
        }
        Ok(idle)
    }
    /// Nonblocking actual issuing-fence drain. Call retire() before using it
    /// as part of backend withdrawal. The caller keeps this pool alive while
    /// unresolved; a successful drain does not release display storage.
    pub fn drain_gpu_work(&self) -> Result<bool> {
        self.reap_completed()?;
        self.gpu_work_idle()
    }
    pub fn acquire(&self) -> Result<Option<RecordingSlot>> {
        if !self.active.get() || !self.slots[0].route_live() {
            return Err(ScanoutError::Retired);
        }
        if self.device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        self.reap_completed()?;
        // Dropping a completed sample may notify an owner that withdraws
        // this route. Recheck after that callback before reserving storage.
        if !self.active.get() || !self.slots[0].route_live() {
            return Err(ScanoutError::Retired);
        }
        if self.device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        for slot in &self.slots {
            if let Some((ticket, origin)) = slot.ledger.borrow_mut().reserve() {
                return Ok(Some(RecordingSlot {
                    slot: slot.clone(),
                    ticket,
                    origin,
                    primary_plane: self.primary_plane,
                    has_in_fence: self.has_in_fence,
                    damage: self.damage.clone(),
                    repair: None,
                }));
            }
        }
        // Scheduler retains damage debt and waits for real slot availability.
        Ok(None)
    }
    /// Withdraw future acquisition/submission/handoff on topology/route loss.
    /// Existing KMS leases and issuing submissions retain their own storage.
    pub fn retire(&self) {
        self.active.set(false);
        self.damage.borrow_mut().invalidate();
    }
}
impl Drop for VulkanScanoutPool {
    fn drop(&mut self) {
        self.retire();
    }
}
fn matches_framebuffer(info: FramebufferInfo, size: Size, fourcc: u32, modifier: u64) -> bool {
    info.id != 0 && info.size == size && info.format == fourcc && info.modifier == modifier
}

/// Unique pre-submit token. The caller records (but must not independently
/// submit) work against this image and uses its exact first/local or FOREIGN
/// acquisition origin. Dropping an unsubmitted recording only rolls back it.
pub struct RecordingSlot {
    slot: Rc<Slot>,
    ticket: Ticket,
    origin: ImageOrigin,
    primary_plane: u32,
    has_in_fence: bool,
    damage: Rc<RefCell<NativeDamageHistory>>,
    repair: Option<NativeRepair>,
}
impl RecordingSlot {
    pub fn image(&self) -> &Rc<ExternalImage> {
        &self.slot.image
    }
    pub fn origin(&self) -> ImageOrigin {
        self.origin
    }

    fn content_base(&self) -> Option<ContentStamp> {
        // reserve() was possible only after actual GPU and independent
        // scanout owners retired. Only a FOREIGN re-acquisition can
        // preserve these exact bytes; newly allocated images cannot LOAD.
        (self.origin == ImageOrigin::Foreign)
            .then(|| self.slot.ledger.borrow().content)
            .flatten()
    }
    pub(crate) fn prepare_damage(
        &mut self,
        context: &OutputRenderContext,
        damage: &Region,
        safe: bool,
    ) -> Rect {
        if self.repair.is_none() {
            self.repair = Some(self.damage.borrow_mut().prepare(
                self.content_base(),
                context,
                damage,
                self.slot.image.size(),
                safe,
            ));
        }
        self.repair.as_ref().unwrap().repaint()
    }
    pub(crate) fn has_prepared_damage(&self) -> bool {
        self.repair.is_some()
    }
    pub(crate) fn preserves_contents(&self) -> bool {
        self.repair
            .as_ref()
            .is_some_and(NativeRepair::preserves_contents)
    }
    pub(crate) fn invalidate_damage(&mut self) {
        self.damage.borrow_mut().invalidate();
        self.repair = None;
    }

    /// Own the actual Vulkan submission and signal; do not infer GPU completion
    /// from a queue acceptance, KMS page flip, or dropping the recording token.
    ///
    /// # Safety
    /// `command` belongs to this exact image's logical device and records
    /// correct acquisition (including the `origin`), writes the complete
    /// current image or the admitted repair while preserving every pixel of
    /// this exact proved old content, and releases ownership to
    /// FOREIGN/GENERAL. All sampled
    /// client storage and semaphore owners must be retained in `retained`;
    /// `sampled_attrs` must enumerate every sampled FOREIGN storage reservation
    /// (excluding the private target), each source acquire must be valid, and
    /// foreign readers excluded while Vulkan owns its image. Even logical
    /// sampling uses WRITE reservation conflicts for exclusive ownership.
    /// The caller must not independently submit it.
    pub(crate) unsafe fn submit(
        mut self,
        command: VulkanCommand,
        waits: &[vk::SemaphoreSubmitInfo<'_>],
        sampled_attrs: &[&DmaBufAttributes],
        mut retained: Vec<Rc<dyn Any>>,
        on_accepted: impl FnOnce(),
    ) -> Result<IssuedSlot> {
        if !self.slot.route_live() {
            return Err(ScanoutError::Retired);
        }
        let device = self.slot.image.device();
        if device.is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        if !Rc::ptr_eq(command.device(), device) {
            return Err(ScanoutError::Invalid("wrong Vulkan command device"));
        }
        let base = self.content_base();
        if self
            .repair
            .as_ref()
            .is_some_and(|repair| !self.damage.borrow().current(repair, base))
        {
            // An invalidated repair must never enter the queue; the source
            // renderer/driver can retry on fresh full damage.
            return Err(VulkanError::NotReady("native repair content receipt changed").into());
        }
        let completion = CompletionSemaphore::new(device)?;
        retained.push(self.slot.image.clone());
        retained.push(completion.clone());
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(completion.raw())
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        if !self.slot.ledger.borrow_mut().start_issue(self.ticket) {
            return Err(ScanoutError::Invalid("stale recording ticket"));
        }
        // SAFETY: caller proves command/image ownership/retention, our signal
        // is a fresh same-device binary semaphore; all resources live.
        let actual = match unsafe { command.submit_with(waits, &signals, retained) } {
            Ok(submission) => submission,
            Err(error) => {
                self.slot.ledger.borrow_mut().quarantine(self.ticket);
                return Err(error.into());
            }
        };
        if !self.slot.ledger.borrow_mut().issued(self.ticket) {
            // This cannot happen on the single owner thread. A native queue
            // submission succeeded, so an unexpected ledger state must poison
            // the whole route even if its ticket no longer matches.
            self.slot.ledger.borrow_mut().phase = Phase::Quarantined;
            self.slot.route_active.set(false);
            std::mem::forget(actual);
            return Err(ScanoutError::Quarantined);
        }
        // Capture may keep this exact issuing fence receipt independently
        // of the slot/KMS display owner. It does not own or retire the command
        // and cannot certify any other frame or a later slot generation.
        let gpu_proof = actual.proof();
        self.slot.submission.replace(Some(InFlight {
            ticket: self.ticket,
            submission: actual,
            wake: None,
        }));
        // Stamp this actual accepted composition only after the issuing
        // owner is retained. The ledger still independently withholds slot
        // reuse until actual GPU and display completion.
        let content = if let Some(repair) = self.repair.take() {
            self.damage.borrow_mut().accepted(repair, base)
        } else {
            // Modeset fills or other non-scene work provide no damage
            // history; do not pretend they are the current scene.
            self.damage.borrow_mut().invalidate();
            None
        };
        self.slot.ledger.borrow_mut().content = content;
        // This pure owner-thread callback publishes only the exact local
        // queue-ordered layouts/CPU upload receipts. The submitted resource
        // owner is now retained; exporting a display fence may still fail.
        on_accepted();
        let claim = DisplayClaim {
            slot: self.slot.clone(),
            ticket: self.ticket,
        };
        // SAFETY: `submit_with` above accepted this exact signal and its
        // prerequisites. No queue waits on the privately allocated semaphore.
        let proof = match unsafe { completion.export_submitted() } {
            Ok(proof) => proof,
            Err(error) => {
                // This frame is not offered to KMS. Independent display
                // claim releases, but reuse still requires actual VkFence.
                drop(claim);
                return Err(error.into());
            }
        };
        if let Some(inflight) = self.slot.submission.borrow_mut().as_mut() {
            inflight.wake = proof.fence().map(SyncFence::duplicate);
        }
        // When implicit reservation attachment fails we can still wait for
        // positively completed GPU work, but never present this pending
        // allocation as if it already carried a complete implicit fence.
        let pending_bridge =
            attach_each_storage(&self.slot.attrs, sampled_attrs.iter().copied(), |attrs| {
                attach_reservation_completion(attrs, ReservationAccess::Write, &proof).is_ok()
            });
        Ok(IssuedSlot {
            claim: Some(claim),
            proof,
            gpu_proof,
            primary_plane: self.primary_plane,
            has_in_fence: self.has_in_fence,
            pending_bridge,
        })
    }
}
/// Attach the same actual submission proof to the destination AND every
/// sampled external reservation. Do not short circuit: a failed ioctl on
/// one storage must not prevent successful protection of remaining storage.
/// Any failed attachment prohibits a pending GPU-to-KMS handoff. All source
/// claims remain retained until the exact issuing command completes.
fn attach_each_storage<T>(
    target: T,
    sampled: impl IntoIterator<Item = T>,
    mut attach: impl FnMut(T) -> bool,
) -> bool {
    let mut complete = attach(target);
    for storage in sampled {
        complete &= attach(storage);
    }
    complete
}

impl Drop for RecordingSlot {
    fn drop(&mut self) {
        self.slot.ledger.borrow_mut().cancel_recording(self.ticket);
    }
}

/// Held by the existing PreparedFrame/SubmittedFrame ledger. Its Drop is
/// only release of that ledger's reservation (unsubmitted abort OR proven
/// KMS retirement), not GPU completion. Committed-unknown frames are kept
/// by the preexisting route quarantine instead of prematurely dropped.
struct DisplayClaim {
    slot: Rc<Slot>,
    ticket: Ticket,
}
impl CompositedFrameStorage for DisplayClaim {}
impl Drop for DisplayClaim {
    fn drop(&mut self) {
        self.slot.ledger.borrow_mut().release_display(self.ticket);
    }
}

/// Result before KMS submission. This object can wait on real readiness
/// without stealing a new slot. It hands its storage to KMS only once.
pub struct IssuedSlot {
    claim: Option<DisplayClaim>,
    proof: ExportedCompletion,
    gpu_proof: Rc<VulkanFenceProof>,
    primary_plane: u32,
    has_in_fence: bool,
    pending_bridge: bool,
}
pub struct PreparedVulkanScanout {
    pub composited: CompositedBuffer,
    /// Separate renderer completion observation for the existing journal;
    /// never use it as a fabricated KMS timestamp/presentation event.
    pub drawn_fence: SyncFence,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Handoff {
    Wait,
    ExplicitFence,
    ReadyWithoutFence,
    Failed,
}
fn handoff(status: FenceStatus, gpu_done: bool, has_in_fence: bool, bridge: bool) -> Handoff {
    match status {
        FenceStatus::Failed => Handoff::Failed,
        FenceStatus::Pending if has_in_fence && bridge => Handoff::ExplicitFence,
        FenceStatus::Pending => Handoff::Wait,
        FenceStatus::Signaled if gpu_done || (has_in_fence && bridge) => Handoff::ReadyWithoutFence,
        FenceStatus::Signaled => Handoff::Wait,
    }
}
/// Secure presentation needs actual successful issuing GPU completion.
/// A pending explicit primary fence is suitable only for ordinary frames.
fn secure_handoff(status: FenceStatus, gpu_done: bool) -> Handoff {
    match status {
        FenceStatus::Failed => Handoff::Failed,
        FenceStatus::Signaled if gpu_done => Handoff::ReadyWithoutFence,
        _ => Handoff::Wait,
    }
}
impl IssuedSlot {
    /// Receipt for private readbacks recorded in this very submission.
    /// Only positive Vulkan fence completion permits CPU pixel access.
    /// This conveys no KMS/presentation, buffer reuse, or protocol authority;
    /// the existing slot and capture owners independently enforce those.
    pub(crate) fn gpu_proof(&self) -> Rc<VulkanFenceProof> {
        self.gpu_proof.clone()
    }
    /// A positive raw descriptor may wake the host, but it must still call
    /// prepare/reap; it is not by itself permission to recycle the slot.
    pub fn pending_fence(&self) -> Option<SyncFence> {
        let proof = self.proof.fence()?;
        (proof.status() == FenceStatus::Pending).then(|| proof.duplicate())
    }
    pub fn prepare(&mut self) -> Result<Option<PreparedVulkanScanout>> {
        self.prepare_with_requirement(false)
    }
    /// Only a rare secure/credential frame may synchronously wait on its
    /// own exact VkSubmission. The draw/scene token remains current because
    /// this call has not yielded to a later frame. Timeout never publishes.
    pub fn prepare_secure(&mut self, budget: Duration) -> Result<Option<PreparedVulkanScanout>> {
        let claim = self
            .claim
            .as_ref()
            .ok_or(ScanoutError::Invalid("scanout slot already handed off"))?;
        if !claim.slot.route_live() {
            return Err(ScanoutError::Retired);
        }
        if claim.slot.image.device().is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        if !claim.slot.wait_secure_gpu(claim.ticket, budget)? {
            return Ok(None);
        }
        self.prepare_with_requirement(true)
    }
    fn prepare_with_requirement(&mut self, secure: bool) -> Result<Option<PreparedVulkanScanout>> {
        let claim = self
            .claim
            .as_ref()
            .ok_or(ScanoutError::Invalid("scanout slot already handed off"))?;
        if !claim.slot.route_live() {
            return Err(ScanoutError::Retired);
        }
        if claim.slot.image.device().is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        claim.slot.reap()?;
        // A completion callback may retire the output/seat synchronously.
        // Do not let its prior issuing ticket cross that withdrawal.
        if !claim.slot.route_live() {
            return Err(ScanoutError::Retired);
        }
        if claim.slot.image.device().is_poisoned() {
            return Err(ScanoutError::Quarantined);
        }
        let (gpu_done, can_handoff) = {
            let ledger = claim.slot.ledger.borrow();
            (
                ledger.gpu_done(claim.ticket),
                ledger.can_handoff(claim.ticket),
            )
        };
        if !can_handoff {
            return Err(ScanoutError::Quarantined);
        }
        // One status snapshot: a pending fence can become a failed fence
        // between checks. Always preserve its actual fd in the pending path
        // so the existing atomic controller rechecks status immediately.
        let status = self.proof.status();
        let decision = if secure {
            secure_handoff(status, gpu_done)
        } else {
            handoff(status, gpu_done, self.has_in_fence, self.pending_bridge)
        };
        let acquire_fence = match decision {
            Handoff::Wait => return Ok(None),
            Handoff::Failed => {
                claim.slot.ledger.borrow_mut().quarantine(claim.ticket);
                claim.slot.route_active.set(false);
                return Err(ScanoutError::Quarantined);
            }
            Handoff::ExplicitFence => {
                let fence = self
                    .proof
                    .fence()
                    .ok_or(ScanoutError::Invalid("pending output has no sync_file"))?;
                if fence.fd().is_none() {
                    return Err(ScanoutError::Invalid(
                        "pending output has no importable sync_file",
                    ));
                }
                Some(Rc::new(fence.duplicate()))
            }
            Handoff::ReadyWithoutFence => None,
        };
        let info = claim.slot.framebuffer.info();
        let drawn_fence = self
            .proof
            .fence()
            .map(SyncFence::duplicate)
            .unwrap_or_default();
        let primary = PlaneContent {
            plane_id: self.primary_plane,
            framebuffer_id: info.id,
            format: info.format,
            modifier: info.modifier,
            display_rect: Rect::from(info.size),
            source_rect: Rect::from(info.size),
            acquire_fence,
            ..Default::default()
        };
        let storage = Box::new(self.claim.take().expect("unique outstanding reservation"));
        Ok(Some(PreparedVulkanScanout {
            composited: CompositedBuffer { primary, storage },
            drawn_fence,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_slot_damage_reuses_only_exact_retired_content_and_current_history() {
        let size = Size::new(8, 6);
        let full = Rect::from(size);
        let context = OutputRenderContext {
            output_id: "one-pool".into(),
            logical_viewport: full,
            native_target_size: size,
            ..Default::default()
        };
        let mut history = NativeDamageHistory::default();
        let (mut a, mut b) = (Ledger::default(), Ledger::default());
        let (a1, origin) = a.reserve().unwrap();
        assert_eq!(origin, ImageOrigin::NewlyAllocated);
        let first = history.prepare(None, &context, &Region::from(full), size, true);
        assert!(!first.preserves_contents());
        assert!(a.start_issue(a1) && a.issued(a1));
        a.content = history.accepted(first, None);
        assert!(a.content.is_some());
        // Accepted queue work alone cannot grant reuse. Neither independent
        // retirement by itself grants it either.
        assert!(a.reserve().is_none());
        a.release_display(a1);
        assert!(a.reserve().is_none());
        assert!(a.gpu_completed(a1));

        let (b1, origin) = b.reserve().unwrap();
        assert_eq!(origin, ImageOrigin::NewlyAllocated);
        let delta = Rect::new(2, 2, 1, 1);
        let second = history.prepare(None, &context, &Region::from(delta), size, true);
        assert_eq!(second.repaint(), full);
        assert!(!second.preserves_contents());
        assert!(b.start_issue(b1) && b.issued(b1));
        b.content = history.accepted(second, None);
        assert!(b.gpu_completed(b1));
        assert!(b.reserve().is_none());
        b.release_display(b1);

        let (a2, origin) = a.reserve().unwrap();
        assert_eq!(origin, ImageOrigin::Foreign);
        let change = Region::from(Rect::new(4, 3, 1, 1));
        let repair = history.prepare(a.content, &context, &change, size, true);
        assert!(repair.preserves_contents());
        assert_eq!(repair.repaint(), Rect::new(2, 2, 3, 2));
        // Unissued cancellation leaves the exact earlier contents and
        // history intact. A later layout invalidation revokes the receipt.
        let stamp = a.content;
        a.cancel_recording(a2);
        assert_eq!(a.content, stamp);
        let (a3, origin) = a.reserve().unwrap();
        assert_eq!(origin, ImageOrigin::Foreign);
        let retry = history.prepare(a.content, &context, &change, size, true);
        assert!(retry.preserves_contents());
        assert_eq!(retry.repaint(), repair.repaint());
        let moved = OutputRenderContext {
            logical_viewport: Rect::new(20, 0, size.width, size.height),
            ..context.clone()
        };
        let full_after_layout = history.prepare(a.content, &moved, &change, size, true);
        assert!(!history.current(&retry, a.content));
        assert!(!full_after_layout.preserves_contents());
        assert_eq!(full_after_layout.repaint(), full);
        // A forced/protected frame cannot be the reusable base of a later
        // ordinary frame even if the old GPU contents really existed.
        let protected = history.prepare(a.content, &moved, &change, size, false);
        assert!(a.start_issue(a3) && a.issued(a3));
        a.content = history.accepted(protected, a.content);
        assert!(a.content.is_none());
        assert!(a.gpu_completed(a3));
        a.release_display(a3);
        let (b2, _) = b.reserve().unwrap();
        let after_secure = history.prepare(b.content, &moved, &change, size, true);
        assert!(!after_secure.preserves_contents());
        assert!(b.start_issue(b2));
        b.quarantine(b2);
        assert!(b.reserve().is_none());
    }

    #[test]
    fn pending_output_never_omits_native_fence_or_uses_no_fence_plane() {
        assert_eq!(
            handoff(FenceStatus::Pending, false, true, true),
            Handoff::ExplicitFence
        );
        assert_eq!(
            handoff(FenceStatus::Pending, true, true, true),
            Handoff::ExplicitFence
        );
        assert_eq!(
            handoff(FenceStatus::Pending, false, false, true),
            Handoff::Wait
        );
        assert_eq!(
            handoff(FenceStatus::Pending, true, false, true),
            Handoff::Wait
        );
        assert_eq!(
            handoff(FenceStatus::Pending, false, true, false),
            Handoff::Wait
        );
        assert_eq!(
            handoff(FenceStatus::Signaled, false, false, true),
            Handoff::Wait
        );
        assert_eq!(
            handoff(FenceStatus::Signaled, true, false, false),
            Handoff::ReadyWithoutFence
        );
        assert_eq!(
            handoff(FenceStatus::Failed, true, true, true),
            Handoff::Failed
        );
    }
    #[test]
    fn secure_handoff_requires_issuing_gpu_proof_and_never_pending_kms() {
        assert_eq!(secure_handoff(FenceStatus::Pending, false), Handoff::Wait);
        assert_eq!(secure_handoff(FenceStatus::Pending, true), Handoff::Wait);
        assert_eq!(secure_handoff(FenceStatus::Signaled, false), Handoff::Wait);
        assert_eq!(
            secure_handoff(FenceStatus::Signaled, true),
            Handoff::ReadyWithoutFence
        );
        assert_eq!(secure_handoff(FenceStatus::Failed, false), Handoff::Failed);
        assert_eq!(secure_handoff(FenceStatus::Failed, true), Handoff::Failed);
    }
    #[test]
    fn every_sampled_storage_gets_the_completion_even_when_attachment_fails() {
        for failed in [None, Some(0), Some(1), Some(2)] {
            let mut attempted = Vec::new();
            let all_attached = attach_each_storage(0, [1, 2], |storage| {
                attempted.push(storage);
                failed != Some(storage)
            });
            assert_eq!(attempted, [0, 1, 2]);
            assert_eq!(all_attached, failed.is_none());
            let pending = handoff(FenceStatus::Pending, false, true, all_attached);
            assert_eq!(
                pending,
                if failed.is_none() {
                    Handoff::ExplicitFence
                } else {
                    Handoff::Wait
                }
            );
            if failed.is_some() {
                assert_eq!(
                    handoff(FenceStatus::Signaled, false, true, all_attached),
                    Handoff::Wait
                );
                assert_eq!(
                    handoff(FenceStatus::Signaled, true, true, all_attached),
                    Handoff::ReadyWithoutFence
                );
            }
        }
        assert!(attach_each_storage(0, [], |_| true));
        assert!(!attach_each_storage(0, [], |_| false));
    }
    #[test]
    fn display_blocking_requires_actual_gpu_proof_and_live_display_claim() {
        let mut ledger = Ledger::default();
        assert!(!ledger.display_blocking());
        let (ticket, _) = ledger.reserve().unwrap();
        assert!(!ledger.display_blocking());
        assert!(ledger.start_issue(ticket));
        assert!(!ledger.display_blocking());
        assert!(ledger.issued(ticket));
        assert!(!ledger.display_blocking());
        assert!(ledger.gpu_completed(ticket));
        assert!(ledger.display_blocking());
        ledger.release_display(ticket);
        assert!(!ledger.display_blocking());
    }
    #[test]
    fn recording_cancel_keeps_origin_but_unknown_submit_quarantines() {
        let mut ledger = Ledger::default();
        let (a, origin) = ledger.reserve().unwrap();
        assert_eq!(origin, ImageOrigin::NewlyAllocated);
        assert!(ledger.reserve().is_none());
        ledger.cancel_recording(a);
        let (b, origin) = ledger.reserve().unwrap();
        assert_ne!(a, b);
        assert_eq!(origin, ImageOrigin::NewlyAllocated);
        assert!(ledger.start_issue(b));
        ledger.cancel_recording(b);
        assert!(!ledger.free());
        ledger.quarantine(b);
        assert!(ledger.reserve().is_none());
    }
    #[test]
    fn gpu_then_display_and_display_then_gpu_both_required() {
        for gpu_first in [true, false] {
            let mut ledger = Ledger::default();
            let (ticket, _) = ledger.reserve().unwrap();
            assert!(ledger.start_issue(ticket));
            assert!(ledger.issued(ticket));
            if gpu_first {
                assert!(ledger.gpu_completed(ticket));
            } else {
                ledger.release_display(ticket);
            }
            assert!(!ledger.free());
            assert!(ledger.reserve().is_none());
            if gpu_first {
                ledger.release_display(ticket);
            } else {
                assert!(ledger.gpu_completed(ticket));
            }
            let (next, origin) = ledger.reserve().unwrap();
            assert_ne!(ticket, next);
            assert_eq!(origin, ImageOrigin::Foreign);
        }
    }
    #[test]
    fn rejected_or_abandoned_frame_does_not_release_gpu_claim() {
        let mut ledger = Ledger::default();
        let (ticket, _) = ledger.reserve().unwrap();
        assert!(ledger.start_issue(ticket));
        assert!(ledger.issued(ticket));
        ledger.release_display(ticket); // KMS never accepted, or real retire
        ledger.release_display(ticket); // duplicate release is harmless
        assert!(!ledger.free());
        assert!(ledger.gpu_completed(ticket));
        assert!(ledger.free());
    }
    #[test]
    fn old_generation_completion_cannot_free_new_slot() {
        let mut ledger = Ledger::default();
        let (a, _) = ledger.reserve().unwrap();
        assert!(ledger.start_issue(a));
        assert!(ledger.issued(a));
        ledger.release_display(a);
        assert!(ledger.gpu_completed(a));
        let (b, _) = ledger.reserve().unwrap();
        assert!(ledger.start_issue(b));
        assert!(ledger.issued(b));
        assert!(!ledger.can_handoff(a));
        assert!(ledger.can_handoff(b));
        ledger.release_display(a);
        assert!(!ledger.gpu_completed(a));
        assert!(!ledger.free());
        assert!(!ledger.gpu_done(b));
        assert!(ledger.gpu_completed(b));
        assert!(!ledger.free());
        ledger.release_display(b);
        assert!(!ledger.can_handoff(b));
        assert!(ledger.free());
    }
    #[test]
    fn unknown_gpu_proof_never_recycles_even_after_display_claim_drop() {
        let mut ledger = Ledger::default();
        let (ticket, _) = ledger.reserve().unwrap();
        assert!(ledger.start_issue(ticket));
        assert!(ledger.issued(ticket));
        ledger.quarantine(ticket);
        ledger.release_display(ticket);
        assert!(!ledger.gpu_completed(ticket));
        assert!(ledger.reserve().is_none());
    }
}
