// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the LICENSE file.
// Ported scenarios from desk_switch_node_test.cpp and desk_switch_pixel_test.cpp.
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, RenderState, Renderer},
        texture::{Texture, TextureMetadata},
    },
    scene::{
        animation_types::DeskFrames,
        desk_switch_node::{DeskSwitchNode as Switch, SwitchType::*},
        node::{NodeRef, NodeView},
        node_behavior::ColorNode,
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, RectF, Size},
    transform::AffineTransform,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
struct Frame(TextureMetadata, usize);
impl Texture for Frame {
    fn metadata(&self) -> &TextureMetadata {
        &self.0
    }
    fn size(&self) -> Size {
        Size::new(1000, 800)
    }
}
#[derive(Default)]
struct Recorder {
    state: RenderState,
    captures: usize,
    draws: Vec<(usize, RectF, f32)>,
    fills: Vec<RectF>,
    fail: bool,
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
    fn fill_rect(&mut self, v: Rect, _: Color) {
        self.fills.push(v.into());
    }
    fn fill_rect_f(&mut self, v: RectF, _: Color) {
        self.fills.push(v);
    }
    fn draw_texture(&mut self, t: &dyn Texture, v: Rect, a: f32) {
        self.draw_texture_f(t, v.into(), a);
    }
    fn draw_texture_f(&mut self, t: &dyn Texture, v: RectF, a: f32) {
        self.draws
            .push((t.downcast_ref::<Frame>().unwrap().1, v, a));
    }
    fn draw_texture_mapped(&mut self, t: &dyn Texture, v: Rect, a: f32, _: &AffineTransform) {
        self.draw_texture(t, v, a);
    }
    fn render_to_texture(
        &mut self,
        t: &mut Option<Box<dyn Texture>>,
        _: Rect,
        _: Rect,
        p: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        self.captures += 1;
        if self.fail {
            return false;
        }
        p(self);
        *t = Some(Box::new(Frame(Default::default(), 100 + self.captures)));
        true
    }
}
fn frames(outputs: &[&str]) -> DeskFrames {
    outputs
        .iter()
        .enumerate()
        .map(|(i, &o)| {
            (
                o.to_owned(),
                Some(Box::new(Frame(Default::default(), i)) as Box<dyn Texture>),
            )
        })
        .collect()
}
struct Fixture {
    _scene: Scene,
    n: NodeRef,
    now: Rc<Cell<i64>>,
    r: Recorder,
    end: Rc<Cell<usize>>,
    finished: Rc<Cell<usize>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let now = Rc::new(Cell::new(1000));
        let clock = now.clone();
        let n = Switch::create(Some(Box::new(move || clock.get())));
        n.set_geometry(Rect::new(0, 0, 1000, 800));
        let n = scene.root().add_child(n).unwrap();
        let end = Rc::new(Cell::new(0));
        let finished = Rc::new(Cell::new(0));
        let (e, f) = (end.clone(), finished.clone());
        n.with(|n| {
            let s = n.behavior::<Switch>().unwrap();
            s.set_ending_screenshot_callback(Some(Rc::new(move || e.set(e.get() + 1))));
            s.set_finished_callback(Some(Rc::new(move || f.set(f.get() + 1))));
        });
        Self {
            _scene: scene,
            n,
            now,
            r: Recorder::default(),
            end,
            finished,
        }
    }
    fn call<T>(&self, f: impl FnOnce(&Switch, &NodeView) -> T) -> T {
        self.n
            .with(|n| f(&n.behavior::<Switch>().unwrap(), n))
            .unwrap()
    }
    fn start(&self, kind: lawn_compositor::scene::desk_switch_node::SwitchType, outputs: &[&str]) {
        self.call(|s, n| s.start(n, kind, 3, 0, 1, frames(outputs), 1000));
    }
    fn take(&self, d: i32) {
        self.call(|s, n| s.take_ending_screenshot(n, d));
    }
    fn paint(&mut self, output: &str, scale: f64) {
        self.r.draws.clear();
        self.r.fills.clear();
        self.r.set_output_context(OutputRenderContext {
            output_id: output.into(),
            logical_viewport: Rect::new(0, 0, 1000, 800),
            native_target_size: Size::new(1000, 800),
            scale,
            ..Default::default()
        });
        self.n.with(|n| n.render(&mut self.r));
    }
    fn draw(&self, id: usize) -> Option<(f64, f32)> {
        self.r
            .draws
            .iter()
            .find(|x| x.0 == id)
            .map(|x| (x.1.x(), x.2))
    }
    fn both(&mut self, kind: lawn_compositor::scene::desk_switch_node::SwitchType) {
        self.start(kind, &["out"]);
        self.take(1);
        self.paint("out", 1.);
    }
}
#[test]
fn starting_screenshot_covers_only_named_output() {
    let mut f = Fixture::new();
    f.paint("out", 1.);
    assert!(f.r.draws.is_empty());
    f.start(Continuous, &["out"]);
    f.paint("out", 1.);
    assert_eq!(f.draw(0), Some((0., 1.)));
    assert!(f.r.fills.is_empty());
    f.paint("other", 1.);
    assert!(f.r.draws.is_empty());
}
#[test]
fn wait_for_all_outputs_and_ignore_nested_capture() {
    let mut f = Fixture::new();
    f.start(Continuous, &["a", "b"]);
    f.take(1);
    f.r.state.capturing = true;
    f.paint("a", 1.);
    assert_eq!(f.r.captures, 0);
    f.r.state.capturing = false;
    f.paint("a", 1.);
    f.paint("a", 1.);
    assert_eq!(f.r.captures, 1);
    assert_eq!(f.end.get(), 0);
    f.paint("b", 1.);
    assert_eq!(f.r.captures, 2);
    assert_eq!(f.end.get(), 1);
    assert!(f.call(|s, _| s.ending_screenshot_taken() && !s.is_animating()));
}
#[test]
fn continuous_crosses_width_plus_gap() {
    let mut f = Fixture::new();
    f.both(Continuous);
    f.call(|s, n| s.start_animation(n));
    f.paint("out", 1.);
    assert_eq!(f.draw(0), Some((0., 1.)));
    assert!(f.draw(101).is_none());
    f.now.set(1150);
    f.paint("out", 1.);
    let x = f.draw(0).unwrap().0;
    assert!(x < 0. && x > -1050.);
    assert_eq!(f.draw(101), Some((x + 1050., 1.)));
    f.now.set(2150);
    f.paint("out", 1.);
    assert_eq!(f.draw(101), Some((0., 1.)));
    assert!(f.draw(0).is_none());
    f.paint("out", 1.);
    assert_eq!(f.finished.get(), 1);
}
#[test]
fn quick_moves_quarter_and_fades_ending() {
    let mut f = Fixture::new();
    f.both(Quick);
    assert_eq!(f.draw(101), Some((250., 0.)));
    f.call(|s, n| s.start_animation(n));
    f.now.set(1100);
    f.paint("out", 1.);
    assert_eq!(f.draw(101).unwrap().1, 1.);
    assert_eq!(f.r.draws.last().unwrap().0, 101);
    f.now.set(1150);
    f.paint("out", 1.);
    assert_eq!(f.draw(101), Some((0., 1.)));
    assert_eq!(f.finished.get(), 1);
}
#[test]
fn glide_has_its_own_tween_and_duration() {
    let mut f = Fixture::new();
    f.both(Glide);
    f.call(|s, n| s.start_animation(n));
    f.now.set(1160);
    f.paint("out", 1.);
    let x = f.draw(101).unwrap();
    let eased = lawn_compositor::scene::motion::cubic_bezier(0.2, 0., 0.4, 1., 0.5);
    assert!((x.0 - 1050. * (1. - eased)).abs() <= 1.);
    assert_eq!(x.1, 1.);
    assert_eq!(f.finished.get(), 0);
    f.now.set(1320);
    f.paint("out", 1.);
    assert_eq!(f.draw(101), Some((0., 1.)));
    assert_eq!(f.finished.get(), 1);
}
#[test]
fn replacing_requires_only_unknown_frames() {
    let mut f = Fixture::new();
    f.both(Continuous);
    f.call(|s, n| s.start_animation(n));
    assert!(f.call(|s, _| s.replace_animation(2)));
    f.take(2);
    f.paint("out", 1.);
    f.call(|s, n| s.start_animation(n));
    assert!(!f.call(|s, _| s.replace_animation(1)));
    f.call(|s, n| s.start_animation(n));
    f.now.set(2000);
    f.paint("out", 1.);
    assert_eq!(f.call(|s, _| s.most_visible_desk()), 1);
}
#[test]
fn strip_resamples_at_native_pixels() {
    let mut f = Fixture::new();
    f.start(Continuous, &["out"]);
    f.take(1);
    f.call(|s, n| s.update_swipe_animation(n, -0.1234, 1000.));
    f.now.set(1005);
    f.paint("out", 1.5);
    let x = f.draw(0).unwrap().0;
    assert_eq!(x * 1.5, (x * 1.5).round());
    assert!((x + 0.1234 * 1050.).abs() <= 1.);
}
#[test]
fn swipe_requests_one_capture_and_held_release_drops_it() {
    let mut f = Fixture::new();
    f.both(Continuous);
    assert_eq!(
        f.call(|s, n| s.update_swipe_animation(n, -0.999, 1000.)),
        Some(2)
    );
    f.take(2);
    assert_eq!(
        f.call(|s, n| s.update_swipe_animation(n, -0.001, 1008.)),
        None
    );
    assert_eq!(f.call(|s, n| s.end_swipe_animation(n, 1200.)), 1);
    assert!(f.call(|s, _| s.ending_screenshot_taken()));
    f.paint("out", 1.);
    assert_eq!(f.end.get(), 1);
}
#[test]
fn removal_keeps_window_snapshot_still() {
    let mut f = Fixture::new();
    f.call(|s, n| {
        s.start_removal(
            n,
            2,
            1,
            0,
            frames(&["out"]),
            ["out".to_owned()].into(),
            1000,
        )
    });
    f.paint("out", 1.);
    assert_eq!(f.r.fills.len(), 1);
    assert_eq!(f.draw(0), Some((0., 1.)));
    f.take(0);
    f.paint("out", 1.);
    f.call(|s, n| s.start_animation(n));
    f.now.set(1150);
    f.paint("out", 1.);
    assert_eq!(f.draw(101), Some((0., 1.)));
    assert_eq!(f.r.draws.last().unwrap().0, 0);
}
#[test]
fn hitting_wall_nudges_then_returns() {
    let mut f = Fixture::new();
    f.call(|s, n| s.hit_the_wall(n, true, frames(&["out"]), 1000));
    for (t, x) in [(1000, 0.), (1150, 100.), (1300, 0.)] {
        f.now.set(t);
        f.paint("out", 1.);
        assert_eq!(f.draw(0), Some((x, 1.)));
    }
    assert_eq!(f.finished.get(), 1);
    f.call(|s, n| s.stop(n));
    f.paint("out", 1.);
    assert!(f.r.draws.is_empty());
}
#[test]
fn original_strip_pixels_copied_in_frame_at_double_scale() {
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    };
    let v = Rect::new(0, 0, 32, 16);
    let size = Size::new(64, 32);
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, size).unwrap(),
    ));
    let mut r = EglRenderer::new(ctx);
    r.set_output_context(OutputRenderContext {
        output_id: "out".into(),
        logical_viewport: v,
        native_target_size: size,
        scale: 2.,
        ..Default::default()
    });
    assert!(r.begin_frame(target));
    let scene = Scene::default();
    scene.set_size(v.size());
    let colors = |r, g, b| Color { r, g, b, a: 1. };
    let left = ColorNode::create(colors(1., 0., 0.), "left");
    left.set_geometry(Rect::new(0, 0, 16, 16));
    let left = scene.root().add_child(left).unwrap();
    let right = ColorNode::create(colors(0., 1., 0.), "right");
    right.set_geometry(Rect::new(16, 0, 16, 16));
    let right = scene.root().add_child(right).unwrap();
    let now = Rc::new(Cell::new(0));
    let clock = now.clone();
    let node = Switch::create(Some(Box::new(move || clock.get())));
    node.set_geometry(v);
    let node = scene.root().add_child(node).unwrap();
    let s = node.with(|n| n.behavior::<Switch>().unwrap()).unwrap();
    let mut start = None;
    assert!(Renderer::render_to_texture(
        &mut r,
        &mut start,
        v,
        v,
        &mut |r| {
            node.with(|n| s.paint_covered_content(n, r));
        }
    ));
    node.with(|n| {
        s.start(
            n,
            Continuous,
            2,
            0,
            1,
            [("out".to_owned(), start)].into(),
            v.width(),
        )
    });
    left.with(|n| ColorNode::set_color(n, colors(0., 0., 1.)));
    right.with(|n| ColorNode::set_color(n, colors(1., 1., 1.)));
    node.with(|n| s.take_ending_screenshot(n, 1));
    node.with(|n| n.render(&mut r));
    assert!(s.ending_screenshot_taken());
    let image = r.capture_frame(|r| {
        node.with(|n| n.render(r));
    });
    assert_eq!(image.pixel(8, 16), 0xffff0000);
    assert_eq!(image.pixel(56, 16), 0xff00ff00);
    node.with(|n| s.start_animation(n));
    now.set(200);
    node.with(|n| n.render(&mut r));
    let image = r.capture_frame(|r| {
        node.with(|n| n.render(r));
    });
    assert_eq!(image.pixel(0, 16), 0xff000000);
    now.set(1200);
    node.with(|n| n.render(&mut r));
    let image = r.capture_frame(|r| {
        node.with(|n| n.render(r));
    });
    for x in [1, 30] {
        assert_eq!(image.pixel(x, 16), 0xff0000ff);
    }
    for (x, y) in [(34, 16), (62, 30)] {
        assert_eq!(image.pixel(x, y), 0xffffffff);
    }
    node.with(|n| s.stop(n));
    r.cancel_frame();
}
struct Session {
    _main: lawn_compositor::core::main_loop::MainLoop,
    _scene: Scene,
    tree: lawn_compositor::compositor::fence_watch::SurfaceDispatcher,
    m: Rc<lawn_compositor::wm::window_manager::WindowManager>,
    node: NodeRef,
    now: Rc<Cell<i64>>,
    renderer: Rc<RefCell<Recorder>>,
    shots: Rc<Cell<usize>>,
}
impl Session {
    fn new(outputs: &[&str]) -> Self {
        use lawn_compositor::{
            compositor::fence_watch::SurfaceDispatcher, core::main_loop::MainLoop,
            input::seat::Seat, wm::window_manager::WindowManager,
        };
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let rect = Rect::new(0, 0, 1000, 800);
        scene.set_size(rect.size());
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let m = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
        let now = Rc::new(Cell::new(1000));
        let c = now.clone();
        let node = Switch::create(Some(Box::new(move || c.get())));
        let node = scene.root().add_child(node).unwrap();
        tree.mutate(|t| {
            m.set_output_bounds(t, rect);
            m.set_desk_overlays(t, vec![node.clone()]);
        })
        .unwrap();
        m.desks().set_switch_node(Some(node.clone()));
        let renderer = Rc::new(RefCell::new(Recorder::default()));
        let r = renderer.clone();
        let shots = Rc::new(Cell::new(0));
        let n = shots.clone();
        let outputs: Vec<_> = outputs.iter().map(|s| s.to_string()).collect();
        m.desks().set_screenshotter(Some(Rc::new(move |paint| {
            n.set(n.get() + 1);
            paint(&mut *r.borrow_mut());
            frames(&outputs.iter().map(|s| s.as_str()).collect::<Vec<_>>())
        })));
        Self {
            _main: main,
            _scene: scene,
            tree,
            m,
            node,
            now,
            renderer,
            shots,
        }
    }
    fn add(&self, n: usize) {
        for _ in 0..n {
            self.m
                .desks()
                .new_desk(
                    lawn_compositor::wm::desks::DesksCreationRemovalSource::Keyboard,
                    "",
                )
                .unwrap();
        }
    }
    fn activate(&self, i: i32) {
        use lawn_compositor::wm::desks::DesksSwitchSource::DeskSwitchShortcut;
        self.tree
            .mutate(|t| {
                self.m.desks().activate_desk(
                    t,
                    &self.m.desks().desk_at(i).unwrap(),
                    DeskSwitchShortcut,
                )
            })
            .unwrap();
    }
    fn flush(&self) {
        for _ in 0..3 {
            self._main.event_loop().dispatch_received().unwrap();
        }
    }
    fn paint(&self, id: &str) {
        self.renderer
            .borrow_mut()
            .set_output_context(OutputRenderContext {
                output_id: id.to_owned(),
                logical_viewport: Rect::new(0, 0, 1000, 800),
                native_target_size: Size::new(1000, 800),
                scale: 1.,
                ..Default::default()
            });
        self.node
            .with(|n| n.render(&mut *self.renderer.borrow_mut()));
        self.flush();
    }
    fn active(&self) -> bool {
        self.node
            .with(|n| n.behavior::<Switch>().unwrap().is_active())
            .unwrap()
    }
    fn finish(&self) {
        self.paint("out");
        self.now.set(self.now.get() + 1000);
        self.paint("out");
    }
}
#[test]
fn switch_activates_behind_starting_frame_and_releases_after_last_frame() {
    let f = Session::new(&["out"]);
    f.add(2);
    f.activate(1);
    assert!(f.active() && f.m.desks().animation().is_some());
    assert_eq!(f.m.desks().active_desk_index(), 1);
    assert_eq!(f.shots.get(), 1);
    f.finish();
    assert!(!f.active() && f.m.desks().animation().is_none());
}
#[test]
fn another_key_extends_live_animation_without_another_start_capture() {
    let f = Session::new(&["out"]);
    f.add(2);
    f.activate(1);
    f.paint("out");
    assert!(
        f.tree
            .mutate(|t| f.m.desks().activate_adjacent_desk(
                t,
                false,
                lawn_compositor::wm::desks::DesksSwitchSource::DeskSwitchShortcut
            ))
            .unwrap()
    );
    assert_eq!(f.m.desks().animation().unwrap().ending_desk_index(), 2);
    assert_eq!(f.m.desks().active_desk_index(), 2);
    f.finish();
    assert!(f.m.desks().animation().is_none());
    assert_eq!(f.shots.get(), 1);
}
#[test]
fn removal_completes_after_target_was_activated() {
    let f = Session::new(&["out"]);
    f.add(1);
    f.activate(1);
    f.finish();
    f.tree
        .mutate(|t| {
            f.m.desks().remove_desk(
                t,
                &f.m.desks().active_desk(),
                lawn_compositor::wm::desks::DesksCreationRemovalSource::Keyboard,
            )
        })
        .unwrap();
    assert_eq!(f.m.desks().desks().len(), 2);
    assert_eq!(f.m.desks().active_desk_index(), 0);
    f.finish();
    assert_eq!(f.m.desks().desks().len(), 1);
    assert!(!f.active());
}
#[test]
fn missing_output_times_out_without_holding_the_switch() {
    let f = Session::new(&["out", "missing"]);
    f.add(1);
    f.activate(1);
    f.paint("out");
    assert!(f.active());
    assert!(
        !f.node
            .with(|n| n.behavior::<Switch>().unwrap().ending_screenshot_taken())
            .unwrap()
    );
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while f.m.desks().animation().is_some() && std::time::Instant::now() < limit {
        std::thread::sleep(std::time::Duration::from_millis(15));
        f.flush();
    }
    assert!(f.m.desks().animation().is_none() && !f.active());
    assert_eq!(f.m.desks().active_desk_index(), 1);
}
#[test]
fn every_output_has_a_frame_before_motion() {
    let f = Session::new(&["out", "other"]);
    f.add(1);
    f.activate(1);
    f.paint("out");
    assert!(
        !f.node
            .with(|n| n.behavior::<Switch>().unwrap().is_animating())
            .unwrap()
    );
    f.paint("other");
    assert!(
        f.node
            .with(|n| n.behavior::<Switch>().unwrap().is_animating())
            .unwrap()
    );
    f.finish();
    assert!(f.m.desks().animation().is_none());
}
use lawn_compositor::{
    input::{
        gesture_filter::GestureFilter, input_manager::InputManager,
        pointer_gesture_delegate::GestureType,
    },
    wm::gestures::wm_gesture_handler::{MM_PER_UNACCELERATED_UNIT, WmGestureHandler},
};
use lawn_toolkit::base::geometry::PointF;
struct Gestures {
    f: Session,
    input: Rc<InputManager>,
    handler: Rc<WmGestureHandler>,
    dragging: Rc<Cell<bool>>,
}
impl Gestures {
    fn new(count: usize) -> Self {
        let f = Session::new(&["out"]);
        f.add(count);
        let input = InputManager::new(
            f.m.seat().unwrap(),
            f.tree.clone(),
            f._main.event_loop().clone(),
        );
        let dragging = Rc::new(Cell::new(false));
        let drag = dragging.clone();
        let handler = WmGestureHandler::new(
            f.m.desks(),
            f.tree.clone(),
            Some(Rc::new(move || drag.get())),
            None,
        );
        let g: Rc<dyn GestureFilter> = handler.clone();
        input.set_gesture_filter(Some(&g));
        Self {
            f,
            input,
            handler,
            dragging,
        }
    }
    fn begin(&self) {
        self.f
            .tree
            .mutate(|t| {
                self.input.on_pointer_gesture_begin(
                    t,
                    self.f.now.get() * 1_000_000,
                    GestureType::Swipe,
                    3,
                )
            })
            .unwrap();
    }
    fn end(&self) {
        self.input
            .on_pointer_gesture_end(self.f.now.get() * 1_000_000, GestureType::Swipe, false);
    }
    fn go(&self, ms: i64) {
        self.f.now.set(self.f.now.get() + ms);
    }
    fn move_mm(&self, x: f64, y: f64) {
        let p = PointF::new(x / MM_PER_UNACCELERATED_UNIT, y / MM_PER_UNACCELERATED_UNIT);
        self.input.on_pointer_gesture_update(
            self.f.now.get() * 1_000_000,
            GestureType::Swipe,
            p * 5.,
            p,
            1.,
            0.,
        );
    }
}
#[test]
fn original_three_fingers_follow_and_settle_on_nearest() {
    let g = Gestures::new(2);
    let d = g.f.m.desks();
    assert!(
        !g.handler.claim_gesture(0, GestureType::Swipe, 4)
            && !g.handler.claim_gesture(0, GestureType::Pinch, 3)
    );
    g.begin();
    g.move_mm(-1., 0.);
    assert!(d.animation().is_none());
    g.move_mm(-2., 0.);
    assert_eq!(d.active_desk_index(), 1);
    assert_eq!(d.desk_index(&d.chosen_desk()), 0);
    g.f.paint("out");
    for _ in 0..6 {
        g.go(8);
        g.move_mm(-80. / 6., 0.);
    }
    assert_eq!(d.active_desk_index(), 2);
    assert_eq!(d.desk_index(&d.chosen_desk()), 0);
    g.f.paint("out");
    g.go(8);
    g.move_mm(16., 0.);
    for _ in 0..3 {
        g.go(8);
        g.move_mm(0.05, 0.);
    }
    g.go(200);
    g.end();
    assert_eq!(d.desk_index(&d.chosen_desk()), 1);
    g.f.finish();
    assert_eq!(d.active_desk_index(), 1);
    assert!(d.animation().is_none());
}
#[test]
fn short_flick_and_held_short_swipe_differ() {
    let g = Gestures::new(1);
    for flick in [false, true] {
        g.begin();
        for _ in 0..4 {
            g.go(8);
            g.move_mm(-4., 0.);
            g.f.paint("out");
        }
        if !flick {
            for _ in 0..3 {
                g.go(8);
                g.move_mm(-0.05, 0.);
            }
        }
        g.go(if flick { 8 } else { 200 });
        g.end();
        g.f.finish();
        assert_eq!(g.f.m.desks().active_desk_index(), i32::from(flick));
        assert!(g.f.m.desks().animation().is_none());
    }
}
#[test]
fn one_event_flick_switches_desks() {
    let g = Gestures::new(1);
    g.begin();
    g.go(8);
    g.move_mm(-6., 0.);
    g.f.paint("out");
    g.go(9);
    g.end();
    g.f.finish();
    assert_eq!(g.f.m.desks().active_desk_index(), 1);
}
#[test]
fn three_fingers_warm_gpu_unless_dragging() {
    let g = Gestures::new(1);
    let warm = Rc::new(Cell::new(0));
    let w = warm.clone();
    g.handler
        .set_warm_up(Some(Rc::new(move || w.set(w.get() + 1))));
    g.begin();
    assert_eq!(warm.get(), 1);
    g.end();
    assert!(!g.handler.claim_gesture(0, GestureType::Swipe, 4));
    g.dragging.set(true);
    g.begin();
    for _ in 0..4 {
        g.go(8);
        g.move_mm(-6., 0.);
    }
    g.end();
    assert_eq!(warm.get(), 1);
    assert_eq!(g.f.m.desks().active_desk_index(), 0);
    assert!(g.f.m.desks().animation().is_none());
}
#[test]
fn drag_started_before_threshold_cancels_swipe() {
    let g = Gestures::new(1);
    g.begin();
    g.go(8);
    g.move_mm(-1., 0.);
    g.dragging.set(true);
    g.go(8);
    g.move_mm(-60., 0.);
    g.dragging.set(false);
    g.move_mm(-60., 0.);
    g.end();
    assert_eq!(g.f.m.desks().active_desk_index(), 0);
    assert!(g.f.m.desks().animation().is_none());
}
#[test]
fn single_desk_ignores_swipe_and_vertical_claim_does_not_turn_horizontal() {
    let g = Gestures::new(0);
    g.begin();
    g.move_mm(-90., 0.);
    g.end();
    assert!(g.f.m.desks().animation().is_none());
    g.f.add(1);
    g.begin();
    g.move_mm(0.1, -5.);
    g.move_mm(-20., 0.);
    g.end();
    assert!(g.f.m.desks().animation().is_none());
    assert_eq!(g.f.m.desks().active_desk_index(), 0);
}
