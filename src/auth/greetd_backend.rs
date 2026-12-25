// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Greetd IPC, with a socket factory supplied by the trusted host. No global
//! socket discovery or physical-session owner. Call dispatch on FD readiness
//! and at next_deadline(), on the controller's thread.
pub mod event_loop;
use super::{
    auth_backend::{AuthBackend, AuthPrompt, BackendEvent},
    login_sessions::LoginSession,
    secret::{Secret, wipe},
};
use lawn_toolkit::base::i18n::tr;
use lawn_toolkit::base::{json::Value, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    time::{Duration, Instant},
};
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Authenticating,
    Cancelling,
    Starting,
    Complete,
}
fn s(v: &str) -> Value {
    Value::String(v.into())
}
fn obj(v: &[(&str, Value)]) -> Value {
    Value::object(v.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
}
fn strings(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}
struct Frame {
    bytes: Vec<u8>,
    offset: usize,
}
impl Frame {
    fn new(body: &[u8]) -> Option<Self> {
        let len = u32::try_from(body.len()).ok()?;
        let mut bytes = Vec::with_capacity(4 + body.len());
        bytes.extend_from_slice(&len.to_ne_bytes());
        bytes.extend_from_slice(body);
        Some(Self { bytes, offset: 0 })
    }
    // Append escaped UTF-8 directly to exactly-sized transient storage; never
    // create an unprotected credential-bearing JSON Value or String.
    fn answer(secret: Secret) -> Option<Self> {
        const PREFIX: &[u8] = br#"{"response":""#;
        const SUFFIX: &[u8] = br#"","type":"post_auth_message_response"}"#;
        let payload = secret
            .bytes()
            .iter()
            .try_fold(PREFIX.len() + SUFFIX.len(), |n, &b| {
                n.checked_add(match b {
                    0x22 | 0x5c => 2,
                    0..=31 => 6,
                    _ => 1,
                })
            })?;
        let len = u32::try_from(payload).ok()?;
        let mut bytes = Vec::with_capacity(payload.checked_add(4)?);
        bytes.extend_from_slice(&len.to_ne_bytes());
        bytes.extend_from_slice(PREFIX);
        for &b in secret.bytes() {
            match b {
                0x22 | 0x5c => {
                    bytes.push(0x5c);
                    bytes.push(b)
                }
                0..=31 => {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    bytes.extend_from_slice(br"\u00");
                    bytes.extend_from_slice(&[HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
                }
                _ => bytes.push(b),
            }
        }
        bytes.extend_from_slice(SUFFIX);
        Some(Self { bytes, offset: 0 })
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
    }
}
pub struct GreetdBackend {
    default_user: String,
    connection_generation: Cell<u64>,
    response_timeout: Duration,
    connect: Box<dyn Fn() -> io::Result<UnixStream>>,
    socket: RefCell<Option<UnixStream>>,
    input: RefCell<Vec<u8>>,
    output: RefCell<VecDeque<Frame>>,
    user: RefCell<String>,
    session: RefCell<LoginSession>,
    phase: Cell<Phase>,
    open: Cell<bool>,
    retry: Cell<bool>,
    waiting: Cell<bool>,
    deadline: Cell<Option<Instant>>,
    signals: Signal<BackendEvent>,
}
impl GreetdBackend {
    pub fn new(
        default_user: String,
        connect: impl Fn() -> io::Result<UnixStream> + 'static,
    ) -> Self {
        Self {
            default_user,
            connection_generation: Default::default(),
            response_timeout: Duration::from_secs(30),
            connect: Box::new(connect),
            socket: Default::default(),
            input: Default::default(),
            output: Default::default(),
            user: Default::default(),
            session: Default::default(),
            phase: Cell::new(Phase::Idle),
            open: Default::default(),
            retry: Default::default(),
            waiting: Default::default(),
            deadline: Default::default(),
            signals: Default::default(),
        }
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline.get()
    }
    pub fn wants_write(&self) -> bool {
        !self.output.borrow().is_empty()
    }
    /// Borrow the FD just long enough to register interest. Never call
    /// dispatch() or callbacks from inside f.
    pub fn with_fd<R>(&self, f: impl FnOnce(Option<BorrowedFd<'_>>) -> R) -> R {
        let sock = self.socket.borrow();
        f(sock.as_ref().map(AsFd::as_fd))
    }
    fn send(&self, msg: Value) {
        self.send_frame(Frame::new(msg.serialize(true).as_bytes()));
    }
    fn send_frame(&self, f: Option<Frame>) {
        let Some(f) = f.filter(|_| self.socket.borrow().is_some()) else {
            self.connection_failed();
            return;
        };
        self.output.borrow_mut().push_back(f);
        self.flush();
        if self.socket.borrow().is_some() {
            self.deadline
                .set(Some(Instant::now() + self.response_timeout));
        }
    }
    fn flush(&self) {
        loop {
            let result = {
                let socket = self.socket.borrow();
                let Some(mut sock) = socket.as_ref() else {
                    return;
                };
                let mut queue = self.output.borrow_mut();
                let Some(frame) = queue.front_mut() else {
                    return;
                };
                let result = sock.write(&frame.bytes[frame.offset..]);
                if let Ok(n) = result
                    && n > 0
                {
                    wipe(&mut frame.bytes[frame.offset..frame.offset + n]);
                    frame.offset += n;
                    if frame.offset == frame.bytes.len() {
                        queue.pop_front();
                    }
                }
                result
            };
            match result {
                Ok(n) if n > 0 => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                _ => {
                    self.connection_failed();
                    return;
                }
            }
        }
    }
    pub fn dispatch(&self, now: Instant) {
        if self.deadline.get().is_some_and(|t| now >= t) {
            self.connection_failed();
            return;
        }
        self.flush();
        let mut chunk = [0; 4096];
        loop {
            let read = {
                let socket = self.socket.borrow();
                let Some(mut sock) = socket.as_ref() else {
                    return;
                };
                sock.read(&mut chunk)
            };
            let n = match read {
                Ok(n) if n > 0 => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                _ => {
                    self.connection_failed();
                    return;
                }
            };
            self.input.borrow_mut().extend_from_slice(&chunk[..n]);
            loop {
                let msg = {
                    let mut input = self.input.borrow_mut();
                    if input.len() < 4 {
                        break;
                    }
                    let length = u32::from_ne_bytes(input[..4].try_into().unwrap()) as usize;
                    if length > 65536 {
                        None
                    } else if input.len() < 4 + length {
                        break;
                    } else {
                        let v = std::str::from_utf8(&input[4..4 + length])
                            .ok()
                            .and_then(Value::parse);
                        input.drain(..4 + length);
                        v
                    }
                };
                let Some(msg @ Value::Object(_)) = msg else {
                    self.connection_failed();
                    return;
                };
                if self.waiting.get() || matches!(self.phase.get(), Phase::Idle | Phase::Complete) {
                    self.connection_failed();
                    return;
                }
                self.deadline.set(None);
                self.handle(&msg);
                if self.socket.borrow().is_none() {
                    return;
                }
            }
        }
    }
    fn create_session(&self) {
        self.retry.set(false);
        self.open.set(true);
        self.phase.set(Phase::Authenticating);
        let user = self.user.borrow().clone();
        self.send(obj(&[
            ("type", s("create_session")),
            ("username", s(&user)),
        ]));
    }
    fn handle(&self, r: &Value) {
        match r["type"].as_str("") {
            "error" => self.fail(),
            "success" => match self.phase.get() {
                Phase::Cancelling => {
                    self.open.set(false);
                    self.phase.set(Phase::Idle);
                    if self.retry.get() {
                        self.create_session();
                    }
                }
                Phase::Authenticating => {
                    self.phase.set(Phase::Starting);
                    let session = self.session.borrow().clone();
                    let command = if session.command.is_empty() {
                        vec!["cutefish-session".into()]
                    } else {
                        session.command
                    };
                    let mut start = obj(&[
                        ("cmd", strings(&command)),
                        ("env", strings(&session.environment)),
                    ]);
                    if !session.id.is_empty() {
                        start.insert("session".into(), s(&session.id));
                    }
                    start.insert("type".into(), s("start_session"));
                    self.send(start);
                }
                Phase::Starting => {
                    self.phase.set(Phase::Complete);
                    self.signals.emit(BackendEvent::Succeeded);
                }
                _ => {}
            },
            "auth_message" if self.phase.get() == Phase::Authenticating => {
                let kind = r["auth_message_type"].as_str("");
                let text = r["auth_message"].as_str("").to_owned();
                match kind {
                    "secret" | "visible" => {
                        self.waiting.set(true);
                        self.signals.emit(BackendEvent::Prompted(AuthPrompt {
                            text,
                            secret: kind == "secret",
                        }));
                    }
                    "info" | "error" => {
                        self.signals
                            .emit(BackendEvent::Notice(text, kind == "error"));
                        self.send(obj(&[
                            ("response", Value::Null),
                            ("type", s("post_auth_message_response")),
                        ]));
                    }
                    _ => self.connection_failed(),
                }
            }
            _ => self.fail(),
        }
    }
    fn connection_failed(&self) {
        self.socket.take();
        self.output.borrow_mut().clear();
        self.input.borrow_mut().clear();
        self.waiting.set(false);
        self.open.set(false);
        self.retry.set(false);
        self.deadline.set(None);
        if self.phase.get() != Phase::Complete {
            self.phase.set(Phase::Idle);
            self.signals.emit(BackendEvent::Failed(tr(
                "Authentication service unavailable",
            )));
        }
    }
    fn fail(&self) {
        self.deadline.set(None);
        self.waiting.set(false);
        self.retry.set(false);
        if self.phase.get() != Phase::Complete {
            self.phase.set(Phase::Idle);
            self.signals
                .emit(BackendEvent::Failed(tr("Sign-in failed")));
        }
    }
}
impl AuthBackend for GreetdBackend {
    fn subscribe(
        &self,
        callback: Box<dyn Fn(BackendEvent)>,
    ) -> lawn_toolkit::base::signal::Subscription {
        self.signals.connect(callback)
    }
    fn default_user_name(&self) -> String {
        self.default_user.clone()
    }
    fn interactive(&self) -> bool {
        true
    }
    fn start(&self) {}
    fn accept(&self) {}
    fn set_session(&self, s: &LoginSession) {
        self.session.replace(s.clone());
    }
    fn authenticate(&self, name: &str, _: Secret) {
        if matches!(
            self.phase.get(),
            Phase::Authenticating | Phase::Starting | Phase::Complete
        ) {
            return;
        }
        if name.is_empty() {
            self.fail();
            return;
        }
        if self.socket.borrow().is_none() {
            let result = (self.connect)().and_then(|s| {
                s.set_nonblocking(true)?;
                Ok(s)
            });
            match result {
                Ok(s) => {
                    self.socket.replace(Some(s));
                    self.connection_generation
                        .set(self.connection_generation.get().wrapping_add(1));
                }
                Err(_) => {
                    self.connection_failed();
                    return;
                }
            }
        }
        self.user.replace(name.into());
        self.retry.set(true);
        if self.phase.get() == Phase::Cancelling {
            return;
        }
        if self.open.get() {
            self.phase.set(Phase::Cancelling);
            self.send(obj(&[("type", s("cancel_session"))]));
        } else {
            self.create_session();
        }
    }
    fn reset(&self) {
        self.retry.set(false);
        if self.open.get() && (self.phase.get() == Phase::Idle || self.waiting.get()) {
            self.waiting.set(false);
            self.phase.set(Phase::Cancelling);
            self.send(obj(&[("type", s("cancel_session"))]));
        }
    }
    fn respond(&self, secret: Secret) {
        if self.phase.get() == Phase::Authenticating && self.waiting.replace(false) {
            self.send_frame(Frame::answer(secret));
        }
    }
}
impl Drop for GreetdBackend {
    fn drop(&mut self) {
        if self.open.get() && self.phase.get() != Phase::Complete && self.socket.get_mut().is_some()
        {
            // Do not dispatch error callbacks from a destructor.
            if let Some(frame) = Frame::new(br#"{"type":"cancel_session"}"#) {
                self.output.get_mut().push_back(frame);
            }
            if let Some(sock) = self.socket.get_mut() {
                for frame in self.output.get_mut() {
                    if sock.write_all(&frame.bytes[frame.offset..]).is_err() {
                        break;
                    }
                }
            }
        }
    }
}
