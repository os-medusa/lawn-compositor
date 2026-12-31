//
// Original WindowManager ownership, single-output fallback, placement,
// stacking and activation. Additional source display/shell/desk/input
// controllers are wired as their original models are ported.
#[path = "window_manager_input.rs"]
mod input_routing;
use super::{
    activation::{Activation, ActivationObserver},
    anchored_placement::place_at_anchor,
    dock_layout_manager::DockLayoutManager,
    dock_preferences::DockPreferences,
    mru_window_tracker::MruWindowTracker,
    placement::{Placement, adjust_bounds_to_ensure_minimum_visibility, adjust_bounds_to_fit},
    shell_surface::ShellSurface,
    toplevel_event_handler::{DragResult, ToplevelEventHandler},
    transient_manager::TransientManager,
    types::{FocusPolicy, InsetsExt, PanelBehavior, ScreenEdge, WindowRole, WindowType},
    window::{Window, WindowHost},
    window_frame::FrameProvider,
    window_manager_observer::WindowManagerObserver,
    window_manager_stacking::WindowStacking,
    window_modality_controller::WindowModalityController,
    window_positioner,
    wm_event::WmEvent,
    work_area::ExclusiveZones,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::Output,
        output_scale::OutputScale,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::ResizeAnchor,
        surface_observer::{ObserverId, SurfaceObserver},
    },
    decoration::window_visual_style::WindowVisualStyle,
    display::{display_manager::DisplayManager, display_types::LogicalDisplay},
    input::{seat::Seat, session_gate::SessionGate},
    scene::{
        animation_types::MinimizeEffect,
        node::NodeRef,
        window_animation::{AnimationStyle, WindowAnimation},
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, PointF, Rect, Size},
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::{Rc, Weak},
    time::Duration,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellWindowMetadata {
    pub role: WindowRole,
    pub focus_policy: FocusPolicy,
    pub panel_behavior: PanelBehavior,
    pub position: Point,
    pub has_position: bool,
    pub output_name: String,
    pub parent_window: u64,
    pub protected_from_control: bool,
    pub edge_reach: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct OutputArea {
    pub bounds: Rect,
    pub work_area: Rect,
    pub scale: f64,
    pub name: String,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagerObserverId(u64);
/// Identifies the exact installed layer-zone aggregate, including an equal
/// reinstall. This is a local owner receipt, not an output/authority revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayerZoneInstallId(u64);
struct ManagerObserverEntry {
    id: ManagerObserverId,
    observer: Weak<dyn WindowManagerObserver>,
}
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
#[derive(Clone)]
struct RememberedPlacement {
    bounds: Rect,
    output: Rect,
    // Keep the same logical/physical identity used to relocate live windows.
    // Screen coordinates can be reused by an unrelated display.
    logical_output: Option<LogicalDisplay>,
}
pub struct WindowManager {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    event_loop: Rc<EventLoop>,
    paste_timer: OnceCell<Rc<lawn_toolkit::base::timer::Timer>>,
    paste_request: RefCell<Option<Rc<paste::PasteRequest>>>,
    seat: Option<Rc<Seat>>,
    container: Option<NodeRef>,
    activation: OnceCell<Rc<Activation>>,
    modality: OnceCell<WindowModalityController>,
    mru: OnceCell<Rc<MruWindowTracker>>,
    event_handler: OnceCell<Rc<ToplevelEventHandler>>,
    status_items: OnceCell<Rc<super::status_items::StatusItems>>,
    show_desktop: OnceCell<Rc<super::show_desktop_controller::ShowDesktopController>>,
    desks: OnceCell<Rc<super::desks::DesksController>>,
    overview: OnceCell<Rc<super::overview::overview_controller::OverviewController>>,
    dock_layout: OnceCell<Rc<DockLayoutManager>>,
    frame_subscription: OnceCell<Subscription>,
    last_frame_time: Cell<Option<f64>>,
    dock_preferences: RefCell<Option<Rc<DockPreferences>>>,
    minimize_effect: Cell<MinimizeEffect>,
    owned: RefCell<Vec<Rc<Window>>>,
    stacking: WindowStacking,
    frame_provider: RefCell<Option<Rc<dyn FrameProvider>>>,
    style: Cell<WindowVisualStyle>,
    gate: RefCell<Option<Rc<dyn SessionGate>>>,
    output: Cell<Rect>,
    work: Cell<Rect>,
    display_manager: RefCell<Weak<DisplayManager>>,
    displays_changed: RefCell<Subscription>,
    previous_displays: RefCell<Vec<LogicalDisplay>>,
    window_outputs: RefCell<HashMap<u64, String>>,
    zones: RefCell<ExclusiveZones>,
    layer_zone_install: Cell<Option<LayerZoneInstallId>>,
    layer_geometry_changed: Signal<()>,
    placement: Placement,
    remembered: RefCell<HashMap<(String, String), RememberedPlacement>>,
    shell_metadata: RefCell<HashMap<SurfaceId, ShellWindowMetadata>>,
    metadata_observers: RefCell<HashMap<SurfaceId, ObserverId>>,
    // Normal XDG presentation before private desktop metadata overrides it.
    desktop_restore: RefCell<HashMap<SurfaceId, (FocusPolicy, bool, bool)>>,
    hidden_docks: RefCell<HashSet<u64>>,
    maximized_outputs: RefCell<Vec<Rect>>,
    output_scale: Cell<OutputScale>,
    output_areas: RefCell<Vec<OutputArea>>,
    observers: RefCell<Vec<ManagerObserverEntry>>,
    next_observer: Cell<u64>,
    frame_hover: RefCell<Weak<Window>>,
    consumed_buttons: RefCell<HashSet<u32>>,
    frame_touches: RefCell<HashMap<i32, Weak<Window>>>,
    keyboard_grab: RefCell<Weak<Window>>,
    popup_grabs: RefCell<Vec<Weak<ShellSurface>>>,
    popup_keyboard_root: RefCell<Weak<Window>>,
    popup_keyboard_surface: Cell<Option<SurfaceId>>,
    application_resolver: RefCell<Option<Rc<dyn Fn(&Window) -> String>>>,
    application_quit: RefCell<Option<Rc<dyn Fn(&Window) -> bool>>>,
    terminate_process: RefCell<Option<Rc<dyn Fn(i64)>>>,
    force_quit_process: RefCell<Option<Rc<dyn Fn(i64)>>>,
    not_responding_prompt: RefCell<Option<Rc<dyn Fn(&Window) -> bool>>>,
    quit_grace_period: Cell<Duration>,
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
            paste_timer: OnceCell::new(),
            paste_request: RefCell::default(),
            seat,
            container,
            activation: OnceCell::new(),
            modality: OnceCell::new(),
            mru: OnceCell::new(),
            event_handler: OnceCell::new(),
            status_items: OnceCell::new(),
            show_desktop: OnceCell::new(),
            desks: OnceCell::new(),
            overview: OnceCell::new(),
            dock_layout: OnceCell::new(),
            frame_subscription: OnceCell::new(),
            last_frame_time: Cell::new(None),
            dock_preferences: RefCell::default(),
            minimize_effect: Cell::new(MinimizeEffect::Scale),
            owned: RefCell::default(),
            stacking: WindowStacking::new(),
            frame_provider: RefCell::default(),
            style: Cell::new(Default::default()),
            gate: RefCell::default(),
            output: Cell::default(),
            work: Cell::default(),
            display_manager: RefCell::default(),
            displays_changed: RefCell::default(),
            previous_displays: RefCell::default(),
            window_outputs: RefCell::default(),
            zones: RefCell::default(),
            layer_zone_install: Cell::new(None),
            layer_geometry_changed: Signal::default(),
            placement: Placement,
            remembered: RefCell::default(),
            shell_metadata: RefCell::default(),
            metadata_observers: RefCell::default(),
            desktop_restore: RefCell::default(),
            hidden_docks: RefCell::default(),
            maximized_outputs: RefCell::default(),
            output_scale: Cell::default(),
            output_areas: RefCell::default(),
            observers: RefCell::default(),
            next_observer: Cell::new(0),
            frame_hover: RefCell::default(),
            consumed_buttons: RefCell::default(),
            frame_touches: RefCell::default(),
            keyboard_grab: RefCell::default(),
            popup_grabs: RefCell::default(),
            popup_keyboard_root: RefCell::default(),
            popup_keyboard_surface: Cell::new(None),
            application_resolver: RefCell::default(),
            application_quit: RefCell::default(),
            terminate_process: RefCell::default(),
            force_quit_process: RefCell::default(),
            not_responding_prompt: RefCell::default(),
            quit_grace_period: Cell::new(Duration::from_millis(3000)),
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
        assert!(
            manager
                .event_handler
                .set(ToplevelEventHandler::new(&manager))
                .is_ok()
        );
        assert!(
            manager
                .status_items
                .set(super::status_items::StatusItems::new(&manager))
                .is_ok()
        );
        assert!(
            manager
                .show_desktop
                .set(super::show_desktop_controller::ShowDesktopController::new(
                    &manager
                ))
                .is_ok()
        );
        assert!(
            manager
                .desks
                .set(super::desks::DesksController::new(&manager))
                .is_ok()
        );
        assert!(
            manager
                .overview
                .set(super::overview::overview_controller::OverviewController::new(&manager))
                .is_ok()
        );
        assert!(
            manager
                .dock_layout
                .set(DockLayoutManager::new(&manager))
                .is_ok()
        );
        // One WM clock for resize, Show Desktop, Overview and native edge
        // presentation, emitted by the actual output frame owner.
        let weak = Rc::downgrade(&manager);
        let subscription = manager.dispatcher.frame_started().connect(move |time| {
            let Some(manager) = weak.upgrade() else {
                return;
            };
            let weak = Rc::downgrade(&manager);
            manager.dispatcher.mutate_when_idle(move |t| {
                if let Some(manager) = weak.upgrade() {
                    manager.on_frame_started_at(t, time);
                }
            });
        });
        assert!(manager.frame_subscription.set(subscription).is_ok());
        manager
    }
    pub fn dock_layout(&self) -> &Rc<DockLayoutManager> {
        self.dock_layout.get().unwrap()
    }
    /// Source compositor-shell preference lifetime. The host supplies the
    /// shared shell.conf path explicitly; headless fixtures never open the
    /// user's configuration just because a WindowManager is constructed.
    pub fn attach_dock_preferences(
        self: &Rc<Self>,
        path: std::path::PathBuf,
    ) -> Rc<DockPreferences> {
        let preferences = DockPreferences::new(self, path);
        self.dock_preferences.replace(Some(preferences.clone()));
        preferences
    }
    pub fn set_minimize_effect(&self, effect: MinimizeEffect) {
        self.minimize_effect.set(effect);
    }
    pub fn minimize_effect(&self) -> MinimizeEffect {
        self.minimize_effect.get()
    }
    pub fn dock_transitions_above_panels(&self) -> bool {
        self.stacking.dock_transitions_above_panels()
    }
    pub fn overview(&self) -> &Rc<super::overview::overview_controller::OverviewController> {
        self.overview.get().unwrap()
    }
    pub(crate) fn overview_pointer_moved(
        &self,
        t: &mut SurfaceHierarchy,
        p: lawn_toolkit::base::geometry::PointF,
    ) {
        self.notify(t, |o, t| o.on_pointer_moved(t, p));
    }
    pub(crate) fn overview_pointer_targets_changed(&self, t: &mut SurfaceHierarchy) {
        self.notify(t, |o, t| o.on_pointer_targets_changed(t));
    }
    pub fn desks(&self) -> &Rc<super::desks::DesksController> {
        self.desks.get().unwrap()
    }
    pub fn show_desktop(&self) -> &Rc<super::show_desktop_controller::ShowDesktopController> {
        self.show_desktop.get().unwrap()
    }
    pub fn status_items(&self) -> &Rc<super::status_items::StatusItems> {
        self.status_items.get().unwrap()
    }
    pub fn add_observer(&self, observer: &Rc<dyn WindowManagerObserver>) -> ManagerObserverId {
        let weak = Rc::downgrade(observer);
        let mut observers = self.observers.borrow_mut();
        observers.retain(|e| e.observer.strong_count() != 0);
        if let Some(e) = observers.iter().find(|e| e.observer.ptr_eq(&weak)) {
            return e.id;
        }
        let id = ManagerObserverId(
            self.next_observer
                .get()
                .checked_add(1)
                .expect("manager observer identity exhausted"),
        );
        self.next_observer.set(id.0);
        observers.push(ManagerObserverEntry { id, observer: weak });
        id
    }
    pub fn remove_observer(&self, id: ManagerObserverId) {
        self.observers.borrow_mut().retain(|e| e.id != id);
    }
    fn notify(
        &self,
        t: &mut SurfaceHierarchy,
        mut f: impl FnMut(&dyn WindowManagerObserver, &mut SurfaceHierarchy),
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
                f(observer.as_ref(), t);
            }
        }
    }
    pub(crate) fn surface_dispatcher(&self) -> SurfaceDispatcher {
        self.dispatcher.clone()
    }
    pub fn seat(&self) -> Option<Rc<Seat>> {
        self.seat.clone()
    }
    pub fn event_handler(&self) -> &Rc<ToplevelEventHandler> {
        self.event_handler.get().unwrap()
    }
    pub fn on_frame_started(&self, t: &mut SurfaceHierarchy) {
        self.on_frame_started_at(
            t,
            crate::render::output_scheduler::monotonic_now() as f64 / 1_000_000.,
        );
    }
    /// Source compositor frameStarted callback carries monotonic milliseconds.
    pub fn on_frame_started_at(&self, t: &mut SurfaceHierarchy, frame_time_ms: f64) {
        // Independent output schedules can emit a previously sampled clock.
        // Never rewind a shared compositor animation or advance it twice.
        if !frame_time_ms.is_finite()
            || self
                .last_frame_time
                .get()
                .is_some_and(|last| frame_time_ms <= last)
        {
            return;
        }
        self.last_frame_time.set(Some(frame_time_ms));
        self.event_handler().on_frame_started(t);
        self.show_desktop().advance(t, frame_time_ms);
        self.dock_layout().advance(t, frame_time_ms);
        self.overview().advance(frame_time_ms);
    }
    pub fn cancel_interactions(&self, t: &mut SurfaceHierarchy) {
        self.event_handler().complete_drag(t, DragResult::Success);
        for w in self.windows() {
            if let Some(frame) = w.frame() {
                frame.cancel_press();
            }
        }
    }
    pub(crate) fn event_loop(&self) -> &Rc<EventLoop> {
        &self.event_loop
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
    pub fn notify_fullscreen_reveal(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        offset: i32,
        duration_ms: i32,
    ) {
        self.notify(t, |o, t| {
            o.on_fullscreen_reveal_changed(t, w, offset, duration_ms)
        });
    }
    pub fn set_visual_style(&self, t: &SurfaceHierarchy, style: WindowVisualStyle) {
        if self.style.replace(style) != style {
            for w in self.windows() {
                w.refresh_visual(t);
            }
        }
    }
    pub fn set_session_gate(&self, gate: Option<Rc<dyn SessionGate>>) {
        let changed = match (&*self.gate.borrow(), &gate) {
            (None, None) => false,
            (Some(old), Some(new)) => !Rc::ptr_eq(old, new),
            _ => true,
        };
        self.gate.replace(gate);
        if changed {
            self.paste_request.take();
            if let Some(timer) = self.paste_timer.get() {
                timer.stop();
            }
        }
    }
    pub fn display_manager(&self) -> Option<Rc<DisplayManager>> {
        self.display_manager.borrow().upgrade()
    }
    pub fn set_display_manager(
        &self,
        t: &mut SurfaceHierarchy,
        manager: Option<&Rc<DisplayManager>>,
    ) {
        if match (self.display_manager(), manager) {
            (None, None) => true,
            (Some(current), Some(manager)) => Rc::ptr_eq(&current, manager),
            _ => false,
        } {
            return;
        }
        self.displays_changed.borrow_mut().reset();
        self.display_manager
            .replace(manager.map_or_else(Weak::new, Rc::downgrade));
        self.previous_displays.borrow_mut().clear();
        self.layer_geometry_changed.emit(());
        self.notify_outputs_changed(t);
        let Some(manager) = manager else {
            return;
        };
        if let Some(applied) = manager.applied() {
            self.previous_displays.replace(applied.logical_displays);
        }
        let weak = self.this.clone();
        let dispatcher = self.dispatcher.clone();
        let binding = Rc::downgrade(manager);
        *self.displays_changed.borrow_mut() = manager.displays_changed.connect(move |_| {
            let weak = weak.clone();
            let binding = binding.clone();
            dispatcher.mutate_when_idle(move |tree| {
                if let (Some(manager), Some(display)) = (weak.upgrade(), binding.upgrade()) {
                    if manager
                        .display_manager()
                        .is_some_and(|current| Rc::ptr_eq(&display, &current))
                    {
                        manager.on_displays_changed(tree);
                    }
                }
            });
        });
    }
    fn follow_displays(&self, t: &mut SurfaceHierarchy) {
        let Some(applied) = self.display_manager().and_then(|display| display.applied()) else {
            return;
        };
        let displays = applied.logical_displays;
        if displays.is_empty() {
            return;
        }
        let previous = self.previous_displays.replace(displays.clone());
        if previous.is_empty() {
            return;
        }
        for w in self.windows() {
            if !self.has_window(&w) || w.is_shell_window() || w.is_popup() {
                continue;
            }
            let follow = |rect: Rect| {
                super::display_follow::follow_rect(
                    rect,
                    &previous,
                    &displays,
                    if w.is_resizable() {
                        w.minimum_outer_size()
                    } else {
                        rect.size()
                    },
                    |logical| self.zoned_work_area(logical),
                )
            };
            w.set_bounds(t, follow(w.bounds()));
            if self.has_window(&w) && w.state().has_restore_bounds() {
                w.state()
                    .set_restore_bounds(follow(w.state().restore_bounds()));
            }
        }
    }
    fn on_displays_changed(&self, t: &mut SurfaceHierarchy) {
        let Some(display) = self.display_manager() else {
            return;
        };
        let Some(applied) = display.applied() else {
            self.notify_outputs_changed(t);
            return;
        };
        if applied.logical_displays.is_empty() {
            // Keep previous placement history for reconnection, but expose
            // an empty topology immediately. No synthetic physical output.
            self.notify_outputs_changed(t);
            return;
        }
        self.follow_displays(t);
        for w in self.windows() {
            if !self.has_window(&w) {
                continue;
            }
            let bounds = w.bounds();
            if !applied
                .logical_displays
                .iter()
                .any(|output| bounds.intersects(output.bounds))
                && w.state().is_normal()
                && !w.is_shell_window()
            {
                let center = super::types::center_pixel(bounds);
                if let Some(output) =
                    display.nearest_display(PointF::new(f64::from(center.x), f64::from(center.y)))
                {
                    let area = self.zoned_work_area(&output);
                    let mut target = bounds;
                    let visible_width = 64.min(target.width());
                    let visible_height = 32.min(target.height());
                    let min_x = area.left() - target.width() + visible_width;
                    let max_x = area.right() - visible_width;
                    let min_y = area.top();
                    let max_y = area.bottom() - visible_height;
                    // A degenerate work area has no valid interval; avoid
                    // panicking and retain the reachable edge in that case.
                    target.move_left(if min_x <= max_x {
                        target.x().clamp(min_x, max_x)
                    } else {
                        min_x
                    });
                    target.move_top(if min_y <= max_y {
                        target.y().clamp(min_y, max_y)
                    } else {
                        min_y
                    });
                    w.set_bounds(t, target);
                }
            }
            if self.has_window(&w) {
                w.state().on_event(t, WmEvent::WorkAreaChanged);
            }
        }
        self.notify_outputs_changed(t);
    }
    pub fn output_bounds(&self) -> Rect {
        self.display_manager()
            .map(|display| display.desktop_bounds())
            .unwrap_or_else(|| self.output.get())
    }
    pub fn output_bounds_for_window(&self, window: Option<&Window>) -> Rect {
        if let Some(display) = self.display_manager() {
            let mut logical = None;
            if let Some(window) = window {
                let applied = display.applied();
                if let Some(applied) = applied.as_ref() {
                    if let Some(name) = self.window_outputs.borrow().get(&window.id()) {
                        logical = applied
                            .logical_displays
                            .iter()
                            .find(|candidate| &candidate.wayland_name == name)
                            .cloned();
                    }
                    if let Some(metadata) = window
                        .root_surface()
                        .and_then(|id| self.shell_metadata(id))
                        .filter(|m| !m.output_name.is_empty())
                    {
                        if let Some(candidate) = applied
                            .logical_displays
                            .iter()
                            .find(|candidate| candidate.wayland_name == metadata.output_name)
                        {
                            logical = Some(candidate.clone());
                        }
                    }
                }
            }
            return logical
                .or_else(|| match window {
                    Some(w) => display.display_for_rect(w.bounds()),
                    None => display.primary_display(),
                })
                .map(|logical| logical.bounds)
                .unwrap_or_default();
        }
        self.output.get()
    }
    pub fn set_window_output(&self, w: &Window, name: String) {
        self.window_outputs.borrow_mut().insert(w.id(), name);
    }
    pub fn clear_window_output(&self, w: &Window) {
        self.window_outputs.borrow_mut().remove(&w.id());
    }
    pub fn output_for_new_window(&self) -> Rect {
        if let Some(active) = self
            .activation()
            .active_window()
            .filter(|w| !w.is_shell_window() && !w.is_popup())
        {
            return self.output_bounds_for(&active);
        }
        if let Some(display) = self.display_manager() {
            return self
                .seat
                .as_ref()
                .and_then(|seat| display.display_at(seat.cursor_position()))
                .or_else(|| display.primary_display())
                .map(|output| output.bounds)
                .unwrap_or_default();
        }
        self.output.get()
    }
    fn zoned_work_area(&self, logical: &LogicalDisplay) -> Rect {
        let zones = self.zones.borrow();
        let maximized = zones.has_yielding_zone() && self.has_maximized_window(logical.bounds);
        zones.apply_output(
            logical.work_area,
            &logical.wayland_name,
            logical.primary,
            maximized,
        )
    }
    pub fn work_area(&self) -> Rect {
        match self.display_manager() {
            Some(display) => display
                .primary_display()
                .map(|logical| self.zoned_work_area(&logical))
                .unwrap_or_default(),
            None => self.work.get(),
        }
    }
    pub fn set_output_bounds(&self, t: &mut SurfaceHierarchy, output: Rect) {
        if self.output.replace(output) != output {
            self.follow_displays(t);
            self.apply_exclusive_zones(t);
            if self.display_manager().is_none() {
                self.notify_outputs_changed(t);
            }
        }
    }
    pub fn set_output_scale(&self, t: &mut SurfaceHierarchy, scale: OutputScale) {
        if self.output_scale.replace(scale) != scale {
            self.notify_outputs_changed(t);
        }
    }
    fn logical_for_output(&self, output: Rect) -> Option<LogicalDisplay> {
        self.display_manager()
            .and_then(|display| display.applied())
            .and_then(|applied| {
                applied
                    .logical_displays
                    .into_iter()
                    .find(|logical| logical.bounds == output)
            })
    }
    pub fn work_area_for_output(&self, output: Rect) -> Rect {
        if let Some(logical) = self.logical_for_output(output) {
            return self.zoned_work_area(&logical);
        }
        if self.display_manager().is_none() && output == self.output.get() {
            self.work.get()
        } else {
            Rect::default()
        }
    }
    pub fn resting_work_area_for_output(&self, output: Rect) -> Rect {
        if let Some(logical) = self.logical_for_output(output) {
            return self.resting_work_area_for_logical(&logical);
        }
        if self.display_manager().is_some() || output != self.output.get() {
            return Rect::default();
        }
        self.zones.borrow().apply(output).intersected(output)
    }
    pub(crate) fn resting_work_area_for_logical(&self, logical: &LogicalDisplay) -> Rect {
        self.zones.borrow().apply_output(
            logical.work_area,
            &logical.wayland_name,
            logical.primary,
            false,
        )
    }
    pub fn overview_output_areas(&self) -> Vec<OutputArea> {
        let mut areas = self.output_areas();
        for area in &mut areas {
            if let Some(logical) = self.logical_for_output(area.bounds) {
                area.work_area = self.zones.borrow().apply_overview_output(
                    logical.work_area,
                    &logical.wayland_name,
                    logical.primary,
                );
            } else if self.display_manager().is_none() {
                area.work_area = self
                    .zones
                    .borrow()
                    .apply_overview_output(area.bounds, "", true)
                    .intersected(area.bounds);
            }
        }
        areas
    }
    pub fn output_areas(&self) -> Vec<OutputArea> {
        if let Some(display) = self.display_manager() {
            let Some(applied) = display.applied() else {
                return vec![];
            };
            return applied
                .logical_displays
                .into_iter()
                .filter(|logical| !logical.bounds.is_empty())
                .map(|logical| OutputArea {
                    bounds: logical.bounds,
                    work_area: self.resting_work_area_for_output(logical.bounds),
                    scale: logical.scale.value(),
                    name: logical.wayland_name,
                    primary: logical.primary,
                })
                .collect();
        }
        let bounds = self.output.get();
        if bounds.is_empty() {
            return vec![];
        }
        let work = self.resting_work_area_for_output(bounds);
        vec![OutputArea {
            bounds,
            work_area: if work.is_empty() { bounds } else { work },
            scale: self.output_scale.get().value(),
            name: Output::default().name,
            primary: true,
        }]
    }
    fn notify_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        let areas = self.output_areas();
        if *self.output_areas.borrow() == areas {
            return;
        }
        self.output_areas.replace(areas);
        self.notify(t, |o, t| o.on_outputs_changed(t));
    }
    pub fn set_dock_hidden(&self, dock: &Window, hidden: bool) {
        let changed = if hidden {
            self.hidden_docks.borrow_mut().insert(dock.id())
        } else {
            self.hidden_docks.borrow_mut().remove(&dock.id())
        };
        if changed {
            dock.notify_dock_preview_visibility();
        }
    }
    pub(crate) fn dock_hidden_for_preview(&self, dock: &Window) -> bool {
        self.hidden_docks.borrow().contains(&dock.id())
    }
    pub(crate) fn has_maximized_window(&self, output: Rect) -> bool {
        self.windows().iter().any(|w| {
            w.role() == WindowRole::Normal
                && !w.is_popup()
                && w.is_visible()
                && w.state().is_maximized()
                && self.output_bounds_for(w) == output
        })
    }
    pub fn update_work_areas(&self, t: &mut SurfaceHierarchy) {
        let mut maximized = vec![];
        if self.zones.borrow().has_yielding_zone() {
            for area in self.output_areas() {
                if self.has_maximized_window(area.bounds) {
                    maximized.push(area.bounds);
                }
            }
        }
        if *self.maximized_outputs.borrow() == maximized {
            return;
        }
        self.maximized_outputs.replace(maximized);
        self.apply_exclusive_zones(t);
        if self.display_manager().is_some() {
            self.notify_work_area_changed(t);
        }
        self.notify(t, |o, t| o.on_exclusive_zones_changed(t));
    }
    pub fn set_work_area(&self, t: &mut SurfaceHierarchy, bounds: Rect) {
        let area = bounds.intersected(self.output.get());
        if area.is_empty() || self.work.get() == area {
            return;
        }
        self.work.set(area);
        self.notify_work_area_changed(t);
    }
    fn notify_work_area_changed(&self, t: &mut SurfaceHierarchy) {
        for w in self.windows() {
            if self.has_window(&w) {
                w.state().on_event(t, WmEvent::WorkAreaChanged);
            }
        }
    }
    fn apply_exclusive_zones(&self, t: &mut SurfaceHierarchy) {
        let output = self.output.get();
        let zone = self.zones.borrow();
        let maximized = zone.has_yielding_zone() && self.has_maximized_window(output);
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
            self.layer_geometry_changed.emit(());
            self.apply_exclusive_zones(t);
            if !output_name.is_empty() {
                self.notify_work_area_changed(t);
            }
            self.notify(t, |o, t| o.on_exclusive_zones_changed(t));
        }
    }
    /// The sole layer-shell owner recomputes its full per-output aggregate;
    /// individual surfaces do not allocate competing legacy strut tokens.
    pub fn set_layer_zones(
        &self,
        t: &mut SurfaceHierarchy,
        zones: std::collections::BTreeMap<String, super::layer_shell::Margins>,
    ) {
        self.install_layer_zone_views(t, zones.clone(), zones, true);
    }
    /// The ordinary and overview reservations are published atomically.
    /// Changing only an overview declaration never resizes desktop clients.
    pub(crate) fn set_layer_zone_views(
        &self,
        t: &mut SurfaceHierarchy,
        zones: std::collections::BTreeMap<String, super::layer_shell::Margins>,
        overview: std::collections::BTreeMap<String, super::layer_shell::Margins>,
    ) -> LayerZoneInstallId {
        self.install_layer_zone_views(t, zones, overview, false)
    }
    fn install_layer_zone_views(
        &self,
        t: &mut SurfaceHierarchy,
        zones: std::collections::BTreeMap<String, super::layer_shell::Margins>,
        overview: std::collections::BTreeMap<String, super::layer_shell::Margins>,
        independently_installed: bool,
    ) -> LayerZoneInstallId {
        let install = LayerZoneInstallId(self.layer_zone_install.get().map_or(1, |current| {
            current
                .0
                .checked_add(1)
                .expect("layer zone install exhaustion")
        }));
        let (ordinary_changed, overview_changed) = {
            let mut current = self.zones.borrow_mut();
            (
                current.set_layer_zones(zones),
                current.set_overview_layer_zones(overview),
            )
        };
        // Record before notifying anyone. Reentrant installs must not return
        // the newer receipt as though it belonged to this outer aggregate.
        self.layer_zone_install.set(Some(install));
        // The actual layer owner may renew its receipt without changing the
        // ordinary layout. An independent equal install instead invalidates
        // its prior settlement, even when other WM observers are silent.
        if ordinary_changed || independently_installed {
            self.layer_geometry_changed.emit(());
        }
        if ordinary_changed {
            self.apply_exclusive_zones(t);
            if self.display_manager().is_some() {
                self.notify_work_area_changed(t);
            }
        }
        if ordinary_changed || overview_changed {
            self.notify(t, |o, t| o.on_exclusive_zones_changed(t));
        }
        install
    }
    pub(crate) fn layer_zone_install_id(&self) -> Option<LayerZoneInstallId> {
        self.layer_zone_install.get()
    }
    pub(crate) fn on_layer_geometry_changed(&self, changed: impl Fn(()) + 'static) -> Subscription {
        self.layer_geometry_changed.connect(changed)
    }
    pub fn layer_base_work_area(&self, output: Rect) -> Rect {
        if let Some(logical) = self.logical_for_output(output) {
            return self.layer_base_work_area_for_logical(&logical);
        }
        if self.display_manager().is_none() && output == self.output.get() {
            return self
                .zones
                .borrow()
                .apply_legacy_output(output, "", true, false);
        }
        Rect::default()
    }
    pub(crate) fn layer_base_work_area_for_logical(&self, logical: &LogicalDisplay) -> Rect {
        self.zones.borrow().apply_legacy_output(
            logical.work_area,
            &logical.wayland_name,
            logical.primary,
            false,
        )
    }
    pub fn clear_exclusive_zone(&self, t: &mut SurfaceHierarchy, token: u64) {
        if self.zones.borrow_mut().clear(token) {
            self.layer_geometry_changed.emit(());
            self.apply_exclusive_zones(t);
            if self.display_manager().is_some() {
                self.notify_work_area_changed(t);
            }
            self.notify(t, |o, t| o.on_exclusive_zones_changed(t));
        }
    }
    pub fn placement_work_area_for_output(&self, output: Rect) -> Rect {
        let hidden = self.hidden_docks.borrow().iter().any(|id| {
            self.window_by_id(*id)
                .is_some_and(|w| self.output_bounds_for(&w) == output)
        });
        if let Some(logical) = self.logical_for_output(output) {
            return self.zones.borrow().apply_output(
                logical.work_area,
                &logical.wayland_name,
                logical.primary,
                hidden,
            );
        }
        if self.display_manager().is_some() || output != self.output.get() {
            return Rect::default();
        }
        self.zones
            .borrow()
            .apply_output(output, "", true, hidden)
            .intersected(output)
    }
    pub fn shell_metadata(&self, surface: SurfaceId) -> Option<ShellWindowMetadata> {
        self.shell_metadata.borrow().get(&surface).cloned()
    }
    pub fn set_shell_metadata(
        &self,
        t: &mut SurfaceHierarchy,
        surface: SurfaceId,
        metadata: ShellWindowMetadata,
    ) {
        if t.surface(surface).is_none() {
            return;
        }
        if !self.metadata_observers.borrow().contains_key(&surface) {
            if let Some(manager) = self.this.upgrade() {
                let observer: Rc<dyn SurfaceObserver> = manager;
                if let Some(id) = t.add_surface_observer(surface, &observer) {
                    self.metadata_observers.borrow_mut().insert(surface, id);
                }
            }
        }
        self.shell_metadata
            .borrow_mut()
            .insert(surface, metadata.clone());
        if let Some(w) = self
            .window_for_surface(t, surface)
            .filter(|w| w.root_surface() == Some(surface))
        {
            if matches!(metadata.role, WindowRole::Normal | WindowRole::Desktop) {
                self.desktop_restore
                    .borrow_mut()
                    .entry(surface)
                    .or_insert_with(|| (w.focus_policy(), w.is_resizable(), w.is_decorated()));
            }
            self.apply_shell_metadata(t, &w, &metadata);
            if metadata.role != WindowRole::Sheet && metadata.has_position {
                w.set_client_position(t, metadata.position);
            }
        }
    }
    /// Release an explicit private cutefish_shell metadata claim while
    /// retaining the surface's ordinary XDG role and its mapped window.
    pub fn release_desktop_metadata(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        let restore = self.desktop_restore.borrow_mut().remove(&surface);
        let metadata = self.shell_metadata(surface);
        self.clear_shell_metadata(t, surface);
        let Some((focus, resizable, decorated)) = restore else {
            return;
        };
        if !metadata.is_some_and(|metadata| {
            matches!(metadata.role, WindowRole::Normal | WindowRole::Desktop)
        }) {
            return;
        }
        if let Some(w) = self
            .window_for_surface(t, surface)
            .filter(|w| w.root_surface() == Some(surface))
        {
            w.set_role(t, WindowRole::Normal);
            w.set_focus_policy(focus);
            w.set_resizable(resizable);
            w.set_decorated(t, decorated);
            w.set_panel_behavior(t, PanelBehavior::default());
            w.set_protected_from_control_in_tree(t, false);
            w.set_edge_reach(0);
        }
    }
    pub fn clear_shell_metadata(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        self.desktop_restore.borrow_mut().remove(&surface);
        self.shell_metadata.borrow_mut().remove(&surface);
        if let Some(id) = self.metadata_observers.borrow_mut().remove(&surface) {
            t.remove_surface_observer(surface, id);
        }
    }
    fn apply_shell_metadata(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        metadata: &ShellWindowMetadata,
    ) {
        // Never briefly announce a newly protected normal role to task observers.
        if metadata.protected_from_control {
            w.set_protected_from_control_in_tree(t, true);
        }
        w.set_role(t, metadata.role);
        w.set_focus_policy(metadata.focus_policy);
        if metadata.focus_policy == FocusPolicy::NoFocus {
            self.activation().deactivate(t, w);
            if self.keyboard_grab().is_some_and(|grab| grab.id() == w.id()) {
                self.release_keyboard_grab(t);
            }
        }
        w.set_panel_behavior(t, metadata.panel_behavior);
        w.set_protected_from_control_in_tree(t, metadata.protected_from_control);
        w.set_edge_reach(metadata.edge_reach);
        if metadata.role == WindowRole::Sheet {
            self.attach_sheet(t, w, metadata.parent_window);
        }
    }
    fn attach_sheet(&self, t: &mut SurfaceHierarchy, sheet: &Window, parent_id: u64) {
        let parent = self
            .window_by_id(parent_id)
            .filter(|p| p.id() != sheet.id() && !p.is_shell_window() && !p.is_popup());
        sheet.set_transient_parent(t, parent.as_ref());
        sheet.set_modal(t, parent.is_some());
        if self.has_window(sheet) {
            self.place_sheet(t, sheet);
        }
    }
    pub fn set_application_resolver(&self, resolver: Option<Rc<dyn Fn(&Window) -> String>>) {
        self.application_resolver.replace(resolver);
    }
    pub fn belongs_to_application(
        &self,
        t: &SurfaceHierarchy,
        candidate: &Window,
        w: &Window,
    ) -> bool {
        if candidate.skip_taskbar(t) {
            return false;
        }
        if candidate.id() == w.id() {
            return true;
        }
        let resolver = self.application_resolver.borrow().clone();
        if let Some(resolver) = resolver {
            let application = resolver(w);
            if !application.is_empty() {
                return resolver(candidate) == application;
            }
        }
        let app = w.application_id();
        if !app.is_empty() {
            return candidate.application_id().eq_ignore_ascii_case(&app);
        }
        w.process_id() != 0
            && candidate.application_id().is_empty()
            && candidate.process_id() == w.process_id()
    }
    pub fn set_application_quit(&self, callback: Option<Rc<dyn Fn(&Window) -> bool>>) {
        self.application_quit.replace(callback);
    }
    pub fn set_terminate_process(&self, callback: Option<Rc<dyn Fn(i64)>>) {
        self.terminate_process.replace(callback);
    }
    pub fn set_force_quit_process(&self, callback: Option<Rc<dyn Fn(i64)>>) {
        self.force_quit_process.replace(callback);
    }
    pub fn set_not_responding_prompt(&self, callback: Option<Rc<dyn Fn(&Window) -> bool>>) {
        self.not_responding_prompt.replace(callback);
    }
    pub fn set_quit_grace_period(&self, duration: Duration) {
        self.quit_grace_period.set(duration);
    }
    pub fn has_application_window(&self, t: &SurfaceHierarchy, process: i64) -> bool {
        self.windows()
            .iter()
            .any(|w| !w.skip_taskbar(t) && w.process_id() == process)
    }
    /// Source application quit hooks are provided by the session host.
    /// This code does not invent a process-killing backend.
    pub fn quit_application(&self, t: &mut SurfaceHierarchy, w: Option<&Window>) {
        let Some(mut root) = w.and_then(|w| w.reference().upgrade()) else {
            return;
        };
        while let Some(parent) = root.transient_parent() {
            root = parent;
        }
        if root.skip_taskbar(t) {
            return;
        }
        let callback = self.application_quit.borrow().clone();
        if callback.is_some_and(|f| f(&root)) {
            return;
        }
        let mut processes = BTreeSet::new();
        let windows: Vec<_> = self
            .windows()
            .into_iter()
            .filter(|w| w.transient_parent().is_none() && self.belongs_to_application(t, w, &root))
            .inspect(|w| {
                let pid = w.process_id();
                if pid != 0 && pid != i64::from(std::process::id()) {
                    processes.insert(pid);
                }
            })
            .collect();
        for w in windows {
            if self.has_window(&w) && w.can_close() {
                w.request_close();
            }
        }
        let weak = self.this.clone();
        self.run_later(
            self.quit_grace_period.get(),
            Box::new(move |t| {
                if let Some(m) = weak.upgrade() {
                    let callback = m.terminate_process.borrow().clone();
                    if let Some(callback) = callback {
                        for p in processes {
                            if !m.has_application_window(t, p) {
                                callback(p);
                            }
                        }
                    }
                }
            }),
        );
    }
    pub fn force_quit(&self, w: &Window) {
        if !self.has_window(w) {
            return;
        }
        let pid = w.process_id();
        w.kill();
        let callback = self.force_quit_process.borrow().clone();
        if pid != 0 && pid != i64::from(std::process::id()) {
            if let Some(callback) = callback {
                callback(pid);
            }
        }
    }
    pub fn prompt_not_responding(&self, w: &Window) -> bool {
        if !self.has_window(w) {
            return false;
        }
        let callback = self.not_responding_prompt.borrow().clone();
        callback.is_some_and(|f| f(w))
    }
    pub fn hide_application(&self, t: &mut SurfaceHierarchy, w: Option<&Window>) {
        let Some(w) = w.filter(|w| !w.skip_taskbar(t)) else {
            return;
        };
        for candidate in self.windows() {
            if self.belongs_to_application(t, &candidate, w) {
                candidate.set_hidden(t, true);
            }
        }
    }
    pub fn unhide_application(&self, t: &mut SurfaceHierarchy, w: Option<&Window>) {
        self.unhide_application_while(t, w, &|| true);
    }
    fn unhide_application_while(
        &self,
        t: &mut SurfaceHierarchy,
        w: Option<&Window>,
        admitted: &impl Fn() -> bool,
    ) {
        let Some(w) = w.filter(|w| !w.skip_taskbar(t)) else {
            return;
        };
        for candidate in self.windows() {
            if candidate.is_hidden() && self.belongs_to_application(t, &candidate, w) {
                if !admitted() {
                    return;
                }
                if !candidate.is_retired() && self.has_window(&candidate) {
                    candidate.set_hidden(t, false);
                }
            }
        }
    }
    /// Unlike ordinary focus, a launch activation may also reveal an app
    /// and restore its target. Window observers can synchronously revoke the
    /// request during any one of these effects, even if the seat returns.
    pub(crate) fn activate_launched_window(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        grant_is_current: impl Fn() -> bool,
    ) {
        let root = w.root_surface();
        let admitted = || {
            self.allows_activation()
                && grant_is_current()
                && self.has_window(w)
                && !w.is_retired()
                && root.is_some()
                && w.root_surface() == root
                && !w.is_popup()
                && !w.is_shell_window()
        };
        self.unhide_application_while(t, Some(w), &admitted);
        if w.is_hidden() && admitted() {
            w.set_hidden(t, false);
        }
        if w.state().is_minimized() && admitted() {
            w.restore(t);
        }
        if admitted() {
            self.activation().activate_while(t, Some(w), &admitted);
        }
    }
    pub fn hide_other_applications(&self, t: &mut SurfaceHierarchy, w: Option<&Window>) {
        let keep = w.filter(|w| !w.skip_taskbar(t));
        for candidate in self.windows() {
            if candidate.skip_taskbar(t)
                || keep.is_some_and(|w| self.belongs_to_application(t, &candidate, w))
            {
                continue;
            }
            candidate.set_hidden(t, true);
        }
    }
    pub fn move_window_to(&self, t: &mut SurfaceHierarchy, w: &Window, position: Point) {
        if !self.has_window(w) || w.role() != WindowRole::Normal || w.is_popup() || w.is_dragged() {
            return;
        }
        let mut bounds = w.bounds();
        bounds.move_top_left(position - w.frame_insets().top_left());
        w.request_bounds(t, bounds);
    }
    pub fn keyboard_grab(&self) -> Option<Rc<Window>> {
        self.keyboard_grab.borrow().upgrade()
    }
    pub fn set_keyboard_grab(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if !self.has_window(w) || !w.is_visible() || !self.allows_activation() {
            return;
        }
        self.keyboard_grab.replace(w.reference());
        if let Some(seat) = &self.seat {
            seat.set_focused_surface(t, w.root_surface(), true);
        }
    }
    pub fn release_keyboard_grab(&self, t: &mut SurfaceHierarchy) {
        self.keyboard_grab.replace(Weak::new());
        self.popup_keyboard_root.replace(Weak::new());
        self.popup_keyboard_surface.set(None);
        if let Some(seat) = &self.seat {
            seat.set_focused_surface(
                t,
                self.activation()
                    .active_window()
                    .and_then(|w| w.root_surface()),
                false,
            );
        }
    }
    pub fn popup_grabs(&self) -> Vec<Rc<ShellSurface>> {
        self.popup_grabs
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    pub fn has_popup_grabs(&self) -> bool {
        !self.popup_grabs().is_empty()
    }
    pub fn push_popup_grab(&self, t: &mut SurfaceHierarchy, popup: &Rc<ShellSurface>) {
        let identity = popup.reference();
        self.popup_grabs
            .borrow_mut()
            .retain(|p| p.strong_count() != 0);
        if self
            .popup_grabs
            .borrow()
            .iter()
            .any(|p| p.ptr_eq(&identity))
        {
            return;
        }
        // Source removes each incompatible innermost grab before telling
        // its client; the callback may destroy any part of the chain.
        loop {
            let tail = self.popup_grabs.borrow().last().and_then(Weak::upgrade);
            let Some(tail) = tail else {
                break;
            };
            if tail.grab_client() == popup.grab_client() {
                break;
            }
            self.popup_grabs.borrow_mut().pop();
            tail.close();
        }
        self.popup_grabs.borrow_mut().push(identity);
        self.update_popup_keyboard(t);
        self.notify(t, |o, t| o.on_popup_grabs_changed(t));
    }
    pub(crate) fn remove_popup_grab(&self, t: &mut SurfaceHierarchy, popup: &Weak<ShellSurface>) {
        let changed = {
            let mut grabs = self.popup_grabs.borrow_mut();
            let old = grabs.len();
            grabs.retain(|p| !p.ptr_eq(popup));
            old != grabs.len()
        };
        if changed {
            self.update_popup_keyboard(t);
            self.notify(t, |o, t| o.on_popup_grabs_changed(t));
        }
    }
    pub fn dismiss_popup_grabs(&self, t: &mut SurfaceHierarchy) {
        loop {
            let popup = self.popup_grabs.borrow_mut().pop();
            let Some(popup) = popup else {
                break;
            };
            if let Some(popup) = popup.upgrade() {
                popup.close();
            }
        }
        self.update_popup_keyboard(t);
        self.notify(t, |o, t| o.on_popup_grabs_changed(t));
    }
    pub fn is_inside_popup_grab_chain(&self, t: &SurfaceHierarchy, mut surface: SurfaceId) -> bool {
        if t.surface(surface).is_none() {
            return false;
        }
        while let Some(parent) = t.parent_surface(surface) {
            surface = parent;
        }
        self.popup_grabs().iter().any(|popup| {
            popup.root_surface() == Some(surface) || popup.has_popup_descendant(surface)
        })
    }
    pub fn popup_grab_root(&self) -> Option<Rc<Window>> {
        let mut root = self.popup_grabs().into_iter().next()?;
        while let Some(parent) = root.popup_parent() {
            root = parent;
        }
        root.window()
    }
    pub fn is_popup_grab_menu_bar(&self, w: &Window) -> bool {
        w.role() == WindowRole::Panel
            && self
                .popup_grabs()
                .first()
                .is_some_and(|p| p.popup_anchor_surface().is_none())
            && self.popup_grab_root().is_some_and(|r| r.id() == w.id())
    }
    pub fn is_popup_grab_anchor(&self, t: &SurfaceHierarchy, mut surface: SurfaceId) -> bool {
        loop {
            if self
                .popup_grabs()
                .iter()
                .any(|p| p.popup_anchor_surface() == Some(surface))
            {
                return true;
            }
            let Some(parent) = t.parent_surface(surface) else {
                return false;
            };
            surface = parent;
        }
    }
    pub fn press_reaches_popup_grab_root(&self, w: &Window) -> bool {
        w.role() == WindowRole::Panel
            && self
                .popup_grabs()
                .first()
                .is_some_and(|p| p.popup_anchor_surface().is_some())
            && self.popup_grab_root().is_some_and(|r| r.id() == w.id())
    }
    fn update_popup_keyboard(&self, t: &mut SurfaceHierarchy) {
        let root = self
            .popup_grab_root()
            .filter(|w| w.focus_policy() == FocusPolicy::NoFocus && w.role() != WindowRole::Layer);
        let anchor = if root.is_some() {
            self.popup_grabs()
                .first()
                .and_then(|p| p.popup_anchor_surface())
        } else {
            None
        };
        let previous = self.popup_keyboard_root.borrow().upgrade();
        if root.as_ref().map(|w| w.id()) == previous.as_ref().map(|w| w.id())
            && anchor == self.popup_keyboard_surface.get()
        {
            return;
        }
        let lent = previous
            .as_ref()
            .is_some_and(|p| self.keyboard_grab().is_some_and(|g| g.id() == p.id()));
        self.popup_keyboard_root.replace(Weak::new());
        self.popup_keyboard_surface.set(None);
        if let Some(root) = root.filter(|_| self.keyboard_grab().is_none() || lent) {
            self.set_keyboard_grab(t, &root);
            if self.keyboard_grab().is_some_and(|g| g.id() == root.id()) {
                self.popup_keyboard_root.replace(root.reference());
                if let Some(anchor) = anchor {
                    if let Some(seat) = &self.seat {
                        self.popup_keyboard_surface.set(Some(anchor));
                        seat.set_focused_surface(t, Some(anchor), true);
                    }
                }
            }
        } else if lent {
            self.release_keyboard_grab(t);
        }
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
        let output = self.output_bounds_for(w);
        self.remembered.borrow_mut().insert(
            (app, surface.restore_id().into()),
            RememberedPlacement {
                bounds,
                output,
                logical_output: self.logical_for_output(output),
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
            .cloned()
        else {
            return false;
        };
        let output = if let Some(previous) = &record.logical_output {
            let Some(applied) = self.display_manager().and_then(|display| display.applied()) else {
                return false;
            };
            let Some(successor) =
                super::display_follow::successor_of(&applied.logical_displays, previous)
            else {
                // A missing monitor is not the monitor at its old coordinates.
                // Let normal placement pick an available output for now.
                return false;
            };
            successor.bounds
        } else {
            record.output
        };
        let work = self.placement_work_area_for_output(output);
        if work.is_empty() {
            return false;
        }
        let offset = record.bounds.top_left() - record.output.top_left();
        bounds.move_top_left(output.top_left() + offset);
        if surface.resize_anchor() == ResizeAnchor::Center {
            *bounds = bounds.translated(
                (record.bounds.width() - bounds.width()) / 2,
                (record.bounds.height() - bounds.height()) / 2,
            );
        }
        adjust_bounds_to_fit(work, bounds);
        true
    }
    pub fn bounds_for_new_window(
        &self,
        t: &SurfaceHierarchy,
        w: &Window,
        mut bounds: Rect,
    ) -> Rect {
        let root = w.root_surface().and_then(|id| t.surface(id));
        if let Some(anchor) = root.and_then(|s| s.placement_anchor()) {
            let work = self.work_area_for(
                w,
                Some(Rect::from_origin_size(
                    anchor.rect.center(),
                    Size::new(1, 1),
                )),
            );
            if !work.is_empty() {
                return place_at_anchor(bounds.size(), &anchor, work);
            }
        }
        if !self.requested_placement(t, w, &mut bounds)
            && !self.restore_placement(t, w, &mut bounds)
        {
            bounds = window_positioner::bounds_for_new_window(w, bounds, self.activation());
        }
        bounds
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
        if let Some((surface, metadata)) =
            root.and_then(|id| self.shell_metadata(id).map(|m| (id, m)))
        {
            if matches!(metadata.role, WindowRole::Normal | WindowRole::Desktop) {
                self.desktop_restore.borrow_mut().insert(
                    surface,
                    (
                        w.focus_policy(),
                        w.is_resizable(),
                        init.decorated && !w.is_popup(),
                    ),
                );
            }
            self.apply_shell_metadata(t, &w, &metadata);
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
        let metadata = root.and_then(|id| self.shell_metadata(id));
        if w.is_popup() {
            w.set_bounds(t, Rect::from_origin_size(init.origin, size));
        } else if w.role() == WindowRole::Sheet && w.transient_parent().is_some() {
            w.set_bounds(t, Rect::from_origin_size(Point::default(), size));
            self.place_sheet(t, &w);
        } else if let Some(metadata) = metadata.filter(|m| m.has_position) {
            w.set_bounds(t, Rect::from_origin_size(metadata.position, size));
            w.set_client_position(t, metadata.position);
        } else if w.is_shell_window() {
            w.set_bounds(
                t,
                Rect::from_origin_size(self.output_bounds_for(&w).top_left(), size),
            );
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
                work = self.placement_work_area_for_output(self.output_for_new_window());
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
                let bounds = self.bounds_for_new_window(t, &w, w.bounds());
                w.set_bounds(t, bounds);
            }
        }
        self.desks().on_window_added(t, &w);
        self.restack_scene(t);
        self.notify(t, |o, t| o.on_window_added(t, &w));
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
        self.event_handler().on_window_removing(t, w);
        self.desks().on_window_removing(t, w);
        self.clear_window_input(w);
        self.hidden_docks.borrow_mut().remove(&w.id());
        self.clear_window_output(w);
        TransientManager::window_destroying(t, w);
        if self
            .popup_keyboard_root
            .borrow()
            .upgrade()
            .is_some_and(|p| p.id() == w.id())
        {
            self.popup_keyboard_root.replace(Weak::new());
            self.popup_keyboard_surface.set(None);
        }
        let grabbed = self.keyboard_grab().is_some_and(|g| g.id() == w.id());
        if grabbed {
            self.keyboard_grab.replace(Weak::new());
        }
        self.activation().on_window_removing(t, w);
        if grabbed {
            self.release_keyboard_grab(t);
        }
        self.notify(t, |o, t| o.on_pointer_targets_changed(t));
        self.mru_tracker().on_window_removed(w);
        self.notify(t, |o, t| o.on_window_removed(t, w));
        owned.shutdown(t);
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        self.show_desktop().exit_immediately(t);
        self.status_items().shutdown(t);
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
    pub fn restack_scene(&self, t: &mut SurfaceHierarchy) {
        self.stacking.restack_scene(t);
        if t.surface_container().is_some() {
            self.notify(t, |o, t| o.on_pointer_targets_changed(t));
        }
    }
    pub fn set_surface_owner(&self, surface: SurfaceId, owner: Option<&Window>) {
        self.stacking.set_surface_owner(surface, owner);
    }
    pub fn clear_surface_owner(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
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
        t: &mut SurfaceHierarchy,
        node: Option<NodeRef>,
        below: Option<&Window>,
    ) {
        self.stacking.set_drag_overlay(node, below);
        self.restack_scene(t);
    }
    pub fn set_desk_overlays(&self, t: &mut SurfaceHierarchy, nodes: Vec<NodeRef>) {
        self.stacking.set_desk_overlays(nodes);
        self.restack_scene(t);
    }
    pub fn set_dock_transitions_above_panels(&self, t: &mut SurfaceHierarchy, above: bool) {
        self.stacking.set_dock_transitions_above_panels(above);
        self.restack_scene(t);
    }
}
impl WindowHost for WindowManager {
    fn minimize_effect(&self) -> MinimizeEffect {
        WindowManager::minimize_effect(self)
    }
    fn genie_duration_ms(&self) -> i32 {
        super::effect_preferences::effect_preferences().genie_duration_ms as i32
    }
    fn genie_grid_resolution(&self) -> i32 {
        super::effect_preferences::effect_preferences().genie_grid_resolution as i32
    }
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
        WindowManager::output_bounds(self)
    }
    fn output_bounds_for(&self, w: &Window) -> Rect {
        self.output_bounds_for_window(Some(w))
    }
    fn work_area_for(&self, w: &Window, bounds: Option<Rect>) -> Rect {
        if let Some(logical) = self
            .display_manager()
            .and_then(|display| display.display_for_rect(bounds.unwrap_or_else(|| w.bounds())))
        {
            return if w.is_shell_window() || w.is_above_dock() {
                logical.bounds
            } else {
                self.zoned_work_area(&logical)
            };
        }
        if w.is_shell_window() || w.is_above_dock() {
            self.output.get()
        } else {
            self.work.get()
        }
    }
    fn visible_area_for(&self, w: &Window, bounds: Rect) -> Rect {
        let mut area = self.work_area_for(w, Some(bounds));
        let output = self
            .display_manager()
            .and_then(|display| display.display_for_rect(bounds))
            .map(|logical| logical.bounds)
            .unwrap_or_else(|| self.output.get());
        if !area.is_empty() && output.bottom() > area.bottom() {
            area.set_bottom(output.bottom());
        }
        area
    }
    fn on_window_target_bounds_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        old: Rect,
        new: Rect,
    ) {
        if new.top_left() != old.top_left() {
            self.notify(t, |o, t| o.on_window_moved(t, w));
        }
        let Some(seat) = self.seat.as_ref() else {
            return;
        };
        if !self.has_window(w)
            || !w.node().is_some_and(|n| {
                n.with(|n| n.is_effectively_visible() && !n.is_event_targeting_blocked())
                    .unwrap_or(false)
            })
        {
            return;
        }
        let cursor = seat.cursor_position();
        let location = Point::new(cursor.x.floor() as i32, cursor.y.floor() as i32);
        let contained = new.contains(location);
        if old.contains(location) != contained || (contained && new.top_left() != old.top_left()) {
            self.notify(t, |o, t| o.on_pointer_targets_changed(t));
        }
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if !w.is_visible() && self.keyboard_grab().is_some_and(|g| g.id() == w.id()) {
            self.release_keyboard_grab(t);
        }
        self.notify(t, |o, t| o.on_pointer_targets_changed(t));
    }
    fn on_window_stacking_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.desks().update_window(t, w);
            self.stacking.insert_into_stacking_order(w, false);
            self.restack_scene(t);
            self.schedule_repaint();
            if let Some(layout) = self.dock_layout.get() {
                layout.update(t);
            }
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
    fn prompt_not_responding(&self, w: &Window) -> bool {
        WindowManager::prompt_not_responding(self, w)
    }
    fn force_quit(&self, w: &Window) {
        WindowManager::force_quit(self, w)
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
        if self.keyboard_grab().is_some_and(|g| {
            g.role() == WindowRole::Picker
                || self
                    .popup_keyboard_root
                    .borrow()
                    .upgrade()
                    .is_some_and(|p| p.id() == g.id())
        }) {
            self.keyboard_grab.replace(Weak::new());
        }
        if self.keyboard_grab().is_none() {
            if let Some(seat) = &self.seat {
                seat.set_focused_surface(t, gained.and_then(Window::root_surface), false);
            }
        }
        self.notify(t, |o, t| o.on_active_window_changed(t, gained));
    }
}
impl SurfaceObserver for WindowManager {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        self.clear_shell_metadata(t, id);
    }
}
impl Drop for WindowManager {
    fn drop(&mut self) {
        let windows = std::mem::take(self.owned.get_mut());
        let metadata_observers = std::mem::take(self.metadata_observers.get_mut());
        if !windows.is_empty() || !metadata_observers.is_empty() {
            let seat = self.seat.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                for (id, observer) in metadata_observers {
                    t.remove_surface_observer(id, observer);
                }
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

mod paste;
