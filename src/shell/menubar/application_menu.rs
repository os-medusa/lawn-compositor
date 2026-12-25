// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ApplicationMenu with optional session-bus import.
// Native Cutefish main menus are owned by their existing Surface/MenuModel.
use super::{app_menu_registrar::AppMenuRegistrar, dbus_menu::DBusMenu, gtk_menu::GtkMenu};
use crate::ipc::local_dispatch::LocalEndpoint;
use crate::{
    compositor::{
        menu_model::{GtkMenuAddress, MenuModel, MenuRole, plain_menu_label},
        sub_surface::SurfaceHierarchy,
    },
    shell::common::{task_manager::TaskManager, task_windows::*},
};
use lawn_toolkit::base::{
    dbus::{Connection, Slot},
    event_loop::EventLoop,
    i18n::tr,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::{Rc, Weak},
    time::Duration,
};

const PENDING_TIMEOUT: Duration = Duration::from_millis(250);
#[derive(Clone, Default)]
struct Address {
    gtk: GtkMenuAddress,
    service: String,
    path: String,
}
impl Address {
    fn key(&self) -> String {
        if self.gtk.has_menus() {
            let g = &self.gtk;
            [
                g.bus_name.as_str(),
                &g.menubar_path,
                &g.app_menu_path,
                &g.application_path,
                &g.window_path,
            ]
            .join("\n")
        } else if self.service.is_empty() || self.path.is_empty() {
            String::new()
        } else {
            format!("{}\n{}", self.service, self.path)
        }
    }
}
struct Import {
    menu: Rc<dyn MenuModel>,
    ready: bool,
    _subs: Vec<Subscription>,
}
pub struct ApplicationMenu {
    ev: Rc<EventLoop>,
    bus: RefCell<Option<Connection>>,
    registrar: RefCell<Option<Rc<AppMenuRegistrar>>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    imports: RefCell<HashMap<String, Import>>,
    watches: RefCell<HashMap<String, Slot>>,
    registrar_subs: RefCell<Vec<Subscription>>,
    pending_key: RefCell<String>,
    pending_title: RefCell<String>,
    pending_window: Cell<u64>,
    selected_window: Cell<u64>,
    selection_valid: Cell<bool>,
    pub(crate) selection_changed: Signal<()>,
    pending_timer: Rc<Timer>,
    pub activation_requested: Signal<i32>,
    this: Weak<Self>,
    tasks: Rc<TaskManager>,
    desktop: Cell<bool>,
    title: RefCell<String>,
    menu: RefCell<Option<Rc<dyn MenuModel>>>,
    shown: Cell<bool>,
    update_timer: Rc<Timer>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub switched: Signal<()>,
    pub title_changed: Signal<()>,
}
impl ApplicationMenu {
    pub fn new(ev: &Rc<EventLoop>, tasks: Rc<TaskManager>) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            bus: Default::default(),
            registrar: Default::default(),
            endpoint: Default::default(),
            imports: Default::default(),
            watches: Default::default(),
            registrar_subs: Default::default(),
            pending_key: Default::default(),
            pending_title: Default::default(),
            pending_window: Cell::new(0),
            selected_window: Cell::new(0),
            selection_valid: Cell::new(false),
            selection_changed: Default::default(),
            pending_timer: Timer::new(ev),
            activation_requested: Default::default(),
            tasks,
            desktop: Cell::new(false),
            title: RefCell::default(),
            menu: RefCell::default(),
            shown: Cell::new(false),
            update_timer: Timer::new(ev),
            subscriptions: RefCell::default(),
            switched: Signal::default(),
            title_changed: Signal::default(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this.pending_timer.set_single_shot(true);
        let weak = this.this.clone();
        this.pending_timer.on_timeout(move |_| {
            if let Some(c) = weak.upgrade() {
                if !c.pending_key.borrow().is_empty() {
                    let title = c.pending_title.borrow().clone();
                    let window = c.pending_window.get();
                    if c.pending_matches(window) {
                        c.commit(title, None, window);
                    } else {
                        c.schedule_update();
                    }
                }
            }
        });
        this.update_timer.set_single_shot(true);
        let weak = this.this.clone();
        this.update_timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update();
                this.prune_imports();
            }
        });
        let signals = this.windows().signals();
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.active_window_changed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_update();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.window_changed.connect(move |(id, changes)| {
                if let Some(this) = weak.upgrade() {
                    let relevant = TITLE_CHANGE
                        | APP_ID_CHANGE
                        | PID_CHANGE
                        | APPLICATION_MENU_CHANGE
                        | SKIP_TASKBAR_CHANGE;
                    if id == this.windows().active_window() && changes & relevant != 0 {
                        this.schedule_update();
                    }
                    if changes & (APPLICATION_MENU_CHANGE | SKIP_TASKBAR_CHANGE) != 0 {
                        this.prefetch(id);
                    }
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.window_added.connect(move |id| {
                if let Some(this) = weak.upgrade() {
                    this.prefetch(id);
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.window_removed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_update();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(this.tasks.window_entry_changed.connect(move |id| {
                if let Some(this) = weak.upgrade() {
                    if id == this.windows().active_window() {
                        this.schedule_update();
                    }
                }
            }));
        this.update();
        this
    }
    fn windows(&self) -> &Rc<dyn TaskWindows> {
        self.tasks.task_windows()
    }
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }
    pub fn menu(&self) -> Option<Rc<dyn MenuModel>> {
        self.menu.borrow().clone()
    }
    /// The external shell must not use the previous model while source
    /// selection is scheduled or an imported menu is still loading.
    pub(crate) fn settled_window(&self) -> Option<u64> {
        self.selection_valid
            .get()
            .then_some(self.selected_window.get())
    }
    pub fn set_desktop(&self, desktop: bool) {
        if self.desktop.replace(desktop) != desktop {
            self.schedule_update();
        }
    }
    pub fn retranslate(&self) {
        if self.desktop.get() {
            self.schedule_update();
        }
    }
    fn schedule_update(&self) {
        if self.selection_valid.replace(false) {
            self.selection_changed.emit(());
        }
        if !self.update_timer.is_active() {
            let _ = self.update_timer.start_with(Duration::ZERO);
        }
    }
    fn application_title(&self) -> String {
        if self.desktop.get() {
            return tr("Desktop");
        }
        let window = self.windows().active_window();
        let Some(client) = self
            .windows()
            .window(window)
            .filter(TaskWindow::is_task_list_window)
        else {
            return String::new();
        };
        if let Some(entry) = self.tasks.entry_for_window(window) {
            return entry.name.clone();
        }
        if let Some(menu) = client.main_menu {
            for id in menu.root().children {
                if let Some(item) = menu
                    .item(id)
                    .filter(|item| item.role == MenuRole::Application && !item.label.is_empty())
                {
                    return plain_menu_label(&item.label);
                }
            }
        }
        client.title
    }
    /// Source owner provides session transport and optional canonical registrar.
    /// Existing native-only callers continue to work without a bus connection.
    pub fn set_session_bus(
        &self,
        bus: Option<Connection>,
        registrar: Option<Rc<AppMenuRegistrar>>,
    ) {
        self.registrar_subs.borrow_mut().clear();
        self.registrar.replace(registrar.clone());
        self.watches.borrow_mut().clear();
        self.imports.borrow_mut().clear();
        self.pending_timer.stop();
        self.pending_key.borrow_mut().clear();
        self.bus.replace(bus);
        if let Some(r) = registrar {
            let w = self.this.clone();
            let a = r.window_registered.connect(move |(_, service, path)| {
                if let Some(c) = w.upgrade() {
                    c.import_for(Address {
                        service,
                        path,
                        ..Default::default()
                    });
                    c.schedule_update();
                }
            });
            let w = self.this.clone();
            let b = r.window_unregistered.connect(move |_| {
                if let Some(c) = w.upgrade() {
                    c.schedule_update();
                }
            });
            self.registrar_subs.replace(vec![a, b]);
        }
        for id in self.windows().windows() {
            self.prefetch(id);
        }
        self.schedule_update();
    }
    fn address_of(&self, id: u64) -> Address {
        let Some(w) = self.windows().window(id) else {
            return Default::default();
        };
        let mut a = Address {
            gtk: w.gtk_menu,
            service: w.menu_service,
            path: w.menu_path,
        };
        if a.key().is_empty() && w.pid > 0 {
            if let Some(r) = self.registrar.borrow().as_ref() {
                a.service = r.service_for_pid(w.pid as u32);
                a.path = r.path_for_pid(w.pid as u32);
            }
        }
        a
    }
    fn prefetch(&self, id: u64) {
        if let Some(w) = self
            .windows()
            .window(id)
            .filter(TaskWindow::is_task_list_window)
        {
            self.import_for(Address {
                gtk: w.gtk_menu,
                service: w.menu_service,
                path: w.menu_path,
            });
        }
    }
    fn import_for(&self, a: Address) -> Option<(String, Rc<dyn MenuModel>, bool)> {
        let key = a.key();
        if key.is_empty() {
            return None;
        }
        let bus = self.bus.borrow().as_ref()?.clone();
        if let Some(i) = self.imports.borrow().get(&key) {
            return Some((key, i.menu.clone(), i.ready));
        }
        let (service, m): (String, Rc<dyn MenuModel>) = if a.gtk.has_menus() {
            (a.gtk.bus_name.clone(), GtkMenu::new(&self.ev, &bus, a.gtk))
        } else {
            (
                a.service.clone(),
                DBusMenu::new(&self.ev, &bus, &a.service, &a.path),
            )
        };
        let w = self.this.clone();
        let k = key.clone();
        let u = m.signals().menu_updated.connect(move |id| {
            if let Some(c) = w.upgrade() {
                c.on_imported(&k, id);
            }
        });
        let w = self.this.clone();
        let weak = Rc::downgrade(&m);
        let r = m.signals().activation_requested.connect(move |id| {
            if let (Some(c), Some(m)) = (w.upgrade(), weak.upgrade()) {
                if c.menu().is_some_and(|s| Rc::ptr_eq(&s, &m))
                    && m.item(id).is_some_and(|i| i.parent == 0)
                {
                    c.activation_requested.emit(id);
                }
            }
        });
        self.imports.borrow_mut().insert(
            key.clone(),
            Import {
                menu: m.clone(),
                ready: false,
                _subs: vec![u, r],
            },
        );
        if !self.watches.borrow().contains_key(&service) {
            let proxy = self.endpoint.borrow().as_ref().unwrap().proxy();
            let b = bus.clone();
            let s = service.clone();
            let slot = bus.spawn(async move {
                if let Ok(watch) = b
                    .watch_name(&s.clone(), move |owner| {
                        if owner.is_empty() {
                            let s = s.clone();
                            proxy.post(move |c| c.drop_service(&s));
                        }
                    })
                    .await
                {
                    // The returned watch owns its executor task; hold it until this import owner leaves.
                    let _watch = watch;
                    std::future::pending::<()>().await;
                }
            });
            self.watches.borrow_mut().insert(service, slot);
        }
        Some((key, m, false))
    }
    fn on_imported(&self, key: &str, id: i32) {
        let menu = {
            let mut imports = self.imports.borrow_mut();
            let Some(i) = imports.get_mut(key) else {
                return;
            };
            if i.menu.item(id).is_none() {
                return;
            }
            if id == 0 {
                i.ready = true;
            }
            i.menu.clone()
        };
        for child in menu.item(id).unwrap().children {
            if menu
                .item(child)
                .is_some_and(|v| v.has_submenu && !v.children_loaded && v.children.is_empty())
            {
                menu.prepare(child);
            }
        }
        if id == 0 && *self.pending_key.borrow() == key {
            self.commit_pending();
        }
    }
    fn drop_service(&self, service: &str) {
        let prefix = format!("{service}\n");
        let keys: Vec<_> = self
            .imports
            .borrow()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        let mut gone = Vec::new();
        for k in keys {
            if *self.pending_key.borrow() == k {
                self.pending_key.borrow_mut().clear();
            }
            if let Some(i) = self.imports.borrow_mut().remove(&k) {
                gone.push(i);
            }
        }
        let shown = self.menu();
        if shown.is_some_and(|m| gone.iter().any(|i| Rc::ptr_eq(&i.menu, &m))) {
            let previous = self.menu.take();
            self.switched.emit(());
            drop(previous);
        }
        drop(gone);
        self.watches.borrow_mut().remove(service);
    }
    fn prune_imports(&self) {
        let used: HashSet<_> = self
            .windows()
            .windows()
            .into_iter()
            .map(|i| self.address_of(i).key())
            .collect();
        let shown = self.menu();
        let pending = self.pending_key.borrow().clone();
        self.imports.borrow_mut().retain(|key, v| {
            used.contains(key)
                || shown.as_ref().is_some_and(|m| Rc::ptr_eq(m, &v.menu))
                || *key == pending
        });
    }
    fn update(&self) {
        let previous = self.pending_key.take();
        self.pending_timer.stop();
        let window = self.windows().active_window();
        let title = self.application_title();
        if self.desktop.get() || title.is_empty() {
            self.commit(title, None, window);
            return;
        }
        if let Some(m) = self
            .windows()
            .window(self.windows().active_window())
            .and_then(|w| w.main_menu)
        {
            self.commit(title, Some(m), window);
            return;
        }
        let Some((key, menu, ready)) =
            self.import_for(self.address_of(self.windows().active_window()))
        else {
            self.commit(title, None, window);
            return;
        };
        if ready {
            self.commit(title, Some(menu), window);
            return;
        }
        self.pending_title.replace(title.clone());
        self.pending_window.set(window);
        self.pending_key.replace(key.clone());
        let _ = self.pending_timer.start_with(PENDING_TIMEOUT);
        if key == previous && *self.title.borrow() != title {
            // Keep selection invalid while this import is still pending.
            self.commit(title, None, window);
            self.selection_valid.set(false);
            self.selection_changed.emit(());
        }
    }
    fn pending_matches(&self, window: u64) -> bool {
        window == self.windows().active_window()
            && !self.desktop.get()
            && self
                .windows()
                .window(window)
                .is_some_and(|w| w.main_menu.is_none())
            && self.address_of(window).key() == *self.pending_key.borrow()
    }
    fn commit_pending(&self) {
        let window = self.pending_window.get();
        if !self.pending_matches(window) {
            self.schedule_update();
            return;
        }
        let key = self.pending_key.take();
        self.pending_timer.stop();
        let m = self.imports.borrow().get(&key).map(|i| i.menu.clone());
        if let Some(menu) = m {
            let title = self.pending_title.borrow().clone();
            self.commit(title, Some(menu), window);
        }
    }
    fn commit(&self, title: String, menu: Option<Rc<dyn MenuModel>>, window: u64) {
        let selection_changed =
            self.selected_window.replace(window) != window || !self.selection_valid.get();
        self.selection_valid.set(true);
        let shown = !title.is_empty();
        let same = match (&*self.menu.borrow(), &menu) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        if shown == self.shown.get() && same {
            if *self.title.borrow() != title {
                self.title.replace(title);
                self.title_changed.emit(());
            }
            if selection_changed {
                self.selection_changed.emit(());
            }
            return;
        }
        self.title.replace(title);
        self.shown.set(shown);
        // The source retains the previous native menu until switched observers
        // finish closing views. Keep the previous Rc through the signal.
        let previous = self.menu.replace(menu);
        self.switched.emit(());
        if selection_changed {
            self.selection_changed.emit(());
        }
        drop(previous);
    }
    fn active_task(&self) -> Option<u64> {
        let id = self.windows().active_window();
        self.windows()
            .window(id)
            .filter(TaskWindow::is_task_list_window)
            .map(|_| id)
    }
    pub fn quit_application(&self, t: &mut SurfaceHierarchy) {
        if let Some(id) = self.active_task() {
            self.windows().quit_application(t, id);
        }
    }
    pub fn hide_application(&self, t: &mut SurfaceHierarchy) {
        if !self.desktop.get() {
            if let Some(id) = self.active_task() {
                self.windows().hide_application(t, id);
            }
        }
    }
    pub fn hide_other_applications(&self, t: &mut SurfaceHierarchy) {
        let keep = if self.desktop.get() {
            0
        } else {
            self.active_task().unwrap_or(0)
        };
        self.windows().hide_other_applications(t, keep);
    }
}
