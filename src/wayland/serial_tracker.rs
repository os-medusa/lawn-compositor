// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/serial_tracker.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::{client_tracker::ClientTracker, resource_reference::ResourceReference};
use std::{
    cell::{Cell, RefCell},
    fmt,
    time::{Duration, Instant},
};
use wayland_server::{
    Client, Resource,
    backend::{ClientId, ObjectId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EventType {
    #[default]
    PointerEnter,
    PointerLeave,
    PointerLeftButtonDown,
    PointerLeftButtonUp,
    PointerMiddleButtonDown,
    PointerMiddleButtonUp,
    PointerRightButtonDown,
    PointerRightButtonUp,
    PointerForwardButtonDown,
    PointerForwardButtonUp,
    PointerBackButtonDown,
    PointerBackButtonUp,
    TouchDown,
    TouchUp,
    OtherEvent,
}
impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PointerEnter => "pointer_enter",
            Self::PointerLeave => "pointer_leave",
            Self::PointerLeftButtonDown => "left_button_down",
            Self::PointerLeftButtonUp => "left_button_up",
            Self::PointerMiddleButtonDown => "middle_button_down",
            Self::PointerMiddleButtonUp => "middle_button_up",
            Self::PointerRightButtonDown => "right_button_down",
            Self::PointerRightButtonUp => "right_button_up",
            Self::PointerForwardButtonDown => "forward_button_down",
            Self::PointerForwardButtonUp => "forward_button_up",
            Self::PointerBackButtonDown => "back_button_down",
            Self::PointerBackButtonUp => "back_button_up",
            Self::TouchDown => "touch_down",
            Self::TouchUp => "touch_up",
            Self::OtherEvent => "other event",
        }
    }
}
const MAX_EVENTS: usize = 1024;
const MAX_INTERACTIONS: usize = 256;
const MAX_ACTIVATIONS: usize = 1024;
const MAX_POPUP_AGE: Duration = Duration::from_secs(5);
#[derive(Default)]
struct Activation {
    recipient: ResourceReference,
    serial: u32,
    time: Option<Instant>,
}
#[derive(Default)]
struct InteractionEntry {
    device: ResourceReference,
    surface: ResourceReference,
    serial: u32,
    time: Option<Instant>,
    touch_id: Option<i32>,
    touch_ended: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interaction {
    pub surface: ObjectId,
    pub touch_id: Option<i32>,
}
/// The single serial ledger for a native Wayland display. Smithay's generic
/// counter skips zero on wrap; libwayland's per-display serial increments
/// through zero, so this source contract retains the wrapping counter.
pub struct SerialTracker {
    clients: ClientTracker,
    active: Cell<bool>,
    min_event: Cell<u32>,
    max_event: Cell<u32>,
    events: RefCell<Box<[EventType; MAX_EVENTS]>>,
    key_serial: Cell<Option<u32>>,
    interactions: RefCell<Box<[InteractionEntry; MAX_INTERACTIONS]>>,
    activations: RefCell<Box<[Activation; MAX_ACTIVATIONS]>>,
    last_popup_interaction: Cell<Option<Instant>>,
}
impl SerialTracker {
    pub fn new(clients: ClientTracker) -> Self {
        Self {
            clients,
            active: Cell::new(true),
            min_event: Cell::new(1),
            max_event: Cell::new(1),
            events: RefCell::new(Box::new([EventType::default(); MAX_EVENTS])),
            key_serial: Cell::new(None),
            interactions: RefCell::new(Box::new(std::array::from_fn(|_| {
                InteractionEntry::default()
            }))),
            activations: RefCell::new(Box::new(std::array::from_fn(|_| Activation::default()))),
            last_popup_interaction: Cell::new(None),
        }
    }
    pub fn shutdown(&self) {
        self.active.set(false);
        self.revoke_activation_serials();
        for entry in self.interactions.borrow_mut().iter_mut() {
            entry.device.clear();
            entry.surface.clear();
        }
    }
    pub fn next_serial(&self, event: EventType) -> u32 {
        if !self.active.get() {
            return 0;
        }
        let serial = self.max_event.get();
        self.events.borrow_mut()[serial as usize % MAX_EVENTS] = event;
        let max = serial.wrapping_add(1);
        self.max_event.set(max);
        if max.wrapping_sub(self.min_event.get()) > MAX_EVENTS as u32 {
            self.min_event.set(max.wrapping_sub(MAX_EVENTS as u32));
        }
        serial
    }
    pub fn event_type(&self, serial: u32) -> Option<EventType> {
        let min = self.min_event.get();
        let max = self.max_event.get();
        if serial.wrapping_sub(min) >= max.wrapping_sub(min) {
            return None;
        }
        Some(self.events.borrow()[serial as usize % MAX_EVENTS])
    }
    pub fn maybe_next_key_serial(&self) -> u32 {
        if let Some(serial) = self.key_serial.get() {
            return serial;
        }
        let serial = self.next_serial(EventType::OtherEvent);
        self.key_serial.set(Some(serial));
        serial
    }
    pub fn reset_key_serial(&self) {
        self.key_serial.set(None);
    }
    fn ordinary_evidence_owner(&self, reference: &ResourceReference) -> Option<ClientId> {
        let handle = reference.backend()?;
        let client = reference.client()?;
        if !self
            .clients
            .ordinary_backend_input_evidence(&handle, &client)
        {
            return None;
        }
        Some(client)
    }
    /// Unspent input evidence must not mint a new xdg-activation token
    /// after the seat that delivered the input has lost its authority.
    pub(crate) fn revoke_activation_serials(&self) {
        for entry in self.activations.borrow_mut().iter_mut() {
            entry.recipient.clear();
        }
    }
    pub fn record_activation_serial<R: Resource>(&self, serial: u32, recipient: &R) {
        self.record_activation_at(serial, recipient, Instant::now());
    }
    fn record_activation_at<R: Resource>(&self, serial: u32, recipient: &R, now: Instant) {
        let reference = ResourceReference::new(recipient);
        // Only exact, ordinary-evidence resources of this Display's
        // tracked clients may enter the existing authorization ledger.
        // A restricted or untracked connection never supplies evidence.
        if !self.active.get() || self.ordinary_evidence_owner(&reference).is_none() {
            return;
        }
        self.activations.borrow_mut()[serial as usize % MAX_ACTIVATIONS] = Activation {
            recipient: reference,
            time: Some(now),
            serial,
        };
    }
    pub fn consume_activation_serial(&self, serial: u32, client: &Client) -> bool {
        self.consume_activation_at(serial, client, Instant::now())
    }
    fn consume_activation_at(&self, serial: u32, client: &Client, now: Instant) -> bool {
        let mut activations = self.activations.borrow_mut();
        let entry = &mut activations[serial as usize % MAX_ACTIVATIONS];
        if !self.active.get()
            || entry.serial != serial
            || !self.clients.ordinary_input_evidence(client)
            || self.ordinary_evidence_owner(&entry.recipient) != Some(client.id())
            || !entry.time.is_some_and(|time| {
                now.checked_duration_since(time)
                    .is_some_and(|age| age <= MAX_POPUP_AGE)
            })
        {
            return false;
        }
        entry.recipient.clear();
        true
    }
    pub fn record_interaction<D: Resource, S: Resource>(
        &self,
        serial: u32,
        device: &D,
        surface: &S,
        touch_id: Option<i32>,
    ) {
        self.record_interaction_at(serial, device, surface, touch_id, Instant::now());
    }
    fn record_interaction_at<D: Resource, S: Resource>(
        &self,
        serial: u32,
        device: &D,
        surface: &S,
        touch_id: Option<i32>,
        now: Instant,
    ) {
        let device = ResourceReference::new(device);
        let surface = ResourceReference::new(surface);
        let owner = self.ordinary_evidence_owner(&device);
        if !self.active.get() || owner.is_none() || self.ordinary_evidence_owner(&surface) != owner
        {
            return;
        }
        self.interactions.borrow_mut()[serial as usize % MAX_INTERACTIONS] = InteractionEntry {
            device,
            surface,
            serial,
            time: Some(now),
            touch_id,
            touch_ended: false,
        };
    }
    pub fn end_touch_interaction<D: Resource>(&self, device: &D, touch_id: i32) {
        for entry in self.interactions.borrow_mut().iter_mut() {
            if entry.device.identifies(device) && entry.touch_id == Some(touch_id) {
                entry.touch_ended = true;
            }
        }
    }
    pub fn clear_interactions<D: Resource>(&self, device: &D) {
        for entry in self.interactions.borrow_mut().iter_mut() {
            if entry.device.identifies(device) {
                entry.device.clear();
                entry.surface.clear();
            }
        }
    }
    pub fn interaction(
        &self,
        serial: u32,
        client: &Client,
        for_popup: bool,
    ) -> Option<Interaction> {
        self.interaction_at(serial, client, for_popup, Instant::now())
    }
    /// A fresh task action must originate in this uninterrupted admitted
    /// session, not simply be a recent serial from before lock or sleep.
    pub fn task_interaction_since(
        &self,
        serial: u32,
        client: &Client,
        since: Instant,
    ) -> Option<Interaction> {
        let result = self.interaction_at(serial, client, true, Instant::now())?;
        let entries = self.interactions.borrow();
        let entry = &entries[serial as usize % MAX_INTERACTIONS];
        entry
            .time
            .is_some_and(|time| time >= since)
            .then_some(result)
    }
    fn interaction_at(
        &self,
        serial: u32,
        client: &Client,
        for_popup: bool,
        now: Instant,
    ) -> Option<Interaction> {
        let entries = self.interactions.borrow();
        let entry = &entries[serial as usize % MAX_INTERACTIONS];
        if !self.active.get()
            || entry.serial != serial
            || !self.clients.ordinary_input_evidence(client)
            || self.ordinary_evidence_owner(&entry.device) != Some(client.id())
            || self.ordinary_evidence_owner(&entry.surface) != Some(client.id())
            || (!for_popup && entry.touch_ended)
        {
            return None;
        }
        if for_popup {
            let time = entry.time?;
            if self
                .last_popup_interaction
                .get()
                .is_some_and(|last| time <= last)
                || !now
                    .checked_duration_since(time)
                    .is_some_and(|age| age <= MAX_POPUP_AGE)
            {
                return None;
            }
        }
        Some(Interaction {
            surface: entry.surface.get()?,
            touch_id: entry.touch_id,
        })
    }
    pub fn mark_popup_interaction_used(&self, serial: u32) {
        let entries = self.interactions.borrow();
        let entry = &entries[serial as usize % MAX_INTERACTIONS];
        if entry.serial == serial {
            self.last_popup_interaction.set(entry.time);
        }
    }
}
impl fmt::Display for SerialTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "min={}, max={}",
            self.min_event.get(),
            self.max_event.get()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::server::Server;
    use std::{os::unix::net::UnixStream, rc::Rc};
    use wayland_server::{
        DataInit, Dispatch, DisplayHandle,
        protocol::{wl_pointer::WlPointer, wl_surface::WlSurface, wl_touch::WlTouch},
    };
    struct State;
    macro_rules! no_requests {
        ($iface:ty) => {
            impl Dispatch<$iface, ()> for State {
                fn request(
                    _: &mut Self,
                    _: &Client,
                    _: &$iface,
                    _: <$iface as Resource>::Request,
                    _: &(),
                    _: &DisplayHandle,
                    _: &mut DataInit<'_, Self>,
                ) {
                }
            }
        };
    }
    no_requests!(WlSurface);
    no_requests!(WlPointer);
    no_requests!(WlTouch);
    fn client(server: &Rc<Server<State>>) -> (Client, UnixStream) {
        let (s, p) = UnixStream::pair().unwrap();
        (server.insert_client(s).unwrap(), p)
    }
    // Server-generated resource IDs, like source wl_resource_create in
    // its model tests; these socket peers never issue fake wire requests.
    fn surface(server: &Rc<Server<State>>, client: &Client) -> WlSurface {
        client
            .create_resource::<WlSurface, _, State>(&server.handle(), 1, ())
            .unwrap()
    }
    fn pointer(server: &Rc<Server<State>>, client: &Client) -> WlPointer {
        client
            .create_resource::<WlPointer, _, State>(&server.handle(), 1, ())
            .unwrap()
    }
    fn touch(server: &Rc<Server<State>>, client: &Client) -> WlTouch {
        client
            .create_resource::<WlTouch, _, State>(&server.handle(), 1, ())
            .unwrap()
    }
    #[test]
    fn original_serial_ring_wraps_through_zero_and_rejects_unissued() {
        let tracker = SerialTracker::new(ClientTracker::new());
        tracker.min_event.set(u32::MAX - 1);
        tracker.max_event.set(u32::MAX - 1);
        assert_eq!(tracker.next_serial(EventType::TouchDown), u32::MAX - 1);
        assert_eq!(tracker.next_serial(EventType::TouchUp), u32::MAX);
        assert_eq!(tracker.next_serial(EventType::PointerEnter), 0);
        assert_eq!(tracker.next_serial(EventType::PointerLeave), 1);
        assert_eq!(tracker.event_type(u32::MAX), Some(EventType::TouchUp));
        assert_eq!(tracker.event_type(0), Some(EventType::PointerEnter));
        assert_eq!(tracker.event_type(2), None);
        assert_eq!(tracker.event_type(u32::MAX - 2), None);
        for _ in 0..1024 {
            tracker.next_serial(EventType::OtherEvent);
        }
        assert_eq!(tracker.event_type(0), None);
        assert_eq!(tracker.event_type(1025), Some(EventType::OtherEvent));
    }
    #[test]
    fn activation_actual_native_resources_with_one_use_boundary_and_ring() {
        let server = Server::new(State).unwrap();
        let (a, _a_peer) = client(&server);
        let (b, _b_peer) = client(&server);
        let device = pointer(&server, &a);
        let other = pointer(&server, &b);
        let tracker = server.serial_tracker();
        let t = Instant::now();
        tracker.record_activation_at(7, &device, t);
        assert!(!tracker.consume_activation_at(7, &b, t));
        assert!(tracker.consume_activation_at(7, &a, t + Duration::from_secs(5)));
        assert!(!tracker.consume_activation_at(7, &a, t + Duration::from_secs(5)));
        tracker.record_activation_at(8, &device, t);
        assert!(!tracker.consume_activation_at(8, &a, t + Duration::from_millis(5001)));
        tracker.record_activation_at(9, &device, t);
        tracker.record_activation_at(9 + 1024, &other, t);
        assert!(!tracker.consume_activation_at(9, &a, t));
        assert!(tracker.consume_activation_at(9 + 1024, &b, t));
        tracker.record_activation_at(10, &device, t);
        server
            .handle()
            .backend_handle()
            .destroy_object::<State>(&device.id())
            .unwrap();
        assert!(!tracker.consume_activation_at(10, &a, t));
    }
    #[test]
    fn interaction_touch_end_popup_order_timeout_clear_and_resource_lifetime() {
        let server = Server::new(State).unwrap();
        let (a, _a_peer) = client(&server);
        let (b, _b_peer) = client(&server);
        let s = surface(&server, &a);
        let device = touch(&server, &a);
        let other = touch(&server, &a);
        let t = Instant::now();
        let tracker = server.serial_tracker();
        tracker.record_interaction_at(1, &device, &s, Some(5), t);
        tracker.record_interaction_at(2, &device, &s, Some(6), t + Duration::from_millis(1));
        tracker.record_interaction_at(3, &other, &s, Some(5), t + Duration::from_millis(2));
        assert!(tracker.interaction_at(1, &b, false, t).is_none());
        assert_eq!(
            tracker.interaction_at(1, &a, false, t),
            Some(Interaction {
                surface: s.id(),
                touch_id: Some(5)
            })
        );
        tracker.end_touch_interaction(&device, 5);
        assert!(
            tracker
                .interaction_at(1, &a, false, t + Duration::from_millis(2))
                .is_none()
        );
        assert!(
            tracker
                .interaction_at(2, &a, false, t + Duration::from_millis(2))
                .is_some()
        );
        assert!(
            tracker
                .interaction_at(3, &a, false, t + Duration::from_millis(2))
                .is_some()
        );
        assert!(
            tracker
                .interaction_at(1, &a, true, t + Duration::from_secs(5))
                .is_some()
        );
        assert!(
            tracker
                .interaction_at(1, &a, true, t + Duration::from_millis(5001))
                .is_none()
        );
        tracker.mark_popup_interaction_used(2);
        assert!(
            tracker
                .interaction_at(1, &a, true, t + Duration::from_millis(2))
                .is_none()
        );
        assert!(
            tracker
                .interaction_at(2, &a, true, t + Duration::from_millis(2))
                .is_none()
        );
        assert!(
            tracker
                .interaction_at(3, &a, true, t + Duration::from_millis(2))
                .is_some()
        );
        tracker.clear_interactions(&device);
        assert!(
            tracker
                .interaction_at(2, &a, false, t + Duration::from_millis(2))
                .is_none()
        );
        tracker.record_interaction_at(3 + 256, &other, &s, Some(7), t);
        assert!(tracker.interaction_at(3, &a, false, t).is_none());
        assert!(tracker.interaction_at(3 + 256, &a, false, t).is_some());
        server
            .handle()
            .backend_handle()
            .destroy_object::<State>(&s.id())
            .unwrap();
        assert!(tracker.interaction_at(3 + 256, &a, false, t).is_none());
    }
    #[test]
    fn different_native_displays_cannot_alias_client_or_resource_ids() {
        let one = Server::new(State).unwrap();
        let two = Server::new(State).unwrap();
        let (a, _a_peer) = client(&one);
        let (b, _b_peer) = client(&two);
        let first = pointer(&one, &a);
        let other = pointer(&two, &b);
        let s = surface(&one, &a);
        let s2 = surface(&two, &b);
        let tracker = one.serial_tracker();
        let t = Instant::now();
        tracker.record_activation_at(1, &first, t);
        assert!(!tracker.consume_activation_at(1, &b, t));
        tracker.record_activation_at(2, &other, t);
        assert!(!tracker.consume_activation_at(2, &a, t));
        tracker.record_interaction_at(3, &first, &s, None, t);
        assert!(tracker.interaction_at(3, &b, false, t).is_none());
        assert!(tracker.interaction_at(3, &a, false, t).is_some());
        tracker.clear_interactions(&other);
        assert!(tracker.interaction_at(3, &a, false, t).is_some());
        tracker.record_interaction_at(4, &first, &s2, None, t);
        assert!(tracker.interaction_at(4, &a, false, t).is_none());
        assert!(!ResourceReference::new(&first).identifies(&other));
        one.shutdown().unwrap();
        assert_eq!(tracker.next_serial(EventType::OtherEvent), 0);
        assert!(!tracker.consume_activation_at(1, &a, t));
        assert!(tracker.interaction_at(3, &a, false, t).is_none());
    }
}
