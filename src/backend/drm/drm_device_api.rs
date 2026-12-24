// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/common/drm_wrapper.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original atomic property collection. Convert to the tested drm-rs builder
//! used by Smithay for native requests without a page-flip user-data token.
use smithay::reexports::drm::control::{atomic::AtomicModeReq, from_u32};
use std::{io, num::NonZeroU32};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtomicProperty {
    pub object_id: u32,
    pub property_id: u32,
    pub value: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtomicRequest {
    pub properties: Vec<AtomicProperty>,
}

impl AtomicRequest {
    pub fn add(&mut self, object_id: u32, property_id: u32, value: u64) {
        // Optional properties absent from the driver are never submitted.
        if property_id != 0 {
            self.properties.push(AtomicProperty {
                object_id,
                property_id,
                value,
            });
        }
    }

    /// drm-rs sorts object/property IDs and replaces duplicate assignments.
    /// The original ordered property list is retained above. No custom kernel array
    /// construction or raw pointer manipulation is needed for this path.
    ///
    /// The backend must still validate flags and handle pointer-valued
    /// properties (OUT_FENCE_PTR), release fences and event queue ownership.
    pub fn to_native(&self) -> io::Result<AtomicModeReq> {
        let mut native = AtomicModeReq::new();
        for property in &self.properties {
            let object = NonZeroU32::new(property.object_id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "zero DRM object ID"))?;
            let id = from_u32(property.property_id).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "zero DRM property ID")
            })?;
            native.add_raw_property(object, id, property.value);
        }
        Ok(native)
    }
}
