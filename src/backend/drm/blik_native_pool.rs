//! Blik native primary-output pool on the existing libseat/DRM owner.
//! Each GBM BO is allocated on that same file, imported into Blik without
//! an EGL context, and registered through Lawn's framebuffer importer.
//! The shared ledger and SubmittedFrame storage claim retain independent
//! graphics and display ownership. No atomic commit or KMS event handling
//! is duplicated here. Native startup remains gated on scene parity.
#![allow(unsafe_code)]

use super::{
    composited_buffer::CompositedBuffer,
    drm_framebuffer::{DrmFramebuffer, FramebufferInfo},
    drm_output_discovery::NativeOutputConfig,
    drm_plane::DrmPlane,
    native_backend_device::{NativeBackendDevice, SessionDrmFd},
    native_pool_registry::PoolRegistry,
    renderer_bo::{GbmAllocationLayout, RendererBo},
    scanout_controller::PlaneContent,
    scanout_slot_ledger::{Ledger, Phase, Ticket},
    scene_output_host::{
        CompositedTarget, DrawCompletion, FrameFinish, FrameReadiness, NativeFrameRenderer,
    },
    submitted_frame::CompositedFrameStorage,
};
use crate::render::{
    blik_output::{BlikOutputImage, BlikOutputRenderer, BlikOutputSubmission, BlikReleasedOutput},
    blik_scene::{BlikRecordedFrame, BlikSceneRecorder},
    dmabuf::DmaBufFormats,
    renderer::Renderer,
    scanout::ScanoutDeviceId,
    sync_fence::{FenceStatus, SyncFence},
    vulkan_sync_fd::preflight_owned_reservation,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    reexports::gbm,
};
use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}
fn retired() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "Blik native route retired")
}
fn unavailable(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, reason)
}

/// One actual graphics owner and GBM allocation interface borrowed from
/// the very same native DRM file, not a second KMS device or event loop.
pub struct BlikNativePoolCoordinator {
    renderer: RefCell<BlikOutputRenderer>,
    gbm: gbm::Device<SessionDrmFd>,
    seat: SessionDrmFd,
    device_id: ScanoutDeviceId,
    pools: PoolRegistry<BlikNativePool>,
    reaping: Cell<bool>,
    withdrawn: Cell<bool>,
}
impl BlikNativePoolCoordinator {
    pub fn new(native: &NativeBackendDevice) -> io::Result<Rc<Self>> {
        if !native.fd().session_active() || native.gbm.is_some() {
            return Err(invalid(
                "Blik native pool needs the active DRM owner without EGL/GBM rendering",
            ));
        }
        Self::from_seat(native.fd().clone(), native.importer.device_id())
    }

    fn from_seat(seat: SessionDrmFd, device_id: ScanoutDeviceId) -> io::Result<Rc<Self>> {
        let renderer = BlikOutputRenderer::new(seat.as_fd())?;
        // GBM is an allocation-only interface to the already authorized DRM
        // file. No EGL context, new open, device master or display session.
        let gbm = gbm::Device::new(seat.clone())?;
        Ok(Rc::new(Self {
            renderer: RefCell::new(renderer),
            gbm,
            seat,
            device_id,
            pools: PoolRegistry::default(),
            reaping: Cell::new(false),
            withdrawn: Cell::new(false),
        }))
    }

    fn live(&self) -> bool {
        !self.withdrawn.get()
            && self.seat.session_active()
            && self
                .renderer
                .try_borrow()
                .is_ok_and(|r| r.native_owner_live())
    }
    pub fn withdraw(&self) {
        self.withdrawn.set(true);
        if let Ok(renderer) = self.renderer.try_borrow() {
            renderer.withdraw_native_owner();
        }
        for pool in self.pools.snapshot() {
            pool.active.set(false);
        }
    }

    pub fn scene_recorder(&self) -> io::Result<BlikSceneRecorder> {
        if self.reaping.get() {
            return Err(unavailable("Blik reaper active"));
        }
        if !self.live() {
            return Err(retired());
        }
        Ok(self
            .renderer
            .try_borrow()
            .map_err(|_| unavailable("Blik owner busy"))?
            .scene_recorder())
    }

    /// Allocate an actual homogeneous bounded pool from the primary
    /// plane's explicit modifier candidates. Register native same-file
    /// GBM handles through the existing framebuffer importer. This is not
    /// an atomic TEST_ONLY or successful modeset.
    pub fn create_pool(
        self: &Rc<Self>,
        native: &NativeBackendDevice,
        config: &NativeOutputConfig,
        fourcc: u32,
        linear_only: bool,
        count: usize,
    ) -> io::Result<Rc<BlikNativePool>> {
        if !self.live()
            || native.fd().as_fd().as_raw_fd() != self.seat.as_fd().as_raw_fd()
            || native.importer.device_id() != self.device_id
            || !(2..=4).contains(&count)
        {
            return Err(invalid("Blik native pool owner or capacity mismatch"));
        }
        let plane = config
            .scanout
            .planes
            .iter()
            .find(|p| p.id == config.primary_plane_id)
            .ok_or_else(|| invalid("missing native primary plane"))?;
        if plane.plane_type != drm_ffi::DRM_PLANE_TYPE_PRIMARY
            || !plane.can_use_for_crtc(config.scanout.crtc_index)
            || plane.properties.id("IN_FENCE_FD") == 0
            || !DrmPlane::REQUIRED_PROPERTIES
                .iter()
                .all(|name| plane.properties.id(name) != 0)
        {
            return Err(invalid(
                "Blik requires explicit-fence primary plane on selected CRTC",
            ));
        }
        let (w, h) = config.mode.size();
        let size = Size::new(i32::from(w), i32::from(h));
        self.allocate_pool(
            &plane.formats,
            plane.id,
            size,
            fourcc,
            linear_only,
            count,
            |bo| {
                let Some(info) = native
                    .importer
                    .for_buffer(bo, GbmAllocationLayout::Explicit)
                else {
                    return Ok(None);
                };
                if bo
                    .framebuffer()
                    .is_none_or(|fb| fb.device_id() != self.device_id)
                {
                    return Err(invalid("foreign native framebuffer"));
                }
                Ok(Some(info))
            },
        )
    }

    /// Common allocator is private. The production caller above always
    /// uses the existing real native framebuffer importer; hardware tests
    /// may qualify allocation/graphics/ownership without accessing KMS.
    fn allocate_pool(
        self: &Rc<Self>,
        plane_formats: &DmaBufFormats,
        primary_plane: u32,
        size: Size,
        fourcc: u32,
        linear_only: bool,
        count: usize,
        mut register: impl FnMut(
            &mut gbm::BufferObject<DrmFramebuffer>,
        ) -> io::Result<Option<FramebufferInfo>>,
    ) -> io::Result<Rc<BlikNativePool>> {
        if !self.live() || size.is_empty() || !(2..=4).contains(&count) {
            return Err(invalid("Blik output pool extent/capacity"));
        }
        let renderer = self
            .renderer
            .try_borrow()
            .map_err(|_| unavailable("Blik owner busy"))?;
        let mut candidates = renderer
            .output_formats(plane_formats, size)?
            .remove(&fourcc)
            .ok_or_else(|| invalid("no common Blik/KMS output format"))?;
        if linear_only {
            candidates.retain(|&modifier| modifier == u64::from(Modifier::Linear));
        }
        let format = Fourcc::try_from(fourcc).map_err(|_| invalid("primary plane FourCC"))?;
        let allocate = |modifiers: &[u64]| {
            self.gbm
                .create_buffer_object_with_modifiers2::<DrmFramebuffer>(
                    size.width as u32,
                    size.height as u32,
                    format,
                    modifiers.iter().copied().map(Modifier::from),
                    gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING,
                )
        };
        // Like the existing Vulkan export pool, let the actual allocator
        // select a modifier from the complete explicit common list, not a
        // numeric sorting policy which often chooses LINEAR first.
        while !candidates.is_empty() {
            let Ok(first) = allocate(&candidates) else {
                break;
            };
            let modifier = u64::from(first.modifier());
            if !candidates.contains(&modifier) {
                return Err(invalid("GBM selected unapproved modifier"));
            }
            candidates.retain(|&candidate| candidate != modifier);
            let mut first = Some(first);
            let mut slots = Vec::with_capacity(count);
            for _ in 0..count {
                let mut bo = if let Some(first) = first.take() {
                    first
                } else {
                    let Ok(bo) = allocate(&[modifier]) else {
                        break;
                    };
                    bo
                };
                let Some(attrs) = bo.export_dma_buf() else {
                    break;
                };
                if attrs.size() != size || attrs.format() != fourcc || attrs.modifier() != modifier
                {
                    return Err(invalid("GBM returned unexpected primary layout"));
                }
                preflight_owned_reservation(&attrs).map_err(io::Error::other)?;
                let Some(info) = register(&mut bo)? else {
                    break;
                };
                if info.id == 0
                    || info.size != size
                    || info.format != fourcc
                    || info.modifier != modifier
                {
                    return Err(invalid(
                        "native framebuffer does not match exact allocated BO",
                    ));
                }
                // SAFETY: fresh private same-file GBM allocation, exact
                // host metadata. Native BO remains retained by the slot.
                let image = match unsafe { renderer.import_output(Rc::new(attrs), plane_formats) } {
                    Ok(image) => image,
                    Err(_) if renderer.native_owner_live() => break,
                    Err(error) => return Err(error),
                };
                slots.push(Rc::new(Slot {
                    _bo: bo,
                    info,
                    ledger: RefCell::default(),
                    binding: RefCell::new(Binding::Fresh(image)),
                    pending: RefCell::new(None),
                }));
            }
            if slots.len() == count {
                let pool = Rc::new(BlikNativePool {
                    owner: Rc::downgrade(self),
                    primary_plane,
                    active: Rc::new(Cell::new(true)),
                    slots,
                });
                self.pools.add(pool.clone());
                return Ok(pool);
            }
            // Partial allocations are private and unsubmitted, so may drop
            // before trying the next explicitly supported modifier.
        }
        Err(invalid("no homogeneous explicit Blik primary pool"))
    }

    /// Check every output's actual issuing fence on the one renderer,
    /// including retired heads. Never reuse a new slot from only raw fence
    /// readability; reaping also retires exact Blik sample receipts.
    pub fn reap_completed(&self) -> io::Result<usize> {
        if self.reaping.replace(true) {
            return Err(unavailable("Blik reaper already active"));
        }
        struct Guard<'a>(&'a Cell<bool>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _guard = Guard(&self.reaping);
        let result = (|| {
            let mut renderer = self
                .renderer
                .try_borrow_mut()
                .map_err(|_| unavailable("Blik owner busy"))?;
            let mut completed = 0;
            for pool in self.pools.snapshot() {
                for slot in &pool.slots {
                    completed += usize::from(slot.reap(&mut renderer)?);
                }
            }
            Ok(completed)
        })();
        if result
            .as_ref()
            .is_err_and(|e: &io::Error| e.kind() != io::ErrorKind::WouldBlock)
        {
            self.withdraw();
        }
        if result.is_ok() {
            self.pools
                .prune(|pool| !pool.active.get() && pool.gpu_idle());
        }
        result
    }

    pub fn readiness(&self) -> FrameReadiness {
        let mut readiness = FrameReadiness::default();
        if self.reaping.get() {
            readiness.needs_recheck = true;
            return readiness;
        }
        for pool in self.pools.snapshot() {
            for slot in &pool.slots {
                if let Some(pending) = slot.pending.borrow().as_ref() {
                    match pending.wake.status() {
                        FenceStatus::Pending => readiness.fences.push(pending.wake.duplicate()),
                        FenceStatus::Signaled => readiness.needs_recheck = true,
                        FenceStatus::Failed => readiness.needs_recheck = true,
                    }
                }
            }
        }
        readiness
    }
}
impl Drop for BlikNativePoolCoordinator {
    fn drop(&mut self) {
        // Stop admission. The core drains before its resources disappear;
        // unresolved host receipts quarantine rather than completing samples.
        self.withdraw();
        let _ = self.renderer.get_mut().drain();
        // Prefer actual receipt publication during teardown; no KMS display
        // claim is retired by this drain.
        let renderer = self.renderer.get_mut();
        for pool in self.pools.snapshot() {
            for slot in &pool.slots {
                let _ = slot.reap(renderer);
            }
        }
    }
}

enum Binding {
    Fresh(BlikOutputImage),
    Released(BlikReleasedOutput),
    Issued,
    Unavailable,
}
struct Pending {
    ticket: Ticket,
    draw: BlikOutputSubmission,
    wake: SyncFence,
}
struct Slot {
    // The actual BO, typed FB userdata, and imported image binding outlive
    // every independent display claim. Drop is not a KMS page-flip event.
    _bo: gbm::BufferObject<DrmFramebuffer>,
    info: FramebufferInfo,
    ledger: RefCell<Ledger>,
    binding: RefCell<Binding>,
    pending: RefCell<Option<Pending>>,
}
impl Slot {
    fn reap(&self, renderer: &mut BlikOutputRenderer) -> io::Result<bool> {
        let Some(mut draw) = self.pending.borrow_mut().take() else {
            return Ok(false);
        };
        let ticket = draw.ticket;
        if draw.wake.status() == FenceStatus::Failed {
            self.ledger.borrow_mut().quarantine(ticket);
            self.pending.replace(Some(draw));
            return Err(invalid("Blik output fence failed"));
        }
        let result = draw.draw.poll(renderer);
        match result {
            Ok(None) => {
                self.pending.replace(Some(draw));
                Ok(false)
            }
            Ok(Some(binding)) => {
                if !self.ledger.borrow_mut().gpu_completed(ticket) {
                    self.ledger.borrow_mut().quarantine(ticket);
                    return Err(invalid("Blik output ticket mismatched"));
                }
                *self.binding.borrow_mut() = Binding::Released(binding);
                Ok(true)
            }
            Err(error) => {
                self.ledger.borrow_mut().quarantine(ticket);
                self.pending.replace(Some(draw));
                Err(error)
            }
        }
    }
}

pub struct BlikNativePool {
    owner: std::rc::Weak<BlikNativePoolCoordinator>,
    primary_plane: u32,
    active: Rc<Cell<bool>>,
    slots: Vec<Rc<Slot>>,
}
impl BlikNativePool {
    pub fn retire(&self) {
        self.active.set(false);
    }
    fn gpu_idle(&self) -> bool {
        self.slots.iter().all(|slot| {
            matches!(
                slot.ledger.borrow().phase,
                Phase::Free(_) | Phase::InFlight { gpu_done: true, .. }
            ) && slot.pending.borrow().is_none()
        })
    }
    pub fn blocked_on_display(&self) -> bool {
        self.active.get()
            && self
                .slots
                .iter()
                .all(|s| s.pending.borrow().is_none() && s.ledger.borrow().display_blocking())
    }
    pub fn acquire(&self) -> io::Result<Option<BlikNativeRecordingSlot>> {
        let owner = self.owner.upgrade().ok_or_else(retired)?;
        if owner.reaping.get() {
            return Err(unavailable("Blik reaper active"));
        }
        if !self.active.get() || !owner.live() {
            return Err(retired());
        }
        owner.reap_completed()?;
        if !self.active.get() || !owner.live() {
            return Err(retired());
        }
        for slot in &self.slots {
            if let Some((ticket, _)) = slot.ledger.borrow_mut().reserve() {
                return Ok(Some(BlikNativeRecordingSlot {
                    owner: owner.clone(),
                    slot: slot.clone(),
                    ticket,
                    active: self.active.clone(),
                    primary_plane: self.primary_plane,
                    consumed: false,
                }));
            }
        }
        Ok(None)
    }
}

pub struct BlikNativeRecordingSlot {
    owner: Rc<BlikNativePoolCoordinator>,
    slot: Rc<Slot>,
    ticket: Ticket,
    active: Rc<Cell<bool>>,
    primary_plane: u32,
    consumed: bool,
}
impl Drop for BlikNativeRecordingSlot {
    fn drop(&mut self) {
        if !self.consumed {
            self.slot.ledger.borrow_mut().cancel_recording(self.ticket);
        }
    }
}

/// Exactly the same SubmittedFrame destruction/retirement boundary as the
/// legacy native output. Unknown committed-frame drop is quarantined by
/// SubmittedFrame itself, rather than releasing this display claim.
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
impl BlikNativeRecordingSlot {
    /// Draw an ordinary nonsecure candidate for the existing KMS planner.
    /// The exact GPU submission and display claim remain independent.
    /// This does not issue/accept an atomic commit or credit presentation.
    pub fn submit(mut self, frame: BlikRecordedFrame) -> io::Result<FrameFinish> {
        if !self.active.get() || !self.owner.live() {
            return Err(retired());
        }
        let mut renderer = self
            .owner
            .renderer
            .try_borrow_mut()
            .map_err(|_| unavailable("Blik renderer busy"))?;
        // The frame is exact-device, exact-extent; reject a stale or
        // foreign recording before moving any issued storage ownership.
        frame.validate_for(&renderer.texture_factory(), self.slot.info.size)?;
        if !self.slot.ledger.borrow_mut().start_issue(self.ticket) {
            return Err(invalid("Blik slot ticket"));
        }
        self.consumed = true;
        let image = std::mem::replace(&mut *self.slot.binding.borrow_mut(), Binding::Issued);
        // SAFETY: slot reservation proves fresh storage or both the previous
        // GPU fence AND independent SubmittedFrame display retirement.
        // The actual GBM backing remains retained by this slot. No external
        // native reader can still use a released display claim.
        let submission = match image {
            Binding::Fresh(image) => unsafe {
                image.submit_recorded(&mut renderer, frame, &SyncFence::default())
            },
            Binding::Released(image) => unsafe {
                image.submit_recorded(&mut renderer, frame, &SyncFence::default())
            },
            _ => Err(invalid("Blik slot missing retired binding")),
        };
        let mut submission = match submission {
            Ok(submission) => submission,
            Err(error) => {
                *self.slot.binding.borrow_mut() = Binding::Unavailable;
                self.slot.ledger.borrow_mut().quarantine(self.ticket);
                drop(renderer);
                self.owner.withdraw();
                return Err(error);
            }
        };
        let wake = match submission.export_for_consumer() {
            Ok(wake) if wake.status() != FenceStatus::Failed => wake,
            result => {
                // Keep actual accepted GPU receipt even if native export
                // failed. No display handoff or fresh slot is authorized.
                *self.slot.pending.borrow_mut() = Some(Pending {
                    ticket: self.ticket,
                    draw: submission,
                    wake: SyncFence::uncertain(),
                });
                self.slot.ledger.borrow_mut().quarantine(self.ticket);
                drop(renderer);
                self.owner.withdraw();
                return Err(result
                    .err()
                    .unwrap_or_else(|| invalid("Blik output sync export failed")));
            }
        };
        *self.slot.pending.borrow_mut() = Some(Pending {
            ticket: self.ticket,
            draw: submission,
            wake: wake.duplicate(),
        });
        if !self.slot.ledger.borrow_mut().issued(self.ticket) {
            self.slot.ledger.borrow_mut().quarantine(self.ticket);
            drop(renderer);
            self.owner.withdraw();
            return Err(invalid("Blik output issue ledger failed"));
        }
        drop(renderer);
        let info = self.slot.info;
        let primary = PlaneContent {
            plane_id: self.primary_plane,
            framebuffer_id: info.id,
            format: info.format,
            modifier: info.modifier,
            display_rect: Rect::from(info.size),
            source_rect: Rect::from(info.size),
            acquire_fence: Some(Rc::new(wake.duplicate())),
            ..Default::default()
        };
        Ok(FrameFinish {
            swapped: true,
            buffer: Some(CompositedBuffer {
                primary,
                storage: Box::new(DisplayClaim {
                    slot: self.slot.clone(),
                    ticket: self.ticket,
                }),
            }),
            completion: DrawCompletion {
                drawn_fence: wake,
                ..Default::default()
            },
        })
    }
}

/// Typed adapter for the existing SceneOutputDrawHost. Only ordinary
/// candidate rendering is admitted; full native startup and secure UI
/// remain intentionally gated pending scene/effect/producer parity.
pub struct BlikNativeCompositedTarget {
    pool: Rc<BlikNativePool>,
    recording: Option<BlikNativeRecordingSlot>,
    fatal: Option<String>,
}
impl BlikNativeCompositedTarget {
    pub fn new(pool: Rc<BlikNativePool>) -> Self {
        Self {
            pool,
            recording: None,
            fatal: None,
        }
    }
    fn terminal(&mut self, reason: impl Into<String>) {
        self.fatal.get_or_insert_with(|| reason.into());
        drop(self.recording.take());
        if let Some(owner) = self.pool.owner.upgrade() {
            owner.withdraw();
        }
    }
    fn rejected() -> FrameFinish {
        FrameFinish {
            swapped: false,
            buffer: None,
            completion: DrawCompletion::default(),
        }
    }
}
impl Drop for BlikNativeCompositedTarget {
    fn drop(&mut self) {
        self.pool.retire();
    }
}
impl CompositedTarget<BlikSceneRecorder> for BlikNativeCompositedTarget {
    fn begin(&mut self, renderer: &mut BlikSceneRecorder) -> bool {
        // The existing host may have cancelled the recording after a failed
        // prepare/direct route. Drop that exact unsubmitted slot before retry.
        drop(self.recording.take());
        if self.fatal.is_some() {
            return false;
        }
        if renderer.in_frame() {
            renderer.cancel_recording();
        }
        let slot = match self.pool.acquire() {
            Ok(Some(slot)) => slot,
            Ok(None) => return false,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
            Err(error) => {
                self.terminal(error.to_string());
                return false;
            }
        };
        let context = renderer.state().output_context().clone();
        if let Err(error) = renderer.begin_native(context) {
            drop(slot);
            self.terminal(error.to_string());
            return false;
        }
        self.recording = Some(slot);
        true
    }
    fn finish(&mut self, renderer: &mut BlikSceneRecorder) -> (bool, Option<CompositedBuffer>) {
        let finish = self.finish_with_completion(renderer);
        (finish.swapped, finish.buffer)
    }
    fn finish_with_completion(&mut self, renderer: &mut BlikSceneRecorder) -> FrameFinish {
        let Some(slot) = self.recording.take() else {
            renderer.cancel_recording();
            return Self::rejected();
        };
        if renderer.frame_failed() {
            let reason = renderer
                .frame_failure_reason()
                .unwrap_or("Blik native frame failed");
            renderer.cancel_recording();
            drop(slot);
            if !renderer.retryable_failure() {
                self.terminal(reason);
            }
            return Self::rejected();
        }
        let mut frame = match renderer.finish_recorded() {
            Ok(frame) => frame,
            Err(error) => {
                drop(slot);
                if !renderer.retryable_failure() {
                    self.terminal(error.to_string());
                }
                return Self::rejected();
            }
        };
        // Readiness failure BEFORE start_issue is a real cancellation, not
        // an uncertain GPU submission. Transfer the actual dependency to
        // the shared output scheduler; do not loop on a fabricated fence.
        if let Err(error) = frame.revalidate_samples() {
            let pending = frame.take_pending_samples();
            if error.kind() == io::ErrorKind::WouldBlock && !pending.is_empty() {
                renderer.add_pending_acquires(pending);
            } else {
                self.terminal(error.to_string());
            }
            drop(frame);
            drop(slot);
            return Self::rejected();
        }
        match slot.submit(frame) {
            Ok(finish) => finish,
            Err(error) => {
                self.terminal(error.to_string());
                Self::rejected()
            }
        }
    }
    fn finish_secure_with_completion(&mut self, renderer: &mut BlikSceneRecorder) -> FrameFinish {
        // Refuse secure candidate issuance until trusted complete auth
        // rendering and exact secure-fence proof are implemented. Do not
        // publish an ordinary frame as a secure cover or credentials.
        renderer.cancel_recording();
        self.terminal("Blik secure scanout not qualified");
        Self::rejected()
    }
    fn fatal_error(&self) -> Option<String> {
        self.fatal.clone().or_else(|| {
            let unavailable = match self.pool.owner.upgrade() {
                None => true,
                Some(owner) => {
                    owner.withdrawn.get()
                        || !owner.seat.session_active()
                        || owner
                            .renderer
                            .try_borrow()
                            .is_ok_and(|renderer| !renderer.native_owner_live())
                }
            };
            unavailable.then(|| "Blik native output owner withdrawn".into())
        })
    }
    fn readiness(&self) -> FrameReadiness {
        let mut readiness = self
            .pool
            .owner
            .upgrade()
            .map(|owner| owner.readiness())
            .unwrap_or_default();
        readiness.blocked_on_kms = self.pool.blocked_on_display();
        readiness
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::drm::{
            presentation_tracker::PresentationCommitState,
            submitted_frame::{OutputFrames, SubmittedFrame},
        },
        backend::session::session::{DeviceId, OpenedDevice, Session},
        render::{
            output_render_context::OutputRenderContext,
            presentation::PresentationSubmission,
            refresh_mode::RefreshMode,
            renderer::{Color, Renderer},
        },
    };
    use lawn_toolkit::base::signal::Signal;
    use std::{
        fs::OpenOptions,
        os::fd::{BorrowedFd, OwnedFd},
        path::Path,
    };

    /// Test-only provider for the explicitly supplied render node. It
    /// never touches libseat, primary DRM files or KMS operations.
    struct RenderNodeSeat(Signal<bool>);
    impl Session for RenderNodeSeat {
        fn seat_name(&self) -> String {
            "render-node-fixture".into()
        }
        fn is_active(&self) -> bool {
            true
        }
        fn open_device(&self, _: &Path) -> Option<OpenedDevice> {
            None
        }
        fn close_device(&self, _: DeviceId) {}
        fn open_device_owned(&self, path: &Path) -> Result<(DeviceId, OwnedFd), i32> {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map(|fd| (DeviceId(1), fd.into()))
                .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))
        }
        fn close_device_owned(&self, _: DeviceId, _: OwnedFd) {}
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, _: i32) {}
        fn active_changed(&self) -> &Signal<bool> {
            &self.0
        }
    }

    #[test]
    #[ignore = "real GBM render node, simulated KMS solely for ownership tests"]
    fn real_pool_render_and_simulated_existing_kms_retirement() {
        let node = std::env::var_os("BLIK_TEST_RENDER_NODE").expect("explicit render node");
        let seat = SessionDrmFd::open(Rc::new(RenderNodeSeat(Signal::default())), Path::new(&node))
            .unwrap();
        let device_id = ScanoutDeviceId::new();
        let owner = BlikNativePoolCoordinator::from_seat(seat, device_id).unwrap();
        let size = Size::new(128, 96);
        let formats = DmaBufFormats::from([(Fourcc::Argb8888 as u32, vec![0])]);
        let next_fb = Cell::new(100u32);
        // Actual GBM allocation/import and rendering. Simulate *only* the
        // FB registration return and matching KMS retirement events.
        // Never pass these fixture IDs to a native ioctl.
        let register = |bo: &mut gbm::BufferObject<DrmFramebuffer>| {
            let id = next_fb.get();
            next_fb.set(id + 1);
            Ok(Some(FramebufferInfo {
                id,
                size: RendererBo::size(bo),
                format: RendererBo::format(bo),
                modifier: bo.modifier().into(),
            }))
        };
        let pool = owner
            .allocate_pool(
                &formats,
                11,
                size,
                Fourcc::Argb8888 as u32,
                true,
                2,
                register,
            )
            .unwrap();
        let other = owner
            .allocate_pool(
                &formats,
                12,
                size,
                Fourcc::Argb8888 as u32,
                true,
                2,
                register,
            )
            .unwrap();
        let mut recorder = owner.scene_recorder().unwrap();
        let context = OutputRenderContext {
            output_id: "render-only-pool".into(),
            native_target_size: size,
            logical_viewport: Rect::from(size),
            native_content_rect: Rect::from(size),
            ..Default::default()
        };
        let record = |recorder: &mut BlikSceneRecorder, color: Color| {
            recorder.begin(context.clone()).unwrap();
            recorder.clear(color);
            recorder.finish_recorded().unwrap()
        };
        let red = Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let blue = Color {
            r: 0.,
            g: 0.,
            b: 1.,
            a: 1.,
        };
        let green = Color {
            r: 0.,
            g: 1.,
            b: 0.,
            a: 1.,
        };

        let wrong_size = Size::new(64, 48);
        let wrong = OutputRenderContext {
            logical_viewport: Rect::from(wrong_size),
            native_target_size: wrong_size,
            native_content_rect: Rect::from(wrong_size),
            ..context.clone()
        };
        recorder.begin(wrong).unwrap();
        recorder.clear(red);
        let wrong_frame = recorder.finish_recorded().unwrap();
        let wrong_slot = pool.acquire().unwrap().unwrap();
        let wrong_ledger = wrong_slot.slot.clone();
        assert!(wrong_slot.submit(wrong_frame).is_err());
        assert!(wrong_ledger.ledger.borrow().free());
        assert!(owner.live());

        let first = pool.acquire().unwrap().unwrap();
        let a = first.slot.clone();
        let finish = first.submit(record(&mut recorder, red)).unwrap();
        assert!(finish.swapped);
        let output = finish.buffer.unwrap();
        let frame1 = SubmittedFrame::accepted(
            1,
            vec![output.primary.clone()],
            PresentationSubmission::default(),
            Some(output.storage),
            false,
        );
        let mut frames = OutputFrames::for_route(device_id, 1);
        let presentation = || PresentationCommitState::new(RefreshMode::Fixed, 60., None);
        assert!(finish.completion.drawn_fence.wait(5000));
        frames.modeset_committed(frame1, presentation()); // simulated real event
        assert!(!a.ledger.borrow().free());

        // A real GPU completion alone can't release a displayed slot.
        owner.reap_completed().unwrap();
        assert!(a.pending.borrow().is_none());
        assert!(!a.ledger.borrow().free());
        let next = pool.acquire().unwrap().unwrap();
        let b = next.slot.clone();
        assert!(!Rc::ptr_eq(&a, &b));
        let finish = next.submit(record(&mut recorder, blue)).unwrap();
        let buf = finish.buffer.unwrap();
        let frame2 = SubmittedFrame::accepted(
            2,
            vec![buf.primary.clone()],
            PresentationSubmission::default(),
            Some(buf.storage),
            false,
        );
        frames.committed(frame2, SyncFence::default(), presentation());
        assert!(!frames.advance_scanout(999)); // stale simulated event
        assert!(!a.ledger.borrow().free());
        assert!(finish.completion.drawn_fence.wait(5000));
        assert!(frames.advance_scanout(2)); // matching simulated event
        assert!(a.ledger.borrow().free());
        assert!(!b.ledger.borrow().free());

        // Another head may issue before this head gets new repaint work.
        // Its acquisition reaps all real completed submissions, but doesn't
        // discard the previous head's live display ownership.
        let third = other.acquire().unwrap().unwrap();
        let c = third.slot.clone();
        assert!(b.pending.borrow().is_none());
        assert!(!b.ledger.borrow().free());
        let finish = third.submit(record(&mut recorder, green)).unwrap();
        assert!(finish.swapped);
        drop(finish.buffer); // rejected candidate, never displayed
        assert!(!c.ledger.borrow().free()); // GPU ticket not yet retired
        assert!(finish.completion.drawn_fence.wait(5000));
        owner.reap_completed().unwrap();
        assert!(c.ledger.borrow().free());

        frames.release_scanout_buffers(); // simulated confirmed dark/disable
        assert!(b.ledger.borrow().free());
        for (slot, pixel) in [
            (a, [0u8, 0, 255, 255]),
            (b, [255, 0, 0, 255]),
            (c, [0, 255, 0, 255]),
        ] {
            slot._bo
                .map(0, 0, 128, 96, |map| {
                    let stride = map.stride() as usize;
                    for y in 0..96usize {
                        for x in 0..128usize {
                            let offset = y * stride + x * 4;
                            assert_eq!(&map.buffer()[offset..offset + 4], &pixel);
                        }
                    }
                })
                .unwrap();
        }
        // Stale recording tickets do not issue after route retirement.
        let stale = pool.acquire().unwrap().unwrap();
        pool.retire();
        assert!(stale.submit(record(&mut recorder, red)).is_err());
        other.retire();
        owner.reap_completed().unwrap();
        assert!(owner.pools.snapshot().is_empty());
        println!(
            "real 4-BO GBM pool, 3 GPU frames, 36864 verified pixels; simulated KMS retire/reject/disable only"
        );

        // Exercise the actual NativeFrameRenderer/CompositedTarget entry
        // point used by SceneOutputDrawHost. The synthetic token is only
        // for this render-node qualification, not an accepted KMS commit.
        let typed_pool = owner
            .allocate_pool(
                &formats,
                13,
                size,
                Fourcc::Argb8888 as u32,
                true,
                2,
                register,
            )
            .unwrap();
        let mut typed_target = BlikNativeCompositedTarget::new(typed_pool.clone());
        recorder.set_output_context(OutputRenderContext {
            frame: 77,
            ..context.clone()
        });
        assert!(typed_target.begin(&mut recorder));
        recorder.state_mut().presentation_submission = Some(PresentationSubmission::default());
        // Mirror the existing binding's legitimate local->global token
        // refinement before actual scene painting.
        recorder.set_output_context(OutputRenderContext {
            frame: 5001,
            ..context.clone()
        });
        recorder.clear(red);
        let finish = typed_target.finish_with_completion(&mut recorder);
        assert!(finish.swapped && finish.buffer.is_some());
        assert!(
            recorder
                .state_mut()
                .presentation_submission
                .take()
                .is_some()
        );
        assert!(finish.completion.drawn_fence.wait(5000));
        owner.reap_completed().unwrap();
        drop(finish.buffer); // rejected ordinary candidate
        assert!(typed_pool.slots.iter().all(|s| s.ledger.borrow().free()));
        assert!(typed_target.fatal_error().is_none());

        // Once painting started, later token reattribution is never
        // admitted. Recording finishes with error and no native submit.
        recorder
            .begin_native(OutputRenderContext {
                frame: 79,
                ..context.clone()
            })
            .unwrap();
        recorder.clear(red);
        recorder.set_output_context(OutputRenderContext {
            frame: 8000,
            ..context.clone()
        });
        assert!(recorder.finish_recorded().is_err());

        // Secure path MUST reject before issuing a GPU frame, even if the
        // ordinary recording would otherwise have completed successfully.
        recorder.set_output_context(OutputRenderContext {
            frame: 78,
            ..context.clone()
        });
        assert!(typed_target.begin(&mut recorder));
        recorder.clear(blue);
        let denied = typed_target.finish_secure_with_completion(&mut recorder);
        assert!(!denied.swapped && denied.buffer.is_none());
        assert!(typed_target.fatal_error().is_some());
        assert!(typed_pool.slots.iter().all(|s| s.ledger.borrow().free()));
        assert!(!owner.live());
        println!(
            "typed NativeFrameRenderer + CompositedTarget real ordinary render, secure path rejected before GPU submit"
        );
    }
}
