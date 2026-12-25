// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source: src/shell/clipboard/clipboard_history.{h,cpp}.
use super::{
    clipboard_monitor::ClipboardMonitor,
    clipboard_store::{ClipboardEntry, ClipboardStore, Kind},
};
use crate::{
    clipboard::selection::SelectionController,
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::common::{
        file_thread::run_on_file_thread, list_model::ListModelSignals,
        mime_icons::mime_icon_name_for_file, text_match::contains_ignoring_case,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
    i18n::{format, tr, trn},
    locale::{DateTime, FormatType, Locale},
    signal::Subscription,
    strings,
    thread_pool::Job,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};
const TITLE_LENGTH: usize = 300;
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}
fn matches(entry: &ClipboardEntry, filter: &str) -> bool {
    filter.is_empty()
        || match entry.kind {
            Kind::Text => contains_ignoring_case(&entry.text, filter),
            Kind::Files => entry
                .files
                .iter()
                .any(|p| contains_ignoring_case(file_name(p), filter)),
            Kind::Image => false,
        }
}
pub struct ClipboardHistoryModel {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    store: Rc<ClipboardStore>,
    filter: RefCell<String>,
    rows: RefCell<Vec<usize>>,
    icons: RefCell<BTreeMap<String, String>>,
    icon_job: RefCell<Job>,
    changed: RefCell<Subscription>,
    pub signals: ListModelSignals,
}
impl ClipboardHistoryModel {
    pub fn new(ev: &Rc<EventLoop>, store: &Rc<ClipboardStore>) -> Rc<Self> {
        let m = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            ev: ev.clone(),
            store: store.clone(),
            filter: Default::default(),
            rows: Default::default(),
            icons: Default::default(),
            icon_job: Default::default(),
            changed: Default::default(),
            signals: Default::default(),
        });
        let weak = m.this.clone();
        *m.changed.borrow_mut() = store.changed.connect(move |()| {
            if let Some(m) = weak.upgrade() {
                m.rebuild();
                m.signals.model_reset.emit(());
            }
        });
        m.rebuild();
        m
    }
    pub fn count(&self) -> usize {
        self.rows.borrow().len()
    }
    pub fn history_empty(&self) -> bool {
        self.store.entries().is_empty()
    }
    pub fn entry(&self, row: i32) -> Option<ClipboardEntry> {
        let index = *self.rows.borrow().get(usize::try_from(row).ok()?)?;
        self.store.entries().get(index).cloned()
    }
    pub fn key_at(&self, row: i32) -> String {
        self.entry(row).map(|e| e.key).unwrap_or_default()
    }
    pub fn set_filter_text(&self, text: &str) {
        if *self.filter.borrow() == text {
            return;
        }
        self.filter.replace(text.into());
        self.rebuild();
        self.signals.model_reset.emit(());
    }
    fn rebuild(&self) {
        let entries = self.store.entries();
        *self.rows.borrow_mut() = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| matches(e, &self.filter.borrow()).then_some(i))
            .collect();
        self.icons
            .borrow_mut()
            .retain(|k, _| entries.iter().any(|e| e.key == *k));
        let wanted: Vec<_> = entries
            .iter()
            .filter(|e| e.kind == Kind::Files && !self.icons.borrow().contains_key(&e.key))
            .filter_map(|e| Some((e.key.clone(), e.files.first()?.clone())))
            .collect();
        drop(entries);
        if wanted.is_empty() {
            return;
        }
        let weak = self.this.clone();
        *self.icon_job.borrow_mut() = run_on_file_thread(
            &self.ev,
            move || {
                wanted
                    .into_iter()
                    .map(|(k, p)| (k, mime_icon_name_for_file(Path::new(&p))))
                    .collect::<Vec<_>>()
            },
            move |icons| {
                if let Some(m) = weak.upgrade() {
                    let mut values = m.icons.borrow_mut();
                    for (k, v) in icons {
                        values.entry(k).or_insert(v);
                    }
                    drop(values);
                    if m.count() != 0 {
                        m.signals.data_changed.emit((0, m.count() as i32 - 1));
                    }
                }
            },
        );
    }
    pub fn kind(entry: &ClipboardEntry) -> &'static str {
        match entry.kind {
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Files => "files",
        }
    }
    pub fn title(&self, row: i32) -> String {
        let Some(item) = self.entry(row) else {
            return String::new();
        };
        match item.kind {
            Kind::Text => {
                let units: Vec<_> = item.text.encode_utf16().take(TITLE_LENGTH).collect();
                strings::simplified(&strings::utf16_to_utf8(&units))
            }
            Kind::Image => {
                let time = item
                    .copied
                    .map(|ms| {
                        Locale::system().format_time(
                            DateTime::from_seconds_since_epoch(ms / 1000).time,
                            FormatType::Short,
                        )
                    })
                    .unwrap_or_default();
                format(&tr("Image, {time}"), &[("time", &time)])
            }
            Kind::Files => {
                if item.files.len() == 1 {
                    file_name(&item.files[0]).into()
                } else {
                    trn("{n} File", "{n} Files", item.files.len() as u64)
                }
            }
        }
    }
    pub fn detail(&self, row: i32) -> String {
        self.entry(row).map(|e| e.text).unwrap_or_default()
    }
    pub fn icon_name(&self, row: i32) -> String {
        self.entry(row)
            .filter(|e| e.kind == Kind::Files)
            .and_then(|e| self.icons.borrow().get(&e.key).cloned())
            .unwrap_or_default()
    }
}
pub const SERVICE_NAME: &str = "org.cutefish.ClipboardHistory";
pub const SERVICE_PATH: &str = "/ClipboardHistory";
pub struct ClipboardHistory {
    this: Weak<Self>,
    store: Rc<ClipboardStore>,
    monitor: Rc<ClipboardMonitor>,
    model: Rc<ClipboardHistoryModel>,
    subscriptions: RefCell<Vec<Subscription>>,
    serial: Cell<u64>,
    pub toggle_picker: RefCell<Option<Rc<dyn Fn()>>>,
    pub close_picker: RefCell<Option<Rc<dyn Fn()>>>,
    pub send_paste: RefCell<Option<Rc<dyn Fn()>>>,
    bus: Option<Connection>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<WireHistory>>>,
}
struct WireHistory {
    local: LocalProxy<ClipboardHistory>,
}
#[zbus::interface(name = "org.cutefish.ClipboardHistory")]
impl WireHistory {
    #[zbus(name = "toggle")]
    async fn toggle(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|history| history.toggle())
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("ClipboardHistory no longer available".into()))
    }
}
impl ClipboardHistory {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        selection: &Rc<SelectionController>,
        dir: PathBuf,
        limit: usize,
    ) -> Rc<Self> {
        let store = ClipboardStore::new(ev, dir, limit);
        let model = ClipboardHistoryModel::new(ev, &store);
        let monitor = ClipboardMonitor::new(ev, selection);
        let h = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            store: store.clone(),
            monitor,
            model,
            subscriptions: Default::default(),
            serial: Default::default(),
            toggle_picker: Default::default(),
            close_picker: Default::default(),
            send_paste: Default::default(),
            bus,
            endpoint: Default::default(),
            object: Default::default(),
        });
        let s = Rc::downgrade(&store);
        h.subscriptions
            .borrow_mut()
            .push(h.monitor.copied.connect(move |payload| {
                if let Some(store) = s.upgrade() {
                    store.add(&payload, None);
                }
            }));
        let s = Rc::downgrade(&store);
        h.subscriptions
            .borrow_mut()
            .push(h.monitor.own_selection_shown.connect(move |key| {
                if let Some(store) = s.upgrade() {
                    store.move_to_top(&key);
                }
            }));
        *h.endpoint.borrow_mut() = Some(LocalEndpoint::register(&h, ev));
        h
    }
    pub(super) fn event_loop(&self) -> &Rc<EventLoop> {
        &self.model.ev
    }
    pub fn store(&self) -> &Rc<ClipboardStore> {
        &self.store
    }
    pub fn model(&self) -> &Rc<ClipboardHistoryModel> {
        &self.model
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else {
            return false;
        };
        let wire = WireHistory {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
        };
        let Ok(object) = async_io::block_on(Object::publish(bus, SERVICE_PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE_NAME)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
    pub fn toggle(&self) {
        let f = self.toggle_picker.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }
    fn select(&self, row: i32, paste: bool) {
        let key = self.model.key_at(row);
        if key.is_empty() {
            return;
        }
        let serial = self.serial.get().wrapping_add(1);
        self.serial.set(serial);
        let weak = self.this.clone();
        self.store.payload(&key.clone(), move |payload| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if serial != this.serial.get()
                || payload.is_empty()
                || !this.monitor.set_selection(&payload, &key)
            {
                return;
            }
            this.store.move_to_top(&key);
            let close = this.close_picker.borrow().clone();
            if let Some(f) = close {
                f();
            }
            if paste {
                let send = this.send_paste.borrow().clone();
                if let Some(f) = send {
                    f();
                }
            }
        });
    }
    pub fn paste(&self, row: i32) {
        self.select(row, true);
    }
    pub fn copy(&self, row: i32) {
        self.select(row, false);
    }
    pub fn remove(&self, row: i32) {
        self.store.remove(&self.model.key_at(row));
    }
    pub fn clear(&self) {
        self.store.clear();
    }
}
impl Drop for ClipboardHistory {
    fn drop(&mut self) {
        if let Some(object) = self.object.get_mut().take() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE_NAME));
            }
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
