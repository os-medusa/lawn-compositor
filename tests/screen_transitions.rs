// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, RenderState, Renderer},
        texture::{Texture, TextureMetadata},
    },
    scene::{
        animation_types::DeskFrames,
        node::{Content, NodeView},
        scene::Scene,
        screen_transition_node::{Output, Outputs, ScreenTransitionNode as Transition},
        slide_out_node::SlideOutNode,
    },
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, Size, SizeF},
    region::Region,
    transform::AffineTransform,
};
use std::{cell::Cell, rc::Rc};
struct Snapshot {
    size: Size,
    id: usize,
    metadata: TextureMetadata,
    retired: Rc<Cell<usize>>,
}
impl Texture for Snapshot {
    fn size(&self) -> Size {
        self.size
    }
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        self.retired.set(self.retired.get() + 1);
    }
}
fn snapshot(id: usize, size: Size, retired: Rc<Cell<usize>>) -> Box<dyn Texture> {
    Box::new(Snapshot {
        size,
        id,
        metadata: TextureMetadata::default(),
        retired,
    })
}
#[derive(Clone, Debug, PartialEq)]
enum Call {
    Fill(Rect, Color),
    Texture {
        target: RectF,
        mapping: AffineTransform,
        alpha: f32,
        id: usize,
    },
}
#[derive(Default)]
struct SnapshotRenderer {
    state: RenderState,
    calls: Vec<Call>,
    captures: usize,
    fail: bool,
    dropped: Rc<Cell<usize>>,
    scene_damage: Vec<(Region, bool)>,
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
    fn prepare_scene_damage(&mut self, damage: &Region, _: &[Rect], sparse: bool) {
        self.scene_damage.push((damage.clone(), sparse));
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.calls.push(Call::Fill(rect, color));
    }
    fn draw_texture(&mut self, t: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(t, RectF::from(target), alpha)
    }
    fn draw_texture_f(&mut self, t: &dyn Texture, target: RectF, alpha: f32) {
        self.draw_texture_transformed(t, target, &AffineTransform::default(), alpha)
    }
    fn draw_texture_mapped(
        &mut self,
        t: &dyn Texture,
        target: Rect,
        alpha: f32,
        map: &AffineTransform,
    ) {
        self.draw_texture_transformed(t, RectF::from(target), map, alpha)
    }
    fn draw_texture_transformed(
        &mut self,
        t: &dyn Texture,
        target: RectF,
        map: &AffineTransform,
        alpha: f32,
    ) {
        self.calls.push(Call::Texture {
            target,
            mapping: map.clone(),
            alpha,
            id: t.downcast_ref::<Snapshot>().unwrap().id,
        });
    }
    fn render_to_texture(
        &mut self,
        t: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        _: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        self.captures += 1;
        if self.fail {
            return false;
        }
        paint(self);
        *t = Some(snapshot(
            100 + self.captures,
            Size::new(bounds.width() * 2, bounds.height() * 2),
            self.dropped.clone(),
        ));
        true
    }
}
fn view() -> Rect {
    Rect::new(0, 0, 960, 540)
}
const SIZE: Size = Size::new(1920, 1080);
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
struct Fixture {
    _scene: Scene,
    node: lawn_compositor::scene::node::NodeRef,
    now: Rc<Cell<i64>>,
    ready: Rc<Cell<bool>>,
    paint_count: Rc<Cell<usize>>,
    retired: Rc<Cell<usize>>,
    renderer: SnapshotRenderer,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let now = Rc::new(Cell::new(1000));
        let clock = now.clone();
        let node = Transition::create(Some(Box::new(move || clock.get())));
        node.set_geometry(Rect::from(SIZE));
        let node = scene.root().add_child(node).unwrap();
        Self {
            _scene: scene,
            node,
            now,
            ready: Rc::new(Cell::new(false)),
            paint_count: Rc::new(Cell::new(0)),
            retired: Rc::new(Cell::new(0)),
            renderer: SnapshotRenderer::default(),
        }
    }
    fn start(&self, degrees: i32, other: bool) {
        let mut outputs = Outputs::new();
        outputs.insert(
            "Virtual-1".into(),
            Output {
                outgoing: Some(snapshot(1, SIZE, self.retired.clone())),
                degrees,
            },
        );
        if other {
            outputs.insert(
                "Virtual-2".into(),
                Output {
                    outgoing: Some(snapshot(2, SIZE, self.retired.clone())),
                    degrees: 0,
                },
            );
        }
        let ready = self.ready.clone();
        let count = self.paint_count.clone();
        self.node.with(|n| {
            Transition::start(
                n,
                outputs,
                Some(Rc::new(move |_| count.set(count.get() + 1))),
                Some(Rc::new(move || ready.get())),
                1000,
            )
        });
    }
    fn active(&self) -> bool {
        self.node
            .with(|n| n.behavior::<Transition>().unwrap().is_active())
            .unwrap()
    }
    fn animating(&self) -> bool {
        self.node
            .with(|n| n.behavior::<Transition>().unwrap().is_animating())
            .unwrap()
    }
    fn paint(&mut self, output: &str, viewport: Rect) -> Vec<Call> {
        self.renderer.calls.clear();
        self.renderer.set_output_context(OutputRenderContext {
            output_id: output.into(),
            logical_viewport: viewport,
            native_target_size: SIZE,
            scale: 2.,
            ..Default::default()
        });
        self.node.with(|n| n.render(&mut self.renderer));
        self.renderer.calls.clone()
    }
}
fn draw(id: usize, target: RectF, center: PointF, degrees: f64, alpha: f32) -> Call {
    Call::Texture {
        id,
        target,
        mapping: Transition::about_center(center, degrees),
        alpha,
    }
}
#[test]
fn source_idle_screen_transitions_allow_sparse_without_losing_activation_or_retirement() {
    let scene = Scene::default();
    let viewport = view();
    scene.set_size(viewport.size());
    let clock = Rc::new(Cell::new(1000));
    let startup = Transition::create(None);
    startup.set_geometry(viewport);
    let _startup = scene.root().add_child(startup).unwrap();
    let rotation = Transition::create(Some(Box::new({
        let clock = clock.clone();
        move || clock.get()
    })));
    rotation.set_geometry(viewport);
    let rotation = scene.root().add_child(rotation).unwrap();
    let mut renderer = SnapshotRenderer::default();
    let context = OutputRenderContext {
        output_id: "Virtual-1".into(),
        logical_viewport: viewport,
        native_target_size: SIZE,
        scale: 2.,
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    assert_eq!(
        renderer.scene_damage.last(),
        Some(&(Region::from(viewport), true))
    );
    assert!(renderer.calls.is_empty());
    assert!(!scene.has_damage(&context));

    let retired = Rc::new(Cell::new(0));
    let mut outputs = Outputs::new();
    outputs.insert(
        context.output_id.clone(),
        Output {
            outgoing: Some(snapshot(1, SIZE, retired.clone())),
            degrees: 90,
        },
    );
    rotation.with(|node| Transition::start(node, outputs, None, None, 1000));
    // Activation must wake the existing output even with unchanged geometry.
    assert!(scene.has_damage(&context));
    scene.render(&mut renderer);
    assert_eq!(
        renderer.scene_damage.last(),
        Some(&(Region::from(viewport), false))
    );
    assert!(
        renderer
            .calls
            .iter()
            .any(|call| matches!(call, Call::Texture { id: 1, .. }))
    );
    clock.set(1250);
    scene.render(&mut renderer);
    assert_eq!(
        renderer.scene_damage.last(),
        Some(&(Region::from(viewport), false))
    );
    assert_eq!(retired.get(), 1);
    assert!(
        scene.has_damage(&context),
        "retired cover must repair the underlying content"
    );
    renderer.calls.clear();
    scene.render(&mut renderer);
    assert_eq!(
        renderer.scene_damage.last(),
        Some(&(Region::from(viewport), true))
    );
    assert!(!scene.has_damage(&context));
    assert!(renderer.calls.is_empty());
}

#[test]
fn source_rotation_holds_mask_and_capture_does_not_start() {
    let mut f = Fixture::new();
    f.start(-180, false);
    f.now.set(1500);
    let center = RectF::from(view()).center();
    assert_eq!(
        f.paint("Virtual-1", view()),
        vec![
            Call::Fill(view(), BLACK),
            draw(1, RectF::from(view()), center, -180., 1.)
        ]
    );
    assert!(!f.animating());
    assert_eq!(f.paint_count.get(), 0);
    f.ready.set(true);
    f.renderer.state.capturing = true;
    f.paint("Virtual-1", view());
    assert!(!f.animating());
    assert_eq!(f.renderer.captures, 0);
    f.node.with(Transition::stop_animating);
    assert!(f.active());
}
#[test]
fn source_rotating_and_unturned_frames_copy_once_and_retire() {
    for degrees in [90, 0] {
        let mut f = Fixture::new();
        f.start(degrees, false);
        let center = RectF::from(view()).center();
        let target = Transition::cover_rect(SizeF::from(SIZE), degrees, RectF::from(view()));
        assert_eq!(f.paint("Virtual-1", view()).len(), 2);
        f.ready.set(true);
        let calls = f.paint("Virtual-1", view());
        assert!(f.animating());
        assert_eq!(f.renderer.captures, 1);
        assert_eq!(f.paint_count.get(), 1);
        assert_eq!(
            calls,
            vec![
                Call::Fill(view(), BLACK),
                draw(
                    101,
                    RectF::from(view()),
                    center,
                    if degrees == 0 { 0. } else { 20. },
                    1.
                ),
                draw(1, target, center, f64::from(degrees), 1.)
            ]
        );
        f.now.set(1125);
        let calls = f.paint("Virtual-1", view());
        let s = Transition::sample_rotation(degrees, 0.5);
        assert!(s.old_opacity > 0. && s.old_opacity < 1.);
        assert_eq!(
            calls[2],
            draw(1, target, center, s.old_degrees, s.old_opacity)
        );
        assert_eq!(f.renderer.captures, 1);
        f.now.set(1250);
        assert!(f.paint("Virtual-1", view()).is_empty());
        assert!(!f.active());
        assert_eq!(f.retired.get(), 1);
        assert_eq!(f.renderer.dropped.get(), 1);
    }
}
#[test]
fn source_rotation_deadline_output_scope_failure_and_stop() {
    let mut f = Fixture::new();
    f.start(-90, true);
    assert!(f.paint("Unknown", view()).is_empty());
    assert!(!f.animating());
    f.now.set(2000);
    f.renderer.fail = true;
    assert_eq!(f.paint("Virtual-1", view()).len(), 1);
    assert!(f.animating());
    assert_eq!(f.renderer.captures, 1);
    let _ = f.paint("Virtual-1", view());
    assert_eq!(f.renderer.captures, 1);
    f.renderer.fail = false;
    assert_eq!(f.paint("Virtual-2", view()).len(), 3);
    assert_eq!(f.renderer.captures, 2);
    assert_eq!(f.paint_count.get(), 1);
    f.node.with(Transition::stop_animating);
    assert!(!f.active());
    assert_eq!(f.retired.get(), 2);
    assert_eq!(f.renderer.dropped.get(), 1);
}
#[test]
fn source_sample_cover_and_curve_match_chromium() {
    let a = Transition::sample_rotation(90, 0.);
    assert_eq!(
        (a.old_degrees, a.new_degrees, a.old_opacity),
        (90., 20., 1.)
    );
    let b = Transition::sample_rotation(90, 1.);
    assert_eq!((b.old_degrees, b.new_degrees, b.old_opacity), (70., 0., 0.));
    assert_eq!(Transition::sample_rotation(-180, 1.).old_degrees, -160.);
    assert_eq!(
        Transition::cover_rect(
            SizeF::new(1920., 1080.),
            90,
            RectF::new(0., 0., 1080., 1920.)
        ),
        RectF::new(-420., 420., 1920., 1080.)
    );
    assert_eq!(
        Transition::cover_rect(SizeF::new(1920., 1080.), 0, RectF::from(view())),
        RectF::from(view())
    );
    assert_eq!(Transition::fast_out_linear_in(0.), 0.);
    assert_eq!(Transition::fast_out_linear_in(1.), 1.);
    assert!((Transition::fast_out_linear_in(0.5) - 0.3248).abs() < 0.001);
    let mut last = 0.;
    for i in 1..=100 {
        let next = Transition::fast_out_linear_in(f64::from(i) / 100.);
        assert!(next >= last);
        last = next;
    }
}
#[test]
fn source_slide_out_moves_per_output_and_capture_defers_retirement() {
    let now = Rc::new(Cell::new(1000));
    let clock = now.clone();
    let scene = Scene::default();
    let node = SlideOutNode::create(Some(Box::new(move || clock.get())));
    let viewport = Rect::new(100, 20, 800, 600);
    node.set_geometry(viewport);
    let node = scene.root().add_child(node).unwrap();
    let retired = Rc::new(Cell::new(0));
    let mut frames = DeskFrames::new();
    frames.insert(
        "A".into(),
        Some(snapshot(1, viewport.size(), retired.clone())),
    );
    frames.insert(
        "B".into(),
        Some(snapshot(2, viewport.size(), retired.clone())),
    );
    let window = Rect::new(200, 100, 300, 200);
    node.with(|n| SlideOutNode::slide_out(n, frames, window, viewport, true));
    let active = || {
        node.with(|n| n.behavior::<SlideOutNode>().unwrap().is_active())
            .unwrap()
    };
    assert!(active());
    let mut r = SnapshotRenderer::default();
    r.set_output_context(OutputRenderContext {
        output_id: "A".into(),
        logical_viewport: viewport,
        ..Default::default()
    });
    now.set(1100);
    node.with(|n| n.render(&mut r));
    // Distance = -(window.right-output.left) = -400, quadratic half-progress is -100.
    assert_eq!(
        r.calls,
        vec![draw(
            1,
            RectF::new(0., 20., 800., 600.),
            PointF::default(),
            0.,
            1.
        )]
    );
    r.calls.clear();
    r.set_output_context(OutputRenderContext {
        output_id: "B".into(),
        logical_viewport: viewport,
        ..Default::default()
    });
    node.with(|n| n.render(&mut r));
    assert_eq!(
        r.calls,
        vec![draw(
            2,
            RectF::new(0., 20., 800., 600.),
            PointF::default(),
            0.,
            1.
        )]
    );
    now.set(1200);
    r.state.capturing = true;
    node.with(|n| n.render(&mut r));
    assert!(active());
    assert_eq!(retired.get(), 0);
    r.state.capturing = false;
    node.with(|n| n.render(&mut r));
    assert!(!active());
    assert_eq!(retired.get(), 2);
}
#[test]
fn source_slide_right_overlapping_and_release() {
    let now = Rc::new(Cell::new(1000));
    let clock = now.clone();
    let scene = Scene::default();
    let node = SlideOutNode::create(Some(Box::new(move || clock.get())));
    let viewport = Rect::new(100, 20, 800, 600);
    node.set_geometry(viewport);
    let node = scene.root().add_child(node).unwrap();
    let retired = Rc::new(Cell::new(0));
    let window = Rect::new(200, 100, 300, 200);
    for (id, time) in [(1, 1000), (2, 1050)] {
        now.set(time);
        let mut frames = DeskFrames::new();
        frames.insert(
            "A".into(),
            Some(snapshot(id, viewport.size(), retired.clone())),
        );
        node.with(|n| SlideOutNode::slide_out(n, frames, window, viewport, false));
    }
    let mut r = SnapshotRenderer::default();
    r.set_output_context(OutputRenderContext {
        output_id: "A".into(),
        logical_viewport: Rect::default(),
        ..Default::default()
    });
    now.set(1100);
    node.with(|n| n.render(&mut r));
    // Source right travel = output.right-window.left = 700.
    assert_eq!(
        r.calls,
        vec![
            draw(
                1,
                RectF::new(275., 20., 800., 600.),
                PointF::default(),
                0.,
                1.
            ),
            draw(
                2,
                RectF::new(143.75, 20., 800., 600.),
                PointF::default(),
                0.,
                1.
            )
        ]
    );
    node.with(NodeView::release_render_resources);
    assert_eq!(retired.get(), 2);
    assert_eq!(node.with(NodeView::content), Some(Content::None));
}

#[test]
fn native_screen_hold_rotation_and_snapshot_crossfade() {
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        texture::PixelFormat,
    };
    use std::cell::RefCell;
    let size = Size::new(64, 48);
    let viewport = Rect::from(size);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context);
    renderer.set_output_context(OutputRenderContext {
        output_id: "A".into(),
        logical_viewport: viewport,
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let scene = Scene::default();
    let now = Rc::new(Cell::new(1000));
    let clock = now.clone();
    let node = Transition::create(Some(Box::new(move || clock.get())));
    node.set_geometry(viewport);
    let node = scene.root().add_child(node).unwrap();
    let mut split = Vec::new();
    for _y in 0..size.height {
        for x in 0..size.width {
            split.extend_from_slice(if x < 32 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
    }
    let outgoing = renderer
        .create_owned_texture(size, &split, size.width * 4, PixelFormat::Rgba8888)
        .unwrap();
    let mut outputs = Outputs::new();
    outputs.insert(
        "A".into(),
        Output {
            outgoing: Some(outgoing),
            degrees: -180,
        },
    );
    node.with(|n| Transition::start(n, outputs, None, Some(Rc::new(|| false)), 1000));
    let held = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(held.pixel(10, 24), 0xff0000ff);
    assert_eq!(held.pixel(54, 24), 0xffff0000);
    assert!(
        !node
            .with(|n| n.behavior::<Transition>().unwrap().is_animating())
            .unwrap()
    );
    let count = Rc::new(Cell::new(0));
    let capture_count = count.clone();
    let outgoing = renderer
        .create_owned_texture(
            size,
            &vec![255; 64 * 48 * 4],
            size.width * 4,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let mut outputs = Outputs::new();
    outputs.insert(
        "A".into(),
        Output {
            outgoing: Some(outgoing),
            degrees: 0,
        },
    );
    node.with(|n| {
        Transition::start(
            n,
            outputs,
            Some(Rc::new(move |r| {
                capture_count.set(capture_count.get() + 1);
                r.fill_rect(
                    viewport,
                    Color {
                        r: 0.,
                        g: 1.,
                        b: 0.,
                        a: 1.,
                    },
                );
            })),
            None,
            1000,
        )
    });
    // Only the real render advances; a capture records the already-composed layers.
    scene.render(&mut renderer);
    assert_eq!(count.get(), 1);
    let start = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(start.pixel(32, 24), 0xffffffff);
    now.set(1125);
    scene.render(&mut renderer);
    let mid = renderer.capture_frame(|r| scene.render(r));
    let sample = Transition::sample_rotation(0, 0.5);
    let want = (sample.old_opacity * 255.).round() as i32;
    let pixel = mid.pixel(32, 24);
    assert!(
        (((pixel >> 16) & 255) as i32 - want).abs() <= 2,
        "{pixel:x} expected red {want}"
    );
    assert_eq!((pixel >> 8) & 255, 255);
    assert!(((pixel & 255) as i32 - want).abs() <= 2);
    assert_eq!(count.get(), 1);
    now.set(1250);
    scene.render(&mut renderer);
    assert!(
        !node
            .with(|n| n.behavior::<Transition>().unwrap().is_active())
            .unwrap()
    );
    renderer.cancel_frame();
}
#[test]
fn native_slide_out_preserves_transparent_window_pixels_and_moves_only_snapshot() {
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        texture::PixelFormat,
    };
    use std::cell::RefCell;
    let size = Size::new(64, 32);
    let viewport = Rect::from(size);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context);
    renderer.set_output_context(OutputRenderContext {
        output_id: "A".into(),
        logical_viewport: viewport,
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let mut scene = Scene::default();
    scene.set_background(BLACK);
    let now = Rc::new(Cell::new(1000));
    let clock = now.clone();
    let node = SlideOutNode::create(Some(Box::new(move || clock.get())));
    node.set_geometry(viewport);
    let node = scene.root().add_child(node).unwrap();
    let window = Rect::new(12, 8, 8, 12);
    let mut pixels = Vec::new();
    for y in 0..size.height {
        for x in 0..size.width {
            pixels.extend_from_slice(
                if window.contains(lawn_toolkit::base::geometry::Point::new(x, y)) {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 0, 0, 0]
                },
            );
        }
    }
    let outgoing = renderer
        .create_owned_texture(size, &pixels, size.width * 4, PixelFormat::Rgba8888)
        .unwrap();
    let mut frames = DeskFrames::new();
    frames.insert("A".into(), Some(outgoing));
    node.with(|n| SlideOutNode::slide_out(n, frames, window, viewport, false));
    let start = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(start.pixel(15, 12), 0xffff0000);
    assert_eq!(start.pixel(27, 12), 0xff000000);
    now.set(1100);
    let mid = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(mid.pixel(15, 12), 0xff000000);
    assert_eq!(mid.pixel(28, 12), 0xffff0000);
    now.set(1200);
    scene.render(&mut renderer);
    assert!(
        !node
            .with(|n| n.behavior::<SlideOutNode>().unwrap().is_active())
            .unwrap()
    );
    renderer.cancel_frame();
}
