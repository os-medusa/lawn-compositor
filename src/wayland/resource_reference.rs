// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Generation-tagged native resource identity and weak backend reference
//! replace the original wl_resource destroy listener.
use wayland_server::{
    Resource,
    backend::{ClientId, Handle, ObjectId, WeakHandle},
};

#[derive(Clone)]
struct Reference {
    handle: WeakHandle,
    id: ObjectId,
}
#[derive(Clone, Default)]
pub struct ResourceReference(Option<Reference>);
impl ResourceReference {
    pub fn new<R: Resource>(resource: &R) -> Self {
        let mut reference = Self::default();
        reference.reset(Some(resource));
        reference
    }
    pub fn reset<R: Resource>(&mut self, resource: Option<&R>) {
        self.0 = resource.map(|resource| Reference {
            handle: resource.handle().clone(),
            id: resource.id(),
        });
    }
    pub fn clear(&mut self) {
        self.0 = None;
    }
    pub fn get(&self) -> Option<ObjectId> {
        let reference = self.0.as_ref()?;
        let handle = reference.handle.upgrade()?;
        handle.object_info(reference.id.clone()).ok()?;
        Some(reference.id.clone())
    }
    pub fn backend(&self) -> Option<Handle> {
        self.0.as_ref()?.handle.upgrade()
    }
    pub fn client(&self) -> Option<ClientId> {
        self.backend()?.get_client(self.get()?).ok()
    }
    // Resource-specific IDs are never the raw wl wire ID.
    pub fn identifies<R: Resource>(&self, resource: &R) -> bool {
        let Some(id) = self.get() else {
            return false;
        };
        if id != resource.id() {
            return false;
        }
        let Some(owner) = self.client() else {
            return false;
        };
        let Some(other_handle) = resource.handle().upgrade() else {
            return false;
        };
        let Ok(other) = other_handle.get_client(resource.id()) else {
            return false;
        };
        let Some(handle) = self.backend() else {
            return false;
        };
        let Ok(a) = handle.get_client_data(owner) else {
            return false;
        };
        let Ok(b) = other_handle.get_client_data(other) else {
            return false;
        };
        std::sync::Arc::ptr_eq(&a, &b)
    }
}
