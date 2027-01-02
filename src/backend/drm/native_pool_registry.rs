// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Shared strong output pool registry; never drops unresolved GPU work when
//! physical output objects are retired.
use std::{cell::RefCell, rc::Rc};

/// Strong pool ownership outlives individual output targets. A completed
/// issuing command on an idle head must be reaped before another head needs
/// the same exclusive FOREIGN storage. Retired pools stay in this list until
/// real GPU proof, independent of whether a KMS storage claim survives.
pub(super) struct PoolRegistry<T> {
    pools: RefCell<Vec<Rc<T>>>,
}
impl<T> Default for PoolRegistry<T> {
    fn default() -> Self {
        Self {
            pools: RefCell::default(),
        }
    }
}
impl<T> PoolRegistry<T> {
    pub(super) fn add(&self, pool: Rc<T>) -> bool {
        let mut pools = self.pools.borrow_mut();
        if pools.iter().any(|other| Rc::ptr_eq(other, &pool)) {
            return false;
        }
        pools.push(pool);
        true
    }
    pub(super) fn snapshot(&self) -> Vec<Rc<T>> {
        self.pools.borrow().clone()
    }
    pub(super) fn prune(&self, retired_and_drained: impl Fn(&T) -> bool) {
        // Drop actual pool resources outside the RefCell borrow. The
        // retained snapshots also keep in-flight callbacks reentry-safe.
        let mut removed = Vec::new();
        self.pools.borrow_mut().retain(|pool| {
            if retired_and_drained(pool) {
                removed.push(pool.clone());
                false
            } else {
                true
            }
        });
        drop(removed);
    }
}
