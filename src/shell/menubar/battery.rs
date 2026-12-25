// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Battery presentation consumes the original framework BatteryStatus contract.
use crate::{
    ipc::local_dispatch::LocalEndpoint,
    shell::common::file_thread::{run_on_file_thread, write_settings},
};
use lawn_toolkit::base::{
    dbus::{Connection, Slot},
    event_loop::EventLoop,
    settings::Settings,
    signal::{Signal, Subscription},
    thread_pool::Job,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
};
pub trait BatteryStatus {
    fn is_available(&self) -> bool;
    fn on_battery(&self) -> bool;
    fn charge_percent(&self) -> i32;
    fn status_string(&self) -> String;
    fn changed(&self) -> &Signal<()>;
}
pub type StatusFactory = Rc<dyn Fn() -> Rc<dyn BatteryStatus>>;
pub struct Battery {
    this: Weak<Self>,
    path: PathBuf,
    status: RefCell<Option<Rc<dyn BatteryStatus>>>,
    status_sub: RefCell<Option<Subscription>>,
    factory: RefCell<Option<StatusFactory>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    show: Cell<bool>,
    show_set: Cell<bool>,
    load: RefCell<Option<Job>>,
    pub changed: Signal<()>,
    pub show_percentage_changed: Signal<()>,
}
impl Battery {
    pub fn new(
        ev: &Rc<EventLoop>,
        path: PathBuf,
        status: Option<Rc<dyn BatteryStatus>>,
    ) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            path: path.clone(),
            status: RefCell::new(status),
            status_sub: Default::default(),
            factory: Default::default(),
            endpoint: Default::default(),
            watch: Default::default(),
            show: Cell::new(false),
            show_set: Cell::new(false),
            load: Default::default(),
            changed: Default::default(),
            show_percentage_changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        c.subscribe();
        let w = c.this.clone();
        c.load.replace(Some(run_on_file_thread(
            ev,
            move || Settings::new(path).bool_value("MenuBar/BatteryPercentage", false),
            move |v| {
                if let Some(c) = w.upgrade() {
                    if !c.show_set.get() && c.show.replace(v) != v {
                        c.show_percentage_changed.emit(());
                    }
                }
            },
        )));
        c
    }
    fn subscribe(&self) {
        self.status_sub.borrow_mut().take();
        if let Some(s) = self.status.borrow().as_ref() {
            let w = self.this.clone();
            self.status_sub.replace(Some(s.changed().connect(move |_| {
                if let Some(c) = w.upgrade() {
                    c.changed.emit(());
                }
            })));
        }
    }
    pub fn follow_service(&self, bus: Option<Connection>, make: StatusFactory) {
        self.factory.replace(Some(make));
        let Some(bus) = bus else { return };
        let b = bus.clone();
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let _old = self.watch.replace(bus.spawn(async move {
            if let Ok(w) = b
                .watch_name("org.cutefish.Services", move |o| {
                    if !o.is_empty() {
                        l.post(|c| {
                            if let Some(f) = c.factory.borrow().clone() {
                                c.status.replace(Some(f()));
                                c.subscribe();
                                c.changed.emit(());
                            }
                        });
                    }
                })
                .await
            {
                let _w = w;
                std::future::pending::<()>().await;
            }
        }));
    }
    pub fn status(&self) -> Option<Rc<dyn BatteryStatus>> {
        self.status.borrow().clone()
    }
    pub fn is_available(&self) -> bool {
        self.status().is_some_and(|s| s.is_available())
    }
    pub fn on_battery(&self) -> bool {
        self.status().is_some_and(|s| s.on_battery())
    }
    pub fn charge_percent(&self) -> i32 {
        self.status().map_or(0, |s| s.charge_percent())
    }
    pub fn status_string(&self) -> String {
        self.status()
            .map_or_else(String::new, |s| s.status_string())
    }
    pub fn icon_source(&self, power_saver: bool) -> String {
        Self::icon_source_for(self.charge_percent(), self.on_battery(), power_saver)
    }
    pub fn icon_source_for(percent: i32, on_battery: bool, power_saver: bool) -> String {
        let range = if percent >= 95 {
            100
        } else if percent >= 5 {
            (percent + 5) / 10 * 10
        } else {
            0
        };
        format!(
            "battery-level-{range}{}{}-symbolic.svg",
            if !on_battery { "-charging" } else { "" },
            if power_saver && range > 0 {
                "-saver"
            } else {
                ""
            }
        )
    }
    pub fn show_percentage(&self) -> bool {
        self.show.get()
    }
    pub fn set_show_percentage(&self, v: bool) {
        self.show_set.set(true);
        if self.show.replace(v) == v {
            return;
        }
        write_settings(self.path.clone(), move |s| {
            s.set_bool("MenuBar/BatteryPercentage", v)
        });
        self.show_percentage_changed.emit(());
    }
}
