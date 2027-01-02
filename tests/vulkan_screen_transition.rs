// SPDX-License-Identifier: BSD-3-Clause
//! Actual canceled-root regression for deferred rotation snapshots.
#![cfg(feature = "vulkan")]
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        presentation::{PresentationResult, PresentationSubmission},
        renderer::{Color, Renderer},
        texture::Texture,
        vulkan_device::VulkanDevice,
        vulkan_image::VulkanTarget,
        vulkan_renderer::VulkanRenderer,
    },
    scene::{
        scene::Scene,
        screen_transition_node::{Output, Outputs, ScreenTransitionNode},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::Cell, rc::Rc};

const SIZE: Size = Size::new(32, 24);
fn color(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1. }
}
fn renderer() -> (VulkanRenderer, Rc<VulkanTarget>) {
    let device = VulkanDevice::open_offscreen().expect("actual Vulkan device");
    let target = VulkanTarget::new(&device, SIZE).unwrap();
    let mut renderer = VulkanRenderer::new(device).unwrap();
    renderer.set_output_context(OutputRenderContext {
        output_id: "Virtual-1".into(),
        logical_viewport: Rect::from(SIZE),
        native_target_size: SIZE,
        native_content_rect: Rect::from(SIZE),
        ..Default::default()
    });
    (renderer, target)
}
fn proved_outgoing(renderer: &mut VulkanRenderer, target: &Rc<VulkanTarget>) -> Box<dyn Texture> {
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0.));
    let mut texture = None;
    assert!(renderer.render_to_texture(
        &mut texture,
        Rect::from(SIZE),
        Rect::default(),
        &mut |r| r.fill_rect(Rect::from(SIZE), color(1., 0., 0.)),
    ));
    let texture = texture.unwrap();
    renderer.draw_texture(texture.as_ref(), Rect::from(SIZE), 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xffff0000);
    assert!(renderer.can_reuse_texture(texture.as_ref()));
    texture
}
fn complete(renderer: &mut VulkanRenderer, valid: bool) {
    if let Some(mut submission) = renderer.state_mut().presentation_submission.take() {
        submission.complete(PresentationResult {
            presented: valid,
            nanoseconds: 1,
            ..Default::default()
        });
    }
}
#[test]
fn actual_cancelled_screen_rotation_rebuilds_current_incoming_not_stale_pending_version() {
    let (mut renderer, target) = renderer();
    let outgoing = proved_outgoing(&mut renderer, &target);
    let scene = Scene::default();
    scene.set_size(SIZE);
    let now = Rc::new(Cell::new(1000));
    let node = ScreenTransitionNode::create(Some(Box::new({
        let now = now.clone();
        move || now.get()
    })));
    node.set_geometry(Rect::from(SIZE));
    let node = scene.root().add_child(node).unwrap();
    let captures = Rc::new(Cell::new(0));
    let mut outputs = Outputs::new();
    outputs.insert(
        "Virtual-1".into(),
        Output {
            outgoing: Some(outgoing),
            degrees: 90,
        },
    );
    node.with(|n| {
        ScreenTransitionNode::start(
            n,
            outputs,
            Some(Rc::new({
                let captures = captures.clone();
                move |r| {
                    captures.set(captures.get() + 1);
                    r.fill_rect(Rect::from(SIZE), color(0., 0., 1.));
                }
            })),
            Some(Rc::new(|| true)),
            0,
        )
    });
    assert!(renderer.begin_frame(target.clone()));
    renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
    node.with(|n| n.render(&mut renderer)).unwrap();
    assert_eq!(captures.get(), 1);
    assert!(!renderer.frame_failed());
    // This is a genuine unissued root: child texture was only recorded.
    renderer.cancel_frame();
    complete(&mut renderer, false);
    now.set(1040);
    assert!(renderer.begin_frame(target.clone()));
    renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
    node.with(|n| n.render(&mut renderer)).unwrap();
    assert_eq!(
        captures.get(),
        2,
        "same live generation must recapture invalid incoming"
    );
    assert!(!renderer.frame_failed(), "{:?}", renderer.failure());
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.size(), SIZE);
    complete(&mut renderer, true);

    // A genuinely issued version must not be captured again on the next
    // animation frame.
    now.set(1080);
    assert!(renderer.begin_frame(target));
    node.with(|n| n.render(&mut renderer)).unwrap();
    assert_eq!(captures.get(), 2);
    assert!(!renderer.frame_failed(), "{:?}", renderer.failure());
    renderer.finish_frame_readback().unwrap();
}

#[test]
fn actual_cancelled_rotation_outgoing_is_never_sampled() {
    let (mut renderer, target) = renderer();
    assert!(renderer.begin_frame(target.clone()));
    let mut unissued = None;
    assert!(renderer.render_to_texture(
        &mut unissued,
        Rect::from(SIZE),
        Rect::default(),
        &mut |r| r.fill_rect(Rect::from(SIZE), color(1., 0., 0.)),
    ));
    renderer.cancel_frame();
    let unissued = unissued.unwrap();
    assert!(!renderer.can_reuse_texture(unissued.as_ref()));

    let scene = Scene::default();
    scene.set_size(SIZE);
    let node = ScreenTransitionNode::create(Some(Box::new(|| 1000)));
    node.set_geometry(Rect::from(SIZE));
    let node = scene.root().add_child(node).unwrap();
    let mut outputs = Outputs::new();
    outputs.insert(
        "Virtual-1".into(),
        Output {
            outgoing: Some(unissued),
            degrees: 90,
        },
    );
    node.with(|n| ScreenTransitionNode::start(n, outputs, None, None, 0))
        .unwrap();
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 1.));
    node.with(|n| n.render(&mut renderer)).unwrap();
    assert!(!renderer.frame_failed(), "{:?}", renderer.failure());
    let image = renderer.finish_frame_readback().unwrap();
    // The live underlying frame remains, rather than sampling undefined
    // outgoing content or clearing it to black.
    assert_eq!(image.pixel(0, 0), 0xff0000ff);
}
