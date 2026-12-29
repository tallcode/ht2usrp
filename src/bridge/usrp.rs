//! Local ASL USRP transport. A header-only packet releases COS.
mod reorder;
mod resync;
pub(super) mod sequence;
use crate::{
    audio::{Frame, SILENCE},
    config::StationConfig,
};
use anyhow::Result;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use tracing::{error, info};
const HEADER: usize = 32;
const BATCH_LIMIT: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub seq: u32,
    /// None is an explicit unkey, including when no PCM is buffered.
    pub voice: Option<Frame>,
}

pub fn encode(seq: u32, frame: Option<&Frame>) -> Vec<u8> {
    let mut out = vec![0; HEADER];
    out[..4].copy_from_slice(b"USRP");
    out[4..8].copy_from_slice(&seq.to_be_bytes());
    // Even silent PCM can open chan_usrp COS. Idle is a header only.
    if let Some(pcm) = frame {
        out[15] = 1;
        out.extend(pcm);
    }
    out
}
pub fn decode(packet: &[u8]) -> Option<Packet> {
    if !(HEADER..=HEADER + 320).contains(&packet.len())
        || !packet.starts_with(b"USRP")
        || packet[20..24] != [0; 4]
    {
        return None;
    }
    let seq = u32::from_be_bytes(packet[4..8].try_into().ok()?);
    let key = u32::from_be_bytes(packet[12..16].try_into().ok()?);
    let pcm = &packet[HEADER..];
    match key {
        0 if pcm.is_empty() => Some(Packet { seq, voice: None }),
        1 if !pcm.is_empty() && pcm.len().is_multiple_of(2) => {
            let mut frame = SILENCE;
            frame[..pcm.len()].copy_from_slice(pcm);
            Some(Packet {
                seq,
                voice: Some(frame),
            })
        }
        _ => None,
    }
}

pub struct Usrp {
    socket: UdpSocket,
    peer: SocketAddr,
    seq: u32,
    pub(super) keyed: bool,
}
impl Usrp {
    pub fn downlink(&self) -> Result<Downlink> {
        Ok(Downlink {
            socket: self.socket.try_clone()?,
            peer: self.peer,
            rejected: 0,
            batch: Vec::new(),
        })
    }

    pub fn open(cfg: &StationConfig) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, cfg.listen_port))?;
        socket.set_nonblocking(true)?;
        let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.asl_port));
        info!(
            "USRP listening on {}, peer {peer}, mode={:?} tx_enabled={}",
            socket.local_addr()?,
            cfg.mode,
            cfg.tx_enabled
        );
        Ok(Self {
            socket,
            peer,
            seq: 0,
            keyed: false,
        })
    }
    pub fn send(&mut self, frame: Option<&crate::audio::Frame>) -> Result<()> {
        self.socket.send_to(&encode(self.seq, frame), self.peer)?;
        self.seq = self.seq.wrapping_add(1);
        self.keyed = frame.is_some();
        Ok(())
    }
}
impl Drop for Usrp {
    fn drop(&mut self) {
        if self.keyed {
            if let Err(e) = self.send(None) {
                error!("Unable to release USRP COS: {e}");
            }
        }
    }
}

pub struct Downlink {
    socket: UdpSocket,
    peer: SocketAddr,
    pub(super) rejected: u64,
    batch: Vec<Packet>,
}
impl Downlink {
    /// Bound per-tick UDP work so a flood cannot starve Bluetooth processing.
    pub fn receive(&mut self, mut accept: impl FnMut(Packet)) -> Result<()> {
        let mut buf = [0; 4096];
        self.batch.clear();
        for _ in 0..BATCH_LIMIT {
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) if from == self.peer => match decode(&buf[..n]) {
                    Some(packet) => self.batch.push(packet),
                    None => self.rejected += 1,
                },
                Ok(_) => self.rejected += 1,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        reorder::nearby(&mut self.batch);
        self.batch.drain(..).for_each(&mut accept);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VOICE: Frame = [23; 320];
    #[test]
    fn usrp_wire_and_invalid_packets() {
        let seq = 0x01020304;
        let full = encode(seq, Some(&VOICE));
        assert_eq!(&full[..16], b"USRP\x01\x02\x03\x04\0\0\0\0\0\0\0\x01");
        assert_eq!(
            decode(&full),
            Some(Packet {
                seq,
                voice: Some(VOICE)
            })
        );
        let mut padded = SILENCE;
        padded[..2].fill(23);
        assert_eq!(
            decode(&full[..34]),
            Some(Packet {
                seq,
                voice: Some(padded)
            })
        );
        let end = encode(0, None);
        assert_eq!(end.len(), 32);
        assert_eq!(
            decode(&end),
            Some(Packet {
                seq: 0,
                voice: None
            })
        );
        let mut text = full.clone();
        text[23] = 2;
        for bad in [
            &[0; 32][..],
            &full[..32],
            &full[..33],
            &text,
            &[end, VOICE.to_vec()].concat(),
            &[full.clone(), vec![1, 2]].concat(),
        ] {
            assert!(decode(bad).is_none());
        }
    }
}
