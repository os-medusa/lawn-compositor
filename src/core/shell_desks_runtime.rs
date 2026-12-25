// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell creates overview/desk overlays under the same
//! surface container before clients, with the common decoration theme.
use crate::{
    decoration::{decoration_theme::Theme, overview_window_frame::configure_overview},
    scene::{
        desk_switch_node::DeskSwitchNode,
        node::{Node, NodeRef},
        overview_node::OverviewNode,
        overview_node::desk_bar::OverviewDeskBarNode,
        slide_out_node::SlideOutNode,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::signal::Subscription;
use std::{io, rc::Rc};

pub struct ShellDesksRuntime {
    pub overview: NodeRef,
    pub switch: NodeRef,
    pub move_window: NodeRef,
    pub bar: NodeRef,
    _frame: Subscription,
}
fn add(parent: &NodeRef, node: Node) -> io::Result<NodeRef> {
    parent
        .with(|view| view.add_child(node))
        .ok_or(io::ErrorKind::NotConnected)?
        .map_err(|_| io::Error::other("could not attach source desk overlay"))
}
impl ShellDesksRuntime {
    pub fn attach(
        manager: &Rc<WindowManager>,
        parent: &NodeRef,
        theme: &Rc<Theme>,
    ) -> io::Result<Self> {
        let overview = add(parent, OverviewNode::create(None))?;
        let switch = add(parent, DeskSwitchNode::create(None))?;
        let move_window = add(parent, SlideOutNode::create(None))?;
        let bar = add(parent, OverviewDeskBarNode::create(overview.clone()))?;
        let dispatcher = manager.surface_dispatcher();
        dispatcher.mutate(|tree| {
            manager.set_desk_overlays(
                tree,
                vec![
                    overview.clone(),
                    switch.clone(),
                    move_window.clone(),
                    bar.clone(),
                ],
            );
        })?;
        manager
            .overview()
            .set_nodes(Some(overview.clone()), Some(bar.clone()));
        configure_overview(theme, &overview, Some(&bar));
        manager.desks().set_switch_node(Some(switch.clone()));
        manager
            .desks()
            .set_window_move_node(Some(move_window.clone()));
        let weak = Rc::downgrade(manager.overview());
        let frame = dispatcher.frame_started().connect(move |time| {
            if let Some(controller) = weak.upgrade() {
                controller.advance(time);
            }
        });
        Ok(Self {
            overview,
            switch,
            move_window,
            bar,
            _frame: frame,
        })
    }
}
