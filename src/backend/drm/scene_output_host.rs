//! Source DrmOutput::renderAttempt renderer/target part; the existing
//! DrmOutputFrames owner remains responsible for acceptance and KMS commits.
use super::{
    composited_buffer::{CompositedBuffer, CompositedTransferState},
    drm_framebuffer::DrmFramebufferImporter,
    drm_output_frames::{DrawRequest, OutputDrawHost, PreparedFrame},
    frame_plan::PresentRoute,
    scanout_controller::ScanoutController,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    display::output_frame_binding::{OutputFrameBinding, OutputRenderColor},
    render::{
        color_description::OutputColorMode,
        color_transform::ColorTransform,
        egl_render_target::EglGbmTarget,
        egl_renderer::EglRenderer,
        gpu_timer::{GpuMark, GpuProfileStart},
        output_render_context::OutputRenderContext,
        presentation::PresentationSubmission,
        renderer::{Renderer, TextureUploader},
        sync_fence::SyncFence,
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
    any::{Any, TypeId},
    cell::{Cell, RefCell},
    os::fd::AsFd,
    rc::Rc,
};

/// The existing output planner needs only the renderer's frame lifecycle
/// in addition to the shared scene and CPU texture upload contracts. Native
/// targets remain responsible for actually acquiring and submitting storage.
/// A backend must reject failed or incomplete work, including secure content.
pub trait NativeFrameRenderer: Renderer + TextureUploader + 'static {
    fn frame_failed(&self) -> bool;
    fn in_frame(&self) -> bool;
    fn cancel_frame(&mut self);
    fn invalidate_frame(&mut self);
    fn tint_frame(&mut self, transform: ColorTransform);
    /// Optional ordinary-root private intermediate reuse. A backend must
    /// still prove its own storage retirement and exact scratch scope.
    fn configure_private_blur_scratch(&mut self, _ordinary: bool, _scene: &Scene) {}
    fn uses_native_readiness() -> bool
    where
        Self: Sized,
    {
        false
    }
    fn take_pending_acquires(&mut self) -> Vec<SyncFence> {
        Vec::new()
    }
    fn fatal_error(&self) -> Option<String> {
        None
    }
    /// Capture a draw-completion observation before a legacy target finishes.
    /// A command-buffer backend can instead return its actual completion from
    /// `CompositedTarget::finish_with_completion` after successful submission.
    fn before_target_finish(&mut self) -> DrawCompletion;
    // Timing belongs to the actual scene composition branch, after the
    // direct plane decision; generic renderers never manufacture a duration.
    fn profile_draw_start(&self, generation: u64) -> GpuProfileStart {
        GpuProfileStart::unsupported(generation)
    }
}

/// Optional feedback for scheduler timing. This is not KMS presentation proof,
/// nor is it a replacement for the primary plane's actual acquire fence.
#[derive(Default)]
pub struct DrawCompletion {
    pub drawn_at: Option<crate::render::output_scheduler::Time>,
    pub drawn_mark: GpuMark,
    pub drawn_fence: SyncFence,
}
impl NativeFrameRenderer for EglRenderer {
    fn frame_failed(&self) -> bool {
        EglRenderer::frame_failed(self)
    }
    fn in_frame(&self) -> bool {
        EglRenderer::in_frame(self)
    }
    fn cancel_frame(&mut self) {
        EglRenderer::cancel_frame(self);
    }
    fn invalidate_frame(&mut self) {
        EglRenderer::invalidate_frame(self);
    }
    fn tint_frame(&mut self, transform: ColorTransform) {
        EglRenderer::tint_frame(self, transform);
    }
    fn profile_draw_start(&self, generation: u64) -> GpuProfileStart {
        EglRenderer::profile_draw_start(self, generation)
    }
    fn before_target_finish(&mut self) -> DrawCompletion {
        if self.marks_drawn() {
            DrawCompletion {
                drawn_mark: self.mark_drawn(),
                ..Default::default()
            }
        } else {
            DrawCompletion {
                drawn_fence: self.create_release_fence(),
                ..Default::default()
            }
        }
    }
}

/// Real GPU/external readiness only, never a presentation token. A pending
/// fence suppresses a retry only when the actual draw could not proceed;
/// successfully submitted frames still use ordinary output scheduling.
#[derive(Default)]
pub struct FrameReadiness {
    pub fences: Vec<SyncFence>,
    pub needs_recheck: bool,
    pub blocked_on_kms: bool,
}

/// One actual target submission result. Buffer storage remains owned by the
/// existing KMS frame ledger; a swapped/submitted target is not necessarily
/// a successful framebuffer acquisition or page flip.
pub struct FrameFinish {
    pub swapped: bool,
    pub buffer: Option<CompositedBuffer>,
    pub completion: DrawCompletion,
}

/// Source acquire-buffer target. Existing EGL/GBM and controlled renderer
/// targets retain their original methods; another native backend supplies a
/// typed target for its own renderer, never an EGL-compatible fake target.
pub trait CompositedTarget<R: NativeFrameRenderer = EglRenderer> {
    fn supports_hdr_output(&self, _renderer: &mut R) -> bool {
        false
    }
    fn capture_transition(
        &mut self,
        _: &mut R,
        _: OutputRenderContext,
        _: &mut dyn FnMut(&mut R),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        None
    }
    /// A native ownership/device failure requiring orderly session shutdown,
    /// distinct from a recoverable no-free-buffer draw attempt.
    fn fatal_error(&self) -> Option<String> {
        None
    }
    fn readiness(&self) -> FrameReadiness {
        FrameReadiness::default()
    }
    fn begin(&mut self, renderer: &mut R) -> bool;
    /// Successful native swap is reported independently of BO acquisition.
    fn finish(&mut self, renderer: &mut R) -> (bool, Option<CompositedBuffer>);
    /// A backend that records commands must override this when its timing
    /// proof can only exist after submission. Its returned primary buffer must
    /// carry the KMS acquire fence (or have proved actual GPU completion).
    fn finish_with_completion(&mut self, renderer: &mut R) -> FrameFinish {
        let completion = renderer.before_target_finish();
        let (swapped, buffer) = self.finish(renderer);
        FrameFinish {
            swapped,
            buffer,
            completion,
        }
    }
    /// Secure scanout must never gain credential/cover presentation credit
    /// from an unproved GPU submission. A native asynchronous backend overrides
    /// this with its exact issuing-frame proof; the established EGL path is
    /// unchanged. Ordinary compositor frames keep asynchronous submission.
    fn finish_secure_with_completion(&mut self, renderer: &mut R) -> FrameFinish {
        self.finish_with_completion(renderer)
    }
}
/// An output configuration transaction may prepare different native renderer
/// targets, but it must never install one on another renderer type. The
/// type-erased envelope retains the real target owner; the exact downcast is
/// checked under the same host lock *before* the grouped KMS transaction.
pub struct PreparedCompositedTarget {
    target: Box<dyn Any>,
    // Keep the actual renderer owner alive; comparing only a Rust type or
    // pointer address after owner destruction cannot prove device identity.
    owner: Option<Box<dyn Any>>,
}
impl PreparedCompositedTarget {
    pub fn typed<R: NativeFrameRenderer>(
        renderer: &Rc<RefCell<R>>,
        target: Box<dyn CompositedTarget<R>>,
    ) -> Self {
        Self {
            target: Box::new(target),
            owner: Some(Box::new(renderer.clone())),
        }
    }
    /// Compatibility for the existing explicit EGL target injection API.
    /// Actual native factory transactions use `typed` with their owner.
    pub fn egl(target: Box<dyn CompositedTarget>) -> Self {
        Self {
            target: Box::new(target),
            owner: None,
        }
    }
    pub fn is_legacy_egl(&self) -> bool {
        self.owner.is_none() && self.target.is::<Box<dyn CompositedTarget<EglRenderer>>>()
    }
    pub fn belongs_to<R: NativeFrameRenderer>(&self, renderer: &Rc<RefCell<R>>) -> bool {
        self.target.is::<Box<dyn CompositedTarget<R>>>()
            && match &self.owner {
                Some(owner) => owner
                    .downcast_ref::<Rc<RefCell<R>>>()
                    .is_some_and(|owner| Rc::ptr_eq(owner, renderer)),
                None => TypeId::of::<R>() == TypeId::of::<EglRenderer>(),
            }
    }
    pub(crate) fn into_typed<R: NativeFrameRenderer>(
        self,
    ) -> Result<Box<dyn CompositedTarget<R>>, Self> {
        let Self { target, owner } = self;
        target
            .downcast::<Box<dyn CompositedTarget<R>>>()
            .map(|target| *target)
            .map_err(|target| Self { target, owner })
    }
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
pub struct SceneDrawCallbacks<R: NativeFrameRenderer = EglRenderer> {
    pub producer_pending: Option<Rc<dyn Fn(Rect) -> bool>>,
    pub produce_content: Option<Rc<dyn Fn(&mut SurfaceHierarchy, &mut R)>>,
    pub capture_pending: Option<Rc<dyn Fn(&str) -> bool>>,
    pub scanout_planner: Option<Rc<dyn Fn(Size, usize, OutputRenderColor) -> OverlayPlan>>,
    pub output_rendered: Option<Rc<dyn Fn(&mut R)>>,
    pub secure_content_settled: Option<Rc<dyn Fn(f64) -> bool>>,
    pub auth_ui_required: Option<Rc<dyn Fn() -> bool>>,
    pub cursor_tint: Option<Rc<dyn Fn(ColorTransform)>>,
}
impl<R: NativeFrameRenderer> Default for SceneDrawCallbacks<R> {
    fn default() -> Self {
        Self {
            producer_pending: None,
            produce_content: None,
            capture_pending: None,
            scanout_planner: None,
            output_rendered: None,
            secure_content_settled: None,
            auth_ui_required: None,
            cursor_tint: None,
        }
    }
}
#[derive(Default)]
pub struct SceneDrawSettings {
    pub color: Cell<OutputRenderColor>,
}
/// Native runtime is created before DisplayRuntime's frame binding, as in
/// the original setPrepareCallback/setRenderCallback sequence.
pub type FrameBindingSlot = Rc<RefCell<Option<Rc<OutputFrameBinding>>>>;

pub struct SceneOutputDrawHost<R: NativeFrameRenderer = EglRenderer> {
    renderer: Rc<RefCell<R>>,
    target: Box<dyn CompositedTarget<R>>,
    scene: Rc<Scene>,
    binding: FrameBindingSlot,
    settings: Rc<SceneDrawSettings>,
    callbacks: SceneDrawCallbacks<R>,
    composited_overlays: Vec<(DamageId, Rect)>,
    promoted: Vec<NodeRef>,
    composited_swapped: bool,
    renderer_began: bool,
    early_scanout_prepared: Option<u64>,
    force_full_after_direct: bool,
    last_attempt_failed: bool,
}
impl<R: NativeFrameRenderer> SceneOutputDrawHost<R> {
    pub fn new<T: CompositedTarget<R> + 'static>(
        renderer: Rc<RefCell<R>>,
        target: T,
        scene: Rc<Scene>,
        binding: FrameBindingSlot,
        settings: Rc<SceneDrawSettings>,
        callbacks: SceneDrawCallbacks<R>,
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
            last_attempt_failed: false,
        }
    }
    fn clear_promotions(&mut self) {
        for node in self.promoted.drain(..) {
            node.with(|node| node.set_promoted_to_overlay(false));
        }
    }
    pub fn begin_frame(&mut self, sample_time: i64) -> bool {
        !matches!(
            self.plan_frame(sample_time),
            super::frame_plan::FramePlan::Idle
        )
    }
    pub fn plan_frame(&mut self, sample_time: i64) -> super::frame_plan::FramePlan {
        let Some(binding) = self.binding.borrow().clone() else {
            return super::frame_plan::FramePlan::Idle;
        };
        binding.plan_frame_with_content(
            &self.scene,
            sample_time,
            |viewport| {
                self.callbacks
                    .producer_pending
                    .as_ref()
                    .is_some_and(|pending| pending(viewport))
            },
            |name| {
                self.callbacks
                    .capture_pending
                    .as_ref()
                    .is_some_and(|pending| pending(name))
            },
        )
    }
    pub fn dispatch_callbacks_only(&mut self, _sample_time: i64) -> bool {
        self.binding
            .borrow()
            .as_ref()
            .is_some_and(|binding| binding.dispatch_callbacks_only().is_ok())
    }
    pub fn render_attempt(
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
                let scene_epoch = Node::control_mutation_epoch();
                let candidate = planner(model.pixel_size, 0, color);
                // Without a primary candidate this attempt already requires
                // the renderer. Avoid constructing a validator fallback for
                // an empty direct-only plan; overlays are considered below
                // after applied content preparation.
                // A hardware primary can coexist with covered but still
                // visible copied client attachments. The source prepare
                // must consume their copy/release claims; later validation
                // can still choose this direct route without a GPU swap.
                let planes = if candidate.has_direct_scanout() && !binding.requires_copy_prepare() {
                    controller.validate(&candidate, &req.previous_composited, req.mode_blob)
                } else {
                    Vec::new()
                };
                if !PresentRoute::from_validated_planes(&planes).requires_composited_primary() {
                    let mut submission = PresentationSubmission::default();
                    for plane in &planes {
                        submission.add(plane.prepared_presentation().as_ref(), true);
                    }
                    if let Some(cursor) = &self.callbacks.cursor_tint {
                        cursor(ColorTransform::default());
                    }
                    // Validation and the cursor hook must refer to the same
                    // applied scene. Never credit a newer scene to old planes.
                    if Node::control_mutation_epoch() == scene_epoch {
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
        // A recording renderer snapshots viewport origin, transform and
        // native content when acquiring its target. Supply the authoritative
        // geometry before begin, not a temporary pixel-local viewport later
        // replaced by prepare_renderer_with_content. Reset it on every
        // retry as well: the same renderer can serve another head.
        let mut context = color.context(&model, binding.attempt_frame_token(req.frame));
        if !needs_renderer_prepare {
            // The original first prepare selects managed scene content
            // after acquiring the target. A prepared retry already has
            // that source state and must restore it with the actual token.
            context.has_hdr_content = color.experimental_hdr_enabled
                && self
                    .scene
                    .has_color_managed_content(context.logical_viewport);
        }
        renderer.set_output_context(context);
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
                    let epoch = Node::control_mutation_epoch();
                    let plan = planner(model.pixel_size, controller.max_overlays(), color);
                    planes = controller.validate(&plan, &req.previous_composited, req.mode_blob);
                    if Node::control_mutation_epoch() != epoch {
                        planes.clear();
                    }
                }
            }
            let route = PresentRoute::from_validated_planes(&planes);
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
            let mut completion = DrawCompletion::default();
            if !route.requires_composited_primary() {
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
                    // Native slot repair must never preserve contents
                    // across secure/capture phases. Leave EGL source
                    // buffer-age policy and repaint ordering unchanged.
                    || (R::uses_native_readiness() && (req.secure_scanout || !capture_idle))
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
                renderer.configure_private_blur_scratch(
                    !req.secure_scanout && !auth_ui_required && capture_idle,
                    &self.scene,
                );
                let generation = req.profile_generation();
                let start = if generation != 0
                    && !req.secure_scanout
                    && !auth_ui_required
                    && capture_idle
                {
                    renderer.profile_draw_start(generation)
                } else {
                    GpuProfileStart::default()
                };
                let damage_scene_epoch = Node::control_mutation_epoch();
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
                let finished = if req.secure_scanout {
                    self.target.finish_secure_with_completion(&mut renderer)
                } else {
                    self.target.finish_with_completion(&mut renderer)
                };
                completion = finished.completion;
                if generation != 0 && req.profile_generation() == generation {
                    completion.drawn_mark.attach_profile_start(start);
                }
                self.composited_swapped = finished.swapped;
                if finished.swapped {
                    self.composited_overlays = overlays;
                    self.force_full_after_direct = false;
                }
                let acquired = finished.buffer?;
                let mut primary = acquired.primary;
                let damage = primary.primary_damage.take();
                // Native swap metadata alone describes EGL's changed pixels,
                // not the previous actually displayed KMS plane. Bind it to
                // an exact scene-ledger token only for ordinary local primary
                // composition. The OutputFrames owner checks its base again.
                if planes.len() <= 1
                    && !req.modeset
                    && !req.retry
                    && !req.secure_scanout
                    && !req.force_full_repaint
                    && !auth_ui_required
                    && capture_idle
                    && producer_idle
                    && !color.hdr_active
                    && !color.experimental_hdr_enabled
                    && model.color_description == Default::default()
                    && tint.is_identity()
                    && Node::control_mutation_epoch() == damage_scene_epoch
                    && let Some(damage) = damage
                {
                    let context = renderer.state().output_context();
                    if let Some(proof) = binding.staged_display_damage(context) {
                        primary.primary_damage = damage.certify(proof, context);
                    }
                }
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
                drawn_at: completion.drawn_at,
                drawn_mark: completion.drawn_mark,
                drawn_fence: completion.drawn_fence,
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
    pub fn presentation_submitted(&mut self, submission: &PresentationSubmission) {
        if let Some(binding) = self.binding.borrow().clone() {
            let _ = binding.presentation_submitted(submission);
        }
    }
    pub fn replace_target(&mut self, target: Box<dyn CompositedTarget<R>>) {
        self.target = target;
        self.composited_overlays.clear();
        self.force_full_after_direct = true;
    }
    pub fn set_reference_white(&mut self, reference_white: i32) {
        let mut color = self.settings.color.get();
        color.reference_white = reference_white as f32;
        self.settings.color.set(color);
    }
    pub fn take_composited_swap(&mut self) -> bool {
        std::mem::take(&mut self.composited_swapped)
    }
    pub fn capture_transition(
        &mut self,
        hdr_active: bool,
        paint: &mut dyn FnMut(&mut R),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        let binding = self.binding.borrow().clone()?;
        let model = binding.model();
        let mut output = crate::display::output_frame_binding::render_context(&model, 0);
        let color = self.settings.color.get();
        output.has_hdr_content = color.experimental_hdr_enabled
            && self
                .scene
                .has_color_managed_content(output.logical_viewport);
        // Source renderContext selects the *current* native HDR transport.
        // The offscreen destination is SDR, but a live HDR output requires
        // the managed resolve even if its current scene has no tagged media.
        if hdr_active {
            output.color_mode = OutputColorMode::HdrPq;
            output.peak_luminance = color.peak_luminance;
            output.reference_white = color.reference_white;
        }
        let mut renderer = self.renderer.try_borrow_mut().ok()?;
        self.target.capture_transition(&mut renderer, output, paint)
    }
    pub fn take_renderer_begin(&mut self) -> bool {
        std::mem::take(&mut self.renderer_began)
    }
    pub fn finish_attempt(&mut self) {
        self.clear_promotions();
    }
}
// The one output planner serves every actual renderer. Legacy EGL callers
// retain their exact typed target API; grouped native transactions use the
// type-checked owner envelope below before committing anything to KMS.
impl<R: NativeFrameRenderer> OutputDrawHost for SceneOutputDrawHost<R> {
    fn begin_frame(&mut self, sample_time: i64) -> bool {
        SceneOutputDrawHost::begin_frame(self, sample_time)
    }
    fn plan_frame(&mut self, sample_time: i64) -> super::frame_plan::FramePlan {
        self.last_attempt_failed = false;
        SceneOutputDrawHost::plan_frame(self, sample_time)
    }
    fn pending_frame_demand(&self) -> Option<super::frame_plan::FrameDemand> {
        let binding = self.binding.try_borrow().ok()?.clone()?;
        binding.pending_frame_demand(
            &self.scene,
            |viewport| {
                self.callbacks
                    .producer_pending
                    .as_ref()
                    .is_some_and(|pending| pending(viewport))
            },
            |name| {
                self.callbacks
                    .capture_pending
                    .as_ref()
                    .is_some_and(|pending| pending(name))
            },
        )
    }
    fn prepare_required_copies(&mut self) -> Option<super::frame_plan::FrameDemand> {
        let binding = self.binding.try_borrow().ok()?.clone()?;
        {
            let mut renderer = self.renderer.try_borrow_mut().ok()?;
            if renderer.in_frame() {
                return None;
            }
            binding
                .prepare_required_texture_copies(&mut *renderer)
                .ok()?;
        }
        // Actual upload/release callbacks may publish newer scene,
        // feedback, producer or capture demand. Do not tick the frame
        // clock again, or decide the remaining work using stale flags.
        self.pending_frame_demand()
    }
    fn dispatch_callbacks_only(&mut self, sample_time: i64) -> bool {
        SceneOutputDrawHost::dispatch_callbacks_only(self, sample_time)
    }
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        let result = SceneOutputDrawHost::render_attempt(self, req, prepared, controller);
        self.last_attempt_failed = result.is_none();
        result
    }
    fn presentation_submitted(&mut self, submission: &PresentationSubmission) {
        SceneOutputDrawHost::presentation_submitted(self, submission);
    }
    fn can_replace_composited_target(&self) -> bool {
        TypeId::of::<R>() == TypeId::of::<EglRenderer>()
    }
    fn replace_composited_target(&mut self, target: Box<dyn CompositedTarget>) {
        self.replace_prepared_target(PreparedCompositedTarget::egl(target));
    }
    fn can_replace_prepared_target(&self, target: &PreparedCompositedTarget) -> bool {
        target.belongs_to(&self.renderer)
    }
    fn replace_prepared_target(&mut self, target: PreparedCompositedTarget) {
        // The caller validated the exact type while holding this same host
        // lock, before KMS. No cross-device/renderer target cast or fallback.
        self.replace_target(
            target.into_typed::<R>().unwrap_or_else(|_| {
                unreachable!("prevalidated native renderer target changed type")
            }),
        );
    }
    fn fatal_error(&self) -> Option<String> {
        self.target.fatal_error().or_else(|| {
            self.renderer
                .try_borrow()
                .ok()
                .and_then(|renderer| renderer.fatal_error())
        })
    }
    fn take_readiness(&mut self) -> FrameReadiness {
        let mut readiness = self.target.readiness();
        if let Ok(mut renderer) = self.renderer.try_borrow_mut() {
            readiness.fences.extend(renderer.take_pending_acquires());
        }
        readiness
    }
    fn requires_native_readiness(&self) -> bool {
        R::uses_native_readiness()
    }
    fn retry_waiting(&self) -> bool {
        self.requires_native_readiness() && self.last_attempt_failed
    }
    fn set_reference_white(&mut self, reference_white: i32) {
        SceneOutputDrawHost::set_reference_white(self, reference_white);
    }
    fn take_composited_swap(&mut self) -> bool {
        SceneOutputDrawHost::take_composited_swap(self)
    }
    fn capture_transition(
        &mut self,
        hdr_active: bool,
        paint: &mut dyn FnMut(&mut dyn NativeFrameRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        SceneOutputDrawHost::capture_transition(self, hdr_active, &mut |renderer| paint(renderer))
    }
    fn take_renderer_begin(&mut self) -> bool {
        SceneOutputDrawHost::take_renderer_begin(self)
    }
    fn finish_attempt(&mut self) {
        SceneOutputDrawHost::finish_attempt(self);
    }
}
impl<R: NativeFrameRenderer> Drop for SceneOutputDrawHost<R> {
    fn drop(&mut self) {
        self.clear_promotions();
    }
}
