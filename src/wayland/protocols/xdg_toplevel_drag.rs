// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, wl_data_device_manager::claim_drag_source};
use crate::{
    wayland::server::Server,
    wm::{toplevel_drag::ToplevelDrag, window_manager::WindowManager},
};
use lawn_toolkit::base::geometry::Point;
use std::{io, rc::Rc};
use wayland_protocols::xdg::toplevel_drag::v1::server::{
    xdg_toplevel_drag_manager_v1 as manager, xdg_toplevel_drag_v1 as drag,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
};
pub const XDG_TOPLEVEL_DRAG_VERSION: u32 = 1;
#[derive(Clone, Copy)]
pub struct GlobalData(u64);
pub fn create_xdg_toplevel_drag_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
) -> io::Result<GlobalId> {
    let data = server.with_state_mut(|state| {
        state.next_toplevel_drag_global = state
            .next_toplevel_drag_global
            .checked_add(1)
            .expect("toplevel drag global identity exhausted");
        let id = state.next_toplevel_drag_global;
        state
            .toplevel_drag_globals
            .insert(id, Rc::downgrade(manager));
        GlobalData(id)
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::XdgToplevelDragManagerV1, _>(
            XDG_TOPLEVEL_DRAG_VERSION,
            data,
        ))
}
impl GlobalDispatch<manager::XdgToplevelDragManagerV1, GlobalData> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::XdgToplevelDragManagerV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl Dispatch<manager::XdgToplevelDragManagerV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::XdgToplevelDragManagerV1,
        request: manager::Request,
        data: &GlobalData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetXdgToplevelDrag { id, data_source } = request {
            let native = init.init(id, ());
            let Some(source) = claim_drag_source(state, client, &data_source) else {
                r.post_error(
                    manager::Error::InvalidSource,
                    "the data source is used or already has a toplevel drag",
                );
                return;
            };
            let Some(manager) = state
                .toplevel_drag_globals
                .get(&data.0)
                .and_then(|m| m.upgrade())
            else {
                return;
            };
            state
                .toplevel_drags
                .insert(native.id(), ToplevelDrag::new(&manager, source));
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &manager::XdgToplevelDragManagerV1, _: &GlobalData) {
    }
}
impl Dispatch<drag::XdgToplevelDragV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &drag::XdgToplevelDragV1,
        request: drag::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state.toplevel_drags.get(&r.id()).cloned() else {
            return;
        };
        match request {
            drag::Request::Destroy => {
                if binding.is_dragging() {
                    r.post_error(drag::Error::OngoingDrag, "the drag has not ended");
                }
            }
            drag::Request::Attach {
                toplevel,
                x_offset: x,
                y_offset: y,
            } => {
                if binding.has_toplevel() {
                    r.post_error(
                        drag::Error::ToplevelAttached,
                        "a toplevel is already attached",
                    );
                    return;
                }
                if let Some(root) = state
                    .shell_surface_for_toplevel(&toplevel)
                    .and_then(|s| s.root_surface())
                {
                    state.mutate_surfaces(|t| binding.attach(t, root, Point::new(x, y)));
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &drag::XdgToplevelDragV1, _: &()) {
        if let Some(binding) = state.toplevel_drags.remove(&r.id()) {
            state
                .surfaces
                .mutate_when_idle(move |t| binding.shutdown(t));
        }
    }
}
