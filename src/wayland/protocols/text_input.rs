// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::wayland::server_util::client_rect;
use lawn_toolkit::base::geometry::Rect;

/// Application text state in the source text-input-v3 / input-method-v2
/// units: UTF-8 byte offsets and v3 content-type values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextInputState {
    pub surrounding: Option<String>,
    pub cursor: i32,
    pub anchor: i32,
    pub cause: u32,
    pub content: Option<(u32, u32)>,
    pub rectangle: Option<Rect>,
}
impl TextInputState {
    pub fn set_surrounding(&mut self, value: String, cursor: i64, anchor: i64) {
        if !valid_ime_text(&value)
            || !valid_ime_offset(&value, cursor)
            || !valid_ime_offset(&value, anchor)
        {
            self.surrounding = None;
            return;
        }
        self.surrounding = Some(value);
        self.cursor = cursor as i32;
        self.anchor = anchor as i32;
    }
    pub fn set_rectangle(&mut self, x: i32, y: i32, width: i32, height: i32) -> bool {
        if !valid_cursor_rectangle(x, y, width, height) {
            return false;
        }
        self.rectangle = Some(client_rect(x, y, width, height));
        true
    }
}
/// A validated, single input-method-v2 commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextInputEdit {
    pub deletion: Option<(u32, u32)>,
    pub commit: Option<String>,
    pub preedit: String,
    pub begin: i32,
    pub end: i32,
}
pub fn valid_ime_text(text: &str) -> bool {
    text.len() <= 4000
}
pub fn valid_ime_offset(text: &str, offset: i64) -> bool {
    usize::try_from(offset)
        .ok()
        .is_some_and(|offset| text.is_char_boundary(offset))
}
pub fn valid_cursor_rectangle(x: i32, y: i32, width: i32, height: i32) -> bool {
    width >= 0 && height >= 0 && x.checked_add(width).is_some() && y.checked_add(height).is_some()
}
