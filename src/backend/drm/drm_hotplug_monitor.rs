// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/host/drm_display_host_manager.cc
//           chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    path::Path,
    rc::{Rc, Weak},
    time::Duration,
};

type PropertyResolver = Rc<dyn Fn(&Path, u32) -> bool>;
pub struct DrmHotplugMonitor {
    event_loop: Rc<EventLoop>,
    monitor: RefCell<Option<udev::MonitorSocket>>,
    watch: Cell<u64>,
    quiet: Rc<Timer>,
    deadline: Rc<Timer>,
    resolver: RefCell<Option<PropertyResolver>>,
    pub snapshots_invalidated: Signal<()>,
    pub reprobe_requested: Signal<()>,
}
impl DrmHotplugMonitor {
    pub fn new(event_loop: &Rc<EventLoop>) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let quiet = Timer::new(event_loop);
            let deadline = Timer::new(event_loop);
            for timer in [&quiet, &deadline] {
                timer.set_single_shot(true);
                let owner = weak.clone();
                timer.on_timeout(move |_| {
                    if let Some(owner) = owner.upgrade() {
                        owner.fire();
                    }
                });
            }
            Self {
                event_loop: event_loop.clone(),
                monitor: RefCell::default(),
                watch: Cell::new(0),
                quiet,
                deadline,
                resolver: RefCell::default(),
                snapshots_invalidated: Signal::default(),
                reprobe_requested: Signal::default(),
            }
        })
    }
    /// The resolver must use an already-open backend fd. No primary nodes
    /// are opened or probed by this monitor.
    pub fn set_content_protection_resolver(&self, resolver: Option<PropertyResolver>) {
        self.resolver.replace(resolver);
    }
    pub fn start(self: &Rc<Self>) -> bool {
        if self.monitor.borrow().is_some() {
            return true;
        }
        // Smithay's UdevBackend uses this same native udev crate, but its
        // filtered events lose connector PROPERTY and devnode information.
        // Preserve the original monitor and Toolkit event loop instead.
        let Ok(monitor) = udev::MonitorBuilder::new()
            .and_then(|b| b.match_subsystem("drm"))
            .and_then(|b| b.listen())
        else {
            return false;
        };
        let owner = Rc::downgrade(self);
        let Ok(watch) = self
            .event_loop
            .watch(&monitor, libc::EPOLLIN as u32, move |_, _| {
                if let Some(owner) = owner.upgrade() {
                    owner.on_readable();
                }
            })
        else {
            return false;
        };
        self.monitor.replace(Some(monitor));
        self.watch.set(watch);
        true
    }
    pub fn is_started(&self) -> bool {
        self.monitor.borrow().is_some()
    }
    pub fn notify_for_test(&self, devnode: Option<&Path>, property: Option<&OsStr>) {
        self.notify(devnode, property);
    }
    fn notify(&self, devnode: Option<&Path>, property: Option<&OsStr>) {
        // from_chars accepts decimal digits only, no leading +/-, no
        // whitespace and no trailing characters, bounded to uint32_t.
        let resolver = self.resolver.borrow().clone();
        if let (Some(node), Some(property), Some(resolver)) = (devnode, property, resolver)
            && !node.as_os_str().is_empty()
            && let Some(text) = property.to_str()
            && !text.is_empty()
            && text.bytes().all(|b| b.is_ascii_digit())
            && let Ok(id) = text.parse::<u32>()
            && resolver(node, id)
        {
            return;
        }
        self.schedule();
    }
    fn on_readable(&self) {
        loop {
            let event = self
                .monitor
                .borrow()
                .as_ref()
                .and_then(|monitor| monitor.iter().next());
            let Some(event) = event else {
                break;
            };
            self.notify(event.devnode(), event.property_value("PROPERTY"));
        }
    }
    fn schedule(&self) {
        self.snapshots_invalidated.emit(());
        let _ = self.quiet.start_with(Duration::from_millis(100));
        if !self.deadline.is_active() {
            let _ = self.deadline.start_with(Duration::from_millis(750));
        }
    }
    fn fire(&self) {
        if !self.quiet.is_active() && !self.deadline.is_active() {
            return;
        }
        self.quiet.stop();
        self.deadline.stop();
        self.reprobe_requested.emit(());
    }
}
impl Drop for DrmHotplugMonitor {
    fn drop(&mut self) {
        if self.watch.get() != 0 {
            self.event_loop.unwatch(self.watch.get());
        }
        self.monitor.get_mut().take();
        self.quiet.stop();
        self.deadline.stop();
    }
}
