// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    clipboard::{
        selection::{
            DataOffer, DataSource, DataSourceDelegate, Recipient, SelectionController,
            create_selection_pipe,
        },
        stored_source::StoredSource,
    },
    compositor::sub_surface::SurfaceHierarchy,
    core::main_loop::MainLoop,
    input::seat::Seat,
};
use rustix::{
    fs::{OFlags, fcntl_getfl},
    io::{Errno, FdFlags, fcntl_getfd, read, write},
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
    time::{Duration, Instant},
};
type Cancel = Box<dyn Fn()>;
#[derive(Default)]
struct Source {
    on_cancel: RefCell<Option<Cancel>>,
    requests: RefCell<Vec<Vec<u8>>>,
    cancels: Cell<u32>,
}
impl DataSourceDelegate for Source {
    fn send(&self, mime: &[u8], _fd: OwnedFd) {
        self.requests.borrow_mut().push(mime.to_vec());
    }
    fn cancelled(&self) {
        self.cancels.set(self.cancels.get() + 1);
        let callback = self.on_cancel.borrow_mut().take();
        if let Some(callback) = callback {
            callback();
        }
    }
}
fn source() -> (Rc<DataSource>, Rc<Source>) {
    let delegate = Rc::new(Source::default());
    (DataSource::new(delegate.clone()), delegate)
}
fn recipient(n: u64) -> Recipient {
    Recipient(n.try_into().unwrap())
}

#[test]
fn original_ownership_generations_and_reuse() {
    let c = SelectionController::new();
    let (a, da) = source();
    a.offer("text/plain");
    c.set_recipient(Some(recipient(1)));
    assert!(c.set_source(Some(a.clone())));
    let offer = DataOffer::new(&c);
    assert!(offer.valid());
    c.set_recipient(None);
    assert!(!offer.valid());
    assert!(Rc::ptr_eq(&a, &c.source().unwrap()));
    c.set_recipient(Some(recipient(1)));
    assert!(!offer.valid());
    assert!(!c.set_source(Some(a.clone())));
    let (b, db) = source();
    assert!(c.set_source(Some(b.clone())));
    assert!(!a.alive());
    assert_eq!(da.cancels.get(), 1);
    assert!(!c.set_source(Some(a.clone())));
    c.source_destroyed(&a);
    assert!(Rc::ptr_eq(&b, &c.source().unwrap()));
    b.invalidate();
    assert!(c.source().is_none());
    assert_eq!(db.cancels.get(), 0); // resource invalidation is not cancellation
}

#[test]
fn original_replacement_cancellation_may_replace_again() {
    let c = SelectionController::new();
    let (a, da) = source();
    let (b, db) = source();
    let (d, _) = source();
    assert!(c.set_source(Some(a)));
    let weak = Rc::downgrade(&c);
    let expected = b.clone();
    let replacement = d.clone();
    *da.on_cancel.borrow_mut() = Some(Box::new(move || {
        let c = weak.upgrade().unwrap();
        assert!(Rc::ptr_eq(&c.source().unwrap(), &expected));
        assert!(c.set_source(Some(replacement.clone())));
    }));
    assert!(!c.set_source(Some(b.clone())));
    assert!(Rc::ptr_eq(&c.source().unwrap(), &d));
    assert!(!b.alive());
    assert_eq!(db.cancels.get(), 1);
}

#[test]
fn original_notification_may_logically_destroy_controller() {
    let c = SelectionController::new();
    let (a, d) = source();
    let weak = Rc::downgrade(&c);
    let _changed = c.selection_changed.connect(move |_| {
        weak.upgrade().unwrap().shutdown();
    });
    let destroyed = Rc::new(Cell::new(0));
    let n = destroyed.clone();
    let _destroyed = c.destroyed.connect(move |_| n.set(n.get() + 1));
    assert!(!c.set_source(Some(a.clone())));
    assert!(c.source().is_none());
    assert!(!a.alive());
    assert_eq!(d.cancels.get(), 1);
    assert_eq!(destroyed.get(), 1);
    c.shutdown();
    assert_eq!(destroyed.get(), 1);
}

#[test]
fn original_serial_ordering_focus_epoch_and_opaque_mime() {
    let c = SelectionController::new();
    let a = recipient(1);
    let other = recipient(2);
    c.set_recipient(Some(a));
    c.record_serial(other, 1);
    assert!(!c.authorize(a, 1));
    c.record_serial(a, u32::MAX);
    c.record_serial(a, 0);
    assert!(c.authorize(a, 0));
    assert!(!c.authorize(a, u32::MAX));
    assert!(c.authorize(a, 0));
    c.set_recipient(Some(other));
    c.set_recipient(Some(a));
    assert!(!c.authorize(a, 0));
    let (s, _) = source();
    assert!(s.offer("Text/Plain"));
    assert!(!s.supports("text/plain"));
    assert!(s.offer("Text/Plain"));
    assert_eq!(s.formats().len(), 1);
    assert!(!s.offer(vec![b'x'; 1025]));
    assert!(!s.offer(""));
    s.mark_used();
    assert!(s.offer("text/html"));
    assert!(s.offer([0xfe, 0xff]));
    for n in 0..125 {
        assert!(s.offer(format!("mime/{n}")));
    }
    assert_eq!(s.formats().len(), 128);
    assert!(!s.offer("Text/Plain")); // limit before duplicate check, as original
}

#[test]
fn original_isolation_hides_selection_and_restores_or_discards_dead_source() {
    let c = SelectionController::new();
    let (s, d) = source();
    s.offer("text/plain");
    let a = recipient(1);
    c.set_recipient(Some(a));
    assert!(c.set_source(Some(s.clone())));
    let offer = DataOffer::new(&c);
    assert!(offer.valid());
    c.record_serial(a, 7);
    c.set_isolated(true);
    assert!(c.is_isolated());
    assert!(c.source().is_none());
    assert!(c.recipient().is_none());
    assert!(!offer.valid());
    assert!(s.alive());
    assert_eq!(d.cancels.get(), 0);
    let (secret, _) = source();
    assert!(!c.set_source(Some(secret)));
    assert!(!c.authorize(a, 7));
    c.set_isolated(false);
    assert!(!c.is_isolated());
    assert!(Rc::ptr_eq(&s, &c.source().unwrap()));
    assert_eq!(c.recipient(), Some(a));
    assert!(!offer.valid());
    assert!(!c.authorize(a, 7));
    let unlocked = DataOffer::new(&c);
    assert!(unlocked.valid());
    assert_eq!(unlocked.formats(), &[b"text/plain".to_vec()]);
    c.set_isolated(true);
    s.invalidate();
    c.set_isolated(false);
    assert!(c.source().is_none());
    assert!(!unlocked.valid());
}

#[test]
fn seat_owns_separate_selection_epochs_and_clears_at_shutdown() {
    let seat = Seat::new();
    let a = recipient(1);
    let regular = seat.selection();
    let primary = seat.primary_selection();
    regular.set_recipient(Some(a));
    primary.set_recipient(Some(a));
    for i in 0..257 {
        regular.record_serial(a, i);
    }
    assert!(!regular.authorize(a, 0));
    assert!(regular.authorize(a, 256));
    assert!(!regular.authorize(a, 255));
    assert!(regular.authorize_for(a, 255, primary));
    assert!(!regular.authorize_for(a, 254, primary));
    primary.set_isolated(true);
    assert!(!regular.authorize_for(a, 256, primary));
    primary.set_isolated(false);
    let (s, d) = source();
    let (p, pd) = source();
    assert!(regular.set_source(Some(s.clone())));
    assert!(!primary.set_source(Some(s)));
    assert!(primary.set_source(Some(p)));
    seat.shutdown(&mut SurfaceHierarchy::default());
    assert_eq!((d.cancels.get(), pd.cancels.get()), (1, 1));
    assert!(regular.recipient().is_none() && primary.recipient().is_none());
    assert!(regular.source().is_none() && primary.source().is_none());
}

#[test]
fn receive_validates_snapshot_and_always_consumes_owned_fd() {
    let c = SelectionController::new();
    let (s, d) = source();
    s.offer("text/plain");
    c.set_recipient(Some(recipient(1)));
    c.set_source(Some(s.clone()));
    let offer = DataOffer::new(&c);
    s.offer("text/html");
    for mime in ["text/plain", "text/html", "Text/Plain"] {
        let (r, w) = create_selection_pipe().unwrap();
        assert_eq!(fcntl_getfd(&r).unwrap(), FdFlags::CLOEXEC);
        assert_eq!(fcntl_getfd(&w).unwrap(), FdFlags::CLOEXEC);
        assert!(fcntl_getfl(&r).unwrap().contains(OFlags::NONBLOCK));
        assert!(!fcntl_getfl(&w).unwrap().contains(OFlags::NONBLOCK));
        offer.receive(mime, w);
        let mut byte = [0];
        assert_eq!(read(r, &mut byte[..]).unwrap(), 0);
    }
    c.set_recipient(Some(recipient(2)));
    let (r, w) = create_selection_pipe().unwrap();
    offer.receive("text/plain", w);
    assert_eq!(read(r, &mut [0u8][..]).unwrap(), 0);
    assert_eq!(*d.requests.borrow(), vec![b"text/plain".to_vec()]);
    drop(c);
    assert!(!offer.valid());
    assert_eq!(d.cancels.get(), 1);
}

fn pump_read(main: &MainLoop, fd: &OwnedFd) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        main.event_loop().dispatch().unwrap();
        match read(fd, &mut bytes[..]) {
            Ok(0) => return out,
            Ok(n) => out.extend_from_slice(&bytes[..n]),
            Err(Errno::AGAIN) => std::thread::yield_now(),
            other => panic!("{other:?}"),
        }
    }
    panic!("writer did not finish");
}

#[test]
fn stored_source_nonblocking_binary_transfer_survives_source_replacement() {
    let main = MainLoop::new().unwrap();
    let stored = StoredSource::new();
    let payload: Rc<[u8]> = (0..180_000)
        .map(|v| (v % 256) as u8)
        .collect::<Vec<_>>()
        .into();
    stored
        .payloads
        .borrow_mut()
        .insert(b"application/octet-stream".to_vec(), payload.clone());
    let source = stored.data_source();
    assert!(Rc::ptr_eq(&source, &stored.data_source()));
    source.offer("application/octet-stream");
    let c = SelectionController::new();
    c.set_recipient(Some(recipient(1)));
    assert!(c.set_source(Some(source.clone())));
    let offer = DataOffer::new(&c);
    let (r, w) = create_selection_pipe().unwrap();
    offer.receive("application/octet-stream", w);
    // Replace source and erase its history before any write is dispatched.
    c.set_source(None);
    stored.payloads.borrow_mut().clear();
    drop(source);
    drop(stored);
    assert!(!offer.valid());
    assert_eq!(pump_read(&main, &r), &*payload);
}

#[test]
fn stored_source_missing_empty_and_closed_peer_terminate() {
    let main = MainLoop::new().unwrap();
    let stored = StoredSource::new();
    stored
        .payloads
        .borrow_mut()
        .insert(b"empty".to_vec(), Rc::from(&b""[..]));
    stored
        .payloads
        .borrow_mut()
        .insert(b"nonempty".to_vec(), Rc::from(&b"bytes"[..]));
    let source = stored.data_source();
    let (r, w) = create_selection_pipe().unwrap();
    source.send(b"missing", w);
    assert_eq!(read(r, &mut [0u8][..]).unwrap(), 0);
    let (r, w) = create_selection_pipe().unwrap();
    source.send(b"empty", w);
    assert!(pump_read(&main, &r).is_empty());
    let (r, w) = create_selection_pipe().unwrap();
    drop(r);
    source.send(b"nonempty", w);
    main.event_loop().dispatch().unwrap();
    main.event_loop().dispatch().unwrap();
    // A later valid transfer must still work after EPIPE.
    let (r, w) = create_selection_pipe().unwrap();
    source.send(b"nonempty", w);
    assert_eq!(pump_read(&main, &r), b"bytes");
}

#[test]
fn stored_source_stalled_writer_closes_after_original_ten_second_idle_timeout() {
    let main = MainLoop::new().unwrap();
    let stored = StoredSource::new();
    stored
        .payloads
        .borrow_mut()
        .insert(b"mime".to_vec(), Rc::from(vec![9u8; 200_000]));
    let (r, w) = create_selection_pipe().unwrap();
    // Pre-fill before giving to source, to ensure the writer cannot progress.
    rustix::fs::fcntl_setfl(&w, OFlags::NONBLOCK).unwrap();
    let chunk = [1u8; 4096];
    let mut filled = 0;
    loop {
        match write(&w, &chunk) {
            Ok(n) => filled += n,
            Err(Errno::AGAIN) => break,
            other => panic!("{other:?}"),
        }
    }
    stored.data_source().send(b"mime", w);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(10_100) {
        main.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    // The writer must already be closed without even one byte of progress.
    let actual = pump_read(&main, &r);
    assert_eq!(actual, vec![1u8; filled]);
}
