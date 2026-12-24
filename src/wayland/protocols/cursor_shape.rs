// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::input::cursor_shape::CursorShape;
use wayland_protocols::wp::cursor_shape::v1::server::{
    wp_cursor_shape_device_v1 as device, wp_cursor_shape_manager_v1 as manager,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::wl_pointer,
};
pub(super) type ShapeDevice = Option<WlWeak<wl_pointer::WlPointer>>;

// The source cursor enum follows v1 CSS shape numbers. An explicit exhaustive
// table avoids transmuting an untrusted protocol number into a Rust enum.
fn shape(value: u32) -> Option<CursorShape> {
    use CursorShape::*;
    const SHAPES: [CursorShape; 34] = [
        Default,
        ContextMenu,
        Help,
        Pointer,
        Progress,
        Wait,
        Cell,
        Crosshair,
        Text,
        VerticalText,
        Alias,
        Copy,
        Move,
        NoDrop,
        NotAllowed,
        Grab,
        Grabbing,
        EResize,
        NResize,
        NeResize,
        NwResize,
        SResize,
        SeResize,
        SwResize,
        WResize,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
        ColResize,
        RowResize,
        AllScroll,
        ZoomIn,
        ZoomOut,
    ];
    value
        .checked_sub(1)
        .and_then(|i| SHAPES.get(i as usize).copied())
}
pub fn create_cursor_shape_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::WpCursorShapeManagerV1, _>(1, ())
}
impl GlobalDispatch<manager::WpCursorShapeManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::WpCursorShapeManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::WpCursorShapeManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::WpCursorShapeManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetPointer {
                cursor_shape_device,
                pointer,
            } => {
                let resource = init.init(cursor_shape_device, ());
                let pointer = pointer
                    .client()
                    .filter(|c| c.id() == client.id())
                    .map(|_| pointer.downgrade());
                state.cursor_shape_devices.insert(resource.id(), pointer);
            }
            manager::Request::GetTabletToolV2 {
                cursor_shape_device,
                ..
            } => {
                let resource = init.init(cursor_shape_device, ());
                state.cursor_shape_devices.insert(resource.id(), None);
            }
            _ => {}
        }
    }
}
impl Dispatch<device::WpCursorShapeDeviceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &device::WpCursorShapeDeviceV1,
        request: device::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let device::Request::SetShape {
            serial,
            shape: requested,
        } = request
        {
            let value: u32 = requested.into();
            let Some(shape) = shape(value) else {
                r.post_error(
                    device::Error::InvalidShape,
                    format!("Invalid cursor shape {value}"),
                );
                return;
            };
            let Some(native) = state
                .cursor_shape_devices
                .get(&r.id())
                .and_then(|d| d.as_ref())
                .and_then(|r| r.upgrade().ok())
            else {
                return;
            };
            if let Some(pointer) = state.pointer_for_cursor_serial(&native, serial) {
                state.mutate_surfaces(|tree| pointer.set_cursor_shape(tree, shape));
            }
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &device::WpCursorShapeDeviceV1, _: &()) {
        state.cursor_shape_devices.remove(&r.id());
    }
}
