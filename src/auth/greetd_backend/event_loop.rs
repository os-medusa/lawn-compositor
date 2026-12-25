// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! EventLoop watch/timer owner from GreetdBackend::connectSocket/send/readResponses.
//! The greeter owns this object. Its factory must supply the private daemon
//! connection; merely creating or starting it never connects to a service.
use super::{AuthBackend, BackendEvent, GreetdBackend, LoginSession, Secret};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription, timer::Timer};
use std::{
    cell::Cell,
    io,
    os::unix::net::UnixStream,
    rc::{Rc, Weak},
    time::Instant,
};

pub struct GreetdLoopBackend {
    protocol: GreetdBackend,
    ev: Rc<EventLoop>,
    timer: Rc<Timer>,
    me: Weak<Self>,
    watch: Cell<Option<(u64, u64, u32)>>,
    armed: Cell<Option<Instant>>,
}
impl GreetdLoopBackend {
    pub fn new(
        ev: Rc<EventLoop>,
        default_user: String,
        connect: impl Fn() -> io::Result<UnixStream> + 'static,
    ) -> Rc<Self> {
        Self::from_protocol(ev, GreetdBackend::new(default_user, connect))
    }
    fn from_protocol(ev: Rc<EventLoop>, protocol: GreetdBackend) -> Rc<Self> {
        let this = Rc::new_cyclic(|me| Self {
            timer: Timer::new(&ev),
            ev,
            protocol,
            me: me.clone(),
            watch: Default::default(),
            armed: Default::default(),
        });
        this.timer.set_single_shot(true);
        let w = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                a.armed.set(None);
                a.dispatch();
            }
        });
        this
    }
    fn dispatch(&self) {
        self.protocol.dispatch(Instant::now());
        self.sync();
    }
    fn unwatch(&self) {
        if let Some((_, id, _)) = self.watch.take() {
            self.ev.unwatch(id);
        }
    }
    fn disarm(&self) {
        self.timer.stop();
        self.armed.set(None);
    }
    fn sync(&self) {
        let generation = self.protocol.connection_generation.get();
        let flags = (libc::EPOLLIN
            | if self.protocol.wants_write() {
                libc::EPOLLOUT
            } else {
                0
            }) as u32;
        let ready = self.protocol.with_fd(|fd| -> io::Result<()> {
            let Some(fd) = fd else {
                self.unwatch();
                return Ok(());
            };
            if let Some((old, id, old_flags)) = self.watch.get() {
                if old == generation {
                    if flags != old_flags {
                        self.ev.set_watch_events(id, flags)?;
                        self.watch.set(Some((generation, id, flags)));
                    }
                    return Ok(());
                }
                self.unwatch();
            }
            let weak = self.me.clone();
            let id = self.ev.watch(fd, flags, move |_, _| {
                if let Some(a) = weak.upgrade() {
                    a.dispatch();
                }
            })?;
            self.watch.set(Some((generation, id, flags)));
            Ok(())
        });
        if ready.is_err() {
            self.unwatch();
            self.disarm();
            self.protocol.connection_failed();
            return;
        }
        let deadline = self.protocol.next_deadline();
        if self.armed.get() != deadline {
            self.disarm();
            if let Some(t) = deadline {
                if self
                    .timer
                    .start_with(t.saturating_duration_since(Instant::now()))
                    .is_err()
                {
                    self.unwatch();
                    self.protocol.connection_failed();
                    return;
                }
                self.armed.set(Some(t));
            }
        }
    }
}
impl AuthBackend for GreetdLoopBackend {
    fn default_user_name(&self) -> String {
        self.protocol.default_user_name()
    }
    fn subscribe(&self, callback: Box<dyn Fn(BackendEvent)>) -> Subscription {
        self.protocol.subscribe(callback)
    }
    fn start(&self) {
        self.protocol.start();
    }
    fn authenticate(&self, u: &str, p: Secret) {
        self.protocol.authenticate(u, p);
        self.sync();
    }
    fn reset(&self) {
        self.protocol.reset();
        self.sync();
    }
    fn accept(&self) {
        self.protocol.accept();
    }
    fn interactive(&self) -> bool {
        true
    }
    fn respond(&self, s: Secret) {
        self.protocol.respond(s);
        self.sync();
    }
    fn set_session(&self, s: &LoginSession) {
        self.protocol.set_session(s);
    }
}
impl Drop for GreetdLoopBackend {
    fn drop(&mut self) {
        self.unwatch();
        self.disarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::auth_backend::AuthPrompt;
    use std::{
        cell::RefCell,
        io::{Read, Write},
        time::Duration,
    };
    fn read_frame(peer: &mut UnixStream) -> String {
        let mut len = [0; 4];
        peer.read_exact(&mut len).unwrap();
        let mut bytes = vec![0u8; u32::from_ne_bytes(len) as usize];
        peer.read_exact(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn write_frame(peer: &mut UnixStream, msg: &str) {
        peer.write_all(&(msg.len() as u32).to_ne_bytes()).unwrap();
        peer.write_all(msg.as_bytes()).unwrap();
    }
    #[test]
    fn watched_socket_and_real_timer_drive_greetd_without_any_daemon() {
        let ev = EventLoop::new().unwrap();
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let pending = RefCell::new(Some(client));
        let mut p = GreetdBackend::new("fixture".into(), move || {
            pending
                .borrow_mut()
                .take()
                .ok_or(io::ErrorKind::NotConnected.into())
        });
        // Only test duration differs; production always has 30 seconds.
        p.response_timeout = Duration::from_millis(500);
        let a = GreetdLoopBackend::from_protocol(ev.clone(), p);
        let events = Rc::new(RefCell::new(Vec::new()));
        let v = events.clone();
        let _sub = a.subscribe(Box::new(move |e| v.borrow_mut().push(e)));
        a.start();
        assert!(a.watch.get().is_none());
        a.authenticate("fixture", Secret::default());
        assert!(a.watch.get().is_some());
        assert!(a.timer.is_active());
        assert!(read_frame(&mut peer).contains("create_session"));
        write_frame(
            &mut peer,
            r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Synthetic input:"}"#,
        );
        ev.dispatch().unwrap();
        assert_eq!(
            &*events.borrow(),
            &[BackendEvent::Prompted(AuthPrompt {
                text: "Synthetic input:".into(),
                secret: true
            })]
        );
        assert!(!a.timer.is_active());
        a.respond(Secret::take("dummy".into()));
        assert!(read_frame(&mut peer).contains("post_auth_message_response"));
        assert!(a.timer.is_active());
        let limit = Instant::now() + Duration::from_secs(2);
        while !events
            .borrow()
            .iter()
            .any(|e| matches!(e, BackendEvent::Failed(_)))
            && Instant::now() < limit
        {
            ev.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(
            events.borrow().last(),
            Some(BackendEvent::Failed(_))
        ));
        assert!(!events.borrow().contains(&BackendEvent::Succeeded));
        assert!(!a.timer.is_active());
        assert!(a.watch.get().is_none());
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
}
