// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    forwarded_keys::ForwardedKeys,
    input_method_relay::protocol::zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    wayland_keyboard_delegate::timestamp_ms,
};
use crate::{
    input::{
        seat::Seat,
        types::{KeyRepeatSettings, Timestamp},
    },
    wayland::serial_tracker::{EventType, SerialTracker},
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    os::fd::AsFd,
};
use wayland_server::protocol::wl_keyboard;
use wayland_server::{Resource, Weak as WlWeak};
pub(super) struct KeyboardGrab {
    pub resource: WlWeak<ZwpInputMethodKeyboardGrabV2>,
    pub generation: u32,
}
impl KeyboardGrab {
    pub fn new(resource: &ZwpInputMethodKeyboardGrabV2, generation: u32) -> Self {
        Self {
            resource: resource.downgrade(),
            generation,
        }
    }
    pub fn send_keymap(&self, seat: &Seat, recent: &RefCell<VecDeque<String>>) -> io::Result<()> {
        let r = self.resource.upgrade().map_err(io::Error::other)?;
        let keymap = seat.client_xkb_tracker().keymap();
        let size = u32::try_from(keymap.len() + 1).map_err(io::Error::other)?;
        let fd = rustix::fs::memfd_create("cutefish-keymap", rustix::fs::MemfdFlags::CLOEXEC)?;
        let mut file = File::from(fd);
        file.write_all(keymap.as_bytes())?;
        file.write_all(&[0])?;
        file.seek(SeekFrom::Start(0))?;
        r.keymap(wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), size);
        let mut recent = recent.borrow_mut();
        if recent.back() != Some(&keymap) {
            recent.push_back(keymap);
            if recent.len() > 8 {
                recent.pop_front();
            }
        }
        Ok(())
    }
    pub fn send_repeat(&self, settings: KeyRepeatSettings) {
        if let Ok(r) = self.resource.upgrade() {
            let rate = if !settings.enabled || settings.interval.as_millis() == 0 {
                0
            } else {
                (1000.0 / settings.interval.as_millis() as f64)
                    .round()
                    .max(1.0) as i32
            };
            r.repeat_info(
                rate,
                settings.delay.as_millis().min(i32::MAX as u128) as i32,
            );
        }
    }
    pub fn send_modifiers(&self, seat: &Seat, serials: &SerialTracker) {
        if let Ok(r) = self.resource.upgrade() {
            let modifiers = seat.client_xkb_tracker().modifiers();
            r.modifiers(
                serials.next_serial(EventType::OtherEvent),
                modifiers.depressed,
                modifiers.latched,
                modifiers.locked,
                modifiers.group,
            );
        }
    }
    pub fn send_key(
        &self,
        serials: &SerialTracker,
        forwarded: &mut ForwardedKeys,
        timestamp: Timestamp,
        key: u32,
        pressed: bool,
    ) -> bool {
        let Ok(r) = self.resource.upgrade() else {
            return false;
        };
        let time = timestamp_ms(timestamp);
        forwarded.record_grab(time, key, pressed);
        r.key(
            serials.next_serial(EventType::OtherEvent),
            time,
            key,
            if pressed {
                wl_keyboard::KeyState::Pressed
            } else {
                wl_keyboard::KeyState::Released
            },
        );
        true
    }
}
