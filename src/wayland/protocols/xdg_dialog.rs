// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::wm::shell_surface::ShellSurface;
use std::rc::Rc;
use wayland_protocols::xdg::{
    dialog::v1::server::{xdg_dialog_v1 as dialog, xdg_wm_dialog_v1 as manager},
    shell::server::xdg_toplevel,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    backend::{ClientId, GlobalId},
};
pub const XDG_DIALOG_VERSION: u32 = 1;
pub(super) struct Dialog {
    toplevel: Weak<xdg_toplevel::XdgToplevel>,
}
impl Dialog {
    fn shell(&self, state: &ProtocolState) -> Option<Rc<ShellSurface>> {
        state.shell_surface_for_toplevel(&self.toplevel.upgrade().ok()?)
    }
}
pub fn create_xdg_dialog_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::XdgWmDialogV1, _>(XDG_DIALOG_VERSION, ())
}
impl GlobalDispatch<manager::XdgWmDialogV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::XdgWmDialogV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::XdgWmDialogV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &manager::XdgWmDialogV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetXdgDialog { id, toplevel } = request {
            let native = init.init(id, ());
            if let Some(shell) = state.shell_surface_for_toplevel(&toplevel) {
                if shell.has_dialog_object() {
                    r.post_error(
                        manager::Error::AlreadyUsed,
                        "the toplevel already has a dialog object",
                    );
                    return;
                }
                shell.set_has_dialog_object(true);
            }
            state.xdg_dialogs.insert(
                native.id(),
                Dialog {
                    toplevel: toplevel.downgrade(),
                },
            );
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &manager::XdgWmDialogV1, _: &()) {}
}
impl Dispatch<dialog::XdgDialogV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &dialog::XdgDialogV1,
        request: dialog::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(shell) = state.xdg_dialogs.get(&r.id()).and_then(|d| d.shell(state)) else {
            return;
        };
        match request {
            dialog::Request::SetModal => {
                state.mutate_surfaces(|t| shell.set_modal(t, true));
            }
            dialog::Request::UnsetModal => {
                state.mutate_surfaces(|t| shell.set_modal(t, false));
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &dialog::XdgDialogV1, _: &()) {
        if let Some(shell) = state
            .xdg_dialogs
            .remove(&r.id())
            .and_then(|d| d.shell(state))
        {
            state.surfaces.mutate_when_idle(move |t| {
                shell.set_has_dialog_object(false);
                shell.set_modal(t, false);
            });
        }
    }
}
