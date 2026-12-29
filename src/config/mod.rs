//! TOML schema, model-specific audio defaults and cross-radio validation.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;

pub mod file;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Simplex,
    Duplex,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cos {
    #[default]
    Audio,
    Sq,
    InRx,
    Both,
}

pub use crate::model::Model;
use crate::model::{ModelDetection, ModelMap};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadioConfig {
    pub address: String,
    pub model: Option<Model>,
    tx_bitpool: Option<u8>,
    tx_prebuffer_ms: Option<u64>,

    #[serde(default)]
    pub adapter: String,
    #[serde(default)]
    pub control_channel: u8,
    #[serde(default)]
    pub audio_channel: u8,
}

/// Convert a nonzero MAC in display order to the byte order of Linux `bdaddr_t`.
pub fn bdaddr(address: &str) -> Result<[u8; 6]> {
    let mut bytes = [0; 6];
    let mut parts = address.split(':');
    for byte in bytes.iter_mut().rev() {
        let part = parts.next().unwrap_or("");
        ensure!(
            part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Bluetooth MAC {address:?}"
        );
        *byte = u8::from_str_radix(part, 16)?;
    }
    ensure!(
        parts.next().is_none() && bytes != [0; 6],
        "invalid Bluetooth MAC {address:?}"
    );
    Ok(bytes)
}

impl RadioConfig {
    /// Apply only this radio's own readback to a session-local config.
    /// An explicit profile or individual audio overrides always win.
    pub fn apply_profile(&mut self, detected: ModelDetection) {
        if let ModelDetection::Identified(model) = detected {
            self.model.get_or_insert(model);
        }
    }

    // During offline validation and for unidentified radios, use legacy
    // defaults. The session fills a missing model from GAIA before playout.
    pub fn bitpool(&self) -> u8 {
        self.tx_bitpool
            .unwrap_or(if self.model == Some(Model::VrN7600) {
                40
            } else {
                18
            })
    }
    pub fn prebuffer_ms(&self) -> u64 {
        self.tx_prebuffer_ms
            .unwrap_or(if self.model == Some(Model::VrN7600) {
                300
            } else {
                0
            })
    }

    fn validate(&self) -> Result<()> {
        bdaddr(&self.address)?;
        ensure!(
            matches!(self.bitpool(), 18 | 40),
            "tx_bitpool must be 18 or 40"
        );
        ensure!(
            self.prebuffer_ms() <= 300 && self.prebuffer_ms().is_multiple_of(20),
            "tx_prebuffer_ms must be a multiple of 20 in 0..300"
        );

        if !self.adapter.is_empty() {
            bdaddr(&self.adapter)?;
        }
        ensure!(
            self.control_channel <= 30 && self.audio_channel <= 30,
            "RFCOMM channels must be 0..30"
        );
        ensure!(
            self.control_channel == 0 || self.control_channel != self.audio_channel,
            "RFCOMM channels must differ"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationConfig {
    pub mode: Mode,
    #[serde(default)]
    pub model_map: ModelMap,
    pub rx: RadioConfig,
    pub tx: Option<RadioConfig>,
    #[serde(default)]
    pub tx_enabled: bool,
    #[serde(default)]
    pub expected_tx_hz: u32,
    #[serde(default)]
    pub cos: Cos,
    #[serde(default = "listen_port")]
    pub listen_port: u16,
    #[serde(default = "asl_port")]
    pub asl_port: u16,
    #[serde(default = "lead_ms")]
    pub lead_ms: u64,
    #[serde(default = "watchdog_ms")]
    pub watchdog_ms: u64,
    #[serde(default = "max_tx_seconds")]
    pub max_tx_seconds: u64,
}
fn listen_port() -> u16 {
    34001
}
fn asl_port() -> u16 {
    32001
}
fn lead_ms() -> u64 {
    100
}
fn watchdog_ms() -> u64 {
    400
}
fn max_tx_seconds() -> u64 {
    180
}

impl StationConfig {
    /// Enumerate physical radios exactly once, including the shared simplex radio.
    pub fn radios(&self) -> impl Iterator<Item = (&'static str, &RadioConfig)> {
        let role = if self.tx.is_some() { "RX" } else { "RX/TX" };
        std::iter::once((role, &self.rx)).chain(self.tx.as_ref().map(|radio| ("TX", radio)))
    }

    /// The shared radio in simplex or the dedicated TX radio in duplex.
    pub fn output(&self) -> &RadioConfig {
        self.tx.as_ref().unwrap_or(&self.rx)
    }

    /// Validate local settings without opening Bluetooth or UDP sockets.
    pub fn parse(data: &str) -> Result<Self> {
        let s: Self = toml::from_str(data)?;
        s.rx.validate().context("[rx]")?;
        match s.mode {
            Mode::Simplex => ensure!(s.tx.is_none(), "simplex uses only [rx]"),
            Mode::Duplex => {
                let tx = s.tx.as_ref().context("duplex requires [tx]")?;
                tx.validate().context("[tx]")?;
                ensure!(
                    !s.rx.address.eq_ignore_ascii_case(&tx.address),
                    "duplex requires distinct addresses"
                );
            }
        }
        ensure!(s.expected_tx_hz <= 0x3fff_ffff, "invalid expected_tx_hz");
        ensure!(
            s.listen_port >= 1024 && s.asl_port >= 1024 && s.listen_port != s.asl_port,
            "ports must differ and be in 1024..65535"
        );
        ensure!(
            s.lead_ms <= 500 && s.lead_ms.is_multiple_of(20),
            "lead_ms must be a multiple of 20 in 0..500"
        );
        ensure!(
            (100..=2000).contains(&s.watchdog_ms),
            "watchdog_ms must be in 100..2000"
        );
        ensure!(
            (1..=3600).contains(&s.max_tx_seconds),
            "max_tx_seconds must be in 1..3600"
        );
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_profiles_and_mixed_duplex() -> Result<()> {
        let text = "mode='duplex'\n[rx]\naddress='AA:BB:CC:DD:EE:01'\n[tx]\naddress='AA:BB:CC:DD:EE:02'\nmodel='vr-n7600'";
        let s = StationConfig::parse(text)?;
        assert_eq!((s.rx.bitpool(), s.rx.prebuffer_ms()), (18, 0));
        assert_eq!((s.output().bitpool(), s.output().prebuffer_ms()), (40, 300));
        let override_cfg =
            StationConfig::parse(&format!("{text}\ntx_bitpool=18\ntx_prebuffer_ms=0"))?;
        assert_eq!(
            (
                override_cfg.output().bitpool(),
                override_cfg.output().prebuffer_ms()
            ),
            (18, 0)
        );
        for bad in ["tx_bitpool=19", "tx_prebuffer_ms=301", "tx_prebuffer_ms=35"] {
            assert!(StationConfig::parse(&format!("{text}\n{bad}")).is_err());
        }
        Ok(())
    }
    #[test]
    fn auto_profile_is_per_attempt_and_manual_settings_win() -> Result<()> {
        use Model::{VrN7500, VrN7600};
        let product = ModelMap::default().detect(crate::model::ProductId::Full(1));
        let original = StationConfig::parse(include_str!("../../config/examples/duplex.toml"))?;
        let mut attempt = original.clone();
        attempt.rx.apply_profile(product);
        assert_eq!(attempt.rx.model, Some(VrN7500));
        assert_eq!(attempt.output().model, None);
        assert_eq!(original.rx.model, None);
        assert!(!attempt.tx_enabled);
        for detection in [ModelDetection::Unknown, ModelDetection::Unsupported] {
            let mut radio = original.output().clone();
            radio.apply_profile(detection);
            assert_eq!(
                (radio.model, radio.bitpool(), radio.prebuffer_ms()),
                (None, 18, 0)
            );
        }
        let mut pinned = original.rx.clone();
        pinned.model = Some(VrN7600);
        pinned.apply_profile(product);
        assert_eq!(
            (pinned.model, pinned.bitpool(), pinned.prebuffer_ms()),
            (Some(VrN7600), 40, 300)
        );
        let mut custom = original.rx;
        custom.tx_bitpool = Some(40);
        custom.tx_prebuffer_ms = Some(100);
        custom.apply_profile(product);
        assert_eq!(
            (custom.model, custom.bitpool(), custom.prebuffer_ms()),
            (Some(VrN7500), 40, 100)
        );
        Ok(())
    }
    #[test]
    fn examples_and_defaults() {
        for sample in [
            include_str!("../../config/examples/simplex.toml"),
            include_str!("../../config/examples/duplex.toml"),
            include_str!("../../config/examples/vr-n7600.toml"),
            include_str!("../../config/examples/vr-n7600-duplex.toml"),
        ] {
            assert!(!StationConfig::parse(sample).unwrap().tx_enabled);
        }
        assert_eq!(
            bdaddr("AA:bb:cc:DD:EE:01").unwrap(),
            [1, 238, 221, 204, 187, 170]
        );
        let base = "mode='simplex'\n[rx]\naddress='aa:bb:cc:dd:ee:ff'";
        let cfg = StationConfig::parse(base).unwrap();
        assert_eq!(
            (cfg.lead_ms, cfg.watchdog_ms, cfg.max_tx_seconds),
            (100, 400, 180)
        );
        for bad in [
            "tx_enabled=1",
            "tx_enable=true",
            "asl_port=34001",
            "lead_ms=21",
            "cos='bogus'",
            "watchdog_ms=99",
            "max_tx_seconds=0",
        ] {
            assert!(StationConfig::parse(&format!("{bad}\n{base}")).is_err());
        }
        assert!(StationConfig::parse(&base.replace("simplex", "duplex")).is_err());
        assert!(StationConfig::parse(
            "mode='duplex'\n[rx]\naddress='AA:BB:CC:DD:EE:01'\n[tx]\naddress='aa:bb:cc:dd:ee:01'"
        )
        .is_err());
    }
}
