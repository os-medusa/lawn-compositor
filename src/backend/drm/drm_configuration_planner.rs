// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/screen_manager.cc
//           chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original connector/CRTC/primary-plane route search, retaining preferred
//! enabled routes and the bounded alternative ordering.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmRouteCandidate {
    pub connector_id: u32,
    pub possible_crtcs: u32,
    pub current_crtc_id: u32,
    pub current_primary_plane_id: u32,
    pub was_enabled: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmCrtcCandidate {
    pub crtc_id: u32,
    pub index: i32,
    pub primary_planes: Vec<u32>,
}
impl Default for DrmCrtcCandidate {
    fn default() -> Self {
        Self {
            crtc_id: 0,
            index: -1,
            primary_planes: Vec::new(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmRouteAssignment {
    pub connector_id: u32,
    pub crtc_id: u32,
    pub crtc_index: i32,
    pub primary_plane_id: u32,
}

fn compatible(route: &DrmRouteCandidate, crtc: &DrmCrtcCandidate) -> bool {
    (0..32).contains(&crtc.index) && (route.possible_crtcs & (1u32 << crtc.index)) != 0
}
#[derive(Default)]
struct RouteSearch {
    used_crtcs: BTreeSet<u32>,
    used_planes: BTreeSet<u32>,
    result: Vec<DrmRouteAssignment>,
}
impl RouteSearch {
    fn assign_route(
        &mut self,
        route_index: usize,
        routes: &[DrmRouteCandidate],
        crtcs: &[DrmCrtcCandidate],
        skip: &mut i32,
    ) -> bool {
        if route_index == routes.len() {
            let found = *skip == 0;
            *skip -= 1;
            return found;
        }
        let route = &routes[route_index];
        let mut choices = crtcs
            .iter()
            .filter(|crtc| compatible(route, crtc) && !self.used_crtcs.contains(&crtc.crtc_id))
            .collect::<Vec<_>>();
        choices.sort_by_key(|crtc| crtc.crtc_id != route.current_crtc_id);
        for crtc in choices {
            let mut planes = crtc.primary_planes.clone();
            if crtc.crtc_id == route.current_crtc_id {
                if let Some(current) = planes
                    .iter()
                    .position(|p| *p == route.current_primary_plane_id)
                {
                    planes[..=current].rotate_right(1);
                }
            }
            for plane in planes {
                if plane == 0 || self.used_planes.contains(&plane) {
                    continue;
                }
                self.used_crtcs.insert(crtc.crtc_id);
                self.used_planes.insert(plane);
                self.result.push(DrmRouteAssignment {
                    connector_id: route.connector_id,
                    crtc_id: crtc.crtc_id,
                    crtc_index: crtc.index,
                    primary_plane_id: plane,
                });
                if self.assign_route(route_index + 1, routes, crtcs, skip) {
                    return true;
                }
                self.result.pop();
                self.used_planes.remove(&plane);
                self.used_crtcs.remove(&crtc.crtc_id);
            }
        }
        false
    }
}

// Original unit-capacity connector → CRTC → plane matching. Each resource
// is exclusive and previously matched connectors may change their route,
// but not lose their match when a less preferred connector is admitted.
#[derive(Clone, Copy)]
struct Edge {
    to: usize,
    reverse: usize,
    available: bool,
}
struct RouteMatching {
    edges: Vec<Vec<Edge>>,
}
impl RouteMatching {
    fn new(nodes: usize) -> Self {
        Self {
            edges: vec![Vec::new(); nodes],
        }
    }
    fn add_node(&mut self) -> usize {
        self.edges.push(Vec::new());
        self.edges.len() - 1
    }
    fn connect(&mut self, from: usize, to: usize) {
        let reverse = self.edges[to].len();
        let outgoing = self.edges[from].len();
        self.edges[to].push(Edge {
            to: from,
            reverse: outgoing,
            available: false,
        });
        self.edges[from].push(Edge {
            to,
            reverse,
            available: true,
        });
    }
    fn extend(&mut self, connector: usize, sink: usize) -> bool {
        let unvisited = self.edges.len();
        let mut previous = vec![unvisited; self.edges.len()];
        let mut incoming = vec![0; self.edges.len()];
        let mut candidates = VecDeque::from([connector]);
        previous[connector] = connector;
        while previous[sink] == unvisited {
            let Some(from) = candidates.pop_front() else {
                break;
            };
            for (i, edge) in self.edges[from].iter().enumerate() {
                if !edge.available || previous[edge.to] != unvisited {
                    continue;
                }
                previous[edge.to] = from;
                incoming[edge.to] = i;
                candidates.push_back(edge.to);
            }
        }
        if previous[sink] == unvisited {
            return false;
        }
        let mut to = sink;
        while to != connector {
            let from = previous[to];
            let i = incoming[to];
            let reverse = self.edges[from][i].reverse;
            self.edges[from][i].available = false;
            self.edges[to][reverse].available = true;
            to = from;
        }
        true
    }
}

pub struct DrmConfigurationPlanner;
impl DrmConfigurationPlanner {
    pub fn assign(
        routes: &[DrmRouteCandidate],
        crtcs: &[DrmCrtcCandidate],
        alternative: i32,
    ) -> Option<Vec<DrmRouteAssignment>> {
        if !(0..8).contains(&alternative) {
            return None;
        }
        let mut search = RouteSearch::default();
        let mut skip = alternative;
        search
            .assign_route(0, routes, crtcs, &mut skip)
            .then_some(search.result)
    }
    pub fn assign_available(
        routes: &[DrmRouteCandidate],
        crtcs: &[DrmCrtcCandidate],
        alternative: i32,
    ) -> Option<Vec<DrmRouteAssignment>> {
        let mut priority = routes.to_vec();
        priority.sort_by_key(|route| (!route.was_enabled, route.current_crtc_id == 0));
        let mut matching = RouteMatching::new(priority.len());
        let sink = matching.add_node();
        let mut plane_nodes = BTreeMap::new();
        for crtc in crtcs {
            if !(0..32).contains(&crtc.index) {
                continue;
            }
            let input = matching.add_node();
            let output = matching.add_node();
            matching.connect(input, output);
            for (route, candidate) in priority.iter().enumerate() {
                if compatible(candidate, crtc) {
                    matching.connect(route, input);
                }
            }
            for &plane in &crtc.primary_planes {
                if plane == 0 {
                    continue;
                }
                let node = *plane_nodes.entry(plane).or_insert_with(|| {
                    let node = matching.add_node();
                    matching.connect(node, sink);
                    node
                });
                matching.connect(output, node);
            }
        }
        let mut selected = Vec::new();
        for (route, candidate) in priority.into_iter().enumerate() {
            if matching.extend(route, sink) {
                selected.push(candidate);
            }
        }
        // Reuse exact preferred search and ordered fallback alternatives.
        Self::assign(&selected, crtcs, alternative)
    }
}
