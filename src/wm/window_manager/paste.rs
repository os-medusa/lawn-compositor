// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! WindowManager::sendPaste from src/wm/window_manager.cpp.
use super::WindowManager;
use crate::{
    input::evdev_codes::{KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V},
    render::output_scheduler::monotonic_now,
    wm::types::WindowRole,
};
use lawn_toolkit::base::timer::Timer;
use std::{
    rc::Rc,
    time::{Duration, Instant},
};
const WAIT: Duration = Duration::from_millis(2000);
const POLL: Duration = Duration::from_millis(20);
pub(super) struct PasteRequest {
    deadline: Instant,
    gate: Rc<dyn Fn() -> bool>,
    validity: Rc<dyn Fn() -> bool>,
}
impl PasteRequest {
    fn valid(&self) -> bool {
        (self.gate)() && (self.validity)()
    }
}
impl WindowManager {
    /// Capture the actual current session gate even if a caller does not
    /// have a clipboard-history selection permit. A new gate is not the
    /// same authority, even when its numerical epoch happens to match.
    fn paste_gate(&self) -> Option<Rc<dyn Fn() -> bool>> {
        let gate = self.gate.borrow().clone();
        let epoch = match &gate {
            Some(gate) => gate.clipboard_paste_epoch()?,
            None => 0,
        };
        let weak = self.this.clone();
        Some(Rc::new(move || {
            let Some(manager) = weak.upgrade() else {
                return false;
            };
            let current = manager.gate.borrow().clone();
            match (&gate, &current) {
                (None, None) => true,
                (Some(old), Some(current)) => {
                    Rc::ptr_eq(old, current) && current.clipboard_paste_epoch() == Some(epoch)
                }
                _ => false,
            }
        }))
    }
    /// Wait for keys/buttons held by the user, then send to the application
    /// that actually owns the keyboard. Never send to a borrowed/locked
    /// focus or resume an old request after a session authority change.
    pub fn send_paste(&self) {
        self.send_paste_guarded(Rc::new(|| true));
    }
    pub(crate) fn send_paste_guarded(&self, validity: Rc<dyn Fn() -> bool>) {
        let Some(gate) = self.paste_gate() else {
            return;
        };
        if !gate() || !validity() {
            return;
        }
        // Source sendPaste starts its two-second window only when the
        // retry timer is inactive. A new explicit selection during held
        // keys replaces the request, not the original deadline. A
        // revoked session gate must never lend its deadline to a fresh
        // authorized session.
        let previous = self.paste_request.borrow().clone();
        let deadline = previous
            .filter(|old| {
                self.paste_timer
                    .get()
                    .is_some_and(|timer| timer.is_active())
                    && (old.gate)()
            })
            .map_or_else(|| Instant::now() + WAIT, |old| old.deadline);
        let request = Rc::new(PasteRequest {
            deadline,
            gate,
            validity,
        });
        if let Some(timer) = self.paste_timer.get() {
            timer.stop();
        }
        self.paste_request.replace(Some(request.clone()));
        self.advance_paste(request);
    }
    fn current_paste(&self, request: &Rc<PasteRequest>) -> bool {
        self.paste_request
            .borrow()
            .as_ref()
            .is_some_and(|r| Rc::ptr_eq(r, request))
    }
    fn finish_paste(&self, request: &Rc<PasteRequest>) -> bool {
        if !self.current_paste(request) {
            return false;
        }
        self.paste_request.take();
        if let Some(timer) = self.paste_timer.get() {
            timer.stop();
        }
        true
    }
    fn advance_pending_paste(&self) {
        let request = self.paste_request.borrow().clone();
        if let Some(request) = request {
            self.advance_paste(request);
        }
    }
    fn advance_paste(&self, request: Rc<PasteRequest>) {
        if !self.current_paste(&request) {
            return;
        }
        if !request.valid() || Instant::now() > request.deadline {
            self.finish_paste(&request);
            return;
        }
        if !self.dispatcher.can_mutate_now() {
            let weak = self.this.clone();
            self.event_loop.post(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.advance_paste(request);
                }
            });
            return;
        }
        let Some(seat) = self.seat.as_ref() else {
            self.finish_paste(&request);
            return;
        };
        if !seat.pressed_keys().is_empty() || seat.pressed_buttons() != 0 {
            let timer = self.paste_timer.get_or_init(|| {
                let timer = Timer::new(&self.event_loop);
                timer.set_interval(POLL);
                let weak = self.this.clone();
                timer.on_timeout(move |_| {
                    if let Some(m) = weak.upgrade() {
                        m.advance_pending_paste();
                    }
                });
                timer
            });
            if timer.start().is_err() {
                self.finish_paste(&request);
            }
            return;
        }
        if !self.finish_paste(&request) || !request.valid() || seat.focus_is_borrowed() {
            return;
        }
        let target = seat
            .focused_surface()
            .and_then(|id| self.dispatcher.read(|t| self.window_for_surface(t, id)));
        if !target.is_some_and(|w| w.role() == WindowRole::Normal) {
            return;
        }
        let stroke = seat
            .client_xkb_tracker()
            .key_stroke(xkbcommon::xkb::keysyms::KEY_v);
        let mut codes = vec![KEY_LEFTCTRL];
        if seat.key_translator().terminal_focused() {
            codes.push(KEY_LEFTSHIFT);
        }
        codes.push(
            stroke
                .filter(|s| s.modifiers.is_empty())
                .map_or(KEY_V, |s| s.key),
        );
        // A key delegate may synchronously revoke the permit while sending
        // modifiers. Release only those already pressed; do not start V in
        // a new protected or differently authorized session.
        seat.tap_keys_while(monotonic_now(), &codes, || request.valid());
    }
}
