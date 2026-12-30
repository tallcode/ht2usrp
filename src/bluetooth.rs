//! Classic Bluetooth sockets and read-only BlueZ name lookup.
use crate::config::RadioConfig;
use anyhow::{ensure, Result};
use socket2::Socket;
use std::io::{Read, Write};
use tokio::io::{unix::AsyncFd, Interest};
#[cfg(target_os = "linux")]
use {anyhow::Context, std::time::Duration, tokio::time::timeout};

#[cfg(target_os = "linux")]
const LIMIT: Duration = Duration::from_secs(20);

#[cfg(target_os = "linux")]
async fn bluez_name(address: &str, adapter: &str) -> Result<Option<String>> {
    let bus = zbus::Connection::system().await?;
    Ok(crate::bluez::inventory(&bus).await?.name(address, adapter))
}

pub async fn device_name(address: &str, adapter: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    match timeout(Duration::from_secs(2), bluez_name(address, adapter)).await {
        Ok(Ok(name)) => return name,
        Ok(Err(e)) => tracing::warn!("BlueZ name lookup {address} failed: {e}"),
        Err(_) => tracing::warn!("BlueZ name lookup {address} timed out"),
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (address, adapter);
    None
}

pub async fn channels(cfg: &RadioConfig) -> Result<(u8, u8)> {
    if cfg.control_channel != 0 && cfg.audio_channel != 0 {
        return Ok((cfg.control_channel, cfg.audio_channel));
    }
    #[cfg(target_os = "linux")]
    {
        use crate::config::bdaddr;
        let remote = bdaddr(&cfg.address)?;
        let local = if cfg.adapter.is_empty() {
            None
        } else {
            Some(bdaddr(&cfg.adapter)?)
        };
        let (control, audio) = timeout(LIMIT, async {
            let socket = linux::sdp(remote, local).await?;
            crate::sdp::discover(&socket, cfg.control_channel, cfg.audio_channel)
                .await
                .context("SDP service discovery")
        })
        .await
        .context("SDP timed out")??;
        tracing::info!("SDP {} control={control} audio={audio}", cfg.address);
        Ok((control, audio))
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("Bluetooth mode requires Linux with BlueZ")
}

// RFCOMM control and audio must remain on the selected adapter even if
// the USB controller disappears and Linux reroutes a connection attempt.
#[cfg(any(target_os = "linux", test))]
fn verify_binding(expected: Option<[u8; 6]>, actual: [u8; 6]) -> Result<()> {
    ensure!(
        actual != [0; 6] && expected.is_none_or(|address| address == actual),
        "RFCOMM connected through an unexpected local adapter"
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn rfcomm_requires_a_specific_consistent_local_adapter() {
    let rx = [1, 2, 3, 4, 5, 6];
    let tx = [1, 2, 3, 4, 5, 7];
    assert!(verify_binding(None, rx).is_ok());
    assert!(verify_binding(Some(rx), rx).is_ok());
    assert!(verify_binding(Some(rx), tx).is_err());
    assert!(verify_binding(None, [0; 6]).is_err());
}

pub struct Stream(AsyncFd<Socket>);
impl Stream {
    #[cfg(any(target_os = "linux", test))]
    fn new(socket: Socket) -> Result<Self> {
        // SAFETY: Stream exclusively owns this open socket until deregistration.
        Ok(Self(unsafe { AsyncFd::register(socket) }?))
    }
    pub async fn read(&self, buf: &mut [u8]) -> Result<usize> {
        let n = self
            .0
            .async_io(Interest::READABLE, |mut file| file.read(buf))
            .await?;
        ensure!(n != 0, "Bluetooth connection closed");
        Ok(n)
    }
    pub async fn write(&self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let n = self
                .0
                .async_io(Interest::WRITABLE, |mut file| file.write(bytes))
                .await?;
            ensure!(n != 0, "Bluetooth write returned zero");
            bytes = &bytes[n..];
        }
        Ok(())
    }

    // Voice output needs a fresh interlock check after every await and may
    // only commit its first-write transition once the kernel accepts bytes.
    pub fn try_write(&self, bytes: &[u8]) -> Result<Option<usize>> {
        match self
            .0
            .try_io(Interest::WRITABLE, |mut file| file.write(bytes))
        {
            Ok(0) => anyhow::bail!("Bluetooth write returned zero"),
            Ok(count) => Ok(Some(count)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn wait_writable(&self) -> Result<()> {
        // try_io will clear false-positive readiness on WouldBlock.
        self.0.writable().await?.retain_ready();
        Ok(())
    }
    #[cfg(test)]
    pub fn pair() -> (Self, Self) {
        use std::os::unix::net::UnixStream;
        let (a, b) = UnixStream::pair().unwrap();
        let wrap = |s: UnixStream| {
            s.set_nonblocking(true).unwrap();
            Self::new(Socket::from(s)).unwrap()
        };
        (wrap(a), wrap(b))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use socket2::{Domain, Protocol, SockAddr, SockAddrStorage, Socket, Type};
    use std::mem::size_of;

    // Linux bluetooth/rfcomm.h: sockaddr_rc, with zeroed trailing padding.
    #[repr(C)]
    struct Address {
        family: libc::sa_family_t,
        addr: [u8; 6],
        channel: u8,
    }
    fn address(addr: [u8; 6], channel: u8) -> SockAddr {
        let mut buf = SockAddrStorage::zeroed();
        // SAFETY: Address is the Linux sockaddr_rc layout and fits in storage.
        unsafe {
            let rc = buf.view_as::<Address>();
            rc.family = libc::AF_BLUETOOTH as _;
            rc.addr = addr;
            rc.channel = channel;
            SockAddr::new(buf, size_of::<Address>() as _)
        }
    }
    // Linux bluetooth/l2cap.h, BR/EDR (addr_type = 0), PSM 1 for SDP.
    #[repr(C)]
    struct L2Address {
        family: libc::sa_family_t,
        psm: u16,
        addr: [u8; 6],
        cid: u16,
        addr_type: u8,
    }
    fn l2(addr: [u8; 6], psm: u16) -> SockAddr {
        let mut buf = SockAddrStorage::zeroed();
        // SAFETY: L2Address has the kernel sockaddr_l2 layout, with cid,
        // addr_type and padding left zero in the backing storage.
        unsafe {
            let a = buf.view_as::<L2Address>();
            a.family = libc::AF_BLUETOOTH as _;
            a.psm = psm.to_le();
            a.addr = addr;
            SockAddr::new(buf, size_of::<L2Address>() as _)
        }
    }
    async fn open(
        kind: Type,
        proto: i32,
        remote: SockAddr,
        local: Option<SockAddr>,
    ) -> Result<Stream> {
        let socket = Socket::new(
            Domain::from(libc::AF_BLUETOOTH),
            kind,
            Some(Protocol::from(proto)),
        )
        .context("Cannot open Classic Bluetooth socket")?;
        socket.set_nonblocking(true)?;
        if let Some(addr) = local {
            socket
                .bind(&addr)
                .context("Cannot bind local Bluetooth adapter")?;
        }
        let result = socket.connect(&remote);
        let stream = Stream::new(socket)?;
        if let Err(e) = result {
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(e.into());
            }
            let _ready = timeout(LIMIT, stream.0.writable())
                .await
                .context("Bluetooth connect timeout")??;
            if let Some(e) = stream.0.get_ref().take_error()? {
                return Err(e.into());
            }
        }
        Ok(stream)
    }
    pub async fn sdp(remote: [u8; 6], local: Option<[u8; 6]>) -> Result<Stream> {
        open(
            Type::from(libc::SOCK_SEQPACKET),
            0,
            l2(remote, 1),
            local.map(|mac| l2(mac, 0)),
        )
        .await
        .context("SDP L2CAP")
    }
    pub async fn connect(
        remote: [u8; 6],
        local: Option<[u8; 6]>,
        channel: u8,
    ) -> Result<(Stream, [u8; 6])> {
        const RFCOMM: i32 = 3;
        let stream = open(
            Type::STREAM,
            RFCOMM,
            address(remote, channel),
            local.map(|mac| address(mac, 0)),
        )
        .await?;
        let socket = stream.0.get_ref();
        let bound = socket.local_addr()?;
        ensure!(
            bound.family() as i32 == libc::AF_BLUETOOTH
                && bound.len() as usize >= size_of::<Address>(),
            "invalid local RFCOMM address"
        );
        // SAFETY: family and minimum length checked, sockaddr_storage is aligned.
        let adapter = unsafe { (*bound.as_ptr().cast::<Address>()).addr };
        verify_binding(local, adapter)?;
        Ok((stream, adapter))
    }
}
#[cfg(target_os = "linux")]
pub use linux::connect;
#[cfg(not(target_os = "linux"))]
pub async fn connect(_: [u8; 6], _: Option<[u8; 6]>, _: u8) -> Result<(Stream, [u8; 6])> {
    anyhow::bail!("Bluetooth mode requires Linux with BlueZ")
}
