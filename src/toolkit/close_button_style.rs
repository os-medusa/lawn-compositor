// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Source toolkit/close_button_style.h
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CloseButtonColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}
impl CloseButtonColor {
    const fn white(a: f64) -> Self {
        Self {
            red: 1.,
            green: 1.,
            blue: 1.,
            alpha: a,
        }
    }
    const fn black(a: f64) -> Self {
        Self {
            red: 0.,
            green: 0.,
            blue: 0.,
            alpha: a,
        }
    }
    pub fn toolkit_color(self) -> lawn_toolkit::ui::geometry::Color {
        let channel = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
        lawn_toolkit::ui::geometry::Color {
            r: channel(self.red),
            g: channel(self.green),
            b: channel(self.blue),
            a: channel(self.alpha),
        }
    }
}
pub const fn close_button_fill(dark: bool, pressed: bool, raised: bool) -> CloseButtonColor {
    if pressed {
        CloseButtonColor::black(if dark { 0.18 } else { 0.10 })
    } else if raised {
        CloseButtonColor::white(if dark { 0.20 } else { 0.55 })
    } else {
        CloseButtonColor::white(if dark { 0.10 } else { 0.30 })
    }
}
pub const fn close_button_border(dark: bool) -> CloseButtonColor {
    if dark {
        CloseButtonColor::white(0.12)
    } else {
        CloseButtonColor::black(0.07)
    }
}
pub const CLOSE_BUTTON_BLUR_SIGMA: f64 = 14.;
pub const CLOSE_BUTTON_GLASS_ALPHA: f64 = 0.6;
