// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Native Fast 0.1.24 raw TouchEvent adapter. The existing ShellTouch/Seat
//! owns hit testing and contact authority. This is only a per-platform-window
//! slot-to-TouchId/sample mapping, not a second touch or gesture owner.
use crate::{input::types::Timestamp, render::output_scheduler::monotonic_now};
use gpui::{Instant, Pixels, PlatformInput, Point, TouchEvent, TouchId, TouchPhase, point, px};
use lawn_toolkit::base::geometry::PointF;
use std::{collections::BTreeMap, time::Duration};

struct Contact {
    id: TouchId,
    position: Point<Pixels>,
    /// None for the whole lifetime if the first native sample was invalid.
    sample: Option<(Timestamp, Instant)>,
}
impl Contact {
    fn event(&self, phase: TouchPhase) -> PlatformInput {
        PlatformInput::Touch(TouchEvent {
            id: self.id,
            phase,
            position: self.position,
            predicted_position: None,
            force: None,
            timestamp: self.sample.map(|(_, instant)| instant),
        })
    }
    fn update_sample(&mut self, timestamp: Timestamp) {
        // Native GPUI's contract: stamped for the whole contact or not at
        // all. Clamp future samples to arrival and regressions to the most
        // recent sample. A later invalid time cannot mix timestamp modes.
        if let Some((previous_time, previous)) = self.sample
            && let Some((native_time, sample)) = sample_time(timestamp)
            && native_time > previous_time
        {
            self.sample = Some((native_time, sample.max(previous)));
        }
    }
}
fn position(local: PointF) -> Option<Point<Pixels>> {
    let x = local.x as f32;
    let y = local.y as f32;
    (x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}
fn sample_time(timestamp: Timestamp) -> Option<(Timestamp, Instant)> {
    if timestamp < 0 {
        return None;
    }
    let arrival = Instant::now();
    let native_now = monotonic_now();
    // libinput samples use CLOCK_MONOTONIC nanoseconds; Instant's origin is
    // deliberately opaque. Convert by age as GPUI TouchEvent specifies.
    // Keep the clamped native sample too: even if the two clock reads are
    // descheduled, a raw timestamp regression cannot appear as fresh input.
    let native_time = timestamp.min(native_now);
    let age = native_now.saturating_sub(native_time) as u64;
    arrival
        .checked_sub(Duration::from_nanos(age))
        .map(|instant| (native_time, instant))
}

/// Store with the actual native GPUI PlatformWindow for its entire life.
/// Cancel does not reset the ID sequence: a libinput slot may be reused,
/// whereas GPUI explicitly forbids reusing TouchId for a later lifetime.
#[derive(Default)]
pub struct GpuiTouchInput {
    next_id: u64,
    contacts: BTreeMap<i32, Contact>,
}
impl GpuiTouchInput {
    pub fn down(
        &mut self,
        timestamp: Timestamp,
        slot: i32,
        local: PointF,
    ) -> Option<PlatformInput> {
        if self.contacts.contains_key(&slot) {
            return None;
        }
        let position = position(local)?;
        let id = self.next_id.checked_add(1)?;
        self.next_id = id;
        let contact = Contact {
            id: TouchId(id),
            position,
            sample: sample_time(timestamp),
        };
        let input = contact.event(TouchPhase::Started);
        self.contacts.insert(slot, contact);
        Some(input)
    }
    pub fn motion(
        &mut self,
        timestamp: Timestamp,
        slot: i32,
        local: PointF,
    ) -> Option<PlatformInput> {
        let contact = self.contacts.get_mut(&slot)?;
        contact.position = position(local)?;
        contact.update_sample(timestamp);
        Some(contact.event(TouchPhase::Moved))
    }
    pub fn up(&mut self, timestamp: Timestamp, slot: i32) -> Option<PlatformInput> {
        let mut contact = self.contacts.remove(&slot)?;
        contact.update_sample(timestamp);
        Some(contact.event(TouchPhase::Ended))
    }
    /// Source ShellTouch cancellation has no new hardware sample. Cancel
    /// exactly the remaining contacts using their last real position/time,
    /// never synthesize Up/Mouse events or new sample data.
    pub fn cancel(&mut self) -> Vec<PlatformInput> {
        std::mem::take(&mut self.contacts)
            .into_values()
            .map(|contact| contact.event(TouchPhase::Cancelled))
            .collect()
    }
}
