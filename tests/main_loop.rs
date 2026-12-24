// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

use lawn_compositor::core::{
    client_work::ClientWorkScope,
    main_loop::{MainLoop, main_loop},
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::Cell,
    io::{Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn run_until(event_loop: &EventLoop, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while !condition() && Instant::now() < deadline {
        event_loop.dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(condition());
}

#[test]
fn nested_main_loop_restores_previous_and_uses_actual_toolkit_loop() {
    assert!(main_loop().is_none());
    let host = MainLoop::new().unwrap();
    assert!(Rc::ptr_eq(&main_loop().unwrap(), host.event_loop()));
    let future_external_reference;
    {
        let nested = MainLoop::new().unwrap();
        future_external_reference = nested.event_loop().clone();
        assert!(Rc::ptr_eq(&main_loop().unwrap(), nested.event_loop()));
    }
    assert!(Rc::ptr_eq(&main_loop().unwrap(), host.event_loop()));
    assert!(!Rc::ptr_eq(
        &main_loop().unwrap(),
        &future_external_reference
    ));
    drop(host);
    assert!(main_loop().is_none());
}

#[test]
fn runs_timers_and_posted_tasks() {
    let host = MainLoop::new().unwrap();
    let event_loop = host.event_loop();
    let a = Rc::new(Cell::new(false));
    let b = Rc::new(Cell::new(false));
    let x = a.clone();
    event_loop
        .start_timer(Duration::from_millis(10), false, move |_| x.set(true))
        .unwrap();
    let x = b.clone();
    event_loop
        .start_timer(Duration::from_millis(10), false, move |_| x.set(true))
        .unwrap();
    run_until(event_loop, || a.get() && b.get());
    let ran = Arc::new(AtomicBool::new(false));
    let r = ran.clone();
    let handle = event_loop.handle();
    thread::spawn(move || {
        assert!(handle.post(move |_| r.store(true, Ordering::SeqCst)));
    })
    .join()
    .unwrap();
    run_until(event_loop, || ran.load(Ordering::SeqCst));
}

#[test]
fn watches_descriptors_and_self_removes() {
    let host = MainLoop::new().unwrap();
    let event_loop = host.event_loop();
    let (mut reader, mut writer) = UnixStream::pair().unwrap();
    let fd = reader.try_clone().unwrap();
    let received = Rc::new(Cell::new(0));
    let r = received.clone();
    let watch_id = Rc::new(Cell::new(0));
    let id = watch_id.clone();
    let source = Rc::new(std::cell::RefCell::new(reader.try_clone().unwrap()));
    watch_id.set(
        event_loop
            .watch(&fd, libc::EPOLLIN as u32, move |ev, _| {
                let mut byte = [0];
                source.borrow_mut().read_exact(&mut byte).unwrap();
                r.set(byte[0]);
                ev.unwatch(id.get());
            })
            .unwrap(),
    );
    writer.write_all(b"x").unwrap();
    run_until(event_loop, || received.get() == b'x');
    writer.write_all(b"y").unwrap();
    event_loop.dispatch().unwrap();
    let mut byte = [0];
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], b'y');
}

#[test]
fn client_work_scope_nests_and_unwinds() {
    assert!(!ClientWorkScope::active());
    let scope = ClientWorkScope::new();
    assert!(ClientWorkScope::active());
    let result = std::panic::catch_unwind(|| {
        let _nested = ClientWorkScope::new();
        assert!(ClientWorkScope::active());
        panic!("scope unwind")
    });
    assert!(result.is_err());
    assert!(ClientWorkScope::active());
    drop(scope);
    assert!(!ClientWorkScope::active());
}
