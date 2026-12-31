// SPDX-License-Identifier: BSD-3-Clause
//! Compare the live output pass and its own recorded feedback. Capture would
//! exercise a different paint target; read the pbuffer after Scene::render.
use glow::HasContext;
use lawn_compositor::{
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        presentation::{PresentationContent, PresentationSubmission},
        renderer::{Color, Renderer},
        texture::PixelFormat,
    },
    scene::{
        node::Node,
        node_behavior::ColorNode,
        scene::Scene,
        surface_node::{SurfaceNode, SurfaceTexture},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::RefCell, rc::Rc, sync::Mutex};

// Scene mutation epochs are process-wide. Independently owned test scenes
// must not deliberately invalidate each other between recording and filtering.
static SCENE: Mutex<()> = Mutex::new(());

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
fn surface(
    r: &mut EglRenderer,
    rect: Rect,
    rgb: [u8; 4],
    receipt: &Rc<PresentationContent>,
) -> Node {
    let size = Size::new(
        (f64::from(rect.width()) * 1.25).round() as i32,
        (f64::from(rect.height()) * 1.25).round() as i32,
    );
    let tex = r
        .uploader()
        .create(
            size,
            &rgb.repeat((size.width * size.height) as usize),
            size.width * 4,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let n = SurfaceNode::create("sampled");
    n.set_geometry(rect);
    SurfaceNode::set_opaque(&n, true);
    SurfaceNode::set_texture(&n, Some(SurfaceTexture::Texture(Rc::new(*tex))));
    n.behavior::<SurfaceNode>()
        .unwrap()
        .set_presentation_content(Some(receipt.clone()));
    n
}
fn begin(view: Rect) -> (EglRenderer, Scene) {
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, PIXELS).unwrap(),
    ));
    let mut renderer = EglRenderer::new(ctx);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: view,
        native_target_size: PIXELS,
        scale: 1.25,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let scene = Scene::default();
    scene.set_size(view.size());
    (renderer, scene)
}
fn read_output(renderer: &EglRenderer) -> Vec<u8> {
    let gl = renderer.context().gl().unwrap();
    let mut bytes = vec![0; (PIXELS.width * PIXELS.height * 4) as usize];
    // SAFETY: this test owns the freshly created current pbuffer/context.
    // GL defaults select client memory with tightly packed 4-byte RGBA.
    #[allow(unsafe_code)]
    unsafe {
        gl.read_pixels(
            0,
            0,
            PIXELS.width,
            PIXELS.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut bytes)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    bytes
}
fn contains(r: &EglRenderer, receipt: &Rc<PresentationContent>) -> bool {
    r.state()
        .presentation_submission
        .as_ref()
        .unwrap()
        .contains(Some(receipt))
}

fn paint(rect: Rect, with_lower: bool, front_sampled: bool) -> (Vec<u8>, bool) {
    let (mut renderer, scene) = begin(viewport());
    let lower = Rc::new(PresentationContent::default());
    if with_lower {
        scene
            .root()
            .add_child(surface(&mut renderer, rect, [255, 0, 0, 255], &lower))
            .unwrap();
    }
    let front = if front_sampled {
        surface(
            &mut renderer,
            rect,
            [255; 4],
            &Rc::new(PresentationContent::default()),
        )
    } else {
        let n = ColorNode::create(WHITE, "solid");
        n.set_geometry(rect);
        n
    };
    scene.root().add_child(front).unwrap();
    renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
    scene.render(&mut renderer);
    let retained = contains(&renderer, &lower);
    let bytes = read_output(&renderer);
    renderer.cancel_frame();
    (bytes, retained)
}

#[test]
fn unambiguous_snapped_column_contributes_to_the_output() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    // Nominal fill ends at x=90; the snapped 8-texel surface ends at 91.
    // The center x=90.5 is strictly inside the latter and outside the former.
    let rect = Rect::new(-136, 24, 6, 24);
    let (pixels, retained) = paint(rect, true, false);
    let (without, _) = paint(rect, false, false);
    let red: Vec<_> = pixels
        .chunks_exact(4)
        .zip(without.chunks_exact(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, _))| {
            assert_eq!(a, [255, 0, 0, 255]);
            (i % PIXELS.width as usize, i / PIXELS.width as usize)
        })
        .collect();
    assert_eq!(red.len(), 30);
    assert!(red.iter().all(|(x, _)| *x == 90));
    assert!(
        retained,
        "visible red column lost its recorded presentation participant"
    );
}

#[test]
fn identical_snapped_opaque_surface_hides_every_lower_sample() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    for width in [6, 8] {
        let rect = Rect::new(-136, 24, width, 24);
        let (pixels, retained) = paint(rect, true, true);
        let (without, _) = paint(rect, false, true);
        assert!(pixels == without);
        assert!(
            !retained,
            "fully hidden sample must not be reported as presented"
        );
    }
}

#[test]
fn aligned_fill_hides_the_lower_surface() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let rect = Rect::new(-138, 24, 8, 24);
    let (pixels, retained) = paint(rect, true, false);
    let (without, _) = paint(rect, false, false);
    assert!(pixels == without);
    assert!(!retained);
}

fn fill(scene: &Scene, rect: Rect) {
    let n = ColorNode::create(WHITE, "opaque occluder");
    n.set_geometry(rect);
    scene.root().add_child(n).unwrap();
}
fn fresh_submission(r: &mut EglRenderer) {
    r.state_mut().presentation_submission = Some(PresentationSubmission::default());
}
#[test]
fn disjoint_opaque_union_does_not_close_a_hole() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut r, scene) = begin(viewport());
    let receipt = Rc::new(PresentationContent::default());
    let rect = Rect::new(-138, 24, 16, 24);
    scene
        .root()
        .add_child(surface(&mut r, rect, [255, 0, 0, 255], &receipt))
        .unwrap();
    fill(&scene, Rect::new(-138, 24, 4, 24));
    fill(&scene, Rect::new(-130, 24, 8, 24));
    fresh_submission(&mut r);
    scene.render(&mut r);
    assert_eq!(
        read_output(&r)
            .chunks_exact(4)
            .filter(|p| *p == [255, 0, 0, 255])
            .count(),
        150
    );
    assert!(contains(&r, &receipt));
    fill(&scene, Rect::new(-134, 24, 4, 24));
    fresh_submission(&mut r);
    scene.render(&mut r);
    assert_eq!(
        read_output(&r)
            .chunks_exact(4)
            .filter(|p| *p == [255, 0, 0, 255])
            .count(),
        0
    );
    assert!(!contains(&r, &receipt));
    r.cancel_frame();
}

#[test]
fn hidden_occurrence_does_not_remove_a_visible_shared_receipt_or_incoming_plane() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut r, scene) = begin(viewport());
    let shared = Rc::new(PresentationContent::default());
    let exposed = Rect::new(-136, 24, 6, 24);
    let covered = Rect::new(-118, 24, 8, 24);
    let a = scene
        .root()
        .add_child(surface(&mut r, exposed, [255, 0, 0, 255], &shared))
        .unwrap();
    fill(&scene, exposed);
    scene
        .root()
        .add_child(surface(&mut r, covered, [255, 0, 0, 255], &shared))
        .unwrap();
    fill(&scene, covered);
    // Ordinary geometry on a different head never explains visibility here.
    fill(&scene, Rect::new(120, 24, 8, 24));
    fresh_submission(&mut r);
    scene.render(&mut r);
    assert!(contains(&r, &shared));
    let new = Rc::new(PresentationContent::default());
    let rev = a.with(|n| n.revision()).unwrap();
    a.with(|n| {
        n.behavior::<SurfaceNode>()
            .unwrap()
            .set_presentation_content(Some(new.clone()))
    });
    assert_eq!(a.with(|n| n.revision()), Some(rev));
    fresh_submission(&mut r);
    scene.render(&mut r);
    assert!(contains(&r, &new));
    assert!(
        !contains(&r, &shared),
        "only the hidden occurrence now owns this receipt"
    );
    fresh_submission(&mut r);
    r.state_mut()
        .presentation_submission
        .as_mut()
        .unwrap()
        .add(Some(&shared), true);
    scene.render(&mut r);
    assert!(
        contains(&r, &shared),
        "a participant recorded by the caller is outside this walk"
    );
    r.cancel_frame();
}

#[test]
fn repair_scissor_does_not_redefine_displayed_feedback() {
    let _scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut r, scene) = begin(viewport());
    let receipt = Rc::new(PresentationContent::default());
    let rect = Rect::new(-136, 24, 6, 24);
    scene
        .root()
        .add_child(surface(&mut r, rect, [255, 0, 0, 255], &receipt))
        .unwrap();
    fill(&scene, rect);
    fresh_submission(&mut r);
    scene.render(&mut r);
    let initial = read_output(&r);
    assert_eq!(
        initial
            .chunks_exact(4)
            .filter(|p| *p == [255, 0, 0, 255])
            .count(),
        30
    );
    // Target damage was prepared above. Repair just an unrelated corner of
    // the same retained image; the old red column still contributes.
    r.apply_repaint(Rect::new(0, 0, 4, 4));
    let clip = r.state().paint_clip.unwrap();
    assert!(!clip.intersects(rect));
    fresh_submission(&mut r);
    scene.render(&mut r);
    assert_eq!(r.state().paint_clip, Some(clip));
    assert!(contains(&r, &receipt));
    assert!(initial == read_output(&r));
    r.cancel_frame();
}
