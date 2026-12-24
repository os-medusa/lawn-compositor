// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/shell_surface_base.cc and shell_surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//
// Toplevel source role/lifetime/configure and geometry slice. The XDG wire
// adapter, popup/grabs and interactive drag are separate source integrations.
pub use super::shell_surface_configure::ConfigureState;
use super::{
    placement::Placement,
    shell_surface_configure::{CommittedState, ConfigureQueue},
    shell_surface_geometry as geometry,
    types::{Insets, InsetsExt, ResizeEdge, WindowRole, WindowStateType as State},
    window::{Window, WindowHost, WindowObserverId},
    window_manager::{WindowInit, WindowManager},
    window_observer::WindowObserver,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{InstallRoleState, ObserverId, SurfaceObserver},
    },
    scene::window_animation::WindowAnimation,
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Role {
    #[default]
    None,
    Toplevel,
    Popup,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecorationMode {
    #[default]
    ClientSide,
    ServerSide,
}
type Callback = Rc<dyn Fn()>;
type ConfigureCallback = Rc<dyn Fn(ConfigureState) -> u32>;
pub struct ShellSurface {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    window: RefCell<Weak<Window>>,
    window_observer: Cell<Option<WindowObserverId>>,
    role: Cell<Role>,
    retired: Cell<bool>,
    configure_callback: RefCell<Option<ConfigureCallback>>,
    close_callback: RefCell<Option<Callback>>,
    ping_callback: RefCell<Option<Callback>>,
    kill_callback: RefCell<Option<Callback>>,
    title: RefCell<String>,
    application_id: RefCell<String>,
    process_id: Cell<i64>,
    queue: RefCell<ConfigureQueue>,
    geometry: Cell<Rect>,
    minimum_size: Cell<Size>,
    maximum_size: Cell<Size>,
    initial_state: Cell<State>,
    initial_output: Cell<Rect>,
    initial_configure_sent: Cell<bool>,
    scoped: Cell<bool>,
    needs_configure: Cell<bool>,
    origin: Cell<Point>,
    resize_edge: Cell<ResizeEdge>,
    configure_resize_edge: Cell<ResizeEdge>,
    has_decoration: Cell<bool>,
    requested_mode: Cell<Option<DecorationMode>>,
    has_dialog_object: Cell<bool>,
    modal: Cell<bool>,
    committed: Cell<Option<CommittedState>>,
    configured_content_bounds: Cell<Rect>,
    bounds_transition_target: Cell<Option<ConfigureState>>,
    bounds_transition_old_content: Cell<Size>,
    applying_client_bounds: Cell<bool>,
    client_chooses_normal_size: Cell<bool>,
    content_await_timer: Rc<Timer>,
    awaited_content: RefCell<Vec<(SurfaceId, ObserverId)>>,
    content_wait_generation: Cell<u64>,
    transient_parent: RefCell<Weak<ShellSurface>>,
    transient_children: RefCell<Vec<Weak<ShellSurface>>>,
}
impl ShellSurface {
    pub fn new(
        t: &mut SurfaceHierarchy,
        dispatcher: SurfaceDispatcher,
        manager: &Rc<WindowManager>,
        surface: SurfaceId,
    ) -> Option<Rc<Self>> {
        t.surface(surface)?;
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            dispatcher,
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            window: RefCell::default(),
            window_observer: Cell::new(None),
            role: Cell::default(),
            retired: Cell::new(false),
            configure_callback: RefCell::default(),
            close_callback: RefCell::default(),
            ping_callback: RefCell::default(),
            kill_callback: RefCell::default(),
            title: RefCell::default(),
            application_id: RefCell::default(),
            process_id: Cell::new(0),
            queue: RefCell::default(),
            geometry: Cell::default(),
            minimum_size: Cell::default(),
            maximum_size: Cell::default(),
            initial_state: Cell::default(),
            initial_output: Cell::default(),
            initial_configure_sent: Cell::new(false),
            scoped: Cell::new(false),
            needs_configure: Cell::new(false),
            origin: Cell::default(),
            resize_edge: Cell::default(),
            configure_resize_edge: Cell::default(),
            has_decoration: Cell::new(false),
            requested_mode: Cell::new(None),
            has_dialog_object: Cell::new(false),
            modal: Cell::new(false),
            committed: Cell::new(None),
            configured_content_bounds: Cell::default(),
            bounds_transition_target: Cell::new(None),
            bounds_transition_old_content: Cell::default(),
            applying_client_bounds: Cell::new(false),
            client_chooses_normal_size: Cell::new(false),
            content_await_timer: Timer::new(manager.event_loop()),
            awaited_content: RefCell::default(),
            content_wait_generation: Cell::new(0),
            transient_parent: RefCell::default(),
            transient_children: RefCell::default(),
        });
        this.content_await_timer.set_single_shot(true);
        this.content_await_timer
            .set_interval(Duration::from_millis(100));
        let weak = Rc::downgrade(&this);
        this.content_await_timer.on_timeout(move |_| {
            if let Some(shell) = weak.upgrade() {
                let generation = shell.content_wait_generation.get();
                let weak = Rc::downgrade(&shell);
                shell.dispatcher.mutate_when_idle(move |tree| {
                    if let Some(shell) = weak.upgrade().filter(|s| {
                        !s.retired.get() && s.content_wait_generation.get() == generation
                    }) {
                        shell.finish_awaiting_content(tree);
                    }
                });
            }
        });
        let erased: Rc<dyn SurfaceObserver> = this.clone();
        this.observer.set(t.add_surface_observer(surface, &erased));
        this.observer.get()?;
        Some(this)
    }
    pub fn root_surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    pub fn manager(&self) -> Option<Rc<WindowManager>> {
        self.manager.upgrade()
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.window.borrow().upgrade().filter(|w| !w.is_retired())
    }
    pub fn role(&self) -> Role {
        self.role.get()
    }
    pub fn has_role(&self) -> bool {
        self.role() != Role::None
    }
    pub fn set_toplevel(&self, t: &mut SurfaceHierarchy) -> bool {
        if self.has_role() || self.retired.get() {
            return false;
        }
        let Some(surface) = self
            .root_surface()
            .filter(|id| t.surface(*id).is_some() && !t.has_role(*id))
        else {
            return false;
        };
        self.role.set(Role::Toplevel);
        t.set_has_other_role(surface, true);
        true
    }
    pub fn clear_role(&self, t: &mut SurfaceHierarchy) {
        if !self.has_role() {
            return;
        }
        self.unmap_toplevel(t);
        self.detach_transient_relationships(t);
        self.role.set(Role::None);
        if let Some(id) = self.root_surface() {
            t.set_has_other_role(id, false);
        }
        self.has_decoration.set(false);
        self.queue.borrow_mut().decoration_removal = false;
        self.committed.set(None);
        self.requested_mode.set(None);
        self.has_dialog_object.set(false);
        self.modal.set(false);
        self.reset_configure_state(t);
        self.initial_state.set(State::Normal);
        self.initial_output.set(Rect::default());
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        self.clear_role(t);
        if let Some(id) = self.surface.take() {
            if let Some(observer) = self.observer.take() {
                t.remove_surface_observer(id, observer);
            }
        }
    }
    pub fn set_configure_callback(&self, callback: Option<ConfigureCallback>) {
        self.configure_callback.replace(callback);
    }
    pub fn set_close_callback(&self, callback: Option<Callback>) {
        self.close_callback.replace(callback);
    }
    pub fn set_ping_callback(&self, callback: Option<Callback>) {
        self.ping_callback.replace(callback);
    }
    pub fn set_kill_callback(&self, callback: Option<Callback>) {
        self.kill_callback.replace(callback);
    }
    pub fn set_geometry(&self, geometry: Rect) {
        self.queue.borrow_mut().geometry = if geometry.is_empty() {
            Rect::default()
        } else {
            geometry
        };
    }
    pub fn set_minimum_size(&self, size: Size) {
        self.queue.borrow_mut().minimum_size = size;
    }
    pub fn set_maximum_size(&self, size: Size) {
        self.queue.borrow_mut().maximum_size = size;
    }
    pub fn visible_bounds(&self, t: &SurfaceHierarchy) -> Rect {
        geometry::visible_bounds(
            self.geometry.get(),
            self.root_surface().and_then(|id| t.surface(id)),
        )
    }
    pub fn acknowledge_configure(&self, serial: u32) -> bool {
        self.queue.borrow_mut().acknowledge(serial)
    }
    pub fn has_pending_configures(&self) -> bool {
        self.pending_configure_count() != 0
    }
    pub fn pending_configure_count(&self) -> usize {
        self.queue.borrow().count()
    }
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }
    pub fn set_title(&self, t: &mut SurfaceHierarchy, value: String) {
        self.title.replace(value.clone());
        if let Some(w) = self.window() {
            w.set_title(t, value);
        }
    }
    pub fn application_id(&self) -> String {
        self.application_id.borrow().clone()
    }
    pub fn set_application_id(&self, t: &mut SurfaceHierarchy, value: String) {
        self.application_id.replace(value.clone());
        if let Some(w) = self.window() {
            w.set_application_id(t, value);
        }
    }
    pub fn process_id(&self) -> i64 {
        self.process_id.get()
    }
    pub fn set_process_id(&self, pid: i64) {
        self.process_id.set(pid);
    }
    pub fn is_modal(&self) -> bool {
        self.modal.get()
    }
    pub fn set_modal(&self, t: &mut SurfaceHierarchy, modal: bool) {
        self.modal.set(modal);
        if let Some(w) = self.window() {
            w.set_modal(t, modal);
        }
    }
    pub fn has_dialog_object(&self) -> bool {
        self.has_dialog_object.get()
    }
    pub fn set_has_dialog_object(&self, has: bool) {
        self.has_dialog_object.set(has);
    }
    pub fn has_decoration_object(&self) -> bool {
        self.has_decoration.get()
    }
    pub fn set_has_decoration_object(&self, t: &mut SurfaceHierarchy, has: bool) {
        if self.has_decoration.replace(has) == has {
            return;
        }
        self.queue.borrow_mut().decoration_removal = !has;
        if has {
            self.apply_decoration_mode(t);
        } else {
            self.requested_mode.set(None);
        }
    }
    pub fn decoration_mode_for(&self, requested: Option<DecorationMode>) -> DecorationMode {
        if self.has_decoration.get() {
            requested.unwrap_or(DecorationMode::ServerSide)
        } else {
            DecorationMode::ClientSide
        }
    }
    pub fn decoration_mode(&self) -> DecorationMode {
        self.decoration_mode_for(self.requested_mode.get())
    }
    pub fn set_requested_decoration_mode(
        &self,
        t: &mut SurfaceHierarchy,
        mode: Option<DecorationMode>,
    ) {
        if self.requested_mode.replace(mode) != mode {
            self.apply_decoration_mode(t);
        }
    }
    fn apply_decoration_mode(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            self.scope(t, true, |t| {
                w.set_decorated(t, self.decoration_mode() == DecorationMode::ServerSide)
            });
        }
    }
    pub fn transient_parent(&self) -> Option<Rc<ShellSurface>> {
        self.transient_parent.borrow().upgrade()
    }
    pub fn set_transient_parent(
        &self,
        t: &mut SurfaceHierarchy,
        mut parent: Option<Rc<ShellSurface>>,
    ) -> bool {
        let mut ancestor = parent.clone();
        while let Some(p) = ancestor {
            if self.this.ptr_eq(&p.this) {
                return false;
            }
            ancestor = p.transient_parent();
        }
        parent = parent.filter(|p| p.role() == Role::Toplevel && p.window().is_some());
        self.link_transient_parent(t, parent.as_ref());
        true
    }
    fn link_transient_parent(&self, t: &mut SurfaceHierarchy, parent: Option<&Rc<ShellSurface>>) {
        let old = self.transient_parent();
        if old.as_ref().map(|w| w.this.as_ptr()) != parent.map(|w| w.this.as_ptr()) {
            if let Some(old) = old {
                old.transient_children
                    .borrow_mut()
                    .retain(|p| !p.ptr_eq(&self.this));
            }
            self.transient_parent
                .replace(parent.map(Rc::downgrade).unwrap_or_default());
            if let Some(parent) = parent {
                parent
                    .transient_children
                    .borrow_mut()
                    .push(self.this.clone());
            }
        }
        if let Some(w) = self.window() {
            let parent = parent.and_then(|p| p.window());
            w.set_transient_parent(t, parent.as_ref());
        }
    }
    fn release_transient_children(&self, t: &mut SurfaceHierarchy) {
        let children: Vec<_> = self
            .transient_children
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let parent = self.transient_parent();
        for child in children {
            child.link_transient_parent(t, parent.as_ref());
        }
    }
    fn detach_transient_relationships(&self, t: &mut SurfaceHierarchy) {
        self.release_transient_children(t);
        self.link_transient_parent(t, None);
    }
    fn scope(
        &self,
        t: &mut SurfaceHierarchy,
        force: bool,
        edit: impl FnOnce(&mut SurfaceHierarchy),
    ) {
        if self.scoped.replace(true) {
            // Safe reentry is coalesced into the outer source scope.
            edit(t);
            if force {
                self.needs_configure.set(true);
            }
            return;
        }
        self.needs_configure.set(false);
        edit(t);
        self.scoped.set(false);
        if self.retired.get() {
            return;
        }
        if self.needs_configure.replace(false) || force {
            self.configure(t);
        }
        if !self.retired.get() && self.window().is_some() {
            self.update_window_bounds_from_client(t);
            self.update_from_window_geometry(t);
        }
    }
    pub fn maximize(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            self.scope(t, false, |t| w.maximize(t));
        } else {
            self.initial_state.set(State::Maximized);
        }
    }
    pub fn unmaximize(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            self.scope(t, false, |t| {
                if w.state().is_maximized() {
                    w.restore(t);
                }
            });
        } else if self.initial_state.get() == State::Maximized {
            self.initial_state.set(State::Normal);
        }
    }
    pub fn minimize(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            self.scope(t, false, |t| w.minimize(t));
        } else {
            self.initial_state.set(State::Minimized);
        }
    }
    pub fn set_fullscreen(&self, t: &mut SurfaceHierarchy, fullscreen: bool) {
        if let Some(w) = self.window() {
            self.scope(t, false, |t| w.set_fullscreen(t, fullscreen));
        } else if fullscreen {
            self.initial_state.set(State::Fullscreen);
        } else if self.initial_state.get() == State::Fullscreen {
            self.initial_state.set(State::Normal);
        }
    }
    pub fn close(&self) {
        let cb = self.close_callback.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }
    fn compute_resizable(&self) -> bool {
        self.minimum_size.get().is_empty() || self.minimum_size.get() != self.maximum_size.get()
    }
    fn is_position_managed(&self) -> bool {
        self.role() == Role::Toplevel
            && self.transient_parent().is_none()
            && self
                .root_surface()
                .zip(self.manager())
                .is_some_and(|(id, m)| m.shell_metadata(id).is_none())
    }
    fn normal_frame_insets(&self) -> Insets {
        if self.decoration_mode() == DecorationMode::ServerSide {
            if let Some(provider) = self.manager().and_then(|m| m.frame_provider()) {
                return provider.default_extents();
            }
        }
        Insets::default()
    }
    fn configure_bounds(&self) -> Size {
        let Some(manager) = self.manager() else {
            return Size::default();
        };
        if self
            .root_surface()
            .is_some_and(|id| manager.shell_metadata(id).is_some())
            || self.window().is_some_and(|w| w.is_shell_window())
        {
            return Size::default();
        }
        let mut work = if let Some(w) = self.window() {
            manager.work_area_for(&w, None)
        } else {
            manager.placement_work_area_for_output(self.initial_output.get())
        };
        if work.is_empty() {
            work = manager.work_area();
        }
        self.normal_frame_insets().inset_size(work.size())
    }
    fn initial_size_for_state(&self, state: State) -> Size {
        let Some(manager) = self.manager() else {
            return Size::default();
        };
        match state {
            State::Maximized => {
                let mut work = manager.work_area_for_output(self.initial_output.get());
                if work.is_empty() {
                    work = manager.work_area();
                }
                self.normal_frame_insets().inset_size(work.size())
            }
            State::Fullscreen => manager.output_bounds().size(),
            _ => Size::default(),
        }
    }
    fn configure(&self, _t: &mut SurfaceHierarchy) {
        if self.retired.get() {
            return;
        }
        if self.window().is_some() && self.scoped.get() {
            self.needs_configure.set(true);
            return;
        }
        let Some(callback) = self.configure_callback.borrow().clone() else {
            return;
        };
        let origin = self.queue.borrow_mut().take_origin_accumulator();
        let mut state = ConfigureState::default();
        let mut edge = ResizeEdge::None;
        if let Some(w) = self.window() {
            state.size = if self.client_chooses_normal_size.get() && w.state().is_normal() {
                Size::default()
            } else {
                w.content_bounds().size()
            };
            self.configured_content_bounds.set(w.content_bounds());
            state.state_type = w.presented_state_type();
            state.restore_state_type = w.state().restore_state_type();
            state.resizing = w.is_resizing();
            state.activated = w.is_active();
            state.maximizable = w.is_resizable();
            state.suspended = w.state().is_minimized() || w.is_hidden() || w.is_desk_hidden();
            if state.resizing {
                edge = self.configure_resize_edge.get();
            }
        } else {
            state.state_type = self.initial_state.get();
            state.size = self.initial_size_for_state(state.state_type);
            state.maximizable = self.compute_resizable();
        }
        state.bounds = self.configure_bounds();
        let serial = callback(state);
        if !self.retired.get() {
            self.queue
                .borrow_mut()
                .send(serial, origin, edge, state, None);
        }
    }
    pub fn set_configure_resize_edge(&self, edge: ResizeEdge) {
        self.configure_resize_edge.set(edge);
    }
    fn update_size_constraints(&self, t: &mut SurfaceHierarchy) {
        let Some(w) = self.window() else {
            return;
        };
        w.set_minimum_size(if self.minimum_size.get().is_empty() {
            Size::new(1, 1)
        } else {
            self.minimum_size.get()
        });
        w.set_maximum_size(self.maximum_size.get());
        w.set_resizable(self.compute_resizable());
        let last = self.queue.borrow().last();
        if last.is_some_and(|last| last.maximizable != w.is_resizable()) {
            self.configure(t);
        }
    }
    fn update_from_window_geometry(&self, t: &mut SurfaceHierarchy) {
        let Some(w) = self.window() else {
            return;
        };
        let surface = self.root_surface().and_then(|id| t.surface(id));
        let origin = geometry::surface_origin_for_window(
            self.geometry.get(),
            surface,
            &w,
            self.resize_edge.get(),
            self.origin.get(),
        );
        let exterior = geometry::client_exterior_insets(self.geometry.get(), surface, Some(&w));
        let input = geometry::client_input_insets(surface);
        w.set_surface_origin(t, origin);
        w.set_client_exterior_insets(t, exterior);
        w.set_client_input_insets(t, input);
    }
    fn place_normal_window(&self, t: &SurfaceHierarchy, w: &Window, size: Size) -> Rect {
        let Some(manager) = self.manager() else {
            return Rect::default();
        };
        let bounds = Placement.place(
            self.normal_frame_insets().outset_size(size),
            manager.work_area_for(w, None),
        );
        if self.is_position_managed() {
            manager.bounds_for_new_window(t, w, bounds)
        } else {
            bounds
        }
    }
    fn update_window_bounds_from_client(&self, t: &mut SurfaceHierarchy) {
        let Some(w) = self.window() else {
            return;
        };
        if self.has_pending_configures() || !w.state().is_normal() || w.is_resizing() {
            return;
        }
        if w.node().is_some_and(|n| {
            n.with(|n| {
                n.behavior::<WindowAnimation>()
                    .is_some_and(|a| a.is_waiting_for_bounds_content())
            })
            .unwrap_or(false)
        }) {
            return;
        }
        let size = self.visible_bounds(t).size();
        if size.is_empty() {
            return;
        }
        let placing = self.client_chooses_normal_size.replace(false);
        if !placing && size == w.content_bounds().size() {
            return;
        }
        let Some(surface) = self.root_surface().and_then(|id| t.surface(id)) else {
            return;
        };
        let bounds = if placing {
            self.place_normal_window(t, &w, size)
        } else {
            geometry::resized_client_bounds(&w, surface, size)
        };
        if placing {
            if let Some(n) = w.node() {
                n.with(|n| WindowAnimation::set_bounds_target(n, bounds));
            }
        }
        if w.frame_insets().inset_size(bounds.size()) != size {
            let resized = bounds.size() != w.bounds().size();
            w.set_bounds(t, bounds);
            if !resized {
                self.configure(t);
            }
            return;
        }
        self.applying_client_bounds.set(true);
        w.set_bounds(t, bounds);
        self.applying_client_bounds.set(false);
    }
    fn apply_committed_state(&self, t: &mut SurfaceHierarchy, state: CommittedState) {
        self.geometry.set(state.geometry);
        self.minimum_size.set(state.minimum_size);
        self.maximum_size.set(state.maximum_size);
        self.origin.set(self.origin.get() + state.origin_offset);
        self.resize_edge.set(state.resize_edge);
        self.update_size_constraints(t);
    }
    fn map_toplevel(&self, t: &mut SurfaceHierarchy) {
        let Some(manager) = self.manager() else {
            return;
        };
        let Some(root) = self.root_surface() else {
            return;
        };
        let init = WindowInit {
            requested_size: self.visible_bounds(t).size(),
            title: self.title(),
            application_id: self.application_id(),
            process_id: self.process_id(),
            decorated: self.decoration_mode() == DecorationMode::ServerSide,
            minimum_size: if self.minimum_size.get().is_empty() {
                Size::new(1, 1)
            } else {
                self.minimum_size.get()
            },
            maximum_size: self.maximum_size.get(),
            position_managed: self.is_position_managed(),
            transient_parent: self.transient_parent().and_then(|p| p.window()),
            modal: self.modal.get(),
            output: self.initial_output.get(),
            ..Default::default()
        };
        let Some(w) = manager.create_window(t, Some(root), init) else {
            return;
        };
        if self.retired.get() {
            manager.destroy_window(t, &w);
            return;
        }
        self.window.replace(w.reference());
        let weak = self.this.clone();
        w.set_close_callback(Some(Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                s.close();
            }
        })));
        let weak = self.this.clone();
        w.set_ping_callback(Some(Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                let cb = s.ping_callback.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        })));
        let weak = self.this.clone();
        w.set_kill_callback(Some(Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                let cb = s.kill_callback.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        })));
        if let Some(this) = self.this.upgrade() {
            let erased: Rc<dyn WindowObserver> = this;
            self.window_observer.set(Some(w.add_observer(&erased)));
        }
        self.update_size_constraints(t);
        self.update_from_window_geometry(t);
        match self.initial_state.get() {
            State::Maximized => w.maximize(t),
            State::Fullscreen => w.set_fullscreen(t, true),
            State::Minimized => w.minimize(t),
            _ => {}
        }
        if w.state().is_maximized() || w.state().is_fullscreen() {
            let restore = t
                .surface(root)
                .map(|s| s.restore_size())
                .unwrap_or_default();
            if !restore.is_empty() {
                w.state()
                    .set_restore_bounds(self.place_normal_window(t, &w, restore));
            } else {
                self.client_chooses_normal_size.set(true);
            }
        }
        if let Some(s) = t.surface_mut(root) {
            s.set_requested_position(None);
        }
        if matches!(w.role(), WindowRole::Capture | WindowRole::Picker) {
            manager.set_keyboard_grab(t, &w);
        } else if !w.state().is_minimized() {
            manager.activation().activate(t, Some(&w));
        }
        self.configured_content_bounds.set(w.content_bounds());
    }
    fn unmap_toplevel(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            self.release_transient_children(t);
            self.window.replace(Weak::new());
            if let Some(o) = self.window_observer.take() {
                w.remove_observer(o);
            }
            if let Some(m) = self.manager() {
                m.destroy_window(t, &w);
            }
        }
        self.reset_configure_state(t);
    }
    fn reset_configure_state(&self, t: &mut SurfaceHierarchy) {
        self.queue.borrow_mut().reset_configure_state();
        self.bounds_transition_target.set(None);
        self.initial_configure_sent.set(false);
        self.origin.set(Point::default());
        self.resize_edge.set(ResizeEdge::None);
        self.configured_content_bounds.set(Rect::default());
        self.bounds_transition_old_content.set(Size::default());
        self.client_chooses_normal_size.set(false);
        self.stop_awaiting_content(t);
    }
    fn waiting_for_bounds_content(&self) -> bool {
        self.window().and_then(|w| w.node()).is_some_and(|n| {
            n.with(|n| {
                n.behavior::<WindowAnimation>()
                    .is_some_and(|a| a.is_waiting_for_bounds_content())
            })
            .unwrap_or(false)
        })
    }
    fn start_content_timer(&self, t: &mut SurfaceHierarchy) {
        self.content_wait_generation
            .set(self.content_wait_generation.get().wrapping_add(1));
        if self.content_await_timer.start().is_err() {
            self.finish_awaiting_content(t);
        }
    }
    fn mark_bounds_content_ready(&self, t: &mut SurfaceHierarchy) {
        // A wait for subsurfaces keeps its deadline across later root commits.
        if !self.waiting_for_bounds_content() || !self.awaited_content.borrow().is_empty() {
            return;
        }
        self.stop_awaiting_content(t);
        let Some(root) = self.root_surface() else {
            return;
        };
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let observer: Rc<dyn SurfaceObserver> = this;
        let mut pending = vec![root];
        while let Some(surface) = pending.pop() {
            let children: Vec<_> = t
                .sub_surface_stack(surface)
                .unwrap_or_default()
                .iter()
                .map(|entry| entry.surface)
                .filter(|id| *id != surface)
                .collect();
            for child in children {
                pending.push(child);
                if t.moved_ahead_of_content(child)
                    && t.surface(child).is_some_and(|s| s.has_contents())
                {
                    if let Some(id) = t.add_surface_observer(child, &observer) {
                        self.awaited_content.borrow_mut().push((child, id));
                    }
                }
            }
        }
        if self.awaited_content.borrow().is_empty() {
            if let Some(n) = self.window().and_then(|w| w.node()) {
                n.with(|n| WindowAnimation::set_bounds_content_ready(n, true));
            }
        } else {
            self.start_content_timer(t);
        }
    }
    fn await_size_choice(&self, t: &mut SurfaceHierarchy) {
        if !self.content_await_timer.is_active() && self.waiting_for_bounds_content() {
            self.start_content_timer(t);
        }
    }
    fn finish_awaiting_content(&self, t: &mut SurfaceHierarchy) {
        self.stop_awaiting_content(t);
        let Some(w) = self.window() else {
            return;
        };
        if let Some(n) = w.node() {
            n.with(|n| WindowAnimation::set_bounds_content_ready(n, true));
        }
        if !self.scoped.get() {
            self.update_window_bounds_from_client(t);
            self.update_from_window_geometry(t);
        }
    }
    fn stop_awaiting_content(&self, t: &mut SurfaceHierarchy) {
        let awaited = std::mem::take(&mut *self.awaited_content.borrow_mut());
        for (surface, observer) in awaited {
            t.remove_surface_observer(surface, observer);
        }
        self.content_await_timer.stop();
        self.content_wait_generation
            .set(self.content_wait_generation.get().wrapping_add(1));
    }
    fn remove_awaited_surface(&self, t: &mut SurfaceHierarchy, id: SurfaceId) -> bool {
        let entry = {
            let mut awaited = self.awaited_content.borrow_mut();
            awaited
                .iter()
                .position(|(surface, _)| *surface == id)
                .map(|i| awaited.remove(i))
        };
        if let Some((surface, observer)) = entry {
            t.remove_surface_observer(surface, observer);
            true
        } else {
            false
        }
    }
}
impl SurfaceObserver for ShellSurface {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.root_surface() != Some(id) {
            self.remove_awaited_surface(t, id);
            return;
        }
        self.stop_awaiting_content(t);
        if let Some(o) = self.observer.take() {
            t.remove_surface_observer(id, o);
        }
        self.surface.set(None);
        self.detach_transient_relationships(t);
        self.unmap_toplevel(t);
    }
    fn on_surface_commit_requested(
        &self,
        _: &mut SurfaceHierarchy,
        id: SurfaceId,
    ) -> Option<InstallRoleState> {
        if self.root_surface() != Some(id) || !self.has_role() || self.retired.get() {
            return None;
        }
        let state = self.queue.borrow_mut().snapshot_commit();
        let weak = self.this.clone();
        Some(Box::new(move |_, id| {
            if let Some(s) = weak
                .upgrade()
                .filter(|s| !s.retired.get() && s.root_surface() == Some(id) && s.has_role())
            {
                s.committed.set(Some(state));
            }
        }))
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.root_surface() != Some(id) {
            if !t.moved_ahead_of_content(id)
                && self.remove_awaited_surface(t, id)
                && self.awaited_content.borrow().is_empty()
            {
                self.finish_awaiting_content(t);
            }
            return;
        }
        if self.role() != Role::Toplevel || self.retired.get() {
            return;
        }
        let Some(committed) = self.committed.take() else {
            return;
        };
        self.scope(t, false, |t| {
            self.apply_committed_state(t, committed);
            if committed.decoration_removal {
                if let Some(w) = self.window() {
                    w.set_decorated(t, self.decoration_mode() == DecorationMode::ServerSide);
                    self.needs_configure.set(true);
                }
            }
            let has = t.surface(id).is_some_and(|s| s.has_contents());
            let Some(w) = self.window() else {
                if !has {
                    if !self.initial_configure_sent.replace(true) {
                        self.initial_output.set(if self.is_position_managed() {
                            self.manager()
                                .map(|m| m.output_bounds())
                                .unwrap_or_default()
                        } else {
                            Rect::default()
                        });
                        self.configure(t);
                    }
                } else {
                    self.map_toplevel(t);
                }
                return;
            };
            if !has {
                self.unmap_toplevel(t);
                return;
            }
            let Some(surface) = t.surface(id) else {
                return;
            };
            let old = self.bounds_transition_old_content.get();
            let resized = old.is_empty() || surface.content_size() != old;
            let ack = committed.acknowledged_configure;
            let acknowledged = self.configure_callback.borrow().is_none()
                || ack.is_some_and(|a| {
                    (a.size.is_empty() || a.size == w.content_bounds().size())
                        && a.state_type == w.presented_state_type()
                });
            let new_content = surface.last_commit_attached_buffer() || !old.is_empty();
            if acknowledged && new_content && resized {
                self.mark_bounds_content_ready(t);
            } else if acknowledged && ack.is_some_and(|a| a.size.is_empty()) {
                self.await_size_choice(t);
            }
        });
    }
}
impl WindowObserver for ShellSurface {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        if self.window().is_none_or(|x| x.id() != w.id()) {
            return;
        }
        let new = w.content_bounds();
        let old = self.configured_content_bounds.replace(new);
        if new.size() != old.size()
            && !self.applying_client_bounds.get()
            && self.configure_callback.borrow().is_some()
        {
            let delta = new.top_left() - old.top_left();
            self.origin.set(self.origin.get() - delta);
            let mut queue = self.queue.borrow_mut();
            queue.pending_origin_accumulator = queue.pending_origin_accumulator + delta;
            drop(queue);
            self.configure(t);
        }
        self.update_from_window_geometry(t);
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update_from_window_geometry(t);
        self.configure(t);
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.configure(t);
    }
    fn on_window_resizing_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.configure(t);
    }
    fn on_window_hidden_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.configure(t);
    }
    fn on_window_desk_hidden_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.configure(t);
    }
    fn on_window_state_type_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: State) {
        if w.is_dragged() && w.state().is_normal() {
            self.client_chooses_normal_size.set(false);
        }
        let size = w.content_bounds().size();
        let target = w.presented_state_type();
        if !self
            .bounds_transition_target
            .get()
            .is_some_and(|s| s.size == size && s.state_type == target)
        {
            self.bounds_transition_target.set(Some(ConfigureState {
                size,
                state_type: target,
                ..Default::default()
            }));
            let content = self
                .root_surface()
                .and_then(|id| t.surface(id))
                .map(|s| s.content_size())
                .unwrap_or_default();
            self.bounds_transition_old_content.set(
                if size != self.visible_bounds(t).size() && size != content {
                    content
                } else {
                    Size::default()
                },
            );
            self.stop_awaiting_content(t);
            if let Some(n) = w.node() {
                n.with(|n| {
                    WindowAnimation::set_bounds_content_ready(
                        n,
                        self.configure_callback.borrow().is_none(),
                    )
                });
            }
            if w.state().is_snapped() && self.waiting_for_bounds_content() {
                self.start_content_timer(t);
            }
        }
        self.configure(t);
    }
    fn on_window_destroying(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.window.replace(Weak::new());
        if let Some(o) = self.window_observer.take() {
            w.remove_observer(o);
        }
        self.reset_configure_state(t);
    }
}
impl Drop for ShellSurface {
    fn drop(&mut self) {
        self.content_await_timer.stop();
        let awaited = std::mem::take(self.awaited_content.get_mut());
        let manager = self.manager.clone();
        let surface = self.surface.take();
        let observer = self.observer.take();
        let role = self.role.get();
        let window = self.window.borrow().upgrade();
        let window_observer = self.window_observer.take();
        let parent = self.transient_parent.get_mut().upgrade();
        if let Some(parent) = &parent {
            parent
                .transient_children
                .borrow_mut()
                .retain(|p| !p.ptr_eq(&self.this));
        }
        let children: Vec<_> = self
            .transient_children
            .get_mut()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        self.dispatcher.mutate_when_idle(move |t| {
            for (surface, observer) in awaited {
                t.remove_surface_observer(surface, observer);
            }
            for child in children {
                child.link_transient_parent(t, parent.as_ref());
            }
            if let Some(id) = surface {
                if let Some(o) = observer {
                    t.remove_surface_observer(id, o);
                }
                if role != Role::None {
                    t.set_has_other_role(id, false);
                }
            }
            if let Some(w) = window {
                if let Some(o) = window_observer {
                    w.remove_observer(o);
                }
                if let Some(m) = manager.upgrade() {
                    m.destroy_window(t, &w);
                }
            }
        });
    }
}
