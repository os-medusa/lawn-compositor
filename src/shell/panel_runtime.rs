// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source WindowRenderer owns a single scheduled pass for all output textures.
//! A registered window supplies its real toolkit backend; no alternate widget
//! renderer or Wayland transfer is introduced here.
use super::{
    shell_window_surface::{PanelFrameEvent, PanelFrameSource, ShellWindowSurface},
    window_renderer::{ShellWindowId, WindowRenderer, WindowRendererHost},
};
use crate::{
    backend::drm::scene_output_host::{NativeFrameRenderer, SceneDrawCallbacks},
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    render::renderer::Renderer,
    toolkit::panel_texture::{PanelFrameBackend, PanelTexture},
};
use lawn_toolkit::{
    base::{geometry::Rect, signal::Subscription},
    ui::theme::Theme,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    marker::PhantomData,
    rc::{Rc, Weak},
};

struct Panel {
    window: Weak<RefCell<ShellWindowSurface>>,
    texture: PanelTexture,
    backend: Box<dyn PanelFrameBackend>,
    lifecycle: Option<Subscription>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if self.lifecycle.take().is_some() {
            self.texture.release_render_resources(self.backend.as_mut());
        }
    }
}
/// Actual source demand latch, separate from the mutable producer resource
/// borrow. A layout/render callback may request new work or change source
/// bounds while another frame owns PanelTexture. Geometry remains in the
/// original weak ShellWindowState; only the last routed wake is retained.
struct RegisteredPanel {
    source: PanelFrameSource,
    panel: RefCell<Panel>,
    pending: Cell<bool>,
    routed_bounds: Cell<Rect>,
    wake_queued: Cell<bool>,
}
/// Exact registration token, including its generation. Used by a deferred
/// host owner to avoid unregistering a replacement at the same numeric ID.
#[cfg_attr(not(feature = "gpui-content"), allow(dead_code))]
pub(crate) struct PanelRegistration {
    id: ShellWindowId,
    panel: Weak<RegisteredPanel>,
}
type Panels = RefCell<HashMap<ShellWindowId, Rc<RegisteredPanel>>>;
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
    cancellations: Requests,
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
            cancellations: Requests::default(),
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
        self.register_owned(id, window, backend).is_some()
    }
    pub(crate) fn register_owned(
        self: &Rc<Self>,
        id: ShellWindowId,
        window: &Rc<RefCell<ShellWindowSurface>>,
        backend: Box<dyn PanelFrameBackend>,
    ) -> Option<PanelRegistration> {
        if self.panels.borrow().contains_key(&id) {
            return None;
        }
        let Ok(surface) = window.try_borrow() else {
            return None;
        };
        let panel = Rc::new(RegisteredPanel {
            source: surface.panel_frame_source(),
            panel: RefCell::new(Panel {
                window: Rc::downgrade(window),
                texture: PanelTexture::default(),
                backend,
                lifecycle: None,
            }),
            pending: Cell::new(false),
            routed_bounds: Cell::default(),
            wake_queued: Cell::new(false),
        });
        let registration = Rc::downgrade(&panel);
        let registered = registration.clone();
        let weak = Rc::downgrade(self);
        let Some(lifecycle) = surface.connect_panel_frames(&self.dispatcher, move |event| {
            if let (Some(runtime), Some(registration)) = (weak.upgrade(), registration.upgrade()) {
                if runtime.is_current(id, &registration) {
                    match event {
                        PanelFrameEvent::Schedule => runtime.request(id),
                        PanelFrameEvent::BoundsChanged => runtime.reroute_if_pending(&registration),
                        PanelFrameEvent::Cancel => runtime.cancel(id),
                        PanelFrameEvent::Retire => runtime.unregister(id),
                    }
                }
            }
        }) else {
            return None;
        };
        panel.panel.borrow_mut().lifecycle = Some(lifecycle);
        self.panels.borrow_mut().insert(id, panel);
        if surface.shown() {
            // Late attachment of the actual host producer to a shown
            // surface must not depend on a previously consumed latch.
            self.request(id);
        }
        Some(PanelRegistration {
            id,
            panel: registered,
        })
    }
    #[cfg(feature = "gpui-content")]
    pub(crate) fn is_registered(&self, registration: &PanelRegistration) -> bool {
        registration
            .panel
            .upgrade()
            .is_some_and(|panel| self.is_current(registration.id, &panel))
    }
    #[cfg(feature = "gpui-content")]
    pub(crate) fn unregister_registered(&self, registration: &PanelRegistration) {
        if self.is_registered(registration) {
            self.unregister(registration.id);
        }
    }
    pub fn request(&self, id: ShellWindowId) {
        let Some(registration) = self.panels.borrow().get(&id).cloned() else {
            return;
        };
        if !registration.source.shown() {
            // Source show explicitly schedules the first visible frame.
            return;
        }
        if !registration.pending.replace(true) {
            self.requests.borrow_mut().push(id);
            registration.routed_bounds.set(Rect::default());
        }
        self.reroute_if_pending(&registration);
    }
    fn reroute_if_pending(&self, registration: &Rc<RegisteredPanel>) {
        if !registration.pending.get() {
            return;
        }
        let bounds = registration.source.drawn_bounds();
        if registration.routed_bounds.replace(bounds) == bounds
            || bounds.is_empty()
            || registration.wake_queued.replace(true)
        {
            return;
        }
        // One source wake for a newly pending producer or changed bounds.
        // Coalesce intermediate geometry updates inside this actual source
        // transaction. The common output-local FrameDemand gate reads the
        // final actual bounds, not the captured intermediate rectangle.
        let weak = Rc::downgrade(registration);
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(registration) = weak.upgrade() {
                registration.wake_queued.set(false);
                if registration.pending.get() && !registration.source.drawn_bounds().is_empty() {
                    tree.schedule_repaint(false);
                }
            }
        });
    }
    fn is_current(&self, id: ShellWindowId, registration: &Rc<RegisteredPanel>) -> bool {
        self.panels
            .borrow()
            .get(&id)
            .is_some_and(|p| Rc::ptr_eq(p, registration))
    }
    fn cancel(&self, id: ShellWindowId) {
        if let Some(registration) = self.panels.borrow().get(&id) {
            registration.pending.set(false);
            registration.routed_bounds.set(Rect::default());
        }
        self.requests.borrow_mut().retain(|&queued| queued != id);
        if let Ok(mut scheduler) = self.scheduler.try_borrow_mut() {
            scheduler.cancel(id);
        } else if !self.cancellations.borrow().contains(&id) {
            // Rendering can destroy/hide another window. Drain cancellation
            // before subsequent requests, including a newly assigned owner
            // at the same numeric identity (never revive the old pass).
            self.cancellations.borrow_mut().push(id);
        }
    }
    pub fn unregister(&self, id: ShellWindowId) {
        self.cancel(id);
        let removed = self.panels.borrow_mut().remove(&id);
        // Backend release may call into the owner; never keep the map
        // borrowed while dropping native GPU resources.
        drop(removed);
    }
    fn bounds(&self, id: ShellWindowId) -> Rect {
        self.panels
            .borrow()
            .get(&id)
            .map_or_else(Rect::default, |panel| panel.source.drawn_bounds())
    }
    pub fn has_pending_content(&self, viewport: Rect) -> bool {
        self.panels
            .borrow()
            .values()
            .any(|panel| panel.pending.get() && panel.source.drawn_bounds().intersects(viewport))
    }
    pub fn produce_content<R: Renderer>(&self, tree: &mut SurfaceHierarchy, renderer: &mut R) {
        let viewport = renderer.state().output_context().logical_viewport;
        if !self.has_pending_content(viewport) {
            return;
        }
        let Ok(mut scheduler) = self.scheduler.try_borrow_mut() else {
            return;
        };
        let mut host = FrameHost {
            runtime: self,
            tree,
            renderer: PhantomData::<fn(&mut R)>,
        };
        host.drain(&mut scheduler);
        scheduler.produce_content_for_viewport(&mut host, renderer, viewport);
    }
    /// All native outputs share the selected renderer owner and this one
    /// source pass. Its existing PanelTexture chooses native GL sharing or
    /// uploads retained CPU content through the actual selected renderer.
    pub fn attach_callbacks<R: NativeFrameRenderer>(
        self: &Rc<Self>,
        callbacks: &mut SceneDrawCallbacks<R>,
    ) {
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
struct FrameHost<'a, R: Renderer> {
    runtime: &'a ShellPanelRuntime,
    tree: &'a mut SurfaceHierarchy,
    renderer: PhantomData<fn(&mut R)>,
}
impl<R: Renderer> FrameHost<'_, R> {
    fn drain(&mut self, scheduler: &mut WindowRenderer) {
        let cancellations = std::mem::take(&mut *self.runtime.cancellations.borrow_mut());
        for id in cancellations {
            scheduler.cancel(id);
        }
        let requests = std::mem::take(&mut *self.runtime.requests.borrow_mut());
        for id in requests {
            if self.runtime.panels.borrow().contains_key(&id) {
                scheduler.schedule_render(self, id);
            }
        }
    }
}
impl<R: Renderer> WindowRendererHost for FrameHost<'_, R> {
    type Renderer = R;
    fn schedule_repaint(&mut self) {
        // Each external and render-induced request already scheduled the
        // source repaint when it was queued. Draining must not duplicate it.
    }
    fn drawn_bounds(&self, id: ShellWindowId) -> Rect {
        self.runtime.bounds(id)
    }
    fn frame_time_ms(renderer: &R) -> f64 {
        renderer.state().frame_time
    }
    fn with_panel_batch<T>(
        &mut self,
        renderer: &mut R,
        produce: impl FnOnce(&mut Self, &mut R) -> T,
    ) -> T {
        (self.runtime.batch.begin)();
        let _end = BatchGuard(self.runtime.batch.end.clone());
        produce(self, renderer)
    }
    fn produce_frame(
        &mut self,
        scheduler: &mut WindowRenderer,
        renderer: &mut R,
        id: ShellWindowId,
        frame_time_ns: u64,
    ) {
        let registration = self.runtime.panels.borrow().get(&id).cloned();
        if let Some(registration) = registration {
            // The actual demand is consumed by this source producer once.
            // Invalidation during its render can enqueue one new generation.
            if !registration.pending.replace(false) {
                scheduler.cancel(id);
                self.drain(scheduler);
                return;
            }
            if let Ok(mut panel) = registration.panel.try_borrow_mut() {
                if let Some(window) = panel.window.upgrade() {
                    if let Ok(window) = window.try_borrow() {
                        let Panel {
                            texture, backend, ..
                        } = &mut *panel;
                        window.produce_registered_panel_frame(
                            self.tree,
                            renderer,
                            texture,
                            backend.as_mut(),
                            &(self.runtime.theme)(),
                            frame_time_ns,
                            || self.runtime.is_current(id, &registration),
                        );
                    } else {
                        self.runtime.request(id);
                    }
                } else {
                    self.runtime.unregister(id);
                }
            } else {
                self.runtime.request(id);
            }
        } else {
            scheduler.cancel(id);
        }
        self.drain(scheduler);
    }
}
