// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::text_input::{TextInputEdit, TextInputState, valid_ime_offset, valid_ime_text};
use lawn_toolkit::base::geometry::{Point, Rect, Size};

/// Original popup placement, with a wider intermediate to avoid overflow
/// from client-controlled coordinates. Native popup resource management
/// uses this geometry once integrated.
pub fn input_popup_position(caret: Rect, size: Size, area: Rect) -> Point {
    let mut x = i64::from(caret.x());
    let mut y = i64::from(caret.y()) + i64::from(caret.height());
    if !area.is_empty() && !size.is_empty() {
        let left = i64::from(area.x());
        let top = i64::from(area.y());
        let below = top + i64::from(area.height()) - y;
        let above = i64::from(caret.y()) - top;
        if i64::from(size.height) > below && above > below {
            y = i64::from(caret.y()) - i64::from(size.height);
        }
        let last_x = left + i64::from(area.width()) - i64::from(size.width);
        let last_y = top + i64::from(area.height()) - i64::from(size.height);
        x = x.clamp(left, left.max(last_x));
        y = y.clamp(top, top.max(last_y));
    }
    Point::new(
        x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    )
}
#[derive(Default)]
pub struct MethodState {
    serial: u32,
    pending: TextInputEdit,
    preedit: String,
    begin: i32,
    end: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    InvalidCommitText,
    InvalidPreeditTextOrOffsets,
}
impl MethodState {
    pub fn serial(&self) -> u32 {
        self.serial
    }
    /// The source increments its method serial for every state done.
    pub fn done(&mut self) {
        self.serial = self.serial.wrapping_add(1);
    }
    pub fn activate(&mut self) {
        self.pending = TextInputEdit::default();
        self.preedit.clear();
        self.begin = 0;
        self.end = 0;
    }
    pub fn deactivate(&mut self) {
        self.pending = TextInputEdit::default();
    }
    pub fn current_preedit(&self) -> TextInputEdit {
        TextInputEdit {
            preedit: self.preedit.clone(),
            begin: self.begin,
            end: self.end,
            ..Default::default()
        }
    }
    pub fn set_commit(&mut self, value: String) -> Result<(), EditError> {
        if !valid_ime_text(&value) {
            return Err(EditError::InvalidCommitText);
        }
        self.pending.commit = Some(value);
        Ok(())
    }
    pub fn set_preedit(&mut self, value: String, begin: i32, end: i32) -> Result<(), EditError> {
        if !valid_ime_text(&value)
            || (begin != -1 && !valid_ime_offset(&value, i64::from(begin)))
            || (end != -1 && !valid_ime_offset(&value, i64::from(end)))
        {
            return Err(EditError::InvalidPreeditTextOrOffsets);
        }
        self.pending.preedit = value;
        self.pending.begin = begin;
        self.pending.end = end;
        Ok(())
    }
    pub fn set_deletion(&mut self, before: u32, after: u32) {
        self.pending.deletion = Some((before, after));
    }
    pub fn commit(
        &mut self,
        current: bool,
        serial: u32,
        state: &TextInputState,
    ) -> Option<TextInputEdit> {
        let edit = std::mem::take(&mut self.pending);
        if !current || serial != self.serial {
            return None;
        }
        if let Some((before, after)) = edit.deletion {
            let surrounding = state.surrounding.as_deref()?;
            if !valid_ime_offset(surrounding, i64::from(state.cursor) - i64::from(before))
                || !valid_ime_offset(surrounding, i64::from(state.cursor) + i64::from(after))
            {
                return None;
            }
        }
        self.preedit = edit.preedit.clone();
        self.begin = edit.begin;
        self.end = edit.end;
        Some(edit)
    }
}
