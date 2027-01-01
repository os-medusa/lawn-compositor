//! Exact startup VRR selection by source persistent physical identity.
//! DisplayId identifies a current session, not the next compositor launch.
use super::display_types::{DisplayConnectionType, DisplayId, HardwareSnapshot};
use lawn_session::vrr_output_keys::VrrOutputKeys;
use std::collections::BTreeSet;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct VrrOutputSelection {
    keys: VrrOutputKeys,
}
impl std::fmt::Debug for VrrOutputSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Preserve the previous representation at the compositor API boundary.
        f.debug_struct("VrrOutputSelection")
            .field("keys", self.keys())
            .finish()
    }
}
impl VrrOutputSelection {
    pub fn from_keys(keys: &[String]) -> Result<Self, &'static str> {
        Ok(Self {
            keys: VrrOutputKeys::from_keys(keys)?,
        })
    }
    pub fn keys(&self) -> &BTreeSet<String> {
        self.keys.keys()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    /// Resolve the selection again against the current validated physical
    /// snapshot. A missing/unplugged or ambiguous key stays unselected.
    /// This proves only identity, not VRR capability, active topology,
    /// unmirrored layout, secure state or KMS acceptance.
    pub fn matches(&self, hardware: &HardwareSnapshot, id: &DisplayId) -> bool {
        if self.is_empty() || !hardware.is_valid() {
            return false;
        }
        let Some(display) = hardware
            .displays
            .iter()
            .find(|display| &display.session_id == id)
        else {
            return false;
        };
        matches!(
            display.connection_type,
            DisplayConnectionType::Internal | DisplayConnectionType::External
        ) && self.keys().contains(&display.persistent_key)
            && hardware
                .displays
                .iter()
                .filter(|other| other.persistent_key == display.persistent_key)
                .count()
                == 1
    }
}
