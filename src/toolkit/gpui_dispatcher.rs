// SPDX-License-Identifier: BSD-3-Clause
//! GPUI's real production executor on the compositor's existing Toolkit
//! event loop. The embedded host owns the application/window lifetime; this
//! adapter does not start another UI loop or connect to a display server.
#![allow(unsafe_code)]
use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
};
use lawn_toolkit::base::event_loop::{EventLoop, LoopHandle};
use std::{
    cell::RefCell,
    io,
    num::NonZeroUsize,
    rc::Rc,
    sync::{Arc, Mutex},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

/// The same GPUI priority worker queue used by its native Linux backend;
/// foreground and delayed GPUI work share Lawn's existing epoll/timerfd.
/// The app owner must stop its GPUI app before destroying its source loop.
pub struct LawnGpuiDispatcher {
    host: LoopHandle,
    main_thread: ThreadId,
    background: PriorityQueueSender<RunnableVariant>,
}

impl LawnGpuiDispatcher {
    /// Construct on the thread that dispatches `event_loop`. Workers are
    /// bounded by the caller's pool size and exit when the last dispatcher
    /// sender is released (not when another shell component is hidden).
    pub fn new(event_loop: &Rc<EventLoop>, workers: NonZeroUsize) -> io::Result<Arc<Self>> {
        let (background, receiver) = PriorityQueueReceiver::<RunnableVariant>::new();
        for i in 0..workers.get() {
            let worker = receiver.clone();
            // As with GPUI Linux's worker pool, the queue sender controls
            // termination. Joining from a worker holding the last Arc
            // would deadlock, so the OS handle is detached.
            thread::Builder::new()
                .name(format!("lawn-gpui-worker-{i}"))
                .spawn(move || {
                    for task in worker.iter() {
                        task.run();
                    }
                })?;
        }
        Ok(Arc::new(Self {
            host: event_loop.handle(),
            main_thread: thread::current().id(),
            background,
        }))
    }

    /// LoopHandle takes ownership of a closure even when the destination
    /// has closed. Keep the runnable recoverable until posting succeeds.
    /// GPUI local futures can contain !Send data: their cancellation/drop
    /// must run on the source thread. Follow GPUI Linux's terminal-only
    /// leak fallback if the owner loop is already gone and a foreign
    /// thread races shutdown. During normal shell retirement, always keep
    /// the existing event loop alive to cancel queued app tasks in order.
    fn post_runnable(
        &self,
        runnable: RunnableVariant,
        run: impl FnOnce(&EventLoop, RunnableVariant) + Send + 'static,
    ) {
        let recover = Arc::new(Mutex::new(Some(runnable)));
        let queued = recover.clone();
        if !self.host.post(move |ev| {
            let task = queued.lock().unwrap().take();
            if let Some(task) = task {
                run(ev, task);
            }
        }) && let Some(task) = recover.lock().unwrap().take()
        {
            if self.is_main_thread() {
                drop(task);
            } else {
                // Same terminal shutdown case as GPUI's Linux dispatcher:
                // cannot legally drop a !Send local future on this thread.
                std::mem::forget(task);
            }
        }
    }
}

impl PlatformDispatcher for LawnGpuiDispatcher {
    fn is_main_thread(&self) -> bool {
        self.main_thread == thread::current().id()
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        if priority == Priority::RealtimeAudio {
            self.spawn_realtime(Box::new(move || {
                runnable.run();
            }));
        } else if self.background.send(priority, runnable).is_err() {
            // While a dispatcher sender exists, workers should still
            // receive. Mirror the native GPUI dispatcher: unexpected loss
            // of the pool is a real error, not a silently canceled task.
            panic!("GPUI background worker queue unexpectedly disconnected");
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, _priority: Priority) {
        // GPUI's ForegroundExecutor is FIFO irrespective of requested
        // priority. Post, never synchronously re-enter the current App.
        self.post_runnable(runnable, |_, task| {
            task.run();
        });
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        let scheduled = Instant::now();
        self.post_runnable(runnable, move |ev, task| {
            // Measure from scheduling, not when the source loop receives
            // this callback (it may already have been busy past deadline).
            let remaining = duration.saturating_sub(scheduled.elapsed());
            let task = RefCell::new(Some(task));
            ev.start_timer(remaining, false, move |_| {
                let task = task.borrow_mut().take();
                if let Some(task) = task {
                    task.run();
                }
            })
            .expect("GPUI source timer registration failed");
        });
    }

    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        thread::Builder::new()
            .name("lawn-gpui-realtime".into())
            .spawn(move || {
                // As in the GPUI native Linux dispatcher, a dedicated
                // worker attempts FIFO scheduling. Lack of privilege
                // retains ordinary scheduling; it doesn't fake RT.
                let param = libc::sched_param { sched_priority: 65 };
                // SAFETY: this is the current live Rust thread and
                // sched_param is initialized for the POSIX ABI.
                let result = unsafe {
                    libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param)
                };
                if result != 0 {
                    // No realtime permission is usual for an unprivileged
                    // embedded shell. Do not fail the requested work.
                    crate::core::logging::cf_compositor().log(
                        crate::core::logging::LogLevel::Warning,
                        |log| {
                            log.append(format_args!(
                                "GPUI realtime worker uses normal scheduling: errno {result}"
                            ));
                        },
                    );
                }
                f();
            })
            .expect("GPUI realtime worker could not start");
    }
}
