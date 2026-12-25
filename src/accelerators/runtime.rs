// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Input-facing CompositorShell subscriptions from setupKeyboard/setupAccelerators.
// The caller supplies the real session, shell delegates, switcher and prior sink.
use super::{
    configuration::AcceleratorConfiguration,
    controller::{AcceleratorController, CommandContext},
    filter::{AcceleratorFilter, uses_positional_shortcuts},
    hot_corner::HotCornerRuntime,
    hot_corner_settings::HotCornerSettings,
    layout_chord::LayoutSwitch,
    service::AcceleratorService,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        event_sink::EventSink,
        input_manager::InputManager,
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        types::{KeyRepeatSettings, ShortcutConvention},
    },
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
#[derive(Clone, Default)]
pub struct AuthKeyboardHooks {
    pub repeat: Option<Rc<dyn Fn(KeyRepeatSettings)>>,
    pub convention: Option<Rc<dyn Fn(ShortcutConvention)>>,
}
pub struct ShortcutRuntime {
    pub keyboard: Rc<KeyboardSettings>,
    pub controller: Rc<AcceleratorController>,
    pub filter: Rc<AcceleratorFilter>,
    pub service: Rc<AcceleratorService>,
    pub corners: Option<Rc<HotCornerRuntime>>,
    pub corner_settings: Option<Rc<HotCornerSettings>>,
    input: Weak<InputManager>,
    next: Option<Rc<dyn EventSink>>,
    inserted_overview: bool,
    login: bool,
    no_drm: bool,
    observer: Cell<Option<SeatObserverId>>,
    _connections: Vec<Subscription>,
}
impl ShortcutRuntime {
    /// Install after the WM event sink is ready; non-login input passes through the owned overview.
    /// Reading/writing settings uses the explicit objects supplied by the desktop owner.
    /// Registration on either a supplied or the real bus is a separate step.
    pub fn attach(
        ev: &Rc<EventLoop>,
        tree: SurfaceDispatcher,
        input: &Rc<InputManager>,
        keyboard: Rc<KeyboardSettings>,
        configuration: Rc<RefCell<AcceleratorConfiguration>>,
        corners: Option<Rc<HotCornerSettings>>,
        context: CommandContext,
        login: bool,
        no_drm: bool,
        auth: AuthKeyboardHooks,
    ) -> Rc<Self> {
        let seat = input.seat();
        keyboard.attach_seat_layouts(seat);
        if !login && !no_drm {
            seat.set_num_lock(keyboard.num_lock());
        }
        configuration.borrow_mut().initialize();
        let wm = context.manager.clone();
        let controller = AcceleratorController::new(configuration.clone(), context);
        controller.set_positional_lookup(uses_positional_shortcuts(&seat.xkb_tracker()));
        let layout = (!login).then(|| LayoutSwitch::for_settings(seat, &keyboard));
        let next = input.event_sink();
        // Source chain: accelerators -> overview (non-login) -> previous WM/shell sink.
        // Keep an already installed overview, including its own downstream handler.
        let mut inserted_overview = false;
        let downstream = if let Some(m) = wm.as_ref().filter(|_| !login) {
            let overview: Rc<dyn EventSink> = m.overview().clone();
            if !next.as_ref().is_some_and(|n| Rc::ptr_eq(n, &overview)) {
                m.overview().set_next(next.as_ref());
                inserted_overview = true;
            }
            Some(overview)
        } else {
            next.clone()
        };
        let filter = AcceleratorFilter::new(
            ev,
            tree.clone(),
            seat.clone(),
            controller.clone(),
            layout,
            downstream,
        );
        filter.install(input);
        let mut links = Vec::new();
        let apply_repeat = {
            let seat = Rc::downgrade(seat);
            let f = Rc::downgrade(&filter);
            let s = Rc::downgrade(&keyboard);
            let auth = auth.repeat.clone();
            Rc::new(move |()| {
                let (Some(s), Some(seat), Some(f)) = (s.upgrade(), seat.upgrade(), f.upgrade())
                else {
                    return;
                };
                let r = KeyRepeatSettings {
                    enabled: s.repeat_enabled(),
                    delay: Duration::from_millis(s.repeat_delay() as u64),
                    interval: Duration::from_millis(s.repeat_interval() as u64),
                };
                seat.set_key_repeat_settings(r);
                if let Some(auth) = &auth {
                    auth(r)
                }
                f.set_key_repeat_settings(r);
            })
        };
        apply_repeat(());
        for sig in [
            &keyboard.repeat_enabled_changed,
            &keyboard.repeat_delay_changed,
            &keyboard.repeat_interval_changed,
        ] {
            let cb = apply_repeat.clone();
            links.push(sig.connect(move |()| cb(())));
        }
        if !login {
            let seat = Rc::downgrade(seat);
            let c = Rc::downgrade(&controller);
            links.push(keyboard.layout_changed.connect(move |()| {
                if let (Some(s), Some(c)) = (seat.upgrade(), c.upgrade()) {
                    c.set_positional_lookup(uses_positional_shortcuts(&s.xkb_tracker()));
                }
            }));
        }
        let service = AcceleratorService::new(controller.clone(), Some(seat), tree);
        let corner_settings = corners.filter(|_| !login);
        let corner_runtime = corner_settings.as_ref().zip(wm.as_ref()).map(|(s, m)| {
            let c = Rc::downgrade(&controller);
            HotCornerRuntime::attach_in_tree(s, input, m, move |t, a| {
                c.upgrade().is_some_and(|c| c.perform_without_key(t, a))
            })
        });
        let apply_convention = {
            let s = Rc::downgrade(&keyboard);
            let c = Rc::downgrade(&configuration);
            let seat = Rc::downgrade(seat);
            let auth = auth.convention;
            move |()| {
                if let (Some(s), Some(c), Some(seat)) = (s.upgrade(), c.upgrade(), seat.upgrade()) {
                    let v = s.shortcut_convention();
                    seat.set_shortcut_convention(v);
                    if let Some(cb) = &auth {
                        cb(v)
                    }
                    c.borrow_mut().set_convention(v)
                }
            }
        };
        apply_convention(());
        links.push(
            keyboard
                .shortcut_convention_changed
                .connect(apply_convention),
        );
        let w = Rc::downgrade(seat);
        let c = Rc::downgrade(&controller);
        seat.key_translator()
            .set_passthrough_provider(Some(Box::new(move || {
                w.upgrade().is_some_and(|seat| {
                    seat.shortcuts_inhibition().is_active()
                        || seat.pointer_constraints().active().is_some()
                }) || c.upgrade().is_some_and(|c| c.should_prevent_processing())
            })));
        let runtime = Rc::new(Self {
            keyboard,
            controller,
            filter,
            service,
            corners: corner_runtime,
            corner_settings,
            input: Rc::downgrade(input),
            next,
            inserted_overview,
            login,
            no_drm,
            observer: Default::default(),
            _connections: links,
        });
        let obs: Rc<dyn SeatObserver> = runtime.clone();
        runtime.observer.set(Some(seat.add_observer(&obs)));
        runtime
    }
    pub fn register_with_bus(&self, ev: &Rc<EventLoop>, bus: Connection) -> bool {
        let k = self.login || self.no_drm || self.keyboard.register_with_bus(ev, bus.clone());
        let s = self.service.register_with_bus(ev, bus.clone());
        let h = self
            .corner_settings
            .as_ref()
            .is_none_or(|c| c.register_with_bus(ev, bus));
        k && s && h
    }
}
impl SeatObserver for ShortcutRuntime {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_keyboard_modifier_updated(&self, s: &Seat) {
        if !self.login && !self.no_drm {
            self.keyboard
                .set_num_lock(s.client_xkb_tracker().num_lock());
        }
    }
}
impl Drop for ShortcutRuntime {
    fn drop(&mut self) {
        if let Some(i) = self.input.upgrade() {
            if let Some(id) = self.observer.take() {
                i.seat().remove_observer(id)
            }
            let f: Rc<dyn EventSink> = self.filter.clone();
            if i.event_sink()
                .is_some_and(|current| Rc::ptr_eq(&current, &f))
            {
                i.set_event_sink(self.next.as_ref());
                if self.inserted_overview
                    && let Some(m) = &self.controller.context.manager
                {
                    m.overview().set_next(None);
                }
                i.seat().key_translator().set_passthrough_provider(None);
            }
        }
    }
}
