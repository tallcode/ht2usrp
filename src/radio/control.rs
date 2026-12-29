//! One ordered GAIA transaction per radio, including asynchronous notifications.
use super::{
    gaia::{command, GaiaCodec, CHANNEL, EVENT, INFO, REGISTER, REPLY, SETTINGS, STATUS},
    guards::RadioGuards,
    LiveRadioState,
};
use crate::{
    bluetooth::Stream,
    config::StationConfig,
    failure::Inhibit,
    model::{ModelDetection, ModelMap},
};
use anyhow::{bail, ensure, Context, Result};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tracing::{info, warn};

const STATUS_AND_VFO: &[u8] = &[1, 14];
const WITH_SETTINGS: &[u8] = &[1, 5, 6, 14];

pub struct ControlSession {
    guards: RadioGuards,
    socket: Stream,
    codec: GaiaCodec,
    fallback_subscription: bool,
}

impl ControlSession {
    pub(super) fn new(role: &'static str, probe: bool, socket: Stream) -> Self {
        Self {
            guards: RadioGuards::new(role, probe),
            socket,
            codec: GaiaCodec::default(),
            fallback_subscription: false,
        }
    }

    pub fn validate_tx(&self, cfg: &StationConfig) -> Result<()> {
        self.guards.validate_tx(cfg).context(Inhibit::RadioSettings)
    }

    async fn next(&mut self) -> Result<(u16, Vec<u8>)> {
        loop {
            if let Some(frame) = self.codec.decode(self.guards.role) {
                return Ok(frame);
            }
            let mut buf = [0; 2048];
            let n = self
                .socket
                .read(&mut buf)
                .await
                .with_context(|| format!("{} control read", self.guards.role))?;
            self.codec.feed(&buf[..n]);
        }
    }
    async fn request(&mut self, code: u16, payload: &[u8]) -> Result<Vec<u8>> {
        self.query(code, payload, None).await
    }
    // A radio can issue notifications while it processes a read. Publish
    // status changes immediately, including while awaiting a settings reply.
    async fn query(
        &mut self,
        code: u16,
        payload: &[u8],
        live: Option<&LiveRadioState>,
    ) -> Result<Vec<u8>> {
        let role = self.guards.role;
        timeout(Duration::from_secs(3), async {
            let requested_at = Instant::now();
            tracing::debug!(role, command = code, "GAIA request");
            self.socket.write(&command(code, payload)).await?;
            if code == REGISTER {
                return Ok(vec![]);
            }
            loop {
                let (received, body) = self.next().await?;
                if received == code | REPLY {
                    tracing::debug!(
                        role,
                        command = code,
                        bytes = body.len(),
                        elapsed_ms = requested_at.elapsed().as_millis(),
                        "GAIA reply"
                    );
                    if body.first() != Some(&0) {
                        if self.guards.probe && matches!(code, SETTINGS | CHANNEL) {
                            warn!(
                                "{role} optional command {code} rejected: {:?}",
                                body.first()
                            );
                            return Ok(vec![]);
                        }
                        bail!("{role} command {code} rejected: {:?}", body.first());
                    }
                    if code == STATUS {
                        // Both startup and steady-state polls use their issue
                        // time. A delayed reply cannot confirm a newer AudioEnd.
                        self.guards.on_poll_reply(&body[1..], requested_at)?;
                        self.publish(live);
                    }
                    return Ok(body[1..].to_vec());
                }
                self.handle(received, &body, live).await?;
            }
        })
        .await
        .with_context(|| format!("{role} command {code} timed out"))?
        .with_context(|| format!("{role} GAIA request {code}"))
    }
    pub(super) async fn initialize(&mut self, models: &ModelMap) -> Result<ModelDetection> {
        let info = self.request(INFO, &[3]).await?;
        let product = self.guards.device_info(&info)?;
        let detected = models.detect(product);
        info!(
            role = self.guards.role,
            model_key = %product,
            detected_model = detected.label(),
            "GET_DEV_INFO"
        );
        self.request(REGISTER, WITH_SETTINGS).await?;
        self.request(STATUS, &[]).await?;
        let settings = self.request(SETTINGS, &[]).await?;
        if let Err(e) = self.guards.verify_settings(&settings) {
            if !self.guards.probe {
                return Err(e);
            }
            warn!(role = self.guards.role, "cannot verify Audio Relay: {e:#}");
        }
        let channel = match self.guards.verified_channel() {
            Ok(channel) => channel,
            Err(error) if self.guards.probe => {
                warn!(
                    role = self.guards.role,
                    "skipping ambiguous channel read: {error}"
                );
                return Ok(detected);
            }
            Err(error) => return Err(error.context(Inhibit::RadioSettings)),
        };
        if channel < 254 {
            let raw = self.request(CHANNEL, &[channel]).await?;
            if let Err(e) = self.guards.verify_memory(&raw) {
                if !self.guards.probe {
                    return Err(e);
                }
                warn!(role = self.guards.role, "cannot read channel: {e:#}");
            }
        }
        Ok(detected)
    }

    /// Opening the audio link may take several seconds. Recheck the guards
    /// and status after both sockets are up, before serving the first packet.
    pub(super) async fn after_audio_open(&mut self) -> Result<LiveRadioState> {
        if !self.guards.probe {
            let settings = self.request(SETTINGS, &[]).await?;
            self.guards.verify_settings(&settings)?;
            let channel = self.guards.memory_id()?;
            let raw = self.request(CHANNEL, &[channel]).await?;
            self.guards.verify_memory(&raw)?;
        }
        self.request(STATUS, &[]).await?;
        if !self.guards.probe {
            self.guards.verify_freshness()?;
        }
        Ok(LiveRadioState::new(
            self.guards.report.context("no status")?,
        ))
    }

    async fn poll(&mut self, phase: u8, live: &LiveRadioState) -> Result<()> {
        let report = self.guards.report.context("missing HT status")?;
        ensure!(
            report.observed_at.elapsed() <= Duration::from_secs(4),
            "{} lost HT status",
            self.guards.role
        );
        if !self.guards.probe {
            self.guards.verify_freshness()?;
        }
        // Do not pipeline commands. Some radios silently drop a second read
        // that arrives before the first reply has been sent.
        self.query(STATUS, &[], Some(live)).await?;
        if phase == 0 && self.guards.settings_available() {
            let data = self.query(SETTINGS, &[], Some(live)).await?;
            if !data.is_empty() || !self.guards.probe {
                self.guards.verify_settings(&data)?;
            }
        } else if phase == 2 && !self.guards.probe {
            let ch = self.guards.memory_id()?;
            let data = self.query(CHANNEL, &[ch], Some(live)).await?;
            self.guards.verify_memory(&data)?;
        }
        Ok(())
    }

    fn publish(&self, live: Option<&LiveRadioState>) {
        if let (Some(live), Some(report)) = (live, self.guards.report) {
            live.report.set(report);
        }
    }
    async fn handle(
        &mut self,
        code: u16,
        body: &[u8],
        live: Option<&LiveRadioState>,
    ) -> Result<()> {
        if code & !REPLY == EVENT {
            self.guards.event(body)?;
            self.publish(live);
        } else if code == REGISTER | REPLY && body.first().is_some_and(|&n| n != 0) {
            // Older firmware may reject the longer subscription. Never
            // require a REGISTER reply. Explicit readbacks remain mandatory.
            if !self.fallback_subscription {
                self.fallback_subscription = true;
                warn!(
                    "{} extended notifications rejected, retrying status/VFO",
                    self.guards.role
                );
                timeout(
                    Duration::from_secs(2),
                    self.socket.write(&command(REGISTER, STATUS_AND_VFO)),
                )
                .await
                .context("subscription timeout")??;
            } else {
                warn!(
                    "{} status subscription rejected, using polling",
                    self.guards.role
                );
            }
        }
        Ok(())
    }

    pub async fn monitor(&mut self, live: &LiveRadioState) -> Result<()> {
        let mut phase = 0;
        let mut next = tokio::time::Instant::now();
        loop {
            tokio::select! {
                biased;
                _ = live.refresh.notified() => {
                    // Allow the radio to act on AudioEnd before polling.
                    next = tokio::time::Instant::now() + Duration::from_millis(80);
                }
                _ = tokio::time::sleep_until(next) => {
                    self.poll(phase, live).await?;
                    phase = (phase + 1) % 5;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                }
                packet = self.next() => {
                    let (code, body) = packet?;
                    self.handle(code, &body, Some(live)).await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
