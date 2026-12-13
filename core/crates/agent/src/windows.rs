//! LocalSystem 只在设备启用后为选定的活动会话启动一个普通用户 worker。
//! 命名管道只接受本服务持有进程句柄的那个 worker，拒绝网络客户端。
pub mod display;
use crate::{
    bridge::{
        Hub,
        windows_targets::{ConsoleTarget, with_logon_screen},
    },
    storage::Store,
    worker,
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
// Local administrator switch, design 4.2. Off until step 3 adds the setting,
// so the service neither lists the logon screen nor reports support.
const SECURE_DESKTOP: bool = false;
fn start_worker(sid: u32) -> Result<(u32, OwnedHandle)> {
    let exe = wide(std::env::current_exe()?);
    let mut desktop = wide(r"winsta0\default");
    let mut command = wide("desk-agent worker");
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as _,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut proc = PROCESS_INFORMATION::default();
    unsafe {
        let mut user = null_mut();
        check(WTSQueryUserToken(sid, &mut user))?;
        let user = OwnedHandle::from_raw_handle(user);
        let mut env = null_mut();
        check(CreateEnvironmentBlock(&mut env, user.as_raw_handle(), 0))?;
        let result = check(CreateProcessAsUserW(
            user.as_raw_handle(),
            exe.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_UNICODE_ENVIRONMENT,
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
    let pipe = unsafe {
        let (_guard, mut attrs) = security("D:P(A;;GA;;;SY)(A;;GRGW;;;IU)")?;
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                PIPE,
                (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
            )?
    };
    let (pid, process) = start_worker(sid)?;
    timeout(Duration::from_secs(10), pipe.connect()).await??;
    unsafe {
        let (mut client, mut session) = (0, 0);
        check(GetNamedPipeClientProcessId(
            pipe.as_raw_handle(),
            &mut client,
        ))?;
        check(GetNamedPipeClientSessionId(
            pipe.as_raw_handle(),
            &mut session,
        ))?;
        ensure!(client == pid && session == sid);
    }
    hub.bridge(pipe, || unsafe {
        (current() && WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT)
            .then_some(target.stamp)
    })
    .await
}

pub async fn serve(_: &Store, hub: &Hub) -> Result<()> {
    let discover = async {
        loop {
            if hub.enabled() || hub.instance().is_some() {
                let sessions = desk_capture::logins()
                    .into_iter()
                    .map(|(login, locked)| crate::bridge::windows_targets::Target {
                        number: login.number,
                        transport: login.transport,
                        stamp: login.stamp(),
                        locked,
                        logon_screen: false,
                    })
                    .collect();
                let console = if SECURE_DESKTOP {
                    desk_capture::console_session().map(|c| ConsoleTarget {
                        number: c.number,
                        stamp: c.stamp(),
                        logon_screen: c.state() == desk_capture::ConsoleState::LogonScreen,
                    })
                } else {
                    None
                };
                hub.refresh_targets(with_logon_screen(sessions, console, SECURE_DESKTOP));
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
    tokio::select! { _=discover=>(), _=workers=>() }
    anyhow::bail!("Windows desktop supervisor stopped")
}

// Windows decides whether the configured local policy permits this request.
// Do not change policy or route it to another user's RDP session.
pub fn request_security_screen(target: crate::bridge::windows_targets::Target) {
    if let Some((login, false)) = desk_capture::login(target.number) {
        if login.transport == "console" && login.stamp() == target.stamp {
            unsafe {
                windows_sys::Win32::Security::Authentication::Identity::SendSAS(0);
            }
        }
    }
}

pub async fn worker_main() -> Result<()> {
    let pipe = ClientOptions::new().open(PIPE)?;
    let mut session = u32::MAX;
    unsafe {
        check(GetNamedPipeServerSessionId(
            pipe.as_raw_handle(),
            &mut session,
        ))?;
    }
    ensure!(session == 0, "未授权的本地服务");
    worker::run(pipe).await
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
