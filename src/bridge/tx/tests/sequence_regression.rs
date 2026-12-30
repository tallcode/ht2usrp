//! USRP loss, reorder and reconnect combinations. Packets at the same
//! Instant belong to one UDP drain. Consume exactly the frames the writer
//! would encode so silence cannot be mistaken for recovered speech.
use super::*;

const OLD: Frame = [99; 320];

fn voice(tx: &mut Transmitter, at: Instant, seq: u32) {
    tx.on_usrp_packet(seq, Some(VOICE), at, report(at), false);
}

fn unkey(tx: &mut Transmitter, at: Instant, seq: u32) {
    tx.on_usrp_packet(seq, None, at, report(at), false);
}

fn expect_frame(tx: &mut Transmitter, at: Instant, frame: Frame) {
    assert_eq!(tx.tick(at, report(at), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), frame);
}

fn expect_idle(tx: &mut Transmitter, at: Instant) {
    assert_eq!(tx.tick(at, report(at), false), Action::Idle);
    assert_eq!(tx.queued_frames(), 0);
    assert!(!tx.active());
}

fn start_new_stream(last: u32, t: Instant) -> Transmitter {
    let mut tx = after_unkey(last, t - ms(500), false);
    voice(&mut tx, t, 0);
    expect_idle(&mut tx, t);
    voice(&mut tx, t + ms(20), 1);
    expect_frame(&mut tx, t + ms(20), VOICE);
    tx
}

fn finish_new_stream(last: u32, t: Instant) -> Transmitter {
    let mut tx = start_new_stream(last, t);
    unkey(&mut tx, t + ms(40), 2);
    expect_frame(&mut tx, t + ms(40), VOICE);
    expect_frame(&mut tx, t + ms(60), SILENCE);
    let end = t + ms(80);
    assert_eq!(tx.tick(end, report(end), false), Action::End);
    tx.on_audio_end_sent(end);
    let off = t + ms(200);
    assert_eq!(tx.tick(off, off_poll(off), false), Action::Idle);
    assert_eq!(tx.cleanup(off_poll(off)), Cleanup::None);
    tx
}

#[test]
fn an_old_unkey_cannot_admit_a_batch_of_old_speech() {
    let t = Instant::now();
    let mut tx = finish_new_stream(30, t);
    let now = t + ms(700);
    for (seq, frame) in [(27, None), (28, Some(OLD)), (29, Some(OLD)), (30, None)] {
        tx.on_usrp_packet(seq, frame, now, report(now), false);
    }
    expect_idle(&mut tx, now);
    // The stale batch must not advance the sequence, either.
    voice(&mut tx, now + ms(20), 3);
    expect_frame(&mut tx, now + ms(20), VOICE);
}

#[test]
fn old_unkey_after_long_silence_cannot_advance_the_new_stream() {
    let t = Instant::now();
    let mut tx = finish_new_stream(500, t);
    let now = t + ms(11_000);
    unkey(&mut tx, now, 500);
    expect_idle(&mut tx, now);
    for seq in 3..=99 {
        let at = now + ms(u64::from(seq - 2) * 20);
        voice(&mut tx, at, seq);
        expect_frame(&mut tx, at, VOICE);
    }
}

#[test]
fn two_plausible_old_voices_cannot_reclaim_the_previous_sequence() {
    let t = Instant::now();
    let mut tx = finish_new_stream(20, t);
    // Both jumps fit the elapsed time budget. The old channel's last
    // two voices still cannot displace the accepted seq 2.
    for (delay, seq) in [(500, 18), (520, 19)] {
        let now = t + ms(delay);
        tx.on_usrp_packet(seq, Some(OLD), now, report(now), false);
        expect_idle(&mut tx, now);
    }
    voice(&mut tx, t + ms(540), 3);
    expect_frame(&mut tx, t + ms(540), VOICE);
}

#[test]
fn duplicate_zero_and_one_cannot_capture_live_speech() {
    let t = Instant::now();
    let mut tx = start_new_stream(50_000, t);
    for seq in 2..=25 {
        let at = t + ms(u64::from(seq) * 20);
        if seq == 2 {
            for stale in [0, 1] {
                tx.on_usrp_packet(stale, Some(OLD), at, report(at), false);
            }
        }
        voice(&mut tx, at, seq);
        expect_frame(&mut tx, at, VOICE);
    }
    unkey(&mut tx, t + ms(520), 26);
    expect_frame(&mut tx, t + ms(520), VOICE);
    expect_frame(&mut tx, t + ms(540), SILENCE);
    assert_eq!(
        tx.tick(t + ms(560), report(t + ms(560)), false),
        Action::End
    );
}

#[test]
fn reconnect_can_recover_when_asl_zero_was_lost() {
    let t = Instant::now();
    let mut tx = Transmitter::new(&cfg(true), t);
    let stale = t + ms(10);
    tx.on_usrp_packet(50_000, Some(OLD), stale, report(stale), false);
    expect_idle(&mut tx, stale);
    // ASL sends nine voice frames and one unkey per 1.2 seconds. The
    // bridge must not wait until the new stream reaches packet 50,001.
    for seq in 1..100u32 {
        let i = u64::from(seq - 1);
        let at = t + ms(1000 + i / 10 * 1200 + i % 10 * 20);
        if seq.is_multiple_of(10) {
            unkey(&mut tx, at, seq);
        } else {
            voice(&mut tx, at, seq);
        }
        match tx.tick(at, report(at), false) {
            Action::Idle => (),
            Action::Voice(1) => {
                assert!(seq >= 3, "rollback without zero needs three live ticks");
                assert_eq!(tx.next_voice_frame(), VOICE);
                return;
            }
            action => panic!("unexpected {action:?} at {seq}"),
        }
    }
    panic!("no recovery in the first 99 packets");
}

#[test]
fn an_entire_low_sequence_batch_cannot_confirm_a_missing_zero() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    for seq in 1..=9 {
        tx.on_usrp_packet(seq, Some(OLD), t, report(t), false);
    }
    expect_idle(&mut tx, t);
    unkey(&mut tx, t + ms(20), 10);
    expect_idle(&mut tx, t + ms(20));
    expect_recovery(&mut tx, t + ms(1000), 11);
}

fn expect_recovery(tx: &mut Transmitter, t: Instant, first: u32) {
    // Bound recovery to the first three short calls, each one second apart.
    for call in 0..3 {
        for i in 0..=10 {
            let now = t + ms(u64::from(call * 1000 + i * 20));
            let seq = first + call * 11 + i;
            tx.on_usrp_packet(seq, (i < 10).then_some(VOICE), now, report(now), false);
            match tx.tick(now, report(now), false) {
                Action::Idle => (),
                Action::Voice(1) => {
                    assert_eq!(tx.next_voice_frame(), VOICE);
                    return;
                }
                action => panic!("unexpected {action:?} at {seq}"),
            }
        }
    }
    panic!("blocked all subsequent calls starting at seq {first}");
}

#[test]
fn losing_two_successors_of_zero_does_not_strand_the_new_channel() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    for tick in 0..=20 {
        let now = t + ms(u64::from(tick) * 20);
        match tick {
            0 | 3..=5 => voice(&mut tx, now, tick),
            6 => unkey(&mut tx, now, tick),
            _ => (),
        }
        match tx.tick(now, report(now), false) {
            Action::Voice(n) => {
                for _ in 0..n {
                    tx.next_voice_frame();
                }
            }
            Action::End => tx.on_audio_end_sent(now),
            Action::Idle => (),
        }
    }
    let off = t + ms(500);
    assert_eq!(tx.tick(off, off_poll(off), false), Action::Idle);
    expect_recovery(&mut tx, t + ms(1000), 7);
}

#[test]
fn reconnect_with_reordered_reset_and_loss_recovers_after_unkey() {
    let t = Instant::now();
    let mut tx = Transmitter::new(&cfg(true), t);
    // An old voice is followed by ASL seq 1 before 0, then a lost seq 2.
    for (stamp, seq) in [(10, 50_000), (100, 1), (120, 0), (160, 3), (180, 4)] {
        let at = t + ms(stamp);
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
    let end = t + ms(200);
    unkey(&mut tx, end, 5);
    expect_idle(&mut tx, end);
    expect_recovery(&mut tx, t + ms(1000), 6);
}

#[test]
fn loss_at_the_old_sequence_cannot_bypass_the_reconnect_guard() {
    let t = Instant::now();
    let mut tx = Transmitter::new(&cfg(true), t);
    for (stamp, seq) in [(10, 2), (360, 0), (380, 1), (420, 3), (440, 4), (460, 5)] {
        let at = t + ms(stamp);
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
}

#[test]
fn duplicate_zero_cannot_bypass_the_reconnect_guard() {
    let t = Instant::now();
    let mut tx = Transmitter::new(&cfg(false), t);
    for (stamp, seq) in [(10, 50_000), (390, 0), (410, 0), (430, 1), (450, 2)] {
        let at = t + ms(stamp);
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
}

#[test]
fn lost_successor_does_not_erase_a_busy_start() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    for seq in [0, 2, 3, 4] {
        let now = t + ms(u64::from(seq) * 20);
        let mut state = report(now);
        state.status.rx = seq == 0;
        state.activity.rx_busy_count = 1;
        tx.on_usrp_packet(seq, Some(VOICE), now, state, false);
        assert_eq!(tx.tick(now, state, false), Action::Idle, "keyed on {seq}");
        assert_eq!(tx.queued_frames(), 0);
    }
}

#[test]
fn n7600_unkey_never_flushes_a_busy_restart_after_loss() {
    let mut station = cfg(false);
    station.rx.model = Some(crate::config::Model::VrN7600);
    let t = Instant::now();
    let mut tx = Transmitter::new(&station, t - ms(500));
    unkey(&mut tx, t - ms(500), 500);
    for seq in [0, 2, 3, 4] {
        let at = t + ms(u64::from(seq) * 20);
        let busy = seq == 0;
        tx.on_usrp_packet(seq, (seq != 4).then_some(OLD), at, report(at), busy);
        assert_eq!(tx.tick(at, report(at), busy), Action::Idle);
    }
    assert_eq!(tx.queued_frames(), 0);
    // A fresh short call still flushes its own audio and filter tail.
    for seq in 5..=7 {
        let at = t + ms(600 + u64::from(seq - 5) * 20);
        voice(&mut tx, at, seq);
        assert_eq!(tx.tick(at, report(at), false), Action::Idle);
    }
    let end = t + ms(660);
    unkey(&mut tx, end, 8);
    assert_eq!(tx.tick(end, report(end), false), Action::Voice(4));
    for frame in [VOICE, VOICE, VOICE, SILENCE] {
        assert_eq!(tx.next_voice_frame(), frame);
    }
}

#[test]
fn expired_candidate_does_not_erase_an_rx_audio_pulse() {
    let t = Instant::now();
    let mut tx = after_unkey(500, t - ms(500), false);
    voice(&mut tx, t, 0);
    tx.on_local_rx_busy(t + ms(5));
    expect_idle(&mut tx, t + ms(100));
    for seq in 1..=4 {
        let at = t + ms(100 + u64::from(seq) * 20);
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
}

#[test]
fn unkey_after_loss_in_the_confirmation_batch_drains_without_watchdog() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    voice(&mut tx, t, 0);
    expect_idle(&mut tx, t);
    // A delayed tick drains voice 1 and unkey 4 together. 2 and 3 were lost.
    let next = t + ms(80);
    voice(&mut tx, next, 1);
    unkey(&mut tx, next, 4);
    expect_frame(&mut tx, next, VOICE);
    expect_frame(&mut tx, next + ms(20), VOICE);
    expect_frame(&mut tx, next + ms(40), SILENCE);
    let end = next + ms(60);
    assert_eq!(tx.tick(end, report(end), false), Action::End);
}

#[test]
fn unkey_in_a_delayed_batch_never_merges_two_calls() {
    let t = Instant::now();
    let mut tx = start_new_stream(30, t);
    // Delay the reader until 160ms. Lose 6 and 7 before unkey 8.
    let batch = t + ms(160);
    for seq in 2..=5 {
        voice(&mut tx, batch, seq);
    }
    unkey(&mut tx, batch, 8);
    for tick in 0..=5 {
        let at = batch + ms(u64::from(tick) * 20);
        if tick == 2 || tick == 3 {
            tx.on_usrp_packet(tick + 7, Some(OLD), at, report(at), false);
        }
        // Voice 1 was queued during restart confirmation, then 2..=5.
        expect_frame(&mut tx, at, if tick == 5 { SILENCE } else { VOICE });
    }
    let end = t + ms(280);
    assert_eq!(tx.tick(end, report(end), false), Action::End);
    tx.on_audio_end_sent(end);
    expect_idle(&mut tx, end + ms(20));
}

#[test]
fn reordered_unkey_stops_the_ordinary_stream() {
    for same_batch in [true, false] {
        let t = Instant::now();
        let mut tx = after_unkey(10, t - ms(500), false);
        voice(&mut tx, t, 11);
        expect_frame(&mut tx, t, VOICE);
        let early = t + ms(if same_batch { 40 } else { 20 });
        tx.on_usrp_packet(13, Some(OLD), early, report(early), false);
        if !same_batch {
            expect_frame(&mut tx, early, SILENCE);
        }
        unkey(&mut tx, t + ms(40), 12);
        expect_frame(&mut tx, t + ms(40), SILENCE);
        let end = t + ms(60);
        assert_eq!(tx.tick(end, report(end), false), Action::End);
        tx.on_audio_end_sent(end);
        expect_remainder_rejected(&mut tx, end, 14);
    }
}

fn expect_remainder_rejected(tx: &mut Transmitter, end: Instant, first: u32) {
    for i in 0..=4 {
        let at = end + ms(u64::from(i + 1) * 20);
        tx.on_usrp_packet(first + i, Some(OLD), at, off_poll(at), false);
        assert_eq!(tx.tick(at, off_poll(at), false), Action::Idle);
        assert_eq!(tx.queued_frames(), 0);
    }
}

#[test]
fn reordered_unkey_after_restart_cannot_key_mid_call_after_off() {
    for same_batch in [true, false] {
        let t = Instant::now();
        let mut tx = start_new_stream(30, t);
        let early = t + ms(40);
        tx.on_usrp_packet(3, Some(OLD), early, report(early), false);
        if same_batch {
            unkey(&mut tx, early, 2);
        }
        expect_frame(&mut tx, early, VOICE);
        if !same_batch {
            unkey(&mut tx, t + ms(60), 2);
        }
        expect_frame(&mut tx, t + ms(60), SILENCE);
        let end = t + ms(80);
        assert_eq!(tx.tick(end, report(end), false), Action::End);
        tx.on_audio_end_sent(end);
        expect_remainder_rejected(&mut tx, end, 4);
    }
}

#[test]
fn natural_wrap_sends_the_first_frame_immediately() {
    let t = Instant::now();
    let mut tx = after_unkey(u32::MAX, t - ms(500), false);
    voice(&mut tx, t, 0);
    expect_frame(&mut tx, t, VOICE);
}

#[test]
fn one_lost_successor_still_allows_a_fresh_pair() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    for seq in [0, 2] {
        let at = t + ms(20 * u64::from(seq));
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
    voice(&mut tx, t + ms(60), 3);
    expect_frame(&mut tx, t + ms(60), VOICE);
}

#[test]
fn a_late_high_sequence_does_not_key_after_silence() {
    let t = Instant::now();
    let mut tx = after_unkey(50_000, t - ms(500), false);
    voice(&mut tx, t, 49_999);
    expect_idle(&mut tx, t);
}

fn reconnect(last: u32, t: Instant) -> Transmitter {
    let previous = after_unkey(last, t - ms(5000), true);
    Transmitter::with_history(&cfg(true), t, previous.history())
}

#[test]
fn reconnect_cannot_start_at_the_old_high_after_losing_zero() {
    let t = Instant::now();
    let mut tx = reconnect(30, t);
    for n in 1..=60 {
        let at = t + ms(u64::from(n) * 20);
        voice(&mut tx, at, n);
        expect_idle(&mut tx, at);
    }
    unkey(&mut tx, t + ms(1220), 61);
    voice(&mut tx, t + ms(1240), 62);
    expect_frame(&mut tx, t + ms(1240), VOICE);
}

#[test]
fn consistently_paired_delivery_confirms_on_the_third_tick() {
    let t = Instant::now();
    for first in [1, 50_100, 51_000] {
        let mut tx = reconnect(50_000, t);
        for pair in 0..3 {
            let at = t + ms(1000 + u64::from(pair) * 40);
            let seq = first + pair * 2;
            voice(&mut tx, at, seq);
            voice(&mut tx, at, seq + 1);
            if pair < 2 {
                expect_idle(&mut tx, at);
            } else {
                expect_frame(&mut tx, at, VOICE);
            }
        }
    }
}

#[test]
fn a_recent_high_rollback_cannot_be_a_fresh_asl_stream() {
    let t = Instant::now();
    for mut tx in [after_unkey(50_000, t, false), reconnect(50_000, t)] {
        for i in 0..=5 {
            let at = t + ms(500 + 20 * u64::from(i));
            tx.on_usrp_packet(49_900 + i, Some(OLD), at, report(at), false);
            expect_idle(&mut tx, at);
        }
        voice(&mut tx, t + ms(640), 50_001);
        expect_frame(&mut tx, t + ms(640), VOICE);
    }
}

#[test]
fn a_restart_during_speech_stops_before_the_sequences_cross() {
    let t = Instant::now();
    let mut tx = after_unkey(4, t - ms(500), false);
    voice(&mut tx, t, 5);
    expect_frame(&mut tx, t, VOICE);
    for n in 0..=2 {
        let at = t + ms(u64::from(n + 1) * 20);
        voice(&mut tx, at, n);
        if n < 2 {
            expect_frame(&mut tx, at, SILENCE);
        } else {
            assert_eq!(tx.tick(at, report(at), false), Action::End);
            tx.on_audio_end_sent(at);
            expect_remainder_rejected(&mut tx, at, 3);
        }
    }
}

#[test]
fn busy_after_pcm_expiry_still_rejects_the_same_utterance() {
    for audio_pulse in [false, true] {
        let t = Instant::now();
        let mut tx = after_unkey(500, t - ms(500), false);
        voice(&mut tx, t, 0);
        expect_idle(&mut tx, t + ms(100));
        if audio_pulse {
            tx.on_local_rx_busy(t + ms(110));
        }
        for seq in 1..=5 {
            let at = t + ms(100 + u64::from(seq) * 20);
            let mut r = report(at);
            r.activity.rx_busy_count = u64::from(!audio_pulse);
            tx.on_usrp_packet(seq, Some(VOICE), at, r, false);
            assert_eq!(tx.tick(at, r, false), Action::Idle);
            assert_eq!(tx.queued_frames(), 0);
        }
    }
}

#[test]
fn cross_tick_reordering_restores_both_pcm_frames() {
    let t = Instant::now();
    let mut tx = after_unkey(10, t - ms(500), false);
    voice(&mut tx, t, 11);
    expect_frame(&mut tx, t, VOICE);
    for (stamp, seq) in [(20, 13), (40, 12)] {
        let at = t + ms(stamp);
        tx.on_usrp_packet(seq, Some([seq as u8; 320]), at, report(at), false);
        if seq == 13 {
            expect_frame(&mut tx, at, SILENCE);
        }
    }
    expect_frame(&mut tx, t + ms(40), [12; 320]);
    expect_frame(&mut tx, t + ms(60), [13; 320]);
}

#[test]
fn missing_zero_and_small_rollback_cannot_hide_a_busy_start() {
    let t = Instant::now();
    let mut tx = after_unkey(8, t - ms(500), false);
    for n in 1..=12 {
        let at = t + ms(u64::from(n) * 20);
        tx.on_usrp_packet(n, Some(VOICE), at, report(at), n == 1);
        expect_idle(&mut tx, at);
    }
    unkey(&mut tx, t + ms(260), 13);
    voice(&mut tx, t + ms(280), 14);
    expect_frame(&mut tx, t + ms(280), VOICE);
}

#[test]
fn consecutive_losses_after_zero_need_a_fresh_live_pair() {
    let t = Instant::now();
    for lost in 1..=5 {
        let mut tx = after_unkey(50_000, t - ms(500), false);
        tx.on_usrp_packet(0, Some(OLD), t, report(t), false);
        expect_idle(&mut tx, t);
        let now = t + ms(20 * u64::from(lost + 1));
        voice(&mut tx, now, lost + 1);
        expect_idle(&mut tx, now);
        voice(&mut tx, now + ms(20), lost + 2);
        expect_frame(&mut tx, now + ms(20), VOICE);
        assert_eq!(tx.next_voice_frame(), VOICE);
    }
}

#[test]
fn reset_while_waiting_for_off_never_keys_halfway_through_the_new_call() {
    let t = Instant::now();
    for duplex in [false, true] {
        for first in [60, 1_000] {
            for seqs in [&[0, 1, 2][..], &[1, 0, 2], &[1, 2], &[0, 2], &[2]] {
                let mut tx = keyed(&cfg(duplex), t);
                unkey(&mut tx, t + ms(20), 2);
                expect_frame(&mut tx, t + ms(20), SILENCE);
                assert_eq!(tx.tick(t + ms(40), report(t), false), Action::End);
                tx.on_audio_end_sent(t + ms(40));

                // Duplicate or backward voices are still evidence of a talker.
                // OFF may arrive after several hundred milliseconds on N7600.
                let mut now = t + ms(first);
                for &seq in seqs {
                    voice(&mut tx, now, seq);
                    expect_idle(&mut tx, now);
                    now += ms(20);
                }
                assert_eq!(tx.tick(now, off_poll(now), false), Action::Idle);
                for seq in 3..=30 {
                    voice(&mut tx, now, seq);
                    expect_idle(&mut tx, now);
                    now += ms(20);
                }
                unkey(&mut tx, now, 31);
                voice(&mut tx, now + ms(20), 32);
                expect_frame(&mut tx, now + ms(20), VOICE);
            }
        }
    }
}

#[test]
fn active_reset_stops_even_when_the_last_sequence_is_small() {
    let t = Instant::now();
    for last in [1, 2, 3] {
        for seqs in [[0, 1, 2], [0, 1, 3], [0, 2, 3], [1, 2, 3]] {
            if seqs[1] > last {
                continue;
            }
            let mut tx = after_unkey(last - 1, t - ms(500), false);
            voice(&mut tx, t, last);
            expect_frame(&mut tx, t, VOICE);
            for (index, seq) in seqs.into_iter().enumerate() {
                let now = t + ms(u64::from(seq + 1) * 20);
                tx.on_usrp_packet(seq, Some(OLD), now, report(now), false);
                if index < 2 {
                    expect_frame(&mut tx, now, SILENCE);
                } else {
                    assert_eq!(
                        tx.tick(now, report(now), false),
                        Action::End,
                        "last={last} reset={seqs:?}"
                    );
                    assert_eq!(tx.queued_frames(), 0);
                    tx.on_audio_end_sent(now);
                    expect_remainder_rejected(&mut tx, now, seq + 1);
                }
            }
        }
    }
}

#[test]
fn stale_zero_cannot_erase_a_reordered_next_speaker() {
    let t = Instant::now();
    let mut tx = keyed(&cfg(false), t);
    // The next speaker's first packet precedes the unkey. A duplicate
    // from the first speaker must not replace the pending gap metadata.
    voice(&mut tx, t + ms(20), 3);
    voice(&mut tx, t + ms(20), 0);
    unkey(&mut tx, t + ms(40), 2);
    expect_frame(&mut tx, t + ms(40), SILENCE);
    let end = t + ms(60);
    assert_eq!(tx.tick(end, report(end), false), Action::End);
    tx.on_audio_end_sent(end);
    expect_remainder_rejected(&mut tx, end, 4);
}

#[test]
fn repeated_voice_does_not_restart_interruption_evidence() {
    let t = Instant::now();
    for duplicate in [0, 1] {
        let mut tx = keyed(&cfg(false), t);
        for (delay, seq) in [(20, 0), (40, 1), (60, duplicate)] {
            voice(&mut tx, t + ms(delay), seq);
            expect_frame(&mut tx, t + ms(delay), SILENCE);
        }
        let end = t + ms(80);
        voice(&mut tx, end, 2);
        assert_eq!(tx.tick(end, report(end), false), Action::End);
    }
}

#[test]
fn reconnect_after_overlap_with_a_short_call_never_replays_its_tail() {
    let t = Instant::now();
    let config = cfg(true);
    let mut previous = keyed(&config, t);
    unkey(&mut previous, t + ms(20), 2);
    // ASL restarts while the preceding call is still draining.
    voice(&mut previous, t + ms(20), 0);
    expect_frame(&mut previous, t + ms(20), SILENCE);
    let sent = t + ms(40);
    assert_eq!(previous.tick(sent, report(sent), false), Action::End);
    previous.on_audio_end_sent(sent);
    assert!(previous.guard.blocked(sent, ms(400)));
    let reconnect = t + ms(500);
    let mut tx = Transmitter::with_history(&config, reconnect, previous.history());
    // Lose 1. Duplicate 2 just before the reconnect guard expires and
    // cross the previous high immediately afterwards.
    for seq in 2..=30 {
        let at = reconnect + ms(390 + 20 * u64::from(seq - 2));
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
    unkey(&mut tx, reconnect + ms(970), 31);
    voice(&mut tx, reconnect + ms(990), 32);
    expect_frame(&mut tx, reconnect + ms(990), VOICE);
}

#[test]
fn an_ignored_voice_during_stale_status_cannot_resume_on_status_refresh() {
    let t = Instant::now();
    let mut tx = after_unkey(2, t, false);
    let start = t + STATUS_MAX_AGE;
    tx.on_usrp_packet(1, Some(OLD), start, report(t), false);
    for seq in 2..=8 {
        let at = start + ms(20 * u64::from(seq - 1));
        voice(&mut tx, at, seq);
        expect_idle(&mut tx, at);
    }
    let next = start + ms(540);
    voice(&mut tx, next, 9);
    expect_frame(&mut tx, next, VOICE);
}

#[test]
fn n7600_prebuffer_reset_discards_both_talkers_before_any_audio_write() {
    let t = Instant::now();
    let mut station = cfg(false);
    station.rx.model = Some(crate::config::Model::VrN7600);
    let mut tx = keyed(&station, t);
    voice(&mut tx, t + ms(20), 2);
    for seq in 0..=20 {
        let now = t + ms(40 + 20 * u64::from(seq));
        tx.on_usrp_packet(seq, Some(OLD), now, report(now), false);
        assert_eq!(tx.tick(now, report(now), false), Action::Idle);
        if seq >= 2 {
            assert_eq!(tx.queued_frames(), 0);
            assert_eq!(tx.cleanup(report(now)), Cleanup::None);
        }
    }
    let now = t + ms(460);
    unkey(&mut tx, now, 21);
    voice(&mut tx, now + ms(20), 22);
    unkey(&mut tx, now + ms(40), 23);
    assert_eq!(tx.tick(now + ms(40), report(now), false), Action::Voice(2));
    assert_eq!(tx.next_voice_frame(), VOICE);
    assert_eq!(tx.next_voice_frame(), SILENCE);
}
