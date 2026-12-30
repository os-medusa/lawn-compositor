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

/// A measured CLOCK_MONOTONIC page-flip time, never a submit or dispatch time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationTimestamp(i64);

impl PresentationTimestamp {
    pub fn from_drm(
        seconds: u32,
        microseconds: u32,
        issued_at: i64,
        observed_at: i64,
        previous: Option<Self>,
    ) -> Option<Self> {
        let ns = i64::from(seconds) * 1_000_000_000 + i64::from(microseconds) * 1_000;
        // DRM truncates the hardware time to microseconds.
        let earliest = issued_at.saturating_sub(issued_at.rem_euclid(1_000));
        (microseconds < 1_000_000
            && issued_at <= observed_at
            && ns > 0
            && ns >= earliest
            && ns <= observed_at
            && previous.is_none_or(|last| ns > last.0))
        .then_some(Self(ns))
    }

    pub fn nanos(self) -> i64 {
        self.0
    }
}

// Kept only by the tracker and submissions that still need this epoch.
// Some is an observed clock, possibly reanchored from a retired predecessor.
type Epoch = Rc<RefCell<Option<PresentationSequence>>>;

struct Pending {
    submission: PresentationSubmission,
    sequence: Epoch,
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
pub struct PresentationTracker {
    // Oldest first. Every non-current slot has at least one outstanding token.
    epochs: Vec<Epoch>,
    pending: BTreeMap<u64, Pending>,
}

impl Default for PresentationTracker {
    fn default() -> Self {
        Self {
            epochs: vec![Epoch::default()],
            pending: BTreeMap::new(),
        }
    }
}

impl PresentationTracker {
    pub fn submitted(
        &mut self,
        token: u64,
        submission: PresentationSubmission,
        state: PresentationCommitState,
    ) {
        let sequence = self.epochs.last().unwrap().clone();
        self.pending.entry(token).or_insert(Pending {
            submission,
            sequence,
            state,
        });
    }

    pub fn discontinuity(&mut self) {
        let current = self.epochs.last().unwrap();
        if Rc::strong_count(current) == 1 {
            if let Some(counter) = &mut *current.borrow_mut() {
                counter.reset();
            }
        } else {
            self.epochs.push(Epoch::default());
        }
    }

    fn epoch_index(&self, epoch: &Epoch) -> usize {
        self.epochs
            .iter()
            .rposition(|e| Rc::ptr_eq(e, epoch))
            .unwrap()
    }

    fn extend(&self, index: usize, value: u32) -> Option<u64> {
        let mut slot = self.epochs[index].borrow_mut();
        let counter = slot.get_or_insert_with(|| {
            let mut anchor = self.epochs[..index]
                .iter()
                .rev()
                .find_map(|epoch| epoch.borrow().clone())
                .unwrap_or_default();
            anchor.reset();
            anchor
        });
        counter.extend(value)
    }

    // Called while the completing/abandoned token still holds one reference.
    // A retired epoch donates its clock only to an unsampled successor:
    // never change an epoch which already established its own counter.
    fn retire(&mut self, index: usize) {
        if index + 1 == self.epochs.len() || Rc::strong_count(&self.epochs[index]) != 2 {
            return;
        }
        let retired = self.epochs.remove(index);
        let mut next = self.epochs[index].borrow_mut();
        if next.is_none() {
            *next = retired.borrow_mut().take().map(|mut counter| {
                counter.reset();
                counter
            });
        }
    }

    pub fn complete(
        &mut self,
        token: u64,
        stamp: Option<PresentationTimestamp>,
        sequence: u32,
        unsynced: bool,
    ) -> bool {
        let Some(mut entry) = self.pending.remove(&token) else {
            return false;
        };
        let index = self.epoch_index(&entry.sequence);
        let result = if let Some(stamp) = stamp {
            let ns = stamp.nanos() as u64;
            PresentationResult {
                presented: true,
                seconds: ns / 1_000_000_000,
                nanoseconds: (ns % 1_000_000_000) as u32,
                sequence: self.extend(index, sequence).unwrap_or(sequence.into()),
                refresh: entry.state.refresh(unsynced),
                flags: PresentationResult::HW_CLOCK
                    | PresentationResult::HW_COMPLETION
                    | if unsynced {
                        0
                    } else {
                        PresentationResult::VSYNC
                    },
                output: entry.state.output,
            }
        } else {
            PresentationResult::default()
        };
        self.retire(index);
        entry.submission.complete(result);
        true
    }

    pub fn abandon(&mut self) {
        for (_, mut entry) in std::mem::take(&mut self.pending) {
            self.retire(self.epoch_index(&entry.sequence));
            entry.submission.complete(PresentationResult::default());
        }
    }

    pub fn abandon_token(&mut self, token: u64) {
        if let Some(mut entry) = self.pending.remove(&token) {
            self.retire(self.epoch_index(&entry.sequence));
            entry.submission.complete(PresentationResult::default());
        }
    }
}

impl Drop for PresentationTracker {
    fn drop(&mut self) {
        self.abandon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_clock_is_causal_to_the_native_commit_at_microsecond_precision() {
        let stamp =
            |us, issued, now, last| PresentationTimestamp::from_drm(0, us, issued, now, last);
        let first = stamp(1, 1_999, 2_000, None).unwrap();
        assert_eq!(first.nanos(), 1_000);
        assert!(stamp(0, 0, 2_000, None).is_none());
        assert!(stamp(1, 2_000, 3_000, None).is_none());
        assert!(stamp(3, 1_000, 2_999, None).is_none());
        assert!(stamp(1, 1_999, 1_001, None).is_none());
        assert!(stamp(1_000_000, 0, i64::MAX, None).is_none());
        assert!(stamp(1, 1_000, 3_000, Some(first)).is_none());
        assert!(stamp(2, 1_000, 2_000, Some(first)).is_some());
    }

    #[test]
    fn unmeasured_receipt_settles_feedback_once_without_hardware_credit() {
        use crate::render::presentation::PresentationContent;
        let content = Rc::new(PresentationContent::default());
        let observed = Rc::new(RefCell::new(Vec::new()));
        content.add({
            let observed = observed.clone();
            move |r| {
                observed
                    .borrow_mut()
                    .push((r.presented, r.flags, r.output.is_some()))
            }
        });
        let mut tracker = PresentationTracker::default();
        let mut submission = PresentationSubmission::default();
        submission.add(Some(&content), true);
        tracker.submitted(
            7,
            submission,
            PresentationCommitState::new(RefreshMode::Fixed, 60., Some(Rc::default())),
        );
        assert!(tracker.complete(7, None, 12, false));
        let later = PresentationTimestamp::from_drm(0, 2, 1000, 2000, None);
        assert!(!tracker.complete(7, later, 12, false));
        assert_eq!(&*observed.borrow(), &[(false, 0, false)]);
    }

    #[test]
    fn epoch_storage_tracks_live_submissions_not_reset_history() {
        let mut tracker = PresentationTracker::default();
        let submit = |tracker: &mut PresentationTracker, token| {
            tracker.submitted(
                token,
                PresentationSubmission::default(),
                PresentationCommitState::from_accepted(None, 60., None),
            );
        };
        submit(&mut tracker, 0);
        tracker.discontinuity();
        // Keep the original epoch live while intermediate epochs churn.
        for token in 1..=512 {
            submit(&mut tracker, token);
            tracker.discontinuity();
            tracker.abandon_token(token);
            assert_eq!(tracker.epochs.len(), 2);
        }
        tracker.abandon();
        assert_eq!(tracker.epochs.len(), 1);
    }
}
