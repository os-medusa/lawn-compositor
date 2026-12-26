// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell initial native output models/applyScale and
//! DisplayRuntime initialize/bindFrames/updateCursorTargets.
use super::{
    display_identity::DisplayIdentity,
    display_manager::DisplayManager,
    display_runtime::install_initial,
    display_types::{DisplayId, DisplayRotation, HardwareSnapshot},
    native_discovery::{NativeOutputDescription, discover_native, populate_output_model},
    native_scene_output::{PreparedNativeSceneOutput, SceneOutputBinding, SceneOutputContext},
};
use crate::{
    backend::drm::{
        drm_output_discovery::NativeOutputConfig,
        native_backend_device::{NativeBackendDevice, SessionDrmFd},
        native_renderer_outputs::NativeRendererOutputs,
        scene_output_host::{
            CompositedTarget, GbmCompositedTarget, NativeFrameRenderer, SceneDrawCallbacks,
            SceneDrawSettings,
        },
    },
    compositor::{output::Output, output_scale::OutputScale},
    core::session_policies::SecurePresentationRuntime,
    cursor::{
        cursor::Cursor,
        output_cursor_router::{OutputCursorRouter, Target},
    },
    input::input_manager::InputManager,
    render::{color_transform::ColorTransform, cursor_sink::CursorSink, egl_renderer::EglRenderer},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::geometry::{Point, Rect};
use std::{cell::RefCell, io, rc::Rc};

/// Native source configuration plus the identity of its actual scanout
/// device; the renderer may be shared across devices.
#[derive(Clone, Debug)]
pub struct NativeOutputDevice {
    pub key: String,
    pub path: String,
    pub driver: String,
    pub foreign_renderer: bool,
    pub format: u32,
}
impl NativeOutputDevice {
    pub fn from_backend(device: &NativeBackendDevice, foreign_renderer: bool, format: u32) -> Self {
        let path = device.path.to_string_lossy().into_owned();
        Self {
            key: super::native_discovery::device_key(&path),
            path,
            driver: device.driver.clone(),
            foreign_renderer,
            format,
        }
    }
}
pub struct PreparedNativeHead<
    T: CompositedTarget<R> + 'static,
    R: NativeFrameRenderer = EglRenderer,
> {
    pub output: PreparedNativeSceneOutput<T, R>,
    pub device: NativeOutputDevice,
}
impl NativeRendererOutputs {
    /// The primary backend's initialized targets, in source enumeration
    /// order. Foreign devices can append their own prepared heads later.
    pub fn into_primary_heads(
        self,
        device: &NativeBackendDevice,
    ) -> Vec<PreparedNativeHead<GbmCompositedTarget<SessionDrmFd>>> {
        self.into_heads(device, false)
    }
    pub fn into_heads(
        self,
        device: &NativeBackendDevice,
        foreign_renderer: bool,
    ) -> Vec<PreparedNativeHead<GbmCompositedTarget<SessionDrmFd>>> {
        let info = NativeOutputDevice::from_backend(device, foreign_renderer, self.format);
        self.outputs
            .into_iter()
            .map(|output| PreparedNativeHead {
                output,
                device: info.clone(),
            })
            .collect()
    }
}
pub struct NativeBoundHead {
    pub config: RefCell<NativeOutputConfig>,
    pub carried_frame: RefCell<Option<Box<dyn crate::render::texture::Texture>>>,
    pub device: NativeOutputDevice,
    pub output: SceneOutputBinding,
    /// Router holds only weak targets; this is the source output's sink.
    pub cursor_sink: Rc<dyn CursorSink>,
}
pub struct NativeInitialOutputs {
    heads: RefCell<Vec<Rc<NativeBoundHead>>>,
    pub cursor_router: Rc<OutputCursorRouter>,
}
impl SecurePresentationRuntime for NativeInitialOutputs {
    fn set_secure_scanout(&self, secure: bool) {
        for head in self.heads() {
            head.output.runtime.set_secure_scanout(secure);
        }
    }
    fn withdraw_secure_presentation(&self) {
        for head in self.heads() {
            head.output.runtime.withdraw_secure_presentation();
        }
    }
    fn set_vrr_session_allowed(&self, allowed: bool) {
        for head in self.heads() {
            head.output.runtime.set_vrr_session_allowed(allowed);
        }
    }
}
impl NativeInitialOutputs {
    pub fn new(heads: Vec<NativeBoundHead>) -> Self {
        Self {
            heads: RefCell::new(heads.into_iter().map(Rc::new).collect()),
            cursor_router: Rc::new(OutputCursorRouter::default()),
        }
    }
    /// A snapshot owns each head across native callbacks. The source route
    /// list may be replaced only after preparation/retirement; no RefCell
    /// borrow is held across callback dispatch or native modesetting.
    pub fn heads(&self) -> Vec<Rc<NativeBoundHead>> {
        self.heads.borrow().clone()
    }
    pub(crate) fn replace_heads(
        &self,
        heads: Vec<Rc<NativeBoundHead>>,
    ) -> Vec<Rc<NativeBoundHead>> {
        self.heads.replace(heads)
    }

    pub fn models(&self) -> Vec<Output> {
        self.heads()
            .iter()
            .map(|head| head.output.binding.model())
            .collect()
    }
    /// Source uniform-scale, unrotated non-mirrored router selection. Per-head
    /// HDR/plane refusal remains the existing router's software fallback.
    pub fn update_cursor_targets(&self, manager: &DisplayManager, cursor: &Cursor) -> bool {
        let Some(applied) = manager.applied() else {
            return false;
        };
        let mut targets = Vec::new();
        for head in self.heads() {
            let id = DisplayId::new(head.output.binding.model().display_id);
            let Some(logical) = applied
                .logical_displays
                .iter()
                .find(|logical| logical.has_destination(&id))
            else {
                continue;
            };
            let Some(mapping) = manager.mapping_for(&id) else {
                continue;
            };
            targets.push(Target::new(
                logical.bounds,
                Some(&head.cursor_sink),
                mapping.transform(),
            ));
        }
        self.cursor_router.set_targets(targets);
        let primary = manager.primary_display();
        let uniform = primary.as_ref().is_some_and(|primary| {
            applied.logical_displays.iter().all(|logical| {
                logical.scale == primary.scale
                    && logical.rotation == DisplayRotation::Normal
                    && logical.destinations.len() == 1
            })
        });
        let sink: Rc<dyn CursorSink> = self.cursor_router.clone();
        cursor.set_sink(uniform.then_some(&sink));
        if let Some(primary) = primary {
            cursor.set_scale(primary.scale.value());
        }
        cursor.refresh_position();
        uniform
    }
}

/// Original CompositorShell::applyScale's horizontal initial arrangement
/// before the DisplayRuntime applies persisted configurations.
fn models_and_snapshot(
    descriptions: &[NativeOutputDescription<'_>],
    scale: OutputScale,
    instance: &str,
    persistent_keys: &[String],
) -> (Vec<Output>, HardwareSnapshot, Rect) {
    let mut models = Vec::with_capacity(descriptions.len());
    let mut x = 0;
    let mut desktop = Rect::default();
    for description in descriptions {
        let mut model = Output::default();
        populate_output_model(description, &mut model);
        model.scale = scale;
        model.render_scale = scale.value();
        model.native_content_rect = Rect::from(model.pixel_size);
        model.position = Point::new(x, 0);
        let bounds = model.logical_bounds();
        desktop = desktop.united(bounds);
        x += bounds.width();
        models.push(model);
    }
    let mut identity = DisplayIdentity::default();
    identity.remember_persistent_keys(persistent_keys);
    let hardware = discover_native(&mut models, descriptions, instance, 1, &mut identity);
    (models, hardware, desktop)
}
pub struct NativeInitialDependencies<'a, R: NativeFrameRenderer = EglRenderer> {
    pub context: &'a SceneOutputContext<R>,
    pub input: &'a InputManager,
    pub window_manager: &'a WindowManager,
    pub cursor: &'a Cursor,
}
/// Bind all initialized outputs before publication; no output modeset occurs
/// here. The source DisplayRuntime then handles initial display transactions.
#[allow(clippy::too_many_arguments)]
pub fn bind_initial_native_outputs<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer>(
    heads: Vec<PreparedNativeHead<T, R>>,
    dependencies: NativeInitialDependencies<'_, R>,
    instance: &str,
    persistent_keys: &[String],
    experimental_hdr_enabled: bool,
    secure_scanout: bool,
    color_transform: ColorTransform,
    callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<R>,
) -> io::Result<NativeInitialOutputs> {
    let d = dependencies;
    let descriptions = describe_heads(&heads);
    let scale = d.context.compositor.read(|tree| tree.output_scale());
    let (models, hardware, desktop) =
        models_and_snapshot(&descriptions, scale, instance, persistent_keys);
    if !hardware.is_valid() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native display snapshot",
        ));
    }
    drop(descriptions);
    let bound = bind_prepared_heads(
        heads,
        &models,
        d.context,
        experimental_hdr_enabled,
        secure_scanout,
        color_transform,
        callbacks,
    )?;
    d.context
        .renderer
        .try_borrow_mut()
        .map_err(|_| io::ErrorKind::WouldBlock)?
        .state_mut()
        .set_raster_scale(scale.value());
    d.context.scene.set_size(desktop.size());
    d.input.set_device_scale(scale.value());
    d.input
        .set_device_bounds(models.first().cloned().unwrap_or_default().pixel_size);
    d.cursor.set_scale(scale.value());
    let initialized = d.context.compositor.mutate(|tree| {
        d.window_manager
            .set_display_manager(tree, Some(&d.context.manager));
        d.window_manager.set_output_bounds(tree, desktop);
        install_initial(
            &d.context.manager,
            &models,
            hardware,
            instance,
            tree,
            d.input,
        )
    })?;
    if !initialized {
        return Err(io::Error::other("initial native display snapshot rejected"));
    }
    let runtime = NativeInitialOutputs::new(bound);
    runtime.update_cursor_targets(&d.context.manager, d.cursor);
    Ok(runtime)
}

fn describe_heads<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer>(
    heads: &[PreparedNativeHead<T, R>],
) -> Vec<NativeOutputDescription<'_>> {
    heads
        .iter()
        .map(|head| NativeOutputDescription {
            config: &head.output.config,
            device_key: &head.device.key,
            device_path: &head.device.path,
            driver_name: &head.device.driver,
            foreign_renderer: head.device.foreign_renderer,
            supports_hdr: head.output.native_hdr.supported,
            hdr_active: false,
            requested_reference_white: 203,
        })
        .collect()
}

pub(crate) fn bind_prepared_heads<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer>(
    heads: Vec<PreparedNativeHead<T, R>>,
    models: &[Output],
    context: &SceneOutputContext<R>,
    experimental_hdr_enabled: bool,
    secure_scanout: bool,
    color_transform: ColorTransform,
    mut callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<R>,
) -> io::Result<Vec<NativeBoundHead>> {
    let mut bound = Vec::with_capacity(heads.len());
    for (head, model) in heads.into_iter().zip(models) {
        let config = head.output.config.clone();
        let settings = Rc::new(SceneDrawSettings::default());
        let mut color = settings.color.get();
        color.experimental_hdr_enabled = experimental_hdr_enabled;
        settings.color.set(color);
        let output = head.output.bind(
            context,
            model.clone(),
            settings,
            callbacks(model),
            secure_scanout,
        )?;
        // The original passes current color transform before the first modeset.
        output.runtime.set_color_transform(color_transform);
        let cursor_sink: Rc<dyn CursorSink> = Rc::new(output.runtime.clone());
        bound.push(NativeBoundHead {
            config: RefCell::new(config),
            carried_frame: RefCell::new(None),
            device: head.device,
            output,
            cursor_sink,
        });
    }
    Ok(bound)
}

/// Source reprobe discovery and frame binding, without mutating the old
/// DisplayManager/output vector or modesetting. Reuse the initialized
/// renderer, event loop and frame-token owner of the existing session.
pub fn bind_reprobe_native_outputs<T: CompositedTarget<R> + 'static, R: NativeFrameRenderer>(
    heads: Vec<PreparedNativeHead<T, R>>,
    context: &SceneOutputContext<R>,
    identity: &mut DisplayIdentity,
    instance: &str,
    generation: u64,
    experimental_hdr_enabled: bool,
    secure_scanout: bool,
    color_transform: ColorTransform,
    callbacks: impl FnMut(&Output) -> SceneDrawCallbacks<R>,
) -> io::Result<(Vec<Rc<NativeBoundHead>>, HardwareSnapshot)> {
    let descriptions = describe_heads(&heads);
    let mut models = descriptions
        .iter()
        .map(|description| {
            let mut model = Output::default();
            populate_output_model(description, &mut model);
            model
        })
        .collect::<Vec<_>>();
    let hardware = discover_native(&mut models, &descriptions, instance, generation, identity);
    if !hardware.is_valid() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native reprobe snapshot",
        ));
    }
    drop(descriptions);
    let bound = bind_prepared_heads(
        heads,
        &models,
        context,
        experimental_hdr_enabled,
        secure_scanout,
        color_transform,
        callbacks,
    )?;
    Ok((bound.into_iter().map(Rc::new).collect(), hardware))
}
