//! Exercise the built command without D-Bus or a radio.
use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ht2usrp"))
}

#[test]
fn documented_configurations_are_receive_only() {
    for path in [
        "config/examples/simplex.toml",
        "config/examples/duplex.toml",
    ] {
        let check = cli().args(["--check", "-c", path]).output().unwrap();
        let message = String::from_utf8_lossy(&check.stderr);
        assert!(check.status.success(), "{path} {message}");
        assert!(message.contains("TX enabled=false"), "{message}");
    }
}

#[test]
fn check_reports_the_tx_frequency_guard_without_opening_the_radio() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("tx.toml");
    for hz in [0, 145_200_000] {
        std::fs::write(
            &file,
            format!("mode='simplex'\ntx_enabled=true\nexpected_tx_hz={hz}\n[rx]\naddress='AA:BB:CC:DD:EE:01'"),
        ).unwrap();
        let output = cli().args(["--check", "-c"]).arg(&file).output().unwrap();
        assert!(output.status.success());
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(log.contains(&format!("expected_tx_hz={hz}")));
        assert!(log.contains("watchdog_ms=400 max_tx_seconds=180"));
        assert_eq!(log.contains("without a frequency comparison"), hz == 0);
    }
}

#[test]
fn version_and_default_path_are_visible_without_configuration() {
    let version = cli().arg("--version").output().unwrap();
    assert!(version.status.success());
    let expected = option_env!("HT2USRP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("ht2usrp {expected}")
    );
    let help = cli().arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("/etc/ht2usrp/config.toml"));
}

#[test]
fn setup_and_bluetooth_help_describe_their_actions_in_english() {
    for (args, description) in [
        (&["--help"][..], "Pair radios"),
        (&["setup", "--help"][..], "receive-only"),
        (&["bluetooth", "--help"][..], "List local adapters"),
        (&["bluetooth", "pair", "--help"][..], "Confirm removal"),
    ] {
        let output = cli().args(args).output().unwrap();
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{args:?} {help}");
        assert!(help.contains(description), "{args:?} {help}");
    }
}

#[test]
fn empty_station_stops_cleanly_but_diagnostics_require_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for text in [
        "",
        " \r\n\t",
        "# notes only\n",
        include_str!("../config/config.toml"),
    ] {
        std::fs::write(&path, text).unwrap();
        for (args, expected) in [
            (&[][..], 0),
            (&["--check"][..], 78),
            (&["--probe", "1"][..], 78),
            (&["bluetooth", "status"][..], 78),
        ] {
            let output = cli().arg("-c").arg(&path).args(args).output().unwrap();
            let message = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(expected), "{args:?} {message}");
            assert!(message.contains("ht2usrp is not configured"), "{message}");
            assert!(message.contains("Run sudo ht2usrp setup"), "{message}");
            assert!(
                message.contains("/usr/share/doc/ht2usrp/examples/"),
                "{message}"
            );
            assert!(!message.contains("Configuration OK"));
        }
    }
}

#[test]
fn explicit_missing_and_invalid_files_are_not_a_clean_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let status = || cli().arg("-c").arg(&path).output().unwrap().status.code();
    assert_eq!(status(), Some(2));
    for text in [
        "[rx]",
        "tx_enabled = true",
        "invalid =",
        "# note\n[model_map]",
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(status(), Some(78), "{text}");
    }
    let unreadable = cli().arg("-c").arg(dir.path()).output().unwrap();
    assert_eq!(unreadable.status.code(), Some(78));
}

#[test]
fn only_invalid_configuration_uses_systemd_no_restart_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.toml");
    let check = || cli().args(["--check", "-c"]).arg(&path).output().unwrap();
    assert_eq!(check().status.code(), Some(2));
    std::fs::write(&path, "mode = 'typo'").unwrap();
    let invalid = check();
    assert_eq!(invalid.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid configuration"));
    std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
    let invalid_encoding = check();
    assert_eq!(invalid_encoding.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&invalid_encoding.stderr).contains("UTF-8"));
    assert!(include_str!("../ht2usrp.service")
        .lines()
        .any(|line| line == "RestartPreventExitStatus=78"));
}

#[test]
fn repair_is_explicit_and_only_available_in_pair() {
    let help = cli()
        .args(["bluetooth", "pair", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--repair"));
    for args in [
        &["setup", "--repair"][..],
        &["--probe", "1", "--repair"],
        &["bluetooth", "scan", "--repair"],
    ] {
        let invalid = cli().args(args).output().unwrap();
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("--repair"));
    }
}

#[test]
fn check_distinguishes_auto_fallback_from_explicit_model() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.toml");
    let minimal = "mode = 'simplex'\n[rx]\naddress = 'AA:BB:CC:DD:EE:01'\n";
    for (setting, profile) in [
        ("", "auto (offline fallback) bitpool=18 prebuffer_ms=0"),
        ("model='vr-n7600'", "vr-n7600 bitpool=40 prebuffer_ms=300"),
    ] {
        std::fs::write(&path, format!("{minimal}{setting}")).unwrap();
        let result = cli().args(["--check", "-c"]).arg(&path).output().unwrap();
        assert!(result.status.success());
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(message.contains(profile), "{message}");
        assert!(message.contains("TX enabled=false"));
    }
}

#[test]
fn check_shows_merged_model_map_and_rejects_ambiguous_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.toml");
    let base = "mode='simplex'\n[rx]\naddress='AA:BB:CC:DD:EE:01'\n[model_map]\n";
    let check = |rows: &str| {
        std::fs::write(&path, format!("{base}{rows}")).unwrap();
        cli().args(["--check", "-c"]).arg(&path).output().unwrap()
    };
    let result = check("0x12Ab='vr-n7600'\ncompact-0x01='vr-n7500'");
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{message}");
    assert!(message.contains("model_map 0x0001 = vr-n7500"));
    assert!(message.contains("model_map 0x0107 = vr-n7600"));
    assert!(message.contains("model_map 0x12ab = vr-n7600"));
    assert!(message.contains("model_map compact-0x01 = vr-n7500"));
    let invalid = check("0x12ab='vr-n7600'\n0x12AB='vr-n7500'");
    assert_eq!(invalid.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("duplicate [model_map] product"));
}
