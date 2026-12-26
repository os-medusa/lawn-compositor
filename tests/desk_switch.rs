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
    unusable_frame: Option<usize>,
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
    fn can_reuse_texture(&self, texture: &dyn Texture) -> bool {
        texture
            .downcast_ref::<Frame>()
            .is_none_or(|frame| Some(frame.1) != self.unusable_frame)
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
    fn paint_unflushed(&self, id: &str) {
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
    }
    fn paint(&self, id: &str) {
        self.paint_unflushed(id);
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
fn stale_posted_capture_callback_cannot_stop_retargeted_capture_timeout() {
    use lawn_compositor::wm::desks::DesksSwitchSource::DeskSwitchShortcut;
    let f = Session::new(&["out"]);
    f.add(2);
    f.activate(1);
    let original = f.m.desks().animation().unwrap();
    // The first screenshot is actually taken and its WM callback queued,
    // but the event loop has not delivered it yet.
    f.paint_unflushed("out");
    assert!(
        f.node
            .with(|n| {
                let s = n.behavior::<Switch>().unwrap();
                s.ending_screenshot_taken() && !s.is_animating()
            })
            .unwrap()
    );
    assert!(
        f.tree
            .mutate(|t| f
                .m
                .desks()
                .activate_adjacent_desk(t, false, DeskSwitchShortcut))
            .unwrap()
    );
    assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
    assert_eq!(f.m.desks().active_desk_index(), 2);
    f.flush();
    assert!(
        f.node
            .with(|n| {
                let s = n.behavior::<Switch>().unwrap();
                !s.ending_screenshot_taken() && !s.is_animating()
            })
            .unwrap(),
        "old posted capture cannot start the new unresolved phase"
    );
    // Do not supply the new screenshot. The original bounded timeout must
    // still retire this exact new capture instead of leaving it stranded.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while f.m.desks().animation().is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(15));
        f.flush();
    }
    assert!(f.m.desks().animation().is_none() && !f.active());
    assert_eq!(f.m.desks().active_desk_index(), 2);
}
#[test]
fn stale_deferred_timeout_cannot_retire_retargeted_capture() {
    use lawn_compositor::wm::desks::{
        DesksSwitchSource::DeskSwitchShortcut, desk_animation::DeskAnimation,
    };
    use lawn_toolkit::base::timer::Timer;
    let f = Session::new(&["out"]);
    f.add(2);
    f.activate(1);
    let original = f.m.desks().animation().unwrap();
    // This sentinel is ordered after the already active ending-screenshot
    // timeout. A real dispatch of its later deadline proves the older
    // timeout has fired, not merely that the test slept for a while.
    let sentinel = Timer::new(f._main.event_loop());
    sentinel.set_single_shot(true);
    let fired = Rc::new(Cell::new(false));
    sentinel.on_timeout({
        let fired = fired.clone();
        move |_| fired.set(true)
    });
    sentinel
        .start_with(std::time::Duration::from_millis(
            DeskAnimation::ENDING_SCREENSHOT_TIMEOUT_MS + 10,
        ))
        .unwrap();
    f.tree
        .mutate(|t| {
            assert!(!f.tree.can_mutate_now());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !fired.get() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(15));
                f.flush();
            }
            assert!(fired.get(), "real deadline dispatch");
            // Old timeout mutation is deferred behind this exact tree lease.
            assert!(
                f.node
                    .with(|n| !n.behavior::<Switch>().unwrap().ending_screenshot_taken())
                    .unwrap()
            );
            f.paint_unflushed("out");
            assert!(!f.tree.can_mutate_now());
            assert!(
                f.m.desks()
                    .activate_adjacent_desk(t, false, DeskSwitchShortcut)
            );
            assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
        })
        .unwrap();
    f.flush();
    assert!(f.active());
    assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
    assert_eq!(f.m.desks().active_desk_index(), 2);
    assert!(
        f.node
            .with(|n| !n.behavior::<Switch>().unwrap().ending_screenshot_taken())
            .unwrap()
    );
    f.finish();
    assert!(!f.active() && f.m.desks().animation().is_none());
}
#[test]
fn deferred_timeout_still_retires_owner_if_visual_node_dies_before_delivery() {
    use lawn_compositor::wm::desks::desk_animation::DeskAnimation;
    use lawn_toolkit::base::timer::Timer;
    let f = Session::new(&["out"]);
    f.add(1);
    f.activate(1);
    let original = f.m.desks().animation().unwrap();
    let sentinel = Timer::new(f._main.event_loop());
    sentinel.set_single_shot(true);
    let fired = Rc::new(Cell::new(false));
    sentinel.on_timeout({
        let fired = fired.clone();
        move |_| fired.set(true)
    });
    sentinel
        .start_with(std::time::Duration::from_millis(
            DeskAnimation::ENDING_SCREENSHOT_TIMEOUT_MS + 10,
        ))
        .unwrap();
    f.tree
        .mutate(|_| {
            assert!(!f.tree.can_mutate_now());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !fired.get() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(15));
                f.flush();
            }
            assert!(fired.get(), "real earlier timeout now deferred");
            assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
            assert!(f.node.is_alive());
            // The single-shot timer already fired with a live generation. Its
            // exact weak node now dies before the outer tree lease releases.
            drop(f._scene.root().remove_child(&f.node).unwrap());
            assert!(!f.node.is_alive());
        })
        .unwrap();
    f.flush();
    assert!(f.m.desks().animation().is_none());
    assert_eq!(f.m.desks().active_desk_index(), 1);
}
#[test]
fn incompatible_stop_does_not_deliver_old_finish_to_reentrant_replacement() {
    let mut f = Fixture::new();
    f.start(Continuous, &["out"]);
    f.r.unusable_frame = Some(0);
    let replacement: DeskFrames = [(
        "out".into(),
        Some(Box::new(Frame(Default::default(), 7)) as Box<dyn Texture>),
    )]
    .into();
    let replacement = RefCell::new(Some(replacement));
    let new_finished = Rc::new(Cell::new(0));
    f.n.with(|n| {
        n.set_change_callback(Some(Rc::new({
            let node = f.n.clone();
            let new_finished = new_finished.clone();
            move || {
                let frames = replacement.borrow_mut().take();
                let Some(frames) = frames else {
                    return;
                };
                node.with(|n| {
                    let s = n.behavior::<Switch>().unwrap();
                    s.set_finished_callback(Some(Rc::new({
                        let new_finished = new_finished.clone();
                        move || new_finished.set(new_finished.get() + 1)
                    })));
                    s.start(n, Continuous, 3, 0, 2, frames, 1000);
                });
            }
        })))
    })
    .unwrap();
    f.paint("out", 1.);
    assert_eq!(f.finished.get(), 0);
    assert_eq!(new_finished.get(), 0);
    assert!(f.call(|s, _| s.is_active()));
    assert_eq!(f.r.captures, 0);
    f.paint("out", 1.);
    assert_eq!(f.draw(7), Some((0., 1.)));
}
#[test]
fn stale_posted_finish_cannot_retire_retargeted_capture() {
    use lawn_compositor::wm::desks::DesksSwitchSource::DeskSwitchShortcut;
    let f = Session::new(&["out"]);
    f.add(2);
    f.activate(1);
    let original = f.m.desks().animation().unwrap();
    f.paint("out");
    assert!(
        f.node
            .with(|n| n.behavior::<Switch>().unwrap().is_animating())
            .unwrap()
    );
    f.now.set(f.now.get() + 1000);
    f.paint_unflushed("out");
    assert!(
        f.node
            .with(|n| !n.behavior::<Switch>().unwrap().is_animating())
            .unwrap()
    );
    // Old finish callback is queued, not delivered. Extend the same actual
    // DeskAnimation to a different desk and leave its capture unresolved.
    assert!(
        f.tree
            .mutate(|t| f
                .m
                .desks()
                .activate_adjacent_desk(t, false, DeskSwitchShortcut))
            .unwrap()
    );
    assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
    f.flush();
    assert!(f.active());
    assert!(Rc::ptr_eq(&original, &f.m.desks().animation().unwrap()));
    assert!(
        f.node
            .with(|n| !n.behavior::<Switch>().unwrap().ending_screenshot_taken())
            .unwrap()
    );
    f.finish();
    assert!(!f.active() && f.m.desks().animation().is_none());
    assert_eq!(f.m.desks().active_desk_index(), 2);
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
fn missing_visual_node_still_retires_current_animation_at_timeout() {
    let f = Session::new(&["out"]);
    f.add(1);
    f.activate(1);
    assert!(f.m.desks().animation().is_some());
    // Retire the exact weak visual owner, not the controller. The timer
    // cannot ask a dead node for a capture generation, but the current
    // controller must still finish the real desk switch.
    drop(f._scene.root().remove_child(&f.node).unwrap());
    assert!(!f.node.is_alive());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while f.m.desks().animation().is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(15));
        f.flush();
    }
    assert!(f.m.desks().animation().is_none());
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
// RandomRunsKeepEveryInvariant, original four seeds and 2,500 operations per seed.
// Test-only std::mt19937 and libstdc++'s full-range u32 multiply/reject sampler:
// keep the seed and step useful when tracing the same sequence on Linux.
struct TraceRng {
    mt: [u32; 624],
    i: usize,
}
impl TraceRng {
    fn new(seed: u32) -> Self {
        let mut mt = [0u32; 624];
        mt[0] = seed;
        for i in 1..624 {
            mt[i] = (mt[i - 1] ^ (mt[i - 1] >> 30))
                .wrapping_mul(1812433253)
                .wrapping_add(i as u32);
        }
        Self { mt, i: 624 }
    }
    fn sample(&mut self) -> u32 {
        if self.i == 624 {
            for j in 0..624 {
                let y = (self.mt[j] & 0x80000000) | (self.mt[(j + 1) % 624] & 0x7fffffff);
                self.mt[j] =
                    self.mt[(j + 397) % 624] ^ (y >> 1) ^ if y & 1 != 0 { 0x9908b0df } else { 0 };
            }
            self.i = 0;
        }
        let mut y = self.mt[self.i];
        self.i += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^ (y >> 18)
    }
    fn pick(&mut self, n: i32) -> i32 {
        let n = n as u32;
        loop {
            let v = self.sample() as u64 * n as u64;
            if (v as u32) >= n.wrapping_neg() % n {
                return (v >> 32) as i32;
            }
        }
    }
}
#[test]
fn random_runs_keep_every_source_invariant() {
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
        render::texture::PixelFormat,
        scene::slide_out_node::SlideOutNode,
        wm::{
            desks::{DesksCreationRemovalSource::*, DesksSwitchSource::*},
            types::WindowRole,
            window_manager::WindowInit,
        },
    };
    use lawn_toolkit::base::geometry::Point;
    assert_eq!(TraceRng::new(1).sample(), 1791095845);
    let g = Gestures::new(0);
    let f = &g.f;
    let m = &f.m;
    let ds = m.desks();
    let file = std::fs::File::from(
        rustix::fs::memfd_create("desks-stress", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(1 << 20).unwrap();
    let pool = ShmPool::create(file.into(), 1 << 20).unwrap();
    let clock = f.now.clone();
    let slide = f
        ._scene
        .root()
        .add_child(SlideOutNode::create(Some(Box::new(move || clock.get()))))
        .unwrap();
    ds.set_window_move_node(Some(slide.clone()));
    f.tree
        .mutate(|t| m.set_desk_overlays(t, vec![f.node.clone(), slide.clone()]))
        .unwrap();
    let fail = Rc::new(Cell::new(false));
    let fl = fail.clone();
    let renderer = f.renderer.clone();
    ds.set_screenshotter(Some(Rc::new(move |paint| {
        if fl.get() {
            return Default::default();
        }
        paint(&mut *renderer.borrow_mut());
        frames(&["out"])
    })));
    let check = |seed: u32, step: i32, op: i32| {
        let list = ds.desks();
        let ctx = || format!("seed={seed} step={step} op={op}");
        assert!((1..=8).contains(&list.len()), "{}", ctx());
        assert_eq!(
            list.iter().filter(|d| d.is_active()).count(),
            1,
            "{}",
            ctx()
        );
        assert!(ds.active_desk().is_active(), "{}", ctx());
        let mut seen = std::collections::HashSet::new();
        for d in list {
            for w in d.windows() {
                assert!(seen.insert(w.id()), "duplicate {}", ctx());
                assert_eq!(ds.desk_of(&w).map(|d| d.id()), Some(d.id()), "{}", ctx());
            }
        }
        for w in m.windows() {
            let d = ds.desk_of(&w);
            assert!(
                !d.as_ref().is_some_and(|d| ds.desk_index(d) < 0),
                "removed {}",
                ctx()
            );
            assert_eq!(
                w.is_desk_hidden(),
                d.as_ref().is_some_and(|d| !d.is_active()),
                "desk visibility {} {}",
                w.application_id(),
                ctx()
            );
            assert_eq!(
                w.is_visible(),
                w.target_visibility() && !w.is_desk_hidden(),
                "visibility {}",
                ctx()
            );
            let root = w.transient_parent().is_none_or(|p| !m.has_window(&p));
            if root && w.role() == WindowRole::Normal && !w.is_popup() && !w.is_always_on_top() {
                assert!(
                    d.is_some() || ds.is_visible_on_all_desks(&w),
                    "no desk {} {}",
                    w.application_id(),
                    ctx()
                );
            }
        }
        assert!(
            m.activation()
                .active_window()
                .is_none_or(|w| w.is_visible()),
            "invisible active {}",
            ctx()
        );
    };
    for seed in [1, 7, 42, 2026] {
        let mut rand = TraceRng::new(seed);
        let mut swiping = false;
        let mut created = 0;
        let any = |r: &mut TraceRng| {
            let all = m.windows();
            (!all.is_empty()).then(|| all[r.pick(all.len() as i32) as usize].clone())
        };
        for step in 0..2500 {
            let op = rand.pick(22);
            match op {
                0 | 1 => {
                    let parent = if rand.pick(4) == 0 {
                        any(&mut rand)
                    } else {
                        None
                    };
                    created += 1;
                    let sz = Size::new(200, 150);
                    let b: Rc<dyn SurfaceBuffer> = Rc::new(
                        pool.create_buffer(sz, 0, 800, PixelFormat::Bgrx8888)
                            .unwrap(),
                    );
                    f.tree
                        .mutate(|t| {
                            let id = t.create_surface();
                            t.surface_mut(id)
                                .unwrap()
                                .attach(Some(&b), Point::default());
                            t.commit(id);
                            let w = m
                                .create_window(
                                    t,
                                    Some(id),
                                    WindowInit {
                                        requested_size: sz,
                                        application_id: format!("w{created}"),
                                        transient_parent: parent,
                                        ..Default::default()
                                    },
                                )
                                .unwrap();
                            if rand.pick(2) != 0 {
                                m.activation().activate(t, Some(&w));
                            }
                        })
                        .unwrap();
                }
                2..=7 => {
                    if let Some(w) = any(&mut rand) {
                        f.tree
                            .mutate(|t| match op {
                                2 => m.destroy_window(t, &w),
                                3 | 4 => m.activation().activate(t, Some(&w)),
                                5 => {
                                    if w.state().is_minimized() {
                                        w.restore(t)
                                    } else {
                                        w.minimize(t)
                                    }
                                }
                                6 => w.set_hidden(t, !w.is_hidden()),
                                7 => w.set_always_on_top(t, !w.is_always_on_top()),
                                _ => unreachable!(),
                            })
                            .unwrap();
                    }
                }
                8 => {
                    if let Some(d) = ds.new_desk(Keyboard, "") {
                        if rand.pick(2) != 0 {
                            f.tree
                                .mutate(|t| ds.activate_desk(t, &d, NewDeskShortcut))
                                .unwrap();
                        }
                    }
                }
                9 => {
                    if ds.can_remove_desks() && !ds.are_desks_being_modified() {
                        let ix = rand.pick(ds.desks().len() as i32);
                        f.tree
                            .mutate(|t| ds.remove_desk(t, &ds.desk_at(ix).unwrap(), Keyboard))
                            .unwrap();
                    }
                }
                10 | 11 => {
                    let left = rand.pick(2) != 0;
                    f.tree
                        .mutate(|t| ds.activate_adjacent_desk(t, left, DeskSwitchShortcut))
                        .unwrap();
                }
                12 => {
                    let ix = rand.pick(ds.desks().len() as i32);
                    if !ds.are_desks_being_modified() {
                        let src = if rand.pick(2) != 0 {
                            ApiSwitch
                        } else {
                            IndexedDeskSwitchShortcut
                        };
                        f.tree
                            .mutate(|t| ds.activate_desk(t, &ds.desk_at(ix).unwrap(), src))
                            .unwrap();
                    }
                }
                13 => {
                    if let Some(w) = any(&mut rand) {
                        let ix = rand.pick(ds.desks().len() as i32);
                        f.tree
                            .mutate(|t| ds.send_to_desk_at_index(t, &w, ix))
                            .unwrap();
                    }
                }
                14 => {
                    if let Some(w) = any(&mut rand) {
                        f.tree
                            .mutate(|t| {
                                ds.set_visible_on_all_desks(t, &w, !ds.is_visible_on_all_desks(&w))
                            })
                            .unwrap();
                    }
                }
                15 => {
                    if let Some(d) = any(&mut rand).and_then(|w| ds.desk_of(&w)) {
                        ds.set_desk_name(&d, if rand.pick(2) != 0 { "x" } else { "" });
                    }
                }
                16 => {
                    if !swiping {
                        g.begin();
                        swiping = true;
                    }
                    g.go(rand.pick(20) as i64);
                    let y = rand.pick(60) - 30;
                    let x = rand.pick(600) - 300;
                    let p = PointF::new(x as f64, y as f64);
                    g.input.on_pointer_gesture_update(
                        f.now.get() * 1000000,
                        GestureType::Swipe,
                        p,
                        p,
                        1.,
                        0.,
                    );
                }
                17 => {
                    if swiping {
                        g.input.on_pointer_gesture_end(
                            f.now.get() * 1000000,
                            GestureType::Swipe,
                            rand.pick(5) == 0,
                        );
                    }
                    swiping = false;
                }
                18 => fail.set(rand.pick(6) == 0),
                _ => {
                    g.go(rand.pick(400) as i64);
                    f.paint("out");
                    slide.with(|n| n.render(&mut *f.renderer.borrow_mut()));
                }
            }
            check(seed, step, op);
        }
        if swiping {
            g.end();
        }
        f.finish();
        g.go(1000);
        f.finish();
        assert!(ds.animation().is_none(), "seed {seed}");
        check(seed, 2500, -1);
        f.tree
            .mutate(|t| {
                while let Some(w) = m.windows().last() {
                    m.destroy_window(t, w);
                }
                while ds.can_remove_desks() {
                    let last = ds.desks().last().unwrap().clone();
                    ds.remove_desk(t, &last, DesksRestore);
                }
            })
            .unwrap();
        f._scene.root().collect_retired();
    }
}
