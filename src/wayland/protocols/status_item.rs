// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, xdg_shell::ParentlessPopupResult};
use crate::{
    wayland::{serial_tracker::EventType, server::Server},
    wm::status_items::{StatusItem, StatusItemClient, StatusItems},
};
use std::{io, rc::Rc};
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
    use wayland_protocols::xdg::shell::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::xdg::shell::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-status-item-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-status-item-v1.xml");
}
use protocol::{cutefish_status_item_manager_v1 as manager, cutefish_status_item_v1 as item};
pub const STATUS_ITEM_VERSION: u32 = 1;
#[derive(Clone, Copy)]
pub struct GlobalData(u64);
pub fn create_status_item_global(
    server: &Rc<Server<ProtocolState>>,
    items: &Rc<StatusItems>,
) -> io::Result<GlobalId> {
    let data = server.with_state_mut(|state| {
        state.next_status_item_global = state
            .next_status_item_global
            .checked_add(1)
            .expect("status item identity exhausted");
        let id = state.next_status_item_global;
        state.status_item_globals.insert(id, Rc::downgrade(items));
        GlobalData(id)
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::CutefishStatusItemManagerV1, _>(
            STATUS_ITEM_VERSION,
            data,
        ))
}
fn client_executable(client: &Client, display: &DisplayHandle) -> String {
    let Ok(credentials) = client.get_credentials(display) else {
        return String::new();
    };
    if credentials.pid <= 0 {
        return String::new();
    }
    std::fs::read_link(format!("/proc/{}/exe", credentials.pid))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}
fn callbacks(
    server: &Rc<Server<ProtocolState>>,
    r: &item::CutefishStatusItemV1,
) -> StatusItemClient {
    let weak = r.downgrade();
    let host = Rc::downgrade(server);
    let configure = Rc::new(move |height, max_width| {
        let (Ok(resource), Some(server)) = (weak.upgrade(), host.upgrade()) else {
            return 0;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        resource.configure(serial, height, max_width);
        if let Some(client) = resource.client() {
            let _ = server.flush_client(&client.id());
        }
        serial
    });
    let weak = r.downgrade();
    let appearance = Rc::new(move |dark, foreground| {
        if let Ok(resource) = weak.upgrade() {
            resource.appearance(
                if dark {
                    item::Appearance::Dark
                } else {
                    item::Appearance::Light
                },
                foreground,
            );
        }
    });
    let weak = r.downgrade();
    let highlight = Rc::new(move |highlighted| {
        if let Ok(resource) = weak.upgrade() {
            resource.highlight(u32::from(highlighted));
        }
    });
    let weak = r.downgrade();
    let host = Rc::downgrade(server);
    let placed = Rc::new(move |rect: lawn_toolkit::base::geometry::Rect| {
        if let (Ok(resource), Some(server)) = (weak.upgrade(), host.upgrade()) {
            resource.placed(rect.x(), rect.y(), rect.width(), rect.height());
            if let Some(client) = resource.client() {
                let _ = server.flush_client(&client.id());
            }
        }
    });
    let weak = r.downgrade();
    let unconfigured = Rc::new(move || {
        if let Ok(resource) = weak.upgrade() {
            resource.post_error(
                item::Error::UnconfiguredBuffer,
                "a buffer was committed before the first configure was acknowledged",
            );
        }
    });
    StatusItemClient {
        configure: Some(configure),
        appearance: Some(appearance),
        highlight: Some(highlight),
        placed: Some(placed),
        unconfigured_buffer: Some(unconfigured),
    }
}
impl GlobalDispatch<manager::CutefishStatusItemManagerV1, GlobalData> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::CutefishStatusItemManagerV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl Dispatch<manager::CutefishStatusItemManagerV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::CutefishStatusItemManagerV1,
        request: manager::Request,
        data: &GlobalData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetStatusItem { id, surface } = request {
            let native = init.init(id, ());
            let Some(root) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                r.post_error(manager::Error::Role, "the surface is gone");
                return;
            };
            if state.surfaces.read(|t| t.has_role(root)) {
                r.post_error(manager::Error::Role, "the surface already has a role");
                return;
            }
            let Some((server, items)) = state.server().zip(
                state
                    .status_item_globals
                    .get(&data.0)
                    .and_then(|x| x.upgrade()),
            ) else {
                return;
            };
            let owner = client_executable(client, display);
            if let Some(Some(binding)) = state.mutate_surfaces(|t| {
                StatusItem::new(t, &items, root, owner, callbacks(&server, &native))
            }) {
                state.status_item_bindings.insert(native.id(), binding);
            } else {
                client.kill(
                    display,
                    wayland_backend::protocol::ProtocolError {
                        code: 3,
                        object_id: 1,
                        object_interface: "wl_display".into(),
                        message: "status item resource limit exceeded or role unavailable".into(),
                    },
                );
            }
        }
    }
    fn destroyed(
        _: &mut Self,
        _: ClientId,
        _: &manager::CutefishStatusItemManagerV1,
        _: &GlobalData,
    ) {
    }
}
impl Dispatch<item::CutefishStatusItemV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &item::CutefishStatusItemV1,
        request: item::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state.status_item_bindings.get(&r.id()).cloned() else {
            return;
        };
        match request {
            item::Request::AckConfigure { serial } => {
                if !binding.acknowledge_configure(serial) {
                    r.post_error(
                        item::Error::InvalidSerial,
                        "the serial was never sent or was already acknowledged",
                    );
                }
            }
            item::Request::SetIdentifier { identifier } => {
                if identifier.len() > crate::wm::status_items::MAX_IDENTIFIER_BYTES {
                    r.post_error(
                        item::Error::InvalidValue,
                        "identifier exceeds 256 UTF-8 bytes",
                    );
                } else {
                    binding.set_identifier(identifier);
                }
            }
            item::Request::SetHighlight { highlighted } => {
                if highlighted > 1 {
                    r.post_error(item::Error::InvalidValue, "highlighted must be zero or one");
                    return;
                }
                binding.set_highlight_requested(highlighted != 0);
            }
            item::Request::GetPopup { popup } => {
                let parent = binding
                    .is_placed()
                    .then(|| binding.popup_parent())
                    .flatten();
                let result = state.adopt_parentless_popup(
                    &popup,
                    parent.as_ref(),
                    binding.position(),
                    |shell, bounds| {
                        state.mutate_surfaces(|t| binding.adopt_popup(t, shell, bounds))
                            == Some(true)
                    },
                );
                if result == ParentlessPopupResult::HasParent {
                    r.post_error(item::Error::InvalidPopup, "the popup already has a parent");
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &item::CutefishStatusItemV1, _: &()) {
        if let Some(binding) = state.status_item_bindings.remove(&r.id()) {
            state
                .surfaces
                .mutate_when_idle(move |t| binding.shutdown(t));
        }
    }
}
