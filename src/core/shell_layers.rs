// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell scene sibling order. Native and no-DRM initialization
//! share these same parent-owned layers; inactive transitions are real nodes.
use crate::scene::{
    node::{Node, NodeRef, NodeView},
    scene::Scene,
    screen_transition_node::ScreenTransitionNode,
};
use std::io;

pub struct ShellLayers {
    pub surfaces: NodeRef,
    pub input_method: NodeRef,
    pub switcher: NodeRef,
    pub screen_transition: NodeRef,
    pub secure: NodeRef,
    pub startup_cover: NodeRef,
    pub cursor: NodeRef,
    pub drag_icons: NodeRef,
    pub client_cursors: NodeRef,
}
fn add(parent: &NodeView, child: Node) -> io::Result<NodeRef> {
    parent
        .add_child(child)
        .map_err(|_| io::Error::other("could not attach source shell layer"))
}
impl ShellLayers {
    pub fn new(scene: &Scene) -> io::Result<Self> {
        let root = scene.root();
        let surfaces = add(root, Node::new("surfaces"))?;
        let input_method = add(root, Node::new("input-method"))?;
        let switcher = add(root, Node::new("switcher"))?;
        let screen_transition = add(root, ScreenTransitionNode::create(None))?;
        let secure = add(root, Node::new("secure"))?;
        let startup_cover = add(root, ScreenTransitionNode::create(None))?;
        let cursor = add(root, Node::new("cursor"))?;
        let (drag_icons, client_cursors) = cursor
            .with(|cursor| {
                Ok::<_, io::Error>((
                    add(cursor, Node::new("drag-icons"))?,
                    add(cursor, Node::new("client-cursors"))?,
                ))
            })
            .ok_or(io::ErrorKind::NotConnected)??;
        Ok(Self {
            surfaces,
            input_method,
            switcher,
            screen_transition,
            secure,
            startup_cover,
            cursor,
            drag_icons,
            client_cursors,
        })
    }
}
