// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source MenuBarBackdrop presentation, independently of the Wallpaper owner.
use crate::shell::wallpaper::{
    bar_backdrop::{Style, sample_color, style_for_sample},
    wallpaper::Wallpaper,
};
use lawn_toolkit::{
    base::signal::{Signal, Subscription},
    ui::geometry::Color,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Default)]
pub struct MenuBarBackdrop {
    valid: Cell<bool>,
    style: Cell<Style>,
    pub changed: Signal<()>,
    judgement: RefCell<Option<Subscription>>,
}
impl MenuBarBackdrop {
    pub fn follow(self: &Rc<Self>, wallpaper: Option<&Rc<Wallpaper>>) {
        self.judgement.borrow_mut().take();
        let Some(wallpaper) = wallpaper else {
            return;
        };
        let this = Rc::downgrade(self);
        let weak = Rc::downgrade(wallpaper);
        self.judgement
            .replace(Some(wallpaper.judgement_changed.connect(move |_| {
                if let (Some(this), Some(wallpaper)) = (this.upgrade(), weak.upgrade()) {
                    this.present(wallpaper.is_judged(), wallpaper.style());
                }
            })));
        self.present(wallpaper.is_judged(), wallpaper.style());
    }
    pub fn is_valid(&self) -> bool {
        self.valid.get()
    }
    pub fn use_light_foreground(&self) -> bool {
        self.style.get().use_light_foreground
    }
    pub fn mean_color(&self) -> Color {
        self.style.get().mean_color
    }
    pub fn style(&self) -> Style {
        self.style.get()
    }
    pub fn present(&self, valid: bool, style: Style) {
        if valid == self.valid.get() && style == self.style.get() {
            return;
        }
        self.valid.set(valid);
        self.style.set(style);
        self.changed.emit(());
    }
    pub fn set_color(&self, color: Color) {
        self.present(true, style_for_sample(sample_color(color)));
    }
    pub fn set_unavailable(&self) {
        self.present(false, Style::default());
    }
}
