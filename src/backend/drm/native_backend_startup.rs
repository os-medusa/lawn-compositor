// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmBackend startup and initial automatic refreshDevices. Keep
//! one renderer, each device's actual scanout/import and page-flip owner,
//! and the source primary-first list of initialized output targets.
use super::{
    native_backend_device::{NativeBackendDevice, SessionDrmFd, primary_node_paths},
    native_renderer_outputs::NativeRendererOutputs,
    scene_output_host::GbmCompositedTarget,
};
use crate::{
    backend::session::{libseat_session::LibseatSession, session::Session},
    core::logging::{LogLevel, cf_drm},
    display::native_initial_outputs::PreparedNativeHead,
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

/// Source initialized backend before CompositorShell installs its display
/// runtime. Drop output targets before renderer and actual device owners.
pub struct NativeBackendStartup {
    pub heads: Vec<PreparedNativeHead<GbmCompositedTarget<SessionDrmFd>>>,
    pub renderer: Rc<RefCell<EglRenderer>>,
    pub secondary: Vec<NativeBackendDevice>,
    pub primary: NativeBackendDevice,
    pub selected_format: u32,
    pub automatic: bool,
    pub session: Rc<dyn Session>,
}
impl NativeBackendStartup {
    /// Source CompositorShell::initDrm opens the real native libseat session
    /// before the renderer device. No named test socket or alternate seat.
    pub fn open_libseat(
        requested: Option<&Path>,
        allow_managed: bool,
        event_loop: &Rc<EventLoop>,
    ) -> io::Result<Self> {
        let session = LibseatSession::create(event_loop)
            .ok_or_else(|| io::Error::other("could not create the native seat session"))?;
        Self::open(session, requested, allow_managed, event_loop)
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
            heads,
            renderer,
            secondary,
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
