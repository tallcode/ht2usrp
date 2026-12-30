// In-process D-Bus peer. Keep the wizard, BlueZ calls, agent callbacks, and file
// writes real. Only the radio link test is substituted.
use super::management::{list, manage};
use super::*;
use crate::{
    cli::Bluetooth,
    model::{ModelMap, ProductId},
};
use std::collections::HashMap;
use std::fs;
use zbus::{
    connection::{socket::Channel, Builder},
    fdo,
    zvariant::{ObjectPath, OwnedValue},
    Guid,
};

const A: &str = "AB:CD:00:00:00:01";
const B: &str = "AB:CD:00:00:00:02";
const RX: &str = "88:12:00:00:00:01";
const TX: &str = "88:12:00:00:00:02";

#[test]
fn only_new_default_directories_get_service_permissions() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir()?;
    let dir = root.path().join("ht2usrp");
    let default_path = dir.join("config.toml");
    prepare_config_dir(&default_path, &default_path)?;
    assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o755);
    assert!(!default_path.exists());

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    prepare_config_dir(&default_path, &default_path)?;
    prepare_config_dir(&dir.join("custom.toml"), &default_path)?;
    assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
    prepare_config_dir(Path::new("custom.toml"), &default_path)?;
    Ok(())
}

#[tokio::test]
async fn missing_custom_directory_stops_setup_before_bluez() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("missing");
    let path = dir.join("config.toml");
    let error = run(Command::Setup, &path, None).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("Create the configuration directory"));
    assert!(!dir.exists());
    fs::write(&dir, "ordinary file")?;
    let error = run(Command::Setup, &path, None).await.unwrap_err();
    assert!(error.to_string().contains("is not a directory"));
    assert_eq!(fs::read_to_string(&dir)?, "ordinary file");
    Ok(())
}

struct Bus;
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Bus {
    fn get_name_owner(&self, name: &str) -> &str {
        assert_eq!(name, "org.bluez");
        "org.freedesktop.DBus"
    }
}
#[derive(Default)]
struct Manager(bool);
#[zbus::interface(name = "org.bluez.AgentManager1")]
impl Manager {
    fn register_agent(&mut self, path: ObjectPath<'_>, capability: &str) {
        assert!(!self.0);
        assert_eq!(path.as_str(), "/org/ht2usrp/agent");
        assert_eq!(capability, "KeyboardDisplay");
        self.0 = true;
    }
    fn unregister_agent(&mut self, _path: ObjectPath<'_>) {
        assert!(self.0);
        self.0 = false;
    }
}

struct Controller {
    address: &'static str,
    powered: bool,
    power_failures: usize,
    power_delays: usize,
    scanning: bool,
}
#[zbus::interface(name = "org.bluez.Adapter1")]
impl Controller {
    #[zbus(property)]
    fn address(&self) -> &str {
        self.address
    }
    #[zbus(property)]
    fn powered(&self) -> bool {
        self.powered
    }
    #[zbus(property)]
    fn set_powered(&mut self, value: bool) -> fdo::Result<()> {
        if self.power_failures > 0 {
            self.power_failures -= 1;
            return Err(fdo::Error::Failed("Authentication Failed".into()));
        }
        if self.power_delays > 0 {
            self.power_delays -= 1;
            return Ok(());
        }
        self.powered = value;
        Ok(())
    }
    fn set_discovery_filter(&self, filter: HashMap<String, OwnedValue>) {
        assert_eq!(<&str>::try_from(&filter["Transport"]).unwrap(), "bredr");
    }
    fn start_discovery(&mut self) {
        assert!(self.powered && !self.scanning);
        self.scanning = true;
    }
    fn stop_discovery(&mut self) {
        assert!(self.scanning);
        self.scanning = false;
    }
    async fn remove_device(
        &self,
        path: ObjectPath<'_>,
        #[zbus(connection)] service: &Connection,
    ) -> fdo::Result<()> {
        assert!(self.powered);
        assert!(path.as_str().starts_with(if self.address == A {
            "/org/bluez/hci0/"
        } else {
            "/org/bluez/hci1/"
        }));
        // The following discovery immediately rediscovers the same MAC.
        let radio = service.object_server().interface::<_, Radio>(path).await?;
        let mut radio = radio.get_mut().await;
        assert!(radio.paired);
        radio.paired = false;
        radio.trusted = false;
        Ok(())
    }
}
struct Radio {
    address: &'static str,
    alias: &'static str,
    paired: bool,
    trusted: bool,
    connected: bool,
}
#[zbus::interface(name = "org.bluez.Device1")]
impl Radio {
    #[zbus(property)]
    fn address(&self) -> &str {
        self.address
    }
    #[zbus(property)]
    fn alias(&self) -> &str {
        self.alias
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired
    }
    #[zbus(property)]
    fn blocked(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected
    }
    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.trusted
    }
    #[zbus(property)]
    fn set_trusted(&mut self, value: bool) {
        assert!(self.paired);
        self.trusted = value;
    }
    async fn pair(
        &mut self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<()> {
        assert!(!self.paired);
        let agent = zbus::Proxy::new(bus, ":1.2", "/org/ht2usrp/agent", "org.bluez.Agent1").await?;
        let other = ObjectPath::try_from("/org/bluez/hci9/dev_other").unwrap();
        assert!(agent
            .call::<_, _, ()>("RequestConfirmation", &(other, 1234u32))
            .await
            .is_err());
        agent
            .call::<_, _, ()>("RequestConfirmation", &(header.path().unwrap(), 1234u32))
            .await?;
        self.paired = true;
        Ok(())
    }
}

async fn fake() -> Result<(Connection, Connection)> {
    fake_named("VR-N7600\n\u{202e}", "VR-N7600").await
}

async fn fake_named(
    rx_alias: &'static str,
    tx_alias: &'static str,
) -> Result<(Connection, Connection)> {
    let (server, client) = Channel::pair();
    let guid = Guid::generate();
    let service = Builder::authenticated_socket(server, guid.clone())?
        .p2p()
        .unique_name("org.freedesktop.DBus")?
        .method_timeout(Duration::from_secs(2))
        .serve_at("/org/freedesktop/DBus", Bus)?
        .serve_at("/org/bluez", Manager::default())?
        .serve_at("/", fdo::ObjectManager)?
        .build()
        .await?;
    let app = Builder::authenticated_socket(client, guid)?
        .p2p()
        .unique_name(":1.2")?
        .method_timeout(Duration::from_secs(3))
        .build()
        .await?;
    for (id, address) in [("hci0", A), ("hci1", B)] {
        let path = format!("/org/bluez/{id}");
        service
            .object_server()
            .at(
                path.clone(),
                Controller {
                    address,
                    powered: false,
                    power_failures: 0,
                    power_delays: 0,
                    scanning: false,
                },
            )
            .await?;
        for (address, alias) in [(RX, rx_alias), (TX, tx_alias)] {
            service
                .object_server()
                .at(
                    format!("{path}/dev_{}", address.replace(':', "_")),
                    Radio {
                        address,
                        alias,
                        paired: false,
                        trusted: false,
                        connected: false,
                    },
                )
                .await?;
        }
    }
    Ok((service, app))
}

#[tokio::test]
async fn local_power_retries_are_bounded_and_distinct_from_pairing() -> Result<()> {
    let (service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    for (id, failures) in [("hci0", 1), ("hci1", 4)] {
        let adapter = all.adapter(Some(id))?;
        let controller = service
            .object_server()
            .interface::<_, Controller>(adapter.path.as_str())
            .await?;
        controller.get_mut().await.power_failures = failures;
        let result = bluez::power(&bus, adapter).await;
        if failures == 1 {
            result?;
            assert!(controller.get().await.powered);
        } else {
            let message = format!("{:#}", result.unwrap_err());
            assert!(
                message.contains(id) && message.contains("Authentication Failed"),
                "{message}"
            );
            assert_eq!(controller.get().await.power_failures, 1);
        }
    }
    Ok(())
}

#[tokio::test]
async fn accepted_power_change_still_requires_the_expected_controller_to_be_ready() -> Result<()> {
    let (service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let adapter = all.adapter(Some("hci0"))?;
    let controller = service
        .object_server()
        .interface::<_, Controller>(adapter.path.as_str())
        .await?;
    controller.get_mut().await.power_delays = 1;
    bluez::power(&bus, adapter).await?;
    assert!(controller.get().await.powered);

    // An unplugged controller's index may be reused while we are backing off.
    controller.get_mut().await.powered = false;
    controller.get_mut().await.power_delays = 1;
    let swap = async {
        while controller.get().await.power_delays > 0 {
            tokio::task::yield_now().await;
        }
        controller.get_mut().await.address = "AB:CD:00:00:00:03";
    };
    let (result, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(bluez::power(&bus, adapter), swap)
    })
    .await?;
    assert!(result.unwrap_err().to_string().contains("device changed"));
    assert!(!controller.get().await.powered);
    Ok(())
}

async fn success(cfg: &StationConfig) -> Result<DetectedModels> {
    ensure!(!cfg.tx_enabled, "unsafe");
    Ok(DetectedModels::default())
}

#[tokio::test]
async fn duplex_detects_rx_and_requests_manual_tx_after_pairing() -> Result<()> {
    let (_service, bus) = fake_named("VR-N7600", "Base station").await?;
    let all = bluez::inventory(&bus).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    // Select separate adapters, pair both, then manually choose the TX profile.
    let answers = Input::new(&b"2\n1\n2\n\n1\ny\ny\n\n1\ny\ny\n2\ny\nNEXT\n"[..]);
    let detect = async |cfg: &StationConfig| {
        assert!(!cfg.tx_enabled && !path.exists());
        assert_eq!(cfg.rx.address, RX);
        assert_eq!(cfg.output().address, TX);
        assert!(cfg.rx.model.is_none() && cfg.output().model.is_none());
        Ok(DetectedModels {
            rx: ModelDetection::Identified(Model::VrN7500),
            tx: ModelDetection::Unknown,
        })
    };
    wizard(&bus, &all, &answers, &path, Duration::ZERO, detect).await?;
    assert_eq!(answers.line("remaining").await?, "NEXT");
    let cfg = StationConfig::parse(&fs::read_to_string(path)?)?;
    assert!(!cfg.tx_enabled);
    assert!(cfg.rx.model.is_none());
    assert_eq!(cfg.output().model, Some(Model::VrN7600));
    assert_eq!((cfg.rx.bitpool(), cfg.output().bitpool()), (18, 40));
    assert_eq!(
        (cfg.rx.prebuffer_ms(), cfg.output().prebuffer_ms()),
        (0, 300)
    );
    Ok(())
}

#[tokio::test]
async fn scan_order_depends_only_on_signal_and_address() -> Result<()> {
    let (_service, bus) = fake_named("Base station", "VR-N7600").await?;
    let mut devices = bluez::inventory(&bus).await?.devices;
    devices.retain(|d| d.path.starts_with("/org/bluez/hci0/"));
    assert_eq!(devices.len(), 2);
    devices.sort_by(|a, b| b.mac.cmp(&a.mac));
    rank_devices(&mut devices);
    assert_eq!(devices[0].mac, RX);
    devices[1].rssi = Some(-50);
    rank_devices(&mut devices);
    assert_eq!(devices[0].mac, TX);
    devices[1].rssi = Some(-40);
    rank_devices(&mut devices);
    assert_eq!(devices[0].mac, RX);
    devices[0].rssi = Some(-50);
    devices.reverse();
    rank_devices(&mut devices);
    assert_eq!(devices[0].mac, RX);
    Ok(())
}

#[tokio::test]
async fn only_get_dev_info_selects_a_model_without_input() -> Result<()> {
    use Model::{VrN7500, VrN7600};
    use ModelDetection::{Identified, Unknown, Unsupported};
    // Blank input never selects a profile. A conflicting alias cannot
    // override a verified product or choose a default for an unknown one.
    for (alias, detected, after, expected) in [
        ("VR-N7600", Identified(VrN7500), "", None),
        ("VR-N7600", Unknown, "\n1\n", Some(VrN7500)),
        ("VR-N7500", Unknown, "\n2\n", Some(VrN7600)),
        ("VR-N7600", Unsupported, "\n1\n", Some(VrN7500)),
        ("Base station", Unknown, "\n2\n", Some(VrN7600)),
    ] {
        let (_service, bus) = fake_named(alias, alias).await?;
        let all = bluez::inventory(&bus).await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("node.toml");
        let script = format!("1\n1\n\n1\ny\ny\n{after}y\nNEXT\n");
        let answers = Input::new(std::io::Cursor::new(script));
        let detect = async |cfg: &StationConfig| {
            assert!(!cfg.tx_enabled);
            assert!(cfg.rx.model.is_none());
            Ok(DetectedModels {
                rx: detected,
                tx: Unknown,
            })
        };
        wizard(&bus, &all, &answers, &path, Duration::ZERO, detect).await?;
        assert_eq!(answers.line("remaining").await?, "NEXT");
        let cfg = StationConfig::parse(&fs::read_to_string(path)?)?;
        assert_eq!(cfg.rx.model, expected);
        assert!(!cfg.tx_enabled && cfg.tx.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn custom_map_used_during_setup_and_preserved_without_pinning_model() -> Result<()> {
    let (_service, bus) = fake_named("VR-N7500", "Base station").await?;
    let all = bluez::inventory(&bus).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    let old = format!(
        "mode='simplex'\ntx_enabled=true\nlisten_port=5555\n[rx]\naddress='{RX}'\nmodel='vr-n7500'\n[model_map]\n0x1234 = \"vr-n7600\"\n"
    );
    fs::write(&path, &old)?;
    let product = ProductId::Full(0x1234);
    let answers = Input::new(&b"y\n1\n1\n\n1\ny\ny\ny\nNEXT\n"[..]);
    let detect = async |cfg: &StationConfig| {
        assert!(!cfg.tx_enabled && cfg.rx.model.is_none());
        assert_eq!(fs::read_to_string(&path)?, old);
        let rx = cfg.model_map.detect(product);
        assert_eq!(rx, ModelDetection::Identified(Model::VrN7600));
        Ok(DetectedModels {
            rx,
            ..Default::default()
        })
    };
    wizard(&bus, &all, &answers, &path, Duration::ZERO, detect).await?;
    assert_eq!(answers.line("remaining").await?, "NEXT");
    let mut cfg = StationConfig::parse(&fs::read_to_string(path)?)?;
    assert!(!cfg.tx_enabled && cfg.rx.model.is_none());
    assert_ne!(cfg.listen_port, 5555);
    assert_eq!(cfg.model_map, StationConfig::parse(&old)?.model_map);
    cfg.rx.apply_profile(cfg.model_map.detect(product));
    assert_eq!(cfg.rx.model, Some(Model::VrN7600));
    assert_eq!(cfg.rx.bitpool(), 40);
    Ok(())
}

#[tokio::test]
async fn invalid_existing_map_stops_setup_before_pairing_or_replacement() -> Result<()> {
    let (_service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    for old in [
        "[model_map]\n0x1234 = 'invalid'",
        "[model_map]\n0x1234 = ",
        "model_map = 42",
    ] {
        fs::write(&path, old)?;
        let answers = Input::new(&b"NEXT\n"[..]);
        let error = wizard(&bus, &all, &answers, &path, Duration::ZERO, success)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("model_map"));
        assert_eq!(answers.line("remaining").await?, "NEXT");
        assert_eq!(fs::read_to_string(&path)?, old);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn cancelling_manual_model_choice_preserves_previous_config() -> Result<()> {
    for alias in ["VR-N7600", "Base station"] {
        let (_service, bus) = fake_named(alias, alias).await?;
        let all = bluez::inventory(&bus).await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("node.toml");
        fs::write(&path, "original")?;
        let answers = Input::new(&b"y\n1\n1\n\n1\ny\ny\nq\nNEXT\n"[..]);
        let error = wizard(&bus, &all, &answers, &path, Duration::ZERO, success)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Operation canceled.") && answers.cancelled());
        assert_eq!(answers.line("remaining").await?, "NEXT");
        assert_eq!(fs::read_to_string(path)?, "original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn both_duplex_layouts_and_existing_bonds() -> Result<()> {
    for (index, mac) in [("1", A), ("2", B)] {
        let (_service, bus) = fake().await?;
        let all = bluez::inventory(&bus).await?;
        assert!(all.adapter(None).is_err());
        assert_eq!(all.adapter(Some("hci1"))?.mac, B);
        assert_eq!(all.name(RX, B).as_deref(), Some("VR-N7600"));
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("node.toml");
        let answers = format!("2\n1\n{index}\n\n1\ny\ny\n\n1\ny\ny\n1\n2\ny\n");
        wizard(
            &bus,
            &all,
            &Input::new(std::io::Cursor::new(answers)),
            &path,
            Duration::ZERO,
            success,
        )
        .await?;
        let cfg = StationConfig::parse(&fs::read_to_string(&path)?)?;
        assert_eq!((&*cfg.rx.adapter, &*cfg.rx.address), (A, RX));
        assert_eq!((&*cfg.output().adapter, &*cfg.output().address), (mac, TX));
        assert_eq!(cfg.output().bitpool(), 40);
        assert_eq!(cfg.rx.bitpool(), 18);
        let now = bluez::inventory(&bus).await?;
        assert_eq!(
            now.devices.iter().filter(|d| d.paired && d.trusted).count(),
            2
        );
        let rx = now
            .devices
            .iter()
            .find(|d| d.mac == RX && d.paired)
            .unwrap();
        pairing::pair(&bus, &all.adapters[0], rx, &Input::new(tokio::io::empty())).await?;
    }
    Ok(())
}

#[tokio::test]
async fn pairing_denied_leaves_device_untrusted() -> Result<()> {
    let (_service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let result = pairing::pair(
        &bus,
        &all.adapters[0],
        &all.devices[0],
        &Input::new(&b"n\n"[..]),
    )
    .await;
    assert!(result.is_err());
    let now = bluez::inventory(&bus).await?;
    assert!(now.devices.iter().all(|d| !d.trusted && !d.paired));
    Ok(())
}

#[tokio::test]
async fn untouched_package_template_is_a_first_setup() -> Result<()> {
    for initial in ["", " \t\n", include_str!("../../config/config.toml")] {
        let (_service, bus) = fake().await?;
        let all = bluez::inventory(&bus).await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        fs::write(&path, initial)?;
        // Start with the mode, without an initial overwrite confirmation.
        let answers = Input::new(&b"1\n1\n\n1\ny\ny\n2\ny\nNEXT\n"[..]);
        wizard(&bus, &all, &answers, &path, Duration::ZERO, success).await?;
        assert_eq!(answers.line("remaining").await?, "NEXT");
        let cfg = StationConfig::parse(&fs::read_to_string(&path)?)?;
        assert!(!cfg.tx_enabled && cfg.tx.is_none());
        for entry in fs::read_dir(dir.path())? {
            assert_ne!(entry?.path().extension(), Some(std::ffi::OsStr::new("bak")));
        }
    }
    Ok(())
}

#[tokio::test]
async fn simplex_failure_decline_retry_and_backup() -> Result<()> {
    let (_service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    fs::write(&path, "old")?;
    let answers = Input::new(&b"y\n1\n2\n\n2\ny\ny\nn\n"[..]);
    let fail = async |_: &StationConfig| anyhow::bail!("simulated link down");
    let err = wizard(&bus, &all, &answers, &path, Duration::ZERO, fail)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("simulated link down"));
    assert_eq!(fs::read_to_string(&path)?, "old");
    let answers = Input::new(&b"y\n1\n2\n\n2\ny\n2\nn\n"[..]);
    wizard(&bus, &all, &answers, &path, Duration::ZERO, success).await?;
    assert_eq!(fs::read_to_string(&path)?, "old");
    let answers = Input::new(&b"y\n1\n2\n\n2\ny\n2\ny\n"[..]);
    wizard(&bus, &all, &answers, &path, Duration::ZERO, success).await?;
    let cfg = StationConfig::parse(&fs::read_to_string(&path)?)?;
    assert!(cfg.tx.is_none() && !cfg.tx_enabled);
    assert_eq!(cfg.rx.adapter, B);
    let files = fs::read_dir(dir.path())?.collect::<std::io::Result<Vec<_>>>()?;
    let mut backups = files
        .iter()
        .filter(|f| f.path().extension().is_some_and(|ext| ext == "bak"));
    let backup = backups.next().context("missing backup")?;
    assert!(backups.next().is_none());
    assert_eq!(fs::read_to_string(backup.path())?, "old");
    Ok(())
}

#[test]
fn command_paths_and_scan_bounds() -> Result<()> {
    use clap::Parser;
    for args in [
        ["ht2usrp", "-c", "node.toml", "setup"],
        ["ht2usrp", "setup", "-c", "node.toml"],
    ] {
        let args = crate::cli::Cli::try_parse_from(args)?;
        assert_eq!(args.config.as_deref(), Some(Path::new("node.toml")));
        assert!(matches!(args.command, Some(Command::Setup)));
    }
    let args =
        crate::cli::Cli::try_parse_from(["ht2usrp", "bluetooth", "status", "-c", "node.toml"])?;
    assert_eq!(args.config.as_deref(), Some(Path::new("node.toml")));
    assert!(matches!(
        args.command,
        Some(Command::Bluetooth(Bluetooth::Status))
    ));
    for seconds in ["0", "121"] {
        assert!(crate::cli::Cli::try_parse_from([
            "ht2usrp",
            "bluetooth",
            "scan",
            "--seconds",
            seconds
        ])
        .is_err());
    }
    let args = crate::cli::Cli::try_parse_from([
        "ht2usrp",
        "bluetooth",
        "pair",
        TX,
        "--adapter",
        B,
        "--repair",
    ])?;
    assert!(matches!(
        args.command,
        Some(Command::Bluetooth(Bluetooth::Pair { repair: true, .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn single_controller_rescan_and_failed_probe_retry() -> Result<()> {
    let (_service, bus) = fake().await?;
    let mut all = bluez::inventory(&bus).await?;
    all.adapters.truncate(1);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    let answers = Input::new(&b"x\n1\n\n3\n\n1\ny\ny\ny\n2\ny\n"[..]);
    let attempted = std::cell::Cell::new(false);
    let test = async |_: &StationConfig| {
        ensure!(attempted.replace(true), "failed once");
        Ok(DetectedModels::default())
    };
    wizard(&bus, &all, &answers, &path, Duration::ZERO, test).await?;
    let cfg = StationConfig::parse(&fs::read_to_string(&path)?)?;
    assert_eq!(cfg.rx.adapter, A);
    assert_eq!(cfg.rx.address, RX);
    Ok(())
}

#[tokio::test]
async fn independent_management_uses_selected_adapter() -> Result<()> {
    let (_service, bus) = fake().await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("station.toml");
    let answers = Input::new(&b"y\ny\n"[..]);
    let all = bluez::inventory(&bus).await?;
    for cmd in [
        Bluetooth::Adapters,
        Bluetooth::Scan {
            adapter: Some("hci1".into()),
            seconds: 0,
        },
        Bluetooth::Pair {
            address: TX.into(),
            adapter: Some(B.to_ascii_lowercase()),
            repair: false,
        },
    ] {
        manage(&bus, &all, cmd, &answers, None).await?;
    }
    assert!(!path.exists());
    let all = bluez::inventory(&bus).await?;
    assert_eq!(list(&all, Some(A), None)?, 0);
    assert_eq!(list(&all, Some(B), None)?, 1);
    assert_eq!(list(&all, None, Some(TX))?, 2);
    let text = render(
        &RadioSelection {
            adapter_mac: B.into(),
            radio_mac: TX.into(),
            model: Some(Model::VrN7600),
        },
        None,
        &ModelMap::default(),
    )?;
    fs::write(&path, &text)?;
    let station = StationConfig::parse(&text)?;
    for cmd in [
        Bluetooth::Info {
            address: TX.into(),
            adapter: Some("hci1".into()),
        },
        Bluetooth::Devices { adapter: None },
        Bluetooth::Status,
    ] {
        manage(&bus, &all, cmd, &answers, Some(&station)).await?;
    }
    assert_eq!(fs::read_to_string(path)?, text);
    Ok(())
}

#[tokio::test]
async fn bluez_pin_and_passkey_callbacks() -> Result<()> {
    let (service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let path = all.devices[0].path.as_str();
    let reg =
        crate::pairing::register(&bus, path, &Input::new(&b"0012\n000321\n1234567\n"[..])).await?;
    let p = zbus::Proxy::new(&service, ":1.2", "/org/ht2usrp/agent", "org.bluez.Agent1").await?;
    let args = (ObjectPath::try_from(path)?,);
    assert_eq!(
        p.call::<_, _, String>("RequestPinCode", &args).await?,
        "0012"
    );
    assert_eq!(p.call::<_, _, u32>("RequestPasskey", &args).await?, 321);
    assert!(p.call::<_, _, u32>("RequestPasskey", &args).await.is_err());
    p.call::<_, _, ()>("Cancel", &()).await?;
    assert!(p
        .call::<_, _, ()>("RequestAuthorization", &args)
        .await
        .is_err());
    reg.close(&bus).await
}

#[tokio::test]
async fn cold_boot_powers_both_controllers_and_tracks_reenumeration() -> Result<()> {
    let (service, bus) = fake().await?;
    let cfg = StationConfig::parse(&render(
        &RadioSelection {
            adapter_mac: A.into(),
            radio_mac: RX.into(),
            model: Some(Model::VrN7600),
        },
        Some(&RadioSelection {
            adapter_mac: B.into(),
            radio_mac: TX.into(),
            model: Some(Model::VrN7600),
        }),
        &ModelMap::default(),
    )?)?;
    let error = bluez::prepare(&bus, &cfg).await.unwrap_err();
    assert!(error.is::<crate::failure::Inhibit>());
    assert!(error.to_string().contains("pairing not loaded"));
    let all = bluez::inventory(&bus).await?;
    assert!(all.adapters.iter().all(|a| a.powered));
    assert!(all.devices.iter().all(|d| !d.paired && !d.trusted));
    let server = service.object_server();
    for (id, address) in [("hci0", RX), ("hci1", TX)] {
        let path = format!("/org/bluez/{id}/dev_{}", address.replace(':', "_"));
        server
            .interface::<_, Radio>(path.as_str())
            .await?
            .get_mut()
            .await
            .paired = true;
    }
    let mut auto = cfg.clone();
    auto.rx.adapter.clear();
    auto.tx.as_mut().unwrap().adapter.clear();
    let resolved = bluez::prepare(&bus, &auto).await?;
    assert_eq!(resolved.rx.adapter, A);
    assert_eq!(resolved.output().adapter, B);
    assert!(auto.rx.adapter.is_empty());
    // The TX USB stick disappears. A different controller gets its old index.
    let tx = server.interface::<_, Controller>("/org/bluez/hci1").await?;
    tx.get_mut().await.address = "AB:CD:00:00:00:03";
    tx.get_mut().await.powered = false;
    let error = bluez::prepare(&bus, &cfg).await.unwrap_err();
    assert!(format!("{error:#}").contains(B));
    assert!(!tx.get().await.powered);
    // The paired stick returns with a different hci index, initially off.
    server
        .at(
            "/org/bluez/hci7",
            Controller {
                address: B,
                powered: false,
                power_failures: 0,
                power_delays: 0,
                scanning: false,
            },
        )
        .await?;
    server
        .at(
            "/org/bluez/hci7/dev_88_12_00_00_00_02",
            Radio {
                address: TX,
                alias: "VR-N7600",
                paired: true,
                trusted: true,
                connected: false,
            },
        )
        .await?;
    let resolved = bluez::prepare(&bus, &cfg).await?;
    assert_eq!(resolved.output().adapter, B);
    assert!(bluez::inventory(&bus).await?.adapter(Some("hci7"))?.powered);
    assert!(!tx.get().await.powered);
    Ok(())
}

#[tokio::test]
async fn cold_boot_with_shared_adapter_rejects_ambiguous_auto_selection() -> Result<()> {
    let (service, bus) = fake().await?;
    let cfg = StationConfig::parse(&render(
        &RadioSelection {
            adapter_mac: A.into(),
            radio_mac: RX.into(),
            model: Some(Model::VrN7600),
        },
        Some(&RadioSelection {
            adapter_mac: A.into(),
            radio_mac: TX.into(),
            model: Some(Model::VrN7500),
        }),
        &ModelMap::default(),
    )?)?;
    for d in bluez::inventory(&bus).await?.devices {
        service
            .object_server()
            .interface::<_, Radio>(d.path.as_str())
            .await?
            .get_mut()
            .await
            .paired = true;
    }
    let mut auto = cfg.clone();
    auto.rx.adapter.clear();
    let error = bluez::prepare(&bus, &auto).await.unwrap_err();
    assert!(format!("{error:#}").contains("multiple matching adapters"));
    let bound = bluez::prepare(&bus, &cfg).await?;
    assert_eq!(bound.rx.adapter, bound.output().adapter);
    let now = bluez::inventory(&bus).await?;
    assert!(now.adapter(Some(A))?.powered);
    assert!(!now.adapter(Some(B))?.powered);
    Ok(())
}

#[tokio::test]
async fn review_cancel_at_pin_stops_wizard() -> Result<()> {
    let (_service, bus) = fake().await?;
    let all = bluez::inventory(&bus).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("node.toml");
    let answers = Input::new(&b"1\n2\n\n2\ny\nq\nKEEP\nOTHER\n"[..]);
    let err = wizard(&bus, &all, &answers, &path, Duration::ZERO, success)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Operation canceled."));
    assert!(!path.exists());
    assert_eq!(answers.line("Remaining").await?, "KEEP");
    Ok(())
}

#[tokio::test]
async fn probe_resolves_same_pairing_without_power_or_trust_changes() -> Result<()> {
    let (service, bus) = fake().await?;
    let cfg = StationConfig::parse(&format!(
        "mode='duplex'\n[rx]\naddress='{RX}'\n[tx]\naddress='{TX}'"
    ))?;
    let initial = bluez::inventory(&bus).await?;
    assert!(initial.resolve_adapters(&cfg).is_err());
    for device in &initial.devices {
        let adapter = if device.mac == RX { B } else { A };
        if device.on(initial.adapter(Some(adapter))?) {
            service
                .object_server()
                .interface::<_, Radio>(&*device.path)
                .await?
                .get_mut()
                .await
                .paired = true;
        }
    }
    let resolved = bluez::inventory(&bus).await?.resolve_adapters(&cfg)?;
    assert_eq!(resolved.rx.adapter, B);
    assert_eq!(resolved.output().adapter, A);
    let now = bluez::inventory(&bus).await?;
    assert!(now.adapters.iter().all(|a| !a.powered));
    assert!(!now.devices.iter().any(|d| d.trusted));
    let prepared = bluez::prepare(&bus, &cfg).await?;
    assert_eq!(prepared.rx.adapter, resolved.rx.adapter);
    assert_eq!(prepared.output().adapter, resolved.output().adapter);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repair_rechecks_connection_and_identity_after_confirmation() -> Result<()> {
    let (service, bus) = fake().await?;
    let radio = service
        .object_server()
        .interface::<_, Radio>("/org/bluez/hci1/dev_88_12_00_00_00_02")
        .await?;
    radio.get_mut().await.paired = true;
    let all = bluez::inventory(&bus).await?;
    let command = || Bluetooth::Pair {
        address: TX.into(),
        adapter: Some(B.into()),
        repair: true,
    };
    for connected in [true, false] {
        {
            let mut changed = radio.get_mut().await;
            changed.connected = connected;
            if !connected {
                changed.address = RX;
            }
        }
        let confirm = Input::new(&b"y\n"[..]);
        let error = manage(&bus, &all, command(), &confirm, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(if connected {
            "still connected"
        } else {
            "device changed"
        }));
        assert!(radio.get().await.paired);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repair_requires_confirmation_and_repairs_only_selected_bond() -> Result<()> {
    let (service, bus) = fake().await?;
    for device in bluez::inventory(&bus).await?.devices {
        service
            .object_server()
            .interface::<_, Radio>(&*device.path)
            .await?
            .get_mut()
            .await
            .paired = true;
    }
    let all = bluez::inventory(&bus).await?;
    let command = || Bluetooth::Pair {
        address: TX.into(),
        adapter: Some(B.into()),
        repair: true,
    };
    let decline = Input::new(&b"n\n"[..]);
    assert!(manage(&bus, &all, command(), &decline, None).await.is_err());
    let after_decline = bluez::inventory(&bus).await?;
    assert!(after_decline
        .devices
        .iter()
        .all(|dev| dev.paired && !dev.trusted));
    assert!(after_decline.adapters.iter().all(|a| !a.powered));
    let confirm = Input::new(&b"y\ny\ny\nNEXT\n"[..]);
    manage(&bus, &all, command(), &confirm, None).await?;
    assert_eq!(confirm.line("remaining").await?, "NEXT");
    let now = bluez::inventory(&bus).await?;
    assert!(now.adapter(Some(B))?.powered);
    assert!(!now.adapter(Some(A))?.powered);
    for device in &now.devices {
        assert!(device.paired);
        assert_eq!(
            device.trusted,
            device.on(now.adapter(Some(B))?) && device.mac == TX
        );
    }
    Ok(())
}
