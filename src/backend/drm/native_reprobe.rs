//! Source DrmBackend::reprobe preparation of existing native devices. Never
//! retire an old route until discovery and allocation of its replacement
//! targets have succeeded. Device addition/removal and publication are owned
//! by the higher-level topology replacement.
use super::{
    drm_output_discovery::{NativeOutputConfig, PreviousOutput},
    drm_properties::DrmHdrProperties,
    native_backend_device::NativeBackendDevice,
    native_backend_startup::{NativeSecondaryRefresh, PreparedBackendHead},
};
use crate::{
    core::native_session_runtime::NativeBackendSession,
    display::{
        display_identity::DisplayIdentity,
        display_types::HardwareSnapshot,
        native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
    },
};
use smithay::{backend::allocator::Fourcc, reexports::drm::control::Device as _};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    rc::Rc,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReprobeRoute {
    pub device_path: String,
    pub connector_id: u32,
    pub crtc_id: u32,
    pub primary_plane_id: u32,
}
impl ReprobeRoute {
    fn from_config(device_path: &str, config: &NativeOutputConfig) -> Self {
        Self {
            device_path: device_path.into(),
            connector_id: config.scanout.connector_id,
            crtc_id: config.scanout.crtc_id,
            primary_plane_id: config.primary_plane_id,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retirement {
    pub connector_exists: bool,
    pub keep_route: bool,
}
pub fn plan_retirement(
    old: &ReprobeRoute,
    replacement: &BTreeSet<ReprobeRoute>,
    connectors: &BTreeMap<String, BTreeSet<u32>>,
) -> Retirement {
    Retirement {
        connector_exists: connectors
            .get(&old.device_path)
            .is_some_and(|ids| ids.contains(&old.connector_id)),
        keep_route: replacement.contains(old),
    }
}
/// Preserve the previous native route and the saved SDR connector cap;
/// probing while an HDR blob is still live must not read its temporary cap
/// as the original value.
pub(super) fn previous_output(head: &NativeBoundHead) -> io::Result<PreviousOutput> {
    let config = head
        .config
        .try_borrow()
        .map_err(|_| io::ErrorKind::WouldBlock)?;
    let (enabled, hdr_metadata) = head
        .output
        .runtime
        .inspect(|driver| (driver.enabled(), driver.hdr_active()))?;
    Ok(PreviousOutput {
        connector_id: config.scanout.connector_id,
        crtc_id: config.scanout.crtc_id,
        primary_plane_id: config.primary_plane_id,
        enabled,
        hdr_original_max_bpc: hdr_metadata
            .then(|| {
                DrmHdrProperties::from_connector(&config.scanout.connector_properties)
                    .map(|properties| properties.previous_max_bpc)
            })
            .flatten(),
    })
}
pub struct NativePreparedReprobe {
    pub epoch: u64,
    pub heads: Vec<PreparedBackendHead>,
    pub connector_ids: BTreeMap<String, BTreeSet<u32>>,
    pub routes: BTreeSet<ReprobeRoute>,
    pub device_formats: BTreeMap<String, u32>,
    pub secondary_devices: Vec<Rc<NativeBackendDevice>>,
}
/// Bound replacements and the exact old owners they would retire. Holding or
/// dropping this value does not execute a surviving route's retirement.
pub(crate) struct StagedNativeReprobe {
    epoch: u64,
    old: Vec<Rc<NativeBoundHead>>,
    surviving: Vec<(Rc<NativeBoundHead>, Retirement)>,
    replacement: Vec<Rc<NativeBoundHead>>,
    hardware: HardwareSnapshot,
    identity: DisplayIdentity,
    secondary_devices: Vec<Rc<NativeBackendDevice>>,
}

/// The caller still owns publication. Every surviving retirement in this
/// exact staged set succeeded; this is not a new modeset or flip receipt.
pub(crate) struct RetiredNativeReprobe {
    pub(crate) epoch: u64,
    pub(crate) replacement: Vec<Rc<NativeBoundHead>>,
    pub(crate) hardware: HardwareSnapshot,
    pub(crate) identity: DisplayIdentity,
    pub(crate) secondary_devices: Vec<Rc<NativeBackendDevice>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReprobeRetirementFailure {
    /// Neither a surviving owner nor its old scanout was touched.
    BeforeRetirement,
    /// The irreversible phase started. Earlier physical retirements stay true;
    /// rejected or untouched owners retain their existing storage claims.
    RetirementStarted,
    /// A concrete retirement operation failed after entering the irreversible phase.
    RetirementError(io::ErrorKind),
}

impl StagedNativeReprobe {
    /// Consume once, against the exact output owner set and captured epoch.
    /// A matching path or CRTC number does not identify a rebound owner.
    pub(crate) fn retire(
        self,
        outputs: &NativeInitialOutputs,
        current: impl Fn(u64) -> bool,
    ) -> Result<RetiredNativeReprobe, ReprobeRetirementFailure> {
        let exact_current = || {
            if !current(self.epoch) {
                return false;
            }
            let actual = outputs.heads();
            actual.len() == self.old.len()
                && actual.iter().zip(&self.old).all(|(a, b)| Rc::ptr_eq(a, b))
        };
        if !exact_current() {
            return Err(ReprobeRetirementFailure::BeforeRetirement);
        }
        for (head, retirement) in &self.surviving {
            if !exact_current() {
                return Err(ReprobeRetirementFailure::RetirementStarted);
            }
            match head
                .output
                .runtime
                .retire_for_reprobe(retirement.connector_exists, retirement.keep_route)
            {
                Ok(true) => (),
                Ok(false) => return Err(ReprobeRetirementFailure::RetirementStarted),
                Err(error) => return Err(ReprobeRetirementFailure::RetirementError(error.kind())),
            }
        }
        if !exact_current() {
            return Err(ReprobeRetirementFailure::RetirementStarted);
        }
        Ok(RetiredNativeReprobe {
            epoch: self.epoch,
            replacement: self.replacement,
            hardware: self.hardware,
            identity: self.identity,
            secondary_devices: self.secondary_devices,
        })
    }
}

impl NativePreparedReprobe {
    /// Keep binding/retirement planning ahead of the irreversible phase.
    /// Physically removed devices have already been handled by their owner.
    pub(crate) fn stage(
        mut self,
        old: &[Rc<NativeBoundHead>],
        removed: impl Fn(&NativeBoundHead) -> bool,
        mut identity: DisplayIdentity,
        bind: impl FnOnce(
            Vec<PreparedBackendHead>,
            &mut DisplayIdentity,
        ) -> io::Result<(Vec<Rc<NativeBoundHead>>, HardwareSnapshot)>,
    ) -> io::Result<StagedNativeReprobe> {
        let (replacement, hardware) = bind(std::mem::take(&mut self.heads), &mut identity)?;
        let surviving = old
            .iter()
            .filter(|head| !removed(head))
            .map(|head| Ok((head.clone(), self.retirement_for(head)?)))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(StagedNativeReprobe {
            epoch: self.epoch,
            old: old.to_vec(),
            surviving,
            replacement,
            hardware,
            identity,
            secondary_devices: self.secondary_devices,
        })
    }
    fn append_device(
        &mut self,
        session: &NativeBackendSession,
        device: &NativeBackendDevice,
        foreign: bool,
        previous: Option<&NativeInitialOutputs>,
    ) -> io::Result<()> {
        if session.runtime.is_stopped()
            || !session.backend.session.is_active()
            || session.runtime.topology_epoch() != self.epoch
        {
            return Err(io::Error::other(
                "native topology invalidated while preparing replacement",
            ));
        }
        if device.page_flips.is_removed() {
            return Err(io::Error::from(io::ErrorKind::NotConnected));
        }
        let path = device.path.to_string_lossy().into_owned();
        // A freshly opened secondary is not the old DRM file, even if
        // the kernel reused its primary node name. Its CRTC/plane IDs,
        // format and inherited HDR cap must be discovered afresh.
        let previous_heads = previous
            .map(NativeInitialOutputs::heads)
            .unwrap_or_default()
            .into_iter()
            .filter(|head| head.device.path == path)
            .collect::<Vec<_>>();
        let saved = previous_heads
            .iter()
            .map(|head| previous_output(head.as_ref()))
            .collect::<io::Result<Vec<_>>>()?;
        // Source takes the DRM resource connector list before queryOutputs.
        // Include disconnected connectors too; their property IDs still exist.
        let connectors = device
            .fd()
            .resource_handles()?
            .connectors()
            .iter()
            .map(|id| u32::from(*id))
            .collect::<BTreeSet<_>>();
        let format = previous_heads.first().map_or_else(
            || {
                if foreign {
                    Fourcc::Xrgb8888 as u32
                } else {
                    session.backend.selected_format
                }
            },
            |head| head.device.format,
        );
        let discovery = device.query_outputs(&saved, format, 0, !foreign)?;
        if !discovery.succeeded {
            return Err(io::Error::other(format!(
                "native output reprobe failed on {path}"
            )));
        }
        let (format, heads) = session.backend.renderer.prepare_reprobe(
            device,
            &session.backend.primary,
            discovery,
            foreign,
        )?;
        self.routes.extend(
            heads
                .iter()
                .map(|head| ReprobeRoute::from_config(&path, head.config())),
        );
        self.heads.extend(heads);
        self.connector_ids.insert(path.clone(), connectors);
        self.device_formats.insert(path, format);
        Ok(())
    }
    /// Source refreshDevices reconciliation: retain current secondary
    /// owners, append successfully initialized additions in source order.
    /// Candidates use the single primary renderer, no KMS is touched.
    pub fn prepare(
        session: &NativeBackendSession,
        refresh: &NativeSecondaryRefresh,
    ) -> io::Result<Self> {
        let mut result = Self {
            epoch: session.runtime.topology_epoch(),
            heads: vec![],
            connector_ids: BTreeMap::new(),
            routes: BTreeSet::new(),
            device_formats: BTreeMap::new(),
            secondary_devices: vec![],
        };
        let previous = &session.runtime.outputs;
        result.append_device(session, &session.backend.primary, false, Some(previous))?;
        for device in &refresh.retained {
            result.append_device(session, device, true, Some(previous))?;
            result.secondary_devices.push(device.clone());
        }
        for path in &refresh.added {
            let created = NativeBackendDevice::open(
                session.backend.session.clone(),
                Some(path),
                false,
                session.backend.event_loop().clone(),
            )
            .map(Rc::new)
            .and_then(|device| {
                result.append_device(session, &device, true, None)?;
                Ok(device)
            });
            match created {
                Ok(device) => result.secondary_devices.push(device),
                Err(error) => crate::core::logging::cf_drm().log(
                    crate::core::logging::LogLevel::Warning,
                    |log| {
                        log.append(&format!(
                            "Could not initialize secondary DRM device {}: {error}",
                            path.display()
                        ));
                    },
                ),
            }
        }
        if session.runtime.is_stopped()
            || !session.backend.session.is_active()
            || session.runtime.topology_epoch() != result.epoch
        {
            return Err(io::Error::other(
                "native topology invalidated while preparing replacement",
            ));
        }
        if previous.heads().iter().any(|head| {
            !result.connector_ids.contains_key(&head.device.path)
                && !refresh
                    .removed
                    .iter()
                    .any(|device| device.path.to_string_lossy() == head.device.path)
        }) {
            return Err(io::Error::other(
                "native device list changed during reprobe",
            ));
        }
        Ok(result)
    }
    /// Return the source keep/withdraw decision using the actual allocated
    /// replacement routes, not a second unreliable connector probe.
    pub fn retirement_for(&self, previous: &NativeBoundHead) -> io::Result<Retirement> {
        let config = previous
            .config
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        Ok(plan_retirement(
            &ReprobeRoute::from_config(&previous.device.path, &config),
            &self.routes,
            &self.connector_ids,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_native_reprobe_keeps_only_exact_connector_crtc_plane_on_same_device() {
        let old = ReprobeRoute {
            device_path: "/dev/dri/card0".into(),
            connector_id: 1,
            crtc_id: 2,
            primary_plane_id: 3,
        };
        let connectors = BTreeMap::from([(old.device_path.clone(), BTreeSet::from([1, 4]))]);
        let matches = BTreeSet::from([old.clone()]);
        assert_eq!(
            plan_retirement(&old, &matches, &connectors),
            Retirement {
                connector_exists: true,
                keep_route: true
            }
        );
        for changed in [
            ReprobeRoute {
                crtc_id: 5,
                ..old.clone()
            },
            ReprobeRoute {
                primary_plane_id: 6,
                ..old.clone()
            },
            ReprobeRoute {
                device_path: "/dev/dri/card1".into(),
                ..old.clone()
            },
        ] {
            assert_eq!(
                plan_retirement(&old, &BTreeSet::from([changed]), &connectors),
                Retirement {
                    connector_exists: true,
                    keep_route: false
                }
            );
        }
        assert_eq!(
            plan_retirement(&old, &BTreeSet::new(), &BTreeMap::new()),
            Retirement {
                connector_exists: false,
                keep_route: false
            }
        );
    }
}

#[cfg(test)]
mod staged_tests;
