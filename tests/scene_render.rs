// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! SceneNode drawing-order and material tests from tests/scene_test.cpp.
//! A recording Renderer implements the original fake renderer approach;
//! these are dispatch/geometry checks, not GPU pixel tests.
use lawn_compositor::{
    render::{
        color_description::{ColorDescription, ColorTransfer},
        output_render_context::OutputRenderContext,
        presentation::{PresentationContent, PresentationSubmission},
        renderer::{Color, RenderState, Renderer},
        rounded_shape::RoundedShape,
        texture::{Texture, TextureMetadata},
    },
    scene::{
        node::{Content, Node, NodeView},
        node_behavior::{ColorNode, NodeBehavior, TextureNode},
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, Size, SizeF},
    transform::AffineTransform,
};
use std::{cell::Cell, rc::Rc};

#[derive(Debug, PartialEq)]
enum Draw {
    Clear(Color),
    Fill(Rect, Color),
    Texture(Rect, f32),
}
#[derive(Default)]
struct RecordingRenderer {
    state: RenderState,
    log: Vec<Draw>,
    viewport: Size,
}
impl Renderer for RecordingRenderer {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        self.viewport
    }
    fn clear(&mut self, color: Color) {
        self.log.push(Draw::Clear(color));
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.log.push(Draw::Fill(rect, color));
    }
    fn draw_texture(&mut self, _: &dyn Texture, target: Rect, alpha: f32) {
        self.log.push(Draw::Texture(target, alpha));
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        _: &AffineTransform,
    ) {
        self.draw_texture(texture, target, alpha);
    }
}

struct NamedNode {
    tag: u32,
    occludes: bool,
}
impl NodeBehavior for NamedNode {
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, _: Rect) {
        renderer.fill_rect(Rect::new(self.tag as i32, 0, 1, 1), Color::default());
    }
    fn occludes_output(&self, _: &NodeView, _: &dyn Renderer) -> bool {
        self.occludes
    }
}
fn named(tag: u32) -> Node {
    Node::with_behavior(
        format!("{tag}"),
        Rc::new(NamedNode {
            tag,
            occludes: false,
        }),
    )
}
fn tags(renderer: &RecordingRenderer) -> Vec<u32> {
    renderer
        .log
        .iter()
        .filter_map(|call| {
            if let Draw::Fill(rect, _) = call {
                Some(rect.x() as u32)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn draw_order_and_raise_lower_and_visibility() {
    let root = Node::default();
    let first = named(1);
    first.add_child(named(2)).unwrap();
    let first = root.add_child(first).unwrap();
    let second = root.add_child(named(3)).unwrap();
    let mut renderer = RecordingRenderer::default();
    root.render(&mut renderer);
    assert_eq!(tags(&renderer), [1, 2, 3]);
    renderer.log.clear();
    root.raise(&first);
    root.render(&mut renderer);
    assert_eq!(tags(&renderer), [3, 1, 2]);
    renderer.log.clear();
    root.lower(&first);
    second.with(|node| node.set_visible(false));
    root.render(&mut renderer);
    assert_eq!(tags(&renderer), [1, 2]);
}

#[test]
fn capture_skips_excluded_subtree_and_preserves_split() {
    let root = named(1);
    root.set_children_below_parent(1);
    root.add_child(named(2)).unwrap();
    let overlay = named(3);
    overlay.add_child(named(4)).unwrap();
    overlay.set_excluded_from_capture(true);
    root.add_child(overlay).unwrap();
    root.add_child(named(5)).unwrap();
    let mut renderer = RecordingRenderer::default();
    root.render(&mut renderer);
    assert_eq!(tags(&renderer), [2, 1, 3, 4, 5]);
    renderer.log.clear();
    root.render_for_capture(&mut renderer);
    assert_eq!(tags(&renderer), [2, 1, 5]);
}

#[test]
fn clear_before_tree_and_color_node_fills_absolute_geometry() {
    let mut scene = Scene::default();
    scene.set_size(Size::new(640, 480));
    assert_eq!(scene.size(), Size::new(640, 480));
    assert_eq!(scene.root().geometry(), Rect::new(0, 0, 640, 480));
    let background = Color {
        r: 0.1,
        g: 0.2,
        b: 0.3,
        a: 1.0,
    };
    scene.set_background(background);
    let parent = Node::default();
    parent.set_geometry(Rect::new(30, 40, 400, 300));
    let color = Color {
        r: 1.0,
        g: 0.5,
        b: 0.25,
        a: 1.0,
    };
    let child = ColorNode::create(color, "color");
    child.set_geometry(Rect::new(5, 5, 100, 100));
    let child = parent.add_child(child).unwrap();
    scene.root().add_child(parent).unwrap();
    let mut renderer = RecordingRenderer::default();
    scene.draw_tree(&mut renderer);
    assert_eq!(
        renderer.log,
        [
            Draw::Clear(background),
            Draw::Fill(Rect::new(35, 45, 100, 100), color)
        ]
    );
    let revision = child.with(NodeView::revision).unwrap();
    child.with(|node| {
        assert!(ColorNode::set_color(node, color));
    });
    assert_eq!(child.with(NodeView::revision), Some(revision));
    assert_eq!(child.with(NodeView::content), Some(Content::Opaque));
    child.with(|node| {
        ColorNode::set_color(node, Color { a: 0.5, ..color });
    });
    assert_eq!(child.with(NodeView::content), Some(Content::Translucent));
    child.with(|node| {
        ColorNode::set_color(node, Color { a: 0.0, ..color });
    });
    assert_eq!(child.with(NodeView::content), Some(Content::None));
}

#[test]
fn empty_clipped_and_opacity_scaled_color_draws() {
    let node = ColorNode::create(
        Color {
            r: 1.,
            g: 0.5,
            b: 0.25,
            a: 1.0,
        },
        "",
    );
    node.set_geometry(Rect::new(10, 10, 0, 50));
    let mut renderer = RecordingRenderer::default();
    node.render(&mut renderer);
    assert!(renderer.log.is_empty());
    node.set_geometry(Rect::new(10, 10, 20, 50));
    renderer.state.paint_clip = Some(Rect::new(0, 0, 5, 5));
    node.render(&mut renderer);
    assert!(renderer.log.is_empty());
    renderer.state.paint_clip = None;
    renderer.state.opacity_scale = 0.5;
    node.render(&mut renderer);
    assert_eq!(
        renderer.log,
        [Draw::Fill(
            node.geometry(),
            Color {
                r: 1.,
                g: 0.5,
                b: 0.25,
                a: 0.5
            }
        )]
    );
    renderer.log.clear();
    renderer.state.overwrite_opaque = true;
    node.render(&mut renderer);
    assert_eq!(
        renderer.log,
        [Draw::Fill(
            node.geometry(),
            Color {
                r: 0.5,
                g: 0.25,
                b: 0.125,
                a: 1.0
            }
        )]
    );
}

#[derive(Default)]
struct TestTexture(TextureMetadata);
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.0
    }
    fn size(&self) -> Size {
        Size::new(64, 64)
    }
}
#[test]
fn texture_node_draws_with_alpha_and_does_not_retain_texture() {
    let texture: Rc<dyn Texture> = Rc::new(TestTexture::default());
    let node = TextureNode::create(Some(&texture), "");
    node.set_geometry(Rect::new(4, 8, 64, 64));
    assert!(TextureNode::set_alpha(&node, 0.5));
    let mut renderer = RecordingRenderer::default();
    node.render(&mut renderer);
    assert_eq!(renderer.log, [Draw::Texture(Rect::new(4, 8, 64, 64), 0.5)]);
    assert_eq!(node.content(), Content::Translucent);
    renderer.log.clear();
    let revision = node.revision();
    TextureNode::set_texture(&node, Some(&texture));
    assert_ne!(node.revision(), revision);
    drop(texture);
    assert_eq!(node.content(), Content::None);
    node.render(&mut renderer);
    assert!(renderer.log.is_empty());
    let none = TextureNode::create(None, "");
    none.set_geometry(Rect::new(0, 0, 10, 10));
    none.render(&mut renderer);
    assert!(renderer.log.is_empty());
}

#[test]
fn occluding_child_skips_below_and_avoids_unneeded_clear() {
    let scene = Scene::default();
    scene.root().add_child(named(1)).unwrap();
    let cover = Node::with_behavior(
        "cover",
        Rc::new(NamedNode {
            tag: 2,
            occludes: true,
        }),
    );
    scene.root().add_child(cover).unwrap();
    scene.root().add_child(named(3)).unwrap();
    let mut renderer = RecordingRenderer::default();
    scene.draw_tree(&mut renderer);
    assert_eq!(tags(&renderer), [2, 3]);
    assert!(
        renderer
            .log
            .iter()
            .all(|call| !matches!(call, Draw::Clear(_)))
    );
}

struct MappedBehavior;
impl NodeBehavior for MappedBehavior {
    fn paints_subtree(&self) -> bool {
        true
    }
    fn absolute_paint_bounds(&self, _: &NodeView) -> Rect {
        Rect::new(0, 0, 190, 90)
    }
}
#[test]
fn scene_color_tags_include_hidden_and_animation_destinations() {
    let scene = Scene::default();
    scene.set_size(Size::new(300, 100));
    let group = Node::with_behavior("animation", Rc::new(MappedBehavior));
    group.set_geometry(Rect::new(0, 0, 190, 90));
    let child = Node::default();
    child.set_geometry(Rect::new(135, 0, 50, 50));
    child.set_color_tagged(true);
    child.set_visible(false);
    let child = group.add_child(child).unwrap();
    scene.root().add_child(group).unwrap();
    assert!(scene.has_color_managed_content(Rect::default()));
    assert!(scene.has_color_managed_content(Rect::new(0, 0, 100, 100)));
    assert!(scene.has_color_managed_content(Rect::new(100, 0, 100, 100)));
    assert!(!scene.has_color_managed_content(Rect::new(200, 0, 100, 100)));
    assert!(scene.requires_full_repaint(Rect::new(0, 0, 100, 100)));
    assert!(!scene.requires_full_repaint(Rect::new(200, 0, 100, 100)));
    child.with(|n| n.set_color_tagged(false));
    assert!(!scene.has_color_managed_content(Rect::default()));
}

struct Retiring {
    retired: Cell<bool>,
    released: Cell<bool>,
}
impl NodeBehavior for Retiring {
    fn is_retired(&self) -> bool {
        self.retired.get()
    }
    fn finish_retiring(&self, _: &NodeView) {
        self.retired.set(true);
    }
    fn release_render_resources(&self, _: &NodeView) {
        self.released.set(true);
    }
}
#[test]
fn retirement_releases_render_resources_and_collects_only_retired() {
    let scene = Scene::default();
    let behavior = Rc::new(Retiring {
        retired: Cell::new(false),
        released: Cell::new(false),
    });
    let retiring = scene
        .root()
        .add_child(Node::with_behavior("closing", behavior.clone()))
        .unwrap();
    let other = scene.root().add_child(Node::default()).unwrap();
    scene.root().release_render_resources();
    assert!(behavior.released.get());
    scene.retire_closing();
    assert!(!retiring.is_alive());
    assert_eq!(scene.root().children(), [other]);
}

#[test]
fn renderer_state_aligns_output_pixels_and_records_only_visible_content() {
    let mut renderer = RecordingRenderer {
        viewport: Size::new(200, 100),
        ..Default::default()
    };
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::new(10, 20, 100, 50),
        scale: 2.0,
        ..Default::default()
    });
    assert_eq!(renderer.state.raster_scale(), 2.0);
    assert_eq!(
        renderer.state.pixel_aligned(PointF::new(10.24, 20.26)),
        PointF::new(10.0, 20.5)
    );
    let logical = RectF::new(10.2, 20.2, 1.6, 1.6);
    assert_eq!(
        renderer.state.pixels_inside(logical),
        RectF::new(10.5, 20.5, 1.0, 1.0)
    );
    assert_eq!(
        renderer.state.pixels_around(logical),
        RectF::new(10., 20., 2., 2.)
    );
    let shape = RoundedShape::default();
    renderer.push_excluded_rounded_clip(shape);
    assert!(renderer.state.rounded_clips()[0].excluded);
    renderer.pop_rounded_clip();
    renderer.pop_rounded_clip();
    assert!(renderer.state.rounded_clips().is_empty());
    renderer.state.presentation_submission = Some(PresentationSubmission::default());
    let inside = Rc::new(PresentationContent::default());
    let outside = Rc::new(PresentationContent::default());
    renderer.record_presentation(Some(&inside), Rect::new(10, 20, 1, 1));
    renderer.record_presentation(Some(&outside), Rect::new(0, 0, 1, 1));
    let s = renderer.state.presentation_submission.as_ref().unwrap();
    assert!(s.contains(Some(&inside)));
    assert!(!s.contains(Some(&outside)));
    let prior = ColorDescription {
        transfer: ColorTransfer::Linear,
        ..Default::default()
    };
    renderer.state.set_source_color_description(prior);
    assert_eq!(renderer.state.source_color_description(), prior);
}

#[test]
fn original_rounded_shape_containment_and_stretched_geometry() {
    use lawn_compositor::render::rounded_shape::{
        continuous_corner_extent, set_continuous_corners,
    };
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            set_continuous_corners(true);
        }
    }
    let _restore = Restore;
    let shape = RoundedShape {
        bounds: RectF::new(0., 0., 100., 80.),
        radius: 20.,
        ..Default::default()
    };
    let stretched = RoundedShape {
        bounds: RectF::new(10., 20., 200., 40.),
        radius: 20.,
        radius_scale: SizeF::new(2., 0.5),
        ..Default::default()
    };
    set_continuous_corners(true);
    for (point, expected) in [
        (PointF::new(20., 0.), false),
        (PointF::new(30., 0.), true),
        (PointF::new(6., 6.), false),
        (PointF::new(7., 7.), true),
        (PointF::new(93., 7.), true),
        (PointF::new(7., 73.), true),
        (PointF::new(93., 73.), true),
    ] {
        assert_eq!(shape.contains(point), expected);
    }
    assert_eq!(continuous_corner_extent(10., 40.), 15.);
    assert_eq!(continuous_corner_extent(10., 12.), 12.);
    let tooltip = RoundedShape {
        bounds: RectF::new(0., 0., 80., 24.),
        radius: 10.,
        ..Default::default()
    };
    assert!(!tooltip.contains(PointF::new(13., 0.)));
    assert!(tooltip.contains(PointF::new(15., 0.)));
    let square = RoundedShape {
        bounds: RectF::new(0., 0., 20., 20.),
        radius: 10.,
        ..Default::default()
    };
    assert!(square.contains(PointF::new(2.5, 2.5)));
    assert!(!square.contains(PointF::new(1.5, 1.5)));
    assert!(square.distance(PointF::new(2.5, 2.5)) < 0.);
    assert!(square.distance(PointF::new(1.5, 1.5)) > 0.);
    for continuous in [true, false] {
        set_continuous_corners(continuous);
        for y in 0..=80 {
            for x in 0..=100 {
                assert_eq!(
                    shape.contains(PointF::new(f64::from(x), f64::from(y))),
                    stretched.contains(PointF::new(
                        10. + f64::from(x) * 2.,
                        20. + f64::from(y) * 0.5
                    ))
                );
            }
        }
    }
    assert!(shape.contains(PointF::new(20., 0.)));
    assert!(!shape.contains(PointF::new(19., 0.)));
    assert!(!shape.contains(PointF::new(5., 5.)));
    assert!(shape.contains(PointF::new(6., 6.)));
    let no_radius = RoundedShape {
        radius: 0.,
        ..shape
    };
    assert!(no_radius.contains(PointF::new(0., 0.)));
    assert!(!no_radius.contains(PointF::new(-1., 0.)));
}

struct SplitBody;
impl NodeBehavior for SplitBody {
    fn paint_backdrop(&self, _: &NodeView, renderer: &mut dyn Renderer, _: Rect) {
        renderer.fill_rect(Rect::new(10, 0, 1, 1), Color::default());
    }
    fn paint_over_children_below(&self, _: &NodeView, renderer: &mut dyn Renderer, _: Rect) {
        renderer.fill_rect(Rect::new(11, 0, 1, 1), Color::default());
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, _: Rect) {
        renderer.fill_rect(Rect::new(12, 0, 1, 1), Color::default());
    }
}
struct RetainedSiblings;
impl NodeBehavior for RetainedSiblings {
    fn render_siblings_below(
        &self,
        node: &NodeView,
        renderer: &mut dyn Renderer,
        begin: usize,
        end: usize,
    ) -> bool {
        node.parent().unwrap().with(|parent| {
            for child in &parent.children()[begin..end] {
                child.with(|sibling| sibling.render(renderer));
            }
        });
        renderer.fill_rect(Rect::new(20, 0, 1, 1), Color::default());
        true
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, _: Rect) {
        renderer.fill_rect(Rect::new(21, 0, 1, 1), Color::default());
    }
}
#[test]
fn backdrop_split_and_retained_siblings_follow_original_order() {
    let root = Node::with_behavior("body", Rc::new(SplitBody));
    root.set_children_below_parent(1);
    root.add_child(named(1)).unwrap();
    root.add_child(named(2)).unwrap();
    root.add_child(Node::with_behavior("retained", Rc::new(RetainedSiblings)))
        .unwrap();
    root.add_child(named(3)).unwrap();
    let mut renderer = RecordingRenderer::default();
    root.render(&mut renderer);
    assert_eq!(tags(&renderer), [10, 1, 11, 12, 2, 20, 21, 3]);
}

#[test]
fn renderer_original_grid_and_crossfade_fallback_draws() {
    let texture = TestTexture::default();
    let mut renderer = RecordingRenderer::default();
    renderer.draw_texture_grid(
        &texture,
        &[
            PointF::new(3.2, 4.4),
            PointF::new(10.1, 8.7),
            PointF::new(2.1, 12.0),
        ],
        1,
        1,
        0.8,
    );
    assert_eq!(renderer.log, [Draw::Texture(Rect::new(2, 4, 9, 8), 0.8)]);
    renderer.log.clear();
    renderer.draw_texture_grid(&texture, &[], 1, 1, 1.0);
    assert!(renderer.log.is_empty());
    renderer.draw_cross_fade(
        &texture,
        RectF::new(0., 0., 5., 5.),
        &texture,
        RectF::new(10., 10., 5., 5.),
        0.25,
        0.8,
    );
    assert_eq!(
        renderer.log,
        [
            Draw::Texture(Rect::new(10, 10, 5, 5), 0.8),
            Draw::Texture(Rect::new(0, 0, 5, 5), 0.8 * 0.75)
        ]
    );
}

#[test]
fn hidden_unanimated_color_tags_do_not_choose_the_output_hdr_path() {
    let scene = Scene::default();
    scene.set_size(Size::new(300, 100));
    let parent = Node::default();
    parent.set_geometry(Rect::new(0, 0, 140, 100));
    parent.set_visible(false);
    let child = Node::default();
    child.set_geometry(Rect::new(30, 20, 50, 60));
    child.set_color_tagged(true);
    let child = parent.add_child(child).unwrap();
    let parent = scene.root().add_child(parent).unwrap();
    let left = Rect::new(0, 0, 150, 100);
    let right = Rect::new(150, 0, 150, 100);
    assert!(!scene.has_color_managed_content(left));
    parent.with(|node| node.set_visible(true));
    assert!(scene.has_color_managed_content(left));
    assert!(!scene.has_color_managed_content(right));
    child.with(|node| node.set_visible(false));
    assert!(!scene.has_color_managed_content(left));
}
