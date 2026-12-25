// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmOutput::renderAttempt renderer/target part; the existing
//! DrmOutputFrames owner remains responsible for acceptance and KMS commits.
use super::{
    composited_buffer::{CompositedBuffer, CompositedTransferState},
    drm_framebuffer::DrmFramebufferImporter,
    drm_output_frames::{DrawRequest, OutputDrawHost, PreparedFrame},
    scanout_controller::ScanoutController,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    display::output_frame_binding::{OutputFrameBinding, OutputRenderColor},
    render::{
        color_description::OutputColorMode, color_transform::ColorTransform,
        egl_render_target::EglGbmTarget, egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext, presentation::PresentationSubmission,
        renderer::Renderer,
    },
    scene::{
        node::{DamageId, Node, NodeRef},
        overlay_candidate::OverlayPlan,
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    os::fd::AsFd,
    rc::Rc,
};

/// Source acquire-buffer target. Real production target is EGL on the
/// existing GBM surface; an explicit target allows isolated renderer tests.
pub trait CompositedTarget {
    fn supports_hdr_output(&self, _renderer: &mut EglRenderer) -> bool {
        false
    }
    fn capture_transition(
        &mut self,
        _: &mut EglRenderer,
        _: OutputRenderContext,
        _: &mut dyn FnMut(&mut EglRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        None
    }
    fn begin(&mut self, renderer: &mut EglRenderer) -> bool;
    /// Successful native swap is reported independently of BO acquisition.
    fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>);
}
pub struct GbmCompositedTarget<D: AsFd + 'static> {
    target: Rc<RefCell<EglGbmTarget<D>>>,
    importer: DrmFramebufferImporter,
    primary_plane: u32,
    transfer: CompositedTransferState,
}
impl<D: AsFd + 'static> GbmCompositedTarget<D> {
    pub fn transfer_unavailable(&self) -> bool {
        self.transfer.transfer_unavailable()
    }
    pub fn new(
        target: Rc<RefCell<EglGbmTarget<D>>>,
        importer: DrmFramebufferImporter,
        primary_plane: u32,
    ) -> Self {
        Self {
            target,
            importer,
            primary_plane,
            transfer: CompositedTransferState::default(),
        }
    }
}
impl<D: AsFd + 'static> CompositedTarget for GbmCompositedTarget<D> {
    fn supports_hdr_output(&self, renderer: &mut EglRenderer) -> bool {
        renderer.supports_hdr_output(&self.target)
    }
    fn capture_transition(
        &mut self,
        renderer: &mut EglRenderer,
        output: OutputRenderContext,
        paint: &mut dyn FnMut(&mut EglRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        renderer
            .capture_transition_texture(self.target.clone(), output, paint)
            .map(|texture| texture as Box<dyn crate::render::texture::Texture>)
    }
    fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
        renderer.begin_frame(self.target.clone())
    }
    fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
        renderer.end_gbm_frame_with_swap(
            &self.target,
            &self.importer,
            self.primary_plane,
            &mut self.transfer,
        )
    }
}

/// Source callback boundaries, supplied by the initialized DisplayRuntime.
#[derive(Default)]
pub struct SceneDrawCallbacks {
    pub producer_pending: Option<Rc<dyn Fn(Rect) -> bool>>,
    pub produce_content: Option<Rc<dyn Fn(&mut SurfaceHierarchy, &mut EglRenderer)>>,
    pub capture_pending: Option<Rc<dyn Fn(&str) -> bool>>,
    pub scanout_planner: Option<Rc<dyn Fn(Size, usize, OutputRenderColor) -> OverlayPlan>>,
    pub output_rendered: Option<Rc<dyn Fn(&mut EglRenderer)>>,
    pub secure_content_settled: Option<Rc<dyn Fn(f64) -> bool>>,
    pub auth_ui_required: Option<Rc<dyn Fn() -> bool>>,
    pub cursor_tint: Option<Rc<dyn Fn(ColorTransform)>>,
}
#[derive(Default)]
pub struct SceneDrawSettings {
    pub color: Cell<OutputRenderColor>,
}
/// Native runtime is created before DisplayRuntime's frame binding, as in
/// the original setPrepareCallback/setRenderCallback sequence.
pub type FrameBindingSlot = Rc<RefCell<Option<Rc<OutputFrameBinding>>>>;

pub struct SceneOutputDrawHost {
    renderer: Rc<RefCell<EglRenderer>>,
    target: Box<dyn CompositedTarget>,
    scene: Rc<Scene>,
    binding: FrameBindingSlot,
    settings: Rc<SceneDrawSettings>,
    callbacks: SceneDrawCallbacks,
    composited_overlays: Vec<(DamageId, Rect)>,
    promoted: Vec<NodeRef>,
    composited_swapped: bool,
    renderer_began: bool,
    early_scanout_prepared: Option<u64>,
    force_full_after_direct: bool,
}
impl SceneOutputDrawHost {
    pub fn new<T: CompositedTarget + 'static>(
        renderer: Rc<RefCell<EglRenderer>>,
        target: T,
        scene: Rc<Scene>,
        binding: FrameBindingSlot,
        settings: Rc<SceneDrawSettings>,
        callbacks: SceneDrawCallbacks,
    ) -> Self {
        Self {
            renderer,
            target: Box::new(target),
            scene,
            binding,
            settings,
            callbacks,
            composited_overlays: vec![],
            promoted: vec![],
            composited_swapped: false,
            renderer_began: false,
            early_scanout_prepared: None,
            force_full_after_direct: false,
        }
    }
    fn clear_promotions(&mut self) {
        for node in self.promoted.drain(..) {
            node.with(|node| node.set_promoted_to_overlay(false));
        }
    }
}
impl OutputDrawHost for SceneOutputDrawHost {
    fn begin_frame(&mut self, sample_time: i64) -> bool {
        !matches!(
            self.plan_frame(sample_time),
            super::frame_plan::FramePlan::Idle
        )
    }
    fn plan_frame(&mut self, sample_time: i64) -> super::frame_plan::FramePlan {
        let Some(binding) = self.binding.borrow().clone() else {
            return super::frame_plan::FramePlan::Idle;
        };
        let model = binding.model();
        binding.plan_frame(
            &self.scene,
            sample_time,
            self.callbacks
                .producer_pending
                .as_ref()
                .is_some_and(|pending| pending(model.logical_bounds())),
            self.callbacks
                .capture_pending
                .as_ref()
                .is_some_and(|pending| pending(&model.name)),
        )
    }
    fn dispatch_callbacks_only(&mut self, _sample_time: i64) -> bool {
        self.binding
            .borrow()
            .as_ref()
            .is_some_and(|binding| binding.dispatch_callbacks_only().is_ok())
    }
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        self.composited_swapped = false;
        self.renderer_began = false;
        let binding = self.binding.borrow().clone()?;
        let model = binding.model();
        let mut color = self.settings.color.get();
        color.hdr_active = req.hdr_active;
        let sample_ms = req.sample_time as f64 / 1_000_000.;
        let producer_idle = self
            .callbacks
            .producer_pending
            .as_ref()
            .map_or(self.callbacks.produce_content.is_none(), |pending| {
                !pending(model.logical_bounds())
            });
        let capture_idle = self
            .callbacks
            .capture_pending
            .as_ref()
            .map_or(self.callbacks.output_rendered.is_none(), |pending| {
                !pending(&model.name)
            });
        // Plane metadata belongs to the applied surface transaction, not
        // to EGL texture preparation. Try pure scanout before acquiring
        // the renderer or target; TEST_ONLY/commit remain authoritative.
        // When content production/capture is pending, fall back below.
        if !*prepared
            && req.allow_promotion
            && !req.modeset
            && !req.retry
            && !color.hdr_active
            && req.software_tint.is_identity()
            && producer_idle
            && capture_idle
        {
            if let Some(planner) = &self.callbacks.scanout_planner {
                let scene_epoch = Node::mutations();
                let candidate = planner(model.pixel_size, 0, color);
                let planes =
                    controller.validate(&candidate, &req.previous_composited, req.mode_blob);
                if planes
                    .first()
                    .is_some_and(|plane| plane.is_direct_scanout())
                {
                    let mut submission = PresentationSubmission::default();
                    for plane in &planes {
                        submission.add(plane.prepared_presentation().as_ref(), true);
                    }
                    if let Some(cursor) = &self.callbacks.cursor_tint {
                        cursor(ColorTransform::default());
                    }
                    // Validation and the cursor hook must refer to the same
                    // applied scene. Never credit a newer scene to old planes.
                    if Node::mutations() == scene_epoch {
                        binding.submit_direct_frame(&self.scene, req.frame).ok()?;
                        *prepared = true;
                        self.early_scanout_prepared = Some(req.frame);
                        self.composited_overlays.clear();
                        self.force_full_after_direct = true;
                        return Some(PreparedFrame {
                            planes,
                            presentation: submission,
                            composited: None,
                            drawn_at: None,
                            drawn_mark: Default::default(),
                            drawn_fence: Default::default(),
                            secure_content: false, // direct clients cannot certify secure scanout
                        });
                    }
                }
            }
        }
        let needs_renderer_prepare = !*prepared || self.early_scanout_prepared == Some(req.frame);
        let renderer = self.renderer.clone();
        let mut renderer = renderer.try_borrow_mut().ok()?;
        let mode = if color.hdr_active {
            OutputColorMode::HdrPq
        } else {
            OutputColorMode::Sdr
        };
        if needs_renderer_prepare {
            let mut context = OutputRenderContext {
                output_id: model.name.clone(),
                logical_viewport: Rect::from(model.pixel_size),
                native_target_size: model.pixel_size,
                frame: req.frame,
                color_mode: mode,
                ..Default::default()
            };
            if color.hdr_active {
                context.peak_luminance = color.peak_luminance;
                context.reference_white = color.reference_white;
            }
            renderer.set_output_context(context);
        }
        if !self.target.begin(&mut renderer) {
            return None;
        }
        self.renderer_began = true;
        renderer.state_mut().frame_time = sample_ms;
        renderer.state_mut().frame_period = req.period as f64 / 1_000_000.;
        renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
        let result = (|| {
            if needs_renderer_prepare {
                binding
                    .prepare_renderer_with_content(
                        req.frame,
                        req.sample_time,
                        &self.scene,
                        &mut *renderer,
                        color,
                        |tree, renderer| {
                            if let Some(produce) = &self.callbacks.produce_content {
                                produce(tree, renderer);
                            }
                        },
                    )
                    .ok()?;
                *prepared = true;
                self.early_scanout_prepared = None;
            }
            if renderer.state().output_context().color_mode != mode || renderer.frame_failed() {
                return None;
            }
            let tint = req.software_tint;
            let blended = !tint.is_identity();
            if let Some(cursor) = &self.callbacks.cursor_tint {
                cursor(if blended {
                    tint
                } else {
                    ColorTransform::default()
                });
            }
            let mut planes = Vec::new();
            // Recheck after the producer and texture upload; capture demand
            // can appear during preparation. It must never starve behind
            // an output that would otherwise use only hardware planes.
            let capture_idle = self
                .callbacks
                .capture_pending
                .as_ref()
                .map_or(self.callbacks.output_rendered.is_none(), |pending| {
                    !pending(&model.name)
                });
            if req.allow_promotion && !color.hdr_active && !blended && !req.modeset && capture_idle
            {
                if let Some(planner) = &self.callbacks.scanout_planner {
                    let epoch = Node::mutations();
                    let plan = planner(model.pixel_size, controller.max_overlays(), color);
                    planes = controller.validate(&plan, &req.previous_composited, req.mode_blob);
                    if Node::mutations() != epoch {
                        planes.clear();
                    }
                }
            }
            let direct = planes
                .first()
                .is_some_and(|plane| plane.is_direct_scanout());
            for plane in &planes {
                if let Some(node) = &plane.node {
                    node.with(|node| node.set_promoted_to_overlay(true));
                    if let Some(submission) = &mut renderer.state_mut().presentation_submission {
                        submission.add(plane.prepared_presentation().as_ref(), true);
                    }
                    self.promoted.push(node.clone());
                }
            }
            let mut storage = None;
            let mut drawn_mark = Default::default();
            let mut drawn_fence = Default::default();
            if direct {
                binding.stage_direct_scanout(&self.scene, renderer.state().output_context());
                renderer.cancel_frame();
                self.composited_overlays.clear();
                self.force_full_after_direct = true;
            } else {
                let overlays: Vec<_> = planes
                    .iter()
                    .skip(1)
                    .filter_map(|plane| {
                        plane
                            .node
                            .as_ref()
                            .map(|node| (node.damage_id(), plane.display_rect))
                    })
                    .collect();
                let auth_ui_required = self
                    .callbacks
                    .auth_ui_required
                    .as_ref()
                    .is_some_and(|required| required());
                if auth_ui_required
                    || req.force_full_repaint
                    || blended
                    || self.force_full_after_direct
                {
                    renderer.invalidate_frame();
                }
                if req.retry || overlays != self.composited_overlays {
                    let viewport = renderer.state().output_context().logical_viewport;
                    renderer.prepare_damage(
                        &Region::from(if viewport.is_empty() {
                            Rect::from(model.pixel_size)
                        } else {
                            viewport
                        }),
                        &[],
                    );
                }
                binding.render_scene(&self.scene, &mut *renderer);
                if auth_ui_required && !renderer.state().auth_ui_painted {
                    // A complete credential panel must actually have
                    // painted this output, not merely existed in the scene.
                    renderer.fail_frame();
                }
                if let Some(rendered) = &self.callbacks.output_rendered {
                    rendered(&mut renderer);
                }
                if blended {
                    renderer.tint_frame(tint);
                }
                if renderer.marks_drawn() {
                    drawn_mark = renderer.mark_drawn();
                } else {
                    drawn_fence = renderer.create_release_fence();
                }
                let (swapped, acquired) = self.target.finish(&mut renderer);
                self.composited_swapped = swapped;
                if swapped {
                    self.composited_overlays = overlays;
                    self.force_full_after_direct = false;
                }
                let acquired = acquired?;
                let mut primary = acquired.primary;
                if let Some(previous) = planes.first() {
                    primary.plane_id = previous.plane_id;
                }
                primary.display_rect = Rect::from(model.pixel_size);
                if planes.is_empty() {
                    planes.push(primary);
                } else {
                    planes[0] = primary;
                }
                storage = Some(acquired.storage);
            }
            Some(PreparedFrame {
                planes,
                presentation: renderer
                    .state_mut()
                    .presentation_submission
                    .take()
                    .unwrap_or_default(),
                composited: storage,
                drawn_at: None,
                drawn_mark,
                drawn_fence,
                secure_content: self
                    .callbacks
                    .secure_content_settled
                    .as_ref()
                    .is_none_or(|settled| settled(sample_ms)),
            })
        })();
        if result.is_none() && renderer.in_frame() {
            renderer.cancel_frame();
        }
        renderer.state_mut().presentation_submission = None;
        renderer.state_mut().frame_time = -1.;
        renderer.state_mut().frame_period = 0.;
        result
    }
    fn presentation_submitted(&mut self, submission: &PresentationSubmission) {
        if let Some(binding) = self.binding.borrow().clone() {
            let _ = binding.presentation_submitted(submission);
        }
    }
    fn can_replace_composited_target(&self) -> bool {
        true
    }
    fn replace_composited_target(&mut self, target: Box<dyn CompositedTarget>) {
        self.target = target;
        self.composited_overlays.clear();
        self.force_full_after_direct = true;
    }
    fn set_reference_white(&mut self, reference_white: i32) {
        let mut color = self.settings.color.get();
        color.reference_white = reference_white as f32;
        self.settings.color.set(color);
    }
    fn take_composited_swap(&mut self) -> bool {
        std::mem::take(&mut self.composited_swapped)
    }
    fn capture_transition(
        &mut self,
        paint: &mut dyn FnMut(&mut EglRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        let binding = self.binding.borrow().clone()?;
        let model = binding.model();
        let mut output = crate::display::output_frame_binding::render_context(&model, 0);
        let color = self.settings.color.get();
        output.has_hdr_content = color.experimental_hdr_enabled
            && self
                .scene
                .has_color_managed_content(output.logical_viewport);
        if color.hdr_active {
            output.color_mode = OutputColorMode::HdrPq;
            output.peak_luminance = color.peak_luminance;
            output.reference_white = color.reference_white;
        }
        let mut renderer = self.renderer.try_borrow_mut().ok()?;
        self.target.capture_transition(&mut renderer, output, paint)
    }
    fn take_renderer_begin(&mut self) -> bool {
        std::mem::take(&mut self.renderer_began)
    }
    fn finish_attempt(&mut self) {
        self.clear_promotions();
    }
}
impl Drop for SceneOutputDrawHost {
    fn drop(&mut self) {
        self.clear_promotions();
    }
}
