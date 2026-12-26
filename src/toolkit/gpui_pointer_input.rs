// Copyright 2022 - 2025 Zed Industries, Inc.
// Copyright 2026 Longbridge.
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: Apache-2.0
//
// Native input mapping adapted from gpui-fast-linux 0.1.24
// src/linux/platform.rs and src/linux/wayland/client.rs.
// See LICENSE.gpui-fast-linux.
//
//! Actual GPUI platform pointer-event adapter for source ShellPointer. Seat
//! already owns targeting, grab, constraints, device settings and cursor.
//! This state belongs to the real native PlatformWindow, not a second input
//! source. Only delivered events enter it; never synthesize touch or presses.
use super::gpui_input::modifiers;
use crate::input::types::{ButtonFlag, ButtonFlags, Timestamp};
use gpui::{
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px,
};
use lawn_toolkit::{
    base::geometry::PointF,
    ui::event::{MouseButton as SourceButton, SHIFT_MODIFIER, ScrollEvent as SourceScroll},
};

const DOUBLE_CLICK_INTERVAL_NS: Timestamp = 400_000_000;
const DOUBLE_CLICK_DISTANCE: f32 = 5.0;
const SCROLL_LINES: f32 = 3.0;
const CONTINUOUS_SCROLL_FACTOR: f32 = 3.0;

#[derive(Clone, Copy)]
struct Click {
    timestamp: Timestamp,
    position: Point<Pixels>,
    button: MouseButton,
    count: usize,
}
fn position(local: PointF) -> Option<Point<Pixels>> {
    let x = local.x as f32;
    let y = local.y as f32;
    (x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}
fn source_button(button: SourceButton) -> Option<(MouseButton, ButtonFlags)> {
    Some(match button {
        SourceButton::Left => (MouseButton::Left, ButtonFlag::LeftButton as u32),
        SourceButton::Right => (MouseButton::Right, ButtonFlag::RightButton as u32),
        SourceButton::Middle => (MouseButton::Middle, ButtonFlag::MiddleButton as u32),
        // Source ShellInput's delegate exposes these three buttons only,
        // not the public Wayland client's optional navigation events.
        SourceButton::Back | SourceButton::Forward => return None,
    })
}
fn button_flag(button: MouseButton) -> ButtonFlags {
    match button {
        MouseButton::Left => ButtonFlag::LeftButton as u32,
        MouseButton::Right => ButtonFlag::RightButton as u32,
        MouseButton::Middle => ButtonFlag::MiddleButton as u32,
        MouseButton::Navigate(_) => 0,
    }
}

/// Store with the actual embedded GPUI PlatformWindow. Native Fast has one
/// last-pressed mouse button for MouseMove/Exit and one click sequence; a
/// window that retires must not carry a partial click into its replacement.
#[derive(Default)]
pub struct GpuiPointerInput {
    location: Option<Point<Pixels>>,
    pressed_button: Option<MouseButton>,
    delivered_buttons: ButtonFlags,
    click: Option<Click>,
}
impl GpuiPointerInput {
    /// Real Seat Enter supplies local coordinates but no synthetic press.
    /// Native Fast issues a MouseMove on Enter so hover is established even
    /// when there is no subsequent physical motion.
    pub fn enter(&mut self, local: PointF, flags: u32) -> Option<PlatformInput> {
        let position = position(local)?;
        if self.location.is_some() {
            return None; // actual repeated focus already entered
        }
        self.location = Some(position);
        self.pressed_button = None;
        self.delivered_buttons = 0;
        Some(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: modifiers(flags),
        }))
    }
    pub fn motion(
        &mut self,
        _: Timestamp,
        local: PointF,
        buttons: ButtonFlags,
        flags: u32,
    ) -> Option<PlatformInput> {
        self.location?;
        let position = position(local)?;
        self.location = Some(position);
        // The source flags describe buttons this exact host has received.
        // They may withdraw a held button, never manufacture a new press.
        if self.delivered_buttons & !buttons != 0 {
            self.click = None; // source withdrew a partial button lifetime
        }
        self.delivered_buttons &= buttons;
        self.pressed_button = self
            .pressed_button
            .filter(|button| self.delivered_buttons & button_flag(*button) != 0);
        Some(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: self.pressed_button,
            modifiers: modifiers(flags),
        }))
    }
    pub fn button(
        &mut self,
        timestamp: Timestamp,
        local: PointF,
        source: SourceButton,
        pressed: bool,
        flags: u32,
        first_mouse: bool,
    ) -> Option<PlatformInput> {
        self.location?;
        let position = position(local)?;
        let (button, bit) = source_button(source)?;
        if pressed {
            if self.delivered_buttons & bit != 0 {
                return None; // not a new actual button lifetime
            }
            self.location = Some(position);
            let valid_time =
                timestamp >= 0 && self.click.is_none_or(|last| timestamp >= last.timestamp);
            let count = self
                .click
                .filter(|last| {
                    valid_time
                        && timestamp
                            .checked_sub(last.timestamp)
                            .is_some_and(|elapsed| (0..DOUBLE_CLICK_INTERVAL_NS).contains(&elapsed))
                        && last.button == button
                        && (position.x - last.position.x).abs() <= px(DOUBLE_CLICK_DISTANCE)
                        && (position.y - last.position.y).abs() <= px(DOUBLE_CLICK_DISTANCE)
                })
                .map_or(1, |last| last.count.saturating_add(1));
            // Invalid sample data cannot seed a subsequent double-click.
            self.click = valid_time.then_some(Click {
                timestamp,
                position,
                button,
                count,
            });
            self.delivered_buttons |= bit;
            self.pressed_button = Some(button);
            Some(PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers: modifiers(flags),
                click_count: count,
                first_mouse,
            }))
        } else {
            if self.delivered_buttons & bit == 0 {
                return None; // old press belonged to another host
            }
            self.location = Some(position);
            self.delivered_buttons &= !bit;
            // Fast's native pointer state has one pressed_button and clears
            // it on release; do not infer another from the remaining flags.
            self.pressed_button = None;
            Some(PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers: modifiers(flags),
                click_count: self.click.map_or(1, |click| click.count),
            }))
        }
    }
    /// Native ordinary hover leave preserves a completed click sequence.
    /// A still-held press was interrupted (source implicit grab prevents an
    /// ordinary leave while held); do not continue that partial click.
    pub fn leave(&mut self, flags: u32) -> Option<PlatformInput> {
        self.finish(flags, false)
    }
    /// Explicit session/input authority withdrawal or native owner retire.
    /// Clear a sequence even if it held no button, and never synthesize Up.
    pub fn cancel(&mut self, flags: u32) -> Option<PlatformInput> {
        self.finish(flags, true)
    }
    fn finish(&mut self, flags: u32, cancelled: bool) -> Option<PlatformInput> {
        if cancelled || self.delivered_buttons != 0 {
            self.click = None;
        }
        self.delivered_buttons = 0;
        let button = self.pressed_button.take();
        let position = self.location.take()?;
        Some(PlatformInput::MouseExited(MouseExitEvent {
            position,
            pressed_button: button,
            modifiers: modifiers(flags),
        }))
    }
    pub fn scroll(&self, event: SourceScroll) -> Option<PlatformInput> {
        let position = self.location?;
        let shift = event.modifiers & SHIFT_MODIFIER != 0;
        let (delta, phase) = if event.stop {
            // Source ShellInput supplies a real finger-axis stop. Preserve its
            // termination signal, not a fabricated displacement or touch.
            (
                ScrollDelta::Pixels(point(px(0.), px(0.))),
                TouchPhase::Ended,
            )
        } else if event.precise {
            // Native Fast scales continuous native axis values by 3. The
            // source libinput device has already applied the user's natural
            // scroll preference; just convert to GPUI's opposite sign.
            let x = -(event.delta_x as f32) * CONTINUOUS_SCROLL_FACTOR;
            let y = -(event.delta_y as f32) * CONTINUOUS_SCROLL_FACTOR;
            let (x, y) = if shift { (x + y, 0.) } else { (x, y) };
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            (ScrollDelta::Pixels(point(px(x), px(y))), TouchPhase::Moved)
        } else {
            // This source supplies the exact wheel value120. Never add its
            // legacy axis distance as well (would double-scroll a notch).
            let x = -(event.value120_x as f32 / 120.) * SCROLL_LINES;
            let y = -(event.value120_y as f32 / 120.) * SCROLL_LINES;
            let (x, y) = if shift { (x + y, 0.) } else { (x, y) };
            (ScrollDelta::Lines(point(x, y)), TouchPhase::Moved)
        };
        Some(PlatformInput::Scroll(ScrollEvent {
            position,
            delta,
            modifiers: modifiers(event.modifiers),
            touch_phase: phase,
            source: ScrollSource::Pointer,
        }))
    }
}
