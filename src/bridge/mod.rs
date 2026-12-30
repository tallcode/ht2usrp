//! Concurrent RX and TX playout. The supervisor owns both radio connections.
mod rx;
mod stats;
mod tx;
pub(crate) mod usrp;
use crate::{
    audio::{Encoder, END},
    bluetooth::Stream,
    config::StationConfig,
    radio::{LiveRadioState, StatusReport},
};
use anyhow::{ensure, Context, Result};
use rx::Receiver;
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};
use tokio::time::{interval, timeout, timeout_at, MissedTickBehavior};
use tx::STATUS_MAX_AGE;
pub(crate) use tx::{Action, SequenceHistory};
pub use tx::{Cleanup, Transmitter};
use usrp::{Downlink, Usrp};

pub(crate) const TICK: Duration = Duration::from_millis(20);
const WRITE_LIMIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
pub struct RadioEndpoint<'a> {
    pub audio: &'a Stream,
    pub live: &'a LiveRadioState,
}

impl RadioEndpoint<'_> {
    fn fresh_report(self, now: Instant, role: &str) -> Result<StatusReport> {
        let report = self.live.report.get();
        ensure!(
            now < report.observed_at + STATUS_MAX_AGE,
            "{role} stale HT status"
        );
        Ok(report)
    }
}

pub async fn write_audio(audio: &Stream, bytes: &[u8]) -> Result<()> {
    timeout(WRITE_LIMIT, audio.write(bytes))
        .await
        .context("audio write timeout")?
}

struct Bridge<'a> {
    tx: &'a RefCell<Transmitter>,
    busy: Cell<bool>,
    bitpool: u8,
    rx_packets: Cell<u64>,
    rx_errors: Cell<u64>,
    rx_calls: Cell<stats::Calls>,
}
impl Bridge<'_> {
    fn update_rx_busy(&self, busy: bool) {
        // A short audio burst may start and finish during prebuffering or
        // a blocked write, without an intervening HT notification.
        let was_busy = self.busy.replace(busy);
        if busy && !was_busy {
            self.tx.borrow_mut().on_local_rx_busy(Instant::now());
        }
    }

    async fn receive(
        &self,
        mut usrp: Usrp,
        source: RadioEndpoint<'_>,
        mut rx: Receiver,
    ) -> Result<()> {
        let mut clock = interval(TICK);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut bad_packets = 0u32;
        let mut buf = [0; 4096];
        loop {
            tokio::select! {
                biased;
                _ = clock.tick() => {
                    let now = Instant::now();
                    let status = source.live.report.get().status;
                    let frame = rx.tick(now, status, self.tx.borrow().muted(now));
                    if usrp.keyed != rx.keyed {
                        let mut calls = self.rx_calls.get();
                        if rx.keyed {
                            calls.start(now);
                            tracing::info!(burst_id = calls.count, "RX COS on");
                        } else {
                            let elapsed = calls.finish(now).unwrap_or_default();
                            tracing::info!(burst_id = calls.count, duration_ms = elapsed.as_millis(), "RX COS off");
                        }
                        self.rx_calls.set(calls);
                    }
                    if frame.is_some() || usrp.keyed {
                        usrp.send(frame.as_ref())?;
                    }
                }
                read = source.audio.read(&mut buf) => {
                    let n = read?;
                    let status = source.live.report.get().status;
                    let now = Instant::now();
                    let muted = self.tx.borrow().muted(now);
                    rx.feed(&buf[..n], now, status, muted, |result| {
                        match result {
                            Ok(true) => {
                                bad_packets = 0;
                                self.rx_packets.set(self.rx_packets.get() + 1);
                            }
                            Ok(false) => {}
                            Err(e) => {
                                bad_packets += 1;
                                self.rx_errors.set(self.rx_errors.get() + 1);
                                if bad_packets.is_power_of_two() {
                                    tracing::warn!(bad_packets, "RX malformed audio: {e}");
                                }
                                ensure!(bad_packets < 50, "too many consecutive invalid RX packets");
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            self.update_rx_busy(rx.busy());
        }
    }

    /// Return the overriding stop action if voice becomes unsafe before the
    /// whole packet is committed. An interrupted packet is never resumed.
    async fn write_voice(
        &self,
        source: RadioEndpoint<'_>,
        output: RadioEndpoint<'_>,
        mut bytes: &[u8],
    ) -> Result<Option<Action>> {
        let write_limit = Instant::now() + WRITE_LIMIT;
        // Encoded 0x7e payload bytes are escaped. The second delimiter
        // closes the first AOC packet even in a multi-packet prebuffer.
        let mut until_first_packet = bytes
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, b)| **b == 0x7e)
            .map_or(bytes.len(), |(pos, _)| pos + 1);
        while !bytes.is_empty() {
            let now = Instant::now();
            let rx_limit = source.fresh_report(now, "RX")?.observed_at + STATUS_MAX_AGE;
            let report = output.fresh_report(now, "TX")?;
            let tx_limit = match self
                .tx
                .borrow_mut()
                .pending_write(now, report, self.busy.get())
            {
                Ok(deadline) => deadline,
                Err(stop) => return Ok(Some(stop)),
            };
            ensure!(now < write_limit, "audio write timeout");
            let readback_limit = output.live.check_tx_write(now)?;

            // No await between the safety decision, the syscall, and marking
            // even a partial first write for cleanup if the session is lost.
            if let Some(n) = output.audio.try_write(bytes)? {
                until_first_packet = until_first_packet.saturating_sub(n);
                self.tx
                    .borrow_mut()
                    .on_voice_write(now, until_first_packet == 0);
                bytes = &bytes[n..];
                continue;
            }
            let deadline = write_limit.min(tx_limit).min(rx_limit).min(readback_limit);
            // Readiness can win a timeout race. Always recheck the time and
            // both live reports before trying again, including short writes.
            if let Ok(result) = timeout_at(deadline.into(), output.audio.wait_writable()).await {
                result?;
            }
        }
        Ok(None)
    }

    async fn transmit(
        &self,
        mut downlink: Downlink,
        source: RadioEndpoint<'_>,
        output: RadioEndpoint<'_>,
        history: &Cell<SequenceHistory>,
    ) -> Result<()> {
        let mut clock = interval(TICK);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut encoder = None;
        let start = Instant::now();
        let mut summary = stats::Summary::new(start);
        let mut active = false;
        let mut last_rx = (0, 0, 0);
        let mut tx_frames = 0u64;

        loop {
            clock.tick().await;
            let now = Instant::now();
            // In duplex the RX control session is just as important as TX.
            // A blocked query on either half must not leave the other keyed.
            source.fresh_report(now, "RX")?;
            let report = output.fresh_report(now, "TX")?;
            let rx_calls = self.rx_calls.get();
            let rx = (rx_calls.count, self.rx_packets.get(), self.rx_errors.get());
            if summary.due(now, active || self.busy.get() || rx != last_rx) {
                let tx = self.tx.borrow();
                tx.log_usrp_stats();
                let decoded = self.rx_packets.get();
                let invalid = self.rx_errors.get();
                let error_percent = 100.0 * invalid as f64 / (decoded + invalid).max(1) as f64;
                tracing::info!(
                    uptime_s = now.duration_since(start).as_secs(),
                    rx_calls = rx_calls.count, rx_duration_ms = rx_calls.total(now).as_millis(),
                    rx_packets = decoded, rx_decode_errors = invalid, rx_error_percent = %format_args!("{error_percent:.2}"),
                    tx_frames,
                    tx_calls = tx.stats.calls.count,
                    tx_duration_ms = tx.stats.calls.total(now).as_millis(),
                    tx_confirmed = tx.stats.confirmed,
                    tx_release_retries = tx.stats.retries,
                    rejected_udp = downlink.rejected,
                    tx_queue = tx.queued_frames(),
                    tx_safety_stops = tx.safety_stops,
                    rx_status_ms = now
                        .duration_since(source.live.report.get().observed_at)
                        .as_millis(),
                    tx_status_ms = now.duration_since(report.observed_at).as_millis(),
                    "Bridge online"
                );
                active = false;
                last_rx = rx;
            }
            let mut action = {
                let mut tx = self.tx.borrow_mut();
                active |= tx.on_usrp_batch(&mut downlink, now, report, self.busy.get())?;
                let action = tx.prepare(now, report, self.busy.get());
                // A cancelled or partially written audio packet must not
                // become eligible again when the next UDP socket opens.
                history.set(tx.history());
                active |= action != Action::Idle;
                tx.gate_voice(action, output.live, now)?
            };
            if let Action::Voice(count) = action {
                if encoder.is_none() {
                    encoder = Some(Encoder::new(self.bitpool)?);
                }
                let codec = encoder.as_mut().context("TX encoder unavailable")?;
                let mut packet = Vec::with_capacity(460 * count);
                for _ in 0..count {
                    packet.extend(codec.encode(&self.tx.borrow_mut().next_voice_frame())?);
                }
                if let Some(stop) = self
                    .write_voice(source, output, &packet)
                    .await
                    .context("TX audio write")?
                {
                    action = stop;
                }
            }
            match action {
                Action::Idle => encoder = None,
                Action::Voice(count) => tx_frames += count as u64,
                Action::End => {
                    write_audio(output.audio, END)
                        .await
                        .context("TX AudioEnd")?;
                    self.tx.borrow_mut().on_audio_end_sent(Instant::now());
                    output.live.tx_ready(None, Instant::now())?;
                    encoder = None;
                    output.live.refresh.notify_one();
                }
            }
        }
    }
}

pub async fn run(
    cfg: &StationConfig,
    source: RadioEndpoint<'_>,
    output: RadioEndpoint<'_>,
    tx: &RefCell<Transmitter>,
    online: impl FnOnce(Instant),
    history: &Cell<SequenceHistory>,
) -> Result<()> {
    let bridge = Bridge {
        tx,
        busy: Cell::new(false),
        bitpool: cfg.output().bitpool(),
        rx_packets: Cell::new(0),
        rx_errors: Cell::new(0),
        rx_calls: Cell::default(),
    };
    let usrp = Usrp::open(cfg)?;
    let downlink = usrp.downlink()?;
    // The idle interval begins when USRP opens, including after a slow duplex setup.
    let start = Instant::now();
    *tx.borrow_mut() = Transmitter::with_history(cfg, start, history.get());
    online(start);
    crate::service::status(&format!(
        "Bridge ready {:?} RX={} TX={} TX enabled={}",
        cfg.mode,
        cfg.rx.address,
        cfg.output().address,
        cfg.tx_enabled
    ));
    tracing::info!(
        "Bridge ready mode={:?} rx={} tx={} tx_enabled={} bitpool={} prebuffer_ms={} expected_tx_hz={} watchdog_ms={} max_tx_seconds={}",
        cfg.mode,
        cfg.rx.address,
        cfg.output().address,
        cfg.tx_enabled,
        cfg.output().bitpool(),
        cfg.output().prebuffer_ms(),
        cfg.expected_tx_hz,
        cfg.watchdog_ms,
        cfg.max_tx_seconds
    );

    tokio::select! {
        result = bridge.receive(usrp, source, Receiver::new(cfg.cos)) => result.context("RX audio / USRP uplink"),
        result = bridge.transmit(downlink, source, output, history) => result.context("USRP downlink / TX audio"),
    }
}

#[cfg(test)]
mod regression;
#[cfg(test)]
mod write_tests;
