//! RF playout and interlocks. Only the caller owns the socket. An End decision
//! stays pending across cancellation until on_audio_end_sent commits the write.
mod downlink;
mod interlock;
use super::usrp::sequence::Sequence;
pub(crate) use super::usrp::sequence::SequenceHistory;
use interlock::BurstGuard;

use crate::{
    audio::{Frame, SILENCE},
    config::{Mode, StationConfig},
    radio::StatusReport,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tracing::{error, info, warn};

pub const STATUS_MAX_AGE: Duration = Duration::from_secs(3);
const START_LIMIT: Duration = Duration::from_millis(400);
const END_RETRY_LIMIT: u8 = 2;
const ECHO_HOLD: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Idle,
    Voice(usize),
    End,
}

#[derive(Debug, Clone, Copy)]
struct Burst {
    started_at: Instant,
    rx_busy_count: u64,
    tx_observed: bool,
    tx_stop_count: u64,
}

#[derive(Debug, Clone, Copy)]
enum TxState {
    Idle,
    // A short utterance can be released before the first audio write.
    Prebuffering { burst: Burst, released: bool },
    Sending(Burst),
    Draining(Burst),
    Stopping,
    AwaitingOff { sent_at: Instant, retries: u8 },
    Locked,
}

/// The socket can outlive either radio's control loop.
#[derive(Debug, PartialEq, Eq)]
pub enum Cleanup {
    None,
    SendEnd { attempt: u8 },
    Unconfirmed,
}

/// Snapshot only the fields used for playout, in their native units.
struct TxPolicy {
    enabled: bool,
    simplex: bool,
    watchdog: Duration,
    max_duration: Duration,
    lead_frames: usize,
    prebuffer_frames: usize,
    end_retry_delay: Duration,
    key_settle: Duration,
}

impl From<&StationConfig> for TxPolicy {
    fn from(cfg: &StationConfig) -> Self {
        // On the tested N7600, TX appeared 114..149 ms after the first
        // write and cleared 813..880 ms after End. The first OFF poll
        // for a short call can precede the delayed TX assertion.
        let (key_settle, end_retry_delay) = match cfg.output().model {
            Some(crate::config::Model::VrN7600) => {
                (Duration::from_millis(200), Duration::from_secs(1))
            }
            _ => (Duration::ZERO, Duration::from_millis(500)),
        };
        Self {
            enabled: cfg.tx_enabled,
            simplex: cfg.mode == Mode::Simplex,
            watchdog: Duration::from_millis(cfg.watchdog_ms),
            max_duration: Duration::from_secs(cfg.max_tx_seconds),
            lead_frames: (cfg.lead_ms / 20) as usize,
            prebuffer_frames: (cfg.output().prebuffer_ms() / 20) as usize,
            end_retry_delay,
            key_settle,
        }
    }
}

pub struct Transmitter {
    policy: TxPolicy,
    pub(super) safety_stops: u64,
    state: TxState,
    queue: VecDeque<Frame>,
    sequence: Sequence,
    guard: BurstGuard,
    pending: Option<downlink::Input>,
    // Last downlink packet while sending. After a forced stop, only the
    // interval during which we can read UDP again counts towards idle.
    last_activity_at: Instant,
    echo_until: Option<Instant>,
    // Even a partial first AOC packet owes cleanup, but cannot yet be
    // treated as keyed: RX must still be able to cancel the remaining bytes.
    first_fragment: Option<Instant>,
    earliest_off_poll: Option<Instant>,
    pub(super) stats: super::stats::TxStats,
}

impl Transmitter {
    pub fn new(cfg: &StationConfig, now: Instant) -> Self {
        Self::with_history(cfg, now, SequenceHistory::default())
    }

    pub(crate) fn with_history(
        cfg: &StationConfig,
        now: Instant,
        history: SequenceHistory,
    ) -> Self {
        Self {
            policy: cfg.into(),
            safety_stops: 0,
            state: TxState::Idle,
            queue: VecDeque::new(),
            sequence: Sequence::restore(history),
            guard: BurstGuard::startup(now),
            pending: None,
            last_activity_at: now,
            echo_until: None,
            first_fragment: None,
            earliest_off_poll: None,
            stats: Default::default(),
        }
    }

    pub fn queued_frames(&self) -> usize {
        self.queue.len()
    }

    pub fn muted(&self, now: Instant) -> bool {
        self.policy.simplex
            && (matches!(
                self.state,
                TxState::Sending(_) | TxState::Draining(_) | TxState::Stopping
            ) || self.echo_until.is_some_and(|until| now < until))
    }

    fn busy(&self, report: StatusReport, rx_busy: bool) -> bool {
        let status = report.status;
        status.tx
            || (self.policy.simplex
                && (rx_busy || status.rx || status.sq || report.activity.rx_poll_conflict))
    }

    fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.last_activity_at) >= self.policy.watchdog
    }

    fn confirmed_off(&self, report: StatusReport, sent_at: Instant) -> bool {
        !report.status.tx
            && report.off_confirmed_at.is_some_and(|request| {
                request > sent_at && self.earliest_off_poll.is_none_or(|at| request >= at)
            })
    }

    /// A queued event can arrive late on the independent control stream.
    /// Only a poll started strictly after the latest audio write may confirm it.
    fn confirm_off(&mut self, now: Instant, report: StatusReport) {
        self.stats.observe(report);
        if let TxState::AwaitingOff { sent_at, retries } = self.state {
            if self.confirmed_off(report, sent_at) {
                self.state = TxState::Idle;
                self.earliest_off_poll = None;
                self.stats.confirm(now, retries);
            }
        }
    }

    pub fn cleanup(&self, report: StatusReport) -> Cleanup {
        match self.state {
            TxState::Prebuffering { .. } if self.first_fragment.is_some() => {
                Cleanup::SendEnd { attempt: 1 }
            }
            TxState::Idle | TxState::Prebuffering { .. } => Cleanup::None,
            TxState::Sending(_) | TxState::Draining(_) | TxState::Stopping => {
                Cleanup::SendEnd { attempt: 1 }
            }
            TxState::AwaitingOff { sent_at, .. } if self.confirmed_off(report, sent_at) => {
                Cleanup::None
            }
            TxState::AwaitingOff { retries, .. } if retries < END_RETRY_LIMIT => Cleanup::SendEnd {
                attempt: retries + 2,
            },
            TxState::AwaitingOff { .. } | TxState::Locked => Cleanup::Unconfirmed,
        }
    }

    fn safety_stop(&mut self, now: Instant, inhibit_burst: bool) -> Action {
        self.sequence.cancel_pending();
        self.pending = None;
        self.safety_stops += 1;
        self.queue.clear();
        if inhibit_burst {
            self.guard.reject(now);
        } else {
            self.guard.release();
        }
        // A blocked write may have left the rest of this same burst queued
        // in the UDP socket. Its timeout does not prove an idle gap.
        self.last_activity_at = now;
        if matches!(self.state, TxState::Prebuffering { .. }) && self.first_fragment.is_none() {
            self.state = TxState::Idle;
            Action::Idle
        } else {
            self.state = TxState::Stopping;
            Action::End
        }
    }

    /// RX audio can arrive and finish entirely between two transmit ticks,
    /// or while the first voice write is waiting for socket capacity.
    pub(super) fn on_local_rx_busy(&mut self, now: Instant) {
        if !self.policy.simplex {
            return;
        }
        if self.guard.watching(now, self.policy.watchdog) && matches!(self.state, TxState::Idle) {
            self.guard.reject(now);
            self.pending = None;
        }
        if let TxState::Prebuffering { released, .. } = self.state {
            warn!("TX cancelled before keying: RX audio");
            self.safety_stop(now, self.guard.is_set() || !released);
        }
    }

    /// Choose the next action without assuming that the first voice byte
    /// reached the radio. A pending write can still be cancelled by RX.
    pub(super) fn prepare(&mut self, now: Instant, report: StatusReport, rx_busy: bool) -> Action {
        self.expire_candidate(now);
        self.confirm_off(now, report);
        match self.state {
            TxState::Idle | TxState::Locked => return Action::Idle,
            TxState::Stopping => return Action::End,
            TxState::AwaitingOff { sent_at, retries } => {
                // A transient idle notification cannot suppress a later
                // TX-on query's retry. Only confirm_off() accepts proof of OFF.
                let last_tx_on = report
                    .activity
                    .last_tx_on
                    .or_else(|| report.status.tx.then_some(report.observed_at));
                if last_tx_on.is_some_and(|at| {
                    at.saturating_duration_since(sent_at) >= self.policy.end_retry_delay
                }) {
                    if retries < END_RETRY_LIMIT {
                        warn!(retry = retries + 1, "TX still asserted, repeating AudioEnd");
                        return Action::End;
                    }
                    self.state = TxState::Locked;
                    error!("Radio still transmitting after AudioEnd retries. Check immediately! TX locked for this session");
                }
                return Action::Idle;
            }
            _ => {}
        }
        if let Err(action) = self.pending_write(now, report, rx_busy) {
            return action;
        }
        match self.state {
            TxState::Prebuffering { released, .. } => {
                let frames = self.policy.prebuffer_frames;
                if !released && self.queue.len() < frames {
                    return Action::Idle;
                }
                Action::Voice(frames.max(1).min(self.queue.len()))
            }
            TxState::Draining(_) if self.queue.is_empty() => {
                self.state = TxState::Stopping;
                Action::End
            }
            _ => Action::Voice(1),
        }
    }

    /// Recheck before every nonblocking write, including partial writes. The
    /// deadline bounds waits when there is no further socket or radio activity.
    pub(super) fn pending_write(
        &mut self,
        now: Instant,
        report: StatusReport,
        rx_busy: bool,
    ) -> Result<Instant, Action> {
        let (burst, released) = match self.state {
            TxState::Prebuffering {
                burst, released, ..
            } => (burst, released),
            TxState::Sending(burst) => (burst, false),
            TxState::Draining(burst) => (burst, true),
            TxState::Stopping => return Err(Action::End),
            TxState::Idle if self.guard.is_set() => {
                // RX cancelled the pending write while we were waiting.
                self.guard.extend(now);
                self.last_activity_at = now;
                return Err(Action::Idle);
            }
            _ => return Err(Action::Idle),
        };
        let limit_at = burst.started_at + self.policy.max_duration;
        let stale_at = report.observed_at + STATUS_MAX_AGE;
        let watchdog_at = self.last_activity_at + self.policy.watchdog;
        let mut deadline = limit_at.min(stale_at);
        if matches!(self.state, TxState::Prebuffering { .. }) {
            deadline = deadline.min(burst.started_at + START_LIMIT);
        }
        if !released {
            deadline = deadline.min(watchdog_at);
        }
        let inhibit = self.guard.is_set() || !released;
        if now >= deadline {
            warn!(
                limit = now >= limit_at,
                stale = now >= stale_at,
                start_timeout = matches!(self.state, TxState::Prebuffering { .. })
                    && now >= burst.started_at + START_LIMIT,
                expired = !released && now >= watchdog_at,
                "TX safety stop"
            );
            return Err(self.safety_stop(now, inhibit));
        }

        // An ON -> OFF sequence can fit inside a single control read. Check
        // every edge since the start of this burst, not just the latest bit.
        if report.activity.tx_stop_count != burst.tx_stop_count
            || (burst.tx_observed && !report.status.tx)
        {
            warn!("TX stopped by radio");
            return Err(self.safety_stop(now, inhibit));
        }
        // A prebuffer can span many packets. Until the radio asserts TX,
        // an RX edge still forbids completing this simplex transmission.
        if !burst.tx_observed
            && self.policy.simplex
            && (rx_busy
                || report.status.rx
                || report.status.sq
                || report.activity.rx_poll_conflict
                || report.activity.rx_busy_count != burst.rx_busy_count)
        {
            warn!("TX cancelled before keying: RX busy");
            return Err(self.safety_stop(now, inhibit));
        }
        match &mut self.state {
            TxState::Prebuffering { .. } if report.status.tx => {
                warn!("TX cancelled before keying: TX busy");
                return Err(self.safety_stop(now, inhibit));
            }
            TxState::Prebuffering { .. } => {}
            TxState::Sending(burst) | TxState::Draining(burst) => {
                burst.tx_observed |= report.status.tx;
            }
            _ => unreachable!("only pending voice writes reach the interlocks"),
        }
        Ok(deadline)
    }

    /// Start control validation in parallel with prebuffering. A short,
    /// already released utterance must not key long after its source stopped.
    pub(super) fn gate_voice(
        &mut self,
        action: Action,
        live: &crate::radio::LiveRadioState,
        now: Instant,
    ) -> anyhow::Result<Action> {
        let start = match self.state {
            TxState::Prebuffering { burst, .. }
            | TxState::Sending(burst)
            | TxState::Draining(burst) => Some(burst.started_at),
            _ => None,
        };
        if !live.tx_ready(start, now)? && matches!(action, Action::Voice(_)) {
            return Ok(Action::Idle);
        }
        Ok(action)
    }

    pub(super) fn on_voice_write(&mut self, now: Instant, first_packet_complete: bool) {
        if let TxState::Prebuffering {
            burst, released, ..
        } = self.state
        {
            if !first_packet_complete {
                self.first_fragment.get_or_insert(now);
                return;
            }
            let started = self.first_fragment.take().unwrap_or(now);
            self.earliest_off_poll = Some(now + self.policy.key_settle);
            self.stats.start(started);
            self.state = if released {
                TxState::Draining(burst)
            } else {
                TxState::Sending(burst)
            };
            info!(
                burst_id = self.stats.calls.count,
                configured_prebuffer_ms = self.policy.prebuffer_frames * 20,
                "TX start"
            );
        }
    }

    #[cfg(test)]
    pub(super) fn on_voice_written(&mut self) {
        self.on_voice_write(Instant::now(), true);
    }

    /// Synchronous state-machine tests model a fully successful write.
    #[cfg(test)]
    pub fn tick(&mut self, now: Instant, report: StatusReport, rx_busy: bool) -> Action {
        let action = self.prepare(now, report, rx_busy);
        if matches!(action, Action::Voice(_)) {
            self.on_voice_write(now, true);
        }
        action
    }

    pub fn next_voice_frame(&mut self) -> Frame {
        self.queue.pop_front().unwrap_or(SILENCE)
    }

    pub fn on_audio_end_sent(&mut self, now: Instant) {
        self.first_fragment = None;
        let retries = match self.state {
            TxState::AwaitingOff { retries, .. } => retries + 1,
            _ => 0,
        };
        self.queue.clear();
        if self.guard.is_set() {
            // The AudioEnd write itself can outlast the watchdog too.
            self.guard.extend(now);
            self.last_activity_at = now;
        }
        self.echo_until = Some(now + ECHO_HOLD);
        self.state = TxState::AwaitingOff {
            sent_at: now,
            retries,
        };
        self.stats.end(now, retries);
    }

    #[cfg(test)]
    pub fn active(&self) -> bool {
        matches!(
            self.state,
            TxState::Prebuffering { .. }
                | TxState::Sending(_)
                | TxState::Draining(_)
                | TxState::Stopping
        )
    }
}

#[cfg(test)]
mod tests;
