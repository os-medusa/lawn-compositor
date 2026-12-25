// SPDX-License-Identifier: BSD-3-Clause
//! Layer-shell's logical geometry and configure state, independent of Wayland
//! resources and rendering. Protocol state is snapshotted at commit request.
use super::types::ScreenEdge;
use lawn_toolkit::base::geometry::{Rect, Size};
use std::collections::VecDeque;

pub const TOP: u32 = 1;
pub const BOTTOM: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
const ALL: u32 = TOP | BOTTOM | LEFT | RIGHT;
const LIMIT: usize = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LayerBand {
    Background,
    Bottom,
    #[default]
    Top,
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Margins {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerSpec {
    pub width: u32,
    pub height: u32,
    pub anchors: u32,
    pub margin: Margins,
    pub zone: i32,
    pub exclusive_keyboard: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateError {
    InvalidAnchor,
    InvalidSize,
    InvalidState,
    InvalidSerial,
}
impl LayerSpec {
    pub fn validate(self) -> Result<(), StateError> {
        if self.anchors & !ALL != 0 {
            return Err(StateError::InvalidAnchor);
        }
        if self.width > i32::MAX as u32
            || self.height > i32::MAX as u32
            || (self.width == 0 && self.anchors & (LEFT | RIGHT) != LEFT | RIGHT)
            || (self.height == 0 && self.anchors & (TOP | BOTTOM) != TOP | BOTTOM)
        {
            return Err(StateError::InvalidSize);
        }
        if self.zone < -1 {
            return Err(StateError::InvalidState);
        }
        Ok(())
    }
    pub fn exclusive_edge(self) -> Option<ScreenEdge> {
        if self.zone <= 0 {
            return None;
        }
        match self.anchors {
            TOP | 13 => Some(ScreenEdge::Top),
            BOTTOM | 14 => Some(ScreenEdge::Bottom),
            LEFT | 7 => Some(ScreenEdge::Left),
            RIGHT | 11 => Some(ScreenEdge::Right),
            _ => None,
        }
    }
    fn margin_for(self, edge: ScreenEdge) -> i32 {
        match edge {
            ScreenEdge::Top => self.margin.top,
            ScreenEdge::Bottom => self.margin.bottom,
            ScreenEdge::Left => self.margin.left,
            ScreenEdge::Right => self.margin.right,
        }
    }
    pub fn reservation(self) -> Option<(ScreenEdge, i32)> {
        let edge = self.exclusive_edge()?;
        Some((edge, self.zone.saturating_add(self.margin_for(edge)).max(0)))
    }
    fn axis(
        self,
        start: i32,
        length: i32,
        wanted: u32,
        actual: Option<i32>,
        low: u32,
        high: u32,
        lo_margin: i32,
        hi_margin: i32,
    ) -> (i32, i32, i32) {
        let from_low = self.anchors & low != 0;
        let from_high = self.anchors & high != 0;
        let begin = i64::from(start);
        let end = begin + i64::from(length.max(1));
        let lo = begin + if from_low { i64::from(lo_margin) } else { 0 };
        let hi = end - if from_high { i64::from(hi_margin) } else { 0 };
        let available = (hi - lo).clamp(1, i64::from(length.max(1)));
        let hint = if wanted == 0 {
            available
        } else {
            i64::from(wanted).min(available)
        };
        // The client can choose a smaller size. Clamp arithmetic independently
        // of signed margins and never overflow global logical coordinates.
        let actual = i64::from(actual.unwrap_or(hint as i32).max(1)).min(i64::from(length.max(1)));
        let position = match (from_low, from_high) {
            (true, false) => lo,
            (false, true) => hi - actual,
            _ => lo + (hi - lo - actual) / 2,
        }
        .clamp(begin, end - actual);
        (
            position.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            actual as i32,
            hint as i32,
        )
    }
    pub fn arrange(self, area: Rect, content: Option<Size>) -> (Rect, Size) {
        if area.is_empty() {
            return (Rect::default(), Size::default());
        }
        let (x, w, hint_w) = self.axis(
            area.x(),
            area.width(),
            self.width,
            content.map(|c| c.width),
            LEFT,
            RIGHT,
            self.margin.left,
            self.margin.right,
        );
        let (y, h, hint_h) = self.axis(
            area.y(),
            area.height(),
            self.height,
            content.map(|c| c.height),
            TOP,
            BOTTOM,
            self.margin.top,
            self.margin.bottom,
        );
        (Rect::new(x, y, w, h), Size::new(hint_w, hint_h))
    }
}

/// Reserve without allowing hostile cumulative zones to invalidate the entire
/// work area. The returned amount is the amount actually consumed.
pub fn reserve(area: Rect, edge: ScreenEdge, requested: i32) -> (Rect, i32) {
    if area.is_empty() {
        return (area, 0);
    }
    let limit = match edge {
        ScreenEdge::Top | ScreenEdge::Bottom => area.height(),
        ScreenEdge::Left | ScreenEdge::Right => area.width(),
    }
    .saturating_sub(1);
    let n = requested.clamp(0, limit.max(0));
    let applied = match edge {
        ScreenEdge::Top => area.adjusted(0, n, 0, 0),
        ScreenEdge::Bottom => area.adjusted(0, 0, 0, -n),
        ScreenEdge::Left => area.adjusted(n, 0, 0, 0),
        ScreenEdge::Right => area.adjusted(0, 0, -n, 0),
    };
    (applied, n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commit {
    pub spec: LayerSpec,
    pub mapped: bool,
    pub reset: bool,
    pub generation: u64,
}

/// Tracks requested state, not presentation state (a prior buffer may await
/// its acquire fence). The caller snapshots Commit for the actual surface.
#[derive(Default)]
pub struct Handshake {
    pub pending: LayerSpec,
    sent: VecDeque<u32>,
    configured: bool,
    acknowledged: bool,
    requested_mapped: bool,
    last_hint: Option<Size>,
    generation: u64,
}
impl Handshake {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn configured(&self) -> bool {
        self.configured
    }
    pub fn needs_configure(&self, hint: Size) -> bool {
        !hint.is_empty() && self.last_hint != Some(hint) && self.sent.len() < LIMIT
    }
    pub fn sent_configure(&mut self, serial: u32, hint: Size) {
        self.configured = true;
        self.last_hint = Some(hint);
        self.sent.push_back(serial);
    }
    pub fn ack(&mut self, serial: u32) -> Result<(), StateError> {
        let idx = self
            .sent
            .iter()
            .position(|s| *s == serial)
            .ok_or(StateError::InvalidSerial)?;
        self.sent.drain(..=idx);
        self.acknowledged = true;
        Ok(())
    }
    pub fn snapshot(&mut self, attachment: Option<bool>) -> Result<Commit, StateError> {
        if attachment == Some(false) && self.requested_mapped {
            let generation = self
                .generation
                .checked_add(1)
                .expect("layer generation exhausted");
            *self = Self {
                generation,
                ..Self::default()
            };
            return Ok(Commit {
                spec: LayerSpec::default(),
                mapped: false,
                reset: true,
                generation,
            });
        }
        self.pending.validate()?;
        if attachment == Some(true) {
            if !self.configured || !self.acknowledged {
                return Err(StateError::InvalidState);
            }
            self.requested_mapped = true;
        }
        Ok(Commit {
            spec: self.pending,
            mapped: self.requested_mapped,
            reset: false,
            generation: self.generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn panel() -> LayerSpec {
        LayerSpec {
            width: 0,
            height: 32,
            anchors: TOP | LEFT | RIGHT,
            zone: 32,
            ..Default::default()
        }
    }
    #[test]
    fn panel_stretches_on_named_output_and_centers_smaller_content() {
        let p = panel();
        assert!(p.validate().is_ok());
        let area = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(
            p.arrange(area, None),
            (Rect::new(-1920, 0, 1920, 32), Size::new(1920, 32))
        );
        assert_eq!(
            p.arrange(area, Some(Size::new(1000, 32))).0,
            Rect::new(-1460, 0, 1000, 32)
        );
        assert_eq!(p.reservation(), Some((ScreenEdge::Top, 32)));
    }
    #[test]
    fn margins_and_positive_zone_only_on_an_unambiguous_edge() {
        let mut p = panel();
        p.margin = Margins {
            top: 5,
            left: 10,
            right: 20,
            bottom: i32::MAX,
        };
        assert_eq!(
            p.arrange(Rect::new(100, 50, 1000, 600), None).0,
            Rect::new(110, 55, 970, 32)
        );
        assert_eq!(p.reservation(), Some((ScreenEdge::Top, 37)));
        p.anchors = TOP | LEFT;
        p.width = 100;
        assert!(p.validate().is_ok());
        assert_eq!(p.reservation(), None);
        p.width = 0;
        assert_eq!(p.validate(), Err(StateError::InvalidSize));
    }
    #[test]
    fn stacked_reservations_saturate_and_never_resurrect_full_area() {
        let (a, n) = reserve(Rect::new(0, 0, 500, 70), ScreenEdge::Top, 32);
        assert_eq!(n, 32);
        let (b, n) = reserve(a, ScreenEdge::Top, i32::MAX);
        assert_eq!(n, 37);
        assert_eq!(b, Rect::new(0, 69, 500, 1));
    }
    #[test]
    fn configure_ack_commit_remap_and_stale_ack() {
        let mut h = Handshake {
            pending: panel(),
            ..Default::default()
        };
        assert_eq!(h.snapshot(Some(true)), Err(StateError::InvalidState));
        assert!(!h.snapshot(None).unwrap().mapped);
        h.sent_configure(4, Size::new(1000, 32));
        assert_eq!(h.snapshot(Some(true)), Err(StateError::InvalidState));
        assert_eq!(h.ack(3), Err(StateError::InvalidSerial));
        h.ack(4).unwrap();
        assert!(h.snapshot(Some(true)).unwrap().mapped);
        h.pending.height = 40;
        let update = h.snapshot(None).unwrap();
        assert!(update.mapped);
        assert_eq!(update.spec.height, 40);
        assert!(h.snapshot(Some(false)).unwrap().reset);
        assert!(!h.configured());
        assert_eq!(h.ack(4), Err(StateError::InvalidSerial));
    }
}
