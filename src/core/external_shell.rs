//! The native Lawn session has one supervised external Shell process.
//! Only the verified installed component receives its narrow private socket.
//! Ordinary clients never acquire authority by name, executable path or PID.
use crate::{
    core::logging::{LogLevel, cf_wayland},
    ipc::display_config_service::{DisplayConfigPublisherObservation, DisplayConfigService},
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::{
        privileged_client::{SupervisedShellConnections, SupervisedShellLease, SupervisedTarget},
        protocols::{
            ProtocolState,
            layer_shell::{
                PassiveAvailabilityLoss, PassiveAvailabilityTerminal, PassiveShellSession,
            },
        },
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    process::{INHERITED_FD, Process},
    signal::Subscription,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

#[path = "external_shell_retry.rs"]
mod retry;

const MAX_FAILURES: u32 = 4;
const STABLE_UPTIME: Duration = Duration::from_secs(60);
// Longer than the client's separate geometry and initial-root timeouts.
// This outer bound also covers a hang before its own loop/timers start.
const STARTUP_GRACE: Duration = Duration::from_secs(45);
const STOP_WAIT: Duration = Duration::from_millis(500);
// One fixed native Shell program. It is never an ordinary client or a
// selection inferred from the environment, packages or client metadata.
const SHELL_PROGRAM: &str = "lawn-shell";
const SHELL_ARGUMENTS: &[&str] = &[];
const SHELL_TARGET: SupervisedTarget = SupervisedTarget::Unified;

fn warn(message: &str) {
    cf_wayland().log(LogLevel::Warning, |log| {
        log.append(message);
    });
}

fn installed(bindir: &Path, name: &str) -> Option<PathBuf> {
    if !bindir.is_absolute() {
        return None;
    }
    let path = bindir.join(name);
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file())
        || rustix::fs::access(&path, rustix::fs::Access::EXEC_OK).is_err()
    {
        return None;
    }
    path.canonicalize().ok()
}

/// Privileged Wayland identity requires a system-owned, non-writable
/// installed executable and its directory chain. A user-owned bindir is
/// not a supervised Shell installation.
fn trusted_binary(path: &Path, name: &str) -> bool {
    path.is_absolute()
        && path.file_name().is_some_and(|basename| basename == name)
        && std::fs::metadata(path)
            .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o6022 == 0)
        && path.parent().is_some_and(|parent| {
            parent.ancestors().all(|ancestor| {
                std::fs::metadata(ancestor)
                    .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
            })
        })
}
fn trusted_bindir(bindir: &Path) -> bool {
    bindir.canonicalize().is_ok_and(|dir| {
        dir.ancestors().all(|ancestor| {
            std::fs::metadata(ancestor)
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
        })
    })
}

/// Fail early for a missing or unverified normal Shell installation; the
/// same checks run again when the original active owner actually plans it.
pub(super) fn verified_executable(bindir: &Path) -> io::Result<PathBuf> {
    let executable = installed(bindir, SHELL_PROGRAM)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "lawn-shell not installed"))?;
    if !trusted_bindir(bindir) || !trusted_binary(&executable, SHELL_PROGRAM) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "lawn-shell installation not verified",
        ));
    }
    Ok(executable)
}

/// Preserve the session endpoints, locale and normal user configuration,
/// not ambient loader/plugin injection or arbitrary inherited FD/token claims.
fn supervised_environment(mut environment: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    environment.retain_mut(|(key, value)| {
        // The native launcher puts its private desktop-entry directory
        // before the session's other application/icon roots. The Dock's
        // registry and GIO launches must see that same order. As with
        // lawn-session, ignore relative/empty roots, and leave the variable
        // unset if none remain so clients retain their normal fallback.
        if key == "XDG_DATA_DIRS" {
            if let Ok(dirs) =
                std::env::join_paths(std::env::split_paths(value).filter(|path| path.is_absolute()))
                && !dirs.is_empty()
            {
                *value = dirs;
                return true;
            }
            return false;
        }
        matches!(
            key.to_str(),
            Some(
                "HOME"
                    | "USER"
                    | "LOGNAME"
                    | "LANG"
                    | "LANGUAGE"
                    | "TZ"
                    | "XDG_RUNTIME_DIR"
                    | "XDG_CONFIG_HOME"
                    | "XDG_DATA_HOME"
                    | "XDG_CACHE_HOME"
                    | "XDG_STATE_HOME"
                    | "XDG_CURRENT_DESKTOP"
                    | "XDG_SESSION_DESKTOP"
                    | "XDG_SESSION_TYPE"
                    | "DESKTOP_SESSION"
                    | "DBUS_SESSION_BUS_ADDRESS"
                    | "WAYLAND_DISPLAY"
            )
        ) || key.to_str().is_some_and(|key| key.starts_with("LC_"))
    });
    environment.push(("PATH".into(), "/usr/bin:/bin".into()));
    environment.push(("WAYLAND_SOCKET".into(), INHERITED_FD.to_string().into()));
    environment
}

fn retry_delay(attempt: u32) -> Option<Duration> {
    (1..=MAX_FAILURES)
        .contains(&attempt)
        .then(|| Duration::from_secs(1 << (attempt - 1)))
}

// The Shell component retains this original owner. Retention of the
// original publisher's registration is not role admission and cannot be
// exchanged for a new native owner when the current session is inactive.
struct UnifiedOwner {
    session: Weak<SessionController>,
    registration: DisplayConfigPublisherObservation,
    geometry_service: Weak<DisplayConfigService>,
    geometry_subscription: RefCell<Option<Subscription>>,
    observer: Cell<Option<SessionObserverId>>,
    posted: Cell<bool>,
    policy: RefCell<retry::Policy>,
}

enum StartChildError {
    Deferred,
    Failed(io::Error),
}
impl From<io::Error> for StartChildError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}
impl From<io::ErrorKind> for StartChildError {
    fn from(error: io::ErrorKind) -> Self {
        io::Error::from(error).into()
    }
}

/// Withdrawals on the running compositor never wait inside its dispatch loop.
/// The Process owns a single direct child and signals its pidfd, not a numeric PID.
struct ChildStop {
    grace: Rc<Timer>,
    requested: Cell<bool>,
}
impl ChildStop {
    fn new(ev: &Rc<EventLoop>, process: &Rc<Process>) -> Self {
        let grace = Timer::new(ev);
        grace.set_single_shot(true);
        let process = Rc::downgrade(process);
        grace.on_timeout(move |_| {
            if let Some(process) = process.upgrade() {
                process.kill();
            }
        });
        Self {
            grace,
            requested: Cell::new(false),
        }
    }
    fn begin(&self, process: &Process) {
        if !process.is_running() || self.requested.replace(true) {
            return;
        }
        process.terminate();
        if self.grace.start_with(STOP_WAIT).is_err() {
            // Fail closed if there is no timer; the pidfd watch still owns reap.
            process.kill();
        }
    }
    fn reaped(&self) {
        self.grace.stop();
        self.requested.set(false);
    }
}

/// One deadline per child generation. Process lifetime alone never earns
/// the stable-uptime reset. No recurring health poll or secondary event loop.
struct StartupWatch {
    deadline: Rc<Timer>,
    qualified_at: Cell<Option<Instant>>,
}
impl StartupWatch {
    fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        let deadline = Timer::new(ev);
        deadline.set_single_shot(true);
        Rc::new(Self {
            deadline,
            qualified_at: Cell::new(None),
        })
    }

    fn arm(
        self: &Rc<Self>,
        grace: Duration,
        mapped: impl Fn() -> bool + 'static,
        expired: impl Fn() + 'static,
    ) -> io::Result<()> {
        self.qualified_at.take();
        let weak = Rc::downgrade(self);
        self.deadline.on_timeout(move |_| {
            if let Some(watch) = weak.upgrade() {
                if mapped() {
                    watch.qualified_at.set(Some(Instant::now()));
                } else {
                    expired();
                }
            }
        });
        self.deadline.start_with(grace)
    }

    fn finished_stably(&self) -> bool {
        self.qualified_at
            .take()
            .is_some_and(|t| t.elapsed() >= STABLE_UPTIME)
    }
}

struct Component {
    this: Weak<Self>,
    ev: Weak<EventLoop>,
    unified: UnifiedOwner,
    owner: Weak<PassiveShellSession>,
    executable: PathBuf,
    connections: SupervisedShellConnections<ProtocolState>,
    terminal_subscription: RefCell<Option<Subscription>>,
    authority: RefCell<Option<SupervisedShellLease<ProtocolState>>>,
    process: Rc<Process>,
    termination: ChildStop,
    timer: Rc<Timer>,
    startup_watch: Rc<StartupWatch>,
    stopped: Cell<bool>,
}
impl Component {
    fn new(
        ev: &Rc<EventLoop>,
        owner: Weak<PassiveShellSession>,
        executable: PathBuf,
        environment: Vec<(OsString, OsString)>,
        connections: SupervisedShellConnections<ProtocolState>,
    ) -> io::Result<Rc<Self>> {
        let (session, registration, geometry_service) = owner
            .upgrade()
            .and_then(|owner| owner.supervisor_registration(&connections))
            .ok_or(io::ErrorKind::NotConnected)?;
        let unified = UnifiedOwner {
            session: Rc::downgrade(&session),
            registration,
            geometry_service,
            geometry_subscription: Default::default(),
            observer: Default::default(),
            posted: Cell::new(false),
            policy: RefCell::new(retry::Policy::new(Instant::now())),
        };
        let process = Process::new(ev);
        process.set_output_forwarded(true);
        process.set_oom_protection_dropped(true);
        process.set_environment(supervised_environment(environment));
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: Rc::downgrade(ev),
            unified,
            owner,
            executable,
            connections,
            terminal_subscription: RefCell::default(),
            authority: RefCell::default(),
            termination: ChildStop::new(ev, &process),
            process,
            timer: Timer::new(ev),
            startup_watch: StartupWatch::new(ev),
            stopped: false.into(),
        });
        this.timer.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.start();
            }
        });
        let weak = Rc::downgrade(&this);
        this.process.on_finished(move |_, code, signal| {
            if let Some(this) = weak.upgrade() {
                this.ended(code, signal);
            }
        });
        Ok(this)
    }
    fn unified_gate(&self) -> retry::Gate {
        let unified = &self.unified;
        let Some(session) = unified.session.upgrade() else {
            return retry::Gate::Terminal;
        };
        let same_owner = self
            .owner
            .upgrade()
            .and_then(|owner| owner.supervised_session(&self.connections))
            .is_some_and(|actual| Rc::ptr_eq(&actual, &session));
        if !same_owner
            || !unified.registration.registration_live()
            || session.state() == SessionState::Login
        {
            retry::Gate::Terminal
        } else if session.allows_supervised_shell() {
            retry::Gate::Active
        } else {
            retry::Gate::Inactive
        }
    }

    fn observe_unified_session(self: &Rc<Self>) {
        let unified = &self.unified;
        if unified.registration.registration_live()
            && let Some(service) = unified.geometry_service.upgrade()
        {
            let weak = self.this.clone();
            unified
                .geometry_subscription
                .replace(Some(service.on_geometry_published(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.session_changed();
                    }
                })));
        }
        if let Some(session) = unified.session.upgrade() {
            let observer: Rc<dyn SessionObserver> = self.clone();
            unified.observer.set(Some(session.add_observer(&observer)));
        }
    }
    fn remove_unified_observer(&self) {
        let unified = &self.unified;
        unified.geometry_subscription.take();
        if let Some((session, id)) = unified.session.upgrade().zip(unified.observer.take()) {
            session.remove_observer(id);
        }
        unified.policy.borrow_mut().stop();
    }

    fn session_changed(&self) {
        if self.stopped.get() {
            return;
        }
        let unified = &self.unified;
        // This actual callback records even a rapid inactive/active edge
        // before reaping the withdrawn child. Do not access the publisher,
        // spawn, signal or run native callbacks from this observer turn.
        if !unified
            .session
            .upgrade()
            .is_some_and(|session| session.allows_supervised_shell())
        {
            unified.policy.borrow_mut().inactive();
            self.timer.stop();
        }
        if unified.posted.replace(true) {
            return;
        }
        let Some(ev) = self.ev.upgrade() else {
            unified.posted.set(false);
            return;
        };
        let weak = self.this.clone();
        ev.post(move |_| {
            if let Some(this) = weak.upgrade() {
                this.unified.posted.set(false);
                // Existing native session and DisplayConfig observers finish
                // the actual transition before fresh admission is sampled.
                this.start();
            }
        });
    }

    fn startup_expired(&self) {
        if self.stopped.get() {
            return;
        }
        match self.unified_gate() {
            retry::Gate::Terminal => self.terminal_unified(),
            retry::Gate::Inactive => {
                self.unified.policy.borrow_mut().inactive();
                self.reap_withdrawn_child();
            }
            retry::Gate::Active => {
                warn("lawn-shell startup timed out before an accepted surface mapped");
                self.reap_withdrawn_child();
            }
        }
    }

    fn revoke_child(&self) {
        self.startup_watch.deadline.stop();
        // Disarm the exact current availability notification before dropping
        // its lease. A queued event from a predecessor cannot touch a successor.
        self.terminal_subscription.take();
        self.authority.take();
    }

    fn passive_terminal(&self, event: PassiveAvailabilityTerminal) {
        if self.stopped.get()
            || !self
                .authority
                .borrow()
                .as_ref()
                .is_some_and(|lease| lease.matches_passive_terminal(&event))
        {
            return;
        }
        // The existing owner-turn hook has already retired this exact
        // registration's role and global availability before posting.
        let gate = self.unified_gate();
        if event.reason() == PassiveAvailabilityLoss::OriginalOwnerOrPublisher
            || gate == retry::Gate::Terminal
        {
            self.terminal_unified();
            return;
        }
        if gate == retry::Gate::Inactive {
            self.unified.policy.borrow_mut().inactive();
        }
        // Losing the private host may be the consequence of a direct child
        // crash before the Process reaper ran. Reap/terminate only that exact
        // current direct child, keep its real finished callback and the
        // bounded genuine failure budget. No new lease while it is running.
        self.reap_withdrawn_child();
    }

    fn reap_withdrawn_child(&self) {
        self.timer.stop();
        self.revoke_child(); // revoke before touching the original direct child
        // The real finished callback alone advances the existing retry policy.
        self.termination.begin(&self.process);
    }

    fn terminal_unified(&self) {
        if self.stopped.get() {
            return;
        }
        warn("Unable to continue lawn-shell on the original supervised native owner");
        self.begin_stop(); // authority first, then signal the exact child
    }

    fn start(&self) {
        if self.stopped.get() {
            return;
        }
        let unified = &self.unified;
        let decision = unified
            .policy
            .borrow_mut()
            .next(self.unified_gate(), Instant::now());
        match decision {
            retry::Start::Stop => {
                self.terminal_unified();
                return;
            }
            retry::Start::Wait => {
                self.timer.stop();
                return;
            }
            retry::Start::Withdraw => {
                self.reap_withdrawn_child();
                return;
            }
            retry::Start::After(delay) => {
                if !self.timer.is_active()
                    && let Err(error) = self.timer.start_with(delay)
                {
                    warn(&format!("Cannot schedule lawn-shell restart: {error}"));
                    self.terminal_unified();
                }
                return;
            }
            retry::Start::Launch => self.timer.stop(),
        }
        // Never start a second direct child while the actual owner is
        // awaiting reap, even if a session notification is repeated.
        if self.process.is_running() {
            return;
        }
        match self.start_child() {
            Ok(()) => {}
            Err(StartChildError::Deferred) => {
                if self.unified_gate() == retry::Gate::Terminal {
                    self.terminal_unified();
                } else {
                    // No direct child existed: wait for a real activity or
                    // settled geometry notification, not a speculative
                    // restart timer or a fresh crash-budget charge.
                    self.unified
                        .policy
                        .borrow_mut()
                        .defer_unstarted(Instant::now());
                }
            }
            Err(StartChildError::Failed(error)) => {
                warn(&format!("Cannot start lawn-shell: {error}"));
                if self.process.is_running() {
                    // A successful spawn without a resolvable live pidfd is not
                    // authorized; kill the direct child and let its reap retry.
                    let _ = self.process.kill();
                } else {
                    self.ended(-1, false);
                }
            }
        }
    }
    fn supports_route(&self) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|owner| owner.has_supervisor(&self.connections))
    }

    fn start_child(&self) -> Result<(), StartChildError> {
        if self.unified_gate() != retry::Gate::Active || !self.supports_route() {
            return Err(StartChildError::Deferred);
        }
        // Recheck the actual original owner before preparing the child.
        if !self.supports_route() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let connections = &self.connections;
        if !trusted_binary(&self.executable, SHELL_PROGRAM) {
            return Err(
                io::Error::new(io::ErrorKind::PermissionDenied, "shell install changed").into(),
            );
        }
        let (peer, lease) = connections.create_for(SHELL_TARGET)?;
        if self.unified_gate() != retry::Gate::Active || !self.supports_route() {
            // No Process exists and the pending private lease is dropped.
            return Err(StartChildError::Deferred);
        }
        let started = self
            .process
            .set_inherited_fd(Some(peer.as_fd()))
            .and_then(|_| self.process.start(&self.executable, SHELL_ARGUMENTS));
        // The Toolkit owns a CLOEXEC duplicate. Closing both parent copies
        // is essential: only the actual supervised child's peer may survive.
        let _ = self.process.set_inherited_fd(None);
        drop(peer);
        started?;
        let pid = self.process.pid().ok_or(io::ErrorKind::NotConnected)?;
        // If the session changed during the verified spawn, never activate
        // the child on a closed or retired owner. The existing caller kills
        // the unadmitted exact child and waits for its actual reap.
        if self.unified_gate() != retry::Gate::Active || !self.supports_route() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        lease.activate(pid)?;
        let owner = self.owner.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        lease.install_passive_availability(&owner, connections)?;
        let weak = self.this.clone();
        let terminal = lease
            .on_passive_terminal(move |event| {
                if let Some(this) = weak.upgrade() {
                    this.passive_terminal(event);
                }
            })
            .ok_or(io::ErrorKind::NotConnected)?;
        // Arm only on this newly admitted generation. Every revoke/reap cancels
        // the timer before a replacement can be spawned.
        let source = self.this.clone();
        let receiver = self.this.clone();
        self.startup_watch.arm(
            STARTUP_GRACE,
            move || {
                source.upgrade().is_some_and(|this| {
                    this.unified_gate() == retry::Gate::Active
                        && this
                            .authority
                            .borrow()
                            .as_ref()
                            .is_some_and(SupervisedShellLease::has_mapped_root)
                })
            },
            move || {
                if let Some(this) = receiver.upgrade() {
                    this.startup_expired();
                }
            },
        )?;
        self.terminal_subscription.replace(Some(terminal));
        self.authority.replace(Some(lease));
        Ok(())
    }
    fn ended(&self, code: i32, signal: bool) {
        self.termination.reaped();
        self.revoke_child();
        let stable = self.startup_watch.finished_stably();
        if self.stopped.get() {
            return;
        }
        let unified = &self.unified;
        let decision =
            unified
                .policy
                .borrow_mut()
                .ended(self.unified_gate(), stable, Instant::now());
        match decision {
            retry::Exit::Retry {
                interrupted: true, ..
            } => {
                // A real native lifecycle withdrawal is not a crash.
                // Preserve any prior genuine failure budget and delay;
                // do not schedule a child while inactive.
                self.start();
            }
            retry::Exit::Retry {
                interrupted: false,
                delay,
            } => {
                warn(&format!(
                    "lawn-shell exited ({code}, signaled={signal}); restarting in {}s",
                    delay.as_secs()
                ));
                self.start();
            }
            retry::Exit::Exhausted => {
                warn("lawn-shell unavailable after repeated startup failures")
            }
            retry::Exit::Terminal => self.terminal_unified(),
            retry::Exit::Ignored => {}
        }
    }
    fn begin_stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.timer.stop();
        self.remove_unified_observer();
        self.revoke_child(); // revoke before signaling the child
        self.termination.begin(&self.process);
    }
    // Only at final compositor shutdown: the event loop may never dispatch again.
    fn finish_shutdown(&self) {
        if !self.process.wait_for_finished(STOP_WAIT).unwrap_or(false) {
            let _ = self.process.kill();
            let _ = self.process.wait_for_finished(STOP_WAIT);
        }
    }
}

impl SessionObserver for Component {
    fn on_session_state_changed(&self, _: SessionState) {
        self.session_changed();
    }
    fn on_session_outputs_changed(&self) {
        self.session_changed();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.session_changed();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.session_changed();
    }
}
impl Drop for Component {
    fn drop(&mut self) {
        self.remove_unified_observer();
        self.terminal_subscription.take();
    }
}

/// One mandatory installed Shell. Actual child startup is posted after the
/// listener is available and the original native owner is active; compositor
/// listener readiness is not evidence of a presented desktop.
#[derive(Default)]
pub struct ExternalShell {
    connections: RefCell<Option<SupervisedShellConnections<ProtocolState>>>,
    component: RefCell<Option<Rc<Component>>>,
    planned: Cell<bool>,
    stopped: Cell<bool>,
}
impl ExternalShell {
    pub(crate) fn set_supervised_connections(
        &self,
        connections: SupervisedShellConnections<ProtocolState>,
    ) {
        if !self.planned.get() && !self.stopped.get() {
            self.connections.replace(Some(connections));
        }
    }
    /// Read the actual installed supervisor/session identity even while
    /// inactive. This is not active admission or a launch decision.
    pub(super) fn original_session(
        &self,
        owner: &PassiveShellSession,
    ) -> Option<Rc<crate::session::session_controller::SessionController>> {
        if self.stopped.get() || self.planned.get() {
            return None;
        }
        self.connections
            .borrow()
            .as_ref()
            .and_then(|connections| owner.supervised_session(connections))
    }

    /// An independently obtained strict active observation must agree with
    /// the original registration held by the deferred plan. Planning still
    /// runs its existing installation, supervisor and active checks again.
    pub(super) fn current_publisher(
        &self,
        owner: &PassiveShellSession,
        session: &Rc<crate::session::session_controller::SessionController>,
        original: &crate::ipc::display_config_service::DisplayConfigRegistrationLifetime,
    ) -> bool {
        if self.stopped.get() || self.planned.get() {
            return false;
        }
        self.connections
            .borrow()
            .as_ref()
            .and_then(|connections| owner.supervisor_registration(connections))
            .is_some_and(|(actual_session, active, _)| {
                Rc::ptr_eq(&actual_session, session) && original.matches_active(&active)
            })
    }

    pub(super) fn plan_start(
        self: &Rc<Self>,
        owner: Weak<PassiveShellSession>,
        ev: &Rc<EventLoop>,
        bindir: &Path,
        environment: Vec<(OsString, OsString)>,
    ) -> io::Result<()> {
        if self.stopped.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if self.planned.get() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let executable = verified_executable(bindir)?;
        let connections = self
            .connections
            .borrow()
            .as_ref()
            .filter(|connections| {
                owner
                    .upgrade()
                    .is_some_and(|owner| owner.has_supervisor(connections))
            })
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "lawn-shell has no verified installed supervisor route",
                )
            })?;
        let component = Component::new(ev, owner, executable, environment, connections)?;
        self.planned.set(true);
        self.component.replace(Some(component.clone()));
        // Register only the accepted plan; the SessionController retains
        // weak observers. Its synchronous seed queues, not starts, Shell.
        component.observe_unified_session();
        let weak: Weak<Self> = Rc::downgrade(self);
        ev.post(move |_| {
            if let Some(this) = weak.upgrade().filter(|this| !this.stopped.get())
                && let Some(component) = this.component.borrow().clone()
            {
                component.start();
            }
        });
        Ok(())
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.connections.take();
        if let Some(component) = self.component.take() {
            // Revoke the one exact direct child before bounded wait.
            component.begin_stop();
            component.finish_shutdown();
        }
    }
}
impl Drop for ExternalShell {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn withdrawing_term_resistant_child_keeps_owner_turns_live_until_pidfd_reap() {
        let ev = EventLoop::new().unwrap();
        let process = Process::new(&ev);
        let stop = Rc::new(ChildStop::new(&ev, &process));
        let progressed = Rc::new(Cell::new(false));
        let (on_stop, on_turn, weak_ev) = (stop.clone(), progressed.clone(), Rc::downgrade(&ev));
        process.on_standard_output(move |process, _| {
            // The child acknowledges only after it installed SIG_IGN.
            on_stop.begin(process);
            on_stop.begin(process); // duplicate withdrawal is idempotent
            let marker = on_turn.clone();
            weak_ev.upgrade().unwrap().post(move |_| marker.set(true));
        });
        let (weak_ev, on_reap) = (Rc::downgrade(&ev), stop.clone());
        process.on_finished(move |_, code, signal| {
            on_reap.reaped();
            assert!(signal);
            assert_eq!(code, libc::SIGKILL);
            assert!(
                progressed.get(),
                "a posted owner turn must run before escalation"
            );
            weak_ev.upgrade().unwrap().quit(0);
        });
        process
            .start(
                "/bin/sh",
                &["-c", "trap '' TERM; printf ready; exec sleep 20"],
            )
            .unwrap();
        ev.start_timer(Duration::from_secs(5), false, |ev| ev.quit(1))
            .unwrap();
        assert_eq!(ev.run().unwrap(), 0);
        assert!(!process.is_running());
        assert!(!stop.requested.get());
        assert!(!stop.grace.is_active());
    }

    #[test]
    fn direct_child_that_accepts_term_is_reaped_and_cancels_escalation() {
        let ev = EventLoop::new().unwrap();
        let process = Process::new(&ev);
        let stop = Rc::new(ChildStop::new(&ev, &process));
        let (weak_ev, on_reap) = (Rc::downgrade(&ev), stop.clone());
        process.on_finished(move |_, code, signal| {
            on_reap.reaped();
            assert!(signal);
            assert_eq!(code, libc::SIGTERM);
            weak_ev.upgrade().unwrap().quit(0);
        });
        process.start("/bin/sleep", &["20"]).unwrap();
        stop.begin(&process);
        ev.start_timer(Duration::from_secs(5), false, |ev| ev.quit(1))
            .unwrap();
        assert_eq!(ev.run().unwrap(), 0);
        assert!(!stop.grace.is_active());
        assert!(!stop.requested.get());
    }

    #[test]
    fn startup_deadline_reaps_live_child_without_a_mapped_root() {
        use crate::compositor::fence_watch::SurfaceDispatcher;
        use crate::wayland::privileged_client::PrivilegedClients;

        let ev = EventLoop::new().unwrap();
        let server =
            ProtocolState::create_server(SurfaceDispatcher::new(ev.clone()), false).unwrap();
        let clients = PrivilegedClients::new(&server);
        let factory = clients.supervised_shell_connections();
        let (peer, lease) = factory.create_for(SHELL_TARGET).unwrap();
        let process = Process::new(&ev);
        process.set_inherited_fd(Some(peer.as_fd())).unwrap();
        process.start("/bin/sleep", &["20"]).unwrap();
        process.set_inherited_fd(None).unwrap();
        drop(peer);
        lease.activate(process.pid().unwrap()).unwrap();
        let current = Rc::new(RefCell::new(Some(lease)));
        let (sample, retire) = (current.clone(), current.clone());
        let watchdog = StartupWatch::new(&ev);
        let stop = Rc::new(ChildStop::new(&ev, &process));
        let (target, on_timeout) = (process.clone(), stop.clone());
        watchdog
            .arm(
                Duration::from_millis(1),
                move || {
                    sample
                        .borrow()
                        .as_ref()
                        .is_some_and(SupervisedShellLease::has_mapped_root)
                },
                move || {
                    retire.take();
                    on_timeout.begin(&target);
                },
            )
            .unwrap();
        let weak_ev = Rc::downgrade(&ev);
        process.on_finished(move |_, _, _| {
            stop.reaped();
            weak_ev.upgrade().unwrap().quit(0);
        });
        ev.start_timer(Duration::from_secs(5), false, |ev| ev.quit(1))
            .unwrap();
        assert_eq!(ev.run().unwrap(), 0);
        assert!(current.borrow().is_none());
        assert!(watchdog.qualified_at.get().is_none());
        assert!(!process.is_running());
    }

    #[test]
    fn normal_shell_requires_the_fixed_verified_installation() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-discovery-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o770)).unwrap();
        // Previously installed separate apps cannot satisfy the mandatory
        // canonical Shell program, even with executable file permissions.
        for name in ["lawn-dock", "lawn-panel", "lawn-launcher"] {
            let path = root.0.join(name);
            fs::write(&path, b"not a program").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(
            verified_executable(&root.0).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let path = root.0.join(SHELL_PROGRAM);
        fs::write(&path, b"not a program").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            verified_executable(&root.0).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            verified_executable(&root.0).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(installed(Path::new("."), SHELL_PROGRAM).is_none());
        assert!(!trusted_bindir(&root.0));
        assert!(!trusted_binary(&path, SHELL_PROGRAM));
        assert_eq!(
            (SHELL_PROGRAM, SHELL_ARGUMENTS, SHELL_TARGET),
            ("lawn-shell", &[][..], SupervisedTarget::Unified)
        );
    }

    #[test]
    fn missing_or_unverified_shell_never_commits_or_falls_back() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-plan-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o770)).unwrap();
        let ev = EventLoop::new().unwrap();
        let shell = Rc::new(ExternalShell::default());
        let plan = || shell.plan_start(Weak::new(), &ev, &root.0, vec![]);
        assert_eq!(plan().unwrap_err().kind(), io::ErrorKind::NotFound);
        let path = root.0.join(SHELL_PROGRAM);
        fs::write(&path, b"not a program").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(plan().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!shell.planned.get());
        assert!(shell.component.borrow().is_none());
        shell.stop();
        assert_eq!(plan().unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert!(shell.component.borrow().is_none());
    }
    #[test]
    fn supervised_environment_drops_ambient_loader_and_socket_authority() {
        let vars = [
            ("PATH", "/tmp"),
            ("LD_PRELOAD", "/tmp/inject.so"),
            ("VK_LAYER_PATH", "/tmp"),
            ("GTK_PATH", "/tmp"),
            ("GIO_EXTRA_MODULES", "/tmp"),
            ("LD_LIBRARY_PATH", "/tmp"),
            (
                "XDG_DATA_DIRS",
                "/usr/share/lawn-compositor:relative::/opt/apps/share:/usr/share",
            ),
            ("DESKTOP_SESSION", "lawn"),
            ("WAYLAND_SOCKET", "92"),
            ("DISPLAY", ":99"),
            ("XDG_ACTIVATION_TOKEN", "old"),
            ("WAYLAND_DISPLAY", "lawn-fixture"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:fixture"),
            ("HOME", "/home/fixture"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        let env: std::collections::BTreeMap<_, _> =
            supervised_environment(vars).into_iter().collect();
        assert_eq!(env.get(&OsString::from("PATH")).unwrap(), "/usr/bin:/bin");
        assert_eq!(env.get(&OsString::from("WAYLAND_SOCKET")).unwrap(), "3");
        assert_eq!(
            env.get(&OsString::from("XDG_DATA_DIRS")).unwrap(),
            "/usr/share/lawn-compositor:/opt/apps/share:/usr/share"
        );
        assert_eq!(env.get(&OsString::from("DESKTOP_SESSION")).unwrap(), "lawn");
        assert_eq!(
            env.get(&OsString::from("WAYLAND_DISPLAY")).unwrap(),
            "lawn-fixture"
        );
        for forbidden in [
            "LD_PRELOAD",
            "VK_LAYER_PATH",
            "GTK_PATH",
            "GIO_EXTRA_MODULES",
            "LD_LIBRARY_PATH",
            "DISPLAY",
            "XDG_ACTIVATION_TOKEN",
        ] {
            assert!(!env.contains_key(&OsString::from(forbidden)));
        }
        assert_eq!(env.get(&OsString::from("HOME")).unwrap(), "/home/fixture");
    }
    #[test]
    fn supervised_environment_keeps_client_data_fallback_when_roots_are_missing() {
        for roots in [None, Some(""), Some(":.:relative:")] {
            let vars = roots
                .map(|dirs| ("XDG_DATA_DIRS".into(), dirs.into()))
                .into_iter()
                .collect();
            let env = supervised_environment(vars);
            assert!(env.iter().all(|(name, _)| name != "XDG_DATA_DIRS"));
        }
    }
}
