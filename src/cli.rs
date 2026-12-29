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
    about = "VR-N7500 and VR-N7600 Bluetooth interface for ASL3 chan_usrp"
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
    /// 配对电台、测试连接并生成禁发配置。用 -c 指定输出文件
    Setup,
    /// Linux BlueZ 蓝牙管理
    #[command(subcommand)]
    Bluetooth(Bluetooth),
}

#[derive(Subcommand)]
pub enum Bluetooth {
    /// 列出本机控制器、MAC 和电源状态
    Adapters,
    /// 列出 BlueZ 已配对的设备
    Devices {
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
    },
    /// 扫描经典蓝牙，并列出所选控制器已知的设备
    Scan {
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
        #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u64).range(1..=120))]
        seconds: u64,
    },
    /// 配对并信任指定电台，未知设备会先扫描
    Pair {
        address: String,
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
        /// 确认后删除指定适配器的旧配对，重新扫描和配对
        #[arg(long)]
        repair: bool,
    },
    /// 查看该 MAC 在各控制器上的配对、信任与连接状态
    Info {
        address: String,
        #[arg(long, value_name = "MAC_OR_HCI")]
        adapter: Option<String>,
    },
    /// 查询配置中 RX、TX 的 BlueZ 状态，不占用电台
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
        let line = reader.next_line().await?.context("输入结束，已取消")?;
        let line = line.trim();
        if line.eq_ignore_ascii_case("q") {
            self.cancelled.store(true, Ordering::Relaxed);
            anyhow::bail!("已取消");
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
