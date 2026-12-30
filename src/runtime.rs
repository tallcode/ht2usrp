//! Supervise both radio connections as one cancellable station session.
use crate::{
    audio::{AocParser, Decoder, END},
    bluetooth::Stream,
    bridge::{self, Cleanup, RadioEndpoint, SequenceHistory, Transmitter},
    config::{RadioConfig, StationConfig},
    failure::Inhibit,
    radio::{DetectedModels, RadioSession},
};
use anyhow::{ensure, Context, Result};
use futures_lite::future::FutureExt;
use std::{
    cell::{Cell, RefCell},
    future::Future,
    panic::AssertUnwindSafe,
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{signal, SignalKind},
    time::{sleep, timeout},
};
use tracing::Instrument;

async fn discard_tx_input(audio: &Stream) -> Result<()> {
    let mut buf = [0; 4096];
    loop {
        audio.read(&mut buf).await?;
    }
}

async fn monitor_tx_input(audio: &Stream, mode: SessionMode<'_>) -> Result<()> {
    match mode {
        SessionMode::Bridge(_) => discard_tx_input(audio).await,
        SessionMode::Probe(_) | SessionMode::Setup => observe_audio(audio, "TX", mode).await,
    }
}

async fn observe_audio(audio: &Stream, role: &str, purpose: SessionMode<'_>) -> Result<()> {
    let mut buf = [0; 4096];
    let mut parser = AocParser::default();
    let mut count = 0u64;
    let mut errors = 0u64;
    let mut consecutive = 0;
    let mut decoder = Decoder::new();
    loop {
        let n = audio.read(&mut buf).await?;
        parser.feed(&buf[..n], |code, body| {
            match code {
                0 | 3 => {
                    if count == 0 {
                        tracing::info!(
                            "{role} audio start, SBC header={:02x?}",
                            &body[..body.len().min(4)]
                        );
                    }
                    count += 1;
                    if let Err(e) = decoder.decode(body) {
                        errors += 1;
                        consecutive += 1;
                        ensure!(
                            !matches!(purpose, SessionMode::Setup) || consecutive < 50,
                            "{role} failed to decode 50 consecutive SBC packets ({e})"
                        );
                        if errors.is_power_of_two() {
                            tracing::warn!("{role} probe SBC errors={errors}: {e}");
                        }
                        decoder = Decoder::new();
                    } else {
                        consecutive = 0;
                    }
                }
                1 => {
                    tracing::info!("{role} AudioEnd, RX packets={count}");
                    count = 0;
                    decoder = Decoder::new();
                }
                _ => {}
            }
            Ok(())
        })?;
    }
}

#[derive(Clone, Copy)]
enum SessionMode<'a> {
    Bridge(&'a Cell<SequenceHistory>),
    Probe(u64),
    Setup,
}

/// Count completed bridges separately from attempts that never reached USRP.
/// A failed reconnect does not count as a recovery until both radios and the
/// USRP sockets are ready. These totals live for one process invocation.
#[derive(Default)]
struct Connections {
    online_since: Cell<Option<Instant>>,
    disconnects: u64,
    connection_failures: u64,
    consecutive_failures: u64,
}

impl Connections {
    fn ready(&self, started: Instant) {
        self.online_since.set(Some(started));
        tracing::info!(
            reconnects = self.disconnects,
            connection_failures = self.connection_failures,
            retries = self.consecutive_failures,
            "Station connected"
        );
    }

    fn failed(&mut self) -> &'static str {
        if self.online_since.take().is_some() {
            self.disconnects = self.disconnects.saturating_add(1);
            self.consecutive_failures = 0;
            "Disconnected"
        } else {
            self.connection_failures = self.connection_failures.saturating_add(1);
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            "Connection failed"
        }
    }
}

async fn serve(
    cfg: &StationConfig,
    purpose: SessionMode<'_>,
    source: RadioEndpoint<'_>,
    output: RadioEndpoint<'_>,
    tx: &RefCell<Transmitter>,
    connections: &Connections,
) -> Result<()> {
    let SessionMode::Bridge(history) = purpose else {
        let seconds = if let SessionMode::Probe(n) = purpose {
            n
        } else {
            5
        };
        tracing::info!("Probe: observing for {seconds}s, USRP and transmission disabled");
        return tokio::select! {
            biased;
            result = observe_audio(source.audio, "RX", purpose) => result,
            _ = sleep(Duration::from_secs(seconds)) => {
                if matches!(purpose, SessionMode::Setup) {
                    for (role, endpoint) in [("RX", source), ("TX", output)] {
                        ensure!(
                            endpoint.live.report.get().observed_at.elapsed() < Duration::from_secs(3),
                            "{role} status update timed out"
                        );
                    }
                }
                Ok(())
            },
        };
    };
    bridge::run(
        cfg,
        source,
        output,
        tx,
        |start| connections.ready(start),
        history,
    )
    .await
}

// The scope inside catch_unwind owns all parsers, codecs and queues. Never
// resume a failed future. Drop it, release COS and attempt a bounded unkey.
async fn guarded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .map_err(|payload| {
            let why = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown");
            anyhow::anyhow!("session panic: {why}")
        })?
}

pub(crate) async fn run_with_tx_cleanup(
    output: RadioEndpoint<'_>,
    tx: &RefCell<Transmitter>,
    work: impl Future<Output = Result<()>>,
) -> Result<()> {
    let result = guarded(work).await;
    let report = output.live.report.get();
    let cleanup = tx.borrow().cleanup(report);
    match cleanup {
        Cleanup::None => {}
        Cleanup::SendEnd { attempt } => match bridge::write_audio(output.audio, END).await {
            Ok(()) => tracing::warn!(
                role = "TX",
                attempt,
                last_tx = report.status.tx,
                "TX cleanup AudioEnd sent, unkey not confirmed"
            ),
            Err(e) => tracing::error!(
                role = "TX",
                attempt,
                last_tx = report.status.tx,
                "TX cleanup failed, check radio immediately: {e:#}"
            ),
        },
        Cleanup::Unconfirmed => tracing::error!(
            role = "TX",
            last_tx = report.status.tx,
            "TX off unconfirmed after all retries, check radio immediately"
        ),
    }
    result
}

const RADIO_LIMIT: Duration = Duration::from_secs(60);
const BLUEZ_LIMIT: Duration = Duration::from_secs(8);

async fn open_radio(
    role: &'static str,
    cfg: &RadioConfig,
    open: impl Future<Output = Result<RadioSession>>,
) -> Result<RadioSession> {
    // Cap the entire handshake including service discovery, GAIA and AOC retries.
    // Once online, only per-operation deadlines apply.
    timeout(RADIO_LIMIT, open).await.with_context(|| {
        format!(
            "{role} {} startup timeout after {}s",
            cfg.address,
            RADIO_LIMIT.as_secs()
        )
    })?
}

/// Keep the output radio monitored while the second radio connects. On exit,
/// drop all per-session queues and attempt to unkey before closing the output.
async fn session(
    mut cfg: StationConfig,
    purpose: SessionMode<'_>,
    stop: &mut (impl Future<Output = ()> + Unpin),
    connections: &Connections,
) -> Result<DetectedModels> {
    let mut detected = DetectedModels::default();
    // Setup uses normal startup checks, but never opens USRP or keys a radio.
    let relaxed = matches!(purpose, SessionMode::Probe(_));
    let (role, params) = cfg.tx.as_ref().map_or(("RX/TX", &cfg.rx), |p| ("TX", p));
    let mut output_radio = tokio::select! {
        biased;
        _ = &mut *stop => return Ok(detected),
        dev = open_radio(role, params, RadioSession::open(role, params, &cfg.model_map, relaxed)) => dev?,
    };
    if !relaxed {
        output_radio.control.validate_tx(&cfg)?;
    }
    if let Some(output) = &mut cfg.tx {
        detected.tx = output_radio.detected;
        output.apply_profile(detected.tx);
    } else {
        detected.rx = output_radio.detected;
        cfg.rx.apply_profile(detected.rx);
    }
    let output = RadioEndpoint {
        audio: &output_radio.audio,
        live: &output_radio.live,
    };
    let tx = RefCell::new(Transmitter::new(&cfg, Instant::now()));
    let bridge = async {
        if cfg.tx.is_none() {
            return serve(&cfg, purpose, output, output, &tx, connections).await;
        }
        let mut rx = open_radio(
            "RX",
            &cfg.rx,
            RadioSession::open("RX", &cfg.rx, &cfg.model_map, relaxed),
        )
        .await?;
        detected.rx = rx.detected;
        let source = RadioEndpoint {
            audio: &rx.audio,
            live: &rx.live,
        };
        tokio::select! {
            biased;
            r = rx.control.monitor(&rx.live) => r.context("RX control"),
            r = serve(&cfg, purpose, source, output, &tx, connections) => r,
        }
    };
    // A control or audio failure tears down both halves. TX stays open
    // through cleanup even if RX failed during an in-flight audio write.
    run_with_tx_cleanup(output, &tx, async {
        tokio::select! {
            biased;
            _ = &mut *stop => Ok(()),
            r = output_radio.control.monitor(&output_radio.live) => r.with_context(|| format!("{role} control")),
            r = monitor_tx_input(output.audio, purpose), if cfg.tx.is_some() => r.context("TX audio"),
            r = bridge => r,
        }
    }).await?;
    Ok(detected)
}

/// Apply normal startup checks for the wizard, without opening USRP or sending audio.
pub async fn test_links(cfg: &StationConfig) -> Result<DetectedModels> {
    ensure!(!cfg.tx_enabled, "setup requires TX disabled");
    // Cancellation must not look like a successful observation.
    let mut stop = std::future::pending();
    let resolved = timeout(BLUEZ_LIMIT, crate::bluez::ready(cfg))
        .await
        .context("BlueZ startup timeout")??;
    guarded(session(
        resolved,
        SessionMode::Setup,
        &mut stop,
        &Connections::default(),
    ))
    .await
}

#[derive(Default)]
struct Backoff {
    failures: u32,
    missing_pairings: u32,
}
impl Backoff {
    fn delay(&mut self, uptime: Duration, reason: Option<Inhibit>) -> Duration {
        let base = self.retry(uptime);
        // A long D-Bus or adapter outage does not mean BlueZ has had time
        // to load link keys. Apply the pairing grace to that fault alone.
        if reason == Some(Inhibit::Pairing) {
            self.missing_pairings = self.missing_pairings.saturating_add(1);
        } else {
            self.missing_pairings = 0;
        }
        match reason {
            Some(Inhibit::Pairing) if self.missing_pairings > 5 => Duration::from_secs(60),
            Some(Inhibit::RadioSettings) => Duration::from_secs(30),
            _ => base,
        }
    }

    fn retry(&mut self, uptime: Duration) -> Duration {
        if uptime >= Duration::from_secs(60) {
            self.failures = 0;
            self.missing_pairings = 0;
        }
        let delay = Duration::from_secs((1u64 << self.failures.min(5)).min(30));
        self.failures = self.failures.saturating_add(1);
        delay
    }
}

/// Run a single diagnostic probe or supervise the bridge until SIGINT or SIGTERM.
pub async fn run(cfg: &StationConfig, probe: Option<u64>) -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "Bluetooth mode requires Linux with BlueZ"
    );
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stop = async {
        tokio::select! {
            _ = term.recv() => {},
            _ = interrupt.recv() => {},
        }
    };
    tokio::pin!(stop);
    if let Some(seconds) = probe {
        let resolved = tokio::select! {
            biased;
            _ = &mut stop => return Ok(()),
            result = timeout(BLUEZ_LIMIT, crate::bluez::resolve_probe(cfg)) => result.context("BlueZ probe timeout")??,
        };
        return guarded(session(
            resolved,
            SessionMode::Probe(seconds),
            &mut stop,
            &Connections::default(),
        ))
        .await
        .map(|_| ());
    }
    // The ASL channel can outlive either Bluetooth link. Keep only committed
    // USRP sequence metadata across retries. Each session owns its own PCM.
    let history = Cell::default();
    let work = supervise(
        cfg,
        &mut stop,
        crate::bluez::ready,
        async |cfg, stop, connections| {
            session(cfg, SessionMode::Bridge(&history), stop, connections)
                .await
                .map(|_| ())
        },
    );
    tokio::select! {
        result = work => result,
        _ = crate::service::watchdog() => unreachable!(),
    }
}

/// Retry failed attempts with bounded backoff. The connection callback records
/// when USRP became ready so slow handshakes cannot reset the failure count.
async fn supervise<F: Future<Output = ()> + Unpin>(
    cfg: &StationConfig,
    stop: &mut F,
    prepare: impl AsyncFn(&StationConfig) -> Result<StationConfig>,
    connect: impl AsyncFn(StationConfig, &mut F, &Connections) -> Result<()>,
) -> Result<()> {
    let mut retry = Backoff::default();
    let mut connections = Connections::default();
    let mut session_id = 0u64;
    loop {
        session_id = session_id.wrapping_add(1);
        let started = Instant::now();
        let message = format!(
            "Connecting mode={:?} attempt={} rx={} tx={}",
            cfg.mode,
            connections.consecutive_failures.saturating_add(1),
            cfg.rx.address,
            cfg.output().address,
        );
        tracing::info!(session_id, "{message}");
        crate::service::status(&message);
        let result = guarded(async {
            let resolved = tokio::select! {
                biased;
                _ = &mut *stop => return Ok(()),
                result = timeout(BLUEZ_LIMIT, prepare(cfg)) =>
                    result.context("BlueZ startup timeout after 8s")?.context("BlueZ not ready")?,
            };
            connect(resolved, stop, &connections).await
        })
        .instrument(tracing::info_span!("session", session_id, tx = %cfg.output().address))
        .await;
        let uptime = connections
            .online_since
            .get()
            .map_or(Duration::ZERO, |t| t.elapsed());
        let error = match result {
            Ok(()) => {
                tracing::info!("Session stopped, bridge uptime={}s", uptime.as_secs());
                return Ok(());
            }
            Err(e) => e,
        };
        let reason = error.downcast_ref::<Inhibit>();
        let delay = retry.delay(uptime, reason.copied());
        let stage = connections.failed();
        let message = format!(
            "{stage} mode={:?} rx={} tx={} elapsed={}s uptime={}s: {error:#}. Reconnecting in {}s",
            cfg.mode,
            cfg.rx.address,
            cfg.output().address,
            started.elapsed().as_secs(),
            uptime.as_secs(),
            delay.as_secs()
        );
        tracing::warn!(
            session_id,
            disconnects = connections.disconnects,
            connection_failures = connections.connection_failures,
            reason = ?reason,
            "{message}"
        );
        crate::service::status(&message);
        tokio::select! {
            _ = &mut *stop => return Ok(()),
            _ = sleep(delay) => {},
        }
    }
}

#[cfg(test)]
mod tests;
