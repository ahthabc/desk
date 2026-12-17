//! 设备私钥和固定的签名公钥作为一份记录原子落盘。令牌绝不落盘。
use anyhow::{Result, ensure};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

/// The notes start over past this size, keeping one earlier copy.
const NOTES_LIMIT: u64 = 64 * 1024;
/// How many of them `desk-agent log` prints.
const NOTES_SHOWN: usize = 80;
/// How many of them a remote reader is sent, and in how many bytes at most: the answer
/// is one signal message, and the server reads none larger than 64 KiB.
const NOTES_SENT: usize = 200;
const NOTES_SENT_BYTES: usize = 48 * 1024;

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
        #[cfg(windows)]
        crate::windows::approval::remove(self)?;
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

    /// One line for an administrator to read later with `desk-agent log`: what the
    /// service could not tell anyone at the time. The same line in a row is written
    /// once. Past the limit the file starts over and keeps one earlier copy.
    pub fn note(&self, text: &str) {
        // The last line of one process. A poisoned lock still holds it.
        static LAST: Mutex<Option<String>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if last.as_deref() == Some(text) {
            return;
        }
        *last = Some(text.to_owned());
        let _ = self.write_note(&format!("{} {text}\n", stamp()));
    }

    fn write_note(&self, line: &str) -> std::io::Result<()> {
        let path = self.0.join("notes.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > NOTES_LIMIT) {
            fs::rename(&path, self.0.join("notes.1.log"))?;
        }
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(line.as_bytes())
    }

    /// The last lines noted, oldest first. Nothing noted is an empty answer.
    pub fn notes(&self) -> Result<Vec<String>> {
        self.tail(NOTES_SHOWN, usize::MAX)
    }

    /// The same for a reader on the server: more lines, in no more than one message.
    pub fn recent_notes(&self) -> Result<Vec<String>> {
        self.tail(NOTES_SENT, NOTES_SENT_BYTES)
    }

    /// The earlier copy counts too: a file that just started over holds little.
    fn tail(&self, lines: usize, bytes: usize) -> Result<Vec<String>> {
        let mut text = String::new();
        for name in ["notes.1.log", "notes.log"] {
            match fs::read_to_string(self.0.join(name)) {
                Ok(part) => text.push_str(&part),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let mut left = bytes;
        let mut kept: Vec<String> = text
            .lines()
            .rev()
            .take(lines)
            .take_while(|line| {
                let fits = line.len() < left;
                left = left.saturating_sub(line.len() + 1);
                fits
            })
            .map(str::to_owned)
            .collect();
        kept.reverse();
        Ok(kept)
    }
}

/// Now, in UTC, to the millisecond: a worker and its service write of the same moment.
fn stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03} UTC", civil(now.as_secs()), now.subsec_millis())
}

/// Seconds since the epoch as `YYYY-MM-DD HH:MM:SS`, in UTC: the same on every machine
/// an administrator reads, and no library of calendars for one line.
fn civil(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        year + i64::from(month <= 2),
        month,
        day,
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod notes {
    use super::*;

    #[test]
    fn the_time_is_the_calendar_and_not_the_clock_of_this_machine() {
        assert_eq!(civil(0), "1970-01-01 00:00:00");
        assert_eq!(civil(1_797_379_200), "2026-12-16 00:00:00");
        assert_eq!(civil(1_797_379_199), "2026-12-15 23:59:59");
        // To the millisecond: a worker and its service tell the same moment apart.
        let now = stamp();
        assert_eq!(now.len(), "2026-12-16 00:00:00.000 UTC".len(), "{now}");
        assert!(
            now.starts_with("20") && now.ends_with(" UTC") && now.as_bytes()[19] == b'.',
            "{now}"
        );
    }

    #[test]
    fn a_line_is_written_once_in_a_row_and_old_ones_make_room() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        // Nothing noted is no failure and no line.
        assert!(store.notes()?.is_empty());
        let text = format!("note {}", std::process::id());
        store.note(&text);
        store.note(&text);
        let lines = store.notes()?;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with(&format!(" UTC {text}")), "{}", lines[0]);
        // Past the limit the file starts over and keeps one earlier copy.
        for i in 0..4000 {
            store.note(&format!("line {i:04} {}", "x".repeat(16)));
        }
        assert!(store.0.join("notes.1.log").is_file());
        let lines = store.notes()?;
        assert!(lines.len() <= NOTES_SHOWN, "{}", lines.len());
        assert!(
            lines.last().is_some_and(|last| last.contains("line 3999 ")),
            "{lines:?}"
        );
        Ok(())
    }

    #[test]
    fn a_remote_reader_gets_the_latest_lines_that_fit_one_message() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        assert!(store.recent_notes()?.is_empty());
        // More lines than are sent: the latest ones, oldest first.
        for i in 0..NOTES_SENT + 50 {
            store.note(&format!("short {i:04}"));
        }
        let lines = store.recent_notes()?;
        assert_eq!(lines.len(), NOTES_SENT);
        assert!(lines[0].ends_with(" short 0050"), "{}", lines[0]);
        assert!(lines[NOTES_SENT - 1].ends_with(&format!(" short {:04}", NOTES_SENT + 49)));
        // Long lines: as many of the latest as the size allows, never a cut one.
        for i in 0..NOTES_SENT {
            store.note(&format!("long {i:04} {}", "x".repeat(1000)));
        }
        let lines = store.recent_notes()?;
        let size: usize = lines.iter().map(|line| line.len() + 1).sum();
        assert!(
            size <= NOTES_SENT_BYTES && size > NOTES_SENT_BYTES - 2000,
            "{size}"
        );
        assert!(lines.iter().all(|line| line.ends_with("xxxx")));
        assert!(
            lines
                .last()
                .unwrap()
                .contains(&format!(" long {:04} ", NOTES_SENT - 1))
        );
        // The file just started over: the earlier copy still counts.
        assert!(store.0.join("notes.1.log").is_file());
        fs::write(
            store.0.join("notes.log"),
            "2026-12-17 00:00:00.000 UTC fresh\n",
        )?;
        let lines = store.recent_notes()?;
        assert!(
            lines.len() > 1 && lines.last().unwrap().ends_with(" fresh"),
            "{lines:?}"
        );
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
