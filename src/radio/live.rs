//! Shared state between the audio tick and the single ordered control reader.
use super::StatusReport;
use anyhow::{ensure, Context, Result};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const READBACK_LIMIT: Duration = Duration::from_millis(1500);

pub struct LiveRadioState {
    pub report: Cell<StatusReport>,
    pub refresh: Notify,
    pub(super) start_tx: Notify,
    pub(super) burst: Cell<Option<Instant>>,
    checked_at: Cell<Option<Instant>>,
    #[cfg(test)]
    simulated: Cell<bool>,
}

impl LiveRadioState {
    pub(super) fn monitored(report: StatusReport) -> Self {
        Self {
            report: Cell::new(report),
            refresh: Notify::new(),
            start_tx: Notify::new(),
            burst: Cell::new(None),
            checked_at: Cell::new(None),
            #[cfg(test)]
            simulated: Cell::new(false),
        }
    }

    // Pure audio fixtures have no GAIA peer. Real sessions always use monitored().
    #[cfg(test)]
    pub(crate) fn new(report: StatusReport) -> Self {
        let live = Self::monitored(report);
        live.simulated.set(true);
        live
    }

    #[cfg(test)]
    pub(crate) fn require_tx_checks(&self) {
        self.simulated.set(false);
    }

    /// Begin the readbacks while audio is prebuffering. Continue servicing
    /// USRP, interlocks and timers instead of waiting inside the audio loop.
    pub(crate) fn tx_ready(&self, burst: Option<Instant>, now: Instant) -> Result<bool> {
        #[cfg(test)]
        if self.simulated.get() {
            return Ok(true);
        }
        if self.burst.replace(burst) != burst {
            self.checked_at.set(None);
            if burst.is_some() {
                self.start_tx.notify_one();
            }
        }
        let Some(start) = burst else {
            return Ok(false);
        };
        let checked = self.checked_at.get();
        Self::check_deadline(checked.unwrap_or(start), now)?;
        Ok(checked.is_some())
    }

    fn check_deadline(start: Instant, now: Instant) -> Result<Instant> {
        let deadline = start + READBACK_LIMIT;
        ensure!(now < deadline, "TX settings and memory readback expired");
        Ok(deadline)
    }

    pub(super) fn verified(&self, burst: Instant, requested: Instant, now: Instant) -> Result<()> {
        // A canceled request must never approve a subsequent burst. A reply
        // arriving after the previous deadline cannot bridge a gap either.
        if self.burst.get() == Some(burst) {
            Self::check_deadline(self.checked_at.get().unwrap_or(burst), now)?;
            self.checked_at.set(Some(requested));
        }
        Ok(())
    }

    /// Recheck after blocked or partial audio writes. Status events alone
    /// cannot extend the lifetime of a frequency and settings comparison.
    pub(crate) fn check_tx_write(&self, now: Instant) -> Result<Instant> {
        #[cfg(test)]
        if self.simulated.get() {
            return Ok(now + READBACK_LIMIT);
        }
        let checked_at = self.checked_at.get().context("TX readback missing")?;
        Self::check_deadline(checked_at, now)
    }
}
