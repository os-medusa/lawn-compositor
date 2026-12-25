// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::dbus_menu::{DBusMenu, Properties};
use crate::{
    ipc::local_dispatch::LocalEndpoint,
    shell::common::{file_thread::run_on_file_thread, task_manager::TaskManager},
};
use futures_lite::StreamExt;
use lawn_toolkit::{
    base::{
        dbus::{Connection, Proxy, Slot},
        event_loop::EventLoop,
        signal::{Signal, Subscription},
        thread_pool::Job,
        timer::Timer,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Component, Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure};
pub type IconExists = Rc<dyn Fn(&str, &str) -> bool>;
const INTERFACE: &str = "org.kde.StatusNotifierItem";
const MAX_PIXMAP_SIDE: i32 = 4096;
const MAX_PIXMAPS: usize = 16;
type RawPixmap = (i32, i32, Vec<u8>);
#[derive(Default)]
struct Model {
    app_id: String,
    title: String,
    tool_tip: String,
    icon_name: String,
    theme_path: String,
    pixmaps: Vec<Rc<Bitmap<'static>>>,
    application_icon: String,
    item_is_menu: bool,
    passive: bool,
    menu: Option<Rc<DBusMenu>>,
}
pub struct StatusNotifierItem {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    id: String,
    service: String,
    proxy: Proxy,
    tasks: Option<Rc<TaskManager>>,
    icon_exists: IconExists,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    timer: Rc<Timer>,
    refreshing: Cell<bool>,
    needs_refresh: Cell<bool>,
    data: RefCell<Model>,
    decode: RefCell<Option<Job>>,
    apps: RefCell<Option<Subscription>>,
    pub changed: Signal<()>,
}
fn v<T: TryFrom<OwnedValue>>(p: &Properties, k: &str) -> Option<T> {
    p.get(k)?.try_clone().ok()?.try_into().ok()
}
fn property(p: &Properties, k: &str) -> String {
    v::<OwnedObjectPath>(p, k)
        .map(|p| p.to_string())
        .or_else(|| v(p, k))
        .unwrap_or_default()
}
fn normalized(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let mut out = PathBuf::new();
    for c in Path::new(path).components() {
        match c {
            Component::CurDir => (),
            Component::ParentDir => {
                if out.file_name().is_some_and(|n| n != "..") {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            _ => out.push(c.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        return ".".into();
    }
    out.to_string_lossy().into_owned()
}
fn decode(raws: Vec<RawPixmap>) -> Vec<Bitmap<'static>> {
    raws.into_iter()
        .filter_map(|(w, h, bytes)| {
            let mut bmp = Bitmap::new(w, h, Format::Argb32Premultiplied);
            if bmp.is_null() {
                return None;
            }
            for (y, src) in bytes
                .chunks_exact(w as usize * 4)
                .take(h as usize)
                .enumerate()
            {
                for (x, p) in src.chunks_exact(4).enumerate() {
                    let a = p[0] as u32;
                    let premul = |v: u8| (v as u32 * a + 127) / 255;
                    bmp.set_pixel(
                        x as i32,
                        y as i32,
                        (a << 24) | (premul(p[1]) << 16) | (premul(p[2]) << 8) | premul(p[3]),
                    );
                }
            }
            Some(bmp)
        })
        .collect()
}
impl StatusNotifierItem {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        id: String,
        tasks: Option<Rc<TaskManager>>,
        icon_exists: IconExists,
    ) -> Rc<Self> {
        let (service, path) = id
            .split_once('/')
            .filter(|(s, _)| !s.is_empty())
            .map(|(s, p)| (s.to_owned(), format!("/{p}")))
            .unwrap_or_default();
        let proxy = Proxy::new(bus.clone(), &service, &path, INTERFACE);
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            bus,
            id,
            service,
            proxy,
            tasks,
            icon_exists,
            endpoint: Default::default(),
            watch: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            timer: Timer::new(ev),
            refreshing: Cell::new(false),
            needs_refresh: Cell::new(false),
            data: Default::default(),
            decode: Default::default(),
            apps: Default::default(),
            changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        let w = c.this.clone();
        c.timer.set_single_shot(true);
        c.timer.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.perform_refresh();
            }
        });
        if let Some(bus) = &c.bus {
            if !c.service.is_empty() {
                let p = c.proxy.clone();
                let l = c.endpoint.borrow().as_ref().unwrap().proxy();
                let _old = c.watch.replace(bus.spawn(async move {
                    let mut ss = p.signals(None).await.ok();
                    l.post(|c| c.refresh());
                    if let Some(s) = ss.as_mut() {
                        while let Some(m) = s.next().await {
                            if matches!(
                                m.header().member().map(|m| m.as_str()),
                                Some(
                                    "NewTitle"
                                        | "NewIcon"
                                        | "NewAttentionIcon"
                                        | "NewOverlayIcon"
                                        | "NewToolTip"
                                        | "NewStatus"
                                )
                            ) {
                                l.post(|c| c.refresh());
                            }
                        }
                    }
                }));
            }
        }
        if let Some(t) = &c.tasks {
            let w = c.this.clone();
            c.apps
                .replace(Some(t.application_source().changed().connect(move |_| {
                    if let Some(c) = w.upgrade() {
                        if c.data.borrow().icon_name.is_empty()
                            && c.data.borrow().pixmaps.is_empty()
                        {
                            c.refresh();
                        }
                    }
                })));
        }
        c
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn title(&self) -> String {
        self.data.borrow().title.clone()
    }
    pub fn tool_tip(&self) -> String {
        self.data.borrow().tool_tip.clone()
    }
    pub fn icon_name(&self) -> String {
        self.data.borrow().icon_name.clone()
    }
    pub fn icon_theme_path(&self) -> String {
        self.data.borrow().theme_path.clone()
    }
    pub fn pixmaps(&self) -> Vec<Rc<Bitmap<'static>>> {
        self.data.borrow().pixmaps.clone()
    }
    pub fn application_icon(&self) -> String {
        self.data.borrow().application_icon.clone()
    }
    pub fn item_is_menu(&self) -> bool {
        self.data.borrow().item_is_menu
    }
    pub fn is_passive(&self) -> bool {
        self.data.borrow().passive
    }
    pub fn menu(&self) -> Option<Rc<DBusMenu>> {
        self.data.borrow().menu.clone()
    }
    pub fn refresh(&self) {
        if self.proxy.is_valid() && !self.service.is_empty() && !self.timer.is_active() {
            let _ = self.timer.start_with(Duration::from_millis(10));
        }
    }
    fn perform_refresh(&self) {
        if self.refreshing.replace(true) {
            self.needs_refresh.set(true);
            return;
        }
        let Some(bus) = &self.bus else {
            self.refreshing.set(false);
            return;
        };
        let p = self.proxy.clone();
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let id = self.next.get();
        self.next.set(id + 1);
        let slot = bus.spawn(async move {
            let r = p.get_all().await;
            l.post(move |c| {
                c.calls.borrow_mut().remove(&id);
                c.refreshing.set(false);
                if c.needs_refresh.replace(false) {
                    c.perform_refresh();
                } else if let Ok(p) = r {
                    c.apply(p.into_iter().collect());
                }
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
    fn by_name(&self, name: &str, path: &str) -> String {
        if name.is_empty() {
            return String::new();
        }
        if !path.is_empty() && !name.contains('/') {
            for suffix in [".png", ".svg"] {
                let file = Path::new(path).join(format!("{name}{suffix}"));
                if file.is_file() {
                    return file.to_string_lossy().into_owned();
                }
            }
        }
        if (self.icon_exists)(name, path) {
            return name.into();
        }
        if !name.ends_with("-symbolic") {
            let s = format!("{name}-symbolic");
            if (self.icon_exists)(&s, path) {
                return s;
            }
        }
        String::new()
    }
    fn apply(&self, p: Properties) {
        let mut d = self.data.borrow_mut();
        d.theme_path = normalized(&property(&p, "IconThemePath"));
        d.title = property(&p, "Title");
        d.app_id = property(&p, "Id");
        d.item_is_menu = v(&p, "ItemIsMenu").unwrap_or(false);
        d.passive = property(&p, "Status") == "Passive";
        d.icon_name = self.by_name(&property(&p, "IconName"), &d.theme_path);
        if d.icon_name.is_empty() {
            d.icon_name = self.by_name(&d.app_id, &d.theme_path);
        }
        d.tool_tip = p
            .get("ToolTip")
            .and_then(|v| v.try_clone().ok()?.try_into().ok())
            .and_then(|s: Structure<'static>| {
                <(String, Vec<RawPixmap>, String, String)>::try_from(s).ok()
            })
            .map(|(_, _, title, _)| title)
            .unwrap_or_default();
        let pixmaps = v::<Vec<RawPixmap>>(&p, "IconPixmap").unwrap_or_default();
        let has = !pixmaps.is_empty();
        if !has {
            self.decode.borrow_mut().take();
            d.pixmaps.clear();
        }
        if d.menu.is_none() {
            let path = property(&p, "Menu");
            if !path.is_empty() && !path.starts_with("/NO_DBUSMENU") {
                if let Some(bus) = &self.bus {
                    d.menu = Some(DBusMenu::new(&self.ev, bus, &self.service, &path));
                }
            }
        }
        drop(d);
        if has {
            let raws: Vec<_> = pixmaps
                .into_iter()
                .filter(|(w, h, b)| {
                    *w > 0
                        && *h > 0
                        && *w <= MAX_PIXMAP_SIDE
                        && *h <= MAX_PIXMAP_SIDE
                        && b.len() >= (*w as usize) * (*h as usize) * 4
                })
                .take(MAX_PIXMAPS)
                .collect();
            let w = self.this.clone();
            self.decode.replace(Some(run_on_file_thread(
                &self.ev,
                move || decode(raws),
                move |images| {
                    if let Some(c) = w.upgrade() {
                        c.data.borrow_mut().pixmaps = images.into_iter().map(Rc::new).collect();
                        if c.data.borrow().pixmaps.is_empty() {
                            c.look_up_application_icon();
                        }
                        c.changed.emit(());
                    }
                },
            )));
        } else {
            self.look_up_application_icon();
        }
        self.changed.emit(());
    }
    fn look_up_application_icon(&self) {
        let (Some(bus), Some(_)) = (&self.bus, &self.tasks) else {
            self.data.borrow_mut().application_icon.clear();
            return;
        };
        if self.service.is_empty() {
            self.data.borrow_mut().application_icon.clear();
            return;
        }
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let p = bus.proxy(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        );
        let id = self.next.get();
        self.next.set(id + 1);
        let slot = p.call_async(
            "GetConnectionUnixProcessID",
            (self.service.clone(),),
            move |r: lawn_toolkit::base::dbus::Reply<u32>| {
                l.post(move |c| {
                    c.calls.borrow_mut().remove(&id);
                    let app = c.data.borrow().app_id.clone();
                    let icon = r
                        .ok()
                        .and_then(|pid| c.tasks.as_ref()?.resolve_process(&app, pid as i64, &app))
                        .map(|e| {
                            if e.icon.starts_with('/') {
                                e.icon.clone()
                            } else {
                                c.by_name(&e.icon, "")
                            }
                        })
                        .unwrap_or_default();
                    if c.data.borrow().application_icon != icon {
                        c.data.borrow_mut().application_icon = icon;
                        c.changed.emit(());
                    }
                });
            },
        );
        self.calls.borrow_mut().insert(id, slot);
    }
    fn send<B>(&self, m: &'static str, b: B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        if let Some(bus) = &self.bus {
            let p = self.proxy.clone();
            bus.native()
                .executor()
                .spawn(
                    async move {
                        let _ = p.send(m, &b).await;
                    },
                    "status-item-action",
                )
                .detach();
        }
    }
    pub fn activate(&self, x: i32, y: i32) {
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let id = self.next.get();
        self.next.set(id + 1);
        let slot = self.proxy.call_async(
            "Activate",
            (x, y),
            move |_: lawn_toolkit::base::dbus::Reply<()>| {
                l.post(move |c| {
                    c.calls.borrow_mut().remove(&id);
                });
            },
        );
        self.calls.borrow_mut().insert(id, slot);
    }
    pub fn secondary_activate(&self, x: i32, y: i32) {
        self.send("SecondaryActivate", (x, y));
    }
    pub fn scroll(&self, delta: i32, orientation: &str) {
        self.send("Scroll", (delta, orientation.to_owned()));
    }
    pub fn request_context_menu(&self, x: i32, y: i32) {
        self.send("ContextMenu", (x, y));
    }
}
