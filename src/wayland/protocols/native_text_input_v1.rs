// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_text_input_manager.cc
//           chromium/src/components/exo/text_input.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    ProtocolState,
    input_method_relay::{InputMethodManager, TextInput, TextInputId},
    native_text_input_v3::ManagerData,
    text_input::{TextInputEdit, TextInputState},
    zwp_text_input_v1::{self, content_hint, content_purpose},
};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    wayland::server::Server,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::text_input::zv1::server::{
    zwp_text_input_manager_v1 as manager, zwp_text_input_v1 as text,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};
pub(super) struct NativeTextInputV1 {
    this: Weak<Self>,
    resource: WlWeak<text::ZwpTextInputV1>,
    manager: Weak<InputMethodManager>,
    state: RefCell<TextInputState>,
    surface: Cell<Option<(SurfaceId, ObserverId)>>,
    attached: Cell<bool>,
    serial: Cell<u32>,
}
impl NativeTextInputV1 {
    fn activate(self: &Rc<Self>, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.surface.get().is_some_and(|(s, _)| s == surface) {
            return;
        }
        self.deactivate(tree);
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(id) = tree.add_surface_observer(surface, &observer) else {
            return;
        };
        self.surface.set(Some((surface, id)));
        if self
            .manager
            .upgrade()
            .is_some_and(|r| r.focused_surface() == Some(surface))
        {
            self.attach_input_method(tree);
        }
    }
    fn deactivate(&self, tree: &mut SurfaceHierarchy) {
        self.detach_input_method();
        if let Some((surface, id)) = self.surface.take() {
            tree.remove_surface_observer(surface, id);
        }
    }
    fn attach_input_method(&self, tree: &mut SurfaceHierarchy) {
        let Some(relay) = self.manager.upgrade() else {
            return;
        };
        let (Some((surface, _)), Some(client), Ok(resource)) =
            (self.surface.get(), self.client(), self.resource.upgrade())
        else {
            return;
        };
        if self.attached.get() || !relay.focused_client(&client) {
            return;
        }
        let Some(surface) = relay.surface_resource(surface) else {
            return;
        };
        self.attached.set(true);
        resource.enter(&surface);
        if let Some(me) = self.this.upgrade() {
            let text: Rc<dyn TextInput> = me;
            relay.activate(tree, &text, true);
        }
    }
    fn detach_input_method(&self) {
        if !self.attached.replace(false) {
            return;
        }
        if let Some(relay) = self.manager.upgrade() {
            relay.deactivate(self);
        }
        if let Ok(r) = self.resource.upgrade() {
            r.leave();
        }
    }
    fn changed(&self, batched: bool) {
        if let Some(relay) = self.manager.upgrade() {
            relay.state_changed(self, batched);
        }
    }
}
impl TextInput for NativeTextInputV1 {
    fn id(&self) -> TextInputId {
        TextInputId::Native(self.resource.id())
    }
    fn client(&self) -> Option<ClientId> {
        self.resource.upgrade().ok()?.client().map(|c| c.id())
    }
    fn state(&self) -> TextInputState {
        self.state.borrow().clone()
    }
    fn attached(&self) -> bool {
        self.attached.get()
    }
    fn send_edit(&self, edit: &TextInputEdit) {
        if let Ok(r) = self.resource.upgrade() {
            zwp_text_input_v1::send_edit(&r, &self.state.borrow(), self.serial.get(), edit);
        }
    }
    fn detached(&self, tree: &mut SurfaceHierarchy) {
        if !self.attached.replace(false) {
            return;
        }
        if let Ok(r) = self.resource.upgrade() {
            r.leave();
        }
        self.deactivate(tree);
    }
    fn focus_changed(
        &self,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        let Some((surface, _)) = self.surface.get() else {
            return;
        };
        if gained == lost {
            return;
        }
        if gained == Some(surface) {
            self.attach_input_method(tree);
        } else if lost == Some(surface) {
            self.deactivate(tree);
        }
    }
}
impl SurfaceObserver for NativeTextInputV1 {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.deactivate(tree);
    }
}
pub fn create_text_input_v1_global(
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
        .create_global::<ProtocolState, manager::ZwpTextInputManagerV1, _>(1, data))
}
impl GlobalDispatch<manager::ZwpTextInputManagerV1, ManagerData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpTextInputManagerV1>,
        data: &ManagerData,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(r, *data);
        if let Some(relay) = state.text_input_managers.get(&data.0) {
            relay.register_resource(&r);
        }
    }
}
impl Dispatch<manager::ZwpTextInputManagerV1, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &manager::ZwpTextInputManagerV1,
        request: manager::Request,
        data: &ManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::CreateTextInput { id } = request {
            let Some(relay) = state.text_input_managers.get(&data.0).cloned() else {
                return;
            };
            let r = init.init(id, *data);
            relay.register_resource(&r);
            let object = Rc::new_cyclic(|weak| NativeTextInputV1 {
                this: weak.clone(),
                resource: r.downgrade(),
                manager: Rc::downgrade(&relay),
                state: RefCell::default(),
                surface: Cell::new(None),
                attached: Cell::new(false),
                serial: Cell::new(0),
            });
            let text: Rc<dyn TextInput> = object.clone();
            relay.add(&text);
            state.native_text_input_v1.insert(r.id(), object);
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &manager::ZwpTextInputManagerV1,
        data: &ManagerData,
    ) {
        if let Some(relay) = state.text_input_managers.get(&data.0) {
            relay.forget_resource(&r.id());
        }
        state.prune_retired_text_input_managers();
    }
}
impl Dispatch<text::ZwpTextInputV1, ManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &text::ZwpTextInputV1,
        request: text::Request,
        _: &ManagerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(object) = state.native_text_input_v1.get(&r.id()).cloned() else {
            return;
        };
        let Some(relay) = object.manager.upgrade() else {
            return;
        };
        match request {
            text::Request::Activate { seat, surface } => {
                let Some(id) = state.surface_resources.surface_from_resource(&surface) else {
                    return;
                };
                if !state
                    .seat_from_resource(&seat)
                    .is_some_and(|s| Rc::ptr_eq(&s, relay.seat()))
                {
                    return;
                }
                state.mutate_surfaces(|tree| object.activate(tree, id));
                r.modifiers_map(zwp_text_input_v1::modifiers_map());
            }
            text::Request::Deactivate { .. } => {
                state.mutate_surfaces(|tree| object.deactivate(tree));
            }
            text::Request::Reset => {
                if object.attached()
                    && relay
                        .active()
                        .is_some_and(|t| t.id() == TextInputId::Native(r.id()))
                {
                    let t: Rc<dyn TextInput> = object.clone();
                    state.mutate_surfaces(|tree| relay.activate(tree, &t, true));
                }
            }
            text::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => {
                object.state.borrow_mut().set_surrounding(
                    text,
                    i64::from(cursor),
                    i64::from(anchor),
                );
                object.changed(true);
            }
            text::Request::SetContentType { hint, purpose } => {
                object.state.borrow_mut().content =
                    Some((content_hint(hint.into()), content_purpose(purpose.into())));
                object.changed(true);
            }
            text::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                if object.state.borrow_mut().set_rectangle(x, y, width, height) {
                    object.changed(true);
                }
            }
            text::Request::CommitState { serial } => {
                object.serial.set(serial);
                object.changed(false);
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &text::ZwpTextInputV1, _: &ManagerData) {
        if let Some(object) = state.native_text_input_v1.remove(&r.id()) {
            state.mutate_surfaces(|tree| object.deactivate(tree));
            if let Some(relay) = object.manager.upgrade() {
                relay.remove(object.as_ref());
                relay.forget_resource(&r.id());
            }
        }
        state.prune_retired_text_input_managers();
    }
}
