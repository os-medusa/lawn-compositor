// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    input_method_relay::{InputMethodManager, TextInput, TextInputId},
    text_input::{TextInputEdit, TextInputState},
    text_input_v3::{ApplyCommit, TextInputV3State},
};
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    wayland::server::Server,
};
use std::{
    cell::RefCell,
    io,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3 as manager, zwp_text_input_v3 as text,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};
#[derive(Clone, Copy)]
pub struct ManagerData(pub(super) u64);
pub(super) struct NativeTextInputV3 {
    resource: WlWeak<text::ZwpTextInputV3>,
    manager: Weak<InputMethodManager>,
    state: RefCell<TextInputV3State>,
}
impl NativeTextInputV3 {
    fn enter(&self) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        let Some(client) = resource.client() else {
            return;
        };
        if manager.focused_client(&client.id()) {
            if let Some(surface) = manager
                .focused_surface()
                .and_then(|id| manager.surface_resource(id))
            {
                self.state.borrow_mut().focus_changed(true);
                resource.enter(&surface);
            }
        }
    }
    fn commit(self: &Rc<Self>, tree: &mut SurfaceHierarchy) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        let active = manager.active();
        let active_this = active
            .as_ref()
            .is_some_and(|a| a.id() == TextInputId::Native(resource.id()));
        let active_other = active.is_some() && !active_this;
        let action = self.state.borrow_mut().commit(
            resource
                .client()
                .is_some_and(|c| manager.focused_client(&c.id())),
            active_this,
            active_other,
        );
        match action {
            ApplyCommit::None => {}
            ApplyCommit::Deactivate => manager.deactivate(self.as_ref()),
            ApplyCommit::Activate => {
                let text: Rc<dyn TextInput> = self.clone();
                manager.activate(tree, &text, true);
            }
            ApplyCommit::StateChanged => manager.state_changed(self.as_ref(), false),
        }
        self.state
            .borrow()
            .acknowledge(&resource, &manager.current_preedit(self.as_ref()));
    }
}
impl TextInput for NativeTextInputV3 {
    fn id(&self) -> TextInputId {
        TextInputId::Native(self.resource.id())
    }
    fn client(&self) -> Option<ClientId> {
        self.resource.upgrade().ok()?.client().map(|c| c.id())
    }
    fn state(&self) -> TextInputState {
        self.state.borrow().state().clone()
    }
    fn attached(&self) -> bool {
        self.state.borrow().attached()
    }
    fn send_edit(&self, edit: &TextInputEdit) {
        if let Ok(resource) = self.resource.upgrade() {
            self.state.borrow().send_edit(&resource, edit);
        }
    }
    fn focus_changed(
        &self,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        if self.attached() {
            if let (Ok(resource), Some(surface)) = (
                self.resource.upgrade(),
                lost.and_then(|id| manager.surface_resource(id)),
            ) {
                resource.leave(&surface);
            }
        }
        self.state.borrow_mut().focus_changed(false);
        self.enter();
    }
}
/// Register the source v3 interface with the actual relay and native seat.
pub fn create_text_input_v3_global(
    server: &Rc<Server<ProtocolState>>,
    relay: Rc<InputMethodManager>,
) -> io::Result<GlobalId> {
    let data = server.with_state_mut(|state| {
        state.next_text_input_manager += 1;
        let id = state.next_text_input_manager;
        state.text_input_managers.insert(id, relay);
        ManagerData(id)
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::ZwpTextInputManagerV3, _>(1, data))
}
impl GlobalDispatch<manager::ZwpTextInputManagerV3, ManagerData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwpTextInputManagerV3>,
        data: &ManagerData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(resource, *data);
        if let Some(relay) = state.text_input_managers.get(&data.0) {
            relay.register_resource(&resource);
        }
    }
}
impl Dispatch<manager::ZwpTextInputManagerV3, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &manager::ZwpTextInputManagerV3,
        request: manager::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetTextInput { id, seat } = request {
            let Some(relay) = state.text_input_managers.get(&data.0).cloned() else {
                resource.post_error(0u32, "Input method relay unavailable");
                return;
            };
            if !state
                .seat_from_resource(&seat)
                .is_some_and(|seat| Rc::ptr_eq(&seat, relay.seat()))
            {
                resource.post_error(0u32, "Unknown seat");
                return;
            }
            let r = init.init(id, *data);
            relay.register_resource(&r);
            let object = Rc::new(NativeTextInputV3 {
                resource: r.downgrade(),
                manager: Rc::downgrade(&relay),
                state: RefCell::default(),
            });
            let t: Rc<dyn TextInput> = object.clone();
            relay.add(&t);
            object.enter();
            state.native_text_input_v3.insert(r.id(), object);
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &manager::ZwpTextInputManagerV3,
        data: &ManagerData,
    ) {
        if let Some(relay) = state.text_input_managers.get(&data.0) {
            relay.forget_resource(&r.id());
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<text::ZwpTextInputV3, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &text::ZwpTextInputV3,
        request: text::Request,
        _: &ManagerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(object) = state.native_text_input_v3.get(&r.id()).cloned() else {
            return;
        };
        match request {
            text::Request::Enable => object.state.borrow_mut().enable(),
            text::Request::Disable => object.state.borrow_mut().disable(),
            text::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => object.state.borrow_mut().pending_mut().set_surrounding(
                text,
                i64::from(cursor),
                i64::from(anchor),
            ),
            text::Request::SetTextChangeCause { cause } => {
                object.state.borrow_mut().pending_mut().cause = cause.into()
            }
            text::Request::SetContentType { hint, purpose } => {
                object.state.borrow_mut().pending_mut().content =
                    Some((hint.into(), purpose.into()))
            }
            text::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                object
                    .state
                    .borrow_mut()
                    .pending_mut()
                    .set_rectangle(x, y, width, height);
            }
            text::Request::Commit => {
                state.mutate_surfaces(|tree| object.commit(tree));
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &text::ZwpTextInputV3, _: &ManagerData) {
        if let Some(object) = state.native_text_input_v3.remove(&r.id()) {
            if let Some(relay) = object.manager.upgrade() {
                relay.remove(object.as_ref());
                relay.forget_resource(&r.id());
            }
        }
        state.prune_retired_text_input_managers();
    }
}
