//! Interactive commissioning and BlueZ management, separate from the long-lived bridge.
use crate::{
    bluez::{self, Adapter, BluezDeviceInfo, Inventory},
    cli::{Command, Input, DEFAULT_CONFIG},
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
const MODE_CHOICES: &str = "[1] Simplex (one radio)  [2] Duplex (separate RX and TX radios)";
const MODELS: [Model; 2] = [Model::VrN7500, Model::VrN7600];
const MODEL_CHOICES: &str = "[1] VR-N7500  [2] VR-N7600";

/// Check the destination before pairing. Only the default location belongs to
/// ht2usrp. A custom path must already have a directory chosen by the operator.
fn prepare_config_dir(path: &Path, default_path: &Path) -> Result<()> {
    use std::{
        fs,
        io::ErrorKind,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
    };

    ensure!(path.file_name().is_some(), "Invalid configuration path");
    let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(()); // A bare filename uses the current directory.
    };
    match fs::metadata(dir) {
        Ok(meta) => ensure!(meta.is_dir(), "{} is not a directory", dir.display()),
        Err(error) if error.kind() == ErrorKind::NotFound && path == default_path => {
            // A restrictive umask must not prevent the systemd dynamic user
            // from traversing the new directory. Never chmod an existing one.
            fs::DirBuilder::new()
                .mode(0o755)
                .create(dir)
                .with_context(|| {
                    format!("Cannot create configuration directory {}", dir.display())
                })?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
                .with_context(|| format!("Cannot set permissions on {}", dir.display()))?;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            anyhow::bail!(
                "Create the configuration directory {} before running setup",
                dir.display()
            )
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot access {}", dir.display()))
        }
    }
    Ok(())
}

pub async fn run(command: Command, path: &Path, station: Option<&StationConfig>) -> Result<()> {
    if matches!(command, Command::Setup) {
        prepare_config_dir(path, Path::new(DEFAULT_CONFIG))?;
    }
    let input = Input::new(tokio::io::stdin());
    let bus = timeout(
        Duration::from_secs(8),
        zbus::connection::Builder::system()?
            .method_timeout(Duration::from_secs(100))
            .build(),
    )
    .await
    .context("Timed out connecting to the system D-Bus")?
    .context("Cannot connect to the system D-Bus")?;
    let all = bluez::inventory(&bus).await?;
    ensure!(
        !all.adapters.is_empty(),
        "No Bluetooth adapters found. Check bluetooth.service, rfkill and the adapter drivers."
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
        eprintln!("Enter a number from 1 to {count} or q to quit.");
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
            &format!("Select the local Bluetooth adapter number for {role}"),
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
                "{role}  {mac}  GET_DEV_INFO identified {}. \
                 Future connections will use [model_map] for automatic detection.",
                model.label()
            );
            return Ok(None);
        }
        ModelDetection::Unknown => "could not identify the model",
        ModelDetection::Unsupported => "returned a product ID for a different model",
    };
    eprintln!(
        "{role}  {mac}  GET_DEV_INFO {reason}. Check the radio label and select the model.\n\
         Enter q to quit if your model is not listed."
    );
    let model = MODELS[choose(input, MODEL_CHOICES, MODELS.len()).await?];
    eprintln!("{role}  {mac}  Model set manually to {}.", model.label());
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
        eprintln!("\n{role} uses {adapter}\nIf the radio is not paired, put it in Bluetooth pairing mode.");
        input
            .line("Press Enter to start scanning when ready.")
            .await?;
        let mut devices = bluez::scan(bus, adapter, duration).await?;
        devices.retain(|device| {
            !device.blocked && exclude.is_none_or(|other| !device.mac.eq_ignore_ascii_case(other))
        });
        rank_devices(&mut devices);
        if devices.is_empty() {
            ensure!(
                input.confirm("No devices available. Scan again?").await?,
                "Operation canceled."
            );
            continue;
        }
        eprintln!("Scan results include cached devices. Verify the MAC address.");
        for (i, device) in devices.iter().enumerate() {
            eprintln!("  [{}] {device}", i + 1);
        }
        let n = choose(
            input,
            &format!(
                "Select the radio number for {role} or enter {} to scan again",
                devices.len() + 1
            ),
            devices.len() + 1,
        )
        .await?;
        let Some(device) = devices.get(n) else {
            continue;
        };
        eprintln!(
            "{role}  {} {:?}  via {} {}",
            device.mac,
            device.name,
            adapter.id(),
            adapter.mac
        );
        if !input.confirm("Pair and trust this radio?").await? {
            continue;
        }
        if let Err(e) = pairing::pair(bus, adapter, device, input).await {
            if input.cancelled() {
                return Err(e);
            }
            eprintln!("Pairing failed. {e:#}");
            if input.confirm("Scan again and select a radio?").await? {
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
        "ht2usrp setup  {}\n\
         Stop the ht2usrp service and disconnect other Bluetooth clients.\n\
         Select a fixed channel. Disable scanning, dual watch and audio relay.\n\
         Enter q to quit. Tests never transmit. Completed Bluetooth pairings are kept.",
        path.display()
    );
    let replacing = old.as_deref().is_some_and(needs_backup);
    if replacing {
        ensure!(
            input
                .confirm("Setup will back up the existing file before saving. \
                          Only [model_map] entries will carry over. All other settings will reset. Continue?")
                .await?,
            "Operation canceled. The existing configuration is unchanged."
        );
    }
    let duplex = choose(input, MODE_CHOICES, 2).await? == 1;
    for (i, adapter) in all.adapters.iter().enumerate() {
        eprintln!("  [{}] {adapter}", i + 1);
    }
    let role = if duplex { "RX" } else { "RX/TX" };
    let rx_adapter = controller(input, all, role).await?;
    let tx_adapter = if duplex {
        eprintln!("For duplex, TX can use the RX adapter or a separate adapter.");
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
    eprintln!(
        "Checking control and audio connections. \
         Once all links are up, setup will monitor them together for 5 seconds."
    );
    let detected = loop {
        match test(&cfg).await {
            Ok(models) => break models,
            Err(e) => {
                eprintln!(
                    "Connection test failed. No configuration saved.\n\
                     Check the radios, adapters and any other active connections.\n{e:#}"
                );
                if !input
                    .confirm("Retry the connections after fixing the problem?")
                    .await?
                {
                    return Err(e);
                }
            }
        }
    };
    eprintln!("Connection and status checks passed. Live calls and transmission were not tested.");
    rx.model = choose_model_override(input, role, &rx.radio_mac, detected.rx).await?;
    if let Some(radio) = &mut tx {
        radio.model = choose_model_override(input, "TX", &radio.radio_mac, detected.tx).await?;
    }
    let text = render(&rx, tx.as_ref(), &model_map)?;
    let final_cfg = StationConfig::parse(&text)?;
    ensure!(!final_cfg.tx_enabled, "Setup cannot enable transmission");
    eprintln!("\nFinal configuration (a manually selected model overrides [model_map])\n{text}");
    let verb = if replacing {
        "Back up and replace"
    } else {
        "Write"
    };
    if input
        .confirm(&format!("{verb} {}?", path.display()))
        .await?
    {
        save(path, &text, old.as_deref()).with_context(|| path.display().to_string())?;
        eprintln!(
            "Saved {} with TX disabled. Setup did not start the service.",
            path.display()
        );
    } else {
        eprintln!("No configuration saved.");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
