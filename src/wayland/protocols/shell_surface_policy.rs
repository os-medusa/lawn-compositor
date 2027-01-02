//! Native placement and passive commit policy for supervised Shell surfaces.
//! The current typed wire adapter selects these existing bounded profiles.
//! A profile supplies no data-service or input authority.
use crate::wm::layer_shell::Commit;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PlacementTarget {
    Primary,
    Selected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SurfaceProfile {
    PrimaryEdgeOverlay,
    SelectedTopOverlay,
}

impl SurfaceProfile {
    pub(super) fn placement(self) -> PlacementTarget {
        match self {
            Self::PrimaryEdgeOverlay => PlacementTarget::Primary,
            Self::SelectedTopOverlay => PlacementTarget::Selected,
        }
    }

    pub(super) fn permits_passive_commit(self, commit: Commit) -> bool {
        !commit.reset
            && commit.spec.zone == 0
            && !commit.spec.exclusive_keyboard
            && match self {
                Self::SelectedTopOverlay => commit.spec.anchors == 13,
                Self::PrimaryEdgeOverlay => matches!(commit.spec.anchors, 14 | 2 | 7 | 4 | 11 | 8),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::layer_shell::LayerSpec;

    #[test]
    fn passive_profiles_preserve_the_existing_native_placement() {
        assert_eq!(
            SurfaceProfile::PrimaryEdgeOverlay.placement(),
            PlacementTarget::Primary
        );
        assert_eq!(
            SurfaceProfile::SelectedTopOverlay.placement(),
            PlacementTarget::Selected
        );
    }

    #[test]
    fn passive_profiles_preserve_the_original_anchors_and_zero_zone() {
        for profile in [
            SurfaceProfile::PrimaryEdgeOverlay,
            SurfaceProfile::SelectedTopOverlay,
        ] {
            for anchors in 0..=16 {
                let expected_anchors = match profile {
                    SurfaceProfile::PrimaryEdgeOverlay => [14, 2, 7, 4, 11, 8].contains(&anchors),
                    SurfaceProfile::SelectedTopOverlay => anchors == 13,
                };
                for zone in [-1, 0, 1, 32] {
                    for reset in [false, true] {
                        for exclusive_keyboard in [false, true] {
                            let commit = Commit {
                                spec: LayerSpec {
                                    anchors,
                                    zone,
                                    exclusive_keyboard,
                                    ..Default::default()
                                },
                                mapped: true,
                                reset,
                                generation: 1,
                            };
                            assert_eq!(
                                profile.permits_passive_commit(commit),
                                expected_anchors && zone == 0 && !reset && !exclusive_keyboard,
                            );
                        }
                    }
                }
            }
        }
    }
}
