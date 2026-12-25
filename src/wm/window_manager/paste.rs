// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! WindowManager::sendPaste from src/wm/window_manager.cpp.
use super::WindowManager;
use crate::wm::window::WindowHost;
use crate::{
    input::evdev_codes::{KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V},
    render::output_scheduler::monotonic_now,
    wm::types::WindowRole,
};
use lawn_toolkit::base::timer::Timer;
use std::time::{Duration, Instant};
const WAIT: Duration = Duration::from_millis(2000);
const POLL: Duration = Duration::from_millis(20);
impl WindowManager {
    /// Wait for keys/buttons held by the user, then send to the application
    /// that actually owns the keyboard. Never send to a borrowed/locked focus.
    pub fn send_paste(&self) {
        if !self.dispatcher.can_mutate_now() {
            let weak = self.this.clone();
            self.event_loop.post(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.send_paste();
                }
            });
            return;
        }
        let timer = self.paste_timer.get_or_init(|| {
            let timer = Timer::new(&self.event_loop);
            timer.set_interval(POLL);
            let weak = self.this.clone();
            timer.on_timeout(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.send_paste();
                }
            });
            timer
        });
        if !timer.is_active() {
            self.paste_deadline.set(Some(Instant::now() + WAIT));
        }
        let Some(seat) = self.seat.as_ref() else {
            timer.stop();
            return;
        };
        if !self.allows_activation() || self.paste_deadline.get().is_none_or(|d| Instant::now() > d)
        {
            timer.stop();
            return;
        }
        if !seat.pressed_keys().is_empty() || seat.pressed_buttons() != 0 {
            let _ = timer.start();
            return;
        }
        timer.stop();
        if seat.focus_is_borrowed() {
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
        seat.tap_keys(monotonic_now(), &codes);
    }
}
