//! Real backpressure on a local socketpair, no hardware or UDP port needed.
use super::*;
use crate::radio::RadioStatus;
use futures_lite::future::poll_once;

const SIMPLEX: &str = include_str!("../../config/examples/simplex.toml");
const DUPLEX: &str = include_str!("../../config/examples/duplex.toml");

fn report() -> StatusReport {
    StatusReport {
        status: RadioStatus::default(),
        activity: Default::default(),
        off_confirmed_at: None,
        observed_at: Instant::now(),
    }
}

fn pending_voice(
    config: &str,
    report: StatusReport,
    watchdog_ms: u64,
) -> Result<RefCell<Transmitter>> {
    let mut cfg = StationConfig::parse(config)?;
    cfg.tx_enabled = true;
    cfg.lead_ms = 0;
    cfg.watchdog_ms = watchdog_ms;
    let t = report.observed_at;
    let mut tx = Transmitter::new(&cfg, t);
    tx.on_usrp_packet(0, None, t, report, false);
    tx.on_usrp_packet(1, Some([1; 320]), t, report, false);
    assert_eq!(tx.prepare(t, report, false), Action::Voice(1));
    tx.next_voice_frame();
    Ok(RefCell::new(tx))
}

fn bridge(tx: &RefCell<Transmitter>) -> Bridge<'_> {
    Bridge {
        tx,
        busy: Cell::new(false),
        bitpool: 18,
        rx_packets: Cell::new(0),
        rx_errors: Cell::new(0),
        rx_calls: Cell::default(),
    }
}

// Fill to WouldBlock, then keep the peer open without consuming any bytes.
async fn fill(audio: &Stream) -> Result<usize> {
    audio.wait_writable().await?;
    let mut sent = 0;
    while let Some(n) = audio.try_write(&[0; 8192])? {
        sent += n;
    }
    assert!(sent > 0);
    Ok(sent)
}

async fn drain(peer: &Stream, mut bytes: usize) -> Result<()> {
    let mut buf = [0; 8192];
    while bytes > 0 {
        let limit = bytes.min(buf.len());
        bytes -= peer.read(&mut buf[..limit]).await?;
    }
    Ok(())
}

#[tokio::test]
async fn busy_before_first_byte_prevents_keying_even_after_writable() -> Result<()> {
    let (audio, peer) = Stream::pair();
    let queued = fill(&audio).await?;
    let live = LiveRadioState::new(report());
    let endpoint = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let state = pending_voice(SIMPLEX, live.report.get(), 400)?;
    let bridge = bridge(&state);
    let write = bridge.write_voice(endpoint, endpoint, &[1; 240]);
    tokio::pin!(write);
    assert!(poll_once(&mut write).await.is_none());
    assert!(!state.borrow().muted(Instant::now()));
    assert_eq!(state.borrow().cleanup(live.report.get()), Cleanup::None);
    let mut busy = report();
    busy.status.sq = true;
    busy.status.rx = true;
    live.report.set(busy);
    drain(&peer, queued).await?;
    assert_eq!(write.await?, Some(Action::Idle));
    assert_eq!(state.borrow().cleanup(busy), Cleanup::None);
    assert!(timeout(TICK, peer.read(&mut [0; 1])).await.is_err());
    Ok(())
}

#[tokio::test]
async fn audio_cos_pulse_during_first_write_inhibits_only_simplex() -> Result<()> {
    for (config, should_cancel) in [(SIMPLEX, true), (DUPLEX, false)] {
        let (audio, peer) = Stream::pair();
        let queued = fill(&audio).await?;
        let live = LiveRadioState::new(report());
        let endpoint = RadioEndpoint {
            audio: &audio,
            live: &live,
        };
        let state = pending_voice(config, live.report.get(), 400)?;
        let bridge = bridge(&state);
        let write = bridge.write_voice(endpoint, endpoint, &[1; 240]);
        tokio::pin!(write);
        assert!(poll_once(&mut write).await.is_none());
        bridge.update_rx_busy(true);
        bridge.update_rx_busy(false);
        drain(&peer, queued).await?;
        if should_cancel {
            assert_eq!(write.await?, Some(Action::Idle));
            assert!(timeout(TICK, peer.read(&mut [0; 1])).await.is_err());
        } else {
            assert_eq!(write.await?, None);
            timeout(Duration::from_secs(1), drain(&peer, 240)).await??;
        }
    }
    Ok(())
}

#[tokio::test]
async fn stalled_duplex_write_wakes_on_stale_rx_and_owes_end() -> Result<()> {
    let (audio, peer) = Stream::pair();
    let queued = fill(&audio).await?;
    let live = LiveRadioState::new(report());
    let output = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let state = pending_voice(DUPLEX, live.report.get(), 400)?;
    state.borrow_mut().on_voice_written();
    let bridge = bridge(&state);
    let mut rx = report();
    rx.observed_at -= STATUS_MAX_AGE - Duration::from_millis(60);
    let source = RadioEndpoint {
        audio: &peer,
        live: &LiveRadioState::new(rx),
    };
    let write = bridge.write_voice(source, output, &[1; 240]);
    // The status deadline must wake the writer before the 250 ms I/O cap.
    let error = timeout(Duration::from_millis(200), write)
        .await?
        .unwrap_err();
    assert_eq!(error.to_string(), "RX stale HT status");
    assert_eq!(
        state.borrow().cleanup(live.report.get()),
        Cleanup::SendEnd { attempt: 1 }
    );
    drain(&peer, queued).await?;
    assert!(timeout(TICK, peer.read(&mut [0; 1])).await.is_err());
    Ok(())
}

#[tokio::test]
async fn stalled_write_obeys_shorter_watchdog_before_and_after_keying() -> Result<()> {
    for first_written in [false, true] {
        let (audio, peer) = Stream::pair();
        let queued = fill(&audio).await?;
        let live = LiveRadioState::new(report());
        let endpoint = RadioEndpoint {
            audio: &audio,
            live: &live,
        };
        let state = pending_voice(SIMPLEX, live.report.get(), 100)?;
        if first_written {
            state.borrow_mut().on_voice_written();
        }
        let bridge = bridge(&state);
        let write = bridge.write_voice(endpoint, endpoint, &[1; 240]);
        tokio::pin!(write);
        assert!(poll_once(&mut write).await.is_none());
        // First case: writability races a deadline that has already passed.
        // Second case: no socket activity at all, the deadline must wake us.
        if !first_written {
            tokio::time::sleep(Duration::from_millis(120)).await;
            drain(&peer, queued).await?;
        }
        let result = timeout(Duration::from_millis(200), write).await??;
        if first_written {
            assert_eq!(result, Some(Action::End));
            drain(&peer, queued).await?;
        } else {
            assert_eq!(result, Some(Action::Idle));
        }
        assert!(timeout(TICK, peer.read(&mut [0; 1])).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn cancelled_short_write_still_delivers_framed_audio_end() -> Result<()> {
    use crate::{audio::AocParser, runtime::run_with_tx_cleanup};
    let (audio, peer) = Stream::pair();
    // Size the write from the real socket capacity, which differs by OS.
    let capacity = fill(&audio).await?;
    drain(&peer, capacity).await?;
    let frame = Encoder::new(18)?.encode(&[1; 320])?;
    let packet = frame.repeat(4 * capacity.div_ceil(frame.len()));
    audio.wait_writable().await?;
    let live = LiveRadioState::new(report());
    let endpoint = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let state = pending_voice(SIMPLEX, live.report.get(), 400)?;
    let bridge = bridge(&state);
    let work = run_with_tx_cleanup(endpoint, &state, async {
        let write = bridge.write_voice(endpoint, endpoint, &packet);
        tokio::pin!(write);
        assert!(poll_once(&mut write).await.is_none());
        assert!(state.borrow().muted(Instant::now()));
        anyhow::bail!("simulated RX disconnect during a short write")
    });
    let reader = async {
        let mut parser = AocParser::default();
        let mut buf = [0; 8192];
        let mut ended = false;
        let mut bytes = 0;
        while !ended {
            let n = peer.read(&mut buf).await?;
            bytes += n;
            parser.feed(&buf[..n], |code, body| {
                if code == 1 {
                    assert_eq!(body, &END[2..END.len() - 1]);
                    ended = true;
                }
                Ok(())
            })?;
        }
        assert!(bytes > END.len() && bytes < packet.len());
        anyhow::Ok(())
    };
    let (result, received) = tokio::join!(work, timeout(Duration::from_secs(2), reader));
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("simulated RX disconnect"));
    received??;
    Ok(())
}
