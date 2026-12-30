//! Connection-local radio interlocks. No sockets, command scheduling or PTT writes.
mod memory;
use crate::{
    config::{Cos, StationConfig},
    failure::Inhibit,
    model::ProductId,
};
use anyhow::{ensure, Context, Result};
use memory::Memory;
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioStatus {
    power: bool,
    pub tx: bool,
    pub sq: bool,
    pub rx: bool,
    scan: bool,
    dual: bool,
    aoc: bool,
    channel: u8,
    rssi: Option<u8>,
    region: Option<u8>,
}
impl RadioStatus {
    fn parse(data: &[u8]) -> Result<Self> {
        ensure!(
            data.len() == 2 || data.len() >= 4,
            "invalid HT status length {}",
            data.len()
        );
        let (flags, extra) = (data[0], data[1]);
        let mut s = Self {
            power: flags & 128 != 0,
            tx: flags & 64 != 0,
            sq: flags & 32 != 0,
            rx: flags & 16 != 0,
            scan: flags & 2 != 0,
            dual: flags & 12 != 0,
            aoc: extra & 2 != 0,
            channel: extra >> 4,
            ..Self::default()
        };
        if data.len() >= 4 {
            s.channel |= (data[3] & 0x3c) << 2;
            s.rssi = Some(data[2] >> 4);
            s.region = Some(((data[2] & 15) << 2) | (data[3] >> 6));
        }
        Ok(s)
    }
    pub fn carrier(self, mode: Cos) -> bool {
        match mode {
            Cos::Sq => self.sq,
            Cos::InRx => self.rx,
            Cos::Both => self.sq && self.rx,
            Cos::Audio => false,
        }
    }
}

/// The control stream can produce multiple updates between audio ticks.
/// Counters let the transmitter compare the history against its own burst
/// without consuming events or synthesizing a carrier for the RX decoder.
#[derive(Clone, Copy, Default)]
pub struct RadioActivity {
    pub rx_busy_count: u64,
    pub tx_stop_count: u64,
    pub rx_poll_conflict: bool,
    /// Request time for a TX-on reply, receive time for a TX-on event.
    /// An idle event alone must not erase evidence for an AudioEnd retry.
    pub last_tx_on: Option<Instant>,
}

/// A status observation and the independent evidence for a completed unkey.
#[derive(Clone, Copy)]
pub struct StatusReport {
    pub status: RadioStatus,
    pub activity: RadioActivity,
    /// Request time for replies, local receive time for events.
    pub observed_at: Instant,
    /// Only a successful STATUS query can provide this timestamp.
    /// A TX assertion invalidates that confirmation, idle notifications do not renew it.
    pub off_confirmed_at: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Observation {
    Notification { received_at: Instant },
    Poll { requested_at: Instant },
}

/// Keep high bits and region across short HT status notifications. Only complete
/// evidence renews the deadline. Re-reading a memory by ID cannot establish
/// which memory the radio has selected.
#[derive(Clone, Copy)]
struct FixedChannel {
    id: u8,
    region: Option<u8>,
    verified_at: Instant,
}

const VERIFY_LIMIT: Duration = Duration::from_secs(12);

pub(super) struct RadioGuards {
    pub(super) role: &'static str,
    pub(super) probe: bool,
    pub(super) report: Option<StatusReport>,
    channel_count: Option<u8>,
    fixed: Option<FixedChannel>,
    memory: Option<Memory>,
    last_memory: Option<Instant>,
    last_settings: Option<Instant>,
}
impl RadioGuards {
    pub(super) fn new(role: &'static str, probe: bool) -> Self {
        Self {
            role,
            probe,
            report: None,
            channel_count: None,
            fixed: None,
            memory: None,
            last_memory: None,
            last_settings: None,
        }
    }

    pub(super) fn device_info(&mut self, info: &[u8]) -> Result<ProductId> {
        // A VR-N7600 capture has only product (one byte), HW and FW.
        // It omits the vendor and capabilities, including the channel count.
        if let [product, hw, hi, lo] = info {
            self.channel_count = None;
            info!(
                "{} GAIA compact product=0x{product:02x} hw={hw} fw_raw={} channels=unknown",
                self.role,
                u16::from_be_bytes([*hi, *lo])
            );
            return Ok(ProductId::Compact(*product));
        }
        ensure!(info.len() >= 6, "short GET_DEV_INFO");
        self.channel_count = info.get(8).copied().filter(|&n| n > 0);
        let product = u16::from_be_bytes([info[1], info[2]]);
        let regions = info.get(6..8).map(|b| ((b[0] & 3) << 4) | (b[1] >> 4));
        info!(
            "{} GAIA vendor={} product=0x{:04x} hw={} fw_raw={} channels={} regions={}",
            self.role,
            info[0],
            product,
            info[3],
            u16::from_be_bytes([info[4], info[5]]),
            self.channel_count
                .map_or_else(|| "unknown".into(), |v| v.to_string()),
            regions.map_or_else(|| "unknown".into(), |v| v.to_string()),
        );
        Ok(ProductId::Full(product))
    }
    fn check_slot(&self, channel: u8) -> Result<()> {
        // On newer HT firmware channel IDs beyond the reported bank may be
        // keypad VFO slots, even below the legacy 254/255 sentinel values.
        // Without a reported count, reserve the observed keypad slot 252+.
        ensure!(
            self.probe || channel < self.channel_count.unwrap_or(252).min(254),
            "{} channel {channel} outside stored memories, select a fixed channel",
            self.role
        );
        Ok(())
    }

    fn observe_channel(
        &mut self,
        channel: u8,
        complete: bool,
        region: Option<u8>,
        observed_at: Instant,
    ) -> Result<u8> {
        // Unknown capacity never justifies assuming the four-bit ID is complete.
        let complete = complete || self.channel_count.is_some_and(|n| n <= 16);
        let low_matches = self
            .report
            .is_none_or(|r| r.status.channel & 15 == channel & 15);
        let compatible = self.fixed.is_none_or(|fixed| {
            (!complete || fixed.id == channel)
                && fixed.region.zip(region).is_none_or(|(old, new)| old == new)
        });
        if !low_matches || !compatible {
            ensure!(self.probe, "{} bank or channel changed, reported channel={channel} complete={complete} region={region:?}", self.role);
            warn!(
                role = self.role,
                channel,
                complete,
                ?region,
                "bank or channel changed during probe"
            );
            self.fixed = None;
        }
        if complete {
            self.check_slot(channel)?;
            let previous = self.fixed;
            self.fixed = Some(FixedChannel {
                id: channel,
                region: region.or(previous.and_then(|f| f.region)),
                verified_at: previous.map_or(observed_at, |f| f.verified_at.max(observed_at)),
            });
        }
        Ok(self.fixed.map_or(channel, |f| f.id))
    }

    pub(super) fn verified_channel(&self) -> Result<u8> {
        let fixed = self.fixed.with_context(|| {
            format!(
                "{} cannot verify upper channel bits from short status and settings",
                self.role
            )
        })?;
        ensure!(
            fixed.verified_at.elapsed() <= VERIFY_LIMIT,
            "{} channel identity verification expired",
            self.role
        );
        Ok(fixed.id)
    }

    pub(super) fn memory_id(&self) -> Result<u8> {
        Ok(self.memory.context("no memory")?.id)
    }

    pub(super) fn settings_available(&self) -> bool {
        self.last_settings.is_some()
    }

    pub(super) fn verify_freshness(&self) -> Result<()> {
        self.verified_channel()?;
        for time in [self.last_settings, self.last_memory] {
            ensure!(
                time.is_some_and(|at| at.elapsed() <= VERIFY_LIMIT),
                "{} settings/channel verification expired",
                self.role
            );
        }
        Ok(())
    }

    pub(super) fn on_poll_reply(&mut self, data: &[u8], requested_at: Instant) -> Result<()> {
        self.record_status(data, Observation::Poll { requested_at })
    }

    fn on_notification(&mut self, data: &[u8]) -> Result<()> {
        self.record_status(
            data,
            Observation::Notification {
                received_at: Instant::now(),
            },
        )
    }

    fn record_status(&mut self, data: &[u8], source: Observation) -> Result<()> {
        let observed_at = match source {
            Observation::Poll { requested_at } => requested_at,
            Observation::Notification { received_at } => received_at,
        };
        let mut status = RadioStatus::parse(data)?;
        ensure!(
            self.probe || status.power,
            "{} radio powered off",
            self.role
        );
        if !self.probe && (status.scan || status.dual) {
            return Err(anyhow::anyhow!("{} disable scan and dual watch", self.role)
                .context(Inhibit::RadioSettings));
        }
        status.channel = self
            .observe_channel(
                status.channel,
                status.region.is_some(),
                status.region,
                observed_at,
            )
            .context(Inhibit::RadioSettings)?;

        let mut activity = self.report.map(|r| r.activity).unwrap_or_default();
        let rx_busy = status.rx || status.sq;
        if rx_busy {
            activity.rx_busy_count = activity.rx_busy_count.wrapping_add(1);
        }
        let interleaved = matches!(source, Observation::Poll { .. })
            && self.report.is_some_and(|r| r.observed_at >= observed_at);
        if matches!(source, Observation::Poll { .. }) {
            // A conflicting poll inhibits simplex keying until the next
            // consistent poll. Do not combine RX/SQ bits into a false COS.
            activity.rx_poll_conflict = interleaved
                && self
                    .report
                    .is_some_and(|r| (r.status.rx || r.status.sq) != rx_busy);
        }
        // A TX event followed by an idle event while a query is in flight
        // invalidates that older query as evidence of a successful AudioEnd.
        let mut off_confirmed_at = self.report.and_then(|r| r.off_confirmed_at);
        if status.tx {
            activity.last_tx_on = Some(
                activity
                    .last_tx_on
                    .map_or(observed_at, |at| at.max(observed_at)),
            );
            off_confirmed_at = None;
        } else if let Observation::Poll { requested_at } = source {
            if activity.last_tx_on.is_none_or(|at| requested_at > at) {
                off_confirmed_at = Some(requested_at);
            }
        }

        if let Some(report) = &mut self.report {
            if interleaved {
                // Preserve a more recent event even during startup. A full reply
                // can still resolve a short event's otherwise unknown high bits.
                if report.status.channel & 15 == status.channel & 15 {
                    report.status.channel = status.channel;
                }
                // We cannot date the radio's snapshot relative to a queued
                // notification. A TX assertion on either path must inhibit
                // keying. Never infer RX carrier from the older response.
                if status.tx && !report.status.tx {
                    warn!(
                        role = self.role,
                        "TX asserted by interleaved poll, keeping radio busy"
                    );
                    report.status.tx = true;
                }
                report.off_confirmed_at = off_confirmed_at;
                report.activity = activity;
                return Ok(());
            }
            if report.status.tx && !status.tx {
                activity.tx_stop_count = activity.tx_stop_count.wrapping_add(1);
            }
        }
        if self.report.is_none_or(|r| {
            let mut old = r.status;
            if !self.probe {
                old.rssi = status.rssi;
                if old.region.is_none() || status.region.is_none() {
                    old.region = status.region;
                }
            }
            old != status
        }) {
            info!(role = self.role, ?status, "HT status");
        }
        self.report = Some(StatusReport {
            status,
            activity,
            observed_at,
            off_confirmed_at,
        });
        Ok(())
    }

    pub(super) fn verify_settings(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() >= 3, "short READ_SETTINGS");
        let relay = data[2] & 0x40 != 0;
        let scan = data[1] & 0x80 != 0;
        let dual = data[1] & 0x30 != 0;
        if self.last_settings.is_none() || relay {
            info!(
                role = self.role,
                autoRelay = relay,
                squelch = data[1] & 15,
                scan,
                dual,
                "HT settings"
            );
        }
        if !self.probe && (relay || scan || dual) {
            let reason = if relay {
                "disable Audio Relay first"
            } else {
                "disable scan and dual watch"
            };
            return Err(anyhow::anyhow!("{} {reason}", self.role).context(Inhibit::RadioSettings));
        }
        let now = Instant::now();
        if !scan && !dual {
            if let Some(mut report) = self.report {
                // All settings replies contain channel A's low nibble. Extended
                // ones carry the remaining four bits at offset 9.
                let upper = data.get(9);
                let id = (data[0] >> 4) | upper.map_or(0, |b| b & 0xf0);
                report.status.channel = self
                    .observe_channel(id, upper.is_some(), None, now)
                    .context(Inhibit::RadioSettings)?;
                self.report = Some(report);
            }
        }
        self.last_settings = Some(now);
        Ok(())
    }

    pub(super) fn verify_memory(&mut self, data: &[u8]) -> Result<()> {
        let memory = Memory::parse(data)?;
        if let Some(old) = self.memory {
            if !self.probe && memory != old {
                return Err(anyhow::anyhow!("{} radio memory changed", self.role)
                    .context(Inhibit::RadioSettings));
            }
        } else {
            ensure!(
                memory.id == self.report.context("missing HT status")?.status.channel,
                "unexpected READ_RF_CH channel"
            );
            self.memory = Some(memory);
            memory.log(self.role);
        }
        self.last_memory = Some(Instant::now());
        Ok(())
    }

    pub(super) fn validate_tx(&self, cfg: &StationConfig) -> Result<()> {
        if !cfg.tx_enabled {
            return Ok(());
        }
        self.validate_frequency(cfg.expected_tx_hz)
    }

    pub(super) fn validate_tx_snapshot(
        &self,
        settings: &[u8],
        status: &[u8],
        expected_tx_hz: u32,
    ) -> Result<()> {
        // An old full ID or a notification does not resolve a pair of
        // ambiguous short replies in the current preflight.
        ensure!(
            status.len() >= 4
                || settings.len() >= 10
                || self.channel_count.is_some_and(|n| n <= 16),
            "TX readback missing upper channel bits"
        );
        self.validate_frequency(expected_tx_hz)
    }

    fn validate_frequency(&self, expected_tx_hz: u32) -> Result<()> {
        let memory = self.memory.context("no TX memory")?;
        ensure!(
            self.verified_channel()? == memory.id,
            "unverified TX memory"
        );
        memory.validate_tx(expected_tx_hz)
    }

    pub(super) fn event(&mut self, data: &[u8]) -> Result<()> {
        match data {
            [1, status @ ..] => self.on_notification(status)?,
            [14, ..] if data.len() >= 15 && data[14] != 0 => {
                warn!(role = self.role, "VFO active");
                if !self.probe {
                    return Err(
                        anyhow::anyhow!("select a fixed memory").context(Inhibit::RadioSettings)
                    );
                }
            }
            [5, ch, ..] if self.memory.is_some_and(|m| m.id == *ch) => {
                self.verify_memory(&data[1..])?
            }
            [6, settings @ ..] => self.verify_settings(settings)?,
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
