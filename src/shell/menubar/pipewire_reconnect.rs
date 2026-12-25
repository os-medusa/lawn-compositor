// Copyright 2026 The Cutefish Authors
// Use of this source code is governed by a BSD-style license in LICENSE.
use std::time::{Duration, Instant};

pub struct PipeWireReconnectBackoff {
    connected_since: Option<Instant>,
    delay: Duration,
}
impl Default for PipeWireReconnectBackoff {
    fn default() -> Self {
        Self {
            connected_since: None,
            delay: Duration::from_secs(1),
        }
    }
}
impl PipeWireReconnectBackoff {
    pub fn connected(&mut self, now: Instant) {
        self.connected_since = Some(now);
    }
    pub fn failed(&mut self, now: Instant) -> Duration {
        if self
            .connected_since
            .take()
            .is_some_and(|since| now.saturating_duration_since(since) >= Duration::from_secs(10))
        {
            self.delay = Duration::from_secs(1);
        }
        let delay = self.delay;
        self.delay = (2 * delay).min(Duration::from_secs(15));
        delay
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backs_off_and_keeps_trying() {
        let mut retry = PipeWireReconnectBackoff::default();
        let mut now = Instant::now();
        for seconds in [1, 2, 4, 8, 15, 15] {
            let delay = Duration::from_secs(seconds);
            assert_eq!(retry.failed(now), delay);
            now += delay;
        }
    }
    #[test]
    fn only_stable_connections_reset_retry_delay() {
        let mut retry = PipeWireReconnectBackoff::default();
        let now = Instant::now();
        assert_eq!(retry.failed(now), Duration::from_secs(1));
        retry.connected(now + Duration::from_secs(1));
        assert_eq!(
            retry.failed(now + Duration::from_millis(1500)),
            Duration::from_secs(2)
        );
        retry.connected(now + Duration::from_secs(4));
        assert_eq!(
            retry.failed(now + Duration::from_secs(14)),
            Duration::from_secs(1)
        );
    }
}
