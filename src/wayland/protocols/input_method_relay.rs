// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    input_method::EditError,
    input_method::MethodState,
    text_input::{TextInputEdit, TextInputState},
    wl_compositor::SurfaceResources,
};
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    core::main_loop::main_loop,
    input::{
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
    },
    wayland::server::Server,
};
use std::{
    cell::{Cell, RefCell},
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
use lawn_toolkit::base::event_loop::EventLoop;
use protocol::zwp_input_method_v2::{Event, ZwpInputMethodV2};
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
pub trait TextInput {
    fn id(&self) -> ObjectId;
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
    event_loop: Rc<EventLoop>,
    idle: Cell<bool>,
    seat: Rc<Seat>,
    surfaces: SurfaceResources,
    observer: Cell<Option<SeatObserverId>>,
    texts: RefCell<Vec<Weak<dyn TextInput>>>,
    active: RefCell<Option<Weak<dyn TextInput>>>,
    // MethodState is the already ported method protocol transaction.
    // Actual native method resource is attached by the method-v2 adapter.
    method: RefCell<Option<Rc<NativeMethod>>>,
}
impl InputMethodManager {
    pub fn new(server: &Rc<Server<ProtocolState>>, seat: Rc<Seat>) -> io::Result<Rc<Self>> {
        let surfaces = server.with_state(|s| s.surface_resources.clone())?;
        let event_loop = main_loop().ok_or(io::ErrorKind::NotConnected)?;
        let manager = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            event_loop,
            idle: Cell::new(false),
            seat,
            surfaces,
            observer: Cell::new(None),
            texts: RefCell::default(),
            active: RefCell::default(),
            method: RefCell::default(),
        });
        let observer: Rc<dyn SeatObserver> = manager.clone();
        manager
            .observer
            .set(Some(manager.seat.add_observer(&observer)));
        Ok(manager)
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
    fn usable(&self) -> bool {
        !self.seat.was_shutdown()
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
    pub fn active(&self) -> Option<Rc<dyn TextInput>> {
        self.active.borrow().as_ref()?.upgrade()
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
                self.deactivate_method();
                previous.detached(tree);
                restart = true;
            }
        } else {
            restart = true;
        }
        self.active.replace(Some(Rc::downgrade(t)));
        self.send_state(restart);
    }
    pub fn deactivate(&self, t: &dyn TextInput) {
        if self.active().is_some_and(|active| active.id() == t.id()) {
            self.deactivate_method();
        }
    }
    fn deactivate_method(&self) {
        if self.active.borrow_mut().take().is_none() {
            return;
        }
        if let Some(method) = self.method.borrow().as_ref() {
            let mut state = method.state.borrow_mut();
            state.deactivate();
            if let Ok(r) = method.resource.upgrade() {
                r.deactivate();
                state.done();
                r.done();
            }
        }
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
        }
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
    }
}
impl SeatObserver for InputMethodManager {
    fn on_surface_focused(
        &self,
        _: &Seat,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        self.deactivate_method();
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
        if let Some(id) = self.observer.take() {
            self.seat.remove_observer(id);
        }
    }
}
