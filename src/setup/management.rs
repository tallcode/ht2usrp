//! Standalone Bluetooth CLI operations. Only explicit repair can remove a bond.
use super::{rank_devices, SCAN};
use crate::{
    bluez::{self, BluezDeviceInfo, Inventory},
    cli::{Bluetooth, Input},
    config::{bdaddr, StationConfig},
    pairing,
};
use anyhow::{ensure, Context, Result};
use std::{fs, path::Path, time::Duration};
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
    path: &Path,
) -> Result<()> {
    match action {
        Bluetooth::Adapters => {
            for controller in &all.adapters {
                println!("{controller}")
            }
        }
        Bluetooth::Devices { adapter } => {
            if list(all, adapter.as_deref(), None)? == 0 {
                println!("没有已配对设备");
            }
        }
        Bluetooth::Info { address, adapter } => {
            bdaddr(&address)?;
            ensure!(
                list(all, adapter.as_deref(), Some(&address))? > 0,
                "BlueZ 未记录该设备，请先扫描"
            );
        }
        Bluetooth::Status => {
            let cfg = StationConfig::parse(
                &fs::read_to_string(path).with_context(|| path.display().to_string())?,
            )?;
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
                    println!("配置的蓝牙适配器不在线");
                } else if list(all, id, Some(&radio.address))? == 0 {
                    println!("BlueZ 未记录该设备");
                }
            }
        }
        Bluetooth::Scan { adapter, seconds } => {
            let controller = all.adapter(adapter.as_deref())?;
            let mut devices = bluez::scan(bus, controller, Duration::from_secs(seconds)).await?;
            rank_devices(&mut devices);
            if devices.is_empty() {
                println!("未发现设备");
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
                    .context("此适配器没有该电台的配对记录，请去掉 --repair 直接配对")?;
                eprintln!("{controller}\n{old}\n请先停止服务，将电台置于配对模式。删除本机旧配对后无法回退，即使重新配对失败也需要重新建立配对。");
                ensure!(
                    input
                        .confirm("确认删除上述适配器上的旧配对并重新扫描？")
                        .await?,
                    "已取消，旧配对未删除"
                );
                bluez::remove_pairing(bus, controller, old).await?;
                eprintln!("已删除旧配对，正在重新扫描…");
            }
            let discovered;
            let device = match cached {
                Some(device) => device,
                None => {
                    discovered = bluez::scan(bus, controller, SCAN).await?;
                    discovered
                        .iter()
                        .find(matching)
                        .context("未发现该设备，请确认其已进入配对模式")?
                }
            };
            ensure!(
                !repair || !device.paired,
                "扫描后仍发现旧配对，请重新检查 BlueZ 状态"
            );
            eprintln!("{controller}\n{device}");
            ensure!(input.confirm("确认配对并信任此设备？").await?, "已取消");
            pairing::pair(bus, controller, device, input).await?;
        }
    }
    Ok(())
}
