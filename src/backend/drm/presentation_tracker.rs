// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/page_flip_request.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use crate::render::presentation::{
    PresentationOutput, PresentationResult, PresentationSequence, PresentationSubmission,
    refresh_interval,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

#[derive(Default)]
struct SequenceEpoch {
    counter: PresentationSequence,
    previous: Option<Rc<RefCell<SequenceEpoch>>>,
}

impl SequenceEpoch {
    fn extend(&mut self, value: u32) -> Option<u64> {
        if let Some(previous) = self.previous.take() {
            self.counter = previous.borrow().counter.clone();
            self.counter.reset();
        }
        self.counter.extend(value)
    }
}

struct Pending {
    submission: PresentationSubmission,
    sequence: Rc<RefCell<SequenceEpoch>>,
}

/// DRM completion bookkeeping. The actual page flip event source owns this.
#[derive(Default)]
pub struct PresentationTracker {
    sequence: Rc<RefCell<SequenceEpoch>>,
    pending: BTreeMap<u64, Pending>,
}

impl PresentationTracker {
    pub fn submitted(&mut self, token: u64, submission: PresentationSubmission) {
        let sequence = self.sequence.clone();
        self.pending.entry(token).or_insert(Pending {
            submission,
            sequence,
        });
    }

    pub fn discontinuity(&mut self) {
        self.sequence = Rc::new(RefCell::new(SequenceEpoch {
            previous: Some(self.sequence.clone()),
            ..SequenceEpoch::default()
        }));
    }

    pub fn complete(
        &mut self,
        token: u64,
        seconds: u32,
        microseconds: u32,
        sequence: u32,
        monotonic: bool,
        refresh_hz: f64,
        output: Option<&Rc<PresentationOutput>>,
    ) -> bool {
        let Some(mut entry) = self.pending.remove(&token) else {
            return false;
        };
        let result = PresentationResult {
            presented: monotonic && microseconds < 1_000_000,
            seconds: seconds.into(),
            nanoseconds: if microseconds < 1_000_000 {
                microseconds * 1000
            } else {
                0
            },
            sequence: entry
                .sequence
                .borrow_mut()
                .extend(sequence)
                .unwrap_or(sequence.into()),
            refresh: refresh_interval(refresh_hz),
            flags: PresentationResult::VSYNC
                | PresentationResult::HW_CLOCK
                | PresentationResult::HW_COMPLETION,
            output: output.cloned(),
        };
        entry.submission.complete(result);
        true
    }

    pub fn abandon(&mut self) {
        for (_, mut entry) in std::mem::take(&mut self.pending) {
            entry.submission.complete(PresentationResult::default());
        }
    }

    pub fn abandon_token(&mut self, token: u64) {
        if let Some(mut entry) = self.pending.remove(&token) {
            entry.submission.complete(PresentationResult::default());
        }
    }
}

impl Drop for PresentationTracker {
    fn drop(&mut self) {
        self.abandon();
    }
}
