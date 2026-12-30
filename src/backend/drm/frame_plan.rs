// SPDX-License-Identifier: BSD-3-Clause
//! Work decision for one output. Callback timing is not a rendering or
//! presentation operation. GPU and KMS ownership is established only
//! by executing the selected plan.
use super::scanout_controller::PlaneContent;
use crate::render::output_scheduler::WakeHint;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameDemand {
    pub scene_damage: bool,
    pub callbacks: bool,
    pub required_copy: bool,
    pub presentation_feedback: bool,
    pub producer: bool,
    pub capture: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramePlan {
    Idle,
    CallbacksOnly,
    /// Guarded upload/release can be needed even when no output needs a
    /// new image. Do not acquire a target or credit presentation for it.
    CopiesOnly(FrameDemand),
    /// Until capture is independently scheduled, capture/producer/feedback
    /// needs a real compositing or scanout attempt. The flags remain distinct.
    Present(FrameDemand),
}

/// The execution route of a present attempt, distinct from the earlier
/// demand decision. Only the native plane validator and acquired compositor
/// primary supply these facts; the route itself grants no KMS/GPU authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentRoute {
    /// The primary is a validated client buffer: no composited draw is needed.
    DirectScanout { overlays: usize },
    /// GPU composition with its own primary framebuffer.
    Composited,
    /// GPU primary plus independently validated client overlay planes.
    CompositedWithOverlays { overlays: usize },
}

impl PresentRoute {
    /// Before rendering, an empty validated plan means that the compositor
    /// must supply the primary. A previous composited framebuffer in a plan
    /// is only the validator's assignment placeholder, not this frame's image.
    pub(crate) fn from_validated_planes(planes: &[PlaneContent]) -> Self {
        let overlays = planes.len().saturating_sub(1);
        if planes.first().is_some_and(PlaneContent::is_direct_scanout) {
            Self::DirectScanout { overlays }
        } else if overlays == 0 {
            Self::Composited
        } else {
            Self::CompositedWithOverlays { overlays }
        }
    }

    /// After execution, require an actual primary framebuffer and real client
    /// buffers for the promoted overlays before a KMS commit or queue claim.
    /// The hardware cursor has its own source owner and is not in this list.
    pub(crate) fn from_prepared_planes(planes: &[PlaneContent]) -> Option<Self> {
        if planes.first()?.framebuffer_id == 0
            || planes[1..]
                .iter()
                .any(|plane| plane.framebuffer_id == 0 || !plane.is_direct_scanout())
        {
            return None;
        }
        Some(Self::from_validated_planes(planes))
    }

    pub fn requires_composited_primary(self) -> bool {
        match self {
            Self::DirectScanout { .. } => false,
            Self::Composited | Self::CompositedWithOverlays { .. } => true,
        }
    }

    pub fn has_overlays(self) -> bool {
        match self {
            Self::DirectScanout { overlays } | Self::CompositedWithOverlays { overlays } => {
                overlays != 0
            }
            Self::Composited => false,
        }
    }
}

impl FrameDemand {
    pub fn plan(self, force_repaint: bool) -> FramePlan {
        if force_repaint
            || self.scene_damage
            || self.presentation_feedback
            || self.producer
            || self.capture
        {
            FramePlan::Present(self)
        } else if self.required_copy {
            FramePlan::CopiesOnly(self)
        } else if self.callbacks {
            FramePlan::CallbacksOnly
        } else {
            FramePlan::Idle
        }
    }
}

impl FramePlan {
    /// Only affirmative output-local visual-only demand can request an
    /// experimental earlier wake. Do not infer absence from a missed probe.
    pub(crate) fn wake_hint(self) -> WakeHint {
        match self {
            Self::CallbacksOnly => WakeHint::CallbacksOnly,
            Self::Present(FrameDemand {
                scene_damage: true,
                callbacks: false,
                required_copy: false,
                presentation_feedback: false,
                producer: false,
                capture: false,
            }) => WakeHint::VisualOnly,
            _ => WakeHint::Unknown,
        }
    }

    pub fn force(self) -> Self {
        match self {
            Self::Present(demand) | Self::CopiesOnly(demand) => Self::Present(demand),
            Self::CallbacksOnly => Self::Present(FrameDemand {
                callbacks: true,
                ..Default::default()
            }),
            Self::Idle => Self::Present(FrameDemand::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_only_never_imply_present_or_gpu_work() {
        let demand = FrameDemand {
            callbacks: true,
            ..FrameDemand::default()
        };
        assert_eq!(demand.plan(false), FramePlan::CallbacksOnly);
        assert_eq!(demand.plan(true), FramePlan::Present(demand));
    }

    #[test]
    fn each_visual_or_producer_demand_requires_a_real_attempt() {
        for demand in [
            FrameDemand {
                scene_damage: true,
                ..Default::default()
            },
            FrameDemand {
                presentation_feedback: true,
                ..Default::default()
            },
            FrameDemand {
                producer: true,
                ..Default::default()
            },
            FrameDemand {
                capture: true,
                ..Default::default()
            },
        ] {
            assert_eq!(demand.plan(false), FramePlan::Present(demand));
        }
        assert_eq!(FrameDemand::default().plan(false), FramePlan::Idle);
    }

    #[test]
    fn visual_wake_proof_excludes_protocol_copy_and_external_producer_debt() {
        assert_eq!(
            FramePlan::CallbacksOnly.wake_hint(),
            WakeHint::CallbacksOnly
        );
        let visual = FrameDemand {
            scene_damage: true,
            ..Default::default()
        };
        assert_eq!(visual.plan(false).wake_hint(), WakeHint::VisualOnly);
        for debt in [
            FrameDemand {
                callbacks: true,
                ..visual
            },
            FrameDemand {
                required_copy: true,
                ..visual
            },
            FrameDemand {
                presentation_feedback: true,
                ..visual
            },
            FrameDemand {
                producer: true,
                ..visual
            },
            FrameDemand {
                capture: true,
                ..visual
            },
            FrameDemand {
                producer: true,
                ..Default::default()
            },
        ] {
            assert_eq!(debt.plan(false).wake_hint(), WakeHint::Unknown);
        }
        assert_eq!(
            FrameDemand::default().plan(true).wake_hint(),
            WakeHint::Unknown
        );
    }
}
