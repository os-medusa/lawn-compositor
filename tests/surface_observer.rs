// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Original tests/surface_test.cpp and held-request role-state regressions.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
        surface_observer::{InstallRoleState, ObserverId, ReceivedCommit, SurfaceObserver},
    },
    core::main_loop::MainLoop,
    render::{
        color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
        sync_fence::SyncFence,
        texture::PixelFormat,
    },
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
};

#[allow(unsafe_code)]
fn buffer() -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"surface-observer-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(4096).unwrap();
    let pool = ShmPool::create(file.into(), 4096).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(16, 16), 0, 64, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
fn fenced(
    tree: &mut SurfaceHierarchy,
    id: SurfaceId,
    buffer: &Rc<dyn SurfaceBuffer>,
) -> UnixStream {
    let (reader, writer) = UnixStream::pair().unwrap();
    let s = tree.surface_mut(id).unwrap();
    s.attach(Some(buffer), Point::default());
    s.set_acquire_fence(SyncFence::new(reader.into()));
    tree.commit(id);
    writer
}

#[derive(Default)]
struct RecordingObserver {
    destroying: Cell<usize>,
    commits: Cell<usize>,
    applying: Cell<usize>,
    color: Cell<usize>,
    scale: Cell<usize>,
    id: Cell<Option<ObserverId>>,
}
impl SurfaceObserver for RecordingObserver {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        assert!(tree.surface(id).is_none());
        assert!(tree.destroying_surface(id).is_some());
        self.destroying.set(self.destroying.get() + 1);
        if let Some(observer) = self.id.get() {
            tree.remove_surface_observer(id, observer);
            assert!(!tree.has_surface_observer(id, observer));
        }
    }
    fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.commits.set(self.commits.get() + 1);
    }
    fn on_surface_state_applying(
        &self,
        _: &mut SurfaceHierarchy,
        _: SurfaceId,
        _: lawn_compositor::compositor::surface_mapping::ViewportError,
    ) -> bool {
        self.applying.set(self.applying.get() + 1);
        true
    }
    fn on_surface_color_description_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.color.set(self.color.get() + 1);
    }
    fn on_scale_factor_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.scale.set(self.scale.get() + 1);
    }
}
fn add_recording(tree: &mut SurfaceHierarchy, id: SurfaceId) -> Rc<RecordingObserver> {
    let owner = Rc::new(RecordingObserver::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    let registered = tree.add_surface_observer(id, &erased).unwrap();
    owner.id.set(Some(registered));
    assert_eq!(tree.add_surface_observer(id, &erased), Some(registered));
    owner
}
#[test]
fn observers_not_called_when_destroying_parent() {
    let mut tree = SurfaceHierarchy::default();
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let sub = tree.create_subsurface(child, parent).unwrap();
    let b = buffer();
    tree.surface_mut(child)
        .unwrap()
        .attach(Some(&b), Point::default());
    tree.commit(child);
    tree.surface_mut(parent)
        .unwrap()
        .attach(Some(&b), Point::default());
    tree.commit(parent);
    assert!(tree.is_mapped(child));

    let parent_observer = add_recording(&mut tree, parent);
    let child_observer = add_recording(&mut tree, child);
    tree.destroy_surface(parent);
    assert_eq!(parent_observer.destroying.get(), 1);
    assert_eq!(parent_observer.commits.get(), 0);
    assert_eq!(parent_observer.applying.get(), 0);
    assert_eq!(child_observer.destroying.get(), 0);
    assert!(!tree.is_mapped(child));
    tree.commit(child);
    tree.destroy_subsurface(sub);
    tree.destroy_surface(child);
    assert_eq!(child_observer.destroying.get(), 1);
}

struct HeldRole {
    value: Cell<u32>,
    installed: Rc<Cell<u32>>,
    log: Rc<RefCell<Vec<String>>>,
    dropped: Rc<Cell<usize>>,
}
struct DropToken(Rc<Cell<usize>>);
impl Drop for DropToken {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl SurfaceObserver for HeldRole {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
        let value = self.value.get();
        self.log.borrow_mut().push(format!("request {value}"));
        let token = DropToken(self.dropped.clone());
        let installed = self.installed.clone();
        let log = self.log.clone();
        Some(InstallRoleState::StateOnly(Box::new(move |_| {
            let _token = token;
            installed.set(value);
            log.borrow_mut().push(format!("install {value}"));
        })))
    }
    fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.log
            .borrow_mut()
            .push(format!("commit {}", self.installed.get()));
    }
}
fn held_role() -> Rc<HeldRole> {
    Rc::new(HeldRole {
        value: Cell::new(1),
        installed: Rc::new(Cell::new(0)),
        log: Rc::new(RefCell::new(Vec::new())),
        dropped: Rc::new(Cell::new(0)),
    })
}

#[test]
fn held_role_state_installs_original_snapshot_before_its_commit() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let observer = held_role();
    let erased: Rc<dyn SurfaceObserver> = observer.clone();
    tree.add_surface_observer(s, &erased).unwrap();
    let b = buffer();
    let mut first = fenced(&mut tree, s, &b);
    observer.value.set(2);
    let mut second = fenced(&mut tree, s, &b);
    observer.value.set(3);
    assert_eq!(*observer.log.borrow(), ["request 1", "request 2"]);
    second.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    assert_eq!(*observer.log.borrow(), ["request 1", "request 2"]);
    first.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    assert_eq!(
        *observer.log.borrow(),
        [
            "request 1",
            "request 2",
            "install 1",
            "commit 1",
            "install 2",
            "commit 2"
        ]
    );
    assert_eq!(observer.dropped.get(), 2);
}

#[test]
fn remove_observer_discards_held_install_and_new_observer_gets_commit_only() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let observer = held_role();
    let erased: Rc<dyn SurfaceObserver> = observer.clone();
    let id = tree.add_surface_observer(s, &erased).unwrap();
    let b = buffer();
    let mut writer = fenced(&mut tree, s, &b);
    assert_eq!(observer.dropped.get(), 0);
    tree.remove_surface_observer(s, id);
    assert_eq!(observer.dropped.get(), 1);
    let late = add_recording(&mut tree, s);
    writer.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    assert_eq!(*observer.log.borrow(), ["request 1"]);
    assert_eq!(late.commits.get(), 1);
    assert_eq!(late.applying.get(), 1);
}

#[test]
fn weak_observer_expiration_is_not_a_dangling_callback() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let observer = held_role();
    let dropped = observer.dropped.clone();
    let log = observer.log.clone();
    let erased: Rc<dyn SurfaceObserver> = observer.clone();
    let id = tree.add_surface_observer(s, &erased).unwrap();
    let b = buffer();
    let mut writer = fenced(&mut tree, s, &b);
    drop(erased);
    drop(observer);
    assert!(!tree.has_surface_observer(s, id));
    writer.write_all(&[1]).unwrap();
    tree.apply_ready_commits();
    assert_eq!(*log.borrow(), ["request 1"]);
    assert_eq!(dropped.get(), 1);
}

struct DestroyOnCommit {
    removed: Cell<Option<ObserverId>>,
    commits: Cell<usize>,
}
impl SurfaceObserver for DestroyOnCommit {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        self.commits.set(self.commits.get() + 1);
        if let Some(observer) = self.removed.get() {
            tree.remove_surface_observer(id, observer);
        }
        tree.destroy_surface(id);
    }
}
#[test]
fn commit_observer_can_remove_later_observer_and_destroy_surface() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let destroy = Rc::new(DestroyOnCommit {
        removed: Cell::new(None),
        commits: Cell::new(0),
    });
    let erased: Rc<dyn SurfaceObserver> = destroy.clone();
    tree.add_surface_observer(s, &erased).unwrap();
    let other = add_recording(&mut tree, s);
    destroy.removed.set(other.id.get());
    tree.commit(s);
    assert!(tree.surface(s).is_none());
    assert_eq!(destroy.commits.get(), 1);
    assert_eq!(other.commits.get(), 0);
    assert_eq!(other.destroying.get(), 0);
}

struct Veto {
    allowed: Cell<bool>,
    colors: Cell<usize>,
}
impl SurfaceObserver for Veto {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_state_applying(
        &self,
        _: &mut SurfaceHierarchy,
        _: SurfaceId,
        _: lawn_compositor::compositor::surface_mapping::ViewportError,
    ) -> bool {
        self.allowed.get()
    }
    fn on_surface_color_description_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.colors.set(self.colors.get() + 1);
    }
}
const HDR: ColorDescription = ColorDescription {
    primaries: ColorPrimaries::Bt2020,
    transfer: ColorTransfer::Pq,
    max_cll: 0,
    max_fall: 0,
    mastering_max: 650,
    reference_white: 203,
};
#[test]
fn synchronized_child_color_applies_only_on_parent_commit_and_state_veto() {
    let mut tree = SurfaceHierarchy::default();
    let parent = tree.create_surface();
    let child = tree.create_surface();
    tree.create_subsurface(child, parent).unwrap();
    let veto = Rc::new(Veto {
        allowed: Cell::new(false),
        colors: Cell::new(0),
    });
    let erased: Rc<dyn SurfaceObserver> = veto.clone();
    tree.add_surface_observer(child, &erased).unwrap();
    tree.surface_mut(child).unwrap().set_color_description(HDR);
    tree.commit(child);
    assert_eq!(
        tree.surface(child).unwrap().color_description(),
        ColorDescription::default()
    );
    tree.commit(parent);
    assert_eq!(
        tree.surface(child).unwrap().color_description(),
        ColorDescription::default()
    );
    assert_eq!(veto.colors.get(), 0);
    veto.allowed.set(true);
    tree.commit(parent);
    assert_eq!(tree.surface(child).unwrap().color_description(), HDR);
    assert_eq!(veto.colors.get(), 1);
    tree.commit(parent);
    assert_eq!(veto.colors.get(), 1);
}

struct DestroyDuringRequest;
impl SurfaceObserver for DestroyDuringRequest {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_commit_requested(&self, tree: &mut SurfaceHierarchy, commit: ReceivedCommit) {
        tree.destroy_surface(commit.surface);
    }
    fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
        Some(InstallRoleState::StateOnly(Box::new(|_| {
            panic!("destroyed request must not install")
        })))
    }
}
#[test]
fn destruction_during_request_cancels_claim_and_fence() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let destroy: Rc<dyn SurfaceObserver> = Rc::new(DestroyDuringRequest);
    tree.add_surface_observer(s, &destroy).unwrap();
    let b = buffer();
    let _writer = fenced(&mut tree, s, &b);
    assert!(tree.surface(s).is_none());
    assert_eq!(b.buffer().attach_count(), 0);
    assert!(b.buffer().is_released());
}

struct RemoveDuringInstall {
    id: Rc<Cell<Option<ObserverId>>>,
}
impl SurfaceObserver for RemoveDuringInstall {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
        let target = self.id.clone();
        Some(InstallRoleState::AfterPublish(Box::new(
            move |tree, surface| tree.remove_surface_observer(surface, target.get().unwrap()),
        )))
    }
    fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        panic!("installation removed this registration");
    }
}
#[test]
fn installed_role_can_remove_itself_before_commit_callback() {
    let mut tree = SurfaceHierarchy::default();
    let s = tree.create_surface();
    let id = Rc::new(Cell::new(None));
    let owner: Rc<dyn SurfaceObserver> = Rc::new(RemoveDuringInstall { id: id.clone() });
    id.set(tree.add_surface_observer(s, &owner));
    tree.commit(s);
    assert!(!tree.has_surface_observer(s, id.get().unwrap()));
}

struct DispatchOwner {
    dispatcher: SurfaceDispatcher,
    nested: Cell<Option<SurfaceId>>,
}
impl SurfaceObserver for DispatchOwner {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_commit(&self, hierarchy: &mut SurfaceHierarchy, _: SurfaceId) {
        // Reentry uses the supplied tree, not the already-owned outer RefCell.
        self.nested.set(Some(hierarchy.create_surface()));
        assert_eq!(
            self.dispatcher.mutate(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            self.dispatcher.try_read(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
#[test]
fn dispatcher_observer_has_synchronous_safe_reentry_context() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let owner = Rc::new(DispatchOwner {
        dispatcher: dispatcher.clone(),
        nested: Cell::new(None),
    });
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    dispatcher
        .mutate(|tree| {
            let s = tree.create_surface();
            tree.add_surface_observer(s, &erased).unwrap();
            tree.commit(s);
        })
        .unwrap();
    dispatcher.read(|tree| assert!(tree.surface(owner.nested.get().unwrap()).is_some()));
}

#[test]
fn dropping_hierarchy_runs_destroying_for_live_observer_once() {
    let owner;
    {
        let mut tree = SurfaceHierarchy::default();
        let s = tree.create_surface();
        owner = add_recording(&mut tree, s);
        tree.notify_output_scale_changed(s);
        assert_eq!(owner.scale.get(), 1);
    }
    assert_eq!(owner.destroying.get(), 1);
    assert_eq!(owner.commits.get(), 0);
}

struct DestroyChildOnDestroying {
    child: SurfaceId,
    child_role: lawn_compositor::compositor::sub_surface::SubSurfaceId,
}
impl SurfaceObserver for DestroyChildOnDestroying {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        tree.destroy_subsurface(self.child_role);
        tree.destroy_surface(self.child);
    }
}
#[test]
fn destroying_callback_may_destroy_child_and_its_role() {
    let mut tree = SurfaceHierarchy::default();
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let child_role = tree.create_subsurface(child, parent).unwrap();
    let child_observer = add_recording(&mut tree, child);
    let owner: Rc<dyn SurfaceObserver> = Rc::new(DestroyChildOnDestroying { child, child_role });
    tree.add_surface_observer(parent, &owner).unwrap();
    tree.destroy_surface(parent);
    assert!(tree.surface(parent).is_none() && tree.surface(child).is_none());
    assert_eq!(child_observer.destroying.get(), 1);
    assert!(tree.role_surface(child_role).is_none());
}

struct NestedWake {
    event_loop: Rc<lawn_toolkit::base::event_loop::EventLoop>,
    writer: RefCell<UnixStream>,
    waiting: SurfaceId,
}
impl SurfaceObserver for NestedWake {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.writer.borrow_mut().write_all(&[1]).unwrap();
        self.event_loop.dispatch().unwrap();
        // The nested native epoll wake cannot borrow the active tree. It
        // posts a wake, leaving that root untouched until this callback returns.
        assert!(!tree.surface(self.waiting).unwrap().has_contents());
    }
}
#[test]
fn nested_native_fence_wake_is_deferred_until_observer_returns() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let b = buffer();
    let (waiting, writer) = dispatcher
        .mutate(|tree| {
            let waiting = tree.create_surface();
            (waiting, fenced(tree, waiting, &b))
        })
        .unwrap();
    main.event_loop().dispatch().unwrap();
    let owner: Rc<dyn SurfaceObserver> = Rc::new(NestedWake {
        event_loop: main.event_loop().clone(),
        writer: RefCell::new(writer),
        waiting,
    });
    dispatcher
        .mutate(|tree| {
            let s = tree.create_surface();
            tree.add_surface_observer(s, &owner).unwrap();
            tree.commit(s);
        })
        .unwrap();
    assert!(!dispatcher.read(|tree| tree.surface(waiting).unwrap().has_contents()));
    main.event_loop().dispatch().unwrap();
    assert!(dispatcher.read(|tree| tree.surface(waiting).unwrap().has_contents()));
    assert!(dispatcher.take_error().is_none());
}

#[derive(Default)]
struct WindowHintsObserver {
    hints: RefCell<Vec<(bool, bool, f32, f32)>>,
    bars: RefCell<Vec<(bool, i32, bool)>>,
}
impl SurfaceObserver for WindowHintsObserver {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_window_hints_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let s = tree.surface(id).unwrap();
        self.hints.borrow_mut().push((
            s.skip_taskbar(),
            s.always_on_top(),
            s.shadow_opacity(),
            s.opacity(),
        ));
    }
    fn on_surface_fullscreen_bars_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let s = tree.surface(id).unwrap();
        self.bars.borrow_mut().push((
            s.has_fullscreen_bars(),
            s.fullscreen_bars_height(),
            s.fullscreen_bars_push(),
        ));
    }
}
#[test]
fn source_window_hints_are_immediate_and_notify_only_on_change() {
    use lawn_compositor::compositor::surface::{ResizeAnchor, WindowLevel};
    use lawn_toolkit::ui::{geometry::RectF, path::Path};
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let owner = Rc::new(WindowHintsObserver::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(id, &erased);
    let surface = tree.surface_mut(id).unwrap();
    assert_eq!(surface.level(), WindowLevel::Normal);
    assert!(surface.casts_shadow());
    assert_eq!(surface.resize_anchor(), ResizeAnchor::TopLeft);
    assert_eq!(surface.restore_size(), Size::new(-1, -1));
    assert_eq!(surface.restore_id(), "");
    assert_eq!(surface.requested_position(), None);
    surface.set_resize_anchor(ResizeAnchor::Center);
    surface.set_server_resize(true);
    surface.set_restore_id("restored".into());
    surface.set_restore_size(Size::new(40, 30));
    surface.set_requested_position(Some(Point::new(7, 8)));
    assert!(owner.hints.borrow().is_empty());
    tree.set_skip_taskbar(id, true);
    tree.set_skip_taskbar(id, true);
    tree.set_level(id, WindowLevel::AboveDock);
    tree.set_always_on_top(id, true);
    assert_eq!(tree.surface(id).unwrap().level(), WindowLevel::Floating);
    tree.set_always_on_top(id, false);
    tree.set_shadow_opacity(id, 0.4);
    tree.set_opacity(id, 0.6);
    tree.set_casts_shadow(id, false);
    let mut path = Path::new();
    path.add_rect(RectF {
        x: 0.,
        y: 0.,
        width: 10.,
        height: 8.,
    });
    tree.set_body_shape(id, path.clone());
    tree.set_body_shape(id, path.clone());
    assert_eq!(owner.hints.borrow().len(), 8);
    assert_eq!(owner.hints.borrow()[7], (true, false, 0.4, 0.6));
    let s = tree.surface(id).unwrap();
    assert!(!s.casts_shadow());
    assert_eq!(s.body_shape(), &path);
    assert_eq!(s.restore_id(), "restored");
    assert_eq!(s.restore_size(), Size::new(40, 30));
    assert_eq!(s.requested_position(), Some(Point::new(7, 8)));
    assert!(s.server_resize());
    assert_eq!(s.resize_anchor(), ResizeAnchor::Center);
    tree.commit(id);
    assert_eq!(owner.hints.borrow().len(), 8);
}
#[test]
fn source_fullscreen_bars_distinguish_absence_and_zero_height() {
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let owner = Rc::new(WindowHintsObserver::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    tree.add_surface_observer(id, &erased);
    tree.set_fullscreen_bars(id, None, true);
    tree.set_fullscreen_bars(id, Some(0), true);
    tree.set_fullscreen_bars(id, Some(0), true);
    tree.set_fullscreen_bars(id, Some(0), false);
    tree.set_fullscreen_bars(id, Some(28), true);
    tree.set_fullscreen_bars(id, None, true);
    assert_eq!(
        *owner.bars.borrow(),
        [
            (true, 0, true),
            (true, 0, false),
            (true, 28, true),
            (false, 0, false)
        ]
    );
    assert!(owner.hints.borrow().is_empty());
}
#[test]
fn source_window_hint_observer_can_remove_later_registration() {
    struct RemoveLater(Cell<Option<ObserverId>>);
    impl SurfaceObserver for RemoveLater {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_window_hints_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
            tree.remove_surface_observer(id, self.0.get().unwrap());
        }
    }
    let mut tree = SurfaceHierarchy::default();
    let id = tree.create_surface();
    let remover = Rc::new(RemoveLater(Cell::new(None)));
    let erased: Rc<dyn SurfaceObserver> = remover.clone();
    tree.add_surface_observer(id, &erased);
    let owner = Rc::new(WindowHintsObserver::default());
    let erased: Rc<dyn SurfaceObserver> = owner.clone();
    remover.0.set(tree.add_surface_observer(id, &erased));
    tree.set_opacity(id, 0.5);
    assert!(owner.hints.borrow().is_empty());
}
