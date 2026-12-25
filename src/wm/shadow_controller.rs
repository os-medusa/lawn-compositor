// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ui/wm/core/shadow_controller.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    shadow_controller_delegate::ShadowControllerDelegate,
    shadow_types::ShadowElevation,
    types::WindowStateType,
    window::{Window, WindowObserverId},
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
    window_observer::WindowObserver,
    window_shadow::{ShadowProvider, WindowShadow},
};
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
struct Entry {
    window: Weak<Window>,
    observer: WindowObserverId,
    shadow: Rc<dyn WindowShadow>,
}
pub struct ShadowController {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    provider: Option<Rc<dyn ShadowProvider>>,
    delegate: Option<Rc<dyn ShadowControllerDelegate>>,
    shadows: RefCell<BTreeMap<u64, Entry>>,
}
impl ShadowController {
    pub fn new(
        manager: &Rc<WindowManager>,
        provider: Option<Rc<dyn ShadowProvider>>,
        delegate: Option<Rc<dyn ShadowControllerDelegate>>,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            manager_observer: Cell::new(None),
            provider,
            delegate,
            shadows: RefCell::default(),
        });
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(manager.add_observer(&observer)));
        manager.surface_dispatcher().read(|t| {
            for w in manager.windows() {
                this.add(t, &w);
            }
        });
        this
    }
    pub fn shadow_for_window(&self, w: &Window) -> Option<Rc<dyn WindowShadow>> {
        self.shadows.borrow().get(&w.id()).map(|e| e.shadow.clone())
    }
    pub fn elevation_for_window(&self, t: &SurfaceHierarchy, w: &Window) -> ShadowElevation {
        self.delegate
            .as_ref()
            .filter(|d| d.should_show_shadow_for_window(t, w))
            .map(|d| d.elevation_for_window(w))
            .unwrap_or_default()
    }
    fn add(&self, t: &SurfaceHierarchy, w: &Rc<Window>) {
        if self.shadows.borrow().contains_key(&w.id()) {
            return;
        }
        let (Some(shadow), Some(this)) = (
            self.provider.as_ref().and_then(|p| p.create_shadow(t, w)),
            self.this.upgrade(),
        ) else {
            return;
        };
        shadow.stack_at_bottom();
        let observer: Rc<dyn WindowObserver> = this;
        self.shadows.borrow_mut().insert(
            w.id(),
            Entry {
                window: w.reference(),
                observer: w.add_observer(&observer),
                shadow,
            },
        );
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn remove(&self, w: &Window) {
        let entry = self.shadows.borrow_mut().remove(&w.id());
        if let Some(e) = entry {
            w.remove_observer(e.observer);
            e.shadow.detach();
        }
    }
    pub fn handle_possible_shadow_visibility_change(&self, t: &SurfaceHierarchy, w: &Window) {
        if let Some(shadow) = self.shadow_for_window(w) {
            shadow.set_content_bounds(t, w.bounds());
            shadow.set_elevation(t, self.elevation_for_window(t, w));
            shadow.set_opacity(w.shadow_opacity());
        }
    }
}
impl WindowManagerObserver for ShadowController {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(w) = self.manager.upgrade().and_then(|m| m.window_by_id(w.id())) {
            self.add(t, &w);
        }
    }
    fn on_window_removed(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.remove(w);
    }
}
impl WindowObserver for ShadowController {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: WindowStateType,
    ) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_content_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_drag_state_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_client_decoration_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.handle_possible_shadow_visibility_change(t, w);
    }
    fn on_window_shadow_opacity_changed(&self, _: &mut SurfaceHierarchy, w: &Window) {
        if let Some(shadow) = self.shadow_for_window(w) {
            shadow.set_opacity(w.shadow_opacity());
        }
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(shadow) = self.shadow_for_window(w) {
            shadow.stack_at_bottom();
        }
        self.handle_possible_shadow_visibility_change(t, w);
    }
}
impl Drop for ShadowController {
    fn drop(&mut self) {
        if let (Some(manager), Some(id)) = (self.manager.upgrade(), self.manager_observer.take()) {
            manager.remove_observer(id);
        }
        for (_, e) in std::mem::take(self.shadows.get_mut()) {
            if let Some(w) = e.window.upgrade() {
                w.remove_observer(e.observer);
            }
            e.shadow.detach();
        }
    }
}
