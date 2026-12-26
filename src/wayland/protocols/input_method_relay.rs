// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    forwarded_keys::ForwardedKeys,
    input_method::EditError,
    input_method::MethodState,
    input_method_popup::Popup,
    keyboard_grab::KeyboardGrab,
    text_input::{TextInputEdit, TextInputState},
    wl_compositor::SurfaceResources,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    core::main_loop::main_loop,
    input::{
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        types::Timestamp,
    },
    render::output_scheduler::monotonic_now,
    scene::node::NodeRef,
    wayland::{resource_reference::ResourceReference, server::Server},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Resource, WEnum, Weak as WlWeak,
    backend::{ClientId, ObjectId},
    protocol::wl_surface::WlSurface,
};

pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_protocols::wp::text_input::zv3::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::wp::text_input::zv3::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/input-method-unstable-v2.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/input-method-unstable-v2.xml");
}
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect};
use protocol::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    zwp_input_method_v2::{Event, ZwpInputMethodV2},
};
pub struct NativeMethod {
    resource: WlWeak<ZwpInputMethodV2>,
    state: RefCell<MethodState>,
}
impl NativeMethod {
    pub fn new(resource: &ZwpInputMethodV2) -> Rc<Self> {
        Rc::new(Self {
            resource: resource.downgrade(),
            state: RefCell::default(),
        })
    }
    pub fn id(&self) -> ObjectId {
        self.resource.id()
    }
    pub fn set_commit(&self, text: String) -> Result<(), EditError> {
        self.state.borrow_mut().set_commit(text)
    }
    pub fn set_preedit(&self, text: String, begin: i32, end: i32) -> Result<(), EditError> {
        self.state.borrow_mut().set_preedit(text, begin, end)
    }
    pub fn set_deletion(&self, before: u32, after: u32) {
        self.state.borrow_mut().set_deletion(before, after);
    }
}
/// Safe equivalent of the source's TextInput base class; stable resource
/// identities and weak ownership instead of raw pointers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputId {
    Native(ObjectId),
    Shell(u64),
}
pub trait TextInput {
    fn id(&self) -> TextInputId;
    fn client(&self) -> Option<ClientId>;
    fn state(&self) -> TextInputState;
    fn attached(&self) -> bool;
    fn owns_surface(&self, _: SurfaceId) -> bool {
        false
    }
    fn send_edit(&self, edit: &TextInputEdit);
    fn detached(&self, _: &mut SurfaceHierarchy) {}
    fn focus_changed(
        &self,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    );
}
pub struct InputMethodManager {
    this: Weak<Self>,
    server: Weak<Server<ProtocolState>>,
    closed: Cell<bool>,
    resources: RefCell<HashMap<ObjectId, ResourceReference>>,
    dispatcher: SurfaceDispatcher,
    popup_layer: RefCell<Option<NodeRef>>,
    placement_area: RefCell<Option<Rc<dyn Fn(Rect) -> Rect>>>,
    popups: RefCell<Vec<Weak<Popup>>>,
    popup_sync: Cell<bool>,
    grab: RefCell<Option<KeyboardGrab>>,
    forwarded: RefCell<ForwardedKeys>,
    recent_keymaps: RefCell<VecDeque<String>>,

    event_loop: Rc<EventLoop>,
    idle: Cell<bool>,
    seat: Rc<Seat>,
    surfaces: SurfaceResources,
    observer: Cell<Option<SeatObserverId>>,
    next_shell_text_id: Cell<u64>,
    texts: RefCell<Vec<Weak<dyn TextInput>>>,
    active: RefCell<Option<(TextInputId, Weak<dyn TextInput>)>>,
    // MethodState is the already ported method protocol transaction.
    // Actual native method resource is attached by the method-v2 adapter.
    method: RefCell<Option<Rc<NativeMethod>>>,
}
impl InputMethodManager {
    pub fn new(server: &Rc<Server<ProtocolState>>, seat: Rc<Seat>) -> io::Result<Rc<Self>> {
        let (surfaces, dispatcher) =
            server.with_state(|s| (s.surface_resources.clone(), s.surfaces.clone()))?;
        let event_loop = main_loop().ok_or(io::ErrorKind::NotConnected)?;
        let manager = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            server: Rc::downgrade(server),
            closed: Cell::new(false),
            resources: RefCell::default(),
            dispatcher,
            popup_layer: RefCell::default(),
            placement_area: RefCell::default(),
            popups: RefCell::default(),
            popup_sync: Cell::new(false),
            grab: RefCell::default(),
            forwarded: RefCell::default(),
            recent_keymaps: RefCell::default(),

            event_loop,
            idle: Cell::new(false),
            seat,
            surfaces,
            observer: Cell::new(None),
            next_shell_text_id: Cell::new(0),
            texts: RefCell::default(),
            active: RefCell::default(),
            method: RefCell::default(),
        });
        let observer: Rc<dyn SeatObserver> = manager.clone();
        manager
            .observer
            .set(Some(manager.seat.add_observer(&observer)));
        let weak = Rc::downgrade(&manager);
        manager
            .seat
            .set_input_method_filter(Some(Rc::new(move |timestamp, key, pressed| {
                weak.upgrade()
                    .is_some_and(|m| m.filter_key(timestamp, key, pressed))
            })));
        Ok(manager)
    }
    pub(super) fn register_resource<R: Resource>(&self, resource: &R) {
        self.resources
            .borrow_mut()
            .insert(resource.id(), ResourceReference::new(resource));
    }
    pub(super) fn forget_resource(&self, id: &ObjectId) {
        self.resources.borrow_mut().remove(id);
    }
    pub(super) fn retired(&self) -> bool {
        self.closed.get() && self.resources.borrow().is_empty()
    }
    pub fn shutdown(&self) {
        let was_usable = self.usable();
        if self.closed.replace(true) {
            return;
        }
        // Source disables the filter and detaches seat observers before
        // destroying any native resources. Do not deliver input into an
        // already stopped shell.
        self.seat.set_input_method_filter(None);
        if let Some(id) = self.observer.take() {
            self.seat.remove_observer(id);
        }
        self.active.borrow_mut().take();
        let down = self.forwarded.borrow_mut().reset_context();
        if was_usable {
            for key in down {
                self.seat
                    .dispatch_key_to_clients(monotonic_now(), key, false);
            }
        }
        let snapshot = self
            .resources
            .borrow()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for reference in snapshot {
            if let (Some(id), Some(backend)) = (reference.get(), reference.backend()) {
                let _ = backend.destroy_object::<ProtocolState>(&id);
            }
        }
        // Native destroyed callbacks remove their own resources. A relay
        // with no bound clients can retire immediately.
        if let Some(server) = self.server.upgrade() {
            let _ = server.with_state_mut(|state| state.prune_retired_text_input_managers());
        }
    }
    pub fn seat(&self) -> &Rc<Seat> {
        &self.seat
    }
    pub fn focused_surface(&self) -> Option<SurfaceId> {
        self.seat.focused_surface()
    }
    pub fn surface_resource(&self, id: SurfaceId) -> Option<WlSurface> {
        self.surfaces.resource_for_surface(id)
    }
    pub(super) fn usable(&self) -> bool {
        !self.closed.get()
            && !self.seat.was_shutdown()
            && self.seat.focused_surface().is_some()
            && !self
                .seat
                .session_gate()
                .is_some_and(|g| g.restricts_input())
    }
    pub fn focused_client(&self, client: &ClientId) -> bool {
        self.usable()
            && self
                .focused_surface()
                .and_then(|id| self.surface_resource(id))
                .and_then(|r| r.client())
                .is_some_and(|c| c.id() == *client)
    }
    fn eligible(&self, t: &dyn TextInput) -> bool {
        t.attached()
            && match t.client() {
                Some(client) => self.focused_client(&client),
                None => {
                    self.usable() && self.focused_surface().is_some_and(|id| t.owns_surface(id))
                }
            }
    }
    pub(crate) fn owns_shell_input(&self, dispatcher: &SurfaceDispatcher, seat: &Rc<Seat>) -> bool {
        self.dispatcher.same_instance(dispatcher) && Rc::ptr_eq(&self.seat, seat)
    }
    pub fn next_shell_text_input_id(&self) -> TextInputId {
        let id = self
            .next_shell_text_id
            .get()
            .checked_add(1)
            .expect("shell text identity exhausted");
        self.next_shell_text_id.set(id);
        TextInputId::Shell(id)
    }
    pub fn active(&self) -> Option<Rc<dyn TextInput>> {
        self.active.borrow().as_ref()?.1.upgrade()
    }
    pub fn active_state(&self) -> Option<TextInputState> {
        self.active()
            .filter(|t| self.eligible(t.as_ref()))
            .map(|t| t.state())
    }
    pub fn current_preedit(&self, t: &dyn TextInput) -> TextInputEdit {
        if self.active().is_some_and(|a| a.id() == t.id()) && self.eligible(t) {
            if let Some(method) = self.method.borrow().as_ref() {
                return method.state.borrow().current_preedit();
            }
        }
        TextInputEdit::default()
    }
    pub fn add(&self, t: &Rc<dyn TextInput>) {
        self.texts.borrow_mut().push(Rc::downgrade(t));
    }
    pub fn remove(&self, t: &dyn TextInput) {
        self.texts
            .borrow_mut()
            .retain(|p| p.upgrade().is_some_and(|other| other.id() != t.id()));
        self.deactivate(t);
    }
    pub fn activate(&self, tree: &mut SurfaceHierarchy, t: &Rc<dyn TextInput>, mut restart: bool) {
        if let Some(previous) = self.active() {
            if previous.id() != t.id() {
                self.deactivate_method(false);
                previous.detached(tree);
                restart = true;
            }
        } else {
            restart = true;
        }
        self.active.replace(Some((t.id(), Rc::downgrade(t))));
        self.send_state(restart);
    }
    pub fn deactivate(&self, t: &dyn TextInput) {
        if self
            .active
            .borrow()
            .as_ref()
            .is_some_and(|(id, _)| *id == t.id())
        {
            self.deactivate_method(false);
        }
    }
    fn deactivate_method(&self, focus_changed: bool) {
        if self.active.borrow_mut().take().is_none() {
            return;
        }
        self.reset_forwarded(!focus_changed);
        if let Some(method) = self.method.borrow().as_ref() {
            let mut state = method.state.borrow_mut();
            state.deactivate();
            if let Ok(r) = method.resource.upgrade() {
                r.deactivate();
                state.done();
                r.done();
            }
        }
        self.request_popup_update();
    }
    pub fn attach_method(&self, method: Rc<NativeMethod>) -> bool {
        if self.method.borrow().is_some() {
            if let Ok(r) = method.resource.upgrade() {
                r.unavailable();
            }
            return false;
        }
        self.method.replace(Some(method));
        self.send_state(true);
        true
    }
    pub fn remove_method(&self, method: &NativeMethod) {
        if self
            .method
            .borrow()
            .as_ref()
            .is_some_and(|m| m.id() == method.id())
        {
            self.method.borrow_mut().take();
            self.grab.borrow_mut().take();
            self.release_forwarded(true);
            self.forwarded.borrow_mut().clear_forwarded();
            self.forwarded.borrow_mut().clear_grabbed();
            // Child native resources are destroyed by the protocol
            // resource retirement path, before the next method binds.
        }
        self.request_popup_update();
    }
    pub fn commit_method(&self, method: &NativeMethod, serial: u32) {
        let active = self.active();
        let current = self
            .method
            .borrow()
            .as_ref()
            .is_some_and(|m| m.id() == method.id())
            && active.as_ref().is_some_and(|t| self.eligible(t.as_ref()));
        let state = active.as_ref().map(|t| t.state()).unwrap_or_default();
        let edit = method.state.borrow_mut().commit(current, serial, &state);
        if let (Some(active), Some(edit)) = (active, edit) {
            active.send_edit(&edit);
        }
    }
    pub fn state_changed(&self, t: &dyn TextInput, batched: bool) {
        if !self.active().is_some_and(|a| a.id() == t.id()) {
            return;
        }
        if !batched {
            self.send_state(false);
            return;
        }
        if self.idle.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            if let Some(relay) = weak.upgrade() {
                relay.idle.set(false);
                relay.send_state(false);
            }
        });
    }
    pub fn set_popup_layer(&self, layer: NodeRef) {
        self.popup_layer.replace(Some(layer));
        self.request_popup_update();
    }
    pub fn set_placement_area(&self, area: Rc<dyn Fn(Rect) -> Rect>) {
        self.placement_area.replace(Some(area));
        self.request_popup_update();
    }
    pub fn scene_changed(&self) {
        if self.popups.borrow().is_empty() || self.popup_sync.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            if let Some(relay) = weak.upgrade() {
                if relay.popup_sync.replace(false) {
                    relay.request_popup_update();
                }
            }
        });
    }
    pub(super) fn add_popup(&self, p: &Rc<Popup>) {
        self.popups.borrow_mut().push(Rc::downgrade(p));
    }
    pub(super) fn remove_popup(&self, p: &Popup) {
        self.popups
            .borrow_mut()
            .retain(|w| w.upgrade().is_some_and(|other| other.id() != p.id()));
    }
    fn request_popup_update(&self) {
        if self.popups.borrow().is_empty() {
            return;
        }
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(relay) = weak.upgrade() {
                relay.update_popups(tree);
            }
        });
    }
    pub(super) fn update_popups(&self, tree: &mut SurfaceHierarchy) {
        self.popup_sync.set(false);
        let active = self.active_state();
        let method = self.method.borrow().as_ref().map(|m| m.id());
        let target = self.focused_surface();
        let layer = self.popup_layer.borrow().clone();
        let placement = self.placement_area.borrow().clone();
        let snapshot = self.popups.borrow().clone();
        for weak in snapshot {
            if let Some(p) = weak.upgrade() {
                if !self.popups.borrow().iter().any(|w| w.ptr_eq(&weak)) {
                    continue;
                }
                let visible = active.is_some() && method.as_ref() == Some(p.method());
                p.update(
                    tree,
                    visible,
                    layer.as_ref(),
                    active.as_ref().and_then(|s| s.rectangle),
                    if visible { target } else { None },
                    |caret| placement.as_ref().map(|f| f(caret)).unwrap_or_default(),
                );
            }
        }
    }
    pub(super) fn method_popup_ids(&self, method: &ObjectId) -> Vec<ObjectId> {
        self.popups
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|p| p.method() == method)
            .map(|p| p.id())
            .collect()
    }
    pub(super) fn current_method_id(&self) -> Option<ObjectId> {
        self.method.borrow().as_ref().map(|m| m.id())
    }
    pub(super) fn method_grab_id(&self, method: &ObjectId) -> Option<ObjectId> {
        if self.current_method_id().as_ref() != Some(method) {
            return None;
        }
        self.grab.borrow().as_ref().map(|g| g.resource.id())
    }
    fn release_forwarded(&self, dispatch: bool) {
        let down = self.forwarded.borrow_mut().release_forwarded();
        if dispatch && self.usable() {
            for key in down {
                self.seat
                    .dispatch_key_to_clients(monotonic_now(), key, false);
            }
        }
    }
    fn reset_forwarded(&self, dispatch: bool) {
        let down = self.forwarded.borrow_mut().reset_context();
        if dispatch && self.usable() {
            for key in down {
                self.seat
                    .dispatch_key_to_clients(monotonic_now(), key, false);
            }
        }
    }
    pub(super) fn grab_keyboard(
        &self,
        method: &NativeMethod,
        resource: &ZwpInputMethodKeyboardGrabV2,
        request: &ZwpInputMethodV2,
    ) {
        if self.current_method_id() != Some(method.id()) {
            return;
        }
        if self.grab.borrow().is_some() {
            request.post_error(0u32, "Keyboard already grabbed");
            return;
        }
        let grab = KeyboardGrab::new(resource, self.forwarded.borrow().generation());
        if grab.send_keymap(&self.seat, &self.recent_keymaps).is_err() {
            request.post_error(0u32, "Cannot send input-method keymap");
            return;
        }
        grab.send_repeat(self.seat.key_repeat_settings());
        if let Some(server) = self.server.upgrade() {
            if self.active_state().is_some() {
                grab.send_modifiers(&self.seat, server.serial_tracker());
            }
        }
        self.grab.replace(Some(grab));
    }
    pub(super) fn remove_grab(&self, resource: &ZwpInputMethodKeyboardGrabV2) {
        if self
            .grab
            .borrow()
            .as_ref()
            .is_some_and(|g| g.resource.id() == resource.id())
        {
            self.grab.borrow_mut().take();
            self.release_forwarded(true);
            self.forwarded.borrow_mut().clear_grabbed();
        }
    }
    fn filter_key(&self, timestamp: Timestamp, key: u32, pressed: bool) -> bool {
        if self.active_state().is_none() || self.current_method_id().is_none() {
            return false;
        }
        let Some(server) = self.server.upgrade() else {
            return false;
        };
        let grab = self.grab.borrow();
        let Some(grab) = grab.as_ref() else {
            return false;
        };
        let mut keys = self.forwarded.borrow_mut();
        if grab.generation != keys.generation() {
            return false;
        }
        grab.send_key(server.serial_tracker(), &mut keys, timestamp, key, pressed)
    }
    pub fn grabs_keyboard(&self) -> bool {
        self.active_state().is_some()
            && self.current_method_id().is_some()
            && self
                .grab
                .borrow()
                .as_ref()
                .is_some_and(|g| g.generation == self.forwarded.borrow().generation())
    }
    pub(super) fn forward_key(&self, client: ClientId, time: u32, key: u32, pressed: bool) -> bool {
        if self.active_state().is_none()
            || !self
                .method
                .borrow()
                .as_ref()
                .and_then(|m| m.resource.upgrade().ok())
                .and_then(|r| r.client())
                .is_some_and(|c| c.id() == client)
        {
            return false;
        }
        if !self
            .forwarded
            .borrow_mut()
            .accept_forward(time, key, pressed)
        {
            return false;
        }
        self.seat
            .dispatch_key_to_clients(i64::from(time) * 1_000_000, key, pressed);
        true
    }
    pub(super) fn recent_keymaps(&self) -> VecDeque<String> {
        self.recent_keymaps.borrow().clone()
    }
    pub fn commit_text(&self, text: String) -> bool {
        if !super::text_input::valid_ime_text(&text) {
            return false;
        }
        let Some(active) = self.active().filter(|t| self.eligible(t.as_ref())) else {
            return false;
        };
        let mut edit = self.current_preedit(active.as_ref());
        edit.commit = Some(text);
        active.send_edit(&edit);
        true
    }
    fn send_state(&self, restart: bool) {
        let Some(s) = self.active_state() else {
            return;
        };
        let Some(method) = self.method.borrow().as_ref().cloned() else {
            return;
        };
        let Ok(r) = method.resource.upgrade() else {
            return;
        };
        let mut state = method.state.borrow_mut();
        if restart {
            self.reset_forwarded(true);
            state.activate();
            r.activate();
        }
        if let Some(text) = s.surrounding {
            r.surrounding_text(text, s.cursor as u32, s.anchor as u32);
        }
        // Preserve unknown raw enum values as the source C++ transport does.
        let _ = r.send_event(Event::TextChangeCause {
            cause: WEnum::Unknown(s.cause),
        });
        if let Some((hint, purpose)) = s.content {
            let _ = r.send_event(Event::ContentType {
                hint: WEnum::Unknown(hint),
                purpose: WEnum::Unknown(purpose),
            });
        }
        state.done();
        r.done();
        drop(state);
        self.request_popup_update();
    }
}
impl SeatObserver for InputMethodManager {
    fn on_keyboard_layout_updated(&self, _: &Seat) {
        let grab = self.grab.borrow();
        if let Some(grab) = grab.as_ref() {
            let _ = grab.send_keymap(&self.seat, &self.recent_keymaps);
        }
        drop(grab);
        self.on_keyboard_modifier_updated(&self.seat);
    }
    fn on_key_repeat_settings_changed(&self, _: &Seat) {
        if let Some(grab) = self.grab.borrow().as_ref() {
            grab.send_repeat(self.seat.key_repeat_settings());
        }
    }
    fn on_keyboard_modifier_updated(&self, _: &Seat) {
        if !self.grabs_keyboard() {
            return;
        }
        if let (Some(server), Some(grab)) = (self.server.upgrade(), self.grab.borrow().as_ref()) {
            grab.send_modifiers(&self.seat, server.serial_tracker());
        }
    }

    fn on_surface_focused(
        &self,
        _: &Seat,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        self.deactivate_method(true);
        let snapshot = self.texts.borrow().clone();
        for weak in snapshot {
            if let Some(text) = weak.upgrade() {
                if self.texts.borrow().iter().any(|w| w.ptr_eq(&weak)) {
                    text.focus_changed(tree, gained, lost);
                }
            }
        }
    }
}
impl Drop for InputMethodManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl ProtocolState {
    pub(super) fn prune_retired_text_input_managers(&mut self) {
        self.text_input_managers.retain(|_, relay| !relay.retired());
    }
}
