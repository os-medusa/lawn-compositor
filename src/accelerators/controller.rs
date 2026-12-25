// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_controller.cpp and accelerator_commands.cpp.
// Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65
use super::{
    accelerator::Accelerator,
    actions::Action,
    configuration::AcceleratorConfiguration,
    delegate::AcceleratorDelegate,
    history::{AcceleratorHistory, AcceleratorLaunchpadStateMachine},
    table::*,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::xkb_tracker::XkbTracker,
    session::session_controller::SessionController,
    wm::{
        mru_window_tracker::can_include_window_in_mru_list,
        types::WindowStateType,
        window::{Window, WindowHost},
        window_cycle_controller::{Direction, WindowCycleController},
        window_manager::WindowManager,
        wm_event::WmEvent,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use xkbcommon::xkb::keysyms::{KEY_Super_L, KEY_Super_R};
/// Source operations on overview / virtual desks. The matching shell controllers
/// are not present on the stage248 baseline; clients supply their real owners.
pub trait OverviewCommands {
    fn has_node(&self) -> bool;
    fn captures_input(&self) -> bool;
    fn active(&self) -> bool;
    fn toggle(&self, t: &mut SurfaceHierarchy);
}
pub trait DeskCommands {
    fn activate_adjacent_for_shortcut(&self, t: &mut SurfaceHierarchy, left: bool);
    fn modifying(&self) -> bool;
    fn active_index(&self) -> i32;
    fn has_desk(&self, index: i32) -> bool;
    fn activate_indexed_shortcut(&self, t: &mut SurfaceHierarchy, index: i32);
    fn hit_wall(&self, t: &mut SurfaceHierarchy, left: bool);
    fn belongs_to_active(&self, w: &Window) -> bool;
    fn send_to(&self, t: &mut SurfaceHierarchy, w: &Window, i: i32);
    fn can_create(&self) -> bool;
    fn new_from_keyboard(&self, t: &mut SurfaceHierarchy) -> Option<i32>;
    fn activate_new_shortcut(&self, t: &mut SurfaceHierarchy, i: i32);
    fn can_remove(&self) -> bool;
    fn remove_active_from_keyboard(&self, t: &mut SurfaceHierarchy);
    fn on_all(&self, w: &Window) -> bool;
    fn set_on_all(&self, t: &mut SurfaceHierarchy, w: &Window, on: bool);
}
#[derive(Default)]
pub struct CommandContext {
    pub manager: Option<Rc<WindowManager>>,
    pub cycle: Option<Rc<WindowCycleController>>,
    pub session: Option<Rc<SessionController>>,
    pub screen_saver_lock: Option<Rc<dyn Fn(&mut SurfaceHierarchy)>>,
    pub delegate: Option<Rc<dyn AcceleratorDelegate>>,
    pub overview: Option<Rc<dyn OverviewCommands>>,
    pub desks: Option<Rc<dyn DeskCommands>>,
}
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Restriction {
    None,
    PreventProcessing,
    PreventProcessingAndPropagation,
}
pub struct AcceleratorController {
    pub configuration: Rc<RefCell<AcceleratorConfiguration>>,
    pub context: CommandContext,
    pub history: RefCell<AcceleratorHistory>,
    pub launchpad: RefCell<AcceleratorLaunchpadStateMachine>,
    prevent: Cell<bool>,
}
impl AcceleratorController {
    pub fn new(
        configuration: Rc<RefCell<AcceleratorConfiguration>>,
        context: CommandContext,
    ) -> Rc<Self> {
        Rc::new(Self {
            configuration,
            context,
            history: Default::default(),
            launchpad: Default::default(),
            prevent: Cell::new(false),
        })
    }
    pub fn resolve(&self, a: Accelerator, xkb: Option<&XkbTracker>) -> Accelerator {
        self.configuration.borrow().resolve_shortcut(a, xkb)
    }
    pub fn action(&self, a: Accelerator) -> Option<Action> {
        self.configuration.borrow().find(a)
    }
    pub fn reserved(&self, a: Accelerator) -> bool {
        self.action(a)
            .is_some_and(|v| RESERVED_ACTIONS.contains(&v))
    }
    pub fn preferred(&self, a: Accelerator) -> bool {
        self.action(a)
            .is_some_and(|v| PREFERRED_ACTIONS.contains(&v))
    }
    pub fn repeatable(&self, a: Accelerator) -> bool {
        self.action(a)
            .is_some_and(|v| REPEATABLE_ACTIONS.contains(&v))
    }
    pub fn set_prevent_processing(&self, prevent: bool) {
        self.prevent.set(prevent)
    }
    pub fn should_prevent_processing(&self) -> bool {
        self.prevent.get()
    }
    pub fn set_positional_lookup(&self, on: bool) {
        self.configuration.borrow_mut().set_positional_lookup(on)
    }
    // The original controller is the only registered target of its private manager.
    // The existing configuration map is the same registration set and is current
    // even after a settings observer changes a shortcut during the preceding key.
    pub fn process(&self, t: &mut SurfaceHierarchy, k: Accelerator) -> bool {
        self.action(k)
            .is_some_and(|a| self.perform_if_enabled(t, a, k))
    }
    pub fn restriction(&self, t: &SurfaceHierarchy, a: Action) -> Restriction {
        if self.prevent.get()
            || self
                .context
                .session
                .as_ref()
                .is_some_and(|s| s.is_blocked())
                && !ACTIONS_ALLOWED_AT_LOCK_SCREEN.contains(&a)
            || ACTIONS_BLOCKED_IN_OVERVIEW.contains(&a)
                && self.context.manager.is_some()
                && self
                    .context
                    .overview
                    .as_ref()
                    .is_some_and(|o| o.captures_input())
        {
            return Restriction::PreventProcessing;
        }
        if ACTIONS_NEEDING_WINDOW.contains(&a)
            && self.context.manager.as_ref().is_some_and(|m| {
                !m.windows()
                    .iter()
                    .any(|w| can_include_window_in_mru_list(t, w))
            })
        {
            return Restriction::PreventProcessingAndPropagation;
        }
        Restriction::None
    }
    fn target(&self) -> Option<Rc<Window>> {
        self.context
            .manager
            .as_ref()?
            .activation()
            .active_window()
            .filter(|w| w.is_visible() && !w.is_shell_window())
    }
    #[allow(non_upper_case_globals)]
    fn enabled(&self, t: &SurfaceHierarchy, a: Action, k: Accelerator) -> bool {
        let r = self.restriction(t, a);
        if r != Restriction::None {
            return r == Restriction::PreventProcessingAndPropagation;
        }
        use Action::*;
        match a {
            Custom(_) => self
                .configuration
                .borrow()
                .custom_commands()
                .contains_key(&a.id()),
            CycleForwardMru | CycleBackwardMru => {
                self.context.cycle.as_ref().is_some_and(|c| c.can_cycle())
            }
            LockScreen => self
                .context
                .session
                .as_ref()
                .is_some_and(|s| !s.is_blocked()),
            MoveActiveWindowBetweenDisplays => {
                self.target().is_some()
                    && self
                        .context
                        .manager
                        .as_ref()
                        .and_then(|m| m.display_manager())
                        .and_then(|d| d.applied())
                        .is_some_and(|c| c.logical_displays.len() > 1)
            }
            ToggleAppList => {
                !matches!(k.keysym, KEY_Super_L | KEY_Super_R)
                    || self.launchpad.borrow().can_handle_launchpad()
            }
            WindowCycleSnapLeft | WindowCycleSnapRight => {
                self.target().is_some_and(|w| w.is_resizable())
            }
            CloseWindow => self.target().is_some_and(|w| w.can_close()),
            ToggleOverview => {
                self.context.manager.is_some()
                    && self.context.overview.as_ref().is_some_and(|o| o.has_node())
            }
            ToggleShowDesktop => self.context.manager.is_some(),
            _ => true,
        }
    }
    pub fn perform_without_key(&self, t: &mut SurfaceHierarchy, a: Action) -> bool {
        if self.restriction(t, a) != Restriction::None {
            return false;
        }
        self.perform_if_enabled(t, a, Accelerator::default())
    }
    pub fn perform_if_enabled(&self, t: &mut SurfaceHierarchy, a: Action, k: Accelerator) -> bool {
        if !self.enabled(t, a, k) {
            return false;
        }
        if self.restriction(t, a) == Restriction::None {
            self.perform(t, a)
        }
        true
    }
    fn perform(&self, t: &mut SurfaceHierarchy, a: Action) {
        use Action::*;
        let ctx = &self.context;
        match a {
            Custom(_) => {
                let cmd = self
                    .configuration
                    .borrow()
                    .custom_commands()
                    .get(&a.id())
                    .map(|c| c.command.clone());
                if let Some(c) = cmd.filter(|c| !c.is_empty())
                    && let Some(d) = &ctx.delegate
                {
                    d.run_command(&c)
                }
            }
            CycleBackwardMru | CycleForwardMru => {
                if let Some(c) = &ctx.cycle {
                    c.handle_cycle_window(
                        t,
                        if a == CycleBackwardMru {
                            Direction::Backward
                        } else {
                            Direction::Forward
                        },
                    )
                }
            }
            LockScreen => {
                if let Some(lock) = &ctx.screen_saver_lock {
                    lock(t);
                } else if let Some(s) = &ctx.session {
                    s.request_lock_in_tree(t);
                }
            }
            ToggleFullscreen | ToggleMaximized => {
                if let Some(w) = self.target() {
                    w.state().on_event(
                        t,
                        if a == ToggleMaximized {
                            WmEvent::ToggleMaximize
                        } else {
                            WmEvent::ToggleFullscreen
                        },
                    )
                }
            }
            WindowCycleSnapLeft | WindowCycleSnapRight => {
                if let Some(w) = self.target() {
                    let left = a == WindowCycleSnapLeft;
                    let want = if left {
                        WindowStateType::PrimarySnapped
                    } else {
                        WindowStateType::SecondarySnapped
                    };
                    if w.is_resizable() && w.state_type() != want {
                        if left {
                            w.snap_primary(t)
                        } else {
                            w.snap_secondary(t)
                        }
                    } else if w.state().is_snapped() {
                        w.restore(t)
                    }
                }
            }
            CloseWindow => {
                if let Some(w) = self.target() {
                    w.request_close()
                }
            }
            WindowMinimize => {
                if let Some(w) = self.target() {
                    w.minimize(t)
                }
            }
            HideApplication | HideOtherApplications => {
                if let Some(m) = &ctx.manager {
                    let w = self.target();
                    if a == HideApplication {
                        m.hide_application(t, w.as_deref())
                    } else {
                        m.hide_other_applications(t, w.as_deref())
                    }
                }
            }
            QuitApplication => {
                if let (Some(w), Some(m)) = (self.target(), &ctx.manager) {
                    let id = w.id();
                    let weak = Rc::downgrade(m);
                    m.run_later(
                        Duration::from_millis(100),
                        Box::new(move |t| {
                            if let Some(m) = weak.upgrade() {
                                let w = m.window_by_id(id);
                                m.quit_application(t, w.as_deref());
                            }
                        }),
                    );
                }
            }
            ToggleOverview => {
                if let Some(o) = &ctx.overview {
                    o.toggle(t)
                }
            }
            ToggleShowDesktop => {
                if let Some(m) = &ctx.manager {
                    m.show_desktop()
                        .toggle(t, ctx.overview.as_ref().is_some_and(|o| o.active()));
                }
            }
            MoveActiveWindowBetweenDisplays => self.move_active_between_displays(t),
            DesksActivateDeskLeft
            | DesksActivateDeskRight
            | DesksMoveActiveItemLeft
            | DesksMoveActiveItemRight
            | DesksActivate0
            | DesksActivate1
            | DesksActivate2
            | DesksActivate3
            | DesksActivate4
            | DesksActivate5
            | DesksActivate6
            | DesksActivate7
            | DesksNewDesk
            | DesksRemoveCurrentDesk
            | DesksToggleAssignToAllDesks => self.perform_desk(t, a),
            _ => {
                if let Some(d) = &ctx.delegate {
                    d.invoke(a)
                }
            }
        }
    }
    fn move_active_between_displays(&self, t: &mut SurfaceHierarchy) {
        let Some(m) = &self.context.manager else {
            return;
        };
        let Some(w) = self.target() else { return };
        let Some(applied) = m.display_manager().and_then(|d| d.applied()) else {
            return;
        };
        let logical = &applied.logical_displays;
        if logical.len() < 2 {
            return;
        }
        let cur = m.output_bounds_for_window(Some(&w));
        let index = logical.iter().position(|d| d.bounds == cur).unwrap_or(0);
        let target = &logical[(index + 1) % logical.len()];
        let work = m.work_area_for_output(target.bounds);
        let mut b = w.bounds();
        b.move_top_left(target.bounds.top_left() + (b.top_left() - cur.top_left()));
        b.set_size(b.width().min(work.width()), b.height().min(work.height()));
        if b.right() > work.right() {
            b.move_right(work.right())
        }
        if b.bottom() > work.bottom() {
            b.move_bottom(work.bottom())
        }
        if b.x() < work.x() {
            b.move_left(work.x())
        }
        if b.y() < work.y() {
            b.move_top(work.y())
        }
        m.set_window_output(&w, target.wayland_name.clone());
        if w.state().is_normal() {
            w.request_bounds(t, b)
        } else {
            w.state().on_event(t, WmEvent::WorkAreaChanged)
        }
    }
    fn perform_desk(&self, t: &mut SurfaceHierarchy, a: Action) {
        use Action::*;
        let Some(d) = &self.context.desks else { return };
        match a {
            DesksActivateDeskLeft | DesksActivateDeskRight => {
                d.activate_adjacent_for_shortcut(t, a == DesksActivateDeskLeft)
            }
            DesksActivate0 | DesksActivate1 | DesksActivate2 | DesksActivate3 | DesksActivate4
            | DesksActivate5 | DesksActivate6 | DesksActivate7 => {
                if d.modifying() {
                    return;
                }
                let i = (a.id() - DesksActivate0.id()) as i32;
                if d.has_desk(i) {
                    d.activate_indexed_shortcut(t, i)
                } else {
                    d.hit_wall(t, false)
                }
            }
            DesksMoveActiveItemLeft | DesksMoveActiveItemRight => {
                if d.modifying() {
                    return;
                }
                let Some(w) = self.target().filter(|w| d.belongs_to_active(w)) else {
                    return;
                };
                let i = d.active_index() + if a == DesksMoveActiveItemLeft { -1 } else { 1 };
                if d.has_desk(i) {
                    d.send_to(t, &w, i)
                }
            }
            DesksNewDesk => {
                if d.can_create()
                    && !d.modifying()
                    && let Some(i) = d.new_from_keyboard(t)
                {
                    d.activate_new_shortcut(t, i)
                }
            }
            DesksRemoveCurrentDesk => {
                if self
                    .context
                    .manager
                    .as_ref()
                    .is_some_and(|m| m.event_handler().dragged_window().is_some())
                {
                    return;
                }
                if d.can_remove() && !d.modifying() {
                    d.remove_active_from_keyboard(t)
                }
            }
            DesksToggleAssignToAllDesks => {
                if let Some(w) = self
                    .target()
                    .filter(|w| d.belongs_to_active(w) || d.on_all(w))
                {
                    d.set_on_all(t, &w, !d.on_all(&w))
                }
            }
            _ => {}
        }
    }
}
