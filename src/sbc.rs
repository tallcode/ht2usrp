//! The 32 kHz mono subset of Bluetooth SBC used by BS AOC.
//!
//! Bluetooth SIG A2DP v1.0, §§12.6–12.8. Each direction owns its filter
//! history. The encoder emits 16 blocks of 8 subbands at a fixed bitpool.
//! A decoder can accept different bitpools, block counts and allocations.

use anyhow::{ensure, Result};
use std::{f64::consts::PI, sync::LazyLock};

// A2DP tables 12.23 and 12.24. The second half mirrors the first, except
// for the sign of the first coefficient of each 2M-sample phase.
const fn prototype<const N: usize>(half: &[f64]) -> [f64; N] {
    let mut taps = [0.; N];
    let mut i = 0;
    while i < N {
        taps[i] = if i <= N / 2 {
            half[i]
        } else if i % (N / 5) == 0 {
            -half[N - i]
        } else {
            half[N - i]
        };
        i += 1;
    }
    taps
}

#[rustfmt::skip]
const C4: [f64; 40] = prototype(&[
    0.,             5.36548976e-4,  1.49188357e-3,  2.73370904e-3,
    3.83720193e-3,  3.89205149e-3,  1.86581691e-3, -3.06012286e-3,
    1.09137620e-2,  2.04385087e-2,  2.88757392e-2,  3.21939290e-2,
    2.58767811e-2,  6.13245186e-3, -2.88217274e-2, -7.76463494e-2,
    1.35593274e-1,  1.94987841e-1,  2.46636662e-1,  2.81828203e-1,
    2.94315332e-1,
]);

#[rustfmt::skip]
const C8: [f64; 80] = prototype(&[
     0.,             1.56575398e-4,  3.43256425e-4,  5.54620202e-4,
     8.23919506e-4,  1.13992507e-3,  1.47640169e-3,  1.78371725e-3,
     2.01182542e-3,  2.10371989e-3,  1.99454554e-3,  1.61656283e-3,
     9.02154502e-4, -1.78805361e-4, -1.64973098e-3, -3.49717454e-3,
     5.65949473e-3,  8.02941163e-3,  1.04584443e-2,  1.27472335e-2,
     1.46525263e-2,  1.59045603e-2,  1.62208471e-2,  1.53184106e-2,
     1.29371806e-2,  8.85757540e-3,  2.92408442e-3, -4.91578024e-3,
    -1.46404076e-2, -2.61098752e-2, -3.90751381e-2, -5.31873032e-2,
     6.79989431e-2,  8.29847578e-2,  9.75753918e-2,  1.11196689e-1,
     1.23264548e-1,  1.33264415e-1,  1.40753505e-1,  1.45389847e-1,
     1.46955068e-1,
]);

fn cosine(band: usize, phase: f64, bands: usize) -> f64 {
    ((band as f64 + 0.5) * phase * PI / bands as f64).cos()
}

static ANALYSIS: LazyLock<[[f64; 16]; 8]> =
    LazyLock::new(|| std::array::from_fn(|b| std::array::from_fn(|k| cosine(b, k as f64 - 4., 8))));

fn synthesis<const P: usize, const B: usize>() -> [[f64; B]; P] {
    std::array::from_fn(|k| std::array::from_fn(|b| cosine(b, (k + B / 2) as f64, B)))
}
static SYNTHESIS4: LazyLock<[[f64; 4]; 8]> = LazyLock::new(synthesis);
static SYNTHESIS8: LazyLock<[[f64; 8]; 16]> = LazyLock::new(synthesis);

// The CRC covers format, bitpool and all scale factors, not the audio bits.
fn crc(frame: &[u8], header_len: usize) -> u8 {
    let mut c = 0x0fu8;
    for byte in frame[1..3].iter().chain(&frame[4..header_len]) {
        c ^= byte;
        for _ in 0..8 {
            c = (c << 1) ^ if c & 0x80 == 0 { 0 } else { 0x1d };
        }
    }
    c
}

fn allocation(scales: &[u8], pool: usize, snr: bool) -> Result<[u8; 8]> {
    // A2DP tables 12.21 and 12.22, 32 kHz column.
    let offsets: &[i8] = if scales.len() == 4 {
        &[-2, 0, 0, 1]
    } else {
        &[-3, 0, 0, 0, 0, 0, 1, 2]
    };
    let mut need = [0i8; 8];
    for (i, &scale) in scales.iter().enumerate() {
        need[i] = if snr {
            scale as i8
        } else if scale == 0 {
            -5
        } else {
            let loudness = scale as i8 - offsets[i];
            if loudness > 0 {
                loudness / 2
            } else {
                loudness
            }
        };
    }
    // Lower the threshold one slice at a time until the next slice
    // would overspend. Bringing up a silent band initially costs two bits.
    let need = &need[..scales.len()];
    let mut bits = [0u8; 8];
    let mut remaining = pool;
    for threshold in (-21..=15).rev() {
        let mut next = [0; 8];
        let mut total = 0;
        for (i, &priority) in need.iter().enumerate() {
            let width = priority - threshold;
            if width >= 2 {
                next[i] = width.min(16) as u8;
                total += next[i] as usize;
            }
        }
        if total <= pool {
            bits = next;
            remaining = pool - total;
            if remaining == 0 {
                return Ok(bits);
            }
            continue;
        }
        for (i, &priority) in need.iter().enumerate() {
            if remaining == 0 {
                break;
            }
            if (2..16).contains(&bits[i]) {
                bits[i] += 1;
                remaining -= 1;
            } else if priority == threshold + 2 && remaining >= 2 {
                bits[i] = 2;
                remaining -= 2;
            }
        }
        for width in &mut bits[..need.len()] {
            if remaining == 0 {
                break;
            }
            if *width < 16 {
                *width += 1;
                remaining -= 1;
            }
        }
        break;
    }
    ensure!(remaining == 0, "invalid SBC bit allocation");
    Ok(bits)
}

fn amplitude(scale: u8) -> f64 {
    (2u32 << scale) as f64
}

pub struct Encoder {
    history: [f64; 80],
    bitpool: u8,
}
impl Encoder {
    pub fn new(bitpool: u8) -> Result<Self> {
        ensure!((2..=128).contains(&bitpool), "invalid SBC bitpool");
        Ok(Self {
            history: [0.; 80],
            bitpool,
        })
    }

    fn analyze(&mut self, samples: &[u8]) -> [f64; 8] {
        self.history.copy_within(..72, 8);
        for (slot, sample) in self.history[..8]
            .iter_mut()
            .zip(samples.chunks_exact(2).rev())
        {
            *slot = i16::from_le_bytes([sample[0], sample[1]]) as f64;
        }
        let mut phases = [0.; 16];
        for (i, (&v, &tap)) in self.history.iter().zip(&C8).enumerate() {
            phases[i % 16] += tap * v;
        }
        ANALYSIS.map(|row| row.iter().zip(&phases).map(|(a, b)| a * b).sum())
    }

    pub fn encode(&mut self, pcm: &[u8; 256]) -> Result<Vec<u8>> {
        let mut blocks = [[0.; 8]; 16];
        let mut scales = [0u8; 8];
        for (block, samples) in blocks.iter_mut().zip(pcm.chunks_exact(16)) {
            *block = self.analyze(samples);
            for (scale, v) in scales.iter_mut().zip(block) {
                while *scale < 15 && v.abs() > amplitude(*scale) {
                    *scale += 1;
                }
            }
        }
        let mut frame = vec![0; 8 + 2 * self.bitpool as usize];
        frame[..3].copy_from_slice(&[0x9c, 0x71, self.bitpool]);
        for (byte, pair) in frame[4..8].iter_mut().zip(scales.chunks_exact(2)) {
            *byte = (pair[0] << 4) | pair[1];
        }
        frame[3] = crc(&frame, 8);
        let bits = allocation(&scales, self.bitpool as usize, false)?;
        let mut pos = 64;
        for block in blocks {
            for ((x, scale), width) in block.into_iter().zip(scales).zip(bits) {
                let levels = (1u32 << width) - 1;
                let normalized = (x / amplitude(scale)).clamp(-1., 1.);
                let value = ((normalized + 1.) * levels as f64 * 0.5) as u32;
                for shift in (0..width).rev() {
                    frame[pos / 8] |= (((value >> shift) & 1) as u8) << (7 - pos % 8);
                    pos += 1;
                }
            }
        }
        Ok(frame)
    }
}

pub struct Decoder {
    history: [f64; 160],
    bands: Option<usize>,
}
impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}
impl Decoder {
    pub fn new() -> Self {
        Self {
            history: [0.; 160],
            bands: None,
        }
    }

    fn synthesize<const B: usize>(
        &mut self,
        samples: &[f64; 8],
        matrix: &[[f64; B]],
        taps: &[f64],
        pcm: &mut Vec<u8>,
    ) {
        // Each block contributes 2B matrix outputs. Alternate the two halves
        // on successive lags instead of materializing the interleaved vector.
        self.history.copy_within(..18 * B, 2 * B);
        for (slot, row) in self.history.iter_mut().zip(matrix) {
            *slot = row.iter().zip(samples).map(|(a, b)| a * b).sum();
        }
        for i in 0..B {
            let mut sum = 0.;
            for lag in 0..10 {
                let j = (2 * lag + lag % 2) * B + i;
                sum += self.history[j] * taps[lag * B + i];
            }
            pcm.extend_from_slice(&((sum * -(B as f64)).round() as i16).to_le_bytes());
        }
    }

    /// Decode the first complete frame and report how many input bytes it spans.
    /// A single AOC payload may contain several frames of different sizes.
    pub fn decode_prefix(&mut self, data: &[u8]) -> Result<(Vec<u8>, usize)> {
        ensure!(data.len() >= 4 && data[0] == 0x9c, "invalid SBC syncword");
        let fmt = data[1];
        ensure!(
            fmt & 0xcc == 0x40,
            "expected 32 kHz mono SBC, got {fmt:02x}"
        );
        let bands = if fmt & 1 == 0 { 4 } else { 8 };
        ensure!(
            self.bands.is_none_or(|n| n == bands),
            "SBC subbands changed"
        );
        let blocks = 4 * (1 + ((fmt >> 4) & 3) as usize);
        let pool = data[2] as usize;
        ensure!((2..=16 * bands).contains(&pool), "invalid SBC bitpool");
        let header = 4 + bands / 2;
        let size = header + (blocks * pool).div_ceil(8);
        ensure!(data.len() >= size, "incomplete SBC frame");
        let frame = &data[..size];
        ensure!(crc(frame, header) == frame[3], "SBC CRC mismatch");
        let mut scales = [0u8; 8];
        for (pair, &byte) in scales.chunks_exact_mut(2).zip(&frame[4..header]) {
            pair[0] = byte >> 4;
            pair[1] = byte & 15;
        }
        let bits = allocation(&scales[..bands], pool, fmt & 2 != 0)?;
        self.bands = Some(bands);
        let mut pcm = Vec::with_capacity(2 * blocks * bands);
        let mut pos = 8 * header;
        for _ in 0..blocks {
            let mut samples = [0.; 8];
            for ((x, scale), width) in samples.iter_mut().zip(scales).zip(bits) {
                if width == 0 {
                    continue;
                }
                let mut q = 0u32;
                for _ in 0..width {
                    q = (q << 1) | ((frame[pos / 8] >> (7 - pos % 8)) & 1) as u32;
                    pos += 1;
                }
                let levels = (1u32 << width) - 1;
                *x = amplitude(scale) * ((2 * q + 1) as f64 / levels as f64 - 1.);
            }
            if bands == 8 {
                self.synthesize(&samples, &*SYNTHESIS8, &C8, &mut pcm);
            } else {
                self.synthesize(&samples, &*SYNTHESIS4, &C4, &mut pcm);
            }
        }
        Ok((pcm, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated with libsbc 2.0 from one 16000-count impulse followed by
    // 127 zero samples. The test itself does not link a reference library.
    const IMPULSE18: [u8; 44] = [
        0x9c, 0x71, 0x12, 0xb7, 0xaa, 0xba, 0xab, 0xaa, 0x76, 0xdb, 0x5d, 0xb6, 0xd8, 0x6d, 0xb6,
        0x53, 0x89, 0xe4, 0x4d, 0x92, 0xb3, 0x57, 0x6d, 0xb5, 0xdb, 0x6d, 0x76, 0xdb, 0x5d, 0xb6,
        0xd7, 0x6d, 0xb5, 0xdb, 0x6d, 0x76, 0xdb, 0x5d, 0xb6, 0xd7, 0x6d, 0xb5, 0xdb, 0x6d,
    ];
    const IMPULSE40: [u8; 88] = [
        0x9c, 0x71, 0x28, 0x3b, 0xaa, 0xba, 0xab, 0xaa, 0x80, 0xf7, 0xbd, 0xef, 0x77, 0x80, 0xf7,
        0xbd, 0xef, 0x77, 0x8a, 0xf7, 0x3a, 0x10, 0x76, 0x9c, 0x98, 0x51, 0x4e, 0xa5, 0xf6, 0xc3,
        0x17, 0x38, 0x90, 0x51, 0x97, 0x1e, 0xf0, 0x2a, 0x86, 0xf7, 0x3a, 0x10, 0x77, 0x7b, 0x07,
        0xba, 0x0f, 0x77, 0x80, 0xf7, 0xbd, 0xef, 0x77, 0x7e, 0xf7, 0xbd, 0xef, 0x77, 0x7e, 0xf7,
        0xbd, 0xef, 0x77, 0x7e, 0xf7, 0xbd, 0xef, 0x77, 0x7e, 0xf7, 0xbd, 0xef, 0x77, 0x7e, 0xf7,
        0xbd, 0xef, 0x77, 0x7e, 0xf7, 0xbd, 0xef, 0x77, 0x7e, 0xf7, 0xbd, 0xef, 0x77,
    ];
    // 4 bands, SNR allocation, 12 blocks, 13 bits/block and four pad bits.
    // libsbc 2.0 input sample at index i: (7013*i + 371) % 60001 - 30000.
    const FOUR_BANDS: [u8; 26] = [
        0x9c, 0x62, 0x0d, 0xd0, 0xed, 0xcc, 0x7b, 0xab, 0xdd, 0x5c, 0xca, 0xf8, 0x53, 0x93, 0x45,
        0xe6, 0x24, 0x0b, 0xc1, 0xbc, 0xd2, 0x74, 0x6b, 0x14, 0x7d, 0x10,
    ];

    // Allow a few LSBs of difference from the fixed-point synthesis filter.
    fn assert_samples(pcm: &[u8], start: usize, expected: &[i16]) {
        for (i, &value) in expected.iter().enumerate() {
            let j = 2 * (i + start);
            let sample = i16::from_le_bytes([pcm[j], pcm[j + 1]]);
            assert!(
                sample.abs_diff(value) <= 8,
                "sample {}: {sample} vs {value}",
                i + start
            );
        }
    }

    #[test]
    fn reference_impulses() -> Result<()> {
        let mut pcm = [0; 256];
        pcm[..2].copy_from_slice(&16000i16.to_le_bytes());
        assert_eq!(Encoder::new(18)?.encode(&pcm)?, IMPULSE18);
        assert_eq!(Encoder::new(40)?.encode(&pcm)?, IMPULSE40);
        let (decoded, consumed) = Decoder::new().decode_prefix(&IMPULSE18)?;
        assert_eq!(consumed, IMPULSE18.len());
        assert_samples(
            &decoded,
            69,
            &[-998, 2156, -1722, 2971, 12451, 2925, -3448, 1724, -39, -443],
        );
        let (decoded, consumed) = Decoder::new().decode_prefix(&IMPULSE40)?;
        assert_eq!(consumed, IMPULSE40.len());
        assert_samples(
            &decoded,
            69,
            &[91, -191, -109, -174, 16267, 26, 21, 146, -255, 78],
        );
        Ok(())
    }

    #[test]
    fn variable_bitpool_and_short_four_band_frames() -> Result<()> {
        let mut dec = Decoder::new();
        let (first, consumed) = dec.decode_prefix(&FOUR_BANDS)?;
        assert_eq!(consumed, FOUR_BANDS.len());
        assert_eq!(first.len(), 96);
        assert_samples(
            &first,
            36,
            &[
                874, -32321, -20299, -17011, -8824, -4744, 10119, 12704, 19029, 23063, -23510,
                -23582,
            ],
        );
        assert!(dec.decode_prefix(&IMPULSE18).is_err());
        let mut dec = Decoder::new();
        for pool in 2..=128 {
            let frame = Encoder::new(pool)?.encode(&[0; 256])?;
            assert_eq!(frame.len(), 8 + 2 * pool as usize);
            assert_eq!(dec.decode_prefix(&frame)?, (vec![0; 256], frame.len()));
        }
        Ok(())
    }

    #[test]
    fn malformed_frames_cannot_poison_filter_history() -> Result<()> {
        let mut dec = Decoder::new();
        for len in 0..IMPULSE18.len() {
            assert!(dec.decode_prefix(&IMPULSE18[..len]).is_err());
        }
        for i in 0..8 {
            let mut bad = IMPULSE18;
            bad[i] ^= 0x80;
            assert!(dec.decode_prefix(&bad).is_err());
        }
        for bitpool in [0, 1, 129, 255] {
            assert!(Encoder::new(bitpool).is_err());
        }
        assert_eq!(
            dec.decode_prefix(&IMPULSE18)?,
            Decoder::new().decode_prefix(&IMPULSE18)?
        );
        Ok(())
    }

    #[test]
    fn prefix_consumes_exactly_one_frame() -> Result<()> {
        let input = [IMPULSE18.as_slice(), &IMPULSE40, &IMPULSE18[..3]].concat();
        let mut consecutive = Decoder::new();
        let mut separate = Decoder::new();
        let mut rest = input.as_slice();
        for frame in [IMPULSE18.as_slice(), &IMPULSE40] {
            let (pcm, size) = consecutive.decode_prefix(rest)?;
            assert_eq!(size, frame.len());
            assert_eq!(pcm, separate.decode_prefix(frame)?.0);
            rest = &rest[size..];
        }
        assert_eq!(rest, &IMPULSE18[..3]);
        assert!(consecutive.decode_prefix(rest).is_err());
        Ok(())
    }
}
