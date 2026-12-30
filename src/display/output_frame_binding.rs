// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! DisplayRuntime::bindFrames token and completion routing. The production
//! renderer still supplies the source prepare/render phases.
use crate::{
    backend::drm::{
        drm_output_frames::OutputFrameEvent,
        drm_output_runtime::{DrmOutputRuntime, WeakDrmOutputRuntime},
        frame_plan::{FrameDemand, FramePlan},
    },
    compositor::{fence_watch::SurfaceDispatcher, output::Output, sub_surface::SurfaceHierarchy},
    render::{
        color_description::OutputColorMode,
        output_render_context::OutputRenderContext,
        output_scheduler::Reason,
        presentation::PresentationSubmission,
        renderer::{Renderer, TextureUploader},
    },
    scene::scene::{Scene, SceneDamageHandle, StagedDisplayDamage},
    wayland::server_util::now_in_milliseconds,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::Rc,
};

/// One source DisplayRuntime nextFrameToken, shared by every bound output.
#[derive(Default)]
pub struct FrameTokens(Cell<u64>);
impl FrameTokens {
    fn next(&self) -> u64 {
        let next = self
            .0
            .get()
            .checked_add(1)
            .expect("frame generation exhaustion");
        self.0.set(next);
        next
    }
}

/// Exact source renderContext geometry before the output color path is selected.
pub fn render_context(model: &Output, token: u64) -> OutputRenderContext {
    OutputRenderContext {
        output_id: model.name.clone(),
        logical_viewport: model.logical_bounds(),
        native_target_size: model.pixel_size,
        scale: model.render_scale,
        transform: model.transform as u32,
        frame: token,
        native_content_rect: model.native_content_rect,
        ..OutputRenderContext::default()
    }
}

#[derive(Clone, Copy)]
pub struct OutputRenderColor {
    pub experimental_hdr_enabled: bool,
    pub hdr_active: bool,
    pub peak_luminance: f32,
    pub reference_white: f32,
}
impl OutputRenderColor {
    /// Common geometry and effective output color used both before target
    /// acquisition and by the authoritative source renderer preparation.
    pub(crate) fn context(self, model: &Output, token: u64) -> OutputRenderContext {
        let mut context = render_context(model, token);
        if self.hdr_active {
            context.color_mode = OutputColorMode::HdrPq;
            context.peak_luminance = self.peak_luminance;
            context.reference_white = self.reference_white;
        }
        context
    }
}
impl Default for OutputRenderColor {
    fn default() -> Self {
        Self {
            experimental_hdr_enabled: false,
            hdr_active: false,
            peak_luminance: 1000.,
            reference_white: 203.,
        }
    }
}

struct BoundSceneDamage {
    handle: SceneDamageHandle,
    output_id: String,
    scope: Option<u64>,
}
impl BoundSceneDamage {
    fn reset_if_owned(self) {
        if let Some(scope) = self.scope {
            self.handle.forget_output_if_scope(&self.output_id, scope);
        }
    }
}

struct StagedSceneFrame {
    handle: SceneDamageHandle,
    output_id: String,
    scope: u64,
}
impl StagedSceneFrame {
    fn still_owns_tracker(&self) -> bool {
        self.handle.tracker_scope(&self.output_id) == Some(self.scope)
    }
    fn accept(&self, token: u64) {
        if self.still_owns_tracker() {
            self.handle.accept_frame(&self.output_id, token);
        }
    }
    fn present(&self, token: u64) {
        if self.still_owns_tracker() {
            self.handle.present_frame(&self.output_id, token);
        }
    }
    fn discard(&self, token: u64) {
        if self.still_owns_tracker() {
            self.handle.discard_frame(&self.output_id, token);
        }
    }
}

pub struct OutputFrameBinding {
    compositor: SurfaceDispatcher,
    output: WeakDrmOutputRuntime,
    model: RefCell<Output>,
    allocator: Rc<FrameTokens>,
    tokens: RefCell<BTreeMap<u64, u64>>,
    scene_owner: RefCell<Option<BoundSceneDamage>>,
    scene_frames: RefCell<BTreeMap<u64, StagedSceneFrame>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub output_drawn: Signal<u64>,
    pub output_presented: Signal<(u64, Option<u64>)>,
    pub output_discarded: Signal<u64>,
    pub securely_presented: Signal<String>,
}
impl OutputFrameBinding {
    pub fn new(
        compositor: SurfaceDispatcher,
        runtime: &DrmOutputRuntime,
        model: Output,
        allocator: Rc<FrameTokens>,
        secure_scanout: bool,
    ) -> io::Result<Rc<Self>> {
        runtime.update(|driver| {
            driver.set_presentation_output(Some(model.presentation.clone()));
            // Keep the prepared backend's plane promotion policy. A native
            // Vulkan target may lack shared ownership proof with KMS readers.
            driver.set_secure_scanout(secure_scanout);
        })?;
        let binding = Rc::new(Self {
            compositor: compositor.clone(),
            output: runtime.downgrade(),
            model: RefCell::new(model),
            allocator,
            tokens: RefCell::default(),
            scene_owner: RefCell::default(),
            scene_frames: RefCell::default(),
            subscriptions: RefCell::default(),
            output_drawn: Signal::default(),
            output_presented: Signal::default(),
            output_discarded: Signal::default(),
            securely_presented: Signal::default(),
        });
        let weak = Rc::downgrade(&binding);
        let events = runtime.events().connect(move |event| {
            if let Some(binding) = weak.upgrade() {
                binding.frame_event(event);
            }
        });
        let runtime = runtime.downgrade();
        let repaint = compositor.read(|tree| {
            tree.repaint_needed.connect(move |decoration| {
                if let Some(output) = runtime.upgrade() {
                    // Global source hint, not proof every output needs a
                    // frame. Re-evaluate the local viewport after the
                    // emitting hierarchy transaction has released its borrow.
                    output.schedule_demand_check(
                        if decoration {
                            Reason::Decoration
                        } else {
                            Reason::Surface
                        },
                        false,
                    );
                }
            })
        });
        binding.subscriptions.borrow_mut().extend([events, repaint]);
        Ok(binding)
    }
    pub fn belongs_to(&self, compositor: &SurfaceDispatcher) -> bool {
        self.compositor.same_instance(compositor)
    }
    /// Before renderer preparation there may only be the local scheduler
    /// generation. A prepared retry must retain the actual global token
    /// already allocated to this exact binding.
    pub(crate) fn attempt_frame_token(&self, local_generation: u64) -> u64 {
        self.tokens
            .borrow()
            .get(&local_generation)
            .copied()
            .unwrap_or(local_generation)
    }
    pub fn owns_frame_token(&self, token: u64) -> bool {
        token != 0
            && self
                .tokens
                .borrow()
                .values()
                .any(|current| *current == token)
    }
    pub fn model(&self) -> Output {
        self.model.borrow().clone()
    }
    /// The source binding keeps its generation map when the connector is
    /// retained while its model changes.
    pub fn replace_model(&self, model: Output) -> io::Result<()> {
        let runtime = self.output.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let presentation = model.presentation.clone();
        let previous = self.model.replace(model);
        if let Err(error) =
            runtime.update(|driver| driver.set_presentation_output(Some(presentation)))
        {
            self.model.replace(previous);
            return Err(error);
        }
        if previous.name != self.model.borrow().name {
            if let Some(owner) = self.scene_owner.borrow_mut().take() {
                owner.reset_if_owned();
            }
        }
        Ok(())
    }

    /// This binding's first use of an output/scene pair establishes a fresh
    /// output history. Reusing an unchanged binding keeps its buffer debt.
    fn ensure_scene_owner(&self, scene: &Scene, output_id: &str) -> SceneDamageHandle {
        let handle = scene.damage_handle();
        let mut owner = self.scene_owner.borrow_mut();
        if owner
            .as_ref()
            .is_some_and(|old| old.output_id == output_id && old.handle.same_owner(&handle))
        {
            return handle;
        }
        if let Some(old) = owner.take() {
            old.reset_if_owned();
        }
        handle.forget_output(output_id);
        *owner = Some(BoundSceneDamage {
            handle: handle.clone(),
            output_id: output_id.to_owned(),
            scope: None,
        });
        handle
    }

    fn record_scene_stage(&self, handle: SceneDamageHandle, output_id: &str, token: u64) {
        let Some(scope) = handle.tracker_scope(output_id) else {
            return;
        };
        if let Some(owner) = self.scene_owner.borrow_mut().as_mut() {
            if owner.output_id == output_id && owner.handle.same_owner(&handle) {
                owner.scope = Some(scope);
            }
        }
        self.scene_frames.borrow_mut().insert(
            token,
            StagedSceneFrame {
                handle,
                output_id: output_id.to_owned(),
                scope,
            },
        );
    }

    /// Original begin-frame decision. Content producer and capture demand
    /// are supplied by their source owners independently of surface damage.
    pub fn begin_frame(
        &self,
        scene: &Scene,
        sample_ns: i64,
        content_pending: bool,
        capture_pending: bool,
    ) -> bool {
        !matches!(
            self.plan_frame(scene, sample_ns, content_pending, capture_pending),
            FramePlan::Idle
        )
    }

    /// A non-ticking look-ahead for source repaint hints. Do not establish
    /// or advance output history, dispatch callbacks, emit frame_started,
    /// or consume producer/capture state while deciding whether to wake.
    pub(crate) fn pending_frame_demand(
        &self,
        scene: &Scene,
        producer_pending: impl FnOnce(lawn_toolkit::base::geometry::Rect) -> bool,
        capture_pending: impl FnOnce(&str) -> bool,
    ) -> Option<FrameDemand> {
        let model = self.model.try_borrow().ok()?.clone();
        let viewport = model.logical_bounds();
        let (callbacks, presentation_feedback, required_copy) = self
            .compositor
            .try_read(|tree| {
                let (callbacks, presentation_feedback) = tree.frame_demands(viewport);
                (
                    callbacks,
                    presentation_feedback,
                    tree.has_required_texture_copy_for_view(viewport),
                )
            })
            .ok()?;
        // A deferred hierarchy callback can update the output model. The
        // old query may no longer certify this output idle.
        let current = self.model.try_borrow().ok()?;
        if current.name != model.name
            || current.logical_bounds() != viewport
            || current.pixel_size != model.pixel_size
            || current.render_scale != model.render_scale
            || current.transform != model.transform
            || current.native_content_rect != model.native_content_rect
        {
            return None;
        }
        drop(current);
        let scope = {
            let owner = self.scene_owner.try_borrow().ok()?;
            let owner = owner.as_ref()?;
            if owner.output_id != model.name || !owner.handle.same_owner(&scene.damage_handle()) {
                return None;
            }
            owner.scope?
        };
        Some(FrameDemand {
            scene_damage: scene.try_has_owned_damage(&render_context(&model, 0), scope)?,
            callbacks,
            presentation_feedback,
            required_copy,
            producer: producer_pending(viewport),
            capture: capture_pending(&model.name),
        })
    }

    /// The immutable decision contains separate callback, presentation,
    /// scene, producer and capture demand. It is made before EGL work.
    pub fn plan_frame(
        &self,
        scene: &Scene,
        sample_ns: i64,
        content_pending: bool,
        capture_pending: bool,
    ) -> FramePlan {
        self.plan_frame_with_content(scene, sample_ns, |_| content_pending, |_| capture_pending)
    }

    /// Original DisplayRuntime::beginFrame order: frameStarted can itself
    /// change source content, capture demand or display placement. Query the
    /// actual producer and capture owner only after that clock edge, against
    /// the current applied output. The non-ticking look-ahead remains separate.
    pub(crate) fn plan_frame_with_content(
        &self,
        scene: &Scene,
        sample_ns: i64,
        producer_pending: impl FnOnce(lawn_toolkit::base::geometry::Rect) -> bool,
        capture_pending: impl FnOnce(&str) -> bool,
    ) -> FramePlan {
        self.compositor
            .frame_started()
            .emit(sample_ns as f64 / 1_000_000.);
        let model = self.model.borrow().clone();
        self.ensure_scene_owner(scene, &model.name);
        let viewport = model.logical_bounds();
        let (callbacks, presentation_feedback, required_copy) = self.compositor.read(|tree| {
            let (callbacks, presentation_feedback) = tree.frame_demands(viewport);
            (
                callbacks,
                presentation_feedback,
                tree.has_required_texture_copy_for_view(viewport),
            )
        });
        FrameDemand {
            scene_damage: scene.has_damage(&render_context(&model, 0)),
            callbacks,
            presentation_feedback,
            required_copy,
            producer: producer_pending(viewport),
            capture: capture_pending(&model.name),
        }
        .plan(false)
    }

    /// The existing uploader copies client storage without allocating a
    /// presentation generation or preparing an output render target.
    pub(crate) fn prepare_required_texture_copies(
        &self,
        renderer: &mut dyn TextureUploader,
    ) -> io::Result<()> {
        let viewport = self
            .model
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?
            .logical_bounds();
        self.compositor
            .mutate(|tree| tree.update_required_texture_copies(viewport, renderer))
    }

    pub fn dispatch_callbacks_only(&self) -> io::Result<()> {
        let viewport = self.model.borrow().logical_bounds();
        let now_ms = now_in_milliseconds();
        self.compositor
            .mutate(|tree| tree.complete_frame_callbacks_for_output(viewport, now_ms))
    }

    fn prepare(
        &self,
        local_generation: u64,
        work: impl FnOnce(u64, &Output, &mut SurfaceHierarchy),
    ) -> io::Result<u64> {
        if let Some(token) = self.tokens.borrow().get(&local_generation).copied() {
            return Ok(token);
        }
        let token = self.allocator.next();
        let model = self.model.borrow().clone();
        self.tokens.borrow_mut().insert(local_generation, token);
        if let Err(error) = self.compositor.mutate(|tree| work(token, &model, tree)) {
            self.tokens.borrow_mut().remove(&local_generation);
            if let Some(staged) = self.scene_frames.borrow_mut().remove(&token) {
                staged.discard(token);
            }
            let _ = self.compositor.frame_discarded_all(token);
            return Err(error);
        }
        Ok(token)
    }

    /// Lower-level entry point for a host that has already installed the
    /// output context and uploaded source textures.
    pub fn submit_prepared_frame(&self, local_generation: u64) -> io::Result<u64> {
        self.prepare(local_generation, |token, model, tree| {
            tree.frame_submitted_for_output(model.logical_bounds(), token)
        })
    }
    /// A busy hierarchy cannot certify that renderer preparation is free
    /// of outstanding copied-buffer release debt.
    pub(crate) fn requires_copy_prepare(&self) -> bool {
        self.compositor
            .try_read(SurfaceHierarchy::has_required_texture_copy)
            .unwrap_or(true)
    }

    /// Early direct path has already validated plane geometry and content.
    /// Stage its scene snapshot while the compositor transaction is held,
    /// before any deferred edits/callbacks can publish newer damage.
    pub fn submit_direct_frame(&self, scene: &Scene, local_generation: u64) -> io::Result<u64> {
        let output = self.model.borrow().name.clone();
        self.ensure_scene_owner(scene, &output);
        // A retry after a completed prepare may retain the same global token.
        // Never observe a newer scene on behalf of an earlier validated image.
        if let Some(token) = self.tokens.borrow().get(&local_generation).copied() {
            if self.scene_frames.borrow().contains_key(&token) {
                return Ok(token);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "direct frame already prepared without a staged image",
            ));
        }
        self.prepare(local_generation, |token, model, tree| {
            let context = render_context(model, token);
            let handle = self.ensure_scene_owner(scene, &context.output_id);
            scene.stage_scanout(&context);
            self.record_scene_stage(handle, &context.output_id, token);
            tree.frame_submitted_for_output(model.logical_bounds(), token);
        })
    }

    /// Source prepare callback: configure actual output projection/color,
    /// upload surfaces, then submit the global frame token. The output
    /// driver's retry reuses the prepared scene.
    pub fn prepare_renderer<R: Renderer + TextureUploader>(
        &self,
        local_generation: u64,
        sample_ns: i64,
        scene: &Scene,
        renderer: &mut R,
        color: OutputRenderColor,
    ) -> io::Result<u64> {
        self.prepare_renderer_with_content(
            local_generation,
            sample_ns,
            scene,
            renderer,
            color,
            |_, _| {},
        )
    }

    /// Source Compositor::updateTextures: produce embedded content first;
    /// any surface commits it generates are uploaded in this same frame.
    pub fn prepare_renderer_with_content<R: Renderer + TextureUploader>(
        &self,
        local_generation: u64,
        sample_ns: i64,
        scene: &Scene,
        renderer: &mut R,
        color: OutputRenderColor,
        produce: impl FnOnce(&mut SurfaceHierarchy, &mut R),
    ) -> io::Result<u64> {
        let output = self.model.borrow().name.clone();
        self.ensure_scene_owner(scene, &output);
        // A direct candidate may already have latched the callback token
        // before any renderer work. Its composition fallback must upload
        // resources for that same token rather than allocate a second frame.
        let prepare_content = |token, model: &Output, tree: &mut SurfaceHierarchy, submit: bool| {
            let mut context = color.context(model, token);
            context.has_hdr_content = color.experimental_hdr_enabled
                && scene.has_color_managed_content(context.logical_viewport);
            renderer.set_output_context(context);
            renderer.state_mut().frame_time = sample_ns as f64 / 1_000_000.;
            produce(tree, renderer);
            tree.update_surface_textures(renderer, None);
            if submit {
                tree.frame_submitted_for_output(model.logical_bounds(), token);
            }
        };
        let existing = self.tokens.borrow().get(&local_generation).copied();
        if let Some(token) = existing {
            let model = self.model.borrow().clone();
            self.compositor
                .mutate(|tree| prepare_content(token, &model, tree, false))?;
            Ok(token)
        } else {
            self.prepare(local_generation, |token, model, tree| {
                prepare_content(token, model, tree, true)
            })
        }
    }
    pub fn render_scene(&self, scene: &Scene, renderer: &mut dyn Renderer) {
        let context = renderer.state().output_context().clone();
        if renderer.state().capturing || !self.owns_frame_token(context.frame) {
            scene.render(renderer);
            return;
        }
        let handle = self.ensure_scene_owner(scene, &context.output_id);
        scene.render(renderer);
        self.record_scene_stage(handle, &context.output_id, context.frame);
    }

    pub(crate) fn staged_display_damage(
        &self,
        context: &OutputRenderContext,
    ) -> Option<StagedDisplayDamage> {
        if !self.owns_frame_token(context.frame) {
            return None;
        }
        let frames = self.scene_frames.try_borrow().ok()?;
        let staged = frames.get(&context.frame)?;
        if staged.output_id != context.output_id {
            return None;
        }
        staged
            .handle
            .staged_display_damage(&staged.output_id, staged.scope, context.frame)
    }

    /// Explicit direct-scanout counterpart to render_scene. Called before the
    /// host attempts KMS acceptance, with the same prepared global token.
    pub fn stage_direct_scanout(&self, scene: &Scene, context: &OutputRenderContext) {
        if !self.owns_frame_token(context.frame) {
            return;
        }
        let handle = self.ensure_scene_owner(scene, &context.output_id);
        scene.stage_scanout(context);
        self.record_scene_stage(handle, &context.output_id, context.frame);
    }
    pub fn presentation_submitted(&self, submission: &PresentationSubmission) -> io::Result<()> {
        let viewport = self.model.borrow().logical_bounds();
        self.compositor
            .abandon_unsubmitted_presentation(viewport, submission)
    }

    fn frame_event(&self, event: OutputFrameEvent) {
        match event {
            OutputFrameEvent::ImagePresented {
                frame,
                monotonic_ns,
            } => {
                let token = self.tokens.borrow().get(&frame).copied();
                if let Some(token) = token {
                    self.output_presented.emit((token, monotonic_ns));
                }
            }
            OutputFrameEvent::Drawn { frame } => {
                let token = self.tokens.borrow().get(&frame).copied();
                if let Some(token) = token {
                    if let Some(staged) = self.scene_frames.borrow().get(&token) {
                        staged.accept(token);
                    }
                    let _ = self
                        .compositor
                        .frame_drawn_all(now_in_milliseconds(), token);
                    self.output_drawn.emit(token);
                }
            }
            OutputFrameEvent::Presented { frame, .. } => {
                let token = self.tokens.borrow_mut().remove(&frame);
                if let Some(token) = token {
                    if let Some(staged) = self.scene_frames.borrow_mut().remove(&token) {
                        staged.present(token);
                    }
                }
                if token.is_some()
                    && self
                        .output
                        .upgrade()
                        .is_some_and(|output| output.last_presented_secure())
                {
                    let id = self.model.borrow().display_id.clone();
                    self.securely_presented.emit(id);
                }
            }
            OutputFrameEvent::Discarded { frame } => {
                let token = self.tokens.borrow_mut().remove(&frame);
                if let Some(token) = token {
                    if let Some(staged) = self.scene_frames.borrow_mut().remove(&token) {
                        staged.discard(token);
                    }
                    self.output_discarded.emit(token);
                    // Retirement can be initiated from a borrowed tree.
                    // The token has been removed, so its restoration must
                    // survive that nested dispatch rather than be ignored.
                    self.compositor.discard_frames_when_idle(vec![token]);
                }
            }
            _ => {}
        }
    }
}

impl Drop for OutputFrameBinding {
    fn drop(&mut self) {
        // The source DrmOutput destructor discards its outstanding frames
        // before destroying the output binding. A final Rust runtime drop
        // cannot dispatch the driver's queued events; recover the exact
        // global generations still owned by this binding instead.
        self.subscriptions.get_mut().clear();
        let tokens = std::mem::take(self.tokens.get_mut())
            .into_values()
            .collect::<Vec<_>>();
        for (token, staged) in std::mem::take(self.scene_frames.get_mut()) {
            staged.discard(token);
        }
        if let Some(owner) = self.scene_owner.get_mut().take() {
            owner.reset_if_owned();
        }
        for &token in &tokens {
            self.output_discarded.emit(token);
        }
        self.compositor.discard_frames_when_idle(tokens);
    }
}
