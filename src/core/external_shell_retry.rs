//! Time/attempt policy for one already selected Unified supervisor only.
//! Native admission comes from its real retained owner, never from this state.
use super::{MAX_FAILURES, retry_delay};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Active,
    Inactive,
    Terminal,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Pending(Instant),
    Running {
        interrupted: bool,
        withdrawing: bool,
    },
    Exhausted,
    Terminal,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    Launch,
    Withdraw,
    Wait,
    After(Duration),
    Stop,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Exit {
    Retry { interrupted: bool, delay: Duration },
    Exhausted,
    Terminal,
    Ignored,
}
pub(super) struct Policy {
    phase: Phase,
    failures: u32,
}
impl Policy {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            phase: Phase::Pending(now),
            failures: 0,
        }
    }
    /// An actual session observer records this synchronously so a quick
    /// inactive/active edge cannot turn a withdrawn child into a crash.
    pub(super) fn inactive(&mut self) {
        if let Phase::Running { withdrawing, .. } = self.phase {
            self.phase = Phase::Running {
                interrupted: true,
                withdrawing,
            };
        }
    }
    pub(super) fn stop(&mut self) {
        self.phase = Phase::Terminal;
    }
    pub(super) fn next(&mut self, gate: Gate, now: Instant) -> Start {
        if gate == Gate::Terminal || self.phase == Phase::Terminal {
            self.stop();
            return Start::Stop;
        }
        if gate == Gate::Inactive {
            self.inactive();
        }
        if self.phase
            == (Phase::Running {
                interrupted: true,
                withdrawing: false,
            })
        {
            // Even a quick inactive/active edge invalidates this process's
            // old role scope. The original direct child must be reaped once.
            self.phase = Phase::Running {
                interrupted: true,
                withdrawing: true,
            };
            return Start::Withdraw;
        }
        if gate == Gate::Inactive {
            return Start::Wait;
        }
        match self.phase {
            Phase::Pending(due) if due <= now => {
                self.phase = Phase::Running {
                    interrupted: false,
                    withdrawing: false,
                };
                Start::Launch
            }
            Phase::Pending(due) => Start::After(due.saturating_duration_since(now)),
            _ => Start::Wait,
        }
    }
    /// No process was spawned because the exact active publisher had not
    /// supplied a current proof. Restore pending without charging a crash;
    /// only an actual owner notification may try again.
    pub(super) fn defer_unstarted(&mut self, now: Instant) {
        if matches!(self.phase, Phase::Running { .. }) {
            self.phase = Phase::Pending(now);
        }
    }

    pub(super) fn ended(&mut self, gate: Gate, stable_uptime: bool, now: Instant) -> Exit {
        if gate == Gate::Terminal || self.phase == Phase::Terminal {
            self.stop();
            return Exit::Terminal;
        }
        let Phase::Running { interrupted, .. } = self.phase else {
            return Exit::Ignored;
        };
        let interrupted = interrupted || gate == Gate::Inactive;
        if !interrupted {
            // Preserve the legacy bounded consecutive-crash rule, including
            // its continuous stable-uptime reset; lock/sleep alone resets none.
            if stable_uptime {
                self.failures = 0;
            }
            self.failures = self.failures.saturating_add(1);
        }
        if self.failures > MAX_FAILURES {
            self.phase = Phase::Exhausted;
            return Exit::Exhausted;
        }
        // An expected withdrawal still clocks at least the baseline delay,
        // or the current failure budget's delay. Inactive time may elapse
        // it, but a rapid unlock cannot skip it or revive exhausted retries.
        let Some(delay) = retry_delay(self.failures.max(1)) else {
            self.stop();
            return Exit::Terminal;
        };
        let Some(due) = now.checked_add(delay) else {
            self.stop();
            return Exit::Terminal;
        };
        self.phase = Phase::Pending(due);
        Exit::Retry { interrupted, delay }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_session_waits_without_consuming_or_skipping_backoff() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        assert_eq!(policy.next(Gate::Inactive, t), Start::Wait);
        assert_eq!(policy.next(Gate::Active, t), Start::Launch);
        assert_eq!(
            policy.ended(Gate::Active, false, t),
            Exit::Retry {
                interrupted: false,
                delay: Duration::from_secs(1)
            }
        );
        let half = t + Duration::from_millis(500);
        assert_eq!(policy.next(Gate::Inactive, half), Start::Wait);
        assert_eq!(
            policy.next(Gate::Active, half),
            Start::After(Duration::from_millis(500))
        );
        assert_eq!(
            policy.next(Gate::Inactive, t + Duration::from_secs(100)),
            Start::Wait
        );
        assert_eq!(
            policy.next(Gate::Active, t + Duration::from_secs(100)),
            Start::Launch
        );
        assert_eq!(policy.failures, 1);
    }
    #[test]
    fn lifecycle_exit_preserves_real_crash_count_even_after_quick_resume() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        assert_eq!(policy.next(Gate::Active, t), Start::Launch);
        assert!(matches!(
            policy.ended(Gate::Active, false, t),
            Exit::Retry {
                interrupted: false,
                ..
            }
        ));
        let next = t + Duration::from_secs(1);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        policy.inactive(); // real owner edge before the process is reaped
        assert_eq!(policy.next(Gate::Active, next), Start::Withdraw);
        assert_eq!(policy.next(Gate::Active, next), Start::Wait);
        assert_eq!(
            policy.ended(Gate::Active, true, next),
            Exit::Retry {
                interrupted: true,
                delay: Duration::from_secs(1),
            }
        );
        assert_eq!(policy.failures, 1);
        assert_eq!(
            policy.next(Gate::Active, next),
            Start::After(Duration::from_secs(1))
        );
    }
    #[test]
    fn interruption_waits_for_exact_reap_and_terminal_owner_never_restarts() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        assert_eq!(policy.next(Gate::Active, t), Start::Launch);
        assert_eq!(policy.next(Gate::Inactive, t), Start::Withdraw);
        assert_eq!(policy.next(Gate::Inactive, t), Start::Wait);
        assert_eq!(
            policy.next(Gate::Active, t + Duration::from_secs(10)),
            Start::Wait
        );
        assert_eq!(
            policy.ended(Gate::Inactive, false, t),
            Exit::Retry {
                interrupted: true,
                delay: Duration::from_secs(1),
            }
        );
        assert_eq!(policy.failures, 0);
        assert_eq!(
            policy.next(Gate::Inactive, t + Duration::from_secs(10)),
            Start::Wait
        );
        assert_eq!(
            policy.next(Gate::Active, t + Duration::from_secs(10)),
            Start::Launch
        );
        assert_eq!(
            policy.next(Gate::Terminal, t + Duration::from_secs(10)),
            Start::Stop
        );
        assert_eq!(
            policy.ended(Gate::Active, false, t + Duration::from_secs(11)),
            Exit::Terminal
        );
        assert_eq!(
            policy.next(Gate::Active, t + Duration::from_secs(12)),
            Start::Stop
        );
    }

    #[test]
    fn unavailable_current_proof_without_spawn_preserves_crashes() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        assert_eq!(policy.next(Gate::Active, t), Start::Launch);
        assert!(matches!(
            policy.ended(Gate::Active, false, t),
            Exit::Retry { .. }
        ));
        let next = t + Duration::from_secs(1);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        policy.defer_unstarted(next);
        assert_eq!(policy.failures, 1);
        assert_eq!(policy.next(Gate::Inactive, next), Start::Wait);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        policy.defer_unstarted(next);
        assert_eq!(policy.failures, 1);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        assert_eq!(
            policy.ended(Gate::Active, false, next),
            Exit::Retry {
                interrupted: false,
                delay: Duration::from_secs(2),
            }
        );
    }

    #[test]
    fn only_a_real_continuously_active_stable_exit_resets_crash_backoff() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        assert_eq!(policy.next(Gate::Active, t), Start::Launch);
        assert_eq!(
            policy.ended(Gate::Active, false, t),
            Exit::Retry {
                interrupted: false,
                delay: Duration::from_secs(1)
            }
        );
        let next = t + Duration::from_secs(1);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        assert_eq!(
            policy.ended(Gate::Active, false, next),
            Exit::Retry {
                interrupted: false,
                delay: Duration::from_secs(2)
            }
        );
        let next = next + Duration::from_secs(2);
        assert_eq!(policy.next(Gate::Active, next), Start::Launch);
        assert_eq!(
            policy.ended(Gate::Active, true, next),
            Exit::Retry {
                interrupted: false,
                delay: Duration::from_secs(1)
            }
        );
        assert_eq!(policy.failures, 1);
    }

    #[test]
    fn exhausted_and_terminal_plans_never_resume_on_session_edges() {
        let t = Instant::now();
        let mut policy = Policy::new(t);
        let mut now = t;
        for failure in 1..=MAX_FAILURES + 1 {
            assert_eq!(policy.next(Gate::Active, now), Start::Launch);
            match policy.ended(Gate::Active, false, now) {
                Exit::Retry { delay, .. } => now += delay,
                Exit::Exhausted => assert_eq!(failure, MAX_FAILURES + 1),
                _ => panic!("unexpected retry disposition"),
            }
        }
        assert_eq!(policy.next(Gate::Inactive, now), Start::Wait);
        assert_eq!(policy.next(Gate::Active, now), Start::Wait);
        assert_eq!(policy.next(Gate::Terminal, now), Start::Stop);
        assert_eq!(policy.next(Gate::Active, now), Start::Stop);
        let mut pending = Policy::new(t);
        assert_eq!(pending.next(Gate::Terminal, t), Start::Stop);
        assert_eq!(pending.next(Gate::Active, t), Start::Stop);
    }
}
