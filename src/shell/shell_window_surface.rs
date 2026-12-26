// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ShellWindow's compositor role, metadata, surface and lifetime.
// The existing frame path supplies the actual panel buffer; no fake view.
use super::{
    shell_cursor::{ShellCursor, ShellWindowCursor},
    shell_data::popup_glass,
    shell_popup_geometry::place_popup,
    shell_window_frame::PanelBuffer,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shell_buffer::ShellPanelBuffer,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::pointer::Pointer,
    render::{
        glass::{BackdropItem, GlassParams},
        renderer::Renderer,
        texture::Texture,
    },
    toolkit::panel_texture::{PanelFrameBackend, PanelTexture},
    wm::{
        shell_surface::{PopupGrabClient, Role, ShellSurface},
        types::{FocusPolicy, PanelBehavior, ScreenEdge, WindowRole},
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, OutputArea, ShellWindowMetadata, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Point, Rect, RectF, Size},
        region::Region,
        signal::{Signal, Subscription},
    },
    ui::{
        embedded_window::EmbeddedWindow,
        geometry::{RectF as UiRectF, SizeF},
        path::Path,
        popup_placement::PopupPlacement,
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

// The source ShellWindow popup list is distinct from the native role chain:
// hiding a host also clears the attached buffers and logical visibility.
enum ShellBuffer {
    Panel(Rc<ShellPanelBuffer>),
    Provided(Rc<dyn SurfaceBuffer>),
}
impl ShellBuffer {
    fn surface_buffer(&self) -> Rc<dyn SurfaceBuffer> {
        match self {
            Self::Panel(panel) => panel.clone(),
            Self::Provided(buffer) => buffer.clone(),
        }
    }
}
/// The source WindowRenderer receives these exact ShellWindow transitions.
#[derive(Clone, Copy)]
pub(super) enum PanelFrameEvent {
    Schedule,
    BoundsChanged,
    Cancel,
    Retire,
}
/// Borrow the actual source geometry/visibility even while the outer
/// ShellWindowSurface wrapper is held mutably by show/resize/placement.
/// This is a weak reference to its existing state, not a geometry cache.
pub(super) struct PanelFrameSource(Weak<ShellWindowState>);
impl PanelFrameSource {
    pub(super) fn shown(&self) -> bool {
        self.0.upgrade().is_some_and(|state| state.shown.get())
    }
    pub(super) fn drawn_bounds(&self) -> Rect {
        self.0
            .upgrade()
            .filter(|state| state.shown.get())
            .map_or_else(Rect::default, |state| state.drawn_bounds())
    }
}
struct ShellWindowState {
    surface: SurfaceId,
    shown: Cell<bool>,
    // Held across source frameStarting and sharedTexture; ordinary commits
    // must not publish pending state before that frame is attached.
    frame_production: RefCell<()>,
    panel_frames: Signal<PanelFrameEvent>,
    // Source geometry/visibility notification only, never a second frame owner.
    host_changed: Signal<()>,
    children: RefCell<Vec<Weak<ShellWindowState>>>,
    embedded: Rc<RefCell<EmbeddedWindow>>,
    parent: Option<Weak<ShellWindowState>>,
    position: Cell<Point>,
    output_name: RefCell<String>,
    manager: Weak<WindowManager>,
    observed: RefCell<Option<(Weak<Window>, WindowObserverId)>>,
    this: Weak<ShellWindowState>,
    role: Weak<ShellSurface>,
    size: Cell<Size>,
    under_parent: Cell<bool>,
    buffer: RefCell<Option<ShellBuffer>>,
}
impl ShellWindowState {
    fn new(
        surface: SurfaceId,
        embedded: Rc<RefCell<EmbeddedWindow>>,
        manager: &Rc<WindowManager>,
        role: &Rc<ShellSurface>,
        parent: Option<&Rc<Self>>,
    ) -> Rc<Self> {
        let state = Rc::new_cyclic(|this| Self {
            surface,
            shown: Cell::new(false),
            frame_production: RefCell::new(()),
            panel_frames: Signal::default(),
            host_changed: Signal::default(),
            children: RefCell::default(),
            embedded,
            parent: parent.map(Rc::downgrade),
            position: Cell::new(Point::default()),
            output_name: RefCell::default(),
            manager: Rc::downgrade(manager),
            observed: RefCell::default(),
            this: this.clone(),
            role: Rc::downgrade(role),
            size: Cell::new(Size::default()),
            under_parent: Cell::new(false),
            buffer: RefCell::default(),
        });
        // Source ShellWindow owns onRenderRequested for both its toplevel
        // and the *same* borrowed Toolkit popup. Install once, not a chain
        // of closures per panel registration. No callback owns the window.
        let weak = Rc::downgrade(&state);
        state.embedded.borrow_mut().on_render_requested = Some(Box::new(move || {
            if let Some(state) = weak.upgrade() {
                state.schedule_panel_frame();
            }
        }));
        state
    }
    fn drawn_bounds(&self) -> Rect {
        self.observed
            .try_borrow()
            .ok()
            .and_then(|observed| observed.as_ref().and_then(|(window, _)| window.upgrade()))
            .map_or_else(
                || Rect::from_origin_size(self.position.get(), self.size.get()),
                |window| {
                    let offset = window.presentation_offset();
                    window.bounds().translated(offset.x, offset.y)
                },
            )
    }
    fn notify_panel_bounds_changed(&self) {
        if self.shown.get() {
            self.panel_frames.emit(PanelFrameEvent::BoundsChanged);
        }
    }
    fn notify_host_changed(&self) {
        self.notify_panel_bounds_changed();
        self.host_changed.emit(());
    }
    fn schedule_panel_frame(&self) {
        if self.shown.get() {
            self.panel_frames.emit(PanelFrameEvent::Schedule);
        }
    }
    fn update_scale(&self, t: &mut SurfaceHierarchy, outputs: &[OutputArea]) {
        let output_name = self.output_name.borrow();
        let output = if self.parent.is_none() && !output_name.is_empty() {
            outputs.iter().find(|output| output.name == *output_name)
        } else {
            outputs
                .iter()
                .find(|output| output.bounds.contains(self.position.get()))
        }
        .or_else(|| outputs.first());
        let scale = output.map(|output| output.scale).unwrap_or_else(|| {
            self.parent
                .as_ref()
                .and_then(Weak::upgrade)
                .map(|parent| parent.embedded.borrow().scale())
                .unwrap_or(1.)
        });
        drop(output_name);
        let changed = self.embedded.borrow().scale() != scale;
        self.embedded.borrow_mut().set_scale(scale);
        if changed && self.shown.get() {
            self.commit(t);
            self.schedule_panel_frame();
        }
        self.notify_host_changed();
        let children = self.children.borrow().clone();
        for child in children.into_iter().filter_map(|child| child.upgrade()) {
            child.update_scale(t, outputs);
        }
    }
    fn refresh_scale(&self, t: &mut SurfaceHierarchy) {
        if let Some(manager) = self.manager.upgrade() {
            self.update_scale(t, &manager.output_areas());
        }
    }
    fn detach_observed(&self) {
        if let Some((weak, id)) = self.observed.borrow_mut().take() {
            if let Some(window) = weak.upgrade() {
                window.remove_observer(id);
            }
        }
    }
    fn clear_observed(&self) {
        self.detach_observed();
        self.embedded.borrow_mut().set_active(false);
    }
    fn observe(&self, window: Option<Rc<Window>>) {
        let old = self
            .observed
            .borrow()
            .as_ref()
            .and_then(|(weak, _)| weak.upgrade());
        if old.as_ref().map(|w| w.id()) == window.as_ref().map(|w| w.id()) {
            return;
        }
        self.detach_observed();
        let active = window.as_ref().is_some_and(|w| w.is_active());
        if let Some(window) = window {
            if let Some(this) = self.this.upgrade() {
                let observer: Rc<dyn WindowObserver> = this;
                let id = window.add_observer(&observer);
                self.observed.replace(Some((Rc::downgrade(&window), id)));
            }
        }
        self.embedded.borrow_mut().set_active(active);
    }
    fn observe_window(&self, t: &mut SurfaceHierarchy) {
        let window = self.role.upgrade().and_then(|role| role.window());
        if let Some(w) = &window {
            w.set_under_panel(t, self.under_parent.get());
        }
        self.observe(window);
    }
    fn new_panel(&self, pixels: Size) -> Rc<ShellPanelBuffer> {
        let panel = ShellPanelBuffer::new(Rc::new(RefCell::new(PanelBuffer::new(pixels))));
        self.buffer.replace(Some(ShellBuffer::Panel(panel.clone())));
        panel
    }
    fn commit(&self, t: &mut SurfaceHierarchy) {
        if self.frame_production.try_borrow().is_err() {
            return;
        }
        let size = self.size.get();
        if size.is_empty() {
            return;
        }
        let pixels = {
            let window = self.embedded.borrow();
            Size::new(window.pixel_width(), window.pixel_height())
        };
        if pixels.is_empty() {
            return;
        }
        let replace = self
            .buffer
            .borrow()
            .as_ref()
            .is_none_or(|buffer| buffer.surface_buffer().size() != pixels);
        let buffer: Rc<dyn SurfaceBuffer> = if replace {
            self.new_panel(pixels)
        } else {
            self.buffer
                .borrow()
                .as_ref()
                .expect("existing panel buffer")
                .surface_buffer()
        };
        if let Some(surface) = t.surface_mut(self.surface) {
            if replace || surface.buffer().is_none() {
                surface.attach(Some(&buffer), Point::default());
            }
            surface.set_viewport(Some(size));
        }
        t.commit(self.surface);
        self.observe_window(t);
    }
    fn attach_frame(
        &self,
        t: &mut SurfaceHierarchy,
        buffer: &Rc<dyn SurfaceBuffer>,
        damage: &Region,
    ) {
        let size = self.size.get();
        if !self.shown.get() || size.is_empty() {
            return;
        }
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.attach(Some(buffer), Point::default());
            for rect in damage {
                surface.damage_buffer(*rect);
            }
            surface.set_viewport(Some(size));
        }
        t.commit(self.surface);
        self.observe_window(t);
    }
    fn hide_children(&self, t: &mut SurfaceHierarchy) {
        let children = self.children.borrow().clone();
        for child in children.into_iter().filter_map(|child| child.upgrade()) {
            child.hide(t);
        }
    }
    fn hide(&self, t: &mut SurfaceHierarchy) {
        if !self.shown.replace(false) {
            return;
        }
        self.hide_children(t);
        self.panel_frames.emit(PanelFrameEvent::Cancel);
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.attach(None, Point::default());
        }
        t.commit(self.surface);
        self.observe_window(t);
        self.notify_host_changed();
    }
}

impl WindowObserver for ShellWindowState {
    fn on_window_bounds_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: Rect) {
        self.notify_panel_bounds_changed();
    }
    fn on_window_activation_changed(
        &self,
        _: &mut SurfaceHierarchy,
        window: &Window,
        active: bool,
    ) {
        if self
            .observed
            .borrow()
            .as_ref()
            .and_then(|(weak, _)| weak.upgrade())
            .is_some_and(|w| w.id() == window.id())
        {
            self.embedded.borrow_mut().set_active(active);
        }
    }
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, window: &Window) {
        if self
            .observed
            .borrow()
            .as_ref()
            .and_then(|(weak, _)| weak.upgrade())
            .is_some_and(|w| w.id() == window.id())
        {
            self.clear_observed();
        }
    }
}
impl WindowManagerObserver for ShellWindowState {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.refresh_scale(t);
    }
}

pub struct ShellWindowSurface {
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    surface: SurfaceId,
    role: Rc<ShellSurface>,
    zone_token: u64,
    metadata: ShellWindowMetadata,
    state: Rc<ShellWindowState>,
    output_observer: Option<ManagerObserverId>,
    grab: bool,
    dialog: bool,
    cursor: ShellWindowCursor,
    glass_dark: Cell<Option<bool>>,
}
impl ShellWindowSurface {
    pub fn new(
        t: &mut SurfaceHierarchy,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        zone_token: u64,
        role: WindowRole,
    ) -> Option<Self> {
        if zone_token == 0 {
            return None;
        }
        let surface = t.create_surface();
        let Some(shell) = ShellSurface::new(t, dispatcher.clone(), &manager, surface) else {
            t.destroy_surface(surface);
            return None;
        };
        if !shell.set_toplevel(t) {
            shell.shutdown(t);
            t.destroy_surface(surface);
            return None;
        }
        let metadata = ShellWindowMetadata {
            role,
            focus_policy: if role == WindowRole::Osd {
                FocusPolicy::NoFocus
            } else {
                FocusPolicy::Normal
            },
            ..Default::default()
        };
        manager.set_shell_metadata(t, surface, metadata.clone());
        let state = ShellWindowState::new(
            surface,
            Rc::new(RefCell::new(EmbeddedWindow::new(zone_token))),
            &manager,
            &shell,
            None,
        );
        let observer: Rc<dyn WindowManagerObserver> = state.clone();
        let output_observer = manager.add_observer(&observer);
        state.refresh_scale(t);
        Some(Self {
            dispatcher,
            manager,
            surface,
            role: shell,
            zone_token,
            metadata,
            state,
            output_observer: Some(output_observer),
            grab: false,
            dialog: false,
            cursor: ShellWindowCursor::default(),
            glass_dark: Cell::new(None),
        })
    }
    /// Source popup constructor: no toplevel metadata is applied to a popup.
    pub fn new_popup(
        t: &mut SurfaceHierarchy,
        parent: &Self,
        zone_token: u64,
        placement: PopupPlacement,
        requested: Size,
        grab: bool,
    ) -> Option<Self> {
        let parent_id = parent.state.embedded.borrow().id();
        let mut embedded = EmbeddedWindow::popup(zone_token, parent_id, placement, grab);
        embedded.set_size(SizeF {
            width: f64::from(requested.width),
            height: f64::from(requested.height),
        });
        Self::new_embedded_popup(t, parent, zone_token, Rc::new(RefCell::new(embedded)))
    }
    /// The embedded toolkit supplies popup state and owns the real popup view.
    pub fn new_embedded_popup(
        t: &mut SurfaceHierarchy,
        parent: &Self,
        zone_token: u64,
        embedded: Rc<RefCell<EmbeddedWindow>>,
    ) -> Option<Self> {
        if zone_token == 0 {
            return None;
        }
        let (placement, requested, grab) = {
            let w = embedded.borrow();
            if w.popup_parent() != Some(parent.state.embedded.borrow().id()) {
                return None;
            }
            (
                w.popup_placement(),
                Size::new(
                    (w.size().width.round() as i32).max(1),
                    (w.size().height.round() as i32).max(1),
                ),
                w.is_grabbing_popup(),
            )
        };
        let dispatcher = parent.dispatcher.clone();
        let manager = parent.manager.clone();
        let surface = t.create_surface();
        let Some(role) = ShellSurface::new(t, dispatcher.clone(), &manager, surface) else {
            t.destroy_surface(surface);
            return None;
        };
        let bounds = place_popup(
            placement,
            Size::new(requested.width.max(1), requested.height.max(1)),
            manager.work_area(),
            parent.role.absolute_origin(),
        );
        if !role.set_popup(t, &parent.role, bounds) {
            role.shutdown(t);
            t.destroy_surface(surface);
            return None;
        }
        let state = ShellWindowState::new(surface, embedded, &manager, &role, Some(&parent.state));
        parent
            .state
            .children
            .borrow_mut()
            .push(Rc::downgrade(&state));
        let metadata = ShellWindowMetadata {
            position: parent.role.absolute_origin() + bounds.top_left(),
            ..Default::default()
        };
        state.position.set(metadata.position);
        state.refresh_scale(t);
        state.size.set(bounds.size());
        state.embedded.borrow_mut().set_popup_geometry(UiRectF {
            x: f64::from(bounds.x()),
            y: f64::from(bounds.y()),
            width: f64::from(bounds.width()),
            height: f64::from(bounds.height()),
        });
        Some(Self {
            dispatcher,
            manager,
            surface,
            role,
            zone_token,
            metadata,
            state,
            output_observer: None,
            grab,
            dialog: false,
            cursor: ShellWindowCursor::default(),
            glass_dark: Cell::new(None),
        })
    }
    pub fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>> {
        &self.state.embedded
    }
    pub(crate) fn dispatcher(&self) -> &SurfaceDispatcher {
        &self.dispatcher
    }
    pub(crate) fn belongs_to_seat(&self, seat: &Rc<crate::input::seat::Seat>) -> bool {
        self.manager
            .seat()
            .is_some_and(|owner| Rc::ptr_eq(&owner, seat))
    }

    pub(super) fn panel_frame_source(&self) -> PanelFrameSource {
        PanelFrameSource(Rc::downgrade(&self.state))
    }
    /// One compositor panel producer per actual ShellWindow, in the same
    /// SurfaceDispatcher. A second component cannot claim the same window.
    pub(super) fn connect_panel_frames(
        &self,
        dispatcher: &SurfaceDispatcher,
        callback: impl Fn(PanelFrameEvent) + 'static,
    ) -> Option<Subscription> {
        if !self.dispatcher.same_instance(dispatcher) || !self.state.panel_frames.is_empty() {
            return None;
        }
        Some(self.state.panel_frames.connect(callback))
    }
    /// One native view owner observes the source's actual geometry and
    /// visibility. Callbacks may occur while the scene tree or native wrapper
    /// is borrowed; post a coalesced snapshot on the source event loop.
    /// This signal never schedules a frame; ShellPanelRuntime remains sole
    /// producer and owns its existing exclusive panel-frame subscription.
    #[cfg(feature = "gpui-content")]
    pub(crate) fn connect_host_changes(
        &self,
        dispatcher: &SurfaceDispatcher,
        callback: impl Fn(()) + 'static,
    ) -> Option<Subscription> {
        if !self.dispatcher.same_instance(dispatcher) || !self.state.host_changed.is_empty() {
            return None;
        }
        Some(self.state.host_changed.connect(callback))
    }
    pub fn place_embedded(&mut self, t: &mut SurfaceHierarchy) -> Option<Rect> {
        let (placement, requested) = {
            let w = self.state.embedded.borrow();
            (
                w.popup_placement(),
                Size::new(
                    (w.size().width.round() as i32).max(1),
                    (w.size().height.round() as i32).max(1),
                ),
            )
        };
        self.place(t, placement, requested)
    }
    pub fn is_popup(&self) -> bool {
        self.role.role() == Role::Popup
    }
    pub fn popup_bounds(&self) -> Rect {
        self.role.popup_bounds()
    }
    /// Return the source's parent-relative toolkit popup geometry.
    pub fn place(
        &mut self,
        t: &mut SurfaceHierarchy,
        placement: PopupPlacement,
        requested: Size,
    ) -> Option<Rect> {
        let parent = self.role.popup_parent().filter(|_| self.is_popup())?;
        self.state.parent.as_ref()?.upgrade()?;
        let bounds = place_popup(
            placement,
            Size::new(requested.width.max(1), requested.height.max(1)),
            self.manager.work_area(),
            parent.absolute_origin(),
        );
        self.role.reposition(t, bounds);
        self.metadata.position = parent.absolute_origin() + bounds.top_left();
        self.state.position.set(self.metadata.position);
        self.state.refresh_scale(t);
        self.state
            .embedded
            .borrow_mut()
            .set_popup_geometry(UiRectF {
                x: f64::from(bounds.x()),
                y: f64::from(bounds.y()),
                width: f64::from(bounds.width()),
                height: f64::from(bounds.height()),
            });
        if self.state.size.get() != bounds.size() {
            self.state.size.set(bounds.size());
            if self.shown() {
                self.commit(t);
            }
        }
        self.state.schedule_panel_frame();
        self.state.notify_host_changed();
        Some(bounds)
    }
    pub fn activate(&self, t: &mut SurfaceHierarchy) {
        if self.is_popup() {
            return;
        }
        let Some(w) = self.window() else {
            return;
        };
        if matches!(w.role(), WindowRole::Capture | WindowRole::Picker) {
            self.manager.set_keyboard_grab(t, &w);
        } else {
            self.manager.activation().activate(t, Some(&w));
        }
    }
    pub fn surface(&self) -> SurfaceId {
        self.surface
    }
    pub fn shell_surface(&self) -> &Rc<ShellSurface> {
        &self.role
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.role.window()
    }
    pub fn geometry(&self) -> Rect {
        Rect::from_origin_size(self.metadata.position, self.state.size.get())
    }
    pub fn drawn_bounds(&self) -> Rect {
        self.window().map_or_else(
            || self.geometry(),
            |w| {
                let offset = w.presentation_offset();
                w.bounds().translated(offset.x, offset.y)
            },
        )
    }
    pub fn shown(&self) -> bool {
        self.state.shown.get()
    }
    fn apply_metadata(&self, t: &mut SurfaceHierarchy) {
        if !self.is_popup() {
            self.manager
                .set_shell_metadata(t, self.surface, self.metadata.clone());
        }
    }
    pub fn set_focus_policy(&mut self, t: &mut SurfaceHierarchy, policy: FocusPolicy) {
        self.metadata.focus_policy = policy;
        self.apply_metadata(t);
    }
    pub fn set_panel_behavior(&mut self, t: &mut SurfaceHierarchy, behavior: PanelBehavior) {
        self.metadata.panel_behavior = behavior;
        self.apply_metadata(t);
    }
    pub fn set_output(&mut self, t: &mut SurfaceHierarchy, name: String) {
        self.state.output_name.replace(name.clone());
        self.metadata.output_name = name;
        self.apply_metadata(t);
        self.state.refresh_scale(t);
    }
    pub fn set_parent_window(&mut self, t: &mut SurfaceHierarchy, id: u64) {
        self.metadata.parent_window = id;
        self.apply_metadata(t);
    }
    pub fn set_protected_from_control(&mut self, t: &mut SurfaceHierarchy, protected: bool) {
        self.metadata.protected_from_control = protected;
        self.apply_metadata(t);
    }
    pub fn set_edge_reach(&mut self, t: &mut SurfaceHierarchy, reach: i32) {
        self.metadata.edge_reach = reach;
        self.apply_metadata(t);
    }
    pub fn set_position(&mut self, t: &mut SurfaceHierarchy, position: Point) {
        if self.is_popup() {
            return;
        }
        self.metadata.position = position;
        self.metadata.has_position = true;
        self.apply_metadata(t);
        self.state.position.set(position);
        self.state.refresh_scale(t);
        self.state.notify_host_changed();
    }
    pub fn set_size(&mut self, t: &mut SurfaceHierarchy, size: Size) {
        if self.state.size.get() == size || self.is_popup() {
            return;
        }
        self.state.size.set(size);
        self.state.embedded.borrow_mut().set_size(SizeF {
            width: f64::from(size.width),
            height: f64::from(size.height),
        });
        if self.dialog {
            self.update_size_limits();
        }
        if self.shown() {
            self.commit(t);
            self.state.schedule_panel_frame();
        }
        self.state.notify_host_changed();
    }
    pub fn set_geometry(&mut self, t: &mut SurfaceHierarchy, geometry: Rect) {
        self.set_position(t, geometry.top_left());
        self.set_size(t, geometry.size());
    }
    fn update_size_limits(&self) {
        let limit = if self.dialog {
            self.state.size.get()
        } else {
            Size::default()
        };
        self.role.set_minimum_size(limit);
        self.role.set_maximum_size(limit);
    }
    pub fn set_dialog(&mut self, t: &mut SurfaceHierarchy, dialog: bool) {
        if self.dialog == dialog || self.is_popup() {
            return;
        }
        self.dialog = dialog;
        t.set_skip_taskbar(self.surface, dialog);
        self.update_size_limits();
        if self.shown() {
            self.commit(t);
        }
    }
    pub fn set_under_parent(&mut self, t: &mut SurfaceHierarchy, under: bool) {
        self.state.under_parent.set(under);
        if let Some(w) = self.window() {
            w.set_under_panel(t, under);
        }
    }
    pub fn set_exclusive_zone(
        &self,
        t: &mut SurfaceHierarchy,
        edge: ScreenEdge,
        thickness: i32,
        yields: bool,
    ) {
        self.manager.set_exclusive_zone(
            t,
            self.zone_token,
            edge,
            thickness,
            &self.metadata.output_name,
            yields,
        );
    }
    pub fn clear_exclusive_zone(&self, t: &mut SurfaceHierarchy) {
        self.manager.clear_exclusive_zone(t, self.zone_token);
    }
    pub fn set_input_region(&self, t: &mut SurfaceHierarchy, region: Option<&Region>) {
        if let Some(surface) = t.surface_mut(self.surface) {
            if let Some(region) = region {
                surface.set_input_region(region);
            } else {
                surface.reset_input_region();
            }
        }
        if self.shown() {
            self.commit(t);
        }
    }
    pub fn set_accepts_input(&self, t: &mut SurfaceHierarchy, accepts: bool) {
        let empty = Region::default();
        self.set_input_region(t, if accepts { None } else { Some(&empty) });
        if accepts && self.shown() && self.grab {
            self.role.grab(t, PopupGrabClient::Shell);
        }
    }
    pub fn set_cursor(&mut self, t: &mut SurfaceHierarchy, cursor: Option<ShellCursor>) {
        self.cursor.set(t, cursor);
    }
    pub fn cursor(&self) -> Option<&ShellCursor> {
        self.cursor.cursor()
    }
    pub fn cursor_surface(&self) -> Option<SurfaceId> {
        self.cursor.surface()
    }
    /// ShellInput applies a cursor only on its native focused shell pointer.
    pub fn apply_cursor(&self, t: &mut SurfaceHierarchy, pointer: &Pointer) {
        let view_shape = self.state.embedded.borrow().cursor_shape();
        self.cursor.apply(t, pointer, self.surface, view_shape);
    }
    /// Source ShellHost::blurChanged. Read the actual Toolkit state before
    /// borrowing the native hierarchy for the surface commit.
    pub fn sync_toolkit_blur(&self, t: &mut SurfaceHierarchy, theme: &Theme) {
        let (rect, radius, shape) = {
            let window = self.state.embedded.borrow();
            (
                window.blur_rect(),
                window.blur_radius(),
                window.blur_shape().clone(),
            )
        };
        let left = rect.x.round() as i32;
        let top = rect.y.round() as i32;
        let bounds = Rect::new(
            left,
            top,
            ((rect.x + rect.width).round() as i32).saturating_sub(left),
            ((rect.y + rect.height).round() as i32).saturating_sub(top),
        );
        let dark = theme.dark_mode;
        let glass = if dark {
            popup_glass(0.17, 0.17, 0.19, 0.6)
        } else {
            popup_glass(1., 1., 1., 0.6)
        };
        self.glass_dark.set(Some(dark));
        self.set_background_blur(t, bounds, radius.round() as i32, glass, shape);
    }
    /// Source ShellHost::frameStarting: only previously Toolkit-driven blur
    /// follows a subsequent theme switch.
    pub fn toolkit_frame_starting(&self, t: &mut SurfaceHierarchy, theme: &Theme) {
        if self
            .glass_dark
            .get()
            .is_some_and(|dark| dark != theme.dark_mode)
        {
            self.sync_toolkit_blur(t, theme);
        }
    }
    /// Source ShellHost::popupShown: apply preexisting popup blur before the
    /// first native commit. The caller supplies the shell's current Toolkit theme.
    pub fn show_embedded_popup(&mut self, t: &mut SurfaceHierarchy, theme: &Theme) {
        if !self.is_popup() || self.shown() {
            return;
        }
        let rect = self.state.embedded.borrow().blur_rect();
        if rect.width > 0. && rect.height > 0. {
            self.sync_toolkit_blur(t, theme);
        }
        self.show(t);
    }
    pub fn set_background_blur(
        &self,
        t: &mut SurfaceHierarchy,
        rect: Rect,
        radius: i32,
        glass: GlassParams,
        shape: Path,
    ) {
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.set_background_blur(rect, radius);
            surface.set_glass(glass);
            surface.set_background_blur_shape(shape);
        }
        if self.shown() {
            self.commit(t);
        }
    }
    pub fn set_background_blur_items(
        &self,
        t: &mut SurfaceHierarchy,
        items: &[BackdropItem],
        glass: GlassParams,
        room: RectF,
    ) {
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.set_glass(glass);
            surface.set_background_blur_items(items, room);
        }
        if self.shown() {
            self.commit(t);
        }
    }
    pub fn set_content_glass(
        &self,
        t: &mut SurfaceHierarchy,
        items: &[BackdropItem],
        glass: GlassParams,
    ) {
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.set_content_glass(items, glass);
        }
        if self.shown() {
            self.commit(t);
        }
    }
    pub fn set_close_callback(&self, f: Option<Rc<dyn Fn()>>) {
        self.role.set_close_callback(f);
    }
    /// Existing actual native buffer path (e.g. supplied owned bitmap).
    pub fn set_buffer(
        &mut self,
        t: &mut SurfaceHierarchy,
        buffer: Rc<dyn SurfaceBuffer>,
        damage: &Region,
    ) {
        self.state
            .buffer
            .replace(Some(ShellBuffer::Provided(buffer.clone())));
        self.state.attach_frame(t, &buffer, damage);
    }
    /// Source ShellWindow::produceFrame: one toolkit frame is committed as
    /// a native surface buffer, not a separate scene node or Wayland client.
    /// The host still owns actual layout/rendering and the shared PanelBatch.
    pub fn produce_panel_frame(
        &self,
        t: &mut SurfaceHierarchy,
        renderer: &mut dyn Renderer,
        panel: &mut PanelTexture,
        backend: &mut (impl PanelFrameBackend + ?Sized),
        theme: &Theme,
        frame_time_ns: u64,
    ) -> bool {
        self.produce_registered_panel_frame(
            t,
            renderer,
            panel,
            backend,
            theme,
            frame_time_ns,
            || true,
        )
    }

    /// A host callback can cancel/retire its registration while rendering.
    /// Do not attach the old owner's texture after that callback returns.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn produce_registered_panel_frame(
        &self,
        t: &mut SurfaceHierarchy,
        renderer: &mut dyn Renderer,
        panel: &mut PanelTexture,
        backend: &mut (impl PanelFrameBackend + ?Sized),
        theme: &Theme,
        frame_time_ns: u64,
        still_registered: impl FnOnce() -> bool,
    ) -> bool {
        if !self.shown() || self.state.size.get().is_empty() {
            return false;
        }
        panel.set_frame_time(frame_time_ns);
        let texture = {
            let _producing = self.state.frame_production.borrow_mut();
            self.toolkit_frame_starting(t, theme);
            panel.shared_texture(renderer, backend, true)
        };
        let Some(texture) = texture else {
            return false;
        };
        if !still_registered() || !self.shown() || self.state.size.get().is_empty() {
            return false;
        }
        self.set_panel_texture(t, texture, panel.last_damage());
        true
    }

    /// Commit the texture supplied by the real PanelTexture producer.
    /// The original panel buffer identity is reused until device-pixel size changes.
    pub fn set_panel_texture(
        &self,
        t: &mut SurfaceHierarchy,
        texture: Rc<dyn Texture>,
        damage: &Region,
    ) {
        if !self.shown() || self.state.size.get().is_empty() {
            return;
        }
        let size = texture.size();
        if size.is_empty() {
            return;
        }
        let existing = match self.state.buffer.borrow().as_ref() {
            Some(ShellBuffer::Panel(panel)) if panel.size() == size => Some(panel.clone()),
            _ => None,
        };
        let same_size = existing.is_some();
        let panel = existing.unwrap_or_else(|| self.state.new_panel(size));
        panel.panel().borrow_mut().set_texture(texture);
        let buffer: Rc<dyn SurfaceBuffer> = panel;
        let empty = Region::default();
        self.state
            .attach_frame(t, &buffer, if same_size { damage } else { &empty });
    }
    pub fn show(&mut self, t: &mut SurfaceHierarchy) {
        if self.shown()
            || self.state.size.get().is_empty()
            || self
                .state
                .parent
                .as_ref()
                .is_some_and(|p| p.upgrade().is_none())
        {
            return;
        }
        self.state.shown.set(true);
        if self.grab {
            self.role.grab(t, PopupGrabClient::Shell);
        }
        self.commit(t);
        // Explicit even if Toolkit already latched a hidden/early request.
        self.state.schedule_panel_frame();
        self.state.notify_host_changed();
    }
    pub fn hide(&mut self, t: &mut SurfaceHierarchy) {
        self.state.hide(t);
        self.observe_window(t);
    }
    fn commit(&self, t: &mut SurfaceHierarchy) {
        self.state.commit(t);
    }
    fn observe_window(&self, t: &mut SurfaceHierarchy) {
        self.state.observe_window(t);
    }
}
impl Drop for ShellWindowSurface {
    fn drop(&mut self) {
        // Cancel/retire before native role/surface teardown, just as source
        // ShellWindow removes itself from WindowRenderer before destruction.
        self.state.shown.set(false);
        self.state.notify_host_changed();
        self.state.panel_frames.emit(PanelFrameEvent::Retire);
        let manager = self.manager.clone();
        if let Some(observer) = self.output_observer.take() {
            manager.remove_observer(observer);
        }
        self.state.detach_observed();
        let surface = self.surface;
        let token = self.zone_token;
        let role = self.role.clone();
        let state = self.state.clone();
        let mut cursor = std::mem::take(&mut self.cursor);
        if let Some(parent) = self.state.parent.as_ref().and_then(Weak::upgrade) {
            parent
                .children
                .borrow_mut()
                .retain(|child| !child.ptr_eq(&Rc::downgrade(&state)));
        }
        self.dispatcher.mutate_when_idle(move |t| {
            state.hide_children(t);
            cursor.shutdown(t);
            manager.clear_exclusive_zone(t, token);
            manager.clear_shell_metadata(t, surface);
            role.shutdown(t);
            t.destroy_surface(surface);
        });
    }
}
