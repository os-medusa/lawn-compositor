// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_output.cc,
// wayland_display_observer.cc, output_metrics.cc, wayland_display_output.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Actual v4 output bindings retain the source selected-mode metrics and
//! per-client surface membership. Global removal is delayed three seconds
//! and old resources become inert. XDG output/color/capture adapters follow.
use super::{
    ProtocolState,
    color_management::{ColorOutputState, Feedback},
    wl_compositor::SurfaceResources,
};
use crate::render::color_description::ColorDescription;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputTransform, Subpixel},
        sub_surface::SurfaceId,
    },
    render::presentation::PresentationOutput,
    wayland::{resource_reference::ResourceReference, server::Server},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{PointF, Rect, SizeF},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    io,
    rc::{Rc, Weak},
    time::Duration,
};
use wayland_protocols::xdg::xdg_output::zv1::server::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::{wl_output, wl_surface},
};

pub const WL_OUTPUT_VERSION: u32 = 4;
const REMOVED_LIFETIME: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutputId(u64);
impl OutputId {
    /// Read-only incarnation within this compositor/output registry. This is
    /// neither a wl_registry advertised name nor a client object ID.
    pub(crate) fn incarnation(self) -> u64 {
        self.0
    }
}
#[derive(Clone, Copy)]
pub struct OutputData(OutputId);
struct Binding {
    sequence: u64,
    reference: ResourceReference,
    resource: WlWeak<wl_output::WlOutput>,
    members: RefCell<BTreeMap<SurfaceId, WlWeak<wl_surface::WlSurface>>>,
    extensions: RefCell<Vec<(ObjectId, WlWeak<zxdg_output_v1::ZxdgOutputV1>)>>,
}
struct OutputState {
    capture: Rc<crate::compositor::capture_source::CaptureSource>,
    color: Rc<ColorOutputState>,
    metrics: RefCell<Output>,
    active: Cell<bool>,
    global: GlobalId,
    bindings: RefCell<HashMap<ObjectId, Rc<Binding>>>,
    removal: Cell<Option<u64>>,
    event_loop: Weak<EventLoop>,
}
impl OutputState {
    fn ordered_bindings(&self) -> Vec<Rc<Binding>> {
        let mut bindings = self.bindings.borrow().values().cloned().collect::<Vec<_>>();
        bindings.sort_by_key(|binding| binding.sequence);
        bindings
    }
}
impl Drop for OutputState {
    fn drop(&mut self) {
        if let (Some(id), Some(ev)) = (self.removal.take(), self.event_loop.upgrade()) {
            ev.stop_timer(id);
        }
    }
}
#[derive(Default)]
struct RegistryState {
    next: u64,
    next_binding: u64,
    outputs: BTreeMap<OutputId, Rc<OutputState>>,
    color_feedback: Vec<(ObjectId, Weak<Feedback>)>,
}
#[derive(Clone, Default)]
pub struct OutputRegistry(
    Rc<RefCell<RegistryState>>,
    Rc<lawn_toolkit::base::signal::Signal<OutputId>>,
    Rc<lawn_toolkit::base::signal::Signal<()>>,
);
impl OutputRegistry {
    fn get(&self, id: OutputId) -> Option<Rc<OutputState>> {
        self.0.borrow().outputs.get(&id).cloned()
    }
    pub fn create(
        &self,
        handle: &DisplayHandle,
        metrics: Output,
        event_loop: &Rc<EventLoop>,
    ) -> OutputId {
        let mut registry = self.0.borrow_mut();
        registry.next = registry
            .next
            .checked_add(1)
            .expect("output identity exhaustion");
        let id = OutputId(registry.next);
        let global = handle.create_global::<ProtocolState, wl_output::WlOutput, _>(
            WL_OUTPUT_VERSION,
            OutputData(id),
        );
        registry.outputs.insert(
            id,
            Rc::new(OutputState {
                capture: Rc::new(crate::compositor::capture_source::CaptureSource {
                    output: RefCell::new(metrics.clone()),
                    ..Default::default()
                }),
                color: Rc::new(ColorOutputState {
                    description: metrics.color_description.into(),
                    active: true.into(),
                    ..Default::default()
                }),
                metrics: RefCell::new(metrics),
                active: Cell::new(true),
                global,
                bindings: RefCell::default(),
                removal: Cell::new(None),
                event_loop: Rc::downgrade(event_loop),
            }),
        );
        drop(registry);
        self.2.emit(());
        self.notify_preferred_output_color(false);
        id
    }
    pub fn metrics(&self, id: OutputId) -> Option<Output> {
        let output = self.get(id)?;
        if !output.active.get() {
            return None;
        }
        let metrics = output.metrics.borrow().clone();
        Some(metrics)
    }
    pub fn update(&self, server: &Server<ProtocolState>, id: OutputId, metrics: Output) -> bool {
        let Some(output) = self.get(id).filter(|o| o.active.get()) else {
            return false;
        };
        let geometry_changed = {
            let current = output.metrics.borrow();
            current.name != metrics.name
                || current.display_id != metrics.display_id
                || current.logical_bounds() != metrics.logical_bounds()
                || current.scale != metrics.scale
                || current.transform != metrics.transform
        };
        output.capture.output.replace(metrics.clone());
        *output.metrics.borrow_mut() = metrics.clone();
        if geometry_changed {
            self.2.emit(());
        }
        if output.color.description.replace(metrics.color_description) != metrics.color_description
        {
            output.color.changed.emit(());
        }
        self.notify_preferred_output_color(false);
        // Capture owner observes all source metric changes, not only size.
        output.capture.changed.emit(());
        for binding in output.ordered_bindings() {
            send_metrics(server, &output, &binding, false);
        }
        true
    }
    /// The source global references its mutable Output model. Discovery changes
    /// only the internal display identity, not any wl_output wire metrics.
    pub(crate) fn set_display_id(&self, id: OutputId, display_id: &str) -> bool {
        let Some(output) = self.get(id).filter(|o| o.active.get()) else {
            return false;
        };
        let changed = {
            let mut metrics = output.metrics.borrow_mut();
            if metrics.display_id == display_id {
                false
            } else {
                metrics.display_id = display_id.to_owned();
                true
            }
        };
        if changed {
            self.2.emit(());
        }
        true
    }
    pub fn update_membership(
        &self,
        id: OutputId,
        dispatcher: &SurfaceDispatcher,
        resources: &SurfaceResources,
    ) {
        let Some(output) = self.get(id).filter(|o| o.active.get()) else {
            return;
        };
        for binding in output.ordered_bindings() {
            update_membership(&output, &binding, dispatcher, resources);
        }
        self.notify_preferred_output_color(true);
    }
    pub fn update_moved_membership(
        &self,
        id: OutputId,
        dispatcher: &SurfaceDispatcher,
        resources: &SurfaceResources,
        moved: &[SurfaceId],
    ) {
        let Some(output) = self.get(id).filter(|o| o.active.get()) else {
            return;
        };
        for binding in output.ordered_bindings() {
            binding
                .members
                .borrow_mut()
                .retain(|_, resource| resource.upgrade().is_ok());
            for id in moved {
                let Some(surface) = resources.resource_for_surface(*id) else {
                    continue;
                };
                let Ok(resource) = binding.resource.upgrade() else {
                    continue;
                };
                let Some(owner) = resource.client() else {
                    continue;
                };
                if !surface.client().is_some_and(|c| c.id() == owner.id()) {
                    continue;
                }
                let visible = shows_on(dispatcher, *id, output.metrics.borrow().logical_bounds());
                let mut members = binding.members.borrow_mut();
                let had = members.contains_key(id);
                if visible && !had {
                    members.insert(*id, surface.downgrade());
                    surface.enter(&resource);
                } else if !visible && had {
                    members.remove(id);
                    surface.leave(&resource);
                }
            }
        }
        self.notify_preferred_output_color(true);
    }
    pub fn remove(&self, handle: &DisplayHandle, id: OutputId) -> io::Result<bool> {
        let Some(output) = self.get(id) else {
            return Ok(false);
        };
        if !output.active.get() {
            return Ok(false);
        }
        let event_loop = output
            .event_loop
            .upgrade()
            .ok_or(io::ErrorKind::NotConnected)?;
        let weak = Rc::downgrade(&self.0);
        let weak_handle = handle.backend_handle().downgrade();
        let timer = event_loop.start_timer(REMOVED_LIFETIME, false, move |_| {
            if let Some(registry) = weak.upgrade() {
                let state = registry.borrow_mut().outputs.remove(&id);
                if let Some(state) = state {
                    state.removal.set(None);
                    if let Some(handle) = weak_handle.upgrade() {
                        DisplayHandle::from(handle)
                            .remove_global::<ProtocolState>(state.global.clone());
                    }
                }
            }
        })?;
        output.removal.set(Some(timer));
        output.active.set(false);
        self.2.emit(());
        output.color.active.set(false);
        self.notify_preferred_output_color(false);
        output.capture.active.set(false);
        output.capture.changed.emit(());
        for binding in output.ordered_bindings() {
            if let Ok(resource) = binding.resource.upgrade() {
                for (_, surface) in std::mem::take(&mut *binding.members.borrow_mut()) {
                    if let Ok(surface) = surface.upgrade() {
                        surface.leave(&resource);
                    }
                }
            }
        }
        handle.disable_global::<ProtocolState>(output.global.clone());
        self.1.emit(id);
        Ok(true)
    }
    pub(super) fn color_output_from_resource(
        &self,
        resource: &wl_output::WlOutput,
    ) -> Option<Rc<ColorOutputState>> {
        let output = self.get(resource.data::<OutputData>()?.0)?;
        output
            .bindings
            .borrow()
            .get(&resource.id())
            .filter(|b| b.reference.identifies(resource))?;
        Some(output.color.clone())
    }
    pub(super) fn add_color_feedback(&self, id: ObjectId, feedback: &Rc<Feedback>) {
        self.0
            .borrow_mut()
            .color_feedback
            .push((id, Rc::downgrade(feedback)));
    }
    pub(super) fn remove_color_feedback(&self, id: &ObjectId) {
        self.0
            .borrow_mut()
            .color_feedback
            .retain(|(key, _)| key != id);
    }
    pub(super) fn active_color_outputs(&self) -> Vec<(Rect, ColorDescription)> {
        self.0
            .borrow()
            .outputs
            .values()
            .filter(|o| o.active.get())
            .map(|o| {
                (
                    o.metrics.borrow().logical_bounds(),
                    o.color.description.get(),
                )
            })
            .collect()
    }
    fn notify_preferred_output_color(&self, geometry_only: bool) {
        let feedbacks = self
            .0
            .borrow()
            .color_feedback
            .iter()
            .filter_map(|(_, feedback)| feedback.upgrade())
            .collect::<Vec<_>>();
        if feedbacks.is_empty() {
            return;
        }
        let outputs = self.active_color_outputs();
        for feedback in feedbacks {
            feedback.notify(&outputs, geometry_only);
        }
    }
    pub fn capture_source(
        &self,
        resource: &wl_output::WlOutput,
    ) -> Option<Rc<crate::compositor::capture_source::CaptureSource>> {
        let output = self.get(resource.data::<OutputData>()?.0)?;
        output
            .bindings
            .borrow()
            .get(&resource.id())
            .filter(|b| b.reference.identifies(resource))?;
        Some(output.capture.clone())
    }
    pub(super) fn active_id_from_resource(
        &self,
        resource: &wl_output::WlOutput,
    ) -> Option<OutputId> {
        let id = resource.data::<OutputData>()?.0;
        self.active_binding(resource, id).map(|_| id)
    }
    pub(super) fn id_by_name(&self, name: &str) -> Option<OutputId> {
        self.0
            .borrow()
            .outputs
            .iter()
            .find(|(_, output)| output.active.get() && output.metrics.borrow().name == name)
            .map(|(id, _)| *id)
    }
    /// Read-side identity proof: an ambiguous active name is not a mapping.
    fn unique_active(&self, name: &str) -> Option<(OutputId, Rc<OutputState>)> {
        let registry = self.0.borrow();
        let mut matching = registry
            .outputs
            .iter()
            .filter(|(_, output)| output.active.get() && output.metrics.borrow().name == name);
        let (id, output) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some((*id, output.clone()))
    }
    pub(super) fn unique_active_output_id(&self, name: &str) -> Option<OutputId> {
        self.unique_active(name).map(|(id, _)| id)
    }
    pub(super) fn unique_active_output(&self, name: &str) -> Option<(OutputId, Output)> {
        let (id, output) = self.unique_active(name)?;
        Some((id, output.metrics.borrow().clone()))
    }
    /// Notify only live mapping changes; color, membership and identical
    /// metric updates do not invalidate ordinary resting geometry.
    pub(super) fn on_geometry_changed(
        &self,
        changed: impl Fn(()) + 'static,
    ) -> lawn_toolkit::base::signal::Subscription {
        self.2.connect(changed)
    }
    pub(super) fn active_output_count(&self) -> usize {
        self.0
            .borrow()
            .outputs
            .values()
            .filter(|o| o.active.get())
            .count()
    }
    pub(super) fn on_removed(
        &self,
        f: impl Fn(OutputId) + 'static,
    ) -> lawn_toolkit::base::signal::Subscription {
        self.1.connect(f)
    }
    fn active_binding(
        &self,
        resource: &wl_output::WlOutput,
        id: OutputId,
    ) -> Option<Rc<OutputState>> {
        let output = self.get(id)?;
        if !output.active.get()
            || !output
                .bindings
                .borrow()
                .get(&resource.id())
                .is_some_and(|b| b.reference.identifies(resource))
        {
            return None;
        }
        Some(output)
    }
    pub fn output_name_from_resource(&self, resource: &wl_output::WlOutput) -> Option<String> {
        let output = self.active_binding(resource, resource.data::<OutputData>()?.0)?;
        Some(output.metrics.borrow().name.clone())
    }
    pub fn for_each_output_binding(
        &self,
        client: &ClientId,
        presentation: &Rc<PresentationOutput>,
        mut callback: impl FnMut(wl_output::WlOutput),
    ) {
        let outputs = self
            .0
            .borrow()
            .outputs
            .values()
            .filter(|o| o.active.get())
            .cloned()
            .collect::<Vec<_>>();
        let mut bindings = Vec::new();
        for output in outputs {
            if !Rc::ptr_eq(&output.metrics.borrow().presentation, presentation) {
                continue;
            }
            for binding in output.ordered_bindings() {
                if let Ok(resource) = binding.resource.upgrade() {
                    if resource.client().is_some_and(|c| c.id() == *client) {
                        bindings.push((binding.sequence, resource));
                    }
                }
            }
        }
        // Original wl_client_for_each_resource order, including multiple
        // bindings of the same output or shared presentation identity.
        bindings.sort_by_key(|(sequence, _)| *sequence);
        for (_, resource) in bindings {
            callback(resource);
        }
    }
    pub(super) fn clear(&self) {
        let outputs = std::mem::take(&mut self.0.borrow_mut().outputs);
        let had_active = outputs.values().any(|output| output.active.get());
        // Source destroyState: retained color/capture references must become
        // inert even when the display is destroyed without individual output
        // withdrawals. Seal every output before notifying any observer.
        let retired = outputs
            .values()
            .filter_map(|output| {
                output.active.set(false);
                output.color.active.set(false);
                output
                    .capture
                    .active
                    .replace(false)
                    .then(|| output.capture.clone())
            })
            .collect::<Vec<_>>();
        // Cancel outstanding removal timers and release bindings first.
        drop(outputs);
        if had_active {
            self.2.emit(());
        }
        for capture in retired {
            capture.changed.emit(());
        }
    }
    pub fn contains(&self, id: OutputId) -> bool {
        self.get(id).is_some()
    }
}
fn subpixel(value: Subpixel) -> wl_output::Subpixel {
    match value {
        Subpixel::Unknown => wl_output::Subpixel::Unknown,
        Subpixel::None => wl_output::Subpixel::None,
        Subpixel::HorizontalRgb => wl_output::Subpixel::HorizontalRgb,
        Subpixel::HorizontalBgr => wl_output::Subpixel::HorizontalBgr,
        Subpixel::VerticalRgb => wl_output::Subpixel::VerticalRgb,
        Subpixel::VerticalBgr => wl_output::Subpixel::VerticalBgr,
    }
}
fn transform(value: OutputTransform) -> wl_output::Transform {
    match value {
        OutputTransform::Normal => wl_output::Transform::Normal,
        OutputTransform::Rotate90 => wl_output::Transform::_90,
        OutputTransform::Rotate180 => wl_output::Transform::_180,
        OutputTransform::Rotate270 => wl_output::Transform::_270,
    }
}
fn send_metrics(
    server: &Server<ProtocolState>,
    output: &OutputState,
    binding: &Binding,
    initial: bool,
) {
    if !output.active.get() {
        return;
    }
    let Ok(resource) = binding.resource.upgrade() else {
        return;
    };
    let Some(client) = resource.client() else {
        return;
    };
    if server.is_client_destroyed(&client.id()) {
        return;
    }
    let metrics = output.metrics.borrow().clone();
    let pos = (PointF::from(metrics.position - server.output_origin(&client.id()))
        * server.client_scale(&client.id()))
    .to_point();
    resource.geometry(
        pos.x,
        pos.y,
        metrics.physical_size_mm.width,
        metrics.physical_size_mm.height,
        subpixel(metrics.subpixel),
        metrics.make.clone(),
        metrics.model.clone(),
        transform(metrics.transform),
    );
    let mut mode = wl_output::Mode::Current;
    if metrics.preferred {
        mode |= wl_output::Mode::Preferred;
    }
    resource.mode(
        mode,
        metrics.pixel_size.width,
        metrics.pixel_size.height,
        metrics.refresh_milli_hz,
    );
    if resource.version() >= 2 {
        resource.scale(metrics.scale.integer_scale());
    }
    if initial && resource.version() >= 4 {
        resource.name(metrics.name.clone());
        resource.description(if metrics.description.is_empty() {
            metrics.model.clone()
        } else {
            metrics.description.clone()
        });
    }
    for (_, extension) in binding.extensions.borrow().clone() {
        if let Ok(extension) = extension.upgrade() {
            send_xdg(server, output, binding, &extension, false);
        }
    }
    done(binding);
}
fn done(binding: &Binding) {
    if let Ok(resource) = binding.resource.upgrade() {
        if resource.version() >= 2 {
            resource.done();
        }
    }
}
fn send_xdg(
    server: &Server<ProtocolState>,
    output: &OutputState,
    binding: &Binding,
    resource: &zxdg_output_v1::ZxdgOutputV1,
    initial: bool,
) {
    if !output.active.get() {
        return;
    }
    let Some(client) = resource.client() else {
        return;
    };
    let Ok(core) = binding.resource.upgrade() else {
        return;
    };
    if server.is_client_destroyed(&client.id()) {
        return;
    }
    let metrics = output.metrics.borrow().clone();
    let scale = server.client_scale(&client.id());
    let position =
        (PointF::from(metrics.position - server.output_origin(&client.id())) * scale).to_point();
    let size = (SizeF::from(metrics.logical_size()) * scale).to_size();
    resource.logical_position(position.x, position.y);
    resource.logical_size(size.width, size.height);
    if initial && resource.version() >= 2 {
        resource.name(metrics.name.clone());
        resource.description(metrics.model.clone());
    }
    // The v3 extension uses wl_output.done, except v1 has no delimiter.
    if resource.version() < 3 || core.version() < 2 {
        resource.done();
    }
}
fn shows_on(dispatcher: &SurfaceDispatcher, id: SurfaceId, bounds: Rect) -> bool {
    dispatcher.read(|tree| {
        let Some(surface) = tree.surface(id) else {
            return false;
        };
        !surface.content_size().is_empty()
            && tree
                .surface_node(id)
                .and_then(|node| {
                    node.with(|n| {
                        n.is_effectively_visible() && n.absolute_geometry().intersects(bounds)
                    })
                })
                .unwrap_or(false)
    })
}
fn update_membership(
    output: &OutputState,
    binding: &Binding,
    dispatcher: &SurfaceDispatcher,
    resources: &SurfaceResources,
) {
    if !output.active.get() {
        return;
    }
    let Ok(resource) = binding.resource.upgrade() else {
        return;
    };
    let Some(client) = resource.client() else {
        return;
    };
    let mut previous = std::mem::take(&mut *binding.members.borrow_mut());
    let bounds = output.metrics.borrow().logical_bounds();
    let mut members = BTreeMap::new();
    for id in resources.surfaces() {
        let Some(surface) = resources.resource_for_surface(id) else {
            continue;
        };
        if surface.client().is_some_and(|c| c.id() == client.id())
            && shows_on(dispatcher, id, bounds)
        {
            if previous.remove(&id).is_none() {
                surface.enter(&resource);
            }
            members.insert(id, surface.downgrade());
        }
    }
    for (_, surface) in previous {
        if let Ok(surface) = surface.upgrade() {
            surface.leave(&resource);
        }
    }
    *binding.members.borrow_mut() = members;
}
impl GlobalDispatch<wl_output::WlOutput, OutputData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_output::WlOutput>,
        data: &OutputData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(resource, *data);
        let Some(output) = state.outputs.get(data.0) else {
            return;
        };
        let sequence = {
            let mut registry = state.outputs.0.borrow_mut();
            registry.next_binding = registry
                .next_binding
                .checked_add(1)
                .expect("output binding identity exhaustion");
            registry.next_binding
        };
        let binding = Rc::new(Binding {
            sequence,
            reference: ResourceReference::new(&resource),
            resource: resource.downgrade(),
            members: RefCell::default(),
            extensions: RefCell::default(),
        });
        output
            .bindings
            .borrow_mut()
            .insert(resource.id(), binding.clone());
        if let Some(server) = state.server() {
            send_metrics(&server, &output, &binding, true);
        }
        update_membership(&output, &binding, &state.surfaces, &state.surface_resources);
    }
}
impl Dispatch<wl_output::WlOutput, OutputData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_output::WlOutput,
        _: wl_output::Request,
        _: &OutputData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_output::WlOutput, data: &OutputData) {
        if let Some(output) = state.outputs.get(data.0) {
            output.bindings.borrow_mut().remove(&resource.id());
        }
        state.check_passive_shell_output_lifetimes();
    }
}

pub const XDG_OUTPUT_MANAGER_VERSION: u32 = 3;
#[derive(Clone)]
pub struct XdgOutputData(Option<(OutputId, ObjectId)>);
pub fn create_xdg_output_manager_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, zxdg_output_manager_v1::ZxdgOutputManagerV1, _>(
        XDG_OUTPUT_MANAGER_VERSION,
        (),
    )
}
impl GlobalDispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &zxdg_output_manager_v1::ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_output_manager_v1::Request::GetXdgOutput { id, output } = request {
            let binding = output.data::<OutputData>().and_then(|data| {
                let actual = state.outputs.get(data.0)?;
                let binding = actual.bindings.borrow().get(&output.id()).cloned()?;
                if !binding.reference.identifies(&output) {
                    return None;
                }
                Some((data.0, actual, binding))
            });
            let data = XdgOutputData(binding.as_ref().map(|(id, _, _)| (*id, output.id())));
            let resource = init.init(id, data);
            if let Some((_, actual, binding)) = binding {
                binding
                    .extensions
                    .borrow_mut()
                    .push((resource.id(), resource.downgrade()));
                if let Some(server) = state.server() {
                    send_xdg(&server, &actual, &binding, &resource, true);
                    done(&binding);
                }
            }
        }
    }
}
impl Dispatch<zxdg_output_v1::ZxdgOutputV1, XdgOutputData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &zxdg_output_v1::ZxdgOutputV1,
        _: zxdg_output_v1::Request,
        _: &XdgOutputData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &zxdg_output_v1::ZxdgOutputV1,
        data: &XdgOutputData,
    ) {
        if let Some((id, core)) = &data.0 {
            if let Some(output) = state.outputs.get(*id) {
                if let Some(binding) = output.bindings.borrow().get(core).cloned() {
                    binding
                        .extensions
                        .borrow_mut()
                        .retain(|(id, _)| *id != resource.id());
                }
            }
        }
    }
}
