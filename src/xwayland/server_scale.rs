// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD license in LICENSE.
// XwaylandServer::{applyScale,applyCursorScale}. No process-wide client scale.
use super::xwm_resources::x11_cursor_size;
use crate::wayland::{protocols::ProtocolState, server::Server};
use std::io;
use wayland_server::{
    Client, Resource,
    protocol::{wl_pointer::WlPointer, wl_surface::WlSurface},
};
pub fn apply_cursor_scale(
    server: &Server<ProtocolState>,
    client: &Client,
    scale: f64,
    size: i32,
    theme: &str,
) {
    if size > 0 {
        let (px, _) = x11_cursor_size(size, scale, theme);
        server.set_cursor_scale(&client.id(), f64::from(px) / f64::from(size));
    }
}
pub fn apply_scale(
    server: &Server<ProtocolState>,
    client: &Client,
    scale: f64,
    size: i32,
    theme: &str,
) -> io::Result<()> {
    server.set_client_scale(&client.id(), scale);
    apply_cursor_scale(server, client, scale, size, theme);
    let cursor_scale = server.cursor_scale(&client.id());
    let handle = server.handle();
    let mut objects = vec![];
    // Do not re-enter the backend from the enumerator; its map is locked.
    handle
        .backend_handle()
        .with_all_objects_for(client.id(), |id| objects.push(id))
        .map_err(io::Error::other)?;
    let (tree, surface_ids, cursors) = server.with_state(|state| {
        let mut ids = vec![];
        let mut cursors = vec![];
        for id in objects {
            match id.interface().name {
                "wl_surface" => {
                    if let Ok(r) = WlSurface::from_id(&handle, id)
                        && let Some(s) = state.surface_resources.surface_from_resource(&r)
                    {
                        ids.push(s)
                    }
                }
                "wl_pointer" => {
                    if let Ok(r) = WlPointer::from_id(&handle, id)
                        && let Some(s) = state
                            .pointer_from_resource(&r)
                            .and_then(|p| p.cursor_surface())
                    {
                        cursors.push(s)
                    }
                }
                _ => {}
            }
        }
        (state.surfaces.clone(), ids, cursors)
    })?;
    tree.mutate(|t| {
        for id in surface_ids {
            if let Some(s) = t.surface_mut(id) {
                s.set_client_scale(scale)
            }
        }
        // The cursor is itself a wl_surface, so its override must be last.
        for id in cursors {
            if let Some(s) = t.surface_mut(id) {
                s.set_client_scale(cursor_scale)
            }
        }
    })
}
