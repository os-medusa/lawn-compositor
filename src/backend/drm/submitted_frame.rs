// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmOutput SubmittedFrame, QueuedFrame, retire,
//! releaseScanoutBuffers and finishFlip buffer ownership. Native renderer
//! targets and scheduler callbacks are integrated separately.
use super::{
    page_flip_events::PageFlipEvent, presentation_tracker::PresentationTracker,
    scanout_controller::PlaneContent,
};
use crate::render::{
    gpu_timer::GpuMark,
    presentation::{PresentationOutput, PresentationSubmission},
    sync_fence::SyncFence,
};
use std::rc::Rc;

/// The source's CompositedBuffer is owned until the frame is retired.
/// The real GBM/dumb implementation will supply this storage guard.
pub trait CompositedFrameStorage {}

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
}
impl SubmittedFrame {
    /// Construct only after a successful commit or when the drawn frame is
    /// accepted into the queued slot (the source acquires on both paths).
    pub fn accepted(
        frame: u64,
        planes: Vec<PlaneContent>,
        presentation: PresentationSubmission,
        composited: Option<Box<dyn CompositedFrameStorage>>,
        secure: bool,
    ) -> Self {
        for content in &planes {
            if let Some(buffer) = content.buffer.as_ref().and_then(|b| b.scanout_buffer()) {
                buffer.on_scanout_acquired();
            }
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
    fn take_drawn_time(&mut self) -> Option<i64> {
        let mark = std::mem::take(&mut self.drawn_mark);
        let timestamp = self.drawn_at.take();
        let done = mark
            .reached()
            .or(timestamp)
            .or_else(|| self.drawn_fence.signal_time_ns());
        drop(mark);
        self.drawn_fence.reset();
        done
    }
    fn release(&mut self, fence: &SyncFence) {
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
        self.release(&SyncFence::default());
    }
}

/// Holds the unique scanout/pending/queued frame owners. Do not release a
/// committed frame merely because its session becomes inactive; only a
/// corresponding completion, successful modeset/disable or destruction
/// can release it.
#[derive(Default)]
pub struct OutputFrames {
    scanout: Option<SubmittedFrame>,
    pending: Option<SubmittedFrame>,
    queued: Option<SubmittedFrame>,
    presentations: PresentationTracker,
    last_presented_secure: bool,
}
impl OutputFrames {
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
    pub fn committed(&mut self, mut frame: SubmittedFrame, release_fence: SyncFence) {
        self.presentations
            .submitted(frame.frame, frame.presentation.clone());
        frame.release_fence = release_fence;
        self.pending = Some(frame);
    }
    /// Blocking modeset already took effect. Preserve outstanding
    /// presentation tokens, but the previous buffer owners are no longer read.
    pub fn modeset_committed(&mut self, frame: SubmittedFrame) {
        self.presentations.discontinuity();
        self.presentations
            .submitted(frame.frame, frame.presentation.clone());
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
    pub(crate) fn adopt_configured_scanout(&mut self, frame: Option<SubmittedFrame>) {
        self.release_scanout_buffers();
        self.last_presented_secure = frame.as_ref().is_some_and(|frame| frame.secure);
        self.scanout = frame;
    }
    pub fn resumed_modeset(&mut self, frame: u64) -> bool {
        let Some(retained) = self
            .pending
            .as_ref()
            .filter(|p| !p.planes.is_empty())
            .or_else(|| self.scanout.as_ref().filter(|p| !p.planes.is_empty()))
        else {
            return false;
        };
        self.presentations.discontinuity();
        self.presentations
            .submitted(frame, retained.presentation.clone());
        if self.pending.as_ref().is_some_and(|p| !p.planes.is_empty()) {
            self.scanout = self.pending.take();
        }
        true
    }
    pub fn withdraw_secure(&mut self) {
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
        self.presentations.abandon_token(frame);
    }
    pub fn pending_drawn_time(&mut self, frame: u64) -> Option<i64> {
        self.pending
            .as_mut()
            .filter(|p| p.frame == frame)
            .and_then(SubmittedFrame::take_drawn_time)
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
        let pending = self.pending.take().expect("matching frame");
        let old = self.scanout.replace(pending);
        self.last_presented_secure = self.scanout.as_ref().unwrap().secure;
        if let Some(old) = old {
            old.retire(&self.scanout.as_ref().unwrap().release_fence);
        }
        true
    }
    pub fn complete_presentation(
        &mut self,
        frame: u64,
        event: PageFlipEvent,
        monotonic: bool,
        refresh_hz: f64,
        output: Option<&Rc<PresentationOutput>>,
    ) -> bool {
        self.presentations.complete(
            frame,
            event.seconds,
            event.microseconds,
            event.sequence,
            monotonic,
            refresh_hz,
            output,
        )
    }
    /// Called by the original per-flip callback (event token maps to frame).
    /// Other valid old tokens may finish presentation without releasing a
    /// newer pending/current frame. The outer output commits queued next.
    pub fn finish_flip(
        &mut self,
        frame: u64,
        event: PageFlipEvent,
        monotonic: bool,
        refresh_hz: f64,
        output: Option<&Rc<PresentationOutput>>,
    ) -> bool {
        if !self.complete_presentation(frame, event, monotonic, refresh_hz, output) {
            return false;
        }
        self.advance_scanout(frame);
        true
    }
    /// Call after successfully disabling/replacing the route; inactive VT
    /// and failed disable keep scanout/pending references.
    pub fn release_scanout_buffers(&mut self) {
        drop(self.queued.take());
        drop(self.pending.take());
        drop(self.scanout.take());
    }
    pub fn abandon_presentation(&mut self) {
        self.presentations.abandon();
    }
}
