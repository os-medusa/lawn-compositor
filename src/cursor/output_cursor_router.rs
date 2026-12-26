// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/extended_mouse_warp_controller.cc
//           chromium/src/ash/display/root_window_transformers.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use crate::{
    display::mirror_transform::MirrorTransform,
    render::cursor_sink::{CursorImage, CursorSink},
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

#[derive(Clone)]
pub struct Target {
    pub logical_bounds: Rect,
    /// The real output owns the sink. The routing table does not extend the
    /// lifetime of a retired DRM output, and never dereferences a dead sink.
    pub sink: Option<Weak<dyn CursorSink>>,
    pub mirror_transform: MirrorTransform,
}
impl Target {
    pub fn new(
        logical_bounds: Rect,
        sink: Option<&Rc<dyn CursorSink>>,
        mirror_transform: MirrorTransform,
    ) -> Self {
        Self {
            logical_bounds,
            sink: sink.map(Rc::downgrade),
            mirror_transform,
        }
    }
    fn sink(&self) -> Option<Rc<dyn CursorSink>> {
        self.sink.as_ref()?.upgrade()
    }
}
#[derive(Default)]
struct State {
    targets: Vec<Target>,
    pixels: Vec<u8>,
    image_size: Size,
    image_stride: i32,
    hotspot: Point,
    position: PointF,
    position_targets: Vec<usize>,
    active_targets: Vec<usize>,
}
impl State {
    fn containing(&self, position: PointF) -> Vec<usize> {
        self.targets
            .iter()
            .enumerate()
            .filter(|(_, target)| target.logical_bounds.contains(position.to_floored_point()))
            .map(|(index, _)| index)
            .collect()
    }
    fn upload(&self, index: usize) -> bool {
        if self.pixels.is_empty() {
            return false;
        }
        self.targets
            .get(index)
            .and_then(Target::sink)
            .is_some_and(|sink| {
                let accepted = sink.set_cursor_image(CursorImage {
                    pixels: &self.pixels,
                    size: self.image_size,
                    stride: self.image_stride,
                    hotspot: self.hotspot,
                });
                // The actual image update may have failed while the old
                // native plane could still be visible. In that case keep
                // software suppressed, not a claim of successful upload.
                accepted || sink.hardware_cursor_active() == Some(true)
            })
    }
    fn hide_targets(&mut self) {
        for index in self.active_targets.drain(..) {
            if let Some(sink) = self.targets.get(index).and_then(Target::sink) {
                sink.hide_cursor();
            }
        }
    }
    fn move_cursor(&mut self, position: PointF) {
        self.position = position;
        let targets = self.containing(position);
        if targets.is_empty() {
            return;
        }
        if targets != self.position_targets {
            self.hide_targets();
            self.position_targets = targets;
            self.active_targets = self
                .position_targets
                .iter()
                .copied()
                .filter(|index| self.upload(*index))
                .collect();
        }
        // A deferred native update can fail after the synchronous
        // upload succeeded. Drop only positively inactive exceptional
        // sinks; healthy sinks with no independent report retain the
        // existing accepted upload routing.
        let outputs = &self.targets;
        self.active_targets.retain(|&index| {
            outputs
                .get(index)
                .and_then(Target::sink)
                .is_some_and(|sink| sink.hardware_cursor_active() != Some(false))
        });
        for &index in &self.active_targets {
            let target = &self.targets[index];
            if let Some(sink) = target.sink() {
                let point = if target.mirror_transform.is_valid() {
                    target.mirror_transform.logical_to_native(position)
                } else {
                    position - PointF::from(target.logical_bounds.top_left())
                };
                sink.move_cursor(point);
            }
        }
    }
}
#[derive(Default)]
pub struct OutputCursorRouter {
    state: RefCell<State>,
}
impl OutputCursorRouter {
    pub fn set_targets(&self, targets: Vec<Target>) {
        let mut state = self.state.borrow_mut();
        state.hide_targets();
        state.targets = targets;
        state.position_targets.clear();
        if !state.pixels.is_empty() {
            let position = state.position;
            state.move_cursor(position);
        }
    }
    pub fn refresh(&self) {
        let targets = self.state.borrow().targets.clone();
        self.set_targets(targets);
    }
    pub fn active_target(&self) -> i32 {
        let state = self.state.borrow();
        state
            .active_targets
            .iter()
            .copied()
            .find(|i| {
                state
                    .targets
                    .get(*i)
                    .and_then(Target::sink)
                    .is_some_and(|sink| sink.hardware_cursor_active() != Some(false))
            })
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1)
    }
}
impl CursorSink for OutputCursorRouter {
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool {
        if image.size.is_empty() || image.stride <= 0 {
            return false;
        }
        let Some(row) = (image.size.width as usize).checked_mul(4) else {
            return false;
        };
        if (image.stride as usize) < row {
            return false;
        }
        let Some(bytes) = (image.stride as usize).checked_mul(image.size.height as usize) else {
            return false;
        };
        let Some(pixels) = image.pixels.get(..bytes) else {
            return false;
        };
        let mut state = self.state.borrow_mut();
        state.pixels.clear();
        state.pixels.extend_from_slice(pixels);
        state.image_size = image.size;
        state.image_stride = image.stride;
        state.hotspot = image.hotspot;
        let mut targets = state.containing(state.position);
        // In a desktop gap, keep the previous targets. With no previous
        // logical output, the original chooses the first configured one.
        if targets.is_empty() {
            targets = state.position_targets.clone();
        }
        if targets.is_empty() && !state.targets.is_empty() {
            targets.push(0);
        }
        state.position_targets = targets;
        let mut uploaded: Vec<_> = state
            .position_targets
            .iter()
            .copied()
            .filter(|index| state.upload(*index))
            .collect();
        let mut retained = Vec::new();
        for index in state
            .active_targets
            .iter()
            .copied()
            .filter(|index| !uploaded.contains(index))
        {
            if let Some(sink) = state.targets.get(index).and_then(Target::sink) {
                sink.hide_cursor();
                // Invalid/unsupported new image may require hiding the
                // prior native cursor. If that hide itself was rejected,
                // a still-current target is not ready for software.
                if state.position_targets.contains(&index)
                    && sink.hardware_cursor_active() == Some(true)
                {
                    retained.push(index);
                }
            }
        }
        uploaded.extend(retained);
        state.active_targets = uploaded;
        !state.active_targets.is_empty()
    }
    fn hide_cursor(&self) {
        let mut state = self.state.borrow_mut();
        state.hide_targets();
        state.position_targets.clear();
        state.pixels.clear();
        state.image_size = Size::default();
        state.image_stride = 0;
        state.hotspot = Point::default();
    }
    fn move_cursor(&self, position: PointF) {
        self.state.borrow_mut().move_cursor(position);
    }
    fn hardware_cursor_active(&self) -> Option<bool> {
        Some(self.active_target() >= 0)
    }
}
