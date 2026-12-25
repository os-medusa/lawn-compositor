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
    scene::scene::Scene,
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

pub struct OutputFrameBinding {
    compositor: SurfaceDispatcher,
    output: WeakDrmOutputRuntime,
    model: RefCell<Output>,
    allocator: Rc<FrameTokens>,
    tokens: RefCell<BTreeMap<u64, u64>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub output_drawn: Signal<(u64, u64)>,
    pub output_presented: Signal<(u64, u64)>,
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
            driver.set_direct_scanout(true);
            driver.set_secure_scanout(secure_scanout);
        })?;
        let binding = Rc::new(Self {
            compositor: compositor.clone(),
            output: runtime.downgrade(),
            model: RefCell::new(model),
            allocator,
            tokens: RefCell::default(),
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
                    output.schedule_frame(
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
        Ok(())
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

    /// The immutable decision contains separate callback, presentation,
    /// scene, producer and capture demand. It is made before EGL work.
    pub fn plan_frame(
        &self,
        scene: &Scene,
        sample_ns: i64,
        content_pending: bool,
        capture_pending: bool,
    ) -> FramePlan {
        self.compositor
            .frame_started()
            .emit(sample_ns as f64 / 1_000_000.);
        let model = self.model.borrow().clone();
        let (callbacks, presentation_feedback) = self
            .compositor
            .read(|tree| tree.frame_demands(model.logical_bounds()));
        FrameDemand {
            scene_damage: scene.has_damage(&render_context(&model, 0)),
            callbacks,
            presentation_feedback,
            producer: content_pending,
            capture: capture_pending,
        }
        .plan(false)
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
        self.prepare(local_generation, |token, model, tree| {
            let mut context = render_context(model, token);
            context.has_hdr_content = color.experimental_hdr_enabled
                && scene.has_color_managed_content(context.logical_viewport);
            if color.hdr_active {
                context.color_mode = OutputColorMode::HdrPq;
                context.peak_luminance = color.peak_luminance;
                context.reference_white = color.reference_white;
            }
            renderer.set_output_context(context);
            renderer.state_mut().frame_time = sample_ns as f64 / 1_000_000.;
            produce(tree, renderer);
            tree.update_surface_textures(renderer, None);
            tree.frame_submitted_for_output(model.logical_bounds(), token);
        })
    }
    pub fn render_scene(&self, scene: &Scene, renderer: &mut dyn Renderer) {
        scene.render(renderer);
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
            OutputFrameEvent::Drawn { frame, aimed_ns } => {
                let token = self.tokens.borrow().get(&frame).copied();
                if let Some(token) = token {
                    let _ = self
                        .compositor
                        .frame_drawn_all(now_in_milliseconds(), token);
                    self.output_drawn.emit((token, aimed_ns));
                }
            }
            OutputFrameEvent::Presented { frame, .. } => {
                let token = self.tokens.borrow_mut().remove(&frame);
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
                    self.output_discarded.emit(token);
                    let _ = self.compositor.frame_discarded_all(token);
                }
            }
            _ => {}
        }
    }
}
