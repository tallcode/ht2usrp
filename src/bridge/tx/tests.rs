use super::*;
use crate::{bridge::rx::Receiver, config::Cos, radio::RadioStatus};

mod radio_protection;
mod sequence_regression;

const VOICE: Frame = [23; 320];
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn cfg(duplex: bool) -> StationConfig {
    let mut s = StationConfig::parse(if duplex {
        include_str!("../../../config/examples/duplex.toml")
    } else {
        include_str!("../../../config/examples/simplex.toml")
    })
    .unwrap();
    s.tx_enabled = true;
    s.lead_ms = 0;
    s
}
fn report(at: Instant) -> StatusReport {
    StatusReport {
        activity: Default::default(),
        off_confirmed_at: None,
        observed_at: at,
        status: RadioStatus::default(),
    }
}
fn keyed(s: &StationConfig, t: Instant) -> Transmitter {
    let mut tx = Transmitter::new(s, t);
    tx.on_usrp_packet(0, None, t, report(t), false);
    tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
    assert!(tx.active());
    if s.output().prebuffer_ms() == 0 {
        assert_eq!(tx.tick(t, report(t), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), VOICE);
    }
    tx
}
#[test]
fn disabled_reconnect_and_stale_state() {
    let t = Instant::now();
    let mut s = cfg(false);
    s.tx_enabled = false;
    let mut tx = Transmitter::new(&s, t);
    tx.on_usrp_packet(1, Some(VOICE), t + ms(500), report(t), false);
    assert!(!tx.active());
    let s = cfg(false);
    let mut tx = Transmitter::new(&s, t);
    tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
    assert!(!tx.active());
    tx.on_usrp_packet(2, Some(VOICE), t + ms(3100), report(t), false);
    assert!(!tx.active());
    tx.on_usrp_packet(3, Some(VOICE), t + ms(3600), report(t + ms(3600)), false);
    assert!(tx.active());
}
#[test]
fn simplex_inhibits_entire_busy_burst() {
    let s = cfg(false);
    let t = Instant::now();
    let mut tx = Transmitter::new(&s, t);
    let mut busy = report(t);
    busy.status.sq = true;
    tx.on_usrp_packet(0, None, t, busy, false);
    tx.on_usrp_packet(1, Some(VOICE), t, busy, false);
    tx.on_usrp_packet(2, Some(VOICE), t + ms(20), report(t), false);
    assert_eq!(tx.tick(t + ms(20), report(t), false), Action::Idle);
    tx.on_usrp_packet(3, None, t + ms(30), report(t), false);
    tx.on_usrp_packet(4, Some(VOICE), t + ms(40), report(t), false);
    assert_eq!(tx.tick(t + ms(40), report(t), false), Action::Voice(1));
    assert!(tx.muted(t + ms(40)));
    tx.on_audio_end_sent(t + ms(50));
    assert!(tx.muted(t + ms(149)));
    assert!(!tx.muted(t + ms(150)));
}
#[test]
fn duplex_keeps_receiving_without_local_repeat() {
    let s = cfg(true);
    let t = Instant::now();
    let mut tx = Transmitter::new(&s, t);
    let mut rx = Receiver::new(Cos::Both);
    let mut busy = RadioStatus::default();
    busy.rx = true;
    busy.sq = true;
    rx.push(&VOICE, t, busy);
    assert_eq!(tx.tick(t, report(t), false), Action::Idle);
    tx.on_usrp_packet(0, None, t, report(t), true);
    tx.on_usrp_packet(1, Some(SILENCE), t, report(t), true);
    assert_eq!(tx.tick(t, report(t), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), SILENCE);
    assert_eq!(rx.tick(t, busy, tx.muted(t)), Some(VOICE));
    assert_eq!(rx.tick(t + ms(20), busy, false), Some(SILENCE));
    assert_eq!(rx.tick(t + ms(40), RadioStatus::default(), false), None);
}
#[test]
fn duplicate_wrap_lead_and_end_drain() {
    let mut s = cfg(false);
    s.lead_ms = 20;
    let t = Instant::now();
    let mut tx = Transmitter::new(&s, t);
    tx.on_usrp_packet(u32::MAX, None, t, report(t), false);
    for seq in [0, 0, u32::MAX] {
        tx.on_usrp_packet(seq, Some(VOICE), t, report(t), false);
    }
    tx.on_usrp_packet(1, None, t, report(t), false);
    for frame in [SILENCE, VOICE, SILENCE] {
        assert_eq!(tx.tick(t, report(t), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), frame);
    }
    assert_eq!(tx.tick(t, report(t), false), Action::End);
}
#[test]
fn timeouts_and_late_voice_force_unkey() {
    let t = Instant::now();
    let mut s = cfg(false);
    assert_eq!(
        keyed(&s, t).tick(t + ms(400), report(t), false),
        Action::End
    );
    let mut tx = keyed(&s, t);
    tx.on_usrp_packet(2, Some(VOICE), t + ms(500), report(t), false);
    assert_eq!(tx.tick(t + ms(500), report(t), false), Action::End);
    assert!(tx.guard.is_set());
    s.max_tx_seconds = 1;
    s.watchdog_ms = 2000;
    assert_eq!(
        keyed(&s, t).tick(t + ms(1000), report(t), false),
        Action::End
    );
}
#[test]
fn hardware_stop_and_overrun_block_rekey() {
    let t = Instant::now();
    let s = cfg(false);
    let mut tx = keyed(&s, t);
    let mut on = report(t);
    on.status.tx = true;
    assert_eq!(tx.tick(t, on, false), Action::Voice(1));
    assert_eq!(tx.tick(t + ms(20), report(t), false), Action::End);
    tx.on_audio_end_sent(t + ms(20));
    tx.on_usrp_packet(2, Some(VOICE), t + ms(40), report(t + ms(40)), false);
    assert!(!tx.active());
    let mut tx = keyed(&s, t);
    for seq in 2..=22 {
        tx.on_usrp_packet(seq, Some(VOICE), t, report(t), false);
    }
    assert_eq!(tx.tick(t, report(t), false), Action::End);
    assert!(tx.guard.is_set());
}
#[test]
fn fresh_confirmation_and_bounded_retries() {
    let t = Instant::now();
    let s = cfg(false);
    let mut tx = keyed(&s, t);
    tx.on_audio_end_sent(t + ms(50));
    assert_eq!(tx.tick(t + ms(700), report(t), false), Action::Idle);
    assert!(matches!(tx.state, TxState::AwaitingOff { .. }));
    for n in 1..=3 {
        let now = t + ms(n * 1000);
        let mut on = report(now);
        on.status.tx = true;
        if n < 3 {
            assert_eq!(tx.tick(now, on, false), Action::End);
            tx.on_audio_end_sent(now);
        } else {
            assert_eq!(tx.tick(now, on, false), Action::Idle);
        }
    }
    assert!(matches!(tx.state, TxState::Locked));
    tx.on_usrp_packet(2, Some(VOICE), t + ms(3100), report(t + ms(3100)), false);
    assert!(!tx.active());
}
#[test]
fn prebuffer_rechecks_busy_and_flushes_short_speech() {
    use crate::config::Model;
    let mut s = cfg(false);
    s.rx.model = Some(Model::VrN7600);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    assert!(!tx.muted(t));
    assert_eq!(tx.tick(t, report(t), false), Action::Idle);
    assert_eq!(tx.tick(t + ms(20), report(t), true), Action::Idle);
    assert!(!tx.active());
    assert!(tx.guard.is_set());
    let mut tx = keyed(&s, t);
    tx.on_usrp_packet(2, None, t + ms(20), report(t), false);
    assert_eq!(tx.tick(t + ms(20), report(t), false), Action::Voice(2));
    assert_eq!(tx.next_voice_frame(), VOICE);
    assert_eq!(tx.next_voice_frame(), SILENCE);
    assert_eq!(tx.tick(t + ms(40), report(t), false), Action::End);
}
#[test]
fn prebuffer_duplex_burst_and_cadence() {
    let mut s = cfg(true);
    s.tx.as_mut().unwrap().model = Some(crate::config::Model::VrN7600);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    for i in 2..=15 {
        let now = t + ms(i * 20);
        tx.on_usrp_packet(i as u32, Some(VOICE), now, report(t), true);
        if i < 15 {
            assert_eq!(tx.tick(now, report(t), true), Action::Idle);
        }
    }
    assert_eq!(tx.tick(t + ms(300), report(t), true), Action::Voice(15));
    for _ in 0..15 {
        assert_eq!(tx.next_voice_frame(), VOICE);
    }
    assert_eq!(tx.tick(t + ms(320), report(t), true), Action::Voice(1));
}
#[test]
fn delayed_end_never_keys_expired_prebuffer() {
    let mut s = cfg(false);
    s.rx.model = Some(crate::config::Model::VrN7600);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    tx.on_usrp_packet(2, None, t + ms(450), report(t), false);
    assert_eq!(tx.tick(t + ms(450), report(t), false), Action::Idle);
    assert!(!tx.active());
}

fn off_poll(at: Instant) -> StatusReport {
    StatusReport {
        off_confirmed_at: Some(at),
        ..report(at)
    }
}

#[test]
fn a_new_burst_requires_an_explicit_off_poll_after_the_last_end() {
    let s = cfg(false);
    let t = Instant::now();
    for evidence in [None, Some(t), Some(t + ms(40)), Some(t + ms(41))] {
        let mut tx = keyed(&s, t);
        tx.on_usrp_packet(2, None, t + ms(20), report(t), false);
        assert_eq!(tx.tick(t + ms(20), report(t), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), SILENCE);
        let sent_at = t + ms(40);
        assert_eq!(tx.tick(sent_at, report(t), false), Action::End);
        tx.on_audio_end_sent(sent_at);
        let at = t + ms(160);
        let idle = StatusReport {
            off_confirmed_at: evidence,
            ..report(at)
        };
        // This input is processed before the next tick.
        tx.on_usrp_packet(3, Some(VOICE), at, idle, false);
        if evidence.is_some_and(|a| a > sent_at) {
            assert_eq!(tx.tick(at, idle, false), Action::Voice(1));
        } else {
            assert_eq!(tx.tick(at, idle, false), Action::Idle);
            // A new confirmation must not admit the middle of a rejected burst.
            tx.on_usrp_packet(4, Some(VOICE), at + ms(20), off_poll(at), false);
            assert_eq!(tx.tick(at + ms(20), off_poll(at), false), Action::Idle);
            tx.on_usrp_packet(5, None, at + ms(40), off_poll(at), false);
            tx.on_usrp_packet(6, Some(VOICE), at + ms(60), off_poll(at), false);
            assert_eq!(tx.tick(at + ms(60), off_poll(at), false), Action::Voice(1));
        }
    }
}

#[test]
fn cleanup_respects_retry_budget_and_confirmation_boundary() {
    let s = cfg(true);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    assert_eq!(tx.cleanup(report(t)), Cleanup::SendEnd { attempt: 1 });
    for n in 1..=3 {
        let sent_at = t + ms(500 * n);
        tx.on_audio_end_sent(sent_at);
        assert_eq!(tx.cleanup(off_poll(sent_at + ms(1))), Cleanup::None);
        let expected = if n == 3 {
            Cleanup::Unconfirmed
        } else {
            Cleanup::SendEnd {
                attempt: n as u8 + 1,
            }
        };
        assert_eq!(tx.cleanup(off_poll(sent_at - ms(1))), expected);
        let mut on = report(sent_at + ms(499));
        on.status.tx = true;
        assert_eq!(tx.tick(on.observed_at, on, false), Action::Idle);
        on.observed_at += ms(1);
        let action = tx.tick(on.observed_at, on, false);
        assert_eq!(action, if n < 3 { Action::End } else { Action::Idle });
    }
    assert_eq!(tx.cleanup(report(t)), Cleanup::Unconfirmed);
}

#[test]
fn no_cleanup_write_for_unstarted_or_cancelled_burst() {
    let s = cfg(false);
    let t = Instant::now();
    let mut tx = Transmitter::new(&s, t);
    tx.on_usrp_packet(0, None, t, report(t), false);
    for seq in 1..=21 {
        tx.on_usrp_packet(seq, Some(VOICE), t, report(t), false);
        assert_eq!(tx.cleanup(report(t)), Cleanup::None);
    }
    assert_eq!(tx.tick(t, report(t), false), Action::Idle);
    assert_eq!(tx.queued_frames(), 0);
}

#[test]
fn watchdog_boundary_and_same_batch_rekey() {
    let mut s = cfg(false);
    s.watchdog_ms = 100;
    let t = Instant::now();
    for delay in [99, 100, 101] {
        let mut tx = keyed(&s, t);
        let at = t + ms(delay);
        tx.on_usrp_packet(2, None, at, report(at), false);
        tx.on_usrp_packet(3, Some(VOICE), at, report(at), false);
        if delay < 100 {
            assert_eq!(tx.tick(at, report(at), false), Action::Voice(1));
            assert_eq!(tx.next_voice_frame(), SILENCE);
        }
        assert_eq!(tx.tick(at, report(at), false), Action::End);
        assert_eq!(tx.queued_frames(), 0);
    }
}

#[test]
fn stalled_write_does_not_count_as_idle_for_queued_udp_voice() {
    let mut s = cfg(false);
    s.watchdog_ms = 100;
    let t = Instant::now();
    for committed in [false, true] {
        for explicit_unkey in [false, true] {
            let mut tx = Transmitter::new(&s, t);
            tx.on_usrp_packet(0, None, t, report(t), false);
            tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
            assert_eq!(tx.prepare(t, report(t), false), Action::Voice(1));
            assert_eq!(tx.next_voice_frame(), VOICE);
            assert!(!tx.muted(t));
            assert_eq!(tx.cleanup(report(t)), Cleanup::None);
            if committed {
                tx.on_voice_written();
                assert!(tx.muted(t));
            }
            let deadline = t + ms(100);
            assert_eq!(tx.pending_write(t + ms(99), report(t), false), Ok(deadline));
            let stop = tx.pending_write(deadline, report(t), false);
            let resume = if committed {
                assert_eq!(stop, Err(Action::End));
                assert_eq!(tx.cleanup(report(t)), Cleanup::SendEnd { attempt: 1 });
                // Even AudioEnd may take longer to write than the watchdog.
                tx.on_audio_end_sent(deadline + ms(250));
                deadline + ms(251)
            } else {
                assert_eq!(stop, Err(Action::Idle));
                assert_eq!(tx.cleanup(report(t)), Cleanup::None);
                deadline + ms(1)
            };
            // Sequence 2..=5 actually arrived at 20..=80 ms, during the stall.
            let off = off_poll(resume);
            for seq in 2..=5 {
                tx.on_usrp_packet(seq, Some(VOICE), resume, off, false);
            }
            assert_eq!(tx.prepare(resume, off, false), Action::Idle);
            assert_eq!(tx.queued_frames(), 0);
            let next = if explicit_unkey {
                tx.on_usrp_packet(6, None, resume + ms(1), off, false);
                resume + ms(2)
            } else {
                resume + ms(100)
            };
            tx.on_usrp_packet(7, Some(VOICE), next, off, false);
            assert_eq!(tx.prepare(next, off, false), Action::Voice(1));
        }
    }
}

#[test]
fn released_tail_still_respects_maximum_tx_and_status_deadlines() {
    let t = Instant::now();
    let mut s = cfg(false);
    s.watchdog_ms = 100;
    for (max_seconds, deadline) in [(1, t + ms(1000)), (10, t + STATUS_MAX_AGE)] {
        s.max_tx_seconds = max_seconds;
        for committed in [false, true] {
            let deadline = if committed { deadline } else { t + START_LIMIT };
            let mut tx = Transmitter::new(&s, t);
            tx.on_usrp_packet(0, None, t, report(t), false);
            tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
            tx.on_usrp_packet(2, None, t + ms(20), report(t), false);
            assert_eq!(tx.prepare(t + ms(20), report(t), false), Action::Voice(1));
            if committed {
                tx.on_voice_written();
            }
            assert_eq!(
                tx.pending_write(deadline - ms(1), report(t), false),
                Ok(deadline)
            );
            let stop = if committed { Action::End } else { Action::Idle };
            assert_eq!(tx.pending_write(deadline, report(t), false), Err(stop));
            assert_eq!(tx.queued_frames(), 0);
        }
    }
}

#[test]
fn a_local_rx_audio_pulse_cancels_simplex_prebuffer() {
    let mut s = cfg(false);
    s.rx.model = Some(crate::config::Model::VrN7600);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    assert_eq!(tx.prepare(t, report(t), false), Action::Idle);
    tx.on_local_rx_busy(t + ms(5));
    assert!(!tx.active());
    assert_eq!(tx.cleanup(report(t)), Cleanup::None);
    tx.on_usrp_packet(2, Some(VOICE), t + ms(20), report(t), false);
    tx.on_usrp_packet(3, None, t + ms(40), report(t), false);
    assert_eq!(tx.prepare(t + ms(40), report(t), false), Action::Idle);
    assert_eq!(tx.queued_frames(), 0);
}

// The idle transmitter remembers its last accepted USRP packet, even across
// a full watchdog interval. The radio has already confirmed the last End.
fn after_unkey(last: u32, t: Instant, duplex: bool) -> Transmitter {
    let mut tx = Transmitter::new(&cfg(duplex), t);
    tx.on_usrp_packet(last, None, t, report(t), false);
    tx
}

#[test]
fn idle_never_waives_sequence_checks_or_refreshes_activity_for_replays() {
    let start = Instant::now();
    for duplex in [false, true] {
        let mut tx = after_unkey(500, start, duplex);
        for (index, seq) in [500, 499, 498, 499, 1, 1, 0, 0, 0x8000_01f4, 500]
            .into_iter()
            .enumerate()
        {
            let now = start + ms(400 + index as u64 * 500);
            tx.on_usrp_packet(seq, Some(VOICE), now, report(now), false);
            assert_eq!(tx.tick(now, report(now), false), Action::Idle);
            assert_eq!(tx.cleanup(report(now)), Cleanup::None);
            assert!(!tx.active() && !tx.muted(now));
            assert_eq!(tx.queued_frames(), 0);
            assert_eq!(tx.last_activity_at, start);
        }
        let next = start + ms(6000);
        tx.on_usrp_packet(501, Some([7; 320]), next, report(next), false);
        assert_eq!(tx.tick(next, report(next), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), [7; 320]);
    }
}

#[test]
fn natural_wrap_is_immediate_even_after_watchdog() {
    let t = Instant::now();
    let mut tx = after_unkey(u32::MAX, t, false);
    let now = t + ms(400);
    tx.on_usrp_packet(0, Some(VOICE), now, report(now), false);
    tx.on_usrp_packet(u32::MAX, Some([8; 320]), now, report(now), false);
    assert_eq!(tx.tick(now, report(now), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), VOICE);
    assert_eq!(tx.queued_frames(), 0);
}

#[test]
fn reset_requires_idle_and_two_live_consecutive_voices() {
    let t = Instant::now();
    for (start, delay, second, valid) in [
        (399, 20, 1, false),
        (400, 20, 1, true),
        (500, 0, 1, false),
        (500, 99, 1, true),
        (500, 100, 1, false),
        (500, 20, 0, false),
        (500, 20, 2, false),
    ] {
        let mut tx = after_unkey(500, t, false);
        let at = t + ms(start);
        tx.on_usrp_packet(0, Some([1; 320]), at, report(at), false);
        assert_eq!(tx.tick(at, report(at), false), Action::Idle);
        assert_eq!(tx.last_activity_at, t);
        assert_eq!(tx.queued_frames(), 0);
        let now = at + ms(delay);
        tx.on_usrp_packet(second, Some([2; 320]), now, report(now), false);
        if valid {
            assert_eq!(tx.tick(now, report(now), false), Action::Voice(1));
            assert_eq!(tx.next_voice_frame(), [1; 320]);
            assert_eq!(tx.next_voice_frame(), [2; 320]);
        } else {
            assert_eq!(tx.tick(now, report(now), false), Action::Idle);
            assert_eq!(tx.last_activity_at, t);
            assert_eq!(tx.queued_frames(), 0);
        }
    }
}

#[test]
fn old_unkey_never_releases_tentative_audio() {
    let t = Instant::now();
    let at = t + ms(600);
    for first_is_voice in [false, true] {
        let mut tx = after_unkey(200, t, false);
        let end = u32::from(first_is_voice);
        if first_is_voice {
            tx.on_usrp_packet(0, Some([99; 320]), at, report(at), false);
        }
        tx.on_usrp_packet(end, None, at + ms(20), report(at), false);
        assert_eq!(tx.tick(at + ms(20), report(at), false), Action::Idle);
        assert_eq!(tx.last_activity_at, t);
        let next = at + ms(600);
        tx.on_usrp_packet(end + 1, Some([7; 320]), next, report(next), false);
        assert_eq!(tx.tick(next, report(next), false), Action::Idle);
        tx.on_usrp_packet(end + 2, Some([8; 320]), next + ms(20), report(next), false);
        assert_eq!(
            tx.tick(next + ms(20), report(next), false),
            Action::Voice(1)
        );
        assert_eq!(tx.next_voice_frame(), [7; 320]);
        assert_eq!(tx.next_voice_frame(), [8; 320]);
        assert_eq!(tx.queued_frames(), 0);
    }
}

#[test]
fn restart_cannot_override_interlocks_or_resume_a_rejected_burst() {
    let t = Instant::now();
    let at = t + ms(400);
    for duplex in [false, true] {
        for fault in 0..5 {
            let mut tx = after_unkey(100, t, duplex);
            let mut first = report(at);
            let mut next = report(at + ms(20));
            match fault {
                0 => first.status.rx = true,
                1 => next.activity.rx_busy_count += 1,
                2 => (),
                3 => next.activity.tx_stop_count += 1,
                _ => first.observed_at = at - STATUS_MAX_AGE,
            }
            tx.on_usrp_packet(0, Some(VOICE), at, first, false);
            if fault == 2 {
                tx.on_local_rx_busy(at + ms(10));
            }
            tx.on_usrp_packet(1, Some(VOICE), at + ms(20), next, false);
            let action = tx.tick(at + ms(20), next, false);
            if duplex && fault < 3 {
                assert_eq!(action, Action::Voice(1));
            } else {
                assert_eq!(action, Action::Idle);
                assert_eq!(tx.queued_frames(), 0);
                tx.on_usrp_packet(2, Some(VOICE), at + ms(40), next, false);
                assert_eq!(tx.tick(at + ms(40), next, false), Action::Idle);
                assert_eq!(tx.cleanup(next), Cleanup::None);
            }
        }
    }
}

#[test]
fn old_high_packets_after_restart_cannot_rekey_or_poison_new_sequence() {
    let t = Instant::now();
    let mut tx = after_unkey(501, t, false);
    let at = t + ms(500);
    tx.on_usrp_packet(0, Some([4; 320]), at, report(at), false);
    tx.on_usrp_packet(1, Some([5; 320]), at + ms(20), report(at), false);
    assert_eq!(tx.tick(at + ms(20), report(at), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), [4; 320]);
    tx.on_usrp_packet(500, Some([9; 320]), at + ms(40), report(at), false);
    tx.on_usrp_packet(501, None, at + ms(60), report(at), false);
    assert_eq!(tx.last_activity_at, at + ms(20));
    tx.on_usrp_packet(2, None, at + ms(80), report(at), false);
    assert_eq!(tx.next_voice_frame(), [5; 320]);
    assert_eq!(tx.next_voice_frame(), SILENCE);
    assert_eq!(tx.tick(at + ms(100), report(at), false), Action::End);
    tx.on_audio_end_sent(at + ms(100));
    let idle = at + ms(600);
    tx.on_usrp_packet(500, Some([9; 320]), idle, off_poll(idle), false);
    assert_eq!(tx.tick(idle, off_poll(idle), false), Action::Idle);
    tx.on_usrp_packet(3, Some(VOICE), idle + ms(20), report(idle), false);
    assert_eq!(
        tx.tick(idle + ms(20), report(idle), false),
        Action::Voice(1)
    );
    assert_eq!(tx.next_voice_frame(), VOICE);
}

#[test]
fn rapid_restart_drops_only_the_unsafe_burst_and_recovers_on_the_next_call() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t, false);
    // Zero arrives before a full quiet interval. Do not key halfway through
    // this utterance when the previous stream's watchdog elapses.
    for seq in 0..8 {
        let at = t + ms(360 + seq as u64 * 20);
        tx.on_usrp_packet(seq, Some([99; 320]), at, report(at), false);
        assert_eq!(tx.tick(at, report(at), false), Action::Idle);
    }
    let end = t + ms(520);
    tx.on_usrp_packet(8, None, end, report(end), false);
    assert_eq!(tx.last_activity_at, t);
    let next = t + ms(600);
    tx.on_usrp_packet(9, Some(VOICE), next, report(next), false);
    tx.on_usrp_packet(10, Some(VOICE), next + ms(20), report(next), false);
    assert_eq!(
        tx.tick(next + ms(20), report(next), false),
        Action::Voice(1)
    );
    assert_eq!(tx.next_voice_frame(), VOICE);
}

fn restarted(t: Instant) -> Transmitter {
    let mut tx = after_unkey(50_000, t - ms(500), false);
    tx.on_usrp_packet(0, Some([1; 320]), t, report(t), false);
    tx.on_usrp_packet(49_999, Some([99; 320]), t + ms(10), report(t), false);
    tx.on_usrp_packet(1, Some([2; 320]), t + ms(20), report(t), false);
    assert_eq!(tx.tick(t + ms(20), report(t), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), [1; 320]);
    assert_eq!(tx.next_voice_frame(), [2; 320]);
    tx
}

#[test]
fn remote_high_sequence_pair_cannot_undo_a_restart() {
    let t = Instant::now();
    let mut tx = restarted(t);
    tx.on_usrp_packet(49_998, Some(VOICE), t + ms(40), report(t), false);
    tx.on_usrp_packet(49_999, Some(VOICE), t + ms(60), report(t), false);
    assert_eq!(tx.queued_frames(), 0);
    assert_eq!(tx.last_activity_at, t + ms(20));
    tx.on_usrp_packet(2, Some([3; 320]), t + ms(80), report(t), false);
    assert_eq!(tx.next_voice_frame(), [3; 320]);
}

#[test]
fn post_restart_gap_cannot_bridge_unconfirmed_radio_off() {
    let t = Instant::now();
    let mut tx = restarted(t);
    tx.on_usrp_packet(2, None, t + ms(40), report(t), false);
    assert_eq!(tx.next_voice_frame(), SILENCE);
    assert_eq!(tx.tick(t + ms(60), report(t), false), Action::End);
    tx.on_audio_end_sent(t + ms(60));
    tx.on_usrp_packet(4, Some(VOICE), t + ms(100), report(t), false);
    let off = off_poll(t + ms(120));
    for seq in 5..8 {
        let now = t + ms(seq * 20 + 20);
        tx.on_usrp_packet(seq as u32, Some(VOICE), now, off, false);
        assert_eq!(tx.tick(now, off, false), Action::Idle);
        assert_eq!(tx.queued_frames(), 0);
    }
}

#[test]
fn loss_after_reset_can_recover_but_never_extend_an_expired_watchdog() {
    let t = Instant::now();
    for delay in [60, 420] {
        let mut tx = restarted(t);
        let first = t + ms(delay - 20);
        tx.on_usrp_packet(3, Some([3; 320]), first, report(first), false);
        assert_eq!(tx.last_activity_at, t + ms(20));
        let now = t + ms(delay);
        tx.on_usrp_packet(4, Some([4; 320]), now, report(now), false);
        if delay == 420 {
            assert_eq!(tx.tick(now, report(now), false), Action::End);
            assert_eq!(tx.queued_frames(), 0);
        } else {
            assert_eq!(tx.tick(now, report(now), false), Action::Voice(1));
            assert_eq!(tx.next_voice_frame(), [3; 320]);
            assert_eq!(tx.next_voice_frame(), [4; 320]);
        }
    }
}

#[test]
fn dropped_first_successor_needs_a_fresh_pair_without_the_orphan_frame() {
    let start = Instant::now();
    let mut tx = after_unkey(500, start, false);
    let t = start + ms(500);
    for (seq, pcm) in [(0, [99; 320]), (2, [2; 320]), (3, [3; 320])] {
        let now = t + ms(seq as u64 * 20);
        tx.on_usrp_packet(seq, Some(pcm), now, report(now), false);
        if seq < 3 {
            assert_eq!(tx.tick(now, report(now), false), Action::Idle);
            assert_eq!(tx.last_activity_at, start);
        }
    }
    assert_eq!(tx.tick(t + ms(60), report(t), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), [2; 320]);
    assert_eq!(tx.next_voice_frame(), [3; 320]);
    assert_eq!(tx.queued_frames(), 0);
}

#[test]
fn idle_reset_preserves_n7600_prebuffer_and_normal_release() {
    let mut cfg = cfg(true);
    cfg.tx.as_mut().unwrap().model = Some(crate::config::Model::VrN7600);
    let t = Instant::now();
    let mut tx = Transmitter::new(&cfg, t);
    tx.on_usrp_packet(800, None, t, report(t), false);
    let start = t + ms(500);
    for seq in 0..=2 {
        let now = start + ms(seq * 20);
        tx.on_usrp_packet(seq as u32, Some([seq as u8; 320]), now, report(now), true);
        assert_eq!(tx.tick(now, report(now), true), Action::Idle);
    }
    let at = start + ms(60);
    tx.on_usrp_packet(3, None, at, report(at), true);
    assert_eq!(tx.tick(at, report(at), true), Action::Voice(4));
    for frame in [[0; 320], [1; 320], [2; 320], SILENCE] {
        assert_eq!(tx.next_voice_frame(), frame);
    }
    assert_eq!(tx.tick(at + ms(20), report(at), false), Action::End);
}

#[test]
fn rapid_restart_cannot_key_while_crossing_a_small_previous_sequence() {
    let start = Instant::now();
    let mut tx = after_unkey(2, start, false);
    for seq in 0..=5 {
        let now = start + ms(350 + seq as u64 * 20);
        tx.on_usrp_packet(seq, Some(VOICE), now, report(now), false);
        assert_eq!(tx.tick(now, report(now), false), Action::Idle);
    }
    let end = start + ms(480);
    tx.on_usrp_packet(6, None, end, report(end), false);
    tx.on_usrp_packet(7, Some(VOICE), end + ms(20), report(end), false);
    tx.on_usrp_packet(8, Some(VOICE), end + ms(40), report(end), false);
    assert_eq!(tx.tick(end + ms(40), report(end), false), Action::Voice(1));
}

#[test]
fn forward_unkey_after_loss_stops_immediately_and_discards_unconfirmed_audio() {
    let t = Instant::now();
    for pending in [true, false] {
        let mut tx = restarted(t);
        if pending {
            tx.on_usrp_packet(3, Some([99; 320]), t + ms(60), report(t), false);
        }
        let now = t + ms(80);
        tx.on_usrp_packet(4, None, now, report(now), false);
        assert_eq!(tx.tick(now, report(now), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), SILENCE);
        assert_eq!(tx.tick(now + ms(20), report(now), false), Action::End);
    }
}
