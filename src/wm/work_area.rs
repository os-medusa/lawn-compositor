// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    layer_shell::{Margins, reserve},
    types::ScreenEdge,
};
use lawn_toolkit::base::geometry::Rect;
use std::collections::BTreeMap;
#[derive(Clone, Debug, PartialEq, Eq)]
struct Zone {
    edge: ScreenEdge,
    thickness: i32,
    output_name: String,
    yields_to_maximized: bool,
}
/// Opaque caller-owned tokens. Zero is the source null token; no pointers
/// are dereferenced or retained.
#[derive(Default)]
pub struct ExclusiveZones {
    zones: BTreeMap<u64, Zone>,
    layer_zones: BTreeMap<String, Margins>,
    overview_layer_zones: Option<BTreeMap<String, Margins>>,
}
impl ExclusiveZones {
    pub fn set(
        &mut self,
        token: u64,
        edge: ScreenEdge,
        thickness: i32,
        output_name: &str,
        yields_to_maximized: bool,
    ) -> bool {
        if token == 0 {
            return false;
        }
        if thickness <= 0 {
            return self.clear(token);
        }
        let zone = Zone {
            edge,
            thickness,
            output_name: output_name.into(),
            yields_to_maximized,
        };
        if self.zones.get(&token) == Some(&zone) {
            return false;
        }
        self.zones.insert(token, zone);
        true
    }
    pub fn clear(&mut self, token: u64) -> bool {
        self.zones.remove(&token).is_some()
    }
    pub fn is_empty(&self) -> bool {
        self.zones.is_empty() && self.layer_zones.is_empty()
    }
    pub fn has_yielding_zone(&self) -> bool {
        self.zones.values().any(|zone| zone.yields_to_maximized)
    }
    pub fn apply(&self, output: Rect) -> Rect {
        self.apply_output(output, "", true, false)
    }
    pub fn set_layer_zones(&mut self, zones: BTreeMap<String, Margins>) -> bool {
        if self.layer_zones == zones {
            return false;
        }
        self.layer_zones = zones;
        true
    }
    pub fn set_overview_layer_zones(&mut self, zones: BTreeMap<String, Margins>) -> bool {
        if self
            .overview_layer_zones
            .as_ref()
            .unwrap_or(&self.layer_zones)
            == &zones
        {
            // Store the explicit view regardless, for subsequent normal-only updates.
            self.overview_layer_zones = Some(zones);
            return false;
        }
        self.overview_layer_zones = Some(zones);
        true
    }
    pub fn apply_output(
        &self,
        output: Rect,
        output_name: &str,
        primary: bool,
        maximized: bool,
    ) -> Rect {
        self.apply_layer_view(output, output_name, primary, maximized, &self.layer_zones)
    }
    pub fn apply_overview_output(&self, output: Rect, output_name: &str, primary: bool) -> Rect {
        self.apply_layer_view(
            output,
            output_name,
            primary,
            false,
            self.overview_layer_zones
                .as_ref()
                .unwrap_or(&self.layer_zones),
        )
    }
    fn apply_layer_view(
        &self,
        output: Rect,
        output_name: &str,
        primary: bool,
        maximized: bool,
        layers: &BTreeMap<String, Margins>,
    ) -> Rect {
        let mut area = self.apply_legacy_output(output, output_name, primary, maximized);
        if let Some(reserved) = layers.get(output_name) {
            for (edge, amount) in [
                (ScreenEdge::Top, reserved.top),
                (ScreenEdge::Bottom, reserved.bottom),
                (ScreenEdge::Left, reserved.left),
                (ScreenEdge::Right, reserved.right),
            ] {
                area = reserve(area, edge, amount).0;
            }
        }
        area
    }
    /// Legacy Cutefish struts keep their source max-per-edge/yield semantics.
    /// Standard layer surfaces then consume the remaining area additively.
    pub fn apply_legacy_output(
        &self,
        output: Rect,
        output_name: &str,
        primary: bool,
        maximized: bool,
    ) -> Rect {
        let (mut top, mut bottom, mut left, mut right) = (0, 0, 0, 0);
        for zone in self.zones.values() {
            if (!zone.output_name.is_empty() && zone.output_name != output_name)
                || (zone.output_name.is_empty() && !primary)
            {
                continue;
            }
            if maximized && zone.yields_to_maximized {
                continue;
            }
            let edge = match zone.edge {
                ScreenEdge::Top => &mut top,
                ScreenEdge::Bottom => &mut bottom,
                ScreenEdge::Left => &mut left,
                ScreenEdge::Right => &mut right,
            };
            *edge = (*edge).max(zone.thickness);
        }
        let area = output.adjusted(left, top, -right, -bottom);
        if area.width() <= 0 || area.height() <= 0 {
            output
        } else {
            area
        }
    }
}
