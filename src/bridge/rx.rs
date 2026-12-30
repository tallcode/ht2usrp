//! RX carrier gating, AOC stream state and paced USRP playout.
use crate::{
    audio::{AocParser, Decoder, Frame, SILENCE},
    config::Cos,
    radio::RadioStatus,
};
use anyhow::Result;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const AUDIO_TIMEOUT: Duration = Duration::from_millis(180);
const PREBUFFER: Duration = Duration::from_millis(60);

#[derive(Default)]
pub struct Receiver {
    mode: Cos,
    parser: AocParser,
    decoder: Option<Decoder>,
    buffer: VecDeque<u8>,
    last_audio_at: Option<Instant>,
    started_at: Option<Instant>,
    pub keyed: bool,
}

impl Receiver {
    pub fn new(mode: Cos) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    pub fn busy(&self) -> bool {
        self.keyed || !self.buffer.is_empty()
    }

    // Keep queued, already verified PCM. A new burst must start with fresh
    // SBC synthesis and resampler history even if COS never went high.
    fn end(&mut self) {
        self.last_audio_at = None;
        self.decoder = None;
    }

    fn update_gate(&mut self, now: Instant, status: RadioStatus, muted: bool) -> bool {
        if muted {
            self.buffer.clear();
        }
        // Some N7600s report TX during post-RX hold. Finish the verified tail
        // but never accept new voice or extend COS on this bit.
        let open = !muted && !status.tx && (self.mode == Cos::Audio || status.carrier(self.mode));
        let expired = self.mode == Cos::Audio
            && self
                .last_audio_at
                .is_some_and(|at| now.duration_since(at) >= AUDIO_TIMEOUT);
        if !open || expired {
            // The remainder of a partial packet may arrive after COS reopens.
            self.parser = AocParser::default();
            self.end();
        }
        open
    }

    /// Apply carrier checks before parsing or decoding. Report individual
    /// packet results so the bridge can bound consecutive decode failures.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        now: Instant,
        status: RadioStatus,
        muted: bool,
        mut observe: impl FnMut(Result<bool>) -> Result<()>,
    ) -> Result<()> {
        if !self.update_gate(now, status, muted) {
            return Ok(());
        }
        let mut parser = std::mem::take(&mut self.parser);
        let result = parser.feed(bytes, |code, body| observe(self.on_audio(code, body, now)));
        self.parser = parser;
        result
    }

    fn on_audio(&mut self, code: u8, body: &[u8], now: Instant) -> Result<bool> {
        match code {
            0 | 3 => {
                let decoder = self.decoder.get_or_insert_with(Decoder::new);
                match decoder.decode(body) {
                    Ok(pcm) => self.enqueue(&pcm, now),
                    Err(error) => {
                        self.end();
                        return Err(error);
                    }
                }
                Ok(true)
            }
            1 => {
                self.end();
                Ok(false)
            }
            _ => Ok(false), // ACK, TX echo or unknown command
        }
    }

    #[cfg(test)]
    pub(super) fn push(&mut self, pcm: &[u8], now: Instant, status: RadioStatus) {
        if self.update_gate(now, status, false) {
            self.enqueue(pcm, now);
        }
    }

    fn enqueue(&mut self, pcm: &[u8], now: Instant) {
        if !self.busy() {
            self.started_at = Some(now);
        }
        self.last_audio_at = Some(now);
        self.buffer.extend(pcm);
        if self.buffer.len() > SILENCE.len() * 20 {
            tracing::warn!("RX queue overrun, dropping stale audio");
            self.buffer.drain(..self.buffer.len() - SILENCE.len() * 4);
        }
    }

    pub fn tick(&mut self, now: Instant, status: RadioStatus, muted: bool) -> Option<Frame> {
        let active = self.update_gate(now, status, muted)
            && (self.mode != Cos::Audio || self.last_audio_at.is_some());
        if !active && self.buffer.is_empty() {
            self.keyed = false;
            return None;
        }
        if !self.keyed
            && self.mode == Cos::Audio
            && active
            && self.buffer.len() < SILENCE.len() * 3
            && self
                .started_at
                .is_some_and(|start| now.duration_since(start) < PREBUFFER)
        {
            return None;
        }
        self.keyed = true;
        let mut frame = SILENCE;
        let count = self.buffer.len().min(frame.len());
        for (slot, byte) in frame.iter_mut().zip(self.buffer.drain(..count)) {
            *slot = byte;
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{Encoder, END};

    const VOICE: Frame = [23; 320];

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn audio_cos_prebuffer_timeout_and_end() {
        let t = Instant::now();
        let idle = RadioStatus::default();
        let mut rx = Receiver::new(Cos::Audio);
        rx.push(&VOICE, t, idle);
        assert_eq!(rx.tick(t + ms(10), idle, false), None);
        assert_eq!(rx.tick(t + ms(60), idle, false), Some(VOICE));
        assert_eq!(rx.tick(t + ms(80), idle, false), Some(SILENCE));
        assert_eq!(rx.tick(t + ms(180), idle, false), None);
        rx.push(&VOICE, t + ms(200), idle);
        rx.end();
        assert_eq!(rx.tick(t + ms(200), idle, false), Some(VOICE));
        assert_eq!(rx.tick(t + ms(220), idle, false), None);
    }

    #[test]
    fn status_closes_before_audio_end_without_losing_verified_pcm() -> Result<()> {
        let now = Instant::now();
        let idle = RadioStatus::default();
        let mut receiving = idle;
        receiving.rx = true;
        receiving.sq = true;
        let packet = Encoder::new(18)?.encode(&VOICE)?;
        assert_eq!(&packet[2..5], &[0x9c, 0x71, 0x12]);
        for mode in [Cos::Audio, Cos::Sq, Cos::InRx, Cos::Both] {
            let mut rx = Receiver::new(mode);
            rx.feed(&packet, now, receiving, false, |r| r.map(drop))?;
            rx.feed(&END[..4], now + ms(1), idle, false, |r| r.map(drop))?;
            rx.feed(&END[4..], now + ms(2), idle, false, |r| r.map(drop))?;
            assert_ne!(rx.tick(now + ms(20), idle, false).unwrap(), SILENCE);
            assert_eq!(rx.tick(now + ms(40), idle, false), None);
            assert!(!rx.busy());
        }
        Ok(())
    }

    #[test]
    fn rx_hold_drains_only_verified_tail() {
        let t = Instant::now();
        let mut rx = Receiver::new(Cos::Audio);
        let mut s = RadioStatus::default();
        rx.push(&VOICE, t, s);
        s.tx = true;
        assert_eq!(rx.tick(t, s, false), Some(VOICE));
        assert_eq!(rx.tick(t + ms(20), s, false), None);
    }

    #[test]
    fn closed_gate_rejects_invalid_audio_before_decode() -> Result<()> {
        let now = Instant::now();
        let closed = RadioStatus::default();
        let mut open = closed;
        open.sq = true;
        open.rx = true;
        let noise = Encoder::new(18)?.encode(&[0x11; 320])?;
        let silence = Encoder::new(18)?.encode(&SILENCE)?;
        for mode in [Cos::Sq, Cos::InRx, Cos::Both] {
            let mut rx = Receiver::new(mode);
            for bytes in [&[0x7e, 0, 0, 0x7e][..], &noise, END] {
                rx.feed(bytes, now, closed, false, |_| panic!("closed COS"))?;
            }
            assert_eq!(rx.tick(now, closed, false), None);
            rx.feed(&silence, now, open, false, |result| {
                assert!(result?);
                Ok(())
            })?;
            assert_eq!(rx.tick(now, open, false), Some(SILENCE));
        }
        Ok(())
    }

    #[test]
    fn hold_and_simplex_mute_discard_partial_frames() -> Result<()> {
        let now = Instant::now();
        let mut open = RadioStatus::default();
        open.sq = true;
        let mut hold = open;
        hold.tx = true;
        let noise = Encoder::new(18)?.encode(&[0x11; 320])?;
        let (first, last) = noise.split_at(noise.len() - 1);
        let silence = Encoder::new(18)?.encode(&SILENCE)?;
        for (status, muted) in [(hold, false), (open, true)] {
            let mut rx = Receiver::new(Cos::Sq);
            rx.feed(&noise, now, open, false, |packet| packet.map(drop))?;
            rx.feed(first, now, open, false, |_| panic!("missing delimiter"))?;
            let tail = rx.tick(now, status, muted);
            if muted {
                assert!(tail.is_none());
            } else {
                assert_ne!(tail.unwrap(), SILENCE);
            }
            rx.feed(last, now, open, false, |_| panic!("partial frame survived"))?;
            rx.feed(&silence, now, open, false, |packet| packet.map(drop))?;
            assert_eq!(rx.tick(now, open, false), Some(SILENCE));
        }
        Ok(())
    }

    #[test]
    fn end_and_decode_errors_reset_history_but_preserve_verified_tail() -> Result<()> {
        let now = Instant::now();
        let mut open = RadioStatus::default();
        open.sq = true;
        let noise = Encoder::new(18)?.encode(&[0x11; 320])?;
        let silence = Encoder::new(18)?.encode(&SILENCE)?;
        // A valid prefix can already have changed the filters when a trailing
        // partial SBC frame makes the whole AOC packet invalid.
        let corrupt = [&noise[..noise.len() - 1], &[0x9c, 0x7e]].concat();
        for (separator, corrupt_packet) in [(END, false), (corrupt.as_slice(), true)] {
            let mut rx = Receiver::new(Cos::Sq);
            let bytes = [noise.as_slice(), separator, &silence].concat();
            let mut outcomes = Vec::new();
            rx.feed(&bytes, now, open, false, |packet| {
                outcomes.push(packet.ok());
                Ok(())
            })?;
            assert_eq!(
                outcomes,
                [Some(true), (!corrupt_packet).then_some(false), Some(true)]
            );
            assert_ne!(rx.tick(now, open, false).unwrap(), SILENCE);
            assert_eq!(rx.tick(now, open, false), Some(SILENCE));
        }
        Ok(())
    }

    #[test]
    fn audio_gap_without_end_starts_fresh_even_before_next_tick() -> Result<()> {
        let now = Instant::now();
        let status = RadioStatus::default();
        let mut rx = Receiver::new(Cos::Audio);
        let noise = Encoder::new(18)?.encode(&[0x11; 320])?;
        rx.feed(&noise, now, status, false, |packet| packet.map(drop))?;
        assert_ne!(rx.tick(now + PREBUFFER, status, false).unwrap(), SILENCE);
        let silence = Encoder::new(18)?.encode(&SILENCE)?;
        let later = now + AUDIO_TIMEOUT;
        rx.feed(&silence, later, status, false, |packet| packet.map(drop))?;
        assert_eq!(rx.tick(later, status, false), Some(SILENCE));
        Ok(())
    }
}
