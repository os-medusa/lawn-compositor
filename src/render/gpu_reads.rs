// SPDX-License-Identifier: BSD-3-Clause
//! Keeps imported images alive across asynchronous GL commands. A KMS flip,
//! a failed swap, cancellation or a timestamp is not a GL completion proof.
use super::sync_fence::{FenceStatus, SyncFence};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

type Images<T> = BTreeMap<usize, Rc<T>>;
struct Pending<T> {
    images: Images<T>,
    proof: SyncFence,
    wake: Option<(Weak<EventLoop>, u64)>,
}
impl<T> Pending<T> {
    fn disarm(&mut self) {
        if let Some((ev, id)) = self.wake.take() {
            if let Some(ev) = ev.upgrade() {
                ev.unwatch(id);
            }
        }
    }
}
struct Batches<T> {
    next: Cell<u64>,
    pending: RefCell<BTreeMap<u64, Pending<T>>>,
}
impl<T> Default for Batches<T> {
    fn default() -> Self {
        Self {
            next: Cell::new(0),
            pending: RefCell::default(),
        }
    }
}

pub(super) struct GpuReads<T> {
    active: Images<T>,
    batches: Rc<Batches<T>>,
}
impl<T: 'static> Default for GpuReads<T> {
    fn default() -> Self {
        Self {
            active: Images::default(),
            batches: Rc::default(),
        }
    }
}
impl<T: 'static> GpuReads<T> {
    // At most this many independent unresolved fences before a checked
    // finish is required. A wedged context cannot grow an unbounded queue.
    const LIMIT: usize = 8;
    pub(super) fn record(&mut self, image: &Rc<T>) {
        self.active
            .entry(Rc::as_ptr(image) as usize)
            .or_insert_with(|| image.clone());
    }
    pub(super) fn needs_seal(&self) -> bool {
        !self.active.is_empty()
    }
    fn wake(batches: &Batches<T>, key: u64) {
        // No external resource destructor under the RefCell borrow.
        let completed = {
            let mut pending = batches.pending.borrow_mut();
            let Some(batch) = pending.get_mut(&key) else {
                return;
            };
            match batch.proof.status() {
                FenceStatus::Pending => return,
                FenceStatus::Failed => {
                    batch.disarm();
                    return;
                }
                FenceStatus::Signaled => pending.remove(&key),
            }
        };
        if let Some(mut batch) = completed {
            batch.disarm();
        }
    }
    pub(super) fn seal(&mut self, proof: SyncFence, ev: Option<Rc<EventLoop>>) {
        if self.active.is_empty() {
            return;
        }
        let images = std::mem::take(&mut self.active);
        // Only a real, exported fence can prove async GPU progress. An absent
        // fd (the default "no dependency" fence) requires an explicit finish.
        let proof = if proof.fd().is_none() {
            SyncFence::uncertain()
        } else {
            proof
        };
        if proof.status() == FenceStatus::Signaled {
            return;
        }
        let key = self
            .batches
            .next
            .get()
            .checked_add(1)
            .expect("GPU batch identity exhausted");
        self.batches.next.set(key);
        let wake = if proof.status() == FenceStatus::Pending {
            ev.as_ref().and_then(|ev| {
                let batches = Rc::downgrade(&self.batches);
                let id = ev
                    .watch(proof.fd()?, libc::EPOLLIN as u32, move |_, _| {
                        if let Some(batches) = batches.upgrade() {
                            Self::wake(&batches, key);
                        }
                    })
                    .ok()?;
                Some((Rc::downgrade(ev), id))
            })
        } else {
            None
        };
        self.batches.pending.borrow_mut().insert(
            key,
            Pending {
                images,
                proof,
                wake,
            },
        );
    }
    fn needs_finish(&self) -> bool {
        let pending = self.batches.pending.borrow();
        pending.len() >= Self::LIMIT
            || pending
                .values()
                .any(|b| b.wake.as_ref().is_none_or(|(ev, _)| ev.strong_count() == 0))
    }
    /// If fence export, observation or watcher registration failed, keep all
    /// resources and require a proven finish on the same context before
    /// issuing more sampled work. Retest the fd even if its loop went away.
    pub(super) fn recover(&mut self, finish: impl FnOnce() -> bool) -> bool {
        if !self.needs_finish() {
            return true;
        }
        let keys: Vec<_> = self.batches.pending.borrow().keys().copied().collect();
        for key in keys {
            Self::wake(&self.batches, key);
        }
        // The sweep can resolve the original pressure even if some healthy
        // watched readers remain. Do not block the shared issuing context
        // for those unrelated still-asynchronous frames.
        if !self.needs_finish() {
            return true;
        }
        if !finish() {
            return false;
        }
        self.drain_proven();
        true
    }
    pub(super) fn drain_proven(&mut self) {
        let pending = std::mem::take(&mut *self.batches.pending.borrow_mut());
        for (_, mut batch) in pending {
            batch.disarm();
        }
        self.active.clear();
    }
    pub(super) fn has_unproven(&self) -> bool {
        !self.active.is_empty() || !self.batches.pending.borrow().is_empty()
    }
}
impl<T> Drop for GpuReads<T> {
    fn drop(&mut self) {
        // Final teardown with no context/fence proof: keep native imports and
        // release guards for the rest of the process, never guess completion.
        let mut lost = std::mem::take(&mut self.active);
        for (_, mut batch) in std::mem::take(&mut *self.batches.pending.borrow_mut()) {
            batch.disarm();
            if batch.proof.status() != FenceStatus::Signaled {
                lost.append(&mut batch.images);
            }
        }
        if !lost.is_empty() {
            eprintln!(
                "GL context ended with {} unretired sampled images; quarantining",
                lost.len()
            );
            std::mem::forget(lost);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream};
    fn fence() -> (SyncFence, UnixStream) {
        let (reader, writer) = UnixStream::pair().unwrap();
        (SyncFence::new(reader.into()), writer)
    }
    #[test]
    fn two_outputs_hold_one_image_until_both_real_readiness_events() {
        let ev = EventLoop::new().unwrap();
        let mut reads = GpuReads::default();
        let image = Rc::new(());
        let live = Rc::downgrade(&image);
        let (f1, mut signal1) = fence();
        let (f2, mut signal2) = fence();
        reads.record(&image);
        reads.record(&image);
        assert_eq!(Rc::strong_count(&image), 2);
        reads.seal(f1, Some(ev.clone()));
        reads.record(&image);
        reads.seal(f2, Some(ev.clone()));
        drop(image);
        signal2.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(live.strong_count(), 1);
        signal1.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(live.strong_count(), 0);
    }
    #[test]
    fn one_moved_descriptor_retires_its_pool_and_empty_pool_takes_no_owner() {
        let ev = EventLoop::new().unwrap();
        let mut reads = GpuReads::default();
        let (unused, mut peer) = fence();
        assert!(!reads.needs_seal());
        reads.seal(unused, Some(ev.clone()));
        assert!(
            peer.write_all(&[1]).is_err(),
            "empty pool retained a descriptor"
        );

        let image = Rc::new(());
        let (owned, mut peer) = fence();
        reads.record(&image);
        assert!(reads.needs_seal());
        reads.seal(owned, Some(ev.clone()));
        assert!(!reads.needs_seal());
        assert_eq!(Rc::strong_count(&image), 2);
        peer.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(Rc::strong_count(&image), 1);
        assert!(
            peer.write_all(&[1]).is_err(),
            "retired fence still owns a descriptor"
        );
    }

    #[test]
    fn one_duplicated_completion_protects_both_pools_until_actual_readiness() {
        let ev = EventLoop::new().unwrap();
        let mut sampled = GpuReads::default();
        let mut captured = GpuReads::default();
        let a = Rc::new(());
        let b = Rc::new(());
        let (f, mut peer) = fence();
        sampled.record(&a);
        captured.record(&b);
        sampled.seal(f.duplicate(), Some(ev.clone()));
        captured.seal(f, Some(ev.clone()));
        assert_eq!(Rc::strong_count(&a), 2);
        assert_eq!(Rc::strong_count(&b), 2);
        peer.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(Rc::strong_count(&a), 1);
        assert_eq!(Rc::strong_count(&b), 1);
        assert!(peer.write_all(&[1]).is_err());

        // Unavailable native export is still unproved in each pool.
        sampled.record(&a);
        captured.record(&b);
        let unknown = SyncFence::uncertain();
        sampled.seal(unknown.duplicate(), Some(ev.clone()));
        captured.seal(unknown, Some(ev));
        assert!(!sampled.recover(|| false));
        assert!(!captured.recover(|| false));
        assert_eq!(Rc::strong_count(&a), 2);
        assert_eq!(Rc::strong_count(&b), 2);
        assert!(sampled.recover(|| true));
        assert!(captured.recover(|| true));
        assert_eq!(Rc::strong_count(&a), 1);
        assert_eq!(Rc::strong_count(&b), 1);
    }
    #[test]
    fn sweeping_completed_batches_relieves_limit_pressure_without_context_finish() {
        let ev = EventLoop::new().unwrap();
        let mut reads = GpuReads::default();
        let mut pending = Vec::new();
        for _ in 0..GpuReads::<()>::LIMIT {
            let image = Rc::new(());
            let live = Rc::downgrade(&image);
            let (f, writer) = fence();
            reads.record(&image);
            reads.seal(f, Some(ev.clone()));
            drop(image);
            pending.push((live, writer));
        }
        // An actual saturated pending set requires the existing checked
        // finish, and a failed finish must retain every imported image.
        assert!(!reads.recover(|| false));
        assert!(pending.iter().all(|(live, _)| live.strong_count() == 1));

        let last = pending.len() - 1;
        for (_, writer) in &mut pending[..last] {
            writer.write_all(&[1]).unwrap();
        }
        // No epoll dispatch yet. Recover must poll the real fences, then
        // avoid stalling the shared context for the one watched remainder.
        assert!(reads.recover(|| panic!("unnecessary context finish")));
        assert!(
            pending[..last]
                .iter()
                .all(|(live, _)| live.strong_count() == 0)
        );
        assert_eq!(pending[last].0.strong_count(), 1);
        pending[last].1.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(pending[last].0.strong_count(), 0);
    }

    #[test]
    fn proven_unwatched_batch_no_longer_blocks_healthy_watched_batch() {
        let ev = EventLoop::new().unwrap();
        let mut reads = GpuReads::default();
        let a = Rc::new(());
        let b = Rc::new(());
        let (af, mut asig) = fence();
        let (bf, mut bsig) = fence();
        reads.record(&a);
        reads.seal(af, None);
        reads.record(&b);
        reads.seal(bf, Some(ev.clone()));
        assert!(
            !reads.recover(|| false),
            "unwatched pending proof still needs finish"
        );
        assert_eq!(Rc::strong_count(&a), 2);
        asig.write_all(&[1]).unwrap();
        assert!(reads.recover(|| panic!("unnecessary context finish")));
        assert_eq!(Rc::strong_count(&a), 1);
        assert_eq!(Rc::strong_count(&b), 2);
        bsig.write_all(&[1]).unwrap();
        ev.dispatch().unwrap();
        assert_eq!(Rc::strong_count(&b), 1);
    }
    #[test]
    fn missing_export_or_failed_watcher_demands_positive_context_proof() {
        for completion in [SyncFence::uncertain(), SyncFence::default()] {
            let mut reads = GpuReads::default();
            let image = Rc::new(());
            let live = Rc::downgrade(&image);
            reads.record(&image);
            reads.seal(completion, None);
            drop(image);
            assert!(!reads.recover(|| false));
            assert_eq!(live.strong_count(), 1);
            assert!(reads.recover(|| true));
            assert_eq!(live.strong_count(), 0);
        }
        let ev = EventLoop::new().unwrap();
        let (fd, writer) = fence();
        let mut reads = GpuReads::default();
        let image = Rc::new(());
        reads.record(&image);
        reads.seal(fd, Some(ev.clone()));
        drop(writer); // HUP is not GPU completion.
        ev.dispatch().unwrap();
        assert!(!reads.recover(|| false));
        assert_eq!(Rc::strong_count(&image), 2);
        assert!(reads.recover(|| true));
        assert_eq!(Rc::strong_count(&image), 1);
    }
}
