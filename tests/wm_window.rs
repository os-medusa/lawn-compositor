// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source scenarios: tests/wm_test.cpp and tests/window_visual_test.cpp.
// WindowManager policy is not implemented in this fixture: the host only
// supplies an output, window ownership, and observes the listed callbacks.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::SurfaceHierarchy,
        surface::{SurfaceBuffer, WindowLevel},
    },
    core::main_loop::MainLoop,
    decoration::window_visual_style::WindowVisualStyle,
    input::types::Timestamp,
    render::texture::PixelFormat,
    scene::{
        node::NodeView,
        scene::Scene,
        window_animation::{AnimationStyle, AnimationType, WindowAnimation},
        window_visual_node::{WindowVisualMode, WindowVisualNode},
    },
    wm::{
        types::{Insets, WindowRole, WindowStateType as State, WindowType},
        window::{Window, WindowHost, WindowObserverId},
        window_frame::{FrameArea, FrameProvider, WindowFrame},
        window_modality_controller::modal_transient,
        window_observer::WindowObserver,
        window_visual_controller::WindowVisualController,
        wm_event::WmEvent,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, RectF, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn output() -> Rect {
    Rect::new(0, 0, 1000, 800)
}
fn initial() -> Rect {
    Rect::new(100, 100, 300, 200)
}

#[derive(Default)]
struct Frame;
impl WindowFrame for Frame {
    fn extents(&self) -> Insets {
        Insets::new(0, 28, 0, 0)
    }
    fn input_bounds(&self) -> Rect {
        Rect::default()
    }
    fn area_at(&self, _: PointF) -> FrameArea {
        FrameArea::None
    }
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) -> bool {
        false
    }
    fn on_pointer_button(&self, _: Timestamp, _: PointF, _: bool) -> bool {
        false
    }
    fn on_pointer_leave(&self) {}
    fn is_tracking_press(&self) -> bool {
        false
    }
}
struct Provider;
impl FrameProvider for Provider {
    fn create_frame(&self, _: &Window) -> Option<Rc<dyn WindowFrame>> {
        Some(Rc::new(Frame))
    }
    fn default_extents(&self) -> Insets {
        Frame.extents()
    }
}
struct Host {
    output: Cell<Rect>,
    work: Cell<Rect>,
    windows: RefCell<Vec<Rc<Window>>>,
    restacks: Cell<usize>,
    stacking: Cell<usize>,
    destroyed: Cell<usize>,
    prompted: Cell<usize>,
    wait: Cell<bool>,
}
impl Default for Host {
    fn default() -> Self {
        Self {
            output: Cell::new(output()),
            work: Cell::new(output()),
            windows: RefCell::default(),
            restacks: Cell::new(0),
            stacking: Cell::new(0),
            destroyed: Cell::new(0),
            prompted: Cell::new(0),
            wait: Cell::new(false),
        }
    }
}
impl WindowHost for Host {
    fn output_bounds(&self) -> Rect {
        self.output.get()
    }
    fn work_area_for(&self, _: &Window, _: Option<Rect>) -> Rect {
        self.work.get()
    }
    fn windows(&self) -> Vec<Rc<Window>> {
        self.windows.borrow().clone()
    }
    fn frame_provider(&self) -> Option<Rc<dyn FrameProvider>> {
        Some(Rc::new(Provider))
    }
    fn restack_scene(&self, _: &mut SurfaceHierarchy) {
        self.restacks.set(self.restacks.get() + 1);
    }
    fn on_window_stacking_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {
        self.stacking.set(self.stacking.get() + 1);
    }
    fn activate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        w.set_active_internal(t, true);
    }
    fn deactivate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        w.set_active_internal(t, false);
    }
    fn destroy_window(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.windows.borrow_mut().retain(|x| x.id() != w.id());
        w.shutdown(t);
        self.destroyed.set(self.destroyed.get() + 1);
    }
    fn prompt_not_responding(&self, _: &Window) -> bool {
        self.prompted.set(self.prompted.get() + 1);
        self.wait.get()
    }
}
struct Fixture {
    _main: MainLoop,
    scene: Scene,
    dispatcher: SurfaceDispatcher,
    host: Rc<Host>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        Self {
            _main: main,
            scene,
            dispatcher,
            host: Rc::new(Host::default()),
        }
    }
    fn create(&self, bounds: Rect, kind: WindowType, root: bool) -> Rc<Window> {
        self.dispatcher
            .mutate(|t| {
                let root = root.then(|| t.create_surface());
                let h: Rc<dyn WindowHost> = self.host.clone();
                let w = Window::new(
                    t,
                    self.dispatcher.clone(),
                    Some(&h),
                    root,
                    "Test".into(),
                    kind,
                )
                .unwrap();
                self.host.windows.borrow_mut().push(w.clone());
                w.set_bounds(t, bounds);
                w
            })
            .unwrap()
    }
    fn window(&self, bounds: Rect) -> Rc<Window> {
        self.create(bounds, WindowType::Normal, false)
    }
    fn edit(&self, edit: impl FnOnce(&mut SurfaceHierarchy)) {
        self.dispatcher.mutate(edit).unwrap();
    }
    fn visual(&self, w: &Window) -> lawn_compositor::scene::window_visual_node::WindowVisualState {
        self.dispatcher
            .read(|t| WindowVisualController::evaluate(w, t, &WindowVisualStyle::default()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let windows = std::mem::take(&mut *self.host.windows.borrow_mut());
        self.dispatcher
            .mutate(|t| {
                for w in windows {
                    w.shutdown(t);
                }
            })
            .unwrap();
    }
}

#[test]
fn maximize_fullscreen_and_minimize_restore_through_original_layers() {
    let f = Fixture::new();
    let w = f.window(initial());
    let work = Rect::new(0, 28, 1000, 722);
    f.host.work.set(work);
    f.edit(|t| {
        w.maximize(t);
        assert_eq!(w.state_type(), State::Maximized);
        assert_eq!(w.bounds(), work);
        assert_eq!(w.state().restore_bounds(), initial());
        w.set_fullscreen(t, true);
        assert_eq!(w.bounds(), output());
        w.minimize(t);
        assert!(!w.is_visible());
        w.restore(t);
        assert_eq!(w.state_type(), State::Fullscreen);
        assert!(w.is_visible());
        w.restore(t);
        assert_eq!(w.state_type(), State::Maximized);
        assert_eq!(w.bounds(), work);
        w.restore(t);
        assert_eq!(w.bounds(), initial());
        assert!(!w.state().has_restore_bounds());
        w.set_fullscreen(t, true);
        w.restore(t);
        assert_eq!(w.state_type(), State::Normal);
        assert_eq!(w.bounds(), initial());
    });
}
#[test]
fn restore_skips_snap_that_no_longer_fits_and_non_resizable_maximize() {
    let f = Fixture::new();
    let w = f.window(initial());
    f.edit(|t| {
        w.set_minimum_size(Size::new(300, 200));
        w.snap_primary(t);
        assert_eq!(w.state_type(), State::PrimarySnapped);
        w.minimize(t);
        f.host.output.set(Rect::new(0, 0, 500, 800));
        f.host.work.set(Rect::new(0, 0, 500, 800));
        assert!(!w.state().can_snap());
        w.restore(t);
        assert_eq!(w.state_type(), State::Normal);
        assert_eq!(w.bounds(), initial());
        w.set_resizable(false);
        w.maximize(t);
        assert_eq!(w.state_type(), State::Normal);
        w.state().on_event(t, WmEvent::ToggleFullscreen);
        assert_eq!(w.state_type(), State::Normal);
    });
}
#[test]
fn work_area_sized_restore_insets_only_after_maximizing() {
    let f = Fixture::new();
    let w = f.window(output());
    f.edit(|t| {
        w.maximize(t);
        w.restore(t);
        assert_eq!(w.bounds(), output().adjusted(10, 10, -10, -10));
        w.set_bounds(t, output());
        w.minimize(t);
        w.restore(t);
        assert_eq!(w.bounds(), output());
        w.set_fullscreen(t, true);
        w.set_fullscreen(t, false);
        assert_eq!(w.bounds(), output());
    });
}
#[test]
fn request_bounds_and_work_area_change_match_state() {
    let f = Fixture::new();
    let w = f.window(initial());
    f.edit(|t| {
        let new = Rect::new(50, 60, 400, 300);
        w.request_bounds(t, new);
        assert_eq!(w.bounds(), new);
        w.maximize(t);
        w.request_bounds(t, Rect::new(0, 0, 100, 100));
        assert_eq!(w.bounds(), output());
        let shrunk = Rect::new(0, 0, 640, 480);
        f.host.work.set(shrunk);
        w.state().on_event(t, WmEvent::WorkAreaChanged);
        assert_eq!(w.bounds(), shrunk);
        w.minimize(t);
        let restored = Rect::new(30, 30, 200, 150);
        w.request_bounds(t, restored);
        w.restore(t);
        assert_eq!(w.state_type(), State::Maximized);
        w.restore(t);
        assert_eq!(w.bounds(), restored);
    });
}
struct Observer {
    restored: Cell<usize>,
    destroyed: Cell<usize>,
    content: Cell<usize>,
    bounds: Cell<usize>,
    remove: Cell<Option<WindowObserverId>>,
}
impl Default for Observer {
    fn default() -> Self {
        Self {
            restored: Cell::new(0),
            destroyed: Cell::new(0),
            content: Cell::new(0),
            bounds: Cell::new(0),
            remove: Cell::new(None),
        }
    }
}
impl WindowObserver for Observer {
    fn on_window_restore_finished(&self, _: &mut SurfaceHierarchy, _: &Window) {
        self.restored.set(self.restored.get() + 1);
    }
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, _: &Window) {
        self.destroyed.set(self.destroyed.get() + 1);
    }
    fn on_window_content_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {
        self.content.set(self.content.get() + 1);
    }
    fn on_window_bounds_changed(&self, _: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        self.bounds.set(self.bounds.get() + 1);
        if let Some(id) = self.remove.take() {
            w.remove_observer(id);
        }
    }
}
#[test]
fn hidden_minimized_window_restore_without_animation_is_immediate() {
    let f = Fixture::new();
    let w = f.window(initial());
    let observer = Rc::new(Observer::default());
    let erased: Rc<dyn WindowObserver> = observer.clone();
    w.add_observer(&erased);
    f.edit(|t| {
        w.minimize(t);
        w.set_hidden(t, true);
        assert!(!w.is_visible());
        w.restore(t);
        assert_eq!(observer.restored.get(), 1);
        assert_eq!(w.state_type(), State::Normal);
        assert!(!w.is_visible());
        w.minimize(t);
        w.set_hidden(t, false);
        assert!(!w.is_visible());
        w.restore(t);
        assert!(w.is_visible());
        assert_eq!(observer.restored.get(), 2);
        w.maximize(t);
        w.restore(t);
        assert_eq!(observer.restored.get(), 2);
    });
}
#[test]
fn minimize_geometry_tracks_dock_and_lands_on_output_edge() {
    let f = Fixture::new();
    let w = f.window(initial());
    let dock = f.window(Rect::new(100, 700, 800, 80));
    f.edit(|t| {
        let icon = Rect::new(10, 8, 48, 48);
        w.set_minimized_geometry_panel(t, Some(&dock), icon);
        assert_eq!(w.minimized_geometry(), Rect::new(110, 708, 48, 48));
        dock.set_presentation_offset(t, Point::new(0, 100));
        assert_eq!(w.minimized_geometry(), Rect::new(110, 799, 48, 1));
        dock.set_presentation_offset(t, Point::new(0, 50));
        assert_eq!(w.minimized_geometry(), Rect::new(110, 758, 48, 48));
        dock.set_presentation_offset(t, Point::default());
        for bounds in [
            Rect::new(600, 700, 300, 80),
            Rect::new(200, 500, 300, 80),
            Rect::new(0, 600, 300, 80),
        ] {
            dock.set_bounds(t, bounds);
            assert_eq!(
                w.minimized_geometry(),
                icon.translated(bounds.x(), bounds.y())
            );
            w.minimize(t);
            w.restore(t);
            assert_eq!(
                w.minimized_geometry(),
                icon.translated(bounds.x(), bounds.y())
            );
        }
        f.host.destroy_window(t, &dock);
        assert!(w.minimized_geometry().is_empty());
        w.set_minimized_geometry(t, Rect::new(20, 30, 40, 40));
        assert_eq!(w.minimized_geometry(), Rect::new(20, 30, 40, 40));
    });
}
#[test]
fn transient_parent_cycles_and_destroying_parent_or_child() {
    let f = Fixture::new();
    let a = f.window(initial());
    let b = f.window(initial());
    let c = f.window(initial());
    f.edit(|t| {
        assert!(b.set_transient_parent(t, Some(&a)));
        assert!(c.set_transient_parent(t, Some(&b)));
        assert!(!a.set_transient_parent(t, Some(&c)));
        assert!(!a.set_transient_parent(t, Some(&a)));
        assert_eq!(a.transient_children()[0].id(), b.id());
        assert!(c.set_transient_parent(t, Some(&a)));
        assert!(b.transient_children().is_empty());
        assert_eq!(
            a.transient_children()
                .iter()
                .map(|w| w.id())
                .collect::<Vec<_>>(),
            vec![b.id(), c.id()]
        );
        f.host.destroy_window(t, &b);
        assert_eq!(a.transient_children()[0].id(), c.id());
        f.host.destroy_window(t, &a);
        assert!(c.transient_parent().is_none());
    });
}
#[test]
fn modal_dim_and_sheet_policies_follow_source() {
    let f = Fixture::new();
    let a = f.window(initial());
    let b = f.window(initial());
    let c = f.window(initial());
    let dim = WindowVisualStyle::default().dim_opacity;
    f.edit(|t| {
        assert!(b.set_transient_parent(t, Some(&a)));
        assert!(c.set_transient_parent(t, Some(&b)));
        assert!(modal_transient(&a).is_none());
        b.set_modal(t, true);
        c.set_modal(t, true);
        assert_eq!(modal_transient(&a).unwrap().id(), c.id());
        c.minimize(t);
        assert_eq!(modal_transient(&a).unwrap().id(), b.id());
    });
    assert_eq!(f.visual(&a).dim_opacity, dim);
    assert_eq!(f.visual(&b).dim_opacity, 0.);
    f.edit(|t| {
        a.maximize(t);
    });
    assert_eq!(f.visual(&a).dim_opacity, dim);
    f.edit(|t| {
        a.set_role(t, WindowRole::Notification);
    });
    assert_eq!(f.visual(&a).dim_opacity, 0.);
    f.edit(|t| {
        b.set_role(t, WindowRole::Sheet);
        b.set_responsive(t, false);
    });
    let state = f.visual(&b);
    assert_eq!(state.mode, WindowVisualMode::ServerExterior);
    assert!(state.clip_content && state.draw_outline);
    assert_eq!(state.dim_opacity, dim);
    f.edit(|t| {
        b.set_responsive(t, true);
        a.set_visible(t, false);
    });
    assert!(!b.is_visible());
    assert_eq!(f.visual(&b).dim_opacity, 0.);
}
#[test]
fn visual_ownership_frame_content_geometry_and_fullscreen() {
    let f = Fixture::new();
    let w = f.window(Rect::new(30, 40, 400, 300));
    let s = f.visual(&w);
    assert_eq!(s.mode, WindowVisualMode::ServerExterior);
    assert!(s.clip_content && s.draw_outline);
    assert_eq!(s.shape.radius, 14.);
    assert_eq!(s.outline_width_px, 1.);
    f.edit(|t| {
        w.activate(t);
        w.set_client_exterior_insets(t, Insets::new(12, 12, 12, 12));
    });
    assert_eq!(
        f.visual(&w).outline_color,
        WindowVisualStyle::default().active_outline
    );
    let content = w.content_bounds();
    f.edit(|t| w.set_decorated(t, true));
    assert_eq!(w.content_bounds(), content);
    assert_eq!(w.frame_insets(), Frame.extents());
    assert_eq!(f.visual(&w).mode, WindowVisualMode::ServerFrame);
    f.edit(|t| w.maximize(t));
    assert_eq!(f.visual(&w).shape.radius, 14.);
    f.edit(|t| {
        w.restore(t);
        w.set_fullscreen(t, true);
    });
    let state = f.visual(&w);
    assert_eq!(state.shape.radius, 0.);
    assert!(!state.draw_outline);
    assert!(state.clip_content);
    f.edit(|t| {
        w.set_fullscreen(t, false);
        w.set_decorated(t, false);
    });
    assert_eq!(w.content_bounds(), content);
    assert_eq!(f.visual(&w).shape.radius, 14.);
    f.edit(|t| {
        w.set_role(t, WindowRole::Notification);
    });
    assert_eq!(f.visual(&w).mode, WindowVisualMode::PreserveClient);
    let small = f.window(Rect::new(0, 0, 18, 10));
    assert_eq!(f.visual(&small).shape.radius, 5.);
}
#[test]
fn observer_membership_and_native_surface_lifetime() {
    let f = Fixture::new();
    let w = f.create(initial(), WindowType::Normal, true);
    let a = Rc::new(Observer::default());
    let b = Rc::new(Observer::default());
    let a_erased: Rc<dyn WindowObserver> = a.clone();
    let b_erased: Rc<dyn WindowObserver> = b.clone();
    let own = w.add_observer(&a_erased);
    assert_eq!(w.add_observer(&a_erased), own);
    let other = w.add_observer(&b_erased);
    a.remove.set(Some(other));
    let root = w.root_surface().unwrap();
    let animation = w.node().unwrap();
    let visual = w.visual_node().unwrap();
    f.edit(|t| {
        let native = t.surface_node(root).unwrap();
        assert_eq!(native.with(NodeView::parent), Some(Some(visual.clone())));
        assert_eq!(visual.with(NodeView::parent), Some(Some(animation.clone())));
        w.set_bounds(t, Rect::new(190, 200, 320, 220));
        assert_eq!(a.bounds.get(), 1);
        assert_eq!(b.bounds.get(), 0);
        assert!(!w.has_observer(other));
        w.set_surface_origin(t, Point::new(3, 4));
        assert_eq!(native.with(NodeView::position), Some(Point::new(3, 4)));
        assert_eq!(animation.with(NodeView::geometry), Some(w.bounds()));
        w.set_presentation_offset(t, Point::new(0, 15));
        assert_eq!(
            animation.with(NodeView::position),
            Some(Point::new(190, 215))
        );
        assert_eq!(a.content.get(), 1);
        t.destroy_surface(root);
        assert!(w.is_retired());
        assert!(w.root_surface().is_none());
        assert!(!native.is_alive());
        assert_eq!(f.host.destroyed.get(), 1);
        assert_eq!(a.destroyed.get(), 1);
        assert_eq!(b.destroyed.get(), 0);
    });
}
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"lawn-window-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
#[test]
fn native_surface_hints_and_state_drive_real_scene_nodes() {
    let f = Fixture::new();
    let w = f.create(initial(), WindowType::Normal, true);
    let id = w.root_surface().unwrap();
    let anim = w.node().unwrap();
    let visual = w.visual_node().unwrap();
    f.edit(|t| {
        let pixels = buffer(Size::new(240, 180));
        t.surface_mut(id)
            .unwrap()
            .attach(Some(&pixels), Point::default());
        t.commit(id);
        assert_eq!(w.presented_bounds(t), Rect::new(0, 0, 240, 180));
        let state = visual
            .with(|n| n.behavior::<WindowVisualNode>().unwrap().state())
            .unwrap();
        assert_eq!(state.shape.bounds, RectF::new(0., 0., 240., 180.));
        t.set_opacity(id, 0.6);
        w.set_opacity(0.5);
        assert!(
            (anim
                .with(|n| n.behavior::<WindowAnimation>().unwrap().opacity())
                .unwrap()
                - 0.3)
                .abs()
                < 1e-6
        );
        t.set_shadow_opacity(id, 0.4);
        assert_eq!(w.shadow_opacity(), 0.4);
        t.set_always_on_top(id, true);
        assert!(w.is_always_on_top());
        t.set_level(id, WindowLevel::AboveDock);
        assert!(w.is_above_dock());
        assert!(f.host.stacking.get() >= 2);
        w.minimize(t);
        assert_eq!(
            anim.with(|n| n.behavior::<WindowAnimation>().unwrap().animation_type()),
            Some(AnimationType::Minimize)
        );
        assert!(!anim.with(NodeView::is_visible).unwrap());
        assert!(t.surface(id).unwrap().has_contents());
        t.commit(id);
        assert!(!anim.with(NodeView::is_visible).unwrap());
        w.restore(t);
        assert_eq!(
            anim.with(|n| n.behavior::<WindowAnimation>().unwrap().animation_type()),
            Some(AnimationType::Restore)
        );
        assert!(anim.with(NodeView::is_visible).unwrap());
        w.set_role(t, WindowRole::Dock);
        assert_eq!(
            anim.with(|n| n.behavior::<WindowAnimation>().unwrap().style()),
            Some(AnimationStyle::None)
        );
        w.shutdown(t);
        assert_eq!(
            t.surface_node(id).unwrap().with(NodeView::parent),
            Some(Some(f.scene.root().reference()))
        );
    });
}
#[test]
fn close_ping_and_force_quit_callbacks_follow_response_policy() {
    let f = Fixture::new();
    let w = f.window(initial());
    let counts = Rc::new([Cell::new(0), Cell::new(0), Cell::new(0)]);
    for (index, setter) in [
        (
            0,
            Window::set_close_callback as fn(&Window, Option<Rc<dyn Fn()>>),
        ),
        (1, Window::set_ping_callback),
        (2, Window::set_kill_callback),
    ] {
        let counts = counts.clone();
        setter(
            &w,
            Some(Rc::new(move || counts[index].set(counts[index].get() + 1))),
        );
    }
    w.request_close();
    assert_eq!(
        [counts[0].get(), counts[1].get(), counts[2].get()],
        [1, 1, 0]
    );
    f.edit(|t| w.set_responsive(t, false));
    w.request_close();
    assert_eq!(counts[2].get(), 1);
    f.host.wait.set(true);
    w.request_close();
    assert_eq!(counts[2].get(), 1);
    assert_eq!(f.host.prompted.get(), 2);
    f.edit(|t| w.set_role(t, WindowRole::Panel));
    w.ping();
    assert_eq!(counts[1].get(), 1);
}
