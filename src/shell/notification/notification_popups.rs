// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source NotificationPopups' presentation state. Card heights and real frame
// registry come from the Toolkit host; this module never guesses text metrics.
use super::{
    notification::Notification,
    notification_models::NotificationBanners,
    notification_motion::{MOTION_DURATION, Tween, motion_easing},
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Point, Rect, Size},
        signal::Signal,
        timer::Timer,
    },
    ui::frame_client::FrameClients,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
pub const WIDTH: i32 = 360;
pub const EDGE_DISTANCE: i32 = 8;
pub const SPACING: i32 = 10;
pub const MAXIMUM_SCREEN_FILL: f64 = 0.6;
pub const RADIUS: f64 = 20.;
pub const PAD_X: i32 = 15;
pub const PAD_Y: i32 = 10;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(7000);
pub const MINIMUM_TIMEOUT: Duration = Duration::from_millis(3000);
pub fn timeout(n: &Notification) -> Duration {
    if n.urgency >= 2 || n.timeout == 0 {
        Duration::ZERO
    } else if n.timeout > 0 {
        Duration::from_millis(n.timeout as u64).max(MINIMUM_TIMEOUT)
    } else {
        DEFAULT_TIMEOUT
    }
}
pub struct Banner {
    model: Rc<NotificationBanners>,
    notification: RefCell<Notification>,
    pub stack_y: Rc<Tween>,
    stack: Cell<Point>,
    placed: Cell<bool>,
    shown: Cell<bool>,
    hovered: Cell<bool>,
    timer_running: Cell<bool>,
    timer: Rc<Timer>,
    height: Cell<i32>,
    pub changed: Signal<()>,
    pub height_changed: Signal<()>,
}
impl Banner {
    pub fn new(
        ev: &Rc<EventLoop>,
        model: Rc<NotificationBanners>,
        notification: Notification,
        frames: Option<&FrameClients>,
        height: i32,
    ) -> Rc<Self> {
        let b = Rc::new(Self {
            model,
            notification: RefCell::new(notification),
            stack_y: Tween::new(frames, MOTION_DURATION, motion_easing),
            stack: Default::default(),
            placed: Default::default(),
            shown: Default::default(),
            hovered: Default::default(),
            timer_running: Default::default(),
            timer: Timer::new(ev),
            height: Cell::new(height),
            changed: Default::default(),
            height_changed: Default::default(),
        });
        b.timer.set_single_shot(true);
        let weak = Rc::downgrade(&b);
        b.timer.on_timeout(move |_| {
            if let Some(b) = weak.upgrade() {
                b.timer_running.set(false);
                b.model.expired(b.id());
            }
        });
        b
    }
    pub fn id(&self) -> u32 {
        self.notification.borrow().id
    }
    pub fn notification(&self) -> Notification {
        self.notification.borrow().clone()
    }
    pub fn set_notification(&self, n: Notification) {
        let old = self.notification.replace(n.clone());
        let restart = old.summary != n.summary || old.body != n.body || old.value != n.value;
        if restart && self.timer_running.get() {
            let _ = self.timer.start_with(self.timeout());
        }
        self.update_timer();
        self.changed.emit(());
    }
    pub fn timeout(&self) -> Duration {
        timeout(&self.notification.borrow())
    }
    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }
    pub fn is_timer_running(&self) -> bool {
        self.timer_running.get()
    }
    pub fn height(&self) -> i32 {
        self.height.get()
    }
    pub fn set_height(&self, h: i32) {
        if self.height.replace(h) != h {
            self.height_changed.emit(());
            self.changed.emit(());
        }
    }
    pub fn window_size(&self) -> Size {
        Size::new(WIDTH + PAD_X, self.height.get() + PAD_Y)
    }
    pub fn stack_position(&self) -> Point {
        self.stack.get()
    }
    pub fn window_position(&self) -> Point {
        Point::new(
            self.stack.get().x - PAD_X,
            self.stack_y.value().round() as i32 - PAD_Y,
        )
    }
    pub fn place(&self, p: Point) {
        if !self.shown.get() {
            self.placed.set(false);
        }
        self.stack.set(p);
        self.stack_y
            .set_target(f64::from(p.y), self.placed.get() && self.shown.get());
        self.placed.set(true);
        self.changed.emit(());
    }
    pub fn set_shown(&self, v: bool) {
        if self.shown.replace(v) != v {
            self.update_timer();
            self.changed.emit(());
        }
    }
    pub fn set_hovered_with_close(&self, v: bool) {
        if self.hovered.replace(v) != v {
            self.update_timer();
        }
    }
    fn update_timer(&self) {
        let timeout = self.timeout();
        let run = self.shown.get() && !timeout.is_zero() && !self.hovered.get();
        if self.timer_running.replace(run) != run {
            if run {
                let _ = self.timer.start_with(timeout);
            } else {
                self.timer.stop();
            }
        }
    }
    pub fn click(&self) {
        let id = self.id();
        if self
            .model
            .row_of(id)
            .is_some_and(|row| self.model.notifications()[row].has_action("default"))
        {
            self.model.invoke_default_action(id);
        }
        self.model.close(id);
    }
    pub fn click_close(&self) {
        self.model.close(self.id());
    }
    pub fn click_action(&self, key: &str) {
        self.model.invoke_action(self.id(), key);
        self.model.close(self.id());
    }
}
/// Source stack order/60% work-area rule. Caller owns the real card windows
/// and applies each Banner's position/visibility/size in its own frame host.
pub fn position_popups(area: Option<Rect>, banners: &[Rc<Banner>]) {
    let Some(area) = area.filter(|a| !a.is_empty()) else {
        return;
    };
    let mut y = area.y() + EDGE_DISTANCE;
    let x = area.x() + area.width() - EDGE_DISTANCE - WIDTH;
    let mut shown = 0;
    for banner in banners.iter().rev() {
        let height = banner.height();
        let fits = f64::from(y + height)
            <= f64::from(area.y()) + f64::from(area.height()) * MAXIMUM_SCREEN_FILL;
        if shown > 0 && !fits {
            banner.set_shown(false);
            continue;
        }
        banner.place(Point::new(x, y));
        banner.set_shown(true);
        y += height + SPACING;
        shown += 1;
    }
}

use lawn_toolkit::base::signal::Subscription;
use std::rc::Weak;
/// This is the model-to-host controller. The factory returns the Banner tied
/// to the host's real card measurement and per-window frames. It isn't a
/// replacement scene/widget renderer.
type Factory = Rc<dyn Fn(Notification) -> Rc<Banner>>;
pub struct NotificationPopups {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    model: Rc<NotificationBanners>,
    create: Factory,
    banners: RefCell<Vec<Rc<Banner>>>,
    height_subscriptions: RefCell<Vec<Subscription>>,
    area: Cell<Option<Rect>>,
    scheduled: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl NotificationPopups {
    pub fn new(ev: &Rc<EventLoop>, model: Rc<NotificationBanners>, create: Factory) -> Rc<Self> {
        let p = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            ev: ev.clone(),
            model: model.clone(),
            create,
            banners: Default::default(),
            height_subscriptions: Default::default(),
            area: Default::default(),
            scheduled: Default::default(),
            subscriptions: Default::default(),
        });
        let w = p.this.clone();
        p.subscriptions
            .borrow_mut()
            .push(model.signals.rows_inserted.connect(move |(first, count)| {
                if let Some(p) = w.upgrade() {
                    p.insert(first as usize, count as usize);
                }
            }));
        let w = p.this.clone();
        p.subscriptions
            .borrow_mut()
            .push(model.signals.rows_removed.connect(move |(first, count)| {
                if let Some(p) = w.upgrade() {
                    p.remove(first as usize, count as usize);
                }
            }));
        let w = p.this.clone();
        p.subscriptions
            .borrow_mut()
            .push(model.signals.data_changed.connect(move |(first, last)| {
                if let Some(p) = w.upgrade() {
                    p.update(first as usize, last as usize);
                }
            }));
        let w = p.this.clone();
        p.subscriptions
            .borrow_mut()
            .push(model.signals.row_moved.connect(move |_| {
                if let Some(p) = w.upgrade() {
                    p.reset();
                }
            }));
        let w = p.this.clone();
        p.subscriptions
            .borrow_mut()
            .push(model.signals.model_reset.connect(move |()| {
                if let Some(p) = w.upgrade() {
                    p.reset();
                }
            }));
        p.reset();
        p
    }
    pub fn banners(&self) -> Vec<Rc<Banner>> {
        self.banners.borrow().clone()
    }
    pub fn set_work_area(&self, area: Option<Rect>) {
        if self.area.replace(area) != area {
            self.schedule_positioning();
        }
    }
    pub fn schedule_positioning(&self) {
        if self.scheduled.replace(true) {
            return;
        }
        let w = self.this.clone();
        self.ev.post(move |_| {
            if let Some(p) = w.upgrade() {
                p.scheduled.set(false);
                p.position_popups();
            }
        });
    }
    pub fn position_popups(&self) {
        position_popups(self.area.get(), &self.banners());
    }
    fn insert(&self, first: usize, count: usize) {
        let rows = self.model.notifications()[first..first + count].to_vec();
        for (i, n) in rows.into_iter().enumerate() {
            let b = (self.create)(n);
            let w = self.this.clone();
            let sub = b.height_changed.connect(move |()| {
                if let Some(p) = w.upgrade() {
                    p.schedule_positioning();
                }
            });
            self.height_subscriptions
                .borrow_mut()
                .insert(first + i, sub);
            self.banners.borrow_mut().insert(first + i, b);
        }
        self.position_popups();
    }
    fn remove(&self, first: usize, count: usize) {
        self.height_subscriptions
            .borrow_mut()
            .drain(first..first + count);
        let removed: Vec<_> = self
            .banners
            .borrow_mut()
            .drain(first..first + count)
            .collect();
        for b in removed {
            b.set_shown(false);
        }
        self.position_popups();
    }
    fn update(&self, first: usize, last: usize) {
        let rows = self.model.notifications().to_vec();
        for row in first..=last {
            if let Some(n) = rows.get(row)
                && let Some(b) = self.banners.borrow().get(row).cloned()
            {
                b.set_notification(n.clone());
            }
        }
    }
    fn reset(&self) {
        self.height_subscriptions.borrow_mut().clear();
        for b in self.banners.take() {
            b.set_shown(false);
        }
        self.insert(0, self.model.count());
    }
}
impl Drop for NotificationPopups {
    fn drop(&mut self) {
        self.height_subscriptions.get_mut().clear();
        for b in self.banners.get_mut().drain(..) {
            b.set_shown(false);
        }
    }
}
