// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::{
    device_buttons::{ButtonChange, DeviceButtons, logical_key_transition},
    libinput_context::LibinputContext,
};
use crate::{
    backend::session::session::{DeviceId, Session},
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    core::logging::{LogLevel, cf_input},
    input::{
        evdev_codes::{BTN_LEFT, BTN_RIGHT},
        input_manager::InputManager,
        keyboard_modifier_layout::{
            KeyboardIdentity, VIRTUAL_KEYBOARDS_COME_FROM_APPLE_HOST, keyboard_modifier_layout,
        },
        mouse_settings::MouseSettings,
        pointer_acceleration::{acceleration_points, mouse_dpi},
        pointer_gesture_delegate::GestureType,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        touchpad_click::is_two_finger_click,
        touchpad_settings::TouchpadSettings,
        touchscreen_settings::TouchscreenSettings,
        types::{AXIS_UNITS_PER_CLICK, KeyboardModifierLayout, Timestamp},
    },
    render::output_scheduler::monotonic_now,
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::PointF, signal::Subscription};
use libinput::{
    AccelConfig, AccelProfile, AccelType, AsRaw, ClickMethod, Device, DeviceCapability,
    DeviceConfigResult, Event, Led, SendEventsMode,
    event::{
        EventTrait,
        device::DeviceEvent,
        gesture::{
            GestureEndEvent, GestureEvent, GestureEventCoordinates, GestureEventTrait,
            GestureHoldEvent, GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
        },
        keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait},
        pointer::{Axis, ButtonState, PointerEvent, PointerEventTrait, PointerScrollEvent},
        touch::{TouchEvent, TouchEventPosition, TouchEventSlot, TouchEventTrait},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::OsStr,
    path::PathBuf,
    rc::Rc,
};

type DeviceKey = usize;
fn device_key(device: &Device) -> DeviceKey {
    device.as_raw() as usize
}
fn timestamp(usec: u64) -> Timestamp {
    usec.saturating_mul(1000).min(i64::MAX as u64) as i64
}
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
fn log(level: LogLevel, message: impl AsRef<str>) {
    cf_input().log(level, |s| {
        s.append(message.as_ref());
    });
}
fn check(device: &Device, setting: &str, result: DeviceConfigResult) {
    if let Err(error) = result {
        log(
            LogLevel::Warning,
            format!("Cannot apply {setting} to {}: {error:?}", device.name()),
        );
    }
}
#[allow(unsafe_code)]
fn device_udev(device: &Device) -> Option<udev::Device> {
    // SAFETY: native Device is owned by input's same live Libinput context;
    // this method obtains the referenced associated udev object and context.
    unsafe { device.udev_device() }
}
fn property_tag(device: &udev::Device, name: &str) -> bool {
    device.property_value(name) == Some(OsStr::new("1"))
}
fn layout(device: &Device) -> KeyboardModifierLayout {
    let swapped = std::fs::read_to_string("/sys/module/hid_apple/parameters/swap_opt_cmd")
        .ok()
        .is_some_and(|v| v.trim() != "0");
    keyboard_modifier_layout(
        &KeyboardIdentity {
            vendor: device.id_vendor(),
            name: device.name().as_ref(),
        },
        swapped,
        VIRTUAL_KEYBOARDS_COME_FROM_APPLE_HOST,
    )
}
fn secondary_click_configurable(device: &Device) -> bool {
    let methods = device.config_click_methods();
    methods.contains(&ClickMethod::Clickfinger) && methods.contains(&ClickMethod::ButtonAreas)
}

pub struct LibinputBackend {
    session: Rc<dyn Session>,
    input: Rc<InputManager>,
    dispatcher: SurfaceDispatcher,
    ev: Rc<EventLoop>,
    context: RefCell<Option<Rc<LibinputContext>>>,
    observer: Cell<Option<SeatObserverId>>,
    settings_subscriptions: RefCell<Vec<Subscription>>,
    pub mouse_settings: Rc<MouseSettings>,
    pub touchpad_settings: Rc<TouchpadSettings>,
    pub touchscreen_settings: Rc<TouchscreenSettings>,
    mice: RefCell<BTreeMap<DeviceKey, Device>>,
    touchpads: RefCell<BTreeMap<DeviceKey, Device>>,
    touchscreens: RefCell<BTreeMap<DeviceKey, Device>>,
    touchpad_fds: RefCell<BTreeMap<DeviceKey, DeviceId>>,
    buttons: RefCell<DeviceButtons<DeviceKey>>,
    keyboards: RefCell<BTreeMap<DeviceKey, (Device, KeyboardModifierLayout)>>,
    leds: Cell<u32>,
}
impl LibinputBackend {
    pub fn create(
        session: Rc<dyn Session>,
        input: Rc<InputManager>,
        dispatcher: SurfaceDispatcher,
        ev: Rc<EventLoop>,
    ) -> Option<Rc<Self>> {
        Self::create_with_settings(session, input, dispatcher, ev, None, true)
    }
    /// The runtime constructor uses the source compositor.conf and native
    /// session bus. Tests can supply an isolated file and suppress exports.
    fn create_with_settings(
        session: Rc<dyn Session>,
        input: Rc<InputManager>,
        dispatcher: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        file: Option<PathBuf>,
        exports: bool,
    ) -> Option<Rc<Self>> {
        let backend = Self::new_state(session, input, dispatcher, ev, file);
        let weak = Rc::downgrade(&backend);
        let handler = Rc::new(move |event| {
            if let Some(backend) = weak.upgrade() {
                backend.queue_event(event);
            }
        });
        let context =
            LibinputContext::create_deferred(backend.session.clone(), &backend.ev, handler)?;
        backend.context.replace(Some(context.clone()));
        // Source drains initial additions before registering settings services.
        context.dispatch();
        if exports {
            backend.mouse_settings.register_service(&backend.ev);
            backend.touchpad_settings.register_service(&backend.ev);
            backend.touchscreen_settings.register_service(&backend.ev);
        }
        log(
            LogLevel::Info,
            format!("libinput opened on seat {}", backend.session.seat_name()),
        );
        Some(backend)
    }
    fn new_state(
        session: Rc<dyn Session>,
        input: Rc<InputManager>,
        dispatcher: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        file: Option<PathBuf>,
    ) -> Rc<Self> {
        let leds = input.seat().client_xkb_tracker().leds();
        let backend = Rc::new(Self {
            session: session.clone(),
            input,
            dispatcher,
            ev,
            context: RefCell::default(),
            observer: None.into(),
            settings_subscriptions: RefCell::default(),
            mouse_settings: MouseSettings::new(file.clone()),
            touchpad_settings: TouchpadSettings::new(file.clone()),
            touchscreen_settings: TouchscreenSettings::new(file),
            mice: RefCell::default(),
            touchpads: RefCell::default(),
            touchscreens: RefCell::default(),
            touchpad_fds: RefCell::default(),
            buttons: RefCell::default(),
            keyboards: RefCell::default(),
            leds: leds.into(),
        });
        let observer: Rc<dyn SeatObserver> = backend.clone();
        backend
            .observer
            .set(Some(backend.input.seat().add_observer(&observer)));
        backend
            .input
            .set_vt_switch_handler(Some(Rc::new(move |vt| session.switch_session(vt))));
        let weak = Rc::downgrade(&backend);
        let mouse = backend.mouse_settings.settings_changed.connect(move |_| {
            if let Some(b) = weak.upgrade() {
                let devices: Vec<_> = b.mice.borrow().values().cloned().collect();
                for mut device in devices {
                    b.apply_mouse_settings(&mut device);
                }
            }
        });
        let weak = Rc::downgrade(&backend);
        let touchpad = backend
            .touchpad_settings
            .settings_changed
            .connect(move |_| {
                if let Some(b) = weak.upgrade() {
                    let devices: Vec<_> = b.touchpads.borrow().values().cloned().collect();
                    for mut device in devices {
                        b.apply_touchpad_settings(&mut device);
                    }
                    b.dispatch();
                }
            });
        let weak = Rc::downgrade(&backend);
        let touchscreen = backend
            .touchscreen_settings
            .settings_changed
            .connect(move |_| {
                if let Some(b) = weak.upgrade() {
                    let devices: Vec<_> = b.touchscreens.borrow().values().cloned().collect();
                    for device in devices {
                        b.apply_touchscreen_settings(&device);
                    }
                    b.update_touch_capability();
                    b.dispatch();
                }
            });
        backend
            .settings_subscriptions
            .replace(vec![mouse, touchpad, touchscreen]);
        backend
    }
    fn context(&self) -> Option<Rc<LibinputContext>> {
        self.context.borrow().clone()
    }
    pub fn set_active(&self, active: bool) {
        if let Some(context) = self.context() {
            context.set_active(active);
        }
    }
    pub fn dispatch(&self) {
        if let Some(context) = self.context() {
            context.dispatch();
        }
    }
    fn queue_event(self: &Rc<Self>, event: Event) {
        let weak = Rc::downgrade(self);
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(backend) = weak.upgrade() {
                backend.process_event(tree, event);
            }
        });
    }
    fn add_pointing_device(&self, mut device: Device) {
        if !device.has_capability(DeviceCapability::Pointer) {
            return;
        }
        let Some(udev) = device_udev(&device) else {
            return;
        };
        let touchpad = property_tag(&udev, "ID_INPUT_TOUCHPAD");
        let mouse = property_tag(&udev, "ID_INPUT_MOUSE")
            && !touchpad
            && !property_tag(&udev, "ID_INPUT_POINTINGSTICK")
            && !property_tag(&udev, "ID_INPUT_TABLET")
            && !property_tag(&udev, "ID_INPUT_TOUCHSCREEN");
        let path = udev.devnode().map(PathBuf::from);
        let id = device_key(&device);
        if touchpad {
            self.touchpads.borrow_mut().insert(id, device.clone());
            if let (Some(path), Some(context)) = (path, self.context()) {
                let restricted = context.restricted();
                if let Some(lease) = restricted.track_touchpad(&path) {
                    self.touchpad_fds.borrow_mut().insert(id, lease);
                }
            }
            self.apply_touchpad_settings(&mut device);
            self.touchpad_settings.set_available(true);
            let configurable = self
                .touchpads
                .borrow()
                .values()
                .any(secondary_click_configurable);
            self.touchpad_settings
                .set_secondary_click_configurable(configurable);
        } else if mouse {
            self.mice.borrow_mut().insert(id, device.clone());
            self.apply_mouse_settings(&mut device);
            self.mouse_settings.set_available(true);
        }
    }
    fn deliver_button(&self, tree: &mut SurfaceHierarchy, time: Timestamp, change: ButtonChange) {
        match change {
            ButtonChange::Deliver { code, pressed } => {
                self.input.on_pointer_button(tree, time, code, pressed)
            }
            ButtonChange::ActivityOnly => self.input.user_activity.emit(()),
        }
    }
    fn remove_pointing_device(&self, tree: &mut SurfaceHierarchy, device: &Device) {
        let id = device_key(device);
        let changes = self.buttons.borrow_mut().remove_device(id);
        for change in changes {
            self.deliver_button(tree, monotonic_now(), change);
        }
        let removed = self.mice.borrow_mut().remove(&id).is_some();
        if removed {
            let available = !self.mice.borrow().is_empty();
            self.mouse_settings.set_available(available);
        }
        if let Some(fd) = self.touchpad_fds.borrow_mut().remove(&id) {
            if let Some(context) = self.context() {
                context.restricted().untrack_touchpad(fd);
            }
        }
        let removed = self.touchpads.borrow_mut().remove(&id).is_some();
        if removed {
            let available = !self.touchpads.borrow().is_empty();
            let configurable = self
                .touchpads
                .borrow()
                .values()
                .any(secondary_click_configurable);
            self.touchpad_settings.set_available(available);
            self.touchpad_settings
                .set_secondary_click_configurable(configurable);
        }
    }
    fn apply_mouse_settings(&self, device: &mut Device) {
        let settings = &self.mouse_settings;
        if device.config_left_handed_is_available() {
            check(
                device,
                "mouse left-handed mode",
                device.config_left_handed_set(settings.left_handed()),
            );
        }
        if device.config_scroll_has_natural_scroll() {
            let status = device.config_scroll_set_natural_scroll_enabled(settings.natural_scroll());
            check(device, "mouse natural scrolling", status);
        }
        if !device.config_accel_is_available() {
            return;
        }
        let profiles = device.config_accel_profiles();
        if settings.acceleration() && profiles.contains(&AccelProfile::Custom) {
            let dpi = device_udev(device).map_or(0, |udev| {
                mouse_dpi(udev.property_value("MOUSE_DPI").and_then(OsStr::to_str))
            });
            let curve = acceleration_points(dpi, settings.pointer_acceleration());
            if let Some(config) = AccelConfig::new(AccelProfile::Custom) {
                check(
                    device,
                    "mouse acceleration curve",
                    config.set_points(AccelType::Motion, curve.step, &curve.points),
                );
                check(
                    device,
                    "mouse acceleration curve",
                    device.config_accel_apply(config),
                );
                return;
            }
        }
        let profile = if settings.acceleration() {
            AccelProfile::Adaptive
        } else {
            AccelProfile::Flat
        };
        if profiles.contains(&profile) {
            let result = device.config_accel_set_profile(profile);
            check(device, "mouse acceleration profile", result);
        }
        let result = device.config_accel_set_speed(settings.pointer_acceleration());
        check(device, "mouse pointer speed", result);
    }
    fn apply_touchpad_settings(&self, device: &mut Device) {
        let settings = &self.touchpad_settings;
        let modes = device.config_send_events_modes();
        let requested = if !settings.enabled() {
            SendEventsMode::DISABLED
        } else if settings.disable_with_mouse() {
            SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE
        } else {
            SendEventsMode::ENABLED
        };
        let mode = if modes.contains(requested) {
            requested
        } else {
            SendEventsMode::ENABLED
        };
        check(
            device,
            "touchpad send-events mode",
            device.config_send_events_set_mode(mode),
        );
        if device.config_dwt_is_available() {
            check(
                device,
                "touchpad disable-while-typing",
                device.config_dwt_set_enabled(settings.disable_while_typing()),
            );
        }
        if device.config_tap_finger_count() > 0 {
            let result = device.config_tap_set_enabled(settings.tap_to_click());
            check(device, "touchpad tap-to-click", result);
            let result = device.config_tap_set_drag_enabled(settings.tap_dragging());
            check(device, "touchpad tap-and-drag", result);
        }
        let method = if settings.two_finger_secondary_click() {
            ClickMethod::Clickfinger
        } else {
            ClickMethod::ButtonAreas
        };
        if device.config_click_methods().contains(&method) {
            let result = device.config_click_set_method(method);
            check(device, "touchpad click method", result);
        }
        if device.config_scroll_has_natural_scroll() {
            let status = device.config_scroll_set_natural_scroll_enabled(settings.natural_scroll());
            check(device, "touchpad natural scrolling", status);
        }
        if device.config_accel_is_available() {
            let result = device.config_accel_set_speed(settings.pointer_acceleration());
            check(device, "touchpad pointer speed", result);
        }
    }
    fn touchpad_button(&self, device: &Device, button: u32, time: Timestamp) -> u32 {
        if button != BTN_LEFT || device.config_click_method() != Some(ClickMethod::Clickfinger) {
            return button;
        }
        let Some(fd) = self.touchpad_fds.borrow().get(&device_key(device)).copied() else {
            return button;
        };
        let Some(context) = self.context() else {
            return button;
        };
        context
            .restricted()
            .with_touchpad(fd, |contacts| {
                if !contacts.clicked() {
                    return button;
                }
                let fingers = contacts.contacts();
                if fingers.len() == 2
                    && is_two_finger_click(&fingers[0], &fingers[1], time, contacts.size())
                {
                    BTN_RIGHT
                } else {
                    button
                }
            })
            .unwrap_or(button)
    }
    fn add_touchscreen(&self, device: Device) {
        if !device.has_capability(DeviceCapability::Touch) {
            return;
        }
        self.touchscreens
            .borrow_mut()
            .insert(device_key(&device), device.clone());
        self.apply_touchscreen_settings(&device);
        self.update_touchscreen_list();
    }
    fn remove_touchscreen(&self, device: &Device) {
        let removed = self
            .touchscreens
            .borrow_mut()
            .remove(&device_key(device))
            .is_some();
        if removed {
            self.update_touchscreen_list();
        }
    }
    fn update_touchscreen_list(&self) {
        let mut names = Vec::new();
        for device in self.touchscreens.borrow().values() {
            let name = device.name().into_owned();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names.sort_by_key(|name| name.to_ascii_lowercase());
        self.touchscreen_settings.set_devices(names);
        self.update_touch_capability();
    }
    fn update_touch_capability(&self) {
        let enabled = self.touchscreens.borrow().values().any(|device| {
            self.touchscreen_settings
                .device_enabled(device.name().as_ref())
        });
        self.input.seat().set_has_touch(enabled);
    }
    fn apply_touchscreen_settings(&self, device: &Device) {
        let mode = if self
            .touchscreen_settings
            .device_enabled(device.name().as_ref())
        {
            SendEventsMode::ENABLED
        } else {
            SendEventsMode::DISABLED
        };
        check(
            device,
            "touchscreen send-events mode",
            device.config_send_events_set_mode(mode),
        );
    }
    fn process_event(&self, tree: &mut SurfaceHierarchy, event: Event) {
        match event {
            Event::Device(DeviceEvent::Added(event)) => {
                let mut device = event.device();
                let id = device_key(&device);
                if device.has_capability(DeviceCapability::Keyboard) {
                    let layout = layout(&device);
                    device.led_update(Led::from_bits_retain(self.leds.get()));
                    self.keyboards
                        .borrow_mut()
                        .insert(id, (device.clone(), layout));
                }
                self.add_pointing_device(device.clone());
                self.add_touchscreen(device);
            }
            Event::Device(DeviceEvent::Removed(event)) => {
                let device = event.device();
                self.keyboards.borrow_mut().remove(&device_key(&device));
                self.remove_pointing_device(tree, &device);
                self.remove_touchscreen(&device);
            }
            Event::Keyboard(KeyboardEvent::Key(event)) => {
                let pressed = event.key_state() == KeyState::Pressed;
                if logical_key_transition(pressed, event.seat_key_count()) {
                    let layout = self
                        .keyboards
                        .borrow()
                        .get(&device_key(&event.device()))
                        .map_or(KeyboardModifierLayout::Pc, |(_, layout)| *layout);
                    self.input.on_key(
                        tree,
                        timestamp(event.time_usec()),
                        event.key(),
                        pressed,
                        layout,
                    );
                } else {
                    self.input.user_activity.emit(());
                }
            }
            Event::Pointer(PointerEvent::Motion(event)) => {
                self.input.on_pointer_motion(
                    tree,
                    timestamp(event.time_usec()),
                    p(event.dx(), event.dy()),
                    p(event.dx_unaccelerated(), event.dy_unaccelerated()),
                );
            }
            Event::Pointer(PointerEvent::MotionAbsolute(event)) => {
                self.input.on_pointer_motion_normalized(
                    tree,
                    timestamp(event.time_usec()),
                    p(
                        event.absolute_x_transformed(1),
                        event.absolute_y_transformed(1),
                    ),
                );
            }
            Event::Pointer(PointerEvent::Button(event)) => {
                let time = timestamp(event.time_usec());
                let device = event.device();
                let id = device_key(&device);
                let physical = event.button();
                let change = if event.button_state() == ButtonState::Pressed {
                    let selected = self.touchpad_button(&device, physical, time);
                    self.buttons.borrow_mut().press(id, physical, selected)
                } else {
                    self.buttons.borrow_mut().release(id, physical)
                };
                self.deliver_button(tree, time, change);
            }
            Event::Pointer(PointerEvent::ScrollWheel(event)) => {
                let value = |axis| {
                    if event.has_axis(axis) {
                        event.scroll_value_v120(axis) / 120. * AXIS_UNITS_PER_CLICK
                    } else {
                        0.
                    }
                };
                self.input.on_pointer_axis(
                    tree,
                    timestamp(event.time_usec()),
                    p(value(Axis::Horizontal), value(Axis::Vertical)),
                    true,
                );
            }
            Event::Pointer(PointerEvent::ScrollFinger(event)) => {
                let factor = if self
                    .touchpads
                    .borrow()
                    .contains_key(&device_key(&event.device()))
                {
                    self.touchpad_settings.scroll_speed()
                } else {
                    1.
                };
                self.continuous_scroll(tree, timestamp(event.time_usec()), &event, factor);
            }
            Event::Pointer(PointerEvent::ScrollContinuous(event)) => {
                self.continuous_scroll(tree, timestamp(event.time_usec()), &event, 1.)
            }
            Event::Touch(TouchEvent::Down(event)) => self.input.on_touch_down(
                tree,
                timestamp(event.time_usec()),
                event.seat_slot() as i32,
                p(event.x_transformed(1), event.y_transformed(1)),
            ),
            Event::Touch(TouchEvent::Motion(event)) => self.input.on_touch_motion(
                tree,
                timestamp(event.time_usec()),
                event.seat_slot() as i32,
                p(event.x_transformed(1), event.y_transformed(1)),
            ),
            Event::Touch(TouchEvent::Up(event)) => {
                self.input
                    .on_touch_up(tree, timestamp(event.time_usec()), event.seat_slot() as i32)
            }
            Event::Touch(TouchEvent::Cancel(event)) => self
                .input
                .on_touch_cancel(tree, timestamp(event.time_usec())),
            Event::Touch(TouchEvent::Frame(event)) => {
                self.input.on_touch_frame(timestamp(event.time_usec()))
            }
            Event::Gesture(GestureEvent::Swipe(GestureSwipeEvent::Begin(event))) => {
                self.input.on_pointer_gesture_begin(
                    tree,
                    timestamp(event.time_usec()),
                    GestureType::Swipe,
                    event.finger_count() as u32,
                )
            }
            Event::Gesture(GestureEvent::Swipe(GestureSwipeEvent::Update(event))) => {
                self.input.on_pointer_gesture_update(
                    timestamp(event.time_usec()),
                    GestureType::Swipe,
                    p(event.dx(), event.dy()),
                    p(event.dx_unaccelerated(), event.dy_unaccelerated()),
                    1.,
                    0.,
                )
            }
            Event::Gesture(GestureEvent::Swipe(GestureSwipeEvent::End(event))) => {
                self.input.on_pointer_gesture_end(
                    timestamp(event.time_usec()),
                    GestureType::Swipe,
                    event.cancelled(),
                )
            }
            Event::Gesture(GestureEvent::Pinch(GesturePinchEvent::Begin(event))) => {
                self.input.on_pointer_gesture_begin(
                    tree,
                    timestamp(event.time_usec()),
                    GestureType::Pinch,
                    event.finger_count() as u32,
                )
            }
            Event::Gesture(GestureEvent::Pinch(GesturePinchEvent::Update(event))) => {
                self.input.on_pointer_gesture_update(
                    timestamp(event.time_usec()),
                    GestureType::Pinch,
                    p(event.dx(), event.dy()),
                    p(event.dx_unaccelerated(), event.dy_unaccelerated()),
                    event.scale(),
                    event.angle_delta(),
                )
            }
            Event::Gesture(GestureEvent::Pinch(GesturePinchEvent::End(event))) => {
                self.input.on_pointer_gesture_end(
                    timestamp(event.time_usec()),
                    GestureType::Pinch,
                    event.cancelled(),
                )
            }
            Event::Gesture(GestureEvent::Hold(GestureHoldEvent::Begin(event))) => {
                self.input.on_pointer_gesture_begin(
                    tree,
                    timestamp(event.time_usec()),
                    GestureType::Hold,
                    event.finger_count() as u32,
                )
            }
            Event::Gesture(GestureEvent::Hold(GestureHoldEvent::End(event))) => {
                self.input.on_pointer_gesture_end(
                    timestamp(event.time_usec()),
                    GestureType::Hold,
                    event.cancelled(),
                )
            }
            _ => {}
        }
    }
    fn continuous_scroll(
        &self,
        tree: &mut SurfaceHierarchy,
        time: Timestamp,
        event: &impl PointerScrollEvent,
        factor: f64,
    ) {
        let value = |axis| {
            if event.has_axis(axis) {
                event.scroll_value(axis) * factor
            } else {
                0.
            }
        };
        let offset = p(value(Axis::Horizontal), value(Axis::Vertical));
        if offset.x == 0. && offset.y == 0. {
            self.input.on_pointer_axis_stop(tree, time);
        } else {
            self.input.on_pointer_axis(tree, time, offset, false);
        }
    }
    fn update_leds(&self) {
        let leds = self.input.seat().client_xkb_tracker().leds();
        if self.leds.replace(leds) == leds {
            return;
        }
        for (device, _) in self.keyboards.borrow_mut().values_mut() {
            device.led_update(Led::from_bits_retain(leds));
        }
    }
}
impl SeatObserver for LibinputBackend {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_keyboard_modifier_updated(&self, _: &Seat) {
        self.update_leds();
    }
    fn on_keyboard_layout_updated(&self, _: &Seat) {
        self.update_leds();
    }
}
impl Drop for LibinputBackend {
    fn drop(&mut self) {
        self.input.set_vt_switch_handler(None);
        self.input.seat().set_has_touch(false);
        if let Some(observer) = self.observer.get() {
            self.input.seat().remove_observer(observer);
        }
        self.settings_subscriptions.get_mut().clear();
        // Original unrefs its devices before destroying the context, which
        // returns every descriptor through close_restricted.
        self.mice.get_mut().clear();
        self.touchpads.get_mut().clear();
        self.touchscreens.get_mut().clear();
        self.keyboards.get_mut().clear();
        self.context.get_mut().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::{input::libinput_context::RestrictedDevices, session::session::OpenedDevice},
        core::main_loop::MainLoop,
        input::{evdev_codes as ev, types::button_flag_from_evdev},
    };
    use lawn_toolkit::base::{geometry::Size, signal::Signal, uuid::Uuid};
    use std::os::fd::{BorrowedFd, OwnedFd};
    #[derive(Default)]
    struct NoDevices {
        changed: Signal<bool>,
        vts: RefCell<Vec<i32>>,
    }
    impl Session for NoDevices {
        fn seat_name(&self) -> String {
            "test-no-devices".into()
        }
        fn is_active(&self) -> bool {
            true
        }
        fn open_device(&self, _: &std::path::Path) -> Option<OpenedDevice> {
            None
        }
        fn close_device(&self, _: DeviceId) {}
        fn open_device_owned(&self, _: &std::path::Path) -> Result<(DeviceId, OwnedFd), i32> {
            Err(libc::ENODEV)
        }
        fn close_device_owned(&self, _: DeviceId, _: OwnedFd) {}
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, vt: i32) {
            self.vts.borrow_mut().push(vt);
        }
        fn active_changed(&self) -> &Signal<bool> {
            &self.changed
        }
    }
    struct Fixture {
        backend: Rc<LibinputBackend>,
        input: Rc<InputManager>,
        dispatcher: SurfaceDispatcher,
        seat: Rc<Seat>,
        session: Rc<NoDevices>,
        main: MainLoop,
        directory: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let main = MainLoop::new().unwrap();
            let seat = Seat::new();
            let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
            let input =
                InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
            dispatcher
                .mutate(|tree| input.set_bounds(tree, Size::new(800, 600)))
                .unwrap();
            let session = Rc::new(NoDevices::default());
            let directory =
                std::env::temp_dir().join(format!("lawn-libinput-backend-{}", Uuid::generate()));
            std::fs::create_dir_all(&directory).unwrap();
            let backend = LibinputBackend::new_state(
                session.clone(),
                input.clone(),
                dispatcher.clone(),
                main.event_loop().clone(),
                Some(directory.join("compositor.conf")),
            );
            // The actual native path context has no devices; do not enumerate
            // or open udev seat devices belonging to the user's desktop.
            let restricted = RestrictedDevices::new(session.clone());
            let context = libinput::Libinput::new_from_path(restricted.clone());
            let weak = Rc::downgrade(&backend);
            let native = LibinputContext::with_context(
                context,
                restricted,
                main.event_loop(),
                Rc::new(move |event| {
                    if let Some(backend) = weak.upgrade() {
                        backend.queue_event(event);
                    }
                }),
            )
            .unwrap();
            backend.context.replace(Some(native));
            backend.dispatch();
            Self {
                backend,
                input,
                dispatcher,
                seat,
                session,
                main,
                directory,
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    #[test]
    fn source_attached_backend_delivers_only_aggregate_button_transitions() {
        let f = Fixture::new();
        let activity = Rc::new(Cell::new(0));
        let count = activity.clone();
        let _subscription = f
            .input
            .user_activity
            .connect(move |_| count.set(count.get() + 1));
        f.dispatcher
            .mutate(|tree| {
                let b = &f.backend;
                let change = b.buttons.borrow_mut().press(1, BTN_LEFT, BTN_RIGHT);
                b.deliver_button(tree, 1, change);
                assert_eq!(f.seat.pressed_buttons(), button_flag_from_evdev(BTN_RIGHT));
                let change = b.buttons.borrow_mut().press(2, BTN_RIGHT, BTN_RIGHT);
                b.deliver_button(tree, 2, change);
                let change = b.buttons.borrow_mut().release(1, BTN_LEFT);
                b.deliver_button(tree, 3, change);
                assert_eq!(f.seat.pressed_buttons(), button_flag_from_evdev(BTN_RIGHT));
                let change = b.buttons.borrow_mut().release(2, BTN_RIGHT);
                b.deliver_button(tree, 4, change);
                assert_eq!(f.seat.pressed_buttons(), 0);
            })
            .unwrap();
        assert_eq!(activity.get(), 4);
    }
    #[test]
    fn source_backend_vt_handler_uses_session_and_detaches_on_drop() {
        let f = Fixture::new();
        f.dispatcher
            .mutate(|tree| {
                for code in [ev::KEY_LEFTCTRL, ev::KEY_LEFTALT, ev::KEY_F1] {
                    f.input
                        .on_key(tree, 1, code, true, KeyboardModifierLayout::Pc);
                }
                f.input
                    .on_key(tree, 2, ev::KEY_F1, false, KeyboardModifierLayout::Pc);
                for code in [ev::KEY_LEFTALT, ev::KEY_LEFTCTRL] {
                    f.input
                        .on_key(tree, 3, code, false, KeyboardModifierLayout::Pc);
                }
            })
            .unwrap();
        assert_eq!(*f.session.vts.borrow(), vec![1]);
        let input = f.input.clone();
        let dispatcher = f.dispatcher.clone();
        let session = f.session.clone();
        drop(f);
        dispatcher
            .mutate(|tree| {
                for code in [ev::KEY_LEFTCTRL, ev::KEY_LEFTALT, ev::KEY_F1 + 1] {
                    input.on_key(tree, 4, code, true, KeyboardModifierLayout::Pc);
                }
            })
            .unwrap();
        assert_eq!(*session.vts.borrow(), vec![1]);
    }
    #[test]
    fn actual_native_context_settings_dispatch_and_suspend_without_devices() {
        let f = Fixture::new();
        assert!(f.backend.context().unwrap().is_active());
        assert!(!f.backend.mouse_settings.available());
        assert!(!f.backend.touchpad_settings.available());
        assert!(f.backend.touchscreen_settings.devices().is_empty());
        f.backend.mouse_settings.set_left_handed(true);
        f.backend.touchpad_settings.set_enabled(false);
        f.backend
            .touchscreen_settings
            .set_device_enabled("test panel", false);
        f.main.event_loop().dispatch().unwrap();
        f.backend.set_active(false);
        assert!(!f.backend.context().unwrap().is_active());
        f.backend.set_active(true);
        assert!(f.backend.context().unwrap().is_active());
    }
    #[test]
    fn source_microseconds_are_scheduler_nanoseconds() {
        assert_eq!(timestamp(0), 0);
        assert_eq!(timestamp(1234567), 1234567000);
        assert_eq!(timestamp(u64::MAX), i64::MAX);
    }
}
