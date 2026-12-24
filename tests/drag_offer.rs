// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    clipboard::selection::{DataSource, DataSourceDelegate, create_selection_pipe},
    input::drag::{DragOffer, DragOfferState},
};
use std::{cell::RefCell, os::fd::OwnedFd, rc::Rc};
#[derive(Debug, PartialEq)]
enum Event {
    Target(Option<Vec<u8>>),
    Action(u32),
    Receive(Vec<u8>),
    Destination,
    DropPerformed,
    Finished,
    Cancel,
    Invalidated,
}
#[derive(Default)]
struct Delegate {
    events: RefCell<Vec<Event>>,
}
impl DataSourceDelegate for Delegate {
    fn send(&self, mime: &[u8], _fd: OwnedFd) {
        self.events.borrow_mut().push(Event::Receive(mime.to_vec()));
    }
    fn target(&self, mime: Option<&[u8]>) {
        self.events
            .borrow_mut()
            .push(Event::Target(mime.map(|m| m.to_vec())));
    }
    fn action(&self, action: u32) {
        self.events.borrow_mut().push(Event::Action(action));
    }
    fn drop_performed(&self) {
        self.events.borrow_mut().push(Event::DropPerformed);
    }
    fn finished(&self) {
        self.events.borrow_mut().push(Event::Finished);
    }
    fn cancelled(&self) {
        self.events.borrow_mut().push(Event::Cancel);
    }
}
fn source() -> (Rc<DataSource>, Rc<Delegate>) {
    let delegate = Rc::new(Delegate::default());
    let source = DataSource::new(delegate.clone());
    source.offer("text/plain");
    source.offer("Text/HTML");
    (source, delegate)
}
fn make_offer(s: &Rc<DataSource>, legacy: bool, actions: u32) -> Rc<DragOffer> {
    let offer = DragOffer::new(Some(s.clone()), 7, legacy);
    offer.accept(Some(b"text/plain"));
    if !legacy {
        offer.set_actions(actions, 0);
    }
    offer
}
#[test]
fn source_action_selection_modifier_over_preferred_then_lowest_available() {
    let (s, _) = source();
    let offer = DragOffer::new(Some(s.clone()), 7, false);
    let changes = Rc::new(RefCell::new(Vec::new()));
    let list = changes.clone();
    let _actions = offer
        .action_changed
        .connect(move |a| list.borrow_mut().push(a));
    assert_eq!(offer.action(), 0);
    offer.set_actions(7, 2);
    assert_eq!(offer.action(), 2);
    offer.set_modifier_action(4);
    assert_eq!(offer.action(), 4);
    offer.set_actions(3, 2);
    assert_eq!(offer.action(), 2);
    offer.set_actions(3, 0);
    assert_eq!(offer.action(), 1);
    assert_eq!(*changes.borrow(), [2, 4, 2, 1]);
    assert!(!offer.can_drop());
    offer.accept(Some(b"text/html"));
    assert!(!offer.can_drop());
    offer.accept(Some(b"Text/HTML"));
    assert!(offer.can_drop());
    offer.accept(None);
    assert!(!offer.can_drop());
    s.invalidate();
    offer.accept(Some(b"text/plain"));
    assert!(!offer.can_drop());
}
#[test]
fn destination_synchronous_finish_precedes_source_completion() {
    let (s, d) = source();
    let offer = make_offer(&s, false, 1);
    let events = d.clone();
    let _invalidated = s
        .invalidated
        .connect(move |_| events.events.borrow_mut().push(Event::Invalidated));
    assert!(!offer.finish());
    assert!(offer.perform_drop(|| {
        d.events.borrow_mut().push(Event::Destination);
        assert!(offer.finish());
        assert_eq!(offer.state(), DragOfferState::Finished);
        assert!(s.alive());
    }));
    assert_eq!(
        *d.events.borrow(),
        [
            Event::Destination,
            Event::DropPerformed,
            Event::Finished,
            Event::Invalidated
        ]
    );
    assert!(!s.alive());
    assert!(!offer.finish());
    assert!(!offer.perform_drop(|| panic!("already done")));
    drop(offer);
    assert_eq!(d.events.borrow().len(), 4);
}
#[test]
fn dropped_ask_action_may_be_resolved_and_mime_changed_before_finish() {
    let (s, d) = source();
    let offer = make_offer(&s, false, 4);
    assert!(offer.can_drop());
    assert!(offer.perform_drop(|| {}));
    assert!(!offer.finish());
    offer.set_modifier_action(2);
    assert_eq!(offer.action(), 4);
    offer.set_actions(3, 2);
    assert_eq!(offer.action(), 2);
    offer.set_actions(1, 1); // only ASK may change after drop
    assert_eq!(offer.action(), 2);
    offer.accept(Some(b"not offered"));
    assert!(!offer.finish());
    offer.accept(Some(b"Text/HTML"));
    assert!(offer.finish());
    assert_eq!(
        *d.events.borrow(),
        [
            Event::DropPerformed,
            Event::Action(2),
            Event::Target(None),
            Event::Target(Some(b"Text/HTML".to_vec())),
            Event::Finished
        ]
    );
}
#[test]
fn hover_cancellation_keeps_source_and_dropped_invalidation_cancels_once() {
    let (s, d) = source();
    let hover = make_offer(&s, false, 1);
    hover.invalidate();
    assert!(s.alive());
    assert_eq!(hover.state(), DragOfferState::Cancelled);
    assert!(!hover.can_drop());
    assert!(!hover.perform_drop(|| panic!("ineligible")));
    let target = make_offer(&s, false, 1);
    assert!(target.perform_drop(|| {
        target.invalidate();
    }));
    assert_eq!(target.state(), DragOfferState::Cancelled);
    assert_eq!(*d.events.borrow(), [Event::Cancel]);
    target.invalidate();
    drop(target);
    assert_eq!(*d.events.borrow(), [Event::Cancel]);
}
#[test]
fn legacy_destroy_after_drop_finishes_modern_destroy_cancels() {
    for legacy in [false, true] {
        let (s, d) = source();
        let offer = make_offer(&s, legacy, 1);
        assert_eq!(offer.action(), 1);
        assert!(offer.perform_drop(|| {}));
        drop(offer);
        let expected = if legacy {
            Event::Finished
        } else {
            Event::Cancel
        };
        assert_eq!(*d.events.borrow(), [Event::DropPerformed, expected]);
        assert!(!s.alive());
    }
}
#[test]
fn source_less_offer_can_drop_and_receive_uses_exact_snapshot() {
    let no_source = DragOffer::new(None, 0, false);
    assert!(no_source.can_drop());
    assert!(no_source.perform_drop(|| {}));
    assert!(!no_source.finish());
    let (s, d) = source();
    let offer = make_offer(&s, false, 1);
    s.offer("text/late");
    for mime in ["Text/HTML", "text/plain", "text/html", "text/late"] {
        let (r, w) = create_selection_pipe().unwrap();
        offer.receive(mime, w);
        assert_eq!(rustix::io::read(r, &mut [0u8][..]).unwrap(), 0);
    }
    assert_eq!(
        *d.events.borrow(),
        [
            Event::Receive(b"Text/HTML".to_vec()),
            Event::Receive(b"text/plain".to_vec())
        ]
    );
    assert!(offer.perform_drop(|| {}));
    let (r, w) = create_selection_pipe().unwrap();
    offer.receive("text/plain", w);
    assert_eq!(rustix::io::read(r, &mut [0u8][..]).unwrap(), 0);
    assert!(offer.finish());
    let (r, w) = create_selection_pipe().unwrap();
    offer.receive("Text/HTML", w);
    assert_eq!(rustix::io::read(r, &mut [0u8][..]).unwrap(), 0);
    assert_eq!(
        d.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, Event::Receive(_)))
            .count(),
        3
    );
}
