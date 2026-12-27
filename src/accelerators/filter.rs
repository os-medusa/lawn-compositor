// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_filter.{h,cpp}; Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65.
use super::{
    accelerator::*,
    actions::Action,
    controller::{AcceleratorController, Restriction},
    layout_chord::LayoutSwitch,
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    input::{
        event_sink::EventSink,
        input_manager::InputManager,
        seat::Seat,
        types::{KeyRepeatSettings, Timestamp},
        xkb_tracker::XkbTracker,
    },
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::PointF, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use xkbcommon::xkb::{self, keysyms::*};
#[allow(non_upper_case_globals)]
fn system_key(sym: u32) -> bool {
    matches!(
        sym,
        KEY_XF86AudioPlay
            | KEY_XF86AudioPause
            | KEY_XF86AudioPrev
            | KEY_XF86AudioNext
            | KEY_XF86AudioStop
            | KEY_XF86AudioMute
            | KEY_XF86AudioLowerVolume
            | KEY_XF86AudioRaiseVolume
            | KEY_XF86AudioMicMute
            | KEY_XF86MonBrightnessDown
            | KEY_XF86MonBrightnessUp
            | KEY_XF86KbdBrightnessDown
            | KEY_XF86KbdBrightnessUp
    )
}
pub fn uses_positional_shortcuts(x: &XkbTracker) -> bool {
    let s = x.layout_name();
    !s.is_empty() && !s.starts_with("us")
}
pub fn accelerator_for_key(x: &XkbTracker, code: u32, pressed: bool) -> Accelerator {
    let flags = [
        (SHIFT, xkb::MOD_NAME_SHIFT),
        (CONTROL, xkb::MOD_NAME_CTRL),
        (ALT, xkb::MOD_NAME_ALT),
        (META, xkb::MOD_NAME_LOGO),
        (ALT_GR, "Mod5"),
    ]
    .into_iter()
    .filter(|(_, m)| x.modifier_pressed(m))
    .map(|(v, _)| v)
    .sum();
    Accelerator::at(
        x.base_keysym(code),
        code,
        flags,
        if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        },
    )
}
type KeyHook = Rc<dyn Fn(Accelerator)>;
#[derive(Clone, Copy)]
struct RepeatAdmission {
    generation: u64,
    accelerator: Accelerator,
    code: u32,
}
pub struct AcceleratorFilter {
    pub controller: Rc<AcceleratorController>,
    seat: Rc<Seat>,
    layout: Option<Rc<LayoutSwitch>>,
    next: Option<Rc<dyn EventSink>>,
    repeat_settings: Cell<KeyRepeatSettings>,
    timer: Rc<Timer>,
    repeat_generation: Cell<u64>,
    repeating: Cell<Option<RepeatAdmission>>,
    cycle_mods: Cell<u32>,
    pub key_pressed: RefCell<Option<KeyHook>>,
    pub key_released: RefCell<Option<KeyHook>>,
}
impl AcceleratorFilter {
    pub fn new(
        ev: &Rc<EventLoop>,
        dispatcher: SurfaceDispatcher,
        seat: Rc<Seat>,
        controller: Rc<AcceleratorController>,
        layout: Option<Rc<LayoutSwitch>>,
        next: Option<Rc<dyn EventSink>>,
    ) -> Rc<Self> {
        let timer = Timer::new(ev);
        timer.set_single_shot(true);
        let c = Rc::new(Self {
            controller,
            repeat_settings: Cell::new(seat.key_repeat_settings()),
            seat,
            layout,
            next,
            timer: timer.clone(),
            repeat_generation: Default::default(),
            repeating: Default::default(),
            cycle_mods: Default::default(),
            key_pressed: Default::default(),
            key_released: Default::default(),
        });
        let weak = Rc::downgrade(&c);
        timer.on_timeout(move |_| {
            let Some(c) = weak.upgrade() else { return };
            let Some(repeat) = c.repeating.get() else {
                return;
            };
            let w = weak.clone();
            dispatcher.mutate_when_idle(move |t| {
                let Some(c) = w.upgrade() else { return };
                // A nested event-loop turn can expire the timer while the
                // hierarchy is borrowed. A release, new press or disable
                // must revoke that queued repeat, not start it again later.
                if !c.repeat_is_current(repeat.generation) {
                    return;
                }
                if c.seat.drag().grabs_input() {
                    c.stop_repeat();
                    return;
                }
                let rearmed = c.timer.start_with(c.repeat_settings.get().interval).is_ok();
                let consumed = c.process(t, repeat.accelerator);
                // Dispatch can invoke a new key action synchronously. Never
                // cancel a newer admission when an old repeat stops.
                if (!rearmed || !consumed) && c.repeat_is_current(repeat.generation) {
                    c.stop_repeat();
                }
            });
        });
        c
    }
    pub fn install(self: &Rc<Self>, input: &InputManager) {
        if let Some(l) = &self.layout {
            l.install_physical(input);
        }
        let sink: Rc<dyn EventSink> = self.clone();
        input.set_event_sink(Some(&sink));
    }
    pub fn set_key_repeat_settings(&self, s: KeyRepeatSettings) {
        self.repeat_settings.set(s);
        if !s.enabled {
            self.stop_repeat();
        }
    }
    fn stop_repeat(&self) {
        self.repeating.set(None);
        self.timer.stop();
    }
    fn repeat_is_current(&self, generation: u64) -> bool {
        self.repeat_settings.get().enabled
            && self
                .repeating
                .get()
                .is_some_and(|r| r.generation == generation)
    }
    fn repeat(&self, a: Accelerator, code: u32) {
        let settings = self.repeat_settings.get();
        if settings.enabled && self.controller.repeatable(a) {
            let generation = self
                .repeat_generation
                .get()
                .checked_add(1)
                .expect("repeat generation exhaustion");
            self.repeat_generation.set(generation);
            self.repeating.set(Some(RepeatAdmission {
                generation,
                accelerator: a,
                code,
            }));
            if self.timer.start_with(settings.delay).is_err() {
                self.stop_repeat();
            }
        }
    }
    fn inhibited(&self) -> bool {
        self.controller
            .context
            .manager
            .as_ref()
            .and_then(|m| m.seat())
            .is_some_and(|s| s.shortcuts_inhibition().is_active())
    }
    #[allow(non_upper_case_globals)]
    fn process(&self, t: &mut SurfaceHierarchy, a: Accelerator) -> bool {
        let inhibited = self.inhibited();
        if system_key(a.keysym) && !inhibited {
            self.controller.process(t, a);
            return true;
        }
        if self.controller.reserved(a) {
            return self.controller.process(t, a);
        }
        if inhibited {
            return false;
        }
        if a.modifiers() & META == 0
            && !matches!(a.keysym, KEY_Super_L | KEY_Super_R)
            && !self.controller.preferred(a)
            && self
                .controller
                .context
                .manager
                .as_ref()
                .and_then(|m| m.activation().active_window())
                .is_some_and(|w| w.state().is_fullscreen())
        {
            return false;
        }
        self.controller.process(t, a)
    }
}
impl EventSink for AcceleratorFilter {
    fn pointer_motion_in_tree(&self, t: &mut SurfaceHierarchy, time: Timestamp, p: PointF) -> bool {
        if let Some(c) = &self.controller.context.cycle {
            c.on_pointer_motion(p)
        }
        self.next
            .as_ref()
            .is_some_and(|n| n.pointer_motion_in_tree(t, time, p))
    }
    fn pointer_button_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        p: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        self.controller
            .launchpad
            .borrow_mut()
            .on_pointer_button(pressed, || !self.seat.pressed_keys().is_empty());
        if pressed
            && self
                .controller
                .context
                .cycle
                .as_ref()
                .is_some_and(|c| c.on_pointer_button_pressed(t, p))
        {
            return true;
        }
        self.next
            .as_ref()
            .is_some_and(|n| n.pointer_button_in_tree(t, time, p, button, pressed))
    }
    fn pointer_axis_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        p: PointF,
        offset: PointF,
        discrete: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|n| n.pointer_axis_in_tree(t, time, p, offset, discrete))
    }
    fn pointer_axis_stop_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        p: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|n| n.pointer_axis_stop_in_tree(t, time, p))
    }
    fn touch_down_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|n| n.touch_down_in_tree(t, time, id, p))
    }
    fn touch_motion_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|n| n.touch_motion_in_tree(t, time, id, p))
    }
    fn touch_up_in_tree(&self, t: &mut SurfaceHierarchy, time: Timestamp, id: i32) -> bool {
        self.next
            .as_ref()
            .is_some_and(|n| n.touch_up_in_tree(t, time, id))
    }
    fn touch_cancel_in_tree(&self, t: &mut SurfaceHierarchy, time: Timestamp) {
        if let Some(n) = &self.next {
            n.touch_cancel_in_tree(t, time)
        }
    }
    fn key_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        let a = accelerator_for_key(&self.seat.xkb_tracker(), code, pressed);
        if pressed || self.repeating.get().is_some_and(|r| code == r.code) {
            self.stop_repeat();
        }
        self.controller.history.borrow_mut().store(a);
        let hook = if pressed {
            self.key_pressed.borrow().clone()
        } else {
            self.key_released.borrow().clone()
        };
        if let Some(h) = hook {
            h(a)
        }
        self.controller
            .launchpad
            .borrow_mut()
            .on_key(a.keysym, pressed, || !self.seat.pressed_keys().is_empty());
        if self
            .layout
            .as_ref()
            .is_some_and(|l| l.switch_for_key(false))
        {
            return true;
        }
        if pressed
            && a.modifiers() & META != 0
            && a.keysym == KEY_Escape
            && self
                .controller
                .context
                .manager
                .as_ref()
                .and_then(|m| m.seat())
                .is_some_and(|s| s.break_input_capture(t))
        {
            return true;
        }
        let k = if a.modifiers() & (META | CONTROL | ALT) != 0 {
            self.controller.resolve(a, Some(&self.seat.xkb_tracker()))
        } else {
            a
        };
        let cycle = self.controller.context.cycle.as_ref();
        if let Some(c) = cycle.filter(|c| c.is_cycling())
            && !matches!(
                self.controller.action(k),
                Some(Action::CycleForwardMru | Action::CycleBackwardMru)
            )
        {
            let mods = self.cycle_mods.get();
            if !pressed && mods != 0 && a.modifiers() & mods == 0 {
                c.complete_cycling(t)
            } else if c.on_key(t, k.keysym, pressed) {
                return true;
            }
        }
        if self.process(t, k) {
            if cycle.is_some_and(|c| c.is_cycling()) {
                self.cycle_mods.set(a.modifiers() & !SHIFT)
            }
            if pressed {
                self.repeat(k, code)
            }
            return true;
        }
        self.next
            .as_ref()
            .is_some_and(|n| n.key_in_tree(t, time, code, pressed))
    }
    fn drag_key_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        time: Timestamp,
        code: u32,
        pressed: bool,
    ) {
        // Do not run the normal accelerator chain: a data drag owns all
        // input except window cycling, and must retain its modifier actions
        // and Escape cancellation. Reset repeat and shortcut history for
        // keys consumed by the drag so they cannot remain primed afterwards.
        self.stop_repeat();
        let a = accelerator_for_key(&self.seat.xkb_tracker(), code, pressed);
        self.controller.history.borrow_mut().store(a);
        self.controller
            .launchpad
            .borrow_mut()
            .on_pointer_button(pressed, || !self.seat.pressed_keys().is_empty());

        let Some(cycle) = &self.controller.context.cycle else {
            return;
        };
        let drag = self.seat.drag();
        if !drag.grabs_input()
            || self.inhibited()
            || !cycle.can_cycle()
            || self.controller.restriction(t, Action::CycleForwardMru) != Restriction::None
        {
            // Escape and a re-entrant source cancellation have already been
            // observed by DragController::key. Never complete an invalid cycle.
            cycle.cancel_cycling(t);
            return;
        }
        if !pressed {
            let mods = self.cycle_mods.get();
            if cycle.is_cycling() && mods != 0 && a.modifiers() & mods == 0 {
                cycle.complete_cycling(t);
                // Raising a different window changes the drop target even
                // when the pointer is stationary. Refresh the same live drag
                // before its eventual button/touch release.
                if drag.grabs_input() {
                    drag.motion(t, time, drag.location());
                }
            }
            return;
        }
        let mods = a.modifiers() & !SHIFT;
        let k = self.controller.resolve(a, Some(&self.seat.xkb_tracker()));
        if mods != 0
            && matches!(
                self.controller.action(k),
                Some(Action::CycleForwardMru | Action::CycleBackwardMru)
            )
            && self.process(t, k)
            && cycle.is_cycling()
        {
            self.cycle_mods.set(mods);
        }
    }
    fn secure_key_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        _: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        let a = accelerator_for_key(&self.seat.xkb_tracker(), code, pressed);
        if pressed || self.repeating.get().is_some_and(|r| code == r.code) {
            self.stop_repeat();
        }
        if self.layout.as_ref().is_some_and(|l| l.switch_for_key(true)) {
            return true;
        }
        if !system_key(a.keysym) {
            return false;
        }
        self.controller.process(t, a);
        if pressed {
            self.repeat(a, code)
        }
        true
    }
}
