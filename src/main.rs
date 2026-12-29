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
use cli::Cli;
use config::StationConfig;
use std::process::ExitCode;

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

fn run() -> Result<()> {
    let args = Cli::parse();
    if let Some(command) = args.command {
        anyhow::ensure!(
            !args.check && args.probe.is_none(),
            "--check/--probe cannot be combined with a subcommand"
        );
        anyhow::ensure!(cfg!(target_os = "linux"), "蓝牙管理需要 Linux 和 BlueZ");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = rt.block_on(setup::run(command, &args.config));
        // A cancelled pairing prompt can still be waiting on a terminal read.
        rt.shutdown_background();
        return result;
    }
    let data = std::fs::read(&args.config).with_context(|| args.config.display().to_string())?;
    let cfg = std::str::from_utf8(&data)
        .context("configuration must be UTF-8")
        .and_then(StationConfig::parse)
        .context(InvalidConfig)
        .with_context(|| args.config.display().to_string())?;
    if args.check {
        let output = cfg.output();
        eprintln!(
            "Configuration OK: {:?}, RX={} TX={} TX enabled={} output_model={} {}bitpool={} prebuffer_ms={} lead_ms={}",
            cfg.mode,
            cfg.rx.address,
            output.address,
            cfg.tx_enabled,
            output.model.map_or("auto", model::Model::as_str),
            if output.model.is_none() { "(offline fallback) " } else { "" },
            output.bitpool(),
            output.prebuffer_ms(),
            cfg.lead_ms
        );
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
