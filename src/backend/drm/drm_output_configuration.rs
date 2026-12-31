//! Source DrmOutput::configure preflight and grouped native atomic batches.
//! Target preparation/ownership adoption are separate, so these phases never
//! publish an attempted mode or release a buffer on a failed TEST_ONLY.
use super::page_flip_events::PageFlipAdmission;
use super::{
    drm_commit_coordinator::{DrmCommitCoordinator, DrmCommitStatus},
    drm_device_api::{AtomicCommitRequest, AtomicRequest},
    drm_framebuffer::DrmFramebufferImporter,
    drm_multi_device_planner::{DrmDeviceTransaction, DrmMultiDeviceCommitCoordinator},
};
use crate::render::scanout::ScanoutDeviceId;
use std::cell::Cell;

#[derive(Clone, Copy, Debug)]
pub struct ConfigurationRoute {
    pub device: ScanoutDeviceId,
    pub connector: u32,
    pub crtc: u32,
    pub primary_plane: u32,
    pub configuring: bool,
    pub retiring: bool,
    pub session_active: bool,
    pub inherited_hdr: bool,
    pub secure_scanout: bool,
    /// Source previous pending/scanout frame is not certified for secure phase.
    pub uncertified_secure: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct ConfigurationChange {
    pub route: ConfigurationRoute,
    pub enabled: bool,
    pub blanked: bool,
    pub hdr: bool,
    pub supports_hdr: bool,
    pub reference_white: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigurationFailure {
    pub status: DrmCommitStatus,
    pub detail: String,
}
fn failure(status: DrmCommitStatus, detail: &str) -> ConfigurationFailure {
    ConfigurationFailure {
        status,
        detail: detail.into(),
    }
}
/// Source first validates every route before touching a target or mode blob.
/// Return per-output compensation parking policy in configuration order.
pub fn validate_configuration(
    changes: &[ConfigurationChange],
) -> Result<Vec<bool>, ConfigurationFailure> {
    use DrmCommitStatus::*;
    let mut devices = Vec::new();
    let mut connectors = Vec::new();
    let mut crtcs = Vec::new();
    let mut planes = Vec::new();
    for change in changes {
        let r = change.route;
        if r.configuring
            || r.connector == 0
            || r.crtc == 0
            || r.primary_plane == 0
            || connectors.contains(&(r.device, r.connector))
            || crtcs.contains(&(r.device, r.crtc))
            || planes.contains(&(r.device, r.primary_plane))
        {
            return Err(failure(InvalidRequest, ""));
        }
        if !devices.contains(&r.device) {
            devices.push(r.device);
        }
        connectors.push((r.device, r.connector));
        crtcs.push((r.device, r.crtc));
        planes.push((r.device, r.primary_plane));
    }
    if devices.is_empty() {
        return Err(failure(InvalidRequest, ""));
    }
    if changes
        .iter()
        .any(|c| c.route.retiring || !c.route.session_active)
    {
        return Err(failure(Invalidated, ""));
    }
    let multiple = devices.len() > 1;
    let uncertified = changes.iter().any(|c| c.route.uncertified_secure);
    let all_dark = changes.iter().all(|c| !c.enabled || c.blanked);
    let adopts = changes.iter().any(|c| c.route.inherited_hdr);
    if multiple && uncertified && !all_dark {
        return Err(failure(
            Invalidated,
            "Wait for a secure frame before reconfiguring multiple DRM devices",
        ));
    }
    if multiple && adopts && changes.iter().any(|c| c.hdr) {
        return Err(failure(
            InvalidRequest,
            "Establish an owned SDR route before changing HDR across multiple GPUs",
        ));
    }
    for change in changes {
        if !(80..=400).contains(&change.reference_white) {
            return Err(failure(
                InvalidRequest,
                "SDR reference white must be in the range 80..400 cd/m²",
            ));
        }
        if change.hdr && (!change.enabled || change.blanked || !change.supports_hdr) {
            return Err(failure(
                InvalidRequest,
                "HDR10 requires an enabled native output with a managed 10-bit pipeline",
            ));
        }
    }
    Ok(changes
        .iter()
        .map(|change| multiple && change.route.uncertified_secure)
        .collect())
}

/// Requests assembled from the actual per-output ScanoutController and
/// source old/pending frame. Ownership of candidate/old buffers and blobs
/// stays with the transaction's prepared output and original output.
pub struct PreparedOutputRequest {
    pub device: DrmFramebufferImporter,
    pub device_key: String,
    pub candidate: AtomicRequest,
    pub previous: AtomicRequest,
    pub inherited: bool,
    pub park_on_compensation: bool,
    pub(super) required_reader: Option<PageFlipAdmission>,
}
struct DeviceBatch {
    device: DrmFramebufferImporter,
    key: String,
    candidate: AtomicRequest,
    previous: AtomicRequest,
    inherited: bool,
    parks: bool,
    committed: Cell<bool>,
    restored: Cell<bool>,
}
#[derive(Clone, Debug)]
pub struct DeviceBatchResult {
    pub device: ScanoutDeviceId,
    pub committed: bool,
    pub restored: bool,
    pub inherited: bool,
    pub parks_uncertified_route: bool,
}
#[derive(Debug)]
pub struct GroupedConfigurationResult {
    pub status: DrmCommitStatus,
    pub detail: String,
    pub failed_device: Option<String>,
    pub batches: Vec<DeviceBatchResult>,
}
impl GroupedConfigurationResult {
    pub fn succeeded(&self) -> bool {
        self.status == DrmCommitStatus::Success
    }
}

/// Source grouped TEST_ONLY and all-device blocking commit. The existing
/// coordinator tests all devices first, then commits, compensating previous
/// successes in reverse on rejection only while the issuing topology and
/// session remain current; invalidation requires a fresh reconciliation.
pub fn execute_configuration(
    requests: Vec<PreparedOutputRequest>,
    test_only: bool,
    valid: impl Fn() -> bool,
) -> GroupedConfigurationResult {
    execute_configuration_with_forward(requests, test_only, valid, || true)
}
/// Extra forward-only receipt admission for a single exact reprobe rescue.
/// This predicate never participates in compensating or adopting accepted
/// native transactions, just as the required next-frame readers do not.
pub(crate) fn execute_configuration_with_forward(
    requests: Vec<PreparedOutputRequest>,
    test_only: bool,
    valid: impl Fn() -> bool,
    admit: impl Fn() -> bool,
) -> GroupedConfigurationResult {
    use DrmCommitStatus::*;
    let mut batches: Vec<DeviceBatch> = Vec::new();
    let mut required_readers = Vec::new();
    for request in requests {
        required_readers.extend(request.required_reader);
        let index = batches
            .iter()
            .position(|batch| batch.device.device_id() == request.device.device_id());
        let batch = if let Some(index) = index {
            &mut batches[index]
        } else {
            batches.push(DeviceBatch {
                device: request.device.clone(),
                key: request.device_key.clone(),
                candidate: AtomicRequest::default(),
                previous: AtomicRequest::default(),
                inherited: false,
                parks: false,
                committed: Cell::new(false),
                restored: Cell::new(false),
            });
            batches.last_mut().unwrap()
        };
        batch
            .candidate
            .properties
            .extend(request.candidate.properties);
        batch
            .previous
            .properties
            .extend(request.previous.properties);
        batch.inherited |= request.inherited;
        batch.parks |= request.park_on_compensation;
    }
    let collect = |status, detail, failed_device| GroupedConfigurationResult {
        status,
        detail,
        failed_device,
        batches: batches
            .iter()
            .map(|batch| DeviceBatchResult {
                device: batch.device.device_id(),
                committed: batch.committed.get(),
                restored: batch.restored.get(),
                inherited: batch.inherited,
                parks_uncertified_route: batch.parks,
            })
            .collect(),
    };
    if batches.is_empty() {
        return collect(InvalidRequest, String::new(), None);
    }
    // Forward admission is a group-wide promise of a drawable next frame.
    // It is NOT authority to adopt a receipt or to restore a prior route.
    let forward =
        || valid() && admit() && required_readers.iter().all(PageFlipAdmission::available);
    if !forward() {
        return collect(Invalidated, String::new(), None);
    }
    let flags = drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET;
    if test_only {
        for batch in &batches {
            let mut check = &forward;
            let status = DrmCommitCoordinator::new(Some(batch.device.clone())).execute(
                &batch.candidate,
                true,
                flags,
                None,
                Some(&mut check),
            );
            if status != Success {
                return collect(status, String::new(), Some(batch.key.clone()));
            }
        }
        return collect(Success, String::new(), None);
    }
    let outcome = Cell::new(Success);
    let mut transactions = batches
        .iter()
        .map(|batch| DrmDeviceTransaction {
            device_key: batch.key.clone(),
            test: Some(Box::new(|| {
                let mut check = &forward;
                let result = DrmCommitCoordinator::new(Some(batch.device.clone())).execute(
                    &batch.candidate,
                    true,
                    flags,
                    None,
                    Some(&mut check),
                );
                outcome.set(result);
                result == Success
            }) as Box<dyn FnMut() -> bool>),
            commit: Some(Box::new(|| {
                if !forward() {
                    outcome.set(Invalidated);
                    return false;
                }
                let committed = batch
                    .device
                    .commit_atomic(AtomicCommitRequest::new(&batch.candidate, flags, 0, None))
                    .is_some();
                batch.committed.set(committed);
                if !committed {
                    outcome.set(CommitFailed);
                }
                committed
            }) as Box<dyn FnMut() -> bool>),
            rollback: Some(Box::new(|| {
                let restored = batch
                    .device
                    .commit_atomic(AtomicCommitRequest::new(&batch.previous, flags, 0, None))
                    .is_some();
                batch.restored.set(restored);
                restored && !batch.inherited && !batch.parks
            }) as Box<dyn FnMut() -> bool>),
        })
        .collect::<Vec<_>>();
    let mut epoch = || if valid() { 0 } else { 1 };
    let result = DrmMultiDeviceCommitCoordinator::run(&mut transactions, 0, Some(&mut epoch));
    if result.succeeded {
        return collect(Success, String::new(), None);
    }
    let mut status = outcome.get();
    if status == Success || !valid() {
        status = Invalidated;
    }
    if batches.iter().any(|batch| {
        batch.committed.get() && (!batch.restored.get() || batch.inherited || batch.parks)
    }) {
        status = RollbackFailed;
    }
    collect(
        status,
        format!("{}: {}", result.failed_device, result.message),
        Some(result.failed_device),
    )
}
