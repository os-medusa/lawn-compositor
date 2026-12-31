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
    #[cfg(test)]
    watch_syncs: Cell<usize>,
}

impl Inner {
    // Return whether a follow-up sweep could do work, even without a new fence event.
    fn sync_watches(self: &Rc<Self>) -> io::Result<bool> {
        #[cfg(test)]
        self.watch_syncs.set(self.watch_syncs.get() + 1);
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
            #[cfg(test)]
            watch_syncs: Cell::new(0),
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
    /// Read-only observers must not report the intermediate tree before
    /// queued source-owner mutations have drained.
    pub(crate) fn observation_idle(&self) -> bool {
        self.can_mutate_now() && self.0.deferred.borrow().is_empty()
    }
    /// Observation must not drain edits or post work as try_read does.
    /// Refuse even another reader: only the unborrowed, settled source is
    /// eligible for an advisory geometry snapshot.
    pub(crate) fn try_observe<T>(&self, read: impl FnOnce(&SurfaceHierarchy) -> T) -> Option<T> {
        if !self.0.deferred.borrow().is_empty() {
            return None;
        }
        let tree = self.0.tree.try_borrow_mut().ok()?;
        Some(read(&tree))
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
            tree.restore_discarded_callbacks(&[generation]);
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
            if tree.restore_discarded_callbacks(&generations) {
                tree.schedule_repaint(false);
            }
        });
    }
    /// Surface IDs are monotonic. Freeze the original range but select each
    /// remaining callback owner live: an earlier callback can remove a
    /// surface or assign a callback to a later existing ID.
    pub fn frame_drawn_all(&self, time_ms: u32, generation: u64) -> io::Result<()> {
        let Some((mut id, end)) = self.read(SurfaceHierarchy::live_surface_bounds) else {
            return Ok(());
        };
        // Keep the first dispatch boundary even if its surface has no
        // callback. It drains deferred work, maintains the fence watches and
        // preserves the original borrow/registration error ordering.
        loop {
            self.mutate(|tree| {
                if let Some(surface) = tree.surface_mut(id) {
                    surface.frame_drawn(time_ms, generation);
                }
            })?;
            let next = self
                .0
                .tree
                .borrow()
                .callback_owner_after(id, end, generation);
            let Some(next) = next else {
                break;
            };
            id = next;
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

#[cfg(test)]
mod callback_owner_tests {
    use super::*;
    use crate::{
        compositor::{shm_pool::ShmPool, sub_surface::SurfaceId, surface::SurfaceBuffer},
        render::texture::PixelFormat,
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::{Point, Size};

    fn setup() -> (Scene, SurfaceDispatcher, Rc<dyn SurfaceBuffer>) {
        let scene = Scene::default();
        scene.set_size(Size::new(400, 400));
        let dispatcher =
            SurfaceDispatcher::with_surface_container(EventLoop::new().unwrap(), scene.root());
        let fd =
            rustix::fs::memfd_create("callback-owner", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 16).unwrap();
        let pool = ShmPool::create(fd, 16).unwrap();
        let buffer = Rc::new(
            pool.create_buffer(Size::new(2, 2), 0, 8, PixelFormat::Bgra8888)
                .unwrap(),
        );
        (scene, dispatcher, buffer)
    }

    fn attach(tree: &mut SurfaceHierarchy, buffer: &Rc<dyn SurfaceBuffer>) -> SurfaceId {
        let id = tree.create_surface();
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(buffer), Point::default());
        tree.commit(id);
        id
    }

    fn submit(
        tree: &mut SurfaceHierarchy,
        id: SurfaceId,
        generation: u64,
        callback: impl FnOnce(Option<u32>) + 'static,
    ) {
        tree.surface_mut(id)
            .unwrap()
            .request_frame_callback(callback);
        tree.commit(id);
        tree.frame_submitted(id, generation);
        assert_ne!(
            tree.surface(id).unwrap().in_flight_frame_callback_count(),
            0
        );
    }

    #[test]
    fn drawn_dispatch_only_synchronizes_active_callback_owners() {
        let (_scene, dispatcher, buffer) = setup();
        let calls = Rc::new(Cell::new(None));
        dispatcher
            .mutate(|tree| {
                let mut last = attach(tree, &buffer);
                for _ in 1..128 {
                    last = attach(tree, &buffer);
                }
                let calls = calls.clone();
                submit(tree, last, 7, move |time| calls.set(time));
            })
            .unwrap();

        dispatcher.read(|_| {
            assert_eq!(
                dispatcher.frame_drawn_all(1, 7).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        });
        assert_eq!(calls.get(), None);
        let before = dispatcher.0.watch_syncs.get();
        dispatcher.frame_drawn_all(42, 7).unwrap();
        assert_eq!(calls.get(), Some(42));
        // One initial maintenance boundary, one actual later owner, not
        // one full fence watch scan for each of the 128 live surfaces.
        assert_eq!(dispatcher.0.watch_syncs.get() - before, 2);
        let before = dispatcher.0.watch_syncs.get();
        dispatcher.frame_drawn_all(43, 7).unwrap();
        assert_eq!(dispatcher.0.watch_syncs.get() - before, 1);
    }

    #[test]
    fn drawn_dispatch_preserves_live_later_ids_and_snapshot_end() {
        let (_scene, dispatcher, buffer) = setup();
        let events = Rc::new(RefCell::new(Vec::new()));
        let record = |name: &'static str| {
            let events = events.clone();
            move |time| events.borrow_mut().push((name, time))
        };
        dispatcher
            .mutate(|tree| {
                let first = attach(tree, &buffer);
                let deleted = attach(tree, &buffer);
                let later = attach(tree, &buffer);
                let reassigned = attach(tree, &buffer);
                let d = dispatcher.clone();
                let events = events.clone();
                let buffer = buffer.clone();
                submit(tree, first, 7, move |time| {
                    events.borrow_mut().push(("first", time));
                    d.mutate_when_idle(move |tree| {
                        let record = |name: &'static str| {
                            let events = events.clone();
                            move |time| events.borrow_mut().push((name, time))
                        };
                        tree.destroy_surface(deleted);
                        submit(tree, later, 7, record("later"));
                        submit(tree, reassigned, 8, record("moved newer"));
                        // Same generation, but the first ID was already
                        // visited and the new ID was not in the original range.
                        submit(tree, first, 7, record("first again"));
                        let new = attach(tree, &buffer);
                        submit(tree, new, 7, record("new"));
                    });
                });
                submit(tree, deleted, 7, record("deleted"));
                submit(tree, reassigned, 7, record("moved older"));
            })
            .unwrap();

        dispatcher.frame_drawn_all(42, 7).unwrap();
        assert_eq!(
            *events.borrow(),
            [("first", Some(42)), ("deleted", None), ("later", Some(42))]
        );
        dispatcher.frame_drawn_all(43, 7).unwrap();
        dispatcher.frame_drawn_all(44, 8).unwrap();
        assert_eq!(
            *events.borrow(),
            [
                ("first", Some(42)),
                ("deleted", None),
                ("later", Some(42)),
                ("first again", Some(43)),
                ("new", Some(43)),
                ("moved older", Some(44)),
                ("moved newer", Some(44)),
            ]
        );
    }

    #[test]
    fn discarded_generations_restore_only_owned_callbacks_in_order() {
        let (_scene, dispatcher, buffer) = setup();
        let events = Rc::new(RefCell::new(Vec::new()));
        let record = |name: &'static str| {
            let events = events.clone();
            move |time| events.borrow_mut().push((name, time))
        };
        let (first, second) = dispatcher
            .mutate(|tree| {
                let first = attach(tree, &buffer);
                let second = attach(tree, &buffer);
                submit(tree, first, 7, record("first"));
                submit(tree, second, 8, record("second"));
                tree.surface_mut(first)
                    .unwrap()
                    .request_frame_callback(record("new pending"));
                tree.commit(first);
                (first, second)
            })
            .unwrap();
        let wakes = Rc::new(Cell::new(0));
        let observed = wakes.clone();
        let _repaint = dispatcher.read(|tree| {
            tree.repaint_needed
                .connect(move |_| observed.set(observed.get() + 1))
        });

        dispatcher.frame_discarded_all(6).unwrap();
        dispatcher.discard_frames_when_idle(vec![6, 6]);
        dispatcher.frame_drawn_all(40, 6).unwrap();
        assert!(events.borrow().is_empty());
        assert_eq!(wakes.get(), 0);
        dispatcher.frame_discarded_all(7).unwrap();
        dispatcher.discard_frames_when_idle(vec![8, 8, 6]);
        assert_eq!(wakes.get(), 1);
        dispatcher.discard_frames_when_idle(vec![7, 8]);
        assert_eq!(wakes.get(), 1);
        dispatcher.read(|tree| {
            assert_eq!(
                tree.surface(first)
                    .unwrap()
                    .committed_frame_callback_count(),
                2
            );
            assert_eq!(
                tree.surface(second)
                    .unwrap()
                    .committed_frame_callback_count(),
                1
            );
            assert_eq!(
                tree.surface(first)
                    .unwrap()
                    .in_flight_frame_callback_count(),
                0
            );
            assert_eq!(
                tree.surface(second)
                    .unwrap()
                    .in_flight_frame_callback_count(),
                0
            );
        });
        dispatcher.frame_drawn_all(41, 7).unwrap();
        dispatcher.frame_drawn_all(41, 8).unwrap();
        assert!(events.borrow().is_empty());
        dispatcher
            .mutate(|tree| {
                tree.frame_submitted(first, 9);
                tree.frame_submitted(second, 9);
            })
            .unwrap();
        dispatcher.frame_drawn_all(42, 9).unwrap();
        assert_eq!(
            *events.borrow(),
            [
                ("first", Some(42)),
                ("new pending", Some(42)),
                ("second", Some(42)),
            ]
        );
    }
}
