// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Shared native scanout-storage claims. Exact queue and independent display
//! retirement are separate; no renderer, framebuffer or KMS operations here.
//! Extracted unchanged from the existing experimental Vulkan scanout owner.
use crate::render::foreign_storage::ImageOrigin;

/// The actual output-local scene generation stored in a slot after a
/// positively accepted GPU command. This is NOT a reusable-content claim:
/// the slot's existing GPU and display ledger must also retire the exact
/// issuing ticket before the content stamp can be consulted again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ContentStamp {
    pub(super) epoch: u64,
    pub(super) serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Ticket(u64);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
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
pub(super) struct Ledger {
    pub(super) phase: Phase,
    next: u64,
    pub(super) content: Option<ContentStamp>,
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
    pub(super) fn reserve(&mut self) -> Option<(Ticket, ImageOrigin)> {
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
    pub(super) fn cancel_recording(&mut self, ticket: Ticket) {
        if let Phase::Recording {
            ticket: current,
            origin,
        } = self.phase
            && current == ticket
        {
            self.phase = Phase::Free(origin);
        }
    }
    pub(super) fn start_issue(&mut self, ticket: Ticket) -> bool {
        if matches!(self.phase, Phase::Recording { ticket: current, .. } if current == ticket) {
            self.phase = Phase::Issuing(ticket);
            true
        } else {
            false
        }
    }
    pub(super) fn issued(&mut self, ticket: Ticket) -> bool {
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
    pub(super) fn gpu_completed(&mut self, ticket: Ticket) -> bool {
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
    pub(super) fn release_display(&mut self, ticket: Ticket) {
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
    pub(super) fn gpu_done(&self, ticket: Ticket) -> bool {
        matches!(self.phase, Phase::InFlight { ticket: current, gpu_done: true, .. } if current == ticket)
    }
    pub(super) fn can_handoff(&self, ticket: Ticket) -> bool {
        matches!(self.phase, Phase::InFlight { ticket: current, display_claim: true, .. } if current == ticket)
    }
    pub(super) fn free(&self) -> bool {
        matches!(self.phase, Phase::Free(_))
    }
    pub(super) fn display_blocking(&self) -> bool {
        matches!(
            self.phase,
            Phase::InFlight {
                gpu_done: true,
                display_claim: true,
                ..
            }
        )
    }
    pub(super) fn quarantine(&mut self, ticket: Ticket) {
        if matches!(self.phase, Phase::Issuing(current) | Phase::InFlight { ticket: current, .. } if current == ticket)
        {
            self.phase = Phase::Quarantined;
        }
    }
}
