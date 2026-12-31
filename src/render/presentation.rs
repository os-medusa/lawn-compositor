// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ui/gfx/presentation_feedback.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use std::{cell::RefCell, rc::Rc};

#[derive(Debug, Default)]
pub struct PresentationOutput {}

#[derive(Clone, Debug, Default)]
pub struct PresentationResult {
    pub presented: bool,
    pub seconds: u64,
    pub nanoseconds: u32,
    pub sequence: u64,
    pub refresh: u32,
    pub flags: u32,
    pub output: Option<Rc<PresentationOutput>>,
}

impl PresentationResult {
    pub const VSYNC: u32 = 1;
    pub const HW_CLOCK: u32 = 2;
    pub const HW_COMPLETION: u32 = 4;
    pub const ZERO_COPY: u32 = 8;

    pub fn valid(&self) -> bool {
        self.presented && self.nanoseconds < 1_000_000_000
    }

    pub fn frame_time_ms(&self) -> u32 {
        (self.seconds as u32)
            .wrapping_mul(1000)
            .wrapping_add(self.nanoseconds / 1_000_000)
    }
}

pub fn refresh_interval(hz: f64) -> u32 {
    if !hz.is_finite() || hz <= 0. {
        return 0;
    }
    let ns = (1e9 / hz).round();
    if ns >= 1. && ns <= f64::from(u32::MAX) {
        ns as u32
    } else {
        0
    }
}

/// A known modeset starts a new counter epoch; never manufacture a wrap on reset.
#[derive(Clone, Default)]
pub struct PresentationSequence {
    last: Option<u32>,
    extended: u64,
    discontinuity: bool,
}

impl PresentationSequence {
    pub fn extend(&mut self, value: u32) -> Option<u64> {
        let Some(last) = self.last else {
            self.last = Some(value);
            self.extended = value.into();
            return Some(self.extended);
        };
        let delta = value.wrapping_sub(last);
        if self.discontinuity {
            self.discontinuity = false;
            self.extended =
                self.extended
                    .wrapping_add(if delta < 0x8000_0000 { delta.into() } else { 1 });
            self.last = Some(value);
            return Some(self.extended);
        }
        if delta >= 0x8000_0000 {
            let backward = last.wrapping_sub(value);
            return self.extended.checked_sub(backward.into());
        }
        self.extended = self.extended.wrapping_add(delta.into());
        self.last = Some(value);
        Some(self.extended)
    }

    pub fn reset(&mut self) {
        self.discontinuity = self.last.is_some();
    }
}

pub type PresentationCallback = Box<dyn FnOnce(&PresentationResult)>;

/// The last abandoned owner discards it; completion never releases storage.
#[derive(Default)]
pub struct PresentationContent {
    callbacks: RefCell<Vec<PresentationCallback>>,
}

impl PresentationContent {
    pub fn add(&self, callback: impl FnOnce(&PresentationResult) + 'static) {
        self.callbacks.borrow_mut().push(Box::new(callback));
    }

    pub fn is_pending(&self) -> bool {
        !self.callbacks.borrow().is_empty()
    }

    pub fn complete(&self, result: &PresentationResult) {
        let callbacks = std::mem::take(&mut *self.callbacks.borrow_mut());
        for callback in callbacks {
            callback(result);
        }
    }
}

impl Drop for PresentationContent {
    fn drop(&mut self) {
        self.complete(&PresentationResult::default());
    }
}

#[derive(Clone)]
struct PresentationParticipant {
    content: Rc<PresentationContent>,
    zero_copy: bool,
}

#[derive(Clone, Default)]
pub struct PresentationSubmission {
    participants: Vec<PresentationParticipant>,
}

impl PresentationSubmission {
    pub(crate) fn is_empty(&self) -> bool {
        self.participants.is_empty()
    }

    pub fn add(&mut self, content: Option<&Rc<PresentationContent>>, zero_copy: bool) {
        let Some(content) = content else {
            return;
        };
        for participant in &mut self.participants {
            if Rc::ptr_eq(&participant.content, content) {
                participant.zero_copy &= zero_copy;
                return;
            }
        }
        self.participants.push(PresentationParticipant {
            content: content.clone(),
            zero_copy,
        });
    }

    pub fn complete(&mut self, mut result: PresentationResult) {
        for participant in std::mem::take(&mut self.participants) {
            result.flags &= !PresentationResult::ZERO_COPY;
            if participant.zero_copy && result.valid() {
                result.flags |= PresentationResult::ZERO_COPY;
            }
            participant.content.complete(&result);
        }
    }

    pub fn remove(&mut self, content: &Rc<PresentationContent>) {
        self.participants
            .retain(|p| !Rc::ptr_eq(&p.content, content));
    }

    pub fn contains(&self, content: Option<&Rc<PresentationContent>>) -> bool {
        content.is_some_and(|content| {
            self.participants
                .iter()
                .any(|p| Rc::ptr_eq(&p.content, content))
        })
    }
}
