//! Source DisplayRuntime::publish, updateLitViews and updateOutputColorModes.
//! Wayland output globals follow the applied native result, retaining each
//! native global through an unpublished/empty recovery baseline.
use super::{
    display_manager::DisplayManager,
    display_types::{AppliedConfiguration, DisplayId, DisplayRotation},
    native_exact_configuration::NativeColorPowerPolicy,
    native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
    native_rotation_transition::{NativeRotationTransition, RotationDependencies},
    vrr_output_selection::VrrOutputSelection,
};
use crate::{
    backend::drm::drm_output_frames::{OutputFrameEvent, RouteProof},
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputTransform, OutputView},
    },
    core::{
        capture_runtime::CaptureRuntime, scene_sync::SceneSync,
        shell_desks_runtime::ShellDesksRuntime,
    },
    cursor::cursor::Cursor,
    input::input_manager::InputManager,
    render::color_description::{
        ColorDescription, ColorPrimaries, ColorTransfer, common_output_encoding,
    },
    scene::{node::NodeRef, scene::Scene, screen_transition_node::ScreenTransitionNode},
    session::session_controller::SessionController,
    wayland::{
        protocols::{
            ProtocolState,
            wl_output::{OutputId, OutputRegistry},
        },
        server::Server,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{
    auto_reset::ScopeGuard,
    event_loop::EventLoop,
    geometry::{Rect, Size},
    signal::Subscription,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io,
    rc::{Rc, Weak},
};

pub struct NativePublisherContext {
    pub outputs: Rc<NativeInitialOutputs>,
    pub manager: Rc<DisplayManager>,
    pub policy: Rc<RefCell<NativeColorPowerPolicy>>,
    pub compositor: SurfaceDispatcher,
    pub scene: Rc<Scene>,
    pub input: Rc<InputManager>,
    pub windows: Rc<WindowManager>,
    pub cursor: Rc<Cursor>,
    pub scene_sync: Rc<SceneSync>,
    pub event_loop: Rc<EventLoop>,
    pub server: Rc<Server<ProtocolState>>,
}
pub struct NativeOutputPublisher {
    this: Weak<Self>,
    outputs: Rc<NativeInitialOutputs>,
    manager: Rc<DisplayManager>,
    policy: Rc<RefCell<NativeColorPowerPolicy>>,
    compositor: SurfaceDispatcher,
    scene: Rc<Scene>,
    input: Rc<InputManager>,
    windows: Rc<WindowManager>,
    cursor: Rc<Cursor>,
    cursor_route_epoch: Cell<u64>,
    cursor_fallback_events: RefCell<Vec<Subscription>>,
    scene_sync: Rc<SceneSync>,
    event_loop: Rc<EventLoop>,
    server: Weak<Server<ProtocolState>>,
    globals: RefCell<Vec<Option<OutputId>>>,
    primary_global: Cell<Option<OutputId>>,
    pending: Cell<bool>,
    refresh_pending: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
    startup_cover: RefCell<Option<NodeRef>>,
    startup_dock: Cell<bool>,
    rotation: RefCell<Option<Rc<NativeRotationTransition>>>,
    vrr_selection: RefCell<VrrOutputSelection>,
    vrr_reported_generation: Cell<Option<u64>>,
}
impl NativeOutputPublisher {
    /// Install after native heads exist; caller publishes the first successful
    /// applied KMS configuration, not uninitialized output targets.
    pub fn new(d: NativePublisherContext) -> Rc<Self> {
        let count = d.outputs.heads().len();
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            outputs: d.outputs,
            manager: d.manager,
            policy: d.policy,
            compositor: d.compositor,
            scene: d.scene,
            input: d.input,
            windows: d.windows,
            cursor: d.cursor,
            cursor_route_epoch: Cell::new(0),
            cursor_fallback_events: RefCell::default(),
            scene_sync: d.scene_sync,
            event_loop: d.event_loop,
            server: Rc::downgrade(&d.server),
            globals: RefCell::new(vec![None; count]),
            primary_global: Cell::new(None),
            pending: Cell::new(false),
            refresh_pending: Cell::new(false),
            last_error: RefCell::default(),
            startup_cover: RefCell::default(),
            startup_dock: Cell::new(false),
            rotation: RefCell::default(),
            vrr_selection: RefCell::default(),
            vrr_reported_generation: Cell::new(None),
        });
        let weak = Rc::downgrade(&this);
        this.manager.set_publisher(Some(Rc::new(move || {
            if let Some(this) = weak.upgrade() {
                this.request_publish();
            }
        })));
        this.bind_cursor_fallback_events();
        this
    }
    fn bind_cursor_fallback_events(&self) {
        let epoch = self.cursor_route_epoch.get().wrapping_add(1);
        self.cursor_route_epoch.set(epoch);
        self.cursor_fallback_events.borrow_mut().clear();
        let subscriptions = self
            .outputs
            .heads()
            .iter()
            .map(|head| {
                let weak = self.this.clone();
                let exact_head = Rc::downgrade(head);
                head.output.runtime.events().connect(move |event| {
                    if event != OutputFrameEvent::CursorFallbackReady {
                        return;
                    }
                    let Some(this) = weak.upgrade() else {
                        return;
                    };
                    let weak = weak.clone();
                    let exact_head = exact_head.clone();
                    // Even after the driver borrow has ended, the synchronous
                    // routing sink may still be on this callback stack. Use the
                    // existing event loop, and revalidate exact head/route epoch
                    // before touching the current software cursor node.
                    this.event_loop.post(move |_| {
                        let (Some(this), Some(head)) = (weak.upgrade(), exact_head.upgrade())
                        else {
                            return;
                        };
                        if this.cursor_route_epoch.get() == epoch
                            && this
                                .outputs
                                .heads()
                                .iter()
                                .any(|current| Rc::ptr_eq(current, &head))
                        {
                            this.cursor.refresh_position();
                        }
                    });
                })
            })
            .collect();
        self.cursor_fallback_events.replace(subscriptions);
    }
    fn update_cursor_targets(&self) {
        self.bind_cursor_fallback_events();
        self.outputs
            .update_cursor_targets(&self.manager, &self.cursor);
    }
    /// The source installs the startup layer before its first real layout.
    /// Until native carry owns an independent old scanout-storage lease, this
    /// is the no-carried-frame path: no screenshot, fake image or animation.
    pub(crate) fn set_startup_cover(&self, cover: NodeRef, dock_starting: bool) -> io::Result<()> {
        if self.startup_cover.borrow().is_some()
            || !cover
                .with(|node| {
                    node.behavior::<ScreenTransitionNode>()
                        .is_some_and(|transition| !transition.is_active())
                })
                .unwrap_or(false)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid native startup cover",
            ));
        }
        {
            let mut policy = self
                .policy
                .try_borrow_mut()
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            policy.startup_cover_showing = true;
            // The existing modeset path intentionally refuses unleased GETFB2
            // storage. Do not request a carry animation it cannot provide.
            policy.keep_carried_frame = false;
        }
        self.startup_cover.replace(Some(cover));
        if dock_starting {
            self.compositor
                .mutate(|tree| self.windows.dock_layout().set_session_starting(tree, true))?;
            self.startup_dock.set(true);
        }
        Ok(())
    }
    /// Called only after the first real layout has withdrawn the pending gate,
    /// from the source frame-start signal outside the surface-tree borrow.
    pub(crate) fn finish_startup_dock(&self) {
        if self.startup_dock.replace(false) {
            let dock = self.windows.dock_layout().clone();
            self.compositor
                .mutate_when_idle(move |tree| dock.set_session_starting(tree, false));
        }
    }
    fn publish_startup_cover(
        &self,
        applied: &AppliedConfiguration,
        heads: &[Rc<NativeBoundHead>],
        desktop: Rect,
    ) -> io::Result<()> {
        let Some(cover) = self.startup_cover.borrow().clone() else {
            return Ok(());
        };
        cover
            .with(|node| node.set_geometry(desktop))
            .ok_or(io::ErrorKind::NotConnected)?;
        if applied.logical_displays.is_empty() {
            // Recovery publishes an empty baseline before a real layout.
            return Ok(());
        }
        if !self
            .policy
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?
            .startup_cover_showing
        {
            return Ok(());
        }
        // The initial horizontal arrangement is provisional: it names
        // logical outputs before any KMS transaction. Consume pending only
        // after every applied destination has an actual configured/dark
        // native route. This also works after a zero-head/hotplug startup.
        for destination in applied
            .logical_displays
            .iter()
            .flat_map(|logical| &logical.destinations)
        {
            let Some(head) = heads
                .iter()
                .find(|head| head.output.binding.model().display_id == destination.value())
            else {
                return Ok(());
            };
            if head.output.runtime.inspect(|driver| driver.route_proof())? == RouteProof::Unknown {
                return Ok(());
            }
        }
        // Source startStartupCover returns inactive when takeCarriedFrame
        // yields nothing. Saved HDR requested during the first configuration
        // remains in suspended_color until the next source frame starts.
        // Runtime inspection services source events; never hold the policy
        // borrow across it, including a deferred begin-frame callback.
        let mut policy = self
            .policy
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        policy.startup_cover_showing = false;
        policy.keep_carried_frame = false;
        Ok(())
    }
    /// Bind the actual source capture/scene owners before first publication.
    pub fn attach_rotation_transition(
        &self,
        capture: &Rc<CaptureRuntime>,
        session: &Rc<SessionController>,
        effects: &ShellDesksRuntime,
        background_ready: Rc<dyn Fn() -> bool>,
    ) -> io::Result<()> {
        if !capture.matches(session, &self.scene, &self.compositor)
            || self.rotation.borrow().is_some()
            || !capture.owns_rotation_layers(effects)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let rotation = NativeRotationTransition::new(RotationDependencies {
            event_loop: &self.event_loop,
            capture,
            compositor: self.compositor.clone(),
            outputs: &self.outputs,
            windows: &self.windows,
            session,
            effects,
            background_ready,
        })?;
        self.rotation.replace(Some(rotation));
        Ok(())
    }
    pub fn globals(&self) -> Vec<Option<OutputId>> {
        self.globals.borrow().clone()
    }
    /// Source reprobe detaches the cursor route before querying native outputs.
    pub fn withdraw_cursor(&self) {
        self.cursor_route_epoch
            .set(self.cursor_route_epoch.get().wrapping_add(1));
        self.cursor_fallback_events.borrow_mut().clear();
        self.cursor.set_sink(None);
        self.outputs.cursor_router.set_targets(vec![]);
    }
    /// Source replaceOutputs: a connector that is still present retains
    /// its native wl_output global, even if enumeration order changes.
    /// No new global is announced until an applied layout is published.
    /// Caller must prepare and retire the old native routes first.
    pub fn replace_outputs(
        &self,
        replacements: Vec<Rc<NativeBoundHead>>,
    ) -> io::Result<Vec<Rc<NativeBoundHead>>> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let registry = server.with_state(|state| state.outputs.clone())?;
        let old = self.outputs.heads();
        let original = self.globals.borrow().clone();
        if old.len() != original.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native output/global lists disagree",
            ));
        }
        let mut kept = vec![None; replacements.len()];
        // Replacing the exact native owner invalidates the old logical
        // mapping before registry/cursor callbacks. The next successful
        // applied publication may grant a fresh independent route.
        for head in old.iter().chain(&replacements) {
            head.output.runtime.set_vrr_mapping_allowed(false);
        }
        self.withdraw_cursor();
        for (index, (head, global)) in old.iter().zip(original).enumerate() {
            let Some(global) = global else { continue };
            let name = head.output.binding.model().name;
            let next = replacements
                .iter()
                .enumerate()
                .find(|(i, head)| kept[*i].is_none() && head.output.binding.model().name == name)
                .map(|(i, _)| i);
            if let Some(next) = next {
                kept[next] = Some(global);
            } else {
                registry.remove(&server.handle(), global)?;
                // If a later removal fails, the original vector still matches
                // the currently advertised global ownership.
                self.globals.borrow_mut()[index] = None;
            }
        }
        for (global, head) in kept.iter().zip(&replacements) {
            if let Some(global) = global {
                registry.set_display_id(*global, &head.output.binding.model().display_id);
            }
        }
        self.primary_global.set(None);
        self.scene_sync
            .set_output_globals(kept.iter().flatten().copied().collect());
        self.globals.replace(kept);
        Ok(self.outputs.replace_heads(replacements))
    }

    pub fn output_global(&self) -> Option<OutputId> {
        self.primary_global.get()
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.last_error.borrow_mut().take()
    }
    fn request_publish(&self) {
        match self.publish() {
            Ok(()) => {
                self.last_error.replace(None);
            }
            Err(error) => {
                let retry = error.kind() == io::ErrorKind::WouldBlock;
                self.last_error.replace(Some(error));
                if retry && !self.pending.replace(true) {
                    let weak = self.this.clone();
                    self.event_loop.post(move |_| {
                        if let Some(this) = weak.upgrade() {
                            this.pending.set(false);
                            this.request_publish();
                        }
                    });
                }
            }
        }
    }
    fn update_lit_and_colors(
        &self,
        server: &Server<ProtocolState>,
        registry: &OutputRegistry,
        applied: Option<&AppliedConfiguration>,
        heads: &[Rc<NativeBoundHead>],
    ) -> io::Result<Vec<Output>> {
        let policy = self
            .policy
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let unlit = applied.as_ref().map_or_else(Vec::new, |applied| {
            applied
                .logical_displays
                .iter()
                .filter(|logical| {
                    logical
                        .destinations
                        .iter()
                        .all(|id| policy.is_powered_off(id))
                })
                .map(|logical| logical.id.value().to_owned())
                .collect()
        });
        drop(policy);
        let mut models: Vec<_> = heads
            .iter()
            .map(|head| head.output.binding.model())
            .collect();
        let colors = heads
            .iter()
            .map(|head| {
                head.output.runtime.inspect(|driver| {
                    if applied.is_some() && driver.hdr_active() {
                        let peak = head
                            .output
                            .native_hdr
                            .as_ref()
                            .map_or(1000., |hdr| hdr.peak_luminance);
                        ColorDescription {
                            primaries: ColorPrimaries::Bt2020,
                            transfer: ColorTransfer::Pq,
                            mastering_max: peak as u32,
                            reference_white: (driver.requested_reference_white() as f32).min(peak)
                                as u32,
                            ..Default::default()
                        }
                    } else {
                        ColorDescription::default()
                    }
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        self.compositor.mutate(|tree| tree.set_unlit_views(unlit))?;
        // Source updateOutputColorModes precedes layout changes. The one
        // cloned logical global reports the encoding common to all heads.
        for index in 0..models.len() {
            let mut color = colors[index];
            if let Some(applied) = &applied {
                if let Some(logical) = applied.logical_displays.iter().find(|logical| {
                    logical.destinations.len() > 1
                        && logical.destinations[0].value() == models[index].display_id
                }) {
                    for id in &logical.destinations {
                        let next = models
                            .iter()
                            .position(|m| m.display_id == id.value())
                            .map_or(ColorDescription::default(), |i| colors[i]);
                        color = common_output_encoding(color, next);
                    }
                }
            }
            if models[index].color_description != color {
                models[index].color_description = color;
                heads[index]
                    .output
                    .binding
                    .replace_model(models[index].clone())?;
                if let Some(global) = self.globals.borrow()[index] {
                    registry.update(&server, global, models[index].clone());
                }
            }
        }
        Ok(models)
    }
    /// Source power/transport changes update effective color and lit views
    /// without re-announcing an unrelated native output global.
    pub fn refresh_power_color(&self) -> io::Result<()> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        if !self.compositor.can_mutate_now() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let registry = server.with_state(|state| state.outputs.clone())?;
        let applied = self.manager.applied();
        self.update_lit_and_colors(&server, &registry, applied.as_ref(), &self.outputs.heads())?;
        self.update_cursor_targets();
        Ok(())
    }
    /// Coalesce a power/color-only publication if the source scene is busy.
    pub fn request_power_color_refresh(&self) {
        match self.refresh_power_color() {
            Ok(()) => {
                self.last_error.replace(None);
            }
            Err(error) => {
                let retry = error.kind() == io::ErrorKind::WouldBlock;
                self.last_error.replace(Some(error));
                if retry && !self.refresh_pending.replace(true) {
                    let weak = self.this.clone();
                    self.event_loop.post(move |_| {
                        if let Some(this) = weak.upgrade() {
                            this.refresh_pending.set(false);
                            this.request_power_color_refresh();
                        }
                    });
                }
            }
        }
    }
    /// Startup selection is resolved against every actual hardware snapshot
    /// and only granted after a successful applied layout publication.
    pub fn set_vrr_selection(&self, selection: VrrOutputSelection) {
        if *self.vrr_selection.borrow() != selection {
            for head in self.outputs.heads() {
                head.output.runtime.set_vrr_requested(false);
                head.output.runtime.set_vrr_mapping_allowed(false);
            }
        }
        self.vrr_selection.replace(selection);
        self.vrr_reported_generation.set(None);
    }
    fn vrr_routes(
        &self,
        applied: Option<&AppliedConfiguration>,
        heads: &[Rc<NativeBoundHead>],
    ) -> Vec<(bool, bool)> {
        let selection = self.vrr_selection.borrow();
        let Some(hardware) = self.manager.hardware().filter(|_| !selection.is_empty()) else {
            return vec![(false, false); heads.len()];
        };
        if self
            .vrr_reported_generation
            .replace(Some(hardware.topology_generation))
            != Some(hardware.topology_generation)
        {
            for key in selection.keys() {
                if !hardware.displays.iter().any(|display| {
                    &display.persistent_key == key
                        && selection.matches(&hardware, &display.session_id)
                }) {
                    crate::core::logging::cf_drm().log(
                        crate::core::logging::LogLevel::Warning,
                        |log| {
                            log.append(&format!("VRR output key unmatched or ambiguous: {key}"));
                        },
                    );
                }
            }
        }
        let applied = applied.filter(|layout| {
            layout.topology_generation == hardware.topology_generation
                && layout.compositor_instance_id == hardware.compositor_instance_id
        });
        let routes: Vec<_> = heads
            .iter()
            .map(|head| head.output.runtime.vrr_route_identity())
            .collect();
        let complete = routes.iter().all(Option::is_some);
        heads
            .iter()
            .enumerate()
            .map(|(index, head)| {
                let id = DisplayId::new(&head.output.binding.model().display_id);
                let requested = selection.matches(&hardware, &id);
                let independent = requested
                    && complete
                    && routes[index].is_some_and(|route| {
                        routes.iter().filter(|other| **other == Some(route)).count() == 1
                    })
                    && applied.is_some_and(|layout| {
                        layout
                            .physical_displays
                            .iter()
                            .any(|p| p.session_id == id && p.current_mode.is_some())
                            && layout
                                .logical_displays
                                .iter()
                                .filter(|l| l.has_destination(&id))
                                .count()
                                == 1
                            && layout.logical_displays.iter().any(|l| {
                                l.destinations.len() == 1 && l.destinations.first() == Some(&id)
                            })
                    });
                (requested, independent)
            })
            .collect()
    }
    pub fn publish(&self) -> io::Result<()> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        if !self.compositor.can_mutate_now() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let (registry, resources) =
            server.with_state(|state| (state.outputs.clone(), state.surface_resources.clone()))?;
        let applied = self.manager.applied();
        self.scene_sync.set_updating_output(true);
        let _publishing = ScopeGuard::new(|| self.scene_sync.set_updating_output(false));
        let heads = self.outputs.heads();
        let vrr_routes = self.vrr_routes(applied.as_ref(), &heads);
        // Withdraw a no-longer-independent head before any geometry/color
        // callback can reenter another head's draw. Grants are deferred
        // until the entire applied native publication succeeds.
        for (head, (requested, independent)) in heads.iter().zip(&vrr_routes) {
            if !*requested {
                head.output.runtime.set_vrr_requested(false);
            }
            if !*independent {
                head.output.runtime.set_vrr_mapping_allowed(false);
            }
        }
        let mut models =
            self.update_lit_and_colors(&server, &registry, applied.as_ref(), &heads)?;
        let rotation = self.rotation.borrow().clone();
        let Some(applied) = applied else {
            if let Some(rotation) = &rotation {
                rotation.clear_layout();
            }
            // Source unpublished is not removed: keep native globals until
            // reprobe replaces them, but the desktop and cursor go dark.
            self.primary_global.set(None);
            self.compositor.mutate(|tree| {
                tree.set_output_views(Vec::new());
                self.input.set_topology(tree, &[], Rect::default());
                self.windows.set_output_bounds(tree, Rect::default());
            })?;
            self.scene.set_size(Size::default());
            self.withdraw_cursor();
            return Ok(());
        };
        let baseline = applied.logical_displays.is_empty();
        if let Some(rotation) = &rotation {
            rotation.capture_outgoing(&applied, &heads);
        }
        let mut views = Vec::new();
        let mut topology = Vec::new();
        let mut seen = BTreeSet::new();
        let mut desktop = Rect::default();
        let mut globals = self.globals.borrow().clone();
        for (index, model) in models.iter_mut().enumerate() {
            let destination = DisplayId::new(&model.display_id);
            if let Some(mode) = applied
                .physical_displays
                .iter()
                .find(|p| p.session_id == destination)
                .and_then(|p| p.current_mode.as_ref())
            {
                model.pixel_size = mode.pixel_size;
                model.refresh_milli_hz = mode.refresh_millihz;
                model.preferred = mode.preferred;
            }
            let logical = applied
                .logical_displays
                .iter()
                .find(|l| l.has_destination(&destination));
            let published = logical.is_some_and(|l| l.destinations.first() == Some(&destination));
            let direct = logical.is_some_and(|l| {
                published
                    && l.primary
                    && applied.logical_displays.len() == 1
                    && l.destinations.len() == 1
            });
            heads[index]
                .output
                .runtime
                .update(|driver| driver.set_direct_scanout(direct))?;
            if !published && !baseline {
                if let Some(global) = globals[index].take() {
                    registry.remove(&server.handle(), global)?;
                    self.globals.borrow_mut()[index] = None;
                }
            }
            if let Some(logical) = logical {
                model.logical_extent = logical.bounds.size();
                model.position = logical.bounds.top_left();
                model.scale = logical.scale;
                model.transform = match logical.rotation {
                    DisplayRotation::Rotate90 => OutputTransform::Rotate90,
                    DisplayRotation::Rotate180 => OutputTransform::Rotate180,
                    DisplayRotation::Rotate270 => OutputTransform::Rotate270,
                    _ => OutputTransform::Normal,
                };
                let mapping = self.manager.mapping_for(&destination).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing native output mapping")
                })?;
                model.render_scale = mapping.render_scale;
                model.native_content_rect = mapping.native_content;
                if seen.insert(logical.id.clone()) {
                    views.push(OutputView {
                        id: logical.id.value().into(),
                        bounds: logical.bounds,
                        scale: logical.scale,
                        // A mirrored logical view names the advertised first
                        // destination, regardless of physical head order.
                        wayland_name: logical.wayland_name.clone(),
                    });
                    topology.push(logical.bounds);
                }
                desktop = desktop.united(logical.bounds);
                if published {
                    let global = *globals[index].get_or_insert_with(|| {
                        registry.create(&server.handle(), model.clone(), &self.event_loop)
                    });
                    self.globals.borrow_mut()[index] = Some(global);
                    registry.update(&server, global, model.clone());
                }
            }
            heads[index].output.binding.replace_model(model.clone())?;
        }
        self.primary_global
            .set(globals.iter().flatten().next().copied());
        self.globals.replace(globals.clone());
        let primary = applied
            .logical_displays
            .iter()
            .find(|l| l.primary)
            .map_or(Rect::default(), |l| l.bounds);
        self.compositor.mutate(|tree| {
            tree.set_output_views(views);
            self.input.set_topology(tree, &topology, primary);
            self.windows.set_output_bounds(tree, desktop);
        })?;
        self.scene.set_size(desktop.size());
        if let Some(rotation) = &rotation {
            rotation.publish_geometry(&applied, &heads, desktop);
        }
        self.publish_startup_cover(&applied, &heads, desktop)?;
        self.update_cursor_targets();
        self.scene_sync
            .set_output_globals(globals.iter().flatten().copied().collect());
        self.scene_sync.set_updating_output(false);
        for global in globals.into_iter().flatten() {
            registry.update_membership(global, &self.compositor, &resources);
        }
        // Re-resolve after callbacks: no stale snapshot may grant a new
        // native owner access, even when numeric CRTC IDs were reused.
        let current = self.manager.applied();
        let current_heads = self.outputs.heads();
        if current.as_ref().is_some_and(|layout| {
            layout.revision == applied.revision
                && layout.topology_generation == applied.topology_generation
        }) && current_heads.len() == heads.len()
            && current_heads
                .iter()
                .zip(&heads)
                .all(|(a, b)| Rc::ptr_eq(a, b))
        {
            let grants = self.vrr_routes(current.as_ref(), &current_heads);
            for (head, (requested, independent)) in current_heads.iter().zip(grants) {
                head.output.runtime.set_vrr_requested(requested);
                head.output.runtime.set_vrr_mapping_allowed(independent);
            }
        }
        Ok(())
    }
}
impl Drop for NativeOutputPublisher {
    fn drop(&mut self) {
        for head in self.outputs.heads() {
            head.output.runtime.set_vrr_mapping_allowed(false);
        }
        self.manager.set_publisher(None);
        self.withdraw_cursor();
        self.scene_sync.set_output_globals(Vec::new());
        if let Some(server) = self.server.upgrade() {
            if let Ok(registry) = server.with_state(|s| s.outputs.clone()) {
                for global in self.globals.get_mut().drain(..).flatten() {
                    let _ = registry.remove(&server.handle(), global);
                }
            }
        }
    }
}
