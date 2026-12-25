// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! The source CompositorShell::initHeadless / initial applyScale slice.
//! The complete shell owner and remaining startup steps are not yet ported.
use crate::{
    backend::headless::headless_backend::HeadlessBackend,
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::{idle_inhibition_policy::IdleInhibitionPolicy, scene_sync::SceneSync},
    cursor::cursor::Cursor,
    display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
    input::input_manager::InputManager,
    scene::scene::Scene,
    session::{secure_container::SecureOutput, session_controller::SessionController},
    wayland::{
        input_method_globals::InputMethodGlobals,
        protocols::{ProtocolState, wl_output::OutputId},
        server::Server,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, Rect},
    signal::Subscription,
};
use std::{io, rc::Rc};

/// Owns the backend, advertised output identities, and session notification
/// subscription that the source stores in CompositorShell.
pub struct HeadlessInitialization {
    pub backend: Rc<HeadlessBackend>,
    pub outputs: Vec<Output>,
    pub output_globals: Vec<OutputId>,
    pub scene_sync: Rc<SceneSync>,
    _idle_policy: Rc<IdleInhibitionPolicy>,
    _session_frame: Subscription,
    _scene_repaint: Subscription,
}

pub struct HeadlessDependencies<'a> {
    pub event_loop: &'a Rc<EventLoop>,
    pub scene: &'a Scene,
    pub compositor: &'a SurfaceDispatcher,
    pub window_manager: &'a WindowManager,
    pub input_manager: &'a InputManager,
    pub cursor: &'a Cursor,
    pub session: &'a Rc<SessionController>,
    pub server: &'a Rc<Server<ProtocolState>>,
    pub display_manager: &'a Rc<DisplayManager>,
    pub input_method: Option<&'a Rc<InputMethodGlobals>>,
}

/// The no-DRM startup size is installed before the output models, as in
/// CompositorShell::init. The primary model and registry remain distinct
/// from physical DRM configuration.
pub fn init_headless(
    dependencies: HeadlessDependencies<'_>,
    output_count: i32,
    instance: &str,
    persistent_keys: &[String],
) -> io::Result<HeadlessInitialization> {
    let d = dependencies;
    // Original CompositorShell installs the idle policy after global
    // registration and before any secure presentation transition.
    let idle_policy = IdleInhibitionPolicy::new(d.session);
    let inhibition = d.server.with_state(|s| s.idle_inhibition())?;
    idle_policy.set_inhibition(inhibition.as_ref());
    let initial = HeadlessBackend::output_size();
    d.compositor.mutate(|tree| {
        d.window_manager
            .set_display_manager(tree, Some(d.display_manager));
        d.window_manager
            .set_output_bounds(tree, Rect::from(initial));
        d.scene.set_size(initial);
        d.session.set_outputs_in_tree(
            tree,
            vec![SecureOutput {
                name: "headless".into(),
                bounds: Rect::from(initial),
                ..SecureOutput::default()
            }],
        );
    })?;
    let backend = HeadlessBackend::new(d.compositor.clone(), d.event_loop, output_count);
    let session = Rc::downgrade(d.session);
    let compositor = d.compositor.clone();
    let subscription = backend.about_to_present.connect(move |_| {
        if let Some(session) = session.upgrade() {
            compositor.mutate_when_idle(move |tree| session.notify_frame_presented_in_tree(tree));
        }
    });
    let mut primary = Output::default();
    let additional = backend.create_outputs(&mut primary);
    let mut outputs = vec![primary];
    outputs.extend(additional);
    let scene_sync = SceneSync::new(d.compositor.clone(), d.server, d.event_loop);
    scene_sync.set_input_method(d.input_method);
    let weak_sync = Rc::downgrade(&scene_sync);
    let scene_repaint = d.compositor.read(|tree| {
        tree.repaint_needed.connect(move |_| {
            if let Some(sync) = weak_sync.upgrade() {
                sync.schedule();
            }
        })
    });
    let weak = Rc::downgrade(&backend);
    let weak_sync = Rc::downgrade(&scene_sync);
    d.scene.root().set_change_callback(Some(Rc::new(move || {
        if let Some(sync) = weak_sync.upgrade() {
            sync.schedule();
        }
        if let Some(backend) = weak.upgrade() {
            backend.request_frame();
        }
    })));
    backend.start_clock();

    let (registry, resources) = d
        .server
        .with_state(|s| (s.outputs.clone(), s.surface_resources.clone()))?;
    let output_globals = outputs
        .iter()
        .map(|model| registry.create(&d.server.handle(), model.clone(), d.event_loop))
        .collect::<Vec<_>>();
    scene_sync.set_output_globals(output_globals.clone());
    scene_sync.set_updating_output(true);
    let scale = d.compositor.read(|tree| tree.output_scale());
    let mut desktop = Rect::default();
    let mut x = 0;
    for model in &mut outputs {
        model.scale = scale;
        model.render_scale = scale.value();
        model.native_content_rect = Rect::from(model.pixel_size);
        model.position = Point::new(x, 0);
        let bounds = model.logical_bounds();
        desktop = desktop.united(bounds);
        x += bounds.width();
    }
    d.scene.set_size(desktop.size());
    d.compositor
        .mutate(|tree| d.window_manager.set_output_bounds(tree, desktop))?;
    d.input_manager.set_device_scale(scale.value());
    d.input_manager.set_device_bounds(outputs[0].pixel_size);
    d.cursor.set_scale(scale.value());
    for (id, model) in output_globals.iter().zip(&outputs) {
        registry.update(d.server, *id, model.clone());
    }
    d.compositor.mutate(|tree| {
        initialize_virtual(
            d.display_manager,
            &mut outputs,
            instance,
            persistent_keys,
            tree,
            d.input_manager,
        )
    })?;
    // The source global holds the output model by pointer. The Rust registry
    // owns its metric snapshot, so keep its permanent display identity in sync
    // after discovery, before the server starts dispatching clients.
    scene_sync.set_updating_output(false);
    for (id, model) in output_globals.iter().zip(&outputs) {
        registry.set_display_id(*id, &model.display_id);
        registry.update_membership(*id, d.compositor, &resources);
    }
    Ok(HeadlessInitialization {
        backend,
        outputs,
        output_globals,
        scene_sync,
        _idle_policy: idle_policy,
        _session_frame: subscription,
        _scene_repaint: scene_repaint,
    })
}
