// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// The pause follows remoting/host/remote_input_filter.cc at Chromium revision
// 8abbac30b9cf2fe976422c58c000c94685648b65.
//! Controller lifetime/admission/settle model from computer_control/controller.cpp.
//! This deliberately consumes only explicit synthetic observations and emits
//! inert records. No native ControlClient, seat, input, clipboard, window,
//! capture, consent D-Bus wiring or Wayland interface is provided. An admitted
//! *fixture* is not a permission to operate any actual client or desktop.

use super::permission_consent::ConsentResult;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    num::NonZeroU64,
    rc::{Rc, Weak},
    time::Duration,
};

pub const PAUSE_AFTER_INPUT: Duration = Duration::from_millis(2000);
pub const SETTLE_QUIET: Duration = Duration::from_millis(150);
pub const MAX_SETTLE_TIMEOUT: Duration = Duration::from_millis(10000);
pub const SETTLE_INTERVAL: Duration = Duration::from_millis(16);

// Numeric reasons are those of the original private protocol. This module does
// not expose that protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum RevokeReason {
    Denied = 0,
    Stopped = 1,
    Locked = 2,
    Busy = 3,
    Unavailable = 4,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Rejection {
    NotGranted = 0,
    Paused = 1,
    Protected = 2,
    Untypable = 3,
    NoWindow = 4,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionObservation {
    Clear,
    Blocked,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetObservation {
    Clear,
    Protected,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SharedHoldObservation {
    None,
    UserHeld,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FixtureId(u64);
/// Opaque fixture identity, never a wl_client pointer, process or input device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixtureOwner(pub NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Record {
    ConsentRequested(FixtureId),
    ConsentWithdrawn(FixtureId),
    FixtureGranted(FixtureId),
    FixtureRevoked(FixtureId, RevokeReason),
    FixtureRejected(FixtureId, Rejection),
    FixtureActiveChanged(bool),
    /// The source's call to releaseAll; there are no key/button values or seat
    /// calls in this model.
    ClearFixtureHeldState(FixtureId),
    FixtureAdmitted(FixtureId),
    SettleDone(FixtureId, u64, bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Pending,
    Granted,
    Revoked,
}
struct Entry {
    state: State,
    owner: FixtureOwner,
    serial: u64,
    outstanding_question: bool,
}
struct Settle {
    control: FixtureId,
    id: u64,
    deadline: Duration,
    read_since: Duration,
}
#[derive(Default)]
struct Inner {
    controls: BTreeMap<FixtureId, Entry>,
    current: Option<FixtureId>,
    next_id: u64,
    serial: u64,
    last_real_input: Option<Duration>,
    last_drawn: Option<Duration>,
    settles: Vec<Settle>,
}
type Records = Rc<RefCell<Vec<Record>>>;

impl Inner {
    fn active(&self) -> bool {
        self.current
            .and_then(|id| self.controls.get(&id))
            .is_some_and(|c| c.state == State::Granted)
    }

    fn end(&mut self, id: FixtureId, reason: Option<RevokeReason>, records: &mut Vec<Record>) {
        let Some(c) = self.controls.get_mut(&id) else {
            return;
        };
        if c.state == State::Revoked {
            return;
        }
        let was_active = c.state == State::Granted;
        let withdraw = std::mem::take(&mut c.outstanding_question);
        c.state = State::Revoked;
        if self.current == Some(id) {
            self.current = None;
        }
        records.push(Record::ClearFixtureHeldState(id));
        if withdraw {
            records.push(Record::ConsentWithdrawn(id));
        }
        if let Some(reason) = reason {
            records.push(Record::FixtureRevoked(id, reason));
        }
        if was_active {
            records.push(Record::FixtureActiveChanged(false));
        }
    }

    fn refuse_for_session(session: SessionObservation) -> Option<RevokeReason> {
        match session {
            SessionObservation::Clear => None,
            SessionObservation::Blocked => Some(RevokeReason::Locked),
            SessionObservation::Unknown => Some(RevokeReason::Unavailable),
        }
    }
}

/// Controller test model. Its only effects are records owned by the model and
/// its handles. Dropping it leaves surviving controls inert, as in the source.
#[derive(Default)]
pub struct ControllerModel {
    inner: Rc<RefCell<Inner>>,
    records: Records,
}

/// Generation and controller-identity checked answer token. Stale/foreign
/// answers are ignored, including after a handle or its Controller is gone.
#[derive(Clone)]
pub struct ConsentTicket {
    inner: Weak<RefCell<Inner>>,
    id: FixtureId,
    serial: u64,
}

#[must_use = "dropping the fixture withdraws its question and ends its lifetime"]
pub struct ControlModel {
    inner: Weak<RefCell<Inner>>,
    records: Records,
    id: FixtureId,
}

impl ControllerModel {
    pub fn request(
        &self,
        owner: FixtureOwner,
        session: SessionObservation,
        consent_available: bool,
    ) -> (ControlModel, Option<ConsentTicket>) {
        let mut inner = self.inner.borrow_mut();
        inner.next_id = inner.next_id.checked_add(1).expect("fixture id exhausted");
        let id = FixtureId(inner.next_id);
        let mut records = self.records.borrow_mut();
        let refused = if inner.current.is_some() {
            Some(RevokeReason::Busy)
        } else if let Some(reason) = Inner::refuse_for_session(session) {
            Some(reason)
        } else if !consent_available {
            Some(RevokeReason::Unavailable)
        } else {
            None
        };
        let mut ticket = None;
        let entry = if let Some(reason) = refused {
            records.push(Record::FixtureRevoked(id, reason));
            Entry {
                state: State::Revoked,
                owner,
                serial: 0,
                outstanding_question: false,
            }
        } else {
            inner.current = Some(id);
            inner.serial = inner
                .serial
                .checked_add(1)
                .expect("fixture serial exhausted");
            ticket = Some(ConsentTicket {
                inner: Rc::downgrade(&self.inner),
                id,
                serial: inner.serial,
            });
            records.push(Record::ConsentRequested(id));
            Entry {
                state: State::Pending,
                owner,
                serial: inner.serial,
                outstanding_question: true,
            }
        };
        inner.controls.insert(id, entry);
        (
            ControlModel {
                inner: Rc::downgrade(&self.inner),
                records: self.records.clone(),
                id,
            },
            ticket,
        )
    }

    pub fn answer(
        &self,
        ticket: &ConsentTicket,
        result: ConsentResult,
        session: SessionObservation,
    ) {
        if !ticket.inner.ptr_eq(&Rc::downgrade(&self.inner)) {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        if inner.current != Some(ticket.id) {
            return;
        }
        let Some(c) = inner.controls.get_mut(&ticket.id) else {
            return;
        };
        if c.state != State::Pending || c.serial != ticket.serial {
            return;
        }
        c.outstanding_question = false;
        let mut records = self.records.borrow_mut();
        // The native owner must deliver sessionBlocked before an answer. This
        // disconnected model additionally refuses a missing/stale lock report.
        let reason = Inner::refuse_for_session(session).or(match result {
            ConsentResult::Allowed => None,
            ConsentResult::Denied => Some(RevokeReason::Denied),
            ConsentResult::Unavailable => Some(RevokeReason::Unavailable),
        });
        if let Some(reason) = reason {
            inner.end(ticket.id, Some(reason), &mut records);
            return;
        }
        c.state = State::Granted;
        records.push(Record::FixtureGranted(ticket.id));
        records.push(Record::FixtureActiveChanged(true));
    }

    pub fn is_active(&self) -> bool {
        self.inner.borrow().active()
    }

    /// Test predicate for source owner-identity comparison, not a capture API.
    pub fn matches_active_fixture_owner(
        &self,
        owner: Option<FixtureOwner>,
        session: SessionObservation,
    ) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(id) = inner.current else {
            return false;
        };
        if let Some(reason) = Inner::refuse_for_session(session) {
            inner.end(id, Some(reason), &mut self.records.borrow_mut());
            return false;
        }
        inner.active()
            && inner
                .controls
                .get(&id)
                .is_some_and(|c| owner == Some(c.owner))
    }

    fn end_current(&self, reason: RevokeReason) {
        let mut inner = self.inner.borrow_mut();
        if let Some(id) = inner.current {
            inner.end(id, Some(reason), &mut self.records.borrow_mut());
        }
    }

    pub fn stop(&self) {
        self.end_current(RevokeReason::Stopped);
    }

    pub fn session_blocked(&self) {
        self.end_current(RevokeReason::Locked);
    }

    pub fn fixture_real_input(&self, now: Duration) {
        let mut inner = self.inner.borrow_mut();
        inner.last_real_input = Some(now);
        if inner.active()
            && let Some(id) = inner.current
        {
            self.records
                .borrow_mut()
                .push(Record::ClearFixtureHeldState(id));
        }
    }

    pub fn drawn(&self, now: Duration) {
        self.inner.borrow_mut().last_drawn = Some(now);
    }

    pub fn settle_timer_needed(&self) -> bool {
        !self.inner.borrow().settles.is_empty()
    }

    pub fn check_settles(&self, now: Duration, input_read: bool) {
        let mut inner = self.inner.borrow_mut();
        let last_drawn = inner.last_drawn;
        let mut records = self.records.borrow_mut();
        inner.settles.retain_mut(|s| {
            if !input_read {
                s.read_since = now;
            }
            let quiet_since = last_drawn.map_or(s.read_since, |t| t.max(s.read_since));
            let settled = now.saturating_sub(quiet_since) >= SETTLE_QUIET;
            if settled || now >= s.deadline {
                records.push(Record::SettleDone(s.control, s.id, settled));
                false
            } else {
                true
            }
        });
    }

    pub fn take_records(&self) -> Vec<Record> {
        self.records.take()
    }
}

impl Drop for ControllerModel {
    fn drop(&mut self) {
        // Original Controller destructor withdraws pending questions; it does
        // not release the disappearing seat or emit activeChanged(false).
        let mut inner = self.inner.borrow_mut();
        for (id, c) in &mut inner.controls {
            if std::mem::take(&mut c.outstanding_question) {
                self.records
                    .borrow_mut()
                    .push(Record::ConsentWithdrawn(*id));
            }
            c.state = State::Revoked;
        }
        inner.current = None;
        inner.settles.clear();
    }
}

impl ControlModel {
    pub fn id(&self) -> FixtureId {
        self.id
    }

    /// Produces only a fixture admission/rejection record. The source checks
    /// lock/grant first, user activity/shared holds second, protected target
    /// last. Unverified guarded targets or shared holds fail closed here.
    pub fn evaluate_fixture_admission(
        &self,
        now: Duration,
        session: SessionObservation,
        shared_hold: SharedHoldObservation,
        protected_target: impl FnOnce() -> TargetObservation,
    ) {
        let Some(strong) = self.inner.upgrade() else {
            self.records
                .borrow_mut()
                .push(Record::FixtureRejected(self.id, Rejection::NotGranted));
            return;
        };
        // Ask the protected guard only after the first two checks. Do not hold
        // a RefCell borrow across even a synthetic callback: if it changes
        // the fixture's lifetime, the second check must refuse the stale state.
        let preliminary = || {
            let mut inner = strong.borrow_mut();
            let granted = inner
                .controls
                .get(&self.id)
                .is_some_and(|c| c.state == State::Granted);
            if granted && let Some(reason) = Inner::refuse_for_session(session) {
                inner.end(self.id, Some(reason), &mut self.records.borrow_mut());
            }
            if !inner
                .controls
                .get(&self.id)
                .is_some_and(|c| c.state == State::Granted)
            {
                Some(Rejection::NotGranted)
            } else if inner
                .last_real_input
                .is_some_and(|t| now.saturating_sub(t) < PAUSE_AFTER_INPUT)
                || shared_hold != SharedHoldObservation::None
            {
                Some(Rejection::Paused)
            } else {
                None
            }
        };
        let rejection = preliminary().or_else(|| {
            let protected = protected_target() != TargetObservation::Clear;
            preliminary().or(protected.then_some(Rejection::Protected))
        });
        self.records
            .borrow_mut()
            .push(rejection.map_or(Record::FixtureAdmitted(self.id), |r| {
                Record::FixtureRejected(self.id, r)
            }));
    }

    /// Source settle is independent of admission, but here it receives no
    /// actual focus/client/screen state; only fixture timestamps and records.
    pub fn settle(&self, now: Duration, timeout: Duration, fixture_settle_id: u64) {
        let Some(strong) = self.inner.upgrade() else {
            self.records
                .borrow_mut()
                .push(Record::SettleDone(self.id, fixture_settle_id, false));
            return;
        };
        strong.borrow_mut().settles.push(Settle {
            control: self.id,
            id: fixture_settle_id,
            deadline: now.saturating_add(timeout.min(MAX_SETTLE_TIMEOUT)),
            read_since: now,
        });
    }

    pub fn take_records(&self) -> Vec<Record> {
        self.records.take()
    }
}

impl Drop for ControlModel {
    fn drop(&mut self) {
        let Some(strong) = self.inner.upgrade() else {
            return;
        };
        let mut inner = strong.borrow_mut();
        inner.end(self.id, None, &mut self.records.borrow_mut());
        inner.settles.retain(|s| s.control != self.id);
        inner.controls.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionObservation::{Blocked, Clear, Unknown};

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }
    fn owner(value: u64) -> FixtureOwner {
        FixtureOwner(NonZeroU64::new(value).unwrap())
    }
    fn grant(controller: &ControllerModel) -> ControlModel {
        let (c, ticket) = controller.request(owner(1), Clear, true);
        controller.answer(&ticket.unwrap(), ConsentResult::Allowed, Clear);
        assert_eq!(
            controller.take_records(),
            vec![
                Record::ConsentRequested(c.id()),
                Record::FixtureGranted(c.id()),
                Record::FixtureActiveChanged(true)
            ]
        );
        c
    }

    #[test]
    fn nothing_admitted_before_explicit_consent_and_guard_asked_last() {
        let model = ControllerModel::default();
        let (c, ticket) = model.request(owner(1), Clear, true);
        assert!(!model.is_active());
        c.evaluate_fixture_admission(ms(10), Clear, SharedHoldObservation::None, || {
            panic!("not granted")
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::ConsentRequested(c.id()),
                Record::FixtureRejected(c.id(), Rejection::NotGranted)
            ]
        );
        model.answer(&ticket.unwrap(), ConsentResult::Allowed, Clear);
        assert!(model.is_active());
        c.evaluate_fixture_admission(ms(10), Clear, SharedHoldObservation::None, || {
            TargetObservation::Protected
        });
        c.evaluate_fixture_admission(ms(10), Clear, SharedHoldObservation::None, || {
            TargetObservation::Unknown
        });
        c.evaluate_fixture_admission(ms(10), Clear, SharedHoldObservation::None, || {
            TargetObservation::Clear
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::FixtureGranted(c.id()),
                Record::FixtureActiveChanged(true),
                Record::FixtureRejected(c.id(), Rejection::Protected),
                Record::FixtureRejected(c.id(), Rejection::Protected),
                Record::FixtureAdmitted(c.id())
            ]
        );
    }

    #[test]
    fn denied_unavailable_busy_and_stale_answers_do_not_grant() {
        let model = ControllerModel::default();
        let (first, ticket) = model.request(owner(1), Clear, true);
        let ticket = ticket.unwrap();
        let (second, none) = model.request(owner(2), Blocked, true);
        assert!(none.is_none());
        assert_eq!(
            model.take_records(),
            vec![
                Record::ConsentRequested(first.id()),
                Record::FixtureRevoked(second.id(), RevokeReason::Busy)
            ]
        );
        model.answer(&ticket, ConsentResult::Denied, Clear);
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(first.id()),
                Record::FixtureRevoked(first.id(), RevokeReason::Denied)
            ]
        );
        assert!(!model.is_active());
        let (third, new_ticket) = model.request(owner(3), Clear, true);
        model.answer(&ticket, ConsentResult::Allowed, Clear);
        assert!(!model.is_active());
        model.answer(&new_ticket.unwrap(), ConsentResult::Unavailable, Clear);
        assert_eq!(
            model.take_records(),
            vec![
                Record::ConsentRequested(third.id()),
                Record::ClearFixtureHeldState(third.id()),
                Record::FixtureRevoked(third.id(), RevokeReason::Unavailable)
            ]
        );
    }

    #[test]
    fn pending_drop_block_and_foreign_ticket_are_fail_closed() {
        let model = ControllerModel::default();
        let foreign = ControllerModel::default();
        let (first, ticket) = model.request(owner(1), Clear, true);
        let ticket = ticket.unwrap();
        let (external, ext) = foreign.request(owner(1), Clear, true);
        model.answer(&ext.unwrap(), ConsentResult::Allowed, Clear);
        assert!(!model.is_active());
        let first_id = first.id();
        drop(first);
        model.answer(&ticket, ConsentResult::Allowed, Clear);
        assert_eq!(
            model.take_records(),
            vec![
                Record::ConsentRequested(first_id),
                Record::ClearFixtureHeldState(first_id),
                Record::ConsentWithdrawn(first_id)
            ]
        );
        let (asking, t) = model.request(owner(1), Clear, true);
        model.session_blocked();
        model.answer(&t.unwrap(), ConsentResult::Allowed, Clear);
        assert_eq!(
            model.take_records(),
            vec![
                Record::ConsentRequested(asking.id()),
                Record::ClearFixtureHeldState(asking.id()),
                Record::ConsentWithdrawn(asking.id()),
                Record::FixtureRevoked(asking.id(), RevokeReason::Locked)
            ]
        );
        assert!(!model.is_active());
        drop(external);
    }

    #[test]
    fn blocked_or_unknown_session_refused_at_request_answer_and_admission() {
        let model = ControllerModel::default();
        let (blocked, none) = model.request(owner(1), Blocked, true);
        assert!(none.is_none());
        let (unknown, none) = model.request(owner(1), Unknown, true);
        assert!(none.is_none());
        let (unavailable, none) = model.request(owner(1), Clear, false);
        assert!(none.is_none());
        let (pending, ticket) = model.request(owner(1), Clear, true);
        model.answer(&ticket.unwrap(), ConsentResult::Allowed, Blocked);
        assert!(!model.is_active());
        assert_eq!(
            model.take_records(),
            vec![
                Record::FixtureRevoked(blocked.id(), RevokeReason::Locked),
                Record::FixtureRevoked(unknown.id(), RevokeReason::Unavailable),
                Record::FixtureRevoked(unavailable.id(), RevokeReason::Unavailable),
                Record::ConsentRequested(pending.id()),
                Record::ClearFixtureHeldState(pending.id()),
                Record::FixtureRevoked(pending.id(), RevokeReason::Locked)
            ]
        );
        let c = grant(&model);
        c.evaluate_fixture_admission(ms(10), Blocked, SharedHoldObservation::None, || {
            panic!("blocked")
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(c.id()),
                Record::FixtureRevoked(c.id(), RevokeReason::Locked),
                Record::FixtureActiveChanged(false),
                Record::FixtureRejected(c.id(), Rejection::NotGranted)
            ]
        );
        assert!(!model.is_active());
    }

    #[test]
    fn real_input_clears_fixture_state_before_pause_and_holds_extend_pause() {
        let model = ControllerModel::default();
        let c = grant(&model);
        model.fixture_real_input(ms(100));
        c.evaluate_fixture_admission(ms(2099), Clear, SharedHoldObservation::None, || {
            panic!("paused")
        });
        c.evaluate_fixture_admission(ms(2100), Clear, SharedHoldObservation::None, || {
            TargetObservation::Clear
        });
        c.evaluate_fixture_admission(ms(5000), Clear, SharedHoldObservation::UserHeld, || {
            panic!("user holds")
        });
        c.evaluate_fixture_admission(ms(5000), Clear, SharedHoldObservation::Unknown, || {
            panic!("unknown holds")
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(c.id()),
                Record::FixtureRejected(c.id(), Rejection::Paused),
                Record::FixtureAdmitted(c.id()),
                Record::FixtureRejected(c.id(), Rejection::Paused),
                Record::FixtureRejected(c.id(), Rejection::Paused)
            ]
        );
        model.stop();
        c.evaluate_fixture_admission(ms(6000), Clear, SharedHoldObservation::None, || {
            panic!("stopped")
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(c.id()),
                Record::FixtureRevoked(c.id(), RevokeReason::Stopped),
                Record::FixtureActiveChanged(false),
                Record::FixtureRejected(c.id(), Rejection::NotGranted)
            ]
        );
    }

    #[test]
    fn fixture_owner_identity_and_orphan_handle_lifetime() {
        let model = ControllerModel::default();
        let c = grant(&model);
        assert!(model.matches_active_fixture_owner(Some(owner(1)), Clear));
        assert!(!model.matches_active_fixture_owner(Some(owner(2)), Clear));
        assert!(!model.matches_active_fixture_owner(None, Clear));
        let id = c.id();
        drop(c);
        assert!(!model.matches_active_fixture_owner(Some(owner(1)), Clear));
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(id),
                Record::FixtureActiveChanged(false)
            ]
        );
        let (pending, _ticket) = model.request(owner(1), Clear, true);
        model.take_records();
        drop(model);
        pending.evaluate_fixture_admission(ms(0), Clear, SharedHoldObservation::None, || {
            panic!("orphan")
        });
        pending.settle(ms(0), ms(1000), 1);
        assert_eq!(
            pending.take_records(),
            vec![
                Record::ConsentWithdrawn(pending.id()),
                Record::FixtureRejected(pending.id(), Rejection::NotGranted),
                Record::SettleDone(pending.id(), 1, false)
            ]
        );
    }

    #[test]
    fn reentrant_fixture_guard_may_revoke_but_never_admits_stale_state() {
        let model = ControllerModel::default();
        let c = grant(&model);
        c.evaluate_fixture_admission(ms(0), Clear, SharedHoldObservation::None, || {
            model.session_blocked();
            TargetObservation::Clear
        });
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(c.id()),
                Record::FixtureRevoked(c.id(), RevokeReason::Locked),
                Record::FixtureActiveChanged(false),
                Record::FixtureRejected(c.id(), Rejection::NotGranted)
            ]
        );
    }

    #[test]
    fn settle_waits_for_quiet_since_draw_and_input_read_then_finishes_once() {
        let model = ControllerModel::default();
        let c = grant(&model);
        c.settle(ms(0), ms(1000), 1);
        assert!(model.settle_timer_needed());
        model.drawn(ms(100));
        model.check_settles(ms(100), true);
        model.check_settles(ms(200), false);
        model.check_settles(ms(300), true);
        assert!(model.take_records().is_empty());
        model.check_settles(ms(349), true);
        assert!(model.take_records().is_empty());
        model.check_settles(ms(350), true);
        model.check_settles(ms(400), true);
        assert_eq!(
            model.take_records(),
            vec![Record::SettleDone(c.id(), 1, true)]
        );
        assert!(!model.settle_timer_needed());
    }

    #[test]
    fn settle_times_out_caps_timeout_and_drops_with_handle() {
        let model = ControllerModel::default();
        let c = grant(&model);
        c.settle(ms(0), ms(500), 1);
        c.settle(ms(0), ms(50000), 2);
        for now in (100..500).step_by(100) {
            model.drawn(ms(now));
            model.check_settles(ms(now), true);
        }
        assert!(model.take_records().is_empty());
        model.drawn(ms(500));
        model.check_settles(ms(500), true);
        assert_eq!(
            model.take_records(),
            vec![Record::SettleDone(c.id(), 1, false)]
        );
        model.drawn(ms(9999));
        model.check_settles(ms(9999), false);
        assert!(model.take_records().is_empty());
        model.check_settles(ms(10000), false);
        assert_eq!(
            model.take_records(),
            vec![Record::SettleDone(c.id(), 2, false)]
        );
        c.settle(ms(10000), ms(1000), 3);
        let id = c.id();
        drop(c);
        assert!(!model.settle_timer_needed());
        model.check_settles(ms(11000), true);
        assert_eq!(
            model.take_records(),
            vec![
                Record::ClearFixtureHeldState(id),
                Record::FixtureActiveChanged(false)
            ]
        );
    }
}
