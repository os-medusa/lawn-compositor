// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_text_input_manager.cc
//           chromium/src/components/exo/text_input.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::text_input::{TextInputEdit, TextInputState};
use wayland_protocols::wp::text_input::{
    zv1::server::zwp_text_input_v1::{PreeditStyle, ZwpTextInputV1},
    zv3::server::zwp_text_input_v3::ContentPurpose,
};
pub fn content_hint(hint: u32) -> u32 {
    hint & 0x3ff
}
pub fn content_purpose(purpose: u32) -> u32 {
    match purpose {
        1..=8 => purpose,
        9 => ContentPurpose::Date as u32,
        10 => ContentPurpose::Time as u32,
        11 => ContentPurpose::Datetime as u32,
        12 => ContentPurpose::Terminal as u32,
        _ => ContentPurpose::Normal as u32,
    }
}
pub fn modifiers_map() -> Vec<u8> {
    b"Shift\0Lock\0Control\0Mod1\0Mod2\0Mod3\0Mod4\0Mod5\0".to_vec()
}
pub fn edit_deletion(state: &TextInputState, edit: &TextInputEdit) -> Option<(i32, u32)> {
    // Original clients use a byte offset from the start, not a cursor-relative one.
    edit.deletion
        .map(|(before, after)| (state.cursor - before as i32, before + after))
}
pub fn edit_styles(edit: &TextInputEdit) -> Vec<(u32, u32, PreeditStyle)> {
    if edit.preedit.is_empty() {
        return vec![];
    }
    let mut styles = vec![(0, edit.preedit.len() as u32, PreeditStyle::Underline)];
    if edit.begin >= 0 && edit.end > edit.begin {
        styles.push((
            edit.begin as u32,
            (edit.end - edit.begin) as u32,
            PreeditStyle::Highlight,
        ));
    }
    styles
}
pub fn send_edit(
    resource: &ZwpTextInputV1,
    state: &TextInputState,
    serial: u32,
    edit: &TextInputEdit,
) {
    if let Some((index, length)) = edit_deletion(state, edit) {
        resource.delete_surrounding_text(index, length);
    }
    if let Some(commit) = &edit.commit {
        resource.commit_string(serial, commit.clone());
    }
    for (index, length, style) in edit_styles(edit) {
        resource.preedit_styling(index, length, style);
    }
    if edit.begin >= 0 {
        resource.preedit_cursor(edit.begin);
    }
    resource.preedit_string(serial, edit.preedit.clone(), String::new());
}
