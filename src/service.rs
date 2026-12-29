//! systemd notifications from the same Tokio thread that drives the bridge.
#[cfg(target_os = "linux")]
use std::os::unix::{ffi::OsStrExt, net::SocketAddr};
use std::{ffi::OsStr, os::unix::net::UnixDatagram, time::Duration};
use tokio::time::{interval, MissedTickBehavior};

fn notify(path: &OsStr, message: &str) -> std::io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    #[cfg(target_os = "linux")]
    if let Some(name) = path.as_bytes().strip_prefix(b"@") {
        use std::os::linux::net::SocketAddrExt;
        socket.send_to_addr(message.as_bytes(), &SocketAddr::from_abstract_name(name)?)?;
        return Ok(());
    }
    socket.send_to(message.as_bytes(), std::path::Path::new(path))?;
    Ok(())
}

pub fn status(message: &str) {
    if let Some(path) = std::env::var_os("NOTIFY_SOCKET") {
        let _ = notify(
            &path,
            &format!("STATUS={}", message.lines().next().unwrap_or("")),
        );
    }
}

fn period(usec: Option<&str>, pid: Option<&str>) -> Option<Duration> {
    if let Some(pid) = pid {
        if pid.parse::<u32>().ok()? != std::process::id() {
            return None;
        }
    }
    let micros = usec?.parse::<u64>().ok()?;
    (micros > 0).then(|| Duration::from_micros((micros / 3).max(1)))
}

async fn heartbeat(path: &OsStr, every: Duration) {
    let mut timer = interval(every);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut warned = false;
    loop {
        timer.tick().await;
        match notify(path, "WATCHDOG=1") {
            Err(e) if !warned => {
                tracing::warn!("systemd watchdog notify failed: {e}");
                warned = true;
            }
            Ok(()) => warned = false,
            _ => {}
        }
    }
}

pub async fn watchdog() {
    if let (Some(path), Some(every)) = (
        std::env::var_os("NOTIFY_SOCKET"),
        period(
            std::env::var("WATCHDOG_USEC").ok().as_deref(),
            std::env::var("WATCHDOG_PID").ok().as_deref(),
        ),
    ) {
        heartbeat(&path, every).await;
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn notifies_only_our_watchdog_during_long_waits() -> anyhow::Result<()> {
        assert_eq!(
            period(Some("30000000"), Some(&std::process::id().to_string())),
            Some(Duration::from_secs(10))
        );
        assert_eq!(period(Some("30000000"), Some("0")), None);
        assert_eq!(period(Some("0"), None), None);
        let dir = tempfile::tempdir_in("/tmp")?;
        let path = dir.path().join("notify");
        let receiver = UnixDatagram::bind(&path)?;
        receiver.set_nonblocking(true)?;
        let check = async {
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut buf = [0; 64];
                let count = receiver.recv(&mut buf)?;
                assert_eq!(&buf[..count], b"WATCHDOG=1");
                tokio::time::sleep(Duration::from_secs(9)).await;
            }
            anyhow::Ok(())
        };
        tokio::select! {
            _ = heartbeat(path.as_os_str(), Duration::from_secs(10)) => unreachable!(),
            result = check => result?,
        }
        Ok(())
    }
}
