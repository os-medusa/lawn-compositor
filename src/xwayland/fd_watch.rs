// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/fd_watch.h.
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::Cell,
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    rc::Rc,
};

/// A disabled watch is *unregistered*, rather than registered with mask zero;
/// EPOLLHUP would otherwise keep waking up the compositor. The watch and FD
/// are dropped in this order. The transfer may share the FD via Rc, without
/// accidentally extending the lifetime of an open file description.
pub struct FdWatch {
    event_loop: Rc<EventLoop>,
    fd: Rc<OwnedFd>,
    events: u32,
    ready: Rc<dyn Fn()>,
    id: Cell<Option<u64>>,
}
impl FdWatch {
    pub fn new(
        event_loop: Rc<EventLoop>,
        fd: Rc<OwnedFd>,
        events: u32,
        ready: Rc<dyn Fn()>,
    ) -> Self {
        Self {
            event_loop,
            fd,
            events,
            ready,
            id: Cell::new(None),
        }
    }
    pub fn is_enabled(&self) -> bool {
        self.id.get().is_some()
    }
    pub fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        if enabled == self.is_enabled() {
            return Ok(());
        }
        if enabled {
            let ready = self.ready.clone();
            let id = self
                .event_loop
                .watch(self.fd.as_fd(), self.events, move |_, _| {
                    let callback = ready.clone();
                    callback();
                })?;
            self.id.set(Some(id));
        } else if let Some(id) = self.id.take() {
            self.event_loop.unwatch(id);
        }
        Ok(())
    }
}
impl AsFd for FdWatch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}
impl Drop for FdWatch {
    fn drop(&mut self) {
        let _ = self.set_enabled(false);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[test]
    fn disabled_hangup_does_not_wake_and_callback_may_destroy_watch() {
        let ev = EventLoop::new().unwrap();
        let (r, w) = rustix::pipe::pipe().unwrap();
        let count = Rc::new(Cell::new(0));
        let hits = count.clone();
        let owner: Rc<RefCell<Option<FdWatch>>> = Rc::new(RefCell::new(None));
        let weak = Rc::downgrade(&owner);
        *owner.borrow_mut() = Some(FdWatch::new(
            ev.clone(),
            Rc::new(r),
            libc::EPOLLIN as u32,
            Rc::new(move || {
                hits.set(hits.get() + 1);
                weak.upgrade().unwrap().borrow_mut().take();
            }),
        ));
        drop(w);
        ev.dispatch().unwrap();
        assert_eq!(count.get(), 0);
        owner.borrow().as_ref().unwrap().set_enabled(true).unwrap();
        owner.borrow().as_ref().unwrap().set_enabled(false).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(count.get(), 0);
        owner.borrow().as_ref().unwrap().set_enabled(true).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(count.get(), 1);
        assert!(owner.borrow().is_none());
        ev.dispatch().unwrap();
        assert_eq!(count.get(), 1);
    }
}
