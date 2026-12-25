// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source libinput_backend.cpp per-physical-button logical holder policy.
use std::collections::BTreeMap;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonChange {
    Deliver {
        code: u32,
        pressed: bool,
    },
    /// Secondary holders, duplicate presses and unmatched releases still
    /// count as original user activity, without repeating a logical button.
    ActivityOnly,
}
pub struct DeviceButtons<D: Ord + Copy> {
    device_buttons: BTreeMap<(D, u32), u32>,
    button_holders: BTreeMap<u32, u32>,
}
impl<D: Ord + Copy> Default for DeviceButtons<D> {
    fn default() -> Self {
        Self {
            device_buttons: BTreeMap::new(),
            button_holders: BTreeMap::new(),
        }
    }
}
impl<D: Ord + Copy> DeviceButtons<D> {
    /// The caller computes the source two-finger secondary click override
    /// from the native contacts. Keep the selected code from this press
    /// even if the click method/contacts change before release.
    pub fn press(&mut self, device: D, physical: u32, selected: u32) -> ButtonChange {
        use std::collections::btree_map::Entry;
        if let Entry::Vacant(entry) = self.device_buttons.entry((device, physical)) {
            entry.insert(selected);
            let holders = self.button_holders.entry(selected).or_default();
            *holders += 1;
            if *holders == 1 {
                return ButtonChange::Deliver {
                    code: selected,
                    pressed: true,
                };
            }
        }
        ButtonChange::ActivityOnly
    }
    pub fn release(&mut self, device: D, physical: u32) -> ButtonChange {
        self.device_buttons
            .remove(&(device, physical))
            .map_or(ButtonChange::ActivityOnly, |code| self.release_holder(code))
    }
    fn release_holder(&mut self, code: u32) -> ButtonChange {
        let Some(holders) = self.button_holders.get_mut(&code) else {
            return ButtonChange::ActivityOnly;
        };
        *holders -= 1;
        if *holders == 0 {
            self.button_holders.remove(&code);
            ButtonChange::Deliver {
                code,
                pressed: false,
            }
        } else {
            ButtonChange::ActivityOnly
        }
    }
    pub fn remove_device(&mut self, device: D) -> Vec<ButtonChange> {
        let keys: Vec<_> = self
            .device_buttons
            .keys()
            .filter(|(id, _)| *id == device)
            .copied()
            .collect();
        keys.into_iter()
            .map(|(id, physical)| self.release(id, physical))
            .collect()
    }
}
/// Source libinput seat-wide physical keyboard count: only the first press
/// or last release is forwarded into the existing positional key translator.
pub fn logical_key_transition(pressed: bool, holders: u32) -> bool {
    holders == u32::from(pressed)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::evdev_codes::{BTN_LEFT, BTN_RIGHT};
    fn press(code: u32) -> ButtonChange {
        ButtonChange::Deliver {
            code,
            pressed: true,
        }
    }
    fn release(code: u32) -> ButtonChange {
        ButtonChange::Deliver {
            code,
            pressed: false,
        }
    }
    #[test]
    fn source_press_mapping_stays_latched_until_release() {
        let mut b = DeviceButtons::default();
        assert_eq!(b.press(1, BTN_LEFT, BTN_RIGHT), press(BTN_RIGHT));
        assert_eq!(b.press(1, BTN_LEFT, BTN_LEFT), ButtonChange::ActivityOnly);
        assert_eq!(b.release(1, BTN_LEFT), release(BTN_RIGHT));
        assert_eq!(b.release(1, BTN_LEFT), ButtonChange::ActivityOnly);
    }
    #[test]
    fn source_two_physical_devices_share_selected_logical_button() {
        let mut b = DeviceButtons::default();
        assert_eq!(b.press(1, BTN_LEFT, BTN_RIGHT), press(BTN_RIGHT));
        assert_eq!(b.press(2, BTN_RIGHT, BTN_RIGHT), ButtonChange::ActivityOnly);
        assert_eq!(b.release(1, BTN_LEFT), ButtonChange::ActivityOnly);
        assert_eq!(b.release(2, BTN_RIGHT), release(BTN_RIGHT));
    }
    #[test]
    fn source_unplug_releases_only_device_holders_and_preserves_other_device() {
        let mut b = DeviceButtons::default();
        assert_eq!(b.press(1, BTN_LEFT, BTN_RIGHT), press(BTN_RIGHT));
        assert_eq!(b.press(1, BTN_RIGHT, BTN_LEFT), press(BTN_LEFT));
        assert_eq!(b.press(2, BTN_RIGHT, BTN_RIGHT), ButtonChange::ActivityOnly);
        assert_eq!(
            b.remove_device(1),
            vec![ButtonChange::ActivityOnly, release(BTN_LEFT)]
        );
        assert!(b.remove_device(1).is_empty());
        assert_eq!(b.release(2, BTN_RIGHT), release(BTN_RIGHT));
    }
    #[test]
    fn source_keyboard_holder_count_only_first_press_last_release() {
        assert!(logical_key_transition(true, 1));
        assert!(!logical_key_transition(true, 2));
        assert!(!logical_key_transition(true, 0));
        assert!(!logical_key_transition(false, 2));
        assert!(!logical_key_transition(false, 1));
        assert!(logical_key_transition(false, 0));
    }
}
