use crate::ipc::{Kind, Packet};
use anyhow::{Context, Result, ensure};
use desk_codec::Encoded;
use desk_net::Desktop;
use desk_proto::v1::{AgentStatus, DeviceState, MacosPermissionStatus, Reason, VideoCodec};
use desk_session::{Backend, Command};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, mpsc, watch};

#[cfg(any(test, windows))]
pub(crate) mod windows_targets;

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
    // 独立服务的本机管理员开关，由服务每 0.5 秒重读后写入。
    secure_switch: bool,
    state: Option<&'static str>,
    worker: Option<Worker>,
    #[cfg(any(windows, test))]
    directory: windows_targets::Directory,
}

impl State {
    fn can_activate(&self) -> bool {
        self.enabled && self.online && self.allowed != Some(false)
    }

    /// The local key for the macOS lock screen: the administrator's switch for
    /// the system service, unattended mode for the desktop client. The server
    /// holds the other key and signs it into the ticket.
    fn lock_screen_key(&self) -> bool {
        cfg!(any(target_os = "macos", test))
            && match self.allowed {
                None => self.secure_switch,
                Some(allowed) => allowed && self.unattended,
            }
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
    secure: bool,
    // The current or last epoch serves the macOS lock screen.
    lock_epoch: bool,
    approved_frame: bool,
    #[cfg(any(windows, test))]
    last_sas: Option<Instant>,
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
        if self.lock_epoch && self.epoch.active().is_some() {
            // An unlock ends a lock screen epoch. The desktop waits for Pause.
            return Err(Reason::DesktopUnavailable);
        }
        self.status
            .desktop_available
            .then_some(self.desktop)
            .ok_or(self.status.unavailable_reason())
    }

    fn lock_screen(&self, key: bool) -> Result<Desktop, Reason> {
        let desktop_epoch = !self.lock_epoch && self.epoch.active().is_some();
        (key && self.status.macos_lock_screen_ready
            && !self.status.desktop_available
            && !desktop_epoch)
            .then_some(self.desktop)
            .ok_or(Reason::DesktopUnavailable)
    }

    /// Whether the active epoch may still capture and inject.
    fn usable(&self, key: bool) -> bool {
        if self.lock_epoch {
            self.lock_screen(key).is_ok()
        } else {
            self.status.desktop_available
        }
    }
}

fn absent() -> AgentStatus {
    AgentStatus {
        unavailable_reason: Reason::NoActiveSession as _,
        ..Default::default()
    }
}

impl Hub {
    async fn wait_for_probe(&self) -> Result<Desktop, Reason> {
        let (original, mut pending) = {
            let s = self.0.lock().unwrap();
            let w = s.worker.as_ref().ok_or(Reason::NoActiveSession)?;
            let Some(report) = &w.first_probe else {
                return w.available();
            };
            (w.desktop, report.subscribe())
        };
        let _ = timeout(Duration::from_secs(1), pending.changed()).await;
        let s = self.0.lock().unwrap();
        let w = s.worker.as_ref().ok_or(Reason::LocalSessionChanged)?;
        if w.desktop.session != original.session || w.desktop.worker != original.worker {
            return Err(Reason::LocalSessionChanged);
        }
        w.available()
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
    /// The system service's local administrator switch, reread by the caller.
    #[cfg(any(unix, test))]
    pub fn set_secure_switch(&self, on: bool) {
        self.0.lock().unwrap().secure_switch = on;
    }
    pub fn deleted_by_server(&self) -> bool {
        self.0.lock().unwrap().deleted
    }
    pub fn snapshot<'a>(&self, initial: &'a str) -> Snapshot<'a> {
        let s = self.0.lock().unwrap();
        let status = s.worker.as_ref().map_or_else(absent, |w| w.status.clone());
        Snapshot {
            state: s.state.unwrap_or(initial),
            online: s.online,
            allowed: s.allowed.unwrap_or(false),
            unattended: s.unattended,
            connected_username: s.worker.as_ref().and_then(|w| w.connected_username.clone()),
            request_id: s.request_id,
            macos_screen_recording: permission(status.macos_screen_recording()),
            macos_accessibility: permission(status.macos_accessibility()),
            #[cfg(windows)]
            windows_session: (s.allowed == Some(true) && s.can_activate())
                .then(desk_capture::session_state),
            #[cfg(windows)]
            dxgi_result: s.worker.as_ref().and_then(|w| w.dxgi_result),
            worker: match &s.worker {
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
    fn attach(&self, session: u64) -> Result<mpsc::Receiver<Packet>> {
        let mut s = self.0.lock().unwrap();
        ensure!(s.can_activate() && s.worker.is_none());
        let (commands, rx) = mpsc::channel(128);
        s.worker = Some(Worker {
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
            secure: false,
            lock_epoch: false,
            approved_frame: false,
            #[cfg(any(windows, test))]
            last_sas: None,
            capturing: false,
            force: false,
            last_keyframe: None,
            frames: None,
        });
        Ok(rx)
    }
    fn receive(&self, msg: Packet) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        let key = s.lock_screen_key();
        let w = s.worker.as_mut().context("worker disconnected")?;
        match msg.kind() {
            Kind::Ready => {
                let status = msg.status.context("missing status")?;
                ensure!(
                    status.windows_desktops.is_empty(),
                    "worker cannot advertise sessions"
                );
                ensure!(
                    !status.supports_secure_desktop,
                    "user worker cannot advertise secure desktop support"
                );
                ensure!(
                    !status.macos_lock_screen_ready
                        || (!status.desktop_available
                            && status.unavailable_reason() == Reason::DesktopUnavailable),
                    "inconsistent lock screen report"
                );
                ensure!(
                    !status.windows_session_locked
                        || (!status.desktop_available
                            && status.unavailable_reason() == Reason::DesktopUnavailable),
                    "inconsistent lock report"
                );
                if status.desktop_available || status.macos_lock_screen_ready {
                    // Keep the interruption visible until the session loop sends Pause.
                    // A subsequent heartbeat can then announce readiness for a new epoch.
                    if w.epoch.active().is_some() && !w.usable(key) {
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
                if w.epoch == Epoch::Active(msg.epoch)
                    && w.run == Some(msg.session)
                    && w.usable(key)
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
                }
            }
            _ => anyhow::bail!("invalid worker message"),
        }
        Ok(())
    }
    pub fn detach(&self) {
        self.0.lock().unwrap().worker = None;
    }

    /// 每次只服务一个经 OS 认证的 worker。监视和读写分开，避免定时器取消半包读取。
    pub async fn bridge(
        &self,
        io: impl AsyncRead + AsyncWrite + Unpin,
        mut session: impl FnMut() -> Option<u64>,
    ) -> Result<()> {
        let sid = session().context("no local session")?;
        let mut commands = self.attach(sid)?;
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
                    self.receive(pkt)?;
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
                            let live = {
                                let s = self.0.lock().unwrap();
                                let key = s.lock_screen_key();
                                s.worker.as_ref().is_some_and(|w| {
                                    w.epoch == Epoch::Active(cmd.epoch)
                                        && w.run == Some(cmd.session)
                                        && w.usable(key)
                                })
                            };
                            if !live {
                                continue;
                            }
                            // 至多一条已发出但尚未执行的命令。暂停或撤销时，剩下的本地队列
                            // 仍在服务里，依据 run/epoch 直接丢弃，不会积压在 OS 管道里。
                            cmd.send(&mut w).await?;
                            timeout(Duration::from_secs(2), ack.notified()).await?;
                            if cmd.kind() == Kind::Capture {
                                if let Some(worker) = self.0.lock().unwrap().worker.as_mut() {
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
        self.detach();
        result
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
        if !s.enabled || (s.allowed.is_some() && !s.online) {
            s.worker = None;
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
        s.worker = None;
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
        let mut status = s.worker.as_ref().map_or_else(absent, |w| w.status.clone());
        status.remote_control_allowed = s.allowed;
        status.supports_secure_desktop = s.lock_screen_key();
        status.windows_desktops.clear();
        #[cfg(any(windows, test))]
        {
            status.windows_desktops = s.directory.advertised();
        }
        status
    }
    fn instance(&self) -> Option<(u64, u64)> {
        self.0
            .lock()
            .unwrap()
            .worker
            .as_ref()
            .map(|w| (w.desktop.session, w.desktop.worker))
    }
    fn desktop(&self) -> Result<Desktop, Reason> {
        let s = self.0.lock().unwrap();
        s.worker
            .as_ref()
            .ok_or(Reason::NoActiveSession)?
            .available()
    }
    fn lock_screen(&self) -> Result<Desktop, Reason> {
        let s = self.0.lock().unwrap();
        let key = s.can_activate() && s.lock_screen_key();
        s.worker
            .as_ref()
            .ok_or(Reason::NoActiveSession)?
            .lock_screen(key)
    }
    async fn initial_desktop(&self, target: &str) -> Result<Desktop, Reason> {
        #[cfg(any(windows, test))]
        {
            self.for_target(target).await
        }
        #[cfg(not(any(windows, test)))]
        {
            if !target.is_empty() {
                return Err(Reason::LocalSessionChanged);
            }
            self.wait_for_probe().await
        }
    }
    fn command(&self, cmd: Command) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        #[cfg(windows)]
        let console = if s.allowed.is_none() && s.can_activate() {
            s.directory.current()
        } else {
            None
        };
        let key = s.can_activate() && s.lock_screen_key();
        let w = s.worker.as_mut().context("worker disconnected")?;
        let mut pkt = match cmd {
            Command::Start {
                desktop,
                epoch,
                username,
                control,
                secure,
            } => {
                // Only a CONTROL ticket with the server's grant reaches the lock screen.
                let lock = !w.status.desktop_available;
                ensure!(
                    desktop.session == w.desktop.session
                        && desktop.worker == w.desktop.worker
                        && (!lock || (secure && control && w.lock_screen(key).is_ok())),
                    "desktop changed"
                );
                ensure!(w.epoch.next_start() == Some(epoch), "invalid desktop epoch");
                if w.run.is_some() {
                    ensure!(
                        w.connected_username.as_ref() == Some(&username)
                            && w.control == control
                            && w.secure == secure,
                        "session authorization changed"
                    );
                } else {
                    w.control = control;
                    w.secure = secure;
                    w.connected_username = Some(username);
                    w.run = Some(rand::random());
                }
                w.lock_epoch = lock;
                w.approved_frame = false;
                w.epoch = Epoch::Active(epoch);
                w.capturing = false;
                w.force = w.last_keyframe.is_some();
                Packet {
                    control,
                    lock_screen: lock,
                    width: desktop.width,
                    height: desktop.height,
                    ..Packet::new(Kind::Start)
                }
            }
            Command::Capture {
                epoch,
                force,
                bitrate,
                fps,
            } => {
                if w.epoch != Epoch::Active(epoch) || !w.usable(key) {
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
                if !w.control || w.epoch != Epoch::Active(event.desktop_epoch) || !w.usable(key) {
                    return Ok(());
                }
                if let Some(desk_proto::v1::input_event::Event::RequestSas(request)) = event.event {
                    #[cfg(windows)]
                    if let Some(target) =
                        console.filter(|t| request && w.allow_sas(*t, event.desktop_epoch))
                    {
                        crate::windows::request_security_screen(target);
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
            Command::Stop => {
                w.run = None;
                w.secure = false;
                w.lock_epoch = false;
                w.connected_username = None;
                w.last_keyframe = None;
                w.epoch = Epoch::Idle;
                w.frames = None;
                Packet::new(Kind::Stop)
            }
        };
        #[cfg(windows)]
        if matches!(pkt.kind(), Kind::Start | Kind::Pause | Kind::Stop) {
            w.dxgi_result = None;
        }
        pkt.session = w.run.unwrap_or_default();
        pkt.epoch = w.epoch.active().unwrap_or_default();
        // 始终保留 Pause/Stop 的位置。拥塞时让会话结束并清理原生资源。
        if matches!(pkt.kind(), Kind::Input | Kind::Capture) && w.commands.capacity() <= 2 {
            anyhow::bail!("worker queue saturated")
        }
        if w.commands.try_send(pkt).is_err() {
            s.worker = None;
            anyhow::bail!("worker blocked")
        }
        Ok(())
    }
    fn subscribe(&self) -> mpsc::Receiver<(u32, Encoded)> {
        let (tx, rx) = mpsc::channel(2);
        if let Some(w) = &mut self.0.lock().unwrap().worker {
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
            secure: false,
        }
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

    fn locked() -> Packet {
        Packet {
            width: 800,
            height: 600,
            status: Some(AgentStatus {
                macos_lock_screen_ready: true,
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        }
    }

    fn secure_start(desktop: Desktop, epoch: u32, control: bool) -> Command {
        Command::Start {
            desktop,
            epoch,
            username: "alice".into(),
            control,
            secure: true,
        }
    }

    #[test]
    fn lock_screen_needs_the_local_key_and_a_secure_control_start() -> Result<()> {
        // System service: the administrator's switch is the local key.
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let mut commands = hub.attach(7)?;
        let mut contradictory = locked();
        contradictory.status.as_mut().unwrap().desktop_available = true;
        assert!(hub.receive(contradictory).is_err());
        hub.receive(locked())?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert_eq!(hub.lock_screen().unwrap_err(), Reason::DesktopUnavailable);
        assert!(!hub.status().supports_secure_desktop);
        hub.set_secure_switch(true);
        assert!(hub.status().supports_secure_desktop);
        let desktop = hub.lock_screen().unwrap();
        assert_eq!((desktop.session, desktop.width), (7, 800));
        // Neither an ordinary ticket nor a view-only one may start on the lock screen.
        assert!(hub.command(start_as(desktop, 1, "alice")).is_err());
        assert!(hub.command(secure_start(desktop, 1, false)).is_err());
        hub.command(secure_start(desktop, 1, true))?;
        let start = commands.try_recv()?;
        assert!(start.lock_screen && start.control);
        // Turning the switch off ends the lock screen epoch's access at once.
        hub.set_secure_switch(false);
        assert_eq!(hub.lock_screen().unwrap_err(), Reason::DesktopUnavailable);
        hub.command(Command::Input(InputEvent {
            desktop_epoch: 1,
            event: Some(desk_proto::v1::input_event::Event::Key(
                desk_proto::v1::KeyEvent {
                    usb_hid_usage: 4,
                    down: true,
                },
            )),
        }))?;
        assert!(commands.try_recv().is_err());

        // Desktop client: unattended mode is the local key.
        for unattended in [false, true] {
            let hub = Hub::companion();
            hub.signal(Some(DeviceState::Active));
            hub.configure(true, unattended, Some(1));
            let _rx = hub.attach(7)?;
            hub.receive(locked())?;
            assert_eq!(hub.lock_screen().is_ok(), unattended);
            assert_eq!(hub.status().supports_secure_desktop, unattended);
        }
        Ok(())
    }

    #[test]
    fn unlock_ends_a_lock_screen_epoch_only_through_pause() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.set_secure_switch(true);
        let mut commands = hub.attach(7)?;
        hub.receive(locked())?;
        hub.command(secure_start(hub.lock_screen().unwrap(), 1, true))?;
        let session = commands.try_recv()?.session;
        let mut frames = hub.subscribe();
        let frame = |epoch| Packet {
            session,
            epoch,
            keyframe: true,
            video: vec![1],
            ..Packet::new(Kind::Frame)
        };
        hub.receive(frame(1))?;
        assert_eq!(frames.try_recv()?.0, 1);
        // The worker reports the unlock as an interruption first.
        hub.receive(Packet {
            status: Some(AgentStatus {
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        })?;
        // An early ready report cannot turn the lock screen epoch into a desktop one.
        hub.receive(ready())?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert_eq!(hub.lock_screen().unwrap_err(), Reason::DesktopUnavailable);
        hub.receive(frame(1))?;
        assert!(frames.try_recv().is_err());
        hub.command(Command::Pause)?;
        assert_eq!(commands.try_recv()?.kind(), Kind::Pause);
        hub.receive(ready())?;
        let desktop = hub.desktop().unwrap();
        hub.command(secure_start(desktop, 2, true))?;
        let resumed = commands.try_recv()?;
        assert_eq!((resumed.session, resumed.epoch), (session, 2));
        assert!(!resumed.lock_screen);
        hub.receive(frame(2))?;
        assert_eq!(frames.try_recv()?.0, 2);
        // A desktop epoch never reaches the lock screen without a new epoch either.
        hub.receive(locked())?;
        assert_eq!(hub.lock_screen().unwrap_err(), Reason::DesktopUnavailable);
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
            secure: false,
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
