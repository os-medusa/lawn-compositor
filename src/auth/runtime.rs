// SPDX-License-Identifier: BSD-3-Clause
//! Compositor-owned authentication scene and input lifetime. The Wayland
//! clients cannot create these nodes, supply verdicts, or read the editor.
use super::{
    auth_backend::AuthBackend,
    auth_controller::{AccountSource, AuthController, Event, Mode},
    auth_view::AuthScreen,
    auth_view::password_field::Submission,
    greetd_backend::event_loop::GreetdLoopBackend,
    login_accounts::{AccountMetadata, CatalogPaths, LoginAccounts},
    pam_backend::{PamHelper, event_loop::PamLoopBackend, native_helper::NativePasswordHelper},
    secret::{Secret, wipe},
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    decoration::text::TextRenderer,
    input::{
        evdev_codes,
        event_sink::EventSink,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        types::Timestamp,
    },
    render::{
        renderer::{Color, Renderer},
        texture::PixelFormat,
    },
    scene::{
        node::{Content, Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
    },
    session::{
        secure_container::SecureContainer,
        session_controller::{AuthAuthority, SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, PointF, Rect},
    i18n::tr,
    locale::{DateTime, Locale},
    signal::Subscription,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    fs, io,
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};
use xkbcommon::xkb::{self, keysyms::*};

const MAX_SECRET: usize = 4096;

struct Editor {
    bytes: Box<[u8; MAX_SECRET]>,
    len: usize,
}
impl Default for Editor {
    fn default() -> Self {
        Self {
            bytes: Box::new([0; MAX_SECRET]),
            len: 0,
        }
    }
}
impl Editor {
    fn push(&mut self, character: char) {
        if character.is_control() || character == '\0' {
            return;
        }
        let mut encoded = [0u8; 4];
        let len = character.encode_utf8(&mut encoded).len();
        if self.len + len <= MAX_SECRET {
            self.bytes[self.len..self.len + len].copy_from_slice(&encoded[..len]);
            self.len += len;
        }
        wipe(&mut encoded);
    }
    fn backspace(&mut self) {
        if self.len == 0 {
            return;
        }
        let old = self.len;
        self.len -= 1;
        while self.len > 0 && self.bytes[self.len] & 0xc0 == 0x80 {
            self.len -= 1;
        }
        wipe(&mut self.bytes[self.len..old]);
    }
    fn clear(&mut self) {
        wipe(&mut self.bytes[..self.len]);
        self.len = 0;
    }
    fn take(&mut self) -> Secret {
        let result = Secret::from_bytes(&self.bytes[..self.len]);
        self.clear();
        result
    }
    fn masked(&self) -> String {
        let count = std::str::from_utf8(&self.bytes[..self.len]).map_or(0, |s| s.chars().count());
        let mut display = "•".repeat(count.min(24));
        if count > 24 {
            display.push('…');
        }
        display
    }
}
impl Drop for Editor {
    fn drop(&mut self) {
        self.clear();
    }
}

struct Cycle {
    generation: u64,
    controller: Rc<AuthController>,
    screen: Rc<AuthScreen>,
    _subscription: Subscription,
}

type BackendFactory = Rc<dyn Fn() -> Rc<dyn AuthBackend>>;
#[derive(Clone, Copy, PartialEq, Eq)]
struct RepeatKey {
    code: u32,
    generation: u64,
    epoch: u64,
}
pub struct AuthRuntime {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    session: Rc<SessionController>,
    tree: SurfaceDispatcher,
    seat: Rc<Seat>,
    secure: Rc<SecureContainer>,
    mode: Mode,
    backend: BackendFactory,
    accounts: Rc<dyn AccountSource>,
    login_started: Option<Rc<dyn Fn()>>,
    authority: RefCell<Option<AuthAuthority>>,
    observer: Cell<Option<SessionObserverId>>,
    seat_observer: Cell<Option<SeatObserverId>>,
    generation: Cell<u64>,
    repeat_timer: Rc<Timer>,
    repeat_key: Cell<Option<RepeatKey>>,
    clock_timer: Rc<Timer>,
    clock_format: Cell<Option<bool>>,
    clock_labels: RefCell<Option<(String, String)>>,
    cycle: RefCell<Option<Cycle>>,
    editor: RefCell<Editor>,
    compose: RefCell<Option<xkb::compose::State>>,
    manual_user: Cell<bool>,
    user_text: RefCell<String>,
    panels: RefCell<Vec<NodeRef>>,
    text: TextRenderer,
    stopped: Cell<bool>,
    login_finished: Cell<bool>,
}

fn public_accounts(current: String) -> Rc<LoginAccounts> {
    // Public local catalog only; authentication always resolves the real UID
    // in the helper or asks greetd for the explicitly chosen username.
    let entries = fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let login = fields.next()?.to_owned();
            fields.next()?; // never inspect or retain the password placeholder
            let uid = fields.next()?.parse().ok()?;
            fields.next()?; // gid
            let gecos = fields.next()?.to_owned();
            let home = fields.next()?.into();
            let shell = fields.next()?.to_owned();
            Some(AccountMetadata {
                uid,
                login,
                gecos,
                home,
                shell,
            })
        })
        .collect();
    Rc::new(LoginAccounts::new(
        current,
        entries,
        CatalogPaths::default(),
    ))
}

fn connect_greetd(path: &Path) -> io::Result<UnixStream> {
    if !path.is_absolute() || !fs::metadata(path)?.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid GREETD_SOCK",
        ));
    }
    use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    // An overloaded/unavailable daemon must fail closed rather than blocking
    // the compositor thread on connection establishment.
    let fd = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    net::connect(&fd, &SocketAddrUnix::new(path)?)?;
    let stream = UnixStream::from(fd);
    let credentials = net::sockopt::socket_peercred(&stream)?;
    if credentials.uid.as_raw() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "greetd peer is not root",
        ));
    }
    Ok(stream)
}

fn compose_state() -> Option<xkb::compose::State> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "C.UTF-8".into());
    let table =
        xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS)
            .ok()
            .or_else(|| {
                xkb::compose::Table::new_from_locale(
                    &context,
                    std::ffi::OsStr::new("C.UTF-8"),
                    xkb::compose::COMPILE_NO_FLAGS,
                )
                .ok()
            })?;
    Some(xkb::compose::State::new(
        &table,
        xkb::compose::STATE_NO_FLAGS,
    ))
}

impl AuthRuntime {
    pub fn attach_lock(
        ev: &Rc<EventLoop>,
        session: &Rc<SessionController>,
        tree: SurfaceDispatcher,
        seat: &Rc<Seat>,
    ) -> io::Result<Rc<Self>> {
        let verified = NativePasswordHelper::verified()?;
        let accounts: Rc<dyn AccountSource> = public_accounts(verified.current_user());
        let backend = {
            let ev = ev.clone();
            Rc::new(move || -> Rc<dyn AuthBackend> {
                PamLoopBackend::new(&ev, Box::new(NativePasswordHelper))
            })
        };
        Self::attach(ev, session, tree, seat, Mode::Lock, backend, accounts, None)
    }

    pub fn attach_login(
        ev: &Rc<EventLoop>,
        session: &Rc<SessionController>,
        tree: SurfaceDispatcher,
        seat: &Rc<Seat>,
        on_session_started: Rc<dyn Fn()>,
    ) -> io::Result<Rc<Self>> {
        let path: PathBuf = std::env::var_os("GREETD_SOCK")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "GREETD_SOCK is missing"))?
            .into();
        let socket = connect_greetd(&path)?;
        let initial = RefCell::new(Some(socket));
        let accounts = public_accounts(String::new());
        if accounts.sessions().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "No installed Wayland login session",
            ));
        }
        let backend: Rc<dyn AuthBackend> =
            GreetdLoopBackend::new(ev.clone(), accounts.last_login_user(), move || {
                if let Some(socket) = initial.take() {
                    Ok(socket)
                } else {
                    connect_greetd(&path)
                }
            });
        let make: BackendFactory = Rc::new(move || backend.clone());
        Self::attach(
            ev,
            session,
            tree,
            seat,
            Mode::Login,
            make,
            accounts,
            Some(on_session_started),
        )
    }

    fn attach(
        ev: &Rc<EventLoop>,
        session: &Rc<SessionController>,
        tree: SurfaceDispatcher,
        seat: &Rc<Seat>,
        mode: Mode,
        backend: BackendFactory,
        accounts: Rc<dyn AccountSource>,
        login_started: Option<Rc<dyn Fn()>>,
    ) -> io::Result<Rc<Self>> {
        if (mode == Mode::Login && session.state() != SessionState::Login)
            || (mode == Mode::Lock
                && !matches!(session.state(), SessionState::Active | SessionState::Locked))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let secure = session
            .secure_container()
            .ok_or(io::ErrorKind::NotConnected)?;
        if !secure.auth_container().is_alive() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let text = TextRenderer::new();
        if !text.available() || text.text_size("Authentication", 18).is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Native auth text renderer unavailable",
            ));
        }
        let timer = Timer::new(ev);
        timer.set_single_shot(true);
        let clock_timer = Timer::new(ev);
        clock_timer.set_single_shot(true);
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            session: session.clone(),
            tree,
            seat: seat.clone(),
            secure,
            mode,
            backend,
            accounts,
            login_started,
            authority: RefCell::default(),
            observer: Cell::new(None),
            seat_observer: Cell::new(None),
            generation: Cell::new(0),
            repeat_timer: timer.clone(),
            repeat_key: Cell::new(None),
            clock_timer: clock_timer.clone(),
            clock_format: Cell::new(None),
            clock_labels: RefCell::default(),
            cycle: RefCell::default(),
            editor: RefCell::default(),
            compose: RefCell::new(compose_state()),
            manual_user: Cell::new(false),
            user_text: RefCell::default(),
            panels: RefCell::default(),
            text,
            stopped: Cell::new(false),
            login_finished: Cell::new(false),
        });
        let weak = Rc::downgrade(&this);
        timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.repeat_timeout();
            }
        });
        let weak = Rc::downgrade(&this);
        clock_timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh_clock();
            }
        });
        let input: Rc<dyn EventSink> = this.clone();
        let authority = session.install_auth_owner(&input, mode == Mode::Lock)?;
        this.authority.replace(Some(authority));
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer.set(Some(session.add_observer(&observer)));
        let observer: Rc<dyn SeatObserver> = this.clone();
        this.seat_observer.set(Some(seat.add_observer(&observer)));
        Ok(this)
    }

    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.clear_editor();
        self.stop_clock();
        self.user_text.borrow_mut().clear();
        self.cycle.take();
        self.clear_panels();
        if let Some(id) = self.observer.take() {
            self.session.remove_observer(id);
        }
        if let Some(id) = self.seat_observer.take() {
            self.seat.remove_observer(id);
        }
        if let Some(authority) = self.authority.take() {
            self.session.uninstall_auth_owner(&authority);
        }
    }

    fn clear_editor(&self) {
        self.stop_key_repeat();
        self.editor.borrow_mut().clear();
        if let Some(compose) = self.compose.borrow_mut().as_mut() {
            compose.reset();
        }
    }
    fn compose_symbol(&self, raw: u32) -> Option<u32> {
        use xkb::compose::Status;
        let mut compose = self.compose.borrow_mut();
        let Some(compose) = compose.as_mut() else {
            return Some(raw);
        };
        compose.feed(xkb::Keysym::new(raw));
        match compose.status() {
            Status::Composing => None,
            Status::Composed => {
                let sym = compose.keysym().map(|sym| sym.raw());
                compose.reset();
                sym
            }
            Status::Cancelled => {
                compose.reset();
                None
            }
            Status::Nothing => Some(raw),
        }
    }
    fn clear_panels(&self) {
        for node in self.panels.take() {
            self.secure
                .auth_container()
                .with(|parent| parent.remove_child(&node));
        }
    }
    fn rebuild_panels(&self) {
        self.clear_panels();
        if self.stopped.get() || !self.session.is_blocked() || self.cycle.borrow().is_none() {
            return;
        }
        let mut seen = BTreeSet::new();
        for output in self.secure.outputs() {
            let b = output.bounds;
            if b.is_empty() || !seen.insert((b.x(), b.y(), b.width(), b.height())) {
                continue;
            }
            let node = Node::with_behavior(
                "trusted-auth-panel",
                Rc::new(PanelNode {
                    owner: self.this.clone(),
                }),
            );
            let child = self
                .secure
                .auth_container()
                .with(|parent| parent.add_child(node).ok())
                .flatten();
            if let Some(child) = child {
                child.with(|n| {
                    n.set_geometry(b);
                    n.set_excluded_from_capture(true);
                });
                self.panels.borrow_mut().push(child);
            }
        }
    }
    fn dirty(&self) {
        for child in self.panels.borrow().iter() {
            child.with(NodeView::notify_changed);
        }
    }
    fn stop_clock(&self) {
        self.clock_timer.stop();
        self.clock_labels.take();
    }
    fn update_clock_format(&self, controller: &AuthController) {
        // Like the source greeter, honor the selected account's saved format,
        // never using a typed username as a pathname.
        let format = if self.mode == Mode::Login && !controller.types_user_name() {
            self.accounts.clock_format(&controller.user_name())
        } else {
            None
        };
        self.clock_format.set(format);
    }
    fn refresh_clock(&self) {
        // Resample CLOCK_REALTIME, not elapsed monotonic timer time. Suspend
        // can span days and localtime also accounts for timezone/DST changes.
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
        let mut local = DateTime::from_seconds_since_epoch(now.tv_sec);
        local.time.millisecond = (now.tv_nsec / 1_000_000) as i32;
        self.refresh_clock_at(local);
    }
    fn refresh_clock_at(&self, local: DateTime) {
        if self.stopped.get()
            || !self.session.is_blocked()
            || self.session.is_sleeping()
            || !self.session.seat_active()
        {
            self.stop_clock();
            return;
        }
        let locale = Locale::system();
        let tick = {
            let cycle = self.cycle.borrow();
            let Some(cycle) = cycle.as_ref() else {
                self.stop_clock();
                return;
            };
            cycle.screen.tick(
                local.date,
                local.time,
                self.clock_format.get(),
                locale.uses_twenty_four_hour_time(),
            )
        };
        let labels = (
            locale.format_date_pattern(tick.date, tick.date_pattern),
            locale.format_time_pattern(tick.time, tick.time_pattern),
        );
        if self.clock_labels.borrow().as_ref() != Some(&labels) {
            self.clock_labels.replace(Some(labels));
            self.dirty();
        }
        // A single wake just beyond the next wall-clock minute, never
        // continuous rendering. A session resume independently rearms it.
        if let Some(delay) = tick.next_tick {
            let _ = self.clock_timer.start_with(delay);
        } else {
            self.stop_clock();
        }
    }
    fn controller(&self) -> Option<Rc<AuthController>> {
        self.cycle.borrow().as_ref().map(|c| c.controller.clone())
    }
    fn begin_cycle(&self) {
        self.clear_editor();
        self.stop_clock();
        self.user_text.borrow_mut().clear();
        self.cycle.take();
        let generation = self
            .generation
            .get()
            .checked_add(1)
            .expect("auth cycle identity exhausted");
        self.generation.set(generation);
        let controller = AuthController::new(self.mode, (self.backend)(), self.accounts.clone());
        let screen = AuthScreen::new(controller.clone());
        screen.set_blocked(true);
        self.manual_user.set(controller.types_user_name());
        if self.manual_user.get() {
            self.user_text.replace(controller.user_name());
        }
        let weak = self.this.clone();
        let subscription = controller.subscribe(move |event| {
            if let Some(this) = weak.upgrade() {
                this.backend_event(generation, event);
            }
        });
        self.cycle.replace(Some(Cycle {
            generation,
            controller: controller.clone(),
            screen,
            _subscription: subscription,
        }));
        self.rebuild_panels();
        self.update_clock_format(&controller);
        self.refresh_clock();
        controller.set_sleeping(self.session.is_sleeping() || !self.session.seat_active());
        // Do not offer credentials until a physical lock is acknowledged.
        if self.mode == Mode::Login || self.session.state() == SessionState::Locked {
            controller.start();
        }
    }
    fn backend_event(&self, generation: u64, event: Event) {
        if self.stopped.get()
            || self.generation.get() != generation
            || self
                .cycle
                .borrow()
                .as_ref()
                .is_none_or(|c| c.generation != generation)
        {
            return;
        }
        // Source AuthUi cancels repeat on controller state changes. A
        // repeated key must never carry from the old prompt into the next.
        if event == Event::StateChanged {
            self.stop_key_repeat();
        }
        if matches!(
            event,
            Event::AuthenticationFailed
                | Event::ConversationChanged
                | Event::AuthenticationSucceeded
                | Event::UserChanged
        ) {
            self.clear_editor();
        }
        if matches!(
            event,
            Event::ConversationChanged
                | Event::UserChanged
                | Event::SessionChanged
                | Event::AuthenticationFailed
        ) {
            // A new prompt/identity must itself be visible before we accept
            // credentials for it, even if an earlier greeter frame was shown.
            self.session.invalidate_auth_ui();
        }
        if event == Event::UserChanged {
            if let Some(controller) = self.controller() {
                self.update_clock_format(&controller);
            }
            self.refresh_clock();
        } else if event == Event::SystemWoke {
            self.refresh_clock();
        }
        self.dirty();
        if event != Event::AuthenticationSucceeded {
            return;
        }
        if self.mode == Mode::Login {
            if self.session.state() == SessionState::Login
                && !self.login_finished.replace(true)
                && let Some(started) = self.login_started.clone()
            {
                // greetd's final StartSession ACK is already received. Exit
                // the blocked greeter; never turn this process into the desktop.
                self.ev.post(move |_| started());
            }
            return;
        }
        let weak = self.this.clone();
        self.tree.mutate_when_idle(move |tree| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.stopped.get()
                || this.generation.get() != generation
                || this.session.is_sleeping()
                || !this.session.seat_active()
                || !this.controller().is_some_and(|c| c.succeeded())
            {
                return;
            }
            if let Some(authority) = this.authority.borrow().as_ref() {
                this.session.authenticated_unlock_in_tree(tree, authority);
            }
        });
    }
    fn input_allowed(&self) -> bool {
        !self.stopped.get()
            && !self.session.is_sleeping()
            && !self.login_finished.get()
            && match (self.mode, self.session.state()) {
                (Mode::Lock, SessionState::Locked) | (Mode::Login, SessionState::Login) => {
                    self.session.auth_ui_presented()
                }
                _ => false,
            }
    }
    fn submit(&self) {
        self.stop_key_repeat();
        if !self.input_allowed() {
            return;
        }
        let Some(controller) = self.controller() else {
            return;
        };
        if self.mode == Mode::Login && self.manual_user.get() && !controller.busy() {
            let name = self.user_text.borrow().trim().to_owned();
            if name.is_empty() {
                return;
            }
            controller.set_user_name(&name);
            self.manual_user.set(false);
            self.session.invalidate_auth_ui();
            self.dirty();
            return;
        }
        if self.mode == Mode::Login && controller.session_index().is_none() {
            return; // never fall back to a guessed executable
        }
        let policy = self
            .cycle
            .borrow()
            .as_ref()
            .map(|c| c.screen.field_policy());
        let Some(policy) = policy else {
            return;
        };
        let empty = self.editor.borrow().len == 0;
        if policy.submission(empty) != Submission::Ignore {
            let secret = self.editor.borrow_mut().take();
            // Drop the editor borrow before backend callbacks and never send
            // the secret into a scene, clipboard, input method or logger.
            controller.authenticate_secret(secret);
        }
        self.dirty();
    }
    fn change_user(&self, other: bool) {
        let Some(c) = self.controller() else {
            return;
        };
        if self.mode != Mode::Login || c.busy() || c.succeeded() {
            return;
        }
        self.clear_editor();
        let users = c.user_logins();
        if other || users.is_empty() {
            self.manual_user.set(true);
            self.user_text.borrow_mut().clear();
        } else {
            self.manual_user.set(false);
            c.set_user_index(c.user_index().map_or(0, |i| (i + 1) % users.len()));
        }
        self.session.invalidate_auth_ui();
        self.dirty();
    }
    fn change_session(&self) {
        let Some(c) = self.controller() else {
            return;
        };
        if self.mode != Mode::Login || c.busy() || c.succeeded() {
            return;
        }
        let n = c.session_names().len();
        if n > 0 {
            c.set_session_index(c.session_index().map_or(0, |i| (i + 1) % n));
        }
        self.dirty();
    }
    fn change_login_layout(&self) {
        if self.mode != Mode::Login || !self.input_allowed() {
            return;
        }
        let (layouts, active) = {
            let tracker = self.seat.xkb_tracker();
            let Some(keymap) = tracker.shared_keymap() else {
                return;
            };
            (keymap.layouts().to_vec(), tracker.layout_name())
        };
        if layouts.len() > 1 {
            let next = layouts
                .iter()
                .position(|l| *l == active)
                .map_or(0, |i| (i + 1) % layouts.len());
            if self.seat.set_keyboard_layouts(&layouts, &layouts[next]) {
                self.dirty();
            }
        }
    }
    fn stop_key_repeat(&self) {
        self.repeat_key.set(None);
        self.repeat_timer.stop();
    }

    fn repeat_identity(&self, code: u32) -> RepeatKey {
        RepeatKey {
            code,
            generation: self.generation.get(),
            epoch: self.session.transition_epoch(),
        }
    }

    /// AuthRuntime edits only the local secure text fields. Repeating Return,
    /// session/layout selection or other commands would not be text editing
    /// and must never issue another authentication request. Read the actual
    /// Seat XKB state each time, not the text or modifiers from an old event.
    fn repeat_edit_symbol(&self, code: u32) -> Option<u32> {
        if !self.input_allowed() || !self.seat.key_repeat_settings().enabled {
            return None;
        }
        let controller = self.controller()?;
        if controller.succeeded()
            || (controller.busy() && controller.prompt().is_none())
            || (controller.interactive()
                && controller.prompt().is_none()
                && (!self.manual_user.get() || controller.busy()))
        {
            return None;
        }
        let xkb = self.seat.xkb_tracker();
        if !xkb.key_repeats(code) || xkb.modifier_active("Control") || xkb.modifier_active("Mod4") {
            return None;
        }
        let sym = xkb.keysym(code);
        (sym == KEY_BackSpace
            || char::from_u32(xkb::keysym_to_utf32(xkb::Keysym::new(sym)))
                .is_some_and(|ch| !ch.is_control()))
        .then_some(sym)
    }

    fn start_key_repeat(&self, key: RepeatKey) {
        self.stop_key_repeat();
        self.repeat_key.set(Some(key));
        if self
            .repeat_timer
            .start_with(self.seat.key_repeat_settings().delay)
            .is_err()
        {
            self.stop_key_repeat();
        }
    }

    fn repeat_timeout(&self) {
        let Some(key) = self.repeat_key.get() else {
            return;
        };
        if key != self.repeat_identity(key.code)
            || !self.seat.pressed_keys().contains_key(&key.code)
        {
            self.stop_key_repeat();
            return;
        }
        let Some(sym) = self.repeat_edit_symbol(key.code) else {
            self.stop_key_repeat();
            return;
        };
        self.keysym(sym, false, false);
        if self.repeat_key.get() == Some(key) {
            // A malformed zero interval is not a busy event-loop request.
            let interval = self
                .seat
                .key_repeat_settings()
                .interval
                .max(Duration::from_millis(1));
            if self.repeat_timer.start_with(interval).is_err() {
                self.stop_key_repeat();
            }
        }
    }

    fn keysym(&self, sym: u32, control: bool, logo: bool) {
        if !self.input_allowed() {
            return;
        }
        let Some(c) = self.controller() else {
            return;
        };
        if c.succeeded() {
            return;
        }
        if sym == KEY_Escape {
            self.clear_editor();
            c.cancel_conversation();
            self.dirty();
            return;
        }
        if c.busy() && c.prompt().is_none() {
            return;
        }
        if !control && !logo && (sym == KEY_Return || sym == KEY_KP_Enter) {
            self.submit();
            return;
        }
        if !control && !logo && sym == KEY_F2 {
            self.change_user(true);
            return;
        }
        if !control && !logo && sym == KEY_F3 {
            self.change_user(false);
            return;
        }
        if !control && !logo && sym == KEY_F4 {
            self.change_session();
            return;
        }
        if !control && !logo && sym == KEY_F5 && self.mode == Mode::Login {
            self.change_login_layout();
            return;
        }
        if control || logo {
            return;
        } // no clipboard, paste, or shortcut input
        let sym = if sym == KEY_BackSpace {
            if let Some(compose) = self.compose.borrow_mut().as_mut() {
                if compose.status() == xkb::compose::Status::Composing {
                    compose.reset();
                    return;
                }
            }
            sym
        } else {
            let Some(sym) = self.compose_symbol(sym) else {
                return;
            };
            sym
        };
        if self.manual_user.get() && !c.busy() {
            let mut text = self.user_text.borrow_mut();
            if sym == KEY_BackSpace {
                text.pop();
            } else if let Some(ch) = char::from_u32(xkb::keysym_to_utf32(xkb::Keysym::new(sym)))
                && !ch.is_control()
                && text.len() + ch.len_utf8() <= 256
            {
                text.push(ch);
            }
        } else if !c.interactive() || c.prompt().is_some() {
            let mut editor = self.editor.borrow_mut();
            if sym == KEY_BackSpace {
                editor.backspace();
            } else if let Some(ch) = char::from_u32(xkb::keysym_to_utf32(xkb::Keysym::new(sym))) {
                editor.push(ch);
            }
        }
        self.dirty();
    }
}
impl SessionObserver for AuthRuntime {
    fn on_session_state_changed(&self, state: SessionState) {
        if self.stopped.get() {
            return;
        }
        self.stop_key_repeat();
        match state {
            SessionState::Login if self.mode == Mode::Login => {
                if self.cycle.borrow().is_none() {
                    self.begin_cycle();
                }
            }
            SessionState::Locking if self.mode == Mode::Lock => self.begin_cycle(),
            SessionState::Locked if self.mode == Mode::Lock => {
                if let Some(c) = self.controller() {
                    c.start();
                } else {
                    // Recovery starts blocked before a lock owner exists.
                    // Create a fresh conversation; no prior proof survives.
                    self.begin_cycle();
                }
                self.dirty();
            }
            SessionState::Active | SessionState::Unlocking => {
                self.clear_editor();
                self.stop_clock();
                self.user_text.borrow_mut().clear();
                self.cycle.take();
                self.clear_panels();
            }
            _ => {}
        }
    }
    fn on_session_outputs_changed(&self) {
        self.stop_key_repeat();
        self.rebuild_panels();
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        self.clear_editor();
        if let Some(c) = self.controller() {
            c.set_sleeping(sleeping || !self.session.seat_active());
        }
        self.refresh_clock();
        self.dirty();
    }
    fn on_session_seat_active_changed(&self, active: bool) {
        if self.stopped.get() {
            return;
        }
        self.clear_editor();
        if !active
            && self.mode == Mode::Lock
            && matches!(
                self.session.state(),
                SessionState::Locking | SessionState::Locked
            )
        {
            // A pending or posted verifier success belongs to the old VT
            // epoch. Replace the lock cycle so it cannot unlock when the
            // seat later returns, nor leave a completed verifier wedged.
            self.begin_cycle();
        } else if let Some(c) = self.controller() {
            c.set_sleeping(!active || self.session.is_sleeping());
        }
        self.refresh_clock();
        self.dirty();
    }
    fn on_auth_ui_presentation_changed(&self, presented: bool) {
        if !presented {
            self.clear_editor();
        }
        self.dirty();
    }
}
impl SeatObserver for AuthRuntime {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_keyboard_layout_updated(&self, _: &Seat) {
        self.stop_key_repeat();
        self.dirty();
    }
    fn on_keyboard_modifier_updated(&self, _: &Seat) {
        self.dirty();
    }
    fn on_key_repeat_settings_changed(&self, seat: &Seat) {
        if !seat.key_repeat_settings().enabled {
            self.stop_key_repeat();
        }
    }
}
impl EventSink for AuthRuntime {
    fn on_key(&self, _: Timestamp, code: u32, pressed: bool) -> bool {
        if !pressed {
            if self.repeat_key.get().is_some_and(|key| key.code == code) {
                self.stop_key_repeat();
            }
            return true;
        }
        let identity = self.repeat_identity(code);
        let repeatable = self.repeat_edit_symbol(code).is_some();
        let (sym, control, logo) = {
            let xkb = self.seat.xkb_tracker();
            (
                xkb.keysym(code),
                xkb.modifier_active("Control"),
                xkb.modifier_active("Mod4"),
            )
        };
        self.keysym(sym, control, logo);
        if repeatable
            && identity == self.repeat_identity(code)
            && self.repeat_edit_symbol(code).is_some()
        {
            self.start_key_repeat(identity);
        }
        true
    }
    fn on_pointer_button(
        &self,
        _: Timestamp,
        location: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        if pressed && button == evdev_codes::BTN_LEFT && self.input_allowed() {
            let hit = |r: Rect| {
                r.contains(Point::new(
                    location.x.floor() as i32,
                    location.y.floor() as i32,
                ))
            };
            for output in self.secure.outputs() {
                if !hit(output.bounds) {
                    continue;
                }
                let layout = PanelLayout::new(output.bounds);
                if hit(layout.submit) {
                    self.submit();
                } else if self.mode == Mode::Login && hit(layout.user) {
                    self.change_user(false);
                } else if self.mode == Mode::Login && hit(layout.other) {
                    self.change_user(true);
                } else if self.mode == Mode::Login && hit(layout.session) {
                    self.change_session();
                } else if self.mode == Mode::Login && hit(layout.status) {
                    self.change_login_layout();
                }
                break;
            }
        }
        true
    }
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) -> bool {
        true
    }
}
impl Drop for AuthRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy)]
struct PanelLayout {
    panel: Rect,
    title: Rect,
    user: Rect,
    other: Rect,
    session: Rect,
    field: Rect,
    message: Rect,
    submit: Rect,
    status: Rect,
}
impl PanelLayout {
    fn clock_rects(&self, bounds: Rect) -> Option<(Rect, Rect)> {
        // Preserve the trusted credential panel's geometry. On usual
        // displays the clock begins at y=56 as in AuthScreen::layout;
        // shorter outputs use only the space above the panel.
        let space = self.panel.y() - bounds.y() - 8;
        if space < 44 {
            return None;
        }
        let date_height = 28;
        let offset = (space - date_height - 112).clamp(0, 56);
        let y = bounds.y() + offset;
        let time_height = (space - offset - date_height).min(112);
        Some((
            Rect::new(bounds.x(), y, bounds.width(), date_height),
            Rect::new(bounds.x(), y + date_height, bounds.width(), time_height),
        ))
    }
    fn new(bounds: Rect) -> Self {
        let w = bounds.width().min(460).max(1);
        let h = bounds.height().min(328).max(1);
        let panel = Rect::new(
            bounds.x() + (bounds.width() - w) / 2,
            bounds.y() + (bounds.height() - h) / 2,
            w,
            h,
        );
        let inset = (w / 16).min(20);
        let row = |i: i32| {
            let y0 = panel.y() + h * i / 7;
            let y1 = panel.y() + h * (i + 1) / 7;
            Rect::new(
                panel.x() + inset,
                y0,
                (w - 2 * inset).max(1),
                (y1 - y0).max(1),
            )
        };
        let choices = row(1);
        let split = choices.width() * 3 / 4;
        Self {
            panel,
            title: row(0),
            user: Rect::new(choices.x(), choices.y(), split.max(1), choices.height()),
            other: Rect::new(
                choices.x() + split,
                choices.y(),
                (choices.width() - split).max(1),
                choices.height(),
            ),
            session: row(2),
            field: row(3),
            message: row(4),
            submit: row(5),
            status: row(6),
        }
    }
}
struct PanelNode {
    owner: Weak<AuthRuntime>,
}
fn color(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}
fn text(
    r: &mut dyn Renderer,
    text: &TextRenderer,
    label: &str,
    rect: Rect,
    pixels: i32,
    ink: Color,
) -> bool {
    if label.is_empty() || rect.width() <= 4 || rect.height() <= 4 {
        return false;
    }
    let pixels = pixels.min((rect.height() - 4).max(1));
    let density = r.state().raster_scale().clamp(1., 4.);
    let image = text.render_text(
        &text.elide_text(label, pixels, rect.width() - 4),
        pixels,
        ink,
        density,
    );
    if image.size().is_empty() || !image.bits().chunks_exact(4).any(|p| p[3] != 0) {
        return false;
    }
    let Some(texture) = r.create_owned_texture(
        image.size(),
        image.bits(),
        image.stride(),
        PixelFormat::Rgba8888,
    ) else {
        return false;
    };
    let w = (image.size().width as f64 / density).round().max(1.) as i32;
    let h = (image.size().height as f64 / density).round().max(1.) as i32;
    let target = Rect::new(
        rect.x() + (rect.width() - w) / 2,
        rect.y() + (rect.height() - h) / 2,
        w,
        h,
    );
    r.draw_texture(texture.as_ref(), target, 1.);
    true
}
impl NodeBehavior for PanelNode {
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn paint(&self, _: &NodeView, r: &mut dyn Renderer, bounds: Rect) {
        let viewport = r.state().output_context().logical_viewport;
        if !viewport.is_empty() && viewport.intersected(bounds).is_empty() {
            return; // do not let another physical output's UI affect this frame
        }
        let Some(owner) = self.owner.upgrade() else {
            r.fail_frame();
            return;
        };
        let Some(controller) = owner.controller() else {
            r.fail_frame();
            return;
        };
        let cycle = owner.cycle.borrow();
        let Some(cycle) = cycle.as_ref() else {
            r.fail_frame();
            return;
        };
        let look = cycle.screen.appearance();
        let layout = PanelLayout::new(bounds);
        let white = color(1., 1., 1., 1.);
        let subdued = color(0.78, 0.81, 0.85, 1.);
        if let Some((date, time)) = owner.clock_labels.borrow().as_ref()
            && let Some((date_rect, time_rect)) = layout.clock_rects(bounds)
        {
            // Decoration only: never use the clock as credential UI proof.
            text(r, &owner.text, date, date_rect, 20, white);
            text(r, &owner.text, time, time_rect, 84, white);
        }
        // Solid trusted panel over the shield; no client texture or input
        // method content participates in authentication.
        r.fill_rect(layout.panel, color(0.062, 0.078, 0.105, 0.98));
        let title = if owner.mode == Mode::Lock {
            tr("Unlock")
        } else {
            tr("Sign In")
        };
        let mut complete = text(r, &owner.text, &title, layout.title, 26, white);
        let user = if owner.manual_user.get() {
            owner.user_text.borrow().clone()
        } else {
            controller.display_name()
        };
        let user = if user.is_empty() {
            tr("Enter Username")
        } else {
            user
        };
        complete &= text(r, &owner.text, &user, layout.user, 18, white);
        if owner.mode == Mode::Login {
            complete &= text(r, &owner.text, &tr("Other"), layout.other, 13, subdued);
            let sessions = controller.session_names();
            if let Some(name) = controller.session_index().and_then(|i| sessions.get(i)) {
                complete &= text(r, &owner.text, name, layout.session, 15, subdued);
            } else {
                complete &= text(
                    r,
                    &owner.text,
                    &tr("No installed session"),
                    layout.session,
                    15,
                    subdued,
                );
            }
        }
        r.fill_rect(layout.field, color(0.16, 0.19, 0.24, 1.));
        let masked = owner.editor.borrow().masked();
        let field = if !masked.is_empty() {
            masked
        } else if look.prompt_visible {
            look.prompt_text
        } else {
            look.placeholder
        };
        complete &= text(r, &owner.text, &field, layout.field, 18, white);
        let message = if matches!(
            owner.session.state(),
            SessionState::Login | SessionState::Locked
        ) && !owner.session.auth_ui_presented()
        {
            tr("Preparing secure display…")
        } else if !owner.input_allowed()
            && owner.mode == Mode::Lock
            && owner.session.state() == SessionState::Locking
        {
            tr("Locking…")
        } else if controller.failed() && look.message.is_empty() {
            tr("Authentication failed")
        } else if controller.busy() && look.message.is_empty() && controller.prompt().is_none() {
            tr("Authenticating…")
        } else {
            look.message
        };
        if !message.is_empty() {
            complete &= text(
                r,
                &owner.text,
                &message,
                layout.message,
                14,
                if look.message_error {
                    color(1., 0.56, 0.5, 1.)
                } else {
                    subdued
                },
            );
        }
        r.fill_rect(layout.submit, color(0.13, 0.31, 0.56, 1.));
        let submit = if owner.manual_user.get()
            || (controller.interactive() && controller.prompt().is_none())
        {
            tr("Continue")
        } else {
            title
        };
        complete &= text(r, &owner.text, &submit, layout.submit, 18, white);
        let (layout_name, caps, has_choices) = {
            let xkb = owner.seat.xkb_tracker();
            (
                xkb.layout_name(),
                xkb.modifier_active("Lock"),
                xkb.shared_keymap().is_some_and(|k| k.layouts().len() > 1),
            )
        };
        let mut status = if layout_name.is_empty() {
            tr("Keyboard")
        } else {
            format!("{}: {}", tr("Keyboard"), layout_name)
        };
        if caps {
            status.push_str(&format!("  ·  {}", tr("Caps Lock")));
        }
        if owner.mode == Mode::Login && has_choices {
            status.push_str("  (F5)");
        }
        complete &= text(r, &owner.text, &status, layout.status, 13, subdued);
        if complete {
            r.state_mut().auth_ui_painted = true;
        } else {
            r.fail_frame();
            // No new secure display proof for a partly drawn credential UI.
            // Revoke a previous proof only once to avoid repeating invalidation
            // on every failed retry while the gate already remains closed.
            if owner.session.auth_ui_presented() {
                owner.session.invalidate_auth_ui();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        auth_backend::{AuthPrompt, BackendEvent},
        login_sessions::LoginSession,
    };
    use super::*;
    use crate::{
        core::main_loop::MainLoop,
        scene::scene::Scene,
        session::{secure_container::SecureOutput, session_controller::SessionController},
    };
    use lawn_toolkit::base::{geometry::Size, signal::Signal};

    struct Accounts;
    impl AccountSource for Accounts {
        fn current_user(&self) -> String {
            "fixture".into()
        }
        fn users(&self) -> Vec<String> {
            vec!["fixture".into()]
        }
        fn sessions(&self) -> Vec<LoginSession> {
            vec![LoginSession {
                id: "test".into(),
                name: "Test".into(),
                command: vec!["test-session".into()],
                environment: vec![],
            }]
        }
        fn remembered_session(&self, _: &str) -> String {
            "test".into()
        }
        fn display_name(&self, user: &str) -> String {
            user.into()
        }
        fn icon(&self, _: &str) -> (String, String) {
            Default::default()
        }
    }
    #[derive(Default)]
    struct Backend {
        interactive: bool,
        events: Signal<BackendEvent>,
        attempted: Cell<u32>,
        reset: Cell<u32>,
        correct: Cell<bool>,
    }
    impl AuthBackend for Backend {
        fn subscribe(&self, cb: Box<dyn Fn(BackendEvent)>) -> Subscription {
            self.events.connect(cb)
        }
        fn default_user_name(&self) -> String {
            "fixture".into()
        }
        fn start(&self) {}
        fn authenticate(&self, user: &str, secret: Secret) {
            assert_eq!(user, "fixture");
            self.attempted.set(self.attempted.get() + 1);
            if self.interactive {
                assert!(secret.is_empty());
                self.events.emit(BackendEvent::Prompted(AuthPrompt {
                    text: "Synthetic prompt".into(),
                    secret: true,
                }));
            } else {
                self.correct.set(secret.bytes() == b"xyz");
            }
        }
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn respond(&self, secret: Secret) {
            self.correct.set(secret.bytes() == b"xyz");
        }
        fn reset(&self) {
            self.reset.set(self.reset.get() + 1);
        }
        fn accept(&self) {}
    }
    pub(super) struct Fixture {
        _main: MainLoop,
        _scene: Scene,
        pub(super) session: Rc<SessionController>,
        pub(super) owner: Rc<AuthRuntime>,
        backends: Rc<RefCell<Vec<Rc<Backend>>>>,
        started: Rc<Cell<u32>>,
    }
    impl Fixture {
        pub(super) fn new(mode: Mode) -> Self {
            let initial = if mode == Mode::Login {
                SessionState::Login
            } else {
                SessionState::Active
            };
            Self::with_initial(mode, initial)
        }
        fn with_initial(mode: Mode, initial: SessionState) -> Self {
            let main = MainLoop::new().unwrap();
            let scene = Scene::default();
            let root = scene.root().add_child(Node::new("secure")).unwrap();
            let secure =
                SecureContainer::with_settings(root, main.event_loop(), "/dev/null".into());
            let session = SessionController::new(Some(secure), None, initial);
            session.set_lock_available(false);
            session.set_outputs(vec![SecureOutput {
                name: "fixture".into(),
                bounds: Rect::new(0, 0, 640, 480),
                primary: true,
                scale: 1.,
                pixel_size: Size::new(640, 480),
            }]);
            let backends = Rc::new(RefCell::new(Vec::new()));
            let make = {
                let backends = backends.clone();
                Rc::new(move || -> Rc<dyn AuthBackend> {
                    let backend = Rc::new(Backend {
                        interactive: mode == Mode::Login,
                        ..Default::default()
                    });
                    backends.borrow_mut().push(backend.clone());
                    backend
                })
            };
            let started = Rc::new(Cell::new(0));
            let on_started: Rc<dyn Fn()> = {
                let started = started.clone();
                Rc::new(move || started.set(started.get() + 1))
            };
            let owner = AuthRuntime::attach(
                main.event_loop(),
                &session,
                SurfaceDispatcher::new(main.event_loop().clone()),
                &Seat::new(),
                mode,
                make,
                Rc::new(Accounts),
                Some(on_started),
            )
            .unwrap();
            Self {
                _main: main,
                _scene: scene,
                session,
                owner,
                backends,
                started,
            }
        }
        fn enter(&self) {
            for sym in [KEY_x, KEY_y, KEY_z, KEY_Return] {
                self.owner.keysym(sym, false, false);
            }
        }
        fn acknowledge_shield(&self) {
            self.session.notify_frame_presented();
        }
    }
    #[test]
    fn recovered_lock_creates_fresh_auth_cycle_without_visible_proof() {
        let f = Fixture::with_initial(Mode::Lock, SessionState::Locked);
        assert_eq!(f.session.state(), SessionState::Locked);
        assert!(f.session.is_blocked());
        assert!(!f.session.auth_ui_presented());
        assert!(f.session.lock_available());
        assert_eq!(f.backends.borrow().len(), 1);
        f.enter();
        assert_eq!(f.backends.borrow()[0].attempted.get(), 0);
        assert!(!f.session.request_unlock());
        assert_eq!(f.session.state(), SessionState::Locked);
    }
    #[test]
    fn secure_owner_only_accepts_current_backend_after_shield_and_never_raw_unlock() {
        let f = Fixture::new(Mode::Lock);
        assert!(f.session.lock_available());
        assert!(f.session.request_lock());
        assert_eq!(f.session.state(), SessionState::Locking);
        f.enter(); // pre-presentation input never reaches verifier
        assert_eq!(f.backends.borrow()[0].attempted.get(), 0);
        assert!(!f.session.request_unlock());
        f.acknowledge_shield();
        assert_eq!(f.session.state(), SessionState::Locked);
        assert!(!f.session.request_unlock());
        f.enter(); // dark/privacy acknowledgement alone is not credential UI proof
        assert_eq!(f.backends.borrow()[0].attempted.get(), 0);
        f.session.set_auth_ui_presented(true);
        f.enter();
        let old = f.backends.borrow()[0].clone();
        assert_eq!(old.attempted.get(), 1);
        assert!(old.correct.get());
        assert_eq!(f.owner.editor.borrow().len, 0);
        old.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Unlocking);
        assert!(!f.owner.clock_timer.is_active());
        f.acknowledge_shield();
        assert_eq!(f.session.state(), SessionState::Active);
        assert!(f.session.request_lock());
        f.acknowledge_shield();
        old.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Locked);
        f.session.set_auth_ui_presented(true);
        f.enter();
        let current = f.backends.borrow()[1].clone();
        assert!(current.correct.get());
        current.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Unlocking);
    }
    #[test]
    fn clock_restarts_at_wall_time_after_sleep_without_opening_auth_gate() {
        use lawn_toolkit::base::locale::{CalendarDate, ClockTime};

        let f = Fixture::new(Mode::Lock);
        assert!(!f.owner.clock_timer.is_active());
        assert!(f.session.request_lock());
        f.acknowledge_shield();
        assert!(f.owner.clock_timer.is_active());
        assert!(f.owner.clock_timer.is_single_shot());

        let date = CalendarDate {
            year: 2001,
            month: 1,
            day: 1,
        };
        let time = ClockTime {
            hour: 23,
            minute: 59,
            second: 59,
            millisecond: 900,
        };
        f.owner.clock_format.set(Some(true));
        f.owner.refresh_clock_at(DateTime::utc(date, time));
        assert_eq!(f.owner.clock_timer.interval(), Duration::from_millis(120));
        let locale = Locale::system();
        let expected = (
            locale.format_date_pattern(date, "ddd MMM d"),
            locale.format_time_pattern(time, "HH:mm"),
        );
        assert!(!expected.0.is_empty() && !expected.1.is_empty());
        assert_eq!(*f.owner.clock_labels.borrow(), Some(expected));

        f.session.set_sleeping(true);
        assert!(!f.owner.clock_timer.is_active());
        assert!(f.owner.clock_labels.borrow().is_none());
        f.session.set_sleeping(false);
        assert!(f.owner.clock_timer.is_active());
        assert!(f.owner.clock_timer.interval() <= Duration::from_millis(60_020));
        assert!(f.owner.clock_labels.borrow().is_some());
        assert!(!f.session.auth_ui_presented());
        // A backend wake also replaces even an old date and time immediately.
        let stale = ("stale date".into(), "stale time".into());
        f.owner.clock_labels.replace(Some(stale.clone()));
        f.backends.borrow()[0].events.emit(BackendEvent::SystemWoke);
        assert_ne!(*f.owner.clock_labels.borrow(), Some(stale));
        assert!(!f.session.auth_ui_presented());

        f.session.set_seat_active(false);
        assert!(!f.owner.clock_timer.is_active());
        f.session.set_seat_active(true);
        assert!(f.owner.clock_timer.is_active());
        f.owner.shutdown();
        assert!(!f.owner.clock_timer.is_active());
        assert!(f.owner.clock_labels.borrow().is_none());
    }
    #[test]
    fn clock_layout_does_not_cover_credentials_on_small_or_offset_outputs() {
        for bounds in [Rect::new(-1920, 50, 1920, 1080), Rect::new(0, 0, 640, 480)] {
            let layout = PanelLayout::new(bounds);
            let (date, time) = layout.clock_rects(bounds).unwrap();
            for rect in [date, time] {
                assert_eq!(rect.intersected(bounds), rect);
                assert!(rect.intersected(layout.panel).is_empty());
            }
            assert!(date.intersected(time).is_empty());
        }
        let tiny = Rect::new(0, 0, 320, 240);
        assert!(PanelLayout::new(tiny).clock_rects(tiny).is_none());
    }
    #[test]
    fn sleep_and_owner_shutdown_erase_editor_and_fail_closed() {
        let f = Fixture::new(Mode::Lock);
        f.session.request_lock();
        f.acknowledge_shield();
        f.session.set_auth_ui_presented(true);
        f.owner.keysym(KEY_x, false, false);
        assert_eq!(f.owner.editor.borrow().len, 1);
        f.session.set_sleeping(true);
        assert_eq!(f.owner.editor.borrow().len, 0);
        f.enter();
        assert_eq!(f.backends.borrow()[0].attempted.get(), 0);
        f.session.set_sleeping(false);
        f.enter(); // wake requires a new lit credential image
        assert_eq!(f.backends.borrow()[0].attempted.get(), 0);
        f.session.set_auth_ui_presented(true);
        f.enter();
        let backend = f.backends.borrow()[0].clone();
        f.session.set_sleeping(true);
        backend.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Locked);
        f.owner.shutdown();
        assert!(!f.session.lock_available());
        assert!(!f.session.request_unlock());
        assert!(f.session.is_blocked());
    }
    #[test]
    fn native_seat_loss_replaces_lock_verifier_and_requires_fresh_visible_proof() {
        let f = Fixture::new(Mode::Lock);
        assert!(f.session.request_lock());
        f.acknowledge_shield();
        f.session.set_auth_ui_presented(true);
        f.enter();
        let previous = f.backends.borrow()[0].clone();
        assert!(previous.correct.get());

        f.session.set_seat_active(false);
        assert!(!f.session.auth_ui_presented());
        assert_eq!(f.owner.editor.borrow().len, 0);
        previous.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Locked);
        f.session.set_seat_active(true);
        f.enter();
        let fresh = f.backends.borrow()[1].clone();
        assert_eq!(fresh.attempted.get(), 0);
        previous.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Locked);
        f.session.set_auth_ui_presented(true);
        f.enter();
        assert!(fresh.correct.get());
        fresh.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Unlocking);
    }
    #[test]
    fn greeter_uses_interactive_prompt_and_exits_instead_of_unlocking_desktop() {
        let f = Fixture::new(Mode::Login);
        assert!(!f.session.lock_available());
        assert!(!f.session.request_unlock());
        f.owner.keysym(KEY_Return, false, false);
        let backend = f.backends.borrow()[0].clone();
        assert_eq!(backend.attempted.get(), 0);
        f.session.set_auth_ui_presented(true); // synthetic explicit native proof
        f.owner.keysym(KEY_Return, false, false);
        assert_eq!(backend.attempted.get(), 1);
        assert!(!f.session.auth_ui_presented()); // new password prompt not yet shown
        f.enter();
        assert!(!backend.correct.get());
        f.session.set_auth_ui_presented(true);
        f.owner.keysym(KEY_x, false, false);
        assert_eq!(f.owner.editor.borrow().len, 1);
        f.session.withdraw_route_presentations();
        assert_eq!(f.owner.editor.borrow().len, 0);
        f.enter(); // old presentation proof revoked; cannot submit blindly
        assert!(!backend.correct.get());
        f.session.set_auth_ui_presented(true);
        f.enter();
        assert!(backend.correct.get());
        backend.events.emit(BackendEvent::Succeeded);
        assert_eq!(f.session.state(), SessionState::Login);
        f._main.event_loop().dispatch().unwrap();
        assert_eq!(f.started.get(), 1);
        backend.events.emit(BackendEvent::Succeeded);
        f._main.event_loop().dispatch().unwrap();
        assert_eq!(f.started.get(), 1);
        assert!(f.session.is_blocked());
    }
    #[test]
    fn native_secure_editor_repeats_held_xkb_keys_and_cancels_at_authority_edges() {
        use crate::input::{
            input_manager::InputManager,
            types::{KeyRepeatSettings, KeyboardModifierLayout},
        };
        use std::{thread, time::Instant};

        let f = Fixture::new(Mode::Lock);
        let seat = &f.owner.seat;
        assert!(seat.set_keyboard_layout("us"));
        let settings = KeyRepeatSettings {
            enabled: true,
            delay: Duration::from_millis(12),
            interval: Duration::from_millis(4),
        };
        seat.set_key_repeat_settings(settings);
        seat.set_session_gate(Some(f.session.clone()));
        let tree = &f.owner.tree;
        let input = InputManager::new(seat.clone(), tree.clone(), f._main.event_loop().clone());
        let key = |code, pressed| {
            tree.mutate(|tree| {
                input.on_key(tree, 1, code, pressed, KeyboardModifierLayout::Pc);
            })
            .unwrap();
        };
        let length = || f.owner.editor.borrow().len;
        let pump = |ms| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                f._main.event_loop().dispatch().unwrap();
                thread::sleep(Duration::from_millis(1));
            }
        };
        let until = |condition: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(2);
            while !condition() {
                assert!(Instant::now() < end, "secure repeat never fired");
                pump(2);
            }
        };

        assert!(f.session.request_lock());
        f.acknowledge_shield();
        f.session.set_auth_ui_presented(true);
        key(evdev_codes::KEY_X, true);
        assert_eq!(length(), 1);
        assert!(f.owner.repeat_timer.is_active());
        until(&|| length() >= 3);
        key(evdev_codes::KEY_X, false);
        let stopped = length();
        assert!(!f.owner.repeat_timer.is_active());
        pump(30);
        assert_eq!(length(), stopped);

        key(evdev_codes::KEY_BACKSPACE, true);
        until(&|| length() == 0);
        key(evdev_codes::KEY_BACKSPACE, false);
        assert!(!f.owner.repeat_timer.is_active());

        seat.set_key_repeat_settings(KeyRepeatSettings {
            enabled: false,
            ..settings
        });
        key(evdev_codes::KEY_Y, true);
        assert_eq!(length(), 1);
        pump(30);
        assert_eq!(length(), 1);
        key(evdev_codes::KEY_Y, false);
        seat.set_key_repeat_settings(settings);

        key(evdev_codes::KEY_Z, true);
        until(&|| length() >= 3);
        f.session.withdraw_route_presentations();
        assert_eq!(length(), 0);
        assert!(!f.owner.repeat_timer.is_active());
        f.session.set_auth_ui_presented(true);
        pump(30);
        assert_eq!(
            length(),
            0,
            "held key cannot cross the withdrawn credential proof"
        );
        key(evdev_codes::KEY_Z, false);

        key(evdev_codes::KEY_X, true);
        key(evdev_codes::KEY_X, false);
        key(28 /* KEY_ENTER */, true);
        let backend = f.backends.borrow()[0].clone();
        assert_eq!(backend.attempted.get(), 1);
        assert!(!f.owner.repeat_timer.is_active());
        pump(30);
        assert_eq!(
            backend.attempted.get(),
            1,
            "Return never repeats authentication"
        );
        key(28 /* KEY_ENTER */, false);
    }

    #[test]
    fn editor_bounded_utf8_clear_and_backspace_do_not_leave_bytes() {
        let mut editor = Editor::default();
        editor.push('x');
        editor.push('ж');
        assert_eq!(editor.len, 3);
        assert_eq!(editor.masked(), "••");
        editor.backspace();
        assert_eq!(editor.len, 1);
        assert_eq!(&editor.bytes[1..3], &[0, 0]);
        let secret = editor.take();
        assert_eq!(secret.bytes(), b"x");
        assert!(editor.bytes.iter().all(|b| *b == 0));
        for _ in 0..MAX_SECRET + 1 {
            editor.push('a');
        }
        assert_eq!(editor.len, MAX_SECRET);
        editor.clear();
        assert!(editor.bytes.iter().all(|b| *b == 0));
    }
}

#[cfg(test)]
mod paint_tests {
    use super::*;
    use crate::render::{renderer::RenderState, texture::Texture};
    use lawn_toolkit::base::{geometry::Size, transform::AffineTransform};

    #[derive(Default)]
    struct FailedTextUpload {
        state: RenderState,
        failed: bool,
    }
    impl Renderer for FailedTextUpload {
        fn state(&self) -> &RenderState {
            &self.state
        }
        fn state_mut(&mut self) -> &mut RenderState {
            &mut self.state
        }
        fn viewport_size(&self) -> Size {
            Size::new(640, 480)
        }
        fn clear(&mut self, _: Color) {}
        fn fill_rect(&mut self, _: Rect, _: Color) {}
        fn draw_texture(&mut self, _: &dyn Texture, _: Rect, _: f32) {
            panic!("no uploaded texture");
        }
        fn draw_texture_mapped(&mut self, _: &dyn Texture, _: Rect, _: f32, _: &AffineTransform) {
            panic!("no uploaded texture");
        }
        fn fail_frame(&mut self) {
            self.failed = true;
        }
        // Default create_owned_texture intentionally returns None.
    }
    #[test]
    fn mandatory_text_upload_failure_cannot_publish_greeter_ui_proof() {
        let fixture = super::tests::Fixture::new(Mode::Login);
        fixture.session.set_auth_ui_presented(true); // previously shown, then redraw fails
        let mut renderer = FailedTextUpload::default();
        let panel = fixture.owner.panels.borrow()[0].clone();
        panel.with(|node| node.render(&mut renderer));
        assert!(renderer.failed);
        assert!(!renderer.state().auth_ui_painted);
        assert!(!fixture.session.auth_ui_presented());
    }
}
