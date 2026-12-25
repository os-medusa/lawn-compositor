// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmOutput::armWakeup and timer/event ownership on the existing
//! native Toolkit loop. Non-postponable wakeup deadlines, one-shot timeout,
//! and externally visible frame signals after releasing the runtime borrow.
use super::{
    drm_output_frames::{
        DrmOutputFrames, OutputDrawHost, OutputFrameEvent, PreparedDriverConfiguration,
    },
    scene_output_host::CompositedTarget,
};
use crate::render::{
    color_transform::ColorTransform,
    cursor_sink::{CursorImage, CursorSink},
    output_scheduler::{MILLISECOND, Reason, Time},
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::PointF, signal::Signal};
use std::{
    cell::{Cell, RefCell, RefMut},
    collections::VecDeque,
    io,
    rc::{Rc, Weak},
    time::Duration,
};

enum CursorChange {
    Hide,
    Move(PointF),
}
enum SecureChange {
    Policy(bool),
    Withdraw,
}
struct Inner {
    driver: RefCell<DrmOutputFrames>,
    host: RefCell<Box<dyn OutputDrawHost>>,
    event_loop: Rc<EventLoop>,
    wakeup: Cell<Option<(u64, Time)>>,
    timeout: Cell<Option<(u64, Time)>>,
    wakeup_due: Cell<bool>,
    timeout_due: Cell<bool>,
    disable_requested: Cell<bool>,
    compositor_change_pending: Cell<bool>,
    configuration_release_pending: Cell<bool>,
    pending_requests: RefCell<Vec<(Reason, bool)>>,
    secure_changes: RefCell<VecDeque<SecureChange>>,
    color_changes: RefCell<VecDeque<ColorTransform>>,
    cursor_changes: RefCell<VecDeque<CursorChange>>,
    events: Signal<OutputFrameEvent>,
    event_queue: RefCell<VecDeque<OutputFrameEvent>>,
    emitting: Cell<bool>,
    last_error: RefCell<Option<io::Error>>,
}
impl Inner {
    fn stop(&self, timer: &Cell<Option<(u64, Time)>>) {
        if let Some((id, _)) = timer.take() {
            self.event_loop.stop_timer(id);
        }
    }
    fn arm_wakeup(self: &Rc<Self>, deadline: Option<Time>, now: Time) {
        let Some(deadline) = deadline else {
            self.stop(&self.wakeup);
            return;
        };
        // Original damage cannot postpone a timer already armed.
        if self
            .wakeup
            .get()
            .is_some_and(|(_, armed)| deadline >= armed)
        {
            return;
        }
        self.stop(&self.wakeup);
        let remaining = (deadline - now).max(0) / MILLISECOND;
        let weak = Rc::downgrade(self);
        match self.event_loop.start_timer(
            Duration::from_millis(remaining as u64),
            false,
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.wakeup.take();
                    inner.wakeup_due.set(true);
                    inner.service();
                }
            },
        ) {
            Ok(id) => self.wakeup.set(Some((id, deadline))),
            Err(error) => *self.last_error.borrow_mut() = Some(error),
        }
    }
    fn arm_timeout(self: &Rc<Self>, deadline: Option<Time>, now: Time) {
        let Some(deadline) = deadline else {
            self.stop(&self.timeout);
            return;
        };
        if self
            .timeout
            .get()
            .is_some_and(|(_, armed)| deadline == armed)
        {
            return;
        }
        self.stop(&self.timeout);
        let remaining = (deadline - now).max(0);
        let weak = Rc::downgrade(self);
        match self.event_loop.start_timer(
            Duration::from_nanos(remaining as u64),
            false,
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.timeout.take();
                    inner.timeout_due.set(true);
                    inner.service();
                }
            },
        ) {
            Ok(id) => self.timeout.set(Some((id, deadline))),
            Err(error) => *self.last_error.borrow_mut() = Some(error),
        }
    }
    fn drain_secure_changes(&self, driver: &mut DrmOutputFrames) {
        let changes = std::mem::take(&mut *self.secure_changes.borrow_mut());
        for change in changes {
            match change {
                SecureChange::Policy(secure) => driver.set_secure_scanout(secure),
                SecureChange::Withdraw => driver.withdraw_secure_presentation(),
            }
        }
    }
    fn service(self: &Rc<Self>) {
        // A scene, presentation or host callback may reenter the loop.
        // Queue requests/records, then drain after the outer draw/commit
        // finishes rather than trying to mutably borrow the output twice.
        let Ok(mut driver) = self.driver.try_borrow_mut() else {
            return;
        };
        loop {
            if self.configuration_release_pending.replace(false) {
                driver.finish_configuration();
            }
            if self.disable_requested.replace(false) {
                driver.disable();
            }
            self.drain_secure_changes(&mut driver);
            driver.dispatch_events();
            self.drain_secure_changes(&mut driver);
            let colors = std::mem::take(&mut *self.color_changes.borrow_mut());
            for color in colors {
                driver.set_color_transform(color);
            }
            if self.timeout_due.replace(false) {
                driver.on_flip_timeout();
            }
            let cursors = std::mem::take(&mut *self.cursor_changes.borrow_mut());
            for change in cursors {
                match change {
                    CursorChange::Hide => driver.hide_cursor(),
                    CursorChange::Move(position) => driver.move_cursor(position),
                }
            }
            if self.compositor_change_pending.replace(false) {
                driver.note_compositor_change();
            }
            let requests = std::mem::take(&mut *self.pending_requests.borrow_mut());
            for (reason, full) in requests {
                driver.schedule_frame(reason, full);
            }
            if self.wakeup_due.replace(false) {
                if let Ok(mut host) = self.host.try_borrow_mut() {
                    driver.wakeup(host.as_mut());
                } else {
                    // The caller holding the host will service again on release.
                    self.wakeup_due.set(true);
                    break;
                }
            }
            // A secure phase may change in a render callback. Withdraw
            // accepted/pending/queued frame security before processing flips
            // and before emitting any presentation event to the session.
            self.drain_secure_changes(&mut driver);
            driver.dispatch_events();
            if !self.disable_requested.get()
                && !self.timeout_due.get()
                && !self.wakeup_due.get()
                && !self.compositor_change_pending.get()
                && !self.configuration_release_pending.get()
                && self.pending_requests.borrow().is_empty()
                && self.secure_changes.borrow().is_empty()
                && self.color_changes.borrow().is_empty()
                && self.cursor_changes.borrow().is_empty()
            {
                break;
            }
        }
        let now = driver.now_time();
        let wake = driver.scheduler().deadline();
        let timeout = driver.flip_timeout_deadline();
        let events = driver.take_events();
        drop(driver);
        self.arm_wakeup(wake, now);
        self.arm_timeout(timeout, now);
        self.event_queue.borrow_mut().extend(events);
        if self.emitting.replace(true) {
            return;
        }
        loop {
            let event = self.event_queue.borrow_mut().pop_front();
            let Some(event) = event else {
                break;
            };
            self.events.emit(event);
        }
        self.emitting.set(false);
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.stop(&self.wakeup);
        self.stop(&self.timeout);
        // Driver drops after timer cancellation and safely retires tokens.
    }
}

#[derive(Clone)]
pub struct DrmOutputRuntime(Rc<Inner>);
#[derive(Clone)]
pub struct WeakDrmOutputRuntime(Weak<Inner>);
impl WeakDrmOutputRuntime {
    pub fn upgrade(&self) -> Option<DrmOutputRuntime> {
        self.0.upgrade().map(DrmOutputRuntime)
    }
}
impl DrmOutputRuntime {
    pub fn new(
        driver: DrmOutputFrames,
        host: impl OutputDrawHost + 'static,
        event_loop: Rc<EventLoop>,
    ) -> Self {
        let inner = Rc::new(Inner {
            driver: RefCell::new(driver),
            host: RefCell::new(Box::new(host)),
            event_loop,
            wakeup: Cell::new(None),
            timeout: Cell::new(None),
            wakeup_due: Cell::new(false),
            timeout_due: Cell::new(false),
            disable_requested: Cell::new(false),
            compositor_change_pending: Cell::new(false),
            configuration_release_pending: Cell::new(false),
            pending_requests: RefCell::default(),
            secure_changes: RefCell::default(),
            color_changes: RefCell::default(),
            cursor_changes: RefCell::default(),
            events: Signal::default(),
            event_queue: RefCell::default(),
            emitting: Cell::new(false),
            last_error: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        inner
            .driver
            .borrow_mut()
            .set_event_ready(Some(Rc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.service();
                }
            })));
        Self(inner)
    }
    pub fn downgrade(&self) -> WeakDrmOutputRuntime {
        WeakDrmOutputRuntime(Rc::downgrade(&self.0))
    }
    pub fn enable(&self) -> io::Result<bool> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let result = driver.enable(host.as_mut());
        drop(host);
        drop(driver);
        self.0.service();
        Ok(result)
    }
    pub fn schedule_scene_change(&self, compositor_change: bool) {
        if compositor_change {
            self.0.compositor_change_pending.set(true);
        }
        self.schedule_frame(Reason::Scene, false);
    }
    pub fn schedule_frame(&self, reason: Reason, full_repaint: bool) {
        self.0
            .pending_requests
            .borrow_mut()
            .push((reason, full_repaint));
        self.0.service();
    }
    pub fn set_color_transform(&self, transform: ColorTransform) {
        self.0.color_changes.borrow_mut().push_back(transform);
        self.0.service();
    }
    pub fn set_secure_scanout(&self, secure: bool) {
        self.0
            .secure_changes
            .borrow_mut()
            .push_back(SecureChange::Policy(secure));
        self.0.service();
    }
    pub fn withdraw_secure_presentation(&self) {
        self.0
            .secure_changes
            .borrow_mut()
            .push_back(SecureChange::Withdraw);
        self.0.service();
    }
    /// A pending policy transition or a reentrant draw cannot certify a
    /// presentation to the session until the output owner has drained it.
    pub fn last_presented_secure(&self) -> bool {
        if !self.0.secure_changes.borrow().is_empty() {
            return false;
        }
        self.0
            .driver
            .try_borrow()
            .is_ok_and(|driver| driver.last_presented_secure())
    }
    pub fn last_presented_visible_secure(&self) -> bool {
        if !self.0.secure_changes.borrow().is_empty() {
            return false;
        }
        self.0.driver.try_borrow().is_ok_and(|driver| {
            driver.enabled()
                && !driver.blanked()
                && driver.route_proof()
                    == crate::backend::drm::drm_output_frames::RouteProof::Configured
                && driver.last_presented_secure()
        })
    }
    pub fn retire_removed_device(&self) -> io::Result<()> {
        self.update(|driver| driver.retire_removed_device())
    }
    pub fn retire_for_reprobe(&self, connector_exists: bool, keep_route: bool) -> io::Result<bool> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let retired = driver.retire_for_reprobe(connector_exists, keep_route);
        drop(driver);
        self.0.service();
        Ok(retired)
    }
    pub fn disable(&self) {
        self.0.disable_requested.set(true);
        self.0.service();
    }
    pub fn configuration_guard(&self) -> io::Result<OutputConfigurationGuard> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.begin_configuration() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "native output configuration unavailable",
            ));
        }
        Ok(OutputConfigurationGuard {
            runtime: self.downgrade(),
        })
    }
    pub fn supports_configuration_target(&self) -> bool {
        self.0
            .host
            .try_borrow()
            .is_ok_and(|host| host.can_replace_composited_target())
    }
    /// Source commits are acknowledged before this ownership swap. No
    /// output event is dispatched here; the group publishes after every
    /// affected output has adopted its new resource owners.
    pub fn adopt_configuration(
        &self,
        prepared: &mut Option<PreparedDriverConfiguration>,
        target: &mut Option<Box<dyn CompositedTarget>>,
        successful_group: bool,
        parked: bool,
    ) -> io::Result<()> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.configuration_route().configuring {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output has no configuration guard",
            ));
        }
        let replace = prepared
            .as_ref()
            .ok_or(io::ErrorKind::InvalidInput)?
            .enabled()
            && !parked;
        if replace && (target.is_none() || !host.can_replace_composited_target()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prepared native target unavailable",
            ));
        }
        // All possible failure checks precede consuming a target or its
        // scanout storage. An acknowledged route cannot lose its new buffer
        // merely because a caller must retry acquiring the runtime borrow.
        driver.adopt_configuration(
            prepared.take().expect("configuration prevalidated"),
            successful_group,
            parked,
        );
        if replace {
            host.replace_composited_target(target.take().expect("target prevalidated"));
        }
        host.set_reference_white(driver.requested_reference_white());
        Ok(())
    }
    /// Freeze the driver and its current target across grouped native
    /// commit/adoption. The seat/epoch validity predicate is external, so a
    /// nested provider event cannot change the old owner between commit and
    /// adoption. All potentially failing borrows happen before KMS.
    pub(crate) fn lock_configuration(&self) -> io::Result<LockedConfiguration<'_>> {
        let driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.configuration_valid() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(LockedConfiguration { driver, host })
    }
    pub fn publish_configuration_events(&self) {
        self.0.service();
    }
    pub fn update(&self, op: impl FnOnce(&mut DrmOutputFrames)) -> io::Result<()> {
        let mut driver = self
            .0
            .driver
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        op(&mut driver);
        drop(driver);
        self.0.service();
        Ok(())
    }
    pub fn inspect<T>(&self, op: impl FnOnce(&DrmOutputFrames) -> T) -> io::Result<T> {
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let result = op(&driver);
        drop(driver);
        self.0.service();
        Ok(result)
    }
    /// Capture into compositor-owned texture storage using the actual
    /// current host/target. Off/blanked heads are skipped. A busy, insecure,
    /// unconfigured or failed lit head aborts the snapshot batch.
    pub fn capture_transition(
        &self,
        paint: &mut dyn FnMut(&mut crate::render::egl_renderer::EglRenderer),
    ) -> io::Result<Option<Box<dyn crate::render::texture::Texture>>> {
        use super::drm_output_frames::RouteProof;
        let driver = self
            .0
            .driver
            .try_borrow()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !driver.enabled() || driver.blanked() {
            return Ok(None);
        }
        let route = driver.configuration_route();
        if !route.session_active
            || route.secure_scanout
            || route.configuring
            || route.retiring
            || driver.route_proof() != RouteProof::Configured
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut host = self
            .0
            .host
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let texture = host.capture_transition(paint);
        drop(host);
        drop(driver);
        // Snapshot painting is invoked while the hierarchy is already
        // borrowed for a desk operation. Service any deferred frame work
        // after its owner returns, never reenter that transaction inline.
        let weak = Rc::downgrade(&self.0);
        self.0.event_loop.post(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.service();
            }
        });
        texture
            .map(Some)
            .ok_or_else(|| io::Error::other("Native transition capture failed"))
    }

    pub fn events(&self) -> &Signal<OutputFrameEvent> {
        &self.0.events
    }
    pub fn take_error(&self) -> Option<io::Error> {
        self.0.last_error.borrow_mut().take()
    }
    pub fn wakeup_armed(&self) -> Option<Time> {
        self.0.wakeup.get().map(|(_, deadline)| deadline)
    }
    pub fn timeout_armed(&self) -> Option<Time> {
        self.0.timeout.get().map(|(_, deadline)| deadline)
    }
}

impl CursorSink for DrmOutputRuntime {
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool {
        // Synchronous result is required by the source router. A busy
        // reentrant output cannot certify a hardware upload; use composition.
        self.0
            .driver
            .try_borrow_mut()
            .is_ok_and(|mut driver| driver.set_cursor_image(image))
    }
    fn hide_cursor(&self) {
        self.0
            .cursor_changes
            .borrow_mut()
            .push_back(CursorChange::Hide);
        self.0.service();
    }
    fn move_cursor(&self, position: PointF) {
        self.0
            .cursor_changes
            .borrow_mut()
            .push_back(CursorChange::Move(position));
        self.0.service();
    }
}

/// Source AutoReset m_configuring guard; release even on preparation or
/// grouped TEST_ONLY failure without changing the old native scanout.
pub struct OutputConfigurationGuard {
    runtime: WeakDrmOutputRuntime,
}
impl Drop for OutputConfigurationGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.0.configuration_release_pending.set(true);
            runtime.0.service();
        }
    }
}

pub(crate) struct LockedConfiguration<'a> {
    driver: RefMut<'a, DrmOutputFrames>,
    host: RefMut<'a, Box<dyn OutputDrawHost>>,
}
impl LockedConfiguration<'_> {
    pub(crate) fn can_adopt(&self, enabled: bool, target_present: bool) -> bool {
        !enabled || (target_present && self.host.can_replace_composited_target())
    }
    pub(crate) fn adopt(
        &mut self,
        prepared: PreparedDriverConfiguration,
        target: Option<Box<dyn CompositedTarget>>,
        successful: bool,
        parked: bool,
    ) {
        let replace = prepared.enabled() && !parked;
        debug_assert!(self.can_adopt(replace, target.is_some()));
        self.driver
            .adopt_configuration(prepared, successful, parked);
        if replace {
            self.host
                .replace_composited_target(target.expect("native target prevalidated"));
        }
        self.host
            .set_reference_white(self.driver.requested_reference_white());
    }
}
