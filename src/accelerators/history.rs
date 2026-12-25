// Copyright 2016, 2023 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_history and accelerator_launchpad_state_machine.
// Chromium revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use super::accelerator::{Accelerator, KeyState};
use std::collections::BTreeSet;
use xkbcommon::xkb::keysyms::*;
#[derive(Default, Debug)]
pub struct AcceleratorHistory {
    current: Accelerator,
    previous: Accelerator,
    pressed: BTreeSet<u32>,
}
impl AcceleratorHistory {
    pub fn current(&self) -> Accelerator {
        self.current
    }
    pub fn previous(&self) -> Accelerator {
        self.previous
    }
    pub fn currently_pressed_keys(&self) -> &BTreeSet<u32> {
        &self.pressed
    }
    pub fn store(&mut self, a: Accelerator) {
        if a.key_state == KeyState::Pressed {
            if !self.pressed.insert(a.keysym) {
                return;
            }
        } else if !self.pressed.remove(&a.keysym) {
            self.pressed.clear()
        }
        if a != self.current {
            self.previous = self.current;
            self.current = a;
        }
    }
}
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaunchpadState {
    #[default]
    Start,
    Trigger,
    Primed,
    Suppress,
}
#[derive(Default, Debug)]
pub struct AcceleratorLaunchpadStateMachine {
    pub state: LaunchpadState,
}
impl AcceleratorLaunchpadStateMachine {
    pub fn can_handle_launchpad(&self) -> bool {
        self.state == LaunchpadState::Trigger
    }
    #[allow(non_upper_case_globals)]
    pub fn on_key(&mut self, s: u32, pressed: bool, any_keys_pressed: impl FnOnce() -> bool) {
        use LaunchpadState::*;
        let meta = matches!(s, KEY_Super_L | KEY_Super_R);
        self.state = match self.state {
            Start | Trigger => {
                if !pressed || matches!(s, KEY_Shift_L | KEY_Shift_R) {
                    Start
                } else if meta {
                    Primed
                } else {
                    Suppress
                }
            }
            Primed => {
                if !meta {
                    Suppress
                } else if !pressed {
                    Trigger
                } else {
                    Primed
                }
            }
            Suppress => {
                if any_keys_pressed() {
                    Suppress
                } else {
                    Start
                }
            }
        };
    }
    pub fn on_pointer_button(&mut self, pressed: bool, any_keys_pressed: impl FnOnce() -> bool) {
        use LaunchpadState::*;
        self.state = match self.state {
            Suppress if !pressed && !any_keys_pressed() => Start,
            Start | Trigger | Primed if pressed => Suppress,
            s => s,
        }
    }
}
