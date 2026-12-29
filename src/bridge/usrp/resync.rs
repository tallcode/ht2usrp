//! Confirmation metadata only. A rejected frame must never provide audio
//! to a future transmission or extend an active TX watchdog.
use crate::bridge::TICK;
use std::time::{Duration, Instant};

pub(crate) const WINDOW: Duration = TICK.saturating_mul(5);

#[derive(Clone, Copy)]
pub(super) struct Stamp {
    pub seq: u32,
    pub at: Instant,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Restart,
    Gap,
}

#[derive(Clone, Copy)]
pub(super) struct Probe {
    pub last: Stamp,
    pub kind: Kind,
    consecutive: u8,
    from_zero: bool,
}

impl Probe {
    // A zero can survive a few lost packets or a short, rejected burst.
    // A distant unrelated packet must not inherit its lower threshold.
    pub fn near_reset(self, seq: u32) -> bool {
        self.kind == Kind::Restart && seq.wrapping_sub(self.last.seq) <= 8
    }

    pub fn update(previous: Option<Self>, next: Stamp, kind: Kind, voice: bool) -> Self {
        let prev = previous.filter(|p| p.kind == kind);
        let from_zero = kind == Kind::Restart
            && (next.seq == 0 || prev.is_some_and(|p| p.from_zero && p.near_reset(next.seq)));
        let consecutive = if !voice {
            0
        } else if let Some(p) = prev.filter(|p| {
            next.seq == p.last.seq.wrapping_add(1)
                && next.at.saturating_duration_since(p.last.at) < WINDOW
        }) {
            // A batch can contribute one tick, never erase prior live ticks.
            p.consecutive
                .saturating_add(u8::from(next.at > p.last.at))
                .max(1)
        } else {
            1
        };
        Self {
            last: next,
            kind,
            consecutive,
            from_zero,
        }
    }

    pub fn confirmed(self, require_three: bool) -> bool {
        let needs_evidence = require_three || (self.kind == Kind::Restart && !self.from_zero);
        self.consecutive >= if needs_evidence { 3 } else { 2 }
    }
}
