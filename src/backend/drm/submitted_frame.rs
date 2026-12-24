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
            secure,
        }
    }
    pub fn planes(&self) -> &[PlaneContent] {
        &self.planes
    }
    pub fn presentation(&self) -> &PresentationSubmission {
        &self.presentation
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
        if !self.presentations.complete(
            frame,
            event.seconds,
            event.microseconds,
            event.sequence,
            monotonic,
            refresh_hz,
            output,
        ) {
            return false;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.frame == frame && !pending.planes.is_empty())
        {
            let pending = self.pending.take().expect("matching frame");
            let old = self.scanout.replace(pending);
            self.last_presented_secure = self.scanout.as_ref().unwrap().secure;
            // It is the NEW frame's commit fence that stopped reads from the
            // PREVIOUS frame, not the previous commit's out-fence.
            if let Some(old) = old {
                old.retire(&self.scanout.as_ref().unwrap().release_fence);
            }
        }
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
