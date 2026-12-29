//! One system libsbc context per radio audio stream. The Rust side checks the
//! BS AOC wire format, then passes exactly one frame per call to libsbc.

use anyhow::{bail, ensure, Result};
use std::{
    ffi::{c_int, c_ulong, c_void},
    mem::MaybeUninit,
};

// Public sbc_t layout from <sbc/sbc.h>. The private filter state is owned
// by libsbc. Keep this handle private, non-cloneable and local to its stream.
#[repr(C)]
struct Context {
    flags: c_ulong,
    frequency: u8,
    blocks: u8,
    subbands: u8,
    mode: u8,
    allocation: u8,
    bitpool: u8,
    endian: u8,
    private: *mut c_void,
    allocation_base: *mut c_void,
}

// Both functions return input bytes consumed. The C API uses ssize_t for
// the encoder's output count, but size_t for the decoder's output count.
unsafe extern "C" {
    fn sbc_init(ctx: *mut Context, flags: c_ulong) -> c_int;
    fn sbc_finish(ctx: *mut Context);
    fn sbc_encode(
        ctx: *mut Context,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_len: usize,
        written: *mut isize,
    ) -> isize;
    fn sbc_decode(
        ctx: *mut Context,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_len: usize,
        written: *mut usize,
    ) -> isize;
}

impl Context {
    fn new() -> Result<Self> {
        let mut storage = MaybeUninit::<Self>::uninit();
        // SAFETY: storage is aligned and writable for a complete sbc_t.
        let status = unsafe { sbc_init(storage.as_mut_ptr(), 0) };
        ensure!(status == 0, "libsbc initialization failed ({status})");
        // SAFETY: successful sbc_init initializes all fields. Its private
        // pointers refer to native allocations independent of this address.
        let mut ctx = unsafe { storage.assume_init() };
        ctx.endian = 0; // SBC_LE: the resampler uses little-endian i16 PCM.
        Ok(ctx)
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: every Context is initialized once and uniquely owns its state.
        unsafe { sbc_finish(self) };
    }
}

pub struct Encoder {
    ctx: Context,
}

impl Encoder {
    pub fn new(bitpool: u8) -> Result<Self> {
        ensure!((2..=128).contains(&bitpool), "invalid SBC bitpool");
        let mut ctx = Context::new()?;
        ctx.frequency = 1; // SBC_FREQ_32000
        ctx.blocks = 3; // SBC_BLK_16
        ctx.subbands = 1; // SBC_SB_8
        ctx.mode = 0; // SBC_MODE_MONO
        ctx.allocation = 0; // SBC_AM_LOUDNESS
        ctx.bitpool = bitpool;
        Ok(Self { ctx })
    }

    pub fn encode(&mut self, pcm: &[u8; 256]) -> Result<Vec<u8>> {
        let bitpool = self.ctx.bitpool;
        let mut frame = vec![0u8; 8 + 2 * usize::from(bitpool)];
        let mut written = 0;
        // SAFETY: the context is exclusive. The disjoint buffers and output
        // count live through this synchronous call and have the stated sizes.
        let consumed = unsafe {
            sbc_encode(
                &mut self.ctx,
                pcm.as_ptr().cast(),
                pcm.len(),
                frame.as_mut_ptr().cast(),
                frame.len(),
                &mut written,
            )
        };
        ensure!(
            consumed == pcm.len() as isize && written == frame.len() as isize,
            "libsbc encode failed (consumed={consumed}, written={written})"
        );
        ensure!(
            frame[..3] == [0x9c, 0x71, bitpool],
            "unexpected SBC encoder profile"
        );
        Ok(frame)
    }
}

#[derive(Default)]
pub struct Decoder {
    ctx: Option<Context>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// A single AOC payload may contain several frames with different block
    /// counts or bitpools. Measure each one from its own header.
    pub fn decode_prefix(&mut self, data: &[u8]) -> Result<(Vec<u8>, usize)> {
        ensure!(data.len() >= 4 && data[0] == 0x9c, "invalid SBC syncword");
        let fmt = data[1];
        ensure!(
            fmt & 0xcc == 0x40,
            "expected 32 kHz mono SBC, got {fmt:02x}"
        );
        let bands = if fmt & 1 == 0 { 4 } else { 8 };
        let blocks = 4 * (1 + usize::from((fmt >> 4) & 3));
        let pool = usize::from(data[2]);
        ensure!((2..=16 * bands).contains(&pool), "invalid SBC bitpool");
        let size = 4 + bands / 2 + (blocks * pool).div_ceil(8);
        ensure!(data.len() >= size, "incomplete SBC frame");

        // libsbc can initialize its filter even on a bad first CRC. Restore
        // the handle only after a complete decode. Errors drop the state.
        let mut ctx = match self.ctx.take() {
            Some(ctx) => {
                ensure!(ctx.subbands == fmt & 1, "SBC subbands changed");
                ctx
            }
            None => Context::new()?,
        };
        let mut pcm = vec![0u8; 2 * blocks * bands];
        let mut written = 0;
        // SAFETY: size was checked against data.len(). The exclusively owned
        // state and output are valid throughout the call. No pointers escape.
        let consumed = unsafe {
            sbc_decode(
                &mut ctx,
                data.as_ptr().cast(),
                size,
                pcm.as_mut_ptr().cast(),
                pcm.len(),
                &mut written,
            )
        };
        if consumed == -3 {
            bail!("SBC CRC mismatch");
        }
        ensure!(
            consumed == size as isize && written == pcm.len(),
            "libsbc decode failed (consumed={consumed}, written={written})"
        );
        self.ctx = Some(ctx);
        Ok((pcm, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated with libsbc 2.0 from one 16000-count impulse followed by
    // 127 zero samples. These vectors also pin the radio wire format.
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
    fn changing_block_count_with_the_same_bitpool_keeps_frame_boundaries() -> Result<()> {
        // Both are 8-band mono silence at bitpool 2. Only the block count
        // and its CRC differ. A cached frame length would truncate the PCM.
        let short = [0x9c, 0x41, 2, 0x07, 0, 0, 0, 0, 0x55];
        let long = [0x9c, 0x71, 2, 0x3b, 0, 0, 0, 0, 0x55, 0x55, 0x55, 0x55];
        let packet = [short.as_slice(), &long, &short].concat();
        let mut rest = packet.as_slice();
        let mut dec = Decoder::new();
        for (bytes, pcm_bytes) in [(9, 64), (12, 256), (9, 64)] {
            let (pcm, used) = dec.decode_prefix(rest)?;
            assert_eq!(used, bytes);
            assert_eq!(pcm, vec![0; pcm_bytes]);
            rest = &rest[used..];
        }
        assert!(rest.is_empty());
        Ok(())
    }

    #[test]
    fn failed_first_crc_does_not_pin_the_decoder_to_four_bands() -> Result<()> {
        let mut dec = Decoder::new();
        let mut bad = FOUR_BANDS;
        bad[3] ^= 1;
        let error = dec.decode_prefix(&bad).unwrap_err();
        assert_eq!(error.to_string(), "SBC CRC mismatch");
        assert!(dec.ctx.is_none());
        assert_eq!(
            dec.decode_prefix(&IMPULSE18)?,
            Decoder::new().decode_prefix(&IMPULSE18)?
        );
        Ok(())
    }

    #[test]
    fn interleaved_streams_have_independent_filter_state() -> Result<()> {
        let mut a = Encoder::new(18)?;
        let mut b = Encoder::new(40)?;
        let mut rx_a = Decoder::new();
        let mut rx_b = Decoder::new();
        let mut expected = Decoder::new();
        for _ in 0..8 {
            let voice = a.encode(&[0x21; 256])?;
            let silence = b.encode(&[0; 256])?;
            assert_eq!(rx_b.decode_prefix(&silence)?, (vec![0; 256], 88));
            assert_eq!(rx_a.decode_prefix(&voice)?, expected.decode_prefix(&voice)?);
        }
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
