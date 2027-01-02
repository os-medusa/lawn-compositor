//! Original DrmOutput SubmittedFrame, QueuedFrame, retire,
//! releaseScanoutBuffers and finishFlip buffer ownership. Native renderer
//! targets and scheduler callbacks are integrated separately.
use super::{
    frame_plan::PresentRoute,
    presentation_tracker::{PresentationCommitState, PresentationTimestamp, PresentationTracker},
    scanout_controller::PlaneContent,
};
use crate::render::{
    gpu_timer::GpuMark,
    output_scheduler::{DrawObservation, DrawRoute, DrawTimeSource},
    presentation::PresentationSubmission,
    scanout::ScanoutDeviceId,
    sync_fence::SyncFence,
};
use std::cell::RefCell;

/// The source's CompositedBuffer is owned until the frame is retired.
/// The real GBM/dumb implementation will supply this storage guard.
pub trait CompositedFrameStorage {}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RouteKey(ScanoutDeviceId, u32);

/// An unacknowledged KMS reader must keep its actual storage alive even when
/// an output owner is destroyed. This is a last-resort quarantine, not a
/// successful retirement. A later confirmed dark state of the same DRM
/// importer/CRTC can reclaim it; otherwise it is held until thread teardown.
struct QuarantinedRead {
    route: Option<RouteKey>,
    planes: Vec<PlaneContent>,
    composited: Option<Box<dyn CompositedFrameStorage>>,
}
impl QuarantinedRead {
    fn release(&mut self, fence: &SyncFence) {
        let planes = std::mem::take(&mut self.planes);
        for content in &planes {
            if let Some(buffer) = content.buffer.as_ref().and_then(|b| b.scanout_buffer()) {
                buffer.on_scanout_released(fence.duplicate());
            }
        }
        drop(self.composited.take());
        drop(planes);
    }
    fn retire(mut self) {
        self.release(&SyncFence::default());
    }
}
impl Drop for QuarantinedRead {
    fn drop(&mut self) {
        // At compositor-thread teardown, no GPU storage is reused by it.
        // Client release points still must not manufacture successful proof.
        self.release(&SyncFence::uncertain());
    }
}
thread_local! {
    static UNKNOWN_KMS_READS: RefCell<Vec<QuarantinedRead>> = const { RefCell::new(Vec::new()) };
}
fn quarantine(read: QuarantinedRead) {
    let mut pending = Some(read);
    let _ = UNKNOWN_KMS_READS.try_with(|reads| {
        if let Ok(mut reads) = reads.try_borrow_mut() {
            reads.push(pending.take().expect("one quarantine owner"));
        }
    });
    if let Some(read) = pending {
        // Reentrant/TLS teardown cannot prove native retirement. Retain
        // ownership rather than returning a possibly displayed GBM BO.
        std::mem::forget(read);
    }
}
fn retire_quarantined(route: Option<RouteKey>) {
    let Some(route) = route else {
        return;
    };
    let retired = UNKNOWN_KMS_READS
        .try_with(|reads| {
            let Ok(mut reads) = reads.try_borrow_mut() else {
                return Vec::new();
            };
            let mut retired = Vec::new();
            let mut index = 0;
            while index < reads.len() {
                if reads[index].route == Some(route) {
                    retired.push(reads.swap_remove(index));
                } else {
                    index += 1;
                }
            }
            retired
        })
        .unwrap_or_default();
    // Release outside TLS borrow; client/frame destruction can re-enter.
    for read in retired {
        read.retire();
    }
}

pub struct SubmittedFrame {
    pub frame: u64,
    planes: Vec<PlaneContent>,
    presentation: PresentationSubmission,
    composited: Option<Box<dyn CompositedFrameStorage>>,
    release_fence: SyncFence,
    drawn_at: Option<i64>,
    drawn_mark: GpuMark,
    drawn_fence: SyncFence,
    pub secure: bool,
    committed: bool,
    route: Option<RouteKey>,
}
impl SubmittedFrame {
    /// Construct only after a successful commit or when the drawn frame is
    /// accepted into the queued slot (the source acquires on both paths).
    pub fn accepted(
        frame: u64,
        mut planes: Vec<PlaneContent>,
        presentation: PresentationSubmission,
        composited: Option<Box<dyn CompositedFrameStorage>>,
        secure: bool,
    ) -> Self {
        for content in &mut planes {
            if let Some(buffer) = content.buffer.as_ref().and_then(|b| b.scanout_buffer()) {
                // No gap if the surface detached while validation or submission
                // callbacks ran. Actual scanout now owns its own claim.
                buffer.on_scanout_acquired();
            }
            let prepared = content.reservation.take();
            // Legacy presentation reservations are dropped as before. A
            // native client plane carries its *existing* arbiter claim alone
            // across queue/commit/display/quarantine, without a claim gap.
            content.reservation = prepared.as_ref().and_then(|r| r.accepted_receipt());
        }
        Self {
            frame,
            planes,
            presentation,
            composited,
            release_fence: SyncFence::default(),
            drawn_at: None,
            drawn_mark: GpuMark::default(),
            drawn_fence: SyncFence::default(),
            secure,
            committed: false,
            route: None,
        }
    }
    pub fn planes(&self) -> &[PlaneContent] {
        &self.planes
    }
    pub fn presentation(&self) -> &PresentationSubmission {
        &self.presentation
    }
    pub fn set_drawn(&mut self, drawn_at: Option<i64>, drawn_fence: SyncFence) {
        self.drawn_at = drawn_at;
        self.drawn_fence = drawn_fence;
    }
    pub fn set_drawn_mark(&mut self, mark: GpuMark) {
        self.drawn_mark = mark;
    }
    fn take_draw_observation(&mut self) -> Option<DrawObservation> {
        let mark = std::mem::take(&mut self.drawn_mark);
        let timestamp = self.drawn_at.take();
        let evidence = mark
            .reached()
            .map(|done| (done, DrawTimeSource::GpuMark))
            .or(timestamp.map(|done| (done, DrawTimeSource::RendererTimestamp)))
            .or_else(|| {
                self.drawn_fence
                    .signal_time_ns()
                    .map(|done| (done, DrawTimeSource::FenceSignal))
            });
        drop(mark);
        self.drawn_fence.reset();
        let (done, source) = evidence?;
        let route = PresentRoute::from_prepared_planes(&self.planes).map(|route| match route {
            PresentRoute::Composited => DrawRoute::Composited,
            PresentRoute::CompositedWithOverlays { .. } => DrawRoute::Hybrid,
            PresentRoute::DirectScanout { .. } => DrawRoute::Direct,
        });
        Some(DrawObservation {
            done,
            source,
            route,
        })
    }
    fn release(&mut self, fence: &SyncFence) {
        self.committed = false;
        let planes = std::mem::take(&mut self.planes);
        for content in &planes {
            if let Some(buffer) = content.buffer.as_ref().and_then(|b| b.scanout_buffer()) {
                buffer.on_scanout_released(fence.duplicate());
            }
        }
        // Same order as the source: release client storage, then the
        // composited buffer, then the rest of the frame state.
        drop(self.composited.take());
        drop(planes);
    }
    fn retire(mut self, fence: &SyncFence) {
        self.release(fence);
    }
}
impl Drop for SubmittedFrame {
    fn drop(&mut self) {
        if self.committed {
            // Drop is not a KMS retirement event. Do not decrement the
            // client reader or unlock a native front BO without proof.
            if !self.planes.is_empty() || self.composited.is_some() {
                eprintln!("KMS scanout retirement unproven; retaining storage in quarantine");
                quarantine(QuarantinedRead {
                    route: self.route,
                    planes: std::mem::take(&mut self.planes),
                    composited: self.composited.take(),
                });
            }
        } else {
            // Queue/draw reservations that never reached KMS may retire.
            self.release(&SyncFence::default());
        }
    }
}

/// Holds the unique scanout/pending/queued frame owners. Do not release a
/// committed frame merely because its session becomes inactive; only a
/// corresponding completion or successful modeset/disable can release it.
/// Destruction without that evidence quarantines committed storage.
#[derive(Default)]
pub struct OutputFrames {
    scanout: Option<SubmittedFrame>,
    pending: Option<SubmittedFrame>,
    queued: Option<SubmittedFrame>,
    presentations: PresentationTracker,
    last_presented_secure: bool,
    observed_current: Option<u64>,
    route: Option<RouteKey>,
}
impl OutputFrames {
    pub(crate) fn for_route(device: ScanoutDeviceId, crtc: u32) -> Self {
        Self {
            route: Some(RouteKey(device, crtc)),
            ..Default::default()
        }
    }
    fn mark_committed(&self, frame: &mut SubmittedFrame) {
        frame.committed = true;
        frame.route = self.route;
    }
    /// An old client buffer must never remain on a route while its owner
    /// is retired, including a prepared queued frame.
    pub fn shows_client_buffer(&self) -> bool {
        [&self.scanout, &self.pending, &self.queued]
            .into_iter()
            .flatten()
            .any(|frame| frame.planes.iter().any(PlaneContent::is_direct_scanout))
    }
    pub fn scanout_frame(&self) -> Option<u64> {
        self.scanout.as_ref().map(|f| f.frame)
    }
    pub fn pending_frame(&self) -> Option<u64> {
        self.pending.as_ref().map(|f| f.frame)
    }
    pub fn queued_frame(&self) -> Option<u64> {
        self.queued.as_ref().map(|f| f.frame)
    }
    pub fn last_presented_secure(&self) -> bool {
        self.last_presented_secure
    }
    /// Replace a queued frame; return the discarded frame ID for the output
    /// scheduler/callbacks. Unsubmitted presentation feedback is not
    /// registered with the presentation tracker.
    pub fn queue(&mut self, frame: SubmittedFrame) -> Option<u64> {
        let old = self.queued.replace(frame);
        old.map(|old| old.frame)
    }
    pub fn take_queued(&mut self) -> Option<SubmittedFrame> {
        self.queued.take()
    }
    pub fn discard_queued(&mut self) -> Option<u64> {
        self.queued.take().map(|frame| frame.frame)
    }
    /// After a successful nonblocking commit (including commitQueued).
    pub fn committed(
        &mut self,
        mut frame: SubmittedFrame,
        release_fence: SyncFence,
        presentation: PresentationCommitState,
    ) {
        self.mark_committed(&mut frame);
        self.presentations
            .submitted(frame.frame, frame.presentation.clone(), presentation);
        frame.release_fence = release_fence;
        self.pending = Some(frame);
    }
    /// Blocking modeset already took effect. Preserve outstanding
    /// presentation tokens, but the previous buffer owners are no longer read.
    pub fn modeset_committed(
        &mut self,
        mut frame: SubmittedFrame,
        presentation: PresentationCommitState,
    ) {
        self.mark_committed(&mut frame);
        self.presentations.discontinuity();
        self.presentations
            .submitted(frame.frame, frame.presentation.clone(), presentation);
        self.release_scanout_buffers();
        self.last_presented_secure = frame.secure;
        self.scanout = Some(frame);
    }
    /// The source uses only an already scanned-out composited primary as the
    /// stand-in for overlay validation of this new frame.
    pub fn scanout_composited_primary(&self) -> Option<&PlaneContent> {
        self.scanout
            .as_ref()?
            .planes
            .first()
            .filter(|plane| !plane.is_direct_scanout())
    }
    pub fn retained_secure_configuration(&self) -> bool {
        self.pending
            .as_ref()
            .filter(|p| !p.planes.is_empty())
            .or_else(|| self.scanout.as_ref())
            .is_some_and(|frame| {
                frame.secure && frame.planes.len() == 1 && !frame.planes[0].is_direct_scanout()
            })
    }
    pub(super) fn observed_current_planes(&self) -> Option<&[PlaneContent]> {
        let current = self.scanout.as_ref()?;
        (self.observed_current == Some(current.frame)
            && self.pending.is_none()
            && self.queued.is_none()
            && !current.secure)
            .then(|| current.planes())
    }
    pub fn retained_planes(&self) -> Option<&[PlaneContent]> {
        self.pending
            .as_ref()
            .filter(|p| !p.planes.is_empty())
            .or_else(|| self.scanout.as_ref().filter(|p| !p.planes.is_empty()))
            .map(SubmittedFrame::planes)
    }
    /// Resume uses a blocking modeset of the retained newest buffer, without
    /// acquiring client storage a second time.
    /// Source tokenless blocking configuration replaces the scanout owner
    /// without inventing a page-flip presentation record.
    pub(crate) fn adopt_configured_scanout(&mut self, mut frame: Option<SubmittedFrame>) {
        if let Some(frame) = frame.as_mut() {
            self.mark_committed(frame);
        }
        self.release_scanout_buffers();
        self.last_presented_secure = frame.as_ref().is_some_and(|frame| frame.secure);
        self.scanout = frame;
    }
    pub fn resumed_modeset(&mut self, frame: u64, presentation: PresentationCommitState) -> bool {
        let Some(retained) = self
            .pending
            .as_ref()
            .filter(|p| !p.planes.is_empty())
            .or_else(|| self.scanout.as_ref().filter(|p| !p.planes.is_empty()))
        else {
            return false;
        };
        self.observed_current = None;
        self.presentations.discontinuity();
        self.presentations
            .submitted(frame, retained.presentation.clone(), presentation);
        if self.pending.as_ref().is_some_and(|p| !p.planes.is_empty()) {
            if let Some(old) = self.scanout.take() {
                old.retire(&SyncFence::default());
            }
            self.scanout = self.pending.take();
        }
        true
    }
    pub fn withdraw_secure(&mut self) {
        self.observed_current = None;
        self.last_presented_secure = false;
        // Source invalidates every storage slot, not merely the current
        // presentation flag. A late flip from the previous secure phase
        // must not acknowledge the next lock/unlock transition.
        for frame in [&mut self.scanout, &mut self.pending, &mut self.queued]
            .into_iter()
            .flatten()
        {
            frame.secure = false;
        }
    }
    pub fn abandon_frame(&mut self, frame: u64) {
        self.observed_current = None;
        self.presentations.abandon_token(frame);
    }
    pub fn pending_drawn_time(&mut self, frame: u64) -> Option<i64> {
        self.pending_draw_observation(frame)
            .map(|sample| sample.done)
    }
    pub fn pending_draw_observation(&mut self, frame: u64) -> Option<DrawObservation> {
        self.pending
            .as_mut()
            .filter(|p| p.frame == frame)
            .and_then(SubmittedFrame::take_draw_observation)
    }
    /// The actual output can use the same buffer advancement for a confirmed
    /// event or the source's explicit lost-flip timeout path.
    pub fn advance_scanout(&mut self, frame: u64) -> bool {
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| p.frame == frame && !p.planes.is_empty())
        {
            return false;
        }
        self.observed_current = None;
        let pending = self.pending.take().expect("matching frame");
        let old = self.scanout.replace(pending);
        self.last_presented_secure = self.scanout.as_ref().unwrap().secure;
        if let Some(old) = old {
            old.retire(&self.scanout.as_ref().unwrap().release_fence);
        }
        true
    }
    /// A normal matching KMS event, not a timeout or blocking recovery.
    pub(super) fn advance_observed_scanout(&mut self, frame: u64) -> bool {
        if !self.advance_scanout(frame) {
            return false;
        }
        self.observed_current = Some(frame);
        true
    }
    pub fn complete_presentation(
        &mut self,
        frame: u64,
        stamp: Option<PresentationTimestamp>,
        sequence: u32,
        unsynced: bool,
    ) -> bool {
        self.presentations
            .complete(frame, stamp, sequence, unsynced)
    }
    /// Called by the original per-flip callback (event token maps to frame).
    /// Other valid old tokens may finish presentation without releasing a
    /// newer pending/current frame. The outer output commits queued next.
    pub fn finish_flip(
        &mut self,
        frame: u64,
        stamp: Option<PresentationTimestamp>,
        sequence: u32,
        unsynced: bool,
    ) -> bool {
        if !self.complete_presentation(frame, stamp, sequence, unsynced) {
            return false;
        }
        self.advance_observed_scanout(frame);
        true
    }
    /// Call after successfully disabling/replacing the route; inactive VT
    /// and failed disable keep scanout/pending references.
    pub fn release_scanout_buffers(&mut self) {
        self.observed_current = None;
        drop(self.queued.take());
        if let Some(frame) = self.pending.take() {
            frame.retire(&SyncFence::default());
        }
        if let Some(frame) = self.scanout.take() {
            frame.retire(&SyncFence::default());
        }
    }
    /// A different controller can reuse a CRTC with different plane
    /// assignments. Its mere successful modeset/flip does not certify all
    /// orphaned planes. Only confirmed CRTC disable/removal drains the
    /// cross-owner quarantine on that physical route.
    pub(crate) fn confirm_route_dark(&mut self) {
        self.observed_current = None;
        retire_quarantined(self.route);
    }
    pub fn abandon_presentation(&mut self) {
        self.observed_current = None;
        self.presentations.abandon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    fn fixed_presentation() -> PresentationCommitState {
        PresentationCommitState::new(crate::render::refresh_mode::RefreshMode::Fixed, 60., None)
    }

    struct Storage(Rc<Cell<u32>>);
    impl CompositedFrameStorage for Storage {}
    impl Drop for Storage {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn damage_base_is_only_the_observed_current_normal_frame() {
        let mut frames = OutputFrames::for_route(ScanoutDeviceId::new(), 7);
        let frame = |id| {
            SubmittedFrame::accepted(
                id,
                vec![PlaneContent {
                    plane_id: 1,
                    framebuffer_id: id as u32,
                    ..Default::default()
                }],
                PresentationSubmission::default(),
                None,
                false,
            )
        };
        frames.modeset_committed(frame(1), fixed_presentation());
        assert!(frames.observed_current_planes().is_none());
        frames.committed(frame(2), SyncFence::default(), fixed_presentation());
        assert!(frames.advance_scanout(2)); // lost-flip recovery, not observed
        assert!(frames.observed_current_planes().is_none());
        frames.committed(frame(3), SyncFence::default(), fixed_presentation());
        assert!(frames.observed_current_planes().is_none());
        assert!(!frames.advance_observed_scanout(2));
        assert!(frames.advance_observed_scanout(3));
        assert_eq!(
            frames.observed_current_planes().unwrap()[0].framebuffer_id,
            3
        );
        frames.queue(frame(4));
        assert!(frames.observed_current_planes().is_none());
        frames.discard_queued();
        assert!(frames.observed_current_planes().is_some());
        frames.withdraw_secure();
        assert!(frames.observed_current_planes().is_none());
        frames.release_scanout_buffers();
    }

    #[test]
    fn dropped_committed_storage_recovers_only_on_exact_confirmed_dark_route() {
        let device = ScanoutDeviceId::new();
        let drops = Rc::new(Cell::new(0));
        let frame = |id, counter: &Rc<Cell<u32>>| {
            SubmittedFrame::accepted(
                id,
                vec![PlaneContent::default()],
                PresentationSubmission::default(),
                Some(Box::new(Storage(counter.clone()))),
                false,
            )
        };
        {
            let mut current = OutputFrames::for_route(device, 7);
            current.modeset_committed(frame(1, &drops), fixed_presentation());
            current.committed(frame(2, &drops), SyncFence::default(), fixed_presentation());
            current.queue(frame(3, &drops));
        }
        // Only the never-submitted queue is known idle.
        assert_eq!(drops.get(), 1);
        let mut unrelated = OutputFrames::for_route(device, 8);
        unrelated.confirm_route_dark();
        assert_eq!(drops.get(), 1);
        let mut replacement = OutputFrames::for_route(device, 7);
        replacement.modeset_committed(frame(4, &drops), fixed_presentation());
        // The new controller may have adopted a different plane assignment.
        assert_eq!(drops.get(), 1);
        replacement.release_scanout_buffers();
        assert_eq!(drops.get(), 2);
        replacement.confirm_route_dark();
        assert_eq!(drops.get(), 4);
    }

    #[cfg(feature = "vulkan")]
    mod foreign_storage_tests {
        use super::*;
        use crate::{
            backend::drm::scanout_controller::PlaneReservation,
            render::foreign_storage::{ForeignPlaneRoute, ForeignStorageClaims, ForeignStorageKey},
        };
        use std::os::fd::{AsFd, OwnedFd};

        fn storage_keys() -> ([OwnedFd; 4], [ForeignStorageKey; 4]) {
            // Live kernel identity receipts, not native DMA-BUF admission.
            // Keep all descriptors alive through every modeled KMS owner.
            let fds = std::array::from_fn(|_| {
                rustix::fs::memfd_create("native-plane", rustix::fs::MemfdFlags::CLOEXEC).unwrap()
            });
            let keys = std::array::from_fn(|i| ForeignStorageKey::from_fd(fds[i].as_fd()).unwrap());
            (fds, keys)
        }
        fn frame(
            number: u64,
            owner: &Rc<ForeignStorageClaims>,
            key: ForeignStorageKey,
            route: ForeignPlaneRoute,
        ) -> SubmittedFrame {
            let claim = owner.acquire_plane(key, route).unwrap();
            let plane = PlaneContent {
                reservation: Some(PlaneReservation::test_foreign_receipt(claim)),
                ..Default::default()
            };
            let accepted = SubmittedFrame::accepted(
                number,
                vec![plane],
                PresentationSubmission::default(),
                None,
                false,
            );
            // The real Accepted path strips provisional presentation state,
            // but retains the same native claim for actual KMS storage.
            assert!(accepted.planes()[0].prepared_presentation().is_none());
            assert!(accepted.planes()[0].reservation.is_some());
            assert!(owner.acquire(key).is_err());
            accepted
        }

        #[test]
        fn native_foreign_plane_receipts_follow_queue_and_matching_replacement() {
            let (_fds, keys) = storage_keys();
            let owner = Rc::new(ForeignStorageClaims::default());
            let device = ScanoutDeviceId::new();
            let route = ForeignPlaneRoute::new(device, 7);
            let mut ledger = OutputFrames::for_route(device, 7);
            ledger.modeset_committed(frame(1, &owner, keys[0], route), fixed_presentation());
            // Same displayed A cannot be sampled to compose its own
            // replacement. Do not make this a new retry/timeout path yet.
            assert!(owner.acquire(keys[0]).is_err());
            assert!(owner.acquire_plane(keys[0], route).is_err());
            assert!(owner.acquire(keys[1]).is_ok());
            ledger.committed(
                frame(2, &owner, keys[1], route),
                SyncFence::default(),
                fixed_presentation(),
            );
            ledger.queue(frame(3, &owner, keys[2], route));
            assert!(owner.acquire(keys[2]).is_err());
            assert_eq!(ledger.queue(frame(4, &owner, keys[3], route)), Some(3));
            assert!(owner.acquire(keys[2]).is_ok());
            assert!(owner.acquire(keys[3]).is_err());
            assert_eq!(ledger.discard_queued(), Some(4));
            assert!(owner.acquire(keys[3]).is_ok());
            assert!(!ledger.advance_scanout(99));
            assert!(owner.acquire(keys[0]).is_err());
            assert!(owner.acquire(keys[1]).is_err());
            assert!(ledger.advance_scanout(2)); // matching replacement proof
            assert!(owner.acquire(keys[0]).is_ok());
            assert!(owner.acquire(keys[1]).is_err()); // new current is still read
            ledger.release_scanout_buffers(); // separately confirmed retirement
            assert!(owner.acquire(keys[1]).is_ok());
        }

        #[test]
        fn unknown_native_foreign_plane_receipts_require_exact_confirmed_dark_route() {
            let (_fds, keys) = storage_keys();
            let owner = Rc::new(ForeignStorageClaims::default());
            let device = ScanoutDeviceId::new();
            let route = ForeignPlaneRoute::new(device, 7);
            {
                let mut ledger = OutputFrames::for_route(device, 7);
                ledger.modeset_committed(frame(1, &owner, keys[0], route), fixed_presentation());
                ledger.committed(
                    frame(2, &owner, keys[1], route),
                    SyncFence::default(),
                    fixed_presentation(),
                );
                ledger.queue(frame(3, &owner, keys[2], route));
            }
            // Drop of uncommitted queue is proof only that it never issued.
            assert!(owner.acquire(keys[2]).is_ok());
            assert!(owner.acquire(keys[0]).is_err());
            assert!(owner.acquire(keys[1]).is_err());
            OutputFrames::for_route(device, 8).confirm_route_dark();
            OutputFrames::for_route(ScanoutDeviceId::new(), 7).confirm_route_dark();
            assert!(owner.acquire(keys[0]).is_err());
            assert!(owner.acquire(keys[1]).is_err());
            let mut replacement = OutputFrames::for_route(device, 7);
            replacement.modeset_committed(frame(4, &owner, keys[3], route), fixed_presentation());
            // An unrelated replacement may not have removed all orphaned
            // old planes. Do not release their claims on adoption alone.
            assert!(owner.acquire(keys[0]).is_err());
            assert!(owner.acquire(keys[1]).is_err());
            replacement.release_scanout_buffers();
            assert!(owner.acquire(keys[3]).is_ok());
            replacement.confirm_route_dark();
            assert!(owner.acquire(keys[0]).is_ok());
            assert!(owner.acquire(keys[1]).is_ok());
        }
    }
}
