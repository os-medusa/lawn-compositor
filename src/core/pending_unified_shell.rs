//! Disabled-by-default, native owner-bound single candidate plan. There is
//! no runtime selector, preview process, mixed shell, or secondary fallback.
//! The compositor listener remains independent of this optional child.
use super::{
    external_shell::{ExternalShell, ShellLaunchMode},
    logging::{LogLevel, cf_wayland},
};
use crate::{
    ipc::display_config_service::{DisplayConfigRegistrationLifetime, DisplayConfigService},
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::protocols::layer_shell::PassiveShellSession,
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

pub(super) struct PendingUnifiedShell {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    external: Weak<ExternalShell>,
    owner: Weak<PassiveShellSession>,
    session: Weak<SessionController>,
    original_source: Weak<DisplayConfigService>,
    registration: DisplayConfigRegistrationLifetime,
    bindir: PathBuf,
    environment: RefCell<Option<Vec<(OsString, OsString)>>>,
    observer: Cell<Option<SessionObserverId>>,
    geometry: RefCell<Option<Subscription>>,
    terminal_prepare: Cell<Option<u64>>,
    queued: Cell<bool>,
    stopped: Cell<bool>,
}

impl PendingUnifiedShell {
    pub(super) fn install(
        ev: &Rc<EventLoop>,
        external: &Rc<ExternalShell>,
        owner: &Rc<PassiveShellSession>,
        session: &Rc<SessionController>,
        service: &Rc<DisplayConfigService>,
        bindir: &Path,
        environment: Vec<(OsString, OsString)>,
    ) -> io::Result<Rc<Self>> {
        // Before activity is possible, retain only the exact installed
        // native owner/session and actual registered source lifetime.
        if !owner.pending_geometry_source_matches(service)
            || !external
                .candidate_original_session(owner)
                .is_some_and(|original| Rc::ptr_eq(&original, session))
        {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let registration = service
            .registration_lifetime(session)
            .ok_or(io::ErrorKind::NotConnected)?;
        let pending = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            external: Rc::downgrade(external),
            owner: Rc::downgrade(owner),
            session: Rc::downgrade(session),
            original_source: Rc::downgrade(service),
            registration,
            bindir: bindir.into(),
            environment: RefCell::new(Some(environment)),
            observer: Default::default(),
            geometry: Default::default(),
            terminal_prepare: Default::default(),
            queued: Cell::new(false),
            stopped: Cell::new(false),
        });
        let observer: Rc<dyn SessionObserver> = pending.clone();
        pending.observer.set(Some(session.add_observer(&observer)));
        let weak = Rc::downgrade(&pending);
        pending
            .geometry
            .replace(Some(service.on_geometry_published(move |_| {
                if let Some(pending) = weak.upgrade() {
                    pending.schedule();
                }
            })));

        // The existing publisher-loss watcher wakes the owner event loop,
        // including while Locked. This hook observes only terminal loss;
        // positive planning comes from the actual session/geometry events.
        let weak = Rc::downgrade(&pending);
        let hook = ev.add_prepare_hook(move |_| {
            if let Some(pending) = weak.upgrade()
                && !pending.stopped.get()
                && pending.original().is_none()
            {
                pending.fail("original native owner or publisher unavailable");
            }
        });
        pending.terminal_prepare.set(Some(hook));
        pending.schedule();
        Ok(pending)
    }

    fn original(
        &self,
    ) -> Option<(
        Rc<ExternalShell>,
        Rc<PassiveShellSession>,
        Rc<SessionController>,
    )> {
        let external = self.external.upgrade()?;
        let owner = self.owner.upgrade()?;
        let session = self.session.upgrade()?;
        let source = self.original_source.upgrade()?;
        if !owner.pending_geometry_source_matches(&source)
            || !self.registration.registration_live()
            || !external
                .candidate_original_session(&owner)
                .is_some_and(|actual| Rc::ptr_eq(&actual, &session))
        {
            return None;
        }
        Some((external, owner, session))
    }

    fn schedule(&self) {
        if self.stopped.get() || self.queued.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.ev.post(move |_| {
            if let Some(pending) = weak.upgrade() {
                pending.queued.set(false);
                pending.plan_if_current();
            }
        });
    }

    fn plan_if_current(&self) {
        if self.stopped.get() {
            return;
        }
        let Some((external, owner, session)) = self.original() else {
            self.fail("original native owner or publisher unavailable");
            return;
        };
        if !session.allows_supervised_shell()
            || !external.candidate_current_publisher(&owner, &session, &self.registration)
        {
            // Wait for a genuine owner/geometry notification; do not poll,
            // launch a fallback, or attempt the plan while unqualified.
            return;
        }

        // Consume the one deferred candidate plan only after independent
        // strict current publisher observation. Existing preflight still runs.
        let Some(environment) = self.environment.take() else {
            return;
        };
        let result = external.plan_start_mode(
            ShellLaunchMode::Unified(Rc::downgrade(&owner)),
            &self.ev,
            &self.bindir,
            environment,
        );
        match result {
            Ok(()) => {
                cf_wayland().log(LogLevel::Info, |log| {
                    log.append(
                        "Unified candidate shell plan selected; native Shell readiness not established",
                    );
                });
            }
            Err(error) => self.fail(&format!(
                "verified Unified candidate plan rejected: {error}"
            )),
        }
        self.cancel();
    }

    fn fail(&self, reason: &str) {
        if self.stopped.get() {
            return;
        }
        cf_wayland().log(LogLevel::Warning, |log| {
            log.append(&format!(
                "Unified candidate unavailable: {reason}; no separate shell selected"
            ));
        });
        self.cancel();
    }

    pub(super) fn cancel(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.environment.take();
        if let Some((session, id)) = self.session.upgrade().zip(self.observer.take()) {
            session.remove_observer(id);
        }
        self.geometry.take();
        if let Some(id) = self.terminal_prepare.take() {
            self.ev.remove_prepare_hook(id);
        }
    }
}

impl SessionObserver for PendingUnifiedShell {
    fn on_session_state_changed(&self, _: SessionState) {
        self.schedule();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.schedule();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.schedule();
    }
    fn on_session_outputs_changed(&self) {
        self.schedule();
    }
}

impl Drop for PendingUnifiedShell {
    fn drop(&mut self) {
        self.cancel();
    }
}
