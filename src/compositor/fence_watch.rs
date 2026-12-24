// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/surface.cc (FenceWatch, holdCommit)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Integrates Surface held commits with the pinned Toolkit's native epoll loop.
//! Every pending acquire fence is watched once. When signalled, its level-
//! triggered watch is removed even if an older commit still blocks the tree.
use super::sub_surface::SurfaceHierarchy;
use crate::core::client_work::ClientWorkScope;
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::{AsRawFd, RawFd},
    rc::Rc,
};

type FenceKey = (u64, RawFd); // commit sequence + owned fence fd, never a reused identity
struct Inner {
    tree: RefCell<SurfaceHierarchy>,
    event_loop: Rc<EventLoop>,
    watches: RefCell<BTreeMap<FenceKey, u64>>,
    fired: RefCell<BTreeSet<FenceKey>>,
    wake_posted: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
}

impl Inner {
    fn sync_watches(self: &Rc<Self>) -> io::Result<()> {
        let tree = self.tree.borrow();
        let fences: Vec<_> = tree.pending_fences().collect();
        let active: BTreeSet<_> = fences
            .iter()
            .map(|(sequence, fd)| (*sequence, fd.as_raw_fd()))
            .collect();
        // Do not filter already-signalled fds before registration: a fence may
        // become readable between the readiness check and this scan. Remember
        // the ones whose callback actually fired until the owning request
        // removes them, so a newer fence behind an older one cannot rearm.
        self.fired.borrow_mut().retain(|key| active.contains(key));
        let remove: Vec<_> = self
            .watches
            .borrow()
            .keys()
            .filter(|key| !active.contains(key))
            .copied()
            .collect();
        for key in remove {
            if let Some(id) = self.watches.borrow_mut().remove(&key) {
                self.event_loop.unwatch(id);
            }
        }
        for (sequence, fd) in fences {
            let key = (sequence, fd.as_raw_fd());
            if self.watches.borrow().contains_key(&key) || self.fired.borrow().contains(&key) {
                continue;
            }
            let weak = Rc::downgrade(self);
            let id =
                self.event_loop
                    .watch(fd, libc::EPOLLIN as u32, move |event_loop, _events| {
                        let Some(this) = weak.upgrade() else {
                            return;
                        };
                        // Level-triggered: once readable, do not continuously wake on
                        // a newer signalled fence behind an older request.
                        if let Some(id) = this.watches.borrow_mut().remove(&key) {
                            event_loop.unwatch(id);
                        }
                        this.fired.borrow_mut().insert(key);
                        this.advance();
                    })?;
            self.watches.borrow_mut().insert(key, id);
        }
        Ok(())
    }

    fn advance(self: &Rc<Self>) {
        let _client_work = ClientWorkScope::new();
        let Ok(mut tree) = self.tree.try_borrow_mut() else {
            // An observer may run a nested event-loop dispatch. The outer
            // operation still owns the tree; advance on the next loop turn.
            self.post_advance();
            return;
        };
        tree.apply_ready_commits();
        drop(tree);
        if let Err(err) = self.sync_watches() {
            *self.last_error.borrow_mut() = Some(err);
        }
    }

    fn post_advance(self: &Rc<Self>) {
        if self.wake_posted.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        self.event_loop.post(move |_| {
            if let Some(this) = weak.upgrade() {
                this.wake_posted.set(false);
                this.advance();
            }
        });
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        for (_, id) in std::mem::take(self.watches.get_mut()) {
            self.event_loop.unwatch(id);
        }
    }
}

/// Single-threaded owner for protocol dispatch and the native event loop.
/// Pending requests and role destruction are routed through mutate(), so
/// watches cannot outlive their owned fences. SurfaceObserver callbacks use
/// the &mut SurfaceHierarchy supplied to them for synchronous reentry. A
/// nested dispatcher mutation is rejected rather than panicking; a nested
/// fence wake is deferred to the next loop turn.
#[derive(Clone)]
pub struct SurfaceDispatcher(Rc<Inner>);
impl SurfaceDispatcher {
    pub fn new(event_loop: Rc<EventLoop>) -> Self {
        Self::from_hierarchy(event_loop, SurfaceHierarchy::default())
    }
    pub fn with_surface_container(
        event_loop: Rc<EventLoop>,
        container: &crate::scene::node::NodeView,
    ) -> Self {
        Self::from_hierarchy(
            event_loop,
            SurfaceHierarchy::with_surface_container(container),
        )
    }
    fn from_hierarchy(event_loop: Rc<EventLoop>, hierarchy: SurfaceHierarchy) -> Self {
        Self(Rc::new(Inner {
            tree: RefCell::new(hierarchy),
            event_loop,
            watches: RefCell::default(),
            fired: RefCell::default(),
            wake_posted: Cell::new(false),
            last_error: RefCell::new(None),
        }))
    }
    pub fn read<T>(&self, read: impl FnOnce(&SurfaceHierarchy) -> T) -> T {
        read(&self.0.tree.borrow())
    }
    pub fn try_read<T>(&self, read: impl FnOnce(&SurfaceHierarchy) -> T) -> io::Result<T> {
        let tree = self
            .0
            .tree
            .try_borrow()
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        Ok(read(&tree))
    }
    /// Watch installation errors are returned; the commit remains held and
    /// never samples client storage because a watch failed. Detach wakeup is
    /// posted, matching the original destruction/protocol request boundary.
    pub fn mutate<T>(&self, edit: impl FnOnce(&mut SurfaceHierarchy) -> T) -> io::Result<T> {
        let _client_work = ClientWorkScope::new();
        let mut tree = self
            .0
            .tree
            .try_borrow_mut()
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        let result = edit(&mut tree);
        drop(tree);
        self.0.sync_watches()?;
        if self.0.tree.borrow().has_held_commits() {
            self.0.post_advance();
        }
        Ok(result)
    }
    pub fn watch_count(&self) -> usize {
        self.0.watches.borrow().len()
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.0.last_error.borrow_mut().take()
    }
}
