//! Session-local measurements. These are software events, not RF power readings.
use crate::radio::StatusReport;
use std::time::{Duration, Instant};
use tracing::info;

#[derive(Clone, Copy, Default)]
pub(super) struct Calls {
    pub count: u64,
    elapsed: Duration,
    started: Option<Instant>,
}

impl Calls {
    pub fn start(&mut self, now: Instant) {
        self.count += 1;
        self.started = Some(now);
    }

    pub fn finish(&mut self, now: Instant) -> Option<Duration> {
        let duration = now.saturating_duration_since(self.started.take()?);
        self.elapsed += duration;
        Some(duration)
    }

    pub fn total(&self, now: Instant) -> Duration {
        self.elapsed
            + self
                .started
                .map_or(Duration::ZERO, |start| now.saturating_duration_since(start))
    }
}

#[derive(Default)]
pub(super) struct TxStats {
    pub calls: Calls,
    pub retries: u64,
    pub confirmed: u64,
    start: Option<Instant>,
    end: Option<Instant>,
    key: Option<Duration>,
    release: Option<Duration>,
}

impl TxStats {
    #[cfg(test)]
    pub fn latencies(&self) -> (Option<Duration>, Option<Duration>) {
        (self.key, self.release)
    }
    pub fn start(&mut self, now: Instant) {
        self.calls.start(now);
        self.start = Some(now);
        self.end = None;
        self.key = None;
        self.release = None;
    }

    pub fn observe(&mut self, report: StatusReport) {
        let Some(start) = self.start else { return };
        if report.status.tx {
            self.release = None;
            if self.key.is_none() {
                self.key = report.observed_at.checked_duration_since(start);
                if let Some(latency) = self.key {
                    info!(
                        burst_id = self.calls.count,
                        key_latency_ms = latency.as_millis(),
                        "TX observed"
                    );
                }
            }
        } else if let (Some(_), Some(end), None) = (self.key, self.end, self.release) {
            self.release = report.observed_at.checked_duration_since(end);
        }
    }

    pub fn end(&mut self, now: Instant, retries: u8) {
        if retries == 0 {
            self.end = Some(now);
            if let Some(duration) = self.calls.finish(now) {
                info!(
                    burst_id = self.calls.count,
                    duration_ms = duration.as_millis(),
                    retries,
                    "TX end sent"
                );
                return;
            }
        } else {
            self.retries += 1;
        }
        info!(retries, "TX end sent");
    }

    pub fn confirm(&mut self, now: Instant, retries: u8) {
        let Some(end) = self.end.take() else { return };
        let confirmation_ms = now.saturating_duration_since(end).as_millis();
        if self.start.take().is_some() {
            self.confirmed += 1;
            info!(
                burst_id = self.calls.count,
                key_latency_ms = self.key.map(|d| d.as_millis()),
                release_latency_ms = self.release.map(|d| d.as_millis()),
                confirmation_ms,
                retries,
                "TX off confirmed"
            );
        } else {
            info!(confirmation_ms, retries, "Partial TX off confirmed");
        }
    }
}

/// A one-minute check with a ten-minute heartbeat while idle.
pub(super) struct Summary {
    last_check: Instant,
    last_log: Option<Instant>,
}

impl Summary {
    pub fn new(start: Instant) -> Self {
        Self {
            last_check: start,
            last_log: None,
        }
    }

    pub fn due(&mut self, now: Instant, changed: bool) -> bool {
        if now.duration_since(self.last_check) < Duration::from_secs(60) {
            return false;
        }
        self.last_check = now;
        if !changed
            && self
                .last_log
                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(600))
        {
            return false;
        }
        self.last_log = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_heartbeat_does_not_delay_activity() {
        let t = Instant::now();
        let mut summary = Summary::new(t);
        let minute = |n: u64| t + Duration::from_secs(60 * n);
        assert!(!summary.due(t, true));
        assert!(summary.due(minute(1), false));
        assert!(!summary.due(minute(2), false));
        assert!(summary.due(minute(3), true));
        assert!(!summary.due(minute(12), false));
        assert!(summary.due(minute(13), false));
    }

    #[test]
    fn totals_include_live_calls_and_stop_at_first_end() {
        let t = Instant::now();
        let at = |n| t + Duration::from_secs(n);
        let mut stats = TxStats::default();
        stats.start(t);
        assert_eq!(stats.calls.total(at(1)).as_secs(), 1);
        stats.end(at(2), 0);
        stats.end(at(3), 1);
        stats.confirm(at(4), 1);
        stats.start(at(5));
        assert_eq!(stats.calls.total(at(7)).as_secs(), 4);
        assert_eq!(
            (stats.calls.count, stats.confirmed, stats.retries),
            (2, 1, 1)
        );
    }
}
