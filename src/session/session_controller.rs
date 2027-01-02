// Original session transition and output presentation barrier. This state
// owner is not an authenticator: only the authorized session UI may request
// an unlock, and the compositor must feed actual settled presentation events.
use super::{
    secure_container::{SecureContainer, SecureOutput},
    session_state::{SessionObserver, SessionState},
};
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    display::display_types::AppliedConfiguration,
    input::{event_sink::EventSink, session_gate::SessionGate},
    scene::node::NodeRef,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::{Rc, Weak},
};
pub trait SessionDelegate {
    fn on_session_blocked(&self) {}
    fn on_session_unblocked(&self) {}
    fn on_session_blocked_in_tree(&self, _: &mut SurfaceHierarchy) {
        self.on_session_blocked();
    }
    fn on_session_unblocked_in_tree(&self, _: &mut SurfaceHierarchy) {
        self.on_session_unblocked();
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionObserverId(u64);
struct Observer {
    id: SessionObserverId,
    observer: Weak<dyn SessionObserver>,
}
/// Unforgeable owner identity within the native compositor. The protocol
/// session gate never receives this capability.
pub(crate) struct AuthAuthority(Rc<()>);
pub struct SessionController {
    secure: Option<Rc<SecureContainer>>,
    delegate: Option<Rc<dyn SessionDelegate>>,
    auth_input: RefCell<Option<Weak<dyn EventSink>>>,
    auth_authority: RefCell<Option<Weak<()>>>,
    observers: RefCell<Vec<Observer>>,
    next_observer: Cell<u64>,
    presented: RefCell<BTreeSet<String>>,
    transition_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    // Subset of transition_epoch: route/proof refreshes are not lifecycle edges.
    last_lifecycle_transition: Cell<u64>,
    lock_available: Cell<bool>,
    auth_ui_presented: Cell<bool>,
    state: Cell<SessionState>,
    unlocking_from: Cell<SessionState>,
    sleeping: Cell<bool>,
    seat_active: Cell<bool>,
    terminal_renderer_withdrawn: Cell<bool>,
}
impl SessionController {
    pub fn new(
        secure: Option<Rc<SecureContainer>>,
        delegate: Option<Rc<dyn SessionDelegate>>,
        initial: SessionState,
    ) -> Rc<Self> {
        let controller = Rc::new(Self {
            secure,
            delegate,
            auth_input: RefCell::default(),
            auth_authority: RefCell::default(),
            observers: RefCell::default(),
            next_observer: Cell::new(1),
            presented: RefCell::default(),
            transition_epoch: Default::default(),
            last_lifecycle_transition: Cell::new(0),
            lock_available: Cell::new(true),
            auth_ui_presented: Cell::new(false),
            state: Cell::new(initial),
            unlocking_from: Cell::new(SessionState::Locked),
            sleeping: Cell::new(false),
            // Isolated model/headless owners have no native seat; the
            // real native owner overwrites this from its actual Session.
            seat_active: Cell::new(true),
            terminal_renderer_withdrawn: Cell::new(false),
        });
        if let Some(secure) = &controller.secure {
            secure.set_blocked(initial.is_blocked());
            secure.set_covered(initial.is_blocked(), false);
        }
        if initial.is_blocked()
            && let Some(delegate) = &controller.delegate
        {
            delegate.on_session_blocked();
        }
        controller
    }
    /// Runtime owners must disable locking until the trusted authentication
    /// and secure presentation paths are both installed. The constructor
    /// retains the model's initial availability for fixture owners.
    pub fn set_lock_available(&self, available: bool) {
        self.lock_available.set(available);
    }
    pub fn lock_available(&self) -> bool {
        self.lock_available.get()
    }
    /// Physical privacy (including a confirmed-dark output) is distinct
    /// from actually showing a credential UI. Only the current native
    /// output owner may establish the latter after a qualified page flip.
    pub fn set_auth_ui_presented(&self, presented: bool) {
        let presented = presented
            && matches!(self.state(), SessionState::Login | SessionState::Locked)
            && !self.is_sleeping()
            && self.seat_active();
        if self.auth_ui_presented.replace(presented) != presented {
            for observer in self.observers() {
                observer.on_auth_ui_presentation_changed(presented);
            }
        }
    }
    pub fn auth_ui_presented(&self) -> bool {
        self.auth_ui_presented.get()
            && matches!(self.state(), SessionState::Login | SessionState::Locked)
            && !self.is_sleeping()
            && self.seat_active()
    }
    /// Prompt, identity, or selected session changed. Discard any previously
    /// queued proof even if the gate was already closed.
    pub fn invalidate_auth_ui(&self) {
        if matches!(self.state(), SessionState::Login | SessionState::Locked) {
            self.advance_transition_epoch();
            self.clear_auth_ui_proof(true);
        }
    }
    fn clear_auth_ui_proof(&self, force: bool) {
        if self.auth_ui_presented.replace(false) || force {
            for observer in self.observers() {
                observer.on_auth_ui_presentation_changed(false);
            }
        }
    }
    /// Seat/route ownership can change without changing logical output
    /// geometry or display IDs. Withdraw all earlier physical proof.
    pub fn withdraw_route_presentations(&self) {
        self.advance_transition_epoch();
        self.clear_route_presentations();
    }
    fn clear_route_presentations(&self) {
        self.presented.borrow_mut().clear();
        self.clear_auth_ui_proof(matches!(
            self.state(),
            SessionState::Login | SessionState::Locked
        ));
    }
    pub fn transition_epoch(&self) -> u64 {
        self.transition_epoch
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn last_lifecycle_transition(&self) -> u64 {
        self.last_lifecycle_transition.get()
    }
    fn advance_lifecycle_transition(&self) {
        self.advance_transition_epoch();
        self.last_lifecycle_transition.set(self.transition_epoch());
    }
    fn advance_transition_epoch(&self) {
        // The session thread remains the sole writer.
        let next = self
            .transition_epoch()
            .checked_add(1)
            .expect("secure transition epoch exhausted");
        self.transition_epoch
            .store(next, std::sync::atomic::Ordering::Release);
    }
    pub fn state(&self) -> SessionState {
        self.state.get()
    }
    pub fn is_blocked(&self) -> bool {
        self.state().is_blocked()
    }
    pub fn is_sleeping(&self) -> bool {
        self.sleeping.get()
    }
    pub fn seat_active(&self) -> bool {
        self.seat_active.get() && !self.terminal_renderer_withdrawn.get()
    }
    /// Ordinary input, focus and protocol effects have the same owner.
    /// Logical session activity alone is not proof of an awake, owned seat.
    fn ordinary_seat_active(&self) -> bool {
        self.state() == SessionState::Active && self.seat_active() && !self.is_sleeping()
    }
    /// A terminal native render owner may fail inside a borrowed Wayland
    /// import, scene paint or KMS configuration. Revoke the effective seat
    /// and authentication/capture/shell epoch synchronously without invoking
    /// observers that could reenter those owners. The deferred normal
    /// shutdown changes the raw seat edge and notifies existing observers.
    #[cfg(feature = "vulkan")]
    pub(crate) fn withdraw_terminal_renderer_authority(&self) {
        if !self.terminal_renderer_withdrawn.replace(true) {
            self.advance_transition_epoch();
        }
    }
    /// Narrow external Dock/Panel protocol admission. A supervised process
    /// may retain its connection for empty/revoked snapshots, but no
    /// application metadata or controls may cross sleep, VT or lock edges.
    pub fn allows_supervised_shell(&self) -> bool {
        self.ordinary_seat_active()
    }
    /// VT/seat ownership is independent of system suspend. Withdraw old
    /// presentation and protocol generations on either actual edge.
    pub fn set_seat_active(&self, active: bool) {
        let active = active && !self.terminal_renderer_withdrawn.get();
        if self.seat_active.replace(active) != active {
            self.advance_lifecycle_transition();
            self.clear_route_presentations();
            for observer in self.observers() {
                observer.on_session_seat_active_changed(active);
            }
        }
    }
    pub fn secure_container(&self) -> Option<Rc<SecureContainer>> {
        self.secure.clone()
    }
    fn observers(&self) -> Vec<Rc<dyn SessionObserver>> {
        let mut observers = self.observers.borrow_mut();
        observers.retain(|entry| entry.observer.strong_count() > 0);
        observers
            .iter()
            .filter_map(|entry| entry.observer.upgrade())
            .collect()
    }
    fn set_state(&self, state: SessionState, tree: Option<&mut SurfaceHierarchy>) {
        let previous = self.state.replace(state);
        if previous == state {
            return;
        }
        self.advance_lifecycle_transition();
        self.presented.borrow_mut().clear();
        self.set_auth_ui_presented(false);
        let blocked = state.is_blocked();
        if let Some(secure) = &self.secure {
            secure.set_blocked(blocked);
            match state {
                SessionState::Locking | SessionState::Unlocking => {
                    secure.set_covered(state == SessionState::Locking, true)
                }
                SessionState::Login => secure.set_covered(true, false),
                _ => {}
            }
        }
        if blocked != previous.is_blocked()
            && let Some(delegate) = &self.delegate
        {
            match (blocked, tree) {
                (true, Some(tree)) => delegate.on_session_blocked_in_tree(tree),
                (false, Some(tree)) => delegate.on_session_unblocked_in_tree(tree),
                (true, None) => delegate.on_session_blocked(),
                (false, None) => delegate.on_session_unblocked(),
            }
        }
        for observer in self.observers() {
            observer.on_session_state_changed(state);
        }
    }
    pub fn set_sleeping(&self, sleeping: bool) {
        if self.sleeping.replace(sleeping) != sleeping {
            // Even an unlocked session can cross suspend without changing
            // SessionState. Always invalidate deferred operations' epoch.
            self.advance_lifecycle_transition();
            self.clear_auth_ui_proof(matches!(
                self.state(),
                SessionState::Login | SessionState::Locked
            ));
            for observer in self.observers() {
                observer.on_session_sleeping_changed(sleeping);
            }
        }
    }
    pub fn request_lock(&self) -> bool {
        self.request_lock_with(None)
    }
    pub fn request_lock_in_tree(&self, tree: &mut SurfaceHierarchy) -> bool {
        self.request_lock_with(Some(tree))
    }
    fn request_lock_with(&self, tree: Option<&mut SurfaceHierarchy>) -> bool {
        if !self.lock_available() {
            return false;
        }
        if self.state() == SessionState::Unlocking
            && self.unlocking_from.get() == SessionState::Locked
        {
            self.set_state(SessionState::Locking, tree);
            if let Some(secure) = &self.secure {
                secure.set_covered(true, false);
            }
            return true;
        }
        if self.is_blocked() {
            return false;
        }
        self.set_state(SessionState::Locking, tree);
        true
    }
    /// A mirror has one logical picture but each physical destination must
    /// acknowledge its own presentation. All shields use its first mode's
    /// upright pixels, exactly like the desktop wallpaper.
    fn display_outputs(configuration: &AppliedConfiguration) -> Vec<SecureOutput> {
        let mut outputs = Vec::new();
        for logical in &configuration.logical_displays {
            let pixels = logical
                .destinations
                .first()
                .map_or_else(Default::default, |destination| {
                    configuration.pixel_size(logical, destination)
                });
            for destination in &logical.destinations {
                outputs.push(SecureOutput {
                    name: destination.value().to_string(),
                    bounds: logical.bounds,
                    scale: logical.scale.value(),
                    primary: logical.primary,
                    pixel_size: pixels,
                });
            }
        }
        outputs
    }
    pub fn set_display_configuration(&self, configuration: &AppliedConfiguration) {
        self.set_outputs(Self::display_outputs(configuration));
    }
    pub fn set_display_configuration_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        configuration: &AppliedConfiguration,
    ) {
        self.set_outputs_in_tree(tree, Self::display_outputs(configuration));
    }
    pub fn set_outputs(&self, outputs: Vec<SecureOutput>) {
        self.set_outputs_with(outputs, None);
    }
    pub fn set_outputs_in_tree(&self, tree: &mut SurfaceHierarchy, outputs: Vec<SecureOutput>) {
        self.set_outputs_with(outputs, Some(tree));
    }
    fn set_outputs_with(&self, outputs: Vec<SecureOutput>, tree: Option<&mut SurfaceHierarchy>) {
        if let Some(secure) = &self.secure {
            let old = secure.outputs();
            if old != outputs {
                self.advance_transition_epoch();
                self.clear_auth_ui_proof(matches!(
                    self.state(),
                    SessionState::Login | SessionState::Locked
                ));
                {
                    let mut presented = self.presented.borrow_mut();
                    for old in old.iter().filter(|old| !outputs.contains(old)) {
                        presented.remove(&old.name);
                    }
                }
                secure.set_outputs(outputs);
                for observer in self.observers() {
                    observer.on_session_outputs_changed();
                }
            }
        }
        self.finish_transition(tree);
    }
    fn every_output_presented(&self) -> bool {
        let Some(secure) = &self.secure else {
            return true;
        };
        let outputs = secure.outputs();
        !outputs.is_empty()
            && outputs
                .iter()
                .all(|o| self.presented.borrow().contains(&o.name))
    }
    fn finish_transition(&self, tree: Option<&mut SurfaceHierarchy>) {
        if !self.seat_active() || !self.every_output_presented() {
            return;
        }
        match self.state() {
            SessionState::Locking => self.set_state(SessionState::Locked, tree),
            SessionState::Unlocking => self.set_state(SessionState::Active, tree),
            _ => {}
        }
    }
    pub fn notify_output_presented(&self, output: &str) {
        self.notify_output_presented_with(output, None);
    }
    pub fn notify_output_presented_in_tree(&self, tree: &mut SurfaceHierarchy, output: &str) {
        self.notify_output_presented_with(output, Some(tree));
    }
    /// Use the phase epoch captured by the output owner before enqueueing an
    /// asynchronous presentation acknowledgement.
    pub fn notify_output_presented_for_epoch_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        output: &str,
        epoch: u64,
    ) {
        if epoch == self.transition_epoch() {
            self.notify_output_presented_with(output, Some(tree));
        }
    }
    fn notify_output_presented_with(&self, output: &str, tree: Option<&mut SurfaceHierarchy>) {
        if self.secure.as_ref().is_some_and(|secure| {
            !secure
                .outputs()
                .iter()
                .any(|candidate| candidate.name == output)
        }) {
            return;
        }
        if !matches!(
            self.state(),
            SessionState::Locking | SessionState::Unlocking
        ) {
            return;
        }
        self.presented.borrow_mut().insert(output.to_string());
        self.finish_transition(tree);
    }
    pub fn notify_frame_presented(&self) {
        self.notify_frame_presented_with(None);
    }
    pub fn notify_frame_presented_in_tree(&self, tree: &mut SurfaceHierarchy) {
        self.notify_frame_presented_with(Some(tree));
    }
    fn notify_frame_presented_with(&self, tree: Option<&mut SurfaceHierarchy>) {
        if !matches!(
            self.state(),
            SessionState::Locking | SessionState::Unlocking
        ) {
            return;
        }
        if let Some(secure) = &self.secure {
            self.presented
                .borrow_mut()
                .extend(secure.outputs().into_iter().map(|o| o.name));
        }
        self.finish_transition(tree);
    }
    /// Fixture/model owners without a native authentication authority.
    pub fn request_unlock(&self) -> bool {
        self.auth_authority.borrow().is_none() && self.request_unlock_with(None)
    }
    pub fn request_unlock_in_tree(&self, tree: &mut SurfaceHierarchy) -> bool {
        self.auth_authority.borrow().is_none() && self.request_unlock_with(Some(tree))
    }
    pub(crate) fn install_auth_owner(
        &self,
        input: &Rc<dyn EventSink>,
        lock_ready: bool,
    ) -> std::io::Result<AuthAuthority> {
        if self.auth_authority.borrow().is_some() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let authority = AuthAuthority(Rc::new(()));
        self.auth_authority
            .replace(Some(Rc::downgrade(&authority.0)));
        self.auth_input.replace(Some(Rc::downgrade(input)));
        self.set_lock_available(lock_ready);
        Ok(authority)
    }
    fn owns_auth(&self, authority: &AuthAuthority) -> bool {
        self.auth_authority
            .borrow()
            .as_ref()
            .is_some_and(|key| key.ptr_eq(&Rc::downgrade(&authority.0)))
    }
    pub(crate) fn authenticated_unlock_in_tree(
        &self,
        tree: &mut SurfaceHierarchy,
        authority: &AuthAuthority,
    ) -> bool {
        self.owns_auth(authority)
            && self.state() == SessionState::Locked
            && !self.is_sleeping()
            && self.request_unlock_with(Some(tree))
    }
    pub(crate) fn uninstall_auth_owner(&self, authority: &AuthAuthority) {
        if self.owns_auth(authority) {
            self.set_lock_available(false);
            self.auth_input.take();
            // Keep the closed capability slot occupied. No later model or
            // untrusted path can unlock a live session after owner teardown.
        }
    }
    fn request_unlock_with(&self, tree: Option<&mut SurfaceHierarchy>) -> bool {
        if !self.lock_available()
            || !self.seat_active()
            || !matches!(self.state(), SessionState::Locked | SessionState::Login)
        {
            return false;
        }
        self.unlocking_from.set(self.state());
        self.set_state(SessionState::Unlocking, tree);
        true
    }
    pub fn add_observer(&self, observer: &Rc<dyn SessionObserver>) -> SessionObserverId {
        let weak = Rc::downgrade(observer);
        let id = {
            let mut observers = self.observers.borrow_mut();
            if let Some(existing) = observers.iter().find(|o| Weak::ptr_eq(&o.observer, &weak)) {
                return existing.id;
            }
            let id = SessionObserverId(self.next_observer.get());
            self.next_observer.set(id.0.wrapping_add(1));
            observers.push(Observer { id, observer: weak });
            id
        };
        observer.on_session_state_changed(self.state());
        id
    }
    pub fn remove_observer(&self, id: SessionObserverId) {
        self.observers.borrow_mut().retain(|o| o.id != id);
    }
    pub fn allows_capture(&self) -> bool {
        // Pixels require a present, awake, unblocked session; VT/sleep
        // changes may occur without changing SessionState.
        self.allows_supervised_shell()
    }
    pub fn allows_direct_scanout(&self) -> bool {
        !self.is_blocked() && !self.terminal_renderer_withdrawn.get()
    }
    pub fn set_auth_input(&self, input: Option<&Rc<dyn EventSink>>) {
        if self.auth_authority.borrow().is_none() {
            self.auth_input.replace(input.map(Rc::downgrade));
        }
    }
}
impl SessionGate for SessionController {
    fn restricts_input(&self) -> bool {
        !self.ordinary_seat_active()
    }
    fn input_root(&self) -> Option<NodeRef> {
        None
    }
    fn secure_input(&self) -> Option<Rc<dyn EventSink>> {
        if !self.seat_active() || self.is_sleeping() {
            return None;
        }
        self.auth_input.borrow().as_ref().and_then(Weak::upgrade)
    }
    fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
        !self.restricts_input()
    }
    fn allows_activation(&self) -> bool {
        !self.restricts_input()
    }
    fn touch_down_epoch(&self) -> Option<u64> {
        // Secure authentication is routed to EventSink, not to a surface.
        // Use the existing session generation for ordinary surface Down.
        self.ordinary_seat_active().then(|| self.transition_epoch())
    }
    fn clipboard_paste_epoch(&self) -> Option<u64> {
        self.allows_supervised_shell()
            .then(|| self.transition_epoch())
    }
}

#[cfg(test)]
mod lifecycle_revision_tests {
    use super::*;
    #[test]
    fn actual_edges_stamp_before_synchronous_callbacks_but_not_presentation_only_changes() {
        use crate::{core::main_loop::MainLoop, scene::scene::Scene};
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let root = scene
            .root()
            .add_child(crate::scene::node::Node::new("lifecycle-test"))
            .unwrap();
        let secure = SecureContainer::with_settings(root, main.event_loop(), "/dev/null".into());
        let s = SessionController::new(Some(secure), None, SessionState::Login);
        struct Watch(Rc<SessionController>, Rc<Cell<bool>>);
        impl Watch {
            fn check(&self) {
                if self.1.get() {
                    assert_eq!(
                        self.0.last_lifecycle_transition(),
                        self.0.transition_epoch()
                    );
                }
            }
        }
        impl SessionObserver for Watch {
            fn on_session_state_changed(&self, _: SessionState) {
                self.check();
            }
            fn on_session_sleeping_changed(&self, _: bool) {
                self.check();
            }
            fn on_session_seat_active_changed(&self, _: bool) {
                self.check();
            }
            fn on_auth_ui_presentation_changed(&self, _: bool) {
                self.check();
            }
        }
        let check = Rc::new(Cell::new(false));
        let observer: Rc<dyn SessionObserver> = Rc::new(Watch(s.clone(), check.clone()));
        s.add_observer(&observer);
        let initial = s.last_lifecycle_transition();
        s.set_auth_ui_presented(true);
        s.invalidate_auth_ui();
        s.withdraw_route_presentations();
        s.set_outputs(vec![SecureOutput {
            name: "head".into(),
            ..Default::default()
        }]);
        assert!(s.transition_epoch() > initial);
        assert_eq!(s.last_lifecycle_transition(), initial);
        check.set(true);
        let prior = s.transition_epoch();
        s.set_seat_active(false);
        s.set_seat_active(false);
        s.set_seat_active(true);
        s.set_sleeping(true);
        s.set_sleeping(true);
        s.set_sleeping(false);
        assert!(s.request_unlock());
        assert_eq!(s.state(), SessionState::Unlocking);
        s.notify_frame_presented();
        assert_eq!(s.state(), SessionState::Active);
        assert_eq!(s.last_lifecycle_transition(), prior + 6);
    }
}
