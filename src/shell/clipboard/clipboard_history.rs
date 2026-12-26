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
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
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
/// An async paste request must retain its history selection and session
/// authority until the WM actually emits the synthetic application keys.
pub type PasteValidity = Rc<dyn Fn() -> bool>;
pub struct ClipboardHistory {
    this: Weak<Self>,
    store: Rc<ClipboardStore>,
    monitor: Rc<ClipboardMonitor>,
    model: Rc<ClipboardHistoryModel>,
    subscriptions: RefCell<Vec<Subscription>>,
    serial: Cell<u64>,
    session: Option<Weak<SessionController>>,
    session_observer: Cell<Option<SessionObserverId>>,
    pub toggle_picker: RefCell<Option<Rc<dyn Fn()>>>,
    pub close_picker: RefCell<Option<Rc<dyn Fn()>>>,
    pub send_paste: RefCell<Option<Rc<dyn Fn(PasteValidity)>>>,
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
    /// Isolated model/content fixtures only. Publishing the real D-Bus
    /// service requires the existing SessionController (new_for_session).
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        selection: &Rc<SelectionController>,
        dir: PathBuf,
        limit: usize,
    ) -> Rc<Self> {
        Self::new_inner(ev, bus, selection, dir, limit, None)
    }
    pub fn new_for_session(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        selection: &Rc<SelectionController>,
        dir: PathBuf,
        limit: usize,
        session: &Rc<SessionController>,
    ) -> Rc<Self> {
        Self::new_inner(ev, bus, selection, dir, limit, Some(session))
    }
    fn new_inner(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        selection: &Rc<SelectionController>,
        dir: PathBuf,
        limit: usize,
        session: Option<&Rc<SessionController>>,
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
            session: session.map(Rc::downgrade),
            session_observer: Default::default(),
            toggle_picker: Default::default(),
            close_picker: Default::default(),
            send_paste: Default::default(),
            bus,
            endpoint: Default::default(),
            object: Default::default(),
        });
        let weak = h.this.clone();
        h.subscriptions
            .borrow_mut()
            .push(h.monitor.copied.connect(move |payload| {
                if let Some(history) = weak.upgrade().filter(|h| h.admission_epoch().is_some()) {
                    history.store.add(&payload, None);
                }
            }));
        let weak = h.this.clone();
        h.subscriptions
            .borrow_mut()
            .push(h.monitor.own_selection_shown.connect(move |key| {
                if let Some(history) = weak.upgrade().filter(|h| h.admission_epoch().is_some()) {
                    history.store.move_to_top(&key);
                }
            }));
        *h.endpoint.borrow_mut() = Some(LocalEndpoint::register(&h, ev));
        if let Some(session) = session {
            let observer: Rc<dyn SessionObserver> = h.clone();
            h.session_observer
                .set(Some(session.add_observer(&observer)));
        } else if h.bus.is_some() {
            h.monitor.set_admitted(false);
        }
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
        if self.session.as_ref().and_then(Weak::upgrade).is_none()
            || self.toggle_picker.borrow().is_none()
        {
            return false;
        }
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
    /// None means ordinary clipboard operations are not admitted now.
    /// The real epoch changes across protected session, sleep and VT
    /// transitions even if the old active state subsequently returns.
    pub(super) fn admission_epoch(&self) -> Option<u64> {
        if self.monitor.is_isolated() {
            return None;
        }
        match &self.session {
            None if self.bus.is_none() => Some(0), // isolated fixture
            None => None,                          // no production/session authority
            Some(session) => session
                .upgrade()
                .filter(|s| s.allows_supervised_shell())
                .map(|s| s.transition_epoch()),
        }
    }
    pub(super) fn admitted_at(&self, epoch: u64) -> bool {
        self.admission_epoch() == Some(epoch)
    }
    fn valid_selection(&self, epoch: u64, serial: u64) -> bool {
        self.admitted_at(epoch) && self.serial.get() == serial
    }
    fn session_changed(&self) {
        let admitted = self.admission_epoch().is_some();
        if !admitted {
            self.serial.set(self.serial.get().wrapping_add(1));
        }
        self.monitor.set_admitted(admitted);
        if !admitted {
            let close = self.close_picker.borrow().clone();
            if let Some(close) = close {
                close();
            }
        }
    }
    pub fn toggle(&self) {
        if self.admission_epoch().is_none() {
            return;
        }
        let f = self.toggle_picker.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }
    fn select(&self, row: i32, paste: bool) {
        let Some(epoch) = self.admission_epoch() else {
            return;
        };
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
            if !this.valid_selection(epoch, serial)
                || payload.is_empty()
                || !this.monitor.set_selection(&payload, &key)
                || !this.valid_selection(epoch, serial)
            {
                return;
            }
            this.store.move_to_top(&key);
            if !this.valid_selection(epoch, serial) {
                return;
            }
            let close = this.close_picker.borrow().clone();
            if let Some(f) = close {
                f();
            }
            if paste && this.valid_selection(epoch, serial) {
                let send = this.send_paste.borrow().clone();
                if let Some(f) = send {
                    let weak = this.this.clone();
                    f(Rc::new(move || {
                        weak.upgrade()
                            .is_some_and(|h| h.valid_selection(epoch, serial))
                    }));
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
        if self.admission_epoch().is_some() {
            self.store.remove(&self.model.key_at(row));
        }
    }
    pub fn clear(&self) {
        if self.admission_epoch().is_some() {
            self.store.clear();
        }
    }
}
impl SessionObserver for ClipboardHistory {
    fn on_session_state_changed(&self, _: SessionState) {
        self.session_changed();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.session_changed();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.session_changed();
    }
}
impl Drop for ClipboardHistory {
    fn drop(&mut self) {
        if let (Some(session), Some(id)) = (
            self.session.as_ref().and_then(Weak::upgrade),
            self.session_observer.take(),
        ) {
            session.remove_observer(id);
        }
        if let Some(object) = self.object.get_mut().take() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE_NAME));
            }
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
