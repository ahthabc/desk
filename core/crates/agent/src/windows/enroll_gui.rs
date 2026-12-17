//! The system service's enrollment, unenrollment and status, started from the
//! app's 连接设置 instead of an administrator's terminal.
//!
//! The caller is an administrator's ordinary process: Windows asks for consent
//! (UAC). The elevated child then shows the administrator the server and the CA
//! it was given and asks them to confirm *those*, because both come from the
//! caller and the service runs as LocalSystem.
use super::elevation::Standing;
use super::*;
use crate::enroll;
use anyhow::{Context, bail};
use desk_net::signal::Signal;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tokio::{io::AsyncReadExt, net::windows::named_pipe::NamedPipeServer};
use windows_sys::Win32::System::{Console::*, Services::*};

/// The console code page for UTF-8.
const CP_UTF8: u32 = 65001;

/// Where an elevated process may write its outcome: a pipe the caller made. The
/// prefix and the length are all it may be told, so that "report here" can
/// never become "write anywhere".
const RESULT_PREFIX: &str = r"\\.\pipe\DeskAgent.Result.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Enroll,
    Unenroll,
    Status,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Self::Enroll => "enroll",
            Self::Unenroll => "unenroll",
            Self::Status => "status",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Enroll => "Desk 设备服务入网",
            Self::Unenroll => "Desk 设备服务退网",
            Self::Status => "Desk 设备服务状态",
        }
    }
}

/// What the caller passed, checked before anything is shown or run.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub action: Action,
    pub server: Option<String>,
    pub ca: Option<PathBuf>,
    /// The pipe the caller made for the outcome, see `result_pipe`.
    pub result: Option<String>,
}

pub fn parse(action: Action, args: &[String]) -> Result<Request> {
    let mut request = Request {
        action,
        server: None,
        ca: None,
        result: None,
    };
    ensure!(
        action == Action::Enroll || args.is_empty(),
        "该操作不接受参数"
    );
    if action != Action::Enroll {
        return Ok(request);
    }
    ensure!(args.len() % 2 == 0, "缺少入网参数");
    for pair in args.chunks_exact(2) {
        let value = pair[1].as_str();
        let taken = match pair[0].as_str() {
            "--server" => request.server.replace(value.to_owned()).is_some(),
            "--ca" => request.ca.replace(PathBuf::from(value)).is_some(),
            "--result" => {
                ensure!(valid_result(value), "结果管道名无效");
                request.result.replace(value.to_owned()).is_some()
            }
            // A token on a command line is visible to every account of this machine.
            "--token" => bail!("图形界面入网不支持令牌，请用命令行 desk-agent enroll --token"),
            _ => bail!("未知入网参数"),
        };
        ensure!(!taken && !value.is_empty(), "入网参数重复或为空");
    }
    Signal::new(request.server.as_deref().context("缺少 --server")?, None)?;
    Ok(request)
}

/// The elevated child's arguments. A Windows path cannot hold a quote.
fn command_line(request: &Request) -> String {
    let mut args = vec![request.action.verb().to_owned(), "--gui".to_owned()];
    if let Some(server) = &request.server {
        args.extend(["--server".to_owned(), server.clone()]);
    }
    if let Some(ca) = &request.ca {
        args.extend(["--ca".to_owned(), format!("\"{}\"", ca.display())]);
    }
    if let Some(name) = &request.result {
        args.extend(["--result".to_owned(), format!("\"{name}\"")]);
    }
    args.join(" ")
}

fn valid_result(name: &str) -> bool {
    name.strip_prefix(RESULT_PREFIX).is_some_and(|tail| {
        tail.len() == 32
            && tail
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

/// The caller's end of the report. The pipe is made before anything is
/// elevated, its name travels on the child's command line, and the child writes
/// its outcome there, so that the app can show it without a window that closes
/// on Enter. A pipe needs a runtime, so that lives here as well.
pub(super) struct Outcome {
    runtime: tokio::runtime::Runtime,
    name: String,
    pipe: NamedPipeServer,
}

impl Outcome {
    pub(super) fn new() -> Result<Self> {
        let runtime = crate::runtime()?;
        let (name, pipe) = {
            let _inside = runtime.enter();
            result_pipe()?
        };
        Ok(Self {
            runtime,
            name,
            pipe,
        })
    }

    /// For the child's command line.
    pub(super) fn argument(&self) -> String {
        format!("--result \"{}\"", self.name)
    }

    /// What the child wrote before it exited, see `relayed`.
    pub(super) fn from(self, child: u32) -> Option<String> {
        self.runtime.block_on(relayed(self.pipe, child))
    }
}

/// A SID as Windows writes it, so that it cannot bring anything into an access
/// list.
fn sid_form(text: &str) -> bool {
    text.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    })
}

/// The pipe the caller makes for the outcome. The elevated child is this
/// account with its second token, or, under Windows 11's administrator
/// protection, a system-managed administrator account: both must be able to
/// write here. Nobody else is admitted, and the caller still checks that the
/// writer is the child it started.
fn result_pipe() -> Result<(String, NamedPipeServer)> {
    let name = format!("{RESULT_PREFIX}{}", hex::encode(rand::random::<[u8; 16]>()));
    let user = elevation::user_sid()?;
    ensure!(sid_form(&user), "cannot read the account");
    let server = pipe(
        &name,
        &format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user})"),
    )?;
    Ok((name, server))
}

/// What the child wrote to the pipe: only from that child, since any process
/// of this account could open the pipe first.
pub(super) async fn relayed(pipe: NamedPipeServer, child: u32) -> Option<String> {
    timeout(Duration::from_secs(3), async {
        let mut pipe = pipe;
        pipe.connect().await?;
        let mut pid = 0;
        unsafe {
            check(GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid))?;
        }
        ensure!(pid == child, "another program answered");
        let mut text = String::new();
        pipe.read_to_string(&mut text).await?;
        Ok::<_, anyhow::Error>(Some(text.trim().to_owned()).filter(|text| !text.is_empty()))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
}

/// The outcome, to the caller's pipe. Nothing is written anywhere else.
fn report(name: &str, text: &str) {
    if !valid_result(name) {
        return;
    }
    if let Ok(mut pipe) = fs::OpenOptions::new().write(true).open(name) {
        let _ = pipe.write_all(text.as_bytes());
    }
}

/// For a process started with a command line that names a pipe: report there.
pub(crate) fn report_to(args: &[String], text: &str) {
    for pair in args.windows(2) {
        if pair[0] == "--result" {
            report(&pair[1], text);
        }
    }
}

/// SHA-256 of every certificate in the CA file, the way the app shows it.
fn fingerprints(path: &Path) -> Result<Vec<String>> {
    let data = fs::read(path)?;
    ensure!(!data.is_empty() && data.len() <= 256 * 1024, "CA 文件无效");
    Ok(enroll::certificates(&data)?
        .iter()
        .map(|der| {
            Sha256::digest(der.as_ref())
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        })
        .collect())
}

/// What the administrator confirms: the destination, not merely the program.
fn summary(request: &Request) -> Result<String> {
    Ok(match request.action {
        Action::Enroll => {
            let ca = match &request.ca {
                Some(path) => format!("SHA-256 {}", fingerprints(path)?.join("、")),
                None => "使用系统信任的证书".to_owned(),
            };
            format!(
                "服务器：{}\nCA 证书：{ca}\n本机的 Desk 服务（LocalSystem）将连接上述服务器，\
                 设备先等待后台审批。",
                request.server.as_deref().unwrap_or_default()
            )
        }
        Action::Unenroll => "本机将不再连接服务器，后台的设备记录保留。".to_owned(),
        Action::Status => String::new(),
    })
}

/// A Chinese input method may type the letter full width. It still means yes.
fn narrow(answer: &str) -> String {
    answer
        .chars()
        .map(|c| match c as u32 {
            full @ 0xFF01..=0xFF5E => char::from_u32(full - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

fn accepted(answer: &str) -> bool {
    matches!(
        narrow(answer).trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "是"
    )
}

fn ask(prompt: &str) -> bool {
    println!("{prompt}");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).is_ok() && accepted(&answer)
}

/// Does it, and gives the one line that says how it went.
fn perform(request: &Request) -> Result<String> {
    let store = Store::system()?;
    Ok(match request.action {
        Action::Enroll => {
            let mut args = vec![
                "--server".to_owned(),
                request.server.clone().context("缺少 --server")?,
            ];
            if let Some(ca) = &request.ca {
                args.extend(["--ca".to_owned(), ca.display().to_string()]);
            }
            let (device, state) = crate::runtime()?.block_on(enroll::enroll(&store, &args))?;
            let _ = super::publish_enrollment(true);
            format!(
                "设备 {device}：{}",
                if state == "active" {
                    "已激活"
                } else {
                    "等待后台审批，通过后本机会在后台上线"
                }
            )
        }
        Action::Unenroll => {
            let _lock = store.lock("enrollment.lock")?;
            store.clear()?;
            let _ = super::publish_enrollment(false);
            "本机已退网。".to_owned()
        }
        Action::Status => crate::status(&store)?,
    })
}

/// The elevated process: a UTF-8 console, the destination, the question, the
/// outcome, and a pause so that the window does not close on its result. The
/// last line goes to the caller as well, for the app to keep showing.
fn child(request: &Request) -> i32 {
    unsafe {
        SetConsoleOutputCP(CP_UTF8);
        SetConsoleCP(CP_UTF8);
    }
    let mut last = String::new();
    let outcome = (|| -> Result<i32> {
        println!("{}\n", request.action.title());
        if request.action != Action::Status {
            println!("{}\n", summary(request)?);
            let what = if request.action == Action::Enroll {
                "入网"
            } else {
                "退网"
            };
            if !ask(&format!("确认{what}？[Y/N]")) {
                last = "已取消，本机没有改动。".to_owned();
                println!("{last}");
                return Ok(1);
            }
        }
        last = perform(request)?;
        println!("{last}");
        Ok(0)
    })();
    let code = match outcome {
        Ok(code) => code,
        Err(error) => {
            last = format!("失败：{error:#}");
            println!("{last}");
            1
        }
    };
    if let Some(name) = &request.result {
        report(name, &last);
    }
    println!("\n按回车关闭此窗口。");
    let _ = io::stdout().flush();
    let _ = io::stdin().read_line(&mut String::new());
    code
}

/// What a `--gui` process does before anything else.
#[derive(Debug, PartialEq)]
enum Step {
    /// The elevated child the caller started: it has the window in which the
    /// destination is shown and the question asked.
    Child,
    /// An administrator's own session: Windows may ask that administrator.
    Ask,
    /// A standard account would turn the prompt into somebody else's credentials.
    Refuse,
}

/// `started` tells whether this is the child the caller started, which is the
/// only `--gui` process told where to report. An app that runs elevated itself,
/// as on a machine without UAC, has no window to ask in: it starts one.
fn step(standing: Standing, started: bool) -> Step {
    match (standing, started) {
        (Standing::Elevated, true) => Step::Child,
        (Standing::Standard, _) => Step::Refuse,
        // Told where to report but not elevated: it is nobody's window.
        _ => Step::Ask,
    }
}

pub fn run(action: Action, args: &[String]) -> Result<()> {
    let mut request = parse(action, args)?;
    match step(elevation::standing(), request.result.is_some()) {
        Step::Child => std::process::exit(child(&request)),
        // Only an administrator's own session may ask for consent here.
        Step::Ask => {}
        Step::Refuse => bail!("请使用管理员账户登录 Windows 后再操作"),
    }
    let _apartment = elevation::Apartment::enter()?;
    // The child's window shows what happened and closes on Enter. Its last
    // line comes back here too, so that the app can say why, or that the
    // administrator said no.
    let outcome = Outcome::new()?;
    request.result = Some(outcome.name.clone());
    let (pid, code) = elevation::run_elevated(&command_line(&request))?;
    let text = outcome.from(pid);
    if code != 0 {
        bail!(
            "{}",
            text.as_deref()
                .unwrap_or("操作未完成，失败原因显示在弹出的管理员窗口里")
        );
    }
    if let Some(text) = text {
        println!("{text}");
    }
    Ok(())
}

/// Whether the DeskAgent service exists, and whether it runs. No administrator
/// rights needed, so that the app can describe this machine before asking.
pub fn service() -> Result<(bool, bool)> {
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        ensure!(!manager.is_null(), "无法访问服务管理器");
        let opened = OpenServiceW(manager, wide(NAME).as_ptr(), SERVICE_QUERY_STATUS);
        if opened.is_null() {
            CloseServiceHandle(manager);
            return Ok((false, false));
        }
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        let queried = QueryServiceStatusEx(
            opened,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        );
        CloseServiceHandle(opened);
        CloseServiceHandle(manager);
        check(queried)?;
        Ok((true, status.dwCurrentState == SERVICE_RUNNING))
    }
}

pub fn print_service_status() -> Result<()> {
    let (installed, running) = service()?;
    // Readable by every account: the client of a machine steps aside for an
    // enrolled service instead of registering a second device.
    let enrolled = installed && published_enrollment()? == Some(true);
    println!(
        "installed={} running={} enrolled={}",
        u8::from(installed),
        u8::from(running),
        u8::from(enrolled)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::{CertificateDer, pem::PemObject};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn enroll_takes_one_https_server_and_one_ca_but_never_a_token() -> Result<()> {
        let request = parse(
            Action::Enroll,
            &args(&[
                "--server",
                "https://desk.example.org:8443",
                "--ca",
                "C:\\Users\\a b\\ca.pem",
            ]),
        )?;
        assert_eq!(
            request,
            Request {
                action: Action::Enroll,
                server: Some("https://desk.example.org:8443".into()),
                ca: Some(PathBuf::from("C:\\Users\\a b\\ca.pem")),
                result: None,
            }
        );
        assert_eq!(
            command_line(&request),
            "enroll --gui --server https://desk.example.org:8443 --ca \"C:\\Users\\a b\\ca.pem\""
        );
        // Where the caller takes the outcome from: a pipe of one fixed form.
        let pipe = format!("{RESULT_PREFIX}{}", "0f".repeat(16));
        let request = parse(
            Action::Enroll,
            &args(&[
                "--server",
                "https://desk.example.org:8443",
                "--result",
                &pipe,
            ]),
        )?;
        assert_eq!(request.result.as_deref(), Some(pipe.as_str()));
        assert!(command_line(&request).ends_with(&format!("--result \"{pipe}\"")));
        for not_a_pipe in [
            r"C:\Windows\win.ini".to_owned(),
            r"\\.\pipe\DeskAgent.Result.short".to_owned(),
            format!("{RESULT_PREFIX}{}", "0G".repeat(16)),
        ] {
            assert!(
                parse(
                    Action::Enroll,
                    &args(&["--server", "https://x", "--result", &not_a_pipe])
                )
                .is_err(),
                "{not_a_pipe}"
            );
        }
        assert_eq!(
            command_line(&parse(Action::Unenroll, &[])?),
            "unenroll --gui"
        );
        for bad in [
            vec![],
            args(&["--server"]),
            args(&["--server", "http://x"]),
            args(&["--server", "https://x", "--server", "https://y"]),
            args(&["--server", "https://x", "--ca", ""]),
            // The one thing the app must never hand over this way.
            args(&["--server", "https://x", "--token", "secret"]),
            args(&["--server", "https://x", "--bogus", "y"]),
        ] {
            assert!(parse(Action::Enroll, &bad).is_err(), "{bad:?}");
        }
        assert!(parse(Action::Unenroll, &args(&["--server", "https://x"])).is_err());
        assert_eq!(
            parse(Action::Status, &[])?,
            Request {
                action: Action::Status,
                server: None,
                ca: None,
                result: None,
            }
        );
        Ok(())
    }

    #[test]
    fn only_an_explicit_yes_confirms() {
        // A Chinese input method may give the letter full width.
        for answer in ["y", "Y", "yes", " yes \r\n", "ｙ", "Ｙｅｓ", "是"] {
            assert!(accepted(answer), "{answer:?}");
        }
        for answer in ["", "n", "no", "\n", "y n", "不是", "ｎ"] {
            assert!(!accepted(answer), "{answer:?}");
        }
    }

    #[test]
    fn the_outcome_reaches_the_caller_through_its_own_pipe_and_only_from_its_child() -> Result<()> {
        let outcome = Outcome::new()?;
        assert!(
            outcome
                .argument()
                .starts_with("--result \"\\\\.\\pipe\\DeskAgent.Result.")
        );
        // The child has written and closed its end before the caller reads,
        // since the caller waits for the child to exit.
        let text = "设备 abc：等待后台审批，通过后本机会在后台上线";
        report_to(&args(&["--result", &outcome.name]), text);
        assert_eq!(outcome.from(std::process::id()), Some(text.to_owned()));
        // Another process on that pipe is not believed, and its answer is
        // dropped: the caller then only has the window.
        let outcome = Outcome::new()?;
        let name = outcome.name.clone();
        let writer = std::thread::spawn(move || report(&name, "设备 abc：等待后台审批\n"));
        assert_eq!(outcome.from(u32::MAX), None);
        let _ = writer.join();
        Ok(())
    }

    #[test]
    fn only_a_written_sid_reaches_the_access_list_of_the_pipe() {
        assert!(sid_form("S-1-5-21-7-1001"));
        assert!(sid_form("S-1-5-32-544"));
        for not_a_sid in ["", "S-1-", "S-1-5-32-544)(A;;GA;;;WD)", "SY", "S-1-5-x"] {
            assert!(!sid_form(not_a_sid), "{not_a_sid:?}");
        }
    }

    #[test]
    fn only_an_administrators_own_session_may_ask_for_consent() {
        // The elevated child the caller started asks and performs.
        assert_eq!(step(Standing::Elevated, true), Step::Child);
        // An administrator's ordinary session is asked about that administrator.
        assert_eq!(step(Standing::Administrator, false), Step::Ask);
        // Already elevated for the app, without a window of its own: it
        // starts the child that has one, and Windows asks nobody.
        assert_eq!(step(Standing::Elevated, false), Step::Ask);
        // A standard account would be asked for somebody else's credentials.
        assert_eq!(step(Standing::Standard, false), Step::Refuse);
        assert_eq!(step(Standing::Standard, true), Step::Refuse);
        assert_eq!(step(Standing::Administrator, true), Step::Ask);
    }

    #[test]
    fn the_administrator_is_shown_the_server_and_the_ca_fingerprint() -> Result<()> {
        let server = crate::enroll::test_support::server();
        let dir = tempfile::tempdir()?;
        let ca = dir.path().join("ca.pem");
        fs::write(&ca, &server.ca)?;
        let request = Request {
            action: Action::Enroll,
            server: Some("https://127.0.0.1:8443".into()),
            ca: Some(ca),
            result: None,
        };
        let text = summary(&request)?;
        let der = CertificateDer::pem_slice_iter(&server.ca).next().unwrap()?;
        let fingerprint = Sha256::digest(der.as_ref())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        assert!(text.contains("服务器：https://127.0.0.1:8443"), "{text}");
        assert!(text.contains(&fingerprint), "{text}");
        // Without a CA file the service trusts what Windows trusts.
        let text = summary(&Request {
            ca: None,
            ..request
        })?;
        assert!(text.contains("CA 证书：使用系统信任的证书"), "{text}");
        // A file that is not a CA is refused before anything is asked.
        let dir = tempfile::tempdir()?;
        let bogus = dir.path().join("ca.pem");
        fs::write(&bogus, b"not a certificate")?;
        assert!(
            summary(&Request {
                ca: Some(bogus),
                ..Request {
                    action: Action::Enroll,
                    server: Some("https://127.0.0.1:8443".into()),
                    ca: None,
                    result: None,
                }
            })
            .is_err()
        );
        Ok(())
    }
}
