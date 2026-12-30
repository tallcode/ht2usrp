//! Status timings measured with vendor 1, product 0x0107, HW 1, FW 146.
use super::*;
use crate::{config::Model, radio::LiveRadioState};

#[test]
fn n7600_reported_tail_is_not_a_failed_unkey() {
    let mut s = cfg(false);
    s.rx.model = Some(Model::VrN7600);
    let t = Instant::now();
    for (key, released, confirmed) in [
        (134, 852, 1119),
        (149, 824, 1179),
        (114, 813, 1199),
        (114, 857, 1159),
        (127, 880, 1139),
        (136, 820, 1120),
    ] {
        let mut tx = keyed(&s, t);
        tx.on_usrp_packet(2, None, t + ms(20), report(t), false);
        let first = t + ms(20);
        assert_eq!(tx.tick(first, report(first), false), Action::Voice(2));
        tx.next_voice_frame();
        tx.next_voice_frame();
        let end = first + ms(20);
        assert_eq!(tx.tick(end, report(end), false), Action::End);
        tx.on_audio_end_sent(end);
        // Even a very short call may first report TX after AudioEnd.
        for at in [first + ms(key), end + ms(500), end + ms(released - 1)] {
            let mut on = report(at);
            on.status.tx = true;
            assert_eq!(tx.tick(at, on, false), Action::Idle);
        }
        let at = end + ms(released);
        assert_eq!(tx.tick(at, report(at), false), Action::Idle);
        assert!(matches!(tx.state, TxState::AwaitingOff { .. }));
        let at = end + ms(confirmed);
        assert_eq!(tx.tick(at, off_poll(at), false), Action::Idle);
        assert!(matches!(tx.state, TxState::Idle));
        assert_eq!(
            (tx.stats.calls.count, tx.stats.confirmed, tx.stats.retries),
            (1, 1, 0)
        );
        assert_eq!(tx.stats.calls.total(at), ms(20));
        assert_eq!(tx.stats.latencies(), (Some(ms(key)), Some(ms(released))));
    }
}

#[test]
fn n7600_duplex_uses_output_profile_and_bounds_positive_tx_retries() {
    let mut s = cfg(true);
    s.tx.as_mut().unwrap().model = Some(Model::VrN7600);
    let t = Instant::now();
    let mut tx = keyed(&s, t);
    tx.on_voice_write(t, true);
    tx.on_audio_end_sent(t + ms(20));
    for n in 1..=3 {
        let at = t + ms(n * 1000 + 20);
        let mut on = report(at - ms(1));
        on.status.tx = true;
        assert_eq!(tx.tick(on.observed_at, on, false), Action::Idle);
        on.observed_at = at;
        if n < 3 {
            assert_eq!(tx.tick(at, on, false), Action::End);
            tx.on_audio_end_sent(at);
        } else {
            assert_eq!(tx.tick(at, on, false), Action::Idle);
            assert_eq!(tx.cleanup(on), Cleanup::Unconfirmed);
            assert!(matches!(tx.state, TxState::Locked));
        }
    }
    assert_eq!(tx.stats.retries, 2);
    assert_eq!(tx.stats.confirmed, 0);
}

#[test]
fn unverified_short_call_times_out_without_late_keying_or_reconnect() {
    let t = Instant::now();
    let live = LiveRadioState::new(report(t));
    live.require_tx_checks();
    let mut tx = Transmitter::new(&cfg(false), t);
    tx.on_usrp_packet(0, None, t, report(t), false);
    tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
    tx.on_usrp_packet(2, None, t, report(t), false);
    for at in [t, t + ms(399), t + ms(400)] {
        let action = tx.prepare(at, report(at), false);
        assert_eq!(tx.gate_voice(action, &live, at).unwrap(), Action::Idle);
        assert_eq!(tx.cleanup(report(at)), Cleanup::None);
    }
    assert_eq!(tx.queued_frames(), 0);
    assert_eq!(tx.safety_stops, 1);
    assert_eq!(tx.stats.calls.count, 0);
}

#[test]
fn partial_first_aoc_still_gates_rx_and_owes_end_on_cancellation() {
    let t = Instant::now();
    for duplex in [false, true] {
        for fault in 0..3 {
            let mut tx = Transmitter::new(&cfg(duplex), t);
            tx.on_usrp_packet(0, None, t, report(t), false);
            tx.on_usrp_packet(1, Some(VOICE), t, report(t), false);
            assert_eq!(tx.prepare(t, report(t), false), Action::Voice(1));
            tx.next_voice_frame();
            tx.on_voice_write(t, false);
            assert!(!tx.muted(t));
            assert_eq!(tx.cleanup(report(t)), Cleanup::SendEnd { attempt: 1 });
            let mut next = report(t + ms(10));
            match fault {
                0 => tx.on_local_rx_busy(t + ms(1)),
                1 => next.activity.rx_busy_count = 1,
                _ => next.status.sq = true,
            }
            let result = tx.pending_write(next.observed_at, next, false);
            if duplex {
                assert!(result.is_ok());
                tx.on_voice_write(next.observed_at, true);
                assert_eq!(tx.stats.calls.count, 1);
            } else {
                assert_eq!(result, Err(Action::End));
                assert_eq!(tx.stats.calls.count, 0);
                assert_eq!(tx.queued_frames(), 0);
                assert_eq!(tx.cleanup(next), Cleanup::SendEnd { attempt: 1 });
                tx.on_audio_end_sent(t + ms(20));
                let at = t + ms(60);
                tx.on_usrp_packet(2, Some(VOICE), at, off_poll(at), false);
                assert_eq!(tx.tick(at, off_poll(at), false), Action::Idle);
                assert_eq!(tx.cleanup(off_poll(at)), Cleanup::None);
            }
        }
    }
}

#[test]
fn simplex_rx_edge_after_first_packet_stops_remaining_prebuffer() {
    let t = Instant::now();
    let mut tx = keyed(&cfg(false), t);
    let mut next = report(t + ms(20));
    next.activity.rx_busy_count = 1;
    assert_eq!(
        tx.pending_write(next.observed_at, next, false),
        Err(Action::End)
    );
    assert_eq!(tx.cleanup(next), Cleanup::SendEnd { attempt: 1 });
}

#[test]
fn early_idle_poll_cannot_release_a_short_n7600_call_before_tx_arrives() {
    let t = Instant::now();
    let mut s = cfg(false);
    s.rx.model = Some(Model::VrN7600);
    let mut tx = keyed(&s, t);
    tx.on_voice_write(t, true);
    tx.on_audio_end_sent(t + ms(20));
    let early = off_poll(t + ms(100));
    assert_eq!(tx.tick(t + ms(120), early, false), Action::Idle);
    assert_eq!(tx.cleanup(early), Cleanup::SendEnd { attempt: 2 });
    let mut late = report(t + ms(149));
    late.status.tx = true;
    assert_eq!(tx.tick(late.observed_at, late, false), Action::Idle);
    assert!(matches!(tx.state, TxState::AwaitingOff { .. }));
    let at = t + ms(1150);
    assert_eq!(tx.tick(at, off_poll(at), false), Action::Idle);
    assert_eq!(tx.cleanup(off_poll(at)), Cleanup::None);
    assert_eq!(tx.stats.confirmed, 1);
}
