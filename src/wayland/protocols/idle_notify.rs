// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::input_manager::InputManager,
    wayland::{idle_inhibition::IdleInhibition, server::Server},
    wm::{
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use wayland_protocols::ext::idle_notify::v1::server::{
    ext_idle_notification_v1 as notification, ext_idle_notifier_v1 as notifier,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};

/// The original single idle service links the real InputManager and scene.
/// Native resource data remains Send; the compositor owns its local state.
pub(super) struct IdleGlobals {
    pub(super) inhibition: Rc<IdleInhibition>,
    activity: Signal<()>,
    _activity_subscription: RefCell<Subscription>,
    _output_visibility_subscription: Subscription,
    event_loop: Rc<EventLoop>,
    manager: Weak<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
}
impl WindowManagerObserver for IdleGlobals {
    fn on_pointer_targets_changed(&self, _: &mut SurfaceHierarchy) {
        self.inhibition.scene_changed.emit(());
    }
    fn on_window_added(&self, _: &mut SurfaceHierarchy, _: &crate::wm::window::Window) {
        self.inhibition.scene_changed.emit(());
    }
    fn on_window_removed(&self, _: &mut SurfaceHierarchy, _: &crate::wm::window::Window) {
        self.inhibition.scene_changed.emit(());
    }
}
impl Drop for IdleGlobals {
    fn drop(&mut self) {
        if let (Some(m), Some(id)) = (self.manager.upgrade(), self.observer.take()) {
            m.remove_observer(id);
        }
    }
}

/// The source advertises only v1. Smithay's notifier uses a separate Seat
/// state and calloop and advertises v2; use the pinned native bindings with
/// the existing toolkit event loop and original shared source signal instead.
pub fn create_idle_globals(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    input: &InputManager,
    inhibition: Rc<IdleInhibition>,
) -> io::Result<(GlobalId, GlobalId)> {
    // Source outputVisibilityChanged schedules a scene sync, including
    // idle inhibition. Lit/unlit view changes need not repaint or move any
    // window. Use the existing visibility signal even in that case; the
    // inhibitor's scene_changed handler already defers hierarchy mutation
    // until this borrow is released.
    let weak_inhibition = Rc::downgrade(&inhibition);
    let output_visibility_subscription = manager.surface_dispatcher().read(|tree| {
        tree.output_visibility_changed.connect(move |_| {
            if let Some(inhibition) = weak_inhibition.upgrade() {
                inhibition.scene_changed.emit(());
            }
        })
    });
    let globals = Rc::new(IdleGlobals {
        inhibition,
        activity: Signal::default(),
        _activity_subscription: RefCell::default(),
        _output_visibility_subscription: output_visibility_subscription,
        event_loop: manager.event_loop().clone(),
        manager: Rc::downgrade(manager),
        observer: Cell::new(None),
    });
    let weak = Rc::downgrade(&globals);
    *globals._activity_subscription.borrow_mut() = input.user_activity.connect(move |_| {
        if let Some(g) = weak.upgrade() {
            g.activity.emit(());
        }
    });
    let obs: Rc<dyn WindowManagerObserver> = globals.clone();
    globals.observer.set(Some(manager.add_observer(&obs)));
    let inserted = server.with_state_mut(|state| {
        if state.idle_globals.is_some() {
            false
        } else {
            state.idle_globals = Some(globals);
            true
        }
    })?;
    if !inserted {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "idle globals already registered",
        ));
    }
    let notify = server
        .handle()
        .create_global::<ProtocolState, notifier::ExtIdleNotifierV1, _>(1, ());
    Ok((
        notify,
        super::zwp_idle_inhibit_manager::create_idle_inhibit_manager_global(&server.handle()),
    ))
}

pub(super) struct Notification {
    resource: WlWeak<notification::ExtIdleNotificationV1>,
    server: Weak<Server<ProtocolState>>,
    globals: Weak<IdleGlobals>,
    timer: Rc<Timer>,
    activity: RefCell<Subscription>,
    inhibition_changed: RefCell<Subscription>,
    timeout: Duration,
    idle: Cell<bool>,
    deadline: Cell<Instant>,
}
impl Notification {
    fn new(
        resource: &notification::ExtIdleNotificationV1,
        server: &Rc<Server<ProtocolState>>,
        globals: &Rc<IdleGlobals>,
        timeout: u32,
    ) -> Rc<Self> {
        let timer = Timer::new(&globals.event_loop);
        timer.set_single_shot(true);
        let this = Rc::new(Self {
            resource: resource.downgrade(),
            server: Rc::downgrade(server),
            globals: Rc::downgrade(globals),
            timer,
            activity: RefCell::default(),
            inhibition_changed: RefCell::default(),
            timeout: Duration::from_millis(u64::from(timeout)),
            idle: Cell::new(false),
            deadline: Cell::new(Instant::now()),
        });
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(n) = weak.upgrade() {
                n.timeout();
            }
        });
        let weak = Rc::downgrade(&this);
        *this.activity.borrow_mut() = globals.activity.connect(move |_| {
            if let Some(n) = weak.upgrade() {
                n.reset();
            }
        });
        let weak = Rc::downgrade(&this);
        *this.inhibition_changed.borrow_mut() =
            globals.inhibition.inhibited_changed.connect(move |_| {
                if let Some(n) = weak.upgrade() {
                    n.reset();
                }
            });
        this.reset();
        this
    }
    fn send(&self, idle: bool) {
        if let (Ok(r), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) {
            if idle {
                r.idled();
            } else {
                r.resumed();
            }
            if let Some(client) = r.client() {
                let _ = server.flush_client(&client.id());
            }
        }
    }
    fn arm(&self) {
        let remaining = self
            .deadline
            .get()
            .saturating_duration_since(Instant::now());
        let ms = (remaining.as_nanos().div_ceil(1_000_000)).clamp(1, i32::MAX as u128);
        let _ = self.timer.start_with(Duration::from_millis(ms as u64));
    }
    fn reset(&self) {
        if self.idle.replace(false) {
            self.send(false);
        }
        if self
            .globals
            .upgrade()
            .is_none_or(|g| g.inhibition.inhibited())
        {
            self.timer.stop();
            return;
        }
        self.deadline.set(Instant::now() + self.timeout);
        self.arm();
    }
    fn timeout(&self) {
        if self
            .globals
            .upgrade()
            .is_none_or(|g| g.inhibition.inhibited())
        {
            return;
        }
        if Instant::now() < self.deadline.get() {
            self.arm();
            return;
        }
        if !self.idle.replace(true) {
            self.send(true);
        }
    }
}
impl GlobalDispatch<notifier::ExtIdleNotifierV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<notifier::ExtIdleNotifierV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<notifier::ExtIdleNotifierV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &notifier::ExtIdleNotifierV1,
        request: notifier::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let notifier::Request::GetIdleNotification { id, timeout, seat } = request {
            let r = init.init(id, ());
            if state.seat_from_resource(&seat).is_some() {
                if let (Some(server), Some(globals)) = (state.server(), state.idle_globals.as_ref())
                {
                    state
                        .idle_notifications
                        .insert(r.id(), Notification::new(&r, &server, globals, timeout));
                }
            }
        }
    }
}
impl Dispatch<notification::ExtIdleNotificationV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &notification::ExtIdleNotificationV1,
        _: notification::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &notification::ExtIdleNotificationV1, _: &()) {
        state.idle_notifications.remove(&r.id());
    }
}
