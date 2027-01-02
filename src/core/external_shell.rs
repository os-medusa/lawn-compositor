//! Optional external Lawn shell clients. Only an explicitly supervised,
//! verified installed component receives its own narrow private socket.
//! Ordinary clients never acquire authority by name, executable path or PID.
use crate::{
    core::logging::{LogLevel, cf_wayland},
    ipc::display_config_service::{DisplayConfigPublisherObservation, DisplayConfigService},
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::{
        privileged_client::{
            ShellComponent, SupervisedShellConnections, SupervisedShellLease, SupervisedTarget,
        },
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
const STOP_WAIT: Duration = Duration::from_millis(500);
/// Selected once by the native session owner, never inferred from package
/// presence, environment or the connecting client's process details.
pub(super) enum ShellLaunchMode {
    Separate,
    // Only an explicit non-default candidate build may defer selection to
    // the genuine native owner; this is never an environment/argv policy.
    #[allow(dead_code)]
    Unified(Weak<PassiveShellSession>),
}

/// Diagnostic only: none of these observations is a launch qualification.
/// The installed program and current supervisor are preliminary facts,
/// while the unified role manager is still not exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnifiedStartupPrerequisites {
    ProgramUnavailable,
    InstallationUnverified,
    NativeOwnerUnavailable,
    SupervisorUnavailable,
    PreliminaryRoutePresent,
}
impl UnifiedStartupPrerequisites {
    fn status(self) -> &'static str {
        match self {
            Self::ProgramUnavailable => "installed lawn-shell executable unavailable",
            Self::InstallationUnverified => "lawn-shell installation not verified",
            Self::NativeOwnerUnavailable => "native shell session owner unavailable",
            Self::SupervisorUnavailable => {
                "current native supervisor or DisplayConfig publisher unavailable"
            }
            Self::PreliminaryRoutePresent => {
                "installed program and current supervisor observed (not a readiness proof)"
            }
        }
    }

    fn diagnostic(self) -> String {
        format!(
            "Shell startup plan: separate lawn-dock/lawn-panel; unified lawn-shell not selected: {}; unified role manager is not exposed",
            self.status()
        )
    }
}
enum ShellProgram {
    Legacy(ShellComponent),
    Unified(Weak<PassiveShellSession>),
}
impl ShellLaunchMode {
    fn programs(self) -> Vec<ShellProgram> {
        match self {
            Self::Separate => vec![
                ShellProgram::Legacy(ShellComponent::Dock),
                ShellProgram::Legacy(ShellComponent::Panel),
            ],
            Self::Unified(owner) => vec![ShellProgram::Unified(owner)],
        }
    }
}
impl ShellProgram {
    fn name(&self) -> &'static str {
        match self {
            Self::Legacy(ShellComponent::Dock) => "lawn-dock",
            Self::Legacy(ShellComponent::Panel) => "lawn-panel",
            Self::Unified(_) => "lawn-shell",
        }
    }
    fn arguments(&self) -> &'static [&'static str] {
        match self {
            Self::Legacy(ShellComponent::Dock) => &["--dock"],
            Self::Legacy(ShellComponent::Panel) => &["--panel"],
            Self::Unified(_) => &[],
        }
    }
    fn target(&self) -> SupervisedTarget {
        match self {
            Self::Legacy(component) => SupervisedTarget::Component(*component),
            Self::Unified(_) => SupervisedTarget::Unified,
        }
    }
    // Checked both when planning and before each actual spawn/restart.
    // A current local owner is necessary, not a role grant or readiness.
    fn supports_route(
        &self,
        connections: Option<&SupervisedShellConnections<ProtocolState>>,
    ) -> bool {
        match self {
            Self::Legacy(_) => true,
            Self::Unified(owner) => owner
                .upgrade()
                .zip(connections)
                .is_some_and(|(owner, connections)| owner.has_supervisor(connections)),
        }
    }
}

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
/// installed executable and its directory chain. A developer's user-owned
/// bindir still works as an ordinary shell client but gets no capability.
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

// Only a selected Unified component has this observer. Retention of the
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

struct Component {
    this: Weak<Self>,
    ev: Weak<EventLoop>,
    unified: Option<UnifiedOwner>,
    program: ShellProgram,
    executable: PathBuf,
    connections: Option<SupervisedShellConnections<ProtocolState>>,
    terminal_subscription: RefCell<Option<Subscription>>,
    authority: RefCell<Option<SupervisedShellLease<ProtocolState>>>,
    process: Rc<Process>,
    timer: Rc<Timer>,
    started_at: Cell<Option<Instant>>,
    failures: Cell<u32>,
    stopped: Cell<bool>,
}
impl Component {
    fn new(
        ev: &Rc<EventLoop>,
        program: ShellProgram,
        executable: PathBuf,
        environment: Vec<(OsString, OsString)>,
        connections: Option<SupervisedShellConnections<ProtocolState>>,
    ) -> io::Result<Rc<Self>> {
        let unified = match &program {
            ShellProgram::Legacy(_) => None,
            ShellProgram::Unified(owner) => {
                let (session, registration, geometry_service) = owner
                    .upgrade()
                    .zip(connections.as_ref())
                    .and_then(|(owner, connections)| owner.supervisor_registration(connections))
                    .ok_or(io::ErrorKind::NotConnected)?;
                Some(UnifiedOwner {
                    session: Rc::downgrade(&session),
                    registration,
                    geometry_service,
                    geometry_subscription: Default::default(),
                    observer: Default::default(),
                    posted: Cell::new(false),
                    policy: RefCell::new(retry::Policy::new(Instant::now())),
                })
            }
        };
        let process = Process::new(ev);
        process.set_output_forwarded(true);
        process.set_oom_protection_dropped(true);
        process.set_environment(if connections.is_some() {
            supervised_environment(environment)
        } else {
            environment
        });
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: Rc::downgrade(ev),
            unified,
            program,
            executable,
            connections,
            terminal_subscription: RefCell::default(),
            authority: RefCell::default(),
            process,
            timer: Timer::new(ev),
            started_at: None.into(),
            failures: 0.into(),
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
        let Some(unified) = self.unified.as_ref() else {
            return retry::Gate::Terminal;
        };
        let Some(session) = unified.session.upgrade() else {
            return retry::Gate::Terminal;
        };
        let ShellProgram::Unified(owner) = &self.program else {
            return retry::Gate::Terminal;
        };
        let same_owner = owner
            .upgrade()
            .zip(self.connections.as_ref())
            .and_then(|(owner, connections)| owner.supervised_session(connections))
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
        let Some(unified) = self.unified.as_ref() else {
            return;
        };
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
        if let Some(unified) = self.unified.as_ref() {
            unified.geometry_subscription.take();
            if let Some((session, id)) = unified.session.upgrade().zip(unified.observer.take()) {
                session.remove_observer(id);
            }
            unified.policy.borrow_mut().stop();
        }
    }

    fn session_changed(&self) {
        let Some(unified) = self.unified.as_ref().filter(|_| !self.stopped.get()) else {
            return;
        };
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
                if let Some(unified) = this.unified.as_ref() {
                    unified.posted.set(false);
                }
                // Existing native session and DisplayConfig observers finish
                // the actual transition before fresh admission is sampled.
                this.start();
            }
        });
    }

    fn revoke_child(&self) {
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
        if gate == retry::Gate::Inactive
            && let Some(unified) = self.unified.as_ref()
        {
            unified.policy.borrow_mut().inactive();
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
        if !self.process.is_running() {
            return; // its real finish callback owns the next retry
        }
        self.process.terminate();
        // Keep the real finished callback. It advances the pending policy
        // only after the original direct child's actual bounded reap; never
        // start a replacement while this Process still owns it.
        self.finish_stop();
        if self.process.is_running() {
            // Failure to reap the exact old child cannot authorize another
            // one. Escalate only through the existing permanent stop path.
            self.terminal_unified();
        }
    }

    fn terminal_unified(&self) {
        if self.stopped.get() {
            return;
        }
        warn("Unable to continue lawn-shell on the original supervised native owner");
        self.begin_stop(); // authority first, then signal the exact child
        self.finish_stop(); // the original bounded direct-child reap
    }

    fn start(&self) {
        if self.stopped.get() {
            return;
        }
        if let Some(unified) = self.unified.as_ref() {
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
        } else if self.process.is_running() || self.timer.is_active() {
            return;
        }
        self.started_at.set(Some(Instant::now()));
        match self.start_child() {
            Ok(()) => {}
            Err(StartChildError::Deferred) => {
                self.started_at.take();
                if self.unified_gate() == retry::Gate::Terminal {
                    self.terminal_unified();
                } else if let Some(unified) = self.unified.as_ref() {
                    // No direct child existed: wait for a real activity or
                    // settled geometry notification, not a speculative
                    // restart timer or a fresh crash-budget charge.
                    unified.policy.borrow_mut().defer_unstarted(Instant::now());
                }
            }
            Err(StartChildError::Failed(error)) => {
                warn(&format!("Cannot start {}: {error}", self.program.name()));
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
    fn start_child(&self) -> Result<(), StartChildError> {
        if self.unified.is_some()
            && (self.unified_gate() != retry::Gate::Active
                || !self.program.supports_route(self.connections.as_ref()))
        {
            return Err(StartChildError::Deferred);
        }
        if !self.program.supports_route(self.connections.as_ref()) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let name = self.program.name();
        let arguments = self.program.arguments();
        let Some(connections) = self.connections.as_ref() else {
            return self
                .process
                .start(&self.executable, arguments)
                .map_err(Into::into);
        };
        if !trusted_binary(&self.executable, name) {
            return Err(
                io::Error::new(io::ErrorKind::PermissionDenied, "shell install changed").into(),
            );
        }
        let (peer, lease) = connections.create_for(self.program.target())?;
        if self.unified.is_some()
            && (self.unified_gate() != retry::Gate::Active
                || !self.program.supports_route(self.connections.as_ref()))
        {
            // No Process exists and the pending private lease is dropped.
            return Err(StartChildError::Deferred);
        }
        let started = self
            .process
            .set_inherited_fd(Some(peer.as_fd()))
            .and_then(|_| self.process.start(&self.executable, arguments));
        // The Toolkit owns a CLOEXEC duplicate. Closing both parent copies
        // is essential: only the actual supervised child's peer may survive.
        let _ = self.process.set_inherited_fd(None);
        drop(peer);
        started?;
        let pid = self.process.pid().ok_or(io::ErrorKind::NotConnected)?;
        // If the session changed during the verified spawn, never activate
        // the child on a closed or retired owner. The existing caller kills
        // the unadmitted exact child and waits for its actual reap.
        if self.unified.is_some()
            && (self.unified_gate() != retry::Gate::Active
                || !self.program.supports_route(self.connections.as_ref()))
        {
            return Err(io::ErrorKind::NotConnected.into());
        }
        lease.activate(pid)?;
        if let ShellProgram::Unified(owner) = &self.program {
            let owner = owner.upgrade().ok_or(io::ErrorKind::NotConnected)?;
            lease.install_passive_availability(&owner, connections)?;
            let weak = self.this.clone();
            let terminal = lease
                .on_passive_terminal(move |event| {
                    if let Some(this) = weak.upgrade() {
                        this.passive_terminal(event);
                    }
                })
                .ok_or(io::ErrorKind::NotConnected)?;
            self.terminal_subscription.replace(Some(terminal));
        }
        self.authority.replace(Some(lease));
        Ok(())
    }
    fn ended(&self, code: i32, signal: bool) {
        self.revoke_child();
        let uptime = self.started_at.take();
        if self.stopped.get() {
            return;
        }
        if let Some(unified) = self.unified.as_ref() {
            let decision = unified.policy.borrow_mut().ended(
                self.unified_gate(),
                uptime.is_some_and(|since| since.elapsed() >= STABLE_UPTIME),
                Instant::now(),
            );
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
            return;
        }
        if uptime.is_some_and(|since| since.elapsed() >= STABLE_UPTIME) {
            self.failures.set(0);
        }
        let attempts = self.failures.get().saturating_add(1);
        self.failures.set(attempts);
        if let Some(delay) = retry_delay(attempts) {
            warn(&format!(
                "{} exited ({code}, signaled={signal}); restarting in {}s",
                self.program.name(),
                delay.as_secs()
            ));
            if let Err(error) = self.timer.start_with(delay) {
                warn(&format!(
                    "Cannot schedule {} restart: {error}",
                    self.program.name()
                ));
            }
        } else {
            warn(&format!(
                "{} unavailable after repeated startup failures",
                self.program.name()
            ));
        }
    }
    fn begin_stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.timer.stop();
        self.remove_unified_observer();
        self.revoke_child(); // revoke before signaling the child
        self.process.on_finished(|_, _, _| {});
        if self.process.is_running() {
            self.process.terminate();
        }
    }
    fn finish_stop(&self) {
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

/// No compulsory executable or failure on an absent optional package.
/// Startup is posted after the named listener is available so the source
/// compositor readiness byte does not depend on optional GPUI clients.
#[derive(Default)]
pub struct ExternalShell {
    connections: RefCell<Option<SupervisedShellConnections<ProtocolState>>>,
    components: RefCell<Vec<Rc<Component>>>,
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
    #[cfg(feature = "unified-shell-candidate")]
    pub(super) fn candidate_original_session(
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
    #[cfg(feature = "unified-shell-candidate")]
    pub(super) fn candidate_current_publisher(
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

    fn unified_startup_prerequisites(
        &self,
        bindir: &Path,
        owner: Option<&Rc<PassiveShellSession>>,
    ) -> UnifiedStartupPrerequisites {
        let Some(executable) = installed(bindir, "lawn-shell") else {
            return UnifiedStartupPrerequisites::ProgramUnavailable;
        };
        if !trusted_bindir(bindir) || !trusted_binary(&executable, "lawn-shell") {
            return UnifiedStartupPrerequisites::InstallationUnverified;
        }
        let Some(owner) = owner else {
            return UnifiedStartupPrerequisites::NativeOwnerUnavailable;
        };
        if !self
            .connections
            .borrow()
            .as_ref()
            .is_some_and(|connections| owner.has_supervisor(connections))
        {
            return UnifiedStartupPrerequisites::SupervisorUnavailable;
        }
        UnifiedStartupPrerequisites::PreliminaryRoutePresent
    }

    pub(super) fn log_separate_startup(
        &self,
        bindir: &Path,
        owner: Option<&Rc<PassiveShellSession>>,
    ) {
        let diagnostic = self
            .unified_startup_prerequisites(bindir, owner)
            .diagnostic();
        cf_wayland().log(LogLevel::Info, |log| {
            log.append(&diagnostic);
        });
    }

    pub fn plan_start(
        self: &Rc<Self>,
        ev: &Rc<EventLoop>,
        bindir: &Path,
        environment: Vec<(OsString, OsString)>,
    ) {
        let _ = self.plan_start_mode(ShellLaunchMode::Separate, ev, bindir, environment);
    }

    pub(super) fn plan_start_mode(
        self: &Rc<Self>,
        mode: ShellLaunchMode,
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
        let mut components = Vec::new();
        for program in mode.programs() {
            let name = program.name();
            if let Some(executable) = installed(bindir, name) {
                let connections = self
                    .connections
                    .borrow()
                    .as_ref()
                    .filter(|_| trusted_bindir(bindir) && trusted_binary(&executable, name))
                    .cloned();
                // The unified program is never started as an ordinary client.
                // Preflight failure commits nothing. Only the session owner
                // may explicitly choose another plan, never this code.
                if !program.supports_route(connections.as_ref()) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "lawn-shell has no verified installed supervisor route",
                    ));
                }
                if connections.is_none() && self.connections.borrow().is_some() {
                    warn(&format!(
                        "{name} is not a trusted system installation; ordinary Wayland only"
                    ));
                }
                components.push(Component::new(
                    ev,
                    program,
                    executable,
                    environment.clone(),
                    connections,
                )?);
            } else if matches!(program, ShellProgram::Unified(_)) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "lawn-shell not installed",
                ));
            }
        }
        self.planned.set(true);
        self.components.replace(components);
        // Register only the accepted plan; the SessionController retains
        // weak observers. Its synchronous seed queues (not starts) Unified.
        for component in self.components.borrow().iter() {
            component.observe_unified_session();
        }
        let weak: Weak<Self> = Rc::downgrade(self);
        ev.post(move |_| {
            if let Some(this) = weak.upgrade().filter(|this| !this.stopped.get()) {
                for component in this.components.borrow().iter() {
                    component.start();
                }
            }
        });
        Ok(())
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.connections.take();
        let components = self.components.take();
        // Revoke restarts and signal every direct child before bounded waits.
        for component in &components {
            component.begin_stop();
        }
        for component in &components {
            component.finish_stop();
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
    use std::{fs, os::unix::fs::PermissionsExt, thread};
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn unified_startup_diagnoses_missing_and_unverified_installations() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-diagnostics-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        // This directory cannot qualify as a trusted installation even
        // when the test happens to run as root.
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o770)).unwrap();
        let shell = ExternalShell::default();
        assert_eq!(
            shell.unified_startup_prerequisites(&root.0, None),
            UnifiedStartupPrerequisites::ProgramUnavailable
        );
        let path = root.0.join("lawn-shell");
        fs::write(&path, b"not a program").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            shell.unified_startup_prerequisites(&root.0, None),
            UnifiedStartupPrerequisites::InstallationUnverified
        );
        assert!(!shell.planned.get());
        assert!(shell.components.borrow().is_empty());
    }

    #[test]
    fn unified_startup_diagnostic_never_claims_qualification() {
        for observation in [
            UnifiedStartupPrerequisites::ProgramUnavailable,
            UnifiedStartupPrerequisites::InstallationUnverified,
            UnifiedStartupPrerequisites::NativeOwnerUnavailable,
            UnifiedStartupPrerequisites::SupervisorUnavailable,
            UnifiedStartupPrerequisites::PreliminaryRoutePresent,
        ] {
            let line = observation.diagnostic();
            assert!(line.contains("separate lawn-dock/lawn-panel"));
            assert!(line.contains("unified lawn-shell not selected"));
            assert!(line.contains("unified role manager is not exposed"));
            assert!(line.contains(observation.status()));
        }
    }

    #[test]
    fn selected_plan_binds_argv_and_identity_to_the_same_executable() {
        let separate = ShellLaunchMode::Separate.programs();
        let description = |p: &ShellProgram| (p.name(), p.arguments(), p.target());
        assert_eq!(
            separate.iter().map(description).collect::<Vec<_>>(),
            [
                (
                    "lawn-dock",
                    &["--dock"][..],
                    SupervisedTarget::Component(ShellComponent::Dock)
                ),
                (
                    "lawn-panel",
                    &["--panel"][..],
                    SupervisedTarget::Component(ShellComponent::Panel)
                ),
            ]
        );
        let unified = ShellLaunchMode::Unified(Weak::new()).programs();
        assert_eq!(
            unified.iter().map(description).collect::<Vec<_>>(),
            [("lawn-shell", &[][..], SupervisedTarget::Unified),]
        );
        assert!(!unified[0].supports_route(None));
    }

    #[test]
    fn missing_unified_owner_neither_plans_an_ordinary_shell_nor_falls_back() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-unified-plan-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        for name in ["lawn-shell", "lawn-dock", "lawn-panel"] {
            let path = root.0.join(name);
            fs::write(&path, b"not a program").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let ev = EventLoop::new().unwrap();
        let shell = Rc::new(ExternalShell::default());
        let unified =
            || shell.plan_start_mode(ShellLaunchMode::Unified(Weak::new()), &ev, &root.0, vec![]);
        assert_eq!(
            unified().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!shell.planned.get());
        assert!(shell.components.borrow().is_empty());
        // Explicit recovery before a single child is posted. Once one plan
        // is committed, a second plan cannot start alongside it.
        shell
            .plan_start_mode(ShellLaunchMode::Separate, &ev, &root.0, vec![])
            .unwrap();
        assert_eq!(shell.components.borrow().len(), 2);
        assert_eq!(unified().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        shell.stop();
    }

    #[test]
    fn optional_components_use_only_installed_executable_and_bounded_retry() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-discovery-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        assert!(installed(&root.0, "lawn-dock").is_none());
        fs::write(root.0.join("lawn-panel"), b"not executable").unwrap();
        fs::set_permissions(root.0.join("lawn-panel"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(installed(&root.0, "lawn-panel").is_none());
        assert!(installed(Path::new("."), "lawn-panel").is_none());
        assert!(!trusted_bindir(&root.0));
        assert!(!trusted_binary(&root.0.join("lawn-panel"), "lawn-panel"));
        assert_eq!(retry_delay(1), Some(Duration::from_secs(1)));
        assert_eq!(retry_delay(MAX_FAILURES), Some(Duration::from_secs(8)));
        assert_eq!(retry_delay(MAX_FAILURES + 1), None);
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
    #[test]
    fn owned_child_gets_exact_environment_and_argument_then_stops_without_restart() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-process-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        let child = root.0.join("lawn-dock");
        let observed = root.0.join("observed");
        fs::write(&child, b"#!/bin/sh\nprintf '%s|%s|%s|%s' \"$1\" \"$WAYLAND_DISPLAY\" \"${DISPLAY-unset}\" \"${WAYLAND_SOCKET-unset}\" > \"$OBSERVED\"\nexec /bin/sleep 60\n").unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
        let ev = EventLoop::new().unwrap();
        let shell = Rc::new(ExternalShell::default());
        shell.plan_start(
            &ev,
            &root.0,
            vec![
                ("WAYLAND_DISPLAY".into(), "private-lawn".into()),
                ("OBSERVED".into(), observed.clone().into_os_string()),
            ],
        );
        // Optional start is truly deferred.
        assert!(!observed.exists());
        let deadline = Instant::now() + Duration::from_secs(4);
        while !observed.is_file() || fs::read(&observed).unwrap_or_default().is_empty() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            fs::read_to_string(&observed).unwrap(),
            "--dock|private-lawn|unset|unset"
        );
        let component = shell.components.borrow().first().unwrap().clone();
        assert!(component.process.is_running());
        shell.stop();
        assert!(!component.process.is_running());
        assert!(!component.timer.is_active());
        shell.plan_start(&ev, &root.0, vec![]);
        ev.dispatch().unwrap();
        assert!(!component.process.is_running());
    }

    #[test]
    fn unexpected_exit_restarts_once_and_shutdown_cancels_deferred_start() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-restart-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        let child = root.0.join("lawn-panel");
        let marker = root.0.join("marker");
        fs::write(
            &child,
            br#"#!/bin/sh
if [ ! -e "$MARKER" ]; then
    printf first > "$MARKER"
    exit 9
fi
printf second > "$MARKER"
exec /bin/sleep 60
"#,
        )
        .unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
        let ev = EventLoop::new().unwrap();
        let env = vec![
            ("WAYLAND_DISPLAY".into(), "test-lawn".into()),
            ("MARKER".into(), marker.clone().into_os_string()),
        ];
        let cancelled = Rc::new(ExternalShell::default());
        cancelled.plan_start(&ev, &root.0, env.clone());
        cancelled.stop();
        ev.dispatch().unwrap();
        assert!(
            !marker.exists(),
            "a cancelled start must never create a child"
        );
        let shell = Rc::new(ExternalShell::default());
        shell.plan_start(&ev, &root.0, env);
        let deadline = Instant::now() + Duration::from_secs(4);
        while fs::read_to_string(&marker).unwrap_or_default() != "second" {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let component = shell.components.borrow().first().unwrap().clone();
        assert_eq!(component.failures.get(), 1);
        assert!(component.process.is_running());
        shell.stop();
        assert!(!component.process.is_running());
        assert!(!component.timer.is_active());
    }
}
