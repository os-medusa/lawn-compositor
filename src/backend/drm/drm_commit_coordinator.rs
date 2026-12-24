// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager.cc
//           chromium/src/ui/ozone/platform/drm/gpu/screen_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original blocking display configuration transaction: publish a
//! configuration only after TEST_ONLY and the real commit both succeed.
use super::{
    drm_device_api::{AtomicCommitRequest, AtomicRequest, AtomicTestRequest},
    drm_framebuffer::DrmFramebufferImporter,
};
use drm_ffi::{DRM_MODE_ATOMIC_NONBLOCK, DRM_MODE_ATOMIC_TEST_ONLY};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrmCommitStatus {
    Success,
    InvalidRequest,
    PreparationFailed,
    TransferUnavailable,
    TestFailed,
    Invalidated,
    CommitFailed,
    RollbackFailed,
}
pub fn drm_commit_message(status: DrmCommitStatus) -> &'static str {
    match status {
        DrmCommitStatus::Success => "DRM configuration succeeded",
        DrmCommitStatus::InvalidRequest => "Invalid or conflicting DRM resources",
        DrmCommitStatus::TransferUnavailable => {
            "No cross-device scanout transfer supports this mode"
        }
        DrmCommitStatus::PreparationFailed => "DRM target or mode allocation failed",
        DrmCommitStatus::TestFailed => "Combined DRM TEST_ONLY failed",
        DrmCommitStatus::Invalidated => "DRM routes or session changed before commit",
        DrmCommitStatus::RollbackFailed => {
            "DRM compensation failed; scanout state requires reprobe"
        }
        DrmCommitStatus::CommitFailed => "DRM commit failed after TEST_ONLY succeeded",
    }
}

pub struct DrmCommitCoordinator {
    device: Option<DrmFramebufferImporter>,
    applied_request: Option<AtomicRequest>,
    revision: u64,
}
impl DrmCommitCoordinator {
    pub fn new(device: Option<DrmFramebufferImporter>) -> Self {
        Self {
            device,
            applied_request: None,
            revision: 0,
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn applied_request(&self) -> Option<&AtomicRequest> {
        self.applied_request.as_ref()
    }

    /// Configuration request built from driver scalar property assignments;
    /// output fence pointers belong only to the native scoped scanout commit.
    pub fn execute(
        &mut self,
        request: &AtomicRequest,
        test_only: bool,
        flags: u32,
        event_token: Option<u64>,
        mut valid: Option<&mut dyn FnMut() -> bool>,
    ) -> DrmCommitStatus {
        use DrmCommitStatus::*;
        let Some(device) = self.device.as_ref() else {
            return InvalidRequest;
        };
        if request.properties.is_empty()
            || flags & (DRM_MODE_ATOMIC_TEST_ONLY | DRM_MODE_ATOMIC_NONBLOCK) != 0
        {
            return InvalidRequest;
        }
        let mut assignments = BTreeMap::new();
        for p in &request.properties {
            if p.object_id == 0 || p.property_id == 0 {
                return InvalidRequest;
            }
            if assignments
                .insert((p.object_id, p.property_id), p.value)
                .is_some_and(|value| value != p.value)
            {
                return InvalidRequest;
            }
        }
        if valid.as_mut().is_some_and(|valid| !valid()) {
            return Invalidated;
        }
        if !device.test_atomic(AtomicTestRequest::with_flags(request, flags)) {
            return TestFailed;
        }
        if valid.as_mut().is_some_and(|valid| !valid()) {
            return Invalidated;
        }
        if test_only {
            return Success;
        }
        if device
            .commit_atomic(AtomicCommitRequest::new(
                request,
                flags,
                event_token.unwrap_or(0),
                None,
            ))
            .is_none()
        {
            return CommitFailed;
        }
        self.applied_request = Some(request.clone());
        self.revision = self.revision.wrapping_add(1);
        Success
    }
    pub fn test_and_commit(
        &mut self,
        request: &AtomicRequest,
        flags: u32,
        event_token: Option<u64>,
    ) -> bool {
        self.execute(request, false, flags, event_token, None) == DrmCommitStatus::Success
    }
}
