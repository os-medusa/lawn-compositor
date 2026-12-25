// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmBackend::createOutputs and initRenderer. Prepare every output
//! target before modesetting or publishing any native display configuration.
use super::{
    drm_output_discovery::DrmDiscoveryResult,
    gbm_surface::GbmSurfaceOptions,
    native_backend_device::{NativeBackendDevice, SessionDrmFd, managed_color_allowed},
    scene_output_host::GbmCompositedTarget,
};
use crate::{
    display::native_scene_output::{
        NativeOutputTiming, PreparedNativeSceneOutput, prepare_native_scene_output,
    },
    render::{egl_context::EglContext, egl_renderer::EglRenderer, output_scheduler::monotonic_now},
};
use smithay::{backend::allocator::Fourcc, reexports::gbm};
use std::{cell::RefCell, io, rc::Rc};

/// The first discovery is independent of renderer initialization. Only a
/// failed managed renderer/target creation retries the source baseline SDR
/// path, after discarding all partial targets and requerying the native config.
fn init_renderer_with_fallback<D, T>(
    initial: D,
    alternate_formats: bool,
    mut initialize: impl FnMut(D, bool) -> io::Result<T>,
    recreate_outputs: impl FnOnce() -> io::Result<D>,
) -> io::Result<T> {
    match initialize(initial, alternate_formats) {
        Ok(result) => Ok(result),
        Err(error) if !alternate_formats => Err(error),
        Err(_) => initialize(recreate_outputs()?, false),
    }
}

/// Prepared native backend renderer and output objects. The outputs go
/// before the renderer, preserving GBM/EGL target destruction order.
pub struct NativeRendererOutputs {
    pub outputs: Vec<PreparedNativeSceneOutput<GbmCompositedTarget<SessionDrmFd>>>,
    pub renderer: Rc<RefCell<EglRenderer>>,
    pub format: u32,
    pub alternate_formats: bool,
}
impl NativeRendererOutputs {
    /// Source startup of the selected renderer device. A secondary scanout
    /// backend must use these same GBM/EGL owners, never create another.
    pub fn prepare(device: &NativeBackendDevice, allow_managed: bool) -> io::Result<Self> {
        let gbm = device.gbm.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "native renderer device has no GBM owner",
            )
        })?;
        let initial = device.query_outputs(&[], Fourcc::Xrgb8888 as u32, 0, true)?;
        if !initial.succeeded {
            return Err(io::Error::other("failed to discover native DRM outputs"));
        }
        // Source format can already have fallen back from XRGB to ARGB
        // during the first resource query. Preserve it for the retry.
        let format = initial.format;
        let alternate_formats = allow_managed
            && managed_color_allowed(std::env::var_os("CUTEFISH_EXPERIMENTAL_HDR").as_deref());
        init_renderer_with_fallback(
            initial,
            alternate_formats,
            |discovery, alternates| {
                let renderer = Rc::new(RefCell::new(EglRenderer::new(
                    EglContext::create_gbm(gbm.clone(), discovery.format, alternates)
                        .map_err(io::Error::other)?,
                )));
                Self::prepare_targets(
                    device,
                    gbm,
                    renderer,
                    discovery,
                    alternates,
                    GbmSurfaceOptions::default(),
                )
            },
            || {
                let discovery = device.query_outputs(&[], format, 0, true)?;
                if !discovery.succeeded {
                    return Err(io::Error::other("failed to rediscover native DRM outputs"));
                }
                Ok(discovery)
            },
        )
    }

    /// Source secondary DrmBackend::initRenderer uses the primary EGL and
    /// GBM device, but its own connector/CRTC, framebuffer importer and fd.
    pub fn prepare_foreign(
        device: &NativeBackendDevice,
        renderer_device: &NativeBackendDevice,
        renderer: Rc<RefCell<EglRenderer>>,
    ) -> io::Result<Self> {
        if device.gbm.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "foreign scanout owns a renderer device",
            ));
        }
        let gbm = renderer_device
            .gbm
            .as_ref()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let discovery = device.query_outputs(&[], Fourcc::Xrgb8888 as u32, 0, false)?;
        if !discovery.succeeded {
            return Err(io::Error::other("failed to discover secondary DRM outputs"));
        }
        Self::prepare_targets(
            device,
            gbm,
            renderer,
            discovery,
            false,
            GbmSurfaceOptions {
                foreign_renderer: true,
                linear_buffers: false,
            },
        )
    }

    /// Source reprobe reuses the already initialized primary renderer and
    /// GBM device. Source reprobe resets the linear and route alternatives.
    pub fn prepare_reprobe(
        device: &NativeBackendDevice,
        renderer_device: &NativeBackendDevice,
        renderer: Rc<RefCell<EglRenderer>>,
        discovery: DrmDiscoveryResult,
        foreign_renderer: bool,
    ) -> io::Result<Self> {
        if !discovery.succeeded || (foreign_renderer && device.gbm.is_some()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let gbm = renderer_device
            .gbm
            .as_ref()
            .ok_or(io::ErrorKind::InvalidInput)?;
        Self::prepare_targets(
            device,
            gbm,
            renderer,
            discovery,
            false,
            GbmSurfaceOptions {
                foreign_renderer,
                linear_buffers: false,
            },
        )
    }

    fn prepare_targets(
        device: &NativeBackendDevice,
        gbm: &Rc<gbm::Device<SessionDrmFd>>,
        renderer: Rc<RefCell<EglRenderer>>,
        discovery: DrmDiscoveryResult,
        alternate_formats: bool,
        options: GbmSurfaceOptions,
    ) -> io::Result<Self> {
        let mut outputs = Vec::with_capacity(discovery.outputs.len());
        for config in discovery.outputs {
            let fd = device.fd().clone();
            outputs.push(prepare_native_scene_output(
                config,
                gbm,
                device.importer.clone(),
                device.cursor_device.clone(),
                device.page_flips.clone(),
                discovery.format,
                0,
                options,
                NativeOutputTiming {
                    now: Rc::new(monotonic_now),
                    monotonic: device.monotonic_presentation_clock,
                    flip_times_mark_refresh: device.driver == "nvidia-drm",
                    session_active: Rc::new(move || fd.session_active()),
                },
                &renderer,
            )?);
        }
        Ok(Self {
            outputs,
            renderer,
            format: discovery.format,
            alternate_formats,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::egl_render_target::EglRenderTarget;
    use lawn_toolkit::base::geometry::Size;
    struct Renderer {
        renderer: Rc<RefCell<EglRenderer>>,
        managed: bool,
        log: Rc<RefCell<Vec<(&'static str, bool)>>>,
    }
    impl Drop for Renderer {
        fn drop(&mut self) {
            self.log.borrow_mut().push(("drop renderer", self.managed));
        }
    }
    struct Target {
        target: Rc<RefCell<EglRenderTarget>>,
        managed: bool,
        log: Rc<RefCell<Vec<(&'static str, bool)>>>,
    }
    impl Drop for Target {
        fn drop(&mut self) {
            self.log.borrow_mut().push(("drop target", self.managed));
        }
    }
    struct Prepared {
        targets: Vec<Target>,
        renderer: Renderer,
    }

    #[test]
    fn source_managed_renderer_failure_drops_partial_real_egl_targets_before_sdr_requery() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let baseline = init_renderer_with_fallback(
            10,
            true,
            |generation, managed| {
                assert_eq!(generation, if managed { 10 } else { 11 });
                log.borrow_mut().push(("renderer", managed));
                let context = EglContext::create_surfaceless(8).map_err(io::Error::other)?;
                let renderer = Renderer {
                    renderer: Rc::new(RefCell::new(EglRenderer::new(context.clone()))),
                    managed,
                    log: log.clone(),
                };
                let mut targets = Vec::new();
                targets.push(Target {
                    target: Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&context, Size::new(8, 8))
                            .map_err(io::Error::other)?,
                    )),
                    managed,
                    log: log.clone(),
                });
                log.borrow_mut().push(("target", managed));
                if managed {
                    // Controlled failure allocating the next output target.
                    // The first target is actual native Mesa EGL, not a mock.
                    return Err(io::Error::other("alternate target unavailable"));
                }
                Ok(Prepared { targets, renderer })
            },
            || {
                assert_eq!(
                    &*log.borrow(),
                    &[
                        ("renderer", true),
                        ("target", true),
                        ("drop target", true),
                        ("drop renderer", true)
                    ]
                );
                log.borrow_mut().push(("rediscover", false));
                Ok(11)
            },
        )
        .unwrap();
        let mut renderer = baseline.renderer.renderer.borrow_mut();
        assert!(renderer.begin_frame(baseline.targets[0].target.clone()));
        assert!(renderer.end_frame(&baseline.targets[0].target));
        drop(renderer);
        drop(baseline);
        assert_eq!(
            &log.borrow()[4..],
            &[
                ("rediscover", false),
                ("renderer", false),
                ("target", false),
                ("drop target", false),
                ("drop renderer", false),
            ]
        );
    }

    #[test]
    fn source_renderer_baseline_failure_does_not_retry_and_failed_requery_aborts() {
        let result = init_renderer_with_fallback(
            1,
            false,
            |_, managed| -> io::Result<()> {
                assert!(!managed);
                Err(io::Error::other("SDR"))
            },
            || panic!("baseline failure does not retry"),
        );
        assert_eq!(result.unwrap_err().to_string(), "SDR");
        let result = init_renderer_with_fallback(
            1,
            true,
            |_, managed| -> io::Result<()> {
                assert!(managed);
                Err(io::Error::other("managed"))
            },
            || Err(io::Error::other("native requery")),
        );
        assert_eq!(result.unwrap_err().to_string(), "native requery");
    }
}
