// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source WindowManager stacking operations. Managed nodes fill the same
// existing slots; closing/auxiliary scene nodes must retain their positions.
use super::{
    stacking::{StackingLayer, layer_for},
    window::Window,
};
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    scene::{node::NodeRef, window_animation::WindowAnimation},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
};

#[derive(Default)]
pub(super) struct WindowStacking {
    order: RefCell<Vec<Weak<Window>>>,
    auxiliary_surfaces: RefCell<Vec<SurfaceId>>,
    surface_owners: RefCell<Vec<(SurfaceId, Weak<Window>)>>,
    desk_overlays: RefCell<Vec<NodeRef>>,
    drag_overlay: RefCell<Option<(NodeRef, Weak<Window>)>>,
    dock_transitions_above_panels: Cell<bool>,
    lifted: RefCell<HashSet<u64>>,
}
impl WindowStacking {
    pub fn new() -> Self {
        Self {
            dock_transitions_above_panels: Cell::new(true),
            ..Default::default()
        }
    }
    pub fn windows(&self) -> Vec<Rc<Window>> {
        self.order
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    pub fn has_window(&self, w: &Window) -> bool {
        self.windows().iter().any(|x| x.id() == w.id())
    }
    pub fn add(&self, w: &Window) {
        self.order.borrow_mut().push(w.reference());
        self.insert_into_stacking_order(w, false);
    }
    pub fn remove(&self, w: &Window) {
        self.order
            .borrow_mut()
            .retain(|x| x.upgrade().is_some_and(|x| x.id() != w.id()));
        self.surface_owners
            .borrow_mut()
            .retain(|(_, x)| x.upgrade().is_some_and(|x| x.id() != w.id()));
    }
    pub fn insert_into_stacking_order(&self, w: &Window, bottom: bool) {
        let mut windows = self.windows();
        let Some(i) = windows.iter().position(|x| x.id() == w.id()) else {
            return;
        };
        let window = windows.remove(i);
        let layer = layer_for(Some(&window));
        let at = windows
            .iter()
            .position(|w| {
                let other = layer_for(Some(w));
                if bottom {
                    other >= layer
                } else {
                    other > layer
                }
            })
            .unwrap_or(windows.len());
        windows.insert(at, window);
        self.order
            .replace(windows.iter().map(Rc::downgrade).collect());
    }
    pub fn raise(&self, w: &Window) {
        let mut next = w.reference().upgrade();
        while let Some(window) = next.filter(|x| self.has_window(x)) {
            self.insert_into_stacking_order(&window, false);
            next = window.transient_parent();
        }
    }
    pub fn set_drag_overlay(&self, node: Option<NodeRef>, below: Option<&Window>) {
        self.drag_overlay
            .replace(node.map(|n| (n, below.map(Window::reference).unwrap_or_default())));
    }
    pub fn set_desk_overlays(&self, nodes: Vec<NodeRef>) {
        self.desk_overlays.replace(nodes);
    }
    pub fn dock_transitions_above_panels(&self) -> bool {
        self.dock_transitions_above_panels.get()
    }
    pub fn set_dock_transitions_above_panels(&self, above: bool) {
        self.dock_transitions_above_panels.set(above);
    }
    pub fn set_auxiliary_surface(&self, surface: SurfaceId, owner: Option<&Window>) -> bool {
        let mut surfaces = self.auxiliary_surfaces.borrow_mut();
        let added = !surfaces.contains(&surface);
        if added {
            surfaces.push(surface);
        }
        drop(surfaces);
        let current = self
            .surface_owners
            .borrow()
            .iter()
            .find(|(id, _)| *id == surface)
            .and_then(|(_, w)| w.upgrade())
            .map(|w| w.id());
        if !added && current == owner.map(Window::id) {
            return false;
        }
        self.set_surface_owner(surface, owner);
        true
    }
    pub fn clear_surface_owner(&self, surface: SurfaceId) {
        self.surface_owners
            .borrow_mut()
            .retain(|(id, _)| *id != surface);
        self.auxiliary_surfaces
            .borrow_mut()
            .retain(|id| *id != surface);
    }
    pub fn surface_owner(&self, surface: SurfaceId) -> Option<Rc<Window>> {
        self.surface_owners
            .borrow()
            .iter()
            .find(|(id, _)| *id == surface)
            .and_then(|(_, w)| w.upgrade())
    }
    pub fn set_surface_owner(&self, surface: SurfaceId, window: Option<&Window>) {
        let mut owners = self.surface_owners.borrow_mut();
        owners.retain(|(id, _)| *id != surface);
        if let Some(w) = window {
            owners.push((surface, w.reference()));
        }
    }
    fn append(window: &Rc<Window>, stacking: &[Rc<Window>], ordered: &mut Vec<Rc<Window>>) {
        ordered.push(window.clone());
        for child in stacking {
            if child
                .transient_parent()
                .is_some_and(|w| w.id() == window.id())
            {
                Self::append(child, stacking, ordered);
            }
        }
    }
    pub fn restack_scene(&self, tree: &SurfaceHierarchy) {
        let stacking = self.windows();
        let mut ordered = vec![];
        for w in &stacking {
            if w.transient_parent().is_none_or(|p| !self.has_window(&p)) {
                Self::append(w, &stacking, &mut ordered);
            }
        }
        ordered.sort_by_key(|w| layer_for(Some(w)));
        self.order
            .replace(ordered.iter().map(Rc::downgrade).collect());
        for w in &ordered {
            if let Some(node) = w.node() {
                node.with(|n| {
                    n.set_excluded_from_capture(layer_for(Some(w)) == StackingLayer::Capture)
                });
            }
        }
        let Some(container) = tree.surface_container() else {
            return;
        };
        let belongs = |n: &NodeRef| {
            n.with(|n| n.parent())
                .flatten()
                .is_some_and(|p| p == container)
        };
        let mut managed = vec![];
        let append_auxiliary = |managed: &mut Vec<NodeRef>| {
            for surface in self.auxiliary_surfaces.borrow().iter() {
                if self
                    .surface_owners
                    .borrow()
                    .iter()
                    .any(|(id, _)| id == surface)
                {
                    continue;
                }
                if let Some(node) = tree.surface_node(*surface).filter(&belongs) {
                    managed.push(node);
                }
            }
            for n in self.desk_overlays.borrow().iter().filter(|n| belongs(n)) {
                managed.push(n.clone());
            }
        };
        let mut appended_auxiliary = false;
        for w in &ordered {
            if !appended_auxiliary && layer_for(Some(w)) > StackingLayer::Normal {
                append_auxiliary(&mut managed);
                appended_auxiliary = true;
            }
            if w.state().is_minimized() {
                continue;
            }
            if let Some((node, below)) = self.drag_overlay.borrow().as_ref() {
                if below.upgrade().is_some_and(|p| p.id() == w.id()) && belongs(node) {
                    managed.push(node.clone());
                }
            }
            if let Some(node) = w.node().filter(&belongs) {
                managed.push(node);
            }
            for (surface, owner) in self.surface_owners.borrow().iter() {
                if owner.upgrade().is_some_and(|owner| owner.id() == w.id()) {
                    if let Some(node) = tree.surface_node(*surface).filter(&belongs) {
                        managed.push(node);
                    }
                }
            }
        }
        if !appended_auxiliary {
            append_auxiliary(&mut managed);
        }
        let mut order = container.with(|n| n.children()).unwrap_or_default();
        // Slots already occupied by managed nodes are permuted. Closing or
        // other root-owned nodes are left in their existing slots.
        let mut next = managed.iter();
        for node in &mut order {
            if managed.contains(node) {
                if let Some(replacement) = next.next() {
                    *node = replacement.clone();
                }
            }
        }
        let panel_top = ordered
            .iter()
            .rev()
            .filter(|w| {
                !w.is_popup()
                    && !w.state().is_minimized()
                    && layer_for(Some(w)) <= StackingLayer::Dock
            })
            .find_map(|w| w.node().filter(&belongs));
        let dock_transitions: Vec<_> = order
            .iter()
            .filter(|n| {
                self.dock_transitions_above_panels.get()
                    && panel_top.as_ref() != Some(*n)
                    && n.with(|n| {
                        n.behavior::<WindowAnimation>()
                            .is_some_and(|a| a.draws_above_panels())
                    })
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        let mut lifted = self.lifted.borrow_mut();
        for w in &ordered {
            let node = w.node();
            let lift = node.as_ref().is_some_and(|n| dock_transitions.contains(n));
            if lift && lifted.insert(w.id()) {
                if let Some(node) = node {
                    node.with(|n| n.set_event_targeting_blocked(true));
                }
            } else if !lift && lifted.remove(&w.id()) {
                if let Some(node) = node {
                    node.with(|n| n.set_event_targeting_blocked(false));
                }
            }
        }
        lifted.retain(|id| ordered.iter().any(|w| w.id() == *id));
        drop(lifted);
        if !dock_transitions.is_empty() {
            order.retain(|n| !dock_transitions.contains(n));
            let anchor = panel_top
                .and_then(|top| order.iter().position(|n| *n == top).map(|i| i + 1))
                .unwrap_or(order.len());
            order.splice(anchor..anchor, dock_transitions);
        }
        container.with(|n| n.reorder_children(&order));
    }
}
