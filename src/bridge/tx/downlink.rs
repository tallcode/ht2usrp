//! Translate sequence decisions into playout. The sequence tracker never
//! stores PCM or radio reports. Only the current TX session can own them.
use super::*;
use crate::bridge::usrp::{
    sequence::{Decision, Phase, WINDOW},
    Downlink,
};

pub(super) struct Input {
    seq: u32,
    frame: Option<Frame>,
    at: Instant,
    report: StatusReport,
    rx_busy: bool,
}

impl Transmitter {
    pub(crate) fn history(&self) -> SequenceHistory {
        self.sequence.history()
    }

    pub(super) fn expire_candidate(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.at) >= WINDOW)
        {
            self.pending = None;
        }
    }

    pub(in crate::bridge) fn log_usrp_stats(&self) {
        self.sequence
            .log_stats(self.guard.blocked(Instant::now(), self.policy.watchdog));
    }

    pub(in crate::bridge) fn on_usrp_batch(
        &mut self,
        downlink: &mut Downlink,
        now: Instant,
        report: StatusReport,
        rx_busy: bool,
    ) -> anyhow::Result<bool> {
        let rejected = downlink.rejected;
        let mut received = false;
        downlink.receive(|packet| {
            received = true;
            self.on_usrp_packet(packet.seq, packet.voice, now, report, rx_busy)
        })?;
        Ok(received || rejected != downlink.rejected)
    }

    pub fn on_usrp_packet(
        &mut self,
        seq: u32,
        frame: Option<Frame>,
        now: Instant,
        report: StatusReport,
        rx_busy: bool,
    ) {
        if !self.policy.enabled || matches!(self.state, TxState::Locked) {
            return;
        }
        self.confirm_off(now, report);
        self.expire_candidate(now);
        let phase = match self.state {
            TxState::Idle => Phase::Idle,
            TxState::Sending(_)
            | TxState::Prebuffering {
                released: false, ..
            } => Phase::Active,
            _ => Phase::Ending,
        };
        let idle = matches!(phase, Phase::Idle);
        let expired = self.expired(now);
        if !idle && expired {
            self.sequence.cancel_pending();
            self.pending = None;
        }
        if idle
            && self
                .guard
                .interrupted(now, self.policy.watchdog, report, self.policy.simplex)
        {
            self.guard.reject(now);
            self.pending = None;
            tracing::debug!("TX inhibited: radio activity during USRP confirmation");
        }
        let blocked = self.guard.blocked(now, self.policy.watchdog);
        if idle && blocked && frame.is_some() {
            // Even discarded low numbers may be the start of a new ASL
            // burst during reconnect. They never refresh the TX watchdog.
            self.guard.reject(now);
        }
        let can_reset = idle && expired && !blocked;
        let unavailable = idle
            && (self.busy(report, rx_busy)
                || now.saturating_duration_since(report.observed_at) >= STATUS_MAX_AGE);
        let decision = self
            .sequence
            .observe(seq, frame.is_some(), now, phase, can_reset);
        let packet = Input {
            seq,
            frame,
            at: now,
            report,
            rx_busy,
        };
        match decision {
            Decision::Ignore => {
                // The rejected number can be the start of a restarted ASL
                // call. Never join it when OFF arrives or RX becomes idle,
                // even if its counter has just passed the previous unkey.
                if packet.frame.is_some() && (matches!(phase, Phase::Ending) || unavailable) {
                    self.guard.reject(now);
                    self.pending = None;
                }
            }
            Decision::Interrupt { previous } => {
                warn!(
                    previous,
                    seq, "TX stopped: possible ASL sequence reset during active speech"
                );
                self.safety_stop(now, true);
            }
            Decision::Hold { restart } => {
                if (restart && !can_reset)
                    || unavailable
                    || matches!(phase, Phase::Ending)
                    || blocked
                {
                    if !blocked {
                        tracing::debug!(
                            restart,
                            unavailable,
                            seq,
                            "TX inhibited during USRP confirmation"
                        );
                    }
                    self.guard.reject(now);
                    self.pending = None;
                } else {
                    if idle {
                        self.guard.watch(now, report);
                    }
                    self.pending = Some(packet);
                }
            }
            Decision::CandidateEnd => {
                self.pending = None;
                if expired {
                    self.guard.release();
                }
            }
            Decision::Confirm => {
                if let Some(first) = self.pending.take() {
                    self.accept_input(first);
                    self.accept_input(packet);
                } else {
                    // A local RX pulse or a stop can cancel tentative audio
                    // while the peer is still sending the same utterance.
                    self.guard.reject(now);
                }
            }
            Decision::Reordered => {
                self.accept_input(packet);
                if let Some(mut future) = self.pending.take() {
                    future.at = now;
                    self.accept_input(future);
                }
            }
            Decision::EndAndBlock => {
                self.pending = None;
                self.accept_input(packet);
                self.guard.reject(now);
            }
            Decision::Deliver => {
                self.pending = None;
                self.accept_input(packet);
            }
        }
    }

    fn accept_input(&mut self, input: Input) {
        let Input {
            seq,
            frame,
            at: now,
            report,
            rx_busy,
        } = input;
        let expired = self.expired(now);
        tracing::trace!(
            seq,
            keyed = frame.is_some(),
            queue = self.queue.len(),
            "USRP packet"
        );
        // The runtime drains UDP before prepare(). Never let a late unkey or
        // a new voice packet renew an already expired stream.
        if expired
            && matches!(
                self.state,
                TxState::Sending(_)
                    | TxState::Prebuffering {
                        released: false,
                        ..
                    }
            )
        {
            warn!("TX watchdog: late packet, discarding expired audio");
            self.safety_stop(now, frame.is_some());
            return;
        }
        self.last_activity_at = now;
        let Some(pcm) = frame else {
            self.guard.release();

            self.state = match self.state {
                TxState::Sending(burst) => TxState::Draining(burst),
                TxState::Prebuffering {
                    burst,
                    released: false,
                } => TxState::Prebuffering {
                    burst,
                    released: true,
                },
                _ => return,
            };
            self.queue.push_back(SILENCE); // flush the resampler and SBC filters
            return;
        };
        if self.guard.blocked(now, self.policy.watchdog) {
            self.guard.reject(now);
            return;
        }
        self.guard.release();

        let lead_frames = self.policy.lead_frames;
        let prebuffer_frames = self.policy.prebuffer_frames;
        match self.state {
            TxState::Idle => {
                if self.busy(report, rx_busy)
                    || now.duration_since(report.observed_at) >= STATUS_MAX_AGE
                {
                    warn!("TX inhibited: busy or stale radio state");
                    self.guard.reject(now);
                    return;
                }
                self.queue.resize(lead_frames, SILENCE);
                // Even with prebuffer disabled we have not attempted an audio
                // write yet. A whole UDP batch may be rejected before tick.
                self.state = TxState::Prebuffering {
                    burst: Burst {
                        started_at: now,
                        rx_busy_count: report.activity.rx_busy_count,
                        tx_observed: false,
                        tx_stop_count: report.activity.tx_stop_count,
                    },
                    released: false,
                };
            }
            TxState::Sending(_)
            | TxState::Prebuffering {
                released: false, ..
            } => {}
            // A later key must never undo the preceding unkey, even when
            // the two packets were delivered in the same UDP batch.
            _ => {
                self.guard.reject(now);
                warn!("TX inhibited: previous burst not released");
                return;
            }
        }
        let extra = if matches!(self.state, TxState::Prebuffering { .. }) {
            prebuffer_frames
        } else {
            0
        };
        if self.queue.len() >= lead_frames + 20 + extra {
            warn!("TX queue overrun");
            self.safety_stop(now, true);
            return;
        }
        self.queue.push_back(pcm);
    }
}
