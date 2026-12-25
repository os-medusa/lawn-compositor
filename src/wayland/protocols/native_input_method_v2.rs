// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    input_method_popup::Popup,
    input_method_relay::{
        InputMethodManager, NativeMethod,
        protocol::{
            zwp_input_method_keyboard_grab_v2 as grab, zwp_input_method_manager_v2 as manager,
            zwp_input_method_v2 as method, zwp_input_popup_surface_v2 as popup,
        },
    },
};
use crate::wayland::server::Server;
use std::{io, rc::Rc, sync::Arc};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
};
pub type Authorizer = Arc<dyn Fn(&Client) -> bool + Send + Sync>;
#[derive(Clone)]
pub struct ManagerData {
    pub(super) id: u64,
    authorize: Authorizer,
}
pub fn create_input_method_v2_global(
    server: &Rc<Server<ProtocolState>>,
    relay: Rc<InputMethodManager>,
    authorize: Authorizer,
) -> io::Result<GlobalId> {
    let id = server.with_state_mut(|state| {
        state.next_text_input_manager += 1;
        let id = state.next_text_input_manager;
        state.text_input_managers.insert(id, relay);
        id
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::ZwpInputMethodManagerV2, _>(
            1,
            ManagerData { id, authorize },
        ))
}
impl GlobalDispatch<manager::ZwpInputMethodManagerV2, ManagerData> for ProtocolState {
    fn can_view(client: Client, data: &ManagerData) -> bool {
        (data.authorize)(&client)
    }
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<manager::ZwpInputMethodManagerV2>,
        data: &ManagerData,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(r, data.clone());
        if let Some(relay) = state.text_input_managers.get(&data.id) {
            relay.register_resource(&r);
        }
        if !(data.authorize)(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "Input method not authorized".into(),
                },
            );
        }
    }
}
impl Dispatch<manager::ZwpInputMethodManagerV2, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::ZwpInputMethodManagerV2,
        request: manager::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetInputMethod { seat, input_method } = request {
            if !(data.authorize)(client) {
                r.post_error(0u32, "Input method not authorized");
                return;
            }
            let Some(relay) = state.text_input_managers.get(&data.id).cloned() else {
                return;
            };
            if !state
                .seat_from_resource(&seat)
                .is_some_and(|seat| Rc::ptr_eq(&seat, relay.seat()))
            {
                r.post_error(0u32, "Unknown seat");
                return;
            }
            let native = init.init(input_method, data.clone());
            relay.register_resource(&native);
            let method = NativeMethod::new(&native);
            relay.attach_method(method.clone());
            state.native_input_methods.insert(native.id(), method);
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &manager::ZwpInputMethodManagerV2,
        data: &ManagerData,
    ) {
        if let Some(relay) = state.text_input_managers.get(&data.id) {
            relay.forget_resource(&r.id());
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<method::ZwpInputMethodV2, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &method::ZwpInputMethodV2,
        request: method::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(method) = state.native_input_methods.get(&r.id()).cloned() else {
            return;
        };
        let Some(relay) = state.text_input_managers.get(&data.id).cloned() else {
            return;
        };
        match request {
            method::Request::CommitString { text } => {
                if method.set_commit(text).is_err() {
                    r.post_error(0u32, "Invalid commit text");
                }
            }
            method::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                if method.set_preedit(text, cursor_begin, cursor_end).is_err() {
                    r.post_error(0u32, "Invalid preedit text or offsets");
                }
            }
            method::Request::DeleteSurroundingText {
                before_length,
                after_length,
            } => method.set_deletion(before_length, after_length),
            method::Request::Commit { serial } => relay.commit_method(&method, serial),
            method::Request::GetInputPopupSurface { id, surface } => {
                let Some(surface_id) = state.surface_resources.surface_from_resource(&surface)
                else {
                    r.post_error(method::Error::Role, "Surface already has a role");
                    return;
                };
                let role = state.surfaces.read(|tree| tree.has_role(surface_id));
                if role {
                    r.post_error(method::Error::Role, "Surface already has a role");
                    return;
                }
                let native = init.init(id, data.clone());
                relay.register_resource(&native);
                let p = state
                    .mutate_surfaces(|tree| Popup::new(&relay, &native, tree, surface_id, &method))
                    .flatten();
                if let Some(p) = p {
                    relay.add_popup(&p);
                    state.native_input_popups.insert(native.id(), p);
                    state.mutate_surfaces(|tree| relay.update_popups(tree));
                }
            }
            method::Request::GrabKeyboard { keyboard } => {
                let native = init.init(keyboard, data.clone());
                relay.register_resource(&native);
                relay.grab_keyboard(&method, &native, r);
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &method::ZwpInputMethodV2, data: &ManagerData) {
        if let Some(method) = state.native_input_methods.remove(&r.id()) {
            if let Some(relay) = state.text_input_managers.get(&data.id).cloned() {
                let mut ids = relay.method_popup_ids(&method.id());
                if let Some(grab) = relay.method_grab_id(&method.id()) {
                    ids.push(grab);
                }
                relay.remove_method(&method);
                relay.forget_resource(&r.id());
                if let Some(handle) = r.handle().upgrade() {
                    for id in ids {
                        let _ = handle.destroy_object::<ProtocolState>(&id);
                    }
                }
            }
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<popup::ZwpInputPopupSurfaceV2, ManagerData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &popup::ZwpInputPopupSurfaceV2,
        _: popup::Request,
        _: &ManagerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &popup::ZwpInputPopupSurfaceV2,
        data: &ManagerData,
    ) {
        if let Some(popup) = state.native_input_popups.remove(&r.id()) {
            if let Some(relay) = state.text_input_managers.get(&data.id) {
                relay.remove_popup(&popup);
                relay.forget_resource(&r.id());
            }
            state.mutate_surfaces(|tree| popup.cleanup(tree));
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<grab::ZwpInputMethodKeyboardGrabV2, ManagerData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &grab::ZwpInputMethodKeyboardGrabV2,
        _: grab::Request,
        _: &ManagerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &grab::ZwpInputMethodKeyboardGrabV2,
        data: &ManagerData,
    ) {
        if let Some(relay) = state.text_input_managers.get(&data.id) {
            relay.remove_grab(r);
            relay.forget_resource(&r.id());
        }
        state.prune_retired_text_input_managers();
    }
}
