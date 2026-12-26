// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        presentation::{PresentationContent, PresentationSubmission},
        renderer::{Color, RenderState, Renderer},
        rounded_shape::RoundedShape,
        texture::{PixelFormat, Texture, TextureMetadata},
    },
    scene::{
        node::{Node, NodeRef, NodeView},
        node_behavior::ColorNode,
        scene::Scene,
        surface_node::{Blur, SurfaceNode, SurfaceTexture},
        window_animation::{
            AnimationStyle as Style, AnimationType as Type, WindowAnimation as Animation,
        },
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{cell::Cell, rc::Rc};
fn bounds() -> Rect {
    Rect::new(100, 100, 400, 300)
}
fn slot() -> Rect {
    Rect::new(500, 900, 48, 36)
}
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
fn near(a: f64, b: f64, tolerance: f64) {
    assert!((a - b).abs() <= tolerance, "{a} != {b}");
}
fn rect_near(a: RectF, b: RectF) {
    for (a, b) in [
        (a.x(), b.x()),
        (a.y(), b.y()),
        (a.width(), b.width()),
        (a.height(), b.height()),
    ] {
        near(a, b, 1e-6);
    }
}
#[derive(Default)]
struct SnapshotTexture {
    size: Size,
    metadata: TextureMetadata,
    id: usize,
}
impl Texture for SnapshotTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
}
#[derive(Clone, Debug)]
struct Draw {
    target: RectF,
    alpha: f32,
    id: usize,
}
#[derive(Default)]
struct SnapshotRenderer {
    state: RenderState,
    captures: usize,
    draws: Vec<Draw>,
    repaints: Vec<Rect>,
    image_draws: Vec<RectF>,
    mipmaps: Vec<i32>,
    trilinear: usize,
    enabled: bool,
    clips: Vec<RoundedShape>,
    fills: usize,
    blurs: usize,
    repainted: Option<Rect>,
}
impl SnapshotRenderer {
    fn new() -> Self {
        Self {
            enabled: true,
            ..Default::default()
        }
    }
    fn last(&self) -> &Draw {
        self.draws.last().unwrap()
    }
}
impl Renderer for SnapshotRenderer {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        Size::new(1920, 1080)
    }
    fn clear(&mut self, _: Color) {}
    fn fill_rect(&mut self, _: Rect, _: Color) {
        self.fills += 1;
    }
    fn repaints(&self, logical: Rect) -> bool {
        self.repainted.is_none_or(|r| r.intersects(logical))
    }
    fn draw_background_blur(
        &mut self,
        _: Rect,
        _: i32,
        _: Rect,
        _: &lawn_compositor::render::glass::GlassParams,
        _: &lawn_toolkit::ui::path::Path,
        _: u64,
    ) {
        self.blurs += 1;
    }
    fn draw_texture(&mut self, t: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(t, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, t: &dyn Texture, target: RectF, alpha: f32) {
        self.draws.push(Draw {
            target,
            alpha,
            id: t.downcast_ref::<SnapshotTexture>().map_or(0, |t| t.id),
        });
    }
    fn draw_texture_mapped(
        &mut self,
        t: &dyn Texture,
        target: Rect,
        alpha: f32,
        _: &AffineTransform,
    ) {
        self.draw_texture(t, target, alpha);
    }
    fn render_to_texture(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        if !self.enabled {
            return false;
        }
        self.captures += 1;
        self.repaints.push(repaint);
        let submission = self.state.presentation_submission.take();
        paint(self);
        self.state.presentation_submission = submission;
        *texture = Some(Box::new(SnapshotTexture {
            size: bounds.size(),
            id: self.captures,
            ..Default::default()
        }));
        true
    }
    fn render_to_image(
        &mut self,
        size: Size,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Bitmap<'static> {
        let first = self.draws.len();
        paint(self);
        self.image_draws
            .extend(self.draws.drain(first..).map(|d| d.target));
        let mut bitmap = Bitmap::new(size.width, size.height, Format::Argb32Premultiplied);
        for y in 0..size.height {
            for x in 0..size.width {
                bitmap.set_pixel(x, y, 0x80402010);
            }
        }
        bitmap
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        _: &[u8],
        _: i32,
        _: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        Some(Box::new(SnapshotTexture {
            size,
            id: 9999,
            ..Default::default()
        }))
    }
    fn enable_trilinear_filtering(&mut self, _: &dyn Texture) {
        self.trilinear += 1;
    }
    fn limit_mipmap_level(&mut self, _: &dyn Texture, level: i32) {
        self.mipmaps.push(level);
    }
    fn push_rounded_clip(&mut self, shape: RoundedShape) {
        self.clips.push(shape);
    }
    fn pop_rounded_clip(&mut self) {}
}
struct Fixture {
    scene: Scene,
    renderer: SnapshotRenderer,
    window: NodeRef,
    now: Rc<Cell<f64>>,
}
impl Fixture {
    fn new(bounds: Rect) -> Self {
        let mut scene = Scene::default();
        scene.set_size(Size::new(1920, 1080));
        scene.set_background(BLACK);
        let now = Rc::new(Cell::new(0.));
        let clock = now.clone();
        let node = Animation::create(Some(Box::new(move || clock.get())));
        node.set_geometry(bounds);
        let window = scene.root().add_child(node).unwrap();
        Self {
            scene,
            renderer: SnapshotRenderer::new(),
            window,
            now,
        }
    }
    fn with(&self, f: impl FnOnce(&NodeView)) {
        self.window.with(f).unwrap();
    }
    fn animation(&self) -> Rc<Animation> {
        self.window
            .with(|n| n.behavior::<Animation>().unwrap())
            .unwrap()
    }
    fn paint(&mut self) {
        self.renderer.draws.clear();
        self.scene.render(&mut self.renderer);
    }
    fn finish(&self) {
        self.with(Animation::finish);
    }
    fn start(&self, ty: Type, from: Rect, to: Rect) {
        self.with(|n| Animation::start(n, ty, from, to, true));
    }
    fn add_surface(&self) -> NodeRef {
        self.window
            .with(|n| {
                let surface = SurfaceNode::create("client");
                surface.set_geometry(Rect::from(n.geometry().size()));
                SurfaceNode::set_opaque(&surface, true);
                let texture: Rc<dyn Texture> = Rc::new(SnapshotTexture {
                    size: n.geometry().size(),
                    id: 10000,
                    ..Default::default()
                });
                SurfaceNode::set_texture(&surface, Some(SurfaceTexture::Texture(texture)));
                n.add_child(surface).unwrap()
            })
            .unwrap()
    }
}
#[test]
fn source_dock_transitions_and_visibility_curves_and_area_duration() {
    let from = RectF::new(100., 50., 800., 600.);
    let to = RectF::new(500., 900., 48., 40.);
    assert_eq!(
        Animation::duration(Type::Minimize, from, to, Style::Window),
        320
    );
    assert_eq!(
        Animation::duration(Type::Restore, to, from, Style::Window),
        320
    );
    let half = Animation::sample(Type::Minimize, from, to, 0.5, Style::Window);
    assert!(half.bounds.x() > 350. && half.bounds.x() < to.x());
    assert_eq!(half.opacity, 1.);
    assert_eq!(
        Animation::sample(Type::Restore, to, from, 0.3, Style::Window).opacity,
        1.
    );
    for ty in [Type::Open, Type::Close, Type::Minimize, Type::Restore] {
        assert_eq!(
            Animation::sample(ty, from, to, -1., Style::Window).bounds,
            from
        );
        assert_eq!(
            Animation::sample(ty, from, to, 2., Style::Window).bounds,
            to
        );
        let mut last = from.x();
        for frame in 0..=240 {
            let value = Animation::sample(ty, from, to, frame as f64 / 240., Style::Window);
            assert!(
                value.bounds.x() >= last
                    && value.bounds.x() <= to.x()
                    && value.bounds.width() > 0.
                    && (0. ..=1.).contains(&value.opacity)
            );
            last = value.bounds.x();
        }
    }
    let a = RectF::new(0., 0., 100., 100.);
    let b = RectF::new(0., 0., 200., 200.);
    assert_eq!(Animation::duration(Type::Bounds, a, a, Style::Window), 200);
    assert_eq!(Animation::duration(Type::Bounds, a, b, Style::Window), 350);
}
#[test]
fn source_genie_repaint_envelope_and_dock_rise() {
    let window = Rect::new(200, 100, 800, 960);
    let slot = Rect::new(560, 1020, 48, 48);
    let screen = Rect::new(0, 0, 1920, 1080);
    let dock = Rect::new(400, 1000, 1000, 80);
    for ty in [Type::Minimize, Type::Restore] {
        let node = Animation::create(None);
        let a = node.behavior::<Animation>().unwrap();
        a.set_genie(true, 550., 30., screen, dock);
        if ty == Type::Minimize {
            Animation::start(&node, ty, window, slot, false);
        } else {
            Animation::start(&node, ty, slot, window, false);
        }
        assert!(!node.requires_full_repaint());
        let b = node.absolute_paint_bounds();
        assert!(
            b.contains_rect(Rect::new(200, 40, 800, 1020))
                && b.contains_rect(slot)
                && !b.contains_rect(screen)
        );
    }
    let node = Animation::create(None);
    let a = node.behavior::<Animation>().unwrap();
    Animation::start(&node, Type::Minimize, window, slot, false);
    assert!(node.requires_full_repaint());
    a.set_genie(true, 300., 30., screen, dock);
    assert!(a.is_running() && !a.draws_above_panels());
    Animation::set_genie_dock(&node, Rect::new(400, 1100, 1000, 80));
    assert!(!a.draws_above_panels());
    assert!(
        node.absolute_paint_bounds()
            .contains_rect(Rect::new(200, 40, 800, 960))
    );
}
#[test]
fn source_open_steps_on_renderer_frame_and_slow_first_frame() {
    let mut f = Fixture::new(bounds());
    f.renderer.state.frame_time = 5000.;
    f.renderer.state.frame_period = 16.;
    f.paint();
    let length = Animation::duration(
        Type::Open,
        RectF::default(),
        RectF::default(),
        Style::Window,
    ) as f64;
    let first = Animation::sample(
        Type::Open,
        RectF::default(),
        RectF::default(),
        16. / length,
        Style::Window,
    )
    .opacity;
    assert_eq!(f.renderer.last().alpha, first);
    assert!(first > 0.1);
    f.now.set(9000.);
    f.renderer.state.frame_time = 5080.;
    f.paint();
    assert_eq!(
        f.renderer.last().alpha,
        Animation::sample(
            Type::Open,
            RectF::default(),
            RectF::default(),
            32. / length,
            Style::Window
        )
        .opacity
    );
    f.renderer.state.frame_time = 6000.;
    f.paint();
    assert_eq!(f.renderer.last().alpha, 1.);
    assert!(!f.animation().is_running());
    let mut f = Fixture::new(bounds());
    f.finish();
    f.paint();
    f.with(|n| n.set_visible(false));
    f.start(Type::Minimize, bounds(), slot());
    f.renderer.state.frame_period = 13.;
    f.renderer.state.frame_time = 5000.;
    f.paint();
    assert_eq!(f.renderer.last().target.x(), bounds().x() as f64 - 64.);
    f.renderer.state.frame_time = 5065.;
    f.paint();
    let step = Animation::sample(
        Type::Minimize,
        RectF::from(bounds()),
        RectF::from(slot()),
        13. / 320.,
        Style::Window,
    );
    near(
        f.renderer.last().target.x(),
        step.bounds.x() - 64. * step.bounds.width() / bounds().width() as f64,
        1e-6,
    );
    f.renderer.state.frame_time = 5078.;
    f.paint();
    let step = Animation::sample(
        Type::Minimize,
        RectF::from(bounds()),
        RectF::from(slot()),
        26. / 320.,
        Style::Window,
    );
    near(
        f.renderer.last().target.x(),
        step.bounds.x() - 64. * step.bounds.width() / bounds().width() as f64,
        1e-6,
    );
}
#[test]
fn source_presentation_scale_animates_about_anchor() {
    let mut f = Fixture::new(bounds());
    f.with(|n| {
        Animation::set_style(n, Style::None);
        Animation::set_presentation_scale(n, 0.5, PointF::new(100., 50.), false);
    });
    f.paint();
    rect_near(f.renderer.last().target, RectF::new(118., 93., 264., 214.));
    f.with(|n| Animation::set_presentation_scale(n, 1., PointF::new(100., 50.), true));
    f.paint();
    rect_near(f.renderer.last().target, RectF::new(118., 93., 264., 214.));
    f.now.set(100.);
    f.paint();
    assert!(f.renderer.last().target.width() > 264. && f.renderer.last().target.width() < 528.);
    f.now.set(1000.);
    f.paint();
    rect_near(f.renderer.last().target, RectF::new(36., 36., 528., 428.));
    assert_eq!(f.animation().presentation_scale(), 1.);
}
#[test]
fn source_snapshot_reuse_partial_damage_whole_pixel_move_and_fractional_move() {
    let mut f = Fixture::new(bounds());
    let surf = f.add_surface();
    f.finish();
    f.paint();
    assert_eq!(f.renderer.captures, 1);
    f.paint();
    assert_eq!(f.renderer.captures, 1);
    assert_eq!(f.renderer.draws.len(), 1);
    surf.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 10, 10))));
    f.paint();
    assert_eq!(f.renderer.captures, 2);
    assert_eq!(
        *f.renderer.repaints.last().unwrap(),
        Rect::new(100, 100, 11, 11)
    );
    f.with(|n| n.set_position(Point::new(120, 100)));
    f.paint();
    assert_eq!(f.renderer.captures, 2);
    f.paint();
    assert_eq!(f.renderer.captures, 2);
    f.renderer.state.set_raster_scale(1.25);
    f.paint();
    let before = f.renderer.captures;
    f.with(|n| n.set_position(Point::new(121, 100)));
    f.paint();
    assert_eq!(f.renderer.captures, before + 1);
}
#[test]
fn source_native_genie_restore_retains_unless_damaged_scale_restore_redraws() {
    let mut f = Fixture::new(bounds());
    let surf = f.add_surface();
    f.finish();
    f.paint();
    f.animation().set_genie(
        true,
        490.,
        30.,
        Rect::new(0, 0, 1920, 1080),
        Rect::default(),
    );
    f.start(Type::Restore, slot(), bounds());
    f.paint();
    let captures = f.renderer.captures;
    for i in 1..5 {
        f.now.set(i as f64 * 20.);
        f.paint();
    }
    assert!(f.animation().is_running());
    assert_eq!(f.renderer.captures, captures);
    surf.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 10, 10))));
    f.paint();
    assert_eq!(f.renderer.captures, captures + 1);
    f.finish();
    f.animation()
        .set_genie(false, 490., 30., Rect::default(), Rect::default());
    f.start(Type::Restore, slot(), bounds());
    f.paint();
    let captures = f.renderer.captures;
    f.paint();
    assert_eq!(f.renderer.captures, captures + 1);
}
#[test]
fn source_snapshot_dirty_direct_refresh_every_eighth_frame() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    f.paint();
    let mut snapshots = Vec::new();
    for i in 0..10 {
        f.now.set(i as f64 * 10.);
        surface.with(|n| n.notify_damage(&Region::from(Rect::from(bounds().size()))));
        let before = f.renderer.captures;
        f.paint();
        snapshots.push(f.renderer.captures > before);
    }
    assert_eq!(
        snapshots,
        [
            true, false, false, false, false, false, false, false, true, false
        ]
    );
    f.with(|n| Animation::set_opacity(n, 0.5));
    for _ in 0..3 {
        surface.with(|n| n.notify_damage(&Region::from(Rect::from(bounds().size()))));
        let before = f.renderer.captures;
        f.paint();
        assert_eq!(f.renderer.captures, before + 1);
    }
}
#[test]
fn source_close_keeps_snapshot_and_collects_and_unpainted_close() {
    let mut f = Fixture::new(bounds());
    f.finish();
    f.paint();
    assert_eq!(f.renderer.captures, 1);
    f.with(Animation::close);
    f.paint();
    assert_eq!(f.renderer.captures, 1);
    f.now.set(90.);
    f.paint();
    let expected = Animation::sample(
        Type::Close,
        RectF::default(),
        RectF::default(),
        90. / 220.,
        Style::Window,
    )
    .opacity;
    assert_eq!(f.renderer.last().alpha, expected);
    f.now.set(220.);
    f.paint();
    assert!(f.scene.root().children().is_empty());
    assert_eq!(f.renderer.captures, 1);
    let mut f = Fixture::new(bounds());
    f.with(Animation::close);
    f.paint();
    assert!(f.scene.root().children().is_empty());
    assert_eq!(f.renderer.captures, 0);
}
#[test]
fn source_resize_wait_keeps_old_texture_without_starting_clock() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    let before = f.renderer.last().clone();
    let restored = Rect::new(200, 150, 240, 180);
    f.with(|n| n.set_geometry(restored));
    f.start(Type::Bounds, bounds(), restored);
    f.with(|n| Animation::set_bounds_content_ready(n, false));
    for i in 0..=10 {
        f.now.set(i as f64 * 100.);
        f.paint();
        assert_eq!(f.renderer.captures, 1);
        assert_eq!(f.renderer.last().id, before.id);
        rect_near(f.renderer.last().target, before.target);
        assert_eq!(f.renderer.last().alpha, 1.);
    }
    surface.with(|n| n.set_geometry(Rect::from(restored.size())));
    f.with(|n| Animation::set_bounds_content_ready(n, true));
    f.paint();
    assert_eq!(f.renderer.captures, 2);
    rect_near(f.renderer.last().target, before.target);
    f.now.set(2000.);
    f.paint();
    f.paint();
    rect_near(
        f.renderer.last().target,
        RectF::from(restored.adjusted(-64, -64, 64, 64)),
    );
}
#[test]
fn source_hidden_minimize_preview_landing_hold_and_reverse() {
    let mut f = Fixture::new(bounds());
    f.finish();
    f.paint();
    let a = f.animation();
    a.set_hold_at_end(true);
    let finished = Rc::new(Cell::new(0));
    let copy = finished.clone();
    a.set_finished_callback(Some(Rc::new(move || copy.set(copy.get() + 1))));
    f.with(|n| n.set_visible(false));
    f.start(Type::Minimize, bounds(), slot());
    let previews = Rc::new(RefCellForSizes::default());
    let p = previews.clone();
    f.with(|n| {
        Animation::request_snapshot(
            n,
            Rc::new(move |b| p.sizes.borrow_mut().push(b.size())),
            512,
        )
    });
    f.paint();
    assert_eq!(previews.sizes.borrow().as_slice(), &[bounds().size()]);
    f.now.set(320.);
    f.paint();
    assert_eq!(
        previews.sizes.borrow().as_slice(),
        &[bounds().size(), slot().size()]
    );
    assert_eq!(finished.get(), 1);
    assert!(a.is_holding() && a.draws_above_panels());
    assert_eq!(f.renderer.last().id, 9999);
    rect_near(f.renderer.last().target, RectF::from(slot()));
    f.with(Animation::release_hold);
    assert!(!a.is_holding() && !a.draws_above_panels());
    f.with(|n| n.set_visible(true));
    f.start(Type::Restore, slot(), bounds());
    f.paint();
    assert!(a.is_running());
}
#[derive(Default)]
struct RefCellForSizes {
    sizes: std::cell::RefCell<Vec<Size>>,
}
#[test]
fn source_live_snapshot_submission_is_preserved_and_reused_surface_presented() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    let content = Rc::new(PresentationContent::default());
    surface.with(|n| {
        n.behavior::<SurfaceNode>()
            .unwrap()
            .set_presentation_content(Some(content.clone()))
    });
    f.renderer.state.presentation_submission = Some(PresentationSubmission::default());
    f.paint();
    assert!(
        f.renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );
    f.renderer.state.presentation_submission = Some(PresentationSubmission::default());
    f.paint();
    assert_eq!(f.renderer.captures, 1);
    assert!(
        f.renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );
}

#[test]
fn source_moves_while_direct_close_at_last_drawn_position_and_sparse_changes_recapture() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    f.paint();
    let captured = f.renderer.last().target;
    for x in 101..=104 {
        f.with(|n| n.set_position(Point::new(x, 100)));
        surface.with(|n| n.notify_damage(&Region::from(Rect::from(bounds().size()))));
        f.paint();
    }
    assert_eq!(f.renderer.captures, 2);
    f.with(Animation::close);
    f.paint();
    rect_near(f.renderer.last().target, captured.translated(4., 0.));
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.renderer.state.frame_period = 16.;
    f.renderer.state.frame_time = 1000.;
    f.now.set(1000.);
    f.paint();
    f.renderer.state.frame_time = 1016.;
    f.now.set(1016.);
    f.paint();
    for (time, wants) in [
        (1500., true),
        (2000., true),
        (2500., true),
        (2516., false),
        (2532., false),
        (2548., false),
        (2564., false),
        (2640., true),
        (2656., false),
    ] {
        f.now.set(time);
        f.renderer.state.frame_time = time;
        surface.with(|n| n.notify_damage(&Region::from(Rect::from(bounds().size()))));
        let before = f.renderer.captures;
        f.paint();
        assert_eq!(f.renderer.captures > before, wants, "time {time}");
    }
}
#[test]
fn source_capture_shared_snapshot_promotion_and_other_output() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    f.renderer.state.capturing = true;
    f.paint();
    f.renderer.state.capturing = false;
    assert_eq!(f.renderer.captures, 1);
    surface.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 10, 10))));
    f.renderer.state.capturing = true;
    f.paint();
    f.renderer.state.capturing = false;
    assert_eq!(f.renderer.captures, 2);
    f.paint();
    assert_eq!(f.renderer.captures, 2);
    surface.with(|n| n.set_promoted_to_overlay(true));
    f.renderer.state.capturing = true;
    f.paint();
    f.renderer.state.capturing = false;
    surface.with(|n| n.set_promoted_to_overlay(false));
    assert_eq!(f.renderer.captures, 3);
    f.paint();
    assert_eq!(f.renderer.captures, 4);
    f.renderer.set_output_context(OutputRenderContext {
        output_id: "right".into(),
        logical_viewport: Rect::new(1920, 0, 1920, 1080),
        scale: 2.,
        ..Default::default()
    });
    surface.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 10, 10))));
    f.paint();
    assert_eq!(f.renderer.captures, 4);
    assert!(f.renderer.draws.is_empty());
}
#[test]
fn source_scaled_presentation_suppresses_blur_and_style_none_direct() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    surface.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect: Rect::from(bounds().size()),
                radius: 12,
                ..Default::default()
            },
        )
    });
    f.paint();
    assert_eq!(f.renderer.blurs, 1);
    f.with(|n| Animation::set_presentation_scale(n, 0.5, PointF::new(200., 150.), false));
    f.paint();
    assert_eq!(f.renderer.blurs, 1);
    f.with(|n| {
        Animation::set_presentation_scale(n, 1., PointF::new(200., 150.), false);
        Animation::set_opacity(n, 0.5)
    });
    f.paint();
    assert_eq!(f.renderer.blurs, 2);
    f.with(|n| {
        Animation::set_opacity(n, 1.);
        Animation::set_style(n, Style::None);
    });
    let before = f.renderer.captures;
    let blurs = f.renderer.blurs;
    f.paint();
    assert_eq!(f.renderer.captures, before);
    assert_eq!(f.renderer.blurs, blurs + 1);
}
#[test]
fn source_launchpad_retains_underlay_while_open_and_refreshes_on_close() {
    let scene = Scene::default();
    scene.set_size(Size::new(1000, 800));
    let surfaces = Node::new("surfaces");
    let desktop = ColorNode::create(WHITE, "desktop");
    desktop.set_geometry(Rect::new(0, 0, 1000, 800));
    let desktop = surfaces.add_child(desktop).unwrap();
    let now = Rc::new(Cell::new(0.));
    let clock = now.clone();
    let launch = Animation::create(Some(Box::new(move || clock.get())));
    Animation::set_style(&launch, Style::Launchpad);
    launch.set_geometry(Rect::new(0, 0, 1000, 800));
    let launch = surfaces.add_child(launch).unwrap();
    let surfaces = scene.root().add_child(surfaces).unwrap();
    let mut renderer = SnapshotRenderer::new();
    scene.render(&mut renderer);
    assert_eq!(renderer.fills, 1);
    for time in [40., 80., 120., 160.] {
        now.set(time);
        renderer.fills = 0;
        renderer.draws.clear();
        scene.render(&mut renderer);
        assert_eq!(renderer.fills, 0);
        assert!(!renderer.draws.is_empty());
    }
    let another = ColorNode::create(RED, "window");
    another.set_geometry(Rect::new(100, 100, 200, 100));
    let another = surfaces.with(|p| p.add_child(another).unwrap()).unwrap();
    surfaces.with(|p| p.reorder_children(&[desktop, another, launch.clone()]));
    renderer.fills = 0;
    scene.render(&mut renderer);
    assert_eq!(renderer.fills, 0);
    launch.with(Animation::close);
    renderer.fills = 0;
    renderer.repaints.clear();
    scene.render(&mut renderer);
    assert_eq!(renderer.fills, 2);
    assert!(renderer.repaints.contains(&Rect::new(100, 100, 200, 100)));
    now.set(220.);
    renderer.fills = 0;
    scene.render(&mut renderer);
    assert_eq!(renderer.fills, 0);
}
#[test]
fn source_crossfade_uses_old_snapshot_until_content_share() {
    let mut f = Fixture::new(Rect::new(0, 0, 800, 600));
    f.finish();
    f.paint();
    let old = f.renderer.last().id;
    let from = Rect::new(0, 0, 800, 600);
    let to = Rect::new(100, 100, 400, 300);
    f.with(|n| n.set_geometry(to));
    f.start(Type::Bounds, from, to);
    f.paint();
    assert_eq!(f.renderer.last().id, old);
    f.now.set(35.);
    f.paint();
    assert_eq!(f.renderer.last().id, old);
    near(f.renderer.last().alpha as f64, 0.49, 1e-6);
    assert_eq!(f.renderer.draws[f.renderer.draws.len() - 2].alpha, 1.);
    f.now.set(117.);
    f.paint();
    assert_ne!(f.renderer.last().id, old);
    assert_eq!(f.renderer.last().alpha, 1.);
}
#[test]
fn source_unsupported_renderer_draws_normally_and_cancels_animation() {
    let mut f = Fixture::new(bounds());
    let _surface = f.add_surface();
    f.renderer.enabled = false;
    f.paint();
    assert!(!f.animation().is_running());
    assert_eq!(f.renderer.captures, 0);
    assert!(!f.renderer.draws.is_empty());
}
#[test]
fn native_window_animation_snapshot_cache_close_and_genie_thumbnail() {
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    };
    let size = Size::new(320, 240);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(std::cell::RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let mut scene = Scene::default();
    scene.set_background(BLACK);
    scene.set_size(size);
    let now = Rc::new(Cell::new(0.));
    let clock = now.clone();
    let node = Animation::create(Some(Box::new(move || clock.get())));
    let bounds = Rect::new(50, 30, 160, 120);
    let slot = Rect::new(140, 200, 40, 30);
    node.set_geometry(bounds);
    let body = ColorNode::create(RED, "body");
    body.set_geometry(Rect::from(bounds.size()));
    node.add_child(body).unwrap();
    Animation::finish(&node);
    let window = scene.root().add_child(node).unwrap();
    scene.render(&mut renderer);
    let image = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(image.pixel(130, 90), 0xffff0000);
    assert_eq!(image.pixel(20, 20), 0xff000000);
    let animation = window.with(|n| n.behavior::<Animation>().unwrap()).unwrap();
    animation.set_genie(
        true,
        400.,
        30.,
        Rect::from(size),
        Rect::new(100, 190, 120, 50),
    );
    animation.set_hold_at_end(true);
    window.with(|n| {
        n.set_visible(false);
        Animation::start(n, Type::Minimize, bounds, slot, true);
    });
    let snapshots = Rc::new(std::cell::RefCell::new(Vec::<Bitmap<'static>>::new()));
    let copy = snapshots.clone();
    window.with(|n| {
        Animation::request_snapshot(
            n,
            Rc::new(move |b| {
                copy.borrow_mut().push(Bitmap::copy_of(
                    b.bits(),
                    b.width(),
                    b.height(),
                    b.stride(),
                    b.format(),
                ))
            }),
            256,
        )
    });
    scene.render(&mut renderer);
    assert_eq!(snapshots.borrow().len(), 1);
    assert_eq!(snapshots.borrow()[0].pixel(60, 60), 0xffff0000);
    now.set(200.);
    scene.render(&mut renderer);
    now.set(400.);
    scene.render(&mut renderer);
    assert_eq!(snapshots.borrow().len(), 2);
    assert_eq!(snapshots.borrow()[1].size(), slot.size());
    assert_eq!(snapshots.borrow()[1].pixel(20, 15), 0xffff0000);
    assert!(animation.is_holding());
    let landed = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(landed.pixel(160, 215), 0xffff0000);
    window.with(Animation::release_hold);
    scene.render(&mut renderer);
    let empty = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(empty.pixel(160, 215), 0xff000000);
}

#[test]
fn source_settled_blurred_snapshot_directly_redraws_backdrop_then_recaptures_content() {
    let mut f = Fixture::new(bounds());
    let surface = f.add_surface();
    f.finish();
    f.paint();
    let blur = f
        .window
        .with(|n| {
            let node = SurfaceNode::create("blur");
            node.set_geometry(Rect::new(150, 100, 100, 100));
            let tex: Rc<dyn Texture> = Rc::new(SnapshotTexture {
                size: Size::new(100, 100),
                id: 20000,
                ..Default::default()
            });
            SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(tex)));
            SurfaceNode::set_background_blur(
                &node,
                Blur {
                    rect: Rect::new(0, 0, 100, 100),
                    radius: 12,
                    ..Default::default()
                },
            );
            n.add_child(node).unwrap()
        })
        .unwrap();
    f.paint();
    f.renderer.repainted = Some(Rect::default());
    f.paint();
    f.renderer.repainted = None;
    let captures = f.renderer.captures;
    let blurs = f.renderer.blurs;
    f.renderer.repainted = Some(Rect::new(900, 700, 10, 10));
    f.paint();
    assert_eq!(f.renderer.captures, captures);
    assert_eq!(f.renderer.blurs, blurs);
    f.renderer.repainted = Some(Rect::new(160, 110, 10, 10));
    f.paint();
    assert_eq!(f.renderer.captures, captures);
    assert_eq!(f.renderer.blurs, blurs + 1);
    assert!(
        !f.window
            .with(|n| n.redraws_subtree(f.scene.root().geometry(), 1.))
            .unwrap()
    );
    surface.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 10, 10))));
    assert!(
        f.window
            .with(|n| n.redraws_subtree(f.scene.root().geometry(), 1.))
            .unwrap()
    );
    f.renderer.repainted = None;
    f.paint();
    assert_eq!(f.renderer.captures, captures + 1);
    assert!(f.renderer.repaints.last().unwrap().is_empty());
    f.with(|n| Animation::set_opacity(n, 0.5));
    f.paint();
    let blended = f.renderer.captures;
    f.renderer.repainted = Some(Rect::new(160, 110, 10, 10));
    f.paint();
    assert_eq!(f.renderer.captures, blended + 1);
    assert!(blur.is_alive());
}
#[test]
fn source_interrupted_launchpad_handoff_retires_closing_sibling() {
    let mut f = Fixture::new(bounds());
    f.with(|n| Animation::set_style(n, Style::Launchpad));
    f.finish();
    f.paint();
    f.with(Animation::close);
    f.paint();
    f.now.set(40.);
    f.paint();
    let old = f.animation().presented_sample();
    let time = f.now.clone();
    let next = Animation::create(Some(Box::new(move || time.get())));
    next.set_geometry(bounds());
    let next = f.scene.root().add_child(next).unwrap();
    next.with(|n| Animation::set_style(n, Style::Launchpad));
    f.paint();
    assert!(!f.window.is_alive());
    let animation = next.with(|n| n.behavior::<Animation>().unwrap()).unwrap();
    let sample = animation.presented_sample();
    rect_near(sample.bounds, old.bounds);
    near(sample.opacity as f64, old.opacity as f64, 1e-6);
}
#[test]
fn native_window_animation_blur_snapshot_matches_direct_scene() {
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    };
    let size = Size::new(320, 240);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(std::cell::RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut r = EglRenderer::new(context.clone());
    r.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(r.begin_frame(target));
    let mut scene = Scene::default();
    scene.set_background(BLACK);
    scene.set_size(size);
    let stripe = ColorNode::create(WHITE, "stripe");
    stripe.set_geometry(Rect::new(160, 0, 160, 240));
    scene.root().add_child(stripe).unwrap();
    let node = Animation::create(None);
    node.set_geometry(Rect::new(70, 50, 180, 140));
    let surface = SurfaceNode::create("translucent");
    surface.set_geometry(Rect::new(0, 0, 180, 140));
    let pixels = vec![0; 180 * 140 * 4];
    let texture = r
        .uploader()
        .create(Size::new(180, 140), &pixels, 720, PixelFormat::Rgba8888)
        .unwrap();
    SurfaceNode::set_texture(
        &surface,
        Some(SurfaceTexture::Texture(Rc::from(
            texture as Box<dyn Texture>,
        ))),
    );
    SurfaceNode::set_background_blur(
        &surface,
        Blur {
            rect: Rect::new(0, 0, 180, 140),
            radius: 14,
            ..Default::default()
        },
    );
    node.add_child(surface).unwrap();
    Animation::finish(&node);
    Animation::set_style(&node, Style::None);
    let node = scene.root().add_child(node).unwrap();
    // Paint the actual settled Style::None path, not a capture (which
    // deliberately goes through a snapshot even for Style::None).
    scene.render(&mut r);
    let mut direct = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
    {
        use glow::HasContext;
        let gl = context.gl().unwrap();
        #[allow(unsafe_code)]
        unsafe {
            gl.read_pixels(
                0,
                0,
                size.width,
                size.height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(direct.bits_mut())),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
    }
    let direct = direct
        .mirrored(false, true)
        .converted(Format::Argb32Premultiplied);
    node.with(|n| Animation::set_style(n, Style::Window));
    let snapshot = r.capture_frame(|r| scene.render(r));
    assert_eq!(direct.size(), snapshot.size());
    for y in 80..160 {
        for x in 90..230 {
            let a = direct.pixel(x, y);
            let b = snapshot.pixel(x, y);
            for shift in [0, 8, 16, 24] {
                assert!(
                    ((a >> shift & 255) as i32 - (b >> shift & 255) as i32).abs() <= 1,
                    "{x},{y}"
                );
            }
        }
    }
}

#[cfg(feature = "vulkan")]
#[test]
fn actual_vulkan_default_minimize_genie_landing_and_cancelled_cache() {
    use lawn_compositor::{
        backend::drm::scene_output_host::NativeFrameRenderer,
        render::{
            presentation::PresentationResult, vulkan_device::VulkanDevice,
            vulkan_image::VulkanTarget, vulkan_renderer::VulkanRenderer,
        },
        scene::window_animation::AnimationSnapshotReceipt,
    };
    use std::cell::RefCell;
    let size = Size::new(320, 240);
    let bounds = Rect::new(50, 30, 160, 120);
    let dock = Rect::new(100, 190, 120, 50);
    let slot = Rect::new(140, 200, 40, 30);
    // Real synthetic client pixel upload, SurfaceNode and source animation
    // behavior. Only the test display acknowledgement is modeled; every
    // frame, local image, mip, mesh, landing and readback uses actual Vulkan.
    let setup = || {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut renderer = VulkanRenderer::new(device).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        let mut scene = Scene::default();
        scene.set_background(BLACK);
        scene.set_size(size);
        let now = Rc::new(Cell::new(0.));
        let clock = now.clone();
        let node = Animation::create(Some(Box::new(move || clock.get())));
        node.set_geometry(bounds);
        let client = SurfaceNode::create("actual uploaded animation client");
        client.set_geometry(Rect::from(bounds.size()));
        let texture: Rc<dyn Texture> = Rc::from(
            renderer
                .create_owned_texture(
                    bounds.size(),
                    &[255, 0, 0, 255].repeat((bounds.width() * bounds.height()) as usize),
                    bounds.width() * 4,
                    PixelFormat::Rgba8888,
                )
                .unwrap(),
        );
        SurfaceNode::set_texture(&client, Some(SurfaceTexture::Texture(texture)));
        // A captured client is drawn through the real compositor-owned
        // window texture, not the direct opaque bypass.
        node.add_child(client).unwrap();
        Animation::finish(&node);
        let window = scene.root().add_child(node).unwrap();
        (renderer, target, scene, window, now)
    };
    for genie in [false, true] {
        let (mut renderer, target, scene, window, now) = setup();
        let snapshots = Rc::new(RefCell::new(Vec::<(
            Bitmap<'static>,
            AnimationSnapshotReceipt,
        )>::new()));
        let paint = |r: &mut VulkanRenderer, present: bool| {
            assert!(r.begin_frame(target.clone()));
            r.state_mut().frame_time = now.get();
            r.state_mut().frame_period = 16.;
            r.state_mut().presentation_submission = Some(PresentationSubmission::default());
            let previous = snapshots.borrow().len();
            scene.render(r);
            assert!(
                !r.frame_failed(),
                "actual source minimize frame failed at {} (genie={genie}): {:?}",
                now.get(),
                r.fatal_error()
            );
            let image = r
                .finish_frame_readback()
                .expect("actual submitted WindowAnimation frame");
            assert_eq!(
                snapshots.borrow().len(),
                previous,
                "GPU completion alone is not thumbnail presentation"
            );
            let mut submission = r.state_mut().presentation_submission.take().unwrap();
            submission.complete(PresentationResult {
                presented: present,
                nanoseconds: 1,
                ..Default::default()
            });
            image
        };
        let initial = paint(&mut renderer, true);
        assert_eq!(initial.pixel(130, 90), 0xffff0000);
        assert_eq!(initial.pixel(20, 20), 0xff000000);
        let animation = window.with(|n| n.behavior::<Animation>().unwrap()).unwrap();
        animation.set_genie(genie, 400., 30., Rect::from(size), dock);
        animation.set_hold_at_end(true);
        window.with(|n| {
            n.set_visible(false);
            Animation::start(n, Type::Minimize, bounds, slot, true);
            Animation::request_snapshot_with_receipt(
                n,
                Rc::new({
                    let snapshots = snapshots.clone();
                    move |bitmap, receipt| {
                        snapshots.borrow_mut().push((
                            Bitmap::copy_of(
                                bitmap.bits(),
                                bitmap.width(),
                                bitmap.height(),
                                bitmap.stride(),
                                bitmap.format(),
                            ),
                            receipt,
                        ))
                    }
                }),
                256,
            );
        });
        paint(&mut renderer, true);
        assert_eq!(
            snapshots.borrow().len(),
            1,
            "actual first minimize thumbnail"
        );
        assert_eq!(snapshots.borrow()[0].0.pixel(60, 60), 0xffff0000);
        let first = snapshots.borrow()[0].1.clone();
        assert!(first.is_current());
        assert!(animation.is_running());
        assert_eq!(animation.uses_genie(), genie);
        let mut steps = 0;
        while animation.is_running() && steps < 80 {
            now.set(now.get() + 16.);
            paint(&mut renderer, true);
            steps += 1;
        }
        assert!(
            steps > 1 && steps < 80,
            "real source animation reached its landing"
        );
        assert!(animation.is_holding());
        assert_eq!(
            snapshots.borrow().len(),
            2,
            "actual final landing thumbnail"
        );
        let snapshots_now = snapshots.borrow();
        assert_eq!(snapshots_now[1].0.size(), slot.size());
        assert_eq!(snapshots_now[1].0.pixel(20, 15), 0xffff0000);
        assert!(
            !first.is_current(),
            "old posted initial thumbnail superseded by actual landing"
        );
        let landing = snapshots_now[1].1.clone();
        assert!(landing.is_current());
        drop(snapshots_now);
        let held = paint(&mut renderer, true);
        assert_eq!(
            held.pixel(160, 215),
            0xffff0000,
            "actual proved landing texture on held frame"
        );
        window.with(Animation::release_hold);
        let hidden = paint(&mut renderer, true);
        assert_eq!(hidden.pixel(160, 215), 0xff000000);
        window.with(|n| {
            n.set_visible(true);
            Animation::start(n, Type::Restore, slot, bounds, true);
        });
        assert!(
            !landing.is_current(),
            "restored/new animation invalidates delayed thumbnail"
        );
        paint(&mut renderer, true);
        assert!(!renderer.device().is_poisoned());
    }
    // A previous visible recording may have returned a texture wrapper to
    // the animation before it was accepted by the actual queue. No-pixel
    // cancellation must take the original unavailable-cache completion
    // path on minimize or close and never attempt to sample that wrapper.
    for ty in [Type::Minimize, Type::Close] {
        let (mut renderer, target, scene, window, now) = setup();
        assert!(renderer.begin_frame(target.clone()));
        renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
        scene.render(&mut renderer);
        assert!(!renderer.frame_failed());
        renderer.cancel_frame();
        drop(renderer.state_mut().presentation_submission.take());
        let called = Rc::new(Cell::new(false));
        window.with(|n| {
            n.set_visible(false);
            if ty == Type::Close {
                Animation::close(n);
            } else {
                Animation::start(n, Type::Minimize, bounds, slot, true);
                Animation::request_snapshot(
                    n,
                    Rc::new({
                        let called = called.clone();
                        move |_| called.set(true)
                    }),
                    256,
                );
            }
        });
        now.set(16.);
        assert!(renderer.begin_frame(target));
        renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
        scene.render(&mut renderer);
        assert!(
            !renderer.frame_failed(),
            "unissued animation cache was sampled: {:?}",
            renderer.fatal_error()
        );
        let image = renderer.finish_frame_readback().unwrap();
        assert_eq!(image.pixel(130, 90), 0xff000000);
        renderer
            .state_mut()
            .presentation_submission
            .take()
            .unwrap()
            .complete(PresentationResult::default());
        assert!(!called.get());
        assert!(!renderer.device().is_poisoned());
    }
}
