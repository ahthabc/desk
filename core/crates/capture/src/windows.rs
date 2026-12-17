use super::*;
use windows::core::PCWSTR;
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::{
            RemoteDesktop::*, StationsAndDesktops::*, SystemInformation::GetSystemTimeAsFileTime,
            Threading::GetCurrentThreadId,
        },
    },
    core::Interface,
};

#[path = "windows_gdi.rs"]
mod gdi;
#[path = "windows_secure.rs"]
mod secure;
pub use secure::{attach_secure, attached_secure, filetime, follow_secure};

// Optimus chooses the GPU before DXGI enumerates outputs. On hybrid laptops
// the discrete adapter can advertise the primary display but fail duplication.
#[cfg(target_env = "msvc")]
#[unsafe(no_mangle)]
pub static NvOptimusEnablement: u32 = 0;

#[cfg(target_env = "msvc")]
#[used]
#[unsafe(link_section = ".drectve")]
static EXPORT_GPU_PREFERENCE: [u8; b" /EXPORT:NvOptimusEnablement,DATA ".len()] =
    *b" /EXPORT:NvOptimusEnablement,DATA ";

// Both service and worker query WTS independently. A workstation name alone
// cannot distinguish an enhanced VM connection from the physical console.
struct WtsBuffer(*mut std::ffi::c_void);
impl Drop for WtsBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WTSFreeMemory(self.0) }
        }
    }
}

fn info(sid: u32) -> Option<WTSINFOEX_LEVEL1_W> {
    let mut buf = windows::core::PWSTR::null();
    let mut size = 0;
    unsafe {
        WTSQuerySessionInformationW(None, sid, WTSSessionInfoEx, &mut buf, &mut size).ok()?;
        let _guard = WtsBuffer(buf.0.cast());
        if buf.is_null() || (size as usize) < size_of::<WTSINFOEXW>() {
            return None;
        }
        let raw = buf.0.cast::<WTSINFOEXW>().read_unaligned();
        if raw.Level != 1 {
            return None;
        }
        let item = raw.Data.WTSInfoExLevel1;
        (item.SessionId == sid).then_some(item)
    }
}

fn protocol(sid: u32) -> Option<u16> {
    let mut buf = windows::core::PWSTR::null();
    let mut size = 0;
    unsafe {
        WTSQuerySessionInformationW(None, sid, WTSClientProtocolType, &mut buf, &mut size).ok()?;
        let _guard = WtsBuffer(buf.0.cast());
        if buf.is_null() || size < 2 {
            return None;
        }
        Some(buf.0.read_unaligned())
    }
}

fn identify(data: WTSINFOEX_LEVEL1_W) -> Option<(Login, bool)> {
    if data.UserName[0] == 0 || data.LogonTime <= 0 {
        return None;
    }
    let number = data.SessionId;
    let transport = windows_session::classify(
        number,
        unsafe { WTSGetActiveConsoleSessionId() },
        data.SessionState == WTSActive,
        protocol(number)?,
        String::from_utf16_lossy(&data.WinStationName[..3]).eq_ignore_ascii_case("ica"),
    )?;
    let login = Login {
        number,
        transport,
        logon: data.LogonTime,
        connected: data.ConnectTime,
    };
    Some((login, data.SessionFlags as u32 != WTS_SESSIONSTATE_UNLOCK))
}

pub fn login(sid: u32) -> Option<(Login, bool)> {
    identify(info(sid)?)
}

/// The account name of a signed-in session, for the audit of a logon during a remote
/// session (secure desktop design 7). Windows is asked for the name only; no credential
/// exists here. None on the logon screen, where the session has no user.
pub fn logon_user(sid: u32) -> Option<String> {
    let name = info(sid)?.UserName;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16(&name[..end])
        .ok()
        .filter(|user| !user.is_empty())
}

fn process_session() -> Option<u32> {
    let mut sid = 0;
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut sid).ok()?;
    }
    Some(sid)
}

pub fn current_login() -> Option<(Login, bool)> {
    login(process_session()?)
}

pub fn session_state() -> &'static str {
    let Some(data) = process_session().and_then(info) else {
        return "unknown";
    };
    if data.SessionState == WTSDisconnected {
        return "disconnected";
    }
    match identify(data) {
        Some((_, true)) => "locked",
        Some((login, false)) => login.transport,
        None => "inactive",
    }
}

/// The session attached to the physical console, including the logon screen.
/// A user that cannot be identified yields None instead of a logon screen.
pub fn console_session() -> Option<windows_session::Console> {
    let attached = unsafe { WTSGetActiveConsoleSessionId() };
    let data = info(attached)?;
    let state = if data.SessionState == WTSActive {
        windows_session::WtsState::Active
    } else if data.SessionState == WTSConnected {
        windows_session::WtsState::Connected
    } else {
        windows_session::WtsState::Other
    };
    let user = if data.UserName[0] == 0 {
        None
    } else {
        Some(identify(data)?)
    };
    windows_session::console(data.SessionId, attached, state, data.ConnectTime, user)
}

pub fn logins() -> Vec<(Login, bool)> {
    let mut live = enumerate_logins();
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if !matches!(console, 0 | u32::MAX) && !live.iter().any(|(login, _)| login.number == console) {
        windows_session::add_console(&mut live, login(console));
    }
    live
}

fn enumerate_logins() -> Vec<(Login, bool)> {
    let mut list = std::ptr::null_mut();
    let mut count = 0;
    unsafe {
        if WTSEnumerateSessionsW(None, 0, 1, &mut list, &mut count).is_err() {
            return Vec::new();
        }
        let _guard = WtsBuffer(list.cast());
        if list.is_null() {
            return Vec::new();
        }
        std::slice::from_raw_parts(list, count as usize)
            .iter()
            .filter(|item| item.State == WTSActive)
            .filter_map(|item| login(item.SessionId))
            .collect()
    }
}

pub fn session_id() -> Option<u64> {
    current_login().map(|(login, _)| login.stamp())
}
fn desktop_name(desktop: HDESK) -> Option<String> {
    let mut name = [0u16; 128];
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )
    }
    .ok()?;
    let end = name.iter().position(|&v| v == 0)?;
    String::from_utf16(&name[..end]).ok()
}
fn is_default(desktop: HDESK) -> Option<bool> {
    Some(desktop_name(desktop)?.eq_ignore_ascii_case("Default"))
}
fn unlocked() -> Option<bool> {
    unsafe {
        let thread = GetThreadDesktop(GetCurrentThreadId()).ok()?;
        if !is_default(thread)? {
            return Some(false);
        }
        let input = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let mut receiving = 0i32;
        let result = GetUserObjectInformationW(
            HANDLE(input.0),
            UOI_IO,
            Some((&mut receiving as *mut i32).cast()),
            size_of::<i32>() as u32,
            None,
        )
        .ok()
        .and_then(|_| is_default(input))
        .map(|normal| normal && receiving != 0);
        let _ = CloseDesktop(input);
        result
    }
}
/// How this process sees its session's lock state and the desktop that receives input.
/// Diagnostics for the service's notes only: `check` decides access on its own reading,
/// taken a moment earlier, and nothing here feeds back into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopProbe {
    /// WTS session flags: 0 locked, 1 unlocked. None when Windows gave no record.
    pub lock: Option<u32>,
    /// Whether the calling thread is on `Default`. None when its desktop has no name.
    pub thread_default: Option<bool>,
    /// Whether the input desktop is `Default`. None when it cannot be opened or named.
    pub input_default: Option<bool>,
    /// Whether that desktop receives input. None when it cannot be opened or asked.
    pub receiving: Option<bool>,
}

pub fn desktop_probe() -> DesktopProbe {
    let lock = process_session()
        .and_then(info)
        .map(|data| data.SessionFlags as u32);
    unsafe {
        // The handle belongs to the thread and is never closed here.
        let thread_default = GetThreadDesktop(GetCurrentThreadId())
            .ok()
            .and_then(is_default);
        let (mut input_default, mut receiving) = (None, None);
        // Only read. The input desktop is never switched or written to here.
        if let Ok(input) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            let mut io = 0i32;
            receiving = GetUserObjectInformationW(
                HANDLE(input.0),
                UOI_IO,
                Some((&mut io as *mut i32).cast()),
                size_of::<i32>() as u32,
                None,
            )
            .ok()
            .map(|_| io != 0);
            input_default = is_default(input);
            let _ = CloseDesktop(input);
        }
        DesktopProbe {
            lock,
            thread_default,
            input_default,
            receiving,
        }
    }
}

pub(crate) fn check(scope: Scope, _prompt: bool) -> (Option<u64>, AgentStatus) {
    if scope == Scope::Secure {
        return secure::check();
    }
    let data = process_session().and_then(info);
    let sid = data.and_then(identify).map(|(login, _)| login.stamp());
    let flags = data.map(|d| d.SessionFlags as u32);
    (sid, desktop_status(sid, flags, unlocked))
}

fn desktop_status(
    sid: Option<u64>,
    flags: Option<u32>,
    input_ready: impl FnOnce() -> Option<bool>,
) -> AgentStatus {
    let available =
        sid.is_some() && flags == Some(WTS_SESSIONSTATE_UNLOCK) && input_ready() == Some(true);
    let mut status = guard::probe(sid, Some(!available), None);
    // Unknown WTS state and a non-default input desktop also block access,
    // but neither is proof that Windows locked this user's session.
    status.windows_session_locked = sid.is_some() && flags == Some(WTS_SESSIONSTATE_LOCK);
    status
}

fn primary() -> Result<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let adapter = factory
                .EnumAdapters1(i)
                .context("no primary DXGI adapter")?;
            for j in 0.. {
                let output = match adapter.EnumOutputs(j) {
                    Ok(value) => value,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = output.GetDesc()?;
                let r = desc.DesktopCoordinates;
                if desc.AttachedToDesktop.as_bool()
                    && r.left == 0
                    && r.top == 0
                    && r.right > 0
                    && r.bottom > 0
                {
                    return Ok((adapter, output.cast()?, desc));
                }
            }
        }
    }
    anyhow::bail!("no primary output")
}

pub fn dimensions() -> Result<(u32, u32)> {
    // Query the primary display mode without opening a DXGI factory on every heartbeat.
    gdi::dimensions().or_else(|_| {
        let rect = primary()?.2.DesktopCoordinates;
        Ok((rect.right.try_into()?, rect.bottom.try_into()?))
    })
}

// The old duplication object is invalid after a display topology change.
// Recreate it only after the worker has observed a pause and rechecked access.
pub fn output_changed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<windows::core::Error>()
        .is_some_and(|e| e.code() == DXGI_ERROR_ACCESS_LOST)
}

pub fn capture_denied(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<windows::core::Error>()
        .is_some_and(|e| e.code() == windows::Win32::Foundation::E_ACCESSDENIED)
}

/// Keep the actual HRESULT through anyhow context; never parse display text.
pub fn capture_hresult(error: &anyhow::Error) -> Option<u32> {
    error
        .downcast_ref::<windows::core::Error>()
        .map(|e| e.code().0 as u32)
}

fn gdi_fallback(err: &anyhow::Error, secure: bool) -> Option<u32> {
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_NOINTERFACE};
    let code = err.downcast_ref::<windows::core::Error>()?.code();
    let missing = matches!(
        code,
        DXGI_ERROR_NOT_FOUND | DXGI_ERROR_UNSUPPORTED | E_NOINTERFACE
    );
    // A secure desktop may simply not offer duplication. The worker is already on it
    // by its own right, so this denial is not a reason to stop (design 3.4).
    let denied = secure && matches!(code, E_ACCESSDENIED | DXGI_ERROR_ACCESS_DENIED);
    (missing || denied).then_some(code.0 as u32)
}

fn init_fallback(err: &anyhow::Error, scope: Scope, previous_hr: Option<u32>) -> Option<u32> {
    gdi_fallback(err, scope == Scope::Secure).or_else(|| {
        // A reattached display can keep reporting a busy or reset GPU, and a console
        // without a monitor refuses duplication of an unlocked desktop for good.
        // Only a repeat of the same failure can select this path.
        let hr = err.downcast_ref::<windows::core::Error>()?.code().0 as u32;
        (scope == Scope::Login && windows_session::login_startup_fallback(hr, previous_hr))
            .then_some(hr)
    })
}

const FIRST_FRAME_TIMEOUT_LIMIT: u8 = 5;

pub(crate) enum Source<D = Box<DxgiSource>> {
    Dxgi {
        source: D,
        // None once a complete image exists. Idle outputs normally time out.
        startup_timeouts: Option<u8>,
    },
    Gdi(u32),
}

impl Source {
    pub fn for_scope(scope: Scope, previous_hr: Option<u32>) -> Result<Self> {
        match DxgiSource::new() {
            Ok(source) => Ok(Self::dxgi(Box::new(source))),
            Err(e) => {
                let Some(reason) = init_fallback(&e, scope, previous_hr) else {
                    return Err(e);
                };
                gdi::dimensions()?;
                Ok(Self::Gdi(reason))
            }
        }
    }

    pub fn read(&mut self, force: bool) -> Result<Option<Pixels>> {
        self.read_with(force, |source, force| source.read(force), gdi::read)
    }
}

impl<D> Source<D> {
    fn dxgi(source: D) -> Self {
        Self::Dxgi {
            source,
            startup_timeouts: Some(0),
        }
    }

    fn dxgi_result(&self) -> u32 {
        match self {
            Self::Dxgi { .. } => 0,
            Self::Gdi(reason) => *reason,
        }
    }

    fn read_with(
        &mut self,
        force: bool,
        read_dxgi: impl FnOnce(&mut D, bool) -> Result<Option<Pixels>>,
        read_gdi: impl FnOnce() -> Result<Pixels>,
    ) -> Result<Option<Pixels>> {
        let Self::Dxgi {
            source,
            startup_timeouts,
        } = self
        else {
            return read_gdi().map(Some);
        };
        let result = read_dxgi(source, force);
        if let Some(count) = startup_timeouts {
            match &result {
                Ok(Some(_)) => *startup_timeouts = None,
                // Only AcquireNextFrame WAIT_TIMEOUT yields Ok(None). Count
                // bounded waits, never zero-duration polls or driver errors.
                Ok(None) if force => {
                    *count += 1;
                    if *count == FIRST_FRAME_TIMEOUT_LIMIT {
                        // Drop duplication now. The next request must pass the
                        // normal session checks before it can read with GDI.
                        *self = Self::Gdi(DXGI_ERROR_WAIT_TIMEOUT.0 as u32);
                    }
                }
                _ => *count = 0,
            }
        }
        result
    }
}

impl Capture {
    /// S_OK for DXGI, or the original HRESULT that required GDI fallback.
    pub fn dxgi_result(&self) -> u32 {
        self.source.dxgi_result()
    }
}

pub(crate) struct DxgiSource {
    output: IDXGIOutput1,
    desktop: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    desc: DXGI_OUTPUT_DESC,
    position: DXGI_OUTDUPL_POINTER_POSITION,
    shape: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    cursor: Vec<u8>,
}

impl DxgiSource {
    pub fn new() -> Result<Self> {
        let (adapter, output, desc) = primary()?;
        let r = desc.DesktopCoordinates;
        let (mut w, mut h) = (u32::try_from(r.right)?, u32::try_from(r.bottom)?);
        pixel_bytes(w, h)?;
        if matches!(
            desc.Rotation,
            DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270
        ) {
            std::mem::swap(&mut w, &mut h);
        }
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.context("missing D3D device")?;
            let context = context.context("missing D3D context")?;
            let desktop = output
                .DuplicateOutput(&device)
                .context("DXGI DuplicateOutput failed on the primary display")?;
            let mut staging = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut staging),
            )?;
            Ok(Self {
                output,
                desktop,
                context,
                staging: staging.context("staging texture")?,
                desc,
                position: Default::default(),
                shape: Default::default(),
                cursor: vec![],
            })
        }
    }

    fn copy(
        &mut self,
        resource: Option<IDXGIResource>,
        info: DXGI_OUTDUPL_FRAME_INFO,
    ) -> Result<Pixels> {
        let texture: ID3D11Texture2D = resource.context("no desktop texture")?.cast()?;
        let rect = self.desc.DesktopCoordinates;
        let (width, height) = (rect.right as u32, rect.bottom as u32);
        let mut frame = Pixels {
            width,
            height,
            bgra: vec![0; pixel_bytes(width, height)?],
        };
        unsafe {
            let mut src = D3D11_TEXTURE2D_DESC::default();
            let mut dst = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut src);
            self.staging.GetDesc(&mut dst);
            ensure!(
                (src.Width, src.Height, src.Format) == (dst.Width, dst.Height, dst.Format),
                "DXGI format changed"
            );
            self.context.CopyResource(&self.staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            // Map pins this staging texture through Unmap. Copy only row data,
            // skipping the device-dependent padding at the end of each row.
            let valid = !mapped.pData.is_null() && mapped.RowPitch >= src.Width * 4;
            if valid {
                for y in 0..src.Height {
                    let ptr = mapped
                        .pData
                        .cast::<u8>()
                        .add(y as usize * mapped.RowPitch as usize);
                    let row = std::slice::from_raw_parts(ptr, src.Width as usize * 4);
                    if self.desc.Rotation == DXGI_MODE_ROTATION_IDENTITY {
                        let start = (y * width * 4) as usize;
                        frame.bgra[start..start + row.len()].copy_from_slice(row);
                    } else {
                        for x in 0..src.Width {
                            let (dx, dy) = match self.desc.Rotation {
                                DXGI_MODE_ROTATION_ROTATE90 => (width - 1 - y, x),
                                DXGI_MODE_ROTATION_ROTATE180 => (width - 1 - x, height - 1 - y),
                                DXGI_MODE_ROTATION_ROTATE270 => (y, height - 1 - x),
                                _ => (x, y),
                            };
                            let dest = ((dy * width + dx) * 4) as usize;
                            let at = x as usize * 4;
                            frame.bgra[dest..dest + 4].copy_from_slice(&row[at..at + 4]);
                        }
                    }
                }
            }
            self.context.Unmap(&self.staging, 0);
            ensure!(valid, "invalid mapped texture");
            if info.LastMouseUpdateTime != 0 {
                self.position = info.PointerPosition;
            }
            if info.PointerShapeBufferSize != 0 {
                ensure!(info.PointerShapeBufferSize <= 16 << 20, "oversized cursor");
                self.cursor.resize(info.PointerShapeBufferSize as usize, 0);
                let mut size = 0;
                self.desktop.GetFramePointerShape(
                    info.PointerShapeBufferSize,
                    self.cursor.as_mut_ptr().cast(),
                    &mut size,
                    &mut self.shape,
                )?;
                self.cursor.truncate(size as usize);
            }
        }
        if self.position.Visible.as_bool() && !self.cursor.is_empty() {
            let shape = self.shape;
            let pos = self.position.Position;
            cursor::Pointer {
                kind: shape.Type,
                width: shape.Width as usize,
                height: shape.Height as usize,
                pitch: shape.Pitch as usize,
                bytes: &self.cursor,
            }
            .draw(&mut frame, pos.x, pos.y)?;
        }
        Ok(frame)
    }

    pub fn read(&mut self, force: bool) -> Result<Option<Pixels>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        unsafe {
            if self.output.GetDesc()? != self.desc {
                return Err(windows::core::Error::from_hresult(DXGI_ERROR_ACCESS_LOST).into());
            }
            match self.desktop.AcquireNextFrame(
                if force { 50 } else { 0 },
                &mut info,
                &mut resource,
            ) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    // DXGI emits only changed frames. On an unchanged output a
                    // forced keyframe must reencode the last complete surface.
                    return Ok(None);
                }
                result => result?,
            }
            let frame = self.copy(resource, info);
            self.desktop.ReleaseFrame()?;
            let frame = frame?;
            Ok(Some(frame))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_NOINTERFACE};

    #[test]
    fn only_explicit_windows_lock_is_reported_as_locked() {
        let lock = Some(WTS_SESSIONSTATE_LOCK);
        let open = Some(WTS_SESSIONSTATE_UNLOCK);
        for (session, flags, input, available, locked) in [
            (Some(7), lock, Some(true), false, true),
            (Some(7), open, Some(true), true, false),
            (Some(7), open, Some(false), false, false),
            (Some(7), open, None, false, false),
            (Some(7), Some(u32::MAX), Some(true), false, false),
            (None, lock, Some(true), false, false),
            (None, None, None, false, false),
        ] {
            let status = desktop_status(session, flags, || input);
            assert_eq!(status.desktop_available, available);
            assert_eq!(status.windows_session_locked, locked);
            assert!(!status.supports_secure_desktop);
        }
    }

    #[test]
    fn capture_denial_is_identified_by_hresult_not_error_text() {
        let denied =
            anyhow::Error::new(windows::core::Error::from_hresult(E_ACCESSDENIED)).context("read");
        assert!(capture_denied(&denied));
        for code in [
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_SESSION_DISCONNECTED,
            DXGI_ERROR_WAIT_TIMEOUT,
        ] {
            assert!(!capture_denied(
                &windows::core::Error::from_hresult(code).into()
            ));
        }
        assert!(!capture_denied(&anyhow::anyhow!("0x80070005")));
    }

    #[test]
    fn login_retry_only_falls_back_for_the_same_driver_error() {
        for code in [
            DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
        ] {
            let error = anyhow::Error::new(windows::core::Error::from_hresult(code))
                .context("DXGI initialization");
            let hr = code.0 as u32;
            assert_eq!(capture_hresult(&error), Some(hr));
            assert_eq!(init_fallback(&error, Scope::Login, Some(hr)), Some(hr));
            assert_eq!(init_fallback(&error, Scope::Login, None), None);
            assert_eq!(init_fallback(&error, Scope::Login, Some(hr ^ 1)), None);
            assert_eq!(init_fallback(&error, Scope::Secure, Some(hr)), None);
        }
        for code in [
            DXGI_ERROR_ACCESS_DENIED,
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_SESSION_DISCONNECTED,
            DXGI_ERROR_INVALID_CALL,
        ] {
            let error = anyhow::Error::new(windows::core::Error::from_hresult(code));
            assert_eq!(
                init_fallback(&error, Scope::Login, Some(code.0 as u32)),
                None
            );
        }
        // Duplication refused on an unlocked desktop, as on a console without a monitor:
        // one refusal is a desktop in transition, the same one again is not.
        let denied = anyhow::Error::new(windows::core::Error::from_hresult(E_ACCESSDENIED))
            .context("DXGI initialization");
        let hr = E_ACCESSDENIED.0 as u32;
        assert_eq!(init_fallback(&denied, Scope::Login, Some(hr)), Some(hr));
        assert_eq!(init_fallback(&denied, Scope::Login, None), None);
        assert_eq!(init_fallback(&denied, Scope::Login, Some(hr ^ 1)), None);
        let text = anyhow::anyhow!("DXGI_ERROR_DEVICE_RESET");
        assert_eq!(capture_hresult(&text), None);
        assert_eq!(
            init_fallback(&text, Scope::Login, Some(DXGI_ERROR_DEVICE_RESET.0 as u32)),
            None
        );
    }

    #[test]
    fn gdi_initialization_fallback_is_limited_to_expected_errors() {
        for code in [DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED, E_NOINTERFACE] {
            let error =
                anyhow::Error::new(windows::core::Error::from_hresult(code)).context("DXGI");
            let source: Source = Source::Gdi(gdi_fallback(&error, false).unwrap());
            assert_eq!(source.dxgi_result(), code.0 as u32);
        }
        for code in [
            E_ACCESSDENIED,
            DXGI_ERROR_ACCESS_DENIED,
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_SESSION_DISCONNECTED,
            DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        ] {
            let error = anyhow::Error::new(windows::core::Error::from_hresult(code));
            assert!(gdi_fallback(&error, false).is_none());
            // Only a secure worker may read the same screen with GDI after a denial.
            assert_eq!(
                gdi_fallback(&error, true).is_some(),
                matches!(code, E_ACCESSDENIED | DXGI_ERROR_ACCESS_DENIED)
            );
        }
        assert!(gdi_fallback(&anyhow::anyhow!("unknown error"), true).is_none());
    }

    fn test_frame() -> Pixels {
        Pixels {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        }
    }

    #[test]
    fn first_frame_timeouts_switch_to_gdi_on_the_next_checked_read() -> Result<()> {
        let mut source = Source::dxgi(());
        for _ in 0..5 {
            assert!(
                source
                    .read_with(true, |_, _| Ok(None), || panic!("too early"))?
                    .is_none()
            );
        }
        assert_eq!(source.dxgi_result(), DXGI_ERROR_WAIT_TIMEOUT.0 as u32);
        for force in [true, false] {
            let frame =
                source.read_with(force, |_, _| panic!("DXGI retried"), || Ok(test_frame()))?;
            assert_eq!(frame, Some(test_frame()));
        }
        Ok(())
    }

    #[test]
    fn a_completed_dxgi_frame_keeps_static_desktops_on_dxgi() -> Result<()> {
        let mut source = Source::dxgi(());
        for i in 0..20 {
            let frame =
                source.read_with(true, |_, _| Ok((i == 4).then(test_frame)), || panic!("GDI"))?;
            assert_eq!(frame.is_some(), i == 4);
        }
        assert_eq!(source.dxgi_result(), 0);
        Ok(())
    }

    #[test]
    fn polls_and_read_errors_do_not_trigger_gdi() -> Result<()> {
        let mut source = Source::dxgi(());
        for _ in 0..10 {
            source.read_with(false, |_, _| Ok(None), || panic!("GDI"))?;
        }
        for code in [
            DXGI_ERROR_ACCESS_LOST,
            E_ACCESSDENIED,
            DXGI_ERROR_SESSION_DISCONNECTED,
        ] {
            for _ in 0..4 {
                source.read_with(true, |_, _| Ok(None), || panic!("GDI"))?;
            }
            let err = source
                .read_with(
                    true,
                    |_, _| Err(windows::core::Error::from_hresult(code).into()),
                    || panic!("GDI"),
                )
                .unwrap_err();
            assert_eq!(
                err.downcast_ref::<windows::core::Error>().unwrap().code(),
                code
            );
            assert_eq!(source.dxgi_result(), 0);
        }
        Ok(())
    }

    #[test]
    fn session_change_before_gdi_read_blocks_the_frame() -> Result<()> {
        let mut source = Source::dxgi(());
        let mut frames = guard::Frames::new(1);
        for _ in 0..FIRST_FRAME_TIMEOUT_LIMIT {
            frames.capture(
                true,
                || Some(1),
                || source.read_with(true, |_, _| Ok(None), || panic!("too early")),
            )?;
        }
        assert_eq!(source.dxgi_result(), DXGI_ERROR_WAIT_TIMEOUT.0 as u32);
        assert!(
            frames
                .capture(true, || Some(2), || panic!("unexpected read"))
                .is_err()
        );
        Ok(())
    }

    #[test]
    #[ignore = "reads the primary display of the active Windows console"]
    fn gdi_primary_frame_after_simulated_dxgi_timeouts() -> Result<()> {
        let mut frames = guard::Frames::new(active_session(Scope::Login)?);
        let mut source = Source::dxgi(());
        let mut capture = || {
            frames.capture(
                true,
                || active_session(Scope::Login).ok(),
                || source.read_with(true, |_, _| Ok(None), gdi::read),
            )
        };
        for _ in 0..FIRST_FRAME_TIMEOUT_LIMIT {
            assert!(capture()?.is_none());
        }
        let frame = capture()?.context("no GDI frame after DXGI timeouts")?;
        assert_eq!((frame.width, frame.height), gdi::dimensions()?);
        assert_eq!(frame.bgra.len(), pixel_bytes(frame.width, frame.height)?);
        assert_eq!(source.dxgi_result(), DXGI_ERROR_WAIT_TIMEOUT.0 as u32);
        println!(
            "GDI after simulated DXGI timeouts: {}x{}",
            frame.width, frame.height
        );
        Ok(())
    }

    #[test]
    #[ignore = "reads the primary display of the active Windows console"]
    fn gdi_primary_frame_with_simulated_dxgi_error() -> Result<()> {
        let session = active_session(Scope::Login)?;
        let error = windows::core::Error::from_hresult(DXGI_ERROR_UNSUPPORTED);
        let mut source = Capture {
            scope: Scope::Login,
            source: Source::Gdi(
                gdi_fallback(&error.into(), false).context("expected GDI fallback")?,
            ),
            frames: guard::Frames::new(session),
        };
        let (width, height) = gdi::dimensions()?;
        let frame = source.capture(true)?.context("no GDI frame")?;
        ensure!((frame.width, frame.height) == (width, height));
        ensure!(frame.bgra.len() == pixel_bytes(width, height)?);
        assert_eq!(source.dxgi_result(), DXGI_ERROR_UNSUPPORTED.0 as u32);
        println!("GDI primary display: {width}x{height} (simulated DXGI_ERROR_UNSUPPORTED)");
        Ok(())
    }

    #[test]
    #[ignore = "reads the primary display of the active Windows console"]
    fn dxgi_primary_frame() -> Result<()> {
        let (width, height) = dimensions()?;
        let mut source = Capture::new(Scope::Login)?;
        assert_eq!(source.dxgi_result(), 0);
        for _ in 0..20 {
            if let Some(frame) = source.capture(true)? {
                ensure!(
                    matches!(source.source, Source::Dxgi { .. }),
                    "fell back to GDI"
                );
                ensure!((frame.width, frame.height) == (width, height));
                ensure!(frame.bgra.len() == pixel_bytes(width, height)?);
                println!("DXGI primary display: {width}x{height}");
                return Ok(());
            }
        }
        anyhow::bail!("no frame from the primary display")
    }
}
