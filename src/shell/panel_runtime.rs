// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source WindowRenderer owns a single scheduled pass for all output textures.
//! A registered window supplies its real toolkit backend; no alternate widget
//! renderer or Wayland transfer is introduced here.
use super::{
    shell_window_surface::ShellWindowSurface,
    window_renderer::{ShellWindowId, WindowRenderer, WindowRendererHost},
};
use crate::{
    backend::drm::scene_output_host::SceneDrawCallbacks,
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    render::{egl_renderer::EglRenderer, renderer::Renderer},
    toolkit::panel_texture::{PanelFrameBackend, PanelTexture},
};
use lawn_toolkit::{base::geometry::Rect, ui::theme::Theme};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

struct Panel {
    window: Weak<RefCell<ShellWindowSurface>>,
    texture: PanelTexture,
    backend: Box<dyn PanelFrameBackend>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.texture.release_render_resources(self.backend.as_mut());
    }
}
type Panels = RefCell<HashMap<ShellWindowId, Rc<RefCell<Panel>>>>;
type Requests = RefCell<Vec<ShellWindowId>>;
/// The actual shared toolkit PanelBatch must be supplied by its native host.
pub struct BatchHooks {
    pub begin: Rc<dyn Fn()>,
    pub end: Rc<dyn Fn()>,
}
struct BatchGuard(Rc<dyn Fn()>);
impl Drop for BatchGuard {
    fn drop(&mut self) {
        (self.0)();
    }
}
pub struct ShellPanelRuntime {
    dispatcher: SurfaceDispatcher,
    scheduler: RefCell<WindowRenderer>,
    panels: Panels,
    requests: Requests,
    theme: Rc<dyn Fn() -> Theme>,
    batch: BatchHooks,
}
impl ShellPanelRuntime {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        theme: Rc<dyn Fn() -> Theme>,
        batch: BatchHooks,
    ) -> Rc<Self> {
        Rc::new(Self {
            dispatcher,
            scheduler: RefCell::default(),
            panels: Panels::default(),
            requests: Requests::default(),
            theme,
            batch,
        })
    }
    /// The ShellWindow owner assigns its unique identity and releases before
    /// reuse; window lifetime remains with the original shell component.
    pub fn register(
        self: &Rc<Self>,
        id: ShellWindowId,
        window: &Rc<RefCell<ShellWindowSurface>>,
        backend: Box<dyn PanelFrameBackend>,
    ) -> bool {
        let mut panels = self.panels.borrow_mut();
        if panels.contains_key(&id) {
            return false;
        }
        let panel = Rc::new(RefCell::new(Panel {
            window: Rc::downgrade(window),
            texture: PanelTexture::default(),
            backend,
        }));
        let registration = Rc::downgrade(&panel);
        panels.insert(id, panel);
        drop(panels);
        let weak = Rc::downgrade(self);
        let embedded = window.borrow().embedded_window().clone();
        let mut embedded = embedded.borrow_mut();
        let mut previous = embedded.on_render_requested.take();
        embedded.on_render_requested = Some(Box::new(move || {
            if let Some(previous) = &mut previous {
                previous();
            }
            if let (Some(runtime), Some(registration)) = (weak.upgrade(), registration.upgrade()) {
                let current = runtime
                    .panels
                    .borrow()
                    .get(&id)
                    .is_some_and(|p| Rc::ptr_eq(p, &registration));
                if current {
                    runtime.request(id);
                }
            }
        }));
        if embedded.needs_render() {
            self.request(id);
        }
        true
    }
    pub fn request(&self, id: ShellWindowId) {
        if !self.panels.borrow().contains_key(&id) {
            return;
        }
        if !self.requests.borrow().contains(&id) {
            self.requests.borrow_mut().push(id);
        }
        // A render request can occur from within layout/paint, while an
        // output owns the tree. Do not recursively borrow that tree.
        self.dispatcher
            .mutate_when_idle(|tree| tree.schedule_repaint(false));
    }
    pub fn unregister(&self, id: ShellWindowId) {
        self.requests.borrow_mut().retain(|&queued| queued != id);
        self.panels.borrow_mut().remove(&id);
        if let Ok(mut scheduler) = self.scheduler.try_borrow_mut() {
            scheduler.cancel(id);
        }
    }
    fn bounds(&self, id: ShellWindowId) -> Rect {
        self.panels
            .borrow()
            .get(&id)
            .and_then(|p| p.try_borrow().ok().and_then(|p| p.window.upgrade()))
            .and_then(|w| w.try_borrow().ok().map(|w| w.drawn_bounds()))
            .unwrap_or_default()
    }
    pub fn has_pending_content(&self, viewport: Rect) -> bool {
        self.requests
            .borrow()
            .iter()
            .any(|&id| self.bounds(id).intersects(viewport))
            || self.scheduler.try_borrow().ok().is_some_and(|scheduler| {
                scheduler.has_pending_bounds(&viewport, |id| self.bounds(id))
            })
    }
    pub fn produce_content(&self, tree: &mut SurfaceHierarchy, renderer: &mut EglRenderer) {
        let mut scheduler = self.scheduler.borrow_mut();
        let mut host = FrameHost {
            runtime: self,
            tree,
        };
        host.drain(&mut scheduler);
        scheduler.produce_content(&mut host, renderer);
    }
    pub fn attach_callbacks(self: &Rc<Self>, callbacks: &mut SceneDrawCallbacks) {
        let weak = Rc::downgrade(self);
        callbacks.producer_pending = Some(Rc::new(move |viewport| {
            weak.upgrade()
                .is_some_and(|runtime| runtime.has_pending_content(viewport))
        }));
        let weak = Rc::downgrade(self);
        callbacks.produce_content = Some(Rc::new(move |tree, renderer| {
            if let Some(runtime) = weak.upgrade() {
                runtime.produce_content(tree, renderer);
            }
        }));
    }
}
struct FrameHost<'a> {
    runtime: &'a ShellPanelRuntime,
    tree: &'a mut SurfaceHierarchy,
}
impl FrameHost<'_> {
    fn drain(&mut self, scheduler: &mut WindowRenderer) {
        let requests = std::mem::take(&mut *self.runtime.requests.borrow_mut());
        for id in requests {
            if self.runtime.panels.borrow().contains_key(&id) {
                scheduler.schedule_render(self, id);
            }
        }
    }
}
impl WindowRendererHost for FrameHost<'_> {
    type Renderer = EglRenderer;
    fn schedule_repaint(&mut self) {
        // Each external and render-induced request already scheduled the
        // source repaint when it was queued. Draining must not duplicate it.
    }
    fn drawn_bounds(&self, id: ShellWindowId) -> Rect {
        self.runtime.bounds(id)
    }
    fn frame_time_ms(renderer: &EglRenderer) -> f64 {
        renderer.state().frame_time
    }
    fn with_panel_batch<T>(
        &mut self,
        renderer: &mut EglRenderer,
        produce: impl FnOnce(&mut Self, &mut EglRenderer) -> T,
    ) -> T {
        (self.runtime.batch.begin)();
        let _end = BatchGuard(self.runtime.batch.end.clone());
        produce(self, renderer)
    }
    fn produce_frame(
        &mut self,
        scheduler: &mut WindowRenderer,
        renderer: &mut EglRenderer,
        id: ShellWindowId,
        frame_time_ns: u64,
    ) {
        let panel = self.runtime.panels.borrow().get(&id).cloned();
        if let Some(panel) = panel {
            if let Ok(mut panel) = panel.try_borrow_mut() {
                if let Some(window) = panel.window.upgrade() {
                    if let Ok(window) = window.try_borrow() {
                        let Panel {
                            texture, backend, ..
                        } = &mut *panel;
                        window.produce_panel_frame(
                            self.tree,
                            renderer,
                            texture,
                            backend.as_mut(),
                            &(self.runtime.theme)(),
                            frame_time_ns,
                        );
                    }
                } else {
                    scheduler.cancel(id);
                }
            }
        } else {
            scheduler.cancel(id);
        }
        if !self.runtime.panels.borrow().contains_key(&id) {
            scheduler.cancel(id);
        }
        self.drain(scheduler);
    }
}
