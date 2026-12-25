// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::signal::Signal;
use std::cell::Cell;

/// The source Wayland and ScreenSaver service share a single count. Ignore
/// inhibitors while the session is blocked, without discarding their count.
#[derive(Default)]
pub struct IdleInhibition {
    count: Cell<usize>,
    ignored: Cell<bool>,
    pub inhibited_changed: Signal<()>,
    pub scene_changed: Signal<()>,
}
impl IdleInhibition {
    pub fn inhibited(&self) -> bool {
        self.count.get() != 0 && !self.ignored.get()
    }
    pub fn acquire(&self) {
        self.count.set(
            self.count
                .get()
                .checked_add(1)
                .expect("idle inhibitor count"),
        );
        if self.count.get() == 1 && !self.ignored.get() {
            self.inhibited_changed.emit(());
        }
    }
    pub fn release(&self) {
        self.count.set(
            self.count
                .get()
                .checked_sub(1)
                .expect("unbalanced idle inhibition"),
        );
        if self.count.get() == 0 && !self.ignored.get() {
            self.inhibited_changed.emit(());
        }
    }
    pub fn set_ignored(&self, ignored: bool) {
        let was = self.inhibited();
        self.ignored.set(ignored);
        if self.inhibited() != was {
            self.inhibited_changed.emit(());
        }
    }
}
