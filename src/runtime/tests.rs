use super::*;
use crate::radio::{RadioStatus, StatusReport};
use crate::{
    audio::Encoder,
    bridge::{usrp, Action, TICK},
    radio::LiveRadioState,
};
use std::net::{Ipv4Addr, UdpSocket};

fn live() -> LiveRadioState {
    LiveRadioState::new(StatusReport {
        activity: Default::default(),
        status: RadioStatus::default(),
        off_confirmed_at: None,
        observed_at: Instant::now(),
    })
}
#[tokio::test]
async fn probe_never_opens_usrp_or_transmits() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    // An accidental USRP bind would fail here.
    let occupied = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    cfg.listen_port = occupied.local_addr()?.port();
    let (audio, peer) = Stream::pair();
    let live = live();
    let radio = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    peer.write(END).await?;
    serve(
        &cfg,
        SessionMode::Probe(0),
        radio,
        radio,
        &tx,
        &Connections::default(),
    )
    .await?;
    assert!(timeout(TICK, peer.read(&mut [0; 32])).await.is_err());
    assert!(!tx.borrow().active());
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn setup_checks_both_reports_and_never_keys() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    let occupied = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    cfg.listen_port = occupied.local_addr()?.port();
    let (audio, peer) = Stream::pair();
    let (output, tx_peer) = Stream::pair();
    let rx = live();
    let dest = live();
    let source = RadioEndpoint {
        audio: &audio,
        live: &rx,
    };
    let sink = RadioEndpoint {
        audio: &output,
        live: &dest,
    };
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let connections = Connections::default();
    serve(&cfg, SessionMode::Setup, source, sink, &tx, &connections).await?;
    for stale in [&dest, &rx] {
        stale.report.set(StatusReport {
            activity: Default::default(),
            off_confirmed_at: None,
            observed_at: Instant::now() - Duration::from_secs(4),
            status: RadioStatus::default(),
        });
        let err = serve(&cfg, SessionMode::Setup, source, sink, &tx, &connections)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("status update timed out"));
        stale.report.set(live().report.get());
    }
    assert!(timeout(TICK, peer.read(&mut [0; 32])).await.is_err());
    assert!(timeout(TICK, tx_peer.read(&mut [0; 32])).await.is_err());
    assert!(connections.online_since.get().is_none() && !tx.borrow().active());
    Ok(())
}
#[tokio::test]
async fn setup_rejects_invalid_audio_or_disconnect() -> Result<()> {
    let (socket, peer) = Stream::pair();
    peer.write(&[0x7e, 0, 0, 0x7e].repeat(50)).await?;
    let err = timeout(
        Duration::from_secs(1),
        observe_audio(&socket, "RX", SessionMode::Setup),
    )
    .await?
    .unwrap_err();
    assert!(err.to_string().contains("SBC"));
    drop(peer);
    assert!(observe_audio(&socket, "TX", SessionMode::Setup)
        .await
        .is_err());
    Ok(())
}
#[tokio::test]
async fn duplex_loopback_audio_and_unkey() -> Result<()> {
    use crate::audio::SILENCE;
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    let asl = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    cfg.asl_port = asl.local_addr()?.port();
    let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    cfg.listen_port = local.port();
    let (input, radio_rx) = Stream::pair();
    let (output, radio_tx) = Stream::pair();
    let rx_live = live();
    let tx_live = live();
    let source = RadioEndpoint {
        audio: &input,
        live: &rx_live,
    };
    let dest = RadioEndpoint {
        audio: &output,
        live: &tx_live,
    };
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let mut audio = Encoder::new(18)?.encode(&SILENCE)?;
    let connections = Connections::default();
    let history = Cell::default();
    let exercise = async {
        // TX echo, ACK, audio from the TX radio, and an unauthorized UDP source.
        radio_tx.write(&audio).await?;
        audio[1] = 9;
        radio_rx.write(&audio).await?;
        radio_rx.write(&[0x7e, 2, 0x7e]).await?;
        let foreign = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        foreign.send_to(&usrp::encode(0, None), local)?;
        foreign.send_to(&usrp::encode(1, Some(&SILENCE)), local)?;
        let mut udp = [0; 512];
        assert!(timeout(TICK * 5, asl.recv_from(&mut udp)).await.is_err());
        audio[1] = 3;
        radio_rx.write(&audio).await?;
        radio_rx.write(END).await?;
        for (seq, keyed) in [(0, true), (1, false)] {
            let (n, from) = asl.recv_from(&mut udp).await?;
            assert_eq!(from, local);
            let usrp::Packet {
                seq: number,
                voice: frame,
            } = usrp::decode(&udp[..n]).unwrap();
            assert_eq!((number, frame.is_some()), (seq, keyed));
        }
        let mut buf = [0; 1024];
        assert!(timeout(TICK, radio_tx.read(&mut buf)).await.is_err());
        asl.send_to(&usrp::encode(0, None), local).await?;
        asl.send_to(&usrp::encode(1, Some(&SILENCE)), local).await?;
        asl.send_to(&usrp::encode(2, None), local).await?;
        let mut parser = AocParser::default();
        let mut seen = vec![];
        while seen.len() < 3 {
            let n = radio_tx.read(&mut buf).await?;
            parser.feed(&buf[..n], |code, body| {
                seen.push((code, body.len()));
                Ok(())
            })?;
        }
        assert_eq!(seen, [(0, 220), (0, 220), (1, 8)]);
        assert!(!tx.borrow().active());
        Ok(())
    };
    tokio::select! {
        biased;
        r = serve(&cfg, SessionMode::Bridge(&history), source, dest, &tx, &connections) => r,
        r = discard_tx_input(dest.audio) => r,
        r = timeout(Duration::from_secs(3), exercise) => r?,
    }
}

#[test]
fn reconnect_backoff_is_bounded_and_resets_after_stability() {
    let mut policy = Backoff::default();
    for seconds in [1, 2, 4, 8, 16, 30, 30] {
        assert_eq!(policy.retry(Duration::from_secs(1)).as_secs(), seconds);
    }
    assert_eq!(policy.retry(Duration::from_secs(60)).as_secs(), 1);
}

#[tokio::test(start_paused = true)]
async fn connection_failures_and_recoveries_have_independent_totals() -> Result<()> {
    let cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    let attempts = Cell::new(0);
    let observed = RefCell::new(Vec::new());
    let mut stop = std::future::pending();
    let work = supervise(
        &cfg,
        &mut stop,
        async |cfg| {
            let n = attempts.get() + 1;
            attempts.set(n);
            if n == 1 {
                anyhow::bail!("system D-Bus unavailable");
            }
            Ok(cfg.clone())
        },
        async |_, _, connections| {
            if matches!(attempts.get(), 2 | 4 | 5) {
                anyhow::bail!("SDP L2CAP: Host is down");
            }
            connections.ready(Instant::now());
            observed.borrow_mut().push((
                connections.disconnects,
                connections.connection_failures,
                connections.consecutive_failures,
            ));
            if attempts.get() < 7 {
                anyhow::bail!("RX control: Bluetooth connection closed");
            }
            Ok(())
        },
    );
    timeout(Duration::from_secs(90), work).await??;
    assert_eq!(&*observed.borrow(), &[(0, 2, 2), (1, 4, 2), (2, 4, 0)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn boot_delays_radio_timeout_flapping_and_recovery() -> Result<()> {
    let cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    let attempts = Cell::new(0);
    let links = Cell::new(0);
    let start = tokio::time::Instant::now();
    let prepare = async |cfg: &StationConfig| {
        let n = attempts.get();
        attempts.set(n + 1);
        match n {
            0 => std::future::pending().await, // no D-Bus response
            1 => anyhow::bail!("adapter not enumerated"),
            2 => anyhow::bail!("keys not loaded"),
            _ => Ok(cfg.clone()),
        }
    };
    let mut stop = std::future::pending();
    let test = supervise(&cfg, &mut stop, prepare, async |station, _, connections| {
        let n = links.get();
        links.set(n + 1);
        match n {
            0 => anyhow::bail!("TX radio booting"),
            1 => {
                open_radio("RX", &station.rx, std::future::pending()).await?;
                unreachable!()
            }
            2 => panic!("simulated transport failure"),
            3 => {
                connections.ready(Instant::now());
                anyhow::bail!("early disconnect")
            }
            4 => {
                connections.ready(Instant::now() - Duration::from_secs(61));
                anyhow::bail!("power cycled after stable session")
            }
            _ => Ok(()),
        }
    });
    timeout(Duration::from_secs(200), test).await??;
    assert_eq!((attempts.get(), links.get()), (9, 6));
    // One stalled BlueZ call, one stalled radio and all retry waits.
    assert_eq!(
        start.elapsed(),
        BLUEZ_LIMIT + RADIO_LIMIT + Duration::from_secs(1 + 2 + 4 + 8 + 16 + 30 + 30 + 1)
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_interrupts_bluez_and_retry_waits() -> Result<()> {
    let cfg = StationConfig::parse(include_str!("../../config/examples/simplex.toml"))?;
    for hang in [true, false] {
        let start = tokio::time::Instant::now();
        let mut stop = Box::pin(sleep(Duration::from_millis(50)));
        let attempts = Cell::new(0);
        supervise(
            &cfg,
            &mut stop,
            async |_| {
                attempts.set(attempts.get() + 1);
                if hang {
                    std::future::pending::<()>().await;
                }
                anyhow::bail!("bluetooth unavailable")
            },
            async |_, _, _| unreachable!(),
        )
        .await?;
        assert_eq!(attempts.get(), 1);
        assert_eq!(start.elapsed(), Duration::from_millis(50));
    }
    Ok(())
}

#[tokio::test]
async fn panic_cleanup_and_reconnect_inhibit_old_burst() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    cfg.tx_enabled = true;
    let t = Instant::now();
    let report = live().report.get();
    let (output, peer) = Stream::pair();
    let mut tx = Transmitter::new(&cfg, t);
    tx.on_usrp_packet(0, None, t, report, false);
    tx.on_usrp_packet(1, Some([3; 320]), t, report, false);
    assert_eq!(tx.tick(t, report, false), Action::Voice(1));
    let tx = RefCell::new(tx);
    let error = run_with_tx_cleanup(
        RadioEndpoint {
            audio: &output,
            live: &live(),
        },
        &tx,
        async { panic!("simulated failure") },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("simulated failure"));
    let mut buf = [0; 64];
    let n = timeout(Duration::from_secs(1), peer.read(&mut buf)).await??;
    assert_eq!(&buf[..n], END);
    let mut new = Transmitter::with_history(&cfg, t, tx.borrow().history());
    for i in 2..50 {
        let now = t + TICK * i;
        new.on_usrp_packet(i, Some([3; 320]), now, report, false);
        assert_eq!(new.tick(now, report, false), Action::Idle);
    }
    let now = t + TICK * 50;
    new.on_usrp_packet(50, None, now, report, false);
    new.on_usrp_packet(51, Some([5; 320]), now, report, false);
    assert_eq!(new.tick(now, report, false), Action::Voice(1));
    assert_eq!(new.next_voice_frame(), crate::audio::SILENCE);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    RxSocket,
    TxSocket,
    RxStale,
    TxStale,
}

async fn disrupt(fault: Fault) -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    let asl = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    cfg.asl_port = asl.local_addr()?.port();
    let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    cfg.listen_port = local.port();
    let (input, rx_peer) = Stream::pair();
    let (output, tx_peer) = Stream::pair();
    let rx = live();
    let tx = live();
    let source = RadioEndpoint {
        audio: &input,
        live: &rx,
    };
    let dest = RadioEndpoint {
        audio: &output,
        live: &tx,
    };
    let state = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let connections = Connections::default();
    let history = Cell::default();
    let application = run_with_tx_cleanup(dest, &state, async {
        tokio::select! {
            r = discard_tx_input(&output) => r,
            r = serve(&cfg, SessionMode::Bridge(&history), source, dest, &state, &connections) => r,
        }
    });
    let radio = async {
        let mut buf = [0; 2048];
        let voice = Encoder::new(18)?.encode(&[1; 320])?;
        rx_peer.write(&voice.repeat(4)).await?;
        let (n, from) = asl.recv_from(&mut buf).await?;
        assert_eq!(from, local);
        assert_eq!(n, 352);
        asl.send_to(&usrp::encode(0, None), local).await?;
        asl.send_to(&usrp::encode(1, Some(&[1; 320])), local)
            .await?;
        let n = tx_peer.read(&mut buf).await?;
        assert!(n >= 2 && buf[1] == 0);
        let stale = StatusReport {
            activity: Default::default(),
            status: RadioStatus::default(),
            off_confirmed_at: None,
            observed_at: Instant::now() - Duration::from_secs(5),
        };
        let mut tx_peer = Some(tx_peer);
        match fault {
            Fault::RxSocket => drop(rx_peer),
            Fault::TxSocket => drop(tx_peer.take()),
            Fault::RxStale => rx.report.set(stale),
            Fault::TxStale => tx.report.set(stale),
        }
        if let Some(peer) = tx_peer {
            let mut bytes = Vec::new();
            while !bytes.ends_with(END) {
                let n = peer.read(&mut buf).await?;
                bytes.extend_from_slice(&buf[..n]);
            }
        }
        loop {
            let (n, _) = asl.recv_from(&mut buf).await?;
            if n == 32 {
                assert!(usrp::decode(&buf[..n]).unwrap().voice.is_none());
                break;
            }
        }
        anyhow::Ok(())
    };
    let (result, driver) = tokio::join!(application, radio);
    driver?;
    let msg = format!("{:#}", result.unwrap_err());
    match fault {
        Fault::RxStale => assert!(msg.contains("RX stale"), "{msg}"),
        Fault::TxStale => assert!(msg.contains("TX stale"), "{msg}"),
        Fault::RxSocket => assert!(msg.contains("RX audio"), "{msg}"),
        Fault::TxSocket => assert!(
            msg.contains("Bluetooth") || msg.contains("TX audio"),
            "{msg}"
        ),
    }
    Ok(())
}

#[tokio::test]
async fn duplex_disconnect_releases_cos_and_attempts_unkey() -> Result<()> {
    for fault in [
        Fault::RxSocket,
        Fault::TxSocket,
        Fault::RxStale,
        Fault::TxStale,
    ] {
        timeout(Duration::from_secs(2), disrupt(fault))
            .await
            .with_context(|| format!("{fault:?}"))??;
    }
    Ok(())
}

#[tokio::test]
async fn duplex_reconnect_rejects_old_voice_and_accepts_a_new_call() -> Result<()> {
    let mut cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    cfg.tx_enabled = true;
    let asl = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    cfg.asl_port = asl.local_addr()?.port();
    let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    cfg.listen_port = local.port();
    let history = Cell::default();
    let old = usrp::encode(49_999, Some(&[39; 320]));
    let watchdog = Duration::from_millis(cfg.watchdog_ms);

    // Reopen the same port with fresh radio sockets and a fresh TX each time.
    // Only the accepted ASL sequence history survives an RX disconnect.
    for session in 0..3 {
        let (input, rx_peer) = Stream::pair();
        let (output, tx_peer) = Stream::pair();
        let rx = live();
        let tx = live();
        let source = RadioEndpoint {
            audio: &input,
            live: &rx,
        };
        let dest = RadioEndpoint {
            audio: &output,
            live: &tx,
        };
        let state = RefCell::new(Transmitter::new(&cfg, Instant::now()));
        let connections = Connections::default();
        let app = run_with_tx_cleanup(
            dest,
            &state,
            serve(
                &cfg,
                SessionMode::Bridge(&history),
                source,
                dest,
                &state,
                &connections,
            ),
        );
        let peer = async {
            while connections.online_since.get().is_none() {
                tokio::task::yield_now().await;
            }
            if session == 1 {
                // A single old voice can arrive after the initial quiet period.
                sleep(watchdog + TICK * 2).await;
            } else {
                // Also replay the preceding unkey inside the startup guard.
                asl.send_to(&usrp::encode(49_998, None), local)?;
            }
            asl.send_to(&old, local)?;
            let mut buf = [0; 4096];
            if session > 0 {
                assert!(
                    timeout(TICK * 8, tx_peer.read(&mut buf)).await.is_err(),
                    "session {session} emitted audio for a replayed packet"
                );
            }
            if session == 1 {
                drop(rx_peer);
                return Ok(());
            }

            // Confirm both the original call and recovery at the next fresh
            // boundary. Compare the SBC payloads, including all lead
            // frames, so a delayed replay cannot stand in for the new voice.
            let pcm = if session == 0 { [39; 320] } else { [81; 320] };
            if session == 2 {
                asl.send_to(&usrp::encode(50_000, None), local)?;
                asl.send_to(&usrp::encode(50_001, Some(&pcm)), local)?;
            }
            let mut codec = Encoder::new(cfg.output().bitpool())?;
            let mut expected = Vec::new();
            for _ in 0..cfg.lead_ms / 20 {
                expected.extend(codec.encode(&crate::audio::SILENCE)?);
            }
            expected.extend(codec.encode(&pcm)?);
            let mut data = Vec::new();
            while data.len() < expected.len() {
                let n = tx_peer.read(&mut buf).await?;
                data.extend_from_slice(&buf[..n]);
            }
            assert!(
                data.starts_with(&expected),
                "wrong voice in session {session}"
            );
            drop(rx_peer);
            while !data.ends_with(END) {
                let n = tx_peer.read(&mut buf).await?;
                data.extend_from_slice(&buf[..n]);
            }
            anyhow::Ok(())
        };
        let (result, driver) = timeout(Duration::from_secs(3), async { tokio::join!(app, peer) })
            .await
            .with_context(|| format!("duplex reconnect session {session}"))?;
        driver?;
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("Bluetooth connection closed"), "{error}");
    }
    Ok(())
}

#[test]
fn operator_faults_back_off_without_delaying_normal_cold_boot() {
    let mut policy = Backoff::default();
    for delay in [1, 2, 4, 8, 16, 60, 60] {
        assert_eq!(
            policy.delay(Duration::ZERO, Some(Inhibit::Pairing)),
            Duration::from_secs(delay)
        );
    }
    assert_eq!(
        policy.delay(Duration::from_secs(70), None),
        Duration::from_secs(1)
    );
    assert_eq!(
        policy.delay(Duration::ZERO, Some(Inhibit::RadioSettings)),
        Duration::from_secs(30)
    );
    for _ in 0..8 {
        policy.delay(Duration::ZERO, None);
    }
    for _ in 0..5 {
        assert_eq!(
            policy.delay(Duration::ZERO, Some(Inhibit::Pairing)),
            Duration::from_secs(30)
        );
    }
    assert_eq!(
        policy.delay(Duration::ZERO, Some(Inhibit::Pairing)),
        Duration::from_secs(60)
    );
}

#[tokio::test(start_paused = true)]
async fn unavailable_for_five_minutes_then_online() -> Result<()> {
    let cfg = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
    let start = tokio::time::Instant::now();
    let mut stop = std::future::pending();
    let attempts = Cell::new(0);
    supervise(
        &cfg,
        &mut stop,
        async |cfg| Ok(cfg.clone()),
        async |_, _, connections| {
            attempts.set(attempts.get() + 1);
            if start.elapsed() < Duration::from_secs(300) {
                anyhow::bail!("radio still booting");
            }
            connections.ready(Instant::now());
            Ok(())
        },
    )
    .await?;
    assert!(attempts.get() > 10);
    assert_eq!(start.elapsed(), Duration::from_secs(301));
    Ok(())
}
