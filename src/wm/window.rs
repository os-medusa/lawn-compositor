// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    transient_manager::TransientManager,
    types::*,
    window_frame::{FrameProvider, WindowFrame},
    window_observer::WindowObserver,
    window_state::WindowState,
    window_visual_controller::WindowVisualController,
    wm_event::WmEvent,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::WindowLevel,
        surface_observer::{ObserverId, SurfaceObserver},
    },
    decoration::window_visual_style::WindowVisualStyle,
    scene::{
        animation_types::MinimizeEffect,
        node::NodeRef,
        window_animation::{AnimationStyle, WindowAnimation},
    },
};
use lawn_toolkit::{
    base::geometry::{Point, PointF, Rect, Size},
    ui::{bitmap::Bitmap, path::Path},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Call boundary of the original WindowManager. The source WM implements
/// these hooks; Window owns geometry/visibility, the host owns policy.
pub trait WindowHost {
    fn frame_provider(&self) -> Option<Rc<dyn FrameProvider>> {
        None
    }
    fn visual_style(&self) -> WindowVisualStyle {
        Default::default()
    }
    fn window_by_id(&self, id: u64) -> Option<Rc<Window>> {
        self.windows().into_iter().find(|w| w.id() == id)
    }
    fn windows(&self) -> Vec<Rc<Window>> {
        vec![]
    }
    fn has_window(&self, window: &Window) -> bool {
        self.window_by_id(window.id()).is_some()
    }
    fn output_bounds(&self) -> Rect {
        Rect::default()
    }
    fn output_bounds_for(&self, _: &Window) -> Rect {
        self.output_bounds()
    }
    fn work_area_for(&self, window: &Window, _bounds: Option<Rect>) -> Rect {
        self.output_bounds_for(window)
    }
    fn visible_area_for(&self, window: &Window, _bounds: Rect) -> Rect {
        self.output_bounds_for(window)
    }
    fn on_window_target_bounds_changed(
        &self,
        _: &mut SurfaceHierarchy,
        _: &Window,
        _old: Rect,
        _new: Rect,
    ) {
    }
    fn on_window_stacking_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_visibility_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_modal_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_modality_inputs_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn place_sheet(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn restack_scene(&self, _: &mut SurfaceHierarchy) {}
    fn allows_activation(&self) -> bool {
        true
    }
    fn raise_window(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn activate(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn deactivate(&self, _: &mut SurfaceHierarchy, window: &Window) {
        let _ = window;
    }
    fn destroy_window(&self, tree: &mut SurfaceHierarchy, window: &Window) {
        window.shutdown(tree);
    }
    fn prompt_not_responding(&self, _: &Window) -> bool {
        false
    }
    fn force_quit(&self, window: &Window) {
        window.kill();
    }
    fn schedule_repaint(&self) {}
    fn minimize_effect(&self) -> MinimizeEffect {
        MinimizeEffect::Scale
    }
    fn genie_duration_ms(&self) -> i32 {
        490
    }
    fn genie_grid_resolution(&self) -> i32 {
        30
    }
    fn run_later(&self, _delay: Duration, _callback: Box<dyn FnOnce(&mut SurfaceHierarchy)>) {}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowObserverId(u64);
struct Observer {
    id: WindowObserverId,
    observer: Weak<dyn WindowObserver>,
}
type Callback = Rc<dyn Fn()>;
/// Query (false) or request (true) a backend's non-destructive close protocol.
type GracefulClose = Rc<dyn Fn(bool) -> bool>;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
fn animation_style(role: WindowRole) -> AnimationStyle {
    match role {
        WindowRole::Launchpad => AnimationStyle::Launchpad,
        WindowRole::Desktop | WindowRole::Osd | WindowRole::Picker => AnimationStyle::Fade,
        WindowRole::Panel | WindowRole::Dock | WindowRole::Capture | WindowRole::Layer => {
            AnimationStyle::None
        }
        _ => AnimationStyle::Window,
    }
}
fn land_on_output(mut rect: Rect, output: Rect) -> Rect {
    if output.is_empty() || rect.is_empty() || rect.intersects(output) {
        return rect;
    }
    if rect.top() >= output.bottom() {
        rect = Rect::new(rect.x(), output.bottom() - 1, rect.width(), 1);
    } else if rect.bottom() <= output.top() {
        rect = Rect::new(rect.x(), output.top(), rect.width(), 1);
    }
    if rect.left() >= output.right() {
        rect = Rect::new(output.right() - 1, rect.y(), 1, rect.height());
    } else if rect.right() <= output.left() {
        rect = Rect::new(output.left(), rect.y(), 1, rect.height());
    }
    rect
}

pub struct Window {
    this: Weak<Self>,
    id: u64,
    kind: WindowType,
    host: Option<Weak<dyn WindowHost>>,
    dispatcher: SurfaceDispatcher,
    root_surface: Cell<Option<SurfaceId>>,
    surface_observer: Cell<Option<ObserverId>>,
    retired: Cell<bool>,
    title: RefCell<String>,
    application_id: RefCell<String>,
    icon_file: RefCell<String>,
    process_id: Cell<i64>,
    role: Cell<WindowRole>,
    layer_band: Cell<super::layer_shell::LayerBand>,
    focus_policy: Cell<FocusPolicy>,
    panel_behavior: Cell<PanelBehavior>,
    client_position: Cell<Point>,
    minimized_geometry: Cell<Rect>,
    minimized_panel_id: Cell<Option<u64>>,
    preview_epoch: Cell<Option<u64>>,
    minimized_snapshot: RefCell<Bitmap<'static>>,
    minimize_handoff: Cell<u64>,
    close_callback: RefCell<Option<Callback>>,
    graceful_close: RefCell<Option<GracefulClose>>,
    ping_callback: RefCell<Option<Callback>>,
    kill_callback: RefCell<Option<Callback>>,
    state: WindowState,
    node: RefCell<Option<NodeRef>>,
    visual: RefCell<Option<Rc<WindowVisualController>>>,
    body_shape: RefCell<Path>,
    casts_shadow: Cell<bool>,
    shadow_opacity: Cell<f32>,
    frame: RefCell<Option<Rc<dyn WindowFrame>>>,
    decorated: Cell<bool>,
    bounds: Cell<Rect>,
    surface_origin: Cell<Point>,
    surface_target_bounds: Cell<Rect>,
    presentation_offset: Cell<Point>,
    presentation_offset_target: Cell<Point>,
    presentation_hidden: Cell<bool>,
    native_overview_policy: Cell<Option<(ScreenEdge, Rect)>>,
    overview_offset: Cell<Point>,
    overview_hidden: Cell<bool>,
    client_exterior_insets: Cell<Insets>,
    client_input_insets: Cell<Insets>,
    minimum_size: Cell<Size>,
    maximum_size: Cell<Size>,
    resizable: Cell<bool>,
    visible: Cell<bool>,
    hidden: Cell<bool>,
    desk_hidden: Cell<bool>,
    active: Cell<bool>,
    resizing: Cell<bool>,
    dragged: Cell<bool>,
    drag_preview: Cell<bool>,
    restoring_from_drag: Cell<bool>,
    modal: Cell<bool>,
    responsive: Cell<bool>,
    protected_from_control: Cell<bool>,
    edge_reach: Cell<i32>,
    native_dock_policy: Cell<Option<super::dock_layout_manager::NativeDockPolicy>>,
    always_on_top: Cell<bool>,
    surface_always_on_top: Cell<bool>,
    surface_above_dock: Cell<bool>,
    under_panel: Cell<bool>,
    opacity: Cell<f32>,
    surface_opacity: Cell<f32>,
    pub(super) transient_parent: RefCell<Weak<Window>>,
    pub(super) transient_children: RefCell<Vec<Weak<Window>>>,
    next_observer: Cell<u64>,
    observers: RefCell<Vec<Observer>>,
}
impl Window {
    pub fn create(
        dispatcher: &SurfaceDispatcher,
        host: Option<&Rc<dyn WindowHost>>,
        root: Option<SurfaceId>,
        title: impl Into<String>,
        kind: WindowType,
    ) -> Option<Rc<Self>> {
        let title = title.into();
        dispatcher
            .mutate(|tree| Self::new(tree, dispatcher.clone(), host, root, title, kind))
            .ok()
            .flatten()
    }
    pub fn new(
        tree: &mut SurfaceHierarchy,
        dispatcher: SurfaceDispatcher,
        host: Option<&Rc<dyn WindowHost>>,
        root: Option<SurfaceId>,
        title: String,
        kind: WindowType,
    ) -> Option<Rc<Self>> {
        if root.is_some_and(|id| tree.surface(id).is_none() || tree.parent_surface(id).is_some()) {
            return None;
        }
        let (always, above, opacity, shadow, anchored) = root
            .and_then(|id| tree.surface(id))
            .map(|s| {
                (
                    s.always_on_top(),
                    s.level() == WindowLevel::AboveDock,
                    s.opacity(),
                    s.shadow_opacity(),
                    s.placement_anchor().is_some(),
                )
            })
            .unwrap_or((false, false, 1., 1., false));
        let id = NEXT_ID
            .fetch_add(1, Ordering::Relaxed)
            .checked_add(1)
            .expect("Window identity exhausted");
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            id,
            kind,
            host: host.map(Rc::downgrade),
            dispatcher,
            root_surface: Cell::new(root),
            surface_observer: Cell::new(None),
            retired: Cell::new(false),
            title: RefCell::new(title),
            application_id: RefCell::default(),
            icon_file: RefCell::default(),
            process_id: Cell::new(0),
            role: Cell::new(WindowRole::Normal),
            layer_band: Cell::default(),
            focus_policy: Cell::new(FocusPolicy::Normal),
            panel_behavior: Cell::new(PanelBehavior::StayAbove),
            client_position: Cell::default(),
            minimized_geometry: Cell::default(),
            minimized_panel_id: Cell::new(None),
            preview_epoch: Cell::new(None),
            minimized_snapshot: RefCell::default(),
            minimize_handoff: Cell::new(0),
            close_callback: RefCell::default(),
            graceful_close: RefCell::default(),
            ping_callback: RefCell::default(),
            kill_callback: RefCell::default(),
            state: WindowState::new(weak.clone()),
            node: RefCell::default(),
            visual: RefCell::default(),
            body_shape: RefCell::default(),
            casts_shadow: Cell::new(true),
            shadow_opacity: Cell::new(shadow),
            frame: RefCell::default(),
            decorated: Cell::new(false),
            bounds: Cell::default(),
            surface_origin: Cell::default(),
            surface_target_bounds: Cell::default(),
            presentation_offset: Cell::default(),
            presentation_offset_target: Cell::default(),
            presentation_hidden: Cell::new(false),
            native_overview_policy: Cell::new(None),
            overview_offset: Cell::default(),
            overview_hidden: Cell::new(false),
            client_exterior_insets: Cell::default(),
            client_input_insets: Cell::default(),
            minimum_size: Cell::new(Size::new(1, 1)),
            maximum_size: Cell::default(),
            resizable: Cell::new(true),
            visible: Cell::new(true),
            hidden: Cell::new(false),
            desk_hidden: Cell::new(false),
            active: Cell::new(false),
            resizing: Cell::new(false),
            dragged: Cell::new(false),
            drag_preview: Cell::new(false),
            restoring_from_drag: Cell::new(false),
            modal: Cell::new(false),
            responsive: Cell::new(true),
            protected_from_control: Cell::new(false),
            edge_reach: Cell::new(0),
            native_dock_policy: Cell::new(None),
            always_on_top: Cell::new(false),
            surface_always_on_top: Cell::new(always),
            surface_above_dock: Cell::new(above),
            under_panel: Cell::new(false),
            opacity: Cell::new(1.),
            surface_opacity: Cell::new(opacity),
            transient_parent: RefCell::default(),
            transient_children: RefCell::default(),
            next_observer: Cell::new(0),
            observers: RefCell::default(),
        });
        if let Some(root) = root {
            let observer: Rc<dyn SurfaceObserver> = this.clone();
            this.surface_observer
                .set(tree.add_surface_observer(root, &observer));
            if this.is_popup() {
                tree.set_hidden(root, false);
            }
            if let Some(container) = tree
                .surface_container()
                .filter(|_| tree.surface_node(root).is_some())
            {
                let animation = WindowAnimation::create(None);
                if this.is_popup() || anchored {
                    WindowAnimation::set_style(&animation, AnimationStyle::Popup);
                }
                WindowAnimation::set_opacity(&animation, opacity);
                if let Some(Ok(node)) = container.with(|parent| parent.add_child(animation)) {
                    this.node.replace(Some(node));
                }
            }
        }
        let visual = WindowVisualController::new(&this, tree);
        this.visual.replace(Some(visual));
        if let (Some(root), Some(visual)) = (root, this.visual_node()) {
            tree.reparent_surface_node(root, Some(&visual));
        }
        Some(this)
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn window_type(&self) -> WindowType {
        self.kind
    }
    pub fn is_popup(&self) -> bool {
        self.kind == WindowType::Popup
    }
    pub fn host(&self) -> Option<Rc<dyn WindowHost>> {
        self.host.as_ref().and_then(Weak::upgrade)
    }
    pub fn reference(&self) -> Weak<Self> {
        self.this.clone()
    }
    pub fn root_surface(&self) -> Option<SurfaceId> {
        self.root_surface.get()
    }
    pub fn node(&self) -> Option<NodeRef> {
        self.node.borrow().clone().filter(NodeRef::is_alive)
    }
    pub fn visual_node(&self) -> Option<NodeRef> {
        self.visual.borrow().as_ref()?.node()
    }
    pub fn surface_node(&self, tree: &SurfaceHierarchy) -> Option<NodeRef> {
        tree.surface_node(self.root_surface()?)
    }
    pub fn state(&self) -> &WindowState {
        &self.state
    }
    pub fn state_type(&self) -> WindowStateType {
        self.state.state_type()
    }
    pub fn presented_state_type(&self) -> WindowStateType {
        if self.restoring_from_drag.get() {
            WindowStateType::Normal
        } else {
            self.state_type()
        }
    }
    pub fn is_retired(&self) -> bool {
        self.retired.get()
    }
    pub fn add_observer(&self, observer: &Rc<dyn WindowObserver>) -> WindowObserverId {
        let weak = Rc::downgrade(observer);
        let mut observers = self.observers.borrow_mut();
        observers.retain(|e| e.observer.strong_count() != 0);
        if let Some(entry) = observers.iter().find(|e| e.observer.ptr_eq(&weak)) {
            return entry.id;
        }
        let id = WindowObserverId(
            self.next_observer
                .get()
                .checked_add(1)
                .expect("window observer identity exhausted"),
        );
        self.next_observer.set(id.0);
        observers.push(Observer { id, observer: weak });
        id
    }
    pub fn remove_observer(&self, id: WindowObserverId) {
        self.observers.borrow_mut().retain(|e| e.id != id);
    }
    pub fn has_observer(&self, id: WindowObserverId) -> bool {
        self.observers
            .borrow()
            .iter()
            .any(|e| e.id == id && e.observer.strong_count() != 0)
    }
    pub(super) fn notify(
        &self,
        tree: &mut SurfaceHierarchy,
        mut f: impl FnMut(&dyn WindowObserver, &mut SurfaceHierarchy),
    ) {
        let snapshot: Vec<_> = self.observers.borrow().iter().map(|e| e.id).collect();
        for id in snapshot {
            let observer = self
                .observers
                .borrow()
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| e.observer.upgrade());
            if let Some(observer) = observer {
                f(observer.as_ref(), tree);
            }
        }
    }
    fn notify_content(&self, tree: &mut SurfaceHierarchy) {
        self.notify(tree, |o, t| o.on_window_content_changed(t, self));
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        // Source manager detaches transient links before deleting the window.
        TransientManager::window_destroying(tree, self);
        if self.is_popup() {
            if let Some(id) = self.root_surface() {
                tree.set_hidden(id, true);
            }
        }
        if let (Some(id), Some(observer)) = (self.root_surface(), self.surface_observer.take()) {
            tree.remove_surface_observer(id, observer);
        }
        if let Some(node) = self.node() {
            node.with(WindowAnimation::close);
        }
        let frame = self.frame.borrow_mut().take();
        drop(frame);
        let visual = self.visual.borrow_mut().take();
        if let Some(visual) = visual {
            visual.detach(self);
        }
        self.detach_surface_node(tree);
        self.node.borrow_mut().take();
        self.notify(tree, |o, t| o.on_window_destroying(t, self));
        self.observers.borrow_mut().clear();
        self.root_surface.set(None);
    }
    fn detach_surface_node(&self, tree: &mut SurfaceHierarchy) {
        if let (Some(root), Some(_), Some(container)) =
            (self.root_surface(), self.node(), tree.surface_container())
        {
            tree.reparent_surface_node(root, Some(&container));
            tree.set_surface_position(
                root,
                self.bounds().top_left() + self.frame_insets().top_left() + self.surface_origin(),
            );
        }
    }
    pub fn bounds(&self) -> Rect {
        self.bounds.get()
    }
    pub fn content_bounds(&self) -> Rect {
        self.frame_insets().inset_rect(self.bounds())
    }
    pub fn frame_insets(&self) -> Insets {
        if self.state_type() == WindowStateType::Fullscreen {
            Insets::default()
        } else {
            self.frame().map(|f| f.extents()).unwrap_or_default()
        }
    }
    pub fn presented_bounds(&self, tree: &SurfaceHierarchy) -> Rect {
        let requested = Rect::from_origin_size(Point::default(), self.bounds().size());
        let Some(size) = self
            .surface_node(tree)
            .and_then(|node| node.with(|n| n.geometry().size()))
            .filter(|s| !s.is_empty())
        else {
            return requested;
        };
        Rect::from_origin_size(self.surface_origin(), self.frame_insets().outset_size(size))
    }
    pub fn minimum_size(&self) -> Size {
        self.minimum_size.get()
    }
    pub fn set_minimum_size(&self, size: Size) {
        self.minimum_size
            .set(Size::new(size.width.max(1), size.height.max(1)));
    }
    pub fn maximum_size(&self) -> Size {
        self.maximum_size.get()
    }
    pub fn set_maximum_size(&self, size: Size) {
        self.maximum_size.set(size);
    }
    pub fn minimum_outer_size(&self) -> Size {
        self.frame_insets().outset_size(self.minimum_size())
    }
    pub fn maximum_outer_size(&self) -> Size {
        let size = self.maximum_size();
        if size.is_empty() {
            size
        } else {
            self.frame_insets().outset_size(size)
        }
    }
    pub fn is_resizable(&self) -> bool {
        !self.is_popup() && self.resizable.get()
    }
    pub fn set_resizable(&self, resizable: bool) {
        self.resizable.set(resizable);
    }
    pub fn frame(&self) -> Option<Rc<dyn WindowFrame>> {
        self.frame.borrow().clone()
    }
    pub fn is_decorated(&self) -> bool {
        self.decorated.get()
    }
    pub fn set_decorated(&self, tree: &mut SurfaceHierarchy, decorated: bool) {
        if self.decorated.replace(decorated) == decorated {
            return;
        }
        self.update_frame(tree);
        self.refresh_visual(tree);
    }
    fn update_frame(&self, tree: &mut SurfaceHierarchy) {
        let content = self.content_bounds();
        let provider = self.host().and_then(|h| h.frame_provider());
        if self.is_decorated() && self.frame().is_none() {
            let Some(provider) = provider else {
                return;
            };
            self.frame
                .replace(provider.create_frame_in_tree(tree, self));
        } else if !self.is_decorated() && self.frame().is_some() {
            let frame = self.frame.borrow_mut().take();
            drop(frame);
        } else {
            return;
        }
        if !self.bounds().is_empty() {
            if self.state_type() == WindowStateType::Normal {
                self.set_bounds(tree, self.frame_insets().outset_rect(content));
            } else {
                self.state.on_event(tree, WmEvent::WorkAreaChanged);
            }
        }
        self.update_surface_placement(tree);
        self.notify(tree, |o, t| o.on_window_frame_changed(t, self));
    }
    pub fn set_bounds(&self, tree: &mut SurfaceHierarchy, bounds: Rect) {
        let old = self.bounds.replace(bounds);
        if old == bounds {
            return;
        }
        self.update_surface_placement(tree);
        if let Some(host) = self.host() {
            host.on_window_target_bounds_changed(tree, self, old, bounds);
        }
        self.notify(tree, |o, t| o.on_window_bounds_changed(t, self, old));
        self.place_sheets(tree);
        if self.role() == WindowRole::Sheet && bounds.size() != old.size() {
            if let Some(host) = self.host() {
                host.place_sheet(tree, self);
            }
        }
    }
    fn place_sheets(&self, tree: &mut SurfaceHierarchy) {
        if let Some(host) = self.host() {
            for child in self.transient_children() {
                if child.role() == WindowRole::Sheet {
                    host.place_sheet(tree, &child);
                }
            }
        }
    }
    pub fn surface_origin(&self) -> Point {
        self.surface_origin.get()
    }
    pub fn set_surface_origin(&self, tree: &mut SurfaceHierarchy, origin: Point) {
        if self.surface_origin.replace(origin) == origin {
            return;
        }
        self.update_surface_placement(tree);
        self.notify_content(tree);
        self.place_sheets(tree);
    }
    pub fn presentation_offset(&self) -> Point {
        self.presentation_offset.get() + self.overview_offset.get()
    }
    pub(crate) fn base_presentation_offset(&self) -> Point {
        self.presentation_offset.get()
    }
    pub(crate) fn base_presentation_hidden(&self) -> bool {
        self.presentation_hidden.get()
    }
    pub(crate) fn native_overview_policy(&self) -> Option<(ScreenEdge, Rect)> {
        self.native_overview_policy.get()
    }
    pub(crate) fn set_native_overview_policy(&self, policy: Option<(ScreenEdge, Rect)>) {
        self.native_overview_policy.set(policy);
    }
    pub(crate) fn set_overview_presentation(
        &self,
        tree: &mut SurfaceHierarchy,
        offset: Point,
        clip: Option<Rect>,
        hidden: bool,
        blocked: bool,
    ) {
        let was_hidden = self.is_presentation_hidden();
        self.overview_hidden.set(hidden);
        if let Some(node) = self.node() {
            node.with(|n| n.set_overview_presentation(clip, blocked));
        }
        if self.overview_offset.replace(offset) != offset {
            self.update_surface_placement(tree);
        }
        if was_hidden != self.is_presentation_hidden() {
            self.update_node_visibility();
            self.notify_dock_preview_visibility();
        }
    }
    pub fn set_presentation_offset(&self, tree: &mut SurfaceHierarchy, value: Point) {
        if self.presentation_offset.replace(value) == value {
            return;
        }
        self.update_surface_placement(tree);
        self.notify_minimizing_windows(tree);
    }
    pub fn presentation_offset_target(&self) -> Point {
        self.presentation_offset_target.get()
    }
    pub fn set_presentation_offset_target(&self, tree: &mut SurfaceHierarchy, value: Point) {
        if self.presentation_offset_target.replace(value) == value {
            return;
        }
        self.notify_minimizing_windows(tree);
    }
    pub fn is_presentation_hidden(&self) -> bool {
        self.presentation_hidden.get() || self.overview_hidden.get()
    }
    pub(super) fn notify_dock_preview_visibility(&self) {
        let weak = self.reference();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(window) = weak.upgrade() {
                window.notify(tree, |o, t| {
                    o.on_dock_preview_visibility_changed(t, &window)
                });
            }
        });
    }
    pub fn set_presentation_hidden(&self, hidden: bool) {
        let was_hidden = self.is_presentation_hidden();
        self.presentation_hidden.set(hidden);
        if was_hidden != self.is_presentation_hidden() {
            self.update_node_visibility();
            self.notify_dock_preview_visibility();
        }
    }
    fn update_node_visibility(&self) {
        if let Some(node) = self.node() {
            node.with(|n| n.set_visible(self.is_visible() && !self.is_presentation_hidden()));
        }
    }
    fn update_surface_placement(&self, tree: &mut SurfaceHierarchy) {
        let node = self.node();
        if let Some(node) = &node {
            node.with(|n| {
                n.set_geometry(
                    self.bounds()
                        .translated(self.presentation_offset().x, self.presentation_offset().y),
                )
            });
        }
        if let Some(root) = self.root_surface() {
            let origin = self.frame_insets().top_left() + self.surface_origin();
            tree.set_surface_position(
                root,
                if node.is_some() {
                    origin
                } else {
                    self.bounds().top_left() + origin
                },
            );
            self.update_surface_target_bounds(tree);
        }
    }
    fn update_surface_target_bounds(&self, tree: &mut SurfaceHierarchy) {
        let size = self
            .surface_node(tree)
            .and_then(|n| n.with(|n| n.geometry().size()))
            .unwrap_or_default();
        let bounds = Rect::from_origin_size(
            self.bounds().top_left() + self.frame_insets().top_left() + self.surface_origin(),
            size,
        );
        let old = self.surface_target_bounds.replace(bounds);
        if bounds != old {
            if let Some(host) = self.host() {
                host.on_window_target_bounds_changed(tree, self, old, bounds);
            }
        }
    }
    pub fn target_visibility(&self) -> bool {
        self.visible.get()
    }
    pub fn is_visible(&self) -> bool {
        self.target_visibility() && !self.is_desk_hidden()
    }
    pub fn is_hidden(&self) -> bool {
        self.hidden.get()
    }
    pub fn is_desk_hidden(&self) -> bool {
        self.desk_hidden.get()
    }
    pub fn set_visible(&self, tree: &mut SurfaceHierarchy, value: bool) {
        let was = self.is_visible();
        if self.visible.replace(value) == value {
            return;
        }
        self.on_effective_visibility_changed(tree, was);
        for child in self.transient_children() {
            if child.is_popup() || child.role() == WindowRole::Sheet {
                child.set_visible(tree, value);
            }
        }
        if let Some(host) = self.host() {
            host.on_window_modality_inputs_changed(tree, self);
        }
    }
    pub fn set_desk_hidden(&self, tree: &mut SurfaceHierarchy, value: bool) {
        let was = self.is_visible();
        if self.desk_hidden.replace(value) == value {
            return;
        }
        self.notify(tree, |o, t| o.on_window_desk_hidden_changed(t, self));
        self.on_effective_visibility_changed(tree, was);
    }
    fn on_effective_visibility_changed(&self, tree: &mut SurfaceHierarchy, was: bool) {
        let now = self.is_visible();
        if now == was {
            return;
        }
        self.update_node_visibility();
        if let Some(id) = self.root_surface() {
            tree.set_hidden(id, !now);
        }
        self.notify(tree, |o, t| o.on_window_visibility_changed(t, self, now));
        if let Some(host) = self.host() {
            if !now && self.is_active() {
                host.deactivate(tree, self);
            }
            host.on_window_visibility_changed(tree, self);
        }
    }
    pub fn set_hidden(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.hidden.replace(value) == value {
            return;
        }
        self.set_visible(
            tree,
            !value && self.state_type() != WindowStateType::Minimized,
        );
        self.notify(tree, |o, t| o.on_window_hidden_changed(t, self));
    }
    pub fn opacity(&self) -> f32 {
        self.opacity.get()
    }
    pub fn set_opacity(&self, value: f32) {
        self.opacity.set(value);
        self.update_opacity();
    }
    fn update_opacity(&self) {
        if let Some(node) = self.node() {
            node.with(|n| {
                WindowAnimation::set_opacity(n, self.opacity.get() * self.surface_opacity.get())
            });
        }
    }
    pub fn shadow_opacity(&self) -> f32 {
        self.shadow_opacity.get()
    }
    pub fn set_presentation_scale(&self, scale: f64, anchor: PointF, animate: bool) {
        if let Some(node) = self.node() {
            node.with(|n| WindowAnimation::set_presentation_scale(n, scale, anchor, animate));
        }
    }
    pub fn role(&self) -> WindowRole {
        self.role.get()
    }
    pub fn layer_band(&self) -> super::layer_shell::LayerBand {
        self.layer_band.get()
    }
    pub fn set_layer_band(&self, tree: &mut SurfaceHierarchy, band: super::layer_shell::LayerBand) {
        if self.layer_band.replace(band) != band {
            if let Some(host) = self.host() {
                host.on_window_stacking_changed(tree, self);
            }
        }
    }
    pub fn is_shell_window(&self) -> bool {
        self.role() != WindowRole::Normal
    }
    pub fn set_role(&self, tree: &mut SurfaceHierarchy, role: WindowRole) {
        if self.role.replace(role) == role {
            return;
        }
        if !self.is_popup() {
            let anchored = self
                .root_surface()
                .and_then(|id| tree.surface(id))
                .is_some_and(|s| s.placement_anchor().is_some());
            if let Some(node) = self.node() {
                node.with(|n| {
                    WindowAnimation::set_style(
                        n,
                        if role == WindowRole::Normal && anchored {
                            AnimationStyle::Popup
                        } else {
                            animation_style(role)
                        },
                    )
                });
            }
        }
        self.refresh_visual(tree);
        self.notify(tree, |o, t| o.on_window_task_eligibility_changed(t, self));
        if role != WindowRole::Normal {
            self.set_decorated(tree, false);
            self.resizable.set(false);
        }
        if let Some(host) = self.host() {
            host.on_window_stacking_changed(tree, self);
        }
    }
    pub fn focus_policy(&self) -> FocusPolicy {
        self.focus_policy.get()
    }
    pub fn set_focus_policy(&self, value: FocusPolicy) {
        self.focus_policy.set(value);
    }
    pub fn panel_behavior(&self) -> PanelBehavior {
        self.panel_behavior.get()
    }
    pub fn set_panel_behavior(&self, tree: &mut SurfaceHierarchy, value: PanelBehavior) {
        if self.panel_behavior.replace(value) != value {
            if let Some(host) = self.host() {
                host.on_window_stacking_changed(tree, self);
            }
        }
    }
    pub fn client_position(&self) -> Point {
        self.client_position.get()
    }
    pub fn set_client_position(&self, tree: &mut SurfaceHierarchy, position: Point) {
        if self.client_position.replace(position) == position
            && self.bounds().top_left() == position
        {
            return;
        }
        self.set_bounds(tree, Rect::from_origin_size(position, self.bounds().size()));
    }
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }
    pub fn set_title(&self, tree: &mut SurfaceHierarchy, value: impl Into<String>) {
        let value = value.into();
        if *self.title.borrow() == value {
            return;
        }
        self.title.replace(value);
        self.notify(tree, |o, t| o.on_window_title_changed(t, self));
    }
    pub fn application_id(&self) -> String {
        self.application_id.borrow().clone()
    }
    pub fn set_application_id(&self, tree: &mut SurfaceHierarchy, value: impl Into<String>) {
        let value = value.into();
        if *self.application_id.borrow() == value {
            return;
        }
        self.application_id.replace(value);
        self.notify(tree, |o, t| o.on_window_application_id_changed(t, self));
    }
    pub fn icon_file(&self) -> String {
        self.icon_file.borrow().clone()
    }
    pub fn set_icon_file(&self, tree: &mut SurfaceHierarchy, value: impl Into<String>) {
        let value = value.into();
        if *self.icon_file.borrow() == value {
            return;
        }
        self.icon_file.replace(value);
        self.notify(tree, |o, t| o.on_window_icon_changed(t, self));
    }
    pub fn process_id(&self) -> i64 {
        self.process_id.get()
    }
    pub fn set_process_id(&self, value: i64) {
        self.process_id.set(value);
    }
    pub fn skip_taskbar(&self, tree: &SurfaceHierarchy) -> bool {
        self.is_shell_window()
            || self.is_popup()
            || self
                .root_surface()
                .and_then(|id| tree.surface(id))
                .is_some_and(|s| s.skip_taskbar())
    }
    pub fn is_active(&self) -> bool {
        self.active.get()
    }
    pub fn activate(&self, tree: &mut SurfaceHierarchy) {
        if let Some(host) = self.host() {
            host.activate(tree, self);
        }
    }
    pub fn set_active_internal(&self, tree: &mut SurfaceHierarchy, active: bool) {
        if self.active.replace(active) != active {
            self.notify(tree, |o, t| o.on_window_activation_changed(t, self, active));
        }
    }
    pub fn is_resizing(&self) -> bool {
        self.resizing.get()
    }
    pub fn set_resizing_internal(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.resizing.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_resizing_changed(t, self, value));
        }
    }
    pub fn is_dragged(&self) -> bool {
        self.dragged.get()
    }
    pub fn set_dragged_internal(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.dragged.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_drag_state_changed(t, self, value));
        }
    }
    pub fn is_drag_preview(&self) -> bool {
        self.drag_preview.get()
    }
    pub fn set_drag_preview(&self, value: bool) {
        self.drag_preview.set(value);
    }
    pub fn is_restoring_from_drag(&self) -> bool {
        self.restoring_from_drag.get()
    }
    pub fn set_restoring_from_drag_internal(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.restoring_from_drag.replace(value) != value {
            self.notify(tree, |o, t| {
                o.on_window_state_type_changed(t, self, self.state_type())
            });
        }
    }
    pub fn is_modal(&self) -> bool {
        self.modal.get()
    }
    pub fn set_modal(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.modal.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_modal_changed(t, self));
            if let Some(host) = self.host() {
                host.on_window_modal_changed(tree, self);
            }
        }
    }
    pub fn is_responsive(&self) -> bool {
        self.responsive.get()
    }
    pub fn set_responsive(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.responsive.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_responsive_changed(t, self));
        }
    }
    pub fn is_protected_from_control(&self) -> bool {
        self.protected_from_control.get()
    }
    pub fn set_protected_from_control(&self, value: bool) {
        if self.protected_from_control.replace(value) != value {
            crate::scene::preview_privacy::invalidate();
            let weak = self.reference();
            self.dispatcher.mutate_when_idle(move |tree| {
                if let Some(window) = weak.upgrade() {
                    window.notify(tree, |o, t| {
                        o.on_window_task_eligibility_changed(t, &window)
                    });
                }
            });
        }
    }
    pub fn set_protected_from_control_in_tree(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.protected_from_control.replace(value) != value {
            crate::scene::preview_privacy::invalidate();
            self.notify(tree, |o, t| o.on_window_task_eligibility_changed(t, self));
        }
    }
    pub(crate) fn native_dock_policy(
        &self,
    ) -> Option<super::dock_layout_manager::NativeDockPolicy> {
        self.native_dock_policy.get()
    }
    pub(crate) fn replace_native_dock_policy(
        &self,
        policy: Option<super::dock_layout_manager::NativeDockPolicy>,
    ) -> bool {
        self.native_dock_policy.replace(policy) != policy
    }
    pub fn edge_reach(&self) -> i32 {
        self.edge_reach.get()
    }
    pub fn set_edge_reach(&self, value: i32) {
        self.edge_reach.set(value);
    }
    pub fn is_always_on_top(&self) -> bool {
        self.always_on_top.get() || self.surface_always_on_top.get()
    }
    pub fn is_above_dock(&self) -> bool {
        self.surface_above_dock.get()
    }
    pub fn set_always_on_top(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.always_on_top.replace(value) != value {
            if let Some(host) = self.host() {
                host.on_window_stacking_changed(tree, self);
            }
        }
    }
    pub fn is_under_panel(&self) -> bool {
        self.under_panel.get()
    }
    pub fn set_under_panel(&self, tree: &mut SurfaceHierarchy, value: bool) {
        if self.under_panel.replace(value) != value {
            if let Some(host) = self.host() {
                host.on_window_stacking_changed(tree, self);
            }
        }
    }
    pub fn client_exterior_insets(&self) -> Insets {
        self.client_exterior_insets.get()
    }
    pub fn set_client_exterior_insets(&self, tree: &mut SurfaceHierarchy, value: Insets) {
        if self.client_exterior_insets.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_client_decoration_changed(t, self));
        }
    }
    pub fn has_client_exterior_decoration(&self) -> bool {
        let i = self.client_exterior_insets();
        i.left > 0 && i.top > 0
    }
    pub fn client_input_insets(&self) -> Insets {
        self.client_input_insets.get()
    }
    pub fn set_client_input_insets(&self, tree: &mut SurfaceHierarchy, value: Insets) {
        if self.client_input_insets.replace(value) != value {
            self.notify(tree, |o, t| o.on_window_client_decoration_changed(t, self));
        }
    }
    pub fn has_client_input_margin(&self) -> bool {
        let i = self.client_input_insets();
        i.left > 0 && i.top > 0 && i.right > 0 && i.bottom > 0
    }
    pub fn minimized_geometry(&self) -> Rect {
        let geometry = self.minimized_geometry.get();
        if self.minimized_panel_id.get().is_none() {
            return geometry;
        }
        if let Some((panel, host)) = self.minimized_panel().zip(self.host()) {
            return land_on_output(
                {
                    let p = panel.content_bounds().top_left() + panel.presentation_offset();
                    geometry.translated(p.x, p.y)
                },
                host.output_bounds_for(&panel),
            );
        }
        Rect::default()
    }
    pub fn set_minimized_geometry(&self, tree: &mut SurfaceHierarchy, geometry: Rect) {
        self.minimized_panel_id.set(None);
        self.minimized_geometry.set(geometry);
        self.state.update_minimize_target(tree);
    }
    pub fn set_minimized_geometry_panel(
        &self,
        tree: &mut SurfaceHierarchy,
        panel: Option<&Window>,
        geometry: Rect,
    ) {
        self.minimized_panel_id.set(panel.map(Window::id));
        self.minimized_geometry.set(if panel.is_some() {
            geometry
        } else {
            Rect::default()
        });
        self.state.update_minimize_target(tree);
    }
    pub fn minimized_panel(&self) -> Option<Rc<Window>> {
        self.host()?.window_by_id(self.minimized_panel_id.get()?)
    }
    pub fn minimized_snapshot(&self) -> Bitmap<'static> {
        self.minimized_snapshot.borrow().clone()
    }
    pub fn set_minimized_snapshot(&self, tree: &mut SurfaceHierarchy, bitmap: Bitmap<'static>) {
        self.set_snapshot_with_provenance(tree, bitmap, None);
    }
    pub(crate) fn preview_epoch(&self) -> Option<u64> {
        self.preview_epoch.get()
    }
    pub(super) fn set_snapshot_with_provenance(
        &self,
        tree: &mut SurfaceHierarchy,
        bitmap: Bitmap<'static>,
        epoch: Option<u64>,
    ) {
        self.preview_epoch.set(epoch);
        if bitmap.is_null() && self.minimized_snapshot.borrow().is_null() {
            return;
        }
        self.minimized_snapshot.replace(bitmap);
        self.notify(tree, |o, t| o.on_window_minimized_snapshot_changed(t, self));
    }
    pub fn begin_minimize_handoff(&self, tree: &mut SurfaceHierarchy) {
        if !self.node().is_some_and(|n| {
            n.with(|n| {
                n.behavior::<WindowAnimation>()
                    .is_some_and(|a| a.is_holding())
            })
            .unwrap_or(false)
        }) || self.state_type() != WindowStateType::Minimized
        {
            return;
        }
        let handoff = self.minimize_handoff.get().wrapping_add(1);
        self.minimize_handoff.set(handoff);
        if let Some(host) = self.host() {
            let host_weak = Rc::downgrade(&host);
            let id = self.id;
            host.run_later(
                Duration::from_millis(250),
                Box::new(move |tree| {
                    if let Some(window) = host_weak
                        .upgrade()
                        .and_then(|h| h.window_by_id(id))
                        .filter(|w| w.minimize_handoff.get() == handoff)
                    {
                        window.end_minimize_handoff(tree);
                    }
                }),
            );
        }
        self.notify(tree, |o, t| o.on_window_minimize_landed(t, self));
    }
    pub fn end_minimize_handoff(&self, tree: &mut SurfaceHierarchy) {
        self.minimize_handoff
            .set(self.minimize_handoff.get().wrapping_add(1));
        let held = self.node().is_some_and(|n| {
            n.with(|n| {
                let held = n
                    .behavior::<WindowAnimation>()
                    .is_some_and(|a| a.is_holding());
                if held {
                    WindowAnimation::release_hold(n);
                }
                held
            })
            .unwrap_or(false)
        });
        if held {
            if let Some(host) = self.host() {
                host.restack_scene(tree);
                host.schedule_repaint();
            }
        }
    }
    fn notify_minimizing_windows(&self, tree: &mut SurfaceHierarchy) {
        if let Some(host) = self.host() {
            for window in host.windows() {
                if window.id() != self.id && window.minimized_panel_id.get() == Some(self.id) {
                    window.state.update_minimize_target(tree);
                }
            }
        }
    }
    pub fn notify_restore_finished(&self, tree: &mut SurfaceHierarchy) {
        self.notify(tree, |o, t| o.on_window_restore_finished(t, self));
    }
    pub fn set_close_callback(&self, callback: Option<Callback>) {
        self.close_callback.replace(callback);
    }
    /// Restricted controllers must never fall back to the ordinary close
    /// policy (which can disconnect X11 or force-quit). Backends opt in with
    /// a side-effect-free capability query and a graceful-only request.
    pub fn set_graceful_close_callback(
        &self,
        tree: &mut SurfaceHierarchy,
        callback: Option<GracefulClose>,
    ) {
        self.graceful_close.replace(callback);
        self.notify_graceful_close_changed(tree);
    }
    pub fn notify_graceful_close_changed(&self, tree: &mut SurfaceHierarchy) {
        self.notify(tree, |o, t| o.on_window_task_eligibility_changed(t, self));
    }
    pub fn can_gracefully_close(&self) -> bool {
        !self.is_retired()
            && self.is_responsive()
            && self
                .graceful_close
                .borrow()
                .clone()
                .is_some_and(|cb| cb(false))
    }
    pub fn request_graceful_close(&self) -> bool {
        if self.is_retired() || !self.is_responsive() {
            return false;
        }
        let cb = self.graceful_close.borrow().clone();
        cb.is_some_and(|cb| cb(true))
    }
    pub fn can_close(&self) -> bool {
        self.close_callback.borrow().is_some()
    }
    pub fn set_ping_callback(&self, callback: Option<Callback>) {
        self.ping_callback.replace(callback);
    }
    pub fn set_kill_callback(&self, callback: Option<Callback>) {
        self.kill_callback.replace(callback);
    }
    pub fn kill(&self) {
        let callback = self.kill_callback.borrow().clone();
        if let Some(c) = callback {
            c();
        }
    }
    pub fn ping(&self) {
        if self.is_shell_window() {
            return;
        }
        let callback = self.ping_callback.borrow().clone();
        if let Some(c) = callback {
            c();
            if !self.is_responsive() {
                if let Some(host) = self.host() {
                    host.prompt_not_responding(self);
                }
            }
        }
    }
    pub fn request_close(&self) {
        if !self.is_responsive() && self.kill_callback.borrow().is_some() {
            if let Some(host) = self.host() {
                if !host.prompt_not_responding(self) {
                    host.force_quit(self);
                }
            }
            return;
        }
        if self.close_callback.borrow().is_none() {
            return;
        }
        self.ping();
        let callback = self.close_callback.borrow().clone();
        if let Some(c) = callback {
            c();
        }
    }
    pub fn transient_parent(&self) -> Option<Rc<Window>> {
        self.transient_parent.borrow().upgrade()
    }
    pub fn transient_children(&self) -> Vec<Rc<Window>> {
        self.transient_children
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    pub fn set_transient_parent(
        &self,
        tree: &mut SurfaceHierarchy,
        parent: Option<&Rc<Window>>,
    ) -> bool {
        TransientManager::set_transient_parent(tree, self, parent)
    }
    pub fn refresh_visual(&self, tree: &SurfaceHierarchy) {
        if let Some(visual) = self.visual.borrow().clone() {
            visual.update(tree);
        }
    }
    pub fn maximize(&self, tree: &mut SurfaceHierarchy) {
        self.state.on_event(tree, WmEvent::Maximize);
    }
    pub fn snap_primary(&self, tree: &mut SurfaceHierarchy) {
        self.state.on_event(tree, WmEvent::SnapPrimary);
    }
    pub fn snap_secondary(&self, tree: &mut SurfaceHierarchy) {
        self.state.on_event(tree, WmEvent::SnapSecondary);
    }
    pub fn minimize(&self, tree: &mut SurfaceHierarchy) {
        self.state.on_event(tree, WmEvent::Minimize);
    }
    pub fn restore(&self, tree: &mut SurfaceHierarchy) {
        self.state.on_event(tree, WmEvent::Restore);
    }
    pub fn set_fullscreen(&self, tree: &mut SurfaceHierarchy, fullscreen: bool) {
        if fullscreen {
            self.state.on_event(tree, WmEvent::Fullscreen);
        } else if self.state_type() == WindowStateType::Fullscreen {
            self.restore(tree);
        }
    }
    pub fn request_bounds(&self, tree: &mut SurfaceHierarchy, bounds: Rect) {
        self.state.on_event(tree, WmEvent::SetBounds(bounds));
    }
}
impl SurfaceObserver for Window {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if Some(id) != self.root_surface() {
            return;
        }
        if let Some(observer) = self.surface_observer.take() {
            tree.remove_surface_observer(id, observer);
        }
        self.detach_surface_node(tree);
        self.root_surface.set(None);
        if let Some(host) = self.host() {
            host.destroy_window(tree, self);
        } else {
            self.shutdown(tree);
        }
    }
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if Some(id) != self.root_surface() {
            return;
        }
        self.notify_content(tree);
        self.update_surface_target_bounds(tree);
        self.place_sheets(tree);
    }
    fn on_surface_fullscreen_bars_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if Some(id) == self.root_surface() && self.state_type() == WindowStateType::Fullscreen {
            self.notify(tree, |o, t| o.on_window_fullscreen_bars_changed(t, self));
        }
    }
    fn on_surface_window_hints_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if Some(id) != self.root_surface() {
            return;
        }
        let Some(surface) = tree.surface(id) else {
            return;
        };
        let (shape, casts, shadow, opacity, always, above) = (
            surface.body_shape().clone(),
            surface.casts_shadow(),
            surface.shadow_opacity(),
            surface.opacity(),
            surface.always_on_top(),
            surface.level() == WindowLevel::AboveDock,
        );
        let shape_changed = *self.body_shape.borrow() != shape;
        let casts_changed = self.casts_shadow.get() != casts;
        if shape_changed || casts_changed {
            self.body_shape.replace(shape);
            self.casts_shadow.set(casts);
            self.refresh_visual(tree);
            self.notify(tree, |o, t| o.on_window_client_decoration_changed(t, self));
        }
        if self.shadow_opacity.replace(shadow) != shadow {
            self.notify(tree, |o, t| o.on_window_shadow_opacity_changed(t, self));
        }
        if self.surface_opacity.replace(opacity) != opacity {
            self.update_opacity();
        }
        self.notify(tree, |o, t| o.on_window_task_eligibility_changed(t, self));
        if always == self.surface_always_on_top.get() && above == self.surface_above_dock.get() {
            return;
        }
        let was = self.is_always_on_top();
        let was_above = self.surface_above_dock.replace(above);
        self.surface_always_on_top.set(always);
        if was != self.is_always_on_top() || was_above != above {
            if let Some(host) = self.host() {
                host.on_window_stacking_changed(tree, self);
            }
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        if self.retired.get() {
            return;
        }
        // The manager normally calls shutdown with the live tree so observers
        // are notified synchronously. Fail-safe owner drop still returns the
        // native surface node and removes its registration after reentry.
        let root = self.root_surface.take();
        let observer = self.surface_observer.take();
        let node = self.node.get_mut().take();
        let position = self.bounds.get().top_left() + self.surface_origin.get();
        let popup = self.kind == WindowType::Popup;
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(root) = root {
                if popup {
                    tree.set_hidden(root, true);
                }
                if let Some(observer) = observer {
                    tree.remove_surface_observer(root, observer);
                }
                if node.is_some() {
                    let container = tree.surface_container();
                    tree.reparent_surface_node(root, container.as_ref());
                    tree.set_surface_position(root, position);
                }
            }
            if let Some(node) = node {
                node.with(WindowAnimation::close);
            }
        });
    }
}
