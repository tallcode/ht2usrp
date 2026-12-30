//! Classic Bluetooth audio and control bridge for an ASL3 USRP channel.
//!
//! [`setup`] manages pairing and creates a validated [`config::StationConfig`].
//! [`runtime`] owns connection attempts and IO. [`radio`] tracks GAIA state
//! while [`bridge`] decides when audio can cross the USRP boundary.

mod audio;
mod bluetooth;
mod bluez;
mod bridge;
mod cli;
mod config;
mod failure;
mod model;
mod pairing;
mod radio;
mod runtime;
mod sbc;
#[cfg(any(target_os = "linux", test))]
mod sdp;
mod service;
mod setup;

use anyhow::{Context, Result};
use clap::Parser;
use cli::{Bluetooth, Cli, Command, DEFAULT_CONFIG};
use config::StationConfig;
use std::{path::Path, process::ExitCode};

fn init_logging() {
    use tracing_subscriber::{
        filter::{LevelFilter, Targets},
        prelude::*,
    };
    let level = match std::env::var("HT2USRP_LOG") {
        Ok(value) => value.parse().unwrap_or_else(|_| {
            eprintln!("Invalid HT2USRP_LOG, using info");
            LevelFilter::INFO
        }),
        Err(_) => LevelFilter::INFO,
    };
    let output = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .without_time()
        .with_target(false);
    // Never enable D-Bus dependency traces while a pairing PIN is in flight.
    tracing_subscriber::registry()
        .with(Targets::new().with_target("ht2usrp", level))
        .with(output)
        .init();
}

#[derive(Debug)]
struct InvalidConfig;
impl std::fmt::Display for InvalidConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid configuration")
    }
}

/// A fresh installation is a clean stop for the bridge. Explicit checks,
/// probes and status queries must report that there is no station to use.
fn read_station(args: &Cli, path: &Path) -> Result<Option<StationConfig>> {
    let contents = config::file::load(path)
        .context(InvalidConfig)
        .with_context(|| path.display().to_string())?;
    if contents.is_none() && args.config.is_some() {
        anyhow::bail!("Configuration file not found ({})", path.display());
    }
    let station = config::file::parse_station(contents.as_deref().unwrap_or_default())
        .context(InvalidConfig)
        .with_context(|| path.display().to_string())?;
    if station.is_none() {
        let instruction = if path == Path::new(DEFAULT_CONFIG) {
            "Run sudo ht2usrp setup to configure the station."
        } else {
            "Run sudo ht2usrp setup with -c and the same configuration path."
        };
        let hint = format!(
            "ht2usrp is not configured ({}). {instruction}\nExamples are available in /usr/share/doc/ht2usrp/examples/",
            path.display()
        );
        if args.check || args.probe.is_some() || args.command.is_some() {
            return Err(anyhow::anyhow!(hint)).context(InvalidConfig);
        }
        eprintln!("{hint}");
    }
    Ok(station)
}

fn run() -> Result<()> {
    let args = Cli::parse();
    anyhow::ensure!(
        args.command.is_none() || (!args.check && args.probe.is_none()),
        "--check/--probe cannot be combined with a subcommand"
    );
    let path = args.config.as_deref().unwrap_or(Path::new(DEFAULT_CONFIG));
    let station = match &args.command {
        None | Some(Command::Bluetooth(Bluetooth::Status)) => read_station(&args, path)?,
        _ => None,
    };
    if let Some(command) = args.command {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "Bluetooth management requires Linux and BlueZ"
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = rt.block_on(setup::run(command, path, station.as_ref()));
        // A cancelled pairing prompt can still be waiting on a terminal read.
        rt.shutdown_background();
        return result;
    }
    let Some(cfg) = station else {
        return Ok(());
    };
    if args.check {
        let output = cfg.output();
        eprintln!(
            "Configuration OK: {:?}, RX={} TX={} TX enabled={} output_model={} {}bitpool={} prebuffer_ms={} lead_ms={} expected_tx_hz={} watchdog_ms={} max_tx_seconds={}",
            cfg.mode,
            cfg.rx.address,
            output.address,
            cfg.tx_enabled,
            output.model.map_or("auto", model::Model::as_str),
            if output.model.is_none() { "(offline fallback) " } else { "" },
            output.bitpool(),
            output.prebuffer_ms(),
            cfg.lead_ms,
            cfg.expected_tx_hz,
            cfg.watchdog_ms,
            cfg.max_tx_seconds
        );
        if cfg.tx_enabled && cfg.expected_tx_hz == 0 {
            eprintln!("Warning: TX is enabled without a frequency comparison. Set expected_tx_hz to the verified transmit frequency in Hz.");
        }
        for (id, model) in cfg.model_map.entries() {
            eprintln!("model_map {id} = {}", model.as_str());
        }
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(runtime::run(&cfg, args.probe))
}

fn main() -> ExitCode {
    init_logging();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ht2usrp: {e:#}");
            // EX_CONFIG is excluded from systemd's crash-restart policy.
            ExitCode::from(if e.is::<InvalidConfig>() { 78 } else { 2 })
        }
    }
}
