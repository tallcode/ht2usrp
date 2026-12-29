//! Standalone Bluetooth CLI operations. Only explicit repair can remove a bond.
use super::{rank_devices, SCAN};
use crate::{
    bluez::{self, BluezDeviceInfo, Inventory},
    cli::{Bluetooth, Input},
    config::{bdaddr, StationConfig},
    pairing,
};
use anyhow::{ensure, Context, Result};
use std::time::Duration;
use zbus::Connection;

pub(super) fn list(all: &Inventory, adapter: Option<&str>, mac: Option<&str>) -> Result<usize> {
    if adapter.is_some() {
        all.adapter(adapter)?;
    }
    let mut count = 0;
    for controller in &all.adapters {
        if adapter.is_some_and(|id| !controller.matches(id)) {
            continue;
        }
        for device in &all.devices {
            if device.on(controller)
                && mac.map_or(device.paired, |addr| device.mac.eq_ignore_ascii_case(addr))
            {
                println!("{} ({})  {device}", controller.id(), controller.mac);
                count += 1;
            }
        }
    }
    Ok(count)
}

pub(super) async fn manage(
    bus: &Connection,
    all: &Inventory,
    action: Bluetooth,
    input: &Input,
    station: Option<&StationConfig>,
) -> Result<()> {
    match action {
        Bluetooth::Adapters => {
            for controller in &all.adapters {
                println!("{controller}")
            }
        }
        Bluetooth::Devices { adapter } => {
            if list(all, adapter.as_deref(), None)? == 0 {
                println!("No paired devices.");
            }
        }
        Bluetooth::Info { address, adapter } => {
            bdaddr(&address)?;
            ensure!(
                list(all, adapter.as_deref(), Some(&address))? > 0,
                "BlueZ has no record of this device. Scan first."
            );
        }
        Bluetooth::Status => {
            let cfg = station.context("ht2usrp is not configured. Run sudo ht2usrp setup.")?;
            for (role, radio) in cfg.radios() {
                println!(
                    "{role} {}  adapter={}",
                    radio.address,
                    if radio.adapter.is_empty() {
                        "auto"
                    } else {
                        &radio.adapter
                    }
                );
                let id = (!radio.adapter.is_empty()).then_some(radio.adapter.as_str());
                if id.is_some() && all.adapter(id).is_err() {
                    println!("The configured Bluetooth adapter is offline.");
                } else if list(all, id, Some(&radio.address))? == 0 {
                    println!("BlueZ has no record of this device.");
                }
            }
        }
        Bluetooth::Scan { adapter, seconds } => {
            let controller = all.adapter(adapter.as_deref())?;
            let mut devices = bluez::scan(bus, controller, Duration::from_secs(seconds)).await?;
            rank_devices(&mut devices);
            if devices.is_empty() {
                println!("No devices found.");
            }
            for device in devices {
                println!("{}  {device}", controller.id());
            }
        }
        Bluetooth::Pair {
            address,
            adapter,
            repair,
        } => {
            bdaddr(&address)?;
            let controller = all.adapter(adapter.as_deref())?;
            let matching = |device: &&BluezDeviceInfo| {
                device.on(controller) && device.mac.eq_ignore_ascii_case(&address)
            };
            let mut cached = all.devices.iter().find(matching);
            if repair {
                let old = cached
                    .take()
                    .filter(|device| device.paired)
                    .context("No pairing found on this adapter. Try again without --repair.")?;
                eprintln!(
                    "{controller}\n{old}\nStop the service and put the radio in pairing mode.\n\
                     Removing the local pairing is permanent. If pairing fails, you must pair the radio again."
                );
                ensure!(
                    input
                        .confirm("Remove the pairing on the adapter shown above and scan again?")
                        .await?,
                    "Operation canceled. The existing pairing is unchanged."
                );
                bluez::remove_pairing(bus, controller, old).await?;
                eprintln!("Pairing removed. Scanning again...");
            }
            let discovered;
            let device = match cached {
                Some(device) => device,
                None => {
                    discovered = bluez::scan(bus, controller, SCAN).await?;
                    discovered
                        .iter()
                        .find(matching)
                        .context("Device not found. Make sure it is in pairing mode.")?
                }
            };
            ensure!(
                !repair || !device.paired,
                "The device still appears paired after scanning. Check its status in BlueZ."
            );
            eprintln!("{controller}\n{device}");
            ensure!(
                input.confirm("Pair and trust this device?").await?,
                "Operation canceled."
            );
            pairing::pair(bus, controller, device, input).await?;
        }
    }
    Ok(())
}
