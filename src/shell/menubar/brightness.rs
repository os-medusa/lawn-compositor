// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Slot},
    event_loop::EventLoop,
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};
const SERVICE: &str = "org.cutefish.Services";
const PATH: &str = "/org/cutefish/Services/Brightness";
const INTERFACE: &str = "org.cutefish.Services.Brightness";
fn send(bus: &Option<Connection>, proxy: &Proxy, method: &'static str, value: i32) {
    if let Some(b) = bus {
        let p = proxy.clone();
        b.native()
            .executor()
            .spawn(
                async move {
                    let _ = p.send(method, &(value,)).await;
                },
                "brightness",
            )
            .detach();
    }
}
pub struct Brightness {
    bus: Option<Connection>,
    proxy: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Vec<Slot>>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    value: Cell<i32>,
    enabled: Cell<bool>,
    pub value_changed: Signal<()>,
    pub enabled_changed: Signal<()>,
}
impl Brightness {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        Self::new_inner(ev, bus, SERVICE)
    }
    fn new_inner(ev: &Rc<EventLoop>, bus: Option<Connection>, destination: &str) -> Rc<Self> {
        let c = Rc::new(Self {
            proxy: Proxy::new(bus.clone(), destination, PATH, INTERFACE),
            bus,
            endpoint: Default::default(),
            watch: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            value: Cell::new(0),
            enabled: Cell::new(false),
            value_changed: Default::default(),
            enabled_changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        if let Some(b) = &c.bus {
            let p = c.proxy.clone();
            let l = c.endpoint.borrow().as_ref().unwrap().proxy();
            let s = b.spawn(async move {
                if let Ok(mut stream) = p.signals(Some("brightnessChanged")).await {
                    while stream.next().await.is_some() {
                        l.post(|c| c.refresh());
                    }
                }
            });
            c.watch.borrow_mut().push(s);
            let l = c.endpoint.borrow().as_ref().unwrap().proxy();
            let b2 = b.clone();
            c.watch.borrow_mut().push(b.spawn(async move {
                if let Ok(w) = b2
                    .watch_name(SERVICE, move |owner| {
                        if !owner.is_empty() {
                            l.post(|c| c.refresh());
                        }
                    })
                    .await
                {
                    let _w = w;
                    std::future::pending::<()>().await;
                }
            }));
        }
        c
    }
    pub fn value(&self) -> i32 {
        self.value.get()
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }
    pub fn set_value(&self, v: i32) {
        send(&self.bus, &self.proxy, "setValue", v);
    }
    fn refresh(&self) {
        let Some(b) = &self.bus else { return };
        let id = self.next.get();
        self.next.set(id + 1);
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let p = self.proxy.clone();
        let slot = b.spawn(async move {
            let r = p.get_all().await;
            l.post(move |c| {
                c.calls.borrow_mut().remove(&id);
                if let Ok(v) = r {
                    let value = v
                        .get("brightness")
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or_default();
                    let enabled = v
                        .get("brightnessEnabled")
                        .and_then(|v| bool::try_from(v).ok())
                        .unwrap_or_default();
                    if c.value.replace(value) != value {
                        c.value_changed.emit(());
                    }
                    if c.enabled.replace(enabled) != enabled {
                        c.enabled_changed.emit(());
                    }
                }
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
}
const KP: &str = "/org/freedesktop/UPower/KbdBacklight";
const KI: &str = "org.freedesktop.UPower.KbdBacklight";
pub struct KeyboardBrightness {
    bus: Option<Connection>,
    proxy: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    value: Cell<i32>,
    maximum: Cell<i32>,
    pub value_changed: Signal<()>,
    pub maximum_changed: Signal<()>,
    pub changed_by_firmware: Signal<()>,
}
impl KeyboardBrightness {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        Self::new_inner(ev, bus, "org.freedesktop.UPower")
    }
    fn new_inner(ev: &Rc<EventLoop>, bus: Option<Connection>, service: &str) -> Rc<Self> {
        let c = Rc::new(Self {
            proxy: Proxy::new(bus.clone(), service, KP, KI),
            bus,
            endpoint: Default::default(),
            watch: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            value: Cell::new(0),
            maximum: Cell::new(0),
            value_changed: Default::default(),
            maximum_changed: Default::default(),
            changed_by_firmware: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        if let Some(b) = &c.bus {
            let p = c.proxy.clone();
            let l = c.endpoint.borrow().as_ref().unwrap().proxy();
            let _old = c.watch.replace(b.spawn(async move {
                let mut s = p.signals(Some("BrightnessChangedWithSource")).await.ok();
                l.post(|c| c.refresh());
                if let Some(s) = s.as_mut() {
                    while let Some(m) = s.next().await {
                        if let Ok((v, source)) = m.body().deserialize::<(i32, String)>() {
                            l.post(move |c| c.on_value(v, &source));
                        }
                    }
                }
            }));
        }
        c
    }
    pub fn value(&self) -> i32 {
        self.value.get()
    }
    pub fn maximum(&self) -> i32 {
        self.maximum.get()
    }
    pub fn is_available(&self) -> bool {
        self.maximum.get() > 0
    }
    pub fn set_value(&self, v: i32) {
        if self.is_available() {
            send(
                &self.bus,
                &self.proxy,
                "SetBrightness",
                v.clamp(0, self.maximum()),
            );
        }
    }
    fn on_value(&self, v: i32, source: &str) {
        if self.value.replace(v) != v {
            self.value_changed.emit(());
        }
        if source == "internal" {
            self.changed_by_firmware.emit(());
        }
    }
    fn query(&self, m: &'static str, done: impl FnOnce(&Self, Option<i32>) + Send + 'static) {
        let id = self.next.get();
        self.next.set(id + 1);
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let slot = self
            .proxy
            .call_async(m, (), move |r: lawn_toolkit::base::dbus::Reply<i32>| {
                l.post(move |c| {
                    c.calls.borrow_mut().remove(&id);
                    done(&c, r.ok());
                });
            });
        self.calls.borrow_mut().insert(id, slot);
    }
    fn refresh(&self) {
        self.query("GetMaxBrightness", |c, v| {
            if let Some(max) = v.filter(|v| *v > 0) {
                c.maximum.set(max);
                c.maximum_changed.emit(());
                c.query("GetBrightness", |c, v| {
                    if let Some(v) = v {
                        c.on_value(v, "");
                    }
                });
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    struct Keyboard(Arc<Mutex<Vec<i32>>>);
    #[zbus::interface(name = "org.freedesktop.UPower.KbdBacklight")]
    impl Keyboard {
        fn get_max_brightness(&self) -> i32 {
            3
        }
        fn get_brightness(&self) -> i32 {
            1
        }
        fn set_brightness(&self, v: i32) {
            self.0.lock().unwrap().push(v);
        }
    }
    struct Screen(Arc<Mutex<Vec<i32>>>);
    #[zbus::interface(name = "org.cutefish.Services.Brightness")]
    impl Screen {
        #[zbus(property, name = "brightness")]
        fn brightness(&self) -> i32 {
            71
        }
        #[zbus(property, name = "brightnessEnabled")]
        fn brightness_enabled(&self) -> bool {
            true
        }
        #[zbus(name = "setValue")]
        fn set_value(&self, v: i32) {
            self.0.lock().unwrap().push(v);
        }
    }
    #[test]
    fn synthetic_brightness_properties_backlight_limits_and_firmware_source() {
        let ev = EventLoop::new().unwrap();
        let key = Arc::new(Mutex::new(vec![]));
        let screen = Arc::new(Mutex::new(vec![]));
        let k = key.clone();
        let s = screen.clone();
        let (client, exporter) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let exp = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.20")
                .unwrap()
                .serve_at(KP, Keyboard(k))
                .unwrap()
                .serve_at(PATH, Screen(s))
                .unwrap()
                .build()
                .await
                .unwrap();
            let cli = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.21")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(cli), Connection::from_native(exp))
        });
        let kb = KeyboardBrightness::new_inner(&ev, Some(client.clone()), ":1.20");
        let b = Brightness::new_inner(&ev, Some(client), ":1.20");
        b.refresh();
        let wait = |f: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(5);
            while !f() {
                ev.dispatch().unwrap();
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait(&|| kb.is_available() && kb.value() == 1 && b.is_enabled());
        assert_eq!(b.value(), 71);
        b.set_value(90);
        kb.set_value(9);
        kb.set_value(-1);
        wait(&|| key.lock().unwrap().len() == 2 && screen.lock().unwrap().len() == 1);
        assert_eq!(&*screen.lock().unwrap(), &[90]);
        assert!(key.lock().unwrap().contains(&0) && key.lock().unwrap().contains(&3));
        let n = Rc::new(Cell::new(0));
        let k = n.clone();
        let _sub = kb.changed_by_firmware.connect(move |_| k.set(k.get() + 1));
        async_io::block_on(exporter.emit_signal(
            KP,
            KI,
            "BrightnessChangedWithSource",
            &(2i32, "internal"),
        ))
        .unwrap();
        wait(&|| n.get() == 1 && kb.value() == 2);
        async_io::block_on(exporter.emit_signal(
            KP,
            KI,
            "BrightnessChangedWithSource",
            &(3i32, "external"),
        ))
        .unwrap();
        wait(&|| kb.value() == 3);
        assert_eq!(n.get(), 1);
    }
}
