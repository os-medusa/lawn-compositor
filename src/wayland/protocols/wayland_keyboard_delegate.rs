// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wayland_keyboard_delegate.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::wl_seat::{SeatContext, Wire};
use crate::{
    compositor::sub_surface::SurfaceId,
    input::{
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        types::{KeyRepeatSettings, KeyboardModifiers, Timestamp},
    },
    wayland::serial_tracker::EventType,
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{Seek, SeekFrom, Write},
    os::fd::AsFd,
};
use wayland_server::{
    Resource, Weak as WlWeak,
    protocol::{wl_keyboard, wl_surface},
};

pub(super) struct WaylandKeyboardDelegate {
    wire: Wire<wl_keyboard::WlKeyboard>,
    focus: RefCell<Option<WlWeak<wl_surface::WlSurface>>>,
    modifiers: Cell<KeyboardModifiers>,
}
impl WaylandKeyboardDelegate {
    pub(super) fn new(context: SeatContext, resource: &wl_keyboard::WlKeyboard) -> Self {
        Self {
            wire: Wire::new(context, resource),
            focus: RefCell::default(),
            modifiers: Cell::default(),
        }
    }
    fn send_modifiers(&self) {
        if let Some((resource, server, client)) = self.wire.live() {
            let mods = self.modifiers.get();
            let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
            resource.modifiers(
                serial,
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.group,
            );
            Wire::<wl_keyboard::WlKeyboard>::flush(&server, &client);
        }
    }
}
pub(super) fn timestamp_ms(timestamp: Timestamp) -> u32 {
    (timestamp / 1_000_000) as u32
}
fn repeat_rate(settings: KeyRepeatSettings) -> i32 {
    if !settings.enabled || settings.interval.as_millis() == 0 {
        return 0;
    }
    (1000.0 / settings.interval.as_millis() as f64)
        .round()
        .max(1.) as i32
}
impl KeyboardDelegate for WaylandKeyboardDelegate {
    fn can_accept_keyboard_events_for_surface(&self, id: SurfaceId) -> bool {
        self.wire.accepts(id)
    }
    fn on_keyboard_enter(&self, id: SurfaceId, pressed: &PressedKeys) {
        if let Some((resource, server, client)) = self.wire.live() {
            let Some(surface) = self.wire.context.surface_for(id, &client) else {
                return;
            };
            *self.focus.borrow_mut() = Some(surface.downgrade());
            let keys = pressed
                .values()
                .flat_map(|key| key.code.to_ne_bytes())
                .collect::<Vec<_>>();
            let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
            self.wire.selection_serial(&server, &client, serial);
            resource.enter(serial, &surface, keys);
            self.send_modifiers();
        }
    }
    fn on_keyboard_leave(&self, id: SurfaceId) {
        self.focus.borrow_mut().take();
        if let Some((resource, server, client)) = self.wire.live() {
            let tracker = server.serial_tracker();
            tracker.clear_interactions(&resource);
            let Some(surface) = self.wire.context.surface_for(id, &client) else {
                return;
            };
            let serial = tracker.next_serial(EventType::OtherEvent);
            self.wire.selection_serial(&server, &client, serial);
            resource.leave(serial, &surface);
            Wire::<wl_keyboard::WlKeyboard>::flush(&server, &client);
        }
    }
    fn on_keyboard_key(&self, timestamp: Timestamp, code: u32, pressed: bool) -> u32 {
        let Some((resource, server, client)) = self.wire.live() else {
            return 0;
        };
        let tracker = server.serial_tracker();
        let serial = tracker.maybe_next_key_serial();
        tracker.reset_key_serial();
        if pressed {
            tracker.record_activation_serial(serial, &resource);
            if let Some(surface) = self.focus.borrow().as_ref().and_then(|r| r.upgrade().ok()) {
                tracker.record_interaction(serial, &resource, &surface, None);
            }
        }
        self.wire.selection_serial(&server, &client, serial);
        resource.key(
            serial,
            timestamp_ms(timestamp),
            code,
            if pressed {
                wl_keyboard::KeyState::Pressed
            } else {
                wl_keyboard::KeyState::Released
            },
        );
        Wire::<wl_keyboard::WlKeyboard>::flush(&server, &client);
        serial
    }
    fn on_keyboard_modifiers(&self, modifiers: KeyboardModifiers) {
        if self.modifiers.replace(modifiers) != modifiers {
            self.send_modifiers();
        }
    }
    fn on_key_repeat_settings_changed(&self, settings: KeyRepeatSettings) {
        if let Some((resource, server, client)) = self.wire.live() {
            if resource.version() >= 4 {
                resource.repeat_info(
                    repeat_rate(settings),
                    settings.delay.as_millis().min(i32::MAX as u128) as i32,
                );
                Wire::<wl_keyboard::WlKeyboard>::flush(&server, &client);
            }
        }
    }
    fn on_keyboard_layout_updated(&self, keymap: &str) {
        let Some((resource, server, client)) = self.wire.live() else {
            return;
        };
        let Ok(size) = u32::try_from(keymap.len().saturating_add(1)) else {
            return;
        };
        let Ok(fd) = rustix::fs::memfd_create("cutefish-keymap", rustix::fs::MemfdFlags::CLOEXEC)
        else {
            return;
        };
        let mut file = File::from(fd);
        if file
            .write_all(keymap.as_bytes())
            .and_then(|_| file.write_all(&[0]))
            .and_then(|_| file.seek(SeekFrom::Start(0)))
            .is_err()
        {
            return;
        }
        resource.keymap(wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), size);
        Wire::<wl_keyboard::WlKeyboard>::flush(&server, &client);
        self.modifiers.set(KeyboardModifiers::default());
    }
}
