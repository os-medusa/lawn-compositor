// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Exact org.cutefish.Launchpad contract, on a host-supplied connection only.
use super::Launchpad;
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
};
use std::rc::Rc;
struct Wire {
    local: LocalProxy<Launchpad>,
}
impl Wire {
    async fn dispatch(
        &self,
        action: impl FnOnce(Rc<Launchpad>) + Send + 'static,
    ) -> zbus::fdo::Result<()> {
        self.local
            .call(action)
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("Launchpad unavailable".into()))
    }
}
#[zbus::interface(name = "org.cutefish.Launchpad")]
impl Wire {
    #[zbus(name = "show")]
    async fn show(&self) -> zbus::fdo::Result<()> {
        self.dispatch(|a| a.show()).await
    }
    #[zbus(name = "hide")]
    async fn hide(&self) -> zbus::fdo::Result<()> {
        self.dispatch(|a| a.hide()).await
    }
    #[zbus(name = "toggle")]
    async fn toggle(&self) -> zbus::fdo::Result<()> {
        self.dispatch(|a| a.toggle()).await
    }
}
pub(super) struct Service {
    connection: Connection,
    object: Option<Object<Wire>>,
    _endpoint: LocalEndpoint<Launchpad>,
}
impl Service {
    pub(super) fn register(
        a: &Rc<Launchpad>,
        ev: &Rc<EventLoop>,
        connection: &Connection,
    ) -> Option<Self> {
        let endpoint = LocalEndpoint::register(a, ev);
        let object = async_io::block_on(Object::publish(
            connection,
            Launchpad::OBJECT,
            Wire {
                local: endpoint.proxy(),
            },
        ))
        .ok()?;
        // Toolkit request_name uses exactly the source DoNotQueue flag.
        if !async_io::block_on(connection.request_name(Launchpad::SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return None;
        }
        Some(Self {
            connection: connection.clone(),
            object: Some(object),
            _endpoint: endpoint,
        })
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        if let Some(object) = self.object.take() {
            let _ = async_io::block_on(object.unpublish());
        }
        let _ = async_io::block_on(self.connection.release_name(Launchpad::SERVICE));
    }
}
