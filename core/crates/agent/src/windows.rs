//! LocalSystem 只在设备启用后为选定的活动会话启动一个普通用户 worker。Windows 的
//! 锁屏、登录界面和 UAC 提示位于 `Winlogon` 桌面，用户进程无法进入，设备开启安全桌面
//! 访问且有带许可的会话时，服务另起一个 LocalSystem 的安全 worker 跟随输入桌面。
//! 命名管道只接受本服务持有进程句柄的那个 worker，拒绝网络客户端。
pub mod display;
use crate::{
    bridge::{
        Hub, SecureTarget,
        windows_targets::{ConsoleTarget, Target},
    },
    storage::Store,
    supervise, worker,
};
use anyhow::{Result, ensure};
use desk_session::Backend;
use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{null, null_mut},
    time::Duration,
};
use tokio::{
    net::windows::named_pipe::{ClientOptions, ServerOptions},
    time::{sleep, timeout},
};
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, Cryptography::*, *},
    Storage::FileSystem::{CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW},
    System::{Com::CoTaskMemFree, Environment::*, Pipes::*, RemoteDesktop::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use zeroize::Zeroize;

#[cfg(all(test, target_env = "msvc"))]
#[test]
fn worker_exports_integrated_gpu_preference() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    // The driver reads the executable's export table, not the Rust symbol table.
    unsafe {
        let module = GetModuleHandleW(null());
        assert!(!module.is_null());
        let preference = GetProcAddress(module, c"NvOptimusEnablement".as_ptr().cast())
            .expect("missing Optimus export");
        assert_eq!(*(preference as *const u32), 0);
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn check(ok: i32) -> Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

struct Local(*mut std::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn security(sddl: &str) -> Result<(Local, SECURITY_ATTRIBUTES)> {
    let mut sd = null_mut();
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            1,
            &mut sd,
            null_mut(),
        ))?;
    }
    Ok((
        Local(sd),
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        },
    ))
}

pub fn storage_dir() -> Result<PathBuf> {
    unsafe {
        ensure!(IsUserAnAdmin() != 0, "需要管理员权限");
        let mut raw = null_mut();
        ensure!(SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, null_mut(), &mut raw) == 0);
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let path =
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len))).join("Desk");
        CoTaskMemFree(raw.cast());
        let name = wide(&path);
        // 保护 DACL 禁止继承 ProgramData 上的普通用户访问权，子文件继承此 DACL。
        let expected = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
        let (_sd, attrs) = security(expected)?;
        if CreateDirectoryW(name.as_ptr(), &attrs) == 0 {
            ensure!(GetLastError() == ERROR_ALREADY_EXISTS, "无法创建设备目录");
        }
        ensure!(GetFileAttributesW(name.as_ptr()) & FILE_ATTRIBUTE_REPARSE_POINT == 0);
        let (mut owner, mut descriptor) = (null_mut(), null_mut());
        ensure!(
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor
            ) == 0
        );
        let _guard = Local(descriptor);
        ensure!(
            IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
                || IsWellKnownSid(owner, WinLocalSystemSid) != 0,
            "不可信的设备目录属主"
        );
        let mut actual = null_mut();
        let mut size = 0;
        check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            1,
            DACL_SECURITY_INFORMATION,
            &mut actual,
            &mut size,
        ))?;
        let _text = Local(actual.cast());
        ensure!(
            String::from_utf16(std::slice::from_raw_parts(actual, size as usize))?
                .trim_end_matches('\0')
                == expected,
            "设备目录 ACL 无效"
        );
        Ok(path)
    }
}

pub fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        check(if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        })?;
        let _guard = Local(output.pbData.cast());
        let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let bytes = slice.to_vec();
        slice.zeroize();
        Ok(bytes)
    }
}

pub async fn confirm() -> Result<bool> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let prompt = wide(
            "Allow this remote assistance session to view your screen and, if authorized, control your keyboard and mouse? Windows will be asked to lock when a full-control session ends.",
        );
        let result = unsafe {
            MessageBoxW(
                null_mut(),
                prompt.as_ptr(),
                wide("Desk").as_ptr(),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            )
        };
        let _ = tx.send(result == IDYES);
    });
    Ok(rx.await?)
}

const PIPE: &str = r"\\.\pipe\DeskAgent.Worker";
const SECURE_PIPE: &str = r"\\.\pipe\DeskAgent.Secure";

/// The privileges the launches need: CreateProcessAsUserW asks for two of them and
/// moving a token into the console session for SeTcbPrivilege (design 3.2). LocalSystem
/// holds them, but a host may start them disabled, which would fail every launch.
/// Enabling them again is harmless.
fn may_launch() -> Result<()> {
    let mut own = null_mut();
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES,
            &mut own,
        ))?;
    }
    let own = unsafe { OwnedHandle::from_raw_handle(own) };
    for name in [
        SE_ASSIGNPRIMARYTOKEN_NAME,
        SE_INCREASE_QUOTA_NAME,
        SE_TCB_NAME,
    ] {
        let mut luid = LUID::default();
        unsafe {
            check(LookupPrivilegeValueW(null(), name, &mut luid))?;
        }
        let state = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // A privilege the service does not hold stays off. The launch then reports it.
        unsafe {
            AdjustTokenPrivileges(own.as_raw_handle(), 0, &state, 0, null_mut(), null_mut());
        }
    }
    Ok(())
}

/// Start this program on a desktop as the logon of `token`, with the environment block
/// built for `environment` (the system's when none).
fn launch(
    token: &OwnedHandle,
    environment: Option<HANDLE>,
    desktop: &str,
    command: &str,
    quiet: bool,
) -> Result<(u32, OwnedHandle)> {
    let exe = wide(std::env::current_exe()?);
    let mut desktop = wide(desktop);
    let mut command = wide(command);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as _,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut proc = PROCESS_INFORMATION::default();
    unsafe {
        let mut env = null_mut();
        check(CreateEnvironmentBlock(
            &mut env,
            environment.unwrap_or_default(),
            0,
        ))?;
        // The secure worker serves a desktop that no console window of ours may cover.
        let mut flags = CREATE_UNICODE_ENVIRONMENT;
        if quiet {
            flags |= CREATE_NO_WINDOW;
        }
        let result = check(CreateProcessAsUserW(
            token.as_raw_handle(),
            exe.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            env,
            null(),
            &startup,
            &mut proc,
        ));
        DestroyEnvironmentBlock(env);
        result?;
        CloseHandle(proc.hThread);
        Ok((
            proc.dwProcessId,
            OwnedHandle::from_raw_handle(proc.hProcess),
        ))
    }
}

fn start_worker(sid: u32) -> Result<(u32, OwnedHandle)> {
    unsafe {
        let mut user = null_mut();
        check(WTSQueryUserToken(sid, &mut user))?;
        let user = OwnedHandle::from_raw_handle(user);
        launch(
            &user,
            Some(user.as_raw_handle()),
            r"winsta0\default",
            "desk-agent worker",
            false,
        )
    }
}

/// Start the secure worker for the console (secure desktop design 3.2): the service's own
/// LocalSystem token, moved into the console session and cut back to the one privilege a
/// desktop needs. It opens on `Winlogon` and never touches `Default`.
fn start_secure_worker(target: SecureTarget) -> Result<(u32, OwnedHandle)> {
    may_launch()?;
    unsafe {
        let mut own = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE,
            &mut own,
        ))?;
        let own = OwnedHandle::from_raw_handle(own);
        let mut token = null_mut();
        check(DuplicateTokenEx(
            own.as_raw_handle(),
            // What CreateProcessAsUserW demands of the handle, and what is changed below.
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_PRIVILEGES
                | TOKEN_ADJUST_SESSIONID,
            null(),
            SecurityIdentification,
            TokenPrimary,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let session = target.number;
        check(SetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&session as *const u32).cast(),
            size_of::<u32>() as u32,
        ))?;
        // Winlogon is reached by identity and by its desktop ACL, not by any privilege.
        check(AdjustTokenPrivileges(
            token.as_raw_handle(),
            1,
            null(),
            0,
            null_mut(),
            null_mut(),
        ))?;
        let mut luid = LUID::default();
        check(LookupPrivilegeValueW(
            null(),
            SE_CHANGE_NOTIFY_NAME,
            &mut luid,
        ))?;
        let keep = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        check(AdjustTokenPrivileges(
            token.as_raw_handle(),
            0,
            &keep,
            0,
            null_mut(),
            null_mut(),
        ))?;
        // The process runs as this token: LocalSystem, in the console session. Without
        // it CreateProcessAsUserW would start the worker in the service's own session.
        launch(
            &token,
            None,
            r"winsta0\Winlogon",
            "desk-agent secure-worker",
            true,
        )
    }
}

/// A protected, single-instance pipe that refuses network clients.
fn pipe(name: &str, sddl: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    // Pipe ACLs must stay protected and allow-only.
    ensure!(supervise::trustees(sddl).is_some());
    unsafe {
        let (_guard, mut attrs) = security(sddl)?;
        Ok(ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
            )?)
    }
}

async fn connect(hub: &Hub) -> Result<()> {
    let target = hub
        .target()
        .ok_or_else(|| anyhow::anyhow!("no interactive session"))?;
    let sid = target.number;
    let current = || {
        hub.target().is_some_and(|t| t.stamp == target.stamp)
            && desk_capture::login(sid).is_some_and(|(login, _)| login.stamp() == target.stamp)
    };
    ensure!(current(), "Windows session changed");
    ensure!(
        !target.logon_screen,
        "the logon screen needs the secure worker"
    );
    let pipe = pipe(PIPE, supervise::USER_PIPE_SDDL)?;
    let (pid, process) = start_worker(sid)?;
    let worker = Process(process);
    let result = async {
        timeout(Duration::from_secs(10), pipe.connect()).await??;
        let expected = supervise::Peer {
            pid,
            session: sid,
            system: false,
        };
        supervise::accept(expected, peer(&pipe)?)?;
        use supervise::Child;
        hub.bridge(pipe, || {
            (current() && worker.running()).then_some(target.stamp)
        })
        .await
    }
    .await;
    // The pipe is closed by now. A worker that ends by itself locks the
    // workstation on its way out; one that lingers is terminated.
    supervise::retire(&worker, Duration::from_secs(3)).await;
    result
}

/// Bring up the secure worker for a session that holds the permission (design 3.3). The
/// pipe accepts only that one LocalSystem process, in the console session it was started
/// for, and only while the console attachment and the permission last.
async fn connect_secure(hub: &Hub, target: SecureTarget) -> Result<()> {
    let pipe = pipe(SECURE_PIPE, supervise::SECURE_PIPE_SDDL)?;
    let (pid, process) = start_secure_worker(target)?;
    let worker = Process(process);
    let result = async {
        timeout(Duration::from_secs(10), pipe.connect()).await??;
        let expected = supervise::Peer {
            pid,
            session: target.number,
            system: true,
        };
        supervise::accept(expected, peer(&pipe)?)?;
        use supervise::Child;
        hub.bridge_secure(pipe, target, || worker.running()).await
    }
    .await;
    // The pipe is closed by now. A secure desktop is a lock or a logon screen already:
    // the worker only has to leave, one that lingers is terminated.
    supervise::retire(&worker, Duration::from_secs(3)).await;
    result
}

struct Process(OwnedHandle);
impl supervise::Child for Process {
    fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
    fn kill(&self) {
        unsafe {
            TerminateProcess(self.0.as_raw_handle(), 1);
        }
    }
}

/// Process, session and LocalSystem identity of the pipe client.
fn peer(pipe: &tokio::net::windows::named_pipe::NamedPipeServer) -> Result<supervise::Peer> {
    unsafe {
        let (mut pid, mut session) = (0, 0);
        check(GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid))?;
        check(GetNamedPipeClientSessionId(
            pipe.as_raw_handle(),
            &mut session,
        ))?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        ensure!(!process.is_null(), "cannot inspect the pipe client");
        let process = OwnedHandle::from_raw_handle(process);
        Ok(supervise::Peer {
            pid,
            session,
            system: runs_as_system(process.as_raw_handle())?,
        })
    }
}

/// Whether a process runs as LocalSystem.
fn runs_as_system(process: HANDLE) -> Result<bool> {
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut size = 0;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
        ensure!(size > 0 && size < 1024, "cannot read the process identity");
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size,
            &mut size,
        ))?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        Ok(IsWellKnownSid(user.User.Sid, WinLocalSystemSid) != 0)
    }
}

pub async fn serve(store: &Store, hub: &Hub) -> Result<()> {
    let discover = async {
        loop {
            if hub.enabled() || hub.instance().is_some() {
                let sessions = desk_capture::logins()
                    .into_iter()
                    .map(|(login, locked)| Target {
                        number: login.number,
                        transport: login.transport,
                        stamp: login.stamp(),
                        locked,
                        logon_screen: false,
                        logon: login.logon,
                    })
                    .collect();
                // Reread every tick so that turning the local switch off takes effect at once.
                let secure =
                    supervise::effective(store.secure_switch(), supervise::SECURE_WORKER_READY);
                let console = if secure {
                    desk_capture::console_session().map(|c| ConsoleTarget {
                        number: c.number,
                        stamp: c.stamp(),
                        logon_screen: c.state() == desk_capture::ConsoleState::LogonScreen,
                    })
                } else {
                    None
                };
                hub.refresh_targets(sessions, console, secure);
            }
            sleep(Duration::from_millis(500)).await;
        }
    };
    let workers = async {
        loop {
            let mut delay = Duration::from_millis(100);
            if let Some(target) = hub.target().filter(|_| hub.enabled()) {
                let _ = connect(hub).await;
                if hub.target().is_some_and(|t| t.stamp == target.stamp) {
                    delay = Duration::from_secs(1);
                }
            }
            sleep(delay).await;
        }
    };
    // Each pipe lives as long as its worker, and each loop waits inside its own bridge.
    let secure = tokio::spawn(secure_workers(hub.clone()));
    tokio::select! { _=discover=>(), _=workers=>(), result=secure=>result?? }
    anyhow::bail!("Windows desktop supervisor stopped")
}

/// The secure worker exists only while a session holds the permission (design 3.2).
async fn secure_workers(hub: Hub) -> Result<()> {
    loop {
        let mut delay = Duration::from_millis(100);
        if let Some(target) = hub.secure_launch().filter(|_| hub.enabled()) {
            let _ = connect_secure(&hub, target).await;
            if hub.secure_launch() == Some(target) {
                delay = Duration::from_secs(1);
            }
        }
        sleep(delay).await;
    }
}

/// Read-only diagnostic for acceptance: prints the console session, and with
/// `watch` every login, lock, logout or replacement. No capture, no input.
pub async fn console_diagnostic(watch: bool) -> Result<()> {
    let mut last = desk_capture::console_session();
    println!("{}", desk_capture::describe(last.as_ref()));
    if !watch {
        return Ok(());
    }
    loop {
        sleep(Duration::from_millis(500)).await;
        let next = desk_capture::console_session();
        if let Some(event) = desk_capture::transition(last.as_ref(), next.as_ref()) {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            println!("{at} {event:?} {}", desk_capture::describe(next.as_ref()));
        }
        last = next;
    }
}

// Windows decides whether the configured local policy permits this request.
// Do not change policy or route it to another user's RDP session.
// `attachment` names the console the secure worker was started for. The request is then
// bound to that attachment; without it, to the unlocked console login of a user worker.
pub fn request_security_screen(target: Target, attachment: Option<(u32, u64)>) {
    let current = match attachment {
        Some((number, stamp)) => desk_capture::console_session()
            .is_some_and(|c| (c.number, c.stamp()) == (number, stamp)),
        None => desk_capture::login(target.number).is_some_and(|(login, locked)| {
            login.transport == "console" && login.stamp() == target.stamp && !locked
        }),
    };
    if current {
        unsafe {
            windows_sys::Win32::Security::Authentication::Identity::SendSAS(0);
        }
    }
}

/// Connect to the service's pipe and refuse anything but a server in session 0.
async fn service_pipe(name: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    let pipe = ClientOptions::new().open(name)?;
    let mut session = u32::MAX;
    unsafe {
        check(GetNamedPipeServerSessionId(
            pipe.as_raw_handle(),
            &mut session,
        ))?;
    }
    ensure!(session == 0, "未授权的本地服务");
    Ok(pipe)
}

pub async fn worker_main() -> Result<()> {
    let pipe = service_pipe(PIPE).await?;
    worker::run(pipe).await
}

/// The secure worker. It has no console, no local user to ask and nothing but the
/// service's pipe to tell it which console attachment it serves.
pub async fn secure_main() -> Result<()> {
    ensure!(
        unsafe { runs_as_system(GetCurrentProcess())? },
        "安全 worker 必须以 LocalSystem 运行"
    );
    let pipe = service_pipe(SECURE_PIPE).await?;
    worker::run_secure(pipe).await
}

const NAME: &str = "DeskAgent";
define_windows_service!(entry, service_main);
pub fn dispatch() -> Result<()> {
    service_dispatcher::start(NAME, entry)?;
    Ok(())
}

fn service_main(_: Vec<OsString>) {
    let (stop, mut stopped) = tokio::sync::mpsc::channel(1);
    let Ok(handle) = service_control_handler::register(NAME, move |event| match event {
        ServiceControl::Stop => {
            let _ = stop.try_send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    }) else {
        return;
    };
    let mut status = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    };
    if handle.set_service_status(status.clone()).is_err() {
        return;
    }
    let result = crate::runtime().and_then(|rt| {
        rt.block_on(async {
            tokio::select! {
                _=stopped.recv()=>Ok(()),
                result=crate::service()=>result,
            }
        })
    });
    status.current_state = ServiceState::Stopped;
    status.controls_accepted = ServiceControlAccept::empty();
    if result.is_err() {
        status.exit_code = ServiceExitCode::Win32(1);
    }
    let _ = handle.set_service_status(status);
}
