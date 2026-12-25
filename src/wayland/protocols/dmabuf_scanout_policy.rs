// SPDX-License-Identifier: BSD-3-Clause
//! Source DmaBufScanoutPolicy: the actual WM fullscreen state is the
//! feedback candidate hint. This policy does not promise direct scanout.
use super::dmabuf_feedback_manager::DmaBufFeedbackManager;
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    wm::{
        types::WindowStateType,
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};
pub struct DmaBufScanoutPolicy {
    this: Weak<Self>,
    feedback: Weak<DmaBufFeedbackManager>,
    manager: Weak<WindowManager>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    windows: RefCell<BTreeMap<u64, (Weak<Window>, WindowObserverId)>>,
}
impl DmaBufScanoutPolicy {
    pub fn new(
        feedback: &Rc<DmaBufFeedbackManager>,
        manager: &Rc<WindowManager>,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            feedback: Rc::downgrade(feedback),
            manager: Rc::downgrade(manager),
            manager_observer: Cell::new(None),
            windows: RefCell::default(),
        });
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(manager.add_observer(&observer)));
        manager.surface_dispatcher().mutate(|t| {
            for w in manager.windows() {
                this.add(t, &w);
            }
        })?;
        Ok(this)
    }
    fn apply(&self, t: &mut SurfaceHierarchy, w: &Window, removed: bool) {
        if let (Some(feedback), Some(root)) = (self.feedback.upgrade(), w.root_surface()) {
            feedback.set_scanout_candidate(
                t,
                root,
                !removed && w.state_type() == WindowStateType::Fullscreen,
            );
        }
    }
    fn add(&self, t: &mut SurfaceHierarchy, w: &Rc<Window>) {
        if self.windows.borrow().contains_key(&w.id()) {
            return;
        }
        if let Some(this) = self.this.upgrade() {
            let observer: Rc<dyn WindowObserver> = this;
            self.windows
                .borrow_mut()
                .insert(w.id(), (Rc::downgrade(w), w.add_observer(&observer)));
            self.apply(t, w, false);
        }
    }
    fn remove(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some((_, id)) = self.windows.borrow_mut().remove(&w.id()) {
            w.remove_observer(id);
            self.apply(t, w, true);
        }
    }
}
impl WindowManagerObserver for DmaBufScanoutPolicy {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(w) = self.manager.upgrade().and_then(|m| m.window_by_id(w.id())) {
            self.add(t, &w);
        }
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.remove(t, w);
    }
}
impl WindowObserver for DmaBufScanoutPolicy {
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: WindowStateType,
    ) {
        self.apply(t, w, false);
    }
}
impl Drop for DmaBufScanoutPolicy {
    fn drop(&mut self) {
        if let (Some(manager), Some(id)) = (self.manager.upgrade(), self.manager_observer.take()) {
            manager.remove_observer(id);
        }
        for (_, (w, id)) in std::mem::take(self.windows.get_mut()) {
            if let Some(w) = w.upgrade() {
                w.remove_observer(id);
            }
        }
    }
}
