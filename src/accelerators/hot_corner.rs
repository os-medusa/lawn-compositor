// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// hot_corner_controller.{h,cpp}; the owner subscriptions follow compositor_shell.cpp.
use super::{
    accelerator::{ALT, CONTROL, META, SHIFT},
    actions::Action,
    hot_corner_settings::HotCornerSettings,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::{input_manager::InputManager, seat::Seat},
    wm::{
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect},
    signal::Subscription,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use xkbcommon::xkb;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
pub const CORNERS: [HotCorner; 4] = [
    HotCorner::TopLeft,
    HotCorner::TopRight,
    HotCorner::BottomLeft,
    HotCorner::BottomRight,
];
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotCornerBinding {
    pub action: Option<Action>,
    pub modifiers: u32,
}
#[derive(Debug, Clone, Copy)]
struct Corner {
    kind: HotCorner,
    point: Point,
    armed: bool,
}
pub struct HotCornerController {
    seat: Weak<Seat>,
    perform: Box<dyn Fn(Action) -> bool>,
    corners: RefCell<Vec<Corner>>,
    bindings: Cell<[HotCornerBinding; 4]>,
    last: Cell<PointF>,
}
impl HotCornerController {
    pub const REARM_DISTANCE: i32 = 8;
    pub fn new(seat: Option<&Rc<Seat>>, perform: impl Fn(Action) -> bool + 'static) -> Self {
        Self {
            seat: seat.map_or_else(Weak::new, Rc::downgrade),
            perform: Box::new(perform),
            corners: Default::default(),
            bindings: Default::default(),
            last: Cell::new(PointF::new(-1e9, -1e9)),
        }
    }
    pub fn set_outputs(&self, outputs: &[Rect]) {
        let last = self.last.get();
        let pointer = Point::new(last.x.floor() as i32, last.y.floor() as i32);
        let mut corners = self.corners.borrow_mut();
        corners.clear();
        use HotCorner::*;
        for o in outputs {
            for (kind, p, x, y) in [
                (TopLeft, o.top_left(), -1, -1),
                (TopRight, Point::new(o.right() - 1, o.y()), 1, -1),
                (BottomLeft, Point::new(o.x(), o.bottom() - 1), -1, 1),
                (BottomRight, o.bottom_right() - Point::new(1, 1), 1, 1),
            ] {
                if [Point::new(x, 0), Point::new(0, y), Point::new(x, y)]
                    .iter()
                    .any(|d| outputs.iter().any(|o| o.contains(p + *d)))
                {
                    continue;
                }
                corners.push(Corner {
                    kind,
                    point: p,
                    armed: p != pointer,
                })
            }
        }
    }
    pub fn set_binding(&self, corner: HotCorner, binding: HotCornerBinding) {
        let mut b = self.bindings.get();
        b[corner as usize] = binding;
        self.bindings.set(b);
    }
    pub fn corners(&self) -> Vec<(HotCorner, Point)> {
        self.corners
            .borrow()
            .iter()
            .map(|c| (c.kind, c.point))
            .collect()
    }
    pub fn held_modifiers(&self) -> u32 {
        let Some(s) = self.seat.upgrade() else {
            return 0;
        };
        let x = s.xkb_tracker();
        [
            (SHIFT, xkb::MOD_NAME_SHIFT),
            (CONTROL, xkb::MOD_NAME_CTRL),
            (ALT, xkb::MOD_NAME_ALT),
            (META, xkb::MOD_NAME_LOGO),
        ]
        .into_iter()
        .filter(|(_, name)| x.modifier_pressed(name))
        .map(|(f, _)| f)
        .sum()
    }
    pub fn on_pointer_moved(&self, pos: PointF, dragging: bool) {
        self.on_pointer_moved_with(pos, dragging, |a| (self.perform)(a));
    }
    fn on_pointer_moved_with(
        &self,
        pos: PointF,
        dragging: bool,
        mut perform: impl FnMut(Action) -> bool,
    ) {
        self.last.set(pos);
        let p = Point::new(pos.x.floor() as i32, pos.y.floor() as i32);
        let count = self.corners.borrow().len();
        for idx in 0..count {
            let kind = {
                let mut set = self.corners.borrow_mut();
                let Some(c) = set.get_mut(idx) else { break };
                if !c.armed {
                    if p.x.abs_diff(c.point.x) > Self::REARM_DISTANCE as u32
                        || p.y.abs_diff(c.point.y) > Self::REARM_DISTANCE as u32
                    {
                        c.armed = true
                    }
                    continue;
                }
                if p != c.point {
                    continue;
                }
                c.armed = false;
                c.kind
            };
            if dragging
                || self
                    .seat
                    .upgrade()
                    .is_some_and(|s| s.pointer_constraints().is_locked())
            {
                continue;
            }
            let b = self.bindings.get()[kind as usize];
            if let Some(a) = b.action {
                if b.modifiers == 0 || b.modifiers == self.held_modifiers() {
                    perform(a);
                }
            }
        }
    }
}
/// Installs the source's output, settings and pointer listeners, without owning the
/// compositor, exporting on the user's bus, or synthesizing action side effects.
pub struct HotCornerRuntime {
    pub controller: Rc<HotCornerController>,
    wm: Weak<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
    _bindings: Subscription,
    _pointer: Subscription,
}
impl HotCornerRuntime {
    pub fn attach(
        settings: &Rc<HotCornerSettings>,
        input: &Rc<InputManager>,
        wm: &Rc<WindowManager>,
        perform: impl Fn(Action) -> bool + 'static,
    ) -> Rc<Self> {
        Self::attach_impl(
            settings,
            input,
            wm,
            HotCornerController::new(Some(input.seat()), perform),
            None,
        )
    }
    pub fn attach_in_tree(
        settings: &Rc<HotCornerSettings>,
        input: &Rc<InputManager>,
        wm: &Rc<WindowManager>,
        perform: impl Fn(&mut SurfaceHierarchy, Action) -> bool + 'static,
    ) -> Rc<Self> {
        let perform = Rc::new(perform);
        // Source callers outside InputManager can still deliver a pointer position.
        // The native event itself always uses the in-tree handler below, synchronously.
        let dispatch = input.surface_dispatcher().clone();
        let direct = perform.clone();
        let controller = HotCornerController::new(Some(input.seat()), move |a| {
            let direct = direct.clone();
            if dispatch.can_mutate_now() {
                dispatch.mutate(|t| direct(t, a)).unwrap_or(false)
            } else {
                dispatch.mutate_when_idle(move |t| {
                    direct(t, a);
                });
                true
            }
        });
        Self::attach_impl(settings, input, wm, controller, Some(perform))
    }
    fn attach_impl(
        settings: &Rc<HotCornerSettings>,
        input: &Rc<InputManager>,
        wm: &Rc<WindowManager>,
        controller: HotCornerController,
        tree_perform: Option<Rc<dyn Fn(&mut SurfaceHierarchy, Action) -> bool>>,
    ) -> Rc<Self> {
        let c = Rc::new(controller);
        let w = Rc::downgrade(&c);
        settings.set_modifier_source(move || w.upgrade().map_or(0, |c| c.held_modifiers()));
        let sync = {
            let s = Rc::downgrade(settings);
            let c = c.clone();
            move |()| {
                if let Some(s) = s.upgrade() {
                    for k in CORNERS {
                        c.set_binding(k, s.binding(k))
                    }
                }
            }
        };
        sync(());
        let bindings = settings.changed.connect(sync);
        let pointer = {
            let c = c.clone();
            let i = Rc::downgrade(input);
            if let Some(perform) = tree_perform {
                input.observe_pointer_in_tree(move |t, p| {
                    if let Some(i) = i.upgrade() {
                        c.on_pointer_moved_with(
                            p,
                            i.is_pointer_button_held() || i.seat().drag().busy(),
                            |a| perform(t, a),
                        );
                    }
                })
            } else {
                input.pointer_moved.connect(move |p| {
                    if let Some(i) = i.upgrade() {
                        c.on_pointer_moved(p, i.is_pointer_button_held() || i.seat().drag().busy())
                    }
                })
            }
        };
        let r = Rc::new(Self {
            controller: c,
            wm: Rc::downgrade(wm),
            observer: Cell::default(),
            _bindings: bindings,
            _pointer: pointer,
        });
        r.sync_outputs();
        let obs: Rc<dyn WindowManagerObserver> = r.clone();
        r.observer.set(Some(wm.add_observer(&obs)));
        r
    }
    fn sync_outputs(&self) {
        if let Some(w) = self.wm.upgrade() {
            let bounds: Vec<_> = w.output_areas().into_iter().map(|a| a.bounds).collect();
            self.controller.set_outputs(&bounds);
        }
    }
}
impl WindowManagerObserver for HotCornerRuntime {
    fn on_outputs_changed(&self, _: &mut SurfaceHierarchy) {
        self.sync_outputs();
    }
}
impl Drop for HotCornerRuntime {
    fn drop(&mut self) {
        if let (Some(id), Some(wm)) = (self.observer.take(), self.wm.upgrade()) {
            wm.remove_observer(id)
        }
    }
}
