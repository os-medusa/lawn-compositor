// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmBackend startup and initial automatic refreshDevices. Keep
//! one renderer, each device's actual scanout/import and page-flip owner,
//! and the source primary-first list of initialized output targets.
use super::{
    drm_output_discovery::{DrmDiscoveryResult, NativeOutputConfig},
    native_backend_device::{NativeBackendDevice, SessionDrmFd, primary_node_paths},
    native_renderer_outputs::NativeRendererOutputs,
    output_hdr_capability::NativeHdrCapability,
    scene_output_host::GbmCompositedTarget,
};
use crate::{
    backend::session::{libseat_session::LibseatSession, session::Session},
    core::{
        compositor_options::RendererBackend,
        logging::{LogLevel, cf_drm},
    },
    display::native_initial_outputs::{NativeOutputDevice, PreparedNativeHead},
    render::egl_renderer::EglRenderer,
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

/// Source automatic enumeration on startup: explicit selection does not
/// discover additional devices; secondary failures are warnings, but
/// inability to enumerate the topology is fatal for this startup step.
fn prepare_secondary<T>(
    automatic: bool,
    primary: &Path,
    enumerate: impl FnOnce() -> io::Result<Vec<PathBuf>>,
    mut initialize: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<Vec<T>> {
    if !automatic {
        return Ok(Vec::new());
    }
    let mut paths = enumerate()?;
    paths.sort();
    let mut result = Vec::new();
    let mut known = BTreeSet::new();
    for path in paths {
        if path == primary || known.contains(&path) {
            continue;
        }
        match initialize(&path) {
            Ok(device) => {
                known.insert(path);
                result.push(device);
            }
            Err(error) => {
                cf_drm().log(LogLevel::Warning, |log| {
                    log.append(&format!(
                        "Could not initialize secondary DRM device {}: {error}",
                        path.display()
                    ));
                });
            }
        }
    }
    Ok(result)
}

/// Automatic Vulkan startup and refresh use the same exact single-device
/// authority. A missing selected primary is not a harmless empty secondary
/// list; a newly discovered second card is not silently omitted.
fn validate_vulkan_automatic_topology(primary: &Path, paths: &[PathBuf]) -> io::Result<()> {
    if !paths.iter().any(|path| path == primary) {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "Native Vulkan primary DRM device disappeared",
        ));
    }
    if paths.iter().any(|path| path != primary) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Native Vulkan requires one DRM device; select --drm-device explicitly",
        ));
    }
    Ok(())
}

/// Backend dispatch is confined to ownership/construction boundaries. Both
/// concrete renderers use the shared scene, output planner and DRM ledger.
pub enum NativeRendererOwner {
    Egl(Rc<RefCell<EglRenderer>>),
    #[cfg(feature = "vulkan")]
    Vulkan(Rc<super::vulkan_native_outputs::VulkanNativeOwner>),
}
pub type EglPreparedHead = PreparedNativeHead<GbmCompositedTarget<SessionDrmFd>>;
pub enum PreparedBackendHead {
    Egl(EglPreparedHead),
    #[cfg(feature = "vulkan")]
    Vulkan(super::vulkan_native_outputs::VulkanPreparedHead),
}
impl PreparedBackendHead {
    pub fn config(&self) -> &NativeOutputConfig {
        match self {
            Self::Egl(head) => &head.output.config,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(head) => &head.output.config,
        }
    }
    pub fn device(&self) -> &NativeOutputDevice {
        match self {
            Self::Egl(head) => &head.device,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(head) => &head.device,
        }
    }
    pub fn hdr(&self) -> &NativeHdrCapability {
        match self {
            Self::Egl(head) => &head.output.native_hdr,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(head) => &head.output.native_hdr,
        }
    }
}
impl NativeRendererOwner {
    pub fn is_vulkan(&self) -> bool {
        match self {
            Self::Egl(_) => false,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(_) => true,
        }
    }
    pub fn egl(&self) -> Option<Rc<RefCell<EglRenderer>>> {
        match self {
            Self::Egl(renderer) => Some(renderer.clone()),
            #[cfg(feature = "vulkan")]
            Self::Vulkan(_) => None,
        }
    }
    pub fn dmabuf(&self) -> Rc<RefCell<dyn crate::render::dmabuf::DmaBufDevice>> {
        match self {
            Self::Egl(renderer) => renderer.clone(),
            #[cfg(feature = "vulkan")]
            Self::Vulkan(owner) => owner.dmabuf.clone(),
        }
    }
    pub fn prepare_reprobe(
        &self,
        device: &NativeBackendDevice,
        primary: &NativeBackendDevice,
        discovery: DrmDiscoveryResult,
        foreign: bool,
    ) -> io::Result<(u32, Vec<PreparedBackendHead>)> {
        match self {
            Self::Egl(renderer) => {
                let prepared = NativeRendererOutputs::prepare_reprobe(
                    device,
                    primary,
                    renderer.clone(),
                    discovery,
                    foreign,
                )?;
                Ok((
                    prepared.format,
                    prepared
                        .into_heads(device, foreign)
                        .into_iter()
                        .map(PreparedBackendHead::Egl)
                        .collect(),
                ))
            }
            #[cfg(feature = "vulkan")]
            Self::Vulkan(owner) => {
                if foreign || device.path != primary.path {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "Native Vulkan cannot share scanout across DRM devices",
                    ));
                }
                let format = discovery.format;
                Ok((
                    format,
                    owner
                        .prepare_heads(device, discovery)?
                        .into_iter()
                        .map(PreparedBackendHead::Vulkan)
                        .collect(),
                ))
            }
        }
    }
    pub fn fatal_error(&self) -> Option<String> {
        match self {
            Self::Egl(_) => None,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(owner) => owner.coordinator.fatal_error().map(|e| e.to_string()),
        }
    }
    pub(crate) fn fail_native_topology(&self, reason: &str) {
        match self {
            Self::Egl(_) => {
                let _ = reason;
            }
            #[cfg(feature = "vulkan")]
            Self::Vulkan(owner) => owner.coordinator.fail(
                super::vulkan_composited_target::VulkanRouteFault::NativeHandoff(reason.into()),
            ),
        }
    }
    pub fn retire(&self) {
        match self {
            Self::Egl(_) => (),
            #[cfg(feature = "vulkan")]
            Self::Vulkan(owner) => owner.coordinator.retire_all(),
        }
    }
}

/// Source initialized backend before CompositorShell installs its display
/// runtime. Drop output targets before renderer and actual device owners.
pub struct NativeBackendStartup {
    pub heads: Vec<PreparedBackendHead>,
    pub renderer: NativeRendererOwner,
    secondary: RefCell<Vec<Rc<NativeBackendDevice>>>,
    event_loop: Rc<EventLoop>,
    pub primary: NativeBackendDevice,
    pub selected_format: u32,
    pub automatic: bool,
    pub session: Rc<dyn Session>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct SecondaryPathPlan {
    pub removed: Vec<PathBuf>,
    pub added: Vec<PathBuf>,
}
/// Source existing order is retained; newly discovered primary paths are
/// visited in lexical order. A positively retired DRM file remains a
/// removed owner even if its pathname has returned. An explicit renderer
/// never adds devices.
pub fn plan_secondary_paths(
    automatic: bool,
    primary: &Path,
    current: &[PathBuf],
    discovered: &[PathBuf],
    retired: &[PathBuf],
) -> SecondaryPathPlan {
    if !automatic {
        return SecondaryPathPlan {
            removed: vec![],
            added: vec![],
        };
    }
    let removed = current
        .iter()
        .filter(|path| retired.contains(path) || !discovered.contains(path))
        .cloned()
        .collect();
    let added = discovered
        .iter()
        .filter(|path| {
            path.as_path() != primary && (!current.contains(path) || retired.contains(path))
        })
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    SecondaryPathPlan { removed, added }
}
pub struct NativeSecondaryRefresh {
    pub retained: Vec<Rc<NativeBackendDevice>>,
    pub removed: Vec<Rc<NativeBackendDevice>>,
    pub added: Vec<PathBuf>,
}
impl NativeBackendStartup {
    pub fn secondary_devices(&self) -> Vec<Rc<NativeBackendDevice>> {
        self.secondary.borrow().clone()
    }
    pub fn event_loop(&self) -> &Rc<EventLoop> {
        &self.event_loop
    }
    pub fn plan_secondary_refresh(&self) -> io::Result<NativeSecondaryRefresh> {
        let current = self.secondary_devices();
        let discovered = if self.automatic {
            primary_node_paths()?
        } else {
            vec![]
        };
        if self.renderer.is_vulkan() && self.automatic {
            validate_vulkan_automatic_topology(&self.primary.path, &discovered)?;
        }
        let paths: Vec<_> = current.iter().map(|device| device.path.clone()).collect();
        // Reprobe is fallible after a confirmed physical retirement. The
        // old device list may still own its stopped reader and storage,
        // but it must not be reused as a live device on the next attempt.
        let retired: Vec<_> = current
            .iter()
            .filter(|device| device.page_flips.is_removed())
            .map(|device| device.path.clone())
            .collect();
        let plan = plan_secondary_paths(
            self.automatic,
            &self.primary.path,
            &paths,
            &discovered,
            &retired,
        );
        let (removed, retained) = current
            .into_iter()
            .partition(|device| plan.removed.contains(&device.path));
        Ok(NativeSecondaryRefresh {
            retained,
            removed,
            added: plan.added,
        })
    }
    /// Publish the successfully prepared actual device list after all
    /// old route lifetimes have been retired.
    pub fn replace_secondary_devices(&self, devices: Vec<Rc<NativeBackendDevice>>) {
        self.secondary.replace(devices);
    }

    /// Source CompositorShell::initDrm opens the real native libseat session
    /// before the renderer device. No named test socket or alternate seat.
    pub fn open_libseat(
        requested: Option<&Path>,
        allow_managed: bool,
        event_loop: &Rc<EventLoop>,
    ) -> io::Result<Self> {
        Self::open_libseat_with_renderer(
            requested,
            allow_managed,
            event_loop,
            RendererBackend::Gles,
        )
    }
    pub fn open_libseat_with_renderer(
        requested: Option<&Path>,
        allow_managed: bool,
        event_loop: &Rc<EventLoop>,
        renderer: RendererBackend,
    ) -> io::Result<Self> {
        #[cfg(not(feature = "vulkan"))]
        if renderer == RendererBackend::Vulkan {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vulkan renderer not compiled",
            ));
        }
        if renderer == RendererBackend::Vulkan
            && let Some(path) = requested.filter(|path| !path.as_os_str().is_empty())
        {
            use std::os::unix::fs::FileTypeExt;
            if !std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_char_device()) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Native Vulkan requested DRM device is unavailable",
                ));
            }
        }
        if renderer == RendererBackend::Vulkan && allow_managed {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Native Vulkan managed HDR is not qualified; use SDR or GLES",
            ));
        }
        let session = LibseatSession::create(event_loop)
            .ok_or_else(|| io::Error::other("could not create the native seat session"))?;
        match renderer {
            RendererBackend::Gles => Self::open(session, requested, allow_managed, event_loop),
            #[cfg(feature = "vulkan")]
            RendererBackend::Vulkan => Self::open_vulkan(session, requested, event_loop),
            #[cfg(not(feature = "vulkan"))]
            RendererBackend::Vulkan => unreachable!("admission checked before seat open"),
        }
    }
    pub fn open(
        session: Rc<dyn Session>,
        requested: Option<&Path>,
        allow_managed: bool,
        event_loop: &Rc<EventLoop>,
    ) -> io::Result<Self> {
        let requested = requested.filter(|path| !path.as_os_str().is_empty());
        let automatic = requested.is_none();
        let primary =
            NativeBackendDevice::open(session.clone(), requested, true, event_loop.clone())?;
        let initialized = NativeRendererOutputs::prepare(&primary, allow_managed)?;
        let renderer = initialized.renderer.clone();
        let selected_format = initialized.format;
        let mut heads = initialized.into_primary_heads(&primary);
        let secondary = prepare_secondary(automatic, &primary.path, primary_node_paths, |path| {
            let device =
                NativeBackendDevice::open(session.clone(), Some(path), false, event_loop.clone())?;
            let outputs =
                NativeRendererOutputs::prepare_foreign(&device, &primary, renderer.clone())?;
            heads.extend(outputs.into_heads(&device, true));
            Ok(device)
        })?;
        Ok(Self {
            heads: heads.into_iter().map(PreparedBackendHead::Egl).collect(),
            renderer: NativeRendererOwner::Egl(renderer),
            secondary: RefCell::new(secondary.into_iter().map(Rc::new).collect()),
            event_loop: event_loop.clone(),
            primary,
            selected_format,
            automatic,
            session,
        })
    }
    #[cfg(feature = "vulkan")]
    fn open_vulkan(
        session: Rc<dyn Session>,
        requested: Option<&Path>,
        event_loop: &Rc<EventLoop>,
    ) -> io::Result<Self> {
        use lawn_toolkit::base::geometry::Size;
        use smithay::backend::allocator::Fourcc;
        let requested = requested.filter(|path| !path.as_os_str().is_empty());
        let automatic = requested.is_none();
        // One actual logical device and one shared FOREIGN storage authority.
        // Never silently omit a secondary GPU in automatic selection.
        let primary =
            NativeBackendDevice::open(session.clone(), requested, false, event_loop.clone())?;
        if automatic {
            validate_vulkan_automatic_topology(&primary.path, &primary_node_paths()?)?;
        }
        let discovery = primary.query_outputs(&[], Fourcc::Xrgb8888 as u32, 0, false)?;
        let first = discovery.outputs.first().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "Native Vulkan requires a connected output",
            )
        })?;
        let (w, h) = first.mode.size();
        let owner = super::vulkan_native_outputs::VulkanNativeOwner::new(
            &primary,
            Size::new(i32::from(w), i32::from(h)),
        )?;
        let selected_format = discovery.format;
        let heads = owner.prepare_heads(&primary, discovery)?;
        Ok(Self {
            heads: heads.into_iter().map(PreparedBackendHead::Vulkan).collect(),
            renderer: NativeRendererOwner::Vulkan(owner),
            secondary: RefCell::new(vec![]),
            event_loop: event_loop.clone(),
            primary,
            selected_format,
            automatic,
            session,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| Path::new("/dev/dri").join(name))
            .collect()
    }
    #[test]
    fn native_vulkan_automatic_topology_requires_same_single_device() {
        let primary = Path::new("/dev/dri/card0");
        assert!(validate_vulkan_automatic_topology(primary, &paths(&["card0"])).is_ok());
        assert!(validate_vulkan_automatic_topology(primary, &paths(&["card0", "card0"])).is_ok());
        for discovered in [paths(&[]), paths(&["card1"])] {
            let error = validate_vulkan_automatic_topology(primary, &discovered).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotConnected);
            assert!(error.to_string().contains("primary DRM device disappeared"));
        }
        let error =
            validate_vulkan_automatic_topology(primary, &paths(&["card0", "card1"])).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("--drm-device"));
    }
    #[test]
    fn source_automatic_secondary_startup_sorted_primary_first_and_skips_failed_devices() {
        let attempts = RefCell::new(Vec::new());
        let secondary = prepare_secondary(
            true,
            Path::new("/dev/dri/card0"),
            || Ok(paths(&["card3", "card1", "card0", "card2", "card1"])),
            |path| {
                let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                attempts.borrow_mut().push(name.clone());
                if name == "card2" {
                    return Err(io::Error::other("controlled target failure"));
                }
                Ok(name)
            },
        )
        .unwrap();
        assert_eq!(*attempts.borrow(), ["card1", "card2", "card3"]);
        assert_eq!(secondary, ["card1", "card3"]);
    }
    #[test]
    fn source_explicit_device_has_no_secondary_probe_and_auto_enumeration_failure_is_fatal() {
        let count = Cell::new(0);
        let none = prepare_secondary::<()>(
            false,
            Path::new("/dev/dri/card0"),
            || panic!("explicit native device must not enumerate others"),
            |_| {
                count.set(count.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert!(none.is_empty());
        assert_eq!(count.get(), 0);
        let result = prepare_secondary::<()>(
            true,
            Path::new("/dev/dri/card0"),
            || Err(io::Error::other("native enumerate failed")),
            |_| panic!("no devices enumerated"),
        );
        assert!(result.is_err());
    }
}

#[cfg(test)]
mod secondary_refresh_tests {
    use super::*;
    #[test]
    fn source_refresh_keeps_existing_order_removes_missing_and_appends_sorted_new() {
        let primary = Path::new("/dev/dri/card0");
        let paths = |names: &[&str]| {
            names
                .iter()
                .map(|name| Path::new("/dev/dri").join(name))
                .collect::<Vec<_>>()
        };
        let current = paths(&["card2", "card1"]);
        let discovered = paths(&["card4", "card1", "card0", "card3", "card4"]);
        assert_eq!(
            plan_secondary_paths(true, primary, &current, &discovered, &[]),
            SecondaryPathPlan {
                removed: paths(&["card2"]),
                added: paths(&["card3", "card4"])
            }
        );
        assert_eq!(
            plan_secondary_paths(false, primary, &current, &discovered, &[]),
            SecondaryPathPlan {
                removed: vec![],
                added: vec![]
            }
        );
    }
}
