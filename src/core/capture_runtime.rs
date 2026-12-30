// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ProtocolGlobals::registerCapture and CompositorShell::initWayland
// outputRendered/Drawn/Presented/Discarded, captureCursorBounds and session
// teardown. Explicit opt-in owner; register_core_globals/default startup
// deliberately do not call this until the complete native shell can use it.
use crate::{
    backend::{
        drm::scene_output_host::{NativeFrameRenderer, SceneDrawCallbacks},
        session::session::Session as NativeSeat,
    },
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        visibility::VisibilityUse,
    },
    core::{shell_desks_runtime::ShellDesksRuntime, shell_layers::ShellLayers},
    cursor::cursor::Cursor,
    display::{
        display_manager::DisplayManager,
        native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
        output_frame_binding::OutputFrameBinding,
    },
    input::{
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
    },
    render::{capture_renderer::CaptureRenderer, egl_renderer::EglRenderer, renderer::Renderer},
    scene::{
        node::{Content, NodeRef, NodeView},
        scene::Scene,
        screen_transition_node::{Output as TransitionOutput, Outputs as TransitionOutputs},
        surface_node::SurfaceNode,
    },
    session::{session_controller::SessionController, session_teardown::SessionTeardown},
    wayland::{
        privileged_client::{PrivilegeGate, ShellComponent},
        protocols::{
            ProtocolState,
            foreign_toplevel_list::{
                ForeignToplevelList, ShadowBounds, create_foreign_toplevel_list_with_tasks,
            },
            image_capture::{Composited, ImageCaptureManager, Painters},
        },
        restricted_globals::RestrictedGlobals,
        security_delegate::ClientAuthorizer,
        server::Server,
    },
    wm::{
        desks::desk_animation::TreeScreenshotter, shadow_controller::ShadowController,
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
    sync::Arc,
};
type Visibility = Rc<dyn Fn(&NodeRef, VisibilityUse) -> bool>;
type SignalCallback = Rc<dyn Fn()>;
pub struct CaptureDependencies<'a> {
    pub server: &'a Rc<Server<ProtocolState>>,
    pub restricted: &'a RestrictedGlobals,
    pub event_loop: &'a Rc<EventLoop>,
    pub compositor: SurfaceDispatcher,
    pub scene: Rc<Scene>,
    pub layers: &'a ShellLayers,
    pub session: Rc<SessionController>,
    pub teardown: Rc<SessionTeardown>,
    pub seat: Rc<Seat>,
    pub windows: Rc<WindowManager>,
    pub cursor: Option<Rc<Cursor>>,
    pub control_grants: Option<ClientAuthorizer>,
    pub shadow_bounds: Option<ShadowBounds>,
    // Active overview/desk-switch/window-move effects provide the source's
    // extra viewport visibility only through an actual owner.
    pub effects_visible: Option<Rc<dyn Fn() -> bool>>,
}
#[derive(Clone)]
struct CaptureLayers {
    surface: NodeRef,
    input_method: NodeRef,
    switcher: NodeRef,
    screen_transition: NodeRef,
    secure: NodeRef,
    startup_cover: NodeRef,
    cursor: NodeRef,
    drag_icons: NodeRef,
    client_cursors: NodeRef,
}
impl From<&ShellLayers> for CaptureLayers {
    fn from(s: &ShellLayers) -> Self {
        Self {
            surface: s.surfaces.clone(),
            input_method: s.input_method.clone(),
            switcher: s.switcher.clone(),
            screen_transition: s.screen_transition.clone(),
            secure: s.secure.clone(),
            startup_cover: s.startup_cover.clone(),
            cursor: s.cursor.clone(),
            drag_icons: s.drag_icons.clone(),
            client_cursors: s.client_cursors.clone(),
        }
    }
}
pub struct CaptureRuntime {
    pub manager: Rc<ImageCaptureManager>,
    pub toplevel: Rc<ForeignToplevelList>,
    server: Weak<Server<ProtocolState>>,
    shell_gate: PrivilegeGate,
    scene: Rc<Scene>,
    layers: CaptureLayers,
    session: Rc<SessionController>,
    compositor: SurfaceDispatcher,
    seat: Rc<Seat>,
    seat_observer: Cell<Option<SeatObserverId>>,
    cursor: Option<Rc<Cursor>>,
    cursor_signal: RefCell<Option<Subscription>>,
    native_seat_signal: RefCell<Option<Subscription>>,
    display_signals: RefCell<Vec<Subscription>>,
    native_seat_active: Rc<Cell<bool>>,
    visibility_previous: Option<Visibility>,
    visibility_hook: RefCell<Option<Visibility>>,
    cursor_previous: Option<SignalCallback>,
    cursor_hook: RefCell<Option<SignalCallback>>,
    teardown: Rc<SessionTeardown>,
    abort_previous: Option<SignalCallback>,
    abort_hook: RefCell<Option<SignalCallback>>,
    outputs_repaint: Rc<RefCell<Option<SignalCallback>>>,
    output_hooks: RefCell<Vec<Subscription>>,
    frame_bindings: RefCell<Vec<Weak<OutputFrameBinding>>>,
    stopped: Cell<bool>,
    this: Weak<Self>,
}
fn draws(node: &NodeView) -> bool {
    (node.is_visible() || node.paints_when_hidden())
        && (node.content() != Content::None
            || node
                .children()
                .iter()
                .any(|child| child.with(draws).unwrap_or(false)))
}
fn draws_at(node: &NodeRef) -> bool {
    node.with(draws).unwrap_or(false)
}
fn contains_excluded(node: &NodeView) -> bool {
    node.is_excluded_from_capture()
        || node
            .children()
            .iter()
            .any(|n| n.with(contains_excluded).unwrap_or(false))
}
fn unsafe_nested_surface(surface: &NodeRef) -> bool {
    surface
        .with(|n| {
            n.children().iter().any(|child| {
                child
                    .with(|n| {
                        !n.is_excluded_from_capture()
                            && n.children()
                                .iter()
                                .any(|c| c.with(contains_excluded).unwrap_or(false))
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(true)
}
fn include_cursor_bounds(node: &NodeView, bounds: &mut Rect) {
    if !node.is_visible() {
        return;
    }
    *bounds = bounds.united(node.absolute_paint_bounds());
    for child in node.children() {
        child.with(|n| include_cursor_bounds(n, bounds));
    }
}
fn snapshot_samples_ready(tree: &SurfaceHierarchy, viewport: Rect) -> bool {
    tree.surface_ids().into_iter().all(|id| {
        !tree.is_mapped(id)
            || tree.surface_node(id).is_none_or(|node| {
                node.with(|n| {
                    !n.is_effectively_visible()
                        || !n.absolute_geometry().intersects(viewport)
                        || n.behavior::<SurfaceNode>()
                            .is_some_and(|surface| surface.texture().is_some())
                })
                .unwrap_or(false)
            })
    })
}
/// Use the actual decoration scene owner rather than a guessed shadow
/// margin. Preserve the window body for maximized/no-shadow windows and
/// when the decoration owner has already retired.
pub fn native_shadow_bounds(shadows: &Rc<ShadowController>) -> ShadowBounds {
    let shadows = Rc::downgrade(shadows);
    Rc::new(move |window| {
        let body = window.bounds();
        shadows
            .upgrade()
            .and_then(|shadows| shadows.shadow_for_window(window))
            .map_or(body, |shadow| body.united(shadow.shadow_bounds()))
    })
}
impl CaptureRuntime {
    pub fn register(deps: CaptureDependencies<'_>) -> io::Result<Rc<Self>> {
        let d = deps;
        if !d
            .server
            .with_state(|s| s.surfaces.same_instance(&d.compositor))?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Capture compositor does not own this Wayland server",
            ));
        }
        let root = d.scene.root().reference();
        if [
            &d.layers.surfaces,
            &d.layers.input_method,
            &d.layers.switcher,
            &d.layers.screen_transition,
            &d.layers.secure,
            &d.layers.startup_cover,
            &d.layers.cursor,
        ]
        .into_iter()
        .any(|n| n.with(|n| n.parent()).flatten() != Some(root.clone()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Capture layer does not belong to the supplied scene",
            ));
        }

        if [&d.layers.drag_icons, &d.layers.client_cursors]
            .into_iter()
            .any(|n| n.with(|n| n.parent()).flatten() != Some(d.layers.cursor.clone()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Capture cursor layer does not belong to the supplied scene",
            ));
        }
        if d.server.tracked_client_count() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Capture must be installed with restricted globals before clients",
            ));
        }
        let (authorize, visible) = d
            .restricted
            .capture_authorizers(d.server, d.control_grants)?;
        let repaint: Rc<RefCell<Option<SignalCallback>>> = Rc::new(RefCell::new(None));
        let session = d.session.clone();
        let native_seat_active = Rc::new(Cell::new(true));
        let active = native_seat_active.clone();
        let signal = repaint.clone();
        let compositor = d.compositor.clone();
        let manager = ImageCaptureManager::new(
            d.server,
            d.event_loop,
            authorize.clone(),
            Some(visible),
            Rc::new(move || session.allows_capture() && active.get()),
            Rc::new(move || {
                let native_repaint = signal.borrow().clone();
                if let Some(repaint) = native_repaint {
                    // The bound native output owner uses the common local
                    // FrameDemand probe (including capture by output name).
                    // Do not also broadcast a global surface repaint.
                    repaint();
                } else {
                    // Retain the original source fallback for a capture
                    // owner that has no native outputs attached yet.
                    compositor.mutate_when_idle(|t| t.schedule_repaint(false));
                }
            }),
        )?;
        manager.observe_session(d.session.clone());
        let gate = d.restricted.privileged.gate();
        let dock_gate = gate.clone();
        let dock: ClientAuthorizer =
            Arc::new(move |c| dock_gate.is_supervised_shell(c, ShellComponent::Dock));
        let (_, toplevel) =
            create_foreign_toplevel_list_with_tasks(d.server, &d.windows, authorize, Some(dock))?;
        toplevel.observe_session(d.session.clone());
        let weak = Rc::downgrade(&toplevel);
        manager.set_toplevel_source_resolver(Some(Rc::new(move |r| {
            weak.upgrade().and_then(|l| l.source_for(r))
        })));
        if let Some(bounds) = d.shadow_bounds {
            d.compositor
                .read(|tree| toplevel.set_shadow_bounds(tree, Some(bounds)));
        }
        let layers = CaptureLayers::from(d.layers);
        let cursor_previous = layers
            .client_cursors
            .with(|n| n.change_callback())
            .flatten();
        let visibility_previous = d.compositor.read(|t| t.extra_visibility());
        let abort_previous = d.teardown.capture_abort();
        let this = Rc::new_cyclic(|weak| Self {
            manager,
            toplevel,
            server: Rc::downgrade(d.server),
            shell_gate: gate,
            scene: d.scene,
            layers,
            session: d.session,
            compositor: d.compositor,
            seat: d.seat,
            seat_observer: Cell::new(None),
            cursor: d.cursor,
            cursor_signal: Default::default(),
            native_seat_signal: Default::default(),
            display_signals: Default::default(),
            native_seat_active,
            visibility_previous,
            visibility_hook: Default::default(),
            cursor_previous,
            cursor_hook: Default::default(),
            teardown: d.teardown,
            abort_previous,
            abort_hook: Default::default(),
            outputs_repaint: repaint,
            output_hooks: Default::default(),
            frame_bindings: Default::default(),
            stopped: Cell::new(false),
            this: weak.clone(),
        });
        let previous = this.visibility_previous.clone();
        let weak = Rc::downgrade(&this);
        let effects = d.effects_visible;
        let visibility: Visibility = Rc::new(move |node, use_| {
            if previous.as_ref().is_some_and(|visible| visible(node, use_))
                || effects.as_ref().is_some_and(|active| active())
            {
                return true;
            }
            use_ != VisibilityUse::OnScreen
                && weak.upgrade().is_some_and(|owner| {
                    node.with(|node| owner.manager.needs_surface_frames(node))
                        .unwrap_or(false)
                })
        });
        this.compositor
            .mutate(|t| t.set_extra_visibility(Some(visibility.clone())))?;
        this.visibility_hook.replace(Some(visibility));
        let weak = Rc::downgrade(&this);
        let previous = this.abort_previous.clone();
        let abort: SignalCallback = Rc::new(move || {
            if let Some(owner) = weak.upgrade() {
                owner.manager.fail_pending();
            }
            if let Some(prior) = &previous {
                prior();
            }
        });
        this.teardown.set_capture_abort(Some(abort.clone()));
        this.abort_hook.replace(Some(abort));
        let observer: Rc<dyn SeatObserver> = this.clone();
        this.seat_observer
            .set(Some(this.seat.add_observer(&observer)));
        let weak = Rc::downgrade(&this);
        let previous = this.cursor_previous.clone();
        let hook: SignalCallback = Rc::new(move || {
            if let Some(prior) = &previous {
                prior();
            }
            if let Some(owner) = weak.upgrade() {
                owner.on_cursor_change();
            }
        });
        this.layers
            .client_cursors
            .with(|n| n.set_change_callback(Some(hook.clone())));
        this.cursor_hook.replace(Some(hook));
        if let Some(cursor) = &this.cursor {
            let weak = Rc::downgrade(&this);
            this.cursor_signal
                .replace(Some(cursor.capture_frame_changed.connect(move |_| {
                    if let Some(owner) = weak.upgrade() {
                        owner.on_cursor_change();
                    }
                })));
        }
        this.on_cursor_change();
        Ok(this)
    }
    /// Configuration identity is stronger than matching logical output names
    /// and bounds. Revoke every old frame/posted bitmap before a new hardware
    /// or applied display generation is installed; a matching A→B→A is
    /// still two transitions, never authority to publish A's old image.
    pub fn observe_display_changes(&self, display: Option<&Rc<DisplayManager>>) {
        self.display_signals.borrow_mut().clear();
        self.manager.invalidate_output_generation();
        let Some(display) = display else { return };
        let manager = Rc::downgrade(&self.manager);
        let started = display.display_change_started.connect(move |_| {
            if let Some(manager) = manager.upgrade() {
                manager.invalidate_output_generation();
            }
        });
        let manager = Rc::downgrade(&self.manager);
        // Also covers an applied revision update that has no start event
        // (for example the HDR preference publication path).
        let changed = display.displays_changed.connect(move |_| {
            if let Some(manager) = manager.upgrade() {
                manager.invalidate_output_generation();
            }
        });
        self.display_signals.borrow_mut().extend([started, changed]);
    }
    /// Native seat loss is separate from the authentication state. The
    /// existing manager gate is read at draw, delivery and posted-image
    /// completion. Withdraw the epoch on both edges: a capture requested
    /// while the seat was inactive must not resume on its own after VT return.
    pub fn observe_native_seat(&self, seat: &Rc<dyn NativeSeat>) {
        self.native_seat_signal.take();
        let active = self.native_seat_active.clone();
        active.set(seat.is_active());
        self.manager.fail_pending();
        let manager = Rc::downgrade(&self.manager);
        self.native_seat_signal
            .replace(Some(seat.active_changed().connect(move |enabled| {
                if active.replace(enabled) != enabled
                    && let Some(manager) = manager.upgrade()
                {
                    manager.fail_pending();
                }
            })));
    }

    fn transition_inputs_safe(&self, retained_layers: &[NodeRef; 2]) -> bool {
        if self.scene.root().is_excluded_from_capture() {
            return false;
        }
        self.layers
            .surface
            .with(|surface| {
                !surface.is_excluded_from_capture()
                    && surface.children().iter().all(|child| {
                        // The two owned desk effect layers themselves are excluded
                        // from external capture. Their sources are still gated.
                        retained_layers.contains(child)
                            || child.with(|n| !contains_excluded(n)).unwrap_or(false)
                    })
            })
            .unwrap_or(false)
    }

    /// Internal snapshots supply only compositor-owned textures to the
    /// existing desk animation. No external capture source/grant is created.
    /// Every lit head must succeed within the same seat/privacy generation;
    /// otherwise the original synchronous desk transition remains in charge.
    pub(crate) fn desk_screenshotter(
        &self,
        outputs: &Rc<NativeInitialOutputs>,
        effects: &ShellDesksRuntime,
    ) -> io::Result<TreeScreenshotter> {
        let retained_layers = [effects.switch.clone(), effects.move_window.clone()];
        if retained_layers
            .iter()
            .any(|node| node.with(NodeView::parent).flatten() != Some(self.layers.surface.clone()))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // An old desk texture cannot be a trustworthy external capture of
        // the current source policy, even if it is still displayed during
        // an animation. Capture the live allowed workspace instead.
        for node in &retained_layers {
            node.with(|n| n.set_excluded_from_capture(true));
        }
        let owner = self.this.clone();
        let outputs = Rc::downgrade(outputs);
        Ok(Rc::new(move |tree, paint| {
            let (Some(owner), Some(outputs)) = (owner.upgrade(), outputs.upgrade()) else {
                return Default::default();
            };
            let epoch = owner.manager.capture_epoch();
            let safe = || {
                owner.allowed()
                    && owner.manager.capture_epoch() == epoch
                    && owner.transition_inputs_safe(&retained_layers)
            };
            if !safe() {
                return Default::default();
            }
            let heads = outputs.heads();
            let mut frames = crate::scene::animation_types::DeskFrames::new();
            for head in &heads {
                if !safe() {
                    return Default::default();
                }
                let name = head.output.binding.model().name;
                let result = head.output.runtime.capture_transition(&mut |renderer| {
                    let viewport = renderer.state().output_context().logical_viewport;
                    // The input/WM operation already owns this hierarchy.
                    // Prepare the applied buffer generation, including a
                    // previously direct-scanned surface with no EGL cache.
                    tree.update_surface_textures(renderer, None);
                    if !safe() || !snapshot_samples_ready(tree, viewport) {
                        renderer.fail_frame();
                        return;
                    }
                    paint(renderer);
                    if !safe() {
                        renderer.fail_frame();
                    }
                });
                match result {
                    Ok(Some(texture)) => {
                        if frames.insert(name, Some(texture)).is_some() {
                            return Default::default();
                        }
                    }
                    Ok(None) => {} // disabled or blanked native head
                    Err(_) => return Default::default(),
                }
            }
            let current = outputs.heads();
            if !safe()
                || current.len() != heads.len()
                || !heads
                    .iter()
                    .zip(current)
                    .all(|(old, now)| Rc::ptr_eq(old, &now))
            {
                return Default::default();
            }
            frames
        }))
    }
    pub(crate) fn owns_rotation_layers(&self, effects: &ShellDesksRuntime) -> bool {
        [
            &effects.switch,
            &effects.move_window,
            &effects.overview,
            &effects.bar,
        ]
        .into_iter()
        .all(|node| node.with(NodeView::parent).flatten() == Some(self.layers.surface.clone()))
    }
    pub(crate) fn rotation_epoch(&self) -> (u64, u64) {
        (
            self.manager.capture_epoch(),
            self.session.transition_epoch(),
        )
    }
    pub(crate) fn screen_transition_node(&self) -> NodeRef {
        self.layers.screen_transition.clone()
    }
    // External Panel/Dock have a Layer WM role. Use the existing supervised
    // connection identity, never a layer namespace or application ID.
    pub(crate) fn rotation_shell_windows(&self) -> Option<BTreeMap<u64, ShellComponent>> {
        self.server
            .upgrade()?
            .with_state(|state| state.supervised_layer_windows(&self.shell_gate, &self.session))
            .ok()
    }
    /// Use the exact same capture/seat/privacy owner as desk snapshots.
    /// The two owned desk-transition exclusions may be present but must be
    /// inactive; callers also reject live overview/desk effects.
    pub(crate) fn rotation_allowed(
        &self,
        retained_layers: &[NodeRef; 2],
        effects_active: bool,
    ) -> bool {
        !effects_active
            && self.allowed()
            && self.transition_inputs_safe(retained_layers)
            && [&self.layers.input_method, &self.layers.switcher]
                .into_iter()
                .all(|layer| layer.with(|node| !contains_excluded(node)).unwrap_or(false))
            && !draws_at(&self.layers.secure)
            && self
                .layers
                .startup_cover
                .with(|node| {
                    node.behavior::<crate::scene::screen_transition_node::ScreenTransitionNode>()
                        .is_some_and(|cover| !cover.is_active())
                })
                .unwrap_or(false)
    }
    /// Original screen transition layers, omitting cursor and protected
    /// content. The outgoing paint additionally includes a retained prior
    /// transition, while the incoming paint never recursively draws itself.
    pub(crate) fn paint_rotation_layers(&self, renderer: &mut dyn Renderer, held: bool) {
        renderer.clear(self.scene.background());
        for layer in [
            &self.layers.surface,
            &self.layers.input_method,
            &self.layers.switcher,
        ] {
            layer.with(|node| node.render(renderer));
        }
        if held {
            self.layers
                .screen_transition
                .with(|node| node.render(renderer));
        }
    }
    /// Capture only actual changed logical heads before their model geometry
    /// is replaced. This is the existing native offscreen capture, not a
    /// scanout storage export. A failed individual head simply has no cover;
    /// a privacy/epoch change revokes the entire batch.
    pub(crate) fn capture_rotation_outputs(
        &self,
        candidates: &[(Rc<NativeBoundHead>, i32)],
        retained_layers: &[NodeRef; 2],
        effects_visible: &dyn Fn() -> bool,
    ) -> TransitionOutputs {
        let epoch = self.manager.capture_epoch();
        let session_epoch = self.session.transition_epoch();
        let safe = || {
            self.rotation_allowed(retained_layers, effects_visible())
                && self.manager.capture_epoch() == epoch
                && self.session.transition_epoch() == session_epoch
        };
        if !safe() {
            return Default::default();
        }
        let result = self.compositor.mutate(|tree| {
            let mut frames = TransitionOutputs::new();
            for (head, degrees) in candidates {
                if !safe() {
                    return Default::default();
                }
                let model = head.output.binding.model();
                let name = model.name.clone();
                let result = head.output.runtime.capture_transition(&mut |renderer| {
                    let viewport = renderer.state().output_context().logical_viewport;
                    tree.update_surface_textures(renderer, None);
                    if !safe()
                        || renderer.state().output_context().output_id != model.name
                        || viewport != model.logical_bounds()
                        || !snapshot_samples_ready(tree, viewport)
                    {
                        renderer.fail_frame();
                        return;
                    }
                    self.paint_rotation_layers(renderer, true);
                    if !safe() {
                        renderer.fail_frame();
                    }
                });
                if let Ok(Some(texture)) = result {
                    if frames
                        .insert(
                            name,
                            TransitionOutput {
                                outgoing: Some(texture),
                                degrees: *degrees,
                            },
                        )
                        .is_some()
                    {
                        return Default::default();
                    }
                }
            }
            frames
        });
        if safe() {
            result.unwrap_or_default()
        } else {
            Default::default()
        }
    }
    pub fn matches(
        &self,
        session: &Rc<SessionController>,
        scene: &Rc<Scene>,
        compositor: &SurfaceDispatcher,
    ) -> bool {
        Rc::ptr_eq(session, &self.session)
            && Rc::ptr_eq(scene, &self.scene)
            && self.compositor.same_instance(compositor)
    }
    pub fn allowed(&self) -> bool {
        !self.stopped.get() && self.session.allows_capture() && self.manager.allowed()
    }
    pub fn capture_cursor_bounds(&self) -> Rect {
        let mut bounds = self.cursor.as_ref().map_or_else(Rect::default, |cursor| {
            cursor.capture_bounds().to_enclosing_rect()
        });
        self.layers
            .client_cursors
            .with(|node| include_cursor_bounds(node, &mut bounds));
        bounds
    }
    fn on_cursor_change(&self) {
        if !self.stopped.get() {
            self.manager
                .cursor_changed(Some(self.capture_cursor_bounds()));
        }
    }
    fn safe_scene(&self) -> bool {
        // Source only excludes direct surface children. Missing layer identities
        // or deeper excluded nodes in a mixed layer must fail closed instead of
        // calling the normal subtree painter on protected content.
        !self.scene.root().is_excluded_from_capture()
            && self
                .layers
                .surface
                .with(|n| !n.is_excluded_from_capture())
                .unwrap_or(false)
            && self
                .layers
                .cursor
                .with(|n| !n.is_excluded_from_capture())
                .unwrap_or(false)
            && !unsafe_nested_surface(&self.layers.surface)
            && [
                &self.layers.input_method,
                &self.layers.switcher,
                &self.layers.drag_icons,
                &self.layers.client_cursors,
            ]
            .into_iter()
            .all(|n| n.with(|n| !contains_excluded(n)).unwrap_or(false))
    }
    fn composited(&self) -> Composited {
        let l = &self.layers;
        if [&l.screen_transition, &l.secure, &l.startup_cover]
            .into_iter()
            .any(draws_at)
        {
            return Composited::Unusable;
        }
        if l.surface
            .with(|n| {
                n.children().iter().any(|child| {
                    child
                        .with(|n| n.is_excluded_from_capture() && draws(n))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(true)
        {
            return Composited::Unusable;
        }
        // Future scene sibling layers not explicitly known to the capture path
        // may contain secure/overlay content. Never reuse a composited frame then.
        if self.scene.root().children().iter().any(|n| {
            ![
                &l.surface,
                &l.input_method,
                &l.switcher,
                &l.screen_transition,
                &l.secure,
                &l.startup_cover,
                &l.cursor,
            ]
            .into_iter()
            .any(|known| known == n)
                && draws_at(n)
        }) {
            return Composited::Unusable;
        }
        let cursors = l
            .cursor
            .with(|n| {
                n.children()
                    .iter()
                    .any(|child| *child != l.drag_icons && draws_at(child))
            })
            .unwrap_or(false);
        if cursors {
            Composited::WithCursor
        } else {
            Composited::WithoutCursor
        }
    }
    fn paint_cursor(&self, renderer: &mut dyn Renderer) {
        self.layers.client_cursors.with(|n| n.render(renderer));
        if let Some(cursor) = &self.cursor {
            cursor.paint_for_capture(renderer);
        }
    }
    pub fn render_pending(&self, renderer: &mut EglRenderer) {
        self.render_pending_for(renderer);
    }
    fn render_pending_for<R: CaptureRenderer>(&self, renderer: &mut R) {
        if !self.allowed() {
            return;
        }
        let context = renderer.state().output_context();
        let output = context.output_id.clone();
        if !self
            .frame_bindings
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|binding| {
                binding.model().name == output && binding.owns_frame_token(context.frame)
            })
        {
            return;
        }
        if !self.manager.has_pending(&output) {
            return;
        }
        if !self.safe_scene() {
            self.manager.fail_pending();
            return;
        }
        let mut cursors = |r: &mut R| self.paint_cursor(r);
        let mut scene = |r: &mut R, with_cursor: bool| {
            r.clear(self.scene.background());
            self.layers.surface.with(|n| n.render_for_capture(r));
            for layer in [
                &self.layers.input_method,
                &self.layers.switcher,
                &self.layers.drag_icons,
            ] {
                layer.with(|n| n.render(r));
            }
            if with_cursor {
                self.paint_cursor(r);
            }
        };
        self.manager.render_pending_for(
            renderer,
            &mut Painters {
                scene: &mut scene,
                composited: Some(&|| self.composited()),
                cursors: Some(&mut cursors),
                cursor_bounds: Some(self.capture_cursor_bounds()),
                root: Some(self.scene.root().reference()),
            },
        );
    }
    /// Apply to the actual native SceneDrawCallbacks factory, before
    /// NativeBackendSession::bind creates the initial and hotplug targets.
    pub fn draw_callbacks(&self, callbacks: SceneDrawCallbacks) -> SceneDrawCallbacks {
        self.draw_callbacks_for(callbacks)
    }
    pub(crate) fn draw_callbacks_for<R: NativeFrameRenderer + CaptureRenderer>(
        &self,
        mut callbacks: SceneDrawCallbacks<R>,
    ) -> SceneDrawCallbacks<R> {
        let weak = self.this.clone();
        let prior = callbacks.capture_pending.take();
        callbacks.capture_pending = Some(Rc::new(move |output| {
            prior.as_ref().is_some_and(|p| p(output))
                || weak
                    .upgrade()
                    .is_some_and(|owner| owner.allowed() && owner.manager.needs_composition(output))
        }));
        let weak = self.this.clone();
        let prior = callbacks.output_rendered.take();
        callbacks.output_rendered = Some(Rc::new(move |renderer| {
            if let Some(prior) = &prior {
                prior(renderer);
            }
            if let Some(owner) = weak.upgrade() {
                owner.render_pending_for(renderer);
            }
        }));
        callbacks
    }
    /// Source output events are the actual OutputFrameBinding frame tokens,
    /// not local CRTC generations; retain these subscriptions across hotplug.
    pub fn bind_output_frames(&self, bindings: impl IntoIterator<Item = Rc<OutputFrameBinding>>) {
        self.manager.invalidate_output_generation();
        self.output_hooks.borrow_mut().clear();
        self.frame_bindings.borrow_mut().clear();
        for binding in bindings {
            if !binding.belongs_to(&self.compositor) {
                continue;
            }
            self.frame_bindings
                .borrow_mut()
                .push(Rc::downgrade(&binding));
            let manager = Rc::downgrade(&self.manager);
            let rendered = binding.output_drawn.connect(move |(token, aimed)| {
                if let Some(m) = manager.upgrade() {
                    m.drawn(token, aimed);
                }
            });
            let manager = Rc::downgrade(&self.manager);
            let presented = binding.output_presented.connect(move |(token, ns)| {
                if let Some(m) = manager.upgrade() {
                    match ns {
                        Some(ns) => m.presented(token, ns),
                        None => m.discarded(token),
                    }
                }
            });
            let manager = Rc::downgrade(&self.manager);
            let discarded = binding.output_discarded.connect(move |token| {
                if let Some(m) = manager.upgrade() {
                    m.discarded(token);
                }
            });
            self.output_hooks
                .borrow_mut()
                .extend([rendered, presented, discarded]);
        }
    }
    pub fn set_output_repaint(&self, repaint: Option<SignalCallback>) {
        self.outputs_repaint.replace(repaint);
    }
    pub fn set_renderer(&self, renderer: Option<&EglRenderer>) {
        self.set_renderer_for(renderer);
    }
    pub(crate) fn set_renderer_for<R: CaptureRenderer>(&self, renderer: Option<&R>) {
        self.manager.set_renderer_for(renderer);
    }
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.manager.shutdown();
        self.toplevel.shutdown();
        self.output_hooks.borrow_mut().clear();
        self.frame_bindings.borrow_mut().clear();
        self.outputs_repaint.take();
        self.cursor_signal.take();
        self.native_seat_signal.take();
        self.display_signals.borrow_mut().clear();
        self.native_seat_active.set(false);
        if let Some(id) = self.seat_observer.take() {
            self.seat.remove_observer(id);
        }
        if let Some(hook) = self.cursor_hook.take() {
            self.layers.client_cursors.with(|n| {
                if n.change_callback().is_some_and(|f| Rc::ptr_eq(&f, &hook)) {
                    n.set_change_callback(self.cursor_previous.clone());
                }
            });
        }
        if let Some(hook) = self.abort_hook.take() {
            if self
                .teardown
                .capture_abort()
                .is_some_and(|f| Rc::ptr_eq(&f, &hook))
            {
                self.teardown.set_capture_abort(self.abort_previous.clone());
            }
        }
        if let Some(hook) = self.visibility_hook.take() {
            let previous = self.visibility_previous.clone();
            self.compositor.mutate_when_idle(move |tree| {
                if tree
                    .extra_visibility()
                    .is_some_and(|v| Rc::ptr_eq(&v, &hook))
                {
                    tree.set_extra_visibility(previous);
                }
            });
        }
    }
}
impl Drop for CaptureRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl SeatObserver for CaptureRuntime {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_cursor_changed(&self, _: &Seat) {
        self.on_cursor_change();
    }
    fn on_cursor_position_changed(&self, _: &Seat) {
        self.on_cursor_change();
    }
}
