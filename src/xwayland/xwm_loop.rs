// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::setup's fd notifier and prepare hook, Xwm::after(0) and teardown.
//! No X server is spawned or global advertised when attaching a private WM fd.
use super::xwm_replies::ReplyPump;
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io,
    rc::Rc,
    time::Duration,
};
use x11rb::{errors::ConnectionError, protocol::Event};

pub struct XwmLoop {
    pump: Rc<ReplyPump>,
    ev: Rc<EventLoop>,
    watch: Cell<Option<u64>>,
    prepare: Cell<Option<u64>>,
    delayed: RefCell<BTreeSet<u64>>,
    event: Box<dyn Fn(&Event) -> Result<(), ConnectionError>>,
    roots: Box<dyn Fn()>,
    failed: Box<dyn Fn(io::Error)>,
}
impl XwmLoop {
    pub fn attach(
        pump: Rc<ReplyPump>,
        ev: Rc<EventLoop>,
        event: impl Fn(&Event) -> Result<(), ConnectionError> + 'static,
        roots: impl Fn() + 'static,
        failed: impl Fn(io::Error) + 'static,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new(Self {
            pump,
            ev,
            watch: Default::default(),
            prepare: Default::default(),
            delayed: Default::default(),
            event: Box::new(event),
            roots: Box::new(roots),
            failed: Box::new(failed),
        });
        let weak = Rc::downgrade(&this);
        let watch = this
            .ev
            .watch(this.pump.connection(), libc::EPOLLIN as u32, move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.drain()
                }
            })?;
        this.watch.set(Some(watch));
        let weak = Rc::downgrade(&this);
        this.prepare.set(Some(this.ev.add_prepare_hook(move |_| {
            if let Some(this) = weak.upgrade() {
                this.drain()
            }
        })));
        Ok(this)
    }
    fn drain(self: &Rc<Self>) {
        if self.watch.get().is_none() {
            return;
        }
        match self
            .pump
            .drain(&self.event, &self.roots)
            .map_err(io::Error::other)
            .and_then(|r| {
                if r.reschedule {
                    self.after_zero()
                } else {
                    Ok(())
                }
            }) {
            Ok(()) => {}
            Err(err) => {
                if let Some(id) = self.watch.take() {
                    self.ev.unwatch(id);
                }
                (self.failed)(err);
            }
        }
    }
    fn after_zero(self: &Rc<Self>) -> io::Result<()> {
        let weak = Rc::downgrade(self);
        let timer = Rc::new(Cell::new(0));
        let identity = timer.clone();
        let id = self.ev.start_timer(Duration::ZERO, false, move |_| {
            if let Some(this) = weak.upgrade() {
                this.delayed.borrow_mut().remove(&identity.get());
                this.drain();
            }
        })?;
        timer.set(id);
        self.delayed.borrow_mut().insert(id);
        Ok(())
    }
}
impl Drop for XwmLoop {
    fn drop(&mut self) {
        if let Some(id) = self.prepare.take() {
            self.ev.remove_prepare_hook(id);
        }
        if let Some(id) = self.watch.take() {
            self.ev.unwatch(id);
        }
        for id in self.delayed.get_mut().iter() {
            self.ev.unwatch(*id);
        }
    }
}
