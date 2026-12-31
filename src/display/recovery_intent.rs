//! The desired layout of a temporarily degraded automatic restoration is not
//! an applied display receipt. Keep at most one intent for the exact physical
//! identity set; revalidate it against each new hardware/revision snapshot.
use super::{display_configuration_validator::validate_extended, display_types::*};
use std::collections::{BTreeMap, BTreeSet};

/// Sampled with a candidate before hardware publication. Never re-read
/// preferences after an accepted COMMIT to infer which intent it used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoverySource {
    Startup,
    Saved,
    Retained,
    Previous,
}

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    instance: String,
    seat: String,
    members: BTreeMap<DisplayId, String>,
}
impl Identity {
    fn of(hardware: &HardwareSnapshot) -> Option<Self> {
        let mut members = BTreeMap::new();
        let mut keys = BTreeSet::new();
        for display in &hardware.displays {
            if display.persistent_key.is_empty()
                || members
                    .insert(display.session_id.clone(), display.persistent_key.clone())
                    .is_some()
                || !keys.insert(display.persistent_key.clone())
            {
                return None;
            }
        }
        Some(Self {
            instance: hardware.compositor_instance_id.clone(),
            seat: hardware.seat_id.clone(),
            members,
        })
    }
    fn owns_monitor(&self, hardware: &HardwareSnapshot, id: &DisplayId) -> bool {
        Self::of(hardware).is_some_and(|current| {
            self.instance == current.instance
                && self.seat == current.seat
                && current
                    .members
                    .get(id)
                    .is_some_and(|key| self.members.get(id) == Some(key))
        })
    }
}

pub(super) struct RecoveryIntent {
    identity: Identity,
    requested: DisplayConfiguration,
}
impl RecoveryIntent {
    pub(super) fn new(
        hardware: &HardwareSnapshot,
        requested: &DisplayConfiguration,
    ) -> Option<Self> {
        Some(Self {
            identity: Identity::of(hardware)?,
            requested: requested.clone(),
        })
    }
    pub(super) fn matches(&self, hardware: &HardwareSnapshot) -> bool {
        Identity::of(hardware).as_ref() == Some(&self.identity)
    }
    /// Full-layout confirmation on a connected subset explicitly changes
    /// the user's layout authority for those monitors. The old combined
    /// geometry cannot be reconciled by copying scale/mirror placement from
    /// two different physical sets. Discard it, then use the normal current
    /// layout path when other heads return. An unrelated set is independent.
    pub(super) fn overlaps(&self, hardware: &HardwareSnapshot) -> bool {
        hardware
            .displays
            .iter()
            .any(|d| self.identity.owns_monitor(hardware, &d.session_id))
    }
    pub(super) fn request(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
    ) -> Option<DisplayConfiguration> {
        if !self.matches(hardware) {
            return None;
        }
        let mut request = self.requested.clone();
        request.base = DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            applied_revision: revision,
        };
        let checked = validate_extended(hardware, revision, &request);
        checked.succeeded.then_some(checked.normalized)
    }
    pub(super) fn reduced(request: &DisplayConfiguration, actual: &DisplayConfiguration) -> bool {
        request.displays.iter().any(|desired| {
            desired.enabled
                && actual
                    .displays
                    .iter()
                    .any(|selected| selected.display == desired.display && !selected.enabled)
        })
    }
    pub(super) fn update_color(
        &mut self,
        hardware: &HardwareSnapshot,
        id: &DisplayId,
        update: impl FnOnce(OutputColorSettings) -> OutputColorSettings,
    ) {
        if self.identity.owns_monitor(hardware, id)
            && let Some(entry) = self
                .requested
                .displays
                .iter_mut()
                .find(|d| d.display == *id)
        {
            entry.color = Some(update(entry.color.unwrap_or_default()));
        }
    }
}
