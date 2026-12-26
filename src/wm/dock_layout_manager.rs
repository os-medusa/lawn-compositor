// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/shelf/shelf_layout_manager.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! Source DockLayoutManager; owns only the window-manager edge-surface policy.
//! The shell's existing DockWindow layout, content and magnification stay separate.
use super::{
    types::{ScreenEdge, WindowRole, WindowStateType},
    window::{Window, WindowHost, WindowObserverId},
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
    window_observer::WindowObserver,
};
use crate::compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect},
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    time::Duration,
};

pub const REVEAL_STRIP_PX: i32 = 5;
pub const AUTO_HIDE_DELAY_MS: u64 = 200;
pub const SLIDE_DURATION_MS: i32 = 200;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockAutoHideBehavior {
    #[default]
    Never,
    Always,
    WhenObstructed,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockVisibilityState {
    #[default]
    Visible,
    AutoHide,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockAutoHideState {
    #[default]
    Shown,
    Hidden,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceState {
    #[default]
    Default,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeDockPolicy {
    pub edge: ScreenEdge,
    pub behavior: DockAutoHideBehavior,
    pub rest_thickness: i32,
    pub reach: i32,
    pub hold_open: bool,
}

fn is_edge_surface(w: &Window) -> bool {
    !w.is_popup()
        && (matches!(w.role(), WindowRole::Dock | WindowRole::Panel)
            || w.native_dock_policy().is_some())
}
fn is_workspace_window(w: &Window) -> bool {
    w.role() == WindowRole::Normal && !w.is_popup() && w.is_visible()
}
fn is_fullscreen_or_over_fullscreen(w: &Window) -> bool {
    if w.state_type() == WindowStateType::Fullscreen {
        return true;
    }
    let mut parent = w.transient_parent();
    while let Some(w) = parent {
        if w.state_type() == WindowStateType::Fullscreen {
            return true;
        }
        parent = w.transient_parent();
    }
    false
}
fn edge_for(bounds: Rect, output: Rect) -> ScreenEdge {
    if bounds.width() >= bounds.height() {
        if bounds.top() - output.top() < output.bottom() - bounds.bottom() {
            ScreenEdge::Top
        } else {
            ScreenEdge::Bottom
        }
    } else if bounds.left() - output.left() < output.right() - bounds.right() {
        ScreenEdge::Left
    } else {
        ScreenEdge::Right
    }
}
fn reached_bounds(dock: &Window, edge: ScreenEdge) -> Rect {
    let mut bounds = dock.bounds();
    let reach = dock
        .native_dock_policy()
        .map_or_else(|| dock.edge_reach(), |p| p.reach);
    if reach <= 0 {
        return bounds;
    }
    match edge {
        ScreenEdge::Top => bounds.set_bottom(bounds.bottom().min(bounds.top() + reach)),
        ScreenEdge::Bottom => bounds.set_top(bounds.top().max(bounds.bottom() - reach)),
        ScreenEdge::Left => bounds.set_right(bounds.right().min(bounds.left() + reach)),
        ScreenEdge::Right => bounds.set_left(bounds.left().max(bounds.right() - reach)),
    }
    bounds
}
fn hidden_offset(bounds: Rect, output: Rect, edge: ScreenEdge) -> Point {
    match edge {
        ScreenEdge::Top => Point::new(0, output.top() - bounds.bottom()),
        ScreenEdge::Bottom => Point::new(0, output.bottom() - bounds.top()),
        ScreenEdge::Left => Point::new(output.left() - bounds.right(), 0),
        ScreenEdge::Right => Point::new(output.right() - bounds.left(), 0),
    }
}
fn reveal_strip(output: Rect, edge: ScreenEdge) -> Rect {
    match edge {
        ScreenEdge::Top => Rect::new(output.left(), output.top(), output.width(), REVEAL_STRIP_PX),
        ScreenEdge::Bottom => Rect::new(
            output.left(),
            output.bottom() - REVEAL_STRIP_PX,
            output.width(),
            REVEAL_STRIP_PX,
        ),
        ScreenEdge::Left => Rect::new(
            output.left(),
            output.top(),
            REVEAL_STRIP_PX,
            output.height(),
        ),
        ScreenEdge::Right => Rect::new(
            output.right() - REVEAL_STRIP_PX,
            output.top(),
            REVEAL_STRIP_PX,
            output.height(),
        ),
    }
}
fn shown_region(bounds: Rect, output: Rect, edge: ScreenEdge) -> Rect {
    let mut region = bounds;
    match edge {
        ScreenEdge::Top => region.set_top(output.top()),
        ScreenEdge::Bottom => region.set_bottom(output.bottom()),
        ScreenEdge::Left => region.set_left(output.left()),
        ScreenEdge::Right => region.set_right(output.right()),
    }
    region
}
fn ease_out(t: f64) -> f64 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

struct Dock {
    visibility: Cell<DockVisibilityState>,
    auto_hide: Cell<DockAutoHideState>,
    edge: Cell<ScreenEdge>,
    timer: Rc<Timer>,
    pointer_over: Cell<bool>,
    sliding: Cell<bool>,
    slide_started: Cell<Option<f64>>,
    slide_from: Cell<Point>,
    slide_to: Cell<Point>,
    offset: Cell<Point>,
    parked: Cell<bool>,
    revealed_over: Cell<u64>,
    reveal_sent: Cell<i32>,
    pushed: Cell<u64>,
}
impl Dock {
    fn new(timer: Rc<Timer>) -> Self {
        Self {
            visibility: Cell::default(),
            auto_hide: Cell::default(),
            edge: Cell::new(ScreenEdge::Bottom),
            timer,
            pointer_over: Cell::default(),
            sliding: Cell::default(),
            slide_started: Cell::default(),
            slide_from: Cell::default(),
            slide_to: Cell::default(),
            offset: Cell::default(),
            parked: Cell::default(),
            revealed_over: Cell::default(),
            reveal_sent: Cell::default(),
            pushed: Cell::default(),
        }
    }
}
struct ObservedWindow {
    window: Weak<Window>,
    observer: WindowObserverId,
}
struct UpdateGuard<'a>(&'a Cell<bool>);
impl Drop for UpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub struct DockLayoutManager {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    behavior: Cell<DockAutoHideBehavior>,
    session_starting: Cell<bool>,
    session_ending: Cell<bool>,
    docks: RefCell<BTreeMap<u64, Rc<Dock>>>,
    pub(crate) native_work_area_changed: Signal<()>,
    pointer: Cell<Option<PointF>>,
    overview_progress: Cell<f64>,
    observer: Cell<Option<ManagerObserverId>>,
    windows: RefCell<BTreeMap<u64, ObservedWindow>>,
    constraint_subscription: RefCell<Subscription>,
    updating: Cell<bool>,
    update_pending: Cell<bool>,
}
impl DockLayoutManager {
    pub(crate) fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            behavior: Cell::default(),
            session_starting: Cell::default(),
            session_ending: Cell::default(),
            docks: RefCell::default(),
            native_work_area_changed: Default::default(),
            pointer: Cell::new(manager.seat().map(|seat| seat.pointer_location())),
            overview_progress: Cell::default(),
            observer: Cell::default(),
            windows: RefCell::default(),
            constraint_subscription: RefCell::default(),
            updating: Cell::default(),
            update_pending: Cell::default(),
        });
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.observer.set(Some(manager.add_observer(&observer)));
        if let Some(seat) = manager.seat() {
            let weak = Rc::downgrade(&this);
            let _ = this.constraint_subscription.replace(
                seat.pointer_constraints().active_changed.connect(move |_| {
                    if let Some(layout) = weak.upgrade() {
                        let weak = Rc::downgrade(&layout);
                        layout.dispatcher.mutate_when_idle(move |t| {
                            if let Some(layout) = weak.upgrade() {
                                layout.update(t);
                            }
                        });
                    }
                }),
            );
        }
        for window in manager.windows() {
            this.observe(&window);
        }
        this
    }
    fn observe(&self, w: &Window) {
        if self.windows.borrow().contains_key(&w.id()) {
            return;
        }
        if let Some(this) = self.this.upgrade() {
            let observer: Rc<dyn WindowObserver> = this;
            self.windows.borrow_mut().insert(
                w.id(),
                ObservedWindow {
                    window: w.reference(),
                    observer: w.add_observer(&observer),
                },
            );
        }
    }
    fn dock_for(&self, w: &Window) -> Option<Rc<Dock>> {
        self.docks.borrow().get(&w.id()).cloned()
    }
    /// Reuse the WM's seat, timers, fullscreen constraints and presentation
    /// offsets without changing the layer-shell role or creating a second window.
    pub(crate) fn set_native_policy(
        &self,
        t: &mut SurfaceHierarchy,
        window: &Window,
        next: Option<NativeDockPolicy>,
    ) {
        if !window.replace_native_dock_policy(next) {
            return;
        }
        if next.is_none() {
            if let Some(entry) = self.docks.borrow_mut().remove(&window.id()) {
                entry.timer.stop();
            }
            window.set_presentation_offset(t, Point::default());
            window.set_presentation_offset_target(t, Point::default());
            window.set_presentation_hidden(false);
            if let Some(node) = window.node() {
                node.with(|n| n.set_event_targeting_blocked(false));
            }
            if let Some(wm) = self.manager.upgrade() {
                wm.set_dock_hidden(window, false);
            }
        }
        self.update(t);
    }
    pub(crate) fn set_native_overview_policy(
        &self,
        t: &mut SurfaceHierarchy,
        window: &Window,
        policy: Option<(ScreenEdge, Rect)>,
    ) {
        window.set_native_overview_policy(policy);
        self.present_native_overview(t, window);
        if let Some(manager) = self.manager.upgrade() {
            for popup in manager.windows().into_iter().filter(|w| w.is_popup()) {
                self.present_overview_popup(t, &popup);
            }
        }
    }
    fn present_native_overview(&self, t: &mut SurfaceHierarchy, window: &Window) {
        let progress = self.overview_progress.get().clamp(0., 1.);
        let Some((edge, output)) = window
            .native_overview_policy()
            .filter(|(_, output)| !output.is_empty() && progress > 0.)
        else {
            window.set_overview_presentation(t, Point::default(), None, false, false);
            return;
        };
        let away = hidden_offset(window.bounds(), output, edge);
        let base = window.base_presentation_offset();
        // Never pull an ordinarily hidden surface back toward the output.
        let remaining = match edge {
            ScreenEdge::Top => Point::new(0, (away.y - base.y).min(0)),
            ScreenEdge::Bottom => Point::new(0, (away.y - base.y).max(0)),
            ScreenEdge::Left => Point::new((away.x - base.x).min(0), 0),
            ScreenEdge::Right => Point::new((away.x - base.x).max(0), 0),
        };
        window.set_overview_presentation(
            t,
            (PointF::from(remaining) * progress).to_point(),
            Some(output),
            progress >= 1.,
            true,
        );
    }
    fn present_overview_popup(&self, t: &mut SurfaceHierarchy, window: &Window) {
        if !window.is_popup() {
            return;
        }
        // Popup windows have independent scene nodes. Preserve their protocol
        // role and parent chain, but never leave an orphaned popup floating over
        // Overview while its edge layer is sliding away.
        let mut parent = window.transient_parent();
        let mut clip = None;
        while let Some(owner) = parent {
            if let Some((_, output)) = owner.native_overview_policy() {
                if self.overview_progress.get() > 0. && !output.is_empty() {
                    clip = Some(output);
                }
                break;
            }
            parent = owner.transient_parent();
        }
        window.set_overview_presentation(t, Point::default(), clip, clip.is_some(), clip.is_some());
    }
    pub(crate) fn native_reserves(&self, behavior: DockAutoHideBehavior, output: Rect) -> bool {
        if self.is_away_for_session() {
            return false;
        }
        match self.workspace_state_for(output) {
            WorkspaceState::Fullscreen => false,
            WorkspaceState::Maximized => behavior == DockAutoHideBehavior::Never,
            WorkspaceState::Default => behavior != DockAutoHideBehavior::Always,
        }
    }
    pub fn behavior(&self) -> DockAutoHideBehavior {
        self.behavior.get()
    }
    pub fn set_behavior(&self, t: &mut SurfaceHierarchy, behavior: DockAutoHideBehavior) {
        if self.behavior.replace(behavior) != behavior {
            self.update(t);
        }
    }
    pub fn set_session_starting(&self, t: &mut SurfaceHierarchy, starting: bool) {
        if self.session_starting.replace(starting) != starting {
            self.update(t);
        }
    }
    pub fn set_session_ending(&self, t: &mut SurfaceHierarchy, ending: bool) {
        if self.session_ending.replace(ending) != ending {
            self.update(t);
        }
    }
    fn is_away_for_session(&self) -> bool {
        self.session_starting.get() || self.session_ending.get()
    }
    pub fn visibility_state(&self, dock: &Window) -> DockVisibilityState {
        self.dock_for(dock)
            .map_or(DockVisibilityState::Visible, |e| e.visibility.get())
    }
    pub fn auto_hide_state(&self, dock: &Window) -> DockAutoHideState {
        self.dock_for(dock)
            .map_or(DockAutoHideState::Shown, |e| e.auto_hide.get())
    }
    pub fn is_sliding(&self, dock: &Window) -> bool {
        self.dock_for(dock).is_some_and(|e| e.sliding.get())
    }
    fn topmost_window_for(manager: &WindowManager, output: Rect) -> Option<Rc<Window>> {
        let on_output = |w: &Window| {
            is_workspace_window(w) && manager.output_bounds_for_window(Some(w)) == output
        };
        if let Some(w) = manager
            .activation()
            .active_window()
            .filter(|w| on_output(w))
        {
            return Some(w);
        }
        manager.windows().into_iter().rev().find(|w| on_output(w))
    }
    pub fn workspace_state_for(&self, output: Rect) -> WorkspaceState {
        let Some(manager) = self.manager.upgrade() else {
            return WorkspaceState::Default;
        };
        if Self::topmost_window_for(&manager, output)
            .is_some_and(|w| is_fullscreen_or_over_fullscreen(&w))
        {
            WorkspaceState::Fullscreen
        } else if manager.has_maximized_window(output) {
            WorkspaceState::Maximized
        } else {
            WorkspaceState::Default
        }
    }
    fn fullscreen_window_for(manager: &WindowManager, output: Rect) -> Option<Rc<Window>> {
        let mut active = manager.activation().active_window();
        while let Some(w) = active {
            if w.state_type() == WindowStateType::Fullscreen {
                return (manager.output_bounds_for_window(Some(&w)) == output).then_some(w);
            }
            active = w.transient_parent();
        }
        None
    }
    fn fullscreen_captures_pointer(
        manager: &WindowManager,
        t: &SurfaceHierarchy,
        output: Rect,
    ) -> bool {
        let Some(constraint) = manager
            .seat()
            .and_then(|seat| seat.pointer_constraints().active())
        else {
            return false;
        };
        let Some(fullscreen) = Self::fullscreen_window_for(manager, output) else {
            return false;
        };
        constraint
            .constrained_surface()
            .and_then(|id| manager.window_for_surface(t, id))
            .is_some_and(|w| w.id() == fullscreen.id())
    }
    fn is_launchpad_showing(manager: &WindowManager, output: Rect) -> bool {
        manager.windows().into_iter().any(|w| {
            w.role() == WindowRole::Launchpad
                && !w.is_popup()
                && w.is_visible()
                && manager.output_bounds_for_window(Some(&w)) == output
        })
    }
    fn compute_visibility(&self, dock: &Window, output: Rect) -> DockVisibilityState {
        let workspace = self.workspace_state_for(output);
        if self.is_away_for_session() || workspace == WorkspaceState::Fullscreen {
            return DockVisibilityState::AutoHide;
        }
        if dock.role() == WindowRole::Panel {
            return DockVisibilityState::Visible;
        }
        match dock
            .native_dock_policy()
            .map_or_else(|| self.behavior(), |p| p.behavior)
        {
            DockAutoHideBehavior::Never => DockVisibilityState::Visible,
            DockAutoHideBehavior::Always => DockVisibilityState::AutoHide,
            DockAutoHideBehavior::WhenObstructed => {
                if workspace == WorkspaceState::Maximized {
                    DockVisibilityState::AutoHide
                } else {
                    DockVisibilityState::Visible
                }
            }
        }
    }
    fn is_top_bar(dock: &Window, entry: &Dock, output: Rect) -> bool {
        dock.role() == WindowRole::Panel
            && entry.edge.get() == ScreenEdge::Top
            && dock.bounds().width() >= output.width()
    }
    fn compute_auto_hide_state(
        &self,
        manager: &WindowManager,
        t: &SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
        output: Rect,
        revealing: bool,
    ) -> DockAutoHideState {
        use DockAutoHideState::{Hidden, Shown};
        if entry.visibility.get() != DockVisibilityState::AutoHide {
            return Shown;
        }
        if self.is_away_for_session() {
            return Hidden;
        }
        // An external layer must not steal a constrained fullscreen pointer,
        // even if it still has a menu or drag hold from the preceding frame.
        if let Some(policy) = dock.native_dock_policy() {
            if Self::fullscreen_captures_pointer(manager, t, output) {
                return Hidden;
            }
            if policy.hold_open {
                return Shown;
            }
        }
        if Self::is_launchpad_showing(manager, output) {
            return Shown;
        }
        if dock.transient_children().iter().any(|w| w.is_visible()) {
            return Shown;
        }
        if dock.role() == WindowRole::Dock && Self::fullscreen_captures_pointer(manager, t, output)
        {
            return Hidden;
        }
        let top_bar = Self::is_top_bar(dock, entry, output);
        let mut bars_height = 0;
        if top_bar {
            let Some(fullscreen) = Self::fullscreen_window_for(manager, output) else {
                return Hidden;
            };
            let Some(surface) = fullscreen.root_surface().and_then(|id| t.surface(id)) else {
                return Hidden;
            };
            if !surface.has_fullscreen_bars() {
                return Hidden;
            }
            bars_height = surface.fullscreen_bars_height();
        }
        if let Some(pointer) = self.pointer.get() {
            let mut region = shown_region(
                reached_bounds(dock, entry.edge.get()),
                output,
                entry.edge.get(),
            );
            if top_bar {
                region.set_bottom(region.bottom() + bars_height);
            }
            let p = pointer.to_point();
            if (revealing && region.contains(p))
                || reveal_strip(output, entry.edge.get()).contains(p)
            {
                return Shown;
            }
        }
        Hidden
    }
    pub fn update(&self, t: &mut SurfaceHierarchy) {
        // Source observers may synchronously change work areas/bounds. The
        // hierarchy is already borrowed, so coalesce reentrant notifications
        // and complete another pass before returning.
        if self.updating.replace(true) {
            self.update_pending.set(true);
            return;
        }
        let _guard = UpdateGuard(&self.updating);
        loop {
            self.update_pending.set(false);
            self.update_once(t);
            if !self.update_pending.get() {
                break;
            }
        }
    }
    fn update_once(&self, t: &mut SurfaceHierarchy) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        manager.update_work_areas(t);
        for window in manager.windows() {
            if !manager.has_window(&window) {
                continue;
            }
            if window.role() == WindowRole::Desktop {
                window.set_presentation_hidden(self.session_ending.get());
            }
            if window.is_popup() {
                self.present_overview_popup(t, &window);
                continue;
            }
            if !is_edge_surface(&window) {
                if window.native_overview_policy().is_some() {
                    self.present_native_overview(t, &window);
                }
                continue;
            }
            let entry = if let Some(entry) = self.dock_for(&window) {
                entry
            } else {
                let timer = Timer::new(manager.event_loop());
                timer.set_single_shot(true);
                timer.set_interval(Duration::from_millis(AUTO_HIDE_DELAY_MS));
                let weak = self.this.clone();
                let id = window.id();
                timer.on_timeout(move |_| {
                    if let Some(layout) = weak.upgrade() {
                        let weak = Rc::downgrade(&layout);
                        layout.dispatcher.mutate_when_idle(move |t| {
                            if let Some(layout) = weak.upgrade() {
                                layout.update_auto_hide_state_now(t, id);
                            }
                        });
                    }
                });
                let entry = Rc::new(Dock::new(timer));
                self.docks.borrow_mut().insert(window.id(), entry.clone());
                self.enter(&manager, t, &window, &entry);
                entry
            };
            self.update_dock(&manager, t, &window, &entry);
            if window.native_overview_policy().is_some() {
                self.present_native_overview(t, &window);
            }
        }
    }
    fn enter(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
    ) {
        let output = manager.output_bounds_for_window(Some(dock));
        if output.is_empty() {
            return;
        }
        entry.edge.set(
            dock.native_dock_policy()
                .map_or_else(|| edge_for(dock.bounds(), output), |p| p.edge),
        );
        entry.visibility.set(self.compute_visibility(dock, output));
        if self.ensure_native_visible(manager, t, dock, entry, true) {
            return;
        }
        entry
            .auto_hide
            .set(self.compute_auto_hide_state(manager, t, dock, entry, output, false));
        manager.set_dock_hidden(dock, entry.auto_hide.get() == DockAutoHideState::Hidden);
        entry.offset.set(hidden_offset(
            reached_bounds(dock, entry.edge.get()),
            output,
            entry.edge.get(),
        ));
        entry.parked.set(true);
        self.present(manager, t, dock, entry);
        if entry.auto_hide.get() == DockAutoHideState::Shown {
            self.slide_to(manager, t, dock, entry, Point::default());
        }
    }
    fn update_auto_hide_state_now(&self, t: &mut SurfaceHierarchy, id: u64) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let Some(dock) = manager.window_by_id(id).filter(|w| is_edge_surface(w)) else {
            return;
        };
        let Some(entry) = self.dock_for(&dock) else {
            return;
        };
        let output = manager.output_bounds_for_window(Some(&dock));
        if output.is_empty() {
            return;
        }
        let auto_hide = self.compute_auto_hide_state(&manager, t, &dock, &entry, output, true);
        if auto_hide != entry.auto_hide.get() {
            self.apply_auto_hide_state(&manager, t, &dock, &entry, auto_hide);
        }
    }
    fn update_dock(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
    ) {
        use DockAutoHideState::{Hidden, Shown};
        let output = manager.output_bounds_for_window(Some(dock));
        if output.is_empty() {
            return;
        }
        entry.edge.set(
            dock.native_dock_policy()
                .map_or_else(|| edge_for(dock.bounds(), output), |p| p.edge),
        );
        let visibility = self.compute_visibility(dock, output);
        if entry.visibility.replace(visibility) != visibility && dock.native_dock_policy().is_some()
        {
            self.native_work_area_changed.emit(());
        }
        let pointer_over = self.pointer.get().is_some_and(|p| {
            let p = p.to_point();
            shown_region(
                reached_bounds(dock, entry.edge.get()),
                output,
                entry.edge.get(),
            )
            .contains(p)
                || reveal_strip(output, entry.edge.get()).contains(p)
        });
        let was_pointer_over = entry.pointer_over.replace(pointer_over);
        if self.ensure_native_visible(manager, t, dock, entry, false) {
            return;
        }
        if entry.visibility.get() == DockVisibilityState::AutoHide
            && entry.auto_hide.get() == Shown
            && was_pointer_over
            && !pointer_over
        {
            let _ = entry.timer.start();
        }
        let revealing = entry.auto_hide.get() == Shown || entry.timer.is_active();
        let auto_hide = self.compute_auto_hide_state(manager, t, dock, entry, output, revealing);
        let applying = auto_hide != entry.auto_hide.get()
            && (entry.visibility.get() == DockVisibilityState::Visible
                || (!entry.timer.is_active() && auto_hide == Hidden));
        if !applying {
            self.update_reveal(manager, t, dock, entry);
        }
        if auto_hide == entry.auto_hide.get() {
            if auto_hide == Hidden || pointer_over {
                entry.timer.stop();
            }
            if auto_hide == Hidden {
                self.slide_to(
                    manager,
                    t,
                    dock,
                    entry,
                    hidden_offset(
                        reached_bounds(dock, entry.edge.get()),
                        output,
                        entry.edge.get(),
                    ),
                );
            }
            return;
        }
        if entry.visibility.get() == DockVisibilityState::Visible {
            entry.timer.stop();
            self.apply_auto_hide_state(manager, t, dock, entry, auto_hide);
            return;
        }
        if entry.timer.is_active() {
            return;
        }
        if auto_hide == Shown {
            let _ = entry.timer.start();
        } else {
            self.apply_auto_hide_state(manager, t, dock, entry, auto_hide);
        }
    }
    /// An already mapped external layer with a visible policy needs its
    /// actual presentation at the configured origin, not a parked first
    /// frame outside the output. Native DRM may not paint an offscreen
    /// layer, so a slide from that position can strand it indefinitely.
    /// Keep the slide for genuine auto-hide/reveal and respect fullscreen
    /// and session transitions (which select AutoHide above).
    fn ensure_native_visible(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
        entering: bool,
    ) -> bool {
        if dock.native_dock_policy().is_none()
            || entry.visibility.get() != DockVisibilityState::Visible
        {
            return false;
        }
        let changed = entry.auto_hide.get() != DockAutoHideState::Shown
            || entry.offset.get() != Point::default()
            || entry.parked.get()
            || entry.sliding.get()
            || dock.base_presentation_offset() != Point::default()
            || dock.presentation_offset_target() != Point::default()
            || dock.base_presentation_hidden();
        entry.timer.stop();
        entry.auto_hide.set(DockAutoHideState::Shown);
        entry.offset.set(Point::default());
        entry.slide_from.set(Point::default());
        entry.slide_to.set(Point::default());
        entry.slide_started.set(None);
        entry.parked.set(false);
        entry.sliding.set(false);
        manager.set_dock_hidden(dock, false);
        if entering || changed {
            self.present(manager, t, dock, entry);
            manager.schedule_repaint();
        }
        true
    }

    fn apply_auto_hide_state(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
        state: DockAutoHideState,
    ) {
        entry.auto_hide.set(state);
        manager.set_dock_hidden(dock, state == DockAutoHideState::Hidden);
        let output = manager.output_bounds_for_window(Some(dock));
        self.slide_to(
            manager,
            t,
            dock,
            entry,
            if state == DockAutoHideState::Hidden {
                hidden_offset(
                    reached_bounds(dock, entry.edge.get()),
                    output,
                    entry.edge.get(),
                )
            } else {
                Point::default()
            },
        );
        self.update_reveal(manager, t, dock, entry);
        self.present(manager, t, dock, entry);
    }
    fn update_reveal(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
    ) {
        let output = manager.output_bounds_for_window(Some(dock));
        if !Self::is_top_bar(dock, entry, output) {
            return;
        }
        let fullscreen = Self::fullscreen_window_for(manager, output);
        let offset = if fullscreen.is_some() && entry.auto_hide.get() == DockAutoHideState::Shown {
            0.max(dock.bounds().bottom() - output.top())
        } else {
            0
        };
        let previous = manager.window_by_id(entry.revealed_over.get());
        if previous.as_ref().map(|w| w.id()) != fullscreen.as_ref().map(|w| w.id()) {
            if let Some(previous) = previous.filter(|_| entry.reveal_sent.get() != 0) {
                manager.notify_fullscreen_reveal(t, &previous, 0, SLIDE_DURATION_MS);
            }
            entry
                .revealed_over
                .set(fullscreen.as_ref().map_or(0, |w| w.id()));
            entry.reveal_sent.set(0);
        }
        if let Some(fullscreen) = fullscreen
            .as_ref()
            .filter(|_| offset != entry.reveal_sent.get())
        {
            entry.reveal_sent.set(offset);
            manager.notify_fullscreen_reveal(t, fullscreen, offset, SLIDE_DURATION_MS);
        }
        let pushing = fullscreen.filter(|w| {
            w.root_surface()
                .and_then(|id| t.surface(id))
                .is_some_and(|s| s.fullscreen_bars_push())
        });
        let pushed = manager.window_by_id(entry.pushed.get());
        if pushed.as_ref().map(|w| w.id()) == pushing.as_ref().map(|w| w.id()) {
            return;
        }
        if let Some(pushed) = pushed {
            pushed.set_presentation_offset(t, Point::default());
        }
        entry.pushed.set(pushing.as_ref().map_or(0, |w| w.id()));
        self.present(manager, t, dock, entry);
    }
    fn slide_to(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
        offset: Point,
    ) {
        if offset
            == (if entry.sliding.get() {
                entry.slide_to.get()
            } else {
                entry.offset.get()
            })
        {
            return;
        }
        entry.slide_from.set(entry.offset.get());
        entry.slide_started.set(None);
        entry.sliding.set(true);
        entry.slide_to.set(offset);
        entry.parked.set(false);
        self.present(manager, t, dock, entry);
        manager.schedule_repaint();
    }
    fn present(
        &self,
        manager: &WindowManager,
        t: &mut SurfaceHierarchy,
        dock: &Window,
        entry: &Dock,
    ) {
        let mut offset = entry.offset.get();
        let mut hidden = entry.parked.get();
        if dock.role() == WindowRole::Panel && self.overview_progress.get() > 0. {
            let away = hidden_offset(
                dock.bounds(),
                manager.output_bounds_for_window(Some(dock)),
                entry.edge.get(),
            );
            offset += (PointF::from(away - offset) * self.overview_progress.get()).to_point();
            hidden |= self.overview_progress.get() >= 1.;
        }
        dock.set_presentation_offset(t, offset);
        dock.set_presentation_offset_target(
            t,
            if entry.sliding.get() {
                entry.slide_to.get()
            } else {
                entry.offset.get()
            },
        );
        dock.set_presentation_hidden(hidden);
        if dock.native_overview_policy().is_some() {
            self.present_native_overview(t, dock);
        }
        if let Some(pushed) = manager.window_by_id(entry.pushed.get()) {
            let output = manager.output_bounds_for_window(Some(dock));
            let reach = if hidden {
                0
            } else {
                0.max(dock.bounds().bottom() + offset.y - output.top())
            };
            pushed.set_presentation_offset(t, Point::new(0, reach));
        }
        if let Some(node) = dock.node() {
            node.with(|n| {
                n.set_event_targeting_blocked(entry.auto_hide.get() == DockAutoHideState::Hidden)
            });
        }
    }
    pub fn advance(&self, t: &mut SurfaceHierarchy, frame_time_ms: f64) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let overview = manager.overview().shown_progress(frame_time_ms);
        let overview_moved = self.overview_progress.replace(overview) != overview;
        let mut sliding = false;
        let entries: Vec<_> = self
            .docks
            .borrow()
            .iter()
            .map(|(id, e)| (*id, e.clone()))
            .collect();
        for (id, entry) in entries {
            let Some(dock) = manager.window_by_id(id) else {
                continue;
            };
            if !entry.sliding.get() {
                if overview_moved {
                    self.present(&manager, t, &dock, &entry);
                }
                continue;
            }
            let started = entry.slide_started.get().unwrap_or_else(|| {
                entry.slide_started.set(Some(frame_time_ms));
                frame_time_ms
            });
            let progress = ease_out((frame_time_ms - started) / f64::from(SLIDE_DURATION_MS));
            let travel = PointF::from(entry.slide_to.get() - entry.slide_from.get());
            entry
                .offset
                .set(entry.slide_from.get() + (travel * progress).to_point());
            if progress >= 1. {
                entry.sliding.set(false);
                entry
                    .parked
                    .set(entry.auto_hide.get() == DockAutoHideState::Hidden);
            } else {
                sliding = true;
            }
            self.present(&manager, t, &dock, &entry);
        }
        if overview_moved || sliding {
            for window in manager.windows() {
                if window.native_overview_policy().is_some() {
                    self.present_native_overview(t, &window);
                } else if window.is_popup() {
                    self.present_overview_popup(t, &window);
                }
            }
        }
        if sliding {
            manager.schedule_repaint();
        }
    }
}
impl WindowManagerObserver for DockLayoutManager {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.observe(w);
        self.update(t);
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(e) = self.windows.borrow_mut().remove(&w.id()) {
            w.remove_observer(e.observer);
        }
        if let Some(manager) = self.manager.upgrade() {
            let entry = self.docks.borrow_mut().remove(&w.id());
            if let Some(entry) = entry {
                entry.timer.stop();
                if let Some(pushed) = manager.window_by_id(entry.pushed.get()) {
                    pushed.set_presentation_offset(t, Point::default());
                }
            }
            manager.set_dock_hidden(w, false);
            self.update(t);
        }
    }
    fn on_active_window_changed(&self, t: &mut SurfaceHierarchy, _: Option<&Window>) {
        self.update(t);
    }
    fn on_pointer_moved(&self, t: &mut SurfaceHierarchy, location: PointF) {
        self.pointer.set(Some(location));
        self.update(t);
    }
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.update(t);
    }
}
impl WindowObserver for DockLayoutManager {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: Rect) {
        self.update(t);
    }
    fn on_window_fullscreen_bars_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update(t);
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        _: &Window,
        _: WindowStateType,
    ) {
        self.update(t);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.update(t);
    }
    fn on_window_transient_parent_changed(
        &self,
        t: &mut SurfaceHierarchy,
        _: &Window,
        _: Option<&Window>,
    ) {
        self.update(t);
    }
}
impl Drop for DockLayoutManager {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.upgrade() {
            if let Some(id) = self.observer.take() {
                manager.remove_observer(id);
            }
        }
        for (_, entry) in std::mem::take(self.windows.get_mut()) {
            if let Some(w) = entry.window.upgrade() {
                w.remove_observer(entry.observer);
            }
        }
    }
}
