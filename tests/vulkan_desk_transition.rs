// SPDX-License-Identifier: BSD-3-Clause
//! Actual local target version proofs for the desk-switch owner.
#![cfg(feature = "vulkan")]
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::Texture,
        vulkan_device::VulkanDevice,
        vulkan_image::VulkanTarget,
        vulkan_renderer::VulkanRenderer,
    },
    scene::{
        animation_types::DeskFrames,
        desk_switch_node::{DeskSwitchNode, SwitchType},
        node::{Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        scene::Scene,
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::Cell, rc::Rc};
const SIZE: Size = Size::new(32, 24);
fn color(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1. }
}
fn context(r: &mut VulkanRenderer, output: &str) {
    r.set_output_context(OutputRenderContext {
        output_id: output.into(),
        logical_viewport: Rect::from(SIZE),
        native_target_size: SIZE,
        native_content_rect: Rect::from(SIZE),
        ..Default::default()
    });
}
fn renderer() -> (VulkanRenderer, Rc<VulkanTarget>) {
    let device = VulkanDevice::open_offscreen().expect("actual Vulkan device");
    let target = VulkanTarget::new(&device, SIZE).unwrap();
    let mut r = VulkanRenderer::new(device).unwrap();
    context(&mut r, "a");
    (r, target)
}
fn outgoing(r: &mut VulkanRenderer, target: &Rc<VulkanTarget>, issue: bool) -> Box<dyn Texture> {
    assert!(r.begin_frame(target.clone()));
    let mut texture = None;
    assert!(
        r.render_to_texture(&mut texture, Rect::from(SIZE), Rect::default(), &mut |r| r
            .fill_rect(Rect::from(SIZE), color(1., 0., 0.)))
    );
    let texture = texture.unwrap();
    if issue {
        r.draw_texture(texture.as_ref(), Rect::from(SIZE), 1.);
        assert_eq!(r.finish_frame_readback().unwrap().pixel(0, 0), 0xffff0000);
    } else {
        r.cancel_frame();
    }
    assert_eq!(r.can_reuse_texture(texture.as_ref()), issue);
    texture
}
struct Body {
    count: Rc<Cell<usize>>,
    color: Rc<Cell<Color>>,
}
impl NodeBehavior for Body {
    fn paint(&self, _: &NodeView, r: &mut dyn Renderer, bounds: Rect) {
        self.count.set(self.count.get() + 1);
        r.fill_rect(bounds, self.color.get());
    }
}
struct Fixture {
    _scene: Scene,
    node: NodeRef,
    now: Rc<Cell<i64>>,
    captures: Rc<Cell<usize>>,
    body_color: Rc<Cell<Color>>,
    ended: Rc<Cell<usize>>,
    finished: Rc<Cell<usize>>,
}
impl Fixture {
    fn new(frames: DeskFrames) -> Self {
        let scene = Scene::default();
        scene.set_size(SIZE);
        let captures = Rc::new(Cell::new(0));
        let body_color = Rc::new(Cell::new(color(0., 0., 1.)));
        let body = Node::with_behavior(
            "ending-content",
            Rc::new(Body {
                count: captures.clone(),
                color: body_color.clone(),
            }),
        );
        body.set_geometry(Rect::from(SIZE));
        scene.root().add_child(body).unwrap();
        let now = Rc::new(Cell::new(1000));
        let node = DeskSwitchNode::create(Some(Box::new({
            let now = now.clone();
            move || now.get()
        })));
        node.set_geometry(Rect::from(SIZE));
        let node = scene.root().add_child(node).unwrap();
        let ended = Rc::new(Cell::new(0));
        let finished = Rc::new(Cell::new(0));
        node.with(|n| {
            let switch = n.behavior::<DeskSwitchNode>().unwrap();
            switch.set_ending_screenshot_callback(Some(Rc::new({
                let ended = ended.clone();
                move || ended.set(ended.get() + 1)
            })));
            switch.set_finished_callback(Some(Rc::new({
                let finished = finished.clone();
                move || finished.set(finished.get() + 1)
            })));
            switch.start(n, SwitchType::Quick, 3, 0, 1, frames, SIZE.width);
            switch.take_ending_screenshot(n, 1);
        })
        .unwrap();
        Self {
            _scene: scene,
            node,
            now,
            captures,
            body_color,
            ended,
            finished,
        }
    }
    fn paint(&self, r: &mut VulkanRenderer) {
        r.state_mut().frame_time = self.now.get() as f64;
        self.node.with(|n| n.render(r)).unwrap();
        assert!(!r.frame_failed(), "{:?}", r.failure());
    }
    fn taken(&self) -> bool {
        self.node
            .with(|n| {
                n.behavior::<DeskSwitchNode>()
                    .unwrap()
                    .ending_screenshot_taken()
            })
            .unwrap()
    }
    fn capture(&self, desk: i32) {
        self.node
            .with(|n| {
                n.behavior::<DeskSwitchNode>()
                    .unwrap()
                    .take_ending_screenshot(n, desk)
            })
            .unwrap();
    }
    fn issued(&self, r: &mut VulkanRenderer, target: &Rc<VulkanTarget>) {
        assert!(r.begin_frame(target.clone()));
        self.paint(r);
        r.finish_frame_readback().unwrap();
    }
}
#[test]
fn actual_cancelled_desk_capture_requires_exact_issued_version_and_retries() {
    let (mut r, target) = renderer();
    let f = Fixture::new([("a".into(), Some(outgoing(&mut r, &target, true)))].into());
    assert!(r.begin_frame(target.clone()));
    f.paint(&mut r);
    f.paint(&mut r);
    assert_eq!(f.captures.get(), 1);
    assert_eq!(f.ended.get(), 0);
    assert!(!f.taken());
    r.cancel_frame();
    f.now.set(1040);
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 2);
    assert_eq!(f.ended.get(), 0);
    assert!(!f.taken());
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 2);
    assert_eq!(f.ended.get(), 1);
    assert!(f.taken());
    f.issued(&mut r, &target);
    assert_eq!(f.ended.get(), 1);
}
#[test]
fn actual_desk_capture_requires_each_output_and_never_recaptures_proved_sibling() {
    let (mut r, target) = renderer();
    let a = outgoing(&mut r, &target, true);
    context(&mut r, "b");
    let b = outgoing(&mut r, &target, true);
    let f = Fixture::new([("a".into(), Some(a)), ("b".into(), Some(b))].into());
    context(&mut r, "a");
    f.issued(&mut r, &target);
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 1);
    assert_eq!(f.ended.get(), 0);
    assert!(!f.taken());
    context(&mut r, "b");
    assert!(r.begin_frame(target.clone()));
    f.paint(&mut r);
    r.cancel_frame();
    assert_eq!(f.captures.get(), 2);
    assert_eq!(f.ended.get(), 0);
    context(&mut r, "a");
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 2);
    assert_eq!(f.ended.get(), 0);
    context(&mut r, "b");
    f.issued(&mut r, &target);
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 3);
    assert_eq!(f.ended.get(), 1);
    assert!(f.taken());
}
#[test]
fn actual_same_desk_replacement_cannot_inherit_old_issued_candidate() {
    let (mut r, target) = renderer();
    let f = Fixture::new([("a".into(), Some(outgoing(&mut r, &target, true)))].into());
    f.issued(&mut r, &target);
    assert_eq!(f.ended.get(), 0);
    f.body_color.set(color(0., 1., 0.));
    f.capture(1);
    f.issued(&mut r, &target);
    assert_eq!(f.captures.get(), 2);
    assert_eq!(f.ended.get(), 0);
    f.issued(&mut r, &target);
    assert_eq!(f.ended.get(), 1);
    f.node
        .with(|n| n.behavior::<DeskSwitchNode>().unwrap().start_animation(n))
        .unwrap();
    f.now.set(3000);
    assert!(r.begin_frame(target));
    f.paint(&mut r);
    let image = r.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(16, 12), 0xff00ff00);
    assert_eq!(f.captures.get(), 2);
}
#[test]
fn actual_unavailable_old_desk_terminates_without_wrong_desk_recapture() {
    let (mut r, target) = renderer();
    let f = Fixture::new([("a".into(), Some(outgoing(&mut r, &target, false)))].into());
    assert!(r.begin_frame(target));
    r.clear(color(0., 0., 1.));
    assert!(!f.node.with(|n| n.occludes_output(&r)).unwrap());
    f.paint(&mut r);
    let image = r.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xff0000ff);
    assert_eq!(f.captures.get(), 0);
    assert_eq!(f.ended.get(), 0);
    assert_eq!(f.finished.get(), 1);
}
