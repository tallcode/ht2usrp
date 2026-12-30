use super::*;

const FREQUENCY: u32 = 145_200_000;

fn memory(frequency: u32) -> [u8; 15] {
    let mut data = [0; 15];
    data[2..6].copy_from_slice(&frequency.to_be_bytes());
    data[6..10].copy_from_slice(&FREQUENCY.to_be_bytes());
    data
}

fn fixture() -> Result<(ControlSession, LiveRadioState, ControlSession)> {
    let (socket, peer) = Stream::pair();
    let mut radio = ControlSession::new("RX/TX", false, socket);
    radio
        .guards
        .device_info(&[1, 1, 7, 1, 0, 146, 0, 0x60, 32])?;
    radio.guards.event(&[1, 0x80, 2, 0, 0])?;
    radio.guards.verify_settings(&[0, 1, 0])?;
    radio.guards.verify_memory(&memory(FREQUENCY)[1..])?;
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.tx_enabled = true;
    cfg.expected_tx_hz = FREQUENCY;
    radio.validate_tx(&cfg)?;
    let live = LiveRadioState::monitored(radio.guards.report.unwrap());
    Ok((radio, live, ControlSession::new("mock", false, peer)))
}

#[tokio::test]
async fn silent_same_slot_change_blocks_preflight_and_interrupts_active_tx() -> Result<()> {
    for before_key in [true, false] {
        let (mut radio, live, mut remote) = fixture()?;
        let burst = Instant::now();
        assert!(!live.tx_ready(Some(burst), burst)?);
        let respond = async {
            if !before_key {
                for (code, args, reply) in [
                    (SETTINGS, vec![], vec![0, 0, 1, 0]),
                    (CHANNEL, vec![0], memory(FREQUENCY).to_vec()),
                    (STATUS, vec![], vec![0, 0x80, 2, 0, 0]),
                ] {
                    assert_eq!(remote.next().await?, (code, args));
                    assert!(live.check_tx_write(Instant::now()).is_err());
                    remote.socket.write(&command(code | REPLY, &reply)).await?;
                }
            }
            assert_eq!(remote.next().await?, (SETTINGS, vec![]));
            assert_eq!(live.tx_ready(Some(burst), Instant::now())?, !before_key);
            remote
                .socket
                .write(&command(SETTINGS | REPLY, &[0, 0, 1, 0]))
                .await?;
            assert_eq!(remote.next().await?, (CHANNEL, vec![0]));
            remote
                .socket
                .write(&command(CHANNEL | REPLY, &memory(FREQUENCY + 1000)))
                .await
        };
        let (result, sent) = timeout(Duration::from_secs(3), async {
            tokio::join!(radio.monitor(&live), respond)
        })
        .await?;
        sent?;
        let error = result.unwrap_err();
        assert!(error.is::<Inhibit>() && format!("{error:#}").contains("memory changed"));
    }
    Ok(())
}

#[tokio::test]
async fn fresh_status_event_cannot_substitute_for_safe_readbacks() -> Result<()> {
    for relay in [true, false] {
        let (mut radio, live, remote) = fixture()?;
        let burst = Instant::now();
        assert!(!live.tx_ready(Some(burst), burst)?);
        for (code, body) in [
            (EVENT, vec![1, 0x80, 2, 0, 0]),
            (
                SETTINGS | REPLY,
                vec![0, 0, 1, if relay { 0x40 } else { 0 }],
            ),
            (CHANNEL | REPLY, memory(FREQUENCY).to_vec()),
            (STATUS | REPLY, vec![0, 0x80, 2]),
        ] {
            remote.socket.write(&command(code, &body)).await?;
        }
        let error = radio.poll_tx(&live, burst).await.unwrap_err();
        let reason = if relay {
            "Audio Relay"
        } else {
            "upper channel bits"
        };
        assert!(error.is::<Inhibit>() && format!("{error:#}").contains(reason));
        assert!(live.check_tx_write(Instant::now()).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn preflight_replaces_remaining_idle_polls_and_publishes_busy_events() -> Result<()> {
    let (mut radio, live, mut remote) = fixture()?;
    let respond = async {
        assert_eq!(remote.next().await?, (STATUS, vec![]));
        let burst = Instant::now();
        assert!(!live.tx_ready(Some(burst), burst)?);
        remote
            .socket
            .write(&command(STATUS | REPLY, &[0, 0x80, 2, 0, 0]))
            .await?;
        assert_eq!(remote.next().await?, (SETTINGS, vec![]));
        remote
            .socket
            .write(&command(EVENT, &[1, 0xb0, 2, 0, 0]))
            .await?;
        remote
            .socket
            .write(&command(EVENT, &[1, 0x80, 2, 0, 0]))
            .await?;
        remote
            .socket
            .write(&command(SETTINGS | REPLY, &[0, 0, 1, 0]))
            .await?;
        assert_eq!(remote.next().await?, (CHANNEL, vec![0]));
        assert_eq!(live.report.get().activity.rx_busy_count, 1);
        assert!(live.check_tx_write(Instant::now()).is_err());
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(1), async {
        tokio::select! {
            result = radio.monitor(&live) => result,
            result = respond => result,
        }
    })
    .await?
}

#[tokio::test]
async fn canceled_check_drains_the_pending_reply_before_polling_for_off() -> Result<()> {
    let (mut radio, live, mut remote) = fixture()?;
    let burst = Instant::now();
    assert!(!live.tx_ready(Some(burst), burst)?);
    let respond = async {
        assert_eq!(remote.next().await?, (SETTINGS, vec![]));
        live.tx_ready(None, Instant::now())?;
        live.refresh.notify_one();
        remote
            .socket
            .write(&command(SETTINGS | REPLY, &[0, 0, 1, 0]))
            .await?;
        assert_eq!(remote.next().await?, (STATUS, vec![]));
        assert!(live.check_tx_write(Instant::now()).is_err());
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(1), async {
        tokio::select! {
            result = radio.monitor(&live) => result,
            result = respond => result,
        }
    })
    .await?
}

#[tokio::test]
async fn delayed_reply_cannot_authorize_another_burst_or_extend_expired_checks() -> Result<()> {
    let (_, live, _) = fixture()?;
    let t = Instant::now();
    let ms = Duration::from_millis;
    assert!(!live.tx_ready(Some(t), t)?);
    let second = t + ms(60);
    assert!(!live.tx_ready(Some(second), second)?);
    live.verified(t, t, t + ms(80))?;
    assert!(live.check_tx_write(t + ms(90)).is_err());
    live.verified(second, t + ms(100), t + ms(200))?;
    live.check_tx_write(t + ms(1599))?;
    let deadline = t + ms(1600);
    let mut fresh = live.report.get();
    fresh.observed_at = deadline;
    live.report.set(fresh);
    assert!(live.check_tx_write(deadline).is_err());
    assert!(live.tx_ready(Some(second), deadline).is_err());
    assert!(live.verified(second, t + ms(700), deadline).is_err());
    Ok(())
}

// One shared audio socket, a real UDP loopback and a monitored (non-bypass)
// control state. Exercise both directions without rebuilding the bridge.
#[tokio::test]
async fn simplex_receive_transmit_confirm_and_receive_on_same_connection() -> Result<()> {
    use crate::{
        audio::{Encoder, END, SILENCE},
        bridge::{self, usrp, Cleanup, RadioEndpoint, Transmitter, TICK},
        config::Model,
    };
    use std::{
        cell::{Cell, RefCell},
        net::Ipv4Addr,
    };

    let (mut radio, live, remote) = fixture()?;
    let (audio, peer) = Stream::pair();
    let endpoint = RadioEndpoint {
        audio: &audio,
        live: &live,
    };
    let asl = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let mut cfg = StationConfig::parse(include_str!("../../../config/examples/simplex.toml"))?;
    cfg.rx.model = Some(Model::VrN7600);
    cfg.tx_enabled = true;
    cfg.expected_tx_hz = FREQUENCY;
    cfg.listen_port = 0;
    cfg.asl_port = asl.local_addr()?.port();
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let history = Cell::default();

    let receive = async |first| {
        let mut bytes = Encoder::new(18)?.encode(&SILENCE)?;
        bytes.extend(END);
        peer.write(&bytes).await?;
        let mut buf = [0; 512];
        let (n, addr) = asl.recv_from(&mut buf).await?;
        let voice = usrp::decode(&buf[..n]).unwrap();
        assert!(voice.voice.is_some());
        assert_eq!(voice.seq, first);
        let (n, from) = asl.recv_from(&mut buf).await?;
        assert_eq!(addr, from);
        assert_eq!(&buf[..n], usrp::encode(first + 1, None));
        anyhow::Ok(addr)
    };

    let exercise = async {
        let addr = receive(0).await?;
        for (seq, frame) in [(0, None), (1, Some(&SILENCE)), (2, None)] {
            asl.send_to(&usrp::encode(seq, frame), addr).await?;
        }
        live.start_tx.notified().await;
        let burst = live.burst.get().unwrap();
        let mut buf = [0; 4096];
        assert!(timeout(TICK, peer.read(&mut buf)).await.is_err());
        for (code, body) in [
            (SETTINGS, vec![0, 0, 1, 0]),
            (CHANNEL, memory(FREQUENCY).to_vec()),
            (STATUS, vec![0, 0x80, 2, 0, 0]),
        ] {
            remote.socket.write(&command(code | REPLY, &body)).await?;
        }
        radio.poll_tx(&live, burst).await?;
        live.refresh.notified().await;
        assert!(live.check_tx_write(Instant::now()).is_err());
        let mut bytes = Vec::new();
        while !bytes.ends_with(END) {
            let n = peer.read(&mut buf).await?;
            bytes.extend_from_slice(&buf[..n]);
        }
        assert_eq!(&bytes[..5], &[0x7e, 0, 0x9c, 0x71, 0x28]);
        radio
            .handle(EVENT, &[1, 0xc0, 2, 0, 0], Some(&live))
            .await?;
        tokio::time::sleep(11 * TICK).await;
        assert_ne!(tx.borrow().cleanup(live.report.get()), Cleanup::None);
        remote
            .socket
            .write(&command(STATUS | REPLY, &[0, 0x80, 2, 0, 0]))
            .await?;
        radio.query(STATUS, &[], Some(&live)).await?;
        assert_eq!(tx.borrow().cleanup(live.report.get()), Cleanup::None);
        assert_eq!(receive(2).await?, addr);
        Ok(())
    };
    tokio::select! {
        result = bridge::run(&cfg, endpoint, endpoint, &tx, |_| {}, &history) => result,
        result = timeout(Duration::from_secs(3), exercise) => result?,
    }
}
