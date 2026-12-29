//! Commissioning configuration, protected replacement and same-directory backups.
use super::{
    asl_port, bdaddr, lead_ms, listen_port, max_tx_seconds, watchdog_ms, Cos, Model, StationConfig,
};
use crate::model::ModelMap;
use anyhow::{ensure, Context, Result};
use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

const TEMPLATE: &[u8] = include_bytes!("../../config/config.toml");

/// Empty TOML is an uncommissioned station. A partial table, a syntax error
/// and invalid UTF-8 must still surface as configuration failures.
pub fn parse_station(data: &[u8]) -> Result<Option<StationConfig>> {
    let text = std::str::from_utf8(data).context("configuration must be UTF-8")?;
    match StationConfig::parse(text) {
        Ok(cfg) => Ok(Some(cfg)),
        Err(_) if toml::from_str::<toml::Table>(text).is_ok_and(|table| table.is_empty()) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// User-written comments are worth backing up even though they can't start
/// a bridge. Only an untouched package template or whitespace is disposable.
pub fn needs_backup(data: &[u8]) -> bool {
    data != TEMPLATE && !data.iter().all(u8::is_ascii_whitespace)
}

pub struct RadioSelection {
    pub adapter_mac: String,
    pub radio_mac: String,
    /// Only a manual choice overrides GET_DEV_INFO on subsequent connections.
    pub model: Option<Model>,
}

/// Preserve only the top-level mapping. An outdated radio layout or an
/// invalid station setting must not prevent setup from repairing the rest.
pub fn previous_model_map(old: Option<&[u8]>) -> Result<ModelMap> {
    let Some(bytes) = old else {
        return Ok(ModelMap::default());
    };
    let text = std::str::from_utf8(bytes).context("原配置不是 UTF-8，无法读取 [model_map]")?;
    let mut table = match toml::from_str::<toml::Table>(text) {
        Ok(table) => table,
        Err(_) if !text.contains("model_map") => {
            eprintln!("原文件不是有效的 TOML，未找到 model_map，将使用默认映射。");
            return Ok(ModelMap::default());
        }
        Err(e) => return Err(e).context("原配置解析失败，无法保留 [model_map]，请先修复文件"),
    };
    match table.remove("model_map") {
        Some(value) => value
            .try_into()
            .context("原配置 [model_map] 无效，请先修复映射"),
        None => Ok(ModelMap::default()),
    }
}

/// Keep generated settings explicit and readable while using the parser's
/// defaults. TX is always disabled when commissioning, including on replacement.
pub fn render(
    rx: &RadioSelection,
    tx: Option<&RadioSelection>,
    model_map: &ModelMap,
) -> Result<String> {
    let mode = if tx.is_some() { "duplex" } else { "simplex" };
    let cos = match Cos::default() {
        Cos::Audio => "audio",
        Cos::Sq => "sq",
        Cos::InRx => "in_rx",
        Cos::Both => "both",
    };
    let mut text = format!(
        r#"# ht2usrp setup，首次运行禁发。请核对电台及频率后再决定是否启用发射。
mode = "{mode}"
listen_port = {}
asl_port = {}
cos = "{cos}"
tx_enabled = false
expected_tx_hz = 0
lead_ms = {}
watchdog_ms = {}
max_tx_seconds = {}
"#,
        listen_port(),
        asl_port(),
        lead_ms(),
        watchdog_ms(),
        max_tx_seconds()
    );
    text.push('\n');
    text.push_str(&model_map.toml_section());
    for (section, radio) in std::iter::once(("rx", rx)).chain(tx.map(|t| ("tx", t))) {
        // Only checked MACs and a closed set of model names can enter TOML.
        bdaddr(&radio.radio_mac)?;
        bdaddr(&radio.adapter_mac)?;
        text.push_str(&format!(
            "\n[{section}]\naddress = \"{}\"\n",
            radio.radio_mac
        ));
        if let Some(model) = radio.model {
            text.push_str(&format!("model = \"{}\"\n", model.as_str()));
        } else {
            text.push_str("# 省略 model，每次连接时根据 GET_DEV_INFO 和 [model_map] 自动识别。\n");
        }
        text.push_str(&format!(
            "adapter = \"{}\"\ncontrol_channel = 0\naudio_channel = 0\n",
            radio.adapter_mac
        ));
    }
    Ok(text)
}

const MAX_SIZE: u64 = 1024 * 1024;

pub fn previous(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error).context("无法打开配置文件，请检查路径及符号链接"),
    };
    ensure!(
        file.metadata()?.is_file(),
        "仅能写入普通文件，请检查 {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_SIZE, "已有文件过大，拒绝覆盖");
    Ok(Some(bytes))
}

// A separate, persistent inode keeps the lock stable across atomic renames.
// The OS releases it when the descriptor closes, including on process exit.
fn lock_config(path: &Path) -> Result<File> {
    let mut name = OsString::from(".");
    name.push(path.file_name().context("无效配置路径")?);
    name.push(".lock");
    let file = File::from(
        open(
            path.with_file_name(name),
            OFlags::CREATE | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .context("无法打开配置锁文件")?,
    );
    ensure!(file.metadata()?.is_file(), "配置锁必须是普通文件");
    flock(&file, FlockOperation::NonBlockingLockExclusive)
        .context("无法锁定配置，可能有其他向导正在保存")?;
    Ok(file)
}

pub fn save(path: &Path, text: &str, old: Option<&[u8]>) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    temp.as_file().sync_all()?;

    let _lock = lock_config(path)?;
    let check_snapshot = || -> Result<()> {
        ensure!(
            previous(path)?.as_deref() == old,
            "目标文件已变化，请重新运行向导"
        );
        Ok(())
    };
    check_snapshot()?;
    if let Some(bytes) = old.filter(|bytes| needs_backup(bytes)) {
        let mut backup = tempfile::Builder::new()
            .prefix("ht2usrp-")
            .suffix(".toml.bak")
            .tempfile_in(dir)?;
        backup.write_all(bytes)?;
        backup.as_file().sync_all()?;
        let (_, saved) = backup.keep()?;
        eprintln!("原配置已备份至 {}", saved.display());
        // Editors outside the wizard may have changed the target during fsync.
        check_snapshot()?;
    }
    if old.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    File::open(dir)
        .and_then(|directory| directory.sync_all())
        .context("配置已写入，但目录同步失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wizard_uses_parser_defaults() -> Result<()> {
        let defaults = StationConfig::parse("mode='simplex'\n[rx]\naddress='AB:00:00:00:00:01'")?;
        let mut selection = RadioSelection {
            radio_mac: defaults.rx.address.clone(),
            adapter_mac: "AB:00:00:00:00:02".into(),
            model: None,
        };
        let provisional = render(&selection, None, &defaults.model_map)?;
        assert!(!provisional.lines().any(|line| line.starts_with("model =")));
        assert!(provisional.contains(&defaults.model_map.toml_section()));
        assert!(provisional.contains("GET_DEV_INFO"));
        let pending = StationConfig::parse(&provisional)?;
        assert_eq!(pending.model_map, defaults.model_map);
        assert!(pending.rx.model.is_none() && !pending.tx_enabled);
        selection.model = Some(Model::VrN7600);
        let cfg = StationConfig::parse(&render(&selection, None, &defaults.model_map)?)?;
        assert_eq!(cfg.listen_port, defaults.listen_port);
        assert_eq!(cfg.asl_port, defaults.asl_port);
        assert_eq!(cfg.cos, defaults.cos);
        assert_eq!(cfg.lead_ms, defaults.lead_ms);
        assert_eq!(cfg.watchdog_ms, defaults.watchdog_ms);
        assert_eq!(cfg.max_tx_seconds, defaults.max_tx_seconds);
        assert!(!cfg.tx_enabled);
        assert_eq!(cfg.rx.model, selection.model);
        assert_eq!(cfg.rx.adapter, selection.adapter_mac);
        Ok(())
    }

    #[test]
    fn first_setup_protects_changes_and_backs_up_custom_comments() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let comments: &[u8] = b"# Local station notes\n";
        fs::write(&path, comments)?;
        assert!(parse_station(comments)?.is_none());
        assert!(needs_backup(comments));
        assert!(save(&path, "changed", Some(TEMPLATE)).is_err());
        assert_eq!(fs::read(&path)?, comments);
        save(&path, "changed", Some(comments))?;
        let backup = fs::read_dir(dir.path())?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "bak"))
            .context("missing backup of custom comments")?;
        assert_eq!(fs::read(backup.path())?, comments);
        Ok(())
    }

    #[test]
    fn lock_survives_renames_and_releases_on_close() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("node.toml");
        let lock = lock_config(&path)?;
        assert!(save(&path, "attempt", None).is_err());
        assert!(!path.exists());
        let other = dir.path().join("new.toml");
        fs::write(&other, "old")?;
        fs::rename(other, &path)?;
        assert!(save(&path, "attempt", Some(b"old")).is_err());
        drop(lock);
        save(&path, "new", Some(b"old"))?;
        assert_eq!(previous(&path)?.as_deref(), Some(&b"new"[..]));
        Ok(())
    }

    #[test]
    fn refuse_overwriting_changes_and_symlinks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("node.toml");
        fs::write(&path, "changed")?;
        assert!(save(&path, "other", None).is_err());
        assert!(save(&path, "other", Some(b"before")).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(save(&link, "other", Some(b"changed")).is_err());
        let blocked = dir.path().join("other.toml");
        std::os::unix::fs::symlink(&path, dir.path().join(".other.toml.lock"))?;
        assert!(save(&blocked, "other", None).is_err());
        assert!(!blocked.exists());
        assert_eq!(fs::read_to_string(&path)?, "changed");
        Ok(())
    }

    #[test]
    fn review_concurrent_save_allows_one_writer_per_snapshot() {
        // Stress test. A serial scheduler may not expose the race in a single run.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let old = vec![b'A'; 1024 * 1024];
        fs::write(&path, &old).unwrap();
        let gate = std::sync::Barrier::new(8);
        let successes: usize = std::thread::scope(|scope| {
            let mut joins = Vec::new();
            for i in 0..8 {
                let (gate, old, path) = (&gate, &old, &path);
                joins.push(scope.spawn(move || {
                    gate.wait();
                    save(path, &format!("wizard{i}"), Some(old)).is_ok() as usize
                }));
            }
            joins.into_iter().map(|task| task.join().unwrap()).sum()
        });
        assert_eq!(successes, 1);
        let mut backups = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "bak"));
        assert_eq!(fs::read(backups.next().unwrap()).unwrap(), old);
        assert!(backups.next().is_none());
    }
}
