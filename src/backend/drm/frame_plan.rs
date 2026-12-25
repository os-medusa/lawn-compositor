// SPDX-License-Identifier: BSD-3-Clause
//! Work decision for one output. Callback timing is not a rendering or
//! presentation operation. GPU and KMS ownership is established only
//! by executing the selected plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameDemand {
    pub scene_damage: bool,
    pub callbacks: bool,
    pub presentation_feedback: bool,
    pub producer: bool,
    pub capture: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramePlan {
    Idle,
    CallbacksOnly,
    /// Until capture is independently scheduled, capture/producer/feedback
    /// needs a real compositing or scanout attempt. The flags remain distinct.
    Present(FrameDemand),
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
        } else if self.callbacks {
            FramePlan::CallbacksOnly
        } else {
            FramePlan::Idle
        }
    }
}

impl FramePlan {
    pub fn force(self) -> Self {
        match self {
            Self::Present(demand) => Self::Present(demand),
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
}
