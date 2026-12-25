// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    input::{event_sink::EventSink, session_gate::SessionGate},
    scene::{node::Node, scene::Scene},
    session::{
        secure_container::{SecureContainer, SecureOutput},
        session_controller::{SessionController, SessionDelegate},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
};
#[derive(Default)]
struct Delegate {
    blocked: Cell<u32>,
    unblocked: Cell<u32>,
}
impl SessionDelegate for Delegate {
    fn on_session_blocked(&self) {
        self.blocked.set(self.blocked.get() + 1);
    }
    fn on_session_unblocked(&self) {
        self.unblocked.set(self.unblocked.get() + 1);
    }
}
#[derive(Default)]
struct Observer {
    states: RefCell<Vec<SessionState>>,
    outputs: Cell<u32>,
    sleep: RefCell<Vec<bool>>,
}
impl SessionObserver for Observer {
    fn on_session_state_changed(&self, state: SessionState) {
        self.states.borrow_mut().push(state);
    }
    fn on_session_outputs_changed(&self) {
        self.outputs.set(self.outputs.get() + 1);
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        self.sleep.borrow_mut().push(sleeping);
    }
}
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    directory: PathBuf,
    secure: Rc<SecureContainer>,
    session: Rc<SessionController>,
    delegate: Rc<Delegate>,
}
fn output(name: &str, x: i32) -> SecureOutput {
    SecureOutput {
        name: name.into(),
        bounds: Rect::new(x, 0, 16, 16),
        scale: 1.,
        primary: x == 0,
        pixel_size: Size::new(16, 16),
    }
}
impl Fixture {
    fn new(state: SessionState) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let root = scene.root().add_child(Node::new("secure")).unwrap();
        let directory =
            std::env::temp_dir().join(format!("lawn-session-test-{}", Uuid::generate()));
        fs::create_dir(&directory).unwrap();
        let settings = directory.join("services.conf");
        fs::write(
            &settings,
            "[Appearance]\nBackgroundType=1\nBackgroundColor=#000000\n",
        )
        .unwrap();
        let secure = SecureContainer::with_settings(root, main.event_loop(), settings);
        let delegate = Rc::new(Delegate::default());
        let session = SessionController::new(Some(secure.clone()), Some(delegate.clone()), state);
        Self {
            _main: main,
            _scene: scene,
            directory,
            secure,
            session,
            delegate,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
#[test]
fn source_session_lock_unlock_only_complete_on_presented_frames_and_relock() {
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    s.set_outputs(vec![output("a", 0), output("b", 16)]);
    assert!(!s.request_unlock());
    assert!(s.request_lock());
    assert_eq!(s.state(), SessionState::Locking);
    assert!(s.restricts_input() && !s.allows_focus(None) && !s.allows_activation());
    assert!(!s.allows_capture() && !s.allows_direct_scanout());
    assert!(s.input_root().is_none());
    assert!(!s.request_lock() && !s.request_unlock());
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locked);
    assert_eq!(f.delegate.blocked.get(), 1);
    assert!(s.request_unlock());
    assert_eq!(s.state(), SessionState::Unlocking);
    s.notify_output_presented("a");
    assert!(!s.allows_activation());
    assert!(s.request_lock());
    assert_eq!(s.state(), SessionState::Locking);
    assert!(f.secure.is_settled(0.));
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locked);
    assert!(s.request_unlock());
    s.notify_frame_presented();
    assert_eq!(s.state(), SessionState::Active);
    assert!(
        s.allows_capture()
            && s.allows_direct_scanout()
            && s.allows_activation()
            && s.allows_focus(None)
    );
    assert_eq!(f.delegate.unblocked.get(), 1);
    assert!(!f.secure.node().with(|n| n.is_visible()).unwrap());
}
#[test]
fn source_session_output_changes_remove_only_stale_presentation_and_never_pass_empty_layout() {
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    let a = output("a", 0);
    let b = output("b", 16);
    s.set_outputs(vec![a.clone(), b.clone()]);
    assert!(s.request_lock());
    s.notify_output_presented("a");
    s.set_outputs(vec![]);
    assert_eq!(s.state(), SessionState::Locking);
    s.set_outputs(vec![a.clone(), b.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locked);
    assert!(s.request_unlock());
    s.notify_output_presented("a");
    let changed = SecureOutput {
        bounds: Rect::new(0, 0, 18, 16),
        ..a.clone()
    };
    s.set_outputs(vec![changed.clone(), b.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Unlocking);
    s.set_outputs(vec![b.clone()]);
    assert_eq!(s.state(), SessionState::Active);
    assert!(s.request_lock());
    s.set_outputs(vec![b.clone(), a.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.set_outputs(vec![b]);
    assert_eq!(s.state(), SessionState::Locked);
}
#[test]
fn source_session_login_gate_observers_and_sleep_notifications() {
    let f = Fixture::new(SessionState::Login);
    let s = &f.session;
    assert!(s.is_blocked() && f.secure.node().with(|n| n.is_visible()).unwrap());
    assert_eq!(f.delegate.blocked.get(), 1);
    let observer = Rc::new(Observer::default());
    let erased: Rc<dyn SessionObserver> = observer.clone();
    let id = s.add_observer(&erased);
    assert_eq!(id, s.add_observer(&erased));
    assert_eq!(*observer.states.borrow(), vec![SessionState::Login]);
    s.set_outputs(vec![output("panel", 0)]);
    assert_eq!(observer.outputs.get(), 1);
    s.set_sleeping(true);
    s.set_sleeping(true);
    s.set_sleeping(false);
    assert_eq!(*observer.sleep.borrow(), vec![true, false]);
    assert!(!s.request_lock());
    assert!(s.request_unlock());
    assert!(!s.request_lock()); // not a locked session's unlock
    struct Auth;
    impl EventSink for Auth {}
    let auth: Rc<dyn EventSink> = Rc::new(Auth);
    s.set_auth_input(Some(&auth));
    assert!(Rc::ptr_eq(&auth, &s.secure_input().unwrap()));
    drop(auth);
    assert!(s.secure_input().is_none());
    s.notify_output_presented("panel");
    assert_eq!(s.state(), SessionState::Active);
    assert_eq!(
        *observer.states.borrow(),
        vec![
            SessionState::Login,
            SessionState::Unlocking,
            SessionState::Active
        ]
    );
    s.remove_observer(id);
    assert!(s.request_lock());
    assert_eq!(observer.states.borrow().len(), 3);
}
