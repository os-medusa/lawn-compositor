// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source WM-side DockPreferences; watches the existing shared shell.conf.
//! The owner supplies the path explicitly (tests never read host settings).
use super::{dock_layout_manager::DockAutoHideBehavior, window_manager::WindowManager};
use crate::{compositor::sub_surface::SurfaceHierarchy, scene::animation_types::MinimizeEffect};
use lawn_toolkit::base::{file_watcher::FileWatch, settings::Settings};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
};
fn behavior_from_setting(visibility: i32) -> DockAutoHideBehavior {
    match visibility {
        1 => DockAutoHideBehavior::Always,
        2 => DockAutoHideBehavior::WhenObstructed,
        _ => DockAutoHideBehavior::Never,
    }
}
pub struct DockPreferences {
    manager: Weak<WindowManager>,
    settings: RefCell<Settings>,
    watch: RefCell<Option<FileWatch>>,
}
impl DockPreferences {
    pub fn new(manager: &Rc<WindowManager>, path: PathBuf) -> Rc<Self> {
        let this = Rc::new(Self {
            manager: Rc::downgrade(manager),
            settings: RefCell::new(Settings::new(path.clone())),
            watch: RefCell::default(),
        });
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let weak = Rc::downgrade(&this);
        let dispatcher = manager.surface_dispatcher();
        let watch = FileWatch::file(manager.event_loop(), &path, move || {
            let weak = weak.clone();
            dispatcher.mutate_when_idle(move |t| {
                if let Some(this) = weak.upgrade() {
                    this.reload(t);
                }
            });
        })
        .ok();
        this.watch.replace(watch);
        let weak = Rc::downgrade(&this);
        manager.surface_dispatcher().mutate_when_idle(move |t| {
            if let Some(this) = weak.upgrade() {
                this.reload(t);
            }
        });
        this
    }
    pub fn reload(&self, t: &mut SurfaceHierarchy) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let (behavior, above, effect) = {
            let mut s = self.settings.borrow_mut();
            s.reload();
            (
                behavior_from_setting(s.int_value("Dock/Visibility", 0) as i32),
                s.bool_value("Dock/MinimizedArea", true),
                MinimizeEffect::from_int(
                    s.int_value("Dock/MinimizeEffect", MinimizeEffect::Scale as i64) as i32,
                ),
            )
        };
        manager.dock_layout().set_behavior(t, behavior);
        manager.set_dock_transitions_above_panels(t, above);
        manager.set_minimize_effect(effect);
    }
    pub fn watch_active(&self) -> bool {
        self.watch
            .borrow()
            .as_ref()
            .is_some_and(FileWatch::is_active)
    }
}
