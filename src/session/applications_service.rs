// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    wm::quit_all::{Outcome, QuitAll},
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
};
use std::{cell::RefCell, rc::Rc};
use zbus::fdo;
pub const SERVICE: &str = "org.cutefish.Applications1";
pub const PATH: &str = "/org/cutefish/Applications1";
type Reply = (String, String);
type ResultSender = async_channel::Sender<Reply>;
fn shutdown() -> fdo::Error {
    fdo::Error::Failed("Compositor is shutting down".into())
}

pub struct ApplicationsService {
    quit_all: Rc<QuitAll>,
    dispatcher: SurfaceDispatcher,
    set_ending: Option<Rc<dyn Fn(bool)>>,
    bus: Option<Connection>,
    object: RefCell<Option<Object<Wire>>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    pending: RefCell<Vec<ResultSender>>,
}
impl ApplicationsService {
    pub fn new(
        ev: &EventLoop,
        quit_all: Rc<QuitAll>,
        dispatcher: SurfaceDispatcher,
        set_ending: Option<Rc<dyn Fn(bool)>>,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            quit_all,
            dispatcher,
            set_ending,
            bus,
            object: RefCell::default(),
            endpoint: RefCell::default(),
            pending: RefCell::default(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else { return false };
        let wire = Wire {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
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
    fn request(self: &Rc<Self>, reply: ResultSender) {
        self.pending.borrow_mut().push(reply);
        let weak = Rc::downgrade(self);
        self.dispatcher.mutate_when_idle(move |tree| {
            let Some(this) = weak.upgrade() else { return };
            if this.quit_all.is_running() || this.pending.borrow().is_empty() {
                return;
            }
            if let Some(ending) = &this.set_ending {
                ending(true);
            }
            let weak = Rc::downgrade(&this);
            if !this.quit_all.start(tree, move |_, result| {
                let Some(this) = weak.upgrade() else { return };
                let outcome = match result.outcome {
                    Outcome::Quit => "quit",
                    Outcome::Cancelled => "cancelled",
                    Outcome::Unresponsive => "unresponsive",
                };
                if result.outcome != Outcome::Quit
                    && let Some(ending) = &this.set_ending
                {
                    ending(false);
                }
                for tx in this.pending.take() {
                    let _ = tx.try_send((outcome.to_owned(), result.application_id.clone()));
                }
            }) {
                if let Some(ending) = &this.set_ending {
                    ending(false);
                }
                this.pending.take();
            }
        });
    }
}
impl Drop for ApplicationsService {
    fn drop(&mut self) {
        self.pending.get_mut().clear();
        if let Some(object) = self.object.take()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.release_name(SERVICE));
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
struct Wire {
    local: LocalProxy<ApplicationsService>,
}
#[zbus::interface(name = "org.cutefish.Applications1")]
impl Wire {
    #[zbus(out_args("result", "applicationId"))]
    async fn quit_all(&self) -> fdo::Result<(String, String)> {
        let (tx, rx) = async_channel::bounded(1);
        self.local
            .call(move |s| s.request(tx))
            .await
            .ok_or_else(shutdown)?;
        rx.recv().await.map_err(|_| shutdown())
    }
}
