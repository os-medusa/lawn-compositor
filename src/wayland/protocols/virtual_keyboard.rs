// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::input::{
    evdev_codes,
    seat::Seat,
    types::{ShortcutConvention, Timestamp},
};
use std::{
    collections::{BTreeMap, VecDeque},
    os::fd::OwnedFd,
};
use wayland_server::protocol::wl_keyboard;
pub(super) struct VirtualKeyboard {
    keymap: bool,
    matches_seat_keymap: bool,
    typist: bool,
    pressed: BTreeMap<u32, u32>,
}
impl VirtualKeyboard {
    pub fn new(typist: bool) -> Self {
        Self {
            keymap: false,
            matches_seat_keymap: false,
            typist,
            pressed: BTreeMap::new(),
        }
    }
    pub fn has_keymap(&self) -> bool {
        self.keymap
    }
    pub fn matches_seat_keymap(&self) -> bool {
        self.matches_seat_keymap
    }
    pub fn is_typist(&self) -> bool {
        self.typist
    }
    /// Source keymap validation: a typist's codes mean the seat's keys;
    /// the method may use only current or eight actually grabbed keymaps.
    /// Owned fd closes on every path, and allocation is bounded by the
    /// actual keymaps' lengths, not the untrusted size.
    pub fn set_keymap(
        &mut self,
        format: u32,
        fd: OwnedFd,
        size: u32,
        expected: &str,
        recent: &VecDeque<String>,
    ) -> bool {
        self.matches_seat_keymap = false;
        self.keymap =
            format == wl_keyboard::KeymapFormat::XkbV1 as u32 && (self.typist || size > 0);
        if self.typist {
            return self.keymap;
        }
        if !self.keymap {
            return true;
        }
        let size = size as usize;
        let candidate_size = |s: &str| s.len().checked_add(1) == Some(size);
        if !candidate_size(expected) && !recent.iter().any(|s| candidate_size(s)) {
            return true;
        }
        let mut bytes = vec![0u8; size];
        if rustix::io::pread(&fd, &mut bytes, 0).ok() != Some(size) {
            return true;
        }
        let matches = |candidate: &str| {
            candidate_size(candidate)
                && bytes.last() == Some(&0)
                && bytes[..size - 1] == *candidate.as_bytes()
        };
        self.matches_seat_keymap = matches(expected) || recent.iter().any(|s| matches(s));
        true
    }
    pub fn type_key(&mut self, seat: &Seat, timestamp: Timestamp, key: u32, pressed: bool) {
        let key = if pressed {
            if self.pressed.contains_key(&key) {
                return;
            }
            let mapped = if seat.shortcut_convention() == ShortcutConvention::Command {
                match key {
                    evdev_codes::KEY_LEFTCTRL => evdev_codes::KEY_LEFTMETA,
                    evdev_codes::KEY_RIGHTCTRL => evdev_codes::KEY_RIGHTMETA,
                    evdev_codes::KEY_LEFTMETA => evdev_codes::KEY_LEFTCTRL,
                    evdev_codes::KEY_RIGHTMETA => evdev_codes::KEY_RIGHTCTRL,
                    _ => key,
                }
            } else {
                key
            };
            let already_held = self.pressed.values().any(|&code| code == mapped);
            self.pressed.insert(key, mapped);
            if already_held {
                return;
            }
            mapped
        } else {
            // Release the key that actually entered the translator, even if
            // the shortcut convention changed while the client held it.
            let Some(mapped) = self.pressed.remove(&key) else {
                return;
            };
            if self.pressed.values().any(|&code| code == mapped) {
                return;
            }
            mapped
        };
        seat.dispatch_key(timestamp, key, pressed);
    }
    pub fn release(&mut self, seat: &Seat, timestamp: Timestamp) {
        if seat.was_shutdown() {
            return;
        }
        for key in self.pressed.keys().copied().collect::<Vec<_>>() {
            self.type_key(seat, timestamp, key, false);
        }
    }
}

use super::{
    ProtocolState, input_method_relay::InputMethodManager, native_input_method_v2::Authorizer,
};
use crate::{render::output_scheduler::monotonic_now, wayland::server::Server};
use std::{cell::RefCell, io, rc::Rc};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
};
pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/virtual-keyboard-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/virtual-keyboard-unstable-v1.xml");
}
use protocol::{zwp_virtual_keyboard_manager_v1 as manager, zwp_virtual_keyboard_v1 as keyboard};
#[derive(Clone)]
pub struct ManagerData {
    id: u64,
    authorize: Authorizer,
    typists: Authorizer,
}
pub fn create_virtual_keyboard_v1_global(
    server: &Rc<Server<ProtocolState>>,
    relay: Rc<InputMethodManager>,
    authorize: Authorizer,
    typists: Authorizer,
) -> io::Result<GlobalId> {
    let id = server.with_state_mut(|state| {
        state.next_text_input_manager += 1;
        let id = state.next_text_input_manager;
        state.text_input_managers.insert(id, relay);
        id
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::ZwpVirtualKeyboardManagerV1, _>(
            1,
            ManagerData {
                id,
                authorize,
                typists,
            },
        ))
}
impl GlobalDispatch<manager::ZwpVirtualKeyboardManagerV1, ManagerData> for ProtocolState {
    fn can_view(client: Client, data: &ManagerData) -> bool {
        (data.authorize)(&client) || (data.typists)(&client)
    }
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<manager::ZwpVirtualKeyboardManagerV1>,
        data: &ManagerData,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(r, data.clone());
        if let Some(relay) = state.text_input_managers.get(&data.id) {
            relay.register_resource(&r);
        }
        if !(data.authorize)(client) && !(data.typists)(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "Virtual keyboard not authorized".into(),
                },
            );
        }
    }
}
impl Dispatch<manager::ZwpVirtualKeyboardManagerV1, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::ZwpVirtualKeyboardManagerV1,
        request: manager::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::CreateVirtualKeyboard { seat, id } = request;
        let Some(relay) = state.text_input_managers.get(&data.id) else {
            return;
        };
        if !state
            .seat_from_resource(&seat)
            .is_some_and(|seat| Rc::ptr_eq(&seat, relay.seat()))
        {
            r.post_error(manager::Error::Unauthorized, "Unknown seat");
            return;
        }
        let authorized = (data.authorize)(client);
        let typist = !authorized && (data.typists)(client);
        if !authorized && !typist {
            r.post_error(
                manager::Error::Unauthorized,
                "Virtual keyboard not authorized",
            );
            return;
        }
        let native = init.init(id, data.clone());
        relay.register_resource(&native);
        state.native_virtual_keyboards.insert(
            native.id(),
            Rc::new(RefCell::new(VirtualKeyboard::new(typist))),
        );
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &manager::ZwpVirtualKeyboardManagerV1,
        data: &ManagerData,
    ) {
        if let Some(relay) = state.text_input_managers.get(&data.id) {
            relay.forget_resource(&r.id());
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<keyboard::ZwpVirtualKeyboardV1, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &keyboard::ZwpVirtualKeyboardV1,
        request: keyboard::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(v) = state.native_virtual_keyboards.get(&r.id()).cloned() else {
            return;
        };
        let Some(relay) = state.text_input_managers.get(&data.id).cloned() else {
            return;
        };
        let mut v = v.borrow_mut();
        match request {
            keyboard::Request::Keymap { format, fd, size } => {
                let expected = relay.seat().client_xkb_tracker().keymap();
                if !v.set_keymap(format, fd, size, &expected, &relay.recent_keymaps()) {
                    r.post_error(0u32, "An XKB keymap is required");
                }
            }
            keyboard::Request::Key { time, key, state } => {
                if !v.has_keymap() {
                    r.post_error(keyboard::Error::NoKeymap, "No keymap");
                    return;
                }
                if v.is_typist() {
                    if state <= 1 && (state == 0 || relay.usable()) {
                        v.type_key(relay.seat(), monotonic_now(), key, state != 0);
                    }
                    return;
                }
                if v.matches_seat_keymap() && state <= 1 {
                    relay.forward_key(client.id(), time, key, state != 0);
                }
            }
            keyboard::Request::Modifiers { .. } => {
                if !v.has_keymap() {
                    r.post_error(keyboard::Error::NoKeymap, "No keymap");
                }
            }
            _ => {}
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &keyboard::ZwpVirtualKeyboardV1,
        data: &ManagerData,
    ) {
        if let Some(v) = state.native_virtual_keyboards.remove(&r.id()) {
            if let Some(relay) = state.text_input_managers.get(&data.id) {
                v.borrow_mut().release(relay.seat(), monotonic_now());
                relay.forget_resource(&r.id());
            }
        }
        state.prune_retired_text_input_managers();
    }
}
