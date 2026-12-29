//! Exercise the built command without D-Bus or a radio.
use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ht2usrp"))
}

#[test]
fn documented_configurations_are_receive_only() {
    for path in [
        "simplex.toml",
        "duplex.toml",
        "vr-n7600.toml",
        "vr-n7600-duplex.toml",
    ] {
        let check = cli().args(["--check", "-c", path]).output().unwrap();
        let message = String::from_utf8_lossy(&check.stderr);
        assert!(check.status.success(), "{path} {message}");
        assert!(message.contains("TX enabled=false"), "{message}");
    }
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
    assert!(message.contains("model_map 0x12ab = vr-n7600"));
    assert!(message.contains("model_map compact-0x01 = vr-n7500"));
    let invalid = check("0x12ab='vr-n7600'\n0x12AB='vr-n7500'");
    assert_eq!(invalid.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("duplicate [model_map] product"));
}
