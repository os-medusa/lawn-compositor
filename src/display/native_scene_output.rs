// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmOutput target construction and DisplayRuntime::bindFrames.
//! Device and renderer ownership are supplied by the backend: this does not
//! open another native device or replace the shared scene/renderer.
use crate::{
    backend::drm::{
        drm_cursor::DrmCursor,
        drm_device_api::DrmCursorDevice,
        drm_framebuffer::DrmFramebufferImporter,
        drm_output_discovery::NativeOutputConfig,
        drm_output_frames::DrmOutputFrames,
        drm_output_runtime::DrmOutputRuntime,
        gbm_surface::{DrmGbmSurface, GbmSurfaceOptions},
        output_hdr_capability::NativeHdrCapability,
        page_flip_events::DrmPageFlipSource,
        scanout_controller::ScanoutController,
        scene_output_host::{
            CompositedTarget, GbmCompositedTarget, NativeFrameRenderer, SceneDrawCallbacks,
            SceneDrawSettings, SceneOutputDrawHost,
        },
    },
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputTransform},
    },
    display::{
        display_manager::DisplayManager,
        display_types::{AppliedConfiguration, DisplayRotation},
        output_frame_binding::{FrameTokens, OutputFrameBinding, OutputRenderColor},
    },
    render::{egl_render_target::EglGbmTarget, egl_renderer::EglRenderer, output_scheduler::Time},
    scene::{
        overlay_candidate::{OverlayPlan, propose_overlays_in_viewport},
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Rect, Size, fuzzy_compare},
};
use smithay::reexports::gbm;
use std::{cell::RefCell, io, os::fd::AsFd, rc::Rc};

/// The source's direct/overlay eligibility precedes the existing geometric
/// proposer and KMS validation. In particular physical mirrors still compose.
pub fn propose_output_overlays(
    scene: &Scene,
    model: &Output,
    applied: Option<&AppliedConfiguration>,
    color: OutputRenderColor,
    capture_pending: bool,
    size: Size,
    max_overlays: usize,
) -> OverlayPlan {
    if color.hdr_active
        || (color.experimental_hdr_enabled
            && scene.has_color_managed_content(model.logical_bounds()))
        || applied.is_none_or(|applied| {
            // Select the unique logical display owning this physical head.
            // Other independent desktops do not prevent local promotion;
            // cloned or ambiguous destination assignments still compose.
            let mut matching = applied.logical_displays.iter().filter(|logical| {
                logical
                    .destinations
                    .iter()
                    .any(|physical| physical.value() == model.display_id)
            });
            let Some(logical) = matching.next() else {
                return true;
            };
            if matching.next().is_some()
                || applied.logical_displays.iter().any(|other| {
                    !std::ptr::eq(other, logical) && other.bounds.intersects(logical.bounds)
                })
            {
                return true;
            }
            let [physical] = logical.destinations.as_slice() else {
                return true;
            };
            // A stale output binding must not promote a buffer to a different
            // physical destination while the topology is being republished.
            !physical.is_valid()
                || physical.value() != model.display_id
                || logical.bounds != model.logical_bounds()
                || logical.scale != model.scale
                || logical.rotation != DisplayRotation::Normal
        })
        || size != model.pixel_size
        || model.logical_size() != model.scale.logical_size(size)
        || (!model.native_content_rect.is_empty() && model.native_content_rect != Rect::from(size))
        || capture_pending
        || model.transform != OutputTransform::Normal
        || !fuzzy_compare(model.render_scale, model.scale.value())
    {
        return OverlayPlan::default();
    }
    propose_overlays_in_viewport(
        scene.root(),
        model.logical_bounds(),
        size,
        max_overlays,
        model.scale.value(),
    )
}

/// Source runtime dependencies shared between every output of the same
/// compositor. Each output has its own model, target and frame binding.
pub struct SceneOutputContext<R: NativeFrameRenderer = EglRenderer> {
    pub renderer: Rc<RefCell<R>>,
    pub scene: Rc<Scene>,
    pub manager: Rc<DisplayManager>,
    pub compositor: SurfaceDispatcher,
    pub tokens: Rc<FrameTokens>,
    pub event_loop: Rc<EventLoop>,
}
pub struct SceneOutputBinding {
    pub runtime: DrmOutputRuntime,
    pub binding: Rc<OutputFrameBinding>,
    pub settings: Rc<SceneDrawSettings>,
    /// Native output transport capability, not requested/effective HDR.
    pub native_hdr: Option<NativeHdrCapability>,
}
impl SceneOutputBinding {
    /// Install the source callbacks before the first modeset. The runtime is
    /// returned disabled; enable is controlled by native display transactions.
    pub fn new<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer>(
        driver: DrmOutputFrames,
        target: T,
        context: &SceneOutputContext<R>,
        model: Output,
        settings: Rc<SceneDrawSettings>,
        mut callbacks: SceneDrawCallbacks<R>,
        secure_scanout: bool,
    ) -> io::Result<Self> {
        let slot = Rc::new(RefCell::<Option<Rc<OutputFrameBinding>>>::new(None));
        callbacks.scanout_planner = Some(Rc::new({
            let scene = context.scene.clone();
            let manager = context.manager.clone();
            let slot = slot.clone();
            let capture_pending = callbacks.capture_pending.clone();
            move |size, max_overlays, color| {
                let Some(binding) = slot.borrow().clone() else {
                    return OverlayPlan::default();
                };
                let model = binding.model();
                let applied = manager.applied();
                propose_output_overlays(
                    &scene,
                    &model,
                    applied.as_ref(),
                    color,
                    capture_pending
                        .as_ref()
                        .is_some_and(|pending| pending(&model.name)),
                    size,
                    max_overlays,
                )
            }
        }));
        // Match source cursor tint after prepare and before direct/overlay planning.
        if let Some(cursor) = driver.cursor_handle() {
            let observed = callbacks.cursor_tint.take();
            callbacks.cursor_tint = Some(Rc::new(move |color| {
                cursor.borrow_mut().set_tint(color);
                if let Some(observed) = &observed {
                    observed(color);
                }
            }));
        }
        let host = SceneOutputDrawHost::new(
            context.renderer.clone(),
            target,
            context.scene.clone(),
            slot.clone(),
            settings.clone(),
            callbacks,
        );
        let runtime = DrmOutputRuntime::new(driver, host, context.event_loop.clone());
        let binding = OutputFrameBinding::new(
            context.compositor.clone(),
            &runtime,
            model,
            context.tokens.clone(),
            secure_scanout,
        )?;
        slot.replace(Some(binding.clone()));
        runtime.update(|driver| {
            let scene = context.scene.clone();
            let binding = Rc::downgrade(&binding);
            driver.set_full_repaint_query(Some(Rc::new(move || {
                binding.upgrade().is_some_and(|binding| {
                    scene.requires_full_repaint(binding.model().logical_bounds())
                })
            })));
        })?;
        Ok(Self {
            runtime,
            binding,
            settings,
            native_hdr: None,
        })
    }
}

/// Driver-specific timing from the native backend.
pub struct NativeOutputTiming {
    pub now: Rc<dyn Fn() -> Time>,
    pub monotonic: bool,
    pub flip_times_mark_refresh: bool,
    pub session_active: Rc<dyn Fn() -> bool>,
}

/// Original native output after target initialization, before the shell
/// publishes output models or DisplayRuntime installs its frame callbacks.
/// The owned target/driver must go before the shared renderer.
pub struct PreparedNativeSceneOutput<
    T: CompositedTarget<R> + 'static,
    R: NativeFrameRenderer = EglRenderer,
> {
    driver: DrmOutputFrames,
    target: T,
    pub config: NativeOutputConfig,
    pub native_hdr: NativeHdrCapability,
    renderer: Rc<RefCell<R>>,
}
impl<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer> PreparedNativeSceneOutput<T, R> {
    /// Source also accepts an initialized target and acquire callback for
    /// controlled renderer tests. Native construction uses the GBM target.
    pub fn from_target(
        driver: DrmOutputFrames,
        target: T,
        config: NativeOutputConfig,
        native_hdr: NativeHdrCapability,
        renderer: Rc<RefCell<R>>,
    ) -> Self {
        Self {
            driver,
            target,
            config,
            native_hdr,
            renderer,
        }
    }
    pub fn bind(
        self,
        context: &SceneOutputContext<R>,
        model: Output,
        settings: Rc<SceneDrawSettings>,
        callbacks: SceneDrawCallbacks<R>,
        secure_scanout: bool,
    ) -> io::Result<SceneOutputBinding> {
        if !Rc::ptr_eq(&self.renderer, &context.renderer) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output belongs to another renderer",
            ));
        }
        let mut color = settings.color.get();
        color.peak_luminance = self.native_hdr.peak_luminance;
        settings.color.set(color);
        let mut bound = SceneOutputBinding::new(
            self.driver,
            self.target,
            context,
            model,
            settings,
            callbacks,
            secure_scanout,
        )?;
        bound.native_hdr = Some(self.native_hdr);
        Ok(bound)
    }
}

/// Production construction for the source output's native config. Retain
/// source output metadata while its ScanoutController owns the copied plane
/// and connector configuration, as in the original DrmOutput::init.
#[allow(clippy::too_many_arguments)]
pub fn prepare_native_scene_output<D: AsFd + 'static>(
    config: NativeOutputConfig,
    renderer_gbm: &Rc<gbm::Device<D>>,
    importer: DrmFramebufferImporter,
    cursor_device: Rc<dyn DrmCursorDevice>,
    page_flips: Rc<DrmPageFlipSource>,
    backend_format: u32,
    requested_format: u32,
    options: GbmSurfaceOptions,
    timing: NativeOutputTiming,
    renderer: &Rc<RefCell<EglRenderer>>,
) -> io::Result<PreparedNativeSceneOutput<GbmCompositedTarget<D>>> {
    let gbm = Rc::new(DrmGbmSurface::for_output(
        renderer_gbm,
        &config,
        backend_format,
        requested_format,
        options,
    )?);
    let egl = renderer
        .try_borrow()
        .map_err(|_| io::ErrorKind::WouldBlock)?
        .context()
        .clone();
    let target = Rc::new(RefCell::new(
        EglGbmTarget::create(&egl, gbm).map_err(io::Error::other)?,
    ));
    let native_hdr = NativeHdrCapability::probe(
        &config,
        options.foreign_renderer,
        &mut *renderer
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?,
    );
    let primary = config.primary_plane_id;
    let crtc = config.scanout.crtc_id;
    let controller = ScanoutController::new(importer.clone(), config.scanout.clone());
    if !controller.has_primary_plane() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let now = timing.now;
    let session_active = timing.session_active;
    let mut driver = DrmOutputFrames::new_native(
        controller,
        page_flips,
        config.mode,
        move || now(),
        timing.monotonic,
        timing.flip_times_mark_refresh,
        move || session_active(),
    );
    driver.install_cursor(DrmCursor::create(cursor_device, crtc));
    Ok(PreparedNativeSceneOutput::from_target(
        driver,
        GbmCompositedTarget::new(target, importer, primary),
        config,
        native_hdr,
        renderer.clone(),
    ))
}

/// Convenience path for a single native output when its model is already
/// available. Startup prepares all targets before publishing any models.
#[allow(clippy::too_many_arguments)]
pub fn create_native_scene_output<D: AsFd + 'static>(
    config: NativeOutputConfig,
    model: Output,
    renderer_gbm: &Rc<gbm::Device<D>>,
    importer: DrmFramebufferImporter,
    cursor_device: Rc<dyn DrmCursorDevice>,
    page_flips: Rc<DrmPageFlipSource>,
    backend_format: u32,
    requested_format: u32,
    options: GbmSurfaceOptions,
    timing: NativeOutputTiming,
    context: &SceneOutputContext,
    settings: Rc<SceneDrawSettings>,
    callbacks: SceneDrawCallbacks,
    secure_scanout: bool,
) -> io::Result<SceneOutputBinding> {
    prepare_native_scene_output(
        config,
        renderer_gbm,
        importer,
        cursor_device,
        page_flips,
        backend_format,
        requested_format,
        options,
        timing,
        &context.renderer,
    )?
    .bind(context, model, settings, callbacks, secure_scanout)
}
