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
    display::output_frame_binding::{OutputFrameBinding, OutputRenderColor},
    render::{
        color_description::OutputColorMode, color_transform::ColorTransform,
        egl_render_target::EglGbmTarget, egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext, presentation::PresentationSubmission,
        renderer::Renderer,
    },
    scene::{
        node::{DamageId, NodeRef},
        overlay_candidate::OverlayPlan,
        scene::Scene,
        surface_node::SurfaceNode,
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
    fn begin(&mut self, renderer: &mut EglRenderer) -> bool;
    fn finish(&mut self, renderer: &mut EglRenderer) -> Option<CompositedBuffer>;
}
pub struct GbmCompositedTarget<D: AsFd + 'static> {
    target: Rc<RefCell<EglGbmTarget<D>>>,
    importer: DrmFramebufferImporter,
    primary_plane: u32,
    transfer: CompositedTransferState,
}
impl<D: AsFd + 'static> GbmCompositedTarget<D> {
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
    fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
        renderer.begin_frame(self.target.clone())
    }
    fn finish(&mut self, renderer: &mut EglRenderer) -> Option<CompositedBuffer> {
        renderer.end_gbm_frame(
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
    pub capture_pending: Option<Rc<dyn Fn(&str) -> bool>>,
    pub scanout_planner: Option<Rc<dyn Fn(Size, usize) -> OverlayPlan>>,
    pub output_rendered: Option<Rc<dyn Fn(&mut EglRenderer)>>,
    pub secure_content_settled: Option<Rc<dyn Fn(f64) -> bool>>,
    pub cursor_tint: Option<Rc<dyn Fn(ColorTransform)>>,
}
#[derive(Default)]
pub struct SceneDrawSettings {
    pub color: Cell<OutputRenderColor>,
    /// The source only blends this tint when native KMS color cannot apply it.
    pub software_tint: Cell<ColorTransform>,
}
/// Native runtime is created before DisplayRuntime's frame binding, as in
/// the original setPrepareCallback/setRenderCallback sequence.
pub type FrameBindingSlot = Rc<RefCell<Option<Rc<OutputFrameBinding>>>>;

pub struct SceneOutputDrawHost<T: CompositedTarget> {
    renderer: Rc<RefCell<EglRenderer>>,
    target: T,
    scene: Rc<Scene>,
    binding: FrameBindingSlot,
    settings: Rc<SceneDrawSettings>,
    callbacks: SceneDrawCallbacks,
    composited_overlays: Vec<(DamageId, Rect)>,
    promoted: Vec<NodeRef>,
    blended: bool,
    untinted_repaints: u32,
}
impl<T: CompositedTarget> SceneOutputDrawHost<T> {
    pub fn new(
        renderer: Rc<RefCell<EglRenderer>>,
        target: T,
        scene: Rc<Scene>,
        binding: FrameBindingSlot,
        settings: Rc<SceneDrawSettings>,
        callbacks: SceneDrawCallbacks,
    ) -> Self {
        Self {
            renderer,
            target,
            scene,
            binding,
            settings,
            callbacks,
            composited_overlays: vec![],
            promoted: vec![],
            blended: false,
            untinted_repaints: 0,
        }
    }
    fn clear_promotions(&mut self) {
        for node in self.promoted.drain(..) {
            node.with(|node| node.set_promoted_to_overlay(false));
        }
    }
}
impl<T: CompositedTarget> OutputDrawHost for SceneOutputDrawHost<T> {
    fn begin_frame(&mut self, sample_time: i64) -> bool {
        let Some(binding) = self.binding.borrow().clone() else {
            return false;
        };
        let model = binding.model();
        binding.begin_frame(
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
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        let binding = self.binding.borrow().clone()?;
        let model = binding.model();
        let renderer = self.renderer.clone();
        let mut renderer = renderer.try_borrow_mut().ok()?;
        let color = self.settings.color.get();
        let mode = if color.hdr_active {
            OutputColorMode::HdrPq
        } else {
            OutputColorMode::Sdr
        };
        if !*prepared {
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
        let sample_ms = req.sample_time as f64 / 1_000_000.;
        renderer.state_mut().frame_time = sample_ms;
        renderer.state_mut().frame_period = req.period as f64 / 1_000_000.;
        renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
        let result = (|| {
            if !*prepared {
                binding
                    .prepare_renderer(
                        req.frame,
                        req.sample_time,
                        &self.scene,
                        &mut *renderer,
                        color,
                    )
                    .ok()?;
                *prepared = true;
            }
            if renderer.state().output_context().color_mode != mode || renderer.frame_failed() {
                return None;
            }
            let tint = self.settings.software_tint.get();
            let blended = !tint.is_identity() && !color.hdr_active;
            if self.blended && !blended {
                self.untinted_repaints = 4; // source swap buffers
            }
            self.blended = blended;
            if let Some(cursor) = &self.callbacks.cursor_tint {
                cursor(if blended {
                    tint
                } else {
                    ColorTransform::default()
                });
            }
            let mut planes = Vec::new();
            if req.allow_promotion && !color.hdr_active && !blended && !req.modeset {
                if let Some(planner) = &self.callbacks.scanout_planner {
                    let plan = planner(model.pixel_size, controller.max_overlays());
                    planes = controller.validate(&plan, &req.previous_composited, req.mode_blob);
                }
            }
            let direct = planes
                .first()
                .is_some_and(|plane| plane.is_direct_scanout());
            for plane in &planes {
                if let Some(node) = &plane.node {
                    node.with(|node| {
                        node.set_promoted_to_overlay(true);
                        let content = node
                            .behavior::<SurfaceNode>()
                            .and_then(|surface| surface.presentation_content());
                        if let Some(submission) = &mut renderer.state_mut().presentation_submission
                        {
                            submission.add(content.as_ref(), true);
                        }
                    });
                    self.promoted.push(node.clone());
                }
            }
            let mut storage = None;
            let mut drawn_mark = Default::default();
            let mut drawn_fence = Default::default();
            if direct {
                renderer.cancel_frame();
                self.composited_overlays.clear();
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
                if req.force_full_repaint || blended || self.untinted_repaints > 0 {
                    renderer.invalidate_frame();
                }
                binding.render_scene(&self.scene, &mut *renderer);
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
                let acquired = self.target.finish(&mut renderer)?;
                self.composited_overlays = overlays;
                if blended {
                    self.untinted_repaints = 0;
                } else {
                    self.untinted_repaints = self.untinted_repaints.saturating_sub(1);
                }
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
    fn finish_attempt(&mut self) {
        self.clear_promotions();
    }
}
impl<T: CompositedTarget> Drop for SceneOutputDrawHost<T> {
    fn drop(&mut self) {
        self.clear_promotions();
    }
}
