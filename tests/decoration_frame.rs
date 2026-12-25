// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source tests/decoration_test.cpp.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    decoration::{decoration::DecorationProvider, decoration_theme::Theme},
    input::{
        cursor_shape::CursorShape, evdev_codes::BTN_LEFT, event_sink::EventSink,
        input_manager::InputManager, seat::Seat,
    },
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        output_scheduler::MILLISECOND,
        renderer::{Color, Renderer},
    },
    scene::{node::NodeRef, scene::Scene},
    wm::{
        toplevel_event_handler::DragResult,
        types::{ResizeEdge, WindowStateType, center_pixel},
        window::Window,
        window_frame::FrameArea,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::{
    base::geometry::{Point, PointF, Rect, Size},
    ui::bitmap::Bitmap,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
const SZ: Size = Size {
    width: 800,
    height: 600,
};
struct F {
    main: MainLoop,
    scene: Scene,
    tree: SurfaceDispatcher,
    wm: Rc<WindowManager>,
    theme: Rc<Theme>,
    input: Rc<InputManager>,
}
impl F {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(SZ);
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let wm = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
        let theme = Rc::new(Theme::default());
        let provider = DecorationProvider::new(&theme, &wm, tree.clone());
        wm.set_frame_provider(Some(provider));
        let sink: Rc<dyn EventSink> = wm.clone();
        input.set_event_sink(Some(&sink));
        tree.mutate(|t| {
            wm.set_output_bounds(t, Rect::from(SZ));
            input.set_bounds(t, SZ);
        })
        .unwrap();
        Self {
            main,
            scene,
            tree,
            wm,
            theme,
            input,
        }
    }
    fn w(&self) -> Rc<Window> {
        self.tree
            .mutate(|t| {
                let id = t.create_surface();
                let w = self
                    .wm
                    .create_window(
                        t,
                        Some(id),
                        WindowInit {
                            origin: Point::new(100, 100),
                            requested_size: Size::new(400, 300),
                            decorated: true,
                            title: "Native title العربية".into(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, Rect::new(100, 100, 400, 336));
                self.wm.activation().activate(t, Some(&w));
                w
            })
            .unwrap()
    }
    fn button(&self, p: PointF, down: bool, time: i64) {
        self.tree
            .mutate(|t| {
                self.input.on_pointer_motion_logical(t, time, p);
                self.input.on_pointer_button(t, time, BTN_LEFT, down);
            })
            .unwrap();
    }
    fn tap(&self, p: PointF, time: i64) {
        self.button(p, true, time * MILLISECOND);
        self.button(p, false, (time + 1) * MILLISECOND);
    }
    fn center(w: &Window, i: usize) -> PointF {
        PointF::from(center_pixel(w.frame().unwrap().caption_button_bounds()[i]))
    }
    fn deco(w: &Window) -> NodeRef {
        w.visual_node()
            .unwrap()
            .with(|n| {
                n.children()
                    .into_iter()
                    .find(|c| c.with(|n| n.name() == "decoration").unwrap_or(false))
                    .unwrap()
            })
            .unwrap()
    }
}
#[test]
fn frame_geometry_buttons_corner_area_and_theme_layout() {
    let f = F::new();
    let w = f.w();
    let frame = w.frame().unwrap();
    assert_eq!(w.content_bounds().size(), Size::new(400, 300));
    assert_eq!(frame.title_bar_bounds(), Rect::new(100, 100, 400, 36));
    let p = frame.caption_button_bounds();
    assert_eq!(
        p,
        [
            Rect::new(107, 107, 22, 22),
            Rect::new(135, 107, 22, 22),
            Rect::new(163, 107, 22, 22)
        ]
    );
    assert_eq!(frame.area_at(F::center(&w, 0)), FrameArea::CaptionButton);
    assert_eq!(frame.area_at(PointF::new(300., 118.)), FrameArea::TitleBar);
    assert_eq!(frame.area_at(PointF::new(300., 250.)), FrameArea::None);
    assert_eq!(
        frame.cursor_shape_at(PointF::new(100., 100.)),
        CursorShape::NwseResize
    );
    assert_eq!(
        frame.cursor_shape_at(PointF::new(98., 250.)),
        CursorShape::EwResize
    );
    f.theme.set_colored_window_controls(true);
    let p = frame.caption_button_bounds();
    assert_eq!(p[1].x() - p[0].x(), 23);
    let node = F::deco(&w);
    assert_eq!(
        w.visual_node().unwrap().with(|n| n.children()[0].clone()),
        Some(node.clone())
    );
    assert_eq!(node.with(|n| n.geometry()), Some(Rect::new(0, 0, 400, 336)));
    f.tree.mutate(|t| w.set_fullscreen(t, true)).unwrap();
    assert!(frame.title_bar_bounds().is_empty());
    assert_eq!(node.with(|n| n.is_visible()), Some(false));
    f.tree.mutate(|t| w.set_fullscreen(t, false)).unwrap();
    assert_eq!(node.with(|n| n.is_visible()), Some(true));
}
#[test]
fn actual_pointer_caption_actions_drag_cancel_and_restore() {
    let f = F::new();
    let w = f.w();
    let closes = Rc::new(Cell::new(0));
    let n = closes.clone();
    w.set_close_callback(Some(Rc::new(move || n.set(n.get() + 1))));
    let close = F::center(&w, 0);
    f.tap(close, 10);
    assert_eq!(closes.get(), 1);
    f.button(close, true, 20 * MILLISECOND);
    f.button(PointF::new(300., 250.), false, 21 * MILLISECOND);
    assert_eq!(closes.get(), 1);
    f.tap(F::center(&w, 2), 100);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    f.tap(F::center(&w, 2), 200);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.tap(F::center(&w, 1), 300);
    assert_eq!(w.state_type(), WindowStateType::Minimized);
    f.tree
        .mutate(|t| {
            w.restore(t);
            f.wm.activation().activate(t, Some(&w));
        })
        .unwrap();
    let p = PointF::new(300., 118.);
    f.tap(p, 1000);
    f.tap(p, 1150);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    f.tree.mutate(|t| w.restore(t)).unwrap();
    f.button(p, true, 2000 * MILLISECOND);
    assert!(f.wm.event_handler().is_dragging());
    f.button(p, false, 2001 * MILLISECOND);
    assert!(!f.wm.event_handler().is_dragging());
}
#[test]
fn all_edges_through_wm_and_touch_button_ownership() {
    let f = F::new();
    let w = f.w();
    let b = w.bounds();
    let cases = [
        (b.x() + 200, b.y(), ResizeEdge::Top),
        (b.x() + 200, b.bottom() - 1, ResizeEdge::Bottom),
        (b.x(), b.y() + 150, ResizeEdge::Left),
        (b.right() - 1, b.y() + 150, ResizeEdge::Right),
        (b.x(), b.y(), ResizeEdge::TopLeft),
        (b.right() - 1, b.y(), ResizeEdge::TopRight),
        (b.x(), b.bottom() - 1, ResizeEdge::BottomLeft),
        (b.right() - 1, b.bottom() - 1, ResizeEdge::BottomRight),
    ];
    for (x, y, edge) in cases {
        let p = PointF::new(x as f64, y as f64);
        f.button(p, true, 100 * MILLISECOND);
        assert_eq!(f.wm.event_handler().dragged_edge(), edge);
        f.tree
            .mutate(|t| f.wm.event_handler().complete_drag(t, DragResult::Revert))
            .unwrap();
        f.button(p, false, 101 * MILLISECOND);
    }
    let c = Rc::new(Cell::new(0));
    let n = c.clone();
    w.set_close_callback(Some(Rc::new(move || n.set(n.get() + 1))));
    let p = F::center(&w, 0);
    f.tree
        .mutate(|t| {
            assert!(f.wm.on_touch_down(t, 1, 1, p));
            f.wm.on_touch_down(t, 2, 2, p);
            f.wm.on_touch_up(t, 3, 2);
            assert_eq!(c.get(), 0);
            f.wm.on_touch_up(t, 4, 1);
            assert_eq!(c.get(), 1);
        })
        .unwrap();
    f.tree
        .mutate(|t| {
            f.wm.on_touch_down(t, 10, 3, p);
            f.wm.on_touch_cancel(t, 11);
            f.wm.on_touch_up(t, 12, 3);
        })
        .unwrap();
    assert_eq!(c.get(), 1);
}
fn render(f: &F, r: &mut EglRenderer) -> Bitmap<'static> {
    r.render_to_image(SZ, |r: &mut EglRenderer| {
        r.clear(Color {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 1.,
        });
        f.scene.render(r);
    })
}
#[test]
fn real_mesa_frame_paints_title_buttons_but_not_client_and_refreshes() {
    let f = F::new();
    let w = f.w();
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, SZ).unwrap(),
    ));
    let mut r = EglRenderer::new(ctx);
    r.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(SZ),
        native_target_size: SZ,
        ..Default::default()
    });
    assert!(r.begin_frame(target));
    // Source test harness has settled window entrance before asserting pixels.
    w.node().unwrap().with(|n| n.release_render_resources());
    let image = render(&f, &mut r);
    assert_eq!(image.size(), SZ);
    assert_eq!(image.pixel(470, 118), 0xffffffff);
    let background = image.pixel(650, 400);
    assert_eq!(image.pixel(300, 250), background);
    let caption = Rect::new(210, 105, 260, 25);
    assert!(
        (caption.y()..caption.bottom())
            .any(|y| (caption.x()..caption.right()).any(|x| image.pixel(x, y) != 0xffffffff))
    );
    let buttons = w.frame().unwrap().caption_button_bounds();
    for b in buttons {
        assert!(
            (b.y()..b.bottom())
                .any(|y| (b.x()..b.right()).any(|x| image.pixel(x, y) != 0xffffffff))
        );
    }
    F::deco(&w).with(|n| n.release_render_resources());
    let again = render(&f, &mut r);
    assert_eq!(image.bits(), again.bits());
    f.theme.set_dark_mode(true);
    let dark = render(&f, &mut r);
    assert_ne!(dark.pixel(470, 118), image.pixel(470, 118));
    assert_eq!(dark.pixel(300, 250), background);
    f.tree.mutate(|t| w.set_fullscreen(t, true)).unwrap();
    assert_eq!(F::deco(&w).with(|n| n.is_visible()), Some(false));
    // An in-flight fullscreen transition may still present its old cached frame.
    w.node().unwrap().with(|n| n.release_render_resources());
    let full = render(&f, &mut r);
    assert_eq!(full.pixel(470, 118), full.pixel(650, 400));
    drop(f.main);
}

#[test]
fn close_callback_can_remove_its_own_frame_and_destroy_hovered_window() {
    let f = F::new();
    let w = f.w();
    let point = F::center(&w, 0);
    let weak = Rc::downgrade(&w);
    let tree = f.tree.clone();
    w.set_close_callback(Some(Rc::new(move || {
        // Source callback is inside the WM tree mutation; dropping the frame
        // must be safe. For a controlled callback, use the real dispatcher
        // deferred mutation API rather than trying to borrow the tree twice.
        let weak = weak.clone();
        tree.mutate_when_idle(move |t| {
            if let Some(w) = weak.upgrade() {
                w.set_decorated(t, false)
            }
        });
    })));
    f.tap(point, 100);
    for _ in 0..3 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert!(w.frame().is_none());
    f.tree.mutate(|t| w.set_decorated(t, true)).unwrap();
    let point = F::center(&w, 0);
    f.tree
        .mutate(|t| {
            f.input
                .on_pointer_motion_logical(t, 101 * MILLISECOND, point)
        })
        .unwrap();
    let n = F::deco(&w);
    f.tree.mutate(|t| f.wm.destroy_window(t, &w)).unwrap();
    assert!(!n.is_alive());
    f.button(point, true, 102 * MILLISECOND);
    f.button(point, false, 103 * MILLISECOND);
}
