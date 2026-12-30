//! BlueZ control plane. The streaming sockets remain independent of D-Bus.
use crate::config::{bdaddr, RadioConfig, StationConfig};
use anyhow::{ensure, Context, Result};
use std::{collections::HashMap, time::Duration};
use tokio::time::{sleep, timeout};
use zbus::{
    fdo::{ManagedObjects, ObjectManagerProxy},
    zvariant::Value,
    Connection, Proxy,
};

pub const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";

pub async fn proxy<'a>(
    bus: &'a Connection,
    path: &'a str,
    interface: &'static str,
) -> Result<Proxy<'a>> {
    Ok(zbus::proxy::Builder::new(bus)
        .destination(BLUEZ)?
        .path(path)?
        .interface(interface)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?)
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub path: String,
    pub mac: String,
    pub name: String,
    pub powered: bool,
}
impl Adapter {
    pub fn id(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
    pub fn matches(&self, id: &str) -> bool {
        self.id() == id || self.mac.eq_ignore_ascii_case(id)
    }
}
impl std::fmt::Display for Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}  {}  {:?}  powered={}",
            self.id(),
            self.mac,
            self.name,
            self.powered
        )
    }
}

#[derive(Clone, Debug)]
pub struct BluezDeviceInfo {
    pub path: String,
    pub mac: String,
    pub name: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub blocked: bool,
    pub rssi: Option<i16>,
}
impl BluezDeviceInfo {
    pub fn on(&self, adapter: &Adapter) -> bool {
        self.path
            .rsplit_once('/')
            .is_some_and(|(parent, _)| parent == adapter.path)
    }
}
impl std::fmt::Display for BluezDeviceInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}  {:?}  paired={} trusted={} connected={}",
            self.mac, self.name, self.paired, self.trusted, self.connected
        )?;
        if self.blocked {
            write!(f, " BLOCKED")?;
        }
        if let Some(rssi) = self.rssi {
            write!(f, " RSSI={rssi} dBm")?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Inventory {
    pub adapters: Vec<Adapter>,
    pub devices: Vec<BluezDeviceInfo>,
}
impl Inventory {
    fn parse(objects: ManagedObjects) -> Self {
        let mut all = Self::default();
        for (path, interfaces) in objects {
            let is_adapter = interfaces.contains_key(ADAPTER);
            let Some(props) = interfaces.get(if is_adapter { ADAPTER } else { DEVICE }) else {
                continue;
            };
            let string = |key: &str| props.get(key).and_then(|v| <&str>::try_from(v).ok());
            let flag = |key: &str| {
                props
                    .get(key)
                    .and_then(|v| bool::try_from(v).ok())
                    .unwrap_or(false)
            };
            let Some(mac) = string("Address").filter(|s| bdaddr(s).is_ok()) else {
                continue;
            };
            let mac = mac.to_ascii_uppercase();
            let name = ["Name", "Alias"]
                .iter()
                .filter_map(|k| string(k))
                .map(|s| {
                    s.trim()
                        .chars()
                        .filter(|c| {
                            !c.is_control()
                                && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        })
                        .take(120)
                        .collect::<String>()
                })
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into());
            let path = path.to_string();
            if is_adapter {
                all.adapters.push(Adapter {
                    path,
                    mac,
                    name,
                    powered: flag("Powered"),
                });
            } else {
                all.devices.push(BluezDeviceInfo {
                    path,
                    mac,
                    name,
                    paired: flag("Paired"),
                    trusted: flag("Trusted"),
                    connected: flag("Connected"),
                    blocked: flag("Blocked"),
                    rssi: props.get("RSSI").and_then(|v| i16::try_from(v).ok()),
                });
            }
        }
        all.adapters.sort_by(|a, b| a.path.cmp(&b.path));
        all.devices.sort_by(|a, b| a.path.cmp(&b.path));
        all
    }
    #[cfg(any(target_os = "linux", test))]
    pub fn name(&self, address: &str, adapter: &str) -> Option<String> {
        self.devices
            .iter()
            .find(|d| {
                d.mac.eq_ignore_ascii_case(address)
                    && (adapter.is_empty()
                        || self.adapters.iter().any(|a| a.matches(adapter) && d.on(a)))
            })
            .map(|d| d.name.clone())
    }
    pub fn adapter(&self, id: Option<&str>) -> Result<&Adapter> {
        if let Some(id) = id {
            self.adapters
                .iter()
                .find(|a| a.matches(id))
                .with_context(|| format!("Bluetooth adapter {id} not found"))
        } else {
            ensure!(
                self.adapters.len() == 1,
                "Use --adapter to specify the local adapter MAC address or HCI identifier"
            );
            Ok(&self.adapters[0])
        }
    }
}

pub async fn inventory(bus: &Connection) -> Result<Inventory> {
    let objects = ObjectManagerProxy::builder(bus)
        .destination(BLUEZ)?
        .path("/")?
        .build()
        .await?
        .get_managed_objects()
        .await
        .context("Cannot list BlueZ devices. Check bluetooth.service and your permissions.")?;
    Ok(Inventory::parse(objects))
}

async fn verify(proxy: &Proxy<'_>, mac: &str) -> Result<()> {
    let current = proxy.get_property::<String>("Address").await?;
    ensure!(
        current.eq_ignore_ascii_case(mac),
        "Bluetooth device changed. Scan again."
    );
    Ok(())
}
pub async fn power(bus: &Connection, adapter: &Adapter) -> Result<()> {
    let p = proxy(bus, &adapter.path, ADAPTER).await?;
    // BlueZ can still be bringing up the controller after a cold boot.
    // Recheck identity and power before retrying. Never unblock rfkill here.
    let powered = async || -> Result<bool> {
        verify(&p, &adapter.mac).await?;
        p.get_property::<bool>("Powered")
            .await
            .with_context(|| format!("Cannot read {} power state", adapter.id()))
    };
    let mut retries = [250, 750].into_iter();
    loop {
        if powered().await? {
            return Ok(());
        }
        let result = p.set_property("Powered", true).await;
        // A successful setter alone does not establish that the same
        // controller is ready, especially after USB re-enumeration.
        if powered().await? {
            return Ok(());
        }
        let error = match result {
            Err(e) => anyhow::Error::from(e),
            Ok(()) => anyhow::anyhow!("BlueZ still reports Powered=false"),
        };
        let Some(delay_ms) = retries.next() else {
            return Err(error).with_context(|| format!(
                "BlueZ could not power on local adapter {} ({}). Check 'rfkill list bluetooth' and 'journalctl -u bluetooth -b' before pairing",
                adapter.id(), adapter.mac
            ));
        };
        tracing::warn!(adapter = adapter.id(), %error, delay_ms, "Local Bluetooth power-on failed, retrying");
        sleep(Duration::from_millis(delay_ms)).await;
    }
}

pub async fn device_proxy<'a>(
    bus: &'a Connection,
    adapter: &Adapter,
    device: &'a BluezDeviceInfo,
) -> Result<Proxy<'a>> {
    ensure!(
        device.on(adapter) && !device.blocked,
        "The device is blocked or belongs to a different adapter"
    );
    power(bus, adapter).await?;
    let proxy = proxy(bus, &device.path, DEVICE).await?;
    verify(&proxy, &device.mac).await?;
    ensure!(
        !proxy.get_property::<bool>("Blocked").await?,
        "BlueZ has blocked this device"
    );
    Ok(proxy)
}

/// Remove a stale bond only after the operator has confirmed this adapter
/// and device in the interactive repair command.
pub async fn remove_pairing(
    bus: &Connection,
    adapter: &Adapter,
    device: &BluezDeviceInfo,
) -> Result<()> {
    let radio = device_proxy(bus, adapter, device).await?;
    ensure!(
        radio.get_property::<bool>("Paired").await?,
        "The pairing record changed. Check the device again."
    );
    ensure!(
        !radio.get_property::<bool>("Connected").await?,
        "The radio is still connected. Stop the service and disconnect the radio first."
    );
    let controller = proxy(bus, &adapter.path, ADAPTER).await?;
    verify(&controller, &adapter.mac).await?;
    let path = zbus::zvariant::ObjectPath::try_from(device.path.as_str())?;
    controller
        .call::<_, _, ()>("RemoveDevice", &(path,))
        .await
        .context("Cannot remove the existing pairing")
}

pub async fn scan(
    bus: &Connection,
    adapter: &Adapter,
    duration: Duration,
) -> Result<Vec<BluezDeviceInfo>> {
    power(bus, adapter).await?;
    let p = proxy(bus, &adapter.path, ADAPTER).await?;
    let filter = HashMap::from([("Transport", Value::from("bredr"))]);
    p.call::<_, _, ()>("SetDiscoveryFilter", &(filter,))
        .await
        .context("Cannot select Classic Bluetooth. Verify that the adapter supports BR/EDR.")?;
    p.call::<_, _, ()>("StartDiscovery", &())
        .await
        .context("Cannot start Bluetooth discovery")?;
    eprintln!(
        "Scanning for Classic Bluetooth devices on {} for {} s...",
        adapter.id(),
        duration.as_secs()
    );
    sleep(duration).await;
    // Snapshot before StopDiscovery because RSSI disappears when scanning stops.
    let found = inventory(bus).await;
    p.call::<_, _, ()>("StopDiscovery", &())
        .await
        .context("Cannot stop Bluetooth discovery")?;
    let found = found?;
    ensure!(
        found
            .adapters
            .iter()
            .any(|a| a.path == adapter.path && a.mac == adapter.mac),
        "The Bluetooth adapter changed during discovery"
    );
    Ok(found
        .devices
        .into_iter()
        .filter(|d| d.on(adapter))
        .collect())
}

// Every bridge attempt starts with a fresh snapshot. Never retain hci indices
// across USB hotplug, or bind the other controller just because it booted first.
impl Inventory {
    fn for_radio(&self, radio: &RadioConfig) -> Result<&Adapter> {
        ensure!(!self.adapters.is_empty(), "BlueZ has no adapters yet");
        let explicit = !radio.adapter.is_empty();
        let mut matches = self.adapters.iter().filter(|a| {
            if explicit {
                a.mac.eq_ignore_ascii_case(&radio.adapter)
            } else {
                self.adapters.len() == 1
                    || self
                        .devices
                        .iter()
                        .any(|d| d.on(a) && d.paired && d.mac.eq_ignore_ascii_case(&radio.address))
            }
        });
        let Some(first) = matches.next() else {
            if explicit {
                anyhow::bail!("configured adapter {} not available", radio.adapter);
            }
            return Err(crate::failure::Inhibit::Pairing).context("no paired adapter found");
        };
        ensure!(
            matches.next().is_none(),
            "multiple matching adapters, set a unique local adapter MAC"
        );
        Ok(first)
    }

    /// Pure binding selection for both diagnostics and normal sessions. A
    /// diagnostic may inspect a known adapter without a loaded bond.
    pub fn resolve_adapters(&self, cfg: &StationConfig) -> Result<StationConfig> {
        let mut resolved = cfg.clone();
        let first_role = if resolved.tx.is_some() { "RX" } else { "RX/TX" };
        for (role, radio) in std::iter::once((first_role, &mut resolved.rx))
            .chain(resolved.tx.as_mut().map(|radio| ("TX", radio)))
        {
            let adapter = self
                .for_radio(radio)
                .with_context(|| format!("{role} {}", radio.address))?;
            radio.adapter.clone_from(&adapter.mac);
        }
        Ok(resolved)
    }
}

pub async fn resolve_probe(cfg: &StationConfig) -> Result<StationConfig> {
    // Preserve explicit diagnostic bindings even when D-Bus is unavailable.
    if !cfg.rx.adapter.is_empty() && !cfg.output().adapter.is_empty() {
        return Ok(cfg.clone());
    }
    let bus = Connection::system()
        .await
        .context("system D-Bus unavailable")?;
    inventory(&bus).await?.resolve_adapters(cfg)
}

/// Resolve radio bindings for one attempt without changing the saved config.
/// This can power on local controllers. Only interactive setup or pairing may
/// create a new bond or mark a device trusted.
pub async fn prepare(bus: &Connection, cfg: &StationConfig) -> Result<StationConfig> {
    let all = inventory(bus).await?;
    let resolved = all.resolve_adapters(cfg)?;
    // Setting Powered can race controller initialization and key loading.
    // Re-read actual state before either radio opens a socket.
    let current = if ensure_adapters_powered(bus, &all, &resolved).await? {
        inventory(bus).await?
    } else {
        all
    };
    verify_pairings(&current, &resolved)?;
    Ok(resolved)
}

/// Returns true when BlueZ's controller snapshot must be refreshed.
async fn ensure_adapters_powered(
    bus: &Connection,
    all: &Inventory,
    resolved: &StationConfig,
) -> Result<bool> {
    let mut powered = Vec::new();
    for (role, radio) in resolved.radios() {
        let adapter = all.adapter(Some(&radio.adapter))?;
        if !adapter.powered && !powered.contains(&adapter.mac) {
            tracing::info!(role, adapter = %adapter.mac, "powering on {}", adapter.id());
            power(bus, adapter)
                .await
                .with_context(|| format!("{role} adapter {}", adapter.mac))?;
            powered.push(adapter.mac.clone());
        }
    }
    Ok(!powered.is_empty())
}

fn verify_pairings(current: &Inventory, resolved: &StationConfig) -> Result<()> {
    for (role, radio) in resolved.radios() {
        let adapter = current.for_radio(radio)?;
        ensure!(
            adapter.powered,
            "{role} adapter {} is still off, check rfkill",
            adapter.mac
        );
        let device = current
            .devices
            .iter()
            .find(|device| device.on(adapter) && device.mac.eq_ignore_ascii_case(&radio.address));
        ensure!(
            !device.is_some_and(|device| device.blocked),
            "{role} {} blocked by BlueZ on {}",
            radio.address,
            adapter.mac
        );
        if !device.is_some_and(|device| device.paired) {
            return Err(crate::failure::Inhibit::Pairing).with_context(|| {
                format!(
                    "{role} {} pairing not loaded on {}",
                    radio.address, adapter.mac
                )
            });
        }
        tracing::info!(role, adapter = %adapter.mac, address = %radio.address, "adapter ready {} pairing record present", adapter.id());
    }
    Ok(())
}

pub async fn ready(cfg: &StationConfig) -> Result<StationConfig> {
    let bus = timeout(Duration::from_secs(3), Connection::system())
        .await
        .context("system D-Bus handshake timed out after 3s")?
        .context("system D-Bus unavailable before radio connection. Check dbus.service and the service account with 'systemctl show ht2usrp -p User -p DynamicUser'")?;
    tracing::debug!("Connected to the system D-Bus");
    prepare(&bus, cfg).await
}
