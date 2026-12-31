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

// The actual decoration subtree, with an ordinary attached client buffer. A
// separate DamageTracker deliberately observes only this subtree: client
// buffer damage and surface-tree damage policy are independent contracts.
mod content_commits {
    use super::*;
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, sub_surface::SurfaceId, surface::SurfaceBuffer},
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
            output_render_context::OutputRenderContext, renderer::Renderer, texture::PixelFormat,
        },
        scene::{damage_tracker::DamageTracker, node::NodeRef, window_animation::WindowAnimation},
        wm::{types::center_pixel, window::Window},
    };
    use lawn_toolkit::{
        base::{
            geometry::{Point, PointF},
            region::Region,
        },
        ui::bitmap::Bitmap,
    };
    use std::{
        cell::{Cell, RefCell},
        fs::{File, OpenOptions},
        os::unix::fs::FileExt,
        path::{Path, PathBuf},
        rc::Rc,
    };

    const OUTPUT: Size = Size {
        width: 800,
        height: 600,
    };
    const CLIENT: Size = Size {
        width: 240,
        height: 160,
    };

    struct ClientBuffer {
        file: File,
        size: Size,
        buffer: Rc<dyn SurfaceBuffer>,
    }
    impl ClientBuffer {
        fn new(path: &Path, size: Size) -> Self {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap();
            let bytes = size.width * size.height * 4;
            file.set_len(bytes as u64).unwrap();
            let pool = ShmPool::create(file.try_clone().unwrap().into(), bytes).unwrap();
            let buffer = Rc::new(
                pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgrx8888)
                    .unwrap(),
            );
            Self { file, size, buffer }
        }
        fn change_pixel(&self, x: i32, y: i32) {
            let offset = ((y * self.size.width + x) * 4) as u64;
            self.file.write_all_at(&[0, 0, 255, 255], offset).unwrap();
        }
    }

    struct Fixture {
        _main: MainLoop,
        scene: Scene,
        tree: SurfaceDispatcher,
        wm: Rc<WindowManager>,
        runtime: Rc<DecorationRuntime>,
        window: Rc<Window>,
        root: SurfaceId,
        decoration: NodeRef,
        dir: PathBuf,
        buffer: ClientBuffer,
    }
    impl Fixture {
        fn new() -> Self {
            let main = MainLoop::new().unwrap();
            let scene = Scene::default();
            scene.set_size(OUTPUT);
            let tree =
                SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
            let wm = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
            let dir =
                std::env::temp_dir().join(format!("lawn-decoration-content-{}", Uuid::generate()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("appearance.conf");
            std::fs::write(&path, "[Appearance]\nDarkMode=false\n").unwrap();
            let runtime = DecorationRuntime::with_settings(
                &wm,
                scene.root().reference(),
                main.event_loop(),
                path,
                None,
                "org.cutefish.Services",
            );
            let buffer = ClientBuffer::new(&dir.join("pixels"), CLIENT);
            let (window, root) = tree
                .mutate(|t| {
                    wm.set_output_bounds(t, Rect::from(OUTPUT));
                    let root = t.create_surface();
                    let window = wm
                        .create_window(
                            t,
                            Some(root),
                            WindowInit {
                                requested_size: CLIENT,
                                decorated: true,
                                title: "A native title".into(),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    window.set_bounds(t, Rect::new(100, 100, CLIENT.width, CLIENT.height + 36));
                    wm.activation().activate(t, Some(&window));
                    t.surface_mut(root)
                        .unwrap()
                        .attach(Some(&buffer.buffer), Point::default());
                    t.commit(root);
                    window.node().unwrap().with(WindowAnimation::finish);
                    (window, root)
                })
                .unwrap();
            let decoration = window
                .visual_node()
                .unwrap()
                .with(|n| {
                    n.children()
                        .into_iter()
                        .find(|c| c.with(|node| node.name() == "decoration").unwrap_or(false))
                        .unwrap()
                })
                .unwrap();
            assert_eq!(
                decoration.with(|n| n.geometry()),
                Some(Rect::new(0, 0, CLIENT.width, CLIENT.height + 36))
            );
            Self {
                _main: main,
                scene,
                tree,
                wm,
                runtime,
                window,
                root,
                decoration,
                dir,
                buffer,
            }
        }
        fn commit(&self, damage: Option<Rect>) {
            self.tree
                .mutate(|t| {
                    if let Some(damage) = damage {
                        t.surface_mut(self.root).unwrap().damage(damage);
                    }
                    t.commit(self.root);
                })
                .unwrap();
        }
        fn revision(&self) -> u64 {
            self.decoration.with(|n| n.revision()).unwrap()
        }
        fn decoration_damage(&self, tracker: &mut DamageTracker) -> Region {
            self.decoration
                .with(|node| tracker.update(node, Rect::from(OUTPUT), 1., 0, None))
                .unwrap()
        }
        fn baseline(&self) -> DamageTracker {
            let mut tracker = DamageTracker::default();
            assert!(!self.decoration_damage(&mut tracker).is_empty());
            assert!(self.decoration_damage(&mut tracker).is_empty());
            tracker
        }
        fn assert_no_decoration_change(&self, damage: Option<Rect>) {
            self.assert_decoration_unchanged(|| self.commit(damage));
        }
        fn assert_decoration_unchanged(&self, commit: impl FnOnce()) {
            let mut tracker = self.baseline();
            let revision = self.revision();
            commit();
            assert_eq!(
                self.revision(),
                revision,
                "unchanged decoration was invalidated"
            );
            assert!(self.decoration_damage(&mut tracker).is_empty());
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    #[test]
    fn ordinary_small_client_commit_does_not_damage_server_decoration() {
        let f = Fixture::new();
        f.assert_no_decoration_change(Some(Rect::new(100, 100, 1, 1)));
    }

    #[test]
    fn empty_client_commit_does_not_damage_server_decoration() {
        let f = Fixture::new();
        f.assert_no_decoration_change(None);
    }

    #[test]
    fn content_geometry_changes_are_not_suppressed_even_while_hidden() {
        let f = Fixture::new();
        let mut tracker = f.baseline();
        let old = f.revision();
        // Same-sized commit but a changed window-surface offset: both the
        // visual and hit-test origins must move.
        let old_title_bar = f.window.frame().unwrap().title_bar_bounds();
        f.tree
            .mutate(|t| f.window.set_surface_origin(t, Point::new(7, 9)))
            .unwrap();
        assert_ne!(f.revision(), old);
        assert_eq!(
            f.window.frame().unwrap().title_bar_bounds(),
            old_title_bar.translated(7, 9)
        );
        assert!(!f.decoration_damage(&mut tracker).is_empty());
        // Resize arrives in the actual wl_surface-style commit rather than
        // requesting window bounds. Keep the hidden decoration up to date.
        f.tree.mutate(|t| f.window.set_visible(t, false)).unwrap();
        let resized = ClientBuffer::new(&f.dir.join("resized"), Size::new(300, 200));
        f.tree
            .mutate(|t| {
                t.surface_mut(f.root)
                    .unwrap()
                    .attach(Some(&resized.buffer), Point::default());
                t.commit(f.root);
            })
            .unwrap();
        assert_eq!(
            f.decoration.with(|n| n.geometry()),
            Some(Rect::new(7, 9, 300, 236))
        );
        f.assert_no_decoration_change(None);
        f.tree.mutate(|t| f.window.set_visible(t, true)).unwrap();
        assert!(f.decoration.with(|n| n.is_effectively_visible()).unwrap());
        assert_eq!(
            f.window.frame().unwrap().title_bar_bounds().size(),
            Size::new(300, 36)
        );
        f.assert_no_decoration_change(Some(Rect::new(10, 10, 1, 1)));
    }

    #[test]
    fn independent_appearance_and_frame_events_still_invalidate() {
        let f = Fixture::new();
        let mut previous = f.revision();
        let changed = |previous: &mut u64| {
            let current = f.revision();
            assert_ne!(current, *previous);
            *previous = current;
        };
        f.tree
            .mutate(|t| f.window.set_title(t, "New native title"))
            .unwrap();
        changed(&mut previous);
        f.tree
            .mutate(|t| f.wm.activation().activate(t, None))
            .unwrap();
        changed(&mut previous);
        let frame = f.window.frame().unwrap();
        let close = center_pixel(frame.caption_button_bounds()[0]);
        frame.on_pointer_motion(0, PointF::from(close));
        changed(&mut previous);
        frame.on_pointer_leave();
        changed(&mut previous);
        f.runtime.theme.set_colored_window_controls(true);
        changed(&mut previous);

        f.tree.mutate(|t| f.window.set_fullscreen(t, true)).unwrap();
        assert_eq!(f.decoration.with(|n| n.is_visible()), Some(false));
        // Fullscreen keeps the frame object but hides the node.
        let revision = f.revision();
        f.commit(None);
        assert_eq!(f.revision(), revision);
        f.tree
            .mutate(|t| f.window.set_fullscreen(t, false))
            .unwrap();
        assert_eq!(f.decoration.with(|n| n.is_visible()), Some(true));
        f.tree.mutate(|t| f.window.set_decorated(t, false)).unwrap();
        // Holding the frame would retain the object; let it drop before
        // checking actual detachment.
        drop(frame);
        assert!(!f.decoration.is_alive());
        f.tree.mutate(|t| f.window.set_decorated(t, true)).unwrap();
        assert!(f.window.frame().is_some());
    }

    #[derive(Default)]
    struct RootRequests {
        changed: Cell<usize>,
        clock: Cell<usize>,
    }
    impl RootRequests {
        fn attach(scene: &Scene) -> Rc<Self> {
            let requests = Rc::new(Self::default());
            scene.root().set_change_callback(Some(Rc::new({
                let requests = requests.clone();
                move || requests.changed.set(requests.changed.get() + 1)
            })));
            scene.root().set_frame_requested_callback(Some(Rc::new({
                let requests = requests.clone();
                move || requests.clock.set(requests.clock.get() + 1)
            })));
            requests
        }
        fn reset(&self) {
            self.changed.set(0);
            self.clock.set(0);
        }
    }

    // Real Scene per-output histories. A modeled accepted/presented image
    // pays the observed debt; there is no actual KMS/scanout in this fixture.
    // Native runtime sends ordinary hints to the local demand check, whereas
    // the separate root clock callback unconditionally wakes every head.
    fn heads() -> [OutputRenderContext; 2] {
        [
            OutputRenderContext {
                output_id: "left".into(),
                logical_viewport: Rect::new(0, 0, 600, 600),
                native_target_size: Size::new(600, 600),
                ..Default::default()
            },
            OutputRenderContext {
                output_id: "right".into(),
                logical_viewport: Rect::new(600, 0, 200, 600),
                native_target_size: Size::new(200, 600),
                ..Default::default()
            },
        ]
    }
    fn settle(scene: &Scene, heads: &mut [OutputRenderContext; 2]) {
        for context in heads {
            context.frame += 1;
            scene.stage_scanout(context);
            assert!(scene.accept_frame(&context.output_id, context.frame));
            assert!(scene.present_frame(&context.output_id, context.frame));
            assert!(!scene.has_damage(context));
        }
    }
    fn demand(scene: &Scene, heads: &[OutputRenderContext; 2]) -> [bool; 2] {
        [scene.has_damage(&heads[0]), scene.has_damage(&heads[1])]
    }

    #[test]
    fn hidden_title_and_offset_updates_keep_debt_without_broadcasting_a_clock() {
        let f = Fixture::new();
        let requests = RootRequests::attach(&f.scene);
        let mut outputs = heads();
        settle(&f.scene, &mut outputs);
        f.window.set_presentation_hidden(true);
        // Do not conflate WM visibility with the actual presented ancestry.
        assert!(f.window.is_visible());
        assert!(!f.decoration.with(|n| n.is_effectively_visible()).unwrap());
        assert!(requests.changed.get() > 0);
        assert_eq!(demand(&f.scene, &outputs), [true, false]);
        settle(&f.scene, &mut outputs);
        requests.reset();

        let before = f.revision();
        f.tree
            .mutate(|t| f.window.set_title(t, "Hidden title"))
            .unwrap();
        let title_revision = f.revision();
        assert_ne!(title_revision, before);
        f.tree
            .mutate(|t| f.window.set_surface_origin(t, Point::new(7, 9)))
            .unwrap();
        assert_ne!(f.revision(), title_revision);
        assert_eq!(f.decoration.with(|n| n.position()), Some(Point::new(7, 9)));
        assert_eq!(
            requests.clock.get(),
            0,
            "hidden decoration requested the shared animation clock"
        );
        assert_eq!(requests.changed.get(), 0);
        assert_eq!(demand(&f.scene, &outputs), [false, false]);

        f.window.set_presentation_hidden(false);
        assert!(f.decoration.with(|n| n.is_effectively_visible()).unwrap());
        assert!(requests.changed.get() > 0);
        assert_eq!(requests.clock.get(), 0);
        assert_eq!(demand(&f.scene, &outputs), [true, false]);
        settle(&f.scene, &mut outputs);
    }

    #[test]
    fn visible_title_and_detach_emit_local_damage_not_global_clock_edges() {
        let f = Fixture::new();
        let requests = RootRequests::attach(&f.scene);
        let mut outputs = heads();
        settle(&f.scene, &mut outputs);
        f.tree
            .mutate(|t| f.window.set_title(t, "Visible title"))
            .unwrap();
        assert!(requests.changed.get() > 0);
        assert_eq!(requests.clock.get(), 0);
        assert_eq!(demand(&f.scene, &outputs), [true, false]);
        settle(&f.scene, &mut outputs);
        requests.reset();

        f.tree.mutate(|t| f.window.set_decorated(t, false)).unwrap();
        assert!(!f.decoration.is_alive());
        assert!(requests.changed.get() > 0);
        assert_eq!(requests.clock.get(), 0);
        assert_eq!(demand(&f.scene, &outputs), [true, false]);
        settle(&f.scene, &mut outputs);
    }

    #[test]
    fn snapped_restore_artwork_changes_at_identical_decoration_geometry() {
        let f = Fixture::new();
        f.tree.mutate(|t| f.window.snap_primary(t)).unwrap();
        assert!(f.window.state().is_snapped());
        f.window.node().unwrap().with(WindowAnimation::finish);
        let requests = RootRequests::attach(&f.scene);
        let geometry = f.decoration.with(|n| n.geometry());
        let revision = f.revision();
        f.tree
            .mutate(|t| f.window.set_restoring_from_drag_internal(t, true))
            .unwrap();
        assert!(f.window.is_restoring_from_drag());
        assert_eq!(f.decoration.with(|n| n.geometry()), geometry);
        assert_ne!(f.revision(), revision);
        assert!(requests.changed.get() > 0);
        assert_eq!(requests.clock.get(), 0);

        let revision = f.revision();
        requests.reset();
        f.tree
            .mutate(|t| f.window.set_restoring_from_drag_internal(t, false))
            .unwrap();
        assert_eq!(f.decoration.with(|n| n.geometry()), geometry);
        assert_ne!(f.revision(), revision);
        assert!(requests.changed.get() > 0);
        assert_eq!(requests.clock.get(), 0);
    }

    #[test]
    fn software_render_preserves_caption_and_updates_client_pixel() {
        let f = Fixture::new();
        let ctx = EglContext::create_surfaceless(8).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&ctx, OUTPUT).unwrap(),
        ));
        let mut renderer = EglRenderer::new(ctx);
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(OUTPUT),
            native_target_size: OUTPUT,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target));
        let paint = |renderer: &mut EglRenderer| -> Bitmap<'static> {
            f.tree
                .mutate(|t| t.update_surface_textures(renderer, None))
                .unwrap();
            renderer.render_to_image(OUTPUT, |r: &mut EglRenderer| f.scene.draw_tree(r))
        };
        let before = paint(&mut renderer);
        let client = f.window.content_bounds().top_left() + Point::new(100, 100);
        assert_eq!(before.pixel(client.x, client.y), 0xff000000);
        let bar = f.window.frame().unwrap().title_bar_bounds();
        f.buffer.change_pixel(100, 100);
        // The first upload copied SHM and released the client's attachment.
        // Publish the new pixel through a fresh claim on the same buffer;
        // damage without an attachment must not read released storage.
        f.assert_decoration_unchanged(|| {
            f.tree
                .mutate(|t| {
                    let surface = t.surface_mut(f.root).unwrap();
                    surface.attach(Some(&f.buffer.buffer), Point::default());
                    surface.damage_buffer(Rect::new(100, 100, 1, 1));
                    t.commit(f.root);
                })
                .unwrap();
        });
        let after = paint(&mut renderer);
        assert_eq!(after.pixel(client.x, client.y), 0xffff0000);
        for y in bar.y()..bar.bottom() {
            for x in bar.x()..bar.right() {
                assert_eq!(
                    before.pixel(x, y),
                    after.pixel(x, y),
                    "caption pixel {x},{y}"
                );
            }
        }
        f.runtime.theme.set_dark_mode(true);
        let dark = paint(&mut renderer);
        let x = bar.right() - 25;
        let y = bar.y() + 15;
        assert_ne!(after.pixel(x, y), dark.pixel(x, y));
        assert_eq!(
            dark.pixel(client.x, client.y),
            after.pixel(client.x, client.y)
        );
    }
}
