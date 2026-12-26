// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell::initDrm capability-based native globals. The
//! renderer advertises only formats it really imports; unported protocol
//! globals are not advertised.
use crate::{
    core::{
        logging::{LogLevel, cf_drm, cf_wayland},
        native_session_runtime::NativeBackendSession,
    },
    display::{display_manager::DisplayManager, native_initial_outputs::NativeInitialOutputs},
    render::{
        dmabuf::{DmaBufDevice, DmaBufFormats},
        drm_syncobj::{DrmSyncobjDevice, SyncobjDevice},
        egl_renderer::EglRenderer,
    },
    wayland::{
        protocols::{
            ProtocolState,
            color_management::{ColorManagementGlobal, color_management_protocol_available},
            dmabuf_scanout_policy::DmaBufScanoutPolicy,
            linux_dmabuf::{LinuxDmabufGlobal, create_linux_dmabuf_global},
            linux_drm_syncobj::create_linux_drm_syncobj_global,
            wp_presentation::create_presentation_global,
        },
        server::Server,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::signal::Subscription;
use std::{
    cell::RefCell,
    io,
    rc::{Rc, Weak},
};
use wayland_server::backend::GlobalId;

/// Source feedback tranche is the actual primary plane, only for one
/// unmirrored lit SDR logical destination on the renderer GPU.
pub fn native_scanout_formats(
    manager: &DisplayManager,
    outputs: &NativeInitialOutputs,
) -> DmaBufFormats {
    let Some(applied) = manager.applied() else {
        return DmaBufFormats::default();
    };
    if applied.logical_displays.len() != 1 || applied.logical_displays[0].destinations.len() != 1 {
        return DmaBufFormats::default();
    }
    let name = &applied.logical_displays[0].wayland_name;
    outputs
        .heads()
        .into_iter()
        .find(|head| {
            head.output.binding.model().name == *name
                && !head.device.foreign_renderer
                && head
                    .output
                    .runtime
                    .inspect(|driver| driver.enabled() && !driver.blanked() && !driver.hdr_active())
                    .unwrap_or(false)
        })
        .and_then(|head| {
            let config = head.config.borrow();
            config
                .scanout
                .planes
                .iter()
                .find(|plane| plane.id == config.primary_plane_id)
                .map(|plane| plane.formats.clone())
        })
        .unwrap_or_default()
}

pub struct NativeWaylandGlobals {
    _scanout_policy: Option<Rc<DmaBufScanoutPolicy>>,
    _display_changes: Option<Subscription>,
    pub dmabuf: Option<LinuxDmabufGlobal>,
    pub syncobj: Option<GlobalId>,
    pub presentation: Option<GlobalId>,
    color_management: Option<ColorManagementGlobal>,
    server: Weak<Server<ProtocolState>>,
}
impl NativeWaylandGlobals {
    pub fn from_backend(
        server: &Rc<Server<ProtocolState>>,
        backend: &NativeBackendSession,
        manager: &Rc<DisplayManager>,
        windows: &Rc<WindowManager>,
    ) -> io::Result<Self> {
        let device = backend.backend.renderer.dmabuf();
        let syncobj: Rc<dyn SyncobjDevice> = Rc::new(DrmSyncobjDevice::from_shared_fd(Rc::new(
            backend.backend.primary.fd().clone(),
        )));
        let mut globals = Self::register_with_scanout(
            server,
            device,
            syncobj,
            backend.backend.primary.monotonic_presentation_clock,
            &backend.runtime.outputs,
            manager,
            windows,
            !backend.backend.renderer.is_vulkan(),
        )?;
        if backend.experimental_hdr_requested {
            let registered = backend
                .backend
                .renderer
                .egl()
                .map(|renderer| {
                    renderer
                        .try_borrow_mut()
                        .ok()
                        .map(|mut renderer| globals.enable_color_management(&mut renderer, true))
                        .unwrap_or(Ok(false))
                })
                .transpose()?
                .unwrap_or(false);
            if !registered {
                cf_wayland().log(LogLevel::Warning, |log| {
                    log.append("Managed color unavailable; keeping displays in SDR");
                });
            }
        }
        Ok(globals)
    }

    /// Source initDrm advertises color management and packed RGB10 SHM
    /// only after explicit HDR request and the actual renderer probe.
    pub fn enable_color_management(
        &mut self,
        renderer: &mut EglRenderer,
        requested: bool,
    ) -> io::Result<bool> {
        if self.color_management.is_some() {
            return Ok(true);
        }
        if !requested
            || !color_management_protocol_available()
            || !renderer.supports_managed_color()
        {
            return Ok(false);
        }
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let mut global = ColorManagementGlobal::default();
        if !global.register(&server.handle(), false) {
            return Ok(false);
        }
        server.with_state_mut(|state| state.set_packed_rgb10_shm(true))?;
        self.color_management = Some(global);
        Ok(true)
    }
    pub fn color_management_enabled(&self) -> bool {
        self.color_management.is_some()
    }
    pub fn register(
        server: &Rc<Server<ProtocolState>>,
        device: Rc<RefCell<dyn DmaBufDevice>>,
        syncobj_device: Rc<dyn SyncobjDevice>,
        monotonic_presentation: bool,
        outputs: &Rc<NativeInitialOutputs>,
        manager: &Rc<DisplayManager>,
        windows: &Rc<WindowManager>,
    ) -> io::Result<Self> {
        Self::register_with_scanout(
            server,
            device,
            syncobj_device,
            monotonic_presentation,
            outputs,
            manager,
            windows,
            true,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn register_with_scanout(
        server: &Rc<Server<ProtocolState>>,
        device: Rc<RefCell<dyn DmaBufDevice>>,
        syncobj_device: Rc<dyn SyncobjDevice>,
        monotonic_presentation: bool,
        outputs: &Rc<NativeInitialOutputs>,
        manager: &Rc<DisplayManager>,
        windows: &Rc<WindowManager>,
        scanout: bool,
    ) -> io::Result<Self> {
        // The base device registration is SDR. The explicitly requested,
        // verified color-management global enables packed 10-bit SHM.
        server.with_state_mut(|state| state.set_packed_rgb10_shm(false))?;
        let dmabuf = create_linux_dmabuf_global(server, device)?;
        let mut scanout_policy = None;
        let mut display_changes = None;
        if let Some(dmabuf) = &dmabuf {
            if scanout {
                let feedback = dmabuf.manager();
                feedback.set_scanout_formats(Some(Rc::new({
                    let manager = Rc::downgrade(manager);
                    let outputs = Rc::downgrade(outputs);
                    move || match (manager.upgrade(), outputs.upgrade()) {
                        (Some(manager), Some(outputs)) => {
                            native_scanout_formats(&manager, &outputs)
                        }
                        _ => DmaBufFormats::default(),
                    }
                })));
                scanout_policy = Some(DmaBufScanoutPolicy::new(feedback, windows)?);
                display_changes = Some(manager.displays_changed.connect({
                    let feedback = Rc::downgrade(feedback);
                    move |_| {
                        if let Some(feedback) = feedback.upgrade() {
                            feedback.refresh_scanout_tranches();
                        }
                    }
                }));
            }
        } else {
            cf_drm().log(LogLevel::Warning, |log| {
                log.append("linux-dmabuf is unavailable on this device");
            });
        }
        let syncobj = create_linux_drm_syncobj_global(server, syncobj_device)?;
        if syncobj.is_none() {
            cf_drm().log(LogLevel::Warning, |log| {
                log.append("Explicit synchronization is unavailable on this device");
            });
        }
        let presentation =
            monotonic_presentation.then(|| create_presentation_global(&server.handle()));
        Ok(Self {
            _scanout_policy: scanout_policy,
            _display_changes: display_changes,
            dmabuf,
            syncobj,
            presentation,
            color_management: None,
            server: Rc::downgrade(server),
        })
    }
}
impl Drop for NativeWaylandGlobals {
    fn drop(&mut self) {
        if let Some(server) = self.server.upgrade() {
            if let Some(mut color) = self.color_management.take() {
                color.shutdown();
                let _ = server.with_state_mut(|state| state.set_packed_rgb10_shm(false));
            }
            for id in self
                .syncobj
                .take()
                .into_iter()
                .chain(self.presentation.take())
            {
                server.handle().remove_global::<ProtocolState>(id);
            }
        }
    }
}
