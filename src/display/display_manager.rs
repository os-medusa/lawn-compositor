// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/display_manager.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    display_transform::DisplayTransform, display_types::*, mirror_transform::MirrorTransform,
};
use lawn_toolkit::base::{
    auto_reset::ScopeGuard,
    geometry::{Point, PointF, Rect, RectF, Size, SizeF, round_to_int},
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
};
fn set_error(
    target: Option<&mut DisplayError>,
    code: DisplayErrorCode,
    message: &str,
    displays: Vec<DisplayId>,
) {
    if let Some(target) = target {
        *target = DisplayError {
            code,
            message: message.into(),
            affected_displays: displays,
        };
    }
}
fn contains_half_open(bounds: Rect, point: PointF) -> bool {
    point.x >= f64::from(bounds.x())
        && point.y >= f64::from(bounds.y())
        && point.x < f64::from(bounds.right())
        && point.y < f64::from(bounds.bottom())
}
fn intersection_area(left: Rect, right: Rect) -> i64 {
    let intersection = left.intersected(right);
    if intersection.is_empty() {
        0
    } else {
        intersection.size().area()
    }
}
fn pixel_center(rect: Rect) -> PointF {
    let right = i64::from(rect.x()) + i64::from(rect.width()) - 1;
    let bottom = i64::from(rect.y()) + i64::from(rect.height()) - 1;
    PointF::new(
        ((i64::from(rect.x()) + right) / 2) as f64,
        ((i64::from(rect.y()) + bottom) / 2) as f64,
    )
}
fn fitted_inside(size: SizeF, bounds: SizeF) -> SizeF {
    if size.width == 0. || size.height == 0. {
        return bounds;
    }
    let width = bounds.height * size.width / size.height;
    if width <= bounds.width {
        SizeF::new(width, bounds.height)
    } else {
        SizeF::new(bounds.width, bounds.width * size.height / size.width)
    }
}
fn squared_distance(bounds: Rect, point: PointF) -> f64 {
    let x = point
        .x
        .clamp(f64::from(bounds.x()), f64::from(bounds.right()) - 1.);
    let y = point
        .y
        .clamp(f64::from(bounds.y()), f64::from(bounds.bottom()) - 1.);
    let dx = point.x - x;
    let dy = point.y - y;
    dx * dx + dy * dy
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DestinationMapping {
    pub logical_bounds: Rect,
    pub native_content: Rect,
    pub render_scale: f64,
    pub rotation: DisplayRotation,
}
impl DestinationMapping {
    pub fn transform(self) -> MirrorTransform {
        MirrorTransform::new(self.logical_bounds, self.native_content, self.rotation)
    }
}
#[derive(Default)]
pub struct DisplayManager {
    publishing: Cell<bool>,
    publisher: RefCell<Option<Rc<dyn Fn()>>>,
    hardware: RefCell<Option<HardwareSnapshot>>,
    applied: RefCell<Option<AppliedConfiguration>>,
    pub display_change_started: Signal<()>,
    pub displays_changed: Signal<(u64, u64)>,
}
impl DisplayManager {
    pub fn hardware(&self) -> Option<HardwareSnapshot> {
        self.hardware.borrow().clone()
    }
    pub(crate) fn hardware_identity_matches(&self, instance: &str, seat: &str) -> bool {
        self.hardware.borrow().as_ref().is_some_and(|hardware| {
            hardware.compositor_instance_id == instance && hardware.seat_id == seat
        })
    }
    pub fn applied(&self) -> Option<AppliedConfiguration> {
        self.applied.borrow().clone()
    }
    /// Read the current applied logical geometry without cloning physical
    /// modes, capabilities or preferences into a placement observer.
    pub(crate) fn read_applied_geometry<R>(
        &self,
        read: impl FnOnce(&str, &str, u64, u64, &[LogicalDisplay]) -> R,
    ) -> Option<R> {
        let hardware = self.hardware.borrow();
        let hardware = hardware.as_ref()?;
        let applied = self.applied.borrow();
        let applied = applied.as_ref()?;
        if hardware.compositor_instance_id != applied.compositor_instance_id
            || hardware.topology_generation != applied.topology_generation
        {
            return None;
        }
        Some(read(
            &hardware.compositor_instance_id,
            &hardware.seat_id,
            hardware.topology_generation,
            applied.revision,
            &applied.logical_displays,
        ))
    }
    pub fn set_publisher(&self, publisher: Option<Rc<dyn Fn()>>) {
        self.publisher.replace(publisher);
    }
    pub fn is_publishing(&self) -> bool {
        self.publishing.get()
    }
    fn publish(&self) {
        let publisher = self.publisher.borrow().clone();
        if let Some(publisher) = publisher {
            publisher();
        }
    }
    pub fn install_hardware(
        &self,
        snapshot: HardwareSnapshot,
        error: Option<&mut DisplayError>,
    ) -> bool {
        if self.is_publishing() {
            set_error(
                error,
                DisplayErrorCode::Busy,
                "Display publication is in progress",
                vec![],
            );
            return false;
        }
        let previous = self.publishing.replace(true);
        let _guard = ScopeGuard::new(|| self.publishing.set(previous));
        if !snapshot.is_valid() {
            set_error(
                error,
                DisplayErrorCode::Unavailable,
                "The hardware snapshot is invalid",
                vec![],
            );
            return false;
        }
        if self.hardware.borrow().as_ref().is_some_and(|hardware| {
            snapshot.compositor_instance_id == hardware.compositor_instance_id
                && snapshot.topology_generation <= hardware.topology_generation
        }) {
            set_error(
                error,
                DisplayErrorCode::StaleConfiguration,
                "The hardware snapshot generation did not advance",
                vec![],
            );
            return false;
        }
        self.display_change_started.emit(());
        let generation = snapshot.topology_generation;
        let instance = snapshot.compositor_instance_id.clone();
        self.hardware.replace(Some(snapshot));
        if self.applied.borrow().as_ref().is_some_and(|applied| {
            applied.compositor_instance_id != instance || applied.topology_generation != generation
        }) {
            self.applied.replace(None);
        }
        self.publish();
        let revision = self.applied.borrow().as_ref().map_or(0, |a| a.revision);
        self.displays_changed.emit((generation, revision));
        true
    }
    pub fn record_hdr_preference(&self, id: &DisplayId, enabled: bool) {
        let updated = {
            let mut applied = self.applied.borrow_mut();
            let Some(applied) = applied.as_mut() else {
                return;
            };
            let Some(display) = applied
                .physical_displays
                .iter_mut()
                .find(|display| &display.session_id == id && display.color.hdr != enabled)
            else {
                return;
            };
            display.color.hdr = enabled;
            applied.revision = applied.revision.wrapping_add(1);
            (applied.topology_generation, applied.revision)
        };
        let previous = self.publishing.replace(true);
        let _guard = ScopeGuard::new(|| self.publishing.set(previous));
        self.displays_changed.emit(updated);
    }
    pub fn install_applied(
        &self,
        configuration: AppliedConfiguration,
        error: Option<&mut DisplayError>,
    ) -> bool {
        if self.is_publishing() {
            set_error(
                error,
                DisplayErrorCode::Busy,
                "Display publication is in progress",
                vec![],
            );
            return false;
        }
        let previous = self.publishing.replace(true);
        let _guard = ScopeGuard::new(|| self.publishing.set(previous));
        if self.hardware.borrow().as_ref().is_none_or(|hardware| {
            configuration.compositor_instance_id != hardware.compositor_instance_id
                || configuration.topology_generation != hardware.topology_generation
        }) || self
            .applied
            .borrow()
            .as_ref()
            .is_some_and(|applied| configuration.revision <= applied.revision)
        {
            set_error(
                error,
                DisplayErrorCode::StaleConfiguration,
                "The applied configuration does not match current hardware",
                vec![],
            );
            return false;
        }
        let mut logical_ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut destinations = BTreeSet::new();
        let mut primary_count = 0;
        for logical in &configuration.logical_displays {
            if !logical.id.is_valid()
                || logical.bounds.is_empty()
                || logical.work_area.is_empty()
                || !logical.bounds.contains_rect(logical.work_area)
                || logical.destinations.is_empty()
                || logical.wayland_name.is_empty()
                || logical_ids.contains(&logical.id)
                || names.contains(&logical.wayland_name)
            {
                set_error(
                    error,
                    DisplayErrorCode::InvalidLayout,
                    "An applied logical display is invalid",
                    vec![logical.id.clone()],
                );
                return false;
            }
            for destination in &logical.destinations {
                if !self.hardware.borrow().as_ref().is_some_and(|hardware| {
                    hardware
                        .displays
                        .iter()
                        .any(|display| &display.session_id == destination)
                }) || !destinations.insert(destination.clone())
                {
                    set_error(
                        error,
                        DisplayErrorCode::UnknownOutput,
                        "A physical destination is missing or duplicated",
                        vec![destination.clone()],
                    );
                    return false;
                }
            }
            logical_ids.insert(logical.id.clone());
            names.insert(logical.wayland_name.clone());
            primary_count += usize::from(logical.primary);
        }
        for (index, logical) in configuration.logical_displays.iter().enumerate() {
            for other in configuration.logical_displays.iter().skip(index + 1) {
                if logical.bounds.intersects(other.bounds) {
                    set_error(
                        error,
                        DisplayErrorCode::InvalidLayout,
                        "Applied logical displays overlap",
                        vec![logical.id.clone(), other.id.clone()],
                    );
                    return false;
                }
            }
        }
        if !configuration.logical_displays.is_empty() && primary_count != 1 {
            set_error(
                error,
                DisplayErrorCode::InvalidLayout,
                "Exactly one active logical display must be primary",
                vec![],
            );
            return false;
        }
        self.display_change_started.emit(());
        self.applied.replace(Some(configuration));
        self.publish();
        let (generation, revision) = {
            let applied = self.applied.borrow();
            let applied = applied.as_ref().unwrap();
            (applied.topology_generation, applied.revision)
        };
        self.displays_changed.emit((generation, revision));
        true
    }
    pub fn clear_applied(&self, topology_generation: u64) {
        if self.is_publishing() {
            return;
        }
        let previous = self.publishing.replace(true);
        let _guard = ScopeGuard::new(|| self.publishing.set(previous));
        if self.applied.borrow().is_none()
            && self
                .hardware
                .borrow()
                .as_ref()
                .is_none_or(|h| h.topology_generation == topology_generation)
        {
            return;
        }
        self.display_change_started.emit(());
        self.applied.replace(None);
        self.publish();
        self.displays_changed.emit((topology_generation, 0));
    }
    pub fn display(&self, id: &DisplayId) -> Option<LogicalDisplay> {
        self.applied
            .borrow()
            .as_ref()?
            .logical_displays
            .iter()
            .find(|logical| &logical.id == id)
            .cloned()
    }
    pub fn primary_display(&self) -> Option<LogicalDisplay> {
        self.applied
            .borrow()
            .as_ref()?
            .logical_displays
            .iter()
            .find(|logical| logical.primary)
            .cloned()
    }
    pub fn display_at(&self, point: PointF) -> Option<LogicalDisplay> {
        self.applied
            .borrow()
            .as_ref()?
            .logical_displays
            .iter()
            .find(|logical| contains_half_open(logical.bounds, point))
            .cloned()
    }
    pub fn nearest_display(&self, point: PointF) -> Option<LogicalDisplay> {
        if let Some(exact) = self.display_at(point) {
            return Some(exact);
        }
        let applied = self.applied.borrow();
        let mut nearest: Option<&LogicalDisplay> = None;
        let mut best = f64::MAX;
        for logical in &applied.as_ref()?.logical_displays {
            let distance = squared_distance(logical.bounds, point);
            if nearest.is_none_or(|current| {
                distance < best || (distance == best && logical.primary && !current.primary)
            }) {
                nearest = Some(logical);
                best = distance;
            }
        }
        nearest.cloned()
    }
    pub fn display_for_rect(&self, rect: Rect) -> Option<LogicalDisplay> {
        if rect.is_empty() {
            return self.nearest_display(pixel_center(rect));
        }
        let applied = self.applied.borrow();
        let mut selected: Option<&LogicalDisplay> = None;
        let mut best = -1;
        if let Some(applied) = applied.as_ref() {
            for logical in &applied.logical_displays {
                let area = intersection_area(logical.bounds, rect);
                if selected.is_none_or(|current| {
                    area > best || (area == best && logical.primary && !current.primary)
                }) {
                    selected = Some(logical);
                    best = area;
                }
            }
        }
        if best > 0 {
            return selected.cloned();
        }
        drop(applied);
        self.nearest_display(pixel_center(rect))
    }
    pub fn desktop_bounds(&self) -> Rect {
        self.applied
            .borrow()
            .as_ref()
            .map_or(Rect::default(), |applied| {
                applied
                    .logical_displays
                    .iter()
                    .fold(Rect::default(), |bounds, logical| {
                        bounds.united(logical.bounds)
                    })
            })
    }
    pub fn mapping_for(&self, destination: &DisplayId) -> Option<DestinationMapping> {
        let applied = self.applied.borrow();
        let applied = applied.as_ref()?;
        let logical = applied
            .logical_displays
            .iter()
            .find(|logical| logical.has_destination(destination))?;
        let physical = applied
            .physical_displays
            .iter()
            .find(|physical| &physical.session_id == destination)?;
        let pixels = physical.current_mode.as_ref()?.pixel_size;
        let rotated = matches!(
            logical.rotation,
            DisplayRotation::Rotate90 | DisplayRotation::Rotate270
        );
        let oriented = if rotated { pixels.transposed() } else { pixels };
        let extent = logical.bounds.size();
        let fit = if logical.destinations.len() > 1 {
            (f64::from(oriented.width) / f64::from(extent.width))
                .min(f64::from(oriented.height) / f64::from(extent.height))
        } else {
            logical.scale.value()
        };
        let mut content = Size::new(
            round_to_int(f64::from(extent.width) * fit),
            round_to_int(f64::from(extent.height) * fit),
        );
        if rotated {
            content = content.transposed();
        }
        let native_content = if logical.destinations.len() == 1 {
            Rect::from_origin_size(Point::default(), pixels)
        } else {
            Rect::new(
                (pixels.width - content.width) / 2,
                (pixels.height - content.height) / 2,
                content.width,
                content.height,
            )
        };
        Some(DestinationMapping {
            logical_bounds: logical.bounds,
            native_content,
            render_scale: fit,
            rotation: logical.rotation,
        })
    }
    pub fn transform_for(&self, id: &DisplayId) -> Option<DisplayTransform> {
        let logical = self.display(id)?;
        let destination = logical.destinations.first()?;
        let applied = self.applied.borrow();
        let physical = applied
            .as_ref()?
            .physical_displays
            .iter()
            .find(|physical| &physical.session_id == destination)?;
        Some(DisplayTransform::new(
            logical.bounds.top_left(),
            physical.current_mode.as_ref()?.pixel_size,
            logical.scale,
            logical.rotation,
        ))
    }
    pub fn normalized_to_global(&self, point: PointF) -> PointF {
        let bounds = self.desktop_bounds();
        PointF::new(
            f64::from(bounds.x()) + point.x * f64::from(bounds.width()),
            f64::from(bounds.y()) + point.y * f64::from(bounds.height()),
        )
    }
    pub fn touchscreen_to_global(&self, normalized: PointF) -> Option<PointF> {
        // Clone the snapshot only at this API boundary so reentrant mapping is
        // on the same coherent applied revision, without borrowing through callbacks.
        let applied = self.applied()?;
        if applied.logical_displays.is_empty() {
            return None;
        }
        let panel = applied
            .physical_displays
            .iter()
            .find(|physical| {
                physical.connection_type == DisplayConnectionType::Internal
                    && self.mapping_for(&physical.session_id).is_some()
            })
            .or_else(|| {
                let logical = if applied.logical_displays.len() == 1 {
                    applied.logical_displays.first()
                } else {
                    applied
                        .logical_displays
                        .iter()
                        .find(|logical| logical.primary)
                }?;
                let destination = logical.destinations.first()?;
                applied
                    .physical_displays
                    .iter()
                    .find(|physical| &physical.session_id == destination)
            })?;
        let pixels = panel.current_mode.as_ref()?.pixel_size;
        let mapping = self.mapping_for(&panel.session_id)?;
        let glass = SizeF::from(
            if panel.connection_type == DisplayConnectionType::Internal {
                panel
                    .native_mode
                    .as_ref()
                    .map_or(pixels, |mode| mode.pixel_size)
            } else {
                pixels
            },
        );
        let mut shown =
            RectF::from_origin_size(PointF::default(), fitted_inside(SizeF::from(pixels), glass));
        shown.move_center(RectF::from_origin_size(PointF::default(), glass).center());
        let on_shown = PointF::new(
            ((normalized.x * glass.width - shown.x()) / shown.width()).clamp(0., 1.),
            ((normalized.y * glass.height - shown.y()) / shown.height()).clamp(0., 1.),
        );
        let native = PointF::new(
            on_shown.x * (f64::from(pixels.width) - 1e-3),
            on_shown.y * (f64::from(pixels.height) - 1e-3),
        );
        mapping.transform().native_to_logical(native)
    }
    pub fn global_to_surface_local(point: PointF, surface_origin: PointF) -> PointF {
        point - surface_origin
    }
    pub fn surface_local_to_global(rect: Rect, surface_origin: Point) -> Rect {
        rect.translated(surface_origin.x, surface_origin.y)
    }
    pub fn global_to_output_local(&self, id: &DisplayId, point: PointF) -> Option<PointF> {
        Some(point - PointF::from(self.display(id)?.bounds.top_left()))
    }
    pub fn output_local_to_global(&self, id: &DisplayId, point: PointF) -> Option<PointF> {
        Some(point + PointF::from(self.display(id)?.bounds.top_left()))
    }
}

// Existing native InputManager consumes exactly these source DisplayManager
// queries; it need not duplicate physical frame transforms or touchscreen fit.
impl crate::input::input_manager::DisplayInput for DisplayManager {
    fn is_publishing(&self) -> bool {
        DisplayManager::is_publishing(self)
    }
    fn desktop_bounds(&self) -> Rect {
        DisplayManager::desktop_bounds(self)
    }
    fn normalized_to_global(&self, p: PointF) -> PointF {
        DisplayManager::normalized_to_global(self, p)
    }
    fn touchscreen_to_global(&self, p: PointF) -> Option<PointF> {
        DisplayManager::touchscreen_to_global(self, p)
    }
}
