// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Native Vulkan output factory on the exact authorized DRM owner. No GBM
//! window system, duplicate native compositor, or software device fallback.
//! The same frame planner, KMS controller, cursor, output identities and
//! grouped configuration owner serve both actual render backends.
use super::{
    composited_buffer::CompositedBuffer,
    drm_cursor::DrmCursor,
    drm_output_discovery::{DrmDiscoveryResult, NativeOutputConfig},
    drm_output_frames::DrmOutputFrames,
    native_backend_device::NativeBackendDevice,
    output_hdr_capability::NativeHdrCapability,
    scanout_controller::ScanoutController,
    scene_output_host::CompositedTarget,
    vulkan_composited_target::{VulkanCompositedTarget, VulkanPoolCoordinator},
    vulkan_scanout::VulkanScanoutPool,
};
use crate::{
    display::{
        native_initial_outputs::{NativeOutputDevice, PreparedNativeHead},
        native_scene_output::PreparedNativeSceneOutput,
    },
    render::{
        output_render_context::OutputRenderContext,
        output_scheduler::monotonic_now,
        renderer::{Color, Renderer},
        vulkan_device::VulkanDevice,
        vulkan_dmabuf::{NativeInterop, matches_drm_device, required_native_extensions},
        vulkan_renderer::{VulkanDmaBufDevice, VulkanRenderer},
    },
};
use ash::vk;
use lawn_toolkit::base::geometry::{Rect, Size};
use smithay::backend::allocator::Modifier;
use std::{cell::RefCell, io, os::fd::AsFd, rc::Rc};

pub type VulkanPreparedHead = PreparedNativeHead<VulkanCompositedTarget, VulkanRenderer>;

/// One VkDevice, queue, importer and scanout-pool coordinator per actual
/// native primary device. Every prepared output retains the same renderer.
pub struct VulkanNativeOwner {
    pub renderer: Rc<RefCell<VulkanRenderer>>,
    pub dmabuf: Rc<RefCell<VulkanDmaBufDevice>>,
    pub coordinator: Rc<VulkanPoolCoordinator>,
    device: Rc<VulkanDevice>,
}
impl VulkanNativeOwner {
    pub fn new(native: &NativeBackendDevice, probe_size: Size) -> io::Result<Rc<Self>> {
        if native.gbm.is_some() || !native.fd().session_active() || probe_size.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Vulkan requires the active native DRM owner without a GBM renderer",
            ));
        }
        let mut matching = VulkanDevice::enumerate()
            .map_err(io::Error::other)?
            .into_iter()
            .filter(|physical| matches_drm_device(physical, native.fd().as_fd()));
        let Some(physical) = matching.next() else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no Vulkan physical device matches the authorized DRM node",
            ));
        };
        if matching.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ambiguous Vulkan physical device identity for the DRM node",
            ));
        }
        let device = VulkanDevice::from_physical(physical, required_native_extensions())
            .map_err(io::Error::other)?;
        let interop =
            NativeInterop::new(device.clone(), native.fd().as_fd()).map_err(io::Error::other)?;
        let dmabuf = VulkanDmaBufDevice::new(interop, native.fd().as_fd(), probe_size)
            .map_err(io::Error::other)?
            .with_native_importer(native.importer.clone());
        let coordinator = VulkanPoolCoordinator::new(device.clone());
        let renderer = VulkanRenderer::new(device.clone())
            .map_err(io::Error::other)?
            .with_native_capture_destination(&dmabuf, &coordinator);
        crate::core::logging::cf_drm().log(crate::core::logging::LogLevel::Info, |log| {
            log.append(&format!(
                "Native Vulkan device: {} on {}",
                device.physical().name(),
                native.path.display()
            ));
        });
        Ok(Rc::new(Self {
            renderer: Rc::new(RefCell::new(renderer)),
            dmabuf: Rc::new(RefCell::new(dmabuf)),
            coordinator,
            device,
        }))
    }

    pub fn create_target(
        &self,
        native: &NativeBackendDevice,
        config: &NativeOutputConfig,
        format: u32,
        linear_buffers: bool,
    ) -> io::Result<VulkanCompositedTarget> {
        if !matches_drm_device(self.device.physical(), native.fd().as_fd()) || native.gbm.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native Vulkan cannot allocate a foreign DRM target",
            ));
        }
        let mut primary = config
            .scanout
            .planes
            .iter()
            .find(|plane| plane.id == config.primary_plane_id)
            .cloned()
            .ok_or(io::ErrorKind::InvalidInput)?;
        if linear_buffers {
            // The source route retry can explicitly request linear layout.
            // Do not convert an implicit/unknown modifier list into support.
            let linear = u64::from(Modifier::Linear);
            primary.formats.retain(|_, modifiers| {
                modifiers.retain(|m| *m == linear);
                !modifiers.is_empty()
            });
        }
        let (w, h) = config.mode.size();
        let size = Size::new(i32::from(w), i32::from(h));
        let pool = Rc::new(
            VulkanScanoutPool::new(
                self.device.clone(),
                native,
                &primary,
                config.scanout.crtc_index,
                size,
                format,
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                3,
                true,
            )
            .map_err(io::Error::other)?,
        );
        VulkanCompositedTarget::new(pool, self.coordinator.clone()).map_err(io::Error::other)
    }

    pub fn prepare_heads(
        &self,
        native: &NativeBackendDevice,
        discovery: DrmDiscoveryResult,
    ) -> io::Result<Vec<VulkanPreparedHead>> {
        if !discovery.succeeded {
            return Err(io::Error::other("native Vulkan output discovery failed"));
        }
        let info = NativeOutputDevice::from_backend(native, false, discovery.format);
        let mut heads = Vec::with_capacity(discovery.outputs.len());
        for config in discovery.outputs {
            let target = self.create_target(native, &config, discovery.format, false)?;
            let controller =
                ScanoutController::new(native.importer.clone(), config.scanout.clone())
                    .with_foreign_storage_claims(self.device.foreign_storage_claims().clone());
            if !controller.has_primary_plane() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let fd = native.fd().clone();
            let mut driver = DrmOutputFrames::new_native(
                controller,
                native.page_flips.clone(),
                config.mode,
                monotonic_now,
                native.monotonic_presentation_clock,
                native.driver == "nvidia-drm",
                move || fd.session_active(),
            )
            .without_plane_promotion();
            driver.install_cursor(DrmCursor::create(
                native.cursor_device.clone(),
                config.scanout.crtc_id,
            ));
            // The controllers share exact-object FOREIGN ownership with
            // the renderer, but that is not sufficient direct-scanout
            // admission: unrelated exporter aliases and displayed-source
            // demotion (e.g. capture/lock) still need a safe handoff.
            // The permanent factory capability keeps native Vulkan on
            // its actual composited queue through subsequent topology publication.
            heads.push(PreparedNativeHead {
                output: PreparedNativeSceneOutput::from_target(
                    driver,
                    target,
                    config,
                    NativeHdrCapability::default(),
                    self.renderer.clone(),
                ),
                device: info.clone(),
            });
        }
        Ok(heads)
    }

    /// Initial/resize/test-only target is a real completely rendered black
    /// buffer. Its exact issuing submission must complete before the grouped
    /// KMS request even when ordinary scene rendering is asynchronous.
    pub fn fill_black(
        &self,
        target: &mut VulkanCompositedTarget,
        output_id: &str,
        size: Size,
    ) -> io::Result<CompositedBuffer> {
        let mut renderer = self
            .renderer
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let previous = renderer.state().output_context().clone();
        let viewport = Rect::from(size);
        renderer.set_output_context(OutputRenderContext {
            output_id: output_id.into(),
            logical_viewport: viewport,
            native_target_size: size,
            native_content_rect: viewport,
            ..Default::default()
        });
        let result = (|| {
            if !target.begin(&mut renderer) {
                return None;
            }
            renderer.clear(Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 1.,
            });
            target.finish_secure_with_completion(&mut renderer).buffer
        })();
        if result.is_none() && renderer.in_frame() {
            renderer.cancel_frame();
        }
        renderer.set_output_context(previous);
        result.ok_or_else(|| io::Error::other("unproved Vulkan modeset buffer"))
    }
}
