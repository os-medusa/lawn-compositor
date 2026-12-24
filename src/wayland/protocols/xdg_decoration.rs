// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/xdg_shell.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::ProtocolState;
use crate::wm::shell_surface::{DecorationMode, ShellSurface};
use std::{cell::Cell, rc::Rc};
use wayland_protocols::xdg::{
    decoration::zv1::server::{
        zxdg_decoration_manager_v1 as manager, zxdg_toplevel_decoration_v1 as decoration,
    },
    shell::server::xdg_toplevel,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
    backend::{ClientId, GlobalId},
};
pub const XDG_DECORATION_VERSION: u32 = 1;
pub(super) struct Decoration {
    resource: Weak<decoration::ZxdgToplevelDecorationV1>,
    toplevel: Weak<xdg_toplevel::XdgToplevel>,
    configured_mode: Cell<Option<DecorationMode>>,
}
impl Decoration {
    fn shell(&self, state: &ProtocolState) -> Option<Rc<ShellSurface>> {
        state.shell_surface_for_toplevel(&self.toplevel.upgrade().ok()?)
    }
    fn configure(&self, state: &ProtocolState, mode: DecorationMode) {
        if self.configured_mode.replace(Some(mode)) == Some(mode) {
            return;
        }
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        resource.configure(match mode {
            DecorationMode::ClientSide => decoration::Mode::ClientSide,
            DecorationMode::ServerSide => decoration::Mode::ServerSide,
        });
        if let Some((server, client)) = state.server().zip(resource.client()) {
            let _ = server.flush_client(&client.id());
        }
    }
    fn request_mode(&self, state: &ProtocolState, requested: Option<DecorationMode>) {
        let Some(shell) = self.shell(state) else {
            return;
        };
        // Source decoration event must precede the xdg surface configure.
        self.configure(state, shell.decoration_mode_for(requested));
        state.mutate_surfaces(|t| shell.set_requested_decoration_mode(t, requested));
    }
}
pub fn create_xdg_decoration_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::ZxdgDecorationManagerV1, _>(
        XDG_DECORATION_VERSION,
        (),
    )
}
impl GlobalDispatch<manager::ZxdgDecorationManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZxdgDecorationManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::ZxdgDecorationManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &manager::ZxdgDecorationManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetToplevelDecoration { id, toplevel } = request {
            let native = init.init(id, ());
            let shell = state.shell_surface_for_toplevel(&toplevel);
            if let Some(shell) = &shell {
                if shell.has_decoration_object() {
                    r.post_error(
                        decoration::Error::AlreadyConstructed,
                        "the toplevel already has a decoration object",
                    );
                    return;
                }
                if shell.root_surface().is_some_and(|id| {
                    state
                        .surfaces
                        .read(|t| t.surface(id).is_some_and(|s| s.has_contents()))
                }) {
                    r.post_error(
                        decoration::Error::UnconfiguredBuffer,
                        "the toplevel already has a buffer attached",
                    );
                    return;
                }
                state.mutate_surfaces(|t| shell.set_has_decoration_object(t, true));
            }
            let binding = Decoration {
                resource: native.downgrade(),
                toplevel: toplevel.downgrade(),
                configured_mode: Cell::new(None),
            };
            if let Some(shell) = shell {
                binding.configure(state, shell.decoration_mode());
            }
            state.xdg_decorations.insert(native.id(), binding);
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &manager::ZxdgDecorationManagerV1, _: &()) {}
}
impl Dispatch<decoration::ZxdgToplevelDecorationV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &decoration::ZxdgToplevelDecorationV1,
        request: decoration::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state.xdg_decorations.get(&r.id()) else {
            return;
        };
        match request {
            decoration::Request::SetMode { mode } => {
                let mode = match mode {
                    WEnum::Value(decoration::Mode::ClientSide) => DecorationMode::ClientSide,
                    WEnum::Value(decoration::Mode::ServerSide) => DecorationMode::ServerSide,
                    _ => {
                        r.post_error(decoration::Error::InvalidMode, "invalid decoration mode");
                        return;
                    }
                };
                binding.request_mode(state, Some(mode));
            }
            decoration::Request::UnsetMode => binding.request_mode(state, None),
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &decoration::ZxdgToplevelDecorationV1, _: &()) {
        if let Some(shell) = state
            .xdg_decorations
            .remove(&r.id())
            .and_then(|d| d.shell(state))
        {
            state
                .surfaces
                .mutate_when_idle(move |t| shell.set_has_decoration_object(t, false));
        }
    }
}
impl ProtocolState {
    // Explicit client destroy is a protocol error with a live decoration;
    // implicit backend teardown/disconnect is not. The old toplevel resource
    // identity becomes inert independently of any later role recreation.
    pub(super) fn check_xdg_decoration_orphan(&self, toplevel: &xdg_toplevel::XdgToplevel) {
        for d in self.xdg_decorations.values() {
            if d.toplevel.id() == toplevel.id() {
                if let Ok(resource) = d.resource.upgrade() {
                    resource.post_error(
                        decoration::Error::Orphaned,
                        "the xdg_toplevel was destroyed before its decoration object",
                    );
                }
            }
        }
    }
}
