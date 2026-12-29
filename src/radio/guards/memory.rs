//! Stable, safety-relevant portion of a READ_RF_CH reply.
use anyhow::{ensure, Context, Result};
use tracing::info;

// Keep the mode bits when checking for changes, even though the on-air
// frequency in Hz occupies only the low 30 bits.
const FREQUENCY_MASK: u32 = 0x3fff_ffff;
const TX_DISABLED: u8 = 0x01;
const TALKAROUND: u8 = 0x20;
const REVERSE: u8 = 0x02;
const FREQUENCY_DIFFERENCE: u8 = 0x08;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Memory {
    pub(super) id: u8,
    tx_raw: u32,
    rx_raw: u32,
    tx_tone: u16,
    rx_tone: u16,
    flags: u8,
    frequency_flags: u8,
}

impl Memory {
    pub(super) fn parse(data: &[u8]) -> Result<Self> {
        let (fields, tail) = data.split_first_chunk::<14>().context("short READ_RF_CH")?;
        // Older replies end after flags. BenLink treats the next low nibble as
        // padding; KY-Benny identifies frequency difference and reverse here.
        Ok(Self {
            id: fields[0],
            tx_raw: u32::from_be_bytes(fields[1..5].try_into()?),
            rx_raw: u32::from_be_bytes(fields[5..9].try_into()?),
            tx_tone: u16::from_be_bytes([fields[9], fields[10]]),
            rx_tone: u16::from_be_bytes([fields[11], fields[12]]),
            flags: fields[13],
            frequency_flags: tail.first().copied().unwrap_or_default()
                & (REVERSE | FREQUENCY_DIFFERENCE),
        })
    }

    pub(super) fn validate_tx(self, expected_tx_hz: u32) -> Result<()> {
        ensure!(
            self.frequency_flags == 0,
            "TX requires an absolute frequency with reverse off"
        );
        ensure!(
            (1..=FREQUENCY_MASK).contains(&self.tx_raw)
                && self.flags & (TX_DISABLED | TALKAROUND) == 0,
            "TX requires an enabled FM memory with talkaround off"
        );
        ensure!(
            expected_tx_hz == 0 || expected_tx_hz == self.tx_raw,
            "TX frequency {} differs from expected_tx_hz",
            self.tx_raw
        );
        Ok(())
    }

    pub(super) fn log(self, role: &str) {
        info!(
            role, memory=self.id, rx=self.rx_raw & FREQUENCY_MASK, tx=self.tx_raw & FREQUENCY_MASK,
            rx_tone_raw = %format_args!("{:04x}",self.rx_tone),
            tx_tone_raw = %format_args!("{:04x}",self.tx_tone),
            tx_disabled=self.flags & TX_DISABLED != 0,
            talkaround=self.flags & TALKAROUND != 0,
            freq_diff=self.frequency_flags & FREQUENCY_DIFFERENCE != 0,
            reverse=self.frequency_flags & REVERSE != 0,
            "HT memory"
        );
    }
}
