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
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    os::fd::{AsRawFd, RawFd},
    rc::Rc,
};

type DeferredEdit = Box<dyn FnOnce(&mut SurfaceHierarchy)>;
type FenceKey = (u64, RawFd); // commit sequence + owned fence fd, never a reused identity
struct Inner {
    tree: RefCell<SurfaceHierarchy>,
    event_loop: Rc<EventLoop>,
    watches: RefCell<BTreeMap<FenceKey, u64>>,
    fired: RefCell<BTreeSet<FenceKey>>,
    wake_posted: Cell<bool>,
    advance_after_borrow: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
    deferred: RefCell<VecDeque<DeferredEdit>>,
    deferred_posted: Cell<bool>,
    frame_started: Signal<f64>,
}

impl Inner {
    // Return whether a follow-up sweep could do work, even without a new fence event.
    fn sync_watches(self: &Rc<Self>) -> io::Result<bool> {
        let tree = self.tree.borrow();
        let work = tree.native_commit_work();
        let fences = work.fences;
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
        Ok(work.may_advance)
    }

    fn finish_deferred(self: &Rc<Self>) {
        let has_edits = !self.deferred.borrow().is_empty();
        if !has_edits && !self.advance_after_borrow.get() {
            return;
        }
        let Ok(mut tree) = self.tree.try_borrow_mut() else {
            // The outer read/mutation/advance will drain on releasing its
            // borrow. Do not spin a nested event loop by reposting.
            return;
        };
        let _client_work = ClientWorkScope::new();
        loop {
            let edit = self.deferred.borrow_mut().pop_front();
            match edit {
                Some(edit) => edit(&mut tree),
                None => break,
            }
        }
        drop(tree);
        if self.advance_after_borrow.replace(false) {
            self.post_advance();
        }
        if !has_edits {
            return;
        }
        match self.sync_watches() {
            Ok(true) => self.post_advance(),
            Ok(false) => (),
            Err(err) => {
                // Registration could fail only for a live Commit with a
                // fence. Preserve the deferred path's wake on watch failure.
                *self.last_error.borrow_mut() = Some(err);
                self.post_advance();
            }
        }
    }
    fn post_deferred(self: &Rc<Self>) {
        if self.deferred_posted.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        self.event_loop.post(move |_| {
            if let Some(this) = weak.upgrade() {
                this.deferred_posted.set(false);
                this.finish_deferred();
            }
        });
    }
    fn advance(self: &Rc<Self>) {
        let _client_work = ClientWorkScope::new();
        let Ok(mut tree) = self.tree.try_borrow_mut() else {
            // An observer may run a nested event-loop dispatch. The outer
            // operation still owns the tree; only it can make retry useful.
            self.advance_after_borrow.set(true);
            return;
        };
        tree.apply_ready_commits();
        drop(tree);
        self.finish_deferred();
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
            advance_after_borrow: Cell::new(false),
            last_error: RefCell::new(None),
            deferred: RefCell::default(),
            deferred_posted: Cell::new(false),
            frame_started: Signal::default(),
        }))
    }
    pub(crate) fn owner_loop(&self) -> std::rc::Weak<EventLoop> {
        Rc::downgrade(&self.0.event_loop)
    }
    pub fn same_instance(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// SurfaceId is scoped to its hierarchy. Verify a caller's already
    /// borrowed tree without attempting another RefCell borrow.
    pub(crate) fn owns_hierarchy(&self, tree: &SurfaceHierarchy) -> bool {
        std::ptr::eq(self.0.tree.as_ptr().cast_const(), tree)
    }

    pub fn read<T>(&self, read: impl FnOnce(&SurfaceHierarchy) -> T) -> T {
        let result = read(&self.0.tree.borrow());
        self.0.finish_deferred();
        result
    }
    pub fn try_read<T>(&self, read: impl FnOnce(&SurfaceHierarchy) -> T) -> io::Result<T> {
        let tree = self
            .0
            .tree
            .try_borrow()
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        let result = read(&tree);
        drop(tree);
        self.0.finish_deferred();
        Ok(result)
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
        self.0.finish_deferred();
        if self.0.sync_watches()? {
            self.0.post_advance();
        }
        Ok(result)
    }
    /// Native transport may safely dispatch only while the source tree can
    /// be mutably entered. Readiness is level triggered, so requests stay
    /// on the socket during a nested compositor operation.
    pub fn can_mutate_now(&self) -> bool {
        self.0.tree.try_borrow_mut().is_ok()
    }
    /// Destruction cannot be lost just because shutdown occurs during a
    /// nested scene callback. Keep the cleanup on this same dispatcher and
    /// drain immediately once its outer operation releases the tree.
    pub fn mutate_when_idle(&self, edit: impl FnOnce(&mut SurfaceHierarchy) + 'static) {
        self.0.deferred.borrow_mut().push_back(Box::new(edit));
        self.0.finish_deferred();
        if !self.0.deferred.borrow().is_empty() {
            self.0.post_deferred();
        }
    }
    /// Original Compositor::frameStarted, emitted outside the hierarchy
    /// borrow so source scene/WM animation observers can safely update it.
    pub fn frame_started(&self) -> &Signal<f64> {
        &self.0.frame_started
    }
    /// The source snapshots lifetime tokens because discarding presentation
    /// feedback can destroy arbitrary surfaces. Drain deferred destruction
    /// between individual surfaces.
    pub fn abandon_unsubmitted_presentation(
        &self,
        viewport: Rect,
        submission: &crate::render::presentation::PresentationSubmission,
    ) -> io::Result<()> {
        let ids = self.read(|tree| tree.surface_ids());
        for id in ids {
            self.mutate(|tree| tree.abandon_unsubmitted_presentation(id, viewport, submission))?;
        }
        Ok(())
    }
    /// Source Compositor::frameDiscarded restores each submitted callback
    /// for the discarded global generation. SurfaceIds remain lifetime safe.
    pub fn frame_discarded_all(&self, generation: u64) -> io::Result<()> {
        self.mutate(|tree| {
            restore_discarded_callbacks(tree, &[generation]);
        })
    }
    /// A destroyed output no longer dispatches its queued Discarded events.
    /// Restore only its exact tokens, including during a nested tree edit,
    /// then wake surviving heads for the newly pending source callbacks.
    pub(crate) fn discard_frames_when_idle(&self, generations: Vec<u64>) {
        if generations.is_empty() {
            return;
        }
        self.mutate_when_idle(move |tree| {
            if restore_discarded_callbacks(tree, &generations) {
                tree.schedule_repaint(false);
            }
        });
    }
    /// Snapshot live surface IDs before completing callbacks; callbacks that
    /// enqueue dispatcher edits may remove a different surface before its
    /// turn. Process each surface with a separate exclusive owner borrow.
    pub fn frame_drawn_all(&self, time_ms: u32, generation: u64) -> io::Result<()> {
        let ids = self.read(|tree| tree.surface_ids());
        for id in ids {
            self.mutate(|tree| {
                if let Some(surface) = tree.surface_mut(id) {
                    surface.frame_drawn(time_ms, generation);
                }
            })?;
        }
        Ok(())
    }
    pub fn watch_count(&self) -> usize {
        self.0.watches.borrow().len()
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.0.last_error.borrow_mut().take()
    }
}

fn restore_discarded_callbacks(tree: &mut SurfaceHierarchy, generations: &[u64]) -> bool {
    let mut restored = false;
    for id in tree.surface_ids() {
        if let Some(surface) = tree.surface_mut(id) {
            let before = surface.committed_frame_callback_count();
            for &generation in generations {
                surface.frame_discarded(generation);
            }
            restored |= surface.committed_frame_callback_count() > before;
        }
    }
    restored
}
