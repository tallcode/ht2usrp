//! A radio session owns the ordered GAIA control link and a separate AOC
//! audio link. No frequency writes or PTT toggles.
mod control;
mod gaia;
mod guards;

use self::control::ControlSession;
pub use self::guards::{RadioStatus, StatusReport};

use crate::{
    bluetooth::{self, Stream},
    config::{bdaddr, RadioConfig},
    model::{Model, ModelDetection, ModelMap},
};
use anyhow::{Context, Result};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use tokio::{sync::Notify, time::sleep};
use tracing::{info, warn};

#[derive(Clone, Copy, Default)]
pub struct DetectedModels {
    pub rx: ModelDetection,
    pub tx: ModelDetection,
}

fn format_bdaddr(address: [u8; 6]) -> String {
    let [f, e, d, c, b, a] = address;
    format!("{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}")
}

pub struct LiveRadioState {
    pub report: Cell<StatusReport>,
    pub refresh: Notify,
}
impl LiveRadioState {
    pub fn new(report: StatusReport) -> Self {
        Self {
            report: Cell::new(report),
            refresh: Notify::new(),
        }
    }
}

pub struct RadioSession {
    pub detected: ModelDetection,
    pub control: ControlSession,
    pub live: LiveRadioState,
    pub audio: Stream,
}
impl RadioSession {
    pub async fn open(
        role: &'static str,
        cfg: &RadioConfig,
        models: &ModelMap,
        probe: bool,
    ) -> Result<Self> {
        let started = Instant::now();
        let address = &cfg.address;
        let selected = if cfg.adapter.is_empty() {
            "auto"
        } else {
            &cfg.adapter
        };
        info!(role, address, adapter = selected, probe, "connecting");
        let (name, channels) = tokio::join!(
            bluetooth::device_name(address, &cfg.adapter),
            bluetooth::channels(cfg)
        );
        let name = name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unknown");
        let profile = cfg.model.map_or("auto", Model::label);
        info!(
            role,
            address,
            ?name,
            configured_model = profile,
            "Bluetooth identity"
        );
        let (control_channel, audio_channel) =
            channels.with_context(|| format!("{role} {address} channel discovery"))?;
        let device = Self::connect(role, cfg, models, probe, control_channel, audio_channel)
            .await
            .with_context(|| format!("{role} {address} name={name:?}"))?;
        info!(
            role,
            address,
            ?name,
            control = control_channel,
            audio = audio_channel,
            elapsed_ms = started.elapsed().as_millis(),
            "connected"
        );
        Ok(device)
    }

    async fn connect(
        role: &'static str,
        cfg: &RadioConfig,
        models: &ModelMap,
        probe: bool,
        control_channel: u8,
        audio_channel: u8,
    ) -> Result<Self> {
        let remote = bdaddr(&cfg.address)?;
        let adapter = if cfg.adapter.is_empty() {
            None
        } else {
            Some(bdaddr(&cfg.adapter)?)
        };
        let (socket, local) = bluetooth::connect(remote, adapter, control_channel)
            .await
            .with_context(|| format!("control RFCOMM channel {control_channel}"))?;
        info!(role, channel=control_channel, local_adapter=%format_bdaddr(local), "control connected");
        let mut control = ControlSession::new(role, probe, socket);
        // Allow the radio's RFCOMM command processor to settle.
        sleep(Duration::from_millis(200)).await;
        let detected = control
            .initialize(models)
            .await
            .context("GAIA initialization")?;
        match detected {
            ModelDetection::Unsupported => warn!(
                role,
                "GET_DEV_INFO reports a different product, verify the radio and profile"
            ),
            ModelDetection::Identified(model)
                if cfg.model.is_some_and(|configured| configured != model) =>
            {
                warn!(role, detected_model = model.label(), configured = ?cfg.model, "configured model differs from GET_DEV_INFO, keeping configured profile");
            }
            ModelDetection::Unknown if cfg.model.is_none() => {
                warn!(
                    role,
                    "Unknown radio profile. Using the default transmit settings unless overridden."
                );
            }
            _ => {}
        }
        let mut attempts = 0;
        let audio = loop {
            attempts += 1;
            match bluetooth::connect(remote, Some(local), audio_channel).await {
                Ok((stream, _)) => break stream,
                Err(e) if attempts < 3 && !e.is::<tokio::time::error::Elapsed>() => {
                    warn!("{role} audio attempt {attempts} failed: {e}, retrying");
                    sleep(Duration::from_millis(700)).await;
                }
                Err(e) => {
                    return Err(e.context(format!(
                        "audio RFCOMM channel {audio_channel}, attempt {attempts}"
                    )))
                }
            }
        };
        info!("{role} audio connected channel={audio_channel} attempt={attempts}");
        let live = control.after_audio_open().await?;
        Ok(Self {
            detected,
            control,
            live,
            audio,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_adapter_display_order() {
        assert_eq!(format_bdaddr([1, 2, 3, 4, 5, 6]), "06:05:04:03:02:01");
    }
}
