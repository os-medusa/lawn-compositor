// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Cutefish overview_node_test.cpp and overview_pixel_test.cpp.
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, RenderState, Renderer},
        texture::{PixelFormat, Texture, TextureMetadata},
    },
    scene::{
        node::{Content, NodeRef, NodeView},
        node_behavior::ColorNode,
        overview_node::{Chrome, Item, OverviewNode, OverviewWindowFrame},
        scene::Scene,
        window_animation::WindowAnimation,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF, Size},
        transform::AffineTransform,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn blue() -> Color {
    Color {
        r: 0.,
        g: 0.,
        b: 1.,
        a: 1.,
    }
}
fn red() -> Color {
    Color {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    }
}
struct CountedFrame(Size, TextureMetadata, Rc<Cell<i32>>);
impl Drop for CountedFrame {
    fn drop(&mut self) {
        self.2.set(self.2.get() - 1);
    }
}
impl Texture for CountedFrame {
    fn metadata(&self) -> &TextureMetadata {
        &self.1
    }
    fn size(&self) -> Size {
        self.0
    }
}
struct Frame(Size, TextureMetadata);
impl Texture for Frame {
    fn metadata(&self) -> &TextureMetadata {
        &self.1
    }
    fn size(&self) -> Size {
        self.0
    }
}
#[derive(Default)]
struct Recorder {
    state: RenderState,
    fills: Vec<(Rect, Color)>,
    targets: Vec<RectF>,
    trilinear: i32,
    outlines: i32,
    rings: Vec<(RectF, f32)>,
    preview_count: Option<Rc<Cell<i32>>>,
}
impl Renderer for Recorder {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        Size::new(1000, 800)
    }
    fn clear(&mut self, _: Color) {}
    fn fill_rect(&mut self, v: Rect, c: Color) {
        self.fills.push((v, c));
    }
    fn draw_texture(&mut self, _: &dyn Texture, v: Rect, _: f32) {
        self.targets.push(v.into());
    }
    fn draw_texture_f(&mut self, _: &dyn Texture, v: RectF, _: f32) {
        self.targets.push(v);
    }
    fn draw_texture_mapped(&mut self, t: &dyn Texture, v: Rect, a: f32, _: &AffineTransform) {
        self.draw_texture(t, v, a);
    }
    fn enable_trilinear_filtering(&mut self, _: &dyn Texture) {
        self.trilinear += 1;
    }
    fn render_to_texture(
        &mut self,
        out: &mut Option<Box<dyn Texture>>,
        v: Rect,
        _: Rect,
        p: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        p(self);
        if let Some(live) = self
            .preview_count
            .as_ref()
            .filter(|_| v.size() == Size::new(100, 60))
        {
            if out.as_ref().is_none_or(|t| t.size() != v.size()) {
                live.set(live.get() + 1);
                *out = Some(Box::new(CountedFrame(
                    v.size(),
                    Default::default(),
                    live.clone(),
                )));
            }
        } else {
            *out = Some(Box::new(Frame(v.size(), Default::default())));
        }
        true
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        _: &[u8],
        _: i32,
        _: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        Some(Box::new(Frame(size, Default::default())))
    }
    fn draw_rounded_outline(
        &mut self,
        shape: lawn_compositor::render::rounded_shape::RoundedShape,
        color: Color,
        _: f64,
    ) {
        self.outlines += 1;
        self.rings.push((shape.bounds, color.a));
    }
}
struct Fixture {
    scene: Scene,
    n: NodeRef,
    s: Rc<OverviewNode>,
    win: NodeRef,
    desktop: NodeRef,
    now: Rc<Cell<i64>>,
    done: Rc<RefCell<Vec<f64>>>,
    v: Rect,
    window: Rect,
    place: RectF,
}
impl Fixture {
    fn new(v: Rect, window: Rect, place: RectF) -> Self {
        let scene = Scene::default();
        scene.set_size(v.size());
        let now = Rc::new(Cell::new(1000));
        let b = ColorNode::create(blue(), "desktop");
        b.set_geometry(v);
        let desktop = scene.root().add_child(b).unwrap();
        let c = now.clone();
        let win = WindowAnimation::create(Some(Box::new(move || c.get() as f64)));
        win.set_geometry(window);
        let body = ColorNode::create(red(), "body");
        body.set_geometry(Rect::from(window.size()));
        win.add_child(body).unwrap();
        WindowAnimation::finish(&win);
        let win = scene.root().add_child(win).unwrap();
        let c = now.clone();
        let n = OverviewNode::create(Some(Box::new(move || c.get())));
        n.set_geometry(v);
        let n = scene.root().add_child(n).unwrap();
        let s = n.with(|n| n.behavior::<OverviewNode>().unwrap()).unwrap();
        let done = Rc::new(RefCell::new(Vec::new()));
        let cb = done.clone();
        s.set_finished_callback(Some(Rc::new(move |p| cb.borrow_mut().push(p))));
        let f = Self {
            scene,
            n,
            s,
            win,
            desktop,
            now,
            done,
            v,
            window,
            place,
        };
        f.node(|s, n| {
            s.set_backdrop(n, vec![f.desktop.clone()]);
            s.set_items(n, vec![f.item(place)], false);
        });
        f
    }
    fn standard() -> Self {
        Self::new(
            Rect::new(0, 0, 1000, 800),
            Rect::new(100, 100, 400, 300),
            RectF::new(600., 400., 200., 150.),
        )
    }
    fn item(&self, to: RectF) -> Item {
        Item {
            windows: vec![self.win.clone()],
            to,
            title: "Window".into(),
        }
    }
    fn node<R>(&self, f: impl FnOnce(&OverviewNode, &NodeView) -> R) -> R {
        self.n.with(|n| f(&self.s, n)).unwrap()
    }
    fn paint(&self, r: &mut dyn Renderer) {
        r.set_output_context(OutputRenderContext {
            output_id: "out".into(),
            logical_viewport: self.v,
            native_target_size: self.v.size(),
            scale: 1.,
            ..Default::default()
        });
        r.state_mut().frame_time = self.now.get() as f64;
        self.scene.root().render(r);
    }
    fn tick(&self, ms: i64) {
        self.now.set(self.now.get() + ms);
    }
    fn time(&self) -> f64 {
        self.now.get() as f64
    }
}
#[test]
fn at_zero_overview_covers_nothing() {
    let f = Fixture::standard();
    let mut r = Recorder::default();
    assert!(!f.s.is_active());
    assert_eq!(f.n.with(NodeView::content), Some(Content::None));
    assert!(!f.n.with(|n| n.occludes_output(&r)).unwrap());
    f.paint(&mut r);
    assert_eq!(r.fills.len(), 2);
}
#[test]
fn shortcut_starts_without_delay_and_lands_on_time() {
    let f = Fixture::standard();
    let mut r = Recorder::default();
    f.node(|s, n| s.animate_to(n, 1.));
    assert!(f.s.is_active());
    let mut last = 0.;
    while f.now.get() - 1000 < 250 {
        f.tick(4);
        f.paint(&mut r);
        let p = f.s.progress(f.time());
        assert!(p >= last && p <= 1.);
        last = p;
        match f.now.get() {
            1004 => assert!(p < 0.01),
            1032 => assert!(p > 0.1),
            _ => (),
        }
    }
    assert_eq!(last, 1.);
    f.paint(&mut r);
    assert_eq!(*f.done.borrow(), [1.]);
    assert!(f.s.is_settled());
    f.node(|s, n| s.animate_to(n, 0.));
    f.tick(1500);
    f.paint(&mut r);
    assert_eq!(*f.done.borrow(), [1., 0.]);
    assert!(!f.s.is_active());
}
#[test]
fn window_interpolates_between_live_and_layout_bounds() {
    let f = Fixture::standard();
    assert_eq!(f.s.presented_rect(0, 0., f.time()), RectF::from(f.window));
    assert_eq!(f.s.presented_rect(0, 1., f.time()), f.place);
    assert_eq!(
        f.s.presented_rect(0, 0.5, f.time()),
        RectF::new(350., 250., 300., 225.)
    );
}
#[test]
fn layout_retargets_from_presented_or_dragged_position() {
    let f = Fixture::standard();
    let moved = RectF::new(200., 150., 300., 225.);
    f.node(|s, n| {
        s.jump_to(n, 1.);
        s.set_items(n, vec![f.item(moved)], true);
    });
    assert_eq!(f.s.presented_rect(0, 1., f.time()), f.place);
    f.tick(100);
    let middle = f.s.presented_rect(0, 1., f.time());
    assert!(middle != f.place && middle != moved);
    f.tick(1500);
    assert_eq!(f.s.presented_rect(0, 1., f.time()), moved);
    let drag = RectF::new(700., 50., 300., 225.);
    f.node(|s, n| {
        s.set_dragged(n, 0, drag);
        s.set_items(n, vec![f.item(moved)], true);
    });
    assert_eq!(f.s.presented_rect(0, 1., f.time()), drag);
    f.tick(1500);
    assert_eq!(f.s.presented_rect(0, 1., f.time()), moved);
}
#[test]
fn fingers_resampled_and_clamped() {
    let f = Fixture::standard();
    f.node(|s, n| s.start_tracking(n));
    for _ in 0..5 {
        f.tick(10);
        f.node(|s, n| s.update_tracking(n, 0.1, f.time()));
    }
    assert!((f.s.progress(f.time() + 5.) - 0.5).abs() < 1e-9);
    for _ in 0..20 {
        f.tick(10);
        f.node(|s, n| s.update_tracking(n, 0.1, f.time()));
        assert!(f.s.progress(f.time()) <= 1.);
    }
    assert_eq!(f.s.progress(f.time() + 100.), 1.);
}
#[test]
fn hidden_content_is_not_a_cover_but_still_advances() {
    let f = Fixture::standard();
    let mut r = Recorder::default();
    f.node(|s, n| {
        s.animate_to(n, 1.);
        s.set_content_hidden(n, true);
    });
    assert!(!f.s.covers());
    f.tick(300);
    f.paint(&mut r);
    assert_eq!(*f.done.borrow(), [1.]);
    assert!(f.s.is_settled());
}
#[test]
fn title_appears_only_after_transition_and_is_cached() {
    let f = Fixture::standard();
    let mut r = Recorder::default();
    let count = Rc::new(Cell::new(0));
    let c = count.clone();
    f.s.set_text_painter(Some(Rc::new(move |_, _, _, _, _| {
        c.set(c.get() + 1);
        let mut im = Bitmap::new(60, 16, Format::Rgba8888Premultiplied);
        im.fill(0xffffffff);
        im
    })));
    f.node(|s, n| {
        s.set_chrome(
            n,
            Chrome {
                hovered: 0,
                selected: -1,
            },
        );
        s.animate_to(n, 1.);
    });
    f.tick(16);
    f.paint(&mut r);
    assert_eq!(count.get(), 0);
    f.tick(1500);
    f.paint(&mut r);
    f.tick(1000);
    f.paint(&mut r);
    f.paint(&mut r);
    assert_eq!(count.get(), 1);
    assert!(r.targets.iter().any(|v| v.width() == 60.
        && v.height() == 16.
        && f.place.contains_rect(*v)
        && (v.center().x - f.place.center().x).abs() <= 1.));
    assert!(r.outlines > 0);
}
#[test]
fn external_frame_hooks_get_original_bounds_radius_and_uniform() {
    let f = Fixture::standard();
    let mut r = Recorder::default();
    let frames = Rc::new(RefCell::new(Vec::new()));
    let out = frames.clone();
    let outline = Rc::new(RefCell::new(Vec::new()));
    let o = outline.clone();
    f.s.set_window_frame(OverviewWindowFrame {
        radius: 14.,
        shadow: Some(Rc::new(move |_, _, b, p, _, _| {
            out.borrow_mut().push((b.bounds, b.radius, p));
        })),
        outline: Some(Rc::new(move |_, b, p| {
            o.borrow_mut().push((b.bounds, p));
        })),
    });
    f.node(|s, n| s.jump_to(n, 1.));
    f.paint(&mut r);
    assert_eq!(*frames.borrow(), [(f.place, 7., 1.)]);
    assert_eq!(*outline.borrow(), [(f.place, 1.)]);
    frames.borrow_mut().clear();
    f.node(|s, n| s.jump_to(n, 0.5));
    f.paint(&mut r);
    assert_eq!(frames.borrow()[0].1, 14. * 0.75 / 2.);
    assert_eq!(frames.borrow()[0].2, 0.5);
}
#[test]
fn pbuffer_window_moves_over_dimmed_desktop_without_device_edge_leakage() {
    use glow::HasContext;
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    };
    let v = Rect::new(0, 0, 32, 16);
    let size = Size::new(64, 32);
    let f = Fixture::new(v, Rect::new(0, 0, 16, 16), RectF::new(16., 4., 8., 8.));
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let mut r = EglRenderer::new(ctx.clone());
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, size).unwrap(),
    ));
    r.set_output_context(OutputRenderContext {
        output_id: "out".into(),
        logical_viewport: v,
        native_target_size: size,
        scale: 2.,
        ..Default::default()
    });
    assert!(r.begin_frame(target));
    let paint = |r: &mut EglRenderer| {
        r.state_mut().frame_time = f.time();
        r.clear(Color {
            r: 1.,
            g: 0.,
            b: 1.,
            a: 1.,
        });
        f.scene.root().render(r);
    };
    let pixel = |x: i32, y: i32| {
        let gl = ctx.gl().unwrap();
        let mut data = [0; 4];
        #[allow(unsafe_code)]
        unsafe {
            // Current EGL pbuffer, RGBA8. Destination holds precisely one physical pixel.
            gl.read_pixels(
                x,
                31 - y,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut data)),
            );
        }
        data
    };
    paint(&mut r);
    assert_eq!(pixel(16, 16), [255, 0, 0, 255]);
    assert_eq!(pixel(56, 16), [0, 0, 255, 255]);
    f.node(|s, n| s.jump_to(n, 1.));
    paint(&mut r);
    for (x, y) in [(40, 16), (32, 8), (47, 23)] {
        assert_eq!(pixel(x, y), [255, 0, 0, 255]);
    }
    let dim = pixel(8, 8);
    assert_eq!((dim[0], dim[1], dim[3]), (0, 0, 255));
    assert!((dim[2] as i32 - 166).abs() <= 2);
    for (x, y) in [(31, 8), (48, 8), (40, 7), (40, 24)] {
        assert_eq!(pixel(x, y), dim);
    }
    r.cancel_frame();
}
use lawn_compositor::scene::overview_node::desk_bar::{Bar, Desk, OverviewDeskBarNode as DeskBar};
fn bd(id: u32, x: f64) -> Desk {
    Desk {
        id,
        bounds: RectF::new(x, 20., 100., 60.),
        ..Default::default()
    }
}
fn bar(ds: Vec<Desk>, new_x: f64) -> Bar {
    Bar {
        output: Rect::new(0, 0, 1000, 800),
        bounds: RectF::new(0., 0., 1000., 100.),
        desks: ds,
        new_desk: RectF::new(new_x, 20., 50., 60.),
        ..Default::default()
    }
}
impl Fixture {
    fn bar(&self) -> NodeRef {
        self.node(|s, n| s.jump_to(n, 1.));
        self.scene
            .root()
            .add_child(DeskBar::create(self.n.clone()))
            .unwrap()
    }
    fn ring(&self, r: &mut Recorder) -> Vec<(RectF, f32)> {
        r.rings.clear();
        self.paint(r);
        r.rings.clone()
    }
}
fn set_bars(n: &NodeRef, b: Bar) {
    n.with(|n| n.behavior::<DeskBar>().unwrap().set_bars(n, vec![b]));
}
#[test]
fn bar_appears_at_rest_and_reserved_new_desk_slot() {
    let f = Fixture::standard();
    let n = f.bar();
    set_bars(&n, bar(vec![bd(1, 340.), bd(2, 450.)], 560.));
    let mut r = Recorder::default();
    assert_eq!(
        f.ring(&mut r),
        [
            (RectF::new(340., 20., 100., 60.), 0.22),
            (RectF::new(450., 20., 100., 60.), 0.22)
        ]
    );
}
#[test]
fn active_desk_outline_and_pressed_preview() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut a = bd(1, 340.);
    a.active = true;
    let mut p = bd(2, 450.);
    p.pressed = true;
    set_bars(&n, bar(vec![a, p], 560.));
    let mut r = Recorder::default();
    assert_eq!(
        f.ring(&mut r),
        [
            (RectF::new(337., 17., 106., 66.), 0.85),
            (RectF::new(450., 20., 100., 60.), 0.22)
        ]
    );
    assert_eq!(
        r.fills
            .iter()
            .filter(|(v, c)| *v == Rect::new(450, 20, 100, 60) && c.r == 0. && c.a > 0. && c.a < 1.)
            .count(),
        1
    );
}
#[test]
fn dragged_desk_on_top_and_neighbors_shift() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut r = Recorder::default();
    set_bars(&n, bar(vec![bd(1, 340.), bd(2, 450.)], 560.));
    f.ring(&mut r);
    let mut d = bd(1, 420.);
    d.dragged = true;
    set_bars(&n, bar(vec![bd(2, 340.), d], 560.));
    f.tick(75);
    let rings = f.ring(&mut r);
    assert_eq!(rings.len(), 2);
    assert!(rings[0].0.x() > 340. && rings[0].0.x() < 450.);
    assert_eq!(rings[1].0, RectF::new(420., 20., 100., 60.));
    set_bars(&n, bar(vec![bd(2, 340.), bd(1, 450.)], 560.));
    f.tick(75);
    let rings = f.ring(&mut r);
    assert!(rings[1].0.x() > 420. && rings[1].0.x() < 450.);
    f.tick(150);
    assert_eq!(f.ring(&mut r)[1].0, RectF::new(450., 20., 100., 60.));
}
#[test]
fn adding_desk_scales_and_fades_after_original_delays() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut r = Recorder::default();
    set_bars(&n, bar(vec![bd(1, 400.)], 510.));
    f.ring(&mut r);
    set_bars(&n, bar(vec![bd(1, 340.), bd(2, 450.)], 560.));
    let start = f.ring(&mut r);
    assert_eq!(start, [(RectF::new(400., 20., 100., 60.), 0.22)]);
    f.tick(125);
    let mid = f.ring(&mut r);
    assert_eq!(mid.len(), 2);
    assert!(mid[1].0.width() > 10. && mid[1].0.width() < 100.);
    assert!((mid[1].1 - 0.22 * 0.25).abs() < 0.001);
    f.tick(200);
    let end = f.ring(&mut r);
    assert_eq!(end[1], (RectF::new(450., 20., 100., 60.), 0.22));
}
#[test]
fn removal_fades_old_desk_below_rest() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut r = Recorder::default();
    set_bars(&n, bar(vec![bd(1, 340.), bd(2, 450.)], 560.));
    f.ring(&mut r);
    set_bars(&n, bar(vec![bd(2, 400.)], 510.));
    let start = f.ring(&mut r);
    assert_eq!(start[0], (RectF::new(340., 20., 100., 60.), 0.22));
    f.tick(100);
    let mid = f.ring(&mut r);
    assert_eq!(mid.len(), 2);
    assert!(mid[0].1 > 0. && mid[0].1 < 0.22);
    f.tick(110);
    assert_eq!(f.ring(&mut r), [(RectF::new(400., 20., 100., 60.), 0.22)]);
}
#[test]
fn close_diameter_and_overhang_and_cache_are_device_sized() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut d = bd(1, 340.);
    d.close_shown = true;
    d.close_hovered = true;
    set_bars(&n, bar(vec![d, bd(2, 450.)], 560.));
    let mut r = Recorder::default();
    f.paint(&mut r);
    assert_eq!(
        DeskBar::close_button_rect(RectF::new(340., 20., 100., 60.)),
        RectF::new(329., 15., 20., 20.)
    );
    assert!(r.targets.contains(&RectF::new(322., 8., 34., 34.)));
}

#[test]
fn source_preview_lifetime_follows_desk_and_output_identity() {
    let f = Fixture::standard();
    let n = f.bar();
    let mut r = Recorder::default();
    let live = Rc::new(Cell::new(0));
    r.preview_count = Some(live.clone());
    set_bars(&n, bar(vec![bd(1, 340.), bd(2, 450.)], 560.));
    f.paint(&mut r);
    assert_eq!(live.get(), 1, "one thumbnail per render");
    f.tick(16);
    f.paint(&mut r);
    assert_eq!(live.get(), 2);
    n.with(|v| v.behavior::<DeskBar>().unwrap().set_bars(v, Vec::new()));
    assert_eq!(live.get(), 2);
    set_bars(&n, bar(vec![bd(1, 400.)], 510.));
    assert_eq!(live.get(), 1);
    let mut moved = bar(vec![bd(1, 400.)], 510.);
    moved.output = Rect::new(0, 0, 1200, 800);
    set_bars(&n, moved);
    assert_eq!(live.get(), 0);
}

#[cfg(feature = "vulkan")]
#[test]
fn actual_vulkan_overview_live_window_and_nested_desk_preview() {
    use lawn_compositor::{
        backend::drm::scene_output_host::NativeFrameRenderer,
        render::{
            presentation::{PresentationResult, PresentationSubmission},
            vulkan_device::VulkanDevice,
            vulkan_image::VulkanTarget,
            vulkan_renderer::VulkanRenderer,
        },
        scene::{
            overview_node::desk_bar::DeskContent,
            surface_node::{SurfaceNode, SurfaceTexture},
        },
    };
    let size = Size::new(320, 240);
    let viewport = Rect::from(size);
    let f = Fixture::new(
        viewport,
        Rect::new(50, 50, 160, 120),
        RectF::new(190., 100., 80., 60.),
    );
    let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
    let target = VulkanTarget::new(&device, size).unwrap();
    let mut renderer = VulkanRenderer::new(device).unwrap();
    let context = OutputRenderContext {
        output_id: "out".into(),
        logical_viewport: viewport,
        native_target_size: size,
        native_content_rect: viewport,
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    // Actual uploaded synthetic client, mapped by the real WindowAnimation
    // behavior both in Overview and inside the DeskBar nested preview.
    let pixels = [255, 0, 0, 255].repeat((f.window.width() * f.window.height()) as usize);
    let texture: Rc<dyn Texture> = Rc::from(
        renderer
            .create_owned_texture(
                f.window.size(),
                &pixels,
                f.window.width() * 4,
                PixelFormat::Rgba8888,
            )
            .unwrap(),
    );
    f.win.with(|w| {
        let client = SurfaceNode::create("real overview synthetic client");
        client.set_geometry(Rect::from(f.window.size()));
        SurfaceNode::set_texture(&client, Some(SurfaceTexture::Texture(texture)));
        w.add_child(client).unwrap();
    });
    let desk_bar = f
        .scene
        .root()
        .add_child(DeskBar::create(f.n.clone()))
        .unwrap();
    desk_bar.with(|n| {
        let s = n.behavior::<DeskBar>().unwrap();
        s.set_content(
            n,
            vec![f.desktop.clone()],
            vec![DeskContent {
                id: 1,
                windows: vec![f.win.clone()],
            }],
        );
        s.set_bars(
            n,
            vec![Bar {
                output: viewport,
                bounds: RectF::new(0., 0., 320., 90.),
                desks: vec![Desk {
                    id: 1,
                    active: true,
                    bounds: RectF::new(20., 12., 96., 72.),
                    ..Default::default()
                }],
                new_desk: RectF::new(126., 12., 40., 72.),
                ..Default::default()
            }],
        );
    });
    let paint = |renderer: &mut VulkanRenderer| {
        renderer.set_output_context(context.clone());
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(blue());
        renderer.state_mut().frame_time = f.time();
        renderer.state_mut().frame_period = 16.;
        renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
        f.scene.root().render(renderer);
        assert!(
            !renderer.frame_failed(),
            "actual Overview scene failed: {:?}",
            renderer.fatal_error()
        );
        let output = renderer
            .finish_frame_readback()
            .expect("actual Vulkan Overview scene submission");
        renderer
            .state_mut()
            .presentation_submission
            .take()
            .unwrap()
            .complete(PresentationResult {
                presented: true,
                nanoseconds: 1,
                ..Default::default()
            });
        output
    };
    let normal = paint(&mut renderer);
    assert_eq!(normal.pixel(130, 110), 0xffff0000);
    assert_eq!(normal.pixel(300, 220), 0xff0000ff);
    f.node(|s, n| s.animate_to(n, 1.));
    let mut last = paint(&mut renderer);
    for _ in 0..30 {
        if f.s.is_settled() {
            break;
        }
        f.tick(16);
        last = paint(&mut renderer);
    }
    assert!(f.s.is_settled() && f.s.is_active());
    // Main window is reduced by 1/2, desk thumbnail by .3; both source
    // WindowAnimation paths exercise trilinear at less than .75. Desk
    // preview really contains the mapped red client, not an empty card.
    assert_eq!(last.pixel(230, 130), 0xffff0000);
    let preview = last.pixel(59, 45);
    assert_eq!(preview >> 24, 255);
    assert!(
        (preview >> 16 & 255) > 200 && (preview >> 8 & 255) < 60 && (preview & 255) < 60,
        "actual nested desk preview missing mapped red client: {preview:08x}"
    );
    let dim = last.pixel(300, 220);
    assert!(
        (dim & 255) > 0 && (dim & 255) < 255,
        "actual dimmed desktop"
    );
    f.tick(16);
    let reused = paint(&mut renderer);
    assert_eq!(reused.pixel(230, 130), 0xffff0000);
    assert_eq!(reused.pixel(59, 45), preview);
    f.node(|s, n| s.animate_to(n, 0.));
    for _ in 0..30 {
        f.tick(16);
        last = paint(&mut renderer);
        if !f.s.is_active() {
            break;
        }
    }
    assert!(!f.s.is_active());
    assert_eq!(last.pixel(130, 110), 0xffff0000);
    assert!(!renderer.device().is_poisoned());
}
