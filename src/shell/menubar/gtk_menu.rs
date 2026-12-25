// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// org.gtk.Menus / org.gtk.Actions export adapter, both menu trees.
use super::dbus_menu::{MAX_ITEMS, Properties};
use crate::{
    compositor::menu_model::{
        GtkMenuAddress, MenuItem, MenuModel, MenuRole, MenuSignals, MenuToggle,
    },
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Reply, Slot},
    event_loop::EventLoop,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    rc::{Rc, Weak},
    time::Duration,
};
use zbus::zvariant::{OwnedValue, Signature, Structure, Value};
const MENUS: &str = "org.gtk.Menus";
const ACTIONS: &str = "org.gtk.Actions";
const MAX_GROUPS: usize = 512;
const MAX_DEPTH: usize = 16;
type Link = (u32, u32);
type Key = (usize, u32, u32);
type Menus = Vec<(u32, u32, Vec<Properties>)>;
type Changes = Vec<(u32, u32, u32, u32, Vec<Properties>)>;
type Description = (bool, Signature, Vec<OwnedValue>);
type Descriptions = HashMap<String, Description>;
#[derive(Clone, Default)]
struct Entry {
    attrs: HashMap<String, Rc<OwnedValue>>,
    section: Option<Link>,
    submenu: Option<Link>,
}
impl Entry {
    fn parse(p: Properties) -> Self {
        let mut s = Self::default();
        for (k, v) in p {
            match k.as_str() {
                ":section" => s.section = link(&v),
                ":submenu" => s.submenu = link(&v),
                _ if !k.starts_with(':') => {
                    s.attrs.insert(k, Rc::new(v));
                }
                _ => (),
            }
        }
        s
    }
    fn str(&self, k: &str) -> String {
        self.attrs
            .get(k)
            .and_then(|v| String::try_from(v.as_ref().try_clone().ok()?).ok())
            .unwrap_or_default()
    }
    fn namespace(&self, outer: &str) -> String {
        let inner = self.str("action-namespace");
        if inner.is_empty() {
            outer.into()
        } else {
            qualified(outer, &inner)
        }
    }
}
fn link(v: &OwnedValue) -> Option<Link> {
    let s: Structure<'static> = v.try_clone().ok()?.try_into().ok()?;
    s.try_into().ok()
}
fn qualified(ns: &str, name: &str) -> String {
    if ns.is_empty() || name.is_empty() {
        name.into()
    } else {
        format!("{ns}.{name}")
    }
}
fn shortcut(mut s: &str) -> Vec<Vec<String>> {
    let mut keys = Vec::new();
    while s.starts_with('<') {
        let Some(end) = s.find('>') else {
            return vec![];
        };
        let m = s[1..end].to_ascii_lowercase();
        let k = match m.as_str() {
            "primary" | "control" | "ctrl" | "ctl" => "Control",
            "shift" | "shft" => "Shift",
            "alt" | "mod1" => "Alt",
            "super" | "meta" | "hyper" => "Super",
            _ => "",
        };
        if !k.is_empty() {
            keys.push(k.into());
        }
        s = &s[end + 1..];
    }
    if s.is_empty() {
        return vec![];
    }
    keys.push(s.to_owned());
    vec![keys]
}
fn icon_name(v: &OwnedValue) -> String {
    if let Ok(s) = String::try_from(v.try_clone().unwrap_or_else(|_| OwnedValue::from(0i32))) {
        return if s.contains('/') { String::new() } else { s };
    }
    let Some((kind, v)) = v
        .try_clone()
        .ok()
        .and_then(|v| Structure::try_from(v).ok())
        .and_then(|s| <(String, OwnedValue)>::try_from(s).ok())
    else {
        return String::new();
    };
    if kind != "themed" {
        return String::new();
    }
    Vec::<String>::try_from(v)
        .unwrap_or_default()
        .into_iter()
        .next()
        .unwrap_or_default()
}
#[derive(Clone)]
struct Action {
    enabled: bool,
    parameter_type: Signature,
    state: Option<Rc<OwnedValue>>,
}
impl From<Description> for Action {
    fn from((enabled, parameter_type, state): Description) -> Self {
        Self {
            enabled,
            parameter_type,
            state: state.into_iter().next().map(Rc::new),
        }
    }
}
#[derive(Clone, Default)]
struct Target {
    action: String,
    parameter: Option<Rc<OwnedValue>>,
    submenu_action: String,
}
#[derive(Default)]
struct Data {
    menus: HashMap<Key, Vec<Entry>>,
    subscribed: [BTreeSet<u32>; 2],
    loaded: [BTreeSet<u32>; 2],
    actions: HashMap<String, HashMap<String, Action>>,
    items: HashMap<i32, MenuItem>,
    targets: HashMap<i32, Target>,
    ids: HashMap<String, i32>,
    next_id: i32,
    open: BTreeSet<i32>,
}
impl Data {
    fn id(&mut self, k: &str) -> i32 {
        *self.ids.entry(k.to_owned()).or_insert_with(|| {
            let i = self.next_id;
            self.next_id = self
                .next_id
                .checked_add(1)
                .expect("menu identity exhausted");
            i
        })
    }
    fn apply_action(&self, it: &mut MenuItem, e: &Entry, t: &Target) {
        if t.action.is_empty() {
            return;
        }
        let hidden = e.str("hidden-when");
        let action = t
            .action
            .split_once('.')
            .and_then(|(p, a)| self.actions.get(p)?.get(a));
        let Some(a) = action else {
            it.enabled = false;
            it.visible = hidden != "action-missing" && hidden != "action-disabled";
            return;
        };
        let allowed = t
            .parameter
            .as_ref()
            .map_or(a.parameter_type.to_string().is_empty(), |p| {
                &a.parameter_type == p.value_signature()
            });
        it.enabled = allowed && a.enabled;
        if hidden == "action-disabled" {
            it.visible = it.enabled;
        }
        if !allowed {
            return;
        }
        if let Some(s) = &a.state {
            if let Some(p) = &t.parameter {
                it.toggle = MenuToggle::Radio;
                it.toggle_state = i32::from(s == p);
            } else if let Ok(v) = bool::try_from(s.as_ref()) {
                it.toggle = MenuToggle::Checkmark;
                it.toggle_state = i32::from(v);
            }
        }
    }
    fn flatten(
        &mut self,
        x: usize,
        g: u32,
        m: u32,
        ns: &str,
        key: &str,
        depth: usize,
        parent: i32,
        items: &mut HashMap<i32, MenuItem>,
        targets: &mut HashMap<i32, Target>,
    ) {
        if depth > MAX_DEPTH {
            return;
        }
        let Some(es) = self.menus.get(&(x, g, m)).cloned() else {
            return;
        };
        for (i, e) in es.iter().enumerate() {
            let k = format!("{key}/{i}");
            if let Some((gg, mm)) = e.section {
                self.separator(parent, &format!("{k}<"), items);
                self.flatten(
                    x,
                    gg,
                    mm,
                    &e.namespace(ns),
                    &k,
                    depth + 1,
                    parent,
                    items,
                    targets,
                );
                self.separator(parent, &format!("{k}>"), items);
                continue;
            }
            if items.len() >= MAX_ITEMS {
                return;
            }
            let id = self.id(&k);
            let mut it = MenuItem {
                id,
                parent,
                label: e.str("label"),
                shortcut: shortcut(&e.str("accel")),
                icon_name: e
                    .attrs
                    .get("icon")
                    .map(|v| icon_name(v))
                    .unwrap_or_default(),
                ..Default::default()
            };
            let mut t = Target {
                action: qualified(ns, &e.str("action")),
                parameter: e.attrs.get("target").cloned(),
                ..Default::default()
            };
            self.apply_action(&mut it, e, &t);
            items.get_mut(&parent).unwrap().children.push(id);
            if let Some((gg, mm)) = e.submenu {
                let sub = e.namespace(ns);
                t.submenu_action = qualified(&sub, &e.str("submenu-action"));
                it.has_submenu = true;
                it.children_loaded = self.loaded[x].contains(&gg);
                items.insert(id, it);
                self.flatten(x, gg, mm, &sub, &k, depth + 1, id, items, targets);
            } else {
                items.insert(id, it);
            }
            targets.insert(id, t);
        }
    }
    fn separator(&mut self, parent: i32, key: &str, items: &mut HashMap<i32, MenuItem>) {
        if parent == 0 || items.len() >= MAX_ITEMS {
            return;
        }
        let id = self.id(key);
        items.insert(
            id,
            MenuItem {
                id,
                parent,
                separator: true,
                ..Default::default()
            },
        );
        items.get_mut(&parent).unwrap().children.push(id);
    }
}
fn same(a: &MenuItem, b: &MenuItem) -> bool {
    a.label == b.label
        && a.enabled == b.enabled
        && a.visible == b.visible
        && a.icon_name == b.icon_name
        && a.shortcut == b.shortcut
        && a.toggle == b.toggle
        && a.toggle_state == b.toggle_state
        && a.has_submenu == b.has_submenu
        && a.separator == b.separator
        && a.role == b.role
}
pub struct GtkMenu {
    this: Weak<Self>,
    bus: Connection,
    address: GtkMenuAddress,
    menus: [Option<Proxy>; 2],
    actions: HashMap<String, Proxy>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    matches: RefCell<Vec<Slot>>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    data: RefCell<Data>,
    signals: MenuSignals,
    loading: Cell<usize>,
    built: Cell<bool>,
    rebuild: Rc<Timer>,
    prepared_timer: Rc<Timer>,
    prepared: RefCell<BTreeSet<i32>>,
}
impl GtkMenu {
    pub fn new(ev: &Rc<EventLoop>, bus: &Connection, address: GtkMenuAddress) -> Rc<Self> {
        let menus = [&address.menubar_path, &address.app_menu_path]
            .map(|p| (!p.is_empty()).then(|| bus.proxy(&address.bus_name, p, MENUS)));
        let actions: HashMap<_, _> = [
            ("app", &address.application_path),
            ("win", &address.window_path),
        ]
        .into_iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(k, p)| (k.to_owned(), bus.proxy(&address.bus_name, p, ACTIONS)))
        .collect();
        let loading = menus.iter().flatten().count() + actions.len();
        let c = Rc::new_cyclic(|this| {
            let mut d = Data {
                next_id: 1,
                ..Default::default()
            };
            d.items.insert(
                0,
                MenuItem {
                    has_submenu: true,
                    ..Default::default()
                },
            );
            Self {
                this: this.clone(),
                bus: bus.clone(),
                address,
                menus,
                actions,
                endpoint: Default::default(),
                matches: Default::default(),
                calls: Default::default(),
                next: Cell::new(0),
                data: RefCell::new(d),
                signals: Default::default(),
                loading: Cell::new(loading),
                built: Cell::new(false),
                rebuild: Timer::new(ev),
                prepared_timer: Timer::new(ev),
                prepared: Default::default(),
            }
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        let w = c.this.clone();
        c.rebuild.set_single_shot(true);
        c.rebuild.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.rebuild_now();
            }
        });
        let w = c.this.clone();
        c.prepared_timer.set_single_shot(true);
        c.prepared_timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                for id in c.prepared.take() {
                    if c.item(id).is_some() {
                        c.signals.menu_updated.emit(id);
                    }
                }
            }
        });
        for (x, p) in c.menus.iter().enumerate() {
            if let Some(p) = p {
                let p = p.clone();
                let local = c.local();
                c.matches.borrow_mut().push(bus.spawn(async move {
                    let mut stream = p.signals(Some("Changed")).await.ok();
                    local.post(move |c| {
                        c.start(x, vec![0]);
                        c.completed(true);
                    });
                    if let Some(stream) = stream.as_mut() {
                        while let Some(m) = stream.next().await {
                            local.post(move |c| {
                                if let Ok(changes) = m.body().deserialize::<Changes>() {
                                    c.menus_changed(x, changes);
                                }
                            });
                        }
                    }
                }));
            }
        }
        for (k, p) in &c.actions {
            let p = p.clone();
            let k = k.clone();
            let local = c.local();
            c.matches.borrow_mut().push(bus.spawn(async move {
                let mut stream = p.signals(Some("Changed")).await.ok();
                let prefix = k.clone();
                local.post(move |c| {
                    c.describe(prefix);
                    c.completed(true);
                });
                if let Some(stream) = stream.as_mut() {
                    while let Some(m) = stream.next().await {
                        let k = k.clone();
                        local.post(move |c| {
                            if let Ok((removed, enabled, states, added)) = m.body().deserialize::<(
                                Vec<String>,
                                HashMap<String, bool>,
                                Properties,
                                Descriptions,
                            )>(
                            ) {
                                c.actions_changed(&k, removed, enabled, states, added);
                            }
                        });
                    }
                }
            }));
        }
        if loading == 0 {
            c.schedule();
        }
        c
    }
    pub fn address(&self) -> &GtkMenuAddress {
        &self.address
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    fn task<B, R>(
        &self,
        p: &Proxy,
        m: &str,
        b: B,
        done: impl FnOnce(&Self, Reply<R>) + Send + 'static,
    ) where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let id = self.next.get() + 1;
        self.next.set(id);
        let local = self.local();
        let slot = p.call_async(m, b, move |r| {
            local.post(move |c| {
                c.calls.borrow_mut().remove(&id);
                done(&c, r);
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
    fn schedule(&self) {
        if !self.rebuild.is_active() {
            let _ = self.rebuild.start_with(Duration::ZERO);
        }
    }
    fn completed(&self, initial: bool) {
        if initial {
            self.loading.set(self.loading.get() - 1);
        }
        self.schedule();
    }
    fn initial(&self) -> bool {
        let initial = !self.built.get();
        if initial {
            self.loading.set(self.loading.get() + 1);
        }
        initial
    }
    fn start(&self, x: usize, requested: Vec<u32>) {
        let mut groups = Vec::new();
        let mut d = self.data.borrow_mut();
        for g in requested {
            if d.subscribed[x].len() < MAX_GROUPS && d.subscribed[x].insert(g) {
                groups.push(g);
            }
        }
        drop(d);
        if groups.is_empty() {
            return;
        }
        let Some(p) = &self.menus[x] else { return };
        let initial = self.initial();
        self.task(p, "Start", (groups.clone(),), move |c, r: Reply<Menus>| {
            let mut linked = Vec::new();
            let mut d = c.data.borrow_mut();
            if let Ok(ms) = r {
                for (g, m, entries) in ms {
                    if !groups.contains(&g) {
                        continue;
                    }
                    let es: Vec<_> = entries
                        .into_iter()
                        .take(MAX_ITEMS)
                        .map(Entry::parse)
                        .collect();
                    linked.extend(es.iter().cloned());
                    d.menus.insert((x, g, m), es);
                }
            }
            d.loaded[x].extend(groups);
            drop(d);
            c.subscribe(x, &linked);
            c.completed(initial);
        });
    }
    fn subscribe(&self, x: usize, es: &[Entry]) {
        let d = self.data.borrow();
        let mut groups = Vec::new();
        for e in es {
            for (g, _) in [e.section, e.submenu].into_iter().flatten() {
                if !d.subscribed[x].contains(&g) && !groups.contains(&g) {
                    groups.push(g);
                }
            }
        }
        drop(d);
        self.start(x, groups);
    }
    fn describe(&self, prefix: String) {
        let initial = self.initial();
        let p = self.actions[&prefix].clone();
        self.task(&p, "DescribeAll", (), move |c, r: Reply<Descriptions>| {
            if let Ok(v) = r {
                c.data.borrow_mut().actions.insert(
                    prefix,
                    v.into_iter()
                        .take(MAX_ITEMS)
                        .map(|(k, v)| (k, v.into()))
                        .collect(),
                );
            }
            c.completed(initial);
        });
    }
    fn menus_changed(&self, x: usize, changes: Changes) {
        let mut d = self.data.borrow_mut();
        let mut linked = Vec::new();
        for (g, m, pos, rem, added) in changes {
            if !d.menus.contains_key(&(x, g, m)) && !d.loaded[x].contains(&g) {
                continue;
            }
            let es = d.menus.entry((x, g, m)).or_default();
            let at = (pos as usize).min(es.len());
            let count = (rem as usize).min(es.len() - at);
            es.drain(at..at + count);
            let ins: Vec<_> = added
                .into_iter()
                .take(MAX_ITEMS - es.len())
                .map(Entry::parse)
                .collect();
            linked.extend(ins.iter().cloned());
            es.splice(at..at, ins);
        }
        drop(d);
        self.subscribe(x, &linked);
        self.schedule();
    }
    fn actions_changed(
        &self,
        p: &str,
        removed: Vec<String>,
        enabled: HashMap<String, bool>,
        states: Properties,
        added: Descriptions,
    ) {
        let mut d = self.data.borrow_mut();
        let a = d.actions.entry(p.to_owned()).or_default();
        for name in removed {
            a.remove(&name);
        }
        for (k, v) in enabled {
            if let Some(a) = a.get_mut(&k) {
                a.enabled = v;
            }
        }
        for (k, v) in states {
            if let Some(a) = a.get_mut(&k) {
                a.state = Some(Rc::new(v));
            }
        }
        for (k, v) in added {
            if a.len() < MAX_ITEMS || a.contains_key(&k) {
                a.insert(k, v.into());
            }
        }
        drop(d);
        self.schedule();
    }
    fn rebuild_now(&self) {
        if self.loading.get() > 0 {
            return;
        }
        self.built.set(true);
        let mut d = self.data.borrow_mut();
        let mut items = HashMap::from([(
            0,
            MenuItem {
                has_submenu: true,
                children_loaded: true,
                ..Default::default()
            },
        )]);
        let mut targets = HashMap::new();
        if d.menus.get(&(1, 0, 0)).is_some_and(|v| !v.is_empty()) {
            let id = d.id("a");
            items.insert(
                id,
                MenuItem {
                    id,
                    parent: 0,
                    has_submenu: true,
                    children_loaded: true,
                    role: MenuRole::Application,
                    ..Default::default()
                },
            );
            items.get_mut(&0).unwrap().children.push(id);
            d.flatten(1, 0, 0, "", "a", 1, id, &mut items, &mut targets);
        }
        d.flatten(0, 0, 0, "", "m", 0, 0, &mut items, &mut targets);
        let (mut updated, mut changed) = (Vec::new(), Vec::new());
        for (id, it) in &items {
            if let Some(old) = d.items.get(id) {
                if old.children != it.children || old.children_loaded != it.children_loaded {
                    updated.push(*id);
                }
                if !same(old, it) {
                    changed.push(*id);
                }
            }
        }
        d.ids.retain(|_, id| items.contains_key(id));
        d.open.retain(|id| items.contains_key(id));
        d.items = items;
        d.targets = targets;
        drop(d);
        for id in changed {
            if self.item(id).is_some() {
                self.signals.item_changed.emit(id);
            }
        }
        updated.sort_unstable();
        for id in updated {
            if self.item(id).is_some() {
                self.signals.menu_updated.emit(id);
            }
        }
    }
    fn send<B>(&self, p: Proxy, method: &'static str, b: B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    let _ = p.send(method, &b).await;
                },
                "gtk-menu-event",
            )
            .detach();
    }
    fn set_state(&self, name: &str, state: bool) {
        if let Some((p, a)) = name.split_once('.') {
            if let Some(proxy) = self.actions.get(p) {
                self.send(
                    proxy.clone(),
                    "SetState",
                    (a.to_owned(), Value::from(state), Properties::new()),
                );
            }
        }
    }
}
impl MenuModel for GtkMenu {
    fn item(&self, id: i32) -> Option<MenuItem> {
        self.data.borrow().items.get(&id).cloned()
    }
    fn refresh(&self, id: i32) {
        self.prepare(id);
    }
    fn prepare(&self, id: i32) {
        if self.item(id).is_some_and(|it| it.children_loaded) {
            self.prepared.borrow_mut().insert(id);
            if !self.prepared_timer.is_active() {
                let _ = self.prepared_timer.start_with(Duration::ZERO);
            }
        }
    }
    fn opened(&self, id: i32) {
        self.data.borrow_mut().open.insert(id);
        if let Some(t) = self.data.borrow().targets.get(&id) {
            self.set_state(&t.submenu_action, true);
        }
    }
    fn closed(&self, id: i32) {
        self.data.borrow_mut().open.remove(&id);
        if let Some(t) = self.data.borrow().targets.get(&id) {
            self.set_state(&t.submenu_action, false);
        }
    }
    fn activate(&self, id: i32) {
        let Some(t) = self.data.borrow().targets.get(&id).cloned() else {
            return;
        };
        let Some((p, a)) = t.action.split_once('.') else {
            return;
        };
        let Some(proxy) = self.actions.get(p) else {
            return;
        };
        let mut params = Vec::new();
        if let Some(v) = t.parameter {
            let Ok(v) = v.try_clone() else { return };
            params.push(v);
        }
        self.send(
            proxy.clone(),
            "Activate",
            (a.to_owned(), params, Properties::new()),
        );
    }
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
impl Drop for GtkMenu {
    fn drop(&mut self) {
        for (x, p) in self.menus.iter().enumerate() {
            if let Some(p) = p {
                let groups: Vec<_> = self.data.borrow().subscribed[x].iter().copied().collect();
                if !groups.is_empty() {
                    self.send(p.clone(), "End", (groups,));
                }
            }
        }
    }
}
