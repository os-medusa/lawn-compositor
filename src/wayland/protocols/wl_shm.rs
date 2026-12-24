// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_shm.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source wl_shm v1 uses the already ported native ShmPool and ShmBuffer,
//! including its single guarded SIGBUS mapping. No second Smithay SHM pool.
use super::ProtocolState;
use crate::{compositor::shm_pool::ShmPool, render::texture::PixelFormat};
use lawn_toolkit::base::geometry::Size;
use std::rc::Rc;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    backend::{ClientId, GlobalId},
    protocol::{wl_buffer, wl_shm, wl_shm_pool},
};
pub const WL_SHM_VERSION: u32 = 1;
pub(super) struct PoolBinding {
    pool: Rc<ShmPool>,
    packed_rgb10: bool,
}
const FORMATS: [(wl_shm::Format, PixelFormat); 3] = [
    (wl_shm::Format::Xrgb8888, PixelFormat::Bgrx8888),
    (wl_shm::Format::Argb8888, PixelFormat::Bgra8888),
    (wl_shm::Format::Xrgb2101010, PixelFormat::Xrgb2101010),
];
pub fn create_shm_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, wl_shm::WlShm, _>(WL_SHM_VERSION, ())
}
impl GlobalDispatch<wl_shm::WlShm, ()> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_shm::WlShm>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let shm = init.init(resource, ());
        for (format, _) in FORMATS {
            if format != wl_shm::Format::Xrgb2101010 || state.packed_rgb10_shm_enabled() {
                shm.format(format);
            }
        }
    }
}
impl Dispatch<wl_shm::WlShm, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        shm: &wl_shm::WlShm,
        request: wl_shm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            let pool = ShmPool::create(fd, size);
            let resource = init.init(id, ());
            if let Some(pool) = pool {
                state.shm_pools.insert(
                    resource.id(),
                    PoolBinding {
                        pool,
                        packed_rgb10: state.packed_rgb10_shm_enabled(),
                    },
                );
            } else {
                shm.post_error(
                    wl_shm::Error::InvalidFd as u32,
                    format!("failed to map a pool of {size} bytes"),
                );
            }
        }
    }
}
impl Dispatch<wl_shm_pool::WlShmPool, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let native_buffer = init.init(id, ());
                let Some(binding) = state.shm_pools.get(&resource.id()) else {
                    return;
                };
                let format = match format {
                    WEnum::Value(format) => FORMATS
                        .iter()
                        .find_map(|(native, pixel)| (*native == format).then_some(*pixel)),
                    WEnum::Unknown(_) => None,
                };
                let Some(format) =
                    format.filter(|f| *f != PixelFormat::Xrgb2101010 || binding.packed_rgb10)
                else {
                    resource.post_error(wl_shm::Error::InvalidFormat as u32, "invalid SHM format");
                    return;
                };
                match binding.pool.create_buffer(Size::new(width,height),offset,stride,format){
                    Ok(buffer) => {
                        let weak = native_buffer.downgrade();
                        buffer.buffer().set_fault_callback(move || {
                            if let Ok(resource) = weak.upgrade() {
                                resource.post_error(wl_shm::Error::InvalidFd as u32, "error accessing SHM buffer");
                            }
                        });
                        state.set_buffer_implementation(&native_buffer, Rc::new(buffer));
                    },
                    Err(_)=>resource.post_error(wl_shm::Error::InvalidStride as u32,format!("invalid buffer geometry: {width}x{height} stride {stride} offset {offset}")),
                }
            }
            wl_shm_pool::Request::Resize { size } => {
                if let Some(binding) = state.shm_pools.get(&resource.id()) {
                    if size < 0 || (size as usize) < binding.pool.size() {
                        resource
                            .post_error(wl_shm::Error::InvalidFd as u32, "can't shrink a shm pool");
                    } else if !binding.pool.resize(size) {
                        resource.post_error(
                            wl_shm::Error::InvalidFd as u32,
                            format!("failed to grow the pool to {size} bytes"),
                        );
                    }
                }
            }
            wl_shm_pool::Request::Destroy => {}
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_shm_pool::WlShmPool, _: &()) {
        state.shm_pools.remove(&resource.id());
    }
}
impl Dispatch<wl_buffer::WlBuffer, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_buffer::WlBuffer, _: &()) {
        state.remove_buffer(resource);
    }
}
