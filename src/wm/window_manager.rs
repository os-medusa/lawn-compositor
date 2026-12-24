// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Original WindowManager ownership, single-output fallback, placement,
// stacking and activation. Additional source display/shell/desk/input
// controllers are wired as their original models are ported.
use super::{
    activation::{Activation, ActivationObserver},
    anchored_placement::place_at_anchor,
    mru_window_tracker::MruWindowTracker,
    placement::{Placement, adjust_bounds_to_ensure_minimum_visibility, adjust_bounds_to_fit},
    transient_manager::TransientManager,
    types::{FocusPolicy, InsetsExt, ScreenEdge, WindowRole, WindowType},
    window::{Window, WindowHost},
    window_frame::FrameProvider,
    window_manager_stacking::WindowStacking,
    window_modality_controller::WindowModalityController,
    window_positioner,
    wm_event::WmEvent,
    work_area::ExclusiveZones,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::ResizeAnchor,
    },
    decoration::window_visual_style::WindowVisualStyle,
    input::{seat::Seat, session_gate::SessionGate},
    scene::{
        node::NodeRef,
        window_animation::{AnimationStyle, WindowAnimation},
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, Rect, Size},
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::Duration,
};

pub struct WindowInit {
    pub kind: WindowType,
    pub origin: Point,
    pub requested_size: Size,
    pub title: String,
    pub application_id: String,
    pub process_id: i64,
    pub decorated: bool,
    pub minimum_size: Size,
    pub maximum_size: Size,
    pub focus_policy: FocusPolicy,
    pub transient_parent: Option<Rc<Window>>,
    pub position_managed: bool,
    pub modal: bool,
    pub output: Rect,
    pub close_callback: Option<Rc<dyn Fn()>>,
}
impl Default for WindowInit {
    fn default() -> Self {
        Self {
            kind: WindowType::Normal,
            origin: Point::default(),
            requested_size: Size::default(),
            title: String::new(),
            application_id: String::new(),
            process_id: 0,
            decorated: false,
            minimum_size: Size::new(1, 1),
            maximum_size: Size::default(),
            focus_policy: FocusPolicy::Normal,
            transient_parent: None,
            position_managed: false,
            modal: false,
            output: Rect::default(),
            close_callback: None,
        }
    }
}
#[derive(Clone, Copy)]
struct RememberedPlacement {
    bounds: Rect,
    output: Rect,
}
pub struct WindowManager {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    event_loop: Rc<EventLoop>,
    seat: Option<Rc<Seat>>,
    container: Option<NodeRef>,
    activation: OnceCell<Rc<Activation>>,
    modality: OnceCell<WindowModalityController>,
    mru: OnceCell<Rc<MruWindowTracker>>,
    owned: RefCell<Vec<Rc<Window>>>,
    stacking: WindowStacking,
    frame_provider: RefCell<Option<Rc<dyn FrameProvider>>>,
    style: Cell<WindowVisualStyle>,
    gate: RefCell<Option<Rc<dyn SessionGate>>>,
    output: Cell<Rect>,
    work: Cell<Rect>,
    zones: RefCell<ExclusiveZones>,
    placement: Placement,
    remembered: RefCell<HashMap<(String, String), RememberedPlacement>>,
}
impl WindowManager {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        event_loop: Rc<EventLoop>,
        seat: Option<Rc<Seat>>,
    ) -> Rc<Self> {
        let container = dispatcher.read(|t| t.surface_container());
        let manager = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            dispatcher,
            event_loop,
            seat,
            container,
            activation: OnceCell::new(),
            modality: OnceCell::new(),
            mru: OnceCell::new(),
            owned: RefCell::default(),
            stacking: WindowStacking::new(),
            frame_provider: RefCell::default(),
            style: Cell::new(Default::default()),
            gate: RefCell::default(),
            output: Cell::default(),
            work: Cell::default(),
            zones: RefCell::default(),
            placement: Placement,
            remembered: RefCell::default(),
        });
        let h: Rc<dyn WindowHost> = manager.clone();
        let activation = Rc::new(Activation::new(&h));
        let observer: Rc<dyn ActivationObserver> = manager.clone();
        activation.add_observer(&observer);
        let mru = MruWindowTracker::new(&h, &activation);
        assert!(
            manager
                .modality
                .set(WindowModalityController::new(&activation))
                .is_ok()
        );
        assert!(manager.mru.set(mru).is_ok());
        assert!(manager.activation.set(activation).is_ok());
        manager
    }
    pub fn activation(&self) -> &Rc<Activation> {
        self.activation.get().unwrap()
    }
    pub fn mru_tracker(&self) -> &Rc<MruWindowTracker> {
        self.mru.get().unwrap()
    }
    pub fn modality(&self) -> &WindowModalityController {
        self.modality.get().unwrap()
    }
    pub fn windows(&self) -> Vec<Rc<Window>> {
        self.stacking.windows()
    }
    pub fn window_by_id(&self, id: u64) -> Option<Rc<Window>> {
        self.windows().into_iter().find(|w| w.id() == id)
    }
    pub fn has_window(&self, w: &Window) -> bool {
        self.stacking.has_window(w)
    }
    pub fn window_for_root_surface(&self, id: SurfaceId) -> Option<Rc<Window>> {
        self.windows()
            .into_iter()
            .find(|w| w.root_surface() == Some(id))
    }
    pub fn window_for_surface(
        &self,
        t: &SurfaceHierarchy,
        mut id: SurfaceId,
    ) -> Option<Rc<Window>> {
        t.surface(id)?;
        while let Some(parent) = t.parent_surface(id) {
            id = parent;
        }
        self.window_for_root_surface(id)
            .or_else(|| self.stacking.surface_owner(id))
    }
    pub fn set_frame_provider(&self, provider: Option<Rc<dyn FrameProvider>>) {
        self.frame_provider.replace(provider);
    }
    pub fn set_visual_style(&self, t: &SurfaceHierarchy, style: WindowVisualStyle) {
        if self.style.replace(style) != style {
            for w in self.windows() {
                w.refresh_visual(t);
            }
        }
    }
    pub fn set_session_gate(&self, gate: Option<Rc<dyn SessionGate>>) {
        self.gate.replace(gate);
    }
    pub fn output_bounds(&self) -> Rect {
        self.output.get()
    }
    pub fn work_area(&self) -> Rect {
        self.work.get()
    }
    pub fn set_output_bounds(&self, t: &mut SurfaceHierarchy, output: Rect) {
        if self.output.replace(output) != output {
            self.apply_exclusive_zones(t);
        }
    }
    pub fn set_work_area(&self, t: &mut SurfaceHierarchy, bounds: Rect) {
        let area = bounds.intersected(self.output.get());
        if area.is_empty() || self.work.get() == area {
            return;
        }
        self.work.set(area);
        for w in self.windows() {
            if self.has_window(&w) {
                w.state().on_event(t, WmEvent::WorkAreaChanged);
            }
        }
    }
    fn apply_exclusive_zones(&self, t: &mut SurfaceHierarchy) {
        let output = self.output.get();
        let zone = self.zones.borrow();
        let maximized = zone.has_yielding_zone()
            && self.windows().iter().any(|w| {
                w.role() == WindowRole::Normal
                    && !w.is_popup()
                    && w.is_visible()
                    && w.state().is_maximized()
            });
        let area = zone.apply_output(output, "", true, maximized);
        drop(zone);
        self.set_work_area(t, area);
    }
    pub fn set_exclusive_zone(
        &self,
        t: &mut SurfaceHierarchy,
        token: u64,
        edge: ScreenEdge,
        thickness: i32,
        output_name: &str,
        yields: bool,
    ) {
        if self
            .zones
            .borrow_mut()
            .set(token, edge, thickness, output_name, yields)
        {
            self.apply_exclusive_zones(t);
        }
    }
    pub fn clear_exclusive_zone(&self, t: &mut SurfaceHierarchy, token: u64) {
        if self.zones.borrow_mut().clear(token) {
            self.apply_exclusive_zones(t);
        }
    }
    fn placement_work_area_for_output(&self, output: Rect) -> Rect {
        if output != self.output.get() {
            return Rect::default();
        }
        self.zones
            .borrow()
            .apply_output(output, "", true, false)
            .intersected(output)
    }
    fn requested_placement(&self, t: &SurfaceHierarchy, w: &Window, bounds: &mut Rect) -> bool {
        let Some(position) = w
            .root_surface()
            .and_then(|id| t.surface(id))
            .and_then(|s| s.requested_position())
        else {
            return false;
        };
        bounds.move_top_left(position - w.frame_insets().top_left());
        let work = self.work_area_for(w, Some(*bounds));
        adjust_bounds_to_ensure_minimum_visibility(
            self.visible_area_for(w, *bounds),
            bounds,
            work,
            w.is_resizable(),
        );
        true
    }
    fn remember_placement(&self, t: &SurfaceHierarchy, w: &Window) {
        let Some(surface) = w.root_surface().and_then(|id| t.surface(id)) else {
            return;
        };
        let app = w.application_id();
        if surface.restore_id().is_empty()
            || app.is_empty()
            || w.is_popup()
            || w.is_shell_window()
            || w.transient_parent().is_some()
        {
            return;
        }
        let bounds = if w.state().is_normal() {
            w.bounds()
        } else if (w.state().is_maximized() || w.state().is_fullscreen())
            && w.state().has_restore_bounds()
        {
            w.state().restore_bounds()
        } else {
            return;
        };
        self.remembered.borrow_mut().insert(
            (app, surface.restore_id().into()),
            RememberedPlacement {
                bounds,
                output: self.output_bounds_for(w),
            },
        );
    }
    fn restore_placement(&self, t: &SurfaceHierarchy, w: &Window, bounds: &mut Rect) -> bool {
        let Some(surface) = w.root_surface().and_then(|id| t.surface(id)) else {
            return false;
        };
        if surface.restore_id().is_empty() {
            return false;
        }
        let Some(record) = self
            .remembered
            .borrow()
            .get(&(w.application_id(), surface.restore_id().into()))
            .copied()
        else {
            return false;
        };
        let work = self.placement_work_area_for_output(record.output);
        if work.is_empty() {
            return false;
        }
        bounds.move_top_left(record.bounds.top_left());
        if surface.resize_anchor() == ResizeAnchor::Center {
            *bounds = bounds.translated(
                (record.bounds.width() - bounds.width()) / 2,
                (record.bounds.height() - bounds.height()) / 2,
            );
        }
        adjust_bounds_to_fit(work, bounds);
        true
    }
    pub fn create_window(
        &self,
        t: &mut SurfaceHierarchy,
        root: Option<SurfaceId>,
        init: WindowInit,
    ) -> Option<Rc<Window>> {
        let host: Rc<dyn WindowHost> = self.this.upgrade()?;
        let w = Window::new(
            t,
            self.dispatcher.clone(),
            Some(&host),
            root,
            init.title,
            init.kind,
        )?;
        self.owned.borrow_mut().push(w.clone());
        w.set_application_id(t, init.application_id);
        w.set_process_id(init.process_id);
        w.set_minimum_size(init.minimum_size);
        w.set_maximum_size(init.maximum_size);
        w.set_focus_policy(if w.is_popup() {
            FocusPolicy::NoFocus
        } else {
            init.focus_policy
        });
        w.set_resizable(!w.is_popup());
        w.set_close_callback(init.close_callback);
        w.set_transient_parent(t, init.transient_parent.as_ref());
        w.set_modal(t, init.modal);
        if w.is_popup() {
            let mut root = w.clone();
            while let Some(p) = root.transient_parent().filter(|p| self.has_window(p)) {
                root = p;
            }
            if root.role() == WindowRole::Dock {
                if let Some(n) = w.node() {
                    n.with(|n| WindowAnimation::set_style(n, AnimationStyle::None));
                }
            }
        }
        self.stacking.add(&w);
        w.set_decorated(t, init.decorated && !w.is_shell_window() && !w.is_popup());
        let mut size = init.requested_size;
        if size.is_empty() {
            size = root
                .and_then(|id| t.surface(id))
                .map(|s| s.content_size())
                .unwrap_or_default();
        }
        if size.is_empty() {
            size = Size::new(1, 1);
        }
        if w.is_popup() {
            w.set_bounds(t, Rect::from_origin_size(init.origin, size));
        } else if let Some(parent) = w.transient_parent() {
            let mut bounds = self.placement.place_transient(
                w.frame_insets().outset_size(size),
                parent.bounds(),
                parent.frame_insets().top,
                self.work_area_for(&parent, None),
            );
            self.requested_placement(t, &w, &mut bounds);
            w.set_bounds(t, bounds);
        } else {
            let mut work = self.placement_work_area_for_output(init.output);
            if work.is_empty() {
                work = self.placement_work_area_for_output(self.output.get());
            }
            if work.is_empty() {
                work = self.work_area_for(&w, None);
            }
            w.set_bounds(
                t,
                self.placement
                    .place(w.frame_insets().outset_size(size), work),
            );
            if init.position_managed {
                let mut bounds = w.bounds();
                if let Some(anchor) = root
                    .and_then(|id| t.surface(id))
                    .and_then(|s| s.placement_anchor())
                    .filter(|_| !work.is_empty())
                {
                    bounds = place_at_anchor(bounds.size(), &anchor, work);
                } else if !self.requested_placement(t, &w, &mut bounds)
                    && !self.restore_placement(t, &w, &mut bounds)
                {
                    bounds =
                        window_positioner::bounds_for_new_window(&w, bounds, self.activation());
                }
                w.set_bounds(t, bounds);
            }
        }
        self.restack_scene(t);
        Some(w)
    }
    pub fn destroy_window(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let owned = {
            let mut windows = self.owned.borrow_mut();
            let Some(i) = windows.iter().position(|x| x.id() == w.id()) else {
                return;
            };
            windows.remove(i)
        };
        self.remember_placement(t, w);
        self.stacking.remove(w);
        TransientManager::window_destroying(t, w);
        self.activation().on_window_removing(t, w);
        self.mru_tracker().on_window_removed(w);
        owned.shutdown(t);
        self.restack_scene(t);
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        while let Some(w) = self.windows().last().cloned() {
            self.destroy_window(t, &w);
        }
    }
    pub fn stack_at_bottom_of_layer(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.stacking.insert_into_stacking_order(w, true);
            self.restack_scene(t);
            self.schedule_repaint();
        }
    }
    pub fn raise(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.stacking.raise(w);
            self.restack_scene(t);
            self.schedule_repaint();
        }
    }
    pub fn restack_scene(&self, t: &SurfaceHierarchy) {
        self.stacking.restack_scene(t);
    }
    pub fn set_surface_owner(&self, surface: SurfaceId, owner: Option<&Window>) {
        self.stacking.set_surface_owner(surface, owner);
    }
    pub fn clear_surface_owner(&self, t: &SurfaceHierarchy, surface: SurfaceId) {
        self.stacking.clear_surface_owner(surface);
        self.restack_scene(t);
    }
    pub fn set_auxiliary_surface(
        &self,
        t: &mut SurfaceHierarchy,
        surface: SurfaceId,
        owner: Option<&Window>,
    ) {
        if t.surface(surface).is_none() {
            return;
        }
        if t.surface_node(surface)
            .is_some_and(|n| n.with(|n| n.parent().is_none()).unwrap_or(false))
        {
            if let Some(container) = t.surface_container() {
                t.reparent_surface_node(surface, Some(&container));
            }
        }
        if self.stacking.set_auxiliary_surface(surface, owner) {
            self.restack_scene(t);
        }
    }
    pub fn set_drag_overlay(
        &self,
        t: &SurfaceHierarchy,
        node: Option<NodeRef>,
        below: Option<&Window>,
    ) {
        self.stacking.set_drag_overlay(node, below);
        self.restack_scene(t);
    }
    pub fn set_desk_overlays(&self, t: &SurfaceHierarchy, nodes: Vec<NodeRef>) {
        self.stacking.set_desk_overlays(nodes);
        self.restack_scene(t);
    }
    pub fn set_dock_transitions_above_panels(&self, t: &SurfaceHierarchy, above: bool) {
        self.stacking.set_dock_transitions_above_panels(above);
        self.restack_scene(t);
    }
}
impl WindowHost for WindowManager {
    fn frame_provider(&self) -> Option<Rc<dyn FrameProvider>> {
        self.frame_provider.borrow().clone()
    }
    fn visual_style(&self) -> WindowVisualStyle {
        self.style.get()
    }
    fn windows(&self) -> Vec<Rc<Window>> {
        self.windows()
    }
    fn output_bounds(&self) -> Rect {
        self.output.get()
    }
    fn work_area_for(&self, w: &Window, _: Option<Rect>) -> Rect {
        if w.is_shell_window() || w.is_above_dock() {
            self.output.get()
        } else {
            self.work.get()
        }
    }
    fn visible_area_for(&self, w: &Window, bounds: Rect) -> Rect {
        let mut area = self.work_area_for(w, Some(bounds));
        let output = self.output.get();
        if !area.is_empty() && output.bottom() > area.bottom() {
            area.set_bottom(output.bottom());
        }
        area
    }
    fn on_window_stacking_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.stacking.insert_into_stacking_order(w, false);
            self.restack_scene(t);
            self.schedule_repaint();
        }
    }
    fn on_window_modal_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.modality().update_modality(t, w, true);
        }
    }
    fn on_window_modality_inputs_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.modality().update_modality(t, w, false);
        }
    }
    fn place_sheet(&self, t: &mut SurfaceHierarchy, sheet: &Window) {
        if !self.has_window(sheet) {
            return;
        }
        let Some(parent) = sheet.transient_parent().filter(|w| self.has_window(w)) else {
            return;
        };
        let p = parent.bounds().top_left();
        let bounds = parent.presented_bounds(t).translated(p.x, p.y);
        let size = sheet.bounds().size();
        sheet.set_client_position(
            t,
            Point::new(
                bounds.x() + (bounds.width() - size.width) / 2,
                bounds.y() + (bounds.height() - size.height) / 2,
            ),
        );
    }
    fn restack_scene(&self, t: &mut SurfaceHierarchy) {
        WindowManager::restack_scene(self, t);
    }
    fn allows_activation(&self) -> bool {
        self.gate
            .borrow()
            .as_ref()
            .is_none_or(|g| g.allows_activation())
    }
    fn raise_window(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.raise(t, w);
    }
    fn activate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.activation().activate(t, Some(w))
    }
    fn deactivate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.activation().deactivate(t, w)
    }
    fn destroy_window(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.destroy_window(t, w)
    }
    fn schedule_repaint(&self) {
        if let Some(n) = &self.container {
            n.with(|n| n.request_frame());
        }
    }
    fn run_later(&self, delay: Duration, callback: Box<dyn FnOnce(&mut SurfaceHierarchy)>) {
        let host = self.this.clone();
        let guarded = move || {
            if let Some(host) = host.upgrade() {
                host.dispatcher.mutate_when_idle(callback);
            }
        };
        if delay.is_zero() {
            self.event_loop.post(move |_| guarded());
        } else {
            let cb = RefCell::new(Some(guarded));
            let _ = self.event_loop.start_timer(delay, false, move |_| {
                if let Some(cb) = cb.borrow_mut().take() {
                    cb();
                }
            });
        }
    }
}
impl ActivationObserver for WindowManager {
    fn on_window_activated(
        &self,
        t: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        _: Option<&Window>,
    ) {
        if let Some(seat) = &self.seat {
            seat.set_focused_surface(t, gained.and_then(Window::root_surface), false);
        }
    }
}
impl Drop for WindowManager {
    fn drop(&mut self) {
        let windows = std::mem::take(self.owned.get_mut());
        if !windows.is_empty() {
            let seat = self.seat.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                if let Some(seat) = seat {
                    seat.set_focused_surface(t, None, false);
                }
                for w in windows {
                    w.shutdown(t);
                }
            });
        }
    }
}
