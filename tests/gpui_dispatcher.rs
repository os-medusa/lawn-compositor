// SPDX-License-Identifier: BSD-3-Clause
#![cfg(feature = "gpui-content")]
use gpui::{ForegroundExecutor, Priority};
use lawn_compositor::toolkit::gpui_dispatcher::LawnGpuiDispatcher;
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    num::NonZeroUsize,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

fn pump_until(ev: &EventLoop, done: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < limit, "real source loop work timed out");
        ev.dispatch().unwrap();
        if !done() {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn native_foreground_is_queued_fifo_on_actual_toolkit_owner() {
    let ev = EventLoop::new().unwrap();
    let executor = ForegroundExecutor::new(
        LawnGpuiDispatcher::new(&ev, NonZeroUsize::new(2).unwrap()).unwrap(),
    );
    let owner = thread::current().id();
    let calls = Rc::new(RefCell::new(Vec::<u8>::new()));
    for i in 0..4 {
        let calls = calls.clone();
        executor
            .spawn(async move {
                assert_eq!(thread::current().id(), owner);
                calls.borrow_mut().push(i);
            })
            .detach();
    }
    assert!(
        calls.borrow().is_empty(),
        "foreground must not re-enter the source turn"
    );
    pump_until(&ev, || calls.borrow().len() == 4);
    assert_eq!(*calls.borrow(), vec![0, 1, 2, 3]);
}

#[test]
fn actual_background_completion_and_timer_return_on_source_loop() {
    let ev = EventLoop::new().unwrap();
    let executor = ForegroundExecutor::new(
        LawnGpuiDispatcher::new(&ev, NonZeroUsize::new(2).unwrap()).unwrap(),
    );
    let main = thread::current().id();
    let complete = Rc::new(Cell::new(false));
    let done = complete.clone();
    let background = executor.background_executor();
    let scheduled = Instant::now();
    let timer = background.timer(Duration::from_millis(25));
    executor
        .spawn(async move {
            // Exercise all real GPUI priority lanes. Their weighted
            // selection is not a strict highest-first order guarantee.
            let tasks = [Priority::High, Priority::Medium, Priority::Low].map(|priority| {
                background.spawn_with_priority(priority, async { thread::current().id() })
            });
            for task in tasks {
                assert_ne!(task.await, main);
            }
            assert_eq!(thread::current().id(), main);
            timer.await;
            assert_eq!(thread::current().id(), main);
            assert!(scheduled.elapsed() >= Duration::from_millis(25));
            done.set(true);
        })
        .detach();
    assert!(!complete.get());
    pump_until(&ev, || complete.get());
}

#[test]
fn queued_local_future_cancels_on_its_owner_thread_during_teardown() {
    struct Witness {
        thread: thread::ThreadId,
        dropped: Rc<Cell<bool>>,
    }
    impl Drop for Witness {
        fn drop(&mut self) {
            assert_eq!(thread::current().id(), self.thread);
            self.dropped.set(true);
        }
    }
    let ev = EventLoop::new().unwrap();
    let executor = ForegroundExecutor::new(
        LawnGpuiDispatcher::new(&ev, NonZeroUsize::new(1).unwrap()).unwrap(),
    );
    let dropped = Rc::new(Cell::new(false));
    let witness = Witness {
        thread: thread::current().id(),
        dropped: dropped.clone(),
    };
    executor
        .spawn(async move {
            let _witness = witness;
            std::future::pending::<()>().await;
        })
        .detach();
    assert!(!dropped.get());
    ev.drop_posted();
    assert!(dropped.get());
}

// Even a rejected post on its owner thread can destroy the local future
// normally, rather than invoking the foreign-thread terminal fallback.
#[test]
fn closed_source_loop_rejects_local_task_without_leak_on_owner() {
    struct Witness(Rc<Cell<bool>>);
    impl Drop for Witness {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let ev = EventLoop::new().unwrap();
    let executor = ForegroundExecutor::new(
        LawnGpuiDispatcher::new(&ev, NonZeroUsize::new(1).unwrap()).unwrap(),
    );
    drop(ev);
    let dropped = Rc::new(Cell::new(false));
    let witness = Witness(dropped.clone());
    executor
        .spawn(async move {
            let _witness = witness;
            std::future::pending::<()>().await;
        })
        .detach();
    assert!(
        dropped.get(),
        "owner-thread terminal rejection must release local future"
    );
}
