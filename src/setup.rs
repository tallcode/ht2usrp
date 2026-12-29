//! Interactive commissioning and BlueZ management, separate from the long-lived bridge.
use crate::{
    bluez::{self, Adapter, BluezDeviceInfo, Inventory},
    cli::{Command, Input},
    config::{
        file::{needs_backup, previous, previous_model_map, render, save, RadioSelection},
        StationConfig,
    },
    model::{Model, ModelDetection},
    pairing,
    radio::DetectedModels,
};
use anyhow::{ensure, Context, Result};
use std::{path::Path, time::Duration};
use tokio::time::timeout;
use zbus::Connection;

mod management;

const SCAN: Duration = Duration::from_secs(12);
const MODELS: [Model; 2] = [Model::VrN7500, Model::VrN7600];
const MODEL_CHOICES: &str = "[1] VR-N7500  [2] VR-N7600";

pub async fn run(command: Command, path: &Path, station: Option<&StationConfig>) -> Result<()> {
    let input = Input::new(tokio::io::stdin());
    let bus = timeout(
        Duration::from_secs(8),
        zbus::connection::Builder::system()?
            .method_timeout(Duration::from_secs(100))
            .build(),
    )
    .await
    .context("连接系统 D-Bus 超时")?
    .context("无法连接系统 D-Bus")?;
    let all = bluez::inventory(&bus).await?;
    ensure!(
        !all.adapters.is_empty(),
        "未发现蓝牙适配器，请检查 bluetooth.service、rfkill 和驱动"
    );
    match command {
        Command::Setup => wizard(&bus, &all, &input, path, SCAN, crate::runtime::test_links).await,
        Command::Bluetooth(action) => management::manage(&bus, &all, action, &input, station).await,
    }
}

fn rank_devices(devices: &mut [BluezDeviceInfo]) {
    devices.sort_by(|left, right| {
        right
            .rssi
            .cmp(&left.rssi)
            .then_with(|| left.mac.cmp(&right.mac))
    });
}

async fn choose(input: &Input, label: &str, count: usize) -> Result<usize> {
    loop {
        if let Ok(n) = input.line(label).await?.parse::<usize>() {
            if (1..=count).contains(&n) {
                return Ok(n - 1);
            }
        }
        eprintln!("请输入 1–{count} 的编号或 q 退出");
    }
}

async fn controller<'adapter>(
    input: &Input,
    all: &'adapter Inventory,
    role: &str,
) -> Result<&'adapter Adapter> {
    let n = if all.adapters.len() == 1 {
        0
    } else {
        choose(
            input,
            &format!("选择 {role} 本机蓝牙适配器编号"),
            all.adapters.len(),
        )
        .await?
    };
    Ok(&all.adapters[n])
}

async fn choose_model_override(
    input: &Input,
    role: &str,
    mac: &str,
    detected: ModelDetection,
) -> Result<Option<Model>> {
    let reason = match detected {
        ModelDetection::Identified(model) => {
            eprintln!(
                "{role}  {mac}  GET_DEV_INFO 识别为 {}，后续连接继续使用 [model_map] 自动识别。",
                model.label()
            );
            return Ok(None);
        }
        ModelDetection::Unknown => "未能识别型号",
        ModelDetection::Unsupported => "返回了其他产品的编号",
    };
    eprintln!("{role}  {mac}  GET_DEV_INFO {reason}。请核对机身型号后手动选择。若机型不在列表中，请输入 q 退出。");
    let model = MODELS[choose(input, MODEL_CHOICES, MODELS.len()).await?];
    eprintln!("{role}  {mac}  手动指定为 {}", model.label());
    Ok(Some(model))
}

async fn select_radio(
    bus: &Connection,
    input: &Input,
    role: &str,
    adapter: &Adapter,
    exclude: Option<&str>,
    duration: Duration,
) -> Result<RadioSelection> {
    loop {
        eprintln!("\n{role} 使用 {adapter}\n未配对的 VR-N7600 可双击 P0 进入配对模式。");
        input.line("准备好后按回车开始扫描").await?;
        let mut devices = bluez::scan(bus, adapter, duration).await?;
        devices.retain(|device| {
            !device.blocked && exclude.is_none_or(|other| !device.mac.eq_ignore_ascii_case(other))
        });
        rank_devices(&mut devices);
        if devices.is_empty() {
            ensure!(input.confirm("没有可选设备，重新扫描？").await?, "已取消");
            continue;
        }
        eprintln!("扫描结果和已知设备（含缓存，请核对 MAC）");
        for (i, device) in devices.iter().enumerate() {
            eprintln!("  [{}] {device}", i + 1);
        }
        let n = choose(
            input,
            &format!("选择 {role} 电台编号，{} 重新扫描", devices.len() + 1),
            devices.len() + 1,
        )
        .await?;
        let Some(device) = devices.get(n) else {
            continue;
        };
        eprintln!(
            "{role}  {} {:?}  ← {} {}",
            device.mac,
            device.name,
            adapter.id(),
            adapter.mac
        );
        if !input.confirm("确认选择并配对、信任此电台？").await? {
            continue;
        }
        if let Err(e) = pairing::pair(bus, adapter, device, input).await {
            if input.cancelled() {
                return Err(e);
            }
            eprintln!("配对失败 {e:#}");
            if input.confirm("重新扫描并选择？").await? {
                continue;
            }
            return Err(e);
        }
        return Ok(RadioSelection {
            adapter_mac: adapter.mac.clone(),
            radio_mac: device.mac.clone(),
            model: None,
        });
    }
}

async fn wizard(
    bus: &Connection,
    all: &Inventory,
    input: &Input,
    path: &Path,
    duration: Duration,
    test: impl AsyncFn(&StationConfig) -> Result<DetectedModels>,
) -> Result<()> {
    let old = previous(path).with_context(|| path.display().to_string())?;
    let model_map =
        previous_model_map(old.as_deref()).with_context(|| path.display().to_string())?;
    eprintln!(
        "ht2usrp 配置向导  ·  {}\n\
         请先停止 ht2usrp 服务，断开手机和 HTCommander，选择固定信道，关闭扫描、双守候和音频中继。\n\
         输入 q 退出。测试禁发，已完成的蓝牙配对会保留。",
        path.display()
    );
    let replacing = old.as_deref().is_some_and(needs_backup);
    if replacing {
        ensure!(
            input
                .confirm("已有配置。仅保留 [model_map] 的映射值，其余配置将重新生成，保存前备份原文件。继续？")
                .await?,
            "已取消，原配置未修改"
        );
    }
    let duplex = choose(input, "[1] 单工（一台收发）  [2] 双工（独立 RX、TX）", 2).await? == 1;
    for (i, adapter) in all.adapters.iter().enumerate() {
        eprintln!("  [{}] {adapter}", i + 1);
    }
    let role = if duplex { "RX" } else { "RX/TX" };
    let rx_adapter = controller(input, all, role).await?;
    let tx_adapter = if duplex {
        eprintln!("双工可选同一适配器，也可给 TX 选择独立适配器。");
        Some(controller(input, all, "TX").await?)
    } else {
        None
    };
    let mut rx = select_radio(bus, input, role, rx_adapter, None, duration).await?;
    let mut tx = if let Some(tx_adapter) = tx_adapter {
        Some(select_radio(bus, input, "TX", tx_adapter, Some(&rx.radio_mac), duration).await?)
    } else {
        None
    };
    let cfg = StationConfig::parse(&render(&rx, tx.as_ref(), &model_map)?)?;
    eprintln!("正在验证控制和音频连接，全部连通后同时观察 5 秒…");
    let detected = loop {
        match test(&cfg).await {
            Ok(models) => break models,
            Err(e) => {
                eprintln!("连接测试失败，未写配置。请检查电台、适配器及连接占用。\n{e:#}");
                if !input.confirm("修复后重试连接？").await? {
                    return Err(e);
                }
            }
        }
    };
    eprintln!("连接和状态检查通过，未测试实际通话或发射。");
    rx.model = choose_model_override(input, role, &rx.radio_mac, detected.rx).await?;
    if let Some(radio) = &mut tx {
        radio.model = choose_model_override(input, "TX", &radio.radio_mac, detected.tx).await?;
    }
    let text = render(&rx, tx.as_ref(), &model_map)?;
    let final_cfg = StationConfig::parse(&text)?;
    ensure!(!final_cfg.tx_enabled, "向导禁止启用发射");
    eprintln!("\n最终配置（手动指定的 model 优先于 [model_map]）\n{text}");
    let verb = if replacing {
        "备份并替换"
    } else {
        "写入"
    };
    if input
        .confirm(&format!("确认{verb} {}？", path.display()))
        .await?
    {
        save(path, &text, old.as_deref()).with_context(|| path.display().to_string())?;
        eprintln!("已保存 {}，发射已禁用，服务未自动启动。", path.display());
    } else {
        eprintln!("未写入配置。");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
