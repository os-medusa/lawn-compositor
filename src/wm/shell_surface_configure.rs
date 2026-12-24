// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/shell_surface_base.cc and shell_surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::types::{ResizeEdge, WindowStateType};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConfigureState {
    pub size: Size,
    pub state_type: WindowStateType,
    pub restore_state_type: WindowStateType,
    pub resizing: bool,
    pub activated: bool,
    pub bounds: Size,
    pub maximizable: bool,
    pub suspended: bool,
}
impl Default for ConfigureState {
    fn default() -> Self {
        Self {
            size: Size::default(),
            state_type: WindowStateType::Normal,
            restore_state_type: WindowStateType::Normal,
            resizing: false,
            activated: false,
            bounds: Size::default(),
            maximizable: true,
            suspended: false,
        }
    }
}
#[derive(Clone, Copy)]
struct Config {
    serial: u32,
    origin_offset: Point,
    resize_edge: ResizeEdge,
    state: ConfigureState,
    popup_bounds: Option<Rect>,
}
/// Captured when the client requests a commit, not when its acquire fence
/// allows the buffer to be applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommittedState {
    pub geometry: Rect,
    pub minimum_size: Size,
    pub maximum_size: Size,
    pub origin_offset: Point,
    pub resize_edge: ResizeEdge,
    pub acknowledged_configure: Option<ConfigureState>,
    pub decoration_removal: bool,
    pub popup_bounds: Option<Rect>,
}
#[derive(Default)]
pub(super) struct ConfigureQueue {
    pub geometry: Rect,
    pub minimum_size: Size,
    pub maximum_size: Size,
    pending: VecDeque<Config>,
    pub acknowledged: Option<ConfigureState>,
    pub pending_origin_offset: Point,
    pub pending_origin_accumulator: Point,
    pub pending_resize_edge: ResizeEdge,
    pub decoration_removal: bool,
    pub pending_popup_bounds: Option<Rect>,
}
impl ConfigureQueue {
    pub fn count(&self) -> usize {
        self.pending.len()
    }
    pub fn take_origin_accumulator(&mut self) -> Point {
        std::mem::take(&mut self.pending_origin_accumulator)
    }
    pub fn send(
        &mut self,
        serial: u32,
        origin: Point,
        edge: ResizeEdge,
        state: ConfigureState,
        popup_bounds: Option<Rect>,
    ) {
        if serial == 0 {
            self.acknowledged = Some(state);
            self.pending_origin_offset = self.pending_origin_offset + origin;
            self.pending_resize_edge = edge;
            if let Some(bounds) = popup_bounds {
                self.pending_popup_bounds = Some(bounds);
            }
        } else {
            self.pending.push_back(Config {
                serial,
                origin_offset: origin,
                resize_edge: edge,
                state,
                popup_bounds,
            });
        }
    }
    pub fn acknowledge(&mut self, serial: u32) -> bool {
        if !self.pending.iter().any(|c| c.serial == serial) {
            return false;
        }
        while let Some(config) = self.pending.pop_front() {
            self.pending_origin_offset = self.pending_origin_offset + config.origin_offset;
            self.pending_resize_edge = config.resize_edge;
            self.acknowledged = Some(config.state);
            if let Some(bounds) = config.popup_bounds {
                self.pending_popup_bounds = Some(bounds);
            }
            if config.serial == serial {
                break;
            }
        }
        true
    }
    pub fn last(&self) -> Option<ConfigureState> {
        self.pending.back().map(|c| c.state).or(self.acknowledged)
    }
    pub fn snapshot_commit(&mut self) -> CommittedState {
        CommittedState {
            geometry: self.geometry,
            minimum_size: self.minimum_size,
            maximum_size: self.maximum_size,
            origin_offset: std::mem::take(&mut self.pending_origin_offset),
            resize_edge: self.pending_resize_edge,
            acknowledged_configure: self.acknowledged,
            decoration_removal: std::mem::take(&mut self.decoration_removal),
            popup_bounds: self.pending_popup_bounds.take(),
        }
    }
    pub fn reset_configure_state(&mut self) {
        self.pending.clear();
        self.acknowledged = None;
        self.pending_origin_offset = Point::default();
        self.pending_origin_accumulator = Point::default();
        self.pending_resize_edge = ResizeEdge::None;
        self.pending_popup_bounds = None;
    }
}
