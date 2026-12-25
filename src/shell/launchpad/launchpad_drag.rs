// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Model-side original LaunchpadView drag/flick code. Native compositor drag
//! offer, pointer/touch origin and actual drag icon remain host responsibilities.
use super::{
    launchpad::Launchpad,
    launchpad_cell::icon_rect,
    launchpad_menu::new_folder_name,
    launchpad_metrics::LaunchpadMetrics,
    launchpad_model::{LaunchpadItem, LaunchpadModel},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{PointF, RectF},
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
pub const DESKTOP_ID_MIME: &str = "application/x-cutefish-desktop-id";
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub edge: i32,
    pub hovered: String,
    pub merge: String,
}
/// Use the page transform that was actually visible when the native event
/// arrived, including an unfinished slide.
pub fn grid_target(
    m: &LaunchpadMetrics,
    rows: &[LaunchpadItem],
    shown: bool,
    filtered: bool,
    searching: bool,
    current_page: i32,
    total_pages: i32,
    content_x: f64,
    dragged: &str,
    position: PointF,
) -> Target {
    let mut target = Target::default();
    let mut in_edge = false;
    let (left, right) = (m.grid_area.x() as f64, m.grid_area.right() as f64);
    if shown && !filtered && !searching && total_pages > 1 {
        if position.x >= left - m.outer_margin_h as f64 && position.x < left + 7. {
            in_edge = true;
            target.edge = if current_page > 0 { -1 } else { 0 };
        } else if position.x >= right - 7. && position.x <= right + m.outer_margin_h as f64 {
            in_edge = true;
            target.edge = if current_page < total_pages - 1 { 1 } else { 0 };
        }
    }
    if in_edge || filtered || searching || current_page < 0 {
        return target;
    }
    let grid = m.page_grid();
    let x = position.x - (current_page as f64 * m.width as f64 - content_x);
    if x < grid.x() as f64
        || position.y < grid.y() as f64
        || x >= grid.right() as f64
        || position.y >= grid.bottom() as f64
    {
        return target;
    }
    let col = ((x - grid.x() as f64) / m.cell_width as f64) as i32;
    let row = ((position.y - grid.y() as f64) / m.cell_height as f64) as i32;
    let idx = current_page * m.page_count + row * m.columns + col;
    if col >= m.columns || row >= m.rows {
        return target;
    }
    if let Some(item) = rows.get(idx as usize) {
        target.hovered = item.id.clone();
        if !dragged.is_empty() && target.hovered != dragged && !LaunchpadItem::is_folder_id(dragged)
        {
            let slot = m.cell_rect(idx % m.page_count);
            if icon_rect(m).contains(PointF::new(
                x - slot.x() as f64,
                position.y - slot.y() as f64,
            )) {
                target.merge = std::mem::take(&mut target.hovered);
            }
        }
    }
    target
}
pub struct FolderGrid {
    pub panel: RectF,
    pub grid: RectF,
    pub columns: i32,
    pub page_size: i32,
    pub page: i32,
    pub pages: i32,
    pub content_x: f64,
}
pub fn folder_target(
    m: &LaunchpadMetrics,
    f: &FolderGrid,
    children: &[LaunchpadItem],
    p: PointF,
) -> Option<Target> {
    if !f.panel.contains(p) {
        return None;
    }
    let side = m.cell_spacing as f64 + (m.cell_width - m.icon_size) as f64 / 2.;
    let mut t = Target::default();
    if p.x < f.panel.x() + side && f.page > 0 {
        t.edge = -1;
    } else if p.x >= f.panel.right() - side && f.page < f.pages - 1 {
        t.edge = 1;
    }
    if t.edge != 0 {
        return Some(t);
    }
    let x = p.x + f.content_x - f.page as f64 * f.panel.width();
    if x >= f.grid.x() && x < f.grid.right() && p.y >= f.grid.y() && p.y < f.grid.bottom() {
        let col = ((x - f.grid.x()) / m.cell_width as f64) as i32;
        let row = ((p.y - f.grid.y()) / m.cell_height as f64) as i32;
        if col < f.columns {
            let idx = f.page * f.page_size + row * f.columns + col;
            if let Some(child) = children.get(idx as usize) {
                t.hovered = child.id.clone();
            }
        }
    }
    Some(t)
}
#[derive(Default)]
pub struct Flick {
    pressed: bool,
    flicking: bool,
    press_x: f64,
    press_content_x: f64,
    samples: Vec<(Instant, f64)>,
}
impl Flick {
    pub fn press(&mut self, x: f64, content_x: f64) {
        self.pressed = true;
        self.flicking = false;
        self.press_x = x;
        self.press_content_x = content_x;
        self.samples.clear();
    }
    /// Background move begins a swipe, not a model reorder. Host supplies the
    /// settled/current native transform at the threshold crossing.
    pub fn motion(
        &mut self,
        x: f64,
        content_x: f64,
        width: f64,
        pages: i32,
        now: Instant,
    ) -> Option<f64> {
        if !self.pressed || pages <= 0 {
            return None;
        }
        let dx = x - self.press_x;
        if !self.flicking {
            if dx.abs() < 10. {
                return None;
            }
            self.flicking = true;
            self.press_content_x = content_x + dx;
        }
        let mut new = self.press_content_x - dx;
        let max = (pages - 1) as f64 * width;
        if new < 0. {
            new /= 2.;
        } else if new > max {
            new = max + (new - max) / 2.;
        }
        self.samples.push((now, x));
        while self.samples.len() > 2
            && now.saturating_duration_since(self.samples[0].0) > Duration::from_millis(100)
        {
            self.samples.remove(0);
        }
        Some(new)
    }
    pub fn release(
        &mut self,
        x: f64,
        content_x: f64,
        width: f64,
        pages: i32,
        now: Instant,
    ) -> Option<i32> {
        if !std::mem::take(&mut self.pressed) || !std::mem::take(&mut self.flicking) || pages <= 0 {
            return None;
        }
        let mut velocity = 0.;
        if self.samples.len() >= 2 {
            let (t, x0) = self.samples[0];
            let seconds = now.saturating_duration_since(t).as_secs_f64();
            if seconds > 0. {
                velocity = (x - x0) / seconds;
            }
        }
        let mut page = if width > 0. {
            ((content_x / width).round() as i32).clamp(0, pages - 1)
        } else {
            0
        };
        let from = ((self.press_content_x / width.max(1.)).round() as i32).clamp(0, pages - 1);
        if velocity.abs() > 400. {
            page = (from + if velocity < 0. { 1 } else { -1 }).clamp(0, pages - 1);
        }
        Some(page.clamp(from - 1, from + 1))
    }
}
#[derive(Clone)]
struct PendingMove {
    id: String,
    folder: String,
    index: i32,
}
pub struct LaunchpadDrag {
    ev: Rc<EventLoop>,
    controller: Rc<Launchpad>,
    model: Rc<LaunchpadModel>,
    this: Weak<Self>,
    dragged: RefCell<String>,
    folder: RefCell<String>,
    detached: Cell<bool>,
    target: RefCell<Target>,
    pending: Cell<bool>,
    move_request: RefCell<Option<PendingMove>>,
    reorder: Rc<Timer>,
    edge: Rc<Timer>,
    settle_until: Cell<Option<Instant>>,
    _hide: RefCell<Option<Subscription>>,
    pub edge_turn: Signal<i32>,
    pub merged: Signal<(String, bool)>,
}
impl LaunchpadDrag {
    pub fn new(ev: &Rc<EventLoop>, controller: Rc<Launchpad>) -> Rc<Self> {
        let a = Rc::new_cyclic(|w| Self {
            ev: ev.clone(),
            model: controller.applications().clone(),
            controller,
            this: w.clone(),
            dragged: Default::default(),
            folder: Default::default(),
            detached: Default::default(),
            target: Default::default(),
            pending: Default::default(),
            move_request: Default::default(),
            reorder: Timer::new(ev),
            edge: Timer::new(ev),
            settle_until: Default::default(),
            _hide: Default::default(),
            edge_turn: Default::default(),
            merged: Default::default(),
        });
        a.reorder.set_single_shot(true);
        let w = Rc::downgrade(&a);
        a.reorder.on_timeout(move |_| {
            let Some(a) = w.upgrade() else {
                return;
            };
            if !a.pending.get() || a.target.borrow().hovered.is_empty() {
                return;
            }
            if a.settle_until.get().is_some_and(|t| Instant::now() < t) {
                let _ = a.reorder.start_with(Duration::from_millis(450));
                return;
            }
            a.pending.set(false);
            a.request_hover_move();
        });
        let w = Rc::downgrade(&a);
        a.edge.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                let delta = a.target.borrow().edge;
                if delta != 0 {
                    a.edge_turn.emit(delta);
                }
            }
        });
        let w = Rc::downgrade(&a);
        a._hide
            .replace(Some(a.controller.hide_window.connect(move |_| {
                if let Some(a) = w.upgrade() {
                    a.finish(false);
                }
            })));
        a
    }
    pub fn dragged_id(&self) -> String {
        self.dragged.borrow().clone()
    }
    pub fn target(&self) -> Target {
        self.target.borrow().clone()
    }
    pub fn detached(&self) -> bool {
        self.detached.get()
    }
    pub fn content_settling(&self, until: Instant) {
        self.settle_until.set(Some(until));
    }
    /// Call only after native move drag successfully starts with the original
    /// MIME type. A failed native grab never mutates ordering.
    pub fn start(&self, id: &str, folder: &str, searching: bool, native_started: bool) -> bool {
        if !native_started
            || searching
            || self.model.is_filtered()
            || !self.dragged.borrow().is_empty()
            || self.model.item(id).is_none()
        {
            return false;
        }
        if self.model.folder_of(id) != folder {
            return false;
        }
        self.model.begin_reorder();
        self.dragged.replace(id.into());
        self.folder.replace(folder.into());
        self.controller.set_dragging(true);
        true
    }
    pub fn update(&self, target: Target) {
        if self.dragged.borrow().is_empty() {
            return;
        }
        let previous = self.target.replace(target.clone());
        if target.edge != previous.edge {
            if target.edge == 0 {
                self.edge.stop();
            } else {
                let _ = self.edge.start_with(Duration::from_millis(600));
            }
        }
        if target.hovered != previous.hovered {
            self.pending.set(!target.hovered.is_empty());
            if self.pending.get() {
                let _ = self.reorder.start_with(Duration::from_millis(450));
            } else {
                self.reorder.stop();
            }
        }
    }
    pub fn leave_folder(&self) {
        let folder = self.folder.replace(String::new());
        if folder.is_empty() {
            return;
        }
        self.update(Target::default());
        let id = self.dragged_id();
        if !id.is_empty() && self.model.folder_of(&id) == folder {
            self.detached.set(true);
            self.model.remove_from_folder(&id);
        }
    }
    fn request_hover_move(&self) {
        let hovered = self.target.borrow().hovered.clone();
        let folder = self.folder.borrow().clone();
        let index = if folder.is_empty() {
            self.model.find_by_id(&hovered)
        } else {
            self.model
                .item(&folder)
                .and_then(|f| f.children.iter().position(|c| c.id == hovered))
                .map_or(-1, |i| i as i32)
        };
        if index < 0 {
            return;
        }
        self.move_request.replace(Some(PendingMove {
            id: self.dragged_id(),
            folder,
            index,
        }));
        let w = self.this.clone();
        self.ev.post(move |_| {
            if let Some(a) = w.upgrade() {
                a.apply_move();
            }
        });
    }
    fn apply_move(&self) {
        let Some(req) = self.move_request.take() else {
            return;
        };
        if req.id.is_empty() || req.index < 0 {
            return;
        }
        let from = if req.folder.is_empty() {
            self.model.find_by_id(&req.id)
        } else {
            self.model
                .item(&req.folder)
                .and_then(|f| f.children.iter().position(|c| c.id == req.id))
                .map_or(-1, |i| i as i32)
        };
        if from < 0 || from == req.index {
            return;
        }
        self.settle_until
            .set(Some(Instant::now() + Duration::from_millis(270)));
        if req.folder.is_empty() {
            self.model.move_item(from, req.index);
        } else {
            self.model.move_in_folder(&req.folder, from, req.index);
        }
    }
    pub fn drop_target(&self, target: Target) {
        self.update(target.clone());
        self.reorder.stop();
        self.edge.stop();
        let id = self.dragged_id();
        if !id.is_empty() && !target.merge.is_empty() {
            let w = self.this.clone();
            let onto = target.merge.clone();
            self.ev.post(move |_| {
                if let Some(a) = w.upgrade() {
                    let created = a.model.item(&onto).is_some_and(|a| !a.is_folder());
                    let folder = a.model.merge(&id, &onto, &new_folder_name(&a.model));
                    if !folder.is_empty() {
                        a.merged.emit((folder, created));
                    }
                }
            });
        } else if !id.is_empty() && self.pending.get() {
            self.request_hover_move();
        }
        self.pending.set(false);
        self.target.replace(Target::default());
    }
    pub fn leave_target(&self) {
        self.reorder.stop();
        self.edge.stop();
        self.target.replace(Target::default());
        self.pending.set(false);
    }
    pub fn finish(&self, keep: bool) {
        if !keep {
            self.move_request.take();
        }
        if self.dragged.borrow().is_empty() {
            return;
        }
        self.model.end_reorder(keep);
        self.dragged.take();
        self.folder.take();
        self.detached.set(false);
        self.leave_target();
        self.controller.set_dragging(false);
    }
}
impl Drop for LaunchpadDrag {
    fn drop(&mut self) {
        self.finish(false);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flick_uses_threshold_rubber_band_velocity_and_single_page_limit() {
        let now = Instant::now();
        let mut f = Flick::default();
        f.press(500., 0.);
        assert_eq!(f.motion(492., 0., 800., 3, now), None);
        assert_eq!(f.motion(480., 0., 800., 3, now), Some(0.));
        let offset = f
            .motion(420., 0., 800., 3, now + Duration::from_millis(30))
            .unwrap();
        assert_eq!(offset, 60.);
        assert_eq!(
            f.release(390., offset, 800., 3, now + Duration::from_millis(50)),
            Some(1)
        );
        f.press(10., 0.);
        f.motion(20., 0., 800., 2, now);
        assert_eq!(f.motion(40., 0., 800., 2, now), Some(-10.));
    }
}
