// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Actual WM, scene frame and InputManager entry points of tests/overview_test.cpp.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shm_pool::ShmPool, sub_surface::SurfaceHierarchy as Tree,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{
        cursor_shape::CursorShape, event_sink::EventSink, input_manager::InputManager, seat::Seat,
    },
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, RenderState, Renderer},
        texture::{PixelFormat, Texture},
    },
    scene::{
        overview_node::{OverviewNode, desk_bar::OverviewDeskBarNode},
        scene::Scene,
    },
    wm::{
        desks::{DesksCreationRemovalSource::*, DesksSwitchSource::*},
        gestures::wm_gesture_handler::OverviewSwipe,
        overview::overview_controller::{Kind, State},
        types::{FocusPolicy, WindowRole},
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, RectF, Size},
    transform::AffineTransform,
};
use std::{cell::Cell, fs::File, rc::Rc};
#[derive(Default)]
struct Frame {
    state: RenderState,
    source_draws: Vec<u32>,
    blurs: Vec<Rect>,
    next_texture: u32,
}
impl Renderer for Frame {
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
    fn fill_rect(&mut self, _: Rect, _: Color) {}
    fn draw_texture(&mut self, t: &dyn Texture, _: Rect, _: f32) {
        if let Some(id) = t.downcast_ref::<TestTexture>().and_then(|t| t.client) {
            self.source_draws.push(id);
        }
    }
    fn draw_texture_mapped(&mut self, t: &dyn Texture, r: Rect, o: f32, _: &AffineTransform) {
        self.draw_texture(t, r, o);
    }
    fn render_to_texture(
        &mut self,
        t: &mut Option<Box<dyn Texture>>,
        r: Rect,
        _: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        paint(self);
        if t.as_ref().is_none_or(|t| t.size() != r.size()) {
            *t = Some(Box::new(TestTexture {
                size: r.size(),
                client: None,
                meta: Default::default(),
            }));
        }
        true
    }
    fn draw_background_blur(
        &mut self,
        r: Rect,
        _: i32,
        _: Rect,
        _: &lawn_compositor::render::glass::GlassParams,
        _: &lawn_toolkit::ui::path::Path,
        _: u64,
    ) {
        self.blurs.push(r);
    }
}
struct TestTexture {
    size: Size,
    client: Option<u32>,
    meta: lawn_compositor::render::texture::TextureMetadata,
}
impl Texture for TestTexture {
    fn metadata(&self) -> &lawn_compositor::render::texture::TextureMetadata {
        &self.meta
    }
    fn size(&self) -> Size {
        self.size
    }
}
// Source FakeRenderer tracks texture identity; neither method needs the raw SHM pixels.
#[allow(unsafe_code)]
impl lawn_compositor::render::renderer::TextureUploader for Frame {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        _: *const u8,
        _: usize,
        _: i32,
        _: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        self.next_texture += 1;
        Some(Box::new(TestTexture {
            size,
            client: Some(self.next_texture),
            meta: Default::default(),
        }))
    }
    unsafe fn update_texture(
        &mut self,
        _: &dyn Texture,
        _: *const u8,
        _: usize,
        _: i32,
        _: PixelFormat,
        _: &lawn_toolkit::base::region::Region,
    ) -> bool {
        true
    }
}
struct F {
    renderer: std::cell::RefCell<Frame>,
    main: MainLoop,
    scene: Scene,
    tree: SurfaceDispatcher,
    m: Rc<WindowManager>,
    pool: Rc<ShmPool>,
    input: Rc<InputManager>,
    now: Rc<Cell<i64>>,
}
impl F {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let size = Size::new(1000, 800);
        scene.set_size(size);
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let m = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
        let now = Rc::new(Cell::new(1000));
        let cl = now.clone();
        let node = scene
            .root()
            .add_child(OverviewNode::create(Some(Box::new(move || cl.get()))))
            .unwrap();
        let bar = scene
            .root()
            .add_child(OverviewDeskBarNode::create(node.clone()))
            .unwrap();
        tree.mutate(|t| {
            m.set_output_bounds(t, size.into());
            m.set_desk_overlays(t, vec![node.clone(), bar.clone()]);
            input.set_bounds(t, size);
        })
        .unwrap();
        m.overview().set_nodes(Some(node), Some(bar));
        let sink: Rc<dyn EventSink> = m.clone();
        m.overview().set_next(Some(&sink));
        let overview: Rc<dyn EventSink> = m.overview().clone();
        input.set_event_sink(Some(&overview));
        let file = File::from(
            rustix::fs::memfd_create("overview-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(1 << 20).unwrap();
        Self {
            renderer: Default::default(),
            main,
            scene,
            tree,
            m,
            input,
            now,
            pool: ShmPool::create(file.into(), 1 << 20).unwrap(),
        }
    }
    fn edit<R>(&self, f: impl FnOnce(&mut Tree) -> R) -> R {
        self.tree.mutate(f).unwrap()
    }
    fn window(&self, r: Rect) -> Rc<Window> {
        let b: Rc<dyn SurfaceBuffer> = Rc::new(
            self.pool
                .create_buffer(r.size(), 0, r.width() * 4, PixelFormat::Bgrx8888)
                .unwrap(),
        );
        self.edit(|t| {
            let id = t.create_surface();
            t.surface_mut(id)
                .unwrap()
                .attach(Some(&b), Point::default());
            t.commit(id);
            assert!(t.update_surface_texture(id, &mut *self.renderer.borrow_mut()));
            let w = self
                .m
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        requested_size: r.size(),
                        application_id: "app".into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, r);
            self.m.activation().activate(t, Some(&w));
            w
        })
    }
    fn paint(&self) {
        let mut r = self.renderer.borrow_mut();
        r.source_draws.clear();
        r.blurs.clear();
        let v = self.m.output_bounds();
        r.set_output_context(OutputRenderContext {
            output_id: "out".into(),
            logical_viewport: v,
            native_target_size: v.size(),
            scale: 1.,
            ..Default::default()
        });
        r.state_mut().frame_time = self.now.get() as f64;
        self.scene.root().render(&mut *r);
        drop(r);
        self.main.event_loop().dispatch_received().unwrap();
    }
    fn settle(&self) {
        self.paint();
        self.now.set(self.now.get() + 1500);
        self.paint();
        self.paint();
    }
    fn show(&self) {
        assert!(self.edit(|t| self.m.overview().enter(t)));
        self.settle();
        assert_eq!(self.m.overview().state(), State::Shown);
    }
    fn place(&self, w: &Window) -> RectF {
        self.m
            .overview()
            .items()
            .into_iter()
            .find(|i| i.window.id() == w.id())
            .unwrap()
            .bounds
    }
    fn active(&self) -> u64 {
        self.m.activation().active_window().unwrap().id()
    }
    fn point(&self, p: PointF) {
        self.edit(|t| self.input.on_pointer_motion_logical(t, 1000000000, p));
    }
    fn button(&self, down: bool) {
        self.edit(|t| self.input.on_pointer_button(t, 1000000000, 272, down));
    }
    fn click(&self, p: PointF) {
        self.point(p);
        self.button(true);
        self.button(false);
    }
    fn key(&self, k: u32, down: bool) {
        self.edit(|t| {
            self.input
                .on_key(t, 1000000000, k, down, Default::default())
        });
    }
}
#[test]
fn shortcut_spreads_windows_and_returns_to_unchanged_active() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 500, 400));
    let b = f.window(Rect::new(300, 200, 500, 400));
    f.edit(|t| f.m.overview().toggle(t));
    assert_eq!(State::Entering, f.m.overview().state());
    f.settle();
    assert_eq!(State::Shown, f.m.overview().state());
    let x = f.place(&a);
    let y = f.place(&b);
    assert!(!x.intersects(y) && x.x() < y.x());
    let o = f.m.overview();
    assert_eq!(o.bars().len(), 1);
    for r in [x, y] {
        assert!(r.y() >= o.bars()[0].bounds.bottom() && r.width() < 500.);
    }
    f.edit(|t| o.toggle(t));
    assert_eq!(o.state(), State::Exiting);
    f.settle();
    assert_eq!(o.state(), State::Hidden);
    assert!(o.items().is_empty());
    assert_eq!(f.active(), b.id());
}
#[test]
fn selected_window_activates_and_all_places_hold_on_exit() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 360, 260));
    let b = f.window(Rect::new(350, 250, 360, 260));
    f.show();
    let pa = f.place(&a);
    let pb = f.place(&b);
    f.click(pa.center());
    assert_eq!(f.active(), a.id());
    assert_eq!(f.m.overview().state(), State::Exiting);
    assert_eq!((pa, pb), (f.place(&a), f.place(&b)));
    f.settle();
    assert_eq!(f.m.overview().state(), State::Hidden);
}
#[test]
fn keyboard_selects_and_escape_and_empty_click_preserve_focus() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 360, 260));
    let b = f.window(Rect::new(350, 250, 360, 260));
    f.show();
    f.key(105, true);
    f.key(105, false);
    assert_eq!(
        f.m.overview().items()[f.m.overview().selected() as usize]
            .window
            .id(),
        b.id()
    );
    f.key(105, true);
    f.key(105, false);
    f.key(28, true);
    f.key(28, false);
    f.settle();
    assert_eq!(f.active(), a.id());
    f.show();
    f.key(1, true);
    f.key(1, false);
    f.settle();
    assert_eq!(f.active(), a.id());
    f.show();
    f.click(PointF::new(2., 799.));
    f.settle();
    assert_eq!(f.m.overview().state(), State::Hidden);
}
#[test]
fn one_preview_and_new_desk_rename_and_press_reorder() {
    let f = F::new();
    f.show();
    let o = f.m.overview();
    assert_eq!(o.bars()[0].desks.len(), 1);
    f.click(o.bars()[0].new_desk.center());
    assert_eq!(o.bars()[0].desks.len(), 2);
    let two = f.m.desks().desk_at(1).unwrap();
    f.m.desks().set_desk_name(&two, "Work");
    assert_eq!(o.bars()[0].desks[1].name, "Work");
    let from = o.bars()[0].desks[1].bounds.center();
    let to = o.bars()[0].desks[0].bounds.center();
    f.point(from);
    f.button(true);
    assert!(o.bars()[0].desks[1].pressed);
    f.point(to);
    assert!(o.bars()[0].desks[0].dragged);
    f.button(false);
    assert_eq!(f.m.desks().desk_at(0).unwrap().id(), two.id());
    assert_eq!(o.state(), State::Shown);
}
#[test]
fn active_close_immediate_without_strip() {
    let f = F::new();
    let old = f.m.desks().active_desk();
    let second = f.m.desks().new_desk(Keyboard, "Second").unwrap();
    f.show();
    let r = f.m.overview().bars()[0].desks[0].bounds;
    f.point(r.center());
    let close = OverviewDeskBarNode::close_button_rect(r);
    let p = PointF::new(close.x() + 2., close.center().y);
    assert_eq!(
        f.edit(|t| f.m.overview().hit_test(t, p).kind),
        Kind::DeskClose
    );
    f.click(p);
    assert_eq!(1, f.m.desks().desks().len());
    assert_ne!(old.id(), f.m.desks().active_desk().id());
    assert_eq!(second.id(), f.m.desks().active_desk().id());
    assert!(f.m.desks().animation().is_none());
    assert_eq!(f.m.overview().state(), State::Shown);
}
#[test]
fn window_drag_to_new_and_pinned_available_on_each_desk() {
    let f = F::new();
    let w = f.window(Rect::new(100, 100, 350, 300));
    let pinned = f.window(Rect::new(350, 250, 350, 300));
    f.edit(|t| f.m.desks().set_visible_on_all_desks(t, &pinned, true));
    f.show();
    let o = f.m.overview();
    f.point(f.place(&w).center());
    f.button(true);
    f.point(o.bars()[0].new_desk.center());
    f.button(false);
    let other = f.m.desks().desk_at(1).unwrap();
    assert_eq!(f.m.desks().desk_of(&w).unwrap().id(), other.id());
    assert_eq!(1, o.items().len());
    assert_eq!(pinned.id(), o.items()[0].window.id());
    f.edit(|t| {
        o.exit_immediately(t);
        f.m.desks().activate_desk(t, &other, DeskRestored);
    });
    f.show();
    assert_eq!(2, o.items().len());
}
#[test]
fn pointer_cursor_and_minimized_selection_and_panel_pass_through() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 350, 300));
    let b = f.window(Rect::new(200, 100, 350, 300));
    let panel = f.window(Rect::new(200, 750, 350, 50));
    f.edit(|t| {
        panel.set_role(t, WindowRole::Dock);
        panel.set_focus_policy(FocusPolicy::NoFocus);
        f.m.activation().activate(t, Some(&a));
        b.minimize(t);
    });
    // This port now owns the source DockLayoutManager in WindowManager.
    // Its source enter() initially parks a new dock and slides it in over
    // kSlideDurationMs. The original overview-only fixture had no layout;
    // settle the actual native initial slide before testing its hit region.
    let start = f.now.get() as f64;
    f.edit(|t| f.m.dock_layout().advance(t, start));
    f.edit(|t| {
        f.m.dock_layout().advance(
            t,
            start + f64::from(lawn_compositor::wm::dock_layout_manager::SLIDE_DURATION_MS),
        );
    });
    assert_eq!(panel.presentation_offset(), Point::default());
    assert!(!panel.is_presentation_hidden());
    f.show();
    let o = f.m.overview();
    assert_eq!(1, o.items().len());
    assert_eq!(
        f.m.seat().unwrap().cursor_override(),
        Some(CursorShape::Default)
    );
    let p = PointF::new(250., 775.);
    assert_eq!(f.edit(|t| o.hit_test(t, p).kind), Kind::Panel);
    f.click(p);
    assert_eq!(o.state(), State::Shown);
    f.edit(|t| o.exit_immediately(t));
    assert_eq!(f.m.seat().unwrap().cursor_override(), None);
}
#[test]
fn activated_elsewhere_exits_and_output_resize_immediately_reflows() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 350, 300));
    let _b = f.window(Rect::new(400, 200, 350, 300));
    f.show();
    let old = f.place(&a);
    f.edit(|t| f.m.set_output_bounds(t, Rect::new(0, 0, 650, 540)));
    assert_ne!(old, f.place(&a));
    assert_eq!(f.m.overview().bars()[0].output.width(), 650);
    f.edit(|t| f.m.activation().activate(t, Some(&a)));
    assert_eq!(f.m.overview().state(), State::Exiting);
    f.settle();
    assert_eq!(f.active(), a.id());
}
#[test]
fn held_swipe_does_not_complete_and_downward_exit_activates_hover() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 350, 300));
    let _b = f.window(Rect::new(400, 200, 350, 300));
    let o = f.m.overview();
    f.edit(|t| {
        assert!(!o.start_swipe(t, false));
        assert!(o.start_swipe(t, true));
        o.update_swipe(t, 0.91, 1000.);
        o.complete_transition(t);
        assert_eq!(o.state(), State::Entering);
        o.end_swipe(t, 1010.);
    });
    f.settle();
    assert_eq!(o.state(), State::Shown);
    f.point(f.place(&a).center());
    f.edit(|t| {
        assert!(o.start_swipe(t, false));
        o.update_swipe(t, -0.95, 2600.);
        o.end_swipe(t, 2610.);
    });
    f.settle();
    assert_eq!(o.state(), State::Hidden);
    assert_eq!(f.active(), a.id());
}
#[test]
fn original_press_survives_other_windows_but_not_destroyed_target() {
    let f = F::new();
    let a = f.window(Rect::new(0, 100, 300, 300));
    let b = f.window(Rect::new(350, 100, 300, 300));
    let c = f.window(Rect::new(700, 100, 300, 300));
    f.show();
    f.point(f.place(&b).center());
    f.button(true);
    f.edit(|t| f.m.destroy_window(t, &b));
    f.button(false);
    assert_eq!(f.m.overview().state(), State::Shown);
    assert_eq!(f.active(), c.id());
    f.point(f.place(&c).center());
    f.button(true);
    f.edit(|t| f.m.destroy_window(t, &a));
    f.button(false);
    assert_eq!(f.m.overview().state(), State::Exiting);
    assert_eq!(f.active(), c.id());
}
#[test]
fn held_key_release_and_touch_ownership_follow_original_sink() {
    let f = F::new();
    let _a = f.window(Rect::new(0, 100, 300, 300));
    let b = f.window(Rect::new(350, 100, 300, 300));
    let o = f.m.overview();
    assert!(!f.edit(|t| o.key_in_tree(t, 0, 125, true)));
    f.show();
    f.edit(|t| {
        assert!(o.key_in_tree(t, 1, 30, true));
        assert!(!o.key_in_tree(t, 2, 125, false));
        assert!(o.key_in_tree(t, 3, 30, false));
    });
    let p = f.place(&b).center();
    f.edit(|t| {
        assert!(o.touch_down_in_tree(t, 4, 9, p));
        assert!(o.touch_down_in_tree(t, 5, 10, p));
        assert!(o.touch_up_in_tree(t, 6, 10));
        assert_eq!(o.state(), State::Shown);
        assert!(o.touch_up_in_tree(t, 7, 9));
    });
    assert_eq!(o.state(), State::Exiting);
    assert_eq!(f.active(), b.id());
}
#[test]
fn source_drag_size_on_bar_and_on_halfway_return() {
    let f = F::new();
    let w = f.window(Rect::new(100, 100, 500, 400));
    f.m.desks().new_desk(Keyboard, "");
    f.show();
    let place = f.place(&w);
    let o = f.m.overview();
    let drawn = || {
        o.node()
            .unwrap()
            .with(|v| {
                v.behavior::<OverviewNode>()
                    .unwrap()
                    .presented_rect(0, 1., f.now.get() as f64)
            })
            .unwrap()
    };
    f.point(place.center());
    f.button(true);
    f.point(place.center() + PointF::new(40., 10.));
    assert_eq!(drawn().size(), place.size());
    let b = &o.bars()[0];
    let on = b.desks[1].bounds.center();
    f.point(on);
    assert!((drawn().width() - 500. * 124. / 800.).abs() < 0.01);
    assert!((drawn().height() - 400. * 124. / 800.).abs() < 0.01);
    f.point(PointF::new(
        on.x,
        (place.center().y + b.bounds.y() + 124.) / 2.,
    ));
    assert!((drawn().width() - (place.width() + 500. * 124. / 800.) / 2.).abs() < 0.01);
    f.button(false);
    assert_eq!(o.state(), State::Shown);
    assert_eq!(
        f.m.desks().desk_of(&w).unwrap().id(),
        f.m.desks().active_desk().id()
    );
}
#[test]
fn wm_frame_fades_floating_window_without_taking_panel_input() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 500, 400));
    let w = f.window(Rect::new(300, 200, 300, 200));
    f.edit(|t| w.set_always_on_top(t, true));
    let o = f.m.overview();
    f.edit(|t| {
        f.m.on_frame_started_at(t, f.now.get() as f64);
        assert_eq!(w.opacity(), 1.);
        assert!(o.enter(t));
    });
    f.paint();
    f.edit(|t| f.m.on_frame_started_at(t, f.now.get() as f64 + 100.));
    assert!(w.opacity() > 0. && w.opacity() < 1.);
    f.settle();
    f.edit(|t| f.m.on_frame_started_at(t, f.now.get() as f64));
    assert_eq!(0., w.opacity());
    assert_eq!(o.items().len(), 1);
    assert_eq!(o.items()[0].window.id(), a.id());
    assert_ne!(
        f.edit(|t| o.hit_test(t, PointF::new(450., 300.)).kind),
        Kind::Panel
    );
    f.edit(|t| o.toggle(t));
    f.settle();
    f.edit(|t| f.m.on_frame_started_at(t, f.now.get() as f64));
    assert_eq!(1., w.opacity());
}
#[test]
fn click_during_entrance_resolves_presented_rectangle() {
    let f = F::new();
    let a = f.window(Rect::new(100, 100, 400, 300));
    let b = f.window(Rect::new(500, 300, 400, 300));
    assert_eq!(f.active(), b.id());
    let o = f.m.overview();
    assert!(f.edit(|t| o.enter(t)));
    f.paint();
    f.now.set(f.now.get() + 120);
    let n = o.node().unwrap();
    let idx = o
        .items()
        .iter()
        .position(|it| it.window.id() == a.id())
        .unwrap();
    let r = n
        .with(|v| {
            let n = v.behavior::<OverviewNode>().unwrap();
            let p = n.progress(f.now.get() as f64);
            assert!((0.1..0.9).contains(&p));
            n.presented_rect(idx, p, f.now.get() as f64)
        })
        .unwrap();
    f.click(r.center());
    assert_eq!(o.state(), State::Exiting);
    assert_eq!(f.active(), a.id());
}
#[test]
fn real_three_finger_filter_short_flick_and_sideways_landing() {
    use lawn_compositor::{
        input::{gesture_filter::GestureFilter, pointer_gesture_delegate::GestureType},
        wm::gestures::wm_gesture_handler::{MM_PER_UNACCELERATED_UNIT, WmGestureHandler},
    };
    let f = F::new();
    let _w = f.window(Rect::new(100, 100, 500, 400));
    let o = f.m.overview();
    let swipe: Rc<dyn OverviewSwipe> = o.clone();
    let h: Rc<dyn GestureFilter> =
        WmGestureHandler::new(f.m.desks(), f.tree.clone(), None, Some(&swipe));
    f.input.set_gesture_filter(Some(&h));
    let gesture = |x: f64, y: f64| {
        let stamp = f.now.get() * 1_000_000;
        let p = PointF::new(x / MM_PER_UNACCELERATED_UNIT, y / MM_PER_UNACCELERATED_UNIT);
        f.edit(|t| {
            f.input
                .on_pointer_gesture_begin(t, stamp, GestureType::Swipe, 3)
        });
        if y != 0. {
            f.now.set(f.now.get() + 8);
        }
        f.input.on_pointer_gesture_update(
            f.now.get() * 1_000_000,
            GestureType::Swipe,
            p * 5.,
            p,
            1.,
            0.,
        );
        if y != 0. {
            f.now.set(f.now.get() + 9);
        }
        f.input
            .on_pointer_gesture_end(f.now.get() * 1_000_000, GestureType::Swipe, false);
    };
    gesture(0., -6.);
    assert_eq!(State::Entering, o.state());
    f.settle();
    assert_eq!(State::Shown, o.state());
    f.key(1, true);
    f.paint();
    f.now.set(f.now.get() + 60);
    gesture(10., 0.);
    assert_eq!(State::Hidden, o.state());
    f.edit(|t| o.enter(t));
    f.paint();
    f.now.set(f.now.get() + 60);
    gesture(10., 0.);
    assert_eq!(State::Shown, o.state());
}
#[test]
fn removing_and_returning_real_virtual_output_reflows_scene() {
    use lawn_compositor::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::output::Output,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        wm::layer_shell::Margins,
    };
    let f = F::new();
    let display = Rc::new(DisplayManager::default());
    let backend = HeadlessBackend::new(f.tree.clone(), f.main.event_loop(), 2);
    let mut first = Output::default();
    let extra = backend.create_outputs(&mut first);
    let mut models = vec![first];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    f.edit(|t| {
        f.m.set_display_manager(t, Some(&display));
        f.m.set_output_bounds(t, Rect::new(0, 0, 3840, 1080));
        assert!(initialize_virtual(
            &display,
            &mut models,
            "desks-overview-test",
            &[],
            t,
            &f.input
        ));
    });
    let outputs = f.m.output_areas();
    assert_eq!(outputs.len(), 2);
    let zones = [
        Margins {
            top: 32,
            left: 24,
            right: 36,
            ..Default::default()
        },
        Margins {
            left: 48,
            ..Default::default()
        },
    ];
    f.edit(|t| {
        f.m.set_layer_zones(
            t,
            outputs
                .iter()
                .zip(zones)
                .map(|(o, z)| (o.name.clone(), z))
                .collect(),
        )
    });
    let a = f.window(Rect::new(100, 100, 500, 400));
    let b = f.window(Rect::new(2100, 100, 500, 400));
    f.show();
    let o = f.m.overview();
    let primary = o.bars()[0].output;
    let secondary = o.bars()[1].output;
    for ((bar, output), zone) in o.bars().iter().zip(&outputs).zip(zones) {
        assert_eq!(bar.output, output.bounds);
        assert_eq!(bar.bounds.y(), f64::from(output.bounds.y() + zone.top));
        assert_eq!(
            bar.desks[0].bounds.y(),
            f64::from(output.bounds.y() + zone.top + 10)
        );
        assert_eq!(bar.new_desk.y(), bar.desks[0].bounds.y());
        assert_eq!(bar.bounds.x(), f64::from(output.bounds.x() + zone.left));
        assert_eq!(
            bar.bounds.width(),
            f64::from(output.bounds.width() - zone.left - zone.right)
        );
        assert_eq!(OverviewDeskBarNode::slide_offset(bar, 1.), 0.);
        assert_eq!(
            bar.bounds.bottom() + OverviewDeskBarNode::slide_offset(bar, 0.),
            f64::from(output.bounds.top())
        );
    }
    assert!(RectF::from(secondary).contains_rect(f.place(&b)));

    // A real layer reservation changes on the secondary output while
    // Overview is already shown. The first output's logical layout must
    // remain identical; all four current edges constrain the second.
    let stable_window = f.place(&a);
    let old_secondary = f.place(&b);
    let bar_geometry = |index: usize| {
        let bar = &o.bars()[index];
        (
            bar.output,
            bar.bounds,
            bar.desks.iter().map(|desk| desk.bounds).collect::<Vec<_>>(),
            bar.new_desk,
        )
    };
    let stable_bar = bar_geometry(0);
    let old_secondary_bar = bar_geometry(1);
    let side_panel_zones = [
        zones[0],
        Margins {
            top: 170,
            right: 340,
            bottom: 400,
            left: 260,
        },
    ];
    let current_zones: std::collections::BTreeMap<_, _> = outputs
        .iter()
        .zip(side_panel_zones)
        .map(|(o, z)| (o.name.clone(), z))
        .collect();
    // Hold an established window drag on the unaffected output.
    let grab = stable_window.center();
    f.point(grab);
    f.button(true);
    f.point(PointF::new(grab.x + 20., grab.y));
    assert_ne!(f.edit(|t| o.hit_test(t, grab).kind), Kind::Item);
    f.edit(|t| f.m.set_layer_zones(t, current_zones.clone()));
    assert_eq!(o.state(), State::Shown);
    assert_ne!(f.edit(|t| o.hit_test(t, grab).kind), Kind::Item);
    f.point(grab);
    f.button(false);
    assert_eq!(o.state(), State::Shown);
    assert_eq!(f.place(&a), stable_window);
    assert_eq!(bar_geometry(0), stable_bar);
    assert_ne!(f.place(&b), old_secondary);
    assert_ne!(bar_geometry(1), old_secondary_bar);
    let current_area = secondary.adjusted(260, 170, -340, -400);
    assert_eq!(f.m.output_areas()[1].work_area, current_area);
    let changed_bar = &o.bars()[1];
    assert_eq!(changed_bar.bounds.x(), f64::from(current_area.x()));
    assert_eq!(changed_bar.bounds.y(), f64::from(current_area.y()));
    assert_eq!(changed_bar.bounds.width(), f64::from(current_area.width()));
    assert!(RectF::from(current_area).contains_rect(changed_bar.bounds));
    for desk in &changed_bar.desks {
        assert!(changed_bar.bounds.contains_rect(desk.bounds));
    }
    assert!(changed_bar.bounds.contains_rect(changed_bar.new_desk));
    assert!(RectF::from(current_area).contains_rect(f.place(&b)));
    assert!(f.place(&b).top() >= changed_bar.bounds.bottom());

    // An exclusive-zone notification with no effective current output
    // area change must not restart or even rewrite the Overview layout.
    let revisions =
        || [o.node(), o.desk_bar()].map(|node| node.unwrap().with(|v| v.revision()).unwrap());
    let before = revisions();
    let mut no_effect = current_zones;
    no_effect.insert(
        "unpublished-output".into(),
        Margins {
            left: 90,
            ..Default::default()
        },
    );
    f.edit(|t| f.m.set_layer_zones(t, no_effect));
    assert_eq!(revisions(), before);
    assert_eq!(f.place(&a), stable_window);
    assert_eq!(bar_geometry(0), stable_bar);

    let mut both = display.applied().unwrap();
    let mut one = both.clone();
    one.revision += 1;
    one.logical_displays.retain(|d| d.bounds == primary);
    one.placements.clear();
    assert!(display.install_applied(one, None));
    assert_eq!(State::Shown, o.state());
    assert_eq!(o.bars().len(), 1);
    assert_eq!(o.items().len(), 2);
    assert!(
        RectF::from(primary).contains_rect(f.place(&a))
            && RectF::from(primary).contains_rect(f.place(&b))
    );
    both.revision += 2;
    assert!(display.install_applied(both, None));
    assert_eq!(2, o.bars().len());
    assert_eq!(o.bars()[1].output, secondary);
    for n in [o.node(), o.desk_bar()] {
        assert_eq!(
            n.unwrap().with(|v| v.geometry()),
            Some(primary.united(secondary))
        );
    }
}

#[test]
fn glass_surface_draws_blur_at_overview_destination() {
    let f = F::new();
    let w = f.window(Rect::new(100, 100, 500, 400));
    let id = w.root_surface().unwrap();
    f.edit(|t| {
        t.surface_mut(id)
            .unwrap()
            .set_background_blur(Rect::new(0, 0, 100, 400), 10);
        t.commit(id);
    });
    f.show();
    f.paint();
    let p = f.place(&w);
    let k = p.width() / 500.;
    let r = f.renderer.borrow();
    assert_eq!(
        r.blurs,
        vec![
            RectF::new(p.x(), p.y(), 100. * k, 400. * k).to_enclosing_rect(),
            f.m.overview().bars()[0].new_desk.to_enclosing_rect()
        ]
    );
}
#[test]
fn blurred_window_entrance_reuses_real_window_animation_cache() {
    let f = F::new();
    let w = f.window(Rect::new(100, 100, 500, 400));
    let id = w.root_surface().unwrap();
    f.edit(|t| {
        t.surface_mut(id)
            .unwrap()
            .set_background_blur(Rect::new(0, 0, 100, 400), 10);
        t.commit(id);
    });
    f.paint();
    assert!(f.renderer.borrow().source_draws.contains(&1));
    f.show();
    f.edit(|t| f.m.overview().exit(t, None));
    f.settle();
    assert_eq!(f.m.overview().state(), State::Hidden);
    assert!(f.edit(|t| f.m.overview().enter(t)));
    f.paint();
    assert!(!f.renderer.borrow().source_draws.contains(&1));
}
#[test]
fn hidden_windows_are_present_in_inactive_desk_captures() {
    let f = F::new();
    let _a = f.window(Rect::new(100, 100, 500, 400));
    let ds = f.m.desks();
    let two = ds.new_desk(Keyboard, "").unwrap();
    f.edit(|t| ds.activate_desk(t, &two, DeskSwitchShortcut));
    let w = f.window(Rect::new(200, 100, 500, 400));
    f.edit(|t| ds.activate_desk(t, &ds.desk_at(0).unwrap(), DeskSwitchShortcut));
    assert!(!w.is_visible());
    f.show();
    f.m.overview().desk_bar().unwrap().with(|n| {
        n.behavior::<OverviewDeskBarNode>()
            .unwrap()
            .invalidate_previews(n)
    });
    f.paint();
    f.paint();
    assert!(f.renderer.borrow().source_draws.contains(&2));
}
