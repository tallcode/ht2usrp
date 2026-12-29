//! BS AOC framing and streaming 4:1 sample-rate conversion.
use crate::sbc;
use anyhow::{ensure, Result};
use std::{f64::consts::PI, sync::LazyLock};

pub const END: &[u8] = &[0x7e, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0x7e];
pub type Frame = [u8; 320];
pub const SILENCE: Frame = [0; 320];
const MAX: usize = 4096;

#[derive(Default)]
pub struct AocParser {
    body: Vec<u8>,
    active: bool,
    escaped: bool,
}
impl AocParser {
    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut packet: impl FnMut(u8, &[u8]) -> Result<()>,
    ) -> Result<()> {
        for &b in bytes {
            if b == 0x7e {
                if self.active && !self.escaped && !self.body.is_empty() {
                    packet(self.body[0], &self.body[1..])?;
                }
                self.body.clear();
                self.active = true;
                self.escaped = false;
            } else if self.active {
                if self.escaped {
                    self.escaped = false;
                    self.body.push(b ^ 0x20);
                } else if b == 0x7d {
                    self.escaped = true;
                } else {
                    self.body.push(b);
                }
                if self.body.len() > MAX {
                    self.body.clear();
                    self.active = false;
                }
            }
        }
        Ok(())
    }
}

fn voice(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    out.extend([0x7e, 0]);
    for &b in payload {
        match b {
            0x7d | 0x7e => out.extend([0x7d, b ^ 0x20]),
            _ => out.push(b),
        }
    }
    out.push(0x7e);
    out
}

// 3.6 kHz Blackman-windowed sinc at 32 kHz. The 241 taps add 3.75 ms.
static TAPS: LazyLock<[f64; 241]> = LazyLock::new(|| {
    let mut taps = std::array::from_fn(|i| {
        let x = PI * (i as f64 - 120.0);
        let w = 0.42 + 0.5 * (x / 120.0).cos() + 0.08 * (x / 60.0).cos();
        w * if i == 120 {
            0.225
        } else {
            (0.225 * x).sin() / x
        }
    });
    let gain = taps.iter().sum::<f64>();
    for t in &mut taps {
        *t /= gain;
    }
    taps
});

fn sample(value: f64) -> [u8; 2] {
    (value.round_ties_even() as i16).to_le_bytes()
}
fn append(data: &mut Vec<f64>, pcm: &[u8]) {
    data.extend(
        pcm.chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f64),
    );
}

pub struct Encoder {
    codec: sbc::Encoder,
    history: Vec<f64>,
}
impl Encoder {
    pub fn new(bitpool: u8) -> Result<Self> {
        Ok(Self {
            codec: sbc::Encoder::new(bitpool)?,
            history: vec![0.; 60],
        })
    }
    pub fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>> {
        append(&mut self.history, frame);
        let mut out = Vec::with_capacity(460);
        let mut payload = Vec::with_capacity(264);
        for block in 0..5 {
            let mut input = [0; 256];
            for (i, bytes) in input.chunks_exact_mut(2).enumerate() {
                // Polyphase interpolation skips inserted zeros.
                let samples = self.history[..=60 + block * 32 + i / 4].iter().rev();
                let taps = TAPS.iter().skip(i % 4).step_by(4);
                bytes.copy_from_slice(&sample(samples.zip(taps).map(|(s, t)| s * t * 4.).sum()));
            }
            let encoded = self.codec.encode(&input)?;
            // One USRP tick is five SBC frames. At bitpool 40, send two
            // complete AOC packets (3+2) without cutting through an SBC frame.
            if payload.len() + encoded.len() > 264 {
                out.extend(voice(&payload));
                payload.clear();
            }
            payload.extend(encoded);
        }
        self.history.drain(..160);
        out.extend(voice(&payload));
        Ok(out)
    }
}

pub struct Decoder {
    codec: sbc::Decoder,
    history: Vec<f64>,
}
impl Decoder {
    pub fn new() -> Self {
        Self {
            codec: sbc::Decoder::new(),
            history: vec![0.; 240],
        }
    }
    // On any malformed packet the caller discards the whole stream state.
    pub fn decode(&mut self, mut data: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            !data.is_empty() && data.len() <= MAX,
            "invalid SBC payload length"
        );
        while !data.is_empty() {
            let (pcm, size) = self.codec.decode_prefix(data)?;
            append(&mut self.history, &pcm);
            data = &data[size..];
        }
        let out = self
            .history
            .windows(241)
            .step_by(4)
            .flat_map(|samples| sample(samples.iter().zip(TAPS.iter()).map(|(s, t)| s * t).sum()))
            .collect();
        self.history.drain(..self.history.len() - 240);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_escaped_and_oversized() {
        let mut parser = AocParser::default();
        let mut seen = vec![];
        let stream = [
            b"junk\x7e\x03\x7d\x5e\x7d\x5d\x7e\x01\x7d\x7e".as_slice(),
            &[0; MAX + 1],
            END,
        ]
        .concat();
        for b in stream {
            parser
                .feed(&[b], |c, p| {
                    seen.push((c, p.to_vec()));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(seen, [(3, vec![0x7e, 0x7d]), (1, END[2..10].to_vec())]);
        assert_eq!(
            voice(&[0x7d, 0x7e]),
            [0x7e, 0, 0x7d, 0x5d, 0x7d, 0x5e, 0x7e]
        );
    }
    #[test]
    fn sbc_roundtrip() -> Result<()> {
        let mut encoder = Encoder::new(18)?;
        let mut decoder = Decoder::new();
        let mut tone = SILENCE;
        for (i, b) in tone.chunks_exact_mut(2).enumerate() {
            b.copy_from_slice(&sample(8000. * (i as f64 * PI / 4.).sin()));
        }
        let mut last = Vec::new();
        for _ in 0..3 {
            let packet = encoder.encode(&tone)?;
            let mut payload = vec![];
            AocParser::default().feed(&packet, |code, body| {
                assert_eq!(code, 0);
                payload.extend_from_slice(body);
                Ok(())
            })?;
            assert_eq!(payload.len(), 220);
            assert!(payload
                .chunks_exact(44)
                .all(|p| p[..3] == [0x9c, 0x71, 0x12]));
            last = decoder.decode(&payload)?;
            assert_eq!(last.len(), 320);
        }
        assert!(last
            .chunks_exact(2)
            .any(|b| i16::from_le_bytes([b[0], b[1]]) > 1000));
        assert!(decoder.decode(&[0x9c, 0x71, 0x12, 0]).is_err());
        Ok(())
    }

    #[test]
    fn n7600_framing() -> Result<()> {
        let mut enc = Encoder::new(40)?;
        let mut dec = Decoder::new();
        let mut lengths = vec![];
        AocParser::default().feed(&enc.encode(&SILENCE)?, |code, body| {
            assert_eq!(code, 0);
            assert_eq!(body[..3], [0x9c, 0x71, 40]);
            lengths.push((body.len(), dec.decode(body)?.len()));
            Ok(())
        })?;
        assert_eq!(lengths, [(264, 192), (176, 128)]);
        // RX on firmware 147 has been observed grouping seven bitpool-18 frames.
        let f = sbc::Encoder::new(18)?.encode(&[0; 256])?;
        assert_eq!(dec.decode(&f.repeat(7))?.len(), 448);
        Ok(())
    }
}
