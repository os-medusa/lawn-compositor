// SPDX-License-Identifier: BSD-3-Clause
//! Provenance tag for window-only pixels kept by the single-threaded scene.
//! Never make a previously private/stale texture exportable after a transition.
use std::cell::Cell;
thread_local! { static EPOCH: Cell<u64> = const { Cell::new(1) }; }
pub(crate) fn current() -> Option<u64> {
    EPOCH.with(|e| (e.get() != u64::MAX).then(|| e.get()))
}
pub(crate) fn invalidate() {
    EPOCH.with(|e| e.set(e.get().saturating_add(1)));
}
