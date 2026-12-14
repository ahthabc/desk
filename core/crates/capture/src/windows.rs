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
pub use secure::{attach_secure, filetime, follow_secure};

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

pub(crate) enum Source {
    Dxgi(Box<DxgiSource>),
    Gdi(u32),
}

impl Source {
    pub fn for_scope(scope: Scope) -> Result<Self> {
        match DxgiSource::new() {
            Ok(source) => Ok(Self::Dxgi(Box::new(source))),
            // Never retry a denial, session change or lost access with another API.
            Err(e) => {
                let Some(reason) = gdi_fallback(&e, scope == Scope::Secure) else {
                    return Err(e);
                };
                gdi::dimensions()?;
                Ok(Self::Gdi(reason))
            }
        }
    }

    fn dxgi_result(&self) -> u32 {
        match self {
            Self::Dxgi(_) => 0,
            Self::Gdi(reason) => *reason,
        }
    }

    pub fn read(&mut self, force: bool) -> Result<Option<Pixels>> {
        match self {
            Self::Dxgi(source) => source.read(force),
            Self::Gdi(_) => gdi::read().map(Some),
        }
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
    fn only_missing_or_unsupported_duplication_allows_gdi() {
        for code in [DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED, E_NOINTERFACE] {
            let error =
                anyhow::Error::new(windows::core::Error::from_hresult(code)).context("DXGI");
            let source = Source::Gdi(gdi_fallback(&error, false).unwrap());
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
        ensure!(matches!(source.source, Source::Dxgi(_)), "fell back to GDI");
        for _ in 0..20 {
            if let Some(frame) = source.capture(true)? {
                ensure!((frame.width, frame.height) == (width, height));
                ensure!(frame.bgra.len() == pixel_bytes(width, height)?);
                println!("DXGI primary display: {width}x{height}");
                return Ok(());
            }
        }
        anyhow::bail!("no frame from the primary display")
    }
}
