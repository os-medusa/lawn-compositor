// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use crate::{
    core::logging::{LogLevel, cf_input},
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
    settings::Settings,
};
use std::{cell::RefCell, rc::Rc};
use zbus::object_server::Interface;

/// Source's shared session-bus export: publish object, acquire service name,
/// release the acquired name and object at teardown. Typed Toolkit/zbus
/// interface handles the actual vtable, signatures and introspection.
pub(super) struct DBusExport<I: Interface, T: 'static> {
    connection: Connection,
    service: &'static str,
    path: &'static str,
    object: Option<Object<I>>,
    _endpoint: LocalEndpoint<T>,
}
impl<I: Interface, T: 'static> DBusExport<I, T> {
    pub(super) fn publish(
        state: &Rc<T>,
        ev: &Rc<EventLoop>,
        connection: Connection,
        service: &'static str,
        path: &'static str,
        what: &str,
        make: impl FnOnce(LocalProxy<T>) -> I,
    ) -> Option<Self> {
        let endpoint = LocalEndpoint::register(state, ev);
        let object =
            match async_io::block_on(Object::publish(&connection, path, make(endpoint.proxy()))) {
                Ok(object) => object,
                Err(_) => {
                    warn(format!("Cannot export {what}"));
                    return None;
                }
            };
        if !async_io::block_on(connection.request_name(service)).unwrap_or(false) {
            warn(format!("Cannot register {what}: {service} is taken"));
            let _ = async_io::block_on(object.unpublish());
            return None;
        }
        Some(Self {
            connection,
            service,
            path,
            object: Some(object),
            _endpoint: endpoint,
        })
    }
    pub(super) fn emit_signal(&self, member: &str) {
        let _ =
            async_io::block_on(
                self.connection
                    .emit_signal(self.path, self.service, member, &()),
            );
    }
}
impl<I: Interface, T: 'static> Drop for DBusExport<I, T> {
    fn drop(&mut self) {
        let _ = async_io::block_on(self.connection.release_name(self.service));
        if let Some(object) = self.object.take() {
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
pub(super) async fn local<T: 'static, R: Send + 'static>(
    proxy: &LocalProxy<T>,
    action: impl FnOnce(Rc<T>) -> R + Send + 'static,
) -> zbus::fdo::Result<R> {
    proxy
        .call(action)
        .await
        .ok_or_else(|| zbus::fdo::Error::Failed("Settings service is no longer available".into()))
}
pub(super) fn warn(message: impl AsRef<str>) {
    cf_input().log(LogLevel::Warning, |log| {
        log.append(message.as_ref());
    });
}
pub(super) fn persist(
    settings: &RefCell<Settings>,
    what: &str,
    update: impl FnOnce(&mut Settings),
) {
    let mut settings = settings.borrow_mut();
    update(&mut settings);
    if settings.sync().is_err() {
        warn(format!(
            "Cannot persist {what} to {}",
            settings.path().display()
        ));
    }
}
