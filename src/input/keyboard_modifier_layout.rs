// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::KeyboardModifierLayout;
use lawn_toolkit::base::strings::{CaseSensitivity, contains_element};

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyboardIdentity<'a> {
    pub vendor: u32,
    pub name: &'a str,
}
fn is_apple_keyboard(keyboard: &KeyboardIdentity<'_>) -> bool {
    if matches!(keyboard.vendor, 0x05ac | 0x004c) {
        return true;
    }
    // Source splits ASCII spaces and dots, not arbitrary punctuation.
    let tokens: Vec<_> = keyboard
        .name
        .split([' ', '.'])
        .filter(|s| !s.is_empty())
        .collect();
    contains_element(&tokens, "apple", CaseSensitivity::Insensitive)
        && contains_element(&tokens, "keyboard", CaseSensitivity::Insensitive)
}
/// The kernel's swap_opt_cmd may already have turned Command into Alt.
pub fn keyboard_modifier_layout(
    keyboard: &KeyboardIdentity<'_>,
    kernel_swaps_apple_modifiers: bool,
    apple_host: bool,
) -> KeyboardModifierLayout {
    if is_apple_keyboard(keyboard) {
        if kernel_swaps_apple_modifiers {
            KeyboardModifierLayout::Pc
        } else {
            KeyboardModifierLayout::Apple
        }
    } else if apple_host && keyboard.vendor == 0x0627 {
        KeyboardModifierLayout::Apple
    } else {
        KeyboardModifierLayout::Pc
    }
}
pub const VIRTUAL_KEYBOARDS_COME_FROM_APPLE_HOST: bool = cfg!(target_arch = "aarch64");
