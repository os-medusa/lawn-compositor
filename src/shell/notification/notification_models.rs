// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    notification::{Notification, now_ms},
    notification_images,
};
use crate::{
    core::preferences::preferences_directory,
    shell::common::{
        file_thread::{file_thread, run_on_file_thread},
        list_model::ListModelSignals,
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    file,
    i18n::{tr, trn},
    json::Value,
    locale::{DateTime, FormatType, Locale},
    signal::Signal,
    thread_pool::Job,
};
use std::{
    cell::{Cell, Ref, RefCell},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    rc::Rc,
};
pub const HISTORY_LIMIT: usize = 200;
fn round64(v: f32) -> i64 {
    v.round() as i64
}
pub fn friendly_time(created: Option<i64>, now: i64) -> String {
    let Some(created) = created else {
        return String::new();
    };
    let seconds = now.saturating_sub(created) / 1000;
    let minutes = round64(seconds as f32 / 60.);
    if minutes < 1 {
        return tr("Now");
    }
    if minutes < 60 {
        return trn("{n} minute ago", "{n} minutes ago", minutes as u64);
    }
    let hours = round64(minutes as f32 / 60.);
    if hours < 24 {
        return trn("{n} hour ago", "{n} hours ago", hours as u64);
    }
    let days = round64(hours as f32 / 24.);
    if days <= 10 {
        return trn("{n} day ago", "{n} days ago", days as u64);
    }
    Locale::system().format_date_time(
        &DateTime::from_seconds_since_epoch(created.div_euclid(1000)),
        FormatType::Short,
    )
}
pub struct NotificationHistory {
    path: PathBuf,
    images: PathBuf,
    rows: RefCell<Vec<Notification>>,
    is_loaded: Cell<bool>,
    load: RefCell<Job>,
    pub signals: ListModelSignals,
    pub loaded: Signal<()>,
}
impl NotificationHistory {
    pub fn default_path() -> PathBuf {
        preferences_directory().join("notification-history.json")
    }
    pub fn new(ev: &Rc<EventLoop>, path: PathBuf, images: PathBuf) -> Rc<Self> {
        let h = Rc::new(Self {
            path: path.clone(),
            images: images.clone(),
            rows: Default::default(),
            is_loaded: Default::default(),
            load: Default::default(),
            signals: Default::default(),
            loaded: Default::default(),
        });
        let weak = Rc::downgrade(&h);
        *h.load.borrow_mut() = run_on_file_thread(
            ev,
            move || load(&path),
            move |stored| {
                let Some(h) = weak.upgrade() else {
                    return;
                };
                let mut rows = h.rows.borrow_mut();
                rows.extend(stored);
                rows.truncate(HISTORY_LIMIT);
                let mut order = Vec::new();
                for n in rows.iter() {
                    let k = n.group_key();
                    if !order.contains(&k) {
                        order.push(k);
                    }
                }
                rows.sort_by_key(|n| order.iter().position(|k| *k == n.group_key()).unwrap());
                let keep = rows
                    .iter()
                    .flat_map(|n| [n.image.clone(), n.app_icon.clone()])
                    .collect::<Vec<_>>();
                drop(rows);
                file_thread().post(move || notification_images::prune(&images, &keep));
                h.is_loaded.set(true);
                h.signals.model_reset.emit(());
                h.loaded.emit(());
            },
        );
        h
    }
    pub fn is_loaded(&self) -> bool {
        self.is_loaded.get()
    }
    pub fn notifications(&self) -> Ref<'_, [Notification]> {
        Ref::map(self.rows.borrow(), |r| r.as_slice())
    }
    pub fn count(&self) -> usize {
        self.rows.borrow().len()
    }
    pub fn created_text(&self, row: i32) -> String {
        usize::try_from(row)
            .ok()
            .and_then(|i| self.rows.borrow().get(i).cloned())
            .map(|n| friendly_time(n.created, now_ms()))
            .unwrap_or_default()
    }
    pub fn add(&self, n: &Notification) {
        let replace = (n.id != 0)
            .then(|| {
                self.rows
                    .borrow()
                    .iter()
                    .position(|old| old.id == n.id && old.service == n.service)
            })
            .flatten();
        if let Some(i) = replace {
            let old = self.rows.borrow_mut().remove(i);
            remove_replaced_images(&self.images, &old, n);
            self.signals.rows_removed.emit((i as i32, 1));
        }
        let k = n.group_key();
        let first = self
            .rows
            .borrow()
            .iter()
            .position(|other| other.group_key() == k);
        if let Some(from) = first {
            let to = self
                .rows
                .borrow()
                .iter()
                .skip(from)
                .take_while(|x| x.group_key() == k)
                .count()
                + from
                - 1;
            if from > 0 {
                self.rows.borrow_mut()[..=to].rotate_left(from);
                for i in 0..=to - from {
                    self.signals.row_moved.emit(((from + i) as i32, i as i32));
                }
            }
        }
        self.rows.borrow_mut().insert(0, n.clone());
        self.signals.rows_inserted.emit((0, 1));
        if self.count() > HISTORY_LIMIT {
            let removed = self.rows.borrow_mut().split_off(HISTORY_LIMIT);
            for old in &removed {
                remove_images(&self.images, old);
            }
            self.signals
                .rows_removed
                .emit((HISTORY_LIMIT as i32, removed.len() as i32));
        }
        self.save();
    }
    pub fn remove(&self, mut rows: Vec<i32>) {
        rows.sort_unstable_by(|a, b| b.cmp(a));
        rows.dedup();
        for row in rows {
            if row >= 0 && (row as usize) < self.count() {
                let old = self.rows.borrow_mut().remove(row as usize);
                remove_images(&self.images, &old);
                self.signals.rows_removed.emit((row, 1));
            }
        }
        self.save();
    }
    pub fn clear_all(&self) {
        for n in self.rows.take() {
            remove_images(&self.images, &n);
        }
        self.signals.model_reset.emit(());
        self.save();
    }
    pub fn update_time(&self) {
        if self.count() != 0 {
            self.signals.data_changed.emit((0, self.count() as i32 - 1));
        }
    }
    fn save(&self) {
        if !self.is_loaded() {
            return;
        }
        let path = self.path.clone();
        let data = Value::Array(
            self.rows
                .borrow()
                .iter()
                .map(Notification::to_json)
                .collect(),
        )
        .serialize(true);
        file_thread().post(move || {
            if file::write_atomically(&path, data).is_ok() {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
        });
    }
}
fn load(path: &Path) -> Vec<Notification> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| Value::parse(&s))
        .map(|v| {
            v.to_array()
                .iter()
                .filter(|r| matches!(r, Value::Object(_)))
                .map(Notification::from_json)
                .collect()
        })
        .unwrap_or_default()
}
pub(super) fn remove_images(dir: &Path, n: &Notification) {
    let (dir, image, icon) = (dir.to_owned(), n.image.clone(), n.app_icon.clone());
    file_thread().post(move || {
        notification_images::remove(&dir, &image);
        notification_images::remove(&dir, &icon);
    });
}
pub(super) fn remove_replaced_images(dir: &Path, old: &Notification, n: &Notification) {
    if old.image == n.image && old.app_icon == n.app_icon {
        return;
    }
    let dir = dir.to_owned();
    let image = (old.image != n.image).then(|| old.image.clone());
    let icon = (old.app_icon != n.app_icon).then(|| old.app_icon.clone());
    file_thread().post(move || {
        if let Some(image) = image {
            notification_images::remove(&dir, &image);
        }
        if let Some(icon) = icon {
            notification_images::remove(&dir, &icon);
        }
    });
}

use super::{
    notification_server::{CloseReason, NotificationServer},
    notification_settings::{ApplicationMode, NotificationSettings},
};
use lawn_toolkit::base::{signal::Subscription, timer::Timer};
use std::{collections::BTreeSet, time::Duration};
pub const MAX_BANNERS: usize = 5;
pub struct NotificationBanners {
    server: Rc<NotificationServer>,
    settings: Rc<NotificationSettings>,
    history: Rc<NotificationHistory>,
    rows: RefCell<Vec<Notification>>,
    pending: RefCell<BTreeSet<u32>>,
    removal_timer: Rc<Timer>,
    suppressed: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub signals: ListModelSignals,
}
impl NotificationBanners {
    pub fn new(
        ev: &Rc<EventLoop>,
        server: Rc<NotificationServer>,
        settings: Rc<NotificationSettings>,
        history: Rc<NotificationHistory>,
    ) -> Rc<Self> {
        let m = Rc::new(Self {
            server: server.clone(),
            settings,
            history,
            rows: Default::default(),
            pending: Default::default(),
            removal_timer: Timer::new(ev),
            suppressed: Default::default(),
            subscriptions: Default::default(),
            signals: Default::default(),
        });
        m.removal_timer.set_single_shot(true);
        let weak = Rc::downgrade(&m);
        m.removal_timer.on_timeout(move |_| {
            if let Some(m) = weak.upgrade() {
                m.remove_pending();
            }
        });
        let weak = Rc::downgrade(&m);
        m.subscriptions
            .borrow_mut()
            .push(server.notification_added.connect(move |n| {
                if let Some(m) = weak.upgrade() {
                    m.add(n);
                }
            }));
        let weak = Rc::downgrade(&m);
        m.subscriptions
            .borrow_mut()
            .push(server.notification_replaced.connect(move |(id, n)| {
                if let Some(m) = weak.upgrade() {
                    m.replace(id, n);
                }
            }));
        let weak = Rc::downgrade(&m);
        m.subscriptions
            .borrow_mut()
            .push(server.notification_removed.connect(move |(id, r)| {
                if let Some(m) = weak.upgrade() {
                    m.on_removed(id, r);
                }
            }));
        m
    }
    pub fn notifications(&self) -> Ref<'_, [Notification]> {
        Ref::map(self.rows.borrow(), |x| x.as_slice())
    }
    pub fn count(&self) -> usize {
        self.rows.borrow().len()
    }
    pub fn row_of(&self, id: u32) -> Option<usize> {
        self.rows.borrow().iter().position(|n| n.id == id)
    }
    pub fn banners_suppressed(&self) -> bool {
        self.suppressed.get()
    }
    pub fn set_banners_suppressed(&self, v: bool) {
        if self.suppressed.replace(v) == v || !v {
            return;
        }
        let ids = self
            .rows
            .borrow()
            .iter()
            .filter(|n| !self.pending.borrow().contains(&n.id))
            .map(|n| n.id)
            .collect::<Vec<_>>();
        for id in ids {
            self.server.close_notification(id, CloseReason::Expired);
        }
    }
    pub fn expired(&self, id: u32) {
        if self.row_of(id).is_some() {
            self.server.close_notification(id, CloseReason::Expired);
        }
    }
    pub fn close(&self, id: u32) {
        if self.row_of(id).is_some() {
            self.server
                .close_notification(id, CloseReason::DismissedByUser);
        }
    }
    pub fn invoke_default_action(&self, id: u32) {
        self.invoke_action(id, "default");
    }
    pub fn invoke_action(&self, id: u32, key: &str) {
        if self
            .row_of(id)
            .is_some_and(|i| self.rows.borrow()[i].has_action(key))
        {
            self.server.invoke_action(id, key);
        }
    }
    fn add(&self, n: Notification) {
        if self.suppressed.get()
            || (n.urgency < 2
                && (self.settings.do_not_disturb()
                    || self.settings.application_mode(&n.application_key())
                        == ApplicationMode::CenterOnly))
        {
            self.history.add(&n);
            return;
        }
        let ids = self
            .rows
            .borrow()
            .iter()
            .filter(|n| !self.pending.borrow().contains(&n.id))
            .map(|n| n.id)
            .collect::<Vec<_>>();
        let count = ids.len().saturating_sub(MAX_BANNERS - 1);
        for id in ids.into_iter().take(count) {
            self.expired(id);
        }
        self.rows.borrow_mut().push(n);
        self.signals
            .rows_inserted
            .emit((self.count() as i32 - 1, 1));
    }
    fn replace(&self, id: u32, mut n: Notification) {
        let Some(row) = self
            .row_of(id)
            .filter(|_| !self.pending.borrow().contains(&id))
        else {
            self.add(n);
            return;
        };
        let mut rows = self.rows.borrow_mut();
        let old = &rows[row];
        remove_replaced_images(self.server.image_directory(), old, &n);
        n.created = old.created;
        rows[row] = n;
        drop(rows);
        self.signals.data_changed.emit((row as i32, row as i32));
    }
    fn on_removed(&self, id: u32, reason: CloseReason) {
        let Some(row) = self
            .row_of(id)
            .filter(|_| !self.pending.borrow().contains(&id))
        else {
            return;
        };
        let mut n = self.rows.borrow()[row].clone();
        if reason == CloseReason::Expired {
            n.actions.clear();
            self.history.add(&n);
        } else {
            remove_images(self.server.image_directory(), &n);
        }
        self.pending.borrow_mut().insert(id);
        let _ = self.removal_timer.start_with(Duration::ZERO);
    }
    fn remove_pending(&self) {
        for row in (0..self.count()).rev() {
            if self.pending.borrow().contains(&self.rows.borrow()[row].id) {
                self.rows.borrow_mut().remove(row);
                self.signals.rows_removed.emit((row as i32, 1));
            }
        }
        self.pending.borrow_mut().clear();
    }
}
