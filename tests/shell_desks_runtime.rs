// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, visibility::VisibilityUse},
    core::{main_loop::MainLoop, shell_desks_runtime::ShellDesksRuntime},
    decoration::decoration_theme::Theme,
    input::seat::Seat,
    scene::{node::Node, overview_node::OverviewNode, scene::Scene},
    wm::window_manager::WindowManager,
};
use std::rc::Rc;

#[test]
fn source_extra_visibility_tracks_actual_overview_activity_for_all_queries() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let surfaces = scene.root().add_child(Node::new("surfaces")).unwrap();
    let dispatcher = surfaces
        .with(|n| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), n))
        .unwrap();
    let windows = WindowManager::new(dispatcher, main.event_loop().clone(), Some(Seat::new()));
    let runtime =
        ShellDesksRuntime::attach(&windows, &surfaces, &Rc::new(Theme::default())).unwrap();
    let test_node = scene.root().add_child(Node::new("normal-content")).unwrap();
    let visible = runtime.visibility_predicate();
    let purposes = [
        VisibilityUse::OnScreen,
        VisibilityUse::TextureUpload,
        VisibilityUse::FrameCallbacks,
    ];
    assert!(purposes.iter().all(|p| !visible(&test_node, *p)));
    runtime
        .overview
        .with(|node| node.behavior::<OverviewNode>().unwrap().jump_to(node, 1.))
        .unwrap();
    assert!(purposes.iter().all(|p| visible(&test_node, *p)));
    runtime
        .overview
        .with(|node| node.behavior::<OverviewNode>().unwrap().jump_to(node, 0.))
        .unwrap();
    assert!(purposes.iter().all(|p| !visible(&test_node, *p)));
}
