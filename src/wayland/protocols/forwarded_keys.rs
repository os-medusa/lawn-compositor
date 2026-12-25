// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::collections::{BTreeSet, VecDeque};
#[derive(Clone, Copy, PartialEq, Eq)]
struct ForwardedKey {
    time: u32,
    key: u32,
    pressed: bool,
}
/// Source input-method-v2 keyboard-grab acknowledgment state. All dispatch
/// is still performed by the existing native Seat and never synthesized
/// through another input backend.
#[derive(Default)]
pub struct ForwardedKeys {
    forwarded: VecDeque<ForwardedKey>,
    grabbed_down: BTreeSet<u32>,
    forwarded_down: BTreeSet<u32>,
    generation: u32,
}
impl ForwardedKeys {
    pub fn generation(&self) -> u32 {
        self.generation
    }
    pub fn reset_context(&mut self) -> BTreeSet<u32> {
        let down = std::mem::take(&mut self.forwarded_down);
        self.generation = self.generation.wrapping_add(1);
        self.forwarded.clear();
        self.grabbed_down.clear();
        down
    }
    pub fn release_forwarded(&mut self) -> BTreeSet<u32> {
        std::mem::take(&mut self.forwarded_down)
    }
    pub fn clear_grabbed(&mut self) {
        self.grabbed_down.clear();
    }
    pub fn clear_forwarded(&mut self) {
        self.forwarded.clear();
    }
    pub fn record_grab(&mut self, time: u32, key: u32, pressed: bool) {
        if pressed {
            self.grabbed_down.insert(key);
        } else {
            self.grabbed_down.remove(&key);
        }
        if self.forwarded.len() == 256 {
            self.forwarded.pop_front();
        }
        self.forwarded
            .push_back(ForwardedKey { time, key, pressed });
    }
    // The native caller first checks keymap match, current method identity,
    // authorized client and active context. Only source acknowledged or
    // held-grab repeat events reach the focused client's keyboard.
    pub fn accept_forward(&mut self, time: u32, key: u32, pressed: bool) -> bool {
        if let Some(index) = self
            .forwarded
            .iter()
            .position(|k| *k == ForwardedKey { time, key, pressed })
        {
            self.forwarded.remove(index);
        } else {
            if !self.grabbed_down.contains(&key) {
                return false;
            }
            if !pressed && !self.forwarded_down.contains(&key) {
                return false;
            }
        }
        if pressed {
            self.forwarded_down.insert(key);
        } else {
            self.forwarded_down.remove(&key);
        }
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_repeated_virtual_key_and_release_pairing() {
        let mut keys = ForwardedKeys::default();
        assert!(!keys.accept_forward(1, 30, true));
        keys.record_grab(10, 30, true);
        assert!(keys.accept_forward(10, 30, true));
        assert!(keys.accept_forward(11, 30, false));
        assert!(!keys.accept_forward(12, 30, false));
        assert!(keys.accept_forward(12, 30, true));
        keys.record_grab(15, 30, false);
        assert!(keys.accept_forward(15, 30, false));
        assert!(!keys.accept_forward(16, 30, true));
        assert!(keys.reset_context().is_empty());
    }
    #[test]
    fn source_consumed_press_may_transition_to_repeat_and_context_releases() {
        let mut keys = ForwardedKeys::default();
        keys.record_grab(10, 48, true); // consumed press, no acknowledgment
        assert!(keys.accept_forward(100, 48, true));
        assert_eq!(keys.reset_context(), BTreeSet::from([48]));
        assert_eq!(keys.generation(), 1);
        assert!(!keys.accept_forward(101, 48, true));
        assert!(!keys.accept_forward(101, 48, false));
    }
    #[test]
    fn source_bounded_forwarded_queue() {
        let mut keys = ForwardedKeys::default();
        for i in 0..257 {
            keys.record_grab(i, 30, false);
        }
        assert_eq!(keys.forwarded.len(), 256);
        assert!(!keys.accept_forward(0, 30, false));
        assert!(keys.accept_forward(1, 30, false));
    }
}
