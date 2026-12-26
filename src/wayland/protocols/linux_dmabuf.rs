// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_linux_dmabuf.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{ProtocolState, dmabuf_feedback_manager::DmaBufFeedbackManager};
use crate::{
    compositor::{dmabuf_buffer::DmaBufBuffer, surface::SurfaceBuffer},
    render::dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufPlane, MAX_DMABUF_PLANES},
    wayland::server::Server,
};
use lawn_toolkit::base::geometry::Size;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_feedback_v1 as feedback,
    zwp_linux_dmabuf_v1 as dmabuf,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
    protocol::wl_buffer::WlBuffer,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ManagerId(u64);
struct Plane {
    plane: DmaBufPlane,
    modifier: u64,
}
pub(super) struct LinuxBufferParams {
    manager: Rc<DmaBufFeedbackManager>,
    planes: BTreeMap<u32, Plane>,
    used: bool,
}
impl LinuxBufferParams {
    fn new(manager: Rc<DmaBufFeedbackManager>) -> Self {
        Self {
            manager,
            planes: BTreeMap::new(),
            used: false,
        }
    }
    fn unused(&self, r: &params::ZwpLinuxBufferParamsV1) -> bool {
        if self.used {
            r.post_error(
                params::Error::AlreadyUsed,
                "the params object has already been used to create a wl_buffer",
            );
            return false;
        }
        true
    }
    fn add(
        &mut self,
        r: &params::ZwpLinuxBufferParamsV1,
        fd: std::os::fd::OwnedFd,
        index: u32,
        offset: u32,
        stride: u32,
        modifier: u64,
    ) {
        if !self.unused(r) {
            return;
        }
        if index >= MAX_DMABUF_PLANES as u32 {
            r.post_error(
                params::Error::PlaneIdx,
                format!("plane index {index} is out of bounds"),
            );
            return;
        }
        if self.planes.contains_key(&index) {
            r.post_error(params::Error::PlaneSet, "plane already set");
            return;
        }
        self.planes.insert(
            index,
            Plane {
                plane: DmaBufPlane { fd, offset, stride },
                modifier,
            },
        );
    }
    fn valid(
        &self,
        r: &params::ZwpLinuxBufferParamsV1,
        width: i32,
        height: i32,
        flags: u32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            r.post_error(params::Error::InvalidDimensions, "invalid width or height");
            return false;
        }
        if flags & 2 != 0 {
            r.post_error(params::Error::Incomplete, "flags not supported");
            return false;
        }
        if self.planes.is_empty() {
            r.post_error(params::Error::Incomplete, "no planes given");
            return false;
        }
        if (0..self.planes.len() as u32).any(|i| !self.planes.contains_key(&i)) {
            r.post_error(params::Error::Incomplete, "missing a plane");
            return false;
        }
        let modifier = self.planes[&0].modifier;
        if self.planes.values().any(|p| p.modifier != modifier) {
            r.post_error(
                params::Error::InvalidFormat,
                "all planes must have same modifier",
            );
            return false;
        }
        for (&index, p) in &self.planes {
            let p = &p.plane;
            if p.stride == 0 {
                r.post_error(
                    params::Error::OutOfBounds,
                    format!("plane {index} has a zero stride"),
                );
                return false;
            }
            let size = rustix::fs::seek(&p.fd, rustix::fs::SeekFrom::End(0)).unwrap_or(0);
            if size == 0 {
                continue;
            }
            let end = u64::from(p.offset) + u64::from(p.stride);
            if u64::from(p.offset) >= size || end > size {
                r.post_error(
                    params::Error::OutOfBounds,
                    format!("plane {index}: offset and stride exceed the buffer"),
                );
                return false;
            }
            if index == 0 {
                let needed = u64::from(p.offset) + u64::from(p.stride) * (height as u64);
                if needed > size {
                    r.post_error(
                        params::Error::OutOfBounds,
                        format!("plane 0 needs {needed} bytes but the buffer holds {size}"),
                    );
                    return false;
                }
            }
        }
        true
    }
    fn create(
        &mut self,
        r: &params::ZwpLinuxBufferParamsV1,
        width: i32,
        height: i32,
        format: u32,
        flags: u32,
        immediate: bool,
    ) -> Option<Rc<dyn SurfaceBuffer>> {
        if !self.unused(r) {
            return None;
        }
        if !self.manager.is_format_supported(format) {
            r.post_error(params::Error::InvalidFormat, "format not supported");
            return None;
        }
        if !self.valid(r, width, height, flags) {
            return None;
        }
        let modifier = self.planes[&0].modifier;
        let advertised = self.manager.is_format_modifier_supported(format, modifier);
        // Version 4 requires an advertised format+modifier pair. Older
        // clients may attempt unadvertised imports, but an explicit-only
        // device cannot safely interpret them as an implicit layout.
        if !advertised && r.version() >= 4 {
            r.post_error(
                params::Error::InvalidFormat,
                "format and modifier not advertised",
            );
            return None;
        }
        self.used = true;
        if !advertised && !self.manager.supports_implicit_modifier() {
            self.planes.clear();
            if immediate {
                r.post_error(
                    params::Error::InvalidWlBuffer,
                    "DMA-BUF modifier not supported",
                );
            } else {
                r.failed();
            }
            return None;
        }
        let planes = std::mem::take(&mut self.planes)
            .into_values()
            .map(|p| p.plane)
            .collect();
        let attributes = DmaBufAttributes::new(
            Size::new(width, height),
            format,
            modifier,
            flags & 1 != 0,
            planes,
        );
        let buffer = self
            .manager
            .device()
            .try_borrow_mut()
            .ok()
            .and_then(|mut device| DmaBufBuffer::create(Some(&mut *device), attributes));
        if let Some(buffer) = buffer {
            return Some(Rc::new(buffer));
        }
        if immediate {
            r.post_error(
                params::Error::InvalidWlBuffer,
                "immediate DMA-BUF import failed",
            );
        } else {
            r.failed();
        }
        None
    }
}
/// The native global owns the manager's advertised capabilities. Existing
/// resources keep the actual manager in server state after global withdrawal.
pub struct LinuxDmabufGlobal {
    server: Weak<Server<ProtocolState>>,
    global: GlobalId,
    manager: Rc<DmaBufFeedbackManager>,
}
impl LinuxDmabufGlobal {
    pub fn manager(&self) -> &Rc<DmaBufFeedbackManager> {
        &self.manager
    }
    pub fn id(&self) -> GlobalId {
        self.global.clone()
    }
}
impl Drop for LinuxDmabufGlobal {
    fn drop(&mut self) {
        if let Some(server) = self.server.upgrade() {
            server
                .handle()
                .remove_global::<ProtocolState>(self.global.clone());
        }
    }
}
pub fn create_linux_dmabuf_global(
    server: &Rc<Server<ProtocolState>>,
    device: Rc<RefCell<dyn DmaBufDevice>>,
) -> io::Result<Option<LinuxDmabufGlobal>> {
    let dispatcher = server.with_state(|state| state.surfaces.clone())?;
    let Some(manager) = DmaBufFeedbackManager::new(device, dispatcher) else {
        return Ok(None);
    };
    let id = server.with_state_mut(|state| {
        state.next_dmabuf_manager = state
            .next_dmabuf_manager
            .checked_add(1)
            .expect("dmabuf manager identity exhaustion");
        let id = ManagerId(state.next_dmabuf_manager);
        state.dmabuf_managers.retain(|_, m| m.strong_count() != 0);
        state.dmabuf_managers.insert(id, Rc::downgrade(&manager));
        id
    })?;
    let global = server
        .handle()
        .create_global::<ProtocolState, dmabuf::ZwpLinuxDmabufV1, _>(
            manager.version_supported_by_platform(),
            id,
        );
    Ok(Some(LinuxDmabufGlobal {
        server: Rc::downgrade(server),
        global,
        manager,
    }))
}
impl GlobalDispatch<dmabuf::ZwpLinuxDmabufV1, ManagerId> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<dmabuf::ZwpLinuxDmabufV1>,
        id: &ManagerId,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(r, *id);
        if let Some(manager) = state.dmabuf_managers.get(id).and_then(Weak::upgrade) {
            if r.version() < 4 {
                manager.send_formats_and_modifiers(&r);
            }
            state.dmabuf_bindings.insert(r.id(), manager);
        }
    }
}
impl Dispatch<dmabuf::ZwpLinuxDmabufV1, ManagerId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &dmabuf::ZwpLinuxDmabufV1,
        request: dmabuf::Request,
        _: &ManagerId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = state.dmabuf_bindings.get(&resource.id()).cloned();
        match request {
            dmabuf::Request::CreateParams { params_id } => {
                let r = init.init(params_id, ());
                if let Some(manager) = manager {
                    state
                        .dmabuf_params
                        .insert(r.id(), LinuxBufferParams::new(manager));
                }
            }
            dmabuf::Request::GetDefaultFeedback { id } => {
                let r = init.init(id, ());
                if let Some(manager) = manager {
                    manager.send_feedback(&r, false, &[]);
                }
            }
            dmabuf::Request::GetSurfaceFeedback { id, surface } => {
                let r = init.init(id, ());
                if let Some(manager) = manager {
                    let id = state
                        .surface_resources
                        .surface_from_resource(&surface)
                        .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()));
                    let binding = id.and_then(|id| {
                        state
                            .mutate_surfaces(|tree| manager.surface(tree, id))
                            .flatten()
                    });
                    if let Some(binding) = binding {
                        binding.bind(&r);
                        state.dmabuf_feedback.insert(r.id(), binding);
                    } else {
                        manager.send_feedback(&r, false, &[]);
                    }
                }
            }
            _ => {}
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &dmabuf::ZwpLinuxDmabufV1,
        _: &ManagerId,
    ) {
        state.dmabuf_bindings.remove(&resource.id());
    }
}
impl Dispatch<params::ZwpLinuxBufferParamsV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &params::ZwpLinuxBufferParamsV1,
        request: params::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            params::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                if let Some(p) = state.dmabuf_params.get_mut(&r.id()) {
                    p.add(
                        r,
                        fd,
                        plane_idx,
                        offset,
                        stride,
                        (u64::from(modifier_hi) << 32) | u64::from(modifier_lo),
                    );
                }
            }
            params::Request::Create {
                width,
                height,
                format,
                flags,
            } => {
                if let Some(buffer) = state
                    .dmabuf_params
                    .get_mut(&r.id())
                    .and_then(|p| p.create(r, width, height, format, flags.into(), false))
                {
                    if let Ok(native) =
                        client.create_resource::<WlBuffer, _, ProtocolState>(display, 1, ())
                    {
                        state.set_buffer_implementation(&native, buffer);
                        r.created(&native);
                    }
                }
            }
            params::Request::CreateImmed {
                buffer_id,
                width,
                height,
                format,
                flags,
            } => {
                let native = init.init(buffer_id, ());
                if let Some(buffer) = state
                    .dmabuf_params
                    .get_mut(&r.id())
                    .and_then(|p| p.create(r, width, height, format, flags.into(), true))
                {
                    state.set_buffer_implementation(&native, buffer);
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &params::ZwpLinuxBufferParamsV1, _: &()) {
        state.dmabuf_params.remove(&r.id());
    }
}
impl Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        _: feedback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &feedback::ZwpLinuxDmabufFeedbackV1, _: &()) {
        if let Some(binding) = state.dmabuf_feedback.remove(&r.id()) {
            let id = r.id();
            state
                .surfaces
                .mutate_when_idle(move |tree| binding.release(tree, id));
        }
    }
}
