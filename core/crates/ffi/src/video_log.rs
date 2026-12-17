//! Windows GUI builds have no stderr. Never block the video loop on a log file.
#[cfg(not(windows))]
pub(super) fn record(line: &str) {
    eprintln!("{line}");
}

#[cfg(windows)]
pub(super) fn record(line: &str) {
    use std::sync::LazyLock;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::mpsc;

    static QUEUE: LazyLock<mpsc::Sender<String>> = LazyLock::new(|| {
        let (tx, mut rx) = mpsc::channel::<String>(64);
        if let Some(dir) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
            let dir = std::path::PathBuf::from(dir).join("Desk").join("logs");
            tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    let folder = dir.clone();
                    let _ = tokio::task::spawn_blocking(move || append(&folder, &line)).await;
                }
            });
        }
        tx
    });
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let _ = QUEUE.try_send(format!("unix_ms={ms} {line}"));
}

#[cfg(any(test, windows))]
const LIMIT: u64 = 256 * 1024;

#[cfg(any(test, windows))]
fn append(dir: &std::path::Path, line: &str) -> std::io::Result<()> {
    use std::{fs, io::Write};
    fs::create_dir_all(dir)?;
    let path = dir.join("video.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= LIMIT) {
        fs::rename(&path, dir.join("video.1.log"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{line}")
}

#[cfg(test)]
#[test]
fn rotates_and_keeps_one_previous_log() -> std::io::Result<()> {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("desk-video-test-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("video.log");
    let previous = dir.join("video.1.log");
    for byte in *b"xy" {
        fs::write(&path, vec![byte; LIMIT as usize])?;
        append(&dir, "video stage=published")?;
        assert_eq!(fs::read(&previous)?[0], byte);
        assert_eq!(fs::read_to_string(&path)?.trim(), "video stage=published");
    }
    fs::remove_file(path)?;
    fs::remove_file(previous)?;
    fs::remove_dir(dir)
}
