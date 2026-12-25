// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DisplayRuntime::wakeDisplays and input-triggered backoff.
use super::{
    callback_native_display_delegate::PowerHandler, display_types::DisplayId,
    native_display_delegate::PowerState,
};
use lawn_toolkit::base::{auto_reset::ScopeGuard, event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

const AUTOMATIC_WAKE_RETRIES: u32 = 4;
const FIRST_WAKE_RETRY_DELAY: Duration = Duration::from_millis(100);
const WAKE_RETRY_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Default)]
struct WakeRetryState {
    failures: u32,
    not_before: Option<Instant>,
}
impl WakeRetryState {
    fn can_start(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|time| now >= time)
    }
    fn failed(&mut self, now: Instant) -> Option<Duration> {
        if self.failures < AUTOMATIC_WAKE_RETRIES {
            let delay = FIRST_WAKE_RETRY_DELAY * (1 << self.failures);
            self.failures += 1;
            Some(delay)
        } else {
            self.failures = 0;
            self.not_before = Some(now + WAKE_RETRY_COOLDOWN);
            None
        }
    }
}
/// Option distinguishes a policy currently borrowed by a transaction from
/// an empty source wake set. Input handling must release its Rust scene
/// borrow before invoking grouped KMS, so activity posts one coalesced call.
pub type WakeTargets = Rc<dyn Fn() -> Option<Vec<DisplayId>>>;
pub struct NativeWakeRetry {
    this: Weak<Self>,
    event_loop: Rc<EventLoop>,
    timer: Rc<Timer>,
    targets: WakeTargets,
    power: PowerHandler,
    state: RefCell<WakeRetryState>,
    progress: Cell<bool>,
    posted: Cell<bool>,
}
impl NativeWakeRetry {
    pub fn new(event_loop: &Rc<EventLoop>, targets: WakeTargets, power: PowerHandler) -> Rc<Self> {
        let timer = Timer::new(event_loop);
        timer.set_single_shot(true);
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            event_loop: event_loop.clone(),
            timer: timer.clone(),
            targets,
            power,
            state: RefCell::default(),
            progress: Cell::new(false),
            posted: Cell::new(false),
        });
        let weak = Rc::downgrade(&this);
        timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.wake();
            }
        });
        this
    }
    pub fn reset(&self) {
        self.timer.stop();
        self.state.replace(WakeRetryState::default());
    }
    pub fn reset_if_empty(&self) {
        if (self.targets)().is_some_and(|targets| targets.is_empty()) {
            self.reset();
        }
    }
    pub fn activity(&self) {
        if self.timer.is_active()
            || !self.state.borrow().can_start(Instant::now())
            || self.posted.replace(true)
        {
            return;
        }
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            if let Some(this) = weak.upgrade() {
                this.posted.set(false);
                if !this.timer.is_active() && this.state.borrow().can_start(Instant::now()) {
                    this.wake();
                }
            }
        });
    }
    fn wake(&self) {
        let Some(targets) = (self.targets)() else {
            // Active native transaction; defer without counting a KMS failure.
            self.activity();
            return;
        };
        if targets.is_empty() || self.progress.replace(true) {
            return;
        }
        let _guard = ScopeGuard::new(|| self.progress.set(false));
        let result = (self.power)(&targets, PowerState::On);
        if result.succeeded {
            self.reset_if_empty();
            return;
        }
        use crate::core::logging::{LogLevel, cf_compositor};
        cf_compositor().log(LogLevel::Warning, |log| {
            log.append(&format!("Unable to wake displays:{}", result.error.message));
        });
        if (self.targets)().is_some_and(|targets| targets.is_empty()) {
            self.reset();
            return;
        }
        if let Some(delay) = self.state.borrow_mut().failed(Instant::now()) {
            let _ = self.timer.start_with(delay);
        }
    }
}
impl Drop for NativeWakeRetry {
    fn drop(&mut self) {
        self.timer.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::display_types::{ConfigurationResult, DisplayError, DisplayErrorCode};
    #[test]
    fn source_wake_backoff_exact_auto_limit_and_cooldown() {
        let mut state = WakeRetryState::default();
        let now = Instant::now();
        for (i, ms) in [100, 200, 400, 800].into_iter().enumerate() {
            assert_eq!(state.failed(now), Some(Duration::from_millis(ms)));
            assert_eq!(state.failures, i as u32 + 1);
        }
        assert_eq!(state.failed(now), None);
        assert!(!state.can_start(now + Duration::from_millis(1999)));
        assert!(state.can_start(now + Duration::from_secs(2)));
        assert_eq!(
            state.failed(now + Duration::from_secs(2)),
            Some(Duration::from_millis(100))
        );
    }
    #[test]
    fn source_native_activity_retries_once_then_cancels_on_success_and_explicit_off() {
        let event_loop = EventLoop::new().unwrap();
        let targets = Rc::new(RefCell::new(vec![DisplayId::new("idle-head")]));
        let count = Rc::new(Cell::new(0));
        let wake = NativeWakeRetry::new(
            &event_loop,
            Rc::new({
                let targets = targets.clone();
                move || Some(targets.borrow().clone())
            }),
            Rc::new({
                let targets = targets.clone();
                let count = count.clone();
                move |ids, state| {
                    assert_eq!(state, PowerState::On);
                    assert_eq!(ids, [DisplayId::new("idle-head")]);
                    count.set(count.get() + 1);
                    if count.get() == 1 || count.get() == 3 {
                        ConfigurationResult {
                            error: DisplayError {
                                code: DisplayErrorCode::CommitFailed,
                                message: "controlled native failure".into(),
                                affected_displays: vec![],
                            },
                            ..Default::default()
                        }
                    } else {
                        targets.borrow_mut().clear();
                        ConfigurationResult {
                            succeeded: true,
                            ..Default::default()
                        }
                    }
                }
            }),
        );
        wake.activity();
        wake.activity();
        let deadline = Instant::now() + Duration::from_secs(2);
        while count.get() < 2 {
            assert!(Instant::now() < deadline);
            event_loop.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!wake.timer.is_active());
        targets.borrow_mut().push(DisplayId::new("idle-head"));
        wake.activity();
        while count.get() < 3 {
            assert!(Instant::now() < deadline);
            event_loop.dispatch().unwrap();
        }
        assert!(wake.timer.is_active());
        // A targeted lid/off request erases idle wake; never retry it.
        targets.borrow_mut().clear();
        wake.reset_if_empty();
        assert!(!wake.timer.is_active());
        let end = Instant::now() + Duration::from_millis(150);
        while Instant::now() < end {
            event_loop.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(count.get(), 3);
    }
}
