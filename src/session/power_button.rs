// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    session_controller::SessionController,
    sleep_lock::{MANAGER, PATH, SERVICE},
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::{event_sink::EventSink, types::Timestamp},
    ipc::local_dispatch::LocalEndpoint,
};
use lawn_toolkit::base::{
    dbus::{Connection, Match, PendingCall, Proxy},
    event_loop::EventLoop,
    geometry::PointF,
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
    time::{Duration, Instant},
};
const KEY_POWER: u32 = 116; // linux/input-event-codes.h
const IGNORE_AFTER_RESUME: Duration = Duration::from_millis(2000);
const IGNORE_REPEATED_RELEASE: Duration = Duration::from_millis(500);
pub struct PowerButton {
    session: Rc<SessionController>,
    next: Option<Rc<dyn EventSink>>,
    manager: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    prepare: RefCell<Match>,
    inhibiting: RefCell<PendingCall>,
    inhibitor: RefCell<Option<OwnedFd>>,
    resumed: Cell<Option<Instant>>,
    released: Cell<Option<Instant>>,
    ignore_release: Cell<bool>,
    started: Cell<bool>,
    now: Rc<dyn Fn() -> Instant>,
}
impl PowerButton {
    pub fn new(
        ev: &EventLoop,
        session: Rc<SessionController>,
        next: Option<Rc<dyn EventSink>>,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        Self::with_clock(ev, session, next, bus, Rc::new(Instant::now))
    }
    /// Testable monotonic clock: input event timestamps need not agree with the compositor clock.
    pub fn with_clock(
        ev: &EventLoop,
        session: Rc<SessionController>,
        next: Option<Rc<dyn EventSink>>,
        bus: Option<Connection>,
        now: Rc<dyn Fn() -> Instant>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            session,
            next,
            manager: Proxy::new(bus, SERVICE, PATH, MANAGER),
            endpoint: RefCell::default(),
            prepare: RefCell::default(),
            inhibiting: RefCell::default(),
            inhibitor: RefCell::default(),
            resumed: Cell::new(None),
            released: Cell::new(None),
            ignore_release: Cell::new(false),
            started: Cell::new(false),
            now,
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this
    }
    pub fn start(&self) -> bool {
        if self.started.get() {
            return true;
        }
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let Ok(watch) = async_io::block_on(self.manager.on_signal("PrepareForSleep", move |m| {
            if let Ok(false) = m.body().deserialize::<bool>() {
                local.post(|s| s.resumed.set(Some((s.now)())));
            }
        })) else {
            return false;
        };
        drop(self.prepare.replace(watch));
        self.started.set(true);
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let slot = self.manager.call_async::<_, zbus::zvariant::OwnedFd>(
            "Inhibit",
            (
                "handle-power-key",
                "Cutefish",
                "The power button locks the screen",
                "block",
            ),
            move |reply| {
                if let Ok(fd) = reply {
                    local.post(move |s| {
                        s.inhibitor.replace(Some(fd.into()));
                    });
                }
            },
        );
        drop(self.inhibiting.replace(slot));
        true
    }
    pub fn holds_inhibitor(&self) -> bool {
        self.inhibitor.borrow().is_some()
    }
    fn handle(&self, code: u32, pressed: bool, tree: Option<&mut SurfaceHierarchy>) -> bool {
        if code != KEY_POWER || !self.holds_inhibitor() {
            return false;
        }
        let now = (self.now)();
        if pressed {
            self.ignore_release.set(
                self.resumed
                    .get()
                    .is_some_and(|r| now.saturating_duration_since(r) <= IGNORE_AFTER_RESUME),
            );
            return true;
        }
        let repeated = self
            .released
            .replace(Some(now))
            .is_some_and(|r| now.saturating_duration_since(r) <= IGNORE_REPEATED_RELEASE);
        if !self.ignore_release.get() && !repeated {
            match tree {
                Some(tree) => self.session.request_lock_in_tree(tree),
                None => self.session.request_lock(),
            };
        }
        true
    }
}
impl EventSink for PowerButton {
    fn on_key(&self, t: Timestamp, code: u32, pressed: bool) -> bool {
        self.handle(code, pressed, None)
            || self
                .next
                .as_ref()
                .is_some_and(|s| s.on_key(t, code, pressed))
    }
    fn key_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        self.handle(code, pressed, Some(tree))
            || self
                .next
                .as_ref()
                .is_some_and(|s| s.key_in_tree(tree, t, code, pressed))
    }
    fn on_touch_cancel(&self, t: Timestamp) {
        if let Some(s) = &self.next {
            s.on_touch_cancel(t);
        }
    }
    fn touch_cancel_in_tree(&self, tree: &mut SurfaceHierarchy, t: Timestamp) {
        if let Some(s) = &self.next {
            s.touch_cancel_in_tree(tree, t);
        }
    }
    fn on_pointer_motion(&self, t: Timestamp, location: PointF) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_pointer_motion(t, location))
    }
    fn pointer_motion_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        location: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.pointer_motion_in_tree(tree, t, location))
    }
    fn on_pointer_button(
        &self,
        t: Timestamp,
        location: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_pointer_button(t, location, button, pressed))
    }
    fn pointer_button_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        location: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.pointer_button_in_tree(tree, t, location, button, pressed))
    }
    fn on_pointer_axis(
        &self,
        t: Timestamp,
        location: PointF,
        offset: PointF,
        discrete: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_pointer_axis(t, location, offset, discrete))
    }
    fn pointer_axis_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        location: PointF,
        offset: PointF,
        discrete: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.pointer_axis_in_tree(tree, t, location, offset, discrete))
    }
    fn on_pointer_axis_stop(&self, t: Timestamp, location: PointF) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_pointer_axis_stop(t, location))
    }
    fn pointer_axis_stop_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        location: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.pointer_axis_stop_in_tree(tree, t, location))
    }
    fn on_secure_key(&self, t: Timestamp, code: u32, pressed: bool) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_secure_key(t, code, pressed))
    }
    fn secure_key_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.secure_key_in_tree(tree, t, code, pressed))
    }
    fn on_touch_down(&self, t: Timestamp, id: i32, location: PointF) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_touch_down(t, id, location))
    }
    fn touch_down_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.touch_down_in_tree(tree, t, id, location))
    }
    fn on_touch_motion(&self, t: Timestamp, id: i32, location: PointF) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.on_touch_motion(t, id, location))
    }
    fn touch_motion_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        t: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.touch_motion_in_tree(tree, t, id, location))
    }
    fn on_touch_up(&self, t: Timestamp, id: i32) -> bool {
        self.next.as_ref().is_some_and(|s| s.on_touch_up(t, id))
    }
    fn touch_up_in_tree(&self, tree: &mut SurfaceHierarchy, t: Timestamp, id: i32) -> bool {
        self.next
            .as_ref()
            .is_some_and(|s| s.touch_up_in_tree(tree, t, id))
    }
}
