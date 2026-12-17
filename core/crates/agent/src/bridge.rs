#[cfg(any(windows, test))]
use crate::ipc::{DesktopProbe, VideoSample, VideoStage};
use crate::ipc::{Kind, Packet};
use anyhow::{Context, Result, ensure};
use desk_codec::Encoded;
use desk_net::Desktop;
use desk_proto::v1::{AgentStatus, DeviceState, MacosPermissionStatus, Reason, VideoCodec};
use desk_session::{Backend, Command, Fact};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, mpsc, watch};
// Only the console's session bookkeeping and its audit use these.
#[cfg(any(test, windows))]
use desk_proto::v1::SessionEventType;
#[cfg(any(test, windows))]
use std::collections::{HashMap, VecDeque};

#[cfg(any(test, windows))]
mod handover;
#[cfg(any(test, windows))]
pub(crate) mod windows_targets;
#[cfg(any(test, windows))]
pub(crate) use handover::SecureTarget;

/// The Windows desktop owner opts into server-managed access. Older,
/// narrower approvals never acquire additional rights on upgrade.
#[cfg(any(windows, test))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ServiceMode {
    pub owner: String,
    pub scope: ServiceScope,
}

#[cfg(any(windows, test))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ServiceScope {
    ServerPolicy,
    LegacyLogin(String),
}

/// Bound the time an already paused console can wait for a fresh WTS snapshot.
#[cfg(any(windows, test))]
pub(crate) const CONSOLE_RECHECK: Duration = Duration::from_secs(5);

#[derive(Default, Clone)]
pub struct Hub(Arc<Mutex<State>>, Arc<Notify>);

#[derive(PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot<'a> {
    state: &'a str,
    online: bool,
    allowed: bool,
    unattended: bool,
    connected_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    worker: &'static str,
    #[cfg(windows)]
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_session: Option<&'static str>,
    #[cfg(windows)]
    #[serde(skip_serializing_if = "Option::is_none")]
    dxgi_result: Option<u32>,
    macos_screen_recording: Option<bool>,
    macos_accessibility: Option<bool>,
}

fn permission(value: MacosPermissionStatus) -> Option<bool> {
    match value {
        MacosPermissionStatus::Granted => Some(true),
        MacosPermissionStatus::Denied => Some(false),
        MacosPermissionStatus::Unspecified => None,
    }
}

#[derive(Default)]
struct State {
    // 独立系统服务没有客户端开关，继续沿用原有的离线会话租约。
    allowed: Option<bool>,
    unattended: bool,
    request_id: Option<u64>,
    enabled: bool,
    online: bool,
    deleted: bool,
    state: Option<&'static str>,
    worker: Option<Worker>,
    secure: Option<Worker>,
    /// What each worker last reported, kept after it is gone: the service's notes tell
    /// an administrator why a desktop was not there.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    last_report: [Option<String>; 2],
    #[cfg(any(windows, test))]
    directory: windows_targets::Directory,
    /// The remote session and the console attachment, as the service last saw them. The
    /// desktop client has no console and keeps no session.
    #[cfg(any(windows, test))]
    session: Option<handover::Session>,
    #[cfg(any(windows, test))]
    service_mode: Option<ServiceMode>,
    #[cfg(windows)]
    service_store: Option<(crate::Store, String)>,
    #[cfg(any(windows, test))]
    pending_login: Option<handover::ConsoleChange>,
    #[cfg(any(windows, test))]
    console: Option<(u32, u64)>,
    /// Set by the first console reading: this Hub is the Windows service, which can run
    /// the secure worker. The server's policy decides who may use it.
    #[cfg(any(windows, test))]
    secure_support: bool,
    /// Whether the console sits at the logon screen, as the service last read it. Reported
    /// to every account: it informs and grants nothing.
    #[cfg(any(windows, test))]
    logon_screen: Option<bool>,
    /// Audit facts of the session, waiting for the session loop, oldest first (design 7).
    #[cfg(any(windows, test))]
    facts: VecDeque<Fact>,
    /// Why a reservation found no desktop, one line each, waiting for the service to note
    /// it for an administrator: the remote is told only that the desktop is unavailable.
    #[cfg(any(windows, test))]
    notes: VecDeque<String>,
    #[cfg(any(windows, test))]
    video_probe: Option<CaptureTrace>,
    /// Where the system service keeps its notes. With it the hub tells the server that
    /// it answers a log request; a desktop client's hub has none.
    service_log: Option<std::path::PathBuf>,
}

#[cfg(any(windows, test))]
struct CaptureTrace {
    tag: String,
    epoch: u32,
    start: Instant,
    seen: u32,
    received: bool,
}

#[cfg(any(windows, test))]
impl CaptureTrace {
    fn observe(&mut self, sample: VideoSample) -> Option<String> {
        let stage = sample.stage();
        let bit = 1 << (stage as u32);
        if self.seen & bit != 0 {
            return None;
        }
        let label = match stage {
            VideoStage::Off | VideoStage::Requested => return None,
            VideoStage::Deferred => "capture_deferred",
            VideoStage::Unavailable => "source_unavailable",
            VideoStage::CaptureInitError => "capture_init_error",
            VideoStage::CaptureInitRetry => "capture_init_retry",
            VideoStage::CaptureInitRecovered => "capture_init_recovered",
            VideoStage::EncoderInitError => "encoder_init_error",
            VideoStage::Capturing => "capturing",
            VideoStage::Captured => "captured",
            VideoStage::CaptureError => "capture_error",
            VideoStage::CaptureDenied => "capture_denied_pause",
            VideoStage::NoFrame => "capture_empty",
            VideoStage::EncodeError => "encode_error",
            VideoStage::FrameDiscarded => "encoded_discarded",
            VideoStage::Encoded => "encoded",
        };
        self.seen |= bit;
        let mut line = format!(
            "video sid={} epoch={} stage={label} elapsed_ms={} capture_us={} encode_us={}",
            self.tag,
            self.epoch,
            self.start.elapsed().as_millis(),
            sample.capture_us,
            sample.encode_us
        );
        if sample.init_attempt > 0 {
            line.push_str(&format!(" attempt={}", sample.init_attempt));
            if let Some(hr) = sample.init_hresult {
                line.push_str(&format!(" hresult=0x{hr:08X}"));
            }
        }
        Some(line)
    }
}

/// The two workers that may share one remote session on the console (design 3.1): the
/// signed-in user's worker on `Default`, and LocalSystem's worker on every other input
/// desktop. Elsewhere, and in the desktop client, only `Login` ever exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Login,
    Secure,
}
impl Side {
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    fn other(self) -> Self {
        match self {
            Self::Login => Self::Secure,
            Self::Secure => Self::Login,
        }
    }
}

impl State {
    fn can_activate(&self) -> bool {
        self.enabled && self.online && self.allowed != Some(false)
    }
    fn side(&self, side: Side) -> Option<&Worker> {
        match side {
            Side::Login => self.worker.as_ref(),
            Side::Secure => self.secure.as_ref(),
        }
    }
    fn side_mut(&mut self, side: Side) -> Option<&mut Worker> {
        match side {
            Side::Login => self.worker.as_mut(),
            Side::Secure => self.secure.as_mut(),
        }
    }
    fn set(&mut self, side: Side, worker: Option<Worker>) {
        match side {
            Side::Login => self.worker = worker,
            Side::Secure => self.secure = worker,
        }
    }
    fn workers(&mut self) -> impl Iterator<Item = &mut Worker> {
        self.worker.iter_mut().chain(self.secure.iter_mut())
    }
    /// The worker whose desktop the device offers: the one the session is bound to, or
    /// the one about to take it over. Without a session that is the login worker.
    fn present(&self) -> Option<&Worker> {
        #[cfg(any(windows, test))]
        if let Some(side) = self.offered() {
            return self.side(side);
        }
        self.worker.as_ref()
    }
    /// Whether `run` may still use `epoch`, and only on an available desktop.
    fn live(&self, run: u64, epoch: u32) -> bool {
        self.worker.iter().chain(self.secure.iter()).any(|w| {
            w.epoch == Epoch::Active(epoch) && w.run == Some(run) && w.status.desktop_available
        })
    }
    /// No desktop and no session: the device is disabled, offline or rejected.
    fn release(&mut self) {
        #[cfg(any(windows, test))]
        {
            self.pending_login = None;
        }
        self.worker = None;
        self.secure = None;
        #[cfg(any(windows, test))]
        self.forget();
    }
    /// Every worker this session ran on stops, then the session is forgotten.
    fn stopped(&mut self) -> Result<()> {
        // Without a session, which is everywhere but the Windows service, the login
        // worker is the session's worker.
        #[cfg(any(windows, test))]
        let bound = self.bound().or(Some(Side::Login));
        #[cfg(not(any(windows, test)))]
        let bound = Some(Side::Login);
        #[cfg(any(windows, test))]
        self.forget();
        let mut result = Ok(());
        for side in [Side::Login, Side::Secure] {
            let Some(w) = self.side_mut(side) else {
                continue;
            };
            // A worker that never joined this session is left as it is.
            if Some(side) != bound && w.run.is_none() && w.epoch == Epoch::Idle {
                continue;
            }
            w.run = None;
            w.connected_username = None;
            w.last_keyframe = None;
            w.epoch = Epoch::Idle;
            w.frames = None;
            #[cfg(windows)]
            {
                w.dxgi_result = None;
            }
            if w.commands.try_send(Packet::new(Kind::Stop)).is_err() {
                self.set(side, None);
                result = Err(anyhow::anyhow!("worker blocked"));
            }
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Epoch {
    Idle,
    Active(u32),
    Paused(u32),
}

impl Epoch {
    fn active(self) -> Option<u32> {
        match self {
            Self::Active(epoch) => Some(epoch),
            _ => None,
        }
    }

    fn next_start(self) -> Option<u32> {
        match self {
            Self::Idle => Some(1),
            Self::Active(_) => None,
            Self::Paused(epoch) => epoch.checked_add(1),
        }
    }
}

struct Worker {
    #[cfg(any(windows, test))]
    owner_sid: Option<String>,
    #[cfg(windows)]
    dxgi_result: Option<u32>,
    desktop: Desktop,
    status: AgentStatus,
    first_probe: Option<watch::Sender<()>>,
    display_pending: bool,
    run: Option<u64>,
    connected_username: Option<String>,
    epoch: Epoch,
    commands: mpsc::Sender<Packet>,
    control: bool,
    approved_frame: bool,
    #[cfg(any(windows, test))]
    last_sas: Option<Instant>,
    /// The secure desktop the worker is attached to, as it last reported (design 7).
    #[cfg(any(windows, test))]
    desktop_name: String,
    /// How the worker saw the lock state and the input desktop, as it last reported.
    #[cfg(any(windows, test))]
    probe: Option<DesktopProbe>,
    capturing: bool,
    force: bool,
    last_keyframe: Option<Instant>,
    frames: Option<mpsc::Sender<(u32, Encoded)>>,
}

use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Duration, Instant, interval, timeout},
};

impl Worker {
    fn available(&self) -> Result<Desktop, Reason> {
        self.status
            .desktop_available
            .then_some(self.desktop)
            .ok_or(self.status.unavailable_reason())
    }

    /// What it last said, in one line for the service's notes.
    fn describe(&self) -> String {
        #[cfg(not(any(windows, test)))]
        let attached = String::new();
        // The secure desktop it is on, as it last named it (design 7).
        #[cfg(any(windows, test))]
        let attached = format!(
            " attached={:?}{}",
            self.desktop_name,
            self.probe.as_ref().map(probed).unwrap_or_default()
        );
        format!(
            "available={} reason={:?} pending={} size={}x{} capturing={}{attached}",
            self.status.desktop_available,
            self.status.unavailable_reason(),
            self.display_pending,
            self.desktop.width,
            self.desktop.height,
            self.capturing,
        )
    }
}

/// A worker's probe in fixed words, for the service's notes. `unreadable`: Windows did
/// not let the worker open or name that desktop.
#[cfg(any(windows, test))]
fn probed(probe: &DesktopProbe) -> String {
    let seen = |value: Option<bool>, yes: &'static str, no: &'static str| match value {
        Some(true) => yes,
        Some(false) => no,
        None => "unreadable",
    };
    format!(
        " wts={} thread={} input={} io={}",
        match probe.lock {
            Some(0) => "locked",
            Some(1) => "unlocked",
            Some(_) => "unknown",
            None => "none",
        },
        seen(probe.thread_default, "default", "other"),
        seen(probe.input_default, "default", "other"),
        seen(probe.receiving, "true", "false"),
    )
}

fn absent() -> AgentStatus {
    AgentStatus {
        unavailable_reason: Reason::NoActiveSession as _,
        ..Default::default()
    }
}

impl Hub {
    /// Wait for the first report of the worker on `side`, then return what it offers.
    async fn probe(&self, side: Side) -> Result<Desktop, Reason> {
        let (original, mut pending) = {
            let s = self.0.lock().unwrap();
            let w = s.side(side).ok_or(Reason::NoActiveSession)?;
            let Some(report) = &w.first_probe else {
                return w.available();
            };
            (w.desktop, report.subscribe())
        };
        let _ = timeout(Duration::from_secs(1), pending.changed()).await;
        let s = self.0.lock().unwrap();
        let w = s.side(side).ok_or(Reason::LocalSessionChanged)?;
        if w.desktop.session != original.session || w.desktop.worker != original.worker {
            return Err(Reason::LocalSessionChanged);
        }
        w.available()
    }

    /// The service's own notes may be read from the server, by whoever it lets.
    pub fn service_log(&self, store: &crate::Store) {
        self.0.lock().unwrap().service_log = Some(store.0.clone());
    }

    pub fn companion() -> Self {
        let hub = Self::default();
        hub.0.lock().unwrap().allowed = Some(false);
        hub
    }

    /// 返回 true 时，桌面进程必须在回执之前销毁旧的本地 worker。
    pub fn configure(&self, value: bool, unattended: bool, request_id: Option<u64>) -> bool {
        let mut s = self.0.lock().unwrap();
        if s.allowed.is_none() {
            // 系统服务没有本机用户配置通道。
            return false;
        }
        s.request_id = request_id;
        // 无人值守只可在本机已在线获批、没有入站会话时显式开启。
        // 拒绝在远控过程中通过注入输入扩大授权，失败时停止远控并确认当前状态。
        let allow = value
            && if unattended {
                request_id.is_some()
                    && s.enabled
                    && s.online
                    && s.worker.as_ref().is_none_or(|w| w.run.is_none())
            } else {
                matches!(s.state, None | Some("active" | "pending"))
            };
        let unattended = unattended && allow;
        let changed = s.allowed != Some(allow) || s.unattended != unattended;
        if changed {
            s.worker = None;
            s.allowed = Some(allow);
            s.unattended = unattended;
        }
        changed
    }

    /// 只有进程内桌面伴侣持有 Hub。独立 worker 的 IPC 无法传递免确认标志。
    pub fn preapproved(&self, run: u64) -> bool {
        let s = self.0.lock().unwrap();
        s.allowed == Some(true)
            && s.can_activate()
            && s.unattended
            && s.worker
                .as_ref()
                .is_some_and(|w| w.run == Some(run) && w.epoch.active().is_some())
    }

    pub async fn signal_changed(&self) {
        self.1.notified().await;
    }

    pub fn enabled(&self) -> bool {
        self.0.lock().unwrap().can_activate()
    }
    pub fn deleted_by_server(&self) -> bool {
        self.0.lock().unwrap().deleted
    }
    /// Whether the console sits at the logon screen, as the service last read it. Reported
    /// to every account, so that a controller can tell a sign-in screen from a device
    /// without a desktop. It informs only and grants nothing.
    #[cfg(any(windows, test))]
    pub(crate) fn logon_screen(&self, logon_screen: Option<bool>) {
        self.0.lock().unwrap().logon_screen = logon_screen;
    }
    /// The account names of the logins the service is about to list, by the stamp of
    /// their session. Read outside the Hub's lock, where Windows is asked (design 7).
    #[cfg(any(windows, test))]
    pub(crate) fn logon_users(&self, users: impl IntoIterator<Item = (u64, String)>) {
        self.0.lock().unwrap().directory.users = users.into_iter().collect();
    }
    pub fn snapshot<'a>(&self, initial: &'a str) -> Snapshot<'a> {
        let s = self.0.lock().unwrap();
        let present = s.present();
        let status = present.map_or_else(absent, |w| w.status.clone());
        Snapshot {
            state: s.state.unwrap_or(initial),
            online: s.online,
            allowed: s.allowed.unwrap_or(false),
            unattended: s.unattended,
            connected_username: present.and_then(|w| w.connected_username.clone()),
            request_id: s.request_id,
            macos_screen_recording: permission(status.macos_screen_recording()),
            macos_accessibility: permission(status.macos_accessibility()),
            #[cfg(windows)]
            windows_session: (s.allowed == Some(true) && s.can_activate())
                .then(desk_capture::session_state),
            #[cfg(windows)]
            dxgi_result: present.and_then(|w| w.dxgi_result),
            worker: match present {
                None => "offline",
                Some(w) if w.status.desktop_available => "ready",
                Some(w) if w.display_pending => "display_pending",
                Some(w) if w.first_probe.is_some() => "starting",
                Some(w) => w.status.unavailable_reason().as_str_name(),
            },
        }
    }
    pub fn summary(&self, initial: &str) -> String {
        let s = self.snapshot(initial);
        let signal = if s.online { "online" } else { "offline" };
        let summary = format!("state={} signal={signal} worker={}", s.state, s.worker);
        #[cfg(windows)]
        let summary = match s.dxgi_result {
            Some(0) => format!("{summary} capture=DXGI"),
            Some(code) => format!("{summary} capture=GDI dxgi_hresult=0x{code:08X}"),
            None => format!("{summary} capture=none"),
        };
        summary
    }
    /// The login worker, as the tests and the desktop client see it.
    #[cfg(test)]
    fn attach(&self, session: u64) -> Result<mpsc::Receiver<Packet>> {
        self.attach_side(Side::Login, session)
    }
    #[cfg(test)]
    fn attach_side(&self, side: Side, session: u64) -> Result<mpsc::Receiver<Packet>> {
        self.attach_peer(side, session, None)
    }
    fn attach_peer(
        &self,
        side: Side,
        session: u64,
        _owner: Option<String>,
    ) -> Result<mpsc::Receiver<Packet>> {
        let mut s = self.0.lock().unwrap();
        ensure!(s.can_activate() && s.side(side).is_none());
        let (commands, rx) = mpsc::channel(128);
        let worker = Worker {
            #[cfg(any(windows, test))]
            owner_sid: _owner,
            #[cfg(windows)]
            dxgi_result: None,
            desktop: Desktop {
                session,
                worker: rand::random(),
                width: 0,
                height: 0,
                codec: VideoCodec::Vp9,
            },
            status: AgentStatus {
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            },
            first_probe: Some(watch::channel(()).0),
            display_pending: false,
            run: None,
            connected_username: None,
            epoch: Epoch::Idle,
            commands,
            control: false,
            approved_frame: false,
            #[cfg(any(windows, test))]
            last_sas: None,
            #[cfg(any(windows, test))]
            desktop_name: String::new(),
            #[cfg(any(windows, test))]
            probe: None,
            capturing: false,
            force: false,
            last_keyframe: None,
            frames: None,
        };
        s.set(side, Some(worker));
        Ok(rx)
    }
    #[cfg(test)]
    fn receive(&self, msg: Packet) -> Result<()> {
        self.receive_side(Side::Login, msg)
    }
    fn receive_side(&self, side: Side, msg: Packet) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        #[cfg(any(windows, test))]
        if msg.kind() == Kind::VideoNote {
            // A diagnostic never acknowledges a command or changes the active worker.
            if !s
                .side(side)
                .is_some_and(|w| w.run == Some(msg.session) && w.epoch == Epoch::Active(msg.epoch))
            {
                return Ok(());
            }
            if let Some(line) = s
                .video_probe
                .as_mut()
                .filter(|trace| trace.epoch == msg.epoch)
                .and_then(|trace| trace.observe(msg.sample?))
            {
                s.notes.push_back(line);
            }
            return Ok(());
        }
        #[cfg(any(windows, test))]
        if msg.kind() == Kind::Ready {
            if side == Side::Secure && s.rechecking_console() {
                // A heartbeat can race the service's WTS poll. Require a new
                // Ready after the original attachment has been verified.
                return Ok(());
            }
            s.reported(side, msg.status.as_ref().context("missing status")?);
        }
        let w = s.side_mut(side).context("worker disconnected")?;
        match msg.kind() {
            Kind::Ready => {
                let status = msg.status.context("missing status")?;
                #[cfg(any(windows, test))]
                {
                    w.desktop_name = msg.desktop.chars().take(64).collect();
                    w.probe = msg.probe;
                }
                ensure!(
                    status.windows_desktops.is_empty(),
                    "worker cannot advertise sessions"
                );
                // Only the service reports support. Whether a ticket may use it is the
                // server's decision (design 4.2).
                ensure!(
                    !status.supports_secure_desktop,
                    "worker cannot advertise secure desktop support"
                );
                ensure!(
                    !status.windows_session_locked
                        || (!status.desktop_available
                            && status.unavailable_reason() == Reason::DesktopUnavailable),
                    "inconsistent lock report"
                );
                if status.desktop_available {
                    // Keep the interruption visible until the session loop sends Pause.
                    // A subsequent heartbeat can then announce readiness for a new epoch.
                    if w.epoch.active().is_some() && !w.status.desktop_available {
                        return Ok(());
                    }
                    ensure!(
                        msg.width != 0
                            && msg.height != 0
                            && msg.width as u64 * msg.height as u64 <= 1920 * 1080
                    );
                    w.desktop.width = msg.width;
                    w.desktop.height = msg.height;
                }
                w.display_pending = msg.display_pending
                    && !status.windows_session_locked
                    && !status.desktop_available
                    && status.unavailable_reason() == Reason::DesktopUnavailable;
                w.status = status;
                #[cfg(windows)]
                if !w.status.desktop_available {
                    w.dxgi_result = None;
                }
                // 只有首次探测主屏失败时继续等待。锁屏、权限不足等立即返回。
                // 结束探测或移除 worker 都会关闭通道，唤醒等待者。
                if !w.display_pending {
                    w.first_probe = None;
                }
            }
            Kind::Frame => {
                // 记录实际编码完成的关键帧。即使入队失败或暂停，也要遵守每秒一次的限制。
                if w.run == Some(msg.session) && msg.keyframe {
                    w.last_keyframe = Some(Instant::now());
                }
                #[cfg(any(windows, test))]
                let bytes = msg.video.len();
                if w.epoch == Epoch::Active(msg.epoch)
                    && w.run == Some(msg.session)
                    && w.status.desktop_available
                {
                    w.approved_frame |= msg.keyframe;
                    #[cfg(windows)]
                    {
                        w.dxgi_result = msg.dxgi_result;
                    }
                    // 若 IPC 后端丢失了参考帧，必须跳过所有后续差分帧，直到新关键帧入队。
                    if !w.force || msg.keyframe {
                        w.force = !w.frames.as_ref().is_some_and(|tx| {
                            tx.try_send((
                                msg.epoch,
                                Encoded {
                                    keyframe: msg.keyframe,
                                    data: msg.video,
                                },
                            ))
                            .is_ok()
                        });
                    }
                    #[cfg(any(windows, test))]
                    {
                        let dropped = w.force;
                        if let Some(trace) = s
                            .video_probe
                            .as_mut()
                            .filter(|t| msg.epoch == t.epoch && !t.received)
                        {
                            trace.received = true;
                            let backend = match msg.dxgi_result {
                                Some(0) => "DXGI".to_owned(),
                                Some(code) => format!("GDI dxgi_hresult=0x{code:08X}"),
                                None => "unknown".to_owned(),
                            };
                            let line = format!(
                                "video sid={} epoch={} stage=ipc_frame elapsed_ms={} key={} bytes={bytes} dropped={dropped} backend={backend}",
                                trace.tag,
                                trace.epoch,
                                trace.start.elapsed().as_millis(),
                                msg.keyframe
                            );
                            s.notes.push_back(line);
                        }
                    }
                }
            }
            _ => anyhow::bail!("invalid worker message"),
        }
        Ok(())
    }
    pub fn detach(&self) {
        self.detach_side(Side::Login);
    }
    fn detach_side(&self, side: Side) {
        self.0.lock().unwrap().set(side, None);
    }
    /// Identity of the worker on `side`, if it is up.
    fn instance_of(&self, side: Side) -> Option<(u64, u64)> {
        self.0
            .lock()
            .unwrap()
            .side(side)
            .map(|w| (w.desktop.session, w.desktop.worker))
    }

    /// 每次只服务一个经 OS 认证的 worker。监视和读写分开，避免定时器取消半包读取。
    pub async fn bridge(
        &self,
        io: impl AsyncRead + AsyncWrite + Unpin,
        session: impl FnMut() -> Option<u64>,
    ) -> Result<()> {
        self.bridge_side(Side::Login, io, None, session).await
    }

    #[cfg(windows)]
    pub async fn bridge_login(
        &self,
        io: impl AsyncRead + AsyncWrite + Unpin,
        owner: String,
        session: impl FnMut() -> Option<u64>,
    ) -> Result<()> {
        self.bridge_side(Side::Login, io, Some(owner), session)
            .await
    }

    /// The secure worker's pipe. It lives while the session that asked for the worker
    /// still holds the permission on the console attachment `target` (design 3.2), and
    /// while `running` reports the worker's process up.
    #[cfg(any(windows, test))]
    pub async fn bridge_secure(
        &self,
        io: impl AsyncRead + AsyncWrite + Unpin,
        target: SecureTarget,
        running: impl Fn() -> bool,
    ) -> Result<()> {
        self.bridge_side(Side::Secure, io, None, || {
            self.secure_needed(target)
                .then_some(target.stamp)
                .filter(|_| running())
        })
        .await
    }

    async fn bridge_side(
        &self,
        side: Side,
        io: impl AsyncRead + AsyncWrite + Unpin,
        owner: Option<String>,
        mut session: impl FnMut() -> Option<u64>,
    ) -> Result<()> {
        let sid = session().context("no local session")?;
        let mut commands = self.attach_peer(side, sid, owner)?;
        let (mut r, mut w) = tokio::io::split(io);
        let ack = tokio::sync::Notify::new();
        let reader = async {
            loop {
                let pkt = timeout(
                    Duration::from_secs(5),
                    Packet::read(&mut r, (8 << 20) + 1024),
                )
                .await??;
                if pkt.kind() == Kind::Ack {
                    ack.notify_one();
                } else {
                    self.receive_side(side, pkt)?;
                }
            }
        };
        let writer = async {
            let mut poll = interval(Duration::from_millis(200));
            Packet {
                session: sid,
                ..Packet::new(Kind::Activate)
            }
            .send(&mut w)
            .await?;
            loop {
                tokio::select! {
                    _ = poll.tick() => ensure!(session() == Some(sid), "local session changed"),
                    cmd = commands.recv() => {
                        let cmd = cmd.context("disconnected")?;
                        ensure!(!commands.is_closed(), "worker disconnected");
                        if matches!(cmd.kind(), Kind::Input | Kind::Capture) {
                            let live = self.0.lock().unwrap().live(cmd.session, cmd.epoch);
                            if !live {
                                continue;
                            }
                            // 至多一条已发出但尚未执行的命令。暂停或撤销时，剩下的本地队列
                            // 仍在服务里，依据 run/epoch 直接丢弃，不会积压在 OS 管道里。
                            cmd.send(&mut w).await?;
                            timeout(Duration::from_secs(2), ack.notified()).await?;
                            if cmd.kind() == Kind::Capture {
                                for worker in self.0.lock().unwrap().workers() {
                                    if worker.run == Some(cmd.session)
                                        && worker.epoch == Epoch::Active(cmd.epoch)
                                    {
                                        worker.capturing = false;
                                    }
                                }
                            }
                        } else {
                            cmd.send(&mut w).await?;
                        }
                    }
                }
            }
        };
        let result: Result<()> = tokio::select! { r=reader=>r, w=writer=>w };
        // Kept for `last_report`: the next line forgets the worker itself.
        {
            let mut s = self.0.lock().unwrap();
            let reported = s.side(side).map(Worker::describe);
            s.last_report[side as usize] = reported;
        }
        #[cfg(windows)]
        if side == Side::Secure {
            let attachment = desk_capture::console_session().map(|c| (c.number, c.stamp()));
            self.0.lock().unwrap().secure_exit(attachment);
            return result;
        }
        self.detach_side(side);
        result
    }

    /// What the worker on `side` last reported, also after it is gone.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn last_report(&self, side: Side) -> Option<String> {
        self.0.lock().unwrap().last_report[side as usize].clone()
    }
}

impl Backend for Hub {
    fn signal(&self, state: Option<DeviceState>) {
        let mut s = self.0.lock().unwrap();
        s.online = state.is_some();
        if let Some(state) = state {
            s.enabled = state == DeviceState::Active;
            if !s.enabled && s.unattended {
                s.allowed = Some(false);
                s.unattended = false;
            }
            s.state = Some(if s.enabled { "active" } else { "pending" });
        }
        #[cfg(any(windows, test))]
        if !s.online {
            s.invalidate_login_approval();
        }
        if !s.enabled || (s.allowed.is_some() && !s.online) {
            s.release();
        }
        self.1.notify_one();
    }
    fn rejected(&self, reason: desk_proto::v1::AuthRejectReason) {
        let mut s = self.0.lock().unwrap();
        s.enabled = false;
        s.online = false;
        s.allowed = s.allowed.map(|_| false);
        s.unattended = false;
        s.state = Some(if reason == desk_proto::v1::AuthRejectReason::Disabled {
            "disabled"
        } else {
            "rejected"
        });
        s.release();
        self.1.notify_one();
    }
    fn deleted(&self) {
        let mut s = self.0.lock().unwrap();
        *s = State {
            state: Some("deleted"),
            deleted: true,
            allowed: s.allowed.map(|_| false),
            ..Default::default()
        };
        self.1.notify_one();
    }
    fn status(&self) -> AgentStatus {
        let s = self.0.lock().unwrap();
        let mut status = s.present().map_or_else(absent, |w| w.status.clone());
        status.remote_control_allowed = s.allowed;
        status.supports_service_log = s.service_log.is_some();
        status.windows_desktops.clear();
        #[cfg(any(windows, test))]
        {
            // The Windows service can run the secure worker. The server's device policy
            // is the only key, and it signs the permission into tickets (design 4.2,
            // revised 2026-12-15).
            status.supports_secure_desktop = s.secure_support;
            status.windows_desktops = s.directory.advertised();
            status.windows_logon_screen = s.logon_screen;
        }
        status
    }
    fn instance(&self) -> Option<(u64, u64)> {
        let s = self.0.lock().unwrap();
        #[cfg(any(windows, test))]
        if let Some(desktop) = s.bound_desktop() {
            // The desktop the session reserved or started on. A worker that vanishes
            // does not change it: the loop pauses first and only then learns its fate.
            return Some((desktop.session, desktop.worker));
        }
        s.present().map(|w| (w.desktop.session, w.desktop.worker))
    }
    fn desktop(&self) -> Result<Desktop, Reason> {
        let s = self.0.lock().unwrap();
        #[cfg(any(windows, test))]
        return s.current();
        #[cfg(not(any(windows, test)))]
        s.worker
            .as_ref()
            .ok_or(Reason::NoActiveSession)?
            .available()
    }
    async fn initial_desktop(&self, target: &str) -> Result<Desktop, Reason> {
        #[cfg(windows)]
        {
            let s = self.0.lock().unwrap();
            if s.service_store.is_some() && s.session.is_none() {
                return Err(Reason::DeviceBusy);
            }
        }
        #[cfg(any(windows, test))]
        {
            self.for_target(target).await
        }
        #[cfg(not(any(windows, test)))]
        {
            if !target.is_empty() {
                return Err(Reason::LocalSessionChanged);
            }
            self.probe(Side::Login).await
        }
    }
    fn verified_grant(&self, _target: &desk_net::TicketTarget) {
        #[cfg(any(windows, test))]
        self.reserve(_target.secure_desktop, Some(_target.clone()));
    }
    fn handover(&self, previous: &Desktop, next: &Desktop) -> bool {
        #[cfg(any(windows, test))]
        {
            self.0.lock().unwrap().handover(previous, next)
        }
        #[cfg(not(any(windows, test)))]
        {
            let _ = (previous, next);
            false
        }
    }
    fn secure(&self) -> bool {
        #[cfg(any(windows, test))]
        {
            return self.0.lock().unwrap().secure();
        }
        #[cfg(not(any(windows, test)))]
        {
            false
        }
    }
    fn facts(&self) -> Vec<Fact> {
        #[cfg(any(windows, test))]
        return self.0.lock().unwrap().facts.drain(..).collect();
        #[cfg(not(any(windows, test)))]
        Vec::new()
    }
    fn log(&self) -> Vec<String> {
        // Read outside the lock: a file must not hold up a worker's report.
        let Some(dir) = self.0.lock().unwrap().service_log.clone() else {
            return Vec::new();
        };
        crate::Store(dir)
            .recent_notes()
            .unwrap_or_else(|error| vec![format!("notes unreadable: {error:#}")])
    }
    fn noted(&self, text: String) {
        // In with the reservations' lines: the service writes both, each once.
        #[cfg(any(windows, test))]
        {
            let mut s = self.0.lock().unwrap();
            // The desktop companion has no service loop draining notes.
            if s.allowed.is_none() {
                s.notes.push_back(text);
            }
        }
        #[cfg(not(any(windows, test)))]
        let _ = text;
    }
    fn video_epoch(&self, tag: &str, epoch: u32) {
        #[cfg(any(windows, test))]
        {
            let mut s = self.0.lock().unwrap();
            if s.allowed.is_none() && tag.len() == 8 && tag.bytes().all(|c| c.is_ascii_hexdigit()) {
                s.video_probe = Some(CaptureTrace {
                    tag: tag.to_owned(),
                    epoch,
                    start: Instant::now(),
                    seen: 0,
                    received: false,
                });
            } else {
                s.video_probe = None;
            }
        }
        #[cfg(not(any(windows, test)))]
        let _ = (tag, epoch);
    }
    fn command(&self, cmd: Command) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        if let Command::Stop = cmd {
            return s.stopped();
        }
        #[cfg(any(windows, test))]
        if let Command::Pause = cmd {
            // The loop paused on the bound worker. The session may move to the other one.
            s.paused();
        }
        #[cfg(windows)]
        let console = if s.allowed.is_none() && s.can_activate() {
            s.directory.current()
        } else {
            None
        };
        #[cfg(any(windows, test))]
        let side = s.route(&cmd).context("worker disconnected")?;
        #[cfg(not(any(windows, test)))]
        let side = Side::Login;
        #[cfg(any(windows, test))]
        let consented = match &cmd {
            Command::Start {
                desktop,
                epoch,
                control,
                ..
            } => {
                let inherited = s.takeover(side, desktop, *epoch)?;
                inherited || s.approve_login(side, desktop, *epoch, *control)
            }
            _ => false,
        };
        #[cfg(any(windows, test))]
        let probing = s.video_probe.as_ref().map(|trace| trace.epoch);
        let w = s.side_mut(side).context("worker disconnected")?;
        let mut pkt = match cmd {
            Command::Start {
                desktop,
                epoch,
                username,
                control,
            } => {
                ensure!(
                    desktop.session == w.desktop.session
                        && desktop.worker == w.desktop.worker
                        && w.status.desktop_available,
                    "desktop changed"
                );
                ensure!(w.epoch.next_start() == Some(epoch), "invalid desktop epoch");
                if w.run.is_some() {
                    ensure!(
                        w.connected_username.as_ref() == Some(&username) && w.control == control,
                        "session authorization changed"
                    );
                } else {
                    w.control = control;
                    w.connected_username = Some(username);
                    w.run = Some(rand::random());
                }
                w.approved_frame = false;
                w.epoch = Epoch::Active(epoch);
                w.capturing = false;
                w.force = w.last_keyframe.is_some();
                Packet {
                    control,
                    width: desktop.width,
                    height: desktop.height,
                    #[cfg(any(windows, test))]
                    consented,
                    #[cfg(any(windows, test))]
                    sample: (probing == Some(epoch)).then_some(VideoSample {
                        stage: VideoStage::Requested as i32,
                        ..Default::default()
                    }),
                    ..Packet::new(Kind::Start)
                }
            }
            Command::Capture {
                epoch,
                force,
                bitrate,
                fps,
            } => {
                if w.epoch != Epoch::Active(epoch) || !w.status.desktop_available {
                    return Ok(());
                }
                // 未恢复参考帧前不能发送差分帧。队列满时保留请求，等下一次采集再试。
                if w.capturing
                    || w.frames.as_ref().is_some_and(|tx| tx.capacity() == 0)
                    || ((force || w.force)
                        && w.last_keyframe
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(1)))
                {
                    w.force |= force;
                    return Ok(());
                }
                w.capturing = true;
                Packet {
                    keyframe: force || w.force,
                    bitrate,
                    fps,
                    ..Packet::new(Kind::Capture)
                }
            }
            Command::Input(event) => {
                if !w.control
                    || w.epoch != Epoch::Active(event.desktop_epoch)
                    || !w.status.desktop_available
                {
                    return Ok(());
                }
                if let Some(desk_proto::v1::input_event::Event::RequestSas(request)) = event.event {
                    #[cfg(windows)]
                    if request {
                        // Windows decides whether local policy permits it. Policy is never changed.
                        if let Some(target) =
                            console.filter(|t| s.sas(side, *t, event.desktop_epoch))
                        {
                            let attachment = (side == Side::Secure).then_some(s.console).flatten();
                            crate::windows::request_security_screen(target, attachment);
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = request;
                    return Ok(());
                }
                if matches!(event.event, Some(desk_proto::v1::input_event::Event::Key(k)) if !desk_input::supports_key(k.usb_hid_usage))
                {
                    return Ok(());
                }
                Packet {
                    input: Some(event),
                    ..Packet::new(Kind::Input)
                }
            }
            Command::Pause => {
                if let Epoch::Active(epoch) = w.epoch {
                    w.epoch = Epoch::Paused(epoch);
                }
                Packet::new(Kind::Pause)
            }
            Command::Stop => unreachable!("stopped before a worker was chosen"),
        };
        #[cfg(windows)]
        if matches!(pkt.kind(), Kind::Start | Kind::Pause | Kind::Stop) {
            w.dxgi_result = None;
        }
        pkt.session = w.run.unwrap_or_default();
        pkt.epoch = w.epoch.active().unwrap_or_default();
        #[cfg(any(windows, test))]
        let started = (pkt.kind(), w.desktop, pkt.epoch);
        // 始终保留 Pause/Stop 的位置。拥塞时让会话结束并清理原生资源。
        if matches!(pkt.kind(), Kind::Input | Kind::Capture) && w.commands.capacity() <= 2 {
            anyhow::bail!("worker queue saturated")
        }
        if w.commands.try_send(pkt).is_err() {
            s.set(side, None);
            anyhow::bail!("worker blocked")
        }
        #[cfg(any(windows, test))]
        match started {
            (Kind::Start, desktop, epoch) => s.arrived(side, desktop, epoch),
            (Kind::Input, ..) => s.typed(side),
            _ => {}
        }
        Ok(())
    }
    fn subscribe(&self) -> mpsc::Receiver<(u32, Encoded)> {
        let (tx, rx) = mpsc::channel(2);
        let mut s = self.0.lock().unwrap();
        // The session's worker, which is the login worker wherever nothing moves.
        #[cfg(any(windows, test))]
        let side = s.bound().unwrap_or(Side::Login);
        #[cfg(not(any(windows, test)))]
        let side = Side::Login;
        if let Some(w) = s.side_mut(side) {
            w.frames = Some(tx)
        }
        rx
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use desk_proto::v1::InputEvent;
    fn ready() -> Packet {
        Packet {
            width: 800,
            height: 600,
            status: Some(AgentStatus {
                desktop_available: true,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn initial_desktop_waits_only_for_the_original_worker() -> Result<()> {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, true, Some(1));
        let _rx = hub.attach(3)?;
        let (result, _) = tokio::join!(biased; hub.initial_desktop(""), async {
            let mut pending = Packet::new(Kind::Ready);
            pending.status = Some(AgentStatus {
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            });
            pending.display_pending = true;
            hub.receive(pending).unwrap();
            assert_eq!(hub.snapshot("active").worker, "display_pending");
            tokio::time::sleep(Duration::from_millis(250)).await;
            hub.receive(ready()).unwrap();
        });
        assert_eq!(result.unwrap().session, 3);
        for sid in [3, 4] {
            hub.detach();
            let _rx = hub.attach(3)?;
            let (result, _) = tokio::join!(biased; hub.initial_desktop(""), async {
                hub.detach();
                let _new = hub.attach(sid).unwrap();
                hub.receive(ready()).unwrap();
            });
            assert_eq!(result.unwrap_err(), Reason::LocalSessionChanged);
        }
        hub.detach();
        let _rx = hub.attach(3)?;
        let start = Instant::now();
        assert_eq!(
            hub.initial_desktop("").await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        assert_eq!(start.elapsed(), Duration::from_secs(1));
        Ok(())
    }

    #[test]
    fn attached_worker_is_not_a_missing_login() -> Result<()> {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, true, Some(1));
        let _rx = hub.attach(3)?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert_eq!(
            hub.status().unavailable_reason(),
            Reason::DesktopUnavailable
        );
        hub.receive(ready())?;
        assert_eq!(hub.desktop().unwrap().session, 3);
        hub.detach();
        assert_eq!(hub.desktop().unwrap_err(), Reason::NoActiveSession);
        Ok(())
    }

    #[test]
    fn worker_activation_follows_authenticated_state() -> Result<()> {
        let hub = Hub::default();
        assert_eq!(hub.status().remote_control_allowed, None);
        assert!(hub.attach(1).is_err());
        hub.signal(Some(DeviceState::Pending));
        assert!(!hub.enabled());
        hub.signal(Some(DeviceState::Active));
        assert!(hub.enabled());
        let rx = hub.attach(1)?;
        hub.receive(ready())?;
        assert!(hub.desktop().is_ok());
        hub.signal(None);
        assert!(!rx.is_closed());
        hub.deleted();
        assert!(rx.is_closed());
        assert!(!hub.enabled());
        Ok(())
    }

    fn start_as(desktop: Desktop, epoch: u32, username: &str) -> Command {
        Command::Start {
            desktop,
            epoch,
            username: username.into(),
            control: true,
        }
    }

    #[test]
    fn video_notes_are_bounded_and_drop_stale_or_untrusted_details() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        hub.video_epoch("0123abcd", 1);
        hub.command(start_as(hub.desktop().unwrap(), 1, "private-user"))?;
        let cmd = rx.try_recv()?;
        assert_eq!(cmd.sample.unwrap().stage(), VideoStage::Requested);
        let mut pkt = Packet {
            epoch: 2,
            session: cmd.session,
            sample: Some(VideoSample {
                stage: VideoStage::NoFrame as _,
                capture_us: 11,
                encode_us: 0,
                ..Default::default()
            }),
            desktop: "never logged".to_owned(),
            ..Packet::new(Kind::VideoNote)
        };
        hub.receive(pkt.clone())?;
        assert!(hub.take_notes().is_empty());
        pkt.epoch = 1;
        for stage in [
            VideoStage::NoFrame,
            VideoStage::NoFrame,
            VideoStage::Encoded,
        ] {
            pkt.sample.as_mut().unwrap().set_stage(stage);
            hub.receive(pkt.clone())?;
        }
        let mut frames = hub.subscribe();
        pkt.kind = Kind::Frame as i32;
        pkt.keyframe = true;
        pkt.video = vec![1, 2, 3];
        pkt.dxgi_result = Some(0x887A0027);
        hub.receive(pkt)?;
        assert_eq!(frames.try_recv()?.1.data, [1, 2, 3]);
        let notes = hub.take_notes();
        assert_eq!(notes.len(), 3);
        assert!(notes[0].contains("stage=capture_empty"));
        assert!(notes[1].contains("stage=encoded"));
        assert!(notes[2].contains("stage=ipc_frame") && notes[2].contains("bytes=3 dropped=false"));
        assert!(notes[2].contains("backend=GDI dxgi_hresult=0x887A0027"));
        assert!(
            notes
                .iter()
                .all(|line| line.starts_with("video sid=0123abcd epoch=1 ")
                    && !line.contains("never logged")
                    && !line.contains("private-user"))
        );
        Ok(())
    }

    #[test]
    fn local_unattended_consent_is_bound_to_each_approved_session() -> Result<()> {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, true, Some(11));
        let mut rx = hub.attach(1)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        for name in ["alice", "newly-authorized"] {
            hub.command(start_as(desktop, 1, name))?;
            let run = rx.try_recv()?.session;
            assert!(hub.preapproved(run));
            assert!(!hub.preapproved(run.wrapping_add(1)));
            let state = hub.snapshot("active");
            assert_eq!(state.connected_username.as_deref(), Some(name));
            assert!(state.unattended);
            assert_eq!(state.request_id, Some(11));
            hub.command(Command::Pause)?;
            assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
            assert!(!hub.preapproved(run));
            hub.command(start_as(desktop, 2, name))?;
            assert_eq!(rx.try_recv()?.session, run);
            assert!(hub.preapproved(run));
            hub.command(Command::Stop)?;
            assert_eq!(rx.try_recv()?.kind(), Kind::Stop);
            assert!(!hub.preapproved(run));
            assert!(hub.snapshot("active").connected_username.is_none());
        }
        hub.configure(true, false, None);
        assert!(rx.is_closed());
        assert!(hub.command(start_as(desktop, 1, "alice")).is_err());
        Ok(())
    }

    #[test]
    fn unattended_requires_explicit_live_approval_and_drops_on_revocation() -> Result<()> {
        let hub = Hub::companion();
        for state in [None, Some(DeviceState::Pending)] {
            hub.signal(state);
            hub.configure(true, true, Some(1));
            assert!(!hub.snapshot("pending").unattended);
            assert!(!hub.snapshot("pending").allowed);
        }
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, true, None);
        assert!(!hub.enabled());
        hub.configure(true, true, Some(2));
        let rx = hub.attach(1)?;
        hub.receive(ready())?;
        hub.command(start_as(hub.desktop().unwrap(), 1, "alice"))?;
        hub.signal(None);
        assert!(rx.is_closed());
        let offline = hub.snapshot("active");
        assert!(offline.unattended && offline.connected_username.is_none());
        hub.signal(Some(DeviceState::Active));
        assert!(hub.enabled() && hub.snapshot("active").unattended);
        hub.rejected(desk_proto::v1::AuthRejectReason::Disabled);
        assert!(!hub.snapshot("active").unattended);
        hub.configure(true, true, Some(3));
        assert!(!hub.enabled());
        Ok(())
    }

    #[test]
    fn assisted_and_system_worker_cannot_escalate_to_unattended_during_a_session() -> Result<()> {
        for hub in [Hub::companion(), Hub::default()] {
            let companion = hub.status().remote_control_allowed.is_some();
            hub.signal(Some(DeviceState::Active));
            hub.configure(true, false, None);
            let mut rx = hub.attach(1)?;
            hub.receive(ready())?;
            let desktop = hub.desktop().unwrap();
            hub.command(start_as(desktop, 1, "alice"))?;
            let run = rx.try_recv()?.session;
            assert!(!hub.preapproved(run));
            hub.configure(true, true, Some(8));
            assert!(!hub.preapproved(run));
            let state = hub.snapshot("active");
            assert!(!state.unattended);
            assert_eq!(rx.is_closed(), companion);
            if companion {
                assert_eq!(state.request_id, Some(8));
                assert!(!state.allowed);
            }
        }
        Ok(())
    }

    #[test]
    fn user_worker_cannot_claim_secure_desktop_support() -> Result<()> {
        for hub in [Hub::default(), Hub::companion()] {
            hub.signal(Some(DeviceState::Active));
            hub.configure(true, false, None);
            let _rx = hub.attach(1)?;
            let mut packet = ready();
            packet.status.as_mut().unwrap().supports_secure_desktop = true;
            assert!(hub.receive(packet).is_err());
            assert!(!hub.status().supports_secure_desktop);
            assert!(!hub.status().desktop_available);
            hub.receive(ready())?;
            assert!(hub.status().desktop_available);
        }
        Ok(())
    }

    #[test]
    fn only_the_service_hands_its_notes_to_the_server() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = crate::Store(dir.path().to_owned());
        store.note("hub log test: worker missing");
        for hub in [Hub::default(), Hub::companion()] {
            assert!(!hub.status().supports_service_log);
            assert!(hub.log().is_empty());
        }
        let hub = Hub::default();
        hub.service_log(&store);
        assert!(hub.status().supports_service_log);
        let lines = hub.log();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with(" UTC hub log test: worker missing"));
        // Notes that cannot be read are an answer too, never a silent empty one.
        std::fs::remove_file(dir.path().join("notes.log"))?;
        std::fs::create_dir(dir.path().join("notes.log"))?;
        let lines = hub.log();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("notes unreadable: "), "{}", lines[0]);
        Ok(())
    }

    #[test]
    fn companion_reports_independent_permissions_only_for_attached_worker() -> Result<()> {
        use desk_proto::v1::MacosPermissionStatus::{Denied, Granted};
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, false, None);
        let _rx = hub.attach(1)?;
        let snapshot = || serde_json::to_value(hub.snapshot("active")).unwrap();
        for (screen, ax) in [(Granted, Denied), (Denied, Granted)] {
            hub.receive(Packet {
                status: Some(AgentStatus {
                    macos_screen_recording: screen as _,
                    macos_accessibility: ax as _,
                    unavailable_reason: Reason::PermissionNotGranted as _,
                    ..Default::default()
                }),
                ..Packet::new(Kind::Ready)
            })?;
            let data = snapshot();
            assert_eq!(data["macosScreenRecording"], screen == Granted);
            assert_eq!(data["macosAccessibility"], ax == Granted);
        }
        hub.configure(false, false, None);
        assert!(snapshot()["macosScreenRecording"].is_null());
        assert!(snapshot()["macosAccessibility"].is_null());
        Ok(())
    }

    #[test]
    fn companion_requires_both_authorizations_and_revokes_live_worker() -> Result<()> {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        assert_eq!(hub.status().remote_control_allowed, Some(false));
        assert!(hub.attach(1).is_err());
        hub.signal(Some(DeviceState::Pending));
        hub.configure(true, false, None);
        assert_eq!(hub.status().remote_control_allowed, Some(true));
        assert!(!hub.status().desktop_available);
        assert!(hub.attach(1).is_err());

        hub.signal(Some(DeviceState::Active));
        let rx = hub.attach(1)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let mut frames = hub.subscribe();
        hub.configure(false, false, None);
        assert!(rx.is_closed() && frames.is_closed());
        assert!(frames.try_recv().is_err());
        assert!(hub.desktop().is_err() && hub.instance().is_none());
        assert!(hub.command(Command::Input(InputEvent::default())).is_err());
        assert!(!hub.status().desktop_available);
        assert_eq!(hub.status().remote_control_allowed, Some(false));
        assert!(
            hub.summary("pending")
                .contains("state=active signal=online")
        );

        hub.configure(true, false, None);
        let rx = hub.attach(1)?;
        hub.receive(ready())?;
        assert!(hub.command(start_as(desktop, 1, "alice")).is_err());
        hub.signal(None);
        assert!(rx.is_closed() && !hub.enabled());
        hub.configure(false, false, None);
        hub.signal(Some(DeviceState::Active));
        assert!(!hub.enabled());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn backend_tracks_only_current_frames_and_clears_on_pause_or_stop() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let mut frame = Packet {
            session: rx.try_recv()?.session,
            epoch: 1,
            video: vec![1],
            keyframe: true,
            ..Packet::new(Kind::Frame)
        };
        let summary = || hub.summary("active");
        hub.receive(frame.clone())?;
        assert!(summary().contains("capture=none"));
        frame.dxgi_result = Some(0);
        hub.receive(frame.clone())?;
        assert!(summary().contains("capture=DXGI"));
        assert_eq!(
            serde_json::to_value(hub.snapshot("active"))?["dxgiResult"],
            0
        );
        hub.command(Command::Pause)?;
        assert!(summary().contains("capture=none"));
        hub.command(start_as(desktop, 2, "alice"))?;
        hub.receive(frame.clone())?;
        assert!(summary().contains("capture=none"));
        frame.epoch = 2;
        frame.dxgi_result = Some(0x887a0004);
        hub.receive(frame.clone())?;
        assert!(summary().contains("capture=GDI dxgi_hresult=0x887A0004"));
        hub.command(Command::Stop)?;
        hub.receive(frame)?;
        assert!(summary().contains("capture=none"));
        assert!(
            serde_json::to_value(hub.snapshot("active"))?
                .get("dxgiResult")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn fast_unlock_must_not_reactivate_the_pre_lock_epoch() -> Result<()> {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, false, None);
        let mut commands = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let session = commands.try_recv()?.session;
        let mut frames = hub.subscribe();
        let mut inconsistent = ready();
        inconsistent.status.as_mut().unwrap().windows_session_locked = true;
        assert!(hub.receive(inconsistent).is_err());
        let frame = |epoch| Packet {
            session,
            epoch,
            keyframe: true,
            video: vec![1],
            ..Packet::new(Kind::Frame)
        };
        hub.receive(Packet {
            status: Some(AgentStatus {
                windows_session_locked: true,
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        })?;
        assert!(hub.status().windows_session_locked);
        assert!(!hub.status().supports_secure_desktop);
        // An early ready report must not hide the transition from the session loop.
        hub.receive(ready())?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        hub.command(Command::Input(InputEvent {
            desktop_epoch: 1,
            ..Default::default()
        }))?;
        assert!(commands.try_recv().is_err());
        hub.receive(frame(1))?;
        assert!(frames.try_recv().is_err());
        hub.command(Command::Pause)?;
        assert_eq!(commands.try_recv()?.kind(), Kind::Pause);
        hub.receive(ready())?;
        assert!(!hub.status().windows_session_locked);
        hub.command(start_as(hub.desktop().unwrap(), 2, "alice"))?;
        assert_eq!(commands.try_recv()?.epoch, 2);
        hub.receive(frame(1))?;
        assert!(frames.try_recv().is_err());
        hub.receive(frame(2))?;
        assert_eq!(frames.try_recv()?.0, 2);
        Ok(())
    }

    #[test]
    fn start_requires_epoch_one_and_cannot_replace_an_active_run() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        for epoch in [0, 2] {
            assert!(hub.command(start_as(desktop, epoch, "alice")).is_err());
        }
        hub.command(start_as(desktop, 1, "alice"))?;
        assert_eq!(rx.try_recv()?.epoch, 1);
        for epoch in [1, 2] {
            assert!(hub.command(start_as(desktop, epoch, "bob")).is_err());
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(
            hub.snapshot("active").connected_username.as_deref(),
            Some("alice")
        );
        Ok(())
    }

    #[test]
    fn resume_requires_the_next_epoch_even_after_repeated_pause() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let run = rx.try_recv()?.session;
        for next in [2, 3] {
            for _ in 0..2 {
                hub.command(Command::Pause)?;
                assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
            }
            for epoch in [next - 1, next + 1] {
                assert!(hub.command(start_as(desktop, epoch, "alice")).is_err());
            }
            assert!(rx.try_recv().is_err());
            hub.command(start_as(desktop, next, "alice"))?;
            let start = rx.try_recv()?;
            assert_eq!((start.session, start.epoch), (run, next));
        }
        Ok(())
    }

    #[test]
    fn resume_preserves_the_approved_user_and_permission() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        let view = |epoch, name: &str| Command::Start {
            desktop,
            epoch,
            username: name.into(),
            control: false,
        };
        hub.command(view(1, "alice"))?;
        let run = rx.try_recv()?.session;
        hub.command(Command::Pause)?;
        assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
        assert!(hub.command(view(2, "bob")).is_err());
        assert!(hub.command(start_as(desktop, 2, "alice")).is_err());
        assert!(rx.try_recv().is_err());
        hub.command(view(2, "alice"))?;
        let resumed = rx.try_recv()?;
        assert_eq!((resumed.session, resumed.epoch), (run, 2));
        assert!(!resumed.control);
        Ok(())
    }

    #[test]
    fn old_worker_old_epoch_and_previous_run_are_isolated() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let mut video = hub.subscribe();
        let first = rx.try_recv()?;
        hub.command(Command::Pause)?;
        hub.command(start_as(desktop, 2, "alice"))?;
        assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
        assert_eq!(rx.try_recv()?.kind(), Kind::Start);
        let event = InputEvent {
            desktop_epoch: 1,
            ..Default::default()
        };
        hub.command(Command::Input(event))?;
        assert!(rx.try_recv().is_err());
        let mut frame = Packet {
            session: first.session,
            epoch: 1,
            video: vec![3],
            ..Packet::new(Kind::Frame)
        };
        hub.receive(frame.clone())?;
        assert!(video.try_recv().is_err());
        frame.epoch = 2;
        hub.receive(frame.clone())?;
        assert_eq!(video.try_recv()?.1.data, vec![3]);
        hub.command(Command::Stop)?;
        hub.command(start_as(desktop, 1, "alice"))?;
        let mut video = hub.subscribe();
        frame.epoch = 1;
        hub.receive(frame)?;
        assert!(video.try_recv().is_err());
        hub.detach();
        let mut next = hub.attach(7)?;
        hub.receive(ready())?;
        assert!(hub.command(start_as(desktop, 1, "alice")).is_err());
        assert!(next.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn unsupported_keys_do_not_reach_the_worker_or_interrupt_later_input() -> Result<()> {
        use desk_proto::v1::{KeyEvent, input_event::Event};
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        hub.command(start_as(hub.desktop().unwrap(), 1, "alice"))?;
        assert_eq!(rx.try_recv()?.kind(), Kind::Start);
        let key = |usb_hid_usage, down| InputEvent {
            desktop_epoch: 1,
            event: Some(Event::Key(KeyEvent {
                usb_hid_usage,
                down,
            })),
        };
        for down in [true, false] {
            hub.command(Command::Input(key(0x48, down)))?;
            hub.command(Command::Input(key(0x04, down)))?;
            assert_eq!(rx.try_recv()?.input, Some(key(0x04, down)));
            assert!(rx.try_recv().is_err());
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn full_video_queue_coalesces_recovery_across_pause_and_resume() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(start_as(desktop, 1, "alice"))?;
        let session = rx.try_recv()?.session;
        let mut video = hub.subscribe();
        for keyframe in [true, false, false] {
            hub.receive(Packet {
                session,
                epoch: 1,
                keyframe,
                video: vec![1],
                ..Packet::new(Kind::Frame)
            })?;
        }
        let capture = |epoch, force| Command::Capture {
            epoch,
            force,
            bitrate: 2_000_000,
            fps: 30,
        };
        hub.command(capture(1, false))?;
        assert!(rx.try_recv().is_err());
        assert!(video.try_recv()?.1.keyframe);
        hub.command(capture(1, true))?;
        assert!(rx.try_recv().is_err());
        hub.command(Command::Pause)?;
        hub.command(start_as(desktop, 2, "alice"))?;
        assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
        assert_eq!(rx.try_recv()?.kind(), Kind::Start);
        tokio::time::advance(Duration::from_millis(999)).await;
        hub.command(capture(2, true))?;
        assert!(rx.try_recv().is_err());
        tokio::time::advance(Duration::from_millis(1)).await;
        hub.command(capture(2, false))?;
        let retry = rx.try_recv()?;
        assert!(retry.keyframe);
        assert_eq!((retry.session, retry.epoch), (session, 2));
        Ok(())
    }

    #[test]
    fn lost_local_frames_force_reference_recovery() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        hub.command(start_as(hub.desktop().unwrap(), 1, "alice"))?;
        let mut video = hub.subscribe();
        let session = rx.try_recv()?.session;
        for data in [1, 2, 3] {
            hub.receive(Packet {
                session,
                epoch: 1,
                video: vec![data],
                ..Packet::new(Kind::Frame)
            })?;
        }
        assert_eq!(video.try_recv()?.1.data, vec![1]);
        hub.command(Command::Capture {
            force: false,
            bitrate: 1_000_000,
            fps: 30,
            epoch: 1,
        })?;
        assert!(rx.try_recv()?.keyframe);
        Ok(())
    }

    #[tokio::test]
    async fn saturated_ipc_discards_pending_input_before_pause() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let (io, mut peer) = tokio::io::duplex(4096);
        let bridge = hub.bridge(io, || Some(9));
        let test = async {
            assert_eq!(Packet::read(&mut peer, 4096).await?.kind(), Kind::Activate);
            ready().send(&mut peer).await?;
            while hub.desktop().is_err() {
                tokio::task::yield_now().await;
            }
            hub.command(start_as(hub.desktop().unwrap(), 1, "alice"))?;
            assert_eq!(Packet::read(&mut peer, 4096).await?.kind(), Kind::Start);
            for _ in 0..32 {
                hub.command(Command::Input(InputEvent {
                    desktop_epoch: 1,
                    ..Default::default()
                }))?;
            }
            assert_eq!(Packet::read(&mut peer, 4096).await?.kind(), Kind::Input);
            hub.command(Command::Pause)?;
            Packet::new(Kind::Ack).send(&mut peer).await?;
            assert_eq!(Packet::read(&mut peer, 4096).await?.kind(), Kind::Pause);
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(2), async {
            tokio::select! {result=bridge=>result,result=test=>result}
        })
        .await?
    }

    #[test]
    fn capture_backlog_never_starves_pause() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut rx = hub.attach(7)?;
        hub.receive(ready())?;
        hub.command(start_as(hub.desktop().unwrap(), 1, "alice"))?;
        for _ in 0..200 {
            hub.command(Command::Capture {
                force: false,
                bitrate: 1_000_000,
                fps: 30,
                epoch: 1,
            })?;
        }
        hub.command(Command::Pause)?;
        assert_eq!(rx.try_recv()?.kind(), Kind::Start);
        assert_eq!(rx.try_recv()?.kind(), Kind::Capture);
        assert_eq!(rx.try_recv()?.kind(), Kind::Pause);
        Ok(())
    }
}
