// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// NotificationCentre's window-independent row/header state and source target
// layout. The retained Toolkit card host provides each implicit card height.
use super::{
    notification::Notification,
    notification_models::{NotificationBanners, NotificationHistory},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, Rect},
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
    time::Duration,
};
pub const CARD_WIDTH: i32 = 360;
pub const SHADOW_PAD: i32 = 36;
pub const MARGIN: i32 = 8;
pub const WIDTH: i32 = 404;
pub const RADIUS: f64 = 20.;
pub const AURA_SPREAD: f64 = 32.;
pub const PILL_HEIGHT: f64 = 28.;
pub const CARD_GAP: f64 = 8.;
pub const LIST_TOP_PAD: f64 = 12.;
pub const PEEK_STEP: f64 = 8.;
pub const EMPTY_HEIGHT: f64 = 72.;
pub const DISMISS_FADE: Duration = Duration::from_millis(200);
pub const REMOVAL_DELAY: Duration = Duration::from_millis(650);
pub fn placement_for(screen: Option<Rect>, area: Rect, position: Point) -> Rect {
    let Some(screen) = screen else {
        return Rect::default();
    };
    let card_x = position
        .x
        .min(screen.right() - CARD_WIDTH - MARGIN)
        .max(screen.x() + SHADOW_PAD);
    Rect::new(card_x - SHADOW_PAD, area.y(), WIDTH, area.height())
}
pub struct Row {
    owner: Weak<NotificationCentre>,
    presentation: Cell<Option<(f64, f64, f64)>>,
    notification: RefCell<Notification>,
    time_text: RefCell<String>,
    pub placed: Cell<bool>,
    pub lead: Cell<bool>,
    pub group_expanded: Cell<bool>,
    pub stack_count: Cell<i32>,
    pub dismissing: Cell<bool>,
    pub gone: Cell<bool>,
    pub detailed: Cell<bool>,
    implicit_height: Cell<f64>,
    target_y: Cell<f64>,
    pub animate: Cell<bool>,
    gone_timer: Rc<Timer>,
}
impl Row {
    fn new(
        ev: &Rc<EventLoop>,
        n: Notification,
        time: String,
        height: f64,
        owner: Weak<NotificationCentre>,
    ) -> Rc<Self> {
        let r = Rc::new(Self {
            owner: owner.clone(),
            presentation: Default::default(),
            notification: RefCell::new(n),
            time_text: RefCell::new(time),
            placed: Default::default(),
            lead: Cell::new(true),
            group_expanded: Default::default(),
            stack_count: Default::default(),
            dismissing: Default::default(),
            gone: Default::default(),
            detailed: Default::default(),
            implicit_height: Cell::new(height),
            target_y: Default::default(),
            animate: Default::default(),
            gone_timer: Timer::new(ev),
        });
        r.gone_timer.set_single_shot(true);
        let weak = Rc::downgrade(&r);
        r.gone_timer.on_timeout(move |_| {
            if let Some(r) = weak.upgrade() {
                r.gone.set(true);
            }
            if let Some(c) = owner.upgrade() {
                c.relayout();
            }
        });
        r
    }
    pub fn notification(&self) -> Notification {
        self.notification.borrow().clone()
    }
    /// Read the existing row content without cloning a notification on each frame.
    #[cfg(feature = "gpui-content")]
    pub(super) fn with_card_content<T>(&self, f: impl FnOnce(&Notification, &str) -> T) -> T {
        f(&self.notification.borrow(), &self.time_text.borrow())
    }
    pub fn group_key(&self) -> String {
        self.notification.borrow().group_key()
    }
    pub fn time_text(&self) -> String {
        self.time_text.borrow().clone()
    }
    pub fn is_stacked(&self) -> bool {
        self.lead.get() && !self.group_expanded.get() && self.stack_count.get() > 0
    }
    pub fn is_shown(&self) -> bool {
        !self.dismissing.get() && (self.lead.get() || self.group_expanded.get())
    }
    pub fn is_occupying(&self) -> bool {
        (self.lead.get() || self.group_expanded.get())
            && (!self.dismissing.get() || !self.gone.get())
    }
    pub fn peek_count(&self) -> i32 {
        if self.is_stacked() {
            self.stack_count.get().min(2)
        } else {
            0
        }
    }
    pub fn content_height(&self) -> f64 {
        self.implicit_height.get() + f64::from(self.peek_count()) * PEEK_STEP
    }
    /// Actual measured card height / animated position from the Toolkit content host.
    pub fn set_implicit_height(&self, height: f64) {
        if self.implicit_height.replace(height) != height
            && let Some(c) = self.owner.upgrade()
        {
            c.schedule_layout();
        }
    }
    pub fn set_presentation(&self, y: f64, content_y: f64, opacity: f64) {
        self.presentation.set(Some((y, content_y, opacity)));
    }
    pub fn target_height(&self) -> f64 {
        if self.is_occupying() {
            self.content_height() + CARD_GAP
        } else {
            0.
        }
    }
    pub fn target_y(&self) -> f64 {
        self.target_y.get()
    }
    pub fn target_opacity(&self) -> f64 {
        if self.is_shown() { 1. } else { 0. }
    }
    pub fn target_scale(&self) -> f64 {
        if self.is_shown() {
            1.
        } else if self.dismissing.get() {
            0.92
        } else {
            0.94
        }
    }
    pub fn target_content_y(&self) -> f64 {
        if self.is_shown() || self.dismissing.get() {
            0.
        } else {
            -self.content_height()
        }
    }
    pub fn target_peek_opacity(&self, index: i32) -> f64 {
        if index < self.peek_count() {
            1. - f64::from(index + 1) * 0.22
        } else {
            0.
        }
    }
    fn set_notification(&self, n: Notification, time: String, height: f64) {
        self.notification.replace(n);
        self.time_text.replace(time);
        self.implicit_height.set(height);
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct GroupHeader {
    pub key: String,
    pub app_name: String,
    pub shown: bool,
    pub target_y: f64,
    pub placed: bool,
    pub animate: bool,
}
type Height = Rc<dyn Fn(&Notification, bool) -> f64>;
pub struct NotificationCentre {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    history: Rc<NotificationHistory>,
    banners: Rc<NotificationBanners>,
    height: Height,
    open: Cell<bool>,
    built: Cell<bool>,
    parent: Cell<u64>,
    geometry: Cell<Rect>,
    rows: RefCell<Vec<Rc<Row>>>,
    headers: RefCell<Vec<GroupHeader>>,
    expanded: RefCell<BTreeSet<String>>,
    motion: Cell<bool>,
    motion_timer: Rc<Timer>,
    removal_timer: Rc<Timer>,
    time_timer: Rc<Timer>,
    live_count: Cell<usize>,
    view_top: Cell<f64>,
    view_height: Cell<f64>,
    target_bottom: Cell<f64>,
    scheduled: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub open_changed: Signal<()>,
    pub layout_changed: Signal<()>,
}
impl NotificationCentre {
    pub fn new(
        ev: &Rc<EventLoop>,
        history: Rc<NotificationHistory>,
        banners: Rc<NotificationBanners>,
        height: Height,
    ) -> Rc<Self> {
        let c = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            ev: ev.clone(),
            history: history.clone(),
            banners,
            height,
            open: Default::default(),
            built: Default::default(),
            parent: Default::default(),
            geometry: Default::default(),
            rows: Default::default(),
            headers: Default::default(),
            expanded: Default::default(),
            motion: Default::default(),
            motion_timer: Timer::new(ev),
            removal_timer: Timer::new(ev),
            time_timer: Timer::new(ev),
            live_count: Default::default(),
            view_top: Default::default(),
            view_height: Default::default(),
            target_bottom: Cell::new(LIST_TOP_PAD),
            scheduled: Default::default(),
            subscriptions: Default::default(),
            open_changed: Default::default(),
            layout_changed: Default::default(),
        });
        c.motion_timer.set_single_shot(true);
        let w = c.this.clone();
        c.motion_timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.motion.set(false);
            }
        });
        c.removal_timer.set_single_shot(true);
        c.removal_timer.set_interval(REMOVAL_DELAY);
        let w = c.this.clone();
        c.removal_timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.commit_removals();
            }
        });
        c.time_timer.set_interval(Duration::from_secs(60));
        let w = c.this.clone();
        c.time_timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.history.update_time();
            }
        });
        let w = c.this.clone();
        c.subscriptions
            .borrow_mut()
            .push(history.signals.rows_inserted.connect(move |(i, n)| {
                if let Some(c) = w.upgrade() {
                    c.insert_rows(i as usize, n as usize);
                }
            }));
        let w = c.this.clone();
        c.subscriptions
            .borrow_mut()
            .push(history.signals.rows_removed.connect(move |(i, n)| {
                if let Some(c) = w.upgrade() {
                    c.remove_rows(i as usize, n as usize);
                }
            }));
        let w = c.this.clone();
        c.subscriptions
            .borrow_mut()
            .push(history.signals.row_moved.connect(move |(a, b)| {
                if let Some(c) = w.upgrade() {
                    c.move_row(a as usize, b as usize);
                }
            }));
        let w = c.this.clone();
        c.subscriptions
            .borrow_mut()
            .push(history.signals.data_changed.connect(move |(a, b)| {
                if let Some(c) = w.upgrade() {
                    c.update_rows(a as usize, b as usize);
                }
            }));
        let w = c.this.clone();
        c.subscriptions
            .borrow_mut()
            .push(history.signals.model_reset.connect(move |()| {
                if let Some(c) = w.upgrade() {
                    if c.built.get() {
                        c.reset_rows();
                    }
                }
            }));
        c
    }
    pub fn is_open(&self) -> bool {
        self.open.get()
    }
    pub fn geometry(&self) -> Rect {
        self.geometry.get()
    }
    pub fn rows(&self) -> Vec<Rc<Row>> {
        self.rows.borrow().clone()
    }
    pub fn group_headers(&self) -> Vec<GroupHeader> {
        self.headers.borrow().clone()
    }
    pub fn live_count(&self) -> usize {
        self.live_count.get()
    }
    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.borrow().contains(key)
    }
    pub fn is_in_motion(&self) -> bool {
        self.motion.get()
    }
    pub fn target_bottom(&self) -> f64 {
        self.target_bottom.get()
    }
    /// Host passes its mapped parent identity and exact output/work-area placement.
    pub fn open(&self, parent: u64, geometry: Rect) {
        if parent == 0 || geometry.is_empty() {
            return;
        }
        if self.is_open() {
            if self.parent.get() == parent && self.geometry.get() == geometry {
                return;
            }
            self.close();
        }
        if !self.built.get() || self.parent.get() != parent || self.geometry.get() != geometry {
            self.built.set(true);
            self.parent.set(parent);
            self.geometry.set(geometry);
            self.headers.borrow_mut().clear();
            self.reset_rows();
        }
        self.open.set(true);
        self.banners.set_banners_suppressed(true);
        self.history.update_time();
        self.view_top.set(0.);
        self.relayout();
        let _ = self.time_timer.start();
        self.open_changed.emit(());
    }
    pub fn close(&self) {
        if !self.open.replace(false) {
            return;
        }
        self.time_timer.stop();
        self.motion.set(false);
        self.motion_timer.stop();
        if self.removal_timer.is_active() {
            self.removal_timer.stop();
            self.commit_removals();
        }
        self.expanded.borrow_mut().clear();
        for row in self.rows() {
            row.detailed.set(false);
            row.implicit_height
                .set((self.height)(&row.notification.borrow(), false));
        }
        self.relayout();
        self.headers.borrow_mut().retain(|h| h.shown);
        self.banners.set_banners_suppressed(false);
        self.open_changed.emit(());
    }
    pub fn toggle(&self, parent: u64, geometry: Rect) {
        if self.is_open() {
            self.close();
        } else {
            self.open(parent, geometry);
        }
    }
    pub fn set_view(&self, top: f64, height: f64) {
        self.view_top.set(top);
        self.view_height.set(height);
    }
    fn make_row(&self, index: usize) -> Rc<Row> {
        let n = self.history.notifications()[index].clone();
        let h = (self.height)(&n, false);
        Row::new(
            &self.ev,
            n,
            self.history.created_text(index as i32),
            h,
            self.this.clone(),
        )
    }
    fn reset_rows(&self) {
        for r in self.rows.take() {
            r.gone_timer.stop();
        }
        self.insert_rows(0, self.history.count());
    }
    fn insert_rows(&self, first: usize, count: usize) {
        if !self.built.get() {
            return;
        }
        for row in first..first + count {
            let r = self.make_row(row);
            self.rows.borrow_mut().insert(row, r);
        }
        self.schedule_layout();
    }
    fn remove_rows(&self, first: usize, count: usize) {
        if !self.built.get() {
            return;
        }
        let end = (first + count).min(self.rows.borrow().len());
        for r in self.rows.borrow_mut().drain(first..end) {
            r.gone_timer.stop();
        }
        self.schedule_layout();
    }
    fn move_row(&self, from: usize, to: usize) {
        let mut rows = self.rows.borrow_mut();
        if from >= rows.len() || to >= rows.len() {
            return;
        }
        let r = rows.remove(from);
        rows.insert(to, r);
        drop(rows);
        self.schedule_layout();
    }
    fn update_rows(&self, first: usize, last: usize) {
        if !self.built.get() {
            return;
        }
        let notes = self.history.notifications().to_vec();
        for i in first..=last {
            if let Some(row) = self.rows.borrow().get(i)
                && let Some(n) = notes.get(i)
            {
                row.set_notification(
                    n.clone(),
                    self.history.created_text(i as i32),
                    (self.height)(n, row.detailed.get()),
                );
            }
        }
    }
    fn schedule_layout(&self) {
        if self.scheduled.replace(true) {
            return;
        }
        let w = self.this.clone();
        self.ev.post(move |_| {
            if let Some(c) = w.upgrade() {
                c.scheduled.set(false);
                c.relayout();
            }
        });
    }
    pub fn relayout(&self) {
        if !self.built.get() {
            return;
        }
        let rows = self.rows();
        let mut live = BTreeMap::<String, i32>::new();
        let mut present = BTreeMap::<String, i32>::new();
        for r in &rows {
            let k = r.group_key();
            if !r.dismissing.get() {
                *live.entry(k.clone()).or_default() += 1;
            }
            if !r.gone.get() {
                *present.entry(k).or_default() += 1;
            }
        }
        let mut y = LIST_TOP_PAD;
        let mut leads = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut headers = BTreeSet::new();
        let mut live_total = 0;
        for row in rows {
            let key = row.group_key();
            let count = live.get(&key).copied().unwrap_or(0);
            let expanded = count > 1 && self.is_expanded(&key);
            if seen.insert(key.clone())
                && self.is_expanded(&key)
                && present.get(&key).copied().unwrap_or(0) > 1
            {
                let mut hh = self.headers.borrow_mut();
                let i = hh.iter().position(|h| h.key == key).unwrap_or_else(|| {
                    hh.push(GroupHeader {
                        key: key.clone(),
                        app_name: String::new(),
                        shown: false,
                        target_y: 0.,
                        placed: false,
                        animate: false,
                    });
                    hh.len() - 1
                });
                let header = &mut hh[i];
                header.app_name = row.notification.borrow().app_name.clone();
                header.target_y = y;
                header.animate = self.motion.get() && header.placed;
                header.placed = true;
                header.shown = expanded;
                headers.insert(key.clone());
                y += PILL_HEIGHT + CARD_GAP;
            }
            let lead = !row.dismissing.get() && leads.insert(key);
            if !row.dismissing.get() {
                row.lead.set(lead);
                row.group_expanded.set(expanded);
                row.stack_count.set(if lead { count - 1 } else { 0 });
            }
            let top = self.view_top.get();
            let bottom = top + self.view_height.get();
            let overlaps = |at: f64| at < bottom && at + row.content_height() > top;
            let current = row
                .presentation
                .get()
                .is_some_and(|(row_y, content_y, opacity)| {
                    opacity > 0. && overlaps(row_y + content_y)
                });
            row.animate.set(
                self.motion.get()
                    && row.placed.get()
                    && (current || (row.is_shown() || row.dismissing.get()) && overlaps(y)),
            );
            row.target_y.set(y);
            row.placed.set(true);
            y += row.target_height();
            if !row.gone.get() {
                live_total += 1;
            }
        }
        for h in self.headers.borrow_mut().iter_mut() {
            if !headers.contains(&h.key) {
                h.shown = false;
            }
        }
        self.live_count.set(live_total);
        self.target_bottom.set(y);
        self.layout_changed.emit(());
    }
    fn begin_motion(&self, duration: Duration) {
        self.motion.set(true);
        let interval = if self.motion_timer.is_active() {
            duration.max(self.motion_timer.interval())
        } else {
            duration
        };
        let _ = self.motion_timer.start_with(interval);
    }
    pub fn set_expanded(&self, key: &str, expanded: bool) {
        self.begin_motion(Duration::from_millis(410));
        if expanded {
            self.expanded.borrow_mut().insert(key.into());
        } else {
            self.expanded.borrow_mut().remove(key);
        }
        self.relayout();
    }
    pub fn toggle_detail(&self, row: usize) {
        if let Some(r) = self.rows().get(row) {
            self.begin_motion(Duration::from_millis(410));
            let d = !r.detailed.get();
            r.detailed.set(d);
            r.implicit_height
                .set((self.height)(&r.notification.borrow(), d));
            self.relayout();
        }
    }
    pub fn dismiss_row(&self, i: usize) {
        let row = self.rows().get(i).cloned();
        self.dismiss_rows(|r| row.as_ref().is_some_and(|row| Rc::ptr_eq(row, r)));
    }
    pub fn dismiss_group(&self, key: &str) {
        self.dismiss_rows(|r| r.group_key() == key);
    }
    pub fn dismiss_all(&self) {
        self.dismiss_rows(|_| true);
    }
    fn dismiss_rows(&self, predicate: impl Fn(&Rc<Row>) -> bool) {
        self.begin_motion(REMOVAL_DELAY + Duration::from_millis(50));
        for row in self.rows() {
            if !row.dismissing.get() && predicate(&row) {
                row.dismissing.set(true);
                let _ = row.gone_timer.start_with(DISMISS_FADE);
            }
        }
        self.relayout();
        let _ = self.removal_timer.start();
    }
    fn commit_removals(&self) {
        let rows = self.rows();
        let indexes = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.dismissing.get())
            .map(|(i, _)| i as i32)
            .collect::<Vec<_>>();
        if indexes.is_empty() {
            return;
        }
        if indexes.len() == rows.len() {
            self.history.clear_all();
        } else {
            self.history.remove(indexes);
        }
        let remaining = self
            .rows()
            .iter()
            .map(|r| r.group_key())
            .collect::<BTreeSet<_>>();
        self.expanded.borrow_mut().retain(|k| remaining.contains(k));
    }
}
impl Drop for NotificationCentre {
    fn drop(&mut self) {
        if self.open.get() {
            self.banners.set_banners_suppressed(false);
        }
    }
}
