// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of wm/overview/overview_controller.cpp. Store scene nodes weakly and
// use stable Window/Desk identities across synchronous observer re-entry.
use super::overview_layout::spread_layout;
use crate::{
    compositor::sub_surface::SurfaceHierarchy as Tree,
    input::{cursor_shape::CursorShape, event_sink::EventSink, types::Timestamp},
    scene::{
        node::{NodeRef, NodeView},
        overview_node::{
            self as scene, OverviewNode,
            desk_bar::{self as bar, OverviewDeskBarNode},
        },
        window_animation::WindowAnimation,
    },
    wm::{
        activation::ActivationObserver,
        desks::{Desk, DesksCreationRemovalSource, DesksObserver, DesksSwitchSource},
        gestures::wm_gesture_handler::OverviewSwipe,
        mru_window_tracker::can_include_window_in_mru_list,
        stacking::{StackingLayer as Layer, layer_for},
        types::center_pixel,
        window::{Window, WindowHost},
        window_manager::{OutputArea, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF},
    i18n::tr,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::{Rc, Weak},
    time::Duration,
};
const GAP: i32 = 32;
const MARGIN: i32 = 24;
const BAR_PADDING: i32 = 20;
const BAR_SPACING: f64 = 26.;
const LABEL_HEIGHT: f64 = 24.;
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Hidden,
    Entering,
    Shown,
    Exiting,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    None,
    Item,
    Desk,
    DeskClose,
    NewDesk,
    Bar,
    Panel,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    pub index: i32,
    pub bar: i32,
}
impl Default for Hit {
    fn default() -> Self {
        Self {
            kind: Kind::None,
            index: -1,
            bar: -1,
        }
    }
}
#[derive(Clone)]
pub struct Item {
    pub window: Rc<Window>,
    pub bounds: RectF,
}
#[derive(Clone, Copy)]
struct Press {
    hit: Hit,
    point: PointF,
    touch: Option<i32>,
}
#[derive(Clone, Copy)]
struct DeskDrag {
    bar: i32,
    id: u32,
    grab: f64,
    target: i32,
}
#[derive(Default)]
struct Model {
    state: Cell<State>,
    node: RefCell<Option<NodeRef>>,
    bar: RefCell<Option<NodeRef>>,
    walls: RefCell<Vec<NodeRef>>,
    items: RefCell<Vec<Item>>,
    bars: RefCell<Vec<bar::Bar>>,
    layout_outputs: RefCell<Vec<OutputArea>>,
    work_area_relayout_pending: Cell<bool>,
    faded: RefCell<HashSet<u64>>,
    swipe: Cell<Option<u64>>,
    hovered: Cell<i32>,
    selected: Cell<i32>,
    dragged: Cell<i32>,
    offset: Cell<PointF>,
    desk_drag: Cell<Option<DeskDrag>>,
    bar_hover: Cell<Hit>,
    press: Cell<Option<Press>>,
    pointer: Cell<PointF>,
    taken: Cell<bool>,
    overridden: Cell<bool>,
    activating: Cell<bool>,
    touch_point: Cell<PointF>,
    buttons: RefCell<HashSet<u32>>,
    keys: RefCell<HashSet<u32>>,
    touches: RefCell<HashSet<i32>>,
    next: RefCell<Option<Weak<dyn EventSink>>>,
}
pub struct OverviewController {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    s: Model,
}
fn edges(r: RectF, p: PointF) -> bool {
    (r.width() != 0. || r.height() != 0.)
        && p.x >= r.x()
        && p.x <= r.right()
        && p.y >= r.y()
        && p.y <= r.bottom()
}
fn root(mut w: Rc<Window>) -> Rc<Window> {
    while let Some(p) = w.transient_parent() {
        w = p;
    }
    w
}
fn animation(w: &Window) -> Option<NodeRef> {
    w.node()
        .filter(|n| n.with(|v| v.behavior::<WindowAnimation>().is_some()) == Some(true))
}
impl OverviewController {
    pub(crate) fn new(m: &Rc<WindowManager>) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(m),
            s: Default::default(),
        });
        c.reset_indices();
        let a: Rc<dyn ActivationObserver> = c.clone();
        m.activation().add_observer(&a);
        let d: Rc<dyn DesksObserver> = c.clone();
        m.desks().add_observer(&d);
        let o: Rc<dyn WindowManagerObserver> = c.clone();
        m.add_observer(&o);
        c
    }
    fn reset_indices(&self) {
        self.s.hovered.set(-1);
        self.s.selected.set(-1);
        self.s.dragged.set(-1);
    }
    fn n<R>(&self, f: impl FnOnce(&OverviewNode, &NodeView) -> R) -> Option<R> {
        self.s
            .node
            .borrow()
            .clone()?
            .with(|v| v.behavior::<OverviewNode>().map(|n| f(&n, v)))
            .flatten()
    }
    fn b<R>(&self, f: impl FnOnce(&OverviewDeskBarNode, &NodeView) -> R) -> Option<R> {
        self.s
            .bar
            .borrow()
            .clone()?
            .with(|v| v.behavior::<OverviewDeskBarNode>().map(|b| f(&b, v)))
            .flatten()
    }
    pub fn node(&self) -> Option<NodeRef> {
        self.s.node.borrow().clone()
    }
    pub fn desk_bar(&self) -> Option<NodeRef> {
        self.s.bar.borrow().clone()
    }
    pub fn set_nodes(&self, node: Option<NodeRef>, bar: Option<NodeRef>) {
        self.n(|n, _| n.set_finished_callback(None));
        self.s.node.replace(node);
        self.s.bar.replace(bar);
        let weak = self.this.clone();
        self.n(|n, _| {
            n.set_finished_callback(Some(Rc::new(move |target| {
                if let Some(c) = weak.upgrade() {
                    let w = weak.clone();
                    if let Some(m) = c.manager.upgrade() {
                        m.run_later(
                            Duration::ZERO,
                            Box::new(move |t| {
                                if let Some(c) = w.upgrade() {
                                    c.node_finished(t, target)
                                }
                            }),
                        );
                    }
                }
            })))
        });
    }
    pub fn set_wallpaper_nodes(&self, n: Vec<NodeRef>) {
        self.s.walls.replace(n);
    }
    pub fn set_next(&self, v: Option<&Rc<dyn EventSink>>) {
        self.s.next.replace(v.map(Rc::downgrade));
    }
    fn next(&self) -> Option<Rc<dyn EventSink>> {
        self.s.next.borrow().as_ref()?.upgrade()
    }
    pub fn state(&self) -> State {
        self.s.state.get()
    }
    pub fn is_active(&self) -> bool {
        self.state() != State::Hidden
    }
    pub fn captures_input(&self) -> bool {
        matches!(self.state(), State::Entering | State::Shown)
    }
    pub fn items(&self) -> Vec<Item> {
        self.s.items.borrow().clone()
    }
    pub fn bars(&self) -> Vec<bar::Bar> {
        self.s.bars.borrow().clone()
    }
    pub fn hovered(&self) -> i32 {
        self.s.hovered.get()
    }
    pub fn selected(&self) -> i32 {
        self.s.selected.get()
    }
    fn item(&self, i: i32) -> Option<Item> {
        self.s.items.borrow().get(i as usize).cloned()
    }
    pub fn shown_progress(&self, time: f64) -> f64 {
        self.n(|n, _| {
            if n.is_active() {
                n.progress(time).clamp(0., 1.)
            } else {
                0.
            }
        })
        .unwrap_or(0.)
    }
    pub fn advance(&self, time: f64) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let p = self.shown_progress(time);
        let mut faded = HashSet::new();
        for w in m.windows() {
            if p > 0. && matches!(layer_for(Some(&w)), Layer::AlwaysOnTop | Layer::AboveDock) {
                faded.insert(w.id());
                w.set_opacity((1. - p) as f32);
            } else if self.s.faded.borrow().contains(&w.id()) {
                w.set_opacity(1.);
            }
        }
        self.s.faded.replace(faded);
    }
    fn can_close(&self) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.desks().desks().len() > 1 && m.desks().can_remove_desks())
    }
    fn is_overview_window(&self, t: &Tree, m: &WindowManager, w: &Window) -> bool {
        !w.is_shell_window()
            && layer_for(Some(w)) == Layer::Normal
            && can_include_window_in_mru_list(t, w)
            && !w.state().is_minimized()
            && !w.is_hidden()
            && !w.is_drag_preview()
            && animation(w).is_some()
            && !w.bounds().is_empty()
            && (m.desks().belongs_to_active_desk(w) || m.desks().is_visible_on_all_desks(w))
    }
    /// Same effective work-area fallback for both the bar and the items.
    fn layout_outputs(m: &WindowManager) -> Vec<OutputArea> {
        let mut outputs = m.overview_output_areas();
        for output in &mut outputs {
            if output.work_area.is_empty() {
                output.work_area = output.bounds;
            }
        }
        outputs
    }
    fn build_bars(&self, m: &WindowManager) {
        self.build_bars_for_outputs(m, &Self::layout_outputs(m));
    }
    fn build_bars_for_outputs(&self, m: &WindowManager, outputs: &[OutputArea]) {
        let desks = m.desks();
        let all = desks.desks();
        let add = desks.can_create_desks();
        let count = all.len() as f64;
        let mut bars = Vec::new();
        for o in outputs {
            let work = o.work_area;
            // A separate panel can stay visible above the overview. Lay the
            // desk bar out inside its reserved work area, not the output edge.
            let top = work.y();
            let margin = BAR_PADDING as f64 / 2.;
            let mut h = (work.height() as f64 * 0.1).round().clamp(56., 96.);
            let mut w = (h * o.bounds.width() as f64 / o.bounds.height().max(1) as f64).round();
            let mut new = if add { (w / 2.).round() } else { 0. };
            let total = |w: f64, new: f64| {
                count * w + (count - 1.) * BAR_SPACING + if add { BAR_SPACING + new } else { 0. }
            };
            let room = (work.width() - 2 * MARGIN) as f64;
            if total(w, new) > room && total(w, new) > 0. {
                let s = room / total(w, new);
                h = (h * s).floor();
                w = (w * s).floor();
                new = if add { (w / 2.).floor() } else { 0. };
            }
            let mut x = (center_pixel(work).x as f64 + 0.5 - total(w, new) / 2.).round();
            let y = top as f64 + margin;
            let mut b = bar::Bar {
                output: o.bounds,
                bounds: RectF::new(
                    work.x() as f64,
                    top as f64,
                    work.width() as f64,
                    margin + h + LABEL_HEIGHT + BAR_PADDING as f64 / 2.,
                ),
                ..Default::default()
            };
            for (i, d) in all.iter().enumerate() {
                let mut name = d.name();
                if name.is_empty() {
                    name = tr("Desk {number}").replace("{number}", &(i + 1).to_string());
                }
                b.desks.push(bar::Desk {
                    bounds: RectF::new(x, y, w, h),
                    name,
                    id: d.id(),
                    active: d.id() == desks.chosen_desk().id(),
                    ..Default::default()
                });
                x += w + BAR_SPACING;
            }
            if add {
                b.new_desk = RectF::new(x, y, new, h);
            }
            bars.push(b);
        }
        self.s.bars.replace(bars);
        self.arrange_dragged_desk();
    }
    fn arrange_dragged_desk(&self) {
        let Some(mut d) = self.s.desk_drag.get() else {
            return;
        };
        let mut bs = self.s.bars.borrow_mut();
        let Some(b) = bs.get_mut(d.bar as usize) else {
            self.s.desk_drag.set(None);
            return;
        };
        let Some(from) = b.desks.iter().position(|desk| desk.id == d.id) else {
            self.s.desk_drag.set(None);
            return;
        };
        let slots: Vec<_> = b.desks.iter().map(|d| d.bounds).collect();
        let x = (self.s.pointer.get().x - d.grab)
            .clamp(slots[0].x(), slots.last().unwrap().x())
            .round();
        let center = x + slots[from].width() / 2.;
        let mut target = 0;
        for i in 1..slots.len() {
            if (slots[i].center().x - center).abs() < (slots[target].center().x - center).abs() {
                target = i;
            }
        }
        let moved = b.desks.remove(from);
        b.desks.insert(target, moved);
        for (i, d) in b.desks.iter_mut().enumerate() {
            d.bounds = slots[i];
            if i == target {
                d.bounds = RectF::new(x, d.bounds.y(), d.bounds.width(), d.bounds.height());
                d.dragged = true;
            }
        }
        d.target = target as i32;
        self.s.desk_drag.set(Some(d));
    }
    fn desk_id(&self, h: Hit) -> Option<u32> {
        self.s
            .bars
            .borrow()
            .get(h.bar as usize)?
            .desks
            .get(h.index as usize)
            .map(|d| d.id)
    }
    fn rebuild(&self, t: &Tree, animate: bool, keep: bool) {
        if self.node().is_none() {
            return;
        }
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let old = self.items();
        let identity = |i: i32| old.get(i as usize).map(|w| w.window.id());
        let hovered = identity(self.hovered());
        let selected = identity(self.selected());
        let dragged = identity(self.s.dragged.get());
        let press = self.s.press.get();
        let pw = press
            .filter(|p| p.hit.kind == Kind::Item)
            .and_then(|p| identity(p.hit.index));
        let pd = press
            .filter(|p| matches!(p.hit.kind, Kind::Desk | Kind::DeskClose))
            .and_then(|p| self.desk_id(p.hit));
        let roots: Vec<_> = m
            .windows()
            .into_iter()
            .filter(|w| self.is_overview_window(t, &m, w))
            .collect();
        let outputs = Self::layout_outputs(&m);
        self.build_bars_for_outputs(&m, &outputs);
        if let (Some(pd), Some(mut p)) = (pd, press) {
            let ix = self
                .s
                .bars
                .borrow()
                .get(p.hit.bar as usize)
                .and_then(|b| b.desks.iter().position(|d| d.id == pd));
            self.s.press.set(ix.map(|i| {
                p.hit.index = i as i32;
                p
            }));
        }
        let mut places = HashMap::new();
        for (i, o) in outputs.iter().enumerate() {
            let on: Vec<_> = roots
                .iter()
                .filter(|w| {
                    let c = center_pixel(w.bounds());
                    o.bounds.contains(c)
                        || (!outputs.iter().any(|o| o.bounds.contains(c))
                            && m.output_bounds_for_window(Some(w)) == o.bounds)
                })
                .collect();
            let work = o.work_area;
            let top = self
                .s
                .bars
                .borrow()
                .get(i)
                .map_or(work.y(), |b| b.bounds.bottom().ceil() as i32);
            let area = Rect::from_edges(
                work.x() + MARGIN,
                top + MARGIN / 2,
                work.right() - MARGIN,
                work.bottom() - MARGIN,
            );
            let rects: Vec<_> = on.iter().map(|w| w.bounds()).collect();
            for (w, r) in on
                .into_iter()
                .zip(spread_layout(&rects, area, GAP, o.scale))
            {
                let r = if keep {
                    old.iter()
                        .find(|it| it.window.id() == w.id())
                        .map_or(r, |it| it.bounds)
                } else {
                    r
                };
                places.insert(w.id(), r);
            }
        }
        let items: Vec<_> = roots
            .into_iter()
            .filter_map(|w| {
                Some(Item {
                    bounds: *places.get(&w.id())?,
                    window: w,
                })
            })
            .collect();
        let ix = |id: Option<u64>| {
            items
                .iter()
                .position(|it| Some(it.window.id()) == id)
                .map_or(-1, |n| n as i32)
        };
        self.s.hovered.set(ix(hovered));
        self.s.selected.set(ix(selected));
        self.s.dragged.set(ix(dragged));
        if let (Some(id), Some(mut p)) = (pw, press) {
            p.hit.index = ix(Some(id));
            self.s.press.set((p.hit.index >= 0).then_some(p));
        }
        self.s.items.replace(items);
        // Publish the exact geometry used by both bar and item layout
        // before node-change callbacks can request another source update.
        self.s.layout_outputs.replace(outputs);
        self.update_nodes(t, animate);
    }
    fn update_nodes(&self, t: &Tree, animate: bool) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let windows = m.windows();
        let walls: Vec<_> = self
            .s
            .walls
            .borrow()
            .iter()
            .filter(|n| n.with(|v| v.is_visible()) == Some(true))
            .cloned()
            .collect();
        let desks: Vec<_> = windows
            .iter()
            .filter(|w| layer_for(Some(w)) == Layer::Desktop && w.is_visible())
            .filter_map(|w| w.node())
            .collect();
        let items = self.items();
        let view = items
            .iter()
            .map(|it| {
                let mut group = animation(&it.window).into_iter().collect::<Vec<_>>();
                group.extend(
                    windows
                        .iter()
                        .filter(|w| {
                            w.id() != it.window.id()
                                && w.is_visible()
                                && root((*w).clone()).id() == it.window.id()
                        })
                        .filter_map(|w| animation(w)),
                );
                scene::Item {
                    windows: group,
                    to: it.bounds,
                    title: it.window.title(),
                }
            })
            .collect();
        let raised = items
            .iter()
            .position(|it| Some(it.window.id()) == self.s.swipe.get())
            .map_or(-1, |i| i as i32);
        self.n(|n, v| {
            n.set_backdrop(v, walls.clone());
            n.set_fading_backdrop(v, desks.clone());
            n.set_items(v, view, animate);
            n.set_raised(v, raised);
            if self.s.dragged.get() >= 0 {
                n.set_dragged(
                    v,
                    self.s.dragged.get(),
                    self.dragged_bounds(self.s.pointer.get()),
                );
            }
        });
        self.b(|b, v| {
            let mut contents: Vec<_> = m
                .desks()
                .desks()
                .into_iter()
                .map(|d| bar::DeskContent {
                    id: d.id(),
                    ..Default::default()
                })
                .collect();
            for w in windows {
                if w.is_shell_window()
                    || layer_for(Some(&w)) != Layer::Normal
                    || w.state().is_minimized()
                    || w.is_hidden()
                    || !w.target_visibility()
                {
                    continue;
                }
                let Some(n) = animation(&w) else { continue };
                let desk = m.desks().desk_of(&root(w));
                for c in &mut contents {
                    if desk.as_ref().is_none_or(|d| d.id() == c.id) {
                        c.windows.push(n.clone());
                    }
                }
            }
            b.set_content(v, walls.into_iter().chain(desks).collect(), contents);
        });
        self.update_chrome(t);
    }
    fn update_chrome(&self, t: &Tree) {
        let count = self.s.items.borrow().len() as i32;
        if self.hovered() >= count {
            self.s.hovered.set(-1);
        }
        if self.selected() >= count {
            self.s.selected.set(-1);
        }
        self.n(|n, v| {
            n.set_chrome(
                v,
                scene::Chrome {
                    hovered: self.hovered(),
                    selected: self.selected(),
                },
            )
        });
        if self.desk_bar().is_none() {
            return;
        }
        let drag = self.s.dragged.get() >= 0;
        let target = if drag {
            self.hit_test(t, self.s.pointer.get())
        } else {
            self.s.bar_hover.get()
        };
        let closable = !drag && self.can_close();
        let press = self.s.press.get();
        let on = press
            .filter(|p| {
                !drag
                    && self.s.desk_drag.get().is_none()
                    && matches!(p.hit.kind, Kind::Desk | Kind::DeskClose)
            })
            .map(|p| {
                self.hit_test(
                    t,
                    if p.touch.is_some() {
                        self.s.touch_point.get()
                    } else {
                        self.s.pointer.get()
                    },
                )
            });
        let mut bs = self.s.bars.borrow_mut();
        for (i, b) in bs.iter_mut().enumerate() {
            for (j, d) in b.desks.iter_mut().enumerate() {
                let over = matches!(target.kind, Kind::Desk | Kind::DeskClose)
                    && target.bar == i as i32
                    && target.index == j as i32;
                let still = on.is_some_and(|h| {
                    Some(h) == press.map(|p| p.hit) && h.bar == i as i32 && h.index == j as i32
                });
                d.highlighted = over && drag;
                d.pressed = still && on.is_some_and(|h| h.kind == Kind::Desk);
                d.close_shown = over && closable;
                d.close_hovered = d.close_shown && target.kind == Kind::DeskClose;
                d.close_pressed =
                    d.close_shown && still && on.is_some_and(|h| h.kind == Kind::DeskClose);
            }
            b.new_desk_highlighted = target.kind == Kind::NewDesk && target.bar == i as i32;
        }
        self.b(|b, v| b.set_bars(v, bs.clone()));
    }
    fn take_pointer(&self, t: &mut Tree) {
        if self.s.taken.replace(true) {
            return;
        }
        if let Some(seat) = self.manager.upgrade().and_then(|m| m.seat()) {
            seat.clear_pointer_focus(t);
            seat.set_compositor_cursor_shape(CursorShape::Default);
        }
    }
    fn accepts(&self) -> bool {
        self.n(|n, _| {
            self.state() == State::Shown || (self.state() == State::Entering && !n.is_tracking())
        })
        .unwrap_or(false)
    }
    fn land(&self, t: &mut Tree) {
        if let Some(a) = self.manager.upgrade().and_then(|m| m.desks().animation()) {
            a.finish_now(t);
        }
        self.n(|n, v| n.set_content_hidden(v, false));
    }
    fn begin(&self, t: &mut Tree, m: &WindowManager) {
        m.show_desktop().exit_immediately(t);
        self.reset_indices();
        self.s.bar_hover.set(Default::default());
        self.s.press.set(None);
        self.s.desk_drag.set(None);
        self.n(|_, v| v.set_geometry(m.output_bounds()));
        self.b(|_, v| v.set_geometry(m.output_bounds()));
        self.rebuild(t, false, false);
        self.n(|n, v| n.jump_to(v, 0.));
        self.b(|b, v| b.invalidate_previews(v));
        self.take_pointer(t);
        if let Some(seat) = m.seat() {
            seat.set_cursor_override(Some(CursorShape::Default));
            self.s.overridden.set(true);
        }
    }
    fn finish(&self, t: &mut Tree) {
        self.s.state.set(State::Hidden);
        self.s.items.borrow_mut().clear();
        self.s.bars.borrow_mut().clear();
        self.reset_indices();
        self.s.swipe.set(None);
        self.s.press.set(None);
        self.s.desk_drag.set(None);
        self.s.buttons.borrow_mut().clear();
        self.s.keys.borrow_mut().clear();
        self.s.touches.borrow_mut().clear();
        if self.s.overridden.replace(false) {
            if let Some(s) = self.manager.upgrade().and_then(|m| m.seat()) {
                s.set_cursor_override(None);
            }
        }
        self.n(|n, v| {
            n.jump_to(v, 0.);
            n.set_content_hidden(v, false);
            n.set_items(v, vec![], false);
            n.set_backdrop(v, vec![]);
            n.set_fading_backdrop(v, vec![]);
        });
        self.b(|b, v| {
            b.set_bars(v, vec![]);
            b.set_content(v, vec![], vec![]);
        });
        self.s.taken.set(false);
        if let Some(m) = self.manager.upgrade() {
            m.overview_pointer_targets_changed(t);
        }
    }
    fn node_finished(&self, t: &mut Tree, target: f64) {
        if self.n(|n, _| n.is_settled() && n.target() == target) != Some(true) {
            return;
        }
        if target >= 1. && self.state() == State::Entering {
            self.s.state.set(State::Shown);
            self.set_hover(t, self.hit_test(t, self.s.pointer.get()));
        } else if target <= 0. && self.state() == State::Exiting {
            self.finish(t);
        }
    }
    pub fn toggle(&self, t: &mut Tree) {
        if self.captures_input() {
            self.exit(t, None);
        } else {
            self.enter(t);
        }
    }
    pub fn enter(&self, t: &mut Tree) -> bool {
        let Some(m) = self.manager.upgrade() else {
            return false;
        };
        if self.node().is_none() || !m.allows_activation() {
            return false;
        }
        if self.captures_input() {
            return true;
        }
        if m.event_handler().dragged_window().is_some() {
            return false;
        }
        m.dismiss_popup_grabs(t);
        self.land(t);
        if self.state() == State::Hidden {
            self.begin(t, &m);
        }
        self.take_pointer(t);
        self.s.state.set(State::Entering);
        self.n(|n, v| n.animate_to(v, 1.));
        true
    }
    fn activate_exit(&self, t: &mut Tree, w: Option<&Window>) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let Some(w) = w.filter(|w| m.has_window(w)) else {
            return;
        };
        self.s.activating.set(true);
        if w.is_hidden() {
            m.unhide_application(t, Some(w));
        }
        if m.has_window(w) {
            m.activation().activate(t, Some(w));
        }
        self.s.activating.set(false);
        self.rebuild(t, true, true);
    }
    pub fn exit(&self, t: &mut Tree, w: Option<&Window>) {
        if self.state() == State::Hidden || (self.state() == State::Exiting && w.is_none()) {
            return;
        }
        self.land(t);
        self.leave(t, w);
    }
    fn leave(&self, t: &mut Tree, w: Option<&Window>) {
        self.cancel_press(t);
        self.s.swipe.set(None);
        self.activate_exit(t, w);
        self.s.hovered.set(-1);
        self.s.selected.set(-1);
        self.s.bar_hover.set(Default::default());
        self.update_chrome(t);
        self.s.state.set(State::Exiting);
        self.n(|n, v| n.animate_to(v, 0.));
        self.s.taken.set(false);
    }
    pub fn exit_immediately(&self, t: &mut Tree) {
        if self.is_active() {
            self.finish(t);
        }
    }
    pub fn hit_test(&self, t: &Tree, p: PointF) -> Hit {
        let mut h = Hit::default();
        if !self.is_active() {
            return h;
        }
        let Some(m) = self.manager.upgrade() else {
            return h;
        };
        let above = |w: &Window| {
            let l = layer_for(Some(w));
            l > Layer::AlwaysOnTop && l != Layer::AboveDock
        };
        if m.window_at(t, p).0.is_some_and(|w| above(&w))
            || m.frame_at(t, p).is_some_and(|(w, _)| above(&w))
        {
            h.kind = Kind::Panel;
            return h;
        }
        let moving = self.state() != State::Shown && self.node().is_some();
        let prog = if moving {
            self.n(|n, _| n.progress(n.clock_time()).clamp(0., 1.))
                .unwrap_or(1.)
        } else {
            1.
        };
        for (i, b) in self.s.bars.borrow().iter().enumerate() {
            let bp = PointF::new(p.x, p.y - OverviewDeskBarNode::slide_offset(b, prog));
            if !edges(b.bounds, bp) {
                continue;
            }
            h.bar = i as i32;
            let closer = self.s.dragged.get() < 0 && self.can_close();
            for (j, d) in b.desks.iter().enumerate() {
                let close = closer
                    && d.close_shown
                    && edges(OverviewDeskBarNode::close_button_rect(d.bounds), bp);
                if close || edges(d.bounds, bp) {
                    h.kind = if close { Kind::DeskClose } else { Kind::Desk };
                    h.index = j as i32;
                    return h;
                }
            }
            h.kind = if edges(b.new_desk, bp) {
                Kind::NewDesk
            } else {
                Kind::Bar
            };
            return h;
        }
        for (i, it) in self.s.items.borrow().iter().enumerate().rev() {
            if self.s.dragged.get() == i as i32 {
                continue;
            }
            let r = if moving {
                self.n(|n, _| n.presented_rect(i, prog, n.clock_time()))
                    .unwrap_or(it.bounds)
            } else {
                it.bounds
            };
            if edges(r, p) {
                h.kind = Kind::Item;
                h.index = i as i32;
                return h;
            }
        }
        h
    }
    fn set_hover(&self, t: &Tree, h: Hit) {
        self.s
            .hovered
            .set(if h.kind == Kind::Item && self.state() == State::Shown {
                h.index
            } else {
                -1
            });
        self.s.bar_hover.set(
            if matches!(h.kind, Kind::Desk | Kind::DeskClose | Kind::NewDesk) {
                h
            } else {
                Default::default()
            },
        );
        if self.hovered() >= 0 {
            self.s.selected.set(-1);
        }
        self.update_chrome(t);
    }
    fn press(&self, t: &Tree, h: Hit, p: PointF, touch: Option<i32>) {
        self.s.press.set(Some(Press {
            hit: h,
            point: p,
            touch,
        }));
        self.update_chrome(t);
    }
    fn cancel_press(&self, t: &Tree) {
        self.s.press.set(None);
        if self.s.desk_drag.take().is_some() {
            if let Some(m) = self.manager.upgrade() {
                self.build_bars(&m);
            }
        }
        if self.s.dragged.replace(-1) < 0 {
            self.update_chrome(t);
        } else {
            self.rebuild(t, true, false);
        }
    }
    fn move_to(&self, t: &Tree, p: PointF) {
        self.s.pointer.set(p);
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        if let Some(press) = self.s.press.get() {
            let far = (p.x - press.point.x).hypot(p.y - press.point.y) >= 8.;
            if self.s.dragged.get() < 0
                && press.hit.kind == Kind::Item
                && self.state() == State::Shown
                && far
            {
                if let Some(it) = self.item(press.hit.index) {
                    if m.desks().is_visible_on_all_desks(&it.window) {
                        self.cancel_press(t);
                    } else {
                        self.s.dragged.set(press.hit.index);
                        let r = it.bounds;
                        self.s.offset.set(PointF::new(
                            (press.point.x - r.x()).clamp(0., r.width()),
                            (press.point.y - r.y()).clamp(0., r.height()),
                        ));
                        self.s.hovered.set(-1);
                    }
                }
            }
            if self.s.dragged.get() < 0
                && self.s.desk_drag.get().is_none()
                && press.hit.kind == Kind::Desk
                && self.state() == State::Shown
                && m.desks().desks().len() > 1
                && far
            {
                if let Some(d) = self
                    .s
                    .bars
                    .borrow()
                    .get(press.hit.bar as usize)
                    .and_then(|b| b.desks.get(press.hit.index as usize))
                {
                    self.s.desk_drag.set(Some(DeskDrag {
                        bar: press.hit.bar,
                        id: d.id,
                        grab: press.point.x - d.bounds.x(),
                        target: press.hit.index,
                    }));
                    self.s.bar_hover.set(Default::default());
                }
            }
        }
        if self.s.desk_drag.get().is_some() {
            self.build_bars(&m);
            self.update_chrome(t);
            return;
        }
        if self.s.dragged.get() < 0 {
            self.set_hover(t, self.hit_test(t, p));
            return;
        }
        self.n(|n, v| n.set_dragged(v, self.s.dragged.get(), self.dragged_bounds(p)));
        self.update_chrome(t);
    }
    fn dragged_bounds(&self, p: PointF) -> RectF {
        let Some(it) = self.item(self.s.dragged.get()) else {
            return Default::default();
        };
        let full = it.bounds.size();
        let off = self.s.offset.get();
        let (mut w, mut h) = (full.width, full.height);
        for b in self.s.bars.borrow().iter() {
            if !b.output.contains(p.to_point()) || full.is_empty() {
                continue;
            }
            let bh = b.bounds.height();
            let reach = it.bounds.y() + off.y - b.bounds.bottom();
            let dist = (p.y - b.bounds.bottom()).max(0.);
            if dist >= reach && reach > 0. {
                break;
            }
            let f = bh / b.output.height().max(1) as f64;
            let r = it.window.bounds();
            let (mut x, mut y) = (r.width() as f64 * f, r.height() as f64 * f);
            let shorter = x.min(y);
            if shorter > 0. && shorter < bh * 0.5 {
                let s = bh * 0.5 / shorter;
                x *= s;
                y *= s;
            }
            if x > full.width {
                x = w;
                y = h;
            }
            let a = if reach > 0. { 1. - dist / reach } else { 1. };
            w += (x - w) * a;
            h += (y - h) * a;
            break;
        }
        RectF::new(
            p.x - off.x / full.width * w,
            p.y - off.y / full.height * h,
            w,
            h,
        )
    }
    fn release(&self, t: &mut Tree, p: PointF) {
        let Some(press) = self.s.press.take() else {
            return;
        };
        self.update_chrome(t);
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let ds = m.desks();
        if let Some(d) = self.s.desk_drag.take() {
            if let Some(desk) = ds.desk_by_id(d.id) {
                let from = ds.desk_index(&desk);
                if from >= 0 && d.target >= 0 {
                    ds.reorder_desk(from, d.target);
                }
            }
            self.build_bars(&m);
            self.update_chrome(t);
            return;
        }
        if self.s.dragged.get() >= 0 {
            let w = self.item(self.s.dragged.get());
            let h = self.hit_test(t, p);
            self.s.dragged.set(-1);
            let d = match h.kind {
                Kind::Desk | Kind::DeskClose => self.desk_id(h).and_then(|id| ds.desk_by_id(id)),
                Kind::NewDesk if ds.can_create_desks() => {
                    ds.new_desk(DesksCreationRemovalSource::Button, "")
                }
                _ => None,
            };
            if !w.zip(d).is_some_and(|(it, d)| {
                d.id() != ds.active_desk().id()
                    && ds.move_window_from_active_desk_to(t, &it.window, &d)
            }) {
                self.rebuild(t, true, false);
            }
            self.set_hover(t, self.hit_test(t, p));
            return;
        }
        let h = press.hit;
        if h.kind != Kind::Item && self.hit_test(t, p) != h {
            return;
        }
        match h.kind {
            Kind::Item => self.activate_item(t, h.index),
            Kind::Desk => {
                if let Some(d) = self.desk_id(h).and_then(|id| ds.desk_by_id(id)) {
                    if d.id() == ds.active_desk().id() {
                        self.exit(t, None);
                    } else {
                        ds.activate_desk(t, &d, DesksSwitchSource::MiniViewButton);
                        if ds.animation().is_none() {
                            self.exit(t, None);
                        } else {
                            self.n(|n, v| n.set_content_hidden(v, true));
                            self.leave(t, None);
                        }
                    }
                }
            }
            Kind::DeskClose => {
                if self.can_close() {
                    if let Some(d) = self.desk_id(h).and_then(|id| ds.desk_by_id(id)) {
                        ds.remove_desk(t, &d, DesksCreationRemovalSource::Button);
                    }
                }
                self.set_hover(t, self.hit_test(t, p));
            }
            Kind::NewDesk => {
                if ds.can_create_desks() {
                    ds.new_desk(DesksCreationRemovalSource::Button, "");
                }
            }
            Kind::Panel => (),
            _ => self.exit(t, None),
        }
    }
    fn activate_item(&self, t: &mut Tree, i: i32) {
        if let Some(it) = self.item(i) {
            self.exit(t, Some(&it.window));
        }
    }
    fn move_selection(&self, t: &Tree, dx: f64, dy: f64) {
        let items = self.items();
        if items.is_empty() {
            return;
        }
        let from = if self.selected() >= 0 {
            self.selected()
        } else {
            self.hovered()
        };
        if from < 0 {
            let id = self
                .manager
                .upgrade()
                .and_then(|m| m.activation().active_window())
                .map(|w| w.id());
            self.s.selected.set(
                items
                    .iter()
                    .position(|i| Some(i.window.id()) == id)
                    .unwrap_or(items.len() - 1) as i32,
            );
            self.s.hovered.set(-1);
            self.update_chrome(t);
            return;
        }
        let c = items[from as usize].bounds.center();
        let mut best = None;
        for (i, it) in items.iter().enumerate() {
            if i as i32 == from {
                continue;
            }
            let d = it.bounds.center() - c;
            let along = d.x * dx + d.y * dy;
            if along <= 1. {
                continue;
            }
            let score = along + 2. * (d.x * dy - d.y * dx).abs();
            if best.is_none_or(|(_, s)| score < s) {
                best = Some((i, score));
            }
        }
        if let Some((i, _)) = best {
            self.s.selected.set(i as i32);
            self.s.hovered.set(-1);
            self.update_chrome(t);
        }
    }
}
impl OverviewSwipe for OverviewController {
    fn is_transitioning(&self) -> bool {
        matches!(self.state(), State::Entering | State::Exiting)
    }
    fn complete_transition(&self, t: &mut Tree) {
        if self.n(|n, _| n.is_tracking()) != Some(false) {
            return;
        }
        match self.state() {
            State::Entering => {
                self.n(|n, v| n.jump_to(v, 1.));
                self.s.state.set(State::Shown);
                self.set_hover(t, self.hit_test(t, self.s.pointer.get()));
            }
            State::Exiting => self.finish(t),
            _ => (),
        }
    }
    fn start_swipe(&self, t: &mut Tree, upward: bool) -> bool {
        let Some(m) = self.manager.upgrade() else {
            return false;
        };
        if self.node().is_none()
            || !m.allows_activation()
            || (self.state() == State::Hidden && !upward)
        {
            return false;
        }
        m.dismiss_popup_grabs(t);
        self.land(t);
        if self.state() == State::Hidden {
            self.begin(t, &m);
        }
        self.cancel_press(t);
        let target = if self.hovered() >= 0 {
            self.hovered()
        } else {
            self.selected()
        };
        let id = if !upward && self.state() == State::Shown {
            self.item(target).map(|i| i.window.id())
        } else {
            None
        };
        self.s.swipe.set(id);
        self.n(|n, v| n.set_raised(v, if id.is_some() { target } else { -1 }));
        self.s.hovered.set(-1);
        self.s.selected.set(-1);
        self.update_chrome(t);
        self.take_pointer(t);
        self.s.state.set(State::Entering);
        self.n(|n, v| n.start_tracking(v));
        true
    }
    fn update_swipe(&self, _: &mut Tree, delta: f64, time: f64) {
        self.n(|n, v| {
            if n.is_tracking() {
                n.update_tracking(v, delta, time);
            }
        });
    }
    fn end_swipe(&self, t: &mut Tree, time: f64) {
        let Some(target) = self
            .n(|n, v| n.is_tracking().then(|| n.end_tracking(v, time)))
            .flatten()
        else {
            return;
        };
        let w = self
            .s
            .swipe
            .take()
            .and_then(|id| self.manager.upgrade()?.window_by_id(id));
        if target >= 1. {
            self.s.state.set(State::Entering);
            self.n(|n, v| n.set_raised(v, -1));
        } else {
            self.s.state.set(State::Exiting);
            self.activate_exit(t, w.as_deref());
            self.s.taken.set(false);
        }
    }
}
impl ActivationObserver for OverviewController {
    fn on_window_activated(&self, t: &mut Tree, gained: Option<&Window>, lost: Option<&Window>) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        if self.state() != State::Hidden
            && !self.s.activating.get()
            && gained.is_some()
            && !lost.is_some_and(|w| !m.has_window(w))
            && !m.desks().are_desks_being_modified()
        {
            self.exit(t, None);
        }
    }
}
impl WindowManagerObserver for OverviewController {
    fn on_window_added(&self, t: &mut Tree, _: &Window) {
        if self.is_active() {
            self.rebuild(t, true, false);
        }
    }
    fn on_window_removed(&self, t: &mut Tree, w: &Window) {
        self.s.faded.borrow_mut().remove(&w.id());
        if !self.is_active() {
            return;
        }
        if self.s.swipe.get() == Some(w.id()) {
            self.s.swipe.set(None);
        }
        self.rebuild(t, true, false);
    }
    fn on_outputs_changed(&self, t: &mut Tree) {
        if !self.is_active() || self.node().is_none() {
            return;
        }
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let outputs = Self::layout_outputs(&m);
        let previous = self.s.layout_outputs.borrow();
        let same_topology = previous.len() == outputs.len()
            && previous.iter().zip(&outputs).all(|(a, b)| {
                a.bounds == b.bounds
                    && a.name == b.name
                    && a.scale == b.scale
                    && a.primary == b.primary
            });
        drop(previous);
        if same_topology {
            // Display publication can repeat a work-area change already
            // observed through the exclusive-zone path. This is not a
            // removed/replaced output and must not cancel a live gesture.
            self.queue_work_area_relayout(&m);
            return;
        }
        self.s.press.set(None);
        self.s.dragged.set(-1);
        self.s.desk_drag.set(None);
        self.n(|_, v| v.set_geometry(m.output_bounds()));
        self.b(|_, v| v.set_geometry(m.output_bounds()));
        self.rebuild(t, false, false);
        self.b(|b, v| b.invalidate_previews(v));
        m.overview_pointer_targets_changed(t);
    }
    fn on_exclusive_zones_changed(&self, _: &mut Tree) {
        if self.is_active()
            && self.node().is_some()
            && let Some(m) = self.manager.upgrade()
        {
            self.queue_work_area_relayout(&m);
        }
    }
}
impl OverviewController {
    fn queue_work_area_relayout(&self, m: &WindowManager) {
        if *self.s.layout_outputs.borrow() == Self::layout_outputs(m)
            || self.s.work_area_relayout_pending.replace(true)
        {
            return;
        }
        let weak = self.this.clone();
        // Layer configuration may publish another eligible reservation
        // from a synchronous observer. Relayout once, after that existing
        // hierarchy transaction finishes, against the actual final area.
        m.surface_dispatcher().mutate_when_idle(move |t| {
            let Some(c) = weak.upgrade() else {
                return;
            };
            c.s.work_area_relayout_pending.set(false);
            if !c.is_active() || c.node().is_none() {
                return;
            }
            let Some(m) = c.manager.upgrade() else {
                return;
            };
            if *c.s.layout_outputs.borrow() == Self::layout_outputs(&m) {
                return;
            }
            // Reuse stable Window/Desk identities and existing geometry;
            // only a true topology change cancels an established drag.
            c.rebuild(t, false, false);
            m.overview_pointer_targets_changed(t);
        });
    }
    fn desk_changed(&self, bars_only: bool, animate: bool) {
        if !self.is_active() {
            return;
        }
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let w = self.this.clone();
        m.surface_dispatcher().mutate_when_idle(move |t| {
            if let Some(c) = w.upgrade().filter(|c| c.is_active()) {
                if bars_only {
                    if let Some(m) = c.manager.upgrade() {
                        c.build_bars(&m);
                        c.update_chrome(t);
                    }
                } else {
                    c.rebuild(t, animate, false);
                }
            }
        });
    }
    pub fn retranslate(&self) {
        self.desk_changed(true, false);
    }
}
impl DesksObserver for OverviewController {
    fn on_desk_added(&self, _: &Desk) {
        self.desk_changed(false, true);
    }
    fn on_desk_removed(&self, _: &Desk) {
        self.desk_changed(false, true);
    }
    fn on_desk_reordered(&self, _: i32, _: i32) {
        self.desk_changed(false, true);
    }
    fn on_desk_activation_changed(&self, _: &Desk, _: &Desk) {
        self.desk_changed(false, false);
    }
    fn on_desk_name_changed(&self, _: &Desk) {
        self.desk_changed(true, false);
    }
    fn on_chosen_desk_changed(&self) {
        self.desk_changed(true, false);
    }
    fn on_window_desk_changed(&self, _: &Window) {
        self.desk_changed(false, true);
    }
}
impl EventSink for OverviewController {
    fn pointer_motion_in_tree(&self, t: &mut Tree, ts: Timestamp, p: PointF) -> bool {
        self.s.pointer.set(p);
        if !self.captures_input() {
            return self
                .next()
                .is_some_and(|n| n.pointer_motion_in_tree(t, ts, p));
        }
        let h = self.hit_test(t, p);
        if h.kind == Kind::Panel && self.s.press.get().is_none() {
            if self.s.taken.replace(false) {
                self.set_hover(t, Hit::default());
            }
            return self
                .next()
                .is_some_and(|n| n.pointer_motion_in_tree(t, ts, p));
        }
        if let Some(m) = self.manager.upgrade() {
            m.overview_pointer_moved(t, p);
        }
        self.take_pointer(t);
        if self.s.press.get().is_none_or(|p| p.touch.is_none()) {
            self.move_to(t, p);
        }
        true
    }
    fn pointer_button_in_tree(
        &self,
        t: &mut Tree,
        ts: Timestamp,
        p: PointF,
        code: u32,
        down: bool,
    ) -> bool {
        if !down {
            if !self.s.buttons.borrow_mut().remove(&code) {
                return self
                    .next()
                    .is_some_and(|n| n.pointer_button_in_tree(t, ts, p, code, down));
            }
            if code == 272 && self.s.press.get().is_some_and(|p| p.touch.is_none()) {
                self.release(t, p);
            }
            return true;
        }
        if !self.captures_input() {
            return self
                .next()
                .is_some_and(|n| n.pointer_button_in_tree(t, ts, p, code, down));
        }
        let h = self.hit_test(t, p);
        if h.kind == Kind::Panel && self.s.press.get().is_none() {
            return self
                .next()
                .is_some_and(|n| n.pointer_button_in_tree(t, ts, p, code, down));
        }
        self.s.buttons.borrow_mut().insert(code);
        self.take_pointer(t);
        if code == 272 && self.s.press.get().is_none() && self.accepts() {
            self.press(t, h, p, None);
        }
        true
    }
    fn pointer_axis_in_tree(
        &self,
        t: &mut Tree,
        ts: Timestamp,
        p: PointF,
        off: PointF,
        discrete: bool,
    ) -> bool {
        if !self.captures_input() || self.hit_test(t, p).kind == Kind::Panel {
            return self
                .next()
                .is_some_and(|n| n.pointer_axis_in_tree(t, ts, p, off, discrete));
        }
        true
    }
    fn pointer_axis_stop_in_tree(&self, t: &mut Tree, ts: Timestamp, p: PointF) -> bool {
        if !self.captures_input() || self.hit_test(t, p).kind == Kind::Panel {
            return self
                .next()
                .is_some_and(|n| n.pointer_axis_stop_in_tree(t, ts, p));
        }
        true
    }
    fn key_in_tree(&self, t: &mut Tree, ts: Timestamp, code: u32, down: bool) -> bool {
        if !down {
            return self.s.keys.borrow_mut().remove(&code)
                || self
                    .next()
                    .is_some_and(|n| n.key_in_tree(t, ts, code, false));
        }
        if !self.captures_input() {
            return self
                .next()
                .is_some_and(|n| n.key_in_tree(t, ts, code, true));
        }
        self.s.keys.borrow_mut().insert(code);
        match code {
            1 => self.exit(t, None),
            28 | 96 | 57 if self.accepts() => self.activate_item(
                t,
                if self.selected() >= 0 {
                    self.selected()
                } else {
                    self.hovered()
                },
            ),
            105 => self.move_selection(t, -1., 0.),
            106 => self.move_selection(t, 1., 0.),
            103 => self.move_selection(t, 0., -1.),
            108 => self.move_selection(t, 0., 1.),
            _ => (),
        }
        true
    }
    fn secure_key_in_tree(&self, t: &mut Tree, ts: Timestamp, code: u32, down: bool) -> bool {
        self.next()
            .is_some_and(|n| n.secure_key_in_tree(t, ts, code, down))
    }
    fn touch_down_in_tree(&self, t: &mut Tree, ts: Timestamp, id: i32, p: PointF) -> bool {
        let h = self.hit_test(t, p);
        if !self.captures_input() || h.kind == Kind::Panel {
            return self
                .next()
                .is_some_and(|n| n.touch_down_in_tree(t, ts, id, p));
        }
        self.s.touches.borrow_mut().insert(id);
        if self.s.press.get().is_none() && self.accepts() {
            self.s.touch_point.set(p);
            self.press(t, h, p, Some(id));
        }
        true
    }
    fn touch_motion_in_tree(&self, t: &mut Tree, ts: Timestamp, id: i32, p: PointF) -> bool {
        if !self.s.touches.borrow().contains(&id) {
            return self
                .next()
                .is_some_and(|n| n.touch_motion_in_tree(t, ts, id, p));
        }
        if self.s.press.get().is_some_and(|p| p.touch == Some(id)) {
            self.s.touch_point.set(p);
            self.move_to(t, p);
        }
        true
    }
    fn touch_up_in_tree(&self, t: &mut Tree, ts: Timestamp, id: i32) -> bool {
        if !self.s.touches.borrow_mut().remove(&id) {
            return self.next().is_some_and(|n| n.touch_up_in_tree(t, ts, id));
        }
        if self.s.press.get().is_some_and(|p| p.touch == Some(id)) {
            self.release(t, self.s.touch_point.get());
        }
        true
    }
    fn touch_cancel_in_tree(&self, t: &mut Tree, ts: Timestamp) {
        self.s.touches.borrow_mut().clear();
        if self.s.press.get().is_some_and(|p| p.touch.is_some()) {
            self.cancel_press(t);
        }
        if let Some(n) = self.next() {
            n.touch_cancel_in_tree(t, ts);
        }
    }
}
