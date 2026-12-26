// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original scene_test.cpp tree/ordering tests and the Node-specific
//! visibility, colour tag and damage history contracts. No renderer fixture.
use lawn_compositor::scene::node::{Node, NodeRef, NodeView};
use lawn_toolkit::base::{
    geometry::{Point, Rect},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[test]
fn tracks_parent_children_and_transfers_ownership() {
    let root = Node::default();
    let child = root.add_child(Node::new("child")).unwrap();
    assert_eq!(
        child.with(NodeView::parent).unwrap(),
        Some(root.reference())
    );
    assert_eq!(root.children(), vec![child.clone()]);
    assert_eq!(child.with(NodeView::name).unwrap(), "child");
    let detached = root.remove_child(&child).unwrap();
    assert_eq!(detached.reference(), child);
    assert!(detached.parent().is_none());
    assert!(root.children().is_empty());
    assert!(root.remove_child(&child).is_none());
    drop(detached);
    assert!(!child.is_alive());
    assert!(child.with(NodeView::geometry).is_none());
}

#[test]
fn absolute_geometry_accumulates_ancestor_offsets() {
    let root = Node::default();
    root.set_geometry(Rect::new(0, 0, 1920, 1080));
    let parent = Node::default();
    parent.set_geometry(Rect::new(100, 50, 800, 600));
    let child = Node::default();
    child.set_geometry(Rect::new(10, 20, 100, 200));
    let child = parent.add_child(child).unwrap();
    let parent = root.add_child(parent).unwrap();
    assert_eq!(
        child.with(NodeView::absolute_position),
        Some(Point::new(110, 70))
    );
    assert_eq!(
        child.with(NodeView::absolute_geometry),
        Some(Rect::new(110, 70, 100, 200))
    );
    assert_eq!(
        parent.with(NodeView::absolute_geometry),
        Some(Rect::new(100, 50, 800, 600))
    );
}

#[test]
fn set_position_keeps_size() {
    let node = Node::default();
    node.set_geometry(Rect::new(0, 0, 640, 480));
    node.set_position(Point::new(5, 7));
    assert_eq!(node.geometry(), Rect::new(5, 7, 640, 480));
}

#[test]
fn effective_visibility_follows_ancestors() {
    let root = Node::default();
    let parent = Node::default();
    let child = parent.add_child(Node::default()).unwrap();
    let parent = root.add_child(parent).unwrap();
    assert_eq!(child.with(NodeView::is_effectively_visible), Some(true));
    parent.with(|n| n.set_visible(false));
    assert_eq!(child.with(NodeView::is_effectively_visible), Some(false));
    assert_eq!(child.with(NodeView::is_visible), Some(true));
}

#[test]
fn raise_and_lower_reorder_siblings_only() {
    let root = Node::default();
    let a = root.add_child(Node::new("a")).unwrap();
    let b = root.add_child(Node::new("b")).unwrap();
    let c = root.add_child(Node::new("c")).unwrap();
    root.raise(&a);
    assert_eq!(root.children(), vec![b.clone(), c.clone(), a.clone()]);
    root.lower(&c);
    assert_eq!(root.children(), vec![c.clone(), b.clone(), a.clone()]);
    let other = Node::default();
    let before = root.children();
    root.raise(&other.reference());
    root.lower(&other.reference());
    assert_eq!(root.children(), before);
}

#[test]
fn reordering_moves_only_what_is_out_of_place() {
    let root = Node::default();
    let nodes: Vec<_> = (0..5)
        .map(|_| root.add_child(Node::default()).unwrap())
        .collect();
    let revisions = || {
        nodes
            .iter()
            .map(|n| n.with(NodeView::revision).unwrap())
            .collect::<Vec<_>>()
    };
    let before = revisions();
    let order = [
        nodes[1].clone(),
        nodes[2].clone(),
        nodes[3].clone(),
        nodes[4].clone(),
        nodes[0].clone(),
    ];
    root.reorder_children(&order);
    assert_eq!(root.children(), order);
    let after = revisions();
    assert_ne!(after[0], before[0]);
    assert_eq!(after[1..], before[1..]);
    let before = after;
    root.reorder_children(&root.children());
    assert_eq!(revisions(), before);
    root.reorder_children(&[
        nodes[2].clone(),
        nodes[1].clone(),
        nodes[3].clone(),
        nodes[4].clone(),
        nodes[0].clone(),
    ]);
    let after = revisions();
    assert_eq!(after.iter().zip(&before).filter(|(a, b)| a != b).count(), 1);
    let children = root.children();
    root.reorder_children(&[
        nodes[0].clone(),
        nodes[0].clone(),
        nodes[1].clone(),
        nodes[2].clone(),
        nodes[3].clone(),
    ]);
    root.reorder_children(&[nodes[0].clone()]);
    assert_eq!(root.children(), children);
    assert_eq!(revisions(), after);
}

#[test]
fn reparented_tagged_surface_moves_between_roots_without_stale_counts() {
    let first = Node::default();
    let second = Node::default();
    let group = Node::new("group");
    let surface = Node::new("tagged");
    surface.set_color_tagged(true);
    let content = group.add_child(surface).unwrap();
    let child = first.add_child(group).unwrap();
    assert!(first.subtree_has_color_tags());
    second
        .add_child(first.remove_child(&child).unwrap())
        .unwrap();
    assert!(!first.subtree_has_color_tags());
    assert!(second.subtree_has_color_tags());
    content.with(|n| n.set_color_tagged(false));
    assert!(!second.subtree_has_color_tags());
}

#[test]
fn reordering_and_content_damage_have_independent_revisions() {
    let node = Node::default();
    node.set_geometry(Rect::new(50, 70, 100, 80));
    let revision = node.revision();
    assert!(node.damage_since(0).is_empty());
    let a = Rect::new(4, 5, 6, 7);
    let b = Rect::new(20, 30, 1, 2);
    node.notify_damage(&Region::from(a));
    assert_eq!(node.content_revision(), 1);
    assert_eq!(node.revision(), revision);
    node.notify_damage(&Region::from(b));
    assert_eq!(node.damage_since(0), Region::from_rects(&[a, b]));
    assert_eq!(node.damage_since(1), Region::from(b));
    assert!(node.damage_since(2).is_empty());
    node.notify_damage(&Region::default());
    assert_eq!(node.content_revision(), 2);
    for _ in 0..32 {
        node.notify_damage(&Region::from(a));
    }
    // Too old to repair from the bounded history.
    assert_eq!(node.damage_since(1), Region::from(Rect::new(0, 0, 100, 80)));
    assert_eq!(node.damage_since(2), Region::from(a));
}

#[test]
fn callbacks_follow_old_and_new_visibility_and_old_parent_on_detach() {
    let root = Node::default();
    let parent = Node::default();
    let child = Node::default();
    let log = Rc::new(RefCell::new(Vec::new()));
    let register = |node: &NodeView, name| {
        let log = log.clone();
        node.set_change_callback(Some(Rc::new(move || log.borrow_mut().push(name))));
    };
    register(&root, "root");
    register(&parent, "parent");
    register(&child, "child");
    let child = parent.add_child(child).unwrap();
    let parent = root.add_child(parent).unwrap();
    log.borrow_mut().clear();
    child.with(|n| n.set_position(Point::new(1, 2)));
    assert_eq!(*log.borrow(), vec!["child", "parent", "root"]);
    log.borrow_mut().clear();
    parent.with(|n| n.set_visible(false));
    assert_eq!(*log.borrow(), vec!["parent", "root"]);
    log.borrow_mut().clear();
    child.with(|n| n.request_frame());
    child.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 1, 1))));
    assert!(log.borrow().is_empty());
    parent.with(|n| n.set_visible(true));
    assert_eq!(*log.borrow(), vec!["parent", "root"]);
    log.borrow_mut().clear();
    let detached = root.remove_child(&parent).unwrap();
    assert_eq!(*log.borrow(), vec!["parent", "root"]);
    assert!(detached.parent().is_none());
}

#[test]
fn weak_handles_expire_with_parent_and_cycles_are_rejected() {
    let root = Node::default();
    let child = root.add_child(Node::default()).unwrap();
    let root_ref = root.reference();
    // An owning ancestor must not be inserted beneath its own descendant.
    let root = child.with(|n| n.add_child(root)).unwrap().unwrap_err();
    assert_eq!(root.reference(), root_ref);
    assert_eq!(root.children(), vec![child.clone()]);
    drop(root);
    assert!(!root_ref.is_alive());
    assert!(!child.is_alive());
}

#[test]
fn explicit_frame_clock_and_ordinary_dirty_notifications_can_be_routed_separately() {
    let node = Node::default();
    let changed = Rc::new(Cell::new(0));
    let requested = Rc::new(Cell::new(0));
    node.set_change_callback(Some(Rc::new({
        let changed = changed.clone();
        move || changed.set(changed.get() + 1)
    })));
    node.set_frame_requested_callback(Some(Rc::new({
        let requested = requested.clone();
        move || requested.set(requested.get() + 1)
    })));
    node.request_frame();
    assert_eq!((changed.get(), requested.get()), (0, 1));
    node.set_geometry(Rect::new(0, 0, 40, 20));
    assert_eq!((changed.get(), requested.get()), (1, 1));
    node.set_frame_requested_callback(None);
    node.request_frame(); // legacy/headless observers retain their behavior
    assert_eq!((changed.get(), requested.get()), (2, 1));
}

#[test]
fn request_frame_not_damage_and_callbacks_can_read_without_double_borrow() {
    let node = Node::default();
    let reference: NodeRef = node.reference();
    let counter = Rc::new(Cell::new(0));
    node.set_change_callback(Some(Rc::new({
        let counter = counter.clone();
        move || {
            assert!(reference.with(NodeView::is_visible).unwrap());
            let _ = reference.with(NodeView::geometry).unwrap();
            counter.set(counter.get() + 1);
        }
    })));
    let revision = node.revision();
    node.request_frame();
    assert_eq!(counter.get(), 1);
    assert_eq!(node.revision(), revision);
    assert_eq!(node.content_revision(), 0);
    node.set_geometry(Rect::new(0, 0, 30, 40));
    assert_eq!(counter.get(), 2);
    node.set_geometry(Rect::new(0, 0, 30, 40));
    assert_eq!(counter.get(), 2);
    node.set_children_below_parent(2);
    assert_eq!(node.children_below_parent(), 2);
    assert_eq!(counter.get(), 3);
    node.set_promoted_to_overlay(true);
    node.set_event_targeting_blocked(true);
    node.set_excluded_from_capture(true);
    assert!(
        node.is_promoted_to_overlay()
            && node.is_event_targeting_blocked()
            && node.is_excluded_from_capture()
    );
    assert_eq!(counter.get(), 3);
}
