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
