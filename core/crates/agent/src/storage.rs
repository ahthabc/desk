//! 设备私钥和固定的签名公钥作为一份记录原子落盘。令牌绝不落盘。
use anyhow::{Result, ensure};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::{fs, io::Write, path::PathBuf};
use tempfile::NamedTempFile;

pub struct Store(pub PathBuf);

impl Store {
    pub fn system() -> Result<Self> {
        #[cfg(unix)]
        ensure!(unsafe { libc::geteuid() } == 0, "需要管理员权限");
        #[cfg(target_os = "macos")]
        let path = "/Library/Application Support/Desk".into();
        #[cfg(target_os = "linux")]
        let path = "/var/lib/desk".into();
        #[cfg(windows)]
        let path = crate::windows::storage_dir()?;
        let store = Self(path);
        #[cfg(unix)]
        if !store.0.try_exists()? {
            fs::DirBuilder::new().mode(0o711).create(&store.0)?;
            fs::set_permissions(&store.0, fs::Permissions::from_mode(0o711))?;
        }
        store.verify()?;
        Ok(store)
    }

    fn verify(&self) -> Result<()> {
        let dir = self.0.symlink_metadata()?;
        ensure!(dir.is_dir(), "设备目录无效");
        #[cfg(unix)]
        ensure!(
            dir.uid() == unsafe { libc::geteuid() } && dir.mode() & 0o022 == 0,
            "设备目录不安全"
        );
        Ok(())
    }

    pub fn lock(&self, name: &str) -> Result<fs::File> {
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.join(name))?;
        fs2::FileExt::try_lock_exclusive(&lock)?;
        Ok(lock)
    }

    pub fn enrolled(&self) -> Result<bool> {
        Ok(self.0.join("identity").try_exists()?)
    }

    pub fn clear(&self) -> Result<()> {
        if self.0.join("status").try_exists()? {
            fs::remove_file(self.0.join("status"))?;
        }
        if self.enrolled()? {
            fs::remove_file(self.0.join("identity"))?;
            #[cfg(unix)]
            fs::File::open(&self.0)?.sync_all()?;
        }
        Ok(())
    }

    pub fn create(&self, data: &[u8]) -> Result<()> {
        self.verify()?;
        let mut file = NamedTempFile::new_in(&self.0)?;
        #[cfg(unix)]
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        #[cfg(windows)]
        let data = &crate::windows::dpapi(data, true)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.0.join("identity"))?;
        #[cfg(unix)]
        fs::File::open(&self.0)?.sync_all()?;
        Ok(())
    }

    pub fn load(&self) -> Result<Vec<u8>> {
        self.verify()?;
        let path = self.0.join("identity");
        let m = path.symlink_metadata()?;
        ensure!(m.is_file() && m.len() < 2 << 20, "设备记录无效");
        #[cfg(unix)]
        ensure!(
            m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o777 == 0o600 && m.nlink() == 1,
            "设备记录不安全"
        );
        let data = fs::read(path)?;
        #[cfg(windows)]
        let data = crate::windows::dpapi(&data, false)?;
        Ok(data)
    }
}
/// 本机管理员的安全桌面开关，见安全桌面设计 4.2 节。缺失、损坏或不安全时一律视为关闭。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Off,
    On,
    Invalid(&'static str),
}

impl Switch {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn enabled(self) -> bool {
        self == Switch::On
    }
    pub fn label(self) -> &'static str {
        match self {
            Switch::Off => "off",
            Switch::On => "on",
            Switch::Invalid(_) => "invalid",
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SwitchRecord {
    version: u32,
    enabled: bool,
    changed_at_ms: i64,
}

const SWITCH: &str = "secure-desktop";
const AUDIT: &str = "audit.log";
const AUDIT_LIMIT: u64 = 1 << 20;

impl Store {
    pub fn secure_switch(&self) -> Switch {
        let path = self.0.join(SWITCH);
        let m = match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Switch::Off,
            Err(_) => return Switch::Invalid("unreadable"),
            Ok(m) => m,
        };
        if self.verify().is_err() || !m.is_file() || m.len() > 4096 {
            return Switch::Invalid("unsafe");
        }
        #[cfg(unix)]
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o777 != 0o600 || m.nlink() != 1 {
            return Switch::Invalid("unsafe");
        }
        let Ok(data) = fs::read(&path) else {
            return Switch::Invalid("unreadable");
        };
        match serde_json::from_slice::<SwitchRecord>(&data) {
            Ok(r) if r.version == 1 && r.enabled => Switch::On,
            Ok(r) if r.version == 1 => Switch::Off,
            _ => Switch::Invalid("malformed"),
        }
    }

    /// Enabling is refused unless it is audited. Disabling always takes effect
    /// first and only then reports a failed audit record.
    pub fn set_secure_switch(&self, enabled: bool, actor: &str, now_ms: i64) -> Result<()> {
        self.verify()?;
        self.write_switch(enabled, now_ms)?;
        let action = if enabled {
            "secure_desktop.on"
        } else {
            "secure_desktop.off"
        };
        if let Err(err) = self.audit(action, actor, now_ms) {
            if enabled {
                self.write_switch(false, now_ms)?;
            }
            return Err(err.context("本机审计记录写入失败"));
        }
        Ok(())
    }

    fn write_switch(&self, enabled: bool, now_ms: i64) -> Result<()> {
        let mut file = NamedTempFile::new_in(&self.0)?;
        #[cfg(unix)]
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(
            &mut file,
            &SwitchRecord {
                version: 1,
                enabled,
                changed_at_ms: now_ms,
            },
        )?;
        file.as_file().sync_all()?;
        file.persist(self.0.join(SWITCH))?;
        #[cfg(unix)]
        fs::File::open(&self.0)?.sync_all()?;
        Ok(())
    }

    fn audit(&self, action: &str, actor: &str, now_ms: i64) -> Result<()> {
        let path = self.0.join(AUDIT);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > AUDIT_LIMIT)
        {
            fs::rename(&path, self.0.join("audit.log.1"))?;
        }
        let mut options = fs::File::options();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        let line = serde_json::json!({"atMs": now_ms, "action": action, "actor": actor});
        writeln!(file, "{line}")?;
        file.sync_all()?;
        Ok(())
    }
}

#[cfg(all(test, windows))]
#[test]
fn identity_is_dpapi_protected_and_never_overwritten() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store(dir.path().to_owned());
    store.create(b"test identity")?;
    assert!(store.create(b"replacement").is_err());
    let protected = fs::read(store.0.join("identity"))?;
    assert_ne!(protected, b"test identity");
    assert_eq!(crate::windows::dpapi(&protected, false)?, b"test identity");
    assert_eq!(store.load()?, b"test identity");
    store.clear()?;
    assert!(!store.enrolled()?);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn identity_is_private_and_never_overwritten() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        store.create(b"private")?;
        assert!(store.create(b"replace").is_err());
        assert_eq!(store.load()?, b"private");
        let path = dir.path().join("identity");
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(store.load().is_err());
        Ok(())
    }

    fn audit(dir: &std::path::Path) -> Vec<serde_json::Value> {
        fs::read_to_string(dir.join("audit.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn secure_switch_defaults_off_and_is_private() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        assert_eq!(store.secure_switch(), Switch::Off);
        store.set_secure_switch(true, "admin", 10)?;
        assert_eq!(store.secure_switch(), Switch::On);
        let mode = fs::metadata(dir.path().join("secure-desktop"))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        store.set_secure_switch(false, "admin", 20)?;
        assert_eq!(store.secure_switch(), Switch::Off);
        let log = audit(dir.path());
        assert_eq!(log.len(), 2);
        assert_eq!(log[0]["action"], "secure_desktop.on");
        assert_eq!(log[0]["actor"], "admin");
        assert_eq!(log[0]["atMs"], 10);
        assert_eq!(log[1]["action"], "secure_desktop.off");
        Ok(())
    }

    #[test]
    fn damaged_or_unsafe_switch_fails_closed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        let path = dir.path().join("secure-desktop");
        let write = |data: &[u8]| -> Result<()> {
            let _ = fs::remove_file(&path);
            fs::write(&path, data)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            Ok(())
        };
        for data in [
            &b"{"[..],
            br#"{"version":1,"enabled":"yes","changedAtMs":1}"#,
            br#"{"version":2,"enabled":true,"changedAtMs":1}"#,
            br#"{"version":1,"enabled":true,"changedAtMs":1,"extra":1}"#,
        ] {
            write(data)?;
            assert!(
                matches!(store.secure_switch(), Switch::Invalid(_)),
                "{data:?}"
            );
        }
        write(&vec![b' '; 8192])?;
        assert!(matches!(store.secure_switch(), Switch::Invalid(_)));
        store.set_secure_switch(true, "admin", 1)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(store.secure_switch(), Switch::Invalid(_)));
        fs::remove_file(&path)?;
        let elsewhere = dir.path().join("elsewhere");
        fs::write(
            &elsewhere,
            br#"{"version":1,"enabled":true,"changedAtMs":1}"#,
        )?;
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600))?;
        symlink(&elsewhere, &path)?;
        assert!(matches!(store.secure_switch(), Switch::Invalid(_)));
        assert!(!store.secure_switch().enabled());
        Ok(())
    }

    #[test]
    fn enabling_needs_an_audit_record_but_disabling_never_waits_for_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        // An unwritable audit log: a directory in its place.
        fs::create_dir(dir.path().join("audit.log"))?;
        assert!(store.set_secure_switch(true, "admin", 1).is_err());
        assert_eq!(store.secure_switch(), Switch::Off);
        fs::remove_dir(dir.path().join("audit.log"))?;
        store.set_secure_switch(true, "admin", 2)?;
        fs::remove_file(dir.path().join("audit.log"))?;
        fs::create_dir(dir.path().join("audit.log"))?;
        assert!(store.set_secure_switch(false, "admin", 3).is_err());
        assert_eq!(store.secure_switch(), Switch::Off);
        Ok(())
    }

    #[test]
    fn symlinks_and_writable_directories_are_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("elsewhere");
        fs::write(&key, b"private")?;
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
        let store = Store(dir.path().to_owned());
        symlink(&key, dir.path().join("identity"))?;
        assert!(store.load().is_err());
        fs::remove_file(dir.path().join("identity"))?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777))?;
        assert!(store.create(b"private").is_err());
        Ok(())
    }
}
