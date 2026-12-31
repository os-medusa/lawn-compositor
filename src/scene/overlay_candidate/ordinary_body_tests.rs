// SPDX-License-Identifier: BSD-3-Clause

use super::*;
use crate::{
    compositor::{
        dmabuf_buffer::{DmaBufBuffer, PreparedSample},
        surface::SurfaceBuffer,
    },
    render::{
        dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats, DmaBufPlane},
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::{PixelFormat, Texture},
    },
    scene::{
        node::Node,
        node_behavior::{ColorNode, TextureNode},
        surface_node::SurfaceTexture,
    },
};
use smithay::backend::allocator::Fourcc;
use std::{cell::RefCell, fs::File};

const PIXELS: Size = Size::new(320, 120);
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};

fn viewport() -> Rect {
    Rect::new(-202, 0, 256, 96)
}
fn renderer() -> EglRenderer {
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, PIXELS).unwrap(),
    ));
    let mut r = EglRenderer::new(ctx);
    r.set_output_context(OutputRenderContext {
        logical_viewport: viewport(),
        native_target_size: PIXELS,
        scale: 1.25,
        ..Default::default()
    });
    assert!(r.begin_frame(target));
    r
}
fn texture(r: &mut EglRenderer, size: Size, rgba: [u8; 4]) -> Box<dyn Texture> {
    r.uploader()
        .create(
            size,
            &rgba.repeat((size.width * size.height) as usize),
            4 * size.width,
            PixelFormat::Rgba8888,
        )
        .unwrap()
}
// Only the native import is simulated. Composition actually draws this same
// GL texture; the public plane path uses the committed buffer attributes.
struct Import(DmaBufFormats, Option<Box<dyn Texture>>);
impl DmaBufDevice for Import {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.0
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        0
    }
    fn import_dma_buf(&mut self, _: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        self.1.take()
    }
}
fn plane(r: &mut EglRenderer, root: &NodeView, x: i32, rgba: [u8; 4]) -> NodeRef {
    let size = Size::new(10, 30);
    let attrs = DmaBufAttributes::new(
        size,
        Fourcc::Xrgb8888 as u32,
        0,
        false,
        vec![DmaBufPlane {
            fd: File::open("/dev/null").unwrap().into(),
            offset: 0,
            stride: 40,
        }],
    );
    let mut device = Import(DmaBufFormats::default(), Some(texture(r, size, rgba)));
    let buffer: Rc<dyn SurfaceBuffer> =
        Rc::new(DmaBufBuffer::create(Some(&mut device), attrs).unwrap());
    let n = SurfaceNode::create("plane");
    n.set_geometry(Rect::new(x, 24, 8, 24));
    SurfaceNode::set_opaque(&n, true);
    n.behavior::<SurfaceNode>()
        .unwrap()
        .commit_buffer(Some(buffer.clone()));
    SurfaceNode::set_texture(
        &n,
        Some(SurfaceTexture::Imported(
            PreparedSample::new(&buffer, Rc::new(SyncFence::default())).unwrap(),
        )),
    );
    root.add_child(n).unwrap()
}

fn assert_plans(root: &NodeView, plane: &NodeRef, eligible: bool) {
    let projected = propose_overlays_in_viewport(root, viewport(), PIXELS, 1, 1.25);
    let walked = propose_in_viewport::<false>(root, viewport(), PIXELS, 1, 1.25);
    for result in [projected, walked] {
        assert!(result.primary.is_none());
        assert_eq!(
            result.overlays.first().map(|c| &c.node),
            eligible.then_some(plane)
        );
    }
}

#[test]
fn touching_masks_do_not_erase_ordinary_color_or_texture_writes() {
    let mut r = renderer();
    let white: Rc<dyn Texture> = texture(&mut r, Size::new(1, 1), [255; 4]).into();
    for textured in [false, true] {
        let root = Node::default();
        let video = plane(&mut r, &root, -138, [255, 0, 0, 255]);
        let group = Node::default();
        let nested = Node::default();
        let left = Rect::new(-142, 10, 6, 40);
        let right = Rect::new(-136, 10, 40, 40);
        assert!(!left.intersects(right));
        group.set_overview_presentation(Some(left), false);
        nested.set_overview_presentation(Some(right), false);
        let body = if textured {
            TextureNode::create(Some(&white), "texture")
        } else {
            ColorNode::create(WHITE, "color")
        };
        let geometry = Rect::new(-142, 16, 24, 32);
        body.set_geometry(geometry);
        let body = nested.add_child(body).unwrap();
        group.add_child(nested).unwrap();
        let group = root.add_child(group).unwrap();
        let pixel = |r: &mut EglRenderer| {
            r.capture_frame(|r| {
                r.clear(Color::default());
                root.render(r)
            })
            .pixel(82, 40)
        };
        group.with(|n| n.set_visible(false));
        let lower = pixel(&mut r);
        assert_eq!(lower, 0xffff0000);
        group.with(|n| n.set_visible(true));
        let edge = pixel(&mut r);
        assert_ne!(
            edge, lower,
            "masked foreground must actually change the lower plane"
        );
        assert_ne!(
            edge, 0xffffffff,
            "the shader mask leaves fractional coverage"
        );
        assert_plans(&root, &video, false);

        root.lower(&group);
        assert_eq!(pixel(&mut r), lower);
        assert_plans(&root, &video, true);
        root.raise(&group);
        body.with(|n| n.set_geometry(Rect::new(-100, 16, 24, 32)));
        assert_eq!(pixel(&mut r), lower);
        assert_plans(&root, &video, true);
        body.with(|n| n.set_geometry(geometry));
        group.with(|n| n.set_overview_presentation(Some(Rect::new(-240, 8, 8, 32)), false));
        assert_eq!(pixel(&mut r), lower);
        assert_plans(&root, &video, true);
        if !textured {
            group.with(|n| n.set_overview_presentation(Some(left), false));
            body.with(|n| ColorNode::set_color(n, Color { a: 0., ..WHITE }));
            assert_eq!(pixel(&mut r), lower);
            assert_plans(&root, &video, true);
        }
    }
    r.cancel_frame();
}

#[test]
fn plane_cannot_reproduce_its_own_or_an_ancestor_shader_mask() {
    let mut r = renderer();
    let root = Node::default();
    let group = Node::default();
    let video = plane(&mut r, &group, -137, [255; 4]);
    let group = root.add_child(group).unwrap();
    let mask = Rect::new(-137, 24, 8, 24);
    let pixel = |r: &mut EglRenderer| {
        r.capture_frame(|r| {
            r.clear(Color::default());
            root.render(r)
        })
        .pixel(81, 40)
    };
    assert_eq!(pixel(&mut r), 0xffffffff);
    for owner in [&group, &video] {
        owner.with(|n| n.set_overview_presentation(Some(mask), false));
        let edge = pixel(&mut r);
        assert_ne!(edge, 0xffffffff);
        assert_ne!(edge, 0xff000000);
        assert_plans(&root, &video, false);
        owner.with(|n| n.set_overview_presentation(Some(viewport()), false));
        assert_eq!(pixel(&mut r), 0xffffffff);
        assert_plans(&root, &video, true);
        owner.with(|n| n.set_overview_presentation(None, false));
    }
    r.cancel_frame();
}

#[test]
fn oversized_foreground_covers_the_plane_before_device_rect_narrowing() {
    let mut r = renderer();
    let root = Node::default();
    let video = plane(&mut r, &root, -138, [255, 0, 0, 255]);
    let foreground = root
        .add_child(ColorNode::create(WHITE, "oversized"))
        .unwrap();
    // At 1.25x each long axis spans over i32::MAX physical pixels, but
    // the bounded portion actually on this output is fully representable.
    for rect in [
        Rect::new(-1_800_000_000, 24, 1_800_000_100, 24),
        Rect::new(-138, -1_800_000_000, 8, 1_800_000_100),
    ] {
        foreground.with(|n| n.set_geometry(rect));
        let pixel = r
            .capture_frame(|r| {
                r.clear(Color::default());
                root.render(r);
            })
            .pixel(82, 40);
        assert_eq!(pixel, 0xffffffff);
        assert_plans(&root, &video, false);
    }
    r.cancel_frame();
}
