use super::*;
use crate::bridge::{Action, Transmitter};

#[tokio::test]
async fn connection_loss_or_rejected_read_stops_polling() -> Result<()> {
    for reply in [None, Some(vec![1]), Some(vec![])] {
        let (socket, peer) = Stream::pair();
        let mut c = ControlSession::new("RX", true, socket);
        c.guards.event(&[1, 0x80, 0x02])?;
        let live = LiveRadioState::new(c.guards.report.unwrap());
        let mut remote = ControlSession::new("mock", true, peer);
        let respond = async {
            assert_eq!(remote.next().await?, (STATUS, vec![]));
            if let Some(body) = &reply {
                remote.socket.write(&command(STATUS | REPLY, body)).await?;
            }
            drop(remote);
            Ok::<_, anyhow::Error>(())
        };
        let (result, sent) = timeout(Duration::from_secs(1), async {
            tokio::join!(c.monitor(&live), respond)
        })
        .await?;
        sent?;
        let err = format!("{:#}", result.unwrap_err());
        assert!(
            err.contains(if reply.is_none() {
                "control read"
            } else {
                "rejected"
            }),
            "{err}"
        );
    }
    Ok(())
}
#[tokio::test]
async fn delayed_poll_cannot_confirm_stop_or_hide_a_newer_event() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut c = ControlSession::new("TX", false, socket);
    c.guards.event(&[1, 0x80, 2])?;

    c.guards.verify_settings(&[0; 10])?;
    c.guards.verify_memory(&[0; 14])?;
    let live = LiveRadioState::new(c.guards.report.unwrap());
    let mut remote = ControlSession::new("mock", false, peer);
    let reply = async {
        assert_eq!(remote.next().await?, (STATUS, vec![]));
        let stop = Instant::now();
        remote
            .socket
            .write(&command(STATUS | REPLY, &[0, 0x80, 2]))
            .await?;
        Ok::<_, anyhow::Error>(stop)
    };
    let (_, stop) = tokio::try_join!(c.poll(1, &live), reply)?;
    assert!(live.report.get().observed_at <= stop);
    assert!(live
        .report
        .get()
        .off_confirmed_at
        .is_some_and(|at| at <= stop));
    let reply_after_event = async {
        assert_eq!(remote.next().await?, (STATUS, vec![]));
        remote.socket.write(&command(EVENT, &[1, 0xc0, 2])).await?;
        remote
            .socket
            .write(&command(STATUS | REPLY, &[0, 0x80, 2]))
            .await
    };
    tokio::try_join!(c.poll(1, &live), reply_after_event)?;
    assert!(live.report.get().status.tx);
    assert_eq!(live.report.get().off_confirmed_at, None);
    Ok(())
}
#[tokio::test]
async fn notification_fallback_and_legacy_initialization() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut radio = ControlSession::new("TX", false, socket);
    let mut remote = ControlSession::new("mock", false, peer);
    let exchange = async {
        assert_eq!(remote.next().await?, (INFO, vec![3]));
        remote
            .socket
            .write(&command(INFO | REPLY, &[0, 0, 1, 0, 0x92]))
            .await?;
        assert_eq!(remote.next().await?, (REGISTER, WITH_SETTINGS.to_vec()));
        remote
            .socket
            .write(&command(REGISTER | REPLY, &[1]))
            .await?;
        assert_eq!(remote.next().await?, (STATUS, vec![]));
        assert_eq!(remote.next().await?, (REGISTER, STATUS_AND_VFO.to_vec()));
        remote
            .socket
            .write(&command(STATUS | REPLY, &[0, 0x80, 0x41, 0, 4]))
            .await?;
        assert_eq!(remote.next().await?, (SETTINGS, vec![]));
        remote
            .socket
            .write(&command(SETTINGS | REPLY, &[0, 0x40, 1, 0]))
            .await?;
        assert_eq!(remote.next().await?, (CHANNEL, vec![20]));
        let mut memory = [0; 15];
        memory[1] = 20;
        remote
            .socket
            .write(&command(CHANNEL | REPLY, &memory))
            .await
    };
    let models = ModelMap::default();
    tokio::try_join!(radio.initialize(&models), exchange)?;
    assert!(radio.basic_subscription);
    assert_eq!(radio.guards.memory_id()?, 20);
    Ok(())
}
#[tokio::test]
async fn probe_accepts_unsupported_optional_reads() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut c = ControlSession::new("RX", true, socket);
    for (code, payload) in [
        (INFO, vec![0, 0, 1, 0, 0x92]),
        (STATUS, vec![0, 0x80, 0x01, 0, 0]),
        (SETTINGS, vec![1]),
        (CHANNEL, vec![1]),
    ] {
        peer.write(&command(code | REPLY, &payload)).await?;
    }
    c.initialize(&ModelMap::default()).await?;
    assert!(c.guards.memory_id().is_err());
    Ok(())
}
#[tokio::test]
async fn fragmented_and_interleaved_control() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut ctrl = ControlSession::new("RX", false, socket);
    let mut notification = command(EVENT, &[1, 0xb0, 2]);
    notification[2] = 1;
    notification.push(0x44);
    peer.write(b"noise").await?;
    peer.write(&notification[..3]).await?;
    let responder = async {
        let mut buf = [0; 8];
        let mut pos = 0;
        while pos < 8 {
            pos += peer.read(&mut buf[pos..]).await?;
        }
        assert_eq!(buf[..], command(STATUS, &[]));
        tokio::task::yield_now().await;
        peer.write(&[&notification[3..], &command(STATUS | REPLY, &[0, 128, 2])].concat())
            .await
    };
    tokio::try_join!(ctrl.request(STATUS, &[]), responder)?;
    assert!(ctrl.guards.report.unwrap().status.rx);
    Ok(())
}
#[tokio::test]
async fn tx_requires_an_unambiguous_channel() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut c = ControlSession::new("TX", false, socket);
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.expected_tx_hz = 145_000_000;
    let mut mem = vec![0; 16];
    mem[1] = 4;
    mem[2..6].copy_from_slice(&cfg.expected_tx_hz.to_be_bytes());
    for (code, payload) in [
        (INFO, vec![0, 0, 1, 0, 147]),
        (STATUS, vec![0, 0x80, 0x41]),
        (SETTINGS, vec![0, 0x40, 0, 0]),
        (CHANNEL, mem),
    ] {
        peer.write(&command(code | REPLY, &payload)).await?;
    }
    let check = c
        .initialize(&ModelMap::default())
        .await
        .and_then(|_| c.validate_tx(&cfg));
    assert!(
        check.as_ref().is_err_and(|e| e.is::<Inhibit>()),
        "a matching frequency in slot 4 cannot rule out slot 20"
    );
    Ok(())
}
#[tokio::test]
async fn buffered_idle_event_cannot_confirm_unkey() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut c = ControlSession::new("TX", false, socket);
    let t = Instant::now() - Duration::from_millis(40);
    c.guards.on_poll_reply(&[0x80, 0x41], t)?;
    let live = LiveRadioState::new(c.guards.report.unwrap());
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    let mut tx = Transmitter::new(&cfg, t);
    tx.on_usrp_packet(0, None, t, live.report.get(), false);
    tx.on_usrp_packet(1, Some([1; 320]), t, live.report.get(), false);
    assert_eq!(tx.tick(t, live.report.get(), false), Action::Voice(1));
    tx.next_voice_frame();
    let tail = t + Duration::from_millis(20);
    tx.on_usrp_packet(2, None, tail, live.report.get(), false);
    assert_eq!(tx.tick(tail, live.report.get(), false), Action::Voice(1));
    tx.next_voice_frame();
    assert_eq!(
        tx.tick(Instant::now(), live.report.get(), false),
        Action::End
    );
    // The control channel already has an old idle event when the audio write finishes.
    peer.write(&command(EVENT, &[1, 0x80, 0x41])).await?;
    let (audio, _sink) = Stream::pair();
    audio.write(crate::audio::END).await?;
    let sent = Instant::now();
    tx.on_audio_end_sent(sent);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let (code, body) = c.next().await?;
    c.handle(code, &body, Some(&live)).await?;
    assert_eq!(
        tx.tick(Instant::now(), live.report.get(), false),
        Action::Idle
    );
    let after = sent + Duration::from_millis(600);
    c.guards.on_poll_reply(&[0xc0, 0x41], after)?;
    c.publish(Some(&live));
    assert_eq!(
        tx.tick(after, live.report.get(), false),
        Action::End,
        "TX still on after 600 ms, the queued event must not cancel retries"
    );
    tx.on_audio_end_sent(after);
    let confirmed = after + Duration::from_millis(80);
    c.guards.on_poll_reply(&[0x80, 0x41], confirmed)?;
    c.publish(Some(&live));
    tx.on_usrp_packet(3, Some([2; 320]), confirmed, live.report.get(), false);
    assert_eq!(
        tx.tick(confirmed, live.report.get(), false),
        Action::Voice(1),
        "a new poll after the retry should release the interlock"
    );
    Ok(())
}

#[tokio::test]
async fn startup_poll_preserves_interleaved_busy_event() -> Result<()> {
    for (event_flags, reply_flags) in [(0xc0, 0x80), (0x80, 0xc0)] {
        let (socket, peer) = Stream::pair();
        let mut c = ControlSession::new("TX", false, socket);
        c.guards.event(&[1, 0x80, 0x41])?;

        let sender = async {
            let mut request = [0; 8];
            let mut n = 0;
            while n < request.len() {
                n += peer.read(&mut request[n..]).await?;
            }
            assert_eq!(request.as_slice(), command(STATUS, &[]));
            peer.write(&command(EVENT, &[1, event_flags, 0x41])).await?;
            peer.write(&command(STATUS | REPLY, &[0, reply_flags, 0x41]))
                .await
        };
        tokio::try_join!(sender, c.request(STATUS, &[]))?;
        assert!(
            c.guards.report.unwrap().status.tx,
            "startup must use the same ordering as live polling"
        );
        assert_eq!(c.guards.report.unwrap().off_confirmed_at, None);
    }
    Ok(())
}

#[tokio::test]
async fn conflicting_checksums_cannot_both_pass() -> Result<()> {
    let mut accepted = 0;
    for checksum in [0x42, 0x43] {
        let (socket, peer) = Stream::pair();
        let mut c = ControlSession::new("TX", false, socket);
        let mut packet = command(EVENT, &[1, 0x80, 0x41]);
        packet[2] = 1;
        packet.push(checksum);
        peer.write(&packet).await?;
        // A following unflagged frame lets the parser skip a corrupt frame.
        peer.write(&command(STATUS | REPLY, &[0, 0x80, 0x41]))
            .await?;
        drop(peer);
        if matches!(c.next().await, Ok((EVENT, _))) {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 0, "both corrupted frames must be discarded");
    Ok(())
}

#[tokio::test]
async fn probe_does_not_read_a_slot_from_ambiguous_low_bits() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut control = ControlSession::new("RX", true, socket);
    for (code, payload) in [
        (INFO, vec![0, 0, 1, 0, 147]),
        (STATUS, vec![0, 0x80, 0x41]),
        (SETTINGS, vec![0, 0x40, 0, 0]),
    ] {
        peer.write(&command(code | REPLY, &payload)).await?;
    }
    timeout(
        Duration::from_secs(1),
        control.initialize(&ModelMap::default()),
    )
    .await??;
    assert!(control.guards.memory_id().is_err());
    Ok(())
}

#[tokio::test]
async fn older_full_reply_completes_identity_without_overwriting_new_busy_event() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut control = ControlSession::new("TX", false, socket);
    peer.write(&command(EVENT, &[1, 0xc0, 0x41])).await?;
    peer.write(&command(STATUS | REPLY, &[0, 0x80, 0x41, 0, 4]))
        .await?;
    control.request(STATUS, &[]).await?;
    assert_eq!(control.guards.verified_channel()?, 20);
    let report = control.guards.report.unwrap();
    assert!(report.status.tx);
    assert_eq!(report.off_confirmed_at, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn invalid_idle_reply_times_out_without_clearing_tx() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut control = ControlSession::new("TX", false, socket);
    control.guards.event(&[1, 0xc0, 0x41, 0, 4])?;
    let live = LiveRadioState::new(control.guards.report.unwrap());
    let mut invalid = command(STATUS | REPLY, &[0, 0x80, 0x41, 0, 4]);
    invalid[2] = 1;
    invalid.push(0);
    peer.write(&invalid).await?;
    let error = control.query(STATUS, &[], Some(&live)).await.unwrap_err();
    assert!(error.is::<tokio::time::error::Elapsed>());
    assert!(!error.is::<Inhibit>());
    assert!(live.report.get().status.tx);
    assert_eq!(live.report.get().off_confirmed_at, None);
    Ok(())
}

#[tokio::test]
async fn change_during_audio_connect_rejects_the_session() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut control = ControlSession::new("TX", false, socket);
    control.guards.event(&[1, 0x80, 0x41, 0, 4])?;
    control.guards.verify_settings(&[0x40, 0, 0])?;
    let mut memory = [0; 15];
    memory[0] = 20;
    control.guards.verify_memory(&memory)?;
    // Channel A changed to slot 4 with the exact same low bits.
    let mut settings = [0; 11];
    settings[1] = 0x40;
    peer.write(&command(SETTINGS | REPLY, &settings)).await?;
    let result = control.after_audio_open().await;
    assert!(result.is_err_and(|e| e.is::<Inhibit>()));
    Ok(())
}

// Exercise both formats through the actual GAIA stream. In particular, a
// compact product of 1 or a zero next to HW=1 must not match a u16 ID.
#[tokio::test]
async fn only_get_dev_info_is_used_for_model_detection() -> Result<()> {
    use crate::model::{
        Model::{VrN7500, VrN7600},
        ModelDetection::*,
    };
    // Custom entries coexist with the built-in product IDs.
    let models: ModelMap = toml::from_str("0x1234='vr-n7600'\ncompact-0x42='vr-n7600'")?;
    for (info, expected) in [
        (vec![0, 0, 1, 0, 0x92], Unknown),
        (vec![0, 1, 1, 0, 0x92], Unknown),
        (vec![0, 0x42, 1, 0, 0x92], Identified(VrN7600)),
        (vec![0, 44, 0x12, 0x34, 1, 0, 147], Identified(VrN7600)),
        (vec![0, 44, 0, 0x42, 1, 0, 147], Unknown),
        (vec![0, 44, 0, 1, 1, 0, 0x92], Identified(VrN7500)),
        (
            vec![0, 1, 1, 7, 1, 0, 146, 0, 0x60, 32],
            Identified(VrN7600),
        ),
        (
            vec![0, 1, 1, 7, 1, 0, 147, 0, 0x60, 32],
            Identified(VrN7600),
        ),
        (vec![0, 7, 1, 0, 146], Unknown),
        (vec![0, 44, 0, 2, 1, 0, 0x92], Unsupported),
        (vec![0, 44, 0, 0, 1, 0, 147, 0, 0x60, 32], Unknown),
    ] {
        for probe in [false, true] {
            let (socket, peer) = Stream::pair();
            let mut radio = ControlSession::new("RX/TX", probe, socket);
            let mut remote = ControlSession::new("mock", false, peer);
            let exchange = async {
                assert_eq!(remote.next().await?, (INFO, vec![3]));
                remote.socket.write(&command(INFO | REPLY, &info)).await?;
                let basic = info == [0, 1, 1, 7, 1, 0, 146, 0, 0x60, 32];
                let events = if basic { STATUS_AND_VFO } else { WITH_SETTINGS };
                assert_eq!(remote.next().await?, (REGISTER, events.to_vec()));
                if basic {
                    // A rejection of the basic set must not loop or skip readbacks.
                    remote
                        .socket
                        .write(&command(REGISTER | REPLY, &[1]))
                        .await?;
                }
                for (code, body) in [
                    (STATUS, vec![0, 0x80, 0x01, 0, 0]),
                    (SETTINGS, vec![0, 0, 1, 0]),
                    (CHANNEL, vec![0; 15]),
                ] {
                    assert_eq!(remote.next().await?.0, code);
                    remote.socket.write(&command(code | REPLY, &body)).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let (detected, _) = tokio::try_join!(radio.initialize(&models), exchange)?;
            assert_eq!(detected, expected);
            assert_eq!(radio.guards.memory_id()?, 0);
        }
    }
    Ok(())
}

#[tokio::test]
async fn unknown_product_never_makes_settings_optional() -> Result<()> {
    let (socket, peer) = Stream::pair();
    let mut c = ControlSession::new("TX", false, socket);
    for (code, payload) in [
        (INFO, vec![0, 0, 1, 0, 147]),
        (STATUS, vec![0, 0x80, 0x41, 0, 0]),
        (SETTINGS, vec![1]),
    ] {
        peer.write(&command(code | REPLY, &payload)).await?;
    }
    let error = c.initialize(&ModelMap::default()).await.unwrap_err();
    assert!(format!("{error:#}").contains("command 10 rejected"));
    Ok(())
}
