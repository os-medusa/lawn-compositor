// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

use std::{cell::Cell, marker::PhantomData, rc::Rc};
thread_local! { static DEPTH: Cell<u32> = const { Cell::new(0) }; }

/// Scene changes inside the scope are the clients' work, not the compositor's.
/// Like the original, this scope is only entered on the compositor thread.
pub struct ClientWorkScope(PhantomData<Rc<()>>);
impl ClientWorkScope {
    pub fn new() -> Self {
        DEPTH.with(|depth| depth.set(depth.get().checked_add(1).expect("client work depth")));
        Self(PhantomData)
    }
    pub fn active() -> bool {
        DEPTH.with(|depth| depth.get() != 0)
    }
}
impl Default for ClientWorkScope {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for ClientWorkScope {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}
