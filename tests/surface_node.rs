// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original SurfaceNode scene/color/glass contracts with recording renderer.
use lawn_compositor::{
    render::{
        color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
        glass::{BackdropItem, GlassParams},
        output_render_context::OutputRenderContext,
        presentation::{PresentationContent, PresentationSubmission},
        renderer::{Color, RenderState, Renderer},
        rounded_shape::RoundedShape,
        sync_fence::SyncFence,
        texture::{Texture, TextureMetadata},
    },
    scene::{
        node::Content,
        node_behavior::ColorNode,
        scene::Scene,
        surface_node::{Blur, SubsurfaceBlur, SurfaceNode, SurfaceTexture},
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::path::Path,
};
use std::rc::Rc;

#[derive(Default)]
struct TestTexture(TextureMetadata);
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.0
    }
    fn size(&self) -> Size {
        Size::new(100, 80)
    }
}
fn texture() -> Rc<dyn Texture> {
    Rc::new(TestTexture::default())
}

#[derive(Debug, PartialEq)]
enum Call {
    Wait,
    Draw(Rect, f32, ColorDescription),
    Blur(Rect, u64),
    Items(Rect, Vec<BackdropItem>, u64),
    Fill,
    Clip(RectF),
    Pop,
}
#[derive(Default)]
struct Recorder {
    state: RenderState,
    calls: Vec<Call>,
}
impl Renderer for Recorder {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        Size::new(800, 600)
    }
    fn clear(&mut self, _: Color) {}
    fn fill_rect(&mut self, _: Rect, _: Color) {
        self.calls.push(Call::Fill);
    }
    fn draw_texture(&mut self, _: &dyn Texture, rect: Rect, alpha: f32) {
        self.calls.push(Call::Draw(
            rect,
            alpha,
            self.state.source_color_description(),
        ));
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        rect: Rect,
        alpha: f32,
        _: &AffineTransform,
    ) {
        self.draw_texture(texture, rect, alpha);
    }
    fn wait_fence(&mut self, _: &SyncFence) -> bool {
        self.calls.push(Call::Wait);
        true
    }
    fn draw_background_blur(
        &mut self,
        bounds: Rect,
        _: i32,
        _: Rect,
        _: &GlassParams,
        _: &Path,
        owner: u64,
    ) {
        self.calls.push(Call::Blur(bounds, owner));
    }
    fn draw_background_blur_items(
        &mut self,
        bounds: Rect,
        items: &[BackdropItem],
        _: Rect,
        _: &GlassParams,
        owner: u64,
    ) {
        self.calls.push(Call::Items(bounds, items.to_vec(), owner));
    }
    fn push_rounded_clip(&mut self, shape: RoundedShape) {
        self.calls.push(Call::Clip(shape.bounds));
    }
    fn pop_rounded_clip(&mut self) {
        self.calls.push(Call::Pop);
    }
}
const PQ: ColorDescription = ColorDescription {
    primaries: ColorPrimaries::Bt2020,
    transfer: ColorTransfer::Pq,
    max_cll: 0,
    max_fall: 0,
    mastering_max: 0,
    reference_white: 0,
};

#[test]
fn shared_texture_color_tag_does_not_leak_across_draws() {
    let shared = texture();
    let hdr = SurfaceNode::create("hdr");
    let sdr = SurfaceNode::create("sdr");
    let prior = ColorDescription {
        transfer: ColorTransfer::Linear,
        ..Default::default()
    };
    for node in [&hdr, &sdr] {
        node.set_geometry(Rect::new(0, 0, 1, 1));
        SurfaceNode::set_texture(node, Some(SurfaceTexture::Texture(shared.clone())));
    }
    SurfaceNode::set_color_description(&hdr, PQ);
    let mut renderer = Recorder::default();
    renderer.state.set_source_color_description(prior);
    hdr.render(&mut renderer);
    sdr.render(&mut renderer);
    assert_eq!(
        renderer.calls,
        [
            Call::Wait,
            Call::Draw(hdr.geometry(), 1.0, PQ),
            Call::Wait,
            Call::Draw(sdr.geometry(), 1.0, ColorDescription::default())
        ]
    );
    assert_eq!(renderer.state.source_color_description(), prior);
    assert!(hdr.has_non_default_color_description());
    assert!(!sdr.has_non_default_color_description());
}

#[test]
fn content_glass_spans_visible_lenses_and_repaints_old_new_bounds() {
    let node = SurfaceNode::create("");
    let item = BackdropItem {
        rect: RectF::new(10., 4., 29., 19.),
        radius: 9.5,
        ..Default::default()
    };
    let s = node.behavior::<SurfaceNode>().unwrap();
    SurfaceNode::set_content_glass(&node, &[item.clone()], GlassParams::default());
    assert!(s.reads_content_glass());
    assert_eq!(s.content_glass().rect, Rect::new(10, 4, 29, 19));
    let previous = node.content_revision();
    let new = BackdropItem {
        rect: RectF::new(50., 10., 30., 20.),
        clip: RectF::new(55., 10., 25., 20.),
        ..item.clone()
    };
    SurfaceNode::set_content_glass(&node, &[new], GlassParams::default());
    assert_eq!(s.content_glass().rect, Rect::new(55, 10, 25, 20));
    assert_eq!(
        node.damage_since(previous),
        Region::from_rects(&[Rect::new(10, 4, 29, 19), Rect::new(55, 10, 25, 20)])
    );
    SurfaceNode::set_content_glass(
        &node,
        &[BackdropItem {
            opacity: 0.,
            ..item
        }],
        GlassParams::default(),
    );
    assert!(!s.reads_content_glass());
    assert!(s.content_glass().rect.is_empty());
}

#[test]
fn material_only_background_change_reuses_capture_but_sigma_change_resamples() {
    let node = SurfaceNode::create("");
    let mut blur = Blur {
        rect: Rect::new(10, 20, 100, 80),
        radius: 12,
        glass: GlassParams {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    SurfaceNode::set_background_blur(&node, blur.clone());
    let revision = node.revision();
    let content = node.content_revision();
    blur.glass.tint_alpha = 0.3;
    SurfaceNode::set_background_blur(&node, blur.clone());
    assert_eq!(node.revision(), revision);
    assert_eq!(node.damage_since(content), Region::from(blur.rect));
    blur.glass.blur_sigma = 3.0;
    SurfaceNode::set_background_blur(&node, blur);
    assert_ne!(node.revision(), revision);
}

#[test]
fn backdrop_then_subsurface_then_own_content_and_glass_order() {
    let node = SurfaceNode::create("surface");
    node.set_geometry(Rect::new(100, 50, 100, 80));
    SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(texture())));
    node.set_children_below_parent(1);
    let below = ColorNode::create(Color::default(), "below");
    below.set_geometry(Rect::new(0, 0, 20, 20));
    node.add_child(below).unwrap();
    SurfaceNode::set_background_blur(
        &node,
        Blur {
            rect: Rect::new(0, 0, 100, 80),
            ..Default::default()
        },
    );
    SurfaceNode::set_subsurface_blur(
        &node,
        SubsurfaceBlur {
            rect: Rect::new(5, 5, 50, 50),
            ..Default::default()
        },
    );
    let item = BackdropItem {
        rect: RectF::new(10., 4., 20., 20.),
        clip: RectF::new(10., 4., 20., 20.),
        ..Default::default()
    };
    SurfaceNode::set_content_glass(&node, &[item.clone()], GlassParams::default());
    let s = node.behavior::<SurfaceNode>().unwrap();
    let mut renderer = Recorder::default();
    node.render(&mut renderer);
    let mut translated = item;
    translated.rect = translated.rect.translated(100., 50.);
    translated.clip = translated.clip.translated(100., 50.);
    assert_eq!(
        renderer.calls,
        [
            Call::Blur(Rect::new(100, 50, 100, 80), node.damage_id().value()),
            Call::Fill,
            Call::Blur(Rect::new(105, 55, 50, 50), s.subsurface_blur_id()),
            Call::Wait,
            Call::Draw(node.geometry(), 1.0, ColorDescription::default()),
            Call::Items(
                Rect::new(110, 54, 20, 20),
                vec![translated.clone()],
                s.content_glass_id()
            )
        ]
    );
    renderer.calls.clear();
    renderer.state.suppress_background_blur = true;
    node.render(&mut renderer);
    assert_eq!(
        renderer.calls,
        [
            Call::Fill,
            Call::Blur(Rect::new(105, 55, 50, 50), 0),
            Call::Wait,
            Call::Draw(node.geometry(), 1.0, ColorDescription::default()),
            Call::Items(Rect::new(110, 54, 20, 20), vec![translated], 0)
        ]
    );
}

#[test]
fn opacity_shape_and_texture_metadata_match_surface_contract() {
    let node = SurfaceNode::create("");
    node.set_geometry(Rect::new(30, 40, 100, 80));
    let tex = texture();
    SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(tex.clone())));
    SurfaceNode::set_opaque(&node, true);
    assert!(tex.metadata().content_opaque.get());
    assert_eq!(node.content(), Content::Opaque);
    SurfaceNode::set_content_shape(&node, Some(Region::from(Rect::new(5, 6, 30, 20))));
    assert_eq!(node.content(), Content::Translucent);
    SurfaceNode::set_alpha(&node, 0.5);
    let mut renderer = Recorder::default();
    renderer.state.opacity_scale = 0.8;
    node.render(&mut renderer);
    assert_eq!(
        renderer.calls,
        [
            Call::Wait,
            Call::Clip(RectF::new(35., 46., 30., 20.)),
            Call::Draw(node.geometry(), 0.5 * 0.8, ColorDescription::default()),
            Call::Pop
        ]
    );
    SurfaceNode::set_opaque(&node, false);
    assert!(!tex.metadata().content_opaque.get());
    assert!(SurfaceNode::take_texture(&node).is_some());
    assert_eq!(node.content(), Content::None);
}

#[test]
fn clipped_surface_records_presentation_and_overlay_skips_composition_except_capture() {
    let node = SurfaceNode::create("");
    node.set_geometry(Rect::new(100, 50, 100, 80));
    SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(texture())));
    let s = node.behavior::<SurfaceNode>().unwrap();
    let content = Rc::new(PresentationContent::default());
    s.set_presentation_content(Some(content.clone()));
    let mut renderer = Recorder::default();
    renderer.state.set_output_context(OutputRenderContext {
        logical_viewport: Rect::new(0, 0, 800, 600),
        ..Default::default()
    });
    renderer.state.presentation_submission = Some(PresentationSubmission::default());
    renderer.state.paint_clip = Some(Rect::new(0, 0, 10, 10));
    node.render(&mut renderer);
    assert!(renderer.calls.is_empty());
    assert!(
        renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );
    renderer.state.paint_clip = None;
    node.set_promoted_to_overlay(true);
    node.render(&mut renderer);
    assert!(renderer.calls.is_empty());
    renderer.state.capturing = true;
    node.render(&mut renderer);
    assert_eq!(
        renderer.calls,
        [
            Call::Wait,
            Call::Draw(node.geometry(), 1.0, ColorDescription::default())
        ]
    );
}

#[test]
fn scene_color_managed_content_tracks_actual_surface_node_and_hidden() {
    let scene = Scene::default();
    scene.set_size(Size::new(200, 100));
    let node = SurfaceNode::create("PQ");
    node.set_geometry(Rect::new(100, 0, 100, 100));
    let reference = scene.root().add_child(node).unwrap();
    assert!(!scene.has_color_managed_content(Rect::default()));
    reference.with(|n| SurfaceNode::set_color_description(n, PQ));
    assert!(scene.has_color_managed_content(Rect::default()));
    assert!(scene.has_color_managed_content(Rect::new(100, 0, 100, 100)));
    assert!(!scene.has_color_managed_content(Rect::new(0, 0, 100, 100)));
    reference.with(|n| n.set_visible(false));
    // A hidden ordinary node cannot influence output promotion or HDR.
    assert!(!scene.has_color_managed_content(Rect::default()));
    reference.with(|n| n.set_visible(true));
    assert!(scene.has_color_managed_content(Rect::default()));
    reference.with(|n| SurfaceNode::set_color_description(n, ColorDescription::default()));
    assert!(!scene.has_color_managed_content(Rect::default()));
}

#[test]
fn window_hidden_surface_draws_only_for_reveal_capture() {
    let node = SurfaceNode::create("");
    node.set_geometry(Rect::new(0, 0, 100, 80));
    SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(texture())));
    node.set_visible(false);
    let s = node.behavior::<SurfaceNode>().unwrap();
    s.set_hidden_with_window(true);
    let mut renderer = Recorder::default();
    node.render(&mut renderer);
    assert!(renderer.calls.is_empty());
    renderer.state.reveal_hidden_surfaces = true;
    node.render(&mut renderer);
    assert_eq!(
        renderer.calls,
        [
            Call::Wait,
            Call::Draw(node.geometry(), 1.0, ColorDescription::default())
        ]
    );
}
