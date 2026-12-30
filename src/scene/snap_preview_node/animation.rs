// SPDX-License-Identifier: BSD-3-Clause

use crate::scene::motion::{ACCEL_20_DECEL_100, Tween};

const START_SCALE: f64 = 0.75;
pub(super) const SIZE_DURATION_MS: f64 = 150.;
pub(super) const OPACITY_DURATION_MS: f64 = 50.;

#[derive(Clone, Copy, Debug)]
pub(super) enum Entrance {
    Pending,
    Started { size: Tween, opacity: Tween },
}

pub(super) struct Properties {
    pub scale: f64,
    pub opacity: f32,
    pub needs_redraw: bool,
}

impl Entrance {
    pub(super) fn started(time: f64) -> Self {
        Self::Started {
            size: Tween::new(
                time,
                START_SCALE,
                1.,
                SIZE_DURATION_MS,
                0.,
                ACCEL_20_DECEL_100,
            ),
            opacity: Tween::linear(time, 0., 1., OPACITY_DURATION_MS),
        }
    }

    /// Only the owner on a non-capture draw may latch the start.
    pub(super) fn begin_frame(&mut self, time: f64) -> bool {
        if matches!(self, Self::Pending) {
            *self = Self::started(time);
            true
        } else {
            false
        }
    }

    /// A terminal sample is not a transition: a different output may
    /// subsequently render an earlier point on the same track.
    pub(super) fn sample(self, time: f64) -> Properties {
        match self {
            Self::Pending => Properties {
                scale: START_SCALE,
                opacity: 0.,
                needs_redraw: false,
            },
            Self::Started { size, opacity } => Properties {
                scale: size.value(time),
                opacity: opacity.value(time) as f32,
                needs_redraw: !size.is_finished(time) || !opacity.is_finished(time),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::motion::cubic_bezier;

    #[test]
    fn samples_preserve_source_curves_in_either_output_order() {
        let mut entrance = Entrance::Pending;
        assert_eq!(entrance.sample(999.).opacity, 0.);
        assert!(entrance.begin_frame(1000.));
        // Exhaust the integer-ms window in descending order, including both
        // endpoints and earlier samples after a later output has finished.
        for elapsed in (-50..=200).rev() {
            let time = 1000. + elapsed as f64;
            let sampled = entrance.sample(time);
            let progress = elapsed as f64;
            let old_scale = 0.75 + 0.25 * cubic_bezier(0.2, 0., 0., 1., progress / 150.);
            let old_opacity = (progress / 50.).clamp(0., 1.) as f32;
            assert!((sampled.scale - old_scale).abs() < 1e-9);
            assert_eq!(sampled.opacity, old_opacity);
            assert_eq!(sampled.needs_redraw, elapsed < 150);
            // Repeated draw requests do not re-anchor the group.
            assert!(!entrance.begin_frame(time));
        }
        // Retarget is a new pending entrance, not mutation of the old tracks.
        let mut retargeted = Entrance::Pending;
        assert_eq!(retargeted.sample(2000.).opacity, 0.);
        assert!(retargeted.begin_frame(3000.));
        assert_eq!(retargeted.sample(3000.).opacity, 0.);
        assert_eq!(retargeted.sample(3025.).opacity, 0.5);
        assert_eq!(entrance.sample(3000.).opacity, 1.);
    }
}
