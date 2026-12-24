// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/shell_surface_base.cc and shell_surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    placement::adjust_bounds_smaller_than,
    types::{Insets, InsetsExt, ResizeEdge},
    window::Window,
};
use crate::compositor::surface::{ResizeAnchor, Surface};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
pub(super) fn visible_bounds(geometry: Rect, surface: Option<&Surface>) -> Rect {
    if !geometry.is_empty() {
        geometry
    } else {
        Rect::from(surface.map(Surface::content_size).unwrap_or_default())
    }
}
pub(super) fn client_exterior_insets(
    geometry: Rect,
    surface: Option<&Surface>,
    window: Option<&Window>,
) -> Insets {
    let Some(surface) = surface else {
        return Insets::default();
    };
    let content = surface.content_size();
    if geometry.is_empty() || content.is_empty() {
        return Insets::default();
    }
    if let Some(w) = window.filter(|w| w.is_resizing()) {
        let exterior = w.client_exterior_insets();
        if exterior.top_left() != Point::default() && geometry.top_left() == exterior.top_left() {
            return exterior;
        }
    }
    Insets::new(
        geometry.left().max(0),
        geometry.top().max(0),
        (content.width - geometry.right()).max(0),
        (content.height - geometry.bottom()).max(0),
    )
}
pub(super) fn client_input_insets(surface: Option<&Surface>) -> Insets {
    let Some(surface) = surface else {
        return Insets::default();
    };
    let Some(region) = surface.input_region() else {
        return Insets::default();
    };
    let content = surface.content_size();
    let input = region.bounding_rect().intersected(Rect::from(content));
    if content.is_empty() || input.is_empty() {
        return Insets::default();
    }
    Insets::new(
        input.left(),
        input.top(),
        content.width - input.right(),
        content.height - input.bottom(),
    )
}
pub(super) fn surface_origin_for_window(
    geometry: Rect,
    surface: Option<&Surface>,
    w: &Window,
    edge: ResizeEdge,
    origin: Point,
) -> Point {
    let mut visible = visible_bounds(geometry, surface);
    if edge != ResizeEdge::None {
        if let Some(surface) = surface.filter(|s| !s.content_size().is_empty()) {
            let content = surface.content_size();
            let size = if visible.top_left() == Point::default() {
                content
            } else {
                client_exterior_insets(geometry, Some(surface), Some(w)).inset_size(content)
            };
            visible.set_size(size.width, size.height);
        }
    }
    let window = w.content_bounds().size();
    let anchor = match edge {
        ResizeEdge::None => {
            if !w.presented_state_type().is_snapped() || w.is_resizing() {
                origin
            } else {
                Point::default()
            }
        }
        ResizeEdge::Bottom | ResizeEdge::Right | ResizeEdge::BottomRight => Point::default(),
        ResizeEdge::Top | ResizeEdge::TopRight => Point::new(0, window.height - visible.height()),
        ResizeEdge::Left | ResizeEdge::BottomLeft => Point::new(window.width - visible.width(), 0),
        ResizeEdge::TopLeft => Point::new(
            window.width - visible.width(),
            window.height - visible.height(),
        ),
    };
    anchor - visible.top_left()
}
pub(super) fn resized_client_bounds(w: &Window, surface: &Surface, size: Size) -> Rect {
    let mut bounds = w.bounds();
    let old = bounds.size();
    let outer = w.frame_insets().outset_size(size);
    bounds.set_size(outer.width, outer.height);
    if surface.resize_anchor() == ResizeAnchor::Center {
        bounds = bounds.translated(
            (old.width - bounds.width()) / 2,
            (old.height - bounds.height()) / 2,
        );
        if let Some(host) = w.host() {
            let work = host.work_area_for(w, None);
            if !work.is_empty() {
                bounds.move_left(
                    work.left()
                        .max(bounds.left().min(work.right() - bounds.width())),
                );
                bounds.move_top(
                    work.top()
                        .max(bounds.top().min(work.bottom() - bounds.height())),
                );
            }
        }
    }
    if !w.is_popup() {
        if let Some(host) = w.host() {
            let work = host.work_area_for(w, Some(bounds));
            if !work.is_empty() {
                adjust_bounds_smaller_than(work.size(), &mut bounds);
            }
        }
    }
    bounds
}
