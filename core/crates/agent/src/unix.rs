use crate::{bridge::Hub, storage::Store, worker};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::Path,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    process::Command,
    time::sleep,
};

#[cfg(target_os = "macos")]
const SOCKET: &str = "/Library/Application Support/Desk/worker.sock";
#[cfg(target_os = "linux")]
const SOCKET: &str = "/var/lib/desk/worker.sock";

pub async fn confirm() -> Result<bool> {
    #[cfg(target_os = "macos")]
    let mut dialog = {
        let mut c = Command::new("/usr/bin/osascript");
        c.args(["-e",r#"display dialog "Allow this remote assistance session to view your screen and, if authorized, control your keyboard and mouse?" with title "Desk" buttons {"Deny","Allow"} default button "Deny" cancel button "Deny""#]);
        c
    };
    #[cfg(target_os = "linux")]
    let mut dialog = {
        let prompt = "Allow this remote assistance session to view your screen and, if authorized, control your keyboard and mouse?";
        if Path::new("/usr/bin/zenity").is_file() {
            let mut c = Command::new("/usr/bin/zenity");
            c.args([
                "--question",
                "--default-cancel",
                "--title=Desk",
                "--text",
                prompt,
            ]);
            c
        } else {
            let mut c = Command::new("/usr/bin/kdialog");
            c.args(["--title", "Desk", "--warningyesno", prompt, "--defaultno"]);
            c
        }
    };
    // 子进程不得读写桌面客户端的控制管道。
    Ok(dialog
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?
        .success())
}

#[cfg(target_os = "macos")]
fn peer(sock: &UnixStream) -> Result<(u32, u32, Option<u64>)> {
    use std::os::fd::AsRawFd;
    let mut token = [0u32; 8];
    let mut len = size_of_val(&token) as libc::socklen_t;
    // audit_token_t 来自内核，val[1,5,6] 分别为 euid、pid、asid。
    let result = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut len,
        )
    };
    ensure!(
        result == 0 && len as usize == size_of_val(&token),
        "missing audit token"
    );
    Ok((token[5], token[1], Some(token[6] as u64)))
}
#[cfg(target_os = "linux")]
fn peer(sock: &UnixStream) -> Result<(u32, u32, Option<u64>)> {
    let cred = sock.peer_cred()?;
    Ok((
        cred.pid().context("missing PID")?.try_into()?,
        cred.uid(),
        None,
    ))
}

fn same_binary(pid: u32) -> Result<bool> {
    #[cfg(target_os = "macos")]
    let path = {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};
        let mut buf = [0u8; 4096];
        let size =
            unsafe { libc::proc_pidpath(pid.try_into()?, buf.as_mut_ptr().cast(), buf.len() as _) };
        ensure!(size > 0);
        PathBuf::from(OsStr::from_bytes(&buf[..size as usize]))
    };
    #[cfg(target_os = "linux")]
    let path = fs::read_link(format!("/proc/{pid}/exe"))?;
    Ok(path.canonicalize()? == std::env::current_exe()?.canonicalize()?)
}

pub async fn serve(store: &Store, hub: &Hub) -> Result<()> {
    // The local key for the macOS lock screen. Reread often so that turning
    // it off takes effect within half a second, as on Windows.
    let switch = async {
        loop {
            hub.set_secure_switch(cfg!(target_os = "macos") && store.secure_switch().enabled());
            sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        result = accept(store, hub) => result,
        never = switch => never,
    }
}

async fn accept(store: &Store, hub: &Hub) -> Result<()> {
    let path = store.0.join("worker.sock");
    if let Ok(m) = path.symlink_metadata() {
        ensure!(m.file_type().is_socket());
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
    loop {
        let (socket, _) = listener.accept().await?;
        let Ok((pid, uid, audit)) = peer(&socket) else {
            continue;
        };
        if uid == 0 || !same_binary(pid).unwrap_or(false) {
            continue;
        }
        while !hub.enabled() {
            sleep(Duration::from_millis(500)).await;
            if !same_binary(pid).unwrap_or(false) {
                break;
            }
        }
        let _ = hub
            .bridge(socket, || {
                desk_capture::peer_session(audit.map_or(pid, |a| a as u32), uid)
                    .filter(|id| audit.is_none_or(|a| a == *id))
            })
            .await;
    }
}

pub async fn worker_main() -> Result<()> {
    ensure!(unsafe { libc::geteuid() } != 0, "worker 需使用普通用户运行");
    loop {
        if let Ok(socket) = UnixStream::connect(Path::new(SOCKET)).await {
            let (_, uid, _) = peer(&socket).context("无法验证服务身份")?;
            ensure!(uid == 0, "未授权的本地服务");
            let _ = worker::run(socket).await;
        }
        sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connected_peer_identity_comes_from_the_kernel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ipc");
        let listener = UnixListener::bind(&path)?;
        let (_client, accepted) = tokio::try_join!(UnixStream::connect(path), listener.accept())?;
        let (pid, uid, _) = peer(&accepted.0)?;
        assert_eq!((pid, uid), (std::process::id(), unsafe { libc::geteuid() }));
        assert!(same_binary(pid)?);
        Ok(())
    }
}
