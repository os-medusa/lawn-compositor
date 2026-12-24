// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::RefCell,
    io,
    rc::{Rc, Weak},
};
thread_local! { static MAIN_LOOPS: RefCell<Vec<Weak<EventLoop>>> = const { RefCell::new(Vec::new()) }; }

/// Made before its consumers, destroyed after. A second MainLoop temporarily
/// stands in for the first. Reuse the exact pinned Lawn Toolkit event loop.
pub struct MainLoop {
    event_loop: Rc<EventLoop>,
}
impl MainLoop {
    pub fn new() -> io::Result<Self> {
        let event_loop = EventLoop::new()?;
        MAIN_LOOPS.with(|loops| loops.borrow_mut().push(Rc::downgrade(&event_loop)));
        Ok(Self { event_loop })
    }
    pub fn event_loop(&self) -> &Rc<EventLoop> {
        &self.event_loop
    }
}
impl Drop for MainLoop {
    fn drop(&mut self) {
        let this = Rc::downgrade(&self.event_loop);
        MAIN_LOOPS.with(|loops| loops.borrow_mut().retain(|w| !Weak::ptr_eq(w, &this)));
    }
}
pub fn main_loop() -> Option<Rc<EventLoop>> {
    MAIN_LOOPS.with(|loops| loops.borrow().iter().rev().find_map(Weak::upgrade))
}
