//! GAIA v1 over RFCOMM. Control and audio use different wire formats.
use tracing::warn;

pub(super) const INFO: u16 = 4;
pub(super) const REGISTER: u16 = 6;
pub(super) const EVENT: u16 = 9;
pub(super) const SETTINGS: u16 = 10;
pub(super) const CHANNEL: u16 = 13;
pub(super) const STATUS: u16 = 20;
pub(super) const REPLY: u16 = 0x8000;

pub(super) fn command(code: u16, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0xff, 1, 0, data.len() as u8, 0, 2];
    packet.extend(code.to_be_bytes());
    packet.extend(data);
    packet
}

#[derive(Default)]
pub(super) struct GaiaCodec {
    buffer: Vec<u8>,
    checksum_errors: u64,
}

impl GaiaCodec {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Consume at most one valid vendor-2 frame and retain any partial next frame.
    pub(super) fn decode(&mut self, role: &str) -> Option<(u16, Vec<u8>)> {
        const HEADER: usize = 8;
        while self.buffer.len() >= HEADER {
            if !self.buffer.starts_with(&[0xff, 1]) {
                let skip = self
                    .buffer
                    .windows(2)
                    .position(|p| p == [0xff, 1])
                    .unwrap_or(self.buffer.len() - 1);
                self.buffer.drain(..skip);
                continue;
            }
            let payload_end = HEADER + usize::from(self.buffer[3]);
            let checked = self.buffer[2] & 1 != 0;
            let size = payload_end + usize::from(checked);
            let frame = self.buffer.get(..size)?;
            // GAIA FLAG_CHECK is the XOR of all bytes from SOF through payload.
            // Including the check byte in this fold gives zero for a valid frame.
            if checked && frame.iter().fold(0, |xor, b| xor ^ b) != 0 {
                self.checksum_errors = self.checksum_errors.saturating_add(1);
                if self.checksum_errors.is_power_of_two() {
                    warn!(
                        role,
                        checksum_errors = self.checksum_errors,
                        "GAIA checksum mismatch, discarding frame"
                    );
                }
            } else if frame[4..6] == [0, 2] {
                let code = u16::from_be_bytes([frame[6], frame[7]]);
                let payload = frame[HEADER..payload_end].to_vec();
                self.buffer.drain(..size);
                return Some((code, payload));
            }
            self.buffer.drain(..size);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_checksum_drops_only_its_frame() {
        // Fixed vector, independent of the encoder. The XOR covers even the 0xff.
        let valid = [0xff, 1, 1, 3, 0, 2, 0, 9, 1, 0x80, 0x41, 0x37];
        let mut corrupt = valid;
        corrupt[9] ^= 0x40; // Flip TX without changing check byte.
        let mut codec = GaiaCodec::default();
        codec.feed(&corrupt);
        codec.feed(&valid[..11]);
        assert!(codec.decode("RX").is_none());
        assert_eq!(codec.checksum_errors, 1);
        codec.feed(&valid[11..]);
        codec.feed(&command(STATUS, &[]));
        assert_eq!(codec.decode("RX"), Some((EVENT, vec![1, 0x80, 0x41])));
        assert_eq!(codec.decode("RX"), Some((STATUS, vec![])));
        assert!(codec.decode("RX").is_none());
    }
}
