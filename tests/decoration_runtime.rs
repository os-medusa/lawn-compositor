// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    decoration::runtime::DecorationRuntime,
    input::seat::Seat,
    scene::scene::Scene,
    wm::{
        shadow_types::ShadowElevation,
        window::WindowHost,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    uuid::Uuid,
};
#[test]
fn original_shell_owners_share_theme_frame_shadow_and_live_style() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let size = Size::new(800, 600);
    scene.set_size(size);
    let t = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(t.clone(), main.event_loop().clone(), Some(Seat::new()));
    let dir = std::env::temp_dir().join(format!("lawn-deco-owner-{}", Uuid::generate()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("services.conf");
    std::fs::write(&path, "[Appearance]\nDarkMode=true\nAccentColor=2\n").unwrap();
    let owner = DecorationRuntime::with_settings(
        &wm,
        scene.root().reference(),
        main.event_loop(),
        path,
        None,
        "org.cutefish.Services",
    );
    assert_eq!(wm.visual_style(), owner.theme.visual_style());
    let w = t
        .mutate(|tree| {
            wm.set_output_bounds(tree, Rect::from(size));
            let surf = tree.create_surface();
            let w = wm
                .create_window(
                    tree,
                    Some(surf),
                    WindowInit {
                        requested_size: Size::new(400, 300),
                        decorated: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            wm.activation().activate(tree, Some(&w));
            w
        })
        .unwrap();
    assert!(w.frame().is_some());
    assert!(owner.shadows.shadow_for_window(&w).is_some());
    let names = w
        .node()
        .unwrap()
        .with(|n| {
            n.children()
                .iter()
                .map(|c| c.with(|n| n.name()).unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(names[0], "shadow");
    assert_eq!(
        t.read(|tree| owner.shadows.elevation_for_window(tree, &w)),
        ShadowElevation::Active
    );
    owner.theme.set_dark_mode(false);
    assert_eq!(wm.visual_style(), owner.theme.visual_style());
    t.mutate(|_| owner.theme.set_accent_color(4)).unwrap();
    assert_eq!(wm.visual_style(), owner.theme.visual_style());
    owner.release_render_resources();
    drop(owner);
    assert!(wm.frame_provider().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}
