//! Interactive, local-only display configuration. No network command or
//! service request can select a program, driver path or hardware ID.
use super::*;
use anyhow::Context;
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    System::{
        Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, Urlmon::URLDownloadToFileW,
        },
        SystemInformation::GetSystemDirectoryW,
    },
};

const INSTANCE: &str = r"ROOT\DeskVirtualDisplay\0000";
const HARDWARE: &str = r"Root\MttVDD";

struct Devices(HDEVINFO);
impl Drop for Devices {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
impl Devices {
    fn present() -> Result<Self> {
        let set = unsafe {
            SetupDiGetClassDevsW(&GUID_DEVCLASS_DISPLAY, null(), null_mut(), DIGCF_PRESENT)
        };
        ensure!(set != -1, "cannot enumerate display devices");
        Ok(Self(set))
    }
}

fn info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as _,
        ..Default::default()
    }
}

fn matches_driver(set: &Devices, dev: &SP_DEVINFO_DATA) -> Result<bool> {
    let mut buf = [0u16; 2048];
    let mut size = 0;
    unsafe {
        if SetupDiGetDeviceRegistryPropertyW(
            set.0,
            dev,
            SPDRP_HARDWAREID,
            null_mut(),
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as _,
            &mut size,
        ) == 0
        {
            if GetLastError() == ERROR_INVALID_DATA {
                return Ok(false);
            }
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(buf
        .split(|&v| v == 0)
        .take_while(|s| !s.is_empty())
        .any(|s| {
            let value = String::from_utf16_lossy(s);
            value.eq_ignore_ascii_case(HARDWARE) || value.eq_ignore_ascii_case("MttVDD")
        }))
}

fn status() -> Result<&'static str> {
    let mut node = 0;
    unsafe {
        match CM_Locate_DevNodeW(&mut node, wide(INSTANCE).as_ptr(), CM_LOCATE_DEVNODE_NORMAL) {
            CR_SUCCESS => {
                let (mut flags, mut problem) = (0, 0);
                ensure!(CM_Get_DevNode_Status(&mut flags, &mut problem, node, 0) == CR_SUCCESS);
                return Ok(if flags & DN_STARTED != 0 && problem == 0 {
                    "ready"
                } else {
                    "pending"
                });
            }
            CR_NO_SUCH_DEVNODE => {}
            _ => anyhow::bail!("cannot query display status"),
        }
        // Do not update somebody else's copy of the same driver.
        let devices = Devices::present()?;
        let mut dev = info();
        for index in 0.. {
            if SetupDiEnumDeviceInfo(devices.0, index, &mut dev) == 0 {
                ensure!(GetLastError() == ERROR_NO_MORE_ITEMS);
                break;
            }
            if matches_driver(&devices, &dev)? {
                return Ok("external");
            }
        }
    }
    Ok("absent")
}

fn prepare(store: &Store) -> Result<tempfile::TempDir> {
    let pkg = crate::virtual_display::package(std::env::consts::ARCH).context("unsupported CPU")?;
    let temp = tempfile::tempdir_in(&store.0)?;
    let archive = temp.path().join("driver.zip");
    let mut system = [0u16; 1024];
    let len = unsafe {
        ensure!(
            URLDownloadToFileW(
                null_mut(),
                wide(pkg.url).as_ptr(),
                wide(&archive).as_ptr(),
                0,
                null_mut()
            ) == 0,
            "download failed"
        );
        GetSystemDirectoryW(system.as_mut_ptr(), system.len() as _) as usize
    };
    ensure!((1..system.len()).contains(&len));
    ensure!(
        archive.metadata()?.len() < 256 * 1024 && pkg.valid(&std::fs::read(&archive)?),
        "wrong driver package"
    );
    let tar = PathBuf::from(OsString::from_wide(&system[..len])).join("tar.exe");
    ensure!(
        std::process::Command::new(tar)
            .current_dir(temp.path())
            .args([
                "-xf",
                "driver.zip",
                "MttVDD.inf",
                "MttVDD.dll",
                "MttVDD.cat"
            ])
            .status()?
            .success(),
        "extract failed"
    );
    Ok(temp)
}

fn install(store: &Store) -> Result<()> {
    ensure!(status()? == "absent");
    let temp = prepare(store)?;
    ensure!(status()? == "absent");
    let devices = Devices::present()?;
    let mut dev = info();
    let mut hardware = wide(HARDWARE);
    hardware.push(0); // REG_MULTI_SZ
    let mut reboot = 0;
    unsafe {
        check(SetupDiCreateDeviceInfoW(
            devices.0,
            wide(INSTANCE).as_ptr(),
            &GUID_DEVCLASS_DISPLAY,
            wide("Desk Virtual Display").as_ptr(),
            null_mut(),
            0,
            &mut dev,
        ))?;
        check(SetupDiSetDeviceRegistryPropertyW(
            devices.0,
            &mut dev,
            SPDRP_HARDWAREID,
            hardware.as_ptr().cast(),
            (hardware.len() * 2) as _,
        ))?;
        check(SetupDiCallClassInstaller(
            DIF_REGISTERDEVICE,
            devices.0,
            &dev,
        ))?;
        // No forced downgrade. Windows applies its normal catalog signature policy.
        if let Err(error) = check(UpdateDriverForPlugAndPlayDevicesW(
            null_mut(),
            hardware.as_ptr(),
            wide(temp.path().join("MttVDD.inf")).as_ptr(),
            0,
            &mut reboot,
        )) {
            let _ = DiUninstallDevice(null_mut(), devices.0, &dev, 0, &mut reboot);
            return Err(error);
        }
    }
    Ok(())
}

fn remove() -> Result<()> {
    let devices = Devices::present()?;
    let mut dev = info();
    let mut reboot = 0;
    unsafe {
        check(SetupDiOpenDeviceInfoW(
            devices.0,
            wide(INSTANCE).as_ptr(),
            null_mut(),
            0,
            &mut dev,
        ))?;
        ensure!(matches_driver(&devices, &dev)?);
        check(DiUninstallDevice(
            null_mut(),
            devices.0,
            &dev,
            0,
            &mut reboot,
        ))
    }
}

fn elevate(action: &str) -> Result<()> {
    let file = wide(std::env::current_exe()?);
    let verb = wide("runas");
    let args = wide(format!("display {action}"));
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    unsafe {
        check(ShellExecuteExW(&mut launch))?;
        ensure!(!launch.hProcess.is_null());
        let process = OwnedHandle::from_raw_handle(launch.hProcess);
        ensure!(WaitForSingleObject(process.as_raw_handle(), INFINITE) == WAIT_OBJECT_0);
        let mut exit = 1;
        check(GetExitCodeProcess(process.as_raw_handle(), &mut exit))?;
        ensure!(exit == 0, "display configuration failed");
    }
    Ok(())
}

pub fn manage(action: &str) -> Result<&'static str> {
    ensure!(matches!(action, "install" | "remove" | "status"));
    if action == "status" {
        return status();
    }
    // The local management command runs on its own thread. Initialize COM
    // before ShellExecuteEx or URLMon and balance it on every error path.
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    ensure!(
        unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) } >= 0,
        "COM initialization failed"
    );
    let _apartment = Apartment;
    if unsafe { IsUserAnAdmin() } == 0 {
        elevate(action)?;
    } else {
        let store = Store::system()?;
        let _lock = store.lock("display.lock")?;
        if action == "install" {
            install(&store)?;
        } else {
            remove()?;
        }
    }
    status()
}
