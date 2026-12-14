#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod recheck;
#[cfg(windows)]
mod windows;
mod worker;
#[cfg(windows)]
use windows as platform;
mod bridge;
mod desktop;
mod enroll;
mod gate;
mod ipc;
mod storage;
#[cfg(any(windows, test))]
mod supervise;
use anyhow::{Result, bail};
use bridge::Hub;
use desk_auth::TicketVerifier;
use desk_net::{Device, Network};
use enroll::Identity;
use std::{fs, io::Write, time::Duration};
use storage::Store;
use tokio::time::{interval, sleep};

fn report(store: &Store, id: &Identity, hub: &Hub) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(&store.0)?;
    write!(
        file,
        "device={} {}",
        id.reply.device_id,
        hub.summary(&id.reply.state)
    )?;
    file.persist(store.0.join("status"))?;
    Ok(())
}

fn status(store: &Store) -> Result<String> {
    if !store.enrolled()? {
        return Ok("state=unenrolled signal=offline worker=offline".into());
    }
    let id = Identity::read(store)?;
    let path = store.0.join("status");
    if let Ok(m) = path.symlink_metadata() {
        if m.is_file()
            && m.modified()?
                .elapsed()
                .is_ok_and(|t| t < Duration::from_secs(4))
        {
            let summary = fs::read_to_string(path)?;
            if summary.starts_with(&format!("device={} ", id.reply.device_id)) {
                return Ok(summary);
            }
        }
    }
    Ok(format!(
        "device={} state={} signal=offline worker=offline",
        id.reply.device_id, id.reply.state
    ))
}

async fn monitor(store: &Store, id: &Identity, hub: &Hub) -> Result<()> {
    let mut tick = interval(Duration::from_millis(250));
    let mut next = 0;
    let original = fs::metadata(store.0.join("identity"))?.modified()?;
    loop {
        tick.tick().await;
        if !store.enrolled()? || fs::metadata(store.0.join("identity"))?.modified()? != original {
            return Ok(());
        }
        if next == 0 {
            report(store, id, hub)?;
        }
        next = (next + 1) % 4;
    }
}

async fn service() -> Result<()> {
    let store = Store::system()?;
    let _service = store.lock("service.lock")?;
    loop {
        if !store.enrolled()? {
            sleep(Duration::from_secs(1)).await;
            continue;
        }
        let id = Identity::read(&store)?;
        let name = &id.reply.device_id;
        let hub = Hub::default();
        let verifier = TicketVerifier::new(name, vec![id.signer()?]);
        let net =
            Network::bind("[::]:0".parse()?).or_else(|_| Network::bind("0.0.0.0:0".parse()?))?;
        let device = Device::new(net, id.key(), verifier);
        tokio::select! {
            result = desk_session::run_device(device,id.signal()?,name.clone(),hub.clone()) => result?,
            result = platform::serve(&store,&hub) => result?,
            result = monitor(&store,&id,&hub) => result?,
        }
        if hub.deleted_by_server() {
            let _lock = store.lock("enrollment.lock")?;
            if store.enrolled()? && Identity::read(&store)?.reply.device_id == *name {
                store.clear()?;
            }
        }
    }
}

const HELP: &str = "desk-agent enroll --server https://HOST [--token TOKEN] [--ca FILE.pem]\ndesk-agent config secure-desktop on|off  (Windows, macOS)\ndesk-agent console [--watch]  (Windows, read-only)\ndesk-agent status | unenroll | service | worker | desktop";

/// Local administrator switch for the Windows secure desktop (design 4.2) and
/// the macOS lock screen.
/// The running service rereads it within half a second.
fn configure_secure_desktop(store: &Store, value: &str) -> Result<String> {
    let enabled = match value {
        "on" => true,
        "off" => false,
        _ => bail!(HELP),
    };
    if !cfg!(any(windows, target_os = "macos")) {
        bail!("安全桌面访问仅支持 Windows 和 macOS 独立服务");
    }
    // sudo keeps the administrator's own name in SUDO_USER.
    let actor = ["USERNAME", "SUDO_USER", "USER"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "unknown".into());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?;
    store.set_secure_switch(enabled, &actor, now)?;
    Ok(format!("secure_desktop={}", store.secure_switch().label()))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        #[cfg(windows)]
        Some("console") if args.len() == 1 || args.len() == 2 && args[1] == "--watch" => {
            runtime()?.block_on(windows::console_diagnostic(args.len() == 2))?
        }
        #[cfg(windows)]
        Some("display") if args.len() == 3 => println!("{}", windows::display::manage(&args[2])?),
        Some("desktop") if args.len() == 1 => desktop::run()?,
        // Asked by a running worker; see recheck.rs.
        #[cfg(target_os = "macos")]
        Some("permissions") if args.len() == 1 => std::process::exit(desk_capture::permissions()),
        Some("worker") if args.len() == 1 => runtime()?.block_on(platform::worker_main())?,
        Some("service") if args.len() == 1 => {
            #[cfg(unix)]
            runtime()?.block_on(service())?;
            #[cfg(windows)]
            windows::dispatch()?;
        }
        Some("enroll") => runtime()?.block_on(enroll::enroll(&Store::system()?, &args[1..]))?,
        Some("status") if args.len() == 1 => {
            let store = Store::system()?;
            println!(
                "{} secure_desktop={}",
                status(&store)?,
                store.secure_switch().label()
            );
        }
        Some("config") if args.len() == 3 && args[1] == "secure-desktop" => {
            println!("{}", configure_secure_desktop(&Store::system()?, &args[2])?)
        }
        Some("unenroll") if args.len() == 1 => {
            let store = Store::system()?;
            let _lock = store.lock("enrollment.lock")?;
            store.clear()?;
            println!("state=unenrolled");
        }
        Some("--help" | "-h") => println!("{HELP}"),
        _ => bail!(HELP),
    }
    Ok(())
}

#[cfg(any(windows, test))]
mod virtual_display;

#[cfg(all(test, unix))]
mod config_tests {
    use super::*;

    #[test]
    fn secure_desktop_switch_takes_only_on_or_off_and_skips_linux() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        assert!(configure_secure_desktop(&store, "yes").is_err());
        assert_eq!(store.secure_switch(), storage::Switch::Off);
        assert!(!dir.path().join("audit.log").exists());
        if cfg!(target_os = "macos") {
            assert_eq!(configure_secure_desktop(&store, "on")?, "secure_desktop=on");
            assert_eq!(
                configure_secure_desktop(&store, "off")?,
                "secure_desktop=off"
            );
            assert!(dir.path().join("audit.log").exists());
        } else {
            assert!(configure_secure_desktop(&store, "on").is_err());
            assert_eq!(store.secure_switch(), storage::Switch::Off);
        }
        Ok(())
    }
}
