use super::*;
use crate::runtime::run_with_tx_cleanup;
use crate::{
    audio::SILENCE,
    config::Cos,
    radio::{RadioStatus, StatusReport},
};
use std::net::{Ipv4Addr, UdpSocket};

fn report(at: Instant) -> StatusReport {
    StatusReport {
        activity: Default::default(),
        status: RadioStatus::default(),
        off_confirmed_at: None,
        observed_at: at,
    }
}

fn started(cfg: &StationConfig, t: Instant) -> Transmitter {
    let mut tx = Transmitter::new(cfg, t);
    tx.on_usrp_packet(0, None, t, report(t), false);
    tx.on_usrp_packet(1, Some([1; 320]), t, report(t), false);
    tx
}

#[test]
fn udp_idle_replay_cannot_key_but_asl_restart_preserves_first_voice() -> Result<()> {
    let asl = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    asl.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    cfg.asl_port = asl.local_addr()?.port();
    cfg.listen_port = 0;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    cfg.watchdog_ms = 400;
    let mut usrp = Usrp::open(&cfg)?;
    // Learn the ephemeral bridge address from an ordinary USRP unkey.
    usrp.send(None)?;
    let (_, bridge) = asl.recv_from(&mut [0; 32])?;
    asl.connect(bridge)?;
    let mut downlink = usrp.downlink()?;
    let mut play = |tx: &mut Transmitter, at, seq, voice, expected| -> Result<()> {
        asl.send(&usrp::encode(seq, voice))?;
        let mut received = false;
        let deadline = Instant::now() + Duration::from_secs(1);
        while !received {
            downlink.receive(|packet| {
                assert_eq!(packet.seq, seq);
                tx.on_usrp_packet(packet.seq, packet.voice, at, report(at), false);
                received = true;
            })?;
            if !received {
                ensure!(
                    Instant::now() < deadline,
                    "USRP seq {seq} missing on loopback"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let action = tx.tick(at, report(at), false);
        if let Some(frame) = expected {
            assert_eq!(action, Action::Voice(1), "after USRP seq {seq}");
            assert_eq!(tx.next_voice_frame(), frame, "after USRP seq {seq}");
        } else {
            assert_eq!(action, Action::Idle, "after USRP seq {seq}");
        }
        Ok(())
    };
    let finish = |tx: &mut Transmitter, at| {
        assert_eq!(tx.tick(at, report(at), false), Action::End);
        tx.on_audio_end_sent(at);
        let mut off = report(at + TICK);
        off.off_confirmed_at = Some(at + TICK);
        assert_eq!(tx.tick(at + TICK, off, false), Action::Idle);
        assert_eq!(tx.cleanup(off), Cleanup::None);
        assert_eq!(tx.queued_frames(), 0);
    };

    let start = Instant::now();
    let mut tx = Transmitter::new(&cfg, start);
    play(&mut tx, start, 0, None, None)?;
    let gap = Duration::from_secs(1);
    let old = [0x55; 320];
    for (at, seq) in [(start + TICK, 1), (start + 2 * gap, 1001)] {
        play(&mut tx, at, seq, Some(&old), Some(old))?;
        play(&mut tx, at + TICK, seq + 1, None, Some(SILENCE))?;
        finish(&mut tx, at + 2 * TICK);
        // Replay both datagrams after a gap longer than the watchdog.
        play(&mut tx, at + gap, seq, Some(&old), None)?;
        play(&mut tx, at + gap + TICK, seq + 1, None, None)?;
        assert!(!tx.active());
        assert_eq!(tx.queued_frames(), 0);
    }

    // A restarted ASL sends a new 0,1,2 sequence, then unkeys. Check the
    // actual PCM order through the confirmation delay and the final flush.
    let at = start + 4 * gap;
    let [a, b, c] = [[1; 320], [2; 320], [3; 320]];
    play(&mut tx, at, 0, Some(&a), None)?;
    play(&mut tx, at + TICK, 1, Some(&b), Some(a))?;
    play(&mut tx, at + 2 * TICK, 2, Some(&c), Some(b))?;
    play(&mut tx, at + 3 * TICK, 3, None, Some(c))?;
    let flush = at + 4 * TICK;
    assert_eq!(tx.tick(flush, report(flush), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), SILENCE);
    finish(&mut tx, flush + TICK);
    Ok(())
}

#[test]
fn late_unkey_cannot_restore_expired_voice() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 500;
    cfg.watchdog_ms = 100;
    let t = Instant::now();
    let mut tx = started(&cfg, t);
    for i in 0..5 {
        assert_eq!(tx.tick(t + TICK * i, report(t), false), Action::Voice(1));
        assert_eq!(tx.next_voice_frame(), SILENCE);
    }
    let deadline = t + TICK * 5;
    // The runtime processes UDP before calling tick at the same instant.
    tx.on_usrp_packet(2, None, deadline, report(deadline), false);
    assert_eq!(tx.tick(deadline, report(deadline), false), Action::End);
    Ok(())
}

#[test]
fn new_burst_during_tail_must_respect_busy_channel() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    let t = Instant::now();
    let mut tx = started(&cfg, t);
    assert_eq!(tx.tick(t, report(t), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), [1; 320]);
    tx.on_usrp_packet(2, None, t + TICK, report(t), false);
    assert_eq!(tx.tick(t + TICK, report(t), false), Action::Voice(1));
    assert_eq!(tx.next_voice_frame(), SILENCE);
    let now = t + 2 * TICK;
    let mut busy = report(now);
    busy.status.sq = true;
    tx.on_usrp_packet(3, Some([2; 320]), now, busy, false);
    assert_eq!(
        tx.tick(now, busy, false),
        Action::End,
        "do not merge a second burst into the tail"
    );
    Ok(())
}

#[tokio::test]
async fn rx_disconnect_must_not_skip_pending_unkey_retry() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    let t = Instant::now();
    let mut tx = started(&cfg, t);
    assert_eq!(tx.tick(t, report(t), false), Action::Voice(1));
    tx.next_voice_frame();
    tx.on_usrp_packet(2, None, t + TICK, report(t), false);
    assert_eq!(tx.tick(t + TICK, report(t), false), Action::Voice(1));
    tx.next_voice_frame();
    let sent = t + 2 * TICK;
    assert_eq!(tx.tick(sent, report(t), false), Action::End);
    let (socket, peer) = Stream::pair();
    write_audio(&socket, END).await?;
    let mut buf = [0; 64];
    let n = peer.read(&mut buf).await?;
    assert_eq!(&buf[..n], END);
    tx.on_audio_end_sent(sent);
    let mut still_on = report(sent + Duration::from_millis(501));
    still_on.status.tx = true;
    assert_eq!(tx.tick(still_on.observed_at, still_on, false), Action::End);
    // RX fails after the retry was requested but before it was written.
    let state = RefCell::new(tx);
    let error = run_with_tx_cleanup(
        RadioEndpoint {
            audio: &socket,
            live: &LiveRadioState::new(still_on),
        },
        &state,
        async { anyhow::bail!("lost RX") },
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "lost RX");
    let n = timeout(Duration::from_millis(100), peer.read(&mut buf))
        .await
        .context("TX socket was still usable but no retry arrived")??;
    assert_eq!(&buf[..n], END);
    Ok(())
}

#[tokio::test]
async fn rejected_audio_does_not_pollute_the_next_burst() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    let asl = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    cfg.asl_port = asl.local_addr()?.port();
    cfg.listen_port = 0; // test-only ephemeral port
    let usrp = Usrp::open(&cfg)?;
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let bridge = Bridge {
        tx: &tx,
        busy: Cell::new(false),
        bitpool: 18,
        rx_packets: Cell::new(0),
        rx_errors: Cell::new(0),
        rx_calls: Cell::default(),
    };
    let (audio, peer) = Stream::pair();
    let live = LiveRadioState::new(report(Instant::now()));
    let source = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let run = bridge.receive(usrp, source, Receiver::new(Cos::Sq));
    let drive = async {
        let mut rejected = Encoder::new(18)?.encode(&[0x11; 320])?;
        rejected.extend(END);
        peer.write(&rejected).await?;
        tokio::time::sleep(3 * TICK).await;
        let mut buf = [0; 512];
        assert_eq!(
            asl.try_recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let silence = Encoder::new(18)?.encode(&SILENCE)?;
        let mut open = report(Instant::now());
        open.status.sq = true;
        live.report.set(open);
        peer.write(&silence).await?;
        let mut nonzero = 0;
        for _ in 0..3 {
            let n = timeout(Duration::from_secs(1), asl.recv(&mut buf)).await??;
            let Some(pcm) = usrp::decode(&buf[..n]).context("bad USRP frame")?.voice else {
                anyhow::bail!("COS dropped during valid silence");
            };
            nonzero += pcm.chunks_exact(2).filter(|pair| *pair != [0, 0]).count();
        }
        assert_eq!(nonzero, 0, "unaccepted audio crossed a COS boundary");
        Ok(())
    };
    tokio::select! {
        result = run => result,
        result = drive => result,
    }
}
