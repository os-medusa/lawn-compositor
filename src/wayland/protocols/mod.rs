// SPDX-License-Identifier: BSD-3-Clause
//! Native protocol adapter state. Wayland resources carry only stable
//! identities; the actual non-Send compositor buffers and scene live on
//! the same compositor thread as the existing SurfaceDispatcher.
pub mod wl_shm;

use crate::{
    compositor::{fence_watch::SurfaceDispatcher, surface::SurfaceBuffer},
    wayland::{resource_reference::ResourceReference, server::Server},
};
use std::{
    collections::HashMap,
    io,
    rc::{Rc, Weak},
};
use wayland_server::{Resource, backend::ObjectId, protocol::wl_buffer::WlBuffer};

struct BufferBinding {
    reference: ResourceReference,
    buffer: Rc<dyn SurfaceBuffer>,
}
pub struct ProtocolState {
    pub surfaces: SurfaceDispatcher,
    server: Weak<Server<Self>>,
    packed_rgb10_shm: bool,
    buffers: HashMap<ObjectId, BufferBinding>,
    shm_pools: HashMap<ObjectId, wl_shm::PoolBinding>,
}
impl ProtocolState {
    pub fn create_server(
        surfaces: SurfaceDispatcher,
        packed_rgb10_shm: bool,
    ) -> io::Result<Rc<Server<Self>>> {
        let server = Server::new(Self {
            surfaces,
            server: Weak::new(),
            packed_rgb10_shm,
            buffers: HashMap::new(),
            shm_pools: HashMap::new(),
        })?;
        server.with_state_mut(|state| state.server = Rc::downgrade(&server))?;
        Ok(server)
    }
    pub fn server(&self) -> Option<Rc<Server<Self>>> {
        self.server.upgrade()
    }
    pub fn set_packed_rgb10_shm(&mut self, enabled: bool) {
        self.packed_rgb10_shm = enabled;
    }
    pub fn packed_rgb10_shm_enabled(&self) -> bool {
        cfg!(target_endian = "little") && self.packed_rgb10_shm
    }
    pub fn buffer_from_resource(&self, resource: &WlBuffer) -> Option<Rc<dyn SurfaceBuffer>> {
        let binding = self.buffers.get(&resource.id())?;
        binding
            .reference
            .identifies(resource)
            .then(|| binding.buffer.clone())
    }
    pub fn buffers(&self) -> Vec<(ObjectId, Rc<dyn SurfaceBuffer>)> {
        self.buffers
            .iter()
            .filter(|(_, binding)| binding.reference.get().is_some())
            .map(|(id, b)| (id.clone(), b.buffer.clone()))
            .collect()
    }
    pub fn shm_pool_count(&self) -> usize {
        self.shm_pools.len()
    }
    /// All native wl_buffer implementations share this one resource owner.
    pub fn set_buffer_implementation(
        &mut self,
        resource: &WlBuffer,
        buffer: Rc<dyn SurfaceBuffer>,
    ) {
        let weak = resource.downgrade();
        let server = self.server.clone();
        buffer.buffer().set_release_callback(move || {
            let (Ok(resource), Some(server)) = (weak.upgrade(), server.upgrade()) else {
                return;
            };
            let Some(client) = resource.client() else {
                return;
            };
            if server.is_client_destroyed(&client.id()) {
                return;
            }
            resource.release();
            let _ = server.flush_client(&client.id());
        });
        self.buffers.insert(
            resource.id(),
            BufferBinding {
                reference: ResourceReference::new(resource),
                buffer,
            },
        );
    }
    pub(super) fn remove_buffer(&mut self, resource: &WlBuffer) {
        if let Some(binding) = self.buffers.remove(&resource.id()) {
            binding.buffer.buffer().clear_release_callback();
            binding.buffer.buffer().clear_fault_callback();
        }
    }
}
