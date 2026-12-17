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
use anyhow::{Result, bail, ensure};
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

pub(crate) fn status(store: &Store) -> Result<String> {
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
    #[cfg(windows)]
    let (_, enrollment) = id.service_binding()?;
    loop {
        tick.tick().await;
        if !store.enrolled()? || fs::metadata(store.0.join("identity"))?.modified()? != original {
            return Ok(());
        }
        #[cfg(windows)]
        windows::approval::refresh(store, &enrollment, hub);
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
        let enrolled = store.enrolled()?;
        // Best effort: this machine's Desk client reads it to stay out of the way.
        let _ = platform::publish_enrollment(enrolled);
        if !enrolled {
            sleep(Duration::from_secs(1)).await;
            continue;
        }
        let id = Identity::read(&store)?;
        let name = &id.reply.device_id;
        let hub = Hub::default();
        hub.service_log(&store);
        #[cfg(windows)]
        hub.service_store(&store, id.service_binding()?.1);
        let verifier = TicketVerifier::new(name, vec![id.signer()?]);
        let net =
            Network::bind("[::]:0".parse()?).or_else(|_| Network::bind("0.0.0.0:0".parse()?))?;
        let device = Device::new(net, id.key(), verifier);
        let outcome: Result<()> = tokio::select! {
            result = desk_session::run_device(device,id.signal()?,name.clone(),hub.clone()) => result,
            result = platform::serve(&store,&hub) => result,
            result = monitor(&store,&id,&hub) => result,
        };
        if let Err(error) = &outcome {
            // Nobody is told when the service's own loop ends. An administrator can read it.
            store.note(&format!("service loop ended: {error:#}"));
        }
        outcome?;
        if hub.deleted_by_server() {
            let _lock = store.lock("enrollment.lock")?;
            if store.enrolled()? && Identity::read(&store)?.reply.device_id == *name {
                store.clear()?;
            }
        }
    }
}

const HELP: &str = "desk-agent enroll --server https://HOST [--token TOKEN] [--ca FILE.pem]\ndesk-agent console [--watch]  (Windows, read-only)\ndesk-agent status | unenroll | service | worker | secure-worker | desktop\ndesk-agent service-status | account  (Windows, read-only)\ndesk-agent log  (administrator: what the service could not tell anyone)\ndesk-agent unattended status  (Windows, read-only)\ndesk-agent display status | install | remove  (Windows)";

/// What `status` says about the Windows secure desktops: logon, lock and UAC.
/// The server's device policy alone decides whether a ticket may open them.
fn secure_desktop_label() -> &'static str {
    if cfg!(windows) {
        "supported"
    } else {
        "unsupported"
    }
}

pub(crate) fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        #[cfg(windows)]
        Some("unattended") => windows::approval::manage(&args[1..])?,
        #[cfg(windows)]
        Some("console") if args.len() == 1 || args.len() == 2 && args[1] == "--watch" => {
            runtime()?.block_on(windows::console_diagnostic(args.len() == 2))?
        }
        #[cfg(windows)]
        Some("display") => {
            let result = display_action(&args).and_then(windows::display::manage);
            if let Err(error) = &result {
                // Started by the app: its pipe gets the reason. The window that
                // would show it is gone before anyone can read it.
                windows::enroll_gui::report_to(&args, &format!("失败：{error:#}"));
            }
            println!("{}", result?);
        }
        Some("desktop") if args.len() == 1 => desktop::run()?,
        // Asked by a running worker; see recheck.rs.
        #[cfg(target_os = "macos")]
        Some("permissions") if args.len() == 1 => std::process::exit(desk_capture::permissions()),
        Some("worker") if args.len() == 1 => runtime()?.block_on(platform::worker_main())?,
        // Started by the service as LocalSystem on the console's Winlogon desktop.
        #[cfg(windows)]
        Some("secure-worker") if args.len() == 1 => runtime()?.block_on(windows::secure_main())?,
        Some("service") if args.len() == 1 => {
            #[cfg(unix)]
            runtime()?.block_on(service())?;
            #[cfg(windows)]
            windows::dispatch()?;
        }
        // Started from the app's 连接设置. Windows asks for consent, then the
        // administrator confirms the server in the window that follows.
        #[cfg(windows)]
        Some("enroll") if args.iter().skip(1).any(|a| a == "--gui") => {
            let rest: Vec<_> = args[1..]
                .iter()
                .filter(|a| *a != "--gui")
                .cloned()
                .collect();
            windows::enroll_gui::run(windows::enroll_gui::Action::Enroll, &rest)?
        }
        Some("enroll") => {
            let (device, state) =
                runtime()?.block_on(enroll::enroll(&Store::system()?, &args[1..]))?;
            let _ = platform::publish_enrollment(true);
            println!("{device} {state}");
        }
        #[cfg(windows)]
        Some("status") if args.len() == 2 && args[1] == "--gui" => {
            windows::enroll_gui::run(windows::enroll_gui::Action::Status, &[])?
        }
        Some("status") if args.len() == 1 => {
            let store = Store::system()?;
            println!(
                "{} secure_desktop={}",
                status(&store)?,
                secure_desktop_label()
            );
        }
        // Removed on 2026-12-15: the server's device policy is the only key. Say so
        // instead of the generic usage text, for whoever still runs the old command.
        Some("config") if args.len() == 3 && args[1] == "secure-desktop" => {
            bail!("安全桌面访问由后台的设备策略控制，本机开关已移除")
        }
        #[cfg(windows)]
        Some("unenroll") if args.len() == 2 && args[1] == "--gui" => {
            windows::enroll_gui::run(windows::enroll_gui::Action::Unenroll, &[])?
        }
        Some("unenroll") if args.len() == 1 => {
            let store = Store::system()?;
            let _lock = store.lock("enrollment.lock")?;
            store.clear()?;
            let _ = platform::publish_enrollment(false);
            println!("state=unenrolled");
        }
        // Whether the system service exists and runs. No administrator rights needed.
        #[cfg(windows)]
        Some("service-status") if args.len() == 1 => windows::enroll_gui::print_service_status()?,
        // Whether this account may ask Windows for an administrator's consent.
        #[cfg(windows)]
        Some("account") if args.len() == 1 => windows::elevation::print_account()?,
        // The service's notes: why a worker or a desktop was not there. The store
        // admits administrators only, as for everything else in it.
        Some("log") if args.len() == 1 => {
            let store = Store::system()?;
            let lines = store.notes()?;
            if lines.is_empty() {
                println!("nothing noted");
            }
            for line in lines {
                println!("{line}");
            }
        }
        Some("--help" | "-h") => println!("{HELP}"),
        _ => bail!(HELP),
    }
    Ok(())
}

/// The app's local display command is `display` and one word after it, as
/// windows_display.dart starts it. The non-elevated program adds where its
/// elevated child is to report. Anything else is no command of ours.
#[cfg(windows)]
fn display_action(args: &[String]) -> Result<&str> {
    ensure!(
        args.len() == 2 || args.len() == 4 && args[2] == "--result",
        "{HELP}"
    );
    Ok(&args[1])
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn the_display_command_is_the_verb_and_the_action() {
        // Exactly what the app sends; a third word used to be required, which
        // left every display status unanswered.
        assert_eq!(
            display_action(&words(&["display", "status"])).unwrap(),
            "status"
        );
        for not_a_command in [
            words(&["display"]),
            words(&["display", "status", "extra"]),
            words(&["display", "install", "--server", "https://x"]),
        ] {
            assert!(display_action(&not_a_command).is_err(), "{not_a_command:?}");
        }
        // What the non-elevated program adds for the child it starts elevated.
        assert_eq!(
            display_action(&words(&[
                "display",
                "status",
                "--result",
                r"\\.\pipe\DeskAgent.Result.0123456789abcdef0123456789abcdef",
            ]))
            .unwrap(),
            "status"
        );
    }
}

#[cfg(any(windows, test))]
mod virtual_display;
