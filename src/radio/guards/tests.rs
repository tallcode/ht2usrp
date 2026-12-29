use super::*;
use crate::{
    bridge::{Action, Cleanup, Transmitter},
    config::Model,
    radio::gaia::{command, INFO, STATUS},
};

#[test]
fn status_bits_and_commands() {
    assert_eq!(command(INFO, &[3]), [0xff, 1, 0, 1, 0, 2, 0, 4, 3]);
    assert_eq!(command(STATUS, &[]), [0xff, 1, 0, 0, 0, 2, 0, 20]);
    assert!(RadioStatus::parse(&[128]).is_err());
    assert!(RadioStatus::parse(&[128, 2, 0]).is_err());
    assert_eq!(RadioStatus::parse(&[128, 2]).unwrap().rssi, None);
    assert_eq!(
        RadioStatus::parse(&[0xb0, 0xf2, 0x85, 0x44])
            .unwrap()
            .channel,
        31
    );
    let s = RadioStatus::parse(&[0xa0, 2, 0x85, 0x40]).unwrap();
    assert_eq!((s.region, s.rssi, s.aoc), (Some(21), Some(8), true));
    assert!(s.carrier(Cos::Sq));
    assert!(!s.carrier(Cos::Both));
    assert!(!s.carrier(Cos::InRx));
}
#[test]
fn n7600_compact_info_and_status_examples() -> Result<()> {
    // KY-Benny-HTC FINDINGS sections 2 and 11e-2. The TX flag
    // sometimes represents a post-RX hold. Treat both states as busy.
    let mut c = RadioGuards::new("test", false);
    assert_eq!(c.device_info(&[0, 1, 0, 0x92])?, ProductId::Compact(0));
    assert_eq!(c.channel_count, None);
    assert!(c.device_info(&[0; 5]).is_err());
    for (flags, extra, rssi, rx, tx) in [
        (0x80, 0x41, 0, false, false),
        (0x90, 0x41, 0x20, true, false),
        (0xc0, 0x43, 0, false, true),
        (0xc0, 0x41, 0, false, true),
    ] {
        c.on_notification(&[flags, extra, rssi, 4])?;
        let status = c.report.unwrap().status;
        assert_eq!((status.channel, status.rx, status.tx), (20, rx, tx));
    }
    Ok(())
}
#[test]
fn short_status_uses_channel_a_high_bits_and_detects_vfo() -> Result<()> {
    let mut c = RadioGuards::new("test", false);
    assert_eq!(
        c.device_info(&[1, 0x12, 0x34, 1, 0, 147, 0, 0x60, 32, 0])?,
        ProductId::Full(0x1234)
    );
    c.on_notification(&[0x80, 0x41])?;

    let mut settings = [0; 10];
    settings[0] = 0x45;
    settings[9] = 0x10;
    c.verify_settings(&settings)?;
    let mut channel = [0; 25];
    channel[0] = 20;
    c.verify_memory(&channel)?;
    c.on_notification(&[0x90, 0x41])?;
    assert_eq!(c.report.unwrap().status.channel, 20);
    settings[9] = 0;
    assert!(c.verify_settings(&settings).is_err());
    assert!(c.check_slot(252).is_err());
    c.probe = true;
    c.check_slot(252)?;
    Ok(())
}
#[test]
fn frequency_flags_and_watch_mode_use_distinct_bytes() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.expected_tx_hz = 145_000_000;
    let mut raw = [0; 25];
    raw[1..5].copy_from_slice(&cfg.expected_tx_hz.to_be_bytes());
    // Wide FM, high power, fixed settings, BCLO and name bytes should
    // not be treated as talkaround, disabled TX, offset, or reverse.
    raw[13] = 0x50;
    raw[14] = 0xe4;
    raw[15] = 0x4a;
    for len in [14, 15, 25] {
        let mut c = RadioGuards::new("test", false);
        c.on_notification(&[0x80, 2, 0, 0])?;
        c.verify_memory(&raw[..len])?;
        c.validate_tx(&cfg)?;
        c.verify_settings(&[0, 0x4f, 0x80])?;
        for blocked in [0x10, 0x20, 0x30, 0x80] {
            assert!(c.verify_settings(&[0, blocked, 0]).is_err());
        }
        let mut changed = raw;
        changed[14] |= 8;
        assert!(c.verify_memory(&changed).is_err());
    }
    Ok(())
}
#[test]
fn short_status_memory_and_relay_guards() -> Result<()> {
    let mut c = RadioGuards::new("test", false);
    c.on_notification(&[128, 0x12, 0x85, 0x44])?;

    c.on_notification(&[128, 0x12])?;
    assert_eq!(c.report.unwrap().status.channel, 17);
    let mut raw = [0; 14];
    raw[0] = 17;
    c.verify_memory(&raw)?;
    raw[1] = 1;
    assert!(c.verify_memory(&raw).is_err());
    assert!(c.on_notification(&[128, 0x22]).is_err());
    assert!(c.verify_settings(&[0, 0, 0x40]).is_err());
    let mut vfo = [0; 15];
    vfo[0] = 14;
    vfo[14] = 64;
    assert!(c.event(&vfo).is_err());
    Ok(())
}
#[test]
fn tx_frequency_mode_and_flags() -> Result<()> {
    let mut c = RadioGuards::new("test", false);
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.expected_tx_hz = 145_000_000;
    assert!(c.validate_tx(&cfg).is_err());
    c.on_notification(&[0x80, 2, 0, 0])?;
    let mut raw = [0; 15];
    raw[1..5].copy_from_slice(&cfg.expected_tx_hz.to_be_bytes());
    c.memory = Some(Memory::parse(&raw)?);
    c.validate_tx(&cfg)?;
    cfg.expected_tx_hz += 1;
    assert!(c.validate_tx(&cfg).is_err());
    cfg.expected_tx_hz = 0;
    for flag in [0x02, 0x08] {
        raw[14] = flag;
        c.memory = Some(Memory::parse(&raw)?);
        assert!(c.validate_tx(&cfg).is_err());
    }
    raw[14] = 0;
    for flag in [1, 32] {
        raw[13] = flag;
        c.memory = Some(Memory::parse(&raw)?);
        assert!(c.validate_tx(&cfg).is_err());
    }
    raw[13] = 0;
    raw[1] |= 0x40;
    c.memory = Some(Memory::parse(&raw)?);
    assert!(c.validate_tx(&cfg).is_err());
    Ok(())
}
#[test]
fn short_settings_must_match_known_bits() -> Result<()> {
    let mut c = RadioGuards::new("TX", false);
    c.on_notification(&[0x80, 0x41, 0, 4])?;

    assert_eq!(c.report.unwrap().status.channel, 20);
    assert!(
        c.verify_settings(&[0x50, 0, 0]).is_err(),
        "low bits 5 and 4 disagree"
    );
    assert!(c.last_settings.is_none());
    Ok(())
}

#[test]
fn four_bits_require_known_capacity_or_full_channel_evidence() -> Result<()> {
    for count in [0, 8, 16, 17, 32] {
        let mut guards = RadioGuards::new("TX", false);
        guards.device_info(&[1, 0, 1, 1, 0, 147, 0, 0x60, count])?;
        guards.on_notification(&[0x80, 0x41])?;
        guards.verify_settings(&[0x40, 0, 0])?;
        if matches!(count, 8 | 16) {
            assert_eq!(guards.verified_channel()?, 4);
        } else {
            assert!(guards.verified_channel().is_err());
        }
    }
    Ok(())
}

#[test]
fn short_packets_cannot_renew_an_expired_channel_or_hide_a_bank_change() -> Result<()> {
    let mut guards = RadioGuards::new("TX", false);
    let old = Instant::now() - VERIFY_LIMIT - Duration::from_secs(1);
    guards.on_poll_reply(&[0x80, 0x41, 0, 4], old)?;
    guards.on_notification(&[0x80, 0x41])?;
    guards.verify_settings(&[0x40, 0, 0])?;
    assert!(guards.verified_channel().is_err());
    guards.on_notification(&[0x80, 0x41, 0, 4])?;
    assert_eq!(guards.verified_channel()?, 20);
    assert!(guards.on_notification(&[0x80, 0x41, 0, 0x44]).is_err());
    Ok(())
}

#[test]
fn only_explicit_polls_prove_unkey_and_new_tx_revokes_it() -> Result<()> {
    let mut guards = RadioGuards::new("TX", false);
    let issued = Instant::now() - Duration::from_millis(10);
    let idle = [0x80, 0x41];
    guards.on_notification(&idle)?;
    assert_eq!(guards.report.unwrap().off_confirmed_at, None);
    // Even when the link streams idle notifications continuously a poll can
    // confirm OFF, but the event itself cannot advance the confirmation time.
    guards.on_poll_reply(&idle, issued)?;
    guards.on_notification(&idle)?;
    assert_eq!(guards.report.unwrap().off_confirmed_at, Some(issued));
    guards.on_notification(&[0xc0, 0x41])?;
    guards.on_notification(&idle)?;
    guards.on_poll_reply(&idle, issued + Duration::from_millis(1))?;
    assert_eq!(guards.report.unwrap().off_confirmed_at, None);
    Ok(())
}

fn start_tx(duplex: bool, prebuffer: bool, at: Instant, initial: StatusReport) -> Transmitter {
    let mut cfg = StationConfig::parse(if duplex {
        include_str!("../../../config/examples/duplex.toml")
    } else {
        include_str!("../../../config/examples/simplex.toml")
    })
    .unwrap();
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    if prebuffer {
        cfg.tx.as_mut().unwrap_or(&mut cfg.rx).model = Some(Model::VrN7600);
    }
    let mut tx = Transmitter::new(&cfg, at);
    tx.on_usrp_packet(0, None, at, initial, false);
    tx.on_usrp_packet(1, Some([11; 320]), at, initial, false);
    tx
}

fn event(guards: &mut RadioGuards, at: Instant, flags: u8) -> Result<()> {
    guards.record_status(
        &[flags, 0x41, 0, 4],
        Observation::Notification { received_at: at },
    )
}

#[test]
fn contradictory_rx_poll_blocks_only_simplex_and_never_opens_cos() -> Result<()> {
    let t = Instant::now();
    let ms = Duration::from_millis;
    for flags in [0x90, 0xa0, 0xb0] {
        let mut guards = RadioGuards::new("TX", false);
        event(&mut guards, t + ms(5), 0x80)?;
        guards.on_poll_reply(&[flags, 0x41, 0, 4], t)?;
        event(&mut guards, t + ms(8), 0x80)?;
        let busy = guards.report.unwrap();
        assert!(busy.activity.rx_poll_conflict);
        assert!(!busy.status.carrier(Cos::Sq));
        assert!(!busy.status.carrier(Cos::InRx));
        let mut simplex = start_tx(false, false, t + ms(10), busy);
        assert_eq!(simplex.tick(t + ms(10), busy, false), Action::Idle);
        let mut duplex = start_tx(true, false, t + ms(10), busy);
        assert_eq!(duplex.tick(t + ms(10), busy, true), Action::Voice(1));
        guards.on_poll_reply(&[0x80, 0x41, 0, 4], t + ms(20))?;
        let clear = guards.report.unwrap();
        assert!(!clear.activity.rx_poll_conflict);
        simplex.on_usrp_packet(2, Some([12; 320]), t + ms(30), clear, false);
        assert_eq!(simplex.tick(t + ms(30), clear, false), Action::Idle);
        simplex.on_usrp_packet(3, None, t + ms(40), clear, false);
        simplex.on_usrp_packet(4, Some([13; 320]), t + ms(50), clear, false);
        assert_eq!(simplex.tick(t + ms(50), clear, false), Action::Voice(1));
    }
    Ok(())
}

#[test]
fn prebuffer_catches_transient_busy_between_ticks() -> Result<()> {
    let t = Instant::now();
    let ms = Duration::from_millis;
    for duplex in [false, true] {
        for flags in [0x90, 0xa0, 0xb0, 0xc0] {
            let mut guards = RadioGuards::new("TX", false);
            guards.on_poll_reply(&[0x80, 0x41, 0, 4], t)?;
            let idle = guards.report.unwrap();
            let mut tx = start_tx(duplex, true, t, idle);
            assert_eq!(tx.tick(t, idle, false), Action::Idle);
            event(&mut guards, t + ms(5), flags)?;
            event(&mut guards, t + ms(12), 0x80)?;
            let final_report = guards.report.unwrap();
            let now = t + ms(20);
            tx.on_usrp_packet(2, None, now, final_report, false);
            let action = tx.tick(now, final_report, false);
            if duplex && flags != 0xc0 {
                assert_eq!(action, Action::Voice(2));
            } else {
                assert_eq!(action, Action::Idle);
                assert_eq!(tx.cleanup(final_report), Cleanup::None);
                assert_eq!(tx.queued_frames(), 0);
            }
        }
    }
    Ok(())
}

#[test]
fn hardware_stop_between_ticks_ends_voice_even_if_tx_reasserts() -> Result<()> {
    let t = Instant::now();
    let ms = Duration::from_millis;
    for duplex in [false, true] {
        for reassert in [false, true] {
            let mut guards = RadioGuards::new("TX", false);
            guards.on_poll_reply(&[0x80, 0x41, 0, 4], t)?;
            let idle = guards.report.unwrap();
            let mut tx = start_tx(duplex, false, t, idle);
            assert_eq!(tx.tick(t, idle, false), Action::Voice(1));
            tx.next_voice_frame();
            event(&mut guards, t + ms(5), 0xc0)?;
            event(&mut guards, t + ms(12), 0x80)?;
            if reassert {
                event(&mut guards, t + ms(15), 0xc0)?;
            }
            let report = guards.report.unwrap();
            tx.on_usrp_packet(2, Some([12; 320]), t + ms(20), report, false);
            assert_eq!(tx.tick(t + ms(20), report, false), Action::End);
            assert_eq!(tx.queued_frames(), 0);
            assert_eq!(tx.cleanup(report), Cleanup::SendEnd { attempt: 1 });
        }
    }
    Ok(())
}

#[test]
fn idle_events_cannot_hide_stuck_tx_or_reset_retry_budget() -> Result<()> {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut guards = RadioGuards::new("TX", false);
    guards.on_poll_reply(&[0x80, 0x41, 0, 4], t)?;
    let idle = guards.report.unwrap();
    let mut tx = start_tx(true, false, t, idle);
    assert_eq!(tx.tick(t, idle, false), Action::Voice(1));
    tx.next_voice_frame();
    tx.on_usrp_packet(2, None, t + ms(20), idle, false);
    assert_eq!(tx.tick(t + ms(20), idle, false), Action::Voice(1));
    tx.next_voice_frame();
    let mut sent = t + ms(40);
    assert_eq!(tx.tick(sent, idle, false), Action::End);
    tx.on_audio_end_sent(sent);
    for attempt in 1..=3 {
        guards.on_poll_reply(&[0xc0, 0x41, 0, 4], sent + ms(499))?;
        event(&mut guards, sent + ms(510), 0x80)?;
        assert_eq!(
            tx.tick(sent + ms(520), guards.report.unwrap(), true),
            Action::Idle
        );
        guards.on_poll_reply(&[0xc0, 0x41, 0, 4], sent + ms(600))?;
        event(&mut guards, sent + ms(610), 0x80)?;
        let latest = guards.report.unwrap();
        assert!(!latest.status.tx);
        assert_eq!(latest.off_confirmed_at, None);
        sent += ms(620);
        let action = tx.tick(sent, latest, true);
        if attempt < 3 {
            assert_eq!(action, Action::End);
            tx.on_audio_end_sent(sent);
        } else {
            assert_eq!(action, Action::Idle);
            assert_eq!(tx.cleanup(latest), Cleanup::Unconfirmed);
        }
    }
    Ok(())
}
