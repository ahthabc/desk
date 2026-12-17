//! LocalSystem 只在设备启用后为选定的活动会话启动一个普通用户 worker。Windows 的
//! 锁屏、登录界面和 UAC 提示位于 `Winlogon` 桌面，用户进程无法进入，设备开启安全桌面
//! 访问且有带许可的会话时，服务另起一个 LocalSystem 的安全 worker 跟随输入桌面。
//! 命名管道只接受本服务持有进程句柄的那个 worker，拒绝网络客户端。
pub mod approval;
pub mod display;
pub mod elevation;
pub mod enroll_gui;
mod mode_status;
use crate::{
    bridge::{
        Hub, SecureTarget,
        windows_targets::{ConsoleTarget, Target},
    },
    storage::Store,
    supervise, worker,
};
use anyhow::{Context, Result, bail, ensure};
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
    time::{Duration, Instant},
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
    System::{
        Com::CoTaskMemFree, Environment::*, Pipes::*, Registry::*, RemoteDesktop::*, Threading::*,
    },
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

/// Where every account can read whether this machine is served by its system
/// service, and only an administrator or the service can write: the service's
/// own key. The store of the service admits nobody else.
fn service_key() -> String {
    format!(r"SYSTEM\CurrentControlSet\Services\{NAME}")
}

/// `None`: there is no such key, or it never said.
fn flag(root: HKEY, path: &str) -> Result<Option<bool>> {
    let mut opened = null_mut();
    unsafe {
        // 2: no service of ours is installed.
        let status = RegOpenKeyExW(root, wide(path).as_ptr(), 0, KEY_QUERY_VALUE, &mut opened);
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        win(status)?;
        let key = Key(opened);
        let (mut kind, mut value, mut size) = (0u32, 0u32, size_of::<u32>() as u32);
        let status = RegQueryValueExW(
            key.0,
            wide("Enrolled").as_ptr(),
            null(),
            &mut kind,
            (&mut value as *mut u32).cast(),
            &mut size,
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        // 234: a value there, but not ours.
        if status == ERROR_MORE_DATA {
            return Ok(Some(false));
        }
        win(status)?;
        Ok(Some(
            kind == REG_DWORD && size == size_of::<u32>() as u32 && value == 1,
        ))
    }
}

/// A registry status that is not a success, as the error it is.
fn win(status: WIN32_ERROR) -> Result<()> {
    if status == ERROR_SUCCESS {
        return Ok(());
    }
    Err(io::Error::from_raw_os_error(status as _).into())
}

fn set_flag(root: HKEY, path: &str, value: bool) -> Result<()> {
    let mut opened = null_mut();
    unsafe {
        win(RegOpenKeyExW(
            root,
            wide(path).as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut opened,
        ))?;
        let key = Key(opened);
        let value = u32::from(value);
        win(RegSetValueExW(
            key.0,
            wide("Enrolled").as_ptr(),
            0,
            REG_DWORD,
            (&value as *const u32).cast(),
            size_of::<u32>() as u32,
        ))
    }
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

/// For the service, and for whoever enrolls or removes it: the Desk client of
/// a machine whose service is enrolled does not register a device of its own.
pub fn publish_enrollment(enrolled: bool) -> Result<()> {
    let path = service_key();
    if flag(HKEY_LOCAL_MACHINE, &path)? == Some(enrolled) {
        return Ok(());
    }
    set_flag(HKEY_LOCAL_MACHINE, &path, enrolled)
}

/// Whether the system service of this machine is enrolled. No administrator
/// rights needed.
pub fn published_enrollment() -> Result<Option<bool>> {
    flag(HKEY_LOCAL_MACHINE, &service_key())
}

#[cfg(all(test, windows))]
mod enrollment_tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_QWORD, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
        RegSetValueExW,
    };

    #[test]
    fn the_flag_is_read_where_it_was_written_and_nothing_else_counts() -> Result<()> {
        // A key of this test, not the service's: writing there needs an administrator.
        let path = format!(r"Software\DeskAgentTest-{}", std::process::id());
        let create = |access| -> Result<HKEY> {
            unsafe {
                let mut key = null_mut();
                win(RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide(&path).as_ptr(),
                    0,
                    null(),
                    0,
                    access,
                    null(),
                    &mut key,
                    null_mut(),
                ))?;
                Ok(key)
            }
        };
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, None);
        unsafe { RegCloseKey(create(KEY_ALL_ACCESS)?) };
        // Installed and never said: not enrolled.
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, None);
        set_flag(HKEY_CURRENT_USER, &path, true)?;
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, Some(true));
        set_flag(HKEY_CURRENT_USER, &path, false)?;
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, Some(false));
        // A value of another kind is not an answer.
        unsafe {
            let key = create(KEY_ALL_ACCESS)?;
            win(RegSetValueExW(
                key,
                wide("Enrolled").as_ptr(),
                0,
                REG_QWORD,
                (&1u64 as *const u64).cast(),
                8,
            ))?;
            RegCloseKey(key);
        }
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, Some(false));
        unsafe {
            win(RegDeleteKeyW(HKEY_CURRENT_USER, wide(&path).as_ptr()))?;
        }
        assert_eq!(flag(HKEY_CURRENT_USER, &path)?, None);
        Ok(())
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

/// The privileges the launches enable when the service holds them: CreateProcessAsUserW
/// asks for two, moving a token into the console session for SeTcbPrivilege, and opening
/// winlogon is certain with SeDebugPrivilege (design 3.2). LocalSystem holds them, but a
/// host may start them disabled, which would fail every launch. Each is enabled on its
/// own; one the service does not hold stays off, and the step that needs it reports that.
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
        SE_DEBUG_NAME,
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
/// built for `environment` (the system's when none). A console program started by the
/// service, which has no console, would open a console window on the desktop it is to
/// serve; the workers read nothing from one, so none gets one.
fn launch(
    token: &OwnedHandle,
    environment: Option<HANDLE>,
    desktop: &str,
    command: &str,
) -> Result<(u32, OwnedHandle)> {
    let exe = wide(std::env::current_exe().context("where this program is")?);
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
        ))
        .context("build the environment of the worker")?;
        let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW;
        // Said by step: Windows refuses a token it will not move or launch, and the
        // refusal alone does not tell which of the two it was.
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
        ))
        .context("create the worker process");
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
        )
    }
}

/// Start the secure worker for the console (secure desktop design 3.2): LocalSystem in
/// the console session, cut back to the one privilege a desktop needs. It opens on
/// `Winlogon` and never touches `Default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Service,
    Winlogon,
}

impl Token {
    fn named(self) -> &'static str {
        match self {
            Token::Service => "the token of this service, moved into the console session",
            Token::Winlogon => "the token of winlogon",
        }
    }
}

/// Which of the two the secure worker was started with, see `moved_token`.
fn start_secure_worker(target: SecureTarget) -> Result<(u32, OwnedHandle, Token)> {
    may_launch()?;
    let session = target.number;
    // The service's own token, moved into the session: the way the design names.
    let first = moved_token(session).and_then(launch_stripped);
    match first {
        Ok(process) => Ok((process.0, process.1, Token::Service)),
        // Where Windows refuses that, winlogon's token: the same account, in that session
        // from the start and never moved. A refusal names both.
        Err(first) => launch_stripped(winlogon_token(session)?)
            .map(|process| (process.0, process.1, Token::Winlogon))
            .map_err(|second| {
                anyhow::anyhow!(
                    "the token of this service: {first:#}; the token of winlogon: {second:#}"
                )
            }),
    }
}

/// The worker on `Winlogon`, as `token`: LocalSystem with nothing but the privilege a
/// desktop needs. Winlogon is reached by identity and by its desktop ACL, not by any
/// privilege.
fn launch_stripped(token: OwnedHandle) -> Result<(u32, OwnedHandle)> {
    unsafe {
        check(AdjustTokenPrivileges(
            token.as_raw_handle(),
            1,
            null(),
            0,
            null_mut(),
            null_mut(),
        ))
        .context("strip the privileges of the token")?;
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
        ))
        .context("keep SeChangeNotifyPrivilege on the token")?;
        // The process runs as this token: LocalSystem, in the console session. Without
        // it CreateProcessAsUserW would start the worker in the service's own session.
        launch(
            &token,
            None,
            r"winsta0\Winlogon",
            "desk-agent secure-worker",
        )
    }
}

/// The service's own token, a copy moved into the console session, which asks for
/// SeTcbPrivilege (design 3.2).
fn moved_token(session: u32) -> Result<OwnedHandle> {
    unsafe {
        let mut own = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE,
            &mut own,
        ))
        .context("open the token of this service")?;
        let own = OwnedHandle::from_raw_handle(own);
        let mut token = null_mut();
        // What CreateProcessAsUserW demands of the handle, and what is changed below.
        // A copy the service could impersonate: only the worker ever runs as it.
        check(DuplicateTokenEx(
            own.as_raw_handle(),
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_PRIVILEGES
                | TOKEN_ADJUST_SESSIONID,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        ))
        .context("copy the token of this service")?;
        let token = OwnedHandle::from_raw_handle(token);
        check(SetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&session as *const u32).cast(),
            size_of::<u32>() as u32,
        ))
        .context("move the copy into the console session")?;
        Ok(token)
    }
}

/// The token winlogon runs with in `session`: LocalSystem, and in that session already.
fn winlogon_token(session: u32) -> Result<OwnedHandle> {
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            process_in("winlogon.exe", session)?,
        )
    };
    ensure!(
        !process.is_null(),
        "open winlogon: {}",
        io::Error::last_os_error()
    );
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut token = null_mut();
    unsafe {
        check(OpenProcessToken(
            process.as_raw_handle(),
            TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY,
            &mut token,
        ))
        .context("open the token of winlogon")?;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut copy = null_mut();
    unsafe {
        check(DuplicateTokenEx(
            token.as_raw_handle(),
            TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut copy,
        ))
        .context("copy the token of winlogon")?;
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
}

/// Every process and its image name, as any account can list them.
fn processes() -> Result<Vec<(u32, String)>> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // Closed like any handle, but its failure value is not one.
    struct Snapshot(HANDLE);
    impl Drop for Snapshot {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as _,
        ..Default::default()
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        ensure!(
            snap as isize != -1,
            "list the processes of this machine: {}",
            io::Error::last_os_error()
        );
        let snap = Snapshot(snap);
        let mut more = check(Process32FirstW(snap.0, &mut entry)).is_ok();
        while more {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            out.push((
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..end]),
            ));
            more = check(Process32NextW(snap.0, &mut entry)).is_ok();
        }
    }
    Ok(out)
}

/// The one process `image` runs as in `session`. A session nobody can read is said,
/// not counted as one without that process.
fn process_in(image: &str, session: u32) -> Result<u32> {
    let mut found = Vec::new();
    for (pid, name) in processes()? {
        if name.eq_ignore_ascii_case(image) {
            let mut its = u32::MAX;
            if unsafe { ProcessIdToSessionId(pid, &mut its) } == 0 {
                bail!(
                    "{image} ({pid}): cannot tell its session: {}",
                    io::Error::last_os_error()
                );
            }
            if its == session {
                found.push(pid);
            }
        }
    }
    ensure!(
        found.len() == 1,
        "{image} in session {session}: {} processes of that name",
        found.len()
    );
    Ok(found[0])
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
        let owner = process_user_sid(worker.0.as_raw_handle())?;
        hub.bridge_login(pipe, owner, || {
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
/// for, and only while the console attachment and the permission last. Said: the token
/// it was started with.
async fn connect_secure(hub: &Hub, target: SecureTarget) -> Result<Token> {
    let pipe =
        pipe(SECURE_PIPE, supervise::SECURE_PIPE_SDDL).context("the pipe for the secure worker")?;
    let (pid, process, token) = start_secure_worker(target).context("start the secure worker")?;
    let worker = Process(process);
    let result = async {
        timeout(Duration::from_secs(10), pipe.connect())
            .await
            .context("the secure worker did not reach the pipe in 10 seconds")??;
        let expected = supervise::Peer {
            pid,
            session: target.number,
            system: true,
        };
        supervise::accept(expected, peer(&pipe)?).context("the process on the pipe")?;
        use supervise::Child;
        hub.bridge_secure(pipe, target, || worker.running()).await
    }
    .await;
    // The pipe is closed by now. A secure desktop is a lock or a logon screen already:
    // the worker only has to leave, one that lingers is terminated.
    supervise::retire(&worker, Duration::from_secs(3)).await;
    result.map(|()| token).map_err(|error| {
        // How it ended says whether it refused, was refused, or never got that far.
        anyhow::anyhow!(
            "{error:#} (worker exit code {})",
            worker.exit_code().unwrap_or(u32::MAX)
        )
    })
}

struct Process(OwnedHandle);
impl Process {
    /// The exit code once the process has ended; `None` while it runs.
    fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        unsafe {
            if WaitForSingleObject(self.0.as_raw_handle(), 0) != WAIT_OBJECT_0 {
                return None;
            }
            check(GetExitCodeProcess(self.0.as_raw_handle(), &mut code)).ok()?;
        }
        Some(code)
    }
}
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
    Ok(process_user_sid(process)? == "S-1-5-18")
}

fn process_user_sid(process: HANDLE) -> Result<String> {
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
        elevation::sid_text(user.User.Sid)
    }
}

/// `_store` is unused here: the service keeps nothing local for the secure desktops. The
/// server's device policy alone decides which tickets may open one (design 4.2, revised
/// 2026-12-15).
pub async fn serve(store: &Store, hub: &Hub) -> Result<()> {
    let discover = async {
        loop {
            // What the reservations could not tell the remote, written for an administrator.
            for note in hub.take_notes() {
                store.note(&note);
            }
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
                    .collect::<Vec<_>>();
                // Asked here, outside the Hub's lock. A name leaves the service only in
                // the audit of a logon during a session (design 7).
                hub.logon_users(sessions.iter().filter_map(|t| {
                    desk_capture::logon_user(t.number).map(|user| (t.stamp, user))
                }));
                let at_logon_screen =
                    |c: desk_capture::Console| c.state() == desk_capture::ConsoleState::LogonScreen;
                // The service always follows the console, logon screen included. The
                // server hides that screen from accounts without the permission.
                let attached = desk_capture::console_session();
                hub.logon_screen(attached.map(at_logon_screen));
                let console = attached.map(|c| ConsoleTarget {
                    number: c.number,
                    stamp: c.stamp(),
                    logon_screen: at_logon_screen(c),
                });
                hub.refresh_targets(sessions, console);
                // Locked, yet no lock screen took the input: ask Windows for it, outside
                // the Hub's lock. The secure worker shows whatever comes.
                if let Some((target, attachment)) = hub.lock_screen_due() {
                    request_security_screen(target, Some(attachment));
                }
            }
            sleep(Duration::from_millis(500)).await;
        }
    };
    let workers = async {
        loop {
            let mut delay = Duration::from_millis(100);
            if let Some(target) = hub.target().filter(|_| hub.enabled()) {
                // The logon screen is the secure worker's alone: no login worker to start,
                // and nothing to note. A failure elsewhere is noted, since nobody is told
                // while no desktop is there to show it.
                if !target.logon_screen {
                    if let Err(error) = connect(hub).await {
                        // With what it last said, as for the secure worker. A worker that
                        // never reached the pipe leaves the report of the one before.
                        let report = hub
                            .last_report(crate::bridge::Side::Login)
                            .unwrap_or_else(|| "no report".to_owned());
                        store.note(&format!(
                            "login worker session {}: {error:#}; last report: {report}",
                            target.number
                        ));
                    }
                }
                if hub.target().is_some_and(|t| t.stamp == target.stamp) {
                    delay = Duration::from_secs(1);
                }
            }
            sleep(delay).await;
        }
    };
    // Each pipe lives as long as its worker, and each loop waits inside its own bridge.
    let secure = tokio::spawn(secure_workers(hub.clone(), Store(store.0.clone())));
    tokio::select! { _=discover=>(), _=workers=>(), result=secure=>result?? }
    anyhow::bail!("Windows desktop supervisor stopped")
}

/// The secure worker exists only while a session holds the permission (design 3.2).
async fn secure_workers(hub: Hub, notes: Store) -> Result<()> {
    // The failure noted last, which is not noted again while it repeats.
    let mut repeated = None;
    // The token of the last start: which of the two Windows accepted here is said once.
    let mut launched = None;
    loop {
        let mut delay = Duration::from_millis(100);
        if let Some(target) = hub.secure_launch().filter(|_| hub.enabled()) {
            use crate::bridge::Side;
            let started = Instant::now();
            let result = connect_secure(&hub, target).await;
            if let Ok(token) = result {
                if launched != Some(token) {
                    launched = Some(token);
                    notes.note(&format!("secure worker started with {}", token.named()));
                }
            }
            // One line per launch, with what the worker last said: it is the only
            // place an administrator learns why a logon or lock screen was not there.
            let failure = result.as_ref().err().map(|error| format!("{error:#}"));
            if failure != repeated {
                let report = hub
                    .last_report(Side::Secure)
                    .unwrap_or_else(|| "no report".to_owned());
                // How a secure worker leaves when its session ends is no failure.
                let outcome = match &result {
                    Ok(_) => "ended".to_owned(),
                    Err(error) => match failure.as_deref() {
                        Some(rest) if rest.starts_with("local session changed") => {
                            format!(
                                "released by its session{}",
                                &rest["local session changed".len()..]
                            )
                        }
                        _ => format!("failed: {error:#}"),
                    },
                };
                notes.note(&format!(
                    "secure worker session={} after {} ms: {outcome}; {report}",
                    target.number,
                    started.elapsed().as_millis(),
                ));
            }
            repeated = failure;
            if hub.secure_launch() == Some(target) {
                delay = Duration::from_secs(1);
            }
        }
        sleep(delay).await;
    }
}

/// The console and the logins as the service reads them when it lists desktops.
fn console_line(console: Option<desk_capture::Console>) -> String {
    let logins = desk_capture::describe_logins(&desk_capture::logins());
    format!("{} {logins}", desk_capture::describe(console.as_ref()))
}

/// Read-only diagnostic for acceptance: prints the console session and every
/// login the service could list, and with `watch` each change of either. No
/// capture, no input, no user name.
pub async fn console_diagnostic(watch: bool) -> Result<()> {
    let mut last = desk_capture::console_session();
    let mut shown = console_line(last);
    println!("{shown}");
    if !watch {
        return Ok(());
    }
    loop {
        sleep(Duration::from_millis(500)).await;
        let next = desk_capture::console_session();
        let event = desk_capture::transition(last.as_ref(), next.as_ref());
        let text = console_line(next);
        if event.is_some() || text != shown {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            println!("{at} {event:?} {text}");
        }
        last = next;
        shown = text;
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
    let run = async {
        ensure!(
            unsafe { runs_as_system(GetCurrentProcess())? },
            "安全 worker 必须以 LocalSystem 运行"
        );
        let pipe = service_pipe(SECURE_PIPE).await?;
        worker::run_secure(pipe).await
    }
    .await;
    // Its own reason for leaving would stay in a standard error that nobody reads.
    if let Err(error) = &run {
        if let Ok(store) = Store::system() {
            store.note(&format!("secure worker itself: {error:#}"));
        }
    }
    run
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

#[cfg(all(test, target_env = "msvc"))]
mod launch_tests {
    use super::*;

    fn own() -> (u32, String) {
        let exe = std::env::current_exe().unwrap();
        (
            std::process::id(),
            exe.file_name().unwrap().to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn a_process_is_found_by_name_in_its_session_and_nowhere_else() {
        // Read-only: the process list and the session of one's own process are every
        // account's to read. The process looked up is this test's own.
        let (pid, image) = own();
        let mut session = u32::MAX;
        assert_ne!(unsafe { ProcessIdToSessionId(pid, &mut session) }, 0);
        assert_eq!(process_in(&image, session).unwrap(), pid);
        let error = process_in(&image, session.wrapping_add(1)).unwrap_err();
        assert!(
            format!("{error:#}").contains("0 processes of that name"),
            "{error:#}"
        );
    }

    #[test]
    fn winlogon_is_listed_with_its_image_name() {
        assert!(
            processes()
                .unwrap()
                .iter()
                .any(|(_, name)| name.eq_ignore_ascii_case("winlogon.exe"))
        );
    }
}
