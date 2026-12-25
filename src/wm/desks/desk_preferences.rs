// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: ash/wm/desks/desks_restore_util.cc, revision 8abbac30b9cf2fe976422c58c000c94685648b65.
use super::{
    Desk, DesksController, DesksCreationRemovalSource::DesksRestore, DesksObserver,
    DesksSwitchSource::DeskRestored, desks_controller::MAX_DESKS,
};
use crate::{compositor::sub_surface::SurfaceHierarchy, core::preferences::preferences_file};
use lawn_toolkit::base::settings::Settings;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
};
pub struct DeskPreferences {
    desks: Weak<DesksController>,
    settings: RefCell<Settings>,
}
impl DeskPreferences {
    pub fn new(t: &mut SurfaceHierarchy, d: &Rc<DesksController>) -> Rc<Self> {
        Self::with_file(t, d, preferences_file("compositor"))
    }
    pub fn with_file(
        t: &mut SurfaceHierarchy,
        d: &Rc<DesksController>,
        path: impl Into<PathBuf>,
    ) -> Rc<Self> {
        let s = Settings::new(path);
        let count = (s.int_value("Desks/Count", 1) as i32).clamp(1, MAX_DESKS as i32);
        let names = s.string_list_value("Desks/Names", &[]);
        while (d.desks().len() as i32) < count {
            d.new_desk(DesksRestore, "");
        }
        for (i, name) in names.iter().take(count as usize).enumerate() {
            if !name.is_empty() {
                if let Some(desk) = d.desk_at(i as i32) {
                    d.set_desk_name(&desk, name);
                }
            }
        }
        if let Some(desk) = d.desk_at(s.int_value("Desks/Active", 0) as i32) {
            d.activate_desk(t, &desk, DeskRestored);
        }
        let p = Rc::new(Self {
            desks: Rc::downgrade(d),
            settings: RefCell::new(s),
        });
        let o: Rc<dyn DesksObserver> = p.clone();
        d.add_observer(&o);
        p
    }
    fn save(&self) {
        let Some(d) = self.desks.upgrade() else {
            return;
        };
        let names: Vec<_> = d
            .desks()
            .iter()
            .map(|v| {
                if v.is_name_set_by_user() {
                    v.name()
                } else {
                    String::new()
                }
            })
            .collect();
        let mut s = self.settings.borrow_mut();
        s.set_int("Desks/Count", names.len() as i32);
        s.set_int("Desks/Active", d.active_desk_index());
        s.set_string_list("Desks/Names", &names);
        let _ = s.sync();
    }
}
impl DesksObserver for DeskPreferences {
    fn on_desk_added(&self, _: &Desk) {
        self.save()
    }
    fn on_desk_removed(&self, _: &Desk) {
        self.save()
    }
    fn on_desk_reordered(&self, _: i32, _: i32) {
        self.save()
    }
    fn on_desk_activation_changed(&self, _: &Desk, _: &Desk) {
        self.save()
    }
    fn on_desk_name_changed(&self, _: &Desk) {
        self.save()
    }
}
