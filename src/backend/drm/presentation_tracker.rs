// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/page_flip_request.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use crate::render::{
    presentation::{
        PresentationOutput, PresentationResult, PresentationSequence, PresentationSubmission,
        refresh_interval,
    },
    refresh_mode::RefreshMode,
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
    state: PresentationCommitState,
}

/// Metadata of the accepted KMS transaction, not the output's next desired
/// configuration. Keep it with the matching presentation token, including
/// across modesets and model replacement before a delayed flip arrives.
pub struct PresentationCommitState {
    mode: Option<RefreshMode>,
    nominal_hz: f64,
    output: Option<Rc<PresentationOutput>>,
}

impl PresentationCommitState {
    pub fn new(mode: RefreshMode, nominal_hz: f64, output: Option<Rc<PresentationOutput>>) -> Self {
        Self::from_accepted(Some(mode), nominal_hz, output)
    }

    /// An acknowledged frame can still lack a provable refresh mode when
    /// the advertised native control is malformed or cannot be queried.
    pub fn from_accepted(
        mode: Option<RefreshMode>,
        nominal_hz: f64,
        output: Option<Rc<PresentationOutput>>,
    ) -> Self {
        Self {
            mode,
            nominal_hz,
            output,
        }
    }

    fn refresh(&self, unsynced: bool) -> u32 {
        match self.mode {
            // wp_presentation version 1 requires refresh=0 for a variable
            // output, irrespective of the nominal wl_output mode.
            // Unknown mode is not evidence of either fixed or variable
            // cadence; version 1 also permits zero when prediction is unproved.
            Some(RefreshMode::Variable) | None => 0,
            // Retain the source's 60Hz pacing fallback when actual clock
            // observations establish unsynced presentation. It is not a
            // configuration change or evidence of variable refresh.
            Some(RefreshMode::Fixed) => {
                refresh_interval(if unsynced { 60. } else { self.nominal_hz })
            }
        }
    }
}

/// DRM completion bookkeeping. The actual page flip event source owns this.
#[derive(Default)]
pub struct PresentationTracker {
    sequence: Rc<RefCell<SequenceEpoch>>,
    pending: BTreeMap<u64, Pending>,
}

impl PresentationTracker {
    pub fn submitted(
        &mut self,
        token: u64,
        submission: PresentationSubmission,
        state: PresentationCommitState,
    ) {
        let sequence = self.sequence.clone();
        self.pending.entry(token).or_insert(Pending {
            submission,
            sequence,
            state,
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
        unsynced: bool,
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
            refresh: entry.state.refresh(unsynced),
            flags: PresentationResult::VSYNC
                | PresentationResult::HW_CLOCK
                | PresentationResult::HW_COMPLETION,
            output: entry.state.output,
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
