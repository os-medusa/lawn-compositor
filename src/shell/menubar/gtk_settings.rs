// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_toolkit::base::dbus::{Connection, Object};
use std::cell::RefCell;
const SERVICE: &str = "org.gtk.Settings";
const PATH: &str = "/org/gtk/Settings";
pub const MODULES: &str = "appmenu-gtk-module";
struct Wire;
#[zbus::interface(name = "org.gtk.Settings")]
impl Wire {
    #[zbus(property)]
    fn modules(&self) -> &str {
        MODULES
    }
}
pub struct GtkSettings {
    bus: Option<Connection>,
    object: RefCell<Option<Object<Wire>>>,
}
impl GtkSettings {
    pub fn new(bus: Option<Connection>) -> Self {
        Self {
            bus,
            object: Default::default(),
        }
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else { return false };
        let Ok(o) = async_io::block_on(Object::publish(bus, PATH, Wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(o.unpublish());
            return false;
        }
        self.object.replace(Some(o));
        true
    }
}
impl Drop for GtkSettings {
    fn drop(&mut self) {
        if self.object.get_mut().is_some() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE));
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Ready;
    #[zbus::interface(name = "org.lawn.Ready")]
    impl Ready {
        fn ping(&self) -> bool {
            true
        }
    }
    #[test]
    fn original_modules_property_is_available_on_private_peer() {
        let (s, c) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let s = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.11")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        // Start the actual object dispatcher before dynamically publishing
        // an interface. A P2P Channel has no bus broker/name-acquisition roundtrip
        // to synchronize its initial ObjectServer dispatch. Use the same
        // Ready endpoint convention as the existing display service peer test.
        let ready = async_io::block_on(c.native().call_method(
            Some(":1.10"),
            "/org/lawn/Ready",
            Some("org.lawn.Ready"),
            "Ping",
            &(),
        ))
        .unwrap();
        assert!(ready.body().deserialize::<bool>().unwrap());
        let settings = GtkSettings::new(Some(s));
        assert!(settings.register_service());
        let message = async_io::block_on(c.native().call_method(
            Some(":1.10"),
            PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(SERVICE, "Modules"),
        ))
        .unwrap();
        let v: zbus::zvariant::OwnedValue = message.body().deserialize().unwrap();
        assert_eq!(String::try_from(v).unwrap(), MODULES);
    }
}
