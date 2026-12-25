// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source: notification_server.{h,cpp}. Pending jobs resolve FIFO on the
// foreground compositor loop; no Rc-owned shell objects cross D-Bus threads.
#![allow(non_snake_case)]
use super::{
    notification::{Notification, now_ms},
    notification_images::{self, ImageHint},
    notification_settings::{ApplicationMode, NotificationSettings},
};
use crate::{
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::common::{
        app_launcher::ApplicationLauncher,
        applications::{Applications, DesktopEntryPtr},
        file_thread::run_on_file_thread,
        task_manager::TaskManager,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Object, Slot},
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    thread_pool::Job,
    url,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};
use zbus::{message::Header, zvariant::OwnedValue};
pub const SERVICE: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
pub const RELAUNCH_HINT: &str = "x-cutefish-relaunch-id";
const REPEAT_WINDOW_MS: i64 = 1000;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum CloseReason {
    Expired = 1,
    DismissedByUser = 2,
    Revoked = 3,
}
pub type Hints = HashMap<String, OwnedValue>;
pub struct Request {
    pub app_name: String,
    pub replaces_id: u32,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<String>,
    pub hints: Hints,
    pub expire_timeout: i32,
}
impl Default for Request {
    fn default() -> Self {
        Self {
            app_name: String::new(),
            replaces_id: 0,
            app_icon: String::new(),
            summary: String::new(),
            body: String::new(),
            actions: vec![],
            hints: HashMap::new(),
            expire_timeout: -1,
        }
    }
}
#[derive(Clone)]
struct Sender {
    service: String,
    entry: Option<DesktopEntryPtr>,
    relaunch_id: String,
}
struct Pending {
    token: u64,
    notification: Notification,
    was_replaced: bool,
    image_data: Option<ImageHint>,
    image_path: String,
    entry: Option<DesktopEntryPtr>,
    relaunch_id: String,
    resolved: bool,
    off: bool,
    close_requested: bool,
    job: Job,
}
pub struct NotificationServer {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    authority: String,
    settings: Rc<NotificationSettings>,
    apps: Rc<dyn Applications>,
    tasks: Option<Rc<TaskManager>>,
    launcher: Option<Rc<ApplicationLauncher>>,
    image_directory: PathBuf,
    object: RefCell<Option<Object<WireServer>>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    settings_ready: RefCell<Subscription>,
    calls: RefCell<BTreeMap<u64, Slot>>,
    relaunch_entries: RefCell<BTreeMap<u64, DesktopEntryPtr>>,
    next_call: Cell<u64>,
    next_id: Cell<u32>,
    last: RefCell<Notification>,
    open: RefCell<BTreeMap<u32, Sender>>,
    pending: RefCell<VecDeque<Rc<RefCell<Pending>>>>,
    undecided: RefCell<VecDeque<u64>>,
    next_token: Cell<u64>,
    pub notification_added: Signal<Notification>,
    pub notification_replaced: Signal<(u32, Notification)>,
    pub notification_removed: Signal<(u32, CloseReason)>,
}
fn local_path(s: &str) -> String {
    if s.starts_with("file:") {
        url::to_local_file(s)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        s.into()
    }
}
fn int_hint(hints: &Hints, key: &str, fallback: i32) -> i32 {
    let Some(v) = hints.get(key) else {
        return fallback;
    };
    macro_rules! try_num{($($t:ty),+)=>{$(if let Ok(n)=<$t>::try_from(v){return n as i32;})+}}
    try_num!(u8, i16, u16, i32, u32, i64, u64, bool, f64);
    if let Ok(s) = <&str>::try_from(v) {
        return s.parse().unwrap_or(0);
    }
    0
}
fn string_hint(hints: &Hints, key: &str) -> String {
    hints
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
        .into()
}
struct WireServer {
    local: LocalProxy<NotificationServer>,
}
fn missing() -> zbus::fdo::Error {
    zbus::fdo::Error::Failed("Notification service no longer available".into())
}
#[zbus::interface(name = "org.freedesktop.Notifications")]
impl WireServer {
    #[zbus(name = "Notify", out_args("id"))]
    async fn notify(
        &self,
        #[zbus(header)] header: Header<'_>,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
    ) -> zbus::fdo::Result<u32> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        self.local
            .call(move |s| {
                s.notify(
                    &sender,
                    Request {
                        app_name,
                        replaces_id,
                        app_icon,
                        summary,
                        body,
                        actions,
                        hints,
                        expire_timeout,
                    },
                )
            })
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "CloseNotification")]
    async fn close_notification(&self, id: u32) -> zbus::fdo::Result<()> {
        if self
            .local
            .call(move |s| s.close_from_bus(id))
            .await
            .ok_or_else(missing)?
        {
            Ok(())
        } else {
            Err(zbus::fdo::Error::InvalidArgs(format!(
                "No open notification {id}"
            )))
        }
    }
    #[zbus(name = "GetCapabilities", out_args("capabilities"))]
    fn get_capabilities(&self) -> Vec<String> {
        [
            "body",
            "body-hyperlinks",
            "body-markup",
            "icon-static",
            "actions",
            "persistence",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }
    #[zbus(
        name = "GetServerInformation",
        out_args("name", "vendor", "version", "spec_version")
    )]
    fn get_server_information(&self) -> (&str, &str, &str, &str) {
        ("Cutefish", "CutefishOS", "1.0", "1.2")
    }
    #[zbus(signal, name = "ActionInvoked")]
    async fn action_invoked(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal, name = "NotificationClosed")]
    async fn notification_closed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;
}
impl NotificationServer {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        settings: Rc<NotificationSettings>,
        apps: Rc<dyn Applications>,
        tasks: Option<Rc<TaskManager>>,
        dir: PathBuf,
        launcher: Option<Rc<ApplicationLauncher>>,
    ) -> Rc<Self> {
        Self::with_authority(
            ev,
            bus,
            "org.freedesktop.DBus".into(),
            settings,
            apps,
            tasks,
            dir,
            launcher,
        )
    }
    pub(super) fn with_authority(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        authority: String,
        settings: Rc<NotificationSettings>,
        apps: Rc<dyn Applications>,
        tasks: Option<Rc<TaskManager>>,
        dir: PathBuf,
        launcher: Option<Rc<ApplicationLauncher>>,
    ) -> Rc<Self> {
        let s = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            ev: ev.clone(),
            bus,
            authority,
            settings: settings.clone(),
            apps,
            tasks,
            launcher,
            image_directory: dir,
            object: Default::default(),
            endpoint: Default::default(),
            settings_ready: Default::default(),
            calls: Default::default(),
            relaunch_entries: Default::default(),
            next_call: Cell::new(1),
            next_id: Cell::new(1),
            last: Default::default(),
            open: Default::default(),
            pending: Default::default(),
            undecided: Default::default(),
            next_token: Cell::new(1),
            notification_added: Default::default(),
            notification_replaced: Default::default(),
            notification_removed: Default::default(),
        });
        *s.endpoint.borrow_mut() = Some(LocalEndpoint::register(&s, ev));
        let weak = s.this.clone();
        *s.settings_ready.borrow_mut() = settings.ready.connect(move |()| {
            if let Some(s) = weak.upgrade() {
                for token in s.undecided.take() {
                    s.decide(token);
                }
            }
        });
        s
    }
    pub fn image_directory(&self) -> &Path {
        &self.image_directory
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else {
            return false;
        };
        let wire = WireServer {
            local: self.local(),
        };
        let Ok(object) = async_io::block_on(Object::publish(bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    fn find_pending(&self, token: u64) -> Option<Rc<RefCell<Pending>>> {
        self.pending
            .borrow()
            .iter()
            .find(|p| p.borrow().token == token)
            .cloned()
    }
    fn pending_for(&self, id: u32) -> Option<Rc<RefCell<Pending>>> {
        self.pending
            .borrow()
            .iter()
            .rev()
            .find(|p| p.borrow().notification.id == id)
            .cloned()
    }
    pub fn is_open(&self, id: u32) -> bool {
        self.open.borrow().contains_key(&id)
            || self.pending_for(id).is_some_and(|p| {
                let p = p.borrow();
                !p.off && !p.close_requested
            })
    }
    pub fn notify(&self, sender: &str, request: Request) -> u32 {
        let mut n = Notification {
            created: Some(now_ms()),
            service: sender.into(),
            summary: request.summary,
            body: request.body,
            app_name: request.app_name,
            app_icon: local_path(&request.app_icon),
            actions: request.actions,
            timeout: request.expire_timeout,
            desktop_entry: string_hint(&request.hints, "desktop-entry"),
            urgency: int_hint(&request.hints, "urgency", 1),
            value: int_hint(&request.hints, "value", -1),
            ..Default::default()
        };
        let replaced = request.replaces_id > 0 && self.is_open(request.replaces_id);
        {
            let last = self.last.borrow();
            if !replaced
                && self.is_open(last.id)
                && last.app_name == n.app_name
                && last.summary == n.summary
                && last.body == n.body
                && last.actions == n.actions
                && last
                    .created
                    .is_some_and(|ms| n.created.unwrap() - ms < REPEAT_WINDOW_MS)
            {
                return last.id;
            }
        }
        n.id = if replaced {
            request.replaces_id
        } else {
            let id = self.next_id.get();
            self.next_id.set(id.wrapping_add(1).max(1));
            id
        };
        let id = n.id;
        self.last.replace(n.clone());
        let image_data = ["image-data", "image_data", "icon_data"]
            .iter()
            .find_map(|k| request.hints.get(*k))
            .map(|v| ImageHint::from_variant(v).unwrap_or_default());
        let image_path = if image_data.is_none() {
            let mut p = string_hint(&request.hints, "image-path");
            if p.is_empty() {
                p = string_hint(&request.hints, "image_path");
            }
            local_path(&p)
        } else {
            String::new()
        };
        let token = self.next_token.get();
        self.next_token.set(token.wrapping_add(1));
        self.pending
            .borrow_mut()
            .push_back(Rc::new(RefCell::new(Pending {
                token,
                notification: n,
                was_replaced: replaced,
                image_data,
                image_path,
                entry: None,
                relaunch_id: string_hint(&request.hints, RELAUNCH_HINT),
                resolved: false,
                off: false,
                close_requested: false,
                job: Job::default(),
            })));
        let weak = self.this.clone();
        self.ev.post(move |_| {
            if let Some(s) = weak.upgrade() {
                s.look_up_sender(token);
            }
        });
        id
    }
    fn call_token(&self) -> u64 {
        let id = self.next_call.get();
        self.next_call.set(id.wrapping_add(1));
        id
    }
    fn look_up_sender(&self, token: u64) {
        let Some(p) = self.find_pending(token) else {
            return;
        };
        let sender = p.borrow().notification.service.clone();
        let Some(bus) = self
            .bus
            .as_ref()
            .filter(|_| !sender.is_empty() && self.tasks.is_some())
        else {
            self.decide(token);
            return;
        };
        let proxy = bus.proxy(
            &self.authority,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        );
        let local = self.local();
        let call = self.call_token();
        let slot = bus.spawn(async move {
            let reply = proxy
                .call::<_, u32>("GetConnectionUnixProcessID", &(sender,))
                .await;
            let pid = reply.unwrap_or(0);
            local.post(move |s| {
                s.calls.borrow_mut().remove(&call);
                s.sender_resolved(token, i64::from(pid));
            });
        });
        self.calls.borrow_mut().insert(call, slot);
    }
    fn sender_resolved(&self, token: u64, pid: i64) {
        let Some(p) = self.find_pending(token) else {
            return;
        };
        let mut pending = p.borrow_mut();
        let n = &mut pending.notification;
        let entry = self
            .tasks
            .as_ref()
            .and_then(|tasks| tasks.resolve_process(&n.desktop_entry, pid, &n.app_name))
            .map(|e| self.visible_owner(e));
        if let Some(entry) = &entry {
            n.desktop_entry = entry.id.clone();
            if n.app_name.is_empty() {
                n.app_name = entry.name.clone();
            }
        }
        pending.entry = entry;
        drop(pending);
        self.decide(token);
    }
    fn visible_owner(&self, entry: DesktopEntryPtr) -> DesktopEntryPtr {
        if !entry.no_display {
            return entry;
        }
        let mut id = entry.id.clone();
        while let Some(dot) = id.rfind('.').filter(|i| *i > 0) {
            id.truncate(dot);
            if let Some(owner) = self.apps.by_id(&id).filter(|e| e.should_show()) {
                return owner;
            }
        }
        entry
    }
    fn decide(&self, token: u64) {
        if !self.settings.is_ready() {
            self.undecided.borrow_mut().push_back(token);
            return;
        }
        let Some(p) = self.find_pending(token) else {
            return;
        };
        let n = p.borrow().notification.clone();
        let key = n.application_key();
        self.settings
            .note_application(&key, &n.app_name, &n.app_icon);
        if self.settings.application_mode(&key) == ApplicationMode::Off {
            let mut p = p.borrow_mut();
            p.off = true;
            p.resolved = true;
            drop(p);
            self.flush();
            return;
        }
        let data = p.borrow_mut().image_data.take();
        if let Some(image) = data {
            let dir = self.image_directory.clone();
            let weak = self.this.clone();
            p.borrow_mut().job = run_on_file_thread(
                &self.ev,
                move || notification_images::save(&dir, &image.to_bitmap()),
                move |path| {
                    if let Some(s) = weak.upgrade()
                        && let Some(p) = s.find_pending(token)
                    {
                        p.borrow_mut().notification.image = path;
                        s.finish_images(token);
                    }
                },
            );
            return;
        }
        {
            let mut p = p.borrow_mut();
            if p.image_path.starts_with('/') {
                p.notification.image = p.image_path.clone();
            } else if !p.image_path.is_empty() && p.notification.app_icon.is_empty() {
                p.notification.app_icon = p.image_path.clone();
            }
        }
        self.finish_images(token);
    }
    fn finish_images(&self, token: u64) {
        let Some(p) = self.find_pending(token) else {
            return;
        };
        let mut p = p.borrow_mut();
        if p.notification.app_icon.is_empty()
            && let Some(e) = &p.entry
        {
            p.notification.app_icon = e.icon.clone();
        }
        if p.notification.app_icon.is_empty() && !p.notification.image.is_empty() {
            p.notification.app_icon = std::mem::take(&mut p.notification.image);
        }
        p.resolved = true;
        drop(p);
        self.flush();
    }
    fn flush(&self) {
        loop {
            let next = {
                let mut p = self.pending.borrow_mut();
                if p.front().is_some_and(|p| p.borrow().resolved) {
                    p.pop_front()
                } else {
                    None
                }
            };
            let Some(p) = next else {
                return;
            };
            let mut p = p.borrow_mut();
            if p.off {
                continue;
            }
            let id = p.notification.id;
            let replaced = p.was_replaced && self.open.borrow().contains_key(&id);
            self.open.borrow_mut().insert(
                id,
                Sender {
                    service: p.notification.service.clone(),
                    entry: p.entry.clone(),
                    relaunch_id: p.relaunch_id.clone(),
                },
            );
            if replaced {
                p.notification.updated = Some(now_ms());
                self.notification_replaced
                    .emit((id, p.notification.clone()));
            } else {
                self.notification_added.emit(p.notification.clone());
            }
            if p.close_requested {
                self.close_notification(id, CloseReason::Revoked);
            }
        }
    }
    pub fn close_from_bus(&self, id: u32) -> bool {
        if let Some(p) = self.pending_for(id) {
            let mut p = p.borrow_mut();
            if !p.off && !p.close_requested {
                p.close_requested = true;
                return true;
            }
        }
        if !self.open.borrow().contains_key(&id) {
            return false;
        }
        self.close_notification(id, CloseReason::Revoked);
        true
    }
    pub fn close_notification(&self, id: u32, reason: CloseReason) {
        self.open.borrow_mut().remove(&id);
        self.notification_removed.emit((id, reason));
        if self.object.borrow().is_some()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.emit_signal(
                PATH,
                SERVICE,
                "NotificationClosed",
                &(id, reason as u32),
            ));
        }
    }
    pub fn invoke_action(&self, id: u32, key: &str) {
        if self.object.borrow().is_some()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.emit_signal(PATH, SERVICE, "ActionInvoked", &(id, key)));
        }
        let sender = self.open.borrow().get(&id).cloned();
        if let Some(sender) = sender {
            self.relaunch_if_gone(sender, key);
        }
    }
    fn relaunch_if_gone(&self, sender: Sender, key: &str) {
        let Some(bus) = self.bus.as_ref().filter(|_| {
            self.launcher.is_some() && !sender.relaunch_id.is_empty() && !sender.service.is_empty()
        }) else {
            return;
        };
        let Some(entry) = sender.entry else {
            return;
        };
        let service = sender.service;
        let argument = format!(
            "cutefish-notification:{}?action={}",
            url::percent_encoded(sender.relaunch_id, ""),
            url::percent_encoded(key, "")
        );
        let proxy = bus.proxy(
            &self.authority,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        );
        let local = self.local();
        let call = self.call_token();
        self.relaunch_entries.borrow_mut().insert(call, entry);
        let slot = bus.spawn(async move {
            let has = proxy
                .call::<_, bool>("NameHasOwner", &(service,))
                .await
                .unwrap_or(true);
            local.post(move |s| {
                s.calls.borrow_mut().remove(&call);
                let entry = s.relaunch_entries.borrow_mut().remove(&call);
                if !has
                    && let Some(launcher) = &s.launcher
                    && let Some(entry) = entry
                {
                    launcher.launch(&entry, &[argument], |_| {});
                }
            });
        });
        self.calls.borrow_mut().insert(call, slot);
    }
}
impl Drop for NotificationServer {
    fn drop(&mut self) {
        self.calls.get_mut().clear();
        if let Some(object) = self.object.get_mut().take() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE));
            }
            let _ = async_io::block_on(object.unpublish());
        }
    }
}

#[cfg(test)]
#[path = "notification_server_tests.rs"]
mod tests;
