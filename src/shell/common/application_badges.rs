// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Core of original Unity LauncherEntry state. The D-Bus adapter is separate.
use lawn_toolkit::base::signal::Signal;
use std::{cell::RefCell, collections::BTreeMap};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeInteger {
    I64(i64),
    I32(i32),
    U32(u32),
    U64(u64),
}
impl BadgeInteger {
    pub fn value(self) -> i64 {
        match self {
            Self::I64(v) => v,
            Self::I32(v) => i64::from(v),
            Self::U32(v) => i64::from(v),
            Self::U64(v) => v.min(i64::MAX as u64) as i64,
        }
    }
}
#[derive(Default)]
struct Entry {
    count: i64,
    visible: bool,
    sender: String,
}
impl Entry {
    fn shown(&self) -> i64 {
        if self.visible && self.count > 0 {
            self.count
        } else {
            0
        }
    }
}
#[derive(Default)]
pub struct ApplicationBadges {
    entries: RefCell<BTreeMap<String, Entry>>,
    pub changed: Signal<()>,
}
impl ApplicationBadges {
    pub fn desktop_id(uri: &str) -> &str {
        uri.strip_prefix("application://")
            .map_or("", |id| id.strip_suffix(".desktop").unwrap_or(id))
    }
    pub fn count(&self, desktop_id: &str) -> i64 {
        self.entries
            .borrow()
            .get(&desktop_id.to_ascii_lowercase())
            .map_or(0, Entry::shown)
    }
    /// A valid decoded LauncherEntry Update: absent or wrong-type properties
    /// are None, just as in the original VariantMap conversion.
    pub fn update(
        &self,
        sender: &str,
        uri: &str,
        count: Option<BadgeInteger>,
        visible: Option<bool>,
    ) {
        let id = Self::desktop_id(uri);
        if id.is_empty() {
            return;
        }
        let changed = {
            let mut entries = self.entries.borrow_mut();
            let entry = entries.entry(id.to_ascii_lowercase()).or_default();
            let before = entry.shown();
            entry.sender = sender.to_owned();
            if let Some(count) = count {
                entry.count = count.value();
            }
            if let Some(visible) = visible {
                entry.visible = visible;
            }
            before != entry.shown()
        };
        if changed {
            self.changed.emit(());
        }
    }
    /// Called for NameOwnerChanged on a disappearing unique name.
    pub fn sender_vanished(&self, sender: &str) {
        let mut changed = false;
        self.entries.borrow_mut().retain(|_, entry| {
            if entry.sender != sender {
                true
            } else {
                changed |= entry.shown() > 0;
                false
            }
        });
        if changed {
            self.changed.emit(());
        }
    }
}
