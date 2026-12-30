//! USRP voice and unkey share a wrapping counter. No packet identifies
//! the ASL process. Keep confirmed progress separate from tentative traffic.
pub(crate) use super::resync::WINDOW;
use super::resync::{Kind, Probe, Stamp};
use crate::bridge::TICK;
use std::time::Instant;
use tracing::{debug, info, trace};

// Treat the last 32 sequence numbers as ordinary delayed datagrams.
// At natural rollover allow one receive batch to straddle u32::MAX.
const RECENT: u32 = 32;
const HALF_RANGE: u32 = 1 << 31;

/// The only state shared across Bluetooth connections, never audio.
#[derive(Default, Clone, Copy)]
pub(crate) struct SequenceHistory {
    last: Option<Stamp>,
    previous_high: Option<u32>,
}

#[derive(Default)]
struct Counters {
    duplicates: u64,
    backwards: u64,
    missing: u64,
    candidates: u64,
    restarts: u64,
    rejected_voice: u64,
    rejected_unkey: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Idle,
    Active,
    Ending,
}

pub(crate) enum Decision {
    Ignore,
    Hold { restart: bool },
    // Only a boundary for a pending restart, never a new high-water mark.
    CandidateEnd,
    Deliver,
    Confirm,
    Reordered,
    // An earlier unkey arrived after the next speaker's first voice.
    EndAndBlock,
    // A restarted counter may already have crossed the old one.
    Interrupt { previous: u32 },
}

#[derive(Default)]
pub(crate) struct Sequence {
    history: SequenceHistory,
    restored: bool,
    probe: Option<Probe>,
    // Stop-only evidence cannot replace a held gap. Otherwise a stale
    // zero between a new speaker and the preceding unkey loses the boundary.
    interruption: Option<Probe>,
    // All datagrams drained together share one time budget.
    batch: Option<(Instant, Stamp)>,
    stats: Counters,
}

impl Sequence {
    pub fn restore(history: SequenceHistory) -> Self {
        Self {
            restored: history.last.is_some(),
            history,
            ..Self::default()
        }
    }

    pub fn history(&self) -> SequenceHistory {
        self.history
    }

    pub fn log_stats(&self, inhibited: bool) {
        let s = &self.stats;
        info!(
            usrp_last_seq=?self.history.last.map(|p| p.seq),
            usrp_duplicates=s.duplicates, usrp_out_of_order=s.backwards,
            usrp_missing=s.missing, usrp_restart_candidates=s.candidates,
            usrp_restart_confirmed=s.restarts, usrp_rejected_voice=s.rejected_voice,
            usrp_rejected_unkey=s.rejected_unkey, tx_inhibited=inhibited,
            "USRP downlink"
        );
    }

    pub fn cancel_pending(&mut self) {
        self.probe = None;
        self.interruption = None;
    }

    fn commit(&mut self, p: Stamp) {
        self.cancel_pending();
        self.restored = false;
        self.history.last = Some(p);
        if self.history.previous_high.is_some_and(|h| p.seq >= h) {
            self.history.previous_high = None;
        }
    }

    fn reject(&mut self, p: Stamp, voice: bool) -> Decision {
        trace!(seq = p.seq, keyed = voice, "USRP packet rejected");
        if voice {
            self.stats.rejected_voice += 1;
        } else {
            self.stats.rejected_unkey += 1;
        }
        Decision::Ignore
    }

    // Start at the last trusted packet *before* this batch. Recomputing
    // elapsed time after each voice would incorrectly reject a trailing unkey.
    fn plausible(&mut self, last: Stamp, p: Stamp) -> bool {
        let base = match self.batch {
            Some((at, start)) if at == p.at => start,
            _ => {
                self.batch = Some((p.at, last));
                last
            }
        };
        let ticks = p.at.saturating_duration_since(base.at).as_nanos() / TICK.as_nanos();
        u128::from(p.seq.wrapping_sub(base.seq)) <= ticks + 2
    }

    fn restart(&mut self, last: Stamp, p: Stamp, voice: bool, eligible: bool) -> Decision {
        if !self.probe.is_some_and(|prev| prev.near_reset(p.seq)) {
            self.stats.candidates += 1;
            debug!(previous = last.seq, seq = p.seq, "USRP restart candidate");
        }
        let next = Probe::update(self.probe, p, Kind::Restart, voice && eligible);
        if let Some(first) = self.probe.filter(|_| next.confirmed(false)).map(|q| q.last) {
            self.batch = Some((p.at, first));
            self.history.previous_high =
                Some(last.seq.max(self.history.previous_high.unwrap_or(0)));
            self.stats.restarts += 1;
            self.commit(p);
            info!(
                previous = last.seq,
                seq = p.seq,
                "USRP sequence restart confirmed"
            );
            return Decision::Confirm;
        }
        let boundary = self
            .probe
            .is_some_and(|prev| prev.near_reset(p.seq) && prev.last.seq != p.seq);
        self.probe = Some(next);
        if voice {
            Decision::Hold { restart: true }
        } else if boundary {
            Decision::CandidateEnd
        } else {
            self.reject(p, false)
        }
    }

    fn interrupted(&mut self, p: Stamp, rollback: bool) -> bool {
        let previous = self
            .interruption
            .filter(|q| p.at.saturating_duration_since(q.last.at) < WINDOW);
        if !rollback && !previous.is_some_and(|q| q.near_reset(p.seq)) {
            return false;
        }
        let next = Probe::update(previous, p, Kind::Interruption, true);
        self.interruption = Some(next);
        next.confirmed(true)
    }

    pub fn observe(
        &mut self,
        seq: u32,
        voice: bool,
        at: Instant,
        phase: Phase,
        can_reset: bool,
    ) -> Decision {
        let p = Stamp { seq, at };
        let Some(last) = self.history.last else {
            self.commit(p);
            return Decision::Deliver;
        };
        let delta = seq.wrapping_sub(last.seq);
        let idle = matches!(phase, Phase::Idle);
        let backward = delta > HALF_RANGE;
        let zero = seq == 0 && last.seq != u32::MAX && (last.seq != 0 || can_reset);
        let continuing = self.probe.is_some_and(|prev| prev.near_reset(seq));
        // A short backwards step alone is ordinary reordering. A sequence
        // advancing from zero can catch up with a short call in three ticks.
        let ticks = at.saturating_duration_since(last.at).as_nanos() / TICK.as_nanos();
        // A real restart cannot already be tens of thousands of frames
        // into a new stream a few milliseconds after our previous packet.
        let plausible_restart = u128::from(seq) <= ticks + 2;
        let rollback = seq < last.seq
            && last.seq - seq > RECENT
            && delta > super::BATCH_LIMIT as u32
            && delta != HALF_RANGE
            && plausible_restart;
        // A rollback to 0 or 1 can start stop-only evidence even for a
        // short call. Check the third live tick before delivering last+1.
        if matches!(phase, Phase::Active)
            && voice
            && plausible_restart
            && self.interrupted(p, backward && (seq <= 1 || rollback))
        {
            return Decision::Interrupt { previous: last.seq };
        }
        let live_candidate = self.probe.is_some_and(|prev| {
            prev.kind == Kind::Restart && at.saturating_duration_since(prev.last.at) < WINDOW
        });
        if idle && (zero || continuing || (rollback && !live_candidate)) {
            return self.restart(last, p, voice, can_reset);
        }
        if delta == 0 || delta >= HALF_RANGE {
            if delta == 0 {
                self.stats.duplicates += 1;
            } else {
                self.stats.backwards += 1;
            }
            return self.reject(p, voice);
        }

        self.forward(last, p, voice, phase)
    }

    fn forward(&mut self, last: Stamp, p: Stamp, voice: bool, phase: Phase) -> Decision {
        let Stamp { seq, at } = p;
        let delta = seq.wrapping_sub(last.seq);
        let guarded = self.history.previous_high.is_some() || self.restored;
        let plausible = self.plausible(last, p);
        let pending = self
            .probe
            .filter(|q| q.kind == Kind::Gap && at.saturating_duration_since(q.last.at) < WINDOW);
        if delta > 1
            && guarded
            && !plausible
            && !(self.restored && self.history.previous_high.is_none() && voice)
        {
            return self.reject(p, voice);
        }
        if !voice {
            // A delayed old unkey may be within the clock budget after a
            // long silence. Never let it establish a new idle sequence.
            if guarded && delta > 1 && !matches!(phase, Phase::Active) {
                return self.reject(p, false);
            }
            let overlap = pending.is_some_and(|q| (1..=2).contains(&q.last.seq.wrapping_sub(seq)));
            self.stats.missing += u64::from(delta - 1);
            self.commit(p);
            return if overlap {
                Decision::EndAndBlock
            } else {
                Decision::Deliver
            };
        }
        if delta == 1
            && matches!(phase, Phase::Active)
            && pending.is_some_and(|q| q.last.seq == seq.wrapping_add(1))
        {
            self.stats.backwards += 1;
            self.commit(Stamp {
                seq: seq.wrapping_add(1),
                at,
            });
            return Decision::Reordered;
        }

        if delta > 1 && (guarded || matches!(phase, Phase::Active)) {
            let next = Probe::update(pending, p, Kind::Gap, true);
            if next.confirmed(guarded && delta > 4) {
                self.stats.missing += u64::from(delta - 2);
                self.commit(p);
                return Decision::Confirm;
            }
            self.probe = Some(next);
            return Decision::Hold { restart: false };
        }
        self.stats.missing += u64::from(delta - 1);
        self.commit(p);
        Decision::Deliver
    }
}
