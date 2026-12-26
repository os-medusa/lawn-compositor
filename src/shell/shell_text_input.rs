// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    wayland::protocols::{
        input_method_relay::{InputMethodManager, TextInput, TextInputId},
        text_input::{TextInputEdit, TextInputState},
    },
};
use lawn_toolkit::{
    base::geometry::Rect,
    ui::event::{TextInputEvent, TextInputState as EmbeddedTextState, TextPurpose},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
use wayland_server::backend::ClientId;

/// Source ShellWindow calls. The real embedded-window owner supplies
/// the compositor Surface and native Toolkit event dispatch, not a second
/// text editing implementation.
pub trait ShellTextWindow {
    fn surface(&self) -> SurfaceId;
    fn text_input(&self, event: TextInputEvent);
}
pub struct ShellTextInput {
    id: TextInputId,
    relay: Weak<InputMethodManager>,
    window: RefCell<Option<Weak<dyn ShellTextWindow>>>,
    state: RefCell<TextInputState>,
}
impl ShellTextInput {
    pub fn new(relay: &Rc<InputMethodManager>) -> Rc<Self> {
        let this = Rc::new(Self {
            id: relay.next_shell_text_input_id(),
            relay: Rc::downgrade(relay),
            window: RefCell::default(),
            state: RefCell::default(),
        });
        let text: Rc<dyn TextInput> = this.clone();
        relay.add(&text);
        this
    }
    fn window(&self) -> Option<Rc<dyn ShellTextWindow>> {
        self.window.borrow().as_ref()?.upgrade()
    }
    fn matches(&self, window: &Rc<dyn ShellTextWindow>) -> bool {
        self.window().is_some_and(|w| Rc::ptr_eq(&w, window))
    }
    fn clear(&self) {
        self.window.borrow_mut().take();
        self.state.replace(TextInputState::default());
    }
    /// Retire this shell text ID even if its weak window no longer upgrades.
    /// The native method may still own forwarded keys and an active context.
    pub(crate) fn reset_context(&self) {
        self.clear();
        if let Some(relay) = self.relay.upgrade() {
            relay.deactivate(self);
        }
    }

    pub fn update(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        window: Option<&Rc<dyn ShellTextWindow>>,
        state: Option<&EmbeddedTextState>,
        from_input_method: bool,
    ) {
        let Some(relay) = self.relay.upgrade() else {
            return;
        };
        let Some(state) = state else {
            if window.is_some_and(|w| self.matches(w)) {
                self.reset_context();
            }
            return;
        };
        let Some(window) = window else {
            return;
        };
        if relay.focused_surface() != Some(window.surface()) {
            return;
        }
        let restart = !self.matches(window) || !relay.active().is_some_and(|t| t.id() == self.id);
        self.window.replace(Some(Rc::downgrade(window)));
        let caret = state.cursor_rectangle;
        let left = caret.x.floor() as i32;
        let top = caret.y.floor() as i32;
        let width = ((caret.x + caret.width).ceil() as i32)
            .saturating_sub(left)
            .max(1);
        let height = ((caret.y + caret.height).ceil() as i32)
            .saturating_sub(top)
            .max(1);
        self.state.replace(TextInputState {
            surrounding: Some(state.surrounding_text.clone()),
            cursor: state.cursor as i32,
            anchor: state.anchor as i32,
            cause: if from_input_method { 0 } else { 1 },
            content: Some((0, content_purpose(state.purpose))),
            rectangle: Some(Rect::new(left, top, width, height)),
        });
        if restart {
            let text: Rc<dyn TextInput> = self.clone();
            relay.activate(tree, &text, true);
        } else {
            relay.state_changed(self.as_ref(), false);
        }
    }
    pub fn window_destroying(&self, window: &Rc<dyn ShellTextWindow>) {
        if self.matches(window) {
            self.reset_context();
        }
    }
}
fn content_purpose(purpose: TextPurpose) -> u32 {
    match purpose {
        TextPurpose::Normal => 0,
        TextPurpose::Number => 3,
        TextPurpose::Url => 5,
        TextPurpose::Email => 6,
        TextPurpose::Password => 8,
        TextPurpose::Digits => 2,
    }
}
impl TextInput for ShellTextInput {
    fn id(&self) -> TextInputId {
        self.id.clone()
    }
    fn client(&self) -> Option<ClientId> {
        None
    }
    fn state(&self) -> TextInputState {
        self.state.borrow().clone()
    }
    fn attached(&self) -> bool {
        self.window().is_some()
    }
    fn owns_surface(&self, surface: SurfaceId) -> bool {
        self.window().is_some_and(|w| w.surface() == surface)
    }
    fn send_edit(&self, edit: &TextInputEdit) {
        let Some(window) = self.window() else {
            return;
        };
        let (delete_before, delete_after) = edit.deletion.unwrap_or_default();
        window.text_input(TextInputEvent {
            delete_before,
            delete_after,
            commit: edit.commit.clone().unwrap_or_default(),
            preedit: edit.preedit.clone(),
            preedit_cursor_begin: if edit.preedit.is_empty() {
                -1
            } else {
                edit.begin
            },
            preedit_cursor_end: if edit.preedit.is_empty() {
                -1
            } else {
                edit.end
            },
        });
    }
    fn detached(&self, _: &mut SurfaceHierarchy) {
        self.clear();
    }
    fn focus_changed(&self, _: &mut SurfaceHierarchy, _: Option<SurfaceId>, _: Option<SurfaceId>) {
        self.clear();
    }
}
impl Drop for ShellTextInput {
    fn drop(&mut self) {
        if let Some(relay) = self.relay.upgrade() {
            relay.remove(self);
        }
    }
}
