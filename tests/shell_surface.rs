// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Original tests/shell_surface_test.cpp configure/geometry/toplevel subset,
// using actual WindowManager and SurfaceHierarchy, no fake XDG global.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::SurfaceHierarchy,
        surface::{ResizeAnchor, SurfaceBuffer},
    },
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::texture::PixelFormat,
    wm::{
        shell_surface::{ConfigureState, Role, ShellSurface},
        types::WindowStateType as State,
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"lawn-shell-geometry".as_ptr(), libc::MFD_CLOEXEC) };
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
struct Recorder {
    serial: Cell<u32>,
    states: RefCell<Vec<(u32, ConfigureState)>>,
}
impl Recorder {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            serial: Cell::new(0),
            states: RefCell::default(),
        })
    }
    fn last(&self) -> (u32, ConfigureState) {
        *self.states.borrow().last().unwrap()
    }
}
struct Fixture {
    _main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    seat: Rc<Seat>,
    buffers: RefCell<Vec<Rc<dyn SurfaceBuffer>>>,
    _scene: Option<lawn_compositor::scene::scene::Scene>,
}
impl Fixture {
    fn new() -> Self {
        Self::with_scene(false)
    }
    fn with_scene(with_scene: bool) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = with_scene.then(lawn_compositor::scene::scene::Scene::default);
        let dispatcher = if let Some(scene) = scene.as_ref() {
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root())
        } else {
            SurfaceDispatcher::new(main.event_loop().clone())
        };
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        Self {
            _main: main,
            dispatcher,
            manager,
            seat,
            buffers: RefCell::default(),
            _scene: scene,
        }
    }
    fn shell(&self) -> (Rc<ShellSurface>, Rc<Recorder>) {
        let shell = self
            .dispatcher
            .mutate(|t| {
                let id = t.create_surface();
                ShellSurface::new(t, self.dispatcher.clone(), &self.manager, id).unwrap()
            })
            .unwrap();
        let recorder = Recorder::new();
        let capture = recorder.clone();
        shell.set_configure_callback(Some(Rc::new(move |state| {
            let serial = capture.serial.get() + 1;
            capture.serial.set(serial);
            capture.states.borrow_mut().push((serial, state));
            serial
        })));
        (shell, recorder)
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.dispatcher.mutate(f).unwrap();
    }
    fn attach(&self, t: &mut SurfaceHierarchy, shell: &ShellSurface, size: Size) {
        let b = buffer(size);
        t.surface_mut(shell.root_surface().unwrap())
            .unwrap()
            .attach(Some(&b), Point::default());
        self.buffers.borrow_mut().push(b);
    }
    fn map(&self, s: &ShellSurface, r: &Recorder, size: Size) {
        self.edit(|t| {
            assert!(s.set_toplevel(t));
            t.commit(s.root_surface().unwrap());
            assert!(s.acknowledge_configure(r.last().0));
            self.attach(t, s, size);
            t.commit(s.root_surface().unwrap());
        });
    }
}
#[test]
fn original_initial_configure_role_and_map_after_ack() {
    let f = Fixture::new();
    let (s, r) = f.shell();
    f.edit(|t| {
        let id = s.root_surface().unwrap();
        t.commit(id);
        assert!(r.states.borrow().is_empty());
        assert!(s.window().is_none());
        assert!(s.set_toplevel(t));
        assert!(!s.set_toplevel(t));
        assert!(t.has_role(id));
        t.commit(id);
        assert_eq!(r.states.borrow().len(), 1);
        assert_eq!(r.last().1.size, Size::default());
        assert_eq!(r.last().1.state_type, State::Normal);
        assert!(!r.last().1.activated);
        t.commit(id);
        assert_eq!(r.states.borrow().len(), 1);
        assert!(!s.acknowledge_configure(999));
        assert!(s.acknowledge_configure(r.last().0));
        assert!(!s.acknowledge_configure(r.last().0));
        self::Fixture::attach(&f, t, &s, Size::new(300, 200));
        t.commit(id);
        let w = s.window().unwrap();
        assert_eq!(w.bounds().size(), Size::new(300, 200));
        assert!(w.is_visible() && w.is_active());
        assert_eq!(f.seat.focused_surface(), Some(id));
        assert!(r.last().1.activated);
    });
}
#[test]
fn original_initial_state_and_restore_geometry() {
    let f = Fixture::new();
    let (s, r) = f.shell();
    f.edit(|t| {
        let id = s.root_surface().unwrap();
        s.set_toplevel(t);
        s.maximize(t);
        t.commit(id);
        let (serial, state) = r.last();
        assert_eq!(state.size, Size::new(1000, 800));
        assert_eq!(state.state_type, State::Maximized);
        assert!(s.acknowledge_configure(serial));
        t.surface_mut(id)
            .unwrap()
            .set_restore_size(Size::new(300, 200));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(id);
        let w = s.window().unwrap();
        assert!(w.state().is_maximized());
        assert_eq!(w.state().restore_bounds(), Rect::new(350, 300, 300, 200));
        s.set_fullscreen(t, true);
        assert!(w.state().is_fullscreen());
        s.set_fullscreen(t, false);
        assert!(w.state().is_maximized());
        s.unmaximize(t);
        assert_eq!(w.bounds(), Rect::new(350, 300, 300, 200));
    });
    let (s, r) = f.shell();
    f.edit(|t| {
        s.set_toplevel(t);
        s.set_fullscreen(t, true);
        t.commit(s.root_surface().unwrap());
        assert_eq!(r.last().1.size, Size::new(1000, 800));
        assert_eq!(r.last().1.state_type, State::Fullscreen);
    });
}
#[test]
fn original_ack_drains_older_and_rejects_superseded_unknown_duplicate() {
    let f = Fixture::new();
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(300, 200));
    f.edit(|t| {
        let w = s.window().unwrap();
        let old = r.last().0;
        w.request_bounds(t, Rect::new(100, 100, 400, 200));
        let middle = r.last().0;
        w.request_bounds(t, Rect::new(120, 100, 500, 200));
        let latest = r.last().0;
        assert!(latest > middle && middle > old);
        assert!(s.pending_configure_count() >= 3);
        assert!(s.acknowledge_configure(latest));
        assert!(!s.has_pending_configures());
        for stale in [old, middle, latest, latest + 1000] {
            assert!(!s.acknowledge_configure(stale));
        }
    });
}
#[test]
fn original_pending_geometry_constraints_and_client_center_resize() {
    let f = Fixture::new();
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(300, 200));
    f.edit(|t| {
        let id = s.root_surface().unwrap();
        let w = s.window().unwrap();
        assert!(s.acknowledge_configure(r.last().0));
        s.set_geometry(Rect::new(10, 15, 280, 170));
        s.set_minimum_size(Size::new(280, 170));
        s.set_maximum_size(Size::new(280, 170));
        assert_eq!(s.visible_bounds(t), Rect::new(0, 0, 300, 200));
        assert!(w.is_resizable());
        t.commit(id);
        assert_eq!(s.visible_bounds(t), Rect::new(10, 15, 280, 170));
        assert!(!w.is_resizable());
        assert_eq!(w.surface_origin(), Point::new(-10, -15));
        assert_eq!(w.client_exterior_insets().left, 10);
        assert_eq!(w.client_exterior_insets().right, 10);
        assert!(s.acknowledge_configure(r.last().0));
        s.set_minimum_size(Size::default());
        s.set_maximum_size(Size::default());
        s.set_geometry(Rect::default());
        t.commit(id);
        assert!(w.is_resizable());
        assert!(s.acknowledge_configure(r.last().0));
        t.commit(id);
        assert_eq!(w.bounds().size(), Size::new(300, 200));
        assert_eq!(w.surface_origin(), Point::default());
        t.surface_mut(id)
            .unwrap()
            .set_resize_anchor(ResizeAnchor::Center);
        let center = w.bounds().center();
        f.attach(t, &s, Size::new(400, 300));
        t.commit(id);
        assert_eq!(w.bounds().size(), Size::new(400, 300));
        assert_eq!(w.bounds().center(), center);
        t.surface_mut(id)
            .unwrap()
            .set_input_region(&Region::from_rects(&[Rect::new(5, 6, 390, 280)]));
        t.commit(id);
        assert_eq!(w.client_input_insets().left, 5);
        assert_eq!(w.client_input_insets().top, 6);
    });
}
#[test]
fn original_transient_parent_unmap_and_remap_sequence() {
    let f = Fixture::new();
    let (a, ar) = f.shell();
    let (b, br) = f.shell();
    f.map(&a, &ar, Size::new(300, 200));
    f.map(&b, &br, Size::new(200, 100));
    f.edit(|t| {
        assert!(b.set_transient_parent(t, Some(a.clone())));
        assert!(!a.set_transient_parent(t, Some(b.clone())));
        assert_eq!(
            b.window().unwrap().transient_parent().unwrap().id(),
            a.window().unwrap().id()
        );
        let id = a.root_surface().unwrap();
        t.surface_mut(id).unwrap().attach(None, Point::default());
        t.commit(id);
        assert!(a.window().is_none());
        assert!(b.transient_parent().is_none());
        assert!(b.window().unwrap().transient_parent().is_none());
        let before = ar.states.borrow().len();
        t.commit(id);
        assert_eq!(ar.states.borrow().len(), before + 1);
        assert!(a.acknowledge_configure(ar.last().0));
        f.attach(t, &a, Size::new(300, 200));
        t.commit(id);
        assert!(a.window().is_some());
        assert!(b.transient_parent().is_none());
        t.destroy_surface(id);
        assert!(a.window().is_none());
        assert!(a.root_surface().is_none());
        b.clear_role(t);
        assert_eq!(b.role(), Role::None);
        assert!(b.window().is_none());
        assert!(!t.has_role(b.root_surface().unwrap()));
    });
}

#[test]
fn original_role_state_snapshot_survives_held_surface_commit() {
    use lawn_compositor::render::sync_fence::SyncFence;
    use std::{io::Write, os::unix::net::UnixStream};
    let f = Fixture::new();
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(300, 200));
    let id = s.root_surface().unwrap();
    let (reader, mut writer) = UnixStream::pair().unwrap();
    f.edit(|t| {
        assert!(s.acknowledge_configure(r.last().0));
        s.set_geometry(Rect::new(10, 10, 280, 180));
        f.attach(t, &s, Size::new(300, 200));
        t.surface_mut(id)
            .unwrap()
            .set_acquire_fence(SyncFence::new(reader.into()));
        t.commit(id);
        assert_eq!(t.held_commit_count(id), 1);
        assert_eq!(s.visible_bounds(t), Rect::new(0, 0, 300, 200));
        // Pending requests after a held commit must not leak into that commit.
        s.set_geometry(Rect::new(20, 20, 260, 160));
    });
    f._main.event_loop().dispatch().unwrap();
    writer.write_all(&[1]).unwrap();
    f._main.event_loop().dispatch().unwrap();
    f.edit(|t| {
        assert_eq!(t.held_commit_count(id), 0);
        assert_eq!(s.visible_bounds(t), Rect::new(10, 10, 280, 180));
        t.commit(id);
        assert_eq!(s.visible_bounds(t), Rect::new(20, 20, 260, 160));
    });
}

#[test]
fn source_dropping_mapped_shell_reparents_transient_children_and_destroys_window() {
    let f = Fixture::new();
    let (a, ar) = f.shell();
    let (b, br) = f.shell();
    let (c, cr) = f.shell();
    f.map(&a, &ar, Size::new(300, 200));
    f.map(&b, &br, Size::new(200, 100));
    f.map(&c, &cr, Size::new(100, 50));
    let old = b.window().unwrap();
    let id = old.root_surface().unwrap();
    f.edit(|t| {
        assert!(b.set_transient_parent(t, Some(a.clone())));
        assert!(c.set_transient_parent(t, Some(b.clone())));
    });
    drop(b);
    assert!(old.is_retired());
    assert!(f.manager.window_by_id(old.id()).is_none());
    assert!(Rc::ptr_eq(&c.transient_parent().unwrap(), &a));
    assert_eq!(
        c.window().unwrap().transient_parent().unwrap().id(),
        a.window().unwrap().id()
    );
    f.dispatcher.read(|t| assert!(!t.has_role(id)));
}

fn waiting(shell: &ShellSurface) -> bool {
    use lawn_compositor::scene::window_animation::WindowAnimation;
    shell
        .window()
        .unwrap()
        .node()
        .unwrap()
        .with(|n| {
            n.behavior::<WindowAnimation>()
                .unwrap()
                .is_waiting_for_bounds_content()
        })
        .unwrap()
}
fn until(f: &Fixture, s: &ShellSurface) {
    let start = std::time::Instant::now();
    while waiting(s) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "source content timeout did not fire"
        );
        f._main.event_loop().dispatch().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
#[test]
fn source_crossfade_waits_until_current_configure_ack_and_new_size() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(400, 300));
    f.edit(|t| {
        let id = s.root_surface().unwrap();
        let old = r.last().0;
        s.maximize(t);
        assert!(waiting(&s));
        let latest = r.last().0;
        assert!(latest > old);
        assert!(s.acknowledge_configure(old));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(id);
        assert!(
            waiting(&s),
            "older configure cannot satisfy the current state"
        );
        assert!(s.acknowledge_configure(latest));
        f.attach(t, &s, Size::new(400, 300));
        t.commit(id);
        assert!(
            waiting(&s),
            "old-size frame after ack still describes old buffer"
        );
        t.commit(id);
        assert!(waiting(&s));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(id);
        assert!(!waiting(&s));
    });
}
#[test]
fn source_crossfade_waits_for_moved_desynchronized_subsurface_content() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(400, 300));
    f.edit(|t| {
        let root = s.root_surface().unwrap();
        let child = t.create_surface();
        let sub = t.create_subsurface(child, root).unwrap();
        t.set_position(sub, Point::new(20, 20));
        t.set_commit_behavior(sub, false);
        let content = buffer(Size::new(360, 260));
        t.surface_mut(child)
            .unwrap()
            .attach(Some(&content), Point::default());
        f.buffers.borrow_mut().push(content);
        t.commit(child);
        t.commit(root);
        s.maximize(t);
        assert!(s.acknowledge_configure(r.last().0));
        t.set_position(sub, Point::default());
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(root);
        assert!(t.moved_ahead_of_content(child) && waiting(&s));
        t.commit(child);
        assert!(waiting(&s));
        let resized = buffer(Size::new(1000, 800));
        t.surface_mut(child)
            .unwrap()
            .attach(Some(&resized), Point::default());
        f.buffers.borrow_mut().push(resized);
        t.commit(child);
        assert!(!t.moved_ahead_of_content(child));
        assert!(!waiting(&s));
    });
}
#[test]
fn source_crossfade_ignores_empty_subsurface() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(400, 300));
    f.edit(|t| {
        let root = s.root_surface().unwrap();
        let empty = t.create_surface();
        let sub = t.create_subsurface(empty, root).unwrap();
        t.set_position(sub, Point::new(-200, -200));
        t.set_commit_behavior(sub, false);
        t.commit(root);
        s.maximize(t);
        assert!(s.acknowledge_configure(r.last().0));
        t.set_position(sub, Point::new(-198, -198));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(root);
        assert!(!waiting(&s));
    });
}
#[test]
fn source_moved_subsurface_timeout_keeps_first_deadline() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(400, 300));
    f.edit(|t| {
        let root = s.root_surface().unwrap();
        let child = t.create_surface();
        let sub = t.create_subsurface(child, root).unwrap();
        t.set_position(sub, Point::new(20, 20));
        t.set_commit_behavior(sub, false);
        let content = buffer(Size::new(360, 260));
        t.surface_mut(child)
            .unwrap()
            .attach(Some(&content), Point::default());
        f.buffers.borrow_mut().push(content);
        t.commit(child);
        t.commit(root);
        s.maximize(t);
        assert!(s.acknowledge_configure(r.last().0));
        t.set_position(sub, Point::default());
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(root);
        assert!(waiting(&s));
    });
    let start = std::time::Instant::now();
    while waiting(&s) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "root commits restarted the original deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        f.edit(|t| {
            let root = s.root_surface().unwrap();
            f.attach(t, &s, Size::new(1000, 800));
            t.commit(root);
        });
        f._main.event_loop().dispatch().unwrap();
    }
    assert!(start.elapsed() >= std::time::Duration::from_millis(90));
}
#[test]
fn source_snap_without_client_frame_releases_and_cancels_on_new_state() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(400, 300));
    f.edit(|t| {
        let w = s.window().unwrap();
        w.snap_primary(t);
        assert!(waiting(&s));
        assert!(w.state().is_snapped());
    });
    until(&f, &s);
    f.edit(|t| {
        let w = s.window().unwrap();
        w.snap_secondary(t);
        assert!(waiting(&s));
        // Switching to maximize replaces the snap timer; it must not
        // prematurely release the new transition.
        w.maximize(t);
        assert!(waiting(&s));
    });
    std::thread::sleep(std::time::Duration::from_millis(125));
    f._main.event_loop().dispatch().unwrap();
    assert!(waiting(&s));
    f.edit(|t| {
        assert!(s.acknowledge_configure(r.last().0));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(s.root_surface().unwrap());
        assert!(!waiting(&s));
    });
}
#[test]
fn source_viewport_resize_without_new_buffer_ends_crossfade() {
    use lawn_compositor::scene::window_animation::WindowAnimation;
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.edit(|t| {
        let root = s.root_surface().unwrap();
        s.set_toplevel(t);
        t.commit(root);
        assert!(s.acknowledge_configure(r.last().0));
        f.attach(t, &s, Size::new(1, 1));
        t.surface_mut(root)
            .unwrap()
            .set_viewport(Some(Size::new(400, 300)));
        t.commit(root);
        let node = s.window().unwrap().node().unwrap();
        node.with(WindowAnimation::finish);
        s.maximize(t);
        assert!(waiting(&s));
        assert!(s.acknowledge_configure(r.last().0));
        t.commit(root);
        assert!(waiting(&s));
        t.surface_mut(root)
            .unwrap()
            .set_viewport(Some(Size::new(1000, 800)));
        t.commit(root);
        assert!(!waiting(&s));
    });
}
#[test]
fn source_zero_size_restore_ack_without_new_buffer_uses_timeout() {
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.edit(|t| {
        let root = s.root_surface().unwrap();
        s.set_toplevel(t);
        s.maximize(t);
        t.commit(root);
        assert!(s.acknowledge_configure(r.last().0));
        f.attach(t, &s, Size::new(1000, 800));
        t.commit(root);
        s.unmaximize(t);
        assert!(waiting(&s));
        assert!(r.last().1.size.is_empty());
        assert!(s.acknowledge_configure(r.last().0));
        t.commit(root);
        assert!(waiting(&s));
    });
    until(&f, &s);
}

#[test]
fn source_popup_origin_nested_parent_movement_and_reposition_ack_commit() {
    let f = Fixture::with_scene(true);
    let (parent, r) = f.shell();
    f.map(&parent, &r, Size::new(400, 300));
    let (popup, _) = f.shell();
    let (submenu, _) = f.shell();
    popup.set_configure_callback(None);
    submenu.set_configure_callback(None);
    let configures = Rc::new(RefCell::new(Vec::new()));
    let recorded = configures.clone();
    popup.set_popup_configure_callback(Some(Rc::new(move |bounds| {
        recorded.borrow_mut().push(bounds);
        recorded.borrow().len() as u32
    })));
    f.edit(|t| {
        parent
            .window()
            .unwrap()
            .set_bounds(t, Rect::new(200, 150, 400, 300));
        assert!(popup.set_popup(t, &parent, Rect::new(20, 40, 100, 80)));
        popup.configure_popup(t);
        assert_eq!(configures.borrow().as_slice(), [Rect::new(20, 40, 100, 80)]);
        assert!(popup.acknowledge_configure(1));
        f.attach(t, &popup, Size::new(100, 80));
        t.commit(popup.root_surface().unwrap());
        let w = popup.window().unwrap();
        assert!(w.is_popup());
        assert_eq!(w.bounds(), Rect::new(220, 190, 100, 80));
        assert_eq!(
            popup.owner_window().unwrap().id(),
            parent.window().unwrap().id()
        );
        assert_eq!(
            w.transient_parent().unwrap().id(),
            parent.window().unwrap().id()
        );
        assert_eq!(
            f.manager
                .window_for_surface(t, popup.root_surface().unwrap())
                .unwrap()
                .id(),
            w.id()
        );
        assert!(submenu.set_popup(t, &popup, Rect::new(5, 7, 60, 40)));
        f.attach(t, &submenu, Size::new(60, 40));
        t.commit(submenu.root_surface().unwrap());
        assert_eq!(
            submenu.window().unwrap().bounds(),
            Rect::new(225, 197, 60, 40)
        );
        parent
            .window()
            .unwrap()
            .set_bounds(t, Rect::new(300, 250, 400, 300));
        assert_eq!(w.bounds(), Rect::new(320, 290, 100, 80));
        assert_eq!(
            submenu.window().unwrap().bounds(),
            Rect::new(325, 297, 60, 40)
        );
        popup.reposition(t, Rect::new(50, 60, 100, 80));
        assert_eq!(configures.borrow()[1], Rect::new(50, 60, 100, 80));
        assert_eq!(w.bounds().top_left(), Point::new(320, 290));
        assert!(popup.acknowledge_configure(2));
        assert_eq!(w.bounds().top_left(), Point::new(320, 290));
        t.commit(popup.root_surface().unwrap());
        assert_eq!(w.bounds().top_left(), Point::new(350, 310));
        assert_eq!(
            submenu.window().unwrap().bounds().top_left(),
            Point::new(355, 317)
        );
        assert!(parent.has_popup_descendant(submenu.root_surface().unwrap()));
    });
}
#[test]
fn source_popup_cycle_and_unmapped_parent_lifetime() {
    let f = Fixture::new();
    let (parent, r) = f.shell();
    let (popup, _) = f.shell();
    let (submenu, _) = f.shell();
    let (unmapped, _) = f.shell();
    f.map(&parent, &r, Size::new(400, 300));
    for s in [&popup, &submenu, &unmapped] {
        s.set_configure_callback(None);
    }
    f.edit(|t| {
        assert!(!submenu.set_popup(t, &submenu, Rect::new(0, 0, 10, 10)));
        assert!(popup.set_popup(t, &parent, Rect::new(10, 20, 100, 80)));
        assert!(submenu.set_popup(t, &popup, Rect::new(5, 10, 60, 40)));
        assert!(!parent.set_popup(t, &submenu, Rect::new(1, 1, 10, 10)));
        f.attach(t, &popup, Size::new(100, 80));
        t.commit(popup.root_surface().unwrap());
        f.attach(t, &submenu, Size::new(60, 40));
        t.commit(submenu.root_surface().unwrap());
        assert!(popup.window().is_some() && submenu.window().is_some());
        let root = parent.root_surface().unwrap();
        t.surface_mut(root).unwrap().attach(None, Point::default());
        t.commit(root);
        assert!(popup.window().is_none() && submenu.window().is_none());
        assert!(unmapped.set_popup(t, &parent, Rect::new(0, 0, 20, 20)));
        f.attach(t, &unmapped, Size::new(20, 20));
        t.commit(unmapped.root_surface().unwrap());
        assert!(unmapped.window().is_none());
        t.destroy_surface(root);
        assert!(parent.root_surface().is_none());
        popup.clear_role(t);
        submenu.clear_role(t);
        unmapped.clear_role(t);
        assert_eq!(popup.role(), Role::None);
        assert!(parent.child_popups().is_empty());
    });
}
#[test]
fn source_popup_grab_chain_membership_dismissal_and_null_buffer_removal() {
    use lawn_compositor::wm::shell_surface::PopupGrabClient;
    let f = Fixture::new();
    let (parent, r) = f.shell();
    f.map(&parent, &r, Size::new(400, 300));
    let (menu, _) = f.shell();
    let (child, _) = f.shell();
    let (grabbing, _) = f.shell();
    for s in [&menu, &child, &grabbing] {
        s.set_configure_callback(None);
    }
    let closed = Rc::new(RefCell::new(Vec::new()));
    for (s, name) in [(&menu, "menu"), (&grabbing, "nested")] {
        let log = closed.clone();
        s.set_close_callback(Some(Rc::new(move || log.borrow_mut().push(name))));
    }
    f.edit(|t| {
        assert!(menu.set_popup(t, &parent, Rect::new(10, 20, 100, 80)));
        menu.grab(t, PopupGrabClient::Shell);
        f.attach(t, &menu, Size::new(100, 80));
        t.commit(menu.root_surface().unwrap());
        assert!(child.set_popup(t, &menu, Rect::new(3, 5, 20, 20)));
        f.attach(t, &child, Size::new(20, 20));
        t.commit(child.root_surface().unwrap());
        assert!(grabbing.set_popup(t, &menu, Rect::new(4, 5, 40, 30)));
        grabbing.grab(t, PopupGrabClient::Shell);
        f.attach(t, &grabbing, Size::new(40, 30));
        t.commit(grabbing.root_surface().unwrap());
        assert_eq!(f.manager.popup_grabs().len(), 2);
        assert!(
            f.manager
                .is_inside_popup_grab_chain(t, child.root_surface().unwrap())
        );
        let sub = t.create_surface();
        t.create_subsurface(sub, child.root_surface().unwrap())
            .unwrap();
        assert!(f.manager.is_inside_popup_grab_chain(t, sub));
        assert_eq!(
            f.manager.popup_grab_root().unwrap().id(),
            parent.window().unwrap().id()
        );
        let nested = grabbing.root_surface().unwrap();
        t.surface_mut(nested)
            .unwrap()
            .attach(None, Point::default());
        t.commit(nested);
        assert!(!grabbing.has_grab());
        assert_eq!(f.manager.popup_grabs().len(), 1);
        grabbing.grab(t, PopupGrabClient::Shell);
        assert_eq!(f.manager.popup_grabs().len(), 2);
        f.manager.dismiss_popup_grabs(t);
        assert!(f.manager.popup_grabs().is_empty());
        assert_eq!(closed.borrow().as_slice(), ["nested", "menu"]);
        menu.dismiss_popup(t);
        assert!(menu.window().is_none() && child.window().is_none());
        menu.dismiss_popup(t);
        assert_eq!(closed.borrow().as_slice(), ["nested", "menu", "menu"]);
    });
}
#[test]
fn source_shell_and_client_popup_grabs_dismiss_each_other() {
    use lawn_compositor::{wayland::protocols::ProtocolState, wm::shell_surface::PopupGrabClient};
    let f = Fixture::new();
    let (parent, r) = f.shell();
    f.map(&parent, &r, Size::new(400, 300));
    let (menu, _) = f.shell();
    let (other, _) = f.shell();
    let (last, _) = f.shell();
    let server = ProtocolState::create_server(f.dispatcher.clone(), false).unwrap();
    let (server_stream, _client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    let client = server.insert_client(server_stream).unwrap();
    let closed = Rc::new(RefCell::new(Vec::new()));
    for (s, label) in [(&menu, "shell"), (&other, "client")] {
        let log = closed.clone();
        s.set_close_callback(Some(Rc::new(move || log.borrow_mut().push(label))));
    }
    f.edit(|t| {
        for s in [&menu, &other, &last] {
            assert!(s.set_popup(t, &parent, Rect::new(10, 20, 100, 80)));
        }
        menu.grab(t, PopupGrabClient::Shell);
        other.grab(t, PopupGrabClient::Wayland(client.id()));
        assert_eq!(closed.borrow().as_slice(), ["shell"]);
        assert_eq!(f.manager.popup_grabs().len(), 1);
        last.grab(t, PopupGrabClient::Shell);
        assert_eq!(closed.borrow().as_slice(), ["shell", "client"]);
        assert_eq!(f.manager.popup_grabs().len(), 1);
        assert!(Rc::ptr_eq(&f.manager.popup_grabs()[0], &last));
    });
}
#[test]
fn source_panel_popup_lends_keyboard_to_root_or_anchor_and_releases() {
    use lawn_compositor::wm::{
        shell_surface::PopupGrabClient,
        types::{FocusPolicy, WindowRole},
    };
    let f = Fixture::new();
    let (app, r) = f.shell();
    f.map(&app, &r, Size::new(400, 300));
    let (panel, r) = f.shell();
    f.map(&panel, &r, Size::new(1000, 30));
    let (menu, _) = f.shell();
    menu.set_configure_callback(None);
    f.edit(|t| {
        let pw = panel.window().unwrap();
        pw.set_role(t, WindowRole::Panel);
        pw.set_focus_policy(FocusPolicy::NoFocus);
        let aw = app.window().unwrap();
        aw.activate(t);
        assert_eq!(f.seat.focused_surface(), app.root_surface());
        assert!(menu.set_popup(t, &panel, Rect::new(10, 30, 100, 80)));
        menu.grab(t, PopupGrabClient::Shell);
        assert!(aw.is_active());
        assert_eq!(f.seat.focused_surface(), panel.root_surface());
        assert!(f.seat.focus_is_borrowed());
        assert!(f.manager.is_popup_grab_menu_bar(&pw));
        assert!(!f.manager.press_reaches_popup_grab_root(&pw));
        menu.clear_role(t);
        assert!(f.manager.popup_grabs().is_empty());
        assert_eq!(f.seat.focused_surface(), app.root_surface());
        assert!(!f.seat.focus_is_borrowed());
        let anchor = t.create_surface();
        t.create_subsurface(anchor, panel.root_surface().unwrap())
            .unwrap();
        assert!(menu.set_popup(t, &panel, Rect::new(10, 30, 100, 80)));
        menu.set_popup_anchor_surface(Some(anchor));
        menu.grab(t, PopupGrabClient::Shell);
        assert_eq!(f.seat.focused_surface(), Some(anchor));
        assert!(f.seat.focus_is_borrowed());
        assert!(f.manager.press_reaches_popup_grab_root(&pw));
        assert!(!f.manager.is_popup_grab_menu_bar(&pw));
        assert!(f.manager.is_popup_grab_anchor(t, anchor));
        menu.clear_role(t);
        assert_eq!(f.seat.focused_surface(), app.root_surface());
        assert!(!f.seat.focus_is_borrowed());
    });
}
#[test]
fn source_popup_parent_drop_and_grab_callback_chain_teardown() {
    use lawn_compositor::wm::shell_surface::PopupGrabClient;
    let f = Fixture::new();
    let (parent, r) = f.shell();
    f.map(&parent, &r, Size::new(400, 300));
    let (menu, _) = f.shell();
    let (child, _) = f.shell();
    f.edit(|t| {
        assert!(menu.set_popup(t, &parent, Rect::new(20, 30, 100, 80)));
        menu.grab(t, PopupGrabClient::Shell);
        f.attach(t, &menu, Size::new(100, 80));
        t.commit(menu.root_surface().unwrap());
        assert!(child.set_popup(t, &menu, Rect::new(5, 7, 40, 30)));
        child.grab(t, PopupGrabClient::Shell);
        f.attach(t, &child, Size::new(40, 30));
        t.commit(child.root_surface().unwrap());
    });
    let old = menu.window().unwrap();
    drop(menu);
    assert!(old.is_retired());
    assert!(child.window().is_none() && child.popup_parent().is_none());
    assert!(!f.manager.has_popup_grabs());
    let (menu, _) = f.shell();
    let (child, _) = f.shell();
    f.edit(|t| {
        assert!(menu.set_popup(t, &parent, Rect::new(20, 30, 100, 80)));
        menu.grab(t, PopupGrabClient::Shell);
        f.attach(t, &menu, Size::new(100, 80));
        t.commit(menu.root_surface().unwrap());
        assert!(child.set_popup(t, &menu, Rect::new(5, 7, 40, 30)));
        child.grab(t, PopupGrabClient::Shell);
        f.attach(t, &child, Size::new(40, 30));
        t.commit(child.root_surface().unwrap());
    });
    let holder = Rc::new(RefCell::new(vec![menu, child]));
    let owner = holder.clone();
    holder.borrow()[1].set_close_callback(Some(Rc::new(move || owner.borrow_mut().clear())));
    f.edit(|t| f.manager.dismiss_popup_grabs(t));
    assert!(holder.borrow().is_empty());
    assert!(!f.manager.has_popup_grabs());
    assert_eq!(f.manager.windows().len(), 1);
}

#[test]
fn source_resize_from_left_preserves_committed_pixels_until_ack_and_buffer() {
    use lawn_compositor::wm::types::ResizeEdge;
    use lawn_toolkit::base::geometry::PointF;
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(300, 200));
    f.edit(|t| {
        let w = s.window().unwrap();
        let root = s.root_surface().unwrap();
        w.set_bounds(t, Rect::new(400, 100, 300, 200));
        f.seat
            .on_pointer_motion(t, 1, PointF::new(400., 200.), None);
        assert!(s.start_resize(t, ResizeEdge::Left, false, None));
        assert!(r.last().1.resizing);
        let h = f.manager.event_handler();
        h.on_pointer_motion(t, PointF::new(350., 200.));
        assert_eq!(w.bounds(), Rect::new(350, 100, 350, 200));
        assert_eq!(
            t.surface_node(root)
                .unwrap()
                .with(|n| n.absolute_position()),
            Some(Point::new(400, 100))
        );
        assert!(s.acknowledge_configure(r.last().0));
        f.attach(t, &s, Size::new(350, 200));
        t.commit(root);
        assert_eq!(
            t.surface_node(root)
                .unwrap()
                .with(|n| n.absolute_position()),
            Some(Point::new(350, 100))
        );
        h.on_pointer_button_released(t);
        assert!(!r.last().1.resizing);
    });
}
#[test]
fn source_shell_touch_move_uses_live_contact_and_ignores_wrong_contact() {
    use lawn_toolkit::base::geometry::PointF;
    let f = Fixture::with_scene(true);
    let (s, r) = f.shell();
    f.map(&s, &r, Size::new(300, 200));
    f.edit(|t| {
        let w = s.window().unwrap();
        w.set_bounds(t, Rect::new(100, 100, 300, 200));
        assert!(!s.start_move(t, true, Some(6)));
        f.seat.on_touch_down(t, 1, 5, PointF::new(150., 120.));
        assert!(!s.start_move(t, true, Some(6)));
        assert!(s.start_move(t, true, Some(5)));
        let h = f.manager.event_handler();
        assert!(h.is_touch_drag());
        assert!(!h.on_touch_motion(t, 6, PointF::new(250., 220.)));
        assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
        assert!(h.on_pointer_motion(t, PointF::new(400., 400.)));
        assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
        assert!(h.on_touch_motion(t, 5, PointF::new(250., 220.)));
        assert_eq!(w.bounds(), Rect::new(200, 200, 300, 200));
        assert!(h.on_touch_up(t, 5));
        assert!(!h.is_dragging());
    });
}
