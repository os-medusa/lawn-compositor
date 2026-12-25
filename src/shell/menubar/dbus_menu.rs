// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Native com.canonical.dbusmenu over Toolkit's zbus adapter.
use crate::{
    compositor::menu_model::{MenuItem, MenuModel, MenuSignals, MenuToggle},
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::common::file_thread::run_on_file_thread,
};
use futures_lite::StreamExt;
use lawn_toolkit::{
    base::{
        dbus::{Connection, Proxy, Slot},
        event_loop::EventLoop,
        thread_pool::Job,
        timer::Timer,
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::{Rc, Weak},
    time::Duration,
};
use zbus::zvariant::{OwnedValue, Structure, Value};
pub const INTERFACE: &str = "com.canonical.dbusmenu";
pub const MAX_ITEMS: usize = 4096;
pub const MAX_LABEL_BYTES: usize = 4096;
pub const MAX_ICON_BYTES: usize = 1 << 20;
pub const MAX_ICON_SIDE: u32 = 512;
pub type Properties = HashMap<String, OwnedValue>;
pub type Layout = (i32, Properties, Vec<OwnedValue>);
fn inner(v: &OwnedValue) -> Option<Layout> {
    let s: Structure<'static> = v.try_clone().ok()?.try_into().ok()?;
    s.try_into().ok()
}
fn val<T>(p: &OwnedValue) -> Option<T>
where
    T: TryFrom<OwnedValue>,
{
    T::try_from(p.try_clone().ok()?).ok()
}
fn capped(s: String) -> String {
    let mut n = s.len().min(MAX_LABEL_BYTES);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s[..n].to_owned()
}
fn png_ok(b: &[u8]) -> bool {
    if b.len() < 24 || b.len() > MAX_ICON_BYTES || &b[..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    (1..=MAX_ICON_SIDE).contains(&w) && (1..=MAX_ICON_SIDE).contains(&h)
}
pub struct DBusMenu {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Connection,
    proxy: Proxy,
    service: String,
    path: String,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    signals: MenuSignals,
    items: RefCell<HashMap<i32, MenuItem>>,
    signal_task: RefCell<Slot>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    open: RefCell<BTreeSet<i32>>,
    updates: RefCell<BTreeSet<i32>>,
    timer: Rc<Timer>,
    icons: RefCell<HashMap<i32, Job>>,
}
impl DBusMenu {
    pub fn new(ev: &Rc<EventLoop>, bus: &Connection, service: &str, path: &str) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| {
            let mut items = HashMap::new();
            items.insert(
                0,
                MenuItem {
                    has_submenu: true,
                    ..Default::default()
                },
            );
            Self {
                this: this.clone(),
                ev: ev.clone(),
                bus: bus.clone(),
                proxy: bus.proxy(service, path, INTERFACE),
                service: service.into(),
                path: path.into(),
                endpoint: Default::default(),
                signals: Default::default(),
                items: RefCell::new(items),
                signal_task: Default::default(),
                calls: Default::default(),
                next: Cell::new(0),
                open: Default::default(),
                updates: Default::default(),
                timer: Timer::new(ev),
                icons: Default::default(),
            }
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        c.timer.set_single_shot(true);
        let w = c.this.clone();
        c.timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                let ids = c.updates.take();
                for id in ids {
                    c.invalidate(id);
                    c.refresh(id);
                }
            }
        });
        // Install the existing owner-filtered stream before the first GetLayout.
        let p = c.proxy.clone();
        let local = c.local();
        let _old = c.signal_task.replace(bus.spawn(async move {
            let mut stream = p.signals(None).await.ok();
            local.post(|c| c.refresh(0));
            let Some(stream) = stream.as_mut() else {
                return;
            };
            while let Some(m) = stream.next().await {
                local.post(move |c| c.receive(m));
            }
        }));
        c
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn service(&self) -> &str {
        &self.service
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    fn task<B, R>(
        &self,
        method: &str,
        body: B,
        done: impl FnOnce(&Self, lawn_toolkit::base::dbus::Reply<R>) + Send + 'static,
    ) where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let id = self.next.get().checked_add(1).expect("menu call identity");
        self.next.set(id);
        let loc = self.local();
        let slot = self.proxy.call_async(method, body, move |r| {
            loc.post(move |c| {
                c.calls.borrow_mut().remove(&id);
                done(&c, r);
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
    fn receive(&self, m: zbus::Message) {
        match m.header().member().map(|v| v.as_str()) {
            Some("LayoutUpdated") => {
                if let Ok((_, id)) = m.body().deserialize::<(u32, i32)>() {
                    self.updates.borrow_mut().insert(id);
                    if !self.timer.is_active() {
                        let _ = self.timer.start_with(Duration::ZERO);
                    }
                }
            }
            Some("ItemsPropertiesUpdated") => {
                if let Ok((updated, removed)) = m
                    .body()
                    .deserialize::<(Vec<(i32, Properties)>, Vec<(i32, Vec<String>)>)>()
                {
                    self.update_properties(updated, removed);
                }
            }
            Some("ItemActivationRequested") => {
                if let Ok((id, _)) = m.body().deserialize::<(i32, u32)>() {
                    if self.item(id).is_some() {
                        self.signals.activation_requested.emit(id);
                    }
                }
            }
            _ => (),
        }
    }
    fn remove_items(&self, id: i32) {
        let mut stack = vec![id];
        let mut visited = HashSet::new();
        while let Some(id) = stack.pop() {
            if id == 0 || !visited.insert(id) {
                continue;
            }
            let old = self.items.borrow_mut().remove(&id);
            if let Some(old) = old {
                self.icons.borrow_mut().remove(&id);
                self.open.borrow_mut().remove(&id);
                stack.extend(
                    old.children
                        .into_iter()
                        .filter(|v| self.item(*v).is_some_and(|c| c.parent == id)),
                );
            }
        }
    }
    fn invalidate(&self, id: i32) {
        let mut stack = vec![id];
        let mut visited = HashSet::from([id]);
        while let Some(id) = stack.pop() {
            let Some(it) = self.item(id) else { continue };
            for i in it.children {
                if !visited.insert(i) {
                    continue;
                }
                let valid = self.items.borrow_mut().get_mut(&i).is_some_and(|x| {
                    if x.parent != id {
                        return false;
                    }
                    x.children_loaded = false;
                    true
                });
                if valid {
                    if self.open.borrow().contains(&i) {
                        self.refresh(i);
                    }
                    stack.push(i);
                }
            }
        }
    }
    fn is_ancestor(&self, parent: i32, id: i32) -> bool {
        let mut cursor = parent;
        let mut seen = HashSet::new();
        while let Some(item) = self.item(cursor) {
            if !seen.insert(cursor) || cursor == id {
                return true;
            }
            cursor = item.parent;
        }
        false
    }
    fn apply_layout(&self, parent: i32, (_, _, raw): Layout) {
        let Some(old) = self.item(parent) else { return };
        let mut children = Vec::new();
        let mut seen = HashSet::new();
        for raw in raw {
            let Some((id, props, _)) = inner(&raw) else {
                continue;
            };
            if id == 0 || id == parent || !seen.insert(id) || self.is_ancestor(parent, id) {
                continue;
            }
            let mut item = self.item(id);
            let created = item.is_none();
            if created && self.items.borrow().len() >= MAX_ITEMS {
                continue;
            }
            let mut item = item.take().unwrap_or(MenuItem {
                id,
                ..Default::default()
            });
            if !created {
                for k in [
                    "label",
                    "enabled",
                    "visible",
                    "toggle-state",
                    "icon-name",
                    "shortcut",
                ] {
                    self.reset(&mut item, k);
                }
                if !props.contains_key("icon-data") {
                    self.reset(&mut item, "icon-data");
                }
                if item.parent != parent {
                    if let Some(old) = self.items.borrow_mut().get_mut(&item.parent) {
                        old.children.retain(|v| *v != id);
                    }
                }
            }
            item.parent = parent;
            self.properties(&mut item, props, created);
            self.items.borrow_mut().insert(id, item);
            children.push(id);
        }
        for id in old.children {
            if !children.contains(&id) && self.item(id).is_some_and(|v| v.parent == parent) {
                self.remove_items(id);
            }
        }
        if let Some(p) = self.items.borrow_mut().get_mut(&parent) {
            p.children = children;
            p.children_loaded = true;
        }
        self.signals.menu_updated.emit(parent);
    }
    fn reset(&self, item: &mut MenuItem, key: &str) {
        match key {
            "label" => item.label.clear(),
            "enabled" => item.enabled = true,
            "visible" => item.visible = true,
            "toggle-state" => item.toggle_state = -1,
            "icon-name" => item.icon_name.clear(),
            "icon-data" => {
                self.icons.borrow_mut().remove(&item.id);
                item.icon = None;
            }
            "shortcut" => item.shortcut.clear(),
            _ => (),
        }
    }
    fn properties(&self, item: &mut MenuItem, p: Properties, created: bool) {
        for (k, v) in p {
            match k.as_str() {
                "type" if created => {
                    item.separator = val::<String>(&v).as_deref() == Some("separator")
                }
                "toggle-type" if created => {
                    item.toggle = match val::<String>(&v).as_deref() {
                        Some("checkmark") => MenuToggle::Checkmark,
                        Some("radio") => MenuToggle::Radio,
                        _ => MenuToggle::None,
                    }
                }
                "children-display" if created => {
                    item.has_submenu = val::<String>(&v).as_deref() == Some("submenu")
                }
                "label" => item.label = capped(val(&v).unwrap_or_default()),
                "enabled" => item.enabled = val(&v).unwrap_or(true),
                "visible" => item.visible = val(&v).unwrap_or(true),
                "toggle-state" => item.toggle_state = val(&v).unwrap_or(-1),
                "icon-name" => item.icon_name = val(&v).unwrap_or_default(),
                "shortcut" => item.shortcut = val(&v).unwrap_or_default(),
                "icon-data" => match val::<Vec<u8>>(&v) {
                    Some(b) if !b.is_empty() => self.decode_icon(item.id, b),
                    _ => self.reset(item, "icon-data"),
                },
                _ => (),
            }
        }
    }
    fn decode_icon(&self, id: i32, b: Vec<u8>) {
        if !png_ok(&b) {
            return;
        }
        let w = self.this.clone();
        let job = run_on_file_thread(
            &self.ev,
            move || Bitmap::decode(&b),
            move |bmp| {
                if let Some(c) = w.upgrade() {
                    c.icons.borrow_mut().remove(&id);
                    let mut items = c.items.borrow_mut();
                    if let Some(it) = items.get_mut(&id) {
                        it.icon = (!bmp.is_null()).then(|| Rc::new(bmp));
                        drop(items);
                        c.signals.item_changed.emit(id);
                    }
                }
            },
        );
        self.icons.borrow_mut().insert(id, job);
    }
    fn update_properties(&self, up: Vec<(i32, Properties)>, removed: Vec<(i32, Vec<String>)>) {
        for (id, p) in up {
            if let Some(mut it) = self.item(id) {
                self.properties(&mut it, p, false);
                self.items.borrow_mut().insert(id, it);
                self.signals.item_changed.emit(id);
            }
        }
        for (id, ks) in removed {
            if let Some(mut it) = self.item(id) {
                for k in ks {
                    self.reset(&mut it, &k);
                }
                self.items.borrow_mut().insert(id, it);
                self.signals.item_changed.emit(id);
            }
        }
    }
    fn event(&self, id: i32, event: &str) {
        let p = self.proxy.clone();
        let event = event.to_owned();
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    let _ = p.send("Event", &(id, event, Value::from(""), 0u32)).await;
                },
                "dbusmenu-event",
            )
            .detach();
    }
}
impl MenuModel for DBusMenu {
    fn item(&self, id: i32) -> Option<MenuItem> {
        self.items.borrow().get(&id).cloned()
    }
    fn refresh(&self, id: i32) {
        self.task(
            "GetLayout",
            (id, 1i32, Vec::<String>::new()),
            move |c, r: lawn_toolkit::base::dbus::Reply<(u32, Layout)>| match r {
                Ok((_, layout)) => c.apply_layout(id, layout),
                Err(_) => {
                    if c.item(id).is_some() {
                        c.signals.menu_updated.emit(id);
                    }
                }
            },
        );
    }
    fn prepare(&self, id: i32) {
        if self.item(id).is_none() {
            return;
        }
        self.task(
            "AboutToShow",
            (id,),
            move |c, r: lawn_toolkit::base::dbus::Reply<bool>| {
                if let Some(it) = c.item(id) {
                    if let Ok(refresh) = r {
                        if refresh || !it.children_loaded {
                            c.refresh(id);
                            return;
                        }
                    }
                    c.signals.menu_updated.emit(id);
                }
            },
        );
    }
    fn opened(&self, id: i32) {
        self.open.borrow_mut().insert(id);
        self.event(id, "opened");
    }
    fn closed(&self, id: i32) {
        self.open.borrow_mut().remove(&id);
        self.event(id, "closed");
    }
    fn activate(&self, id: i32) {
        self.event(id, "clicked");
    }
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
