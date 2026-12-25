// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Source shadow_controller_test.cpp, real WM, ShellSurface, scene and software GLES.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shm_pool::ShmPool, sub_surface::SurfaceHierarchy,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    decoration::{
        decoration_theme::Theme,
        raster::Corners,
        shadow_node::{ShadowNode, ShadowProvider},
    },
    input::{seat::Seat, types::Timestamp},
    render::texture::PixelFormat,
    scene::{
        node::{Content, NodeRef},
        scene::Scene,
        window_visual_node::{WindowVisualMode, WindowVisualNode},
    },
    wm::{
        shadow_controller::ShadowController,
        shadow_types::ShadowElevation as Elevation,
        shell_surface::{DecorationMode, ShellSurface},
        types::{Insets, ResizeEdge, WindowRole, WindowStateType, center_pixel},
        window::Window,
        window_frame::{FrameArea, FrameProvider, WindowFrame},
        window_manager::WindowManager,
        window_shadow::WindowShadow,
        wm_shadow_controller_delegate::WmShadowControllerDelegate,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, Size},
        region::Region,
    },
    ui::{geometry::PointF as UiPoint, path::Path},
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::Write,
    rc::Rc,
};
struct Frame;
impl WindowFrame for Frame {
    fn extents(&self) -> Insets {
        Insets::new(0, 36, 0, 0)
    }
    fn input_bounds(&self) -> Rect {
        Rect::default()
    }
    fn area_at(&self, _: PointF) -> FrameArea {
        FrameArea::None
    }
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) -> bool {
        false
    }
    fn on_pointer_button(&self, _: Timestamp, _: PointF, _: bool) -> bool {
        false
    }
    fn on_pointer_leave(&self) {}
    fn is_tracking_press(&self) -> bool {
        false
    }
}
struct Frames;
impl FrameProvider for Frames {
    fn create_frame(&self, _: &Window) -> Option<Rc<dyn WindowFrame>> {
        Some(Rc::new(Frame))
    }
    fn default_extents(&self) -> Insets {
        Frame.extents()
    }
}
struct Fixture {
    _main: MainLoop,
    scene: Scene,
    tree: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    theme: Rc<Theme>,
    controller: RefCell<Option<Rc<ShadowController>>>,
    shells: RefCell<Vec<Rc<ShellSurface>>>,
    buffers: RefCell<Vec<Rc<dyn SurfaceBuffer>>>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let mut scene = Scene::default();
        scene.set_size(Size::new(1000, 800));
        scene.set_background(lawn_compositor::render::renderer::Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        });
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
        manager.set_frame_provider(Some(Rc::new(Frames)));
        tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        let theme = Rc::new(Theme::default());
        let controller = ShadowController::new(
            &manager,
            Some(ShadowProvider::new(&theme)),
            Some(Rc::new(WmShadowControllerDelegate)),
        );
        Self {
            _main: main,
            scene,
            tree,
            manager,
            theme,
            controller: RefCell::new(Some(controller)),
            shells: RefCell::default(),
            buffers: RefCell::default(),
        }
    }
    fn controller(&self) -> Rc<ShadowController> {
        self.controller.borrow().as_ref().unwrap().clone()
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.tree.mutate(f).unwrap();
    }
    fn shell(&self) -> (Rc<ShellSurface>, Rc<Cell<u32>>) {
        let s = self
            .tree
            .mutate(|t| {
                let root = t.create_surface();
                ShellSurface::new(t, self.tree.clone(), &self.manager, root).unwrap()
            })
            .unwrap();
        let serial = Rc::new(Cell::new(0u32));
        let slot = serial.clone();
        s.set_configure_callback(Some(Rc::new(move |_| {
            slot.set(slot.get() + 1);
            slot.get()
        })));
        self.shells.borrow_mut().push(s.clone());
        (s, serial)
    }
    fn attach(&self, t: &mut SurfaceHierarchy, s: &ShellSurface, size: Size) {
        let bytes = size.width * size.height * 4;
        let mut file = File::from(
            rustix::fs::memfd_create("shadow-controller", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(bytes as u64).unwrap();
        file.write_all(&[0, 0, 255, 255].repeat((bytes / 4) as usize))
            .unwrap();
        let pool = ShmPool::create(file.into(), bytes).unwrap();
        let b: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        t.surface_mut(s.root_surface().unwrap())
            .unwrap()
            .attach(Some(&b), Point::default());
        self.buffers.borrow_mut().push(b);
    }
    fn toplevel(
        &self,
        size: Size,
        ssd: bool,
        geometry: Option<Rect>,
    ) -> (Rc<ShellSurface>, Rc<Cell<u32>>) {
        let (s, serial) = self.shell();
        self.edit(|t| {
            assert!(s.set_toplevel(t));
            s.set_has_decoration_object(t, true);
            s.set_requested_decoration_mode(
                t,
                Some(if ssd {
                    DecorationMode::ServerSide
                } else {
                    DecorationMode::ClientSide
                }),
            );
            t.commit(s.root_surface().unwrap());
            assert!(s.acknowledge_configure(serial.get()));
            if let Some(geometry) = geometry {
                s.set_geometry(geometry);
            }
            self.attach(t, &s, size);
            t.commit(s.root_surface().unwrap());
        });
        (s, serial)
    }
    fn popup(&self, parent: &Rc<ShellSurface>, size: Size) -> Rc<ShellSurface> {
        let (s, _) = self.shell();
        s.set_configure_callback(None);
        self.edit(|t| {
            assert!(s.set_popup(t, parent, Rect::from_origin_size(Point::new(10, 20), size)));
            s.set_geometry(Rect::from(size));
            self.attach(t, &s, size);
            t.commit(s.root_surface().unwrap());
        });
        s
    }
    fn shadow(&self, w: &Window) -> Rc<dyn WindowShadow> {
        self.controller().shadow_for_window(w).unwrap()
    }
    fn node(&self, w: &Window) -> NodeRef {
        w.node()
            .unwrap()
            .with(|n| {
                n.children()
                    .into_iter()
                    .find(|child| {
                        child
                            .with(|child| child.behavior::<ShadowNode>().is_some())
                            .unwrap_or(false)
                    })
                    .unwrap()
            })
            .unwrap()
    }
    fn elevation(&self, w: &Window) -> Elevation {
        self.shadow(w).elevation()
    }
    fn margins(&self, w: &Window) -> lawn_toolkit::base::geometry::Insets {
        self.node(w)
            .with(|n| n.behavior::<ShadowNode>().unwrap().margins())
            .unwrap()
    }
    fn geometry(&self, w: &Window) -> Rect {
        self.node(w).with(|n| n.geometry()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let shells = std::mem::take(self.shells.get_mut());
        self.tree
            .mutate(|t| {
                for s in shells {
                    s.shutdown(t);
                }
                self.manager.shutdown(t);
            })
            .unwrap();
        self.controller.get_mut().take();
    }
}
#[test]
fn source_shadow_server_and_client_decorations_stack_and_actual_activation() {
    let f = Fixture::new();
    let (a, _) = f.toplevel(Size::new(400, 300), true, None);
    let w = a.window().unwrap();
    assert!(w.is_decorated());
    assert_eq!(f.elevation(&w), Elevation::Active);
    let node = f.node(&w);
    assert_eq!(node.with(|n| n.parent()).flatten(), w.node());
    assert_eq!(
        w.node().unwrap().with(|n| n.children()[0].clone()).unwrap(),
        node
    );
    assert_eq!(node.with(|n| n.content()).unwrap(), Content::Translucent);
    let margins = f.margins(&w);
    assert!(margins.left > 0 && margins.top > 0);
    assert_eq!(
        f.shadow(&w).shadow_bounds(),
        w.bounds().margins_added(margins)
    );
    let (b, _) = f.toplevel(Size::new(400, 300), false, Some(Rect::new(0, 0, 400, 300)));
    let other = b.window().unwrap();
    assert!(!other.is_decorated());
    assert_eq!(f.elevation(&other), Elevation::Active);
    assert_eq!(f.elevation(&w), Elevation::Inactive);
    for current in [&w, &other] {
        f.node(current).with(|n| {
            let sh = n.behavior::<ShadowNode>().unwrap();
            assert_eq!(sh.corners(), Corners::all());
            assert_eq!(sh.radius(), f.theme.metrics().corner_radius);
        });
    }
    f.edit(|t| f.manager.activation().activate(t, Some(&w)));
    assert_eq!(f.elevation(&w), Elevation::Active);
    assert_eq!(f.elevation(&other), Elevation::Inactive);
    assert_eq!(f.margins(&w), f.margins(&other));
    f.edit(|t| other.set_decorated(t, true));
    assert_eq!(
        other
            .node()
            .unwrap()
            .with(|n| n.children()[0].clone())
            .unwrap(),
        f.node(&other)
    );
    f.edit(|t| other.set_decorated(t, false));
}
#[test]
fn source_shadow_dock_glass_clipping_tall_panel_osd_and_visibility() {
    let f = Fixture::new();
    let (s, _) = f.toplevel(Size::new(800, 86), false, None);
    let w = s.window().unwrap();
    let root = w.root_surface().unwrap();
    f.edit(|t| {
        w.set_role(t, WindowRole::Dock);
        t.surface_mut(root)
            .unwrap()
            .set_background_blur(Rect::new(200, 0, 400, 86), 28);
        t.commit(root);
        f.controller()
            .handle_possible_shadow_visibility_change(t, &w);
    });
    assert_eq!(f.elevation(&w), Elevation::Dock);
    assert_eq!(
        f.geometry(&w),
        Rect::new(200, 0, 400, 86).margins_added(f.margins(&w))
    );
    f.edit(|t| {
        t.surface_mut(root)
            .unwrap()
            .set_background_blur(Rect::new(-50, 0, 400, 86), 28);
        t.commit(root);
    });
    assert_eq!(
        f.geometry(&w),
        Rect::new(0, 0, 350, 86).margins_added(f.margins(&w))
    );
    f.node(&w).with(|n| {
        assert_eq!(
            n.behavior::<ShadowNode>().unwrap().corners(),
            Corners {
                top_left: false,
                top_right: true,
                bottom_left: false,
                bottom_right: true
            }
        )
    });
    use lawn_toolkit::base::geometry::RectF;
    let visual = f.tree.read(|t| {
        lawn_compositor::wm::window_visual_controller::WindowVisualController::evaluate(
            &w,
            t,
            &f.theme.visual_style(),
        )
    });
    let origin = visual.surface_origin;
    assert_eq!(
        visual.outline_shape.bounds,
        RectF::from(Rect::new(-50, 0, 400, 86))
            .translated(f64::from(origin.x), f64::from(origin.y))
    );
    assert_eq!(
        visual.outline_clip,
        RectF::from(Rect::new(0, 0, 800, 86)).translated(f64::from(origin.x), f64::from(origin.y))
    );
    f.edit(|t| {
        t.surface_mut(root)
            .unwrap()
            .set_background_blur(Rect::new(200, 0, 400, 86), 28);
        t.commit(root);
    });
    assert!(f.tree.read(|t| {
        lawn_compositor::wm::window_visual_controller::WindowVisualController::evaluate(
            &w,
            t,
            &f.theme.visual_style(),
        )
        .outline_clip
        .is_empty()
    }));
    f.edit(|t| w.set_visible(t, false));
    assert_eq!(f.elevation(&w), Elevation::None);
    let (s, _) = f.toplevel(Size::new(1200, 204), false, None);
    let dock = s.window().unwrap();
    let root = dock.root_surface().unwrap();
    f.edit(|t| {
        dock.set_role(t, WindowRole::Dock);
        t.surface_mut(root)
            .unwrap()
            .set_background_blur(Rect::new(200, 0, 800, 204), 66);
        t.commit(root);
    });
    assert_eq!(f.elevation(&dock), Elevation::Dock);
    assert_eq!(
        f.geometry(&dock),
        Rect::new(200, 0, 800, 204).margins_added(f.margins(&dock))
    );
    let (s, _) = f.toplevel(Size::new(296, 64), false, None);
    let osd = s.window().unwrap();
    f.edit(|t| {
        osd.set_role(t, WindowRole::Osd);
        f.controller()
            .handle_possible_shadow_visibility_change(t, &osd);
    });
    assert_eq!(f.elevation(&osd), Elevation::Osd);
}
fn polygon(points: &[(f64, f64)]) -> Path {
    let mut p = Path::new();
    p.move_to(UiPoint {
        x: points[0].0,
        y: points[0].1,
    });
    for (x, y) in &points[1..] {
        p.line_to(UiPoint { x: *x, y: *y });
    }
    p.close();
    p
}
#[test]
fn source_shadow_body_shape_decline_and_opacity_only_updates() {
    let f = Fixture::new();
    let (s, _) = f.toplevel(Size::new(200, 160), false, None);
    let w = s.window().unwrap();
    let root = w.root_surface().unwrap();
    let body = polygon(&[
        (100., 0.),
        (112., 12.),
        (200., 12.),
        (200., 160.),
        (0., 160.),
        (0., 12.),
        (88., 12.),
    ]);
    f.edit(|t| t.set_body_shape(root, body.clone()));
    assert_eq!(f.elevation(&w), Elevation::Active);
    f.node(&w)
        .with(|n| assert!(!n.behavior::<ShadowNode>().unwrap().silhouette().is_empty()));
    w.visual_node().unwrap().with(|n| {
        let v = n.behavior::<WindowVisualNode>().unwrap().state();
        assert_eq!(v.mode, WindowVisualMode::PreserveClient);
        assert!(!v.clip_content);
        assert!(!v.draw_outline);
    });
    f.edit(|t| t.set_casts_shadow(root, false));
    assert_eq!(f.elevation(&w), Elevation::None);
    assert!(f.shadow(&w).shadow_bounds().is_empty());
    f.edit(|t| {
        t.set_casts_shadow(root, true);
        t.set_body_shape(root, Path::new());
    });
    assert_eq!(f.elevation(&w), Elevation::Active);
    f.node(&w)
        .with(|n| assert!(n.behavior::<ShadowNode>().unwrap().silhouette().is_empty()));
    let shadow = f.shadow(&w);
    let bounds = shadow.shadow_bounds();
    for value in [0.25, 0., 1.] {
        f.edit(|t| t.set_shadow_opacity(root, value));
        assert_eq!(shadow.opacity(), value);
        assert_eq!(shadow.elevation(), Elevation::Active);
        assert_eq!(shadow.shadow_bounds(), bounds);
    }
}
#[test]
fn source_shadow_exterior_decoration_and_ahead_of_client_geometry() {
    let f = Fixture::new();
    let (s, _) = f.toplevel(
        Size::new(460, 350),
        false,
        Some(Rect::new(30, 20, 400, 300)),
    );
    let w = s.window().unwrap();
    assert_eq!(w.client_exterior_insets(), Insets::new(30, 20, 30, 30));
    assert!(w.has_client_exterior_decoration());
    assert_eq!(f.elevation(&w), Elevation::Active);
    assert_eq!(
        f.geometry(&w),
        Rect::new(0, 0, 400, 300).margins_added(f.margins(&w))
    );
    f.edit(|t| {
        s.set_geometry(Rect::new(0, 0, 460, 350));
        t.commit(s.root_surface().unwrap());
    });
    assert!(!w.has_client_exterior_decoration());
    assert_eq!(f.elevation(&w), Elevation::Active);
    let (s, _) = f.toplevel(Size::new(460, 350), true, Some(Rect::new(30, 20, 400, 300)));
    let w = s.window().unwrap();
    assert!(w.is_decorated() && w.has_client_exterior_decoration());
    assert_eq!(f.elevation(&w), Elevation::Active);
    let (s, _) = f.toplevel(Size::new(400, 300), false, Some(Rect::new(0, 0, 400, 300)));
    let w = s.window().unwrap();
    f.edit(|t| {
        f.attach(t, &s, Size::new(500, 380));
        t.commit(s.root_surface().unwrap());
    });
    assert_eq!(w.client_exterior_insets(), Insets::new(0, 0, 100, 80));
    assert!(!w.has_client_exterior_decoration());
    assert_eq!(f.elevation(&w), Elevation::Active);
    assert_eq!(
        f.tree.read(|t| w.presented_bounds(t)),
        Rect::new(0, 0, 500, 380)
    );
    f.edit(|t| {
        s.set_geometry(Rect::new(0, 0, 500, 380));
        t.commit(s.root_surface().unwrap());
    });
    assert_eq!(w.client_exterior_insets(), Insets::default());
}
#[test]
fn source_shadow_popup_body_and_client_margin_policy() {
    let f = Fixture::new();
    let (parent, _) = f.toplevel(Size::new(400, 300), false, None);
    let popup = f.popup(&parent, Size::new(120, 90));
    let w = popup.window().unwrap();
    let root = w.root_surface().unwrap();
    assert_eq!(f.elevation(&w), Elevation::None);
    f.edit(|t| {
        t.surface_mut(root)
            .unwrap()
            .set_background_blur(Rect::new(4, 4, 112, 82), 8);
        t.commit(root);
    });
    assert_eq!(f.elevation(&w), Elevation::MenuOrTooltip);
    f.edit(|t| {
        t.surface_mut(root)
            .unwrap()
            .set_input_region(&Region::from(Rect::new(4, 4, 112, 82)));
        t.commit(root);
    });
    assert_eq!(w.client_input_insets(), Insets::new(4, 4, 4, 4));
    assert_eq!(f.elevation(&w), Elevation::None);
    f.edit(|t| {
        t.surface_mut(root)
            .unwrap()
            .set_input_region(&Region::from(Rect::new(0, 4, 116, 82)));
        t.commit(root);
    });
    assert!(!w.has_client_input_margin());
    assert_eq!(f.elevation(&w), Elevation::MenuOrTooltip);
}
#[test]
fn source_shadow_state_drag_fullscreen_minimize_and_restore() {
    use lawn_compositor::wm::toplevel_event_handler::DragResult;
    let f = Fixture::new();
    let (s, _) = f.toplevel(Size::new(400, 300), true, None);
    let w = s.window().unwrap();
    let (other, _) = f.toplevel(Size::new(400, 300), true, None);
    let other = other.window().unwrap();
    assert_eq!(f.elevation(&w), Elevation::Inactive);
    f.edit(|t| {
        assert!(f.manager.event_handler().begin_move(
            t,
            &w,
            PointF::from(center_pixel(w.bounds())),
            None
        ))
    });
    assert!(w.is_dragged());
    assert_eq!(f.elevation(&w), Elevation::Active);
    f.edit(|t| {
        f.manager
            .event_handler()
            .complete_drag(t, DragResult::Success)
    });
    assert_eq!(f.elevation(&w), Elevation::Inactive);
    f.edit(|t| f.manager.activation().activate(t, Some(&w)));
    let normal = w.bounds();
    assert_eq!(f.elevation(&w), Elevation::Active);
    f.edit(|t| w.maximize(t));
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    assert_eq!(f.elevation(&w), Elevation::Active);
    assert_eq!(f.shadow(&w).content_bounds(), w.bounds());
    f.edit(|t| w.restore(t));
    assert_eq!(f.elevation(&w), Elevation::Active);
    assert_eq!(f.shadow(&w).content_bounds(), normal);
    f.edit(|t| w.set_fullscreen(t, true));
    assert_eq!(f.elevation(&w), Elevation::None);
    f.edit(|t| w.set_fullscreen(t, false));
    assert_eq!(f.elevation(&w), Elevation::Active);
    f.edit(|t| w.minimize(t));
    assert_eq!(f.elevation(&w), Elevation::None);
    f.edit(|t| w.restore(t));
    assert_eq!(f.elevation(&w), Elevation::Inactive);
    assert_eq!(f.elevation(&other), Elevation::Active);
}
#[test]
fn source_shadow_bounds_follow_committed_client_content_during_resize() {
    use lawn_compositor::wm::toplevel_event_handler::DragResult;
    let f = Fixture::new();
    let (s, serial) = f.toplevel(Size::new(400, 300), false, None);
    let w = s.window().unwrap();
    let margins = f.margins(&w);
    f.edit(|t| w.set_bounds(t, Rect::new(120, 90, 400, 300)));
    assert_eq!(f.shadow(&w).content_bounds(), Rect::new(120, 90, 400, 300));
    assert_eq!(
        f.shadow(&w).shadow_bounds(),
        w.bounds().margins_added(margins)
    );
    let p = PointF::new(
        f64::from(w.bounds().right() - 1),
        f64::from(w.bounds().bottom() - 1),
    );
    f.edit(|t| {
        assert!(
            f.manager
                .event_handler()
                .begin_resize(t, &w, ResizeEdge::BottomRight, p, None)
        );
        f.manager
            .event_handler()
            .on_pointer_motion(t, p + PointF::new(100., 80.));
    });
    assert_eq!(w.bounds().size(), Size::new(500, 380));
    assert_eq!(
        f.geometry(&w),
        Rect::new(0, 0, 400, 300).margins_added(margins)
    );
    f.edit(|t| {
        assert!(s.acknowledge_configure(serial.get()));
        f.attach(t, &s, Size::new(500, 380));
        t.commit(s.root_surface().unwrap());
    });
    assert_eq!(
        f.geometry(&w),
        Rect::new(0, 0, 500, 380).margins_added(margins)
    );
    f.edit(|t| {
        f.manager
            .event_handler()
            .complete_drag(t, DragResult::Success)
    });
}
#[test]
fn source_shadow_provider_late_adoption_null_provider_and_retirement() {
    let f = Fixture::new();
    f.controller.borrow_mut().take();
    let (s, _) = f.toplevel(Size::new(400, 300), true, None);
    let w = s.window().unwrap();
    let none = ShadowController::new(&f.manager, None, Some(Rc::new(WmShadowControllerDelegate)));
    assert!(none.shadow_for_window(&w).is_none());
    drop(none);
    let controller = ShadowController::new(
        &f.manager,
        Some(ShadowProvider::new(&f.theme)),
        Some(Rc::new(WmShadowControllerDelegate)),
    );
    *f.controller.borrow_mut() = Some(controller.clone());
    let shadow = f.shadow(&w);
    let node = f.node(&w);
    let window_node = w.node().unwrap();
    assert_eq!(shadow.elevation(), Elevation::Active);
    f.edit(|t| s.shutdown(t));
    assert!(controller.shadow_for_window(&w).is_none());
    assert!(!node.is_alive());
    assert!(shadow.shadow_bounds().is_empty());
    if window_node.is_alive() {
        assert!(!window_node.with(|n| n.children().contains(&node)).unwrap());
    }
    drop(controller);
    f.controller.borrow_mut().take();
}

#[test]
#[allow(unsafe_code)]
fn native_actual_wm_shadow_renders_moves_fades_and_hides_on_mesa() {
    use glow::HasContext;
    use lawn_compositor::render::renderer::Renderer;
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
    };
    let f = Fixture::new();
    let (s, _) = f.toplevel(Size::new(300, 200), false, None);
    let w = s.window().unwrap();
    // Isolate the steady-state shadow's real pixels from the separately
    // tested compositor opening/closing/bounds animations.
    use lawn_compositor::scene::window_animation::{AnimationStyle, WindowAnimation};
    w.node().unwrap().with(|n| {
        WindowAnimation::set_style(n, AnimationStyle::None);
        WindowAnimation::finish(n);
    });
    f.edit(|t| w.set_bounds(t, Rect::new(150, 100, 300, 200)));
    let size = f.scene.size();
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    f.tree
        .mutate(|t| t.update_surface_textures(&mut renderer, None))
        .unwrap();
    let pixel = |x: i32, y: i32| {
        let mut result = [0u8; 4];
        let gl = context.gl().unwrap();
        // The native offscreen target is owned by this isolated test.
        unsafe {
            gl.read_pixels(
                x,
                size.height - y - 1,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut result)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        result
    };
    f.scene.render(&mut renderer);
    assert!(pixel(300, 316)[0] < 250);
    assert_eq!(pixel(300, 200)[0], 255);
    assert!(pixel(300, 200)[1] < 10); // uploaded red SHM body
    let full = pixel(300, 316)[0];
    f.edit(|t| t.set_shadow_opacity(w.root_surface().unwrap(), 0.25));
    f.scene.render(&mut renderer);
    let faded = pixel(300, 316)[0];
    assert!(faded > full && faded < 255);
    f.edit(|t| {
        t.set_shadow_opacity(w.root_surface().unwrap(), 1.);
        w.set_bounds(t, Rect::new(500, 100, 300, 200));
    });
    f.scene.render(&mut renderer);
    assert_eq!(pixel(300, 316)[0], 255);
    assert!(pixel(650, 316)[0] < 250);
    f.edit(|t| w.set_hidden(t, true));
    f.scene.render(&mut renderer);
    assert_eq!(pixel(650, 316)[0], 255);
    f.edit(|t| w.set_hidden(t, false));
    f.scene.render(&mut renderer);
    assert!(pixel(650, 316)[0] < 250);
    f.edit(|t| s.shutdown(t));
    f.scene.render(&mut renderer);
    assert_eq!(pixel(650, 316)[0], 255);
}

#[test]
fn source_shadow_drag_restore_keeps_active_shadow_and_client_margin_visuals() {
    use lawn_compositor::wm::toplevel_event_handler::DragResult;
    let f = Fixture::new();
    for margins in [false, true] {
        let geometry = margins.then(|| Rect::new(12, 12, 400, 300));
        let size = if margins {
            Size::new(424, 324)
        } else {
            Size::new(400, 300)
        };
        let (s, serial) = f.toplevel(size, false, geometry);
        let w = s.window().unwrap();
        f.edit(|t| {
            w.maximize(t);
            assert!(s.acknowledge_configure(serial.get()));
            let maximized = w.bounds().size();
            if margins {
                s.set_geometry(Rect::from(maximized));
            }
            f.attach(t, &s, maximized);
            t.commit(s.root_surface().unwrap());
        });
        assert_eq!(f.elevation(&w), Elevation::Active);
        let maximized = w.bounds().size();
        assert_eq!(f.tree.read(|t| w.presented_bounds(t).size()), maximized);
        f.edit(|t| {
            assert!(
                f.manager
                    .event_handler()
                    .begin_move(t, &w, PointF::new(500., 10.), None)
            );
            f.manager
                .event_handler()
                .on_pointer_motion(t, PointF::new(500., 300.));
        });
        assert!(w.is_restoring_from_drag());
        assert!(w.bounds().width() < maximized.width);
        assert_eq!(f.elevation(&w), Elevation::Active);
        if margins {
            w.visual_node().unwrap().with(|n| {
                assert_eq!(
                    n.behavior::<WindowVisualNode>()
                        .unwrap()
                        .state()
                        .shape
                        .radius,
                    14.
                )
            });
        }
        f.edit(|t| {
            assert!(s.acknowledge_configure(serial.get()));
            let content = w.content_bounds().size();
            if margins {
                s.set_geometry(Rect::from_origin_size(Point::new(12, 12), content));
            }
            let size = if margins {
                content + Size::new(24, 24)
            } else {
                content
            };
            f.attach(t, &s, size);
            t.commit(s.root_surface().unwrap());
        });
        assert_eq!(f.elevation(&w), Elevation::Active);
        assert_eq!(f.shadow(&w).content_bounds().size(), w.bounds().size());
        if margins {
            w.visual_node().unwrap().with(|n| {
                let v = n.behavior::<WindowVisualNode>().unwrap().state();
                assert_eq!(v.shape.radius, 14.);
                assert!(v.draw_outline);
            });
        }
        f.edit(|t| {
            f.manager
                .event_handler()
                .complete_drag(t, DragResult::Success)
        });
        assert_eq!(f.elevation(&w), Elevation::Active);
    }
}
