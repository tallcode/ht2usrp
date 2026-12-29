//! Command-line options and terminal input shared by setup and the BlueZ agent.
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader, Lines},
    sync::Mutex,
};

pub const DEFAULT_CONFIG: &str = "/etc/ht2usrp/config.toml";

#[derive(Parser)]
#[command(
    version = option_env!("HT2USRP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    about = "Bluetooth radio bridge for ASL3 chan_usrp"
)]
pub struct Cli {
    #[arg(short, long, global = true, help = format!("Configuration file [default: {DEFAULT_CONFIG}]"))]
    pub config: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Validate TOML only, without hardware access
    #[arg(long, conflicts_with = "probe")]
    pub check: bool,
    /// Read-only Bluetooth diagnostics, without USRP or PTT
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub probe: Option<u64>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Pair radios, test connections and save a receive-only configuration. Use -c for a custom path
    Setup,
    /// Manage Bluetooth devices with BlueZ on Linux
    #[command(subcommand)]
    Bluetooth(Bluetooth),
}

#[derive(Subcommand)]
pub enum Bluetooth {
    /// List local adapters, MAC addresses and power states
    Adapters,
    /// List devices paired with BlueZ
    Devices {
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
    },
    /// Scan for Classic Bluetooth devices and list devices known to the selected adapter
    Scan {
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
        #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u64).range(1..=120))]
        seconds: u64,
    },
    /// Pair and trust a radio, scanning first if the device is unknown
    Pair {
        address: String,
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
        /// Confirm removal of the pairing on this adapter, then scan and pair again
        #[arg(long)]
        repair: bool,
    },
    /// Show pairing, trust and connection status for a MAC address on each adapter
    Info {
        address: String,
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
    },
    /// Query BlueZ for the configured radios without connecting to them
    Status,
}

type Reader = Lines<BufReader<Box<dyn AsyncRead + Send + Unpin>>>;
#[derive(Clone)]
pub struct Input {
    reader: Arc<Mutex<Reader>>,
    // D-Bus converts a local exit into a generic pairing failure. Keep the
    // operator's decision visible after the agent callback has returned.
    cancelled: Arc<AtomicBool>,
}
impl Input {
    pub fn new(reader: impl AsyncRead + Send + Unpin + 'static) -> Self {
        let reader: Box<dyn AsyncRead + Send + Unpin> = Box::new(reader);
        Self {
            reader: Arc::new(Mutex::new(BufReader::new(reader).lines())),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
    pub async fn line(&self, prompt: &str) -> Result<String> {
        let mut reader = self.reader.lock().await;
        eprint!("{prompt} ");
        let line = reader
            .next_line()
            .await?
            .context("Input ended. Operation canceled.")?;
        let line = line.trim();
        if line.eq_ignore_ascii_case("q") {
            self.cancelled.store(true, Ordering::Relaxed);
            anyhow::bail!("Operation canceled.");
        }
        Ok(line.to_owned())
    }
    pub async fn confirm(&self, prompt: &str) -> Result<bool> {
        let answer = self.line(&format!("{prompt} [y/N]")).await?;
        Ok(matches!(
            answer.to_ascii_lowercase().as_str(),
            "y" | "yes" | "是"
        ))
    }
}
