// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Development-only WM demo sink. Construct/install only for explicit
// --wm-demo or --wm-demo-script, before the accelerator sink chain.
use super::{types::ResizeEdge, window::Window, window_manager::WindowManager};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::logging::{LogLevel, cf_compositor, cf_input_transitions},
    input::{event_sink::EventSink, input_manager::InputManager, types::Timestamp},
    render::output_scheduler::monotonic_now,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, PointF},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
#[derive(Clone, Copy)]
enum Step {
    Activate,
    BeginMove,
    Move(i32),
    EndMove,
    BeginResize,
    Resize(i32),
    EndResize,
    Maximize,
    RestoreMax,
    Fullscreen,
    RestoreFull,
    Minimize,
    Unminimize,
    Next,
    SetTransient,
    ClearTransient,
}
const STEPS: [Step; 20] = [
    Step::Activate,
    Step::BeginMove,
    Step::Move(1),
    Step::Move(2),
    Step::Move(3),
    Step::EndMove,
    Step::BeginResize,
    Step::Resize(1),
    Step::Resize(2),
    Step::Resize(3),
    Step::EndResize,
    Step::Maximize,
    Step::RestoreMax,
    Step::Fullscreen,
    Step::RestoreFull,
    Step::Minimize,
    Step::Unminimize,
    Step::Next,
    Step::SetTransient,
    Step::ClearTransient,
];
fn info(message: &str) {
    cf_compositor().log(LogLevel::Info, |l| {
        l.append(message);
    })
}
pub struct DemoController {
    manager: Weak<WindowManager>,
    input: Weak<InputManager>,
    tree: SurfaceDispatcher,
    timer: Rc<Timer>,
    target: RefCell<Weak<Window>>,
    anchor: Cell<PointF>,
    step: Cell<usize>,
    interval: Cell<Duration>,
}
impl DemoController {
    pub fn new(
        manager: &Rc<WindowManager>,
        input: &Rc<InputManager>,
        ev: &Rc<EventLoop>,
    ) -> Rc<Self> {
        let timer = Timer::new(ev);
        timer.set_single_shot(true);
        let d = Rc::new(Self {
            manager: Rc::downgrade(manager),
            input: Rc::downgrade(input),
            tree: manager.surface_dispatcher(),
            timer: timer.clone(),
            target: Default::default(),
            anchor: Default::default(),
            step: Default::default(),
            interval: Default::default(),
        });
        let weak = Rc::downgrade(&d);
        timer.on_timeout(move |_| {
            if let Some(d) = weak.upgrade() {
                let w = weak.clone();
                d.tree.mutate_when_idle(move |t| {
                    if let Some(d) = w.upgrade() {
                        d.next_step(t);
                    }
                });
            }
        });
        info(
            "WM demo keys: F1 maximize  F2 restore  F3 minimize  F4 unminimize all  F5 fullscreen  F6 move  F7 resize  F8 transient  F9 next window",
        );
        d
    }
    pub fn install(self: &Rc<Self>) {
        if let Some(i) = self.input.upgrade() {
            let d: Rc<dyn EventSink> = self.clone();
            i.set_event_sink(Some(&d));
        }
    }
    pub fn start_script(&self, interval_ms: u64) {
        self.step.set(0);
        let i = Duration::from_millis(interval_ms);
        self.interval.set(i);
        info(&format!(
            "WM demo script: {} steps, {interval_ms} ms apart",
            STEPS.len()
        ));
        let _ = self.timer.start_with(i);
    }
    pub fn script_steps_completed(&self) -> usize {
        self.step.get()
    }
    pub fn is_script_running(&self) -> bool {
        self.timer.is_active()
    }
    fn active(&self) -> Option<Rc<Window>> {
        self.manager.upgrade()?.activation().active_window()
    }
    fn activate_next(&self, t: &mut SurfaceHierarchy, m: &WindowManager) {
        let active = self.active();
        let windows = m.windows();
        if windows.is_empty() {
            return;
        }
        let first = active
            .as_ref()
            .and_then(|w| windows.iter().position(|a| a.id() == w.id()))
            .map_or(0, |i| i + 1);
        for i in 0..windows.len() {
            let w = &windows[(first + i) % windows.len()];
            if active.as_ref().is_none_or(|a| a.id() != w.id())
                && m.activation().can_activate(Some(w))
            {
                m.activation().activate(t, Some(w));
                return;
            }
        }
    }
    fn restore_all(&self, t: &mut SurfaceHierarchy, m: &WindowManager) {
        for w in m.windows() {
            if w.state().is_minimized() {
                w.restore(t);
            }
        }
    }
    fn toggle_transient(&self, t: &mut SurfaceHierarchy, m: &WindowManager) {
        let (Some(w), windows) = (self.active(), m.windows()) else {
            return;
        };
        if windows.len() < 2 {
            return;
        }
        if w.transient_parent().is_some() {
            w.set_transient_parent(t, None);
            info("WM demo cleared the transient parent");
            return;
        }
        for candidate in windows {
            if candidate.id() != w.id() && w.set_transient_parent(t, Some(&candidate)) {
                info("WM demo made the active window transient for the one below");
                return;
            }
        }
    }
    pub fn handle_shortcut(&self, t: &mut SurfaceHierarchy, code: u32) -> bool {
        let Some(m) = self.manager.upgrade() else {
            return false;
        };
        let w = self.active();
        match code {
            59 => {
                if let Some(w) = w {
                    w.maximize(t)
                }
            }
            60 => {
                if let Some(w) = w {
                    w.restore(t)
                }
            }
            61 => {
                if let Some(w) = w {
                    w.minimize(t)
                }
            }
            62 => self.restore_all(t, &m),
            63 => {
                if let Some(w) = w {
                    w.set_fullscreen(t, !w.state().is_fullscreen())
                }
            }
            64 => {
                cf_input_transitions().log(LogLevel::Debug, |l| {
                    l.append("demo F6 begin move request");
                });
                if let (Some(w), Some(i)) = (w, self.input.upgrade()) {
                    m.event_handler()
                        .begin_move(t, &w, i.pointer_position(), None);
                }
            }
            65 => {
                cf_input_transitions().log(LogLevel::Debug, |l| {
                    l.append("demo F7 begin resize request");
                });
                if let (Some(w), Some(i)) = (w, self.input.upgrade()) {
                    m.event_handler().begin_resize(
                        t,
                        &w,
                        ResizeEdge::BottomRight,
                        i.pointer_position(),
                        None,
                    );
                }
            }
            66 => self.toggle_transient(t, &m),
            67 => self.activate_next(t, &m),
            _ => return false,
        }
        true
    }
    fn script_target(&self, m: &WindowManager) -> Option<Rc<Window>> {
        let old = self.target.borrow().upgrade().filter(|w| m.has_window(w));
        if old.is_some() {
            return old;
        }
        let w = m.windows().first().cloned();
        self.target
            .replace(w.as_ref().map(Rc::downgrade).unwrap_or_default());
        w
    }
    fn log_step(&self, m: &WindowManager, label: &str) {
        let w = self.script_target(m);
        let b = w.as_ref().map(|w| w.bounds()).unwrap_or_default();
        info(&format!(
            "WM demo script: {label} -> windows={} state={} bounds={},{} {}x{}",
            m.windows().len(),
            w.as_ref()
                .map(|w| w.state_type().as_str())
                .unwrap_or("none"),
            b.x(),
            b.y(),
            b.width(),
            b.height()
        ));
    }
    fn next_step(&self, t: &mut SurfaceHierarchy) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let Some(i) = self.input.upgrade() else {
            return;
        };
        let Some(step) = STEPS.get(self.step.get()).copied() else {
            info("WM demo script: finished");
            return;
        };
        if m.windows().is_empty() {
            let _ = self.timer.start_with(self.interval.get());
            return;
        }
        self.step.set(self.step.get() + 1);
        let w = self.script_target(&m);
        let label = match step {
            Step::Activate => {
                if let Some(w) = w {
                    m.activation().activate(t, Some(&w));
                }
                "activate"
            }
            Step::BeginMove => {
                if let Some(w) = w {
                    let p = PointF::from(w.bounds().top_left());
                    self.anchor.set(p);
                    i.warp_pointer(t, p);
                    m.event_handler().begin_move(t, &w, p, None);
                }
                "begin-move"
            }
            Step::Move(n) => {
                i.on_pointer_motion_absolute(
                    t,
                    monotonic_now(),
                    self.anchor.get() + PointF::new(60. * n as f64, 40. * n as f64),
                );
                "move"
            }
            Step::EndMove => {
                m.event_handler().on_pointer_button_released(t);
                "end-move"
            }
            Step::BeginResize => {
                if let Some(w) = w {
                    let p = PointF::from(w.bounds().bottom_right() - Point::new(1, 1));
                    self.anchor.set(p);
                    i.warp_pointer(t, p);
                    m.event_handler()
                        .begin_resize(t, &w, ResizeEdge::BottomRight, p, None);
                }
                "begin-resize"
            }
            Step::Resize(n) => {
                i.on_pointer_motion_absolute(
                    t,
                    monotonic_now(),
                    self.anchor.get() + PointF::new(40. * n as f64, 30. * n as f64),
                );
                "resize"
            }
            Step::EndResize => {
                m.event_handler().on_pointer_button_released(t);
                "end-resize"
            }
            Step::Maximize => {
                if let Some(w) = w {
                    w.maximize(t);
                }
                "maximize"
            }
            Step::RestoreMax => {
                if let Some(w) = w {
                    w.restore(t);
                }
                "restore-from-maximized"
            }
            Step::Fullscreen => {
                if let Some(w) = w {
                    w.set_fullscreen(t, true);
                }
                "fullscreen"
            }
            Step::RestoreFull => {
                if let Some(w) = w {
                    w.set_fullscreen(t, false);
                }
                "restore-from-fullscreen"
            }
            Step::Minimize => {
                if let Some(w) = w {
                    w.minimize(t);
                }
                "minimize"
            }
            Step::Unminimize => {
                self.restore_all(t, &m);
                if let Some(w) = self.script_target(&m) {
                    m.activation().activate(t, Some(&w));
                }
                "unminimize"
            }
            Step::Next => {
                self.activate_next(t, &m);
                info(&format!(
                    "WM demo script: active window is now {:p}",
                    self.active()
                        .as_ref()
                        .map(Rc::as_ptr)
                        .unwrap_or(std::ptr::null())
                ));
                "activate-next"
            }
            Step::SetTransient => {
                if let Some(w) = w {
                    for candidate in m.windows() {
                        if candidate.id() != w.id() && w.set_transient_parent(t, Some(&candidate)) {
                            break;
                        }
                    }
                    info(&format!(
                        "WM demo script: transient parent is {:p}",
                        w.transient_parent()
                            .as_ref()
                            .map(Rc::as_ptr)
                            .unwrap_or(std::ptr::null())
                    ));
                }
                "set-transient"
            }
            Step::ClearTransient => {
                if let Some(w) = w {
                    w.set_transient_parent(t, None);
                }
                "clear-transient"
            }
        };
        self.log_step(&m, label);
        let _ = self.timer.start_with(self.interval.get());
    }
}
impl EventSink for DemoController {
    fn pointer_motion_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp, p: PointF) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.on_pointer_motion(t, ts, p))
    }
    fn pointer_button_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        p: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.on_pointer_button(t, ts, p, button, pressed))
    }
    fn key_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        (pressed && self.handle_shortcut(t, code))
            || self
                .manager
                .upgrade()
                .is_some_and(|m| m.on_key(t, ts, code, pressed))
    }
    fn touch_down_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.on_touch_down(t, ts, id, p))
    }
    fn touch_motion_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.on_touch_motion(t, ts, id, p))
    }
    fn touch_up_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp, id: i32) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.on_touch_up(t, ts, id))
    }
    fn touch_cancel_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp) {
        if let Some(m) = self.manager.upgrade() {
            m.on_touch_cancel(t, ts)
        }
    }
}
