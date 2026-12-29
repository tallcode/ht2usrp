//! A refused utterance outlives individual candidates. Its timer is
//! separate from the trusted activity that drives the TX watchdog.
use super::StatusReport;
use std::time::{Duration, Instant};

struct Candidate {
    at: Instant,
    rx_busy_count: u64,
    tx_stop_count: u64,
}

pub(super) struct BurstGuard {
    rejected_at: Option<Instant>,
    candidate: Option<Candidate>,
}

impl BurstGuard {
    pub fn startup(now: Instant) -> Self {
        Self {
            rejected_at: Some(now),
            candidate: None,
        }
    }
    // Retain the radio edge counters beyond the shorter PCM expiry time.
    pub fn watch(&mut self, at: Instant, report: StatusReport) {
        self.candidate = Some(Candidate {
            at,
            rx_busy_count: report.activity.rx_busy_count,
            tx_stop_count: report.activity.tx_stop_count,
        });
    }

    pub fn watching(&self, now: Instant, watchdog: Duration) -> bool {
        self.candidate
            .as_ref()
            .is_some_and(|c| now.saturating_duration_since(c.at) < watchdog)
    }

    pub fn interrupted(
        &self,
        now: Instant,
        watchdog: Duration,
        report: StatusReport,
        simplex: bool,
    ) -> bool {
        self.watching(now, watchdog)
            && self.candidate.as_ref().is_some_and(|c| {
                report.activity.tx_stop_count != c.tx_stop_count
                    || (simplex && report.activity.rx_busy_count != c.rx_busy_count)
            })
    }

    pub fn is_set(&self) -> bool {
        self.rejected_at.is_some()
    }
    pub fn extend(&mut self, now: Instant) {
        if self.is_set() {
            self.reject(now);
        }
    }
    pub fn reject(&mut self, now: Instant) {
        self.candidate = None;
        self.rejected_at = Some(now);
    }
    pub fn blocked(&self, now: Instant, watchdog: Duration) -> bool {
        self.rejected_at
            .is_some_and(|at| now.saturating_duration_since(at) < watchdog)
    }
    pub fn release(&mut self) {
        self.candidate = None;
        self.rejected_at = None;
    }
}
