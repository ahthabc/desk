//! worker 始终在用户主线程上操作原生桌面。只有服务激活后才检查系统权限，
//! 本机未预先授权时向用户申请同意。在用户作出选择前继续处理撤销和暂停。
use crate::{
    gate::Gate,
    ipc::{Kind, Packet},
    platform,
};
use anyhow::{Context, Result, ensure};
use desk_capture::{Access, Capture};
use desk_codec::Vp9Encoder;
use desk_input::Input;
use desk_proto::v1::Reason;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Duration, interval, timeout},
};

struct Video {
    capture: Capture,
    encoder: Vp9Encoder,
    first: bool,
}

// Owned by the interactive worker. Dropping the task on a broken pipe or
// a local revocation must have the same effect as a clean Stop.
#[cfg(any(windows, target_os = "macos", test))]
struct LockOnEnd(u64);
#[cfg(any(windows, target_os = "macos", test))]
impl LockOnEnd {
    fn matches(&self, current: Option<u64>) -> bool {
        current == Some(self.0)
    }
}
#[cfg(all(windows, not(test)))]
impl Drop for LockOnEnd {
    fn drop(&mut self) {
        if self.matches(desk_capture::session_id()) {
            // Asynchronous OS request. An already locked desktop needs no action.
            if unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() } == 0 {
                eprintln!("Desk: Windows could not initiate session lock");
            }
        }
    }
}
// Armed only after a lock screen epoch: a remote unlock must not leave the
// desktop open once the session ends.
#[cfg(all(target_os = "macos", not(test)))]
impl Drop for LockOnEnd {
    fn drop(&mut self) {
        if self.matches(desk_capture::session_id()) && !desk_capture::lock_screen_now() {
            eprintln!("Desk: macOS could not lock the screen");
        }
    }
}

#[derive(Default)]
struct Worker {
    gate: Gate,
    size: (u32, u32),
    video: Option<Video>,
    input: Option<Input>,
    waiting_for_pause: bool,
    started: bool,
    control: bool,
    // What the current epoch may operate, from the service's Start.
    access: Access,
    // This run has served the lock screen at least once.
    #[cfg(any(windows, target_os = "macos", test))]
    lock_used: bool,
    #[cfg(any(windows, target_os = "macos", test))]
    lock_on_end: Option<LockOnEnd>,
    #[cfg(any(windows, test))]
    output_reset: bool,
    #[cfg(target_os = "macos")]
    recheck: crate::recheck::Recheck,
}

#[cfg(target_os = "macos")]
fn fresh_permissions() -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    // Standard output carries the desktop helper's protocol. Keep it out.
    Command::new(std::env::current_exe()?)
        .arg("permissions")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

impl Worker {
    /// Windows locks after every CONTROL session, macOS only after one that
    /// unlocked the screen.
    #[cfg(any(windows, target_os = "macos", test))]
    fn locks_on_end(&self) -> bool {
        self.control && (cfg!(windows) || self.lock_used)
    }

    #[cfg(any(windows, target_os = "macos", test))]
    fn arm_lock(&mut self, sid: u64, run: u64, epoch: u32, lock: bool) {
        if lock && self.gate.allows(run, epoch) {
            self.lock_on_end.get_or_insert(LockOnEnd(sid));
        }
    }

    #[cfg(any(windows, test))]
    fn reset_output(&mut self) -> bool {
        if self.output_reset || !self.started {
            return false;
        }
        self.output_reset = true;
        self.pause();
        self.waiting_for_pause = true;
        true
    }

    fn pause(&mut self) {
        self.gate.pause();
        self.input = None; // Input::drop 释放该会话持有的按键。
        self.video = None;
        self.started = false;
    }

    fn report(&mut self, prompt: bool) -> Packet {
        #[allow(unused_mut)]
        let mut status = desk_capture::status(prompt);
        #[cfg(target_os = "macos")]
        if status.macos_accessibility() == desk_proto::v1::MacosPermissionStatus::Denied
            && self
                .recheck
                .poll(std::time::Instant::now(), fresh_permissions)
        {
            desk_capture::accessibility_granted_late();
            status = desk_capture::status(false);
        }
        self.report_with(status, desk_capture::dimensions)
    }

    fn report_with(
        &mut self,
        mut status: desk_proto::v1::AgentStatus,
        dimensions: impl FnOnce() -> Result<(u32, u32)>,
    ) -> Packet {
        // 显示器重配期间可能暂时没有有效尺寸。保留当前 worker 和会话身份，
        // 由下一次心跳重新探测，已开始的会话仍须经过正常的暂停握手。
        let mut display_pending = false;
        let ready = status.desktop_available || status.macos_lock_screen_ready;
        let (width, height) = if ready && !self.waiting_for_pause {
            match dimensions() {
                Ok((w, h)) if w > 0 && h > 0 => desk_codec::dimensions(w, h),
                _ => {
                    display_pending = true;
                    status.desktop_available = false;
                    status.macos_lock_screen_ready = false;
                    status.unavailable_reason = Reason::DesktopUnavailable as _;
                    (0, 0)
                }
            }
        } else {
            (0, 0)
        };
        // 锁屏代次只在锁屏时有效，普通代次只在解锁时有效。
        if !self.access.allowed(&status) && self.started {
            self.pause();
            // 防止瞬间锁屏又解锁，服务尚未收到锁屏消息就恢复旧代次。
            self.waiting_for_pause = true;
        }
        if self.waiting_for_pause {
            status.desktop_available = false;
            status.macos_lock_screen_ready = false;
            status.unavailable_reason = Reason::DesktopUnavailable as _;
        }
        Packet {
            status: Some(status),
            display_pending,
            width,
            height,
            ..Packet::new(Kind::Ready)
        }
    }

    fn process(&mut self, msg: Packet, sid: u64) -> Result<Option<Packet>> {
        if !self.gate.allows(msg.session, msg.epoch) {
            return Ok(None);
        }
        if desk_capture::session_for(self.access).ok() != Some(sid) {
            return Ok(Some(self.report(false)));
        }
        #[cfg(any(windows, target_os = "macos", test))]
        self.arm_lock(sid, msg.session, msg.epoch, self.locks_on_end());
        if msg.kind() == Kind::Input {
            if !self.control {
                return Ok(None);
            }
            let event = msg.input.context("missing input")?;
            if event.desktop_epoch == msg.epoch {
                if self.input.is_none() {
                    self.input = Some(Input::new(self.access)?);
                }
                self.input.as_mut().unwrap().apply(&event)?;
            }
            return Ok(None);
        }
        if self.video.is_none() {
            self.video = Some(Video {
                capture: Capture::new(self.access)?,
                encoder: Vp9Encoder::new(self.size.0, self.size.1)?,
                first: true,
            });
        }
        let video = self.video.as_mut().unwrap();
        let force = video.first || msg.keyframe;
        let Some(pixels) = video.capture.capture(force)? else {
            return Ok(None);
        };
        let frame = video.encoder.encode(&pixels, force, msg.bitrate, msg.fps)?;
        video.first = false;
        #[cfg(any(windows, test))]
        {
            self.output_reset = false;
        }
        if desk_capture::session_for(self.access).ok() != Some(sid) {
            return Ok(Some(self.report(false)));
        }
        Ok(Some(Packet {
            session: msg.session,
            epoch: msg.epoch,
            keyframe: frame.keyframe,
            video: frame.data,
            #[cfg(windows)]
            dxgi_result: Some(video.capture.dxgi_result()),
            ..Packet::new(Kind::Frame)
        }))
    }
}

pub async fn run(io: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
    run_with_policy(io, None).await
}

pub async fn run_with_policy(
    mut io: impl AsyncRead + AsyncWrite + Unpin,
    local: Option<&crate::bridge::Hub>,
) -> Result<()> {
    let activation = Packet::read(&mut io, 4096).await?;
    ensure!(activation.kind() == Kind::Activate);
    let sid = activation.session;
    ensure!(
        desk_capture::session_id() == Some(sid),
        "wrong desktop session"
    );
    let (mut reader, mut writer) = tokio::io::split(io);
    let mut worker = Worker::default();
    worker.report(true).send(&mut writer).await?;
    let mut heartbeat = interval(Duration::from_millis(250));
    let mut approval = None;
    loop {
        // 读消息跨过任意多个心跳周期，避免取消 read_exact 丢字节。
        let reading = Packet::read(&mut reader, 4096);
        tokio::pin!(reading);
        let msg = loop {
            tokio::select! {
                msg=&mut reading=>break msg?,
                _=heartbeat.tick()=>{
                    ensure!(desk_capture::session_id()==Some(sid),"desktop session changed");
                    worker.report(false).send(&mut writer).await?;
                }
                result=async {
                    let (session,query):&mut (u64,std::pin::Pin<Box<_>>)=approval.as_mut().unwrap();
                    (*session,query.await)
                },if approval.is_some()=>{
                    approval=None;
                    ensure!(matches!(result.1,Ok(Ok(true))),"local consent denied");
                    worker.gate.consent(result.0);
                }
            }
        };
        match msg.kind() {
            Kind::Start => {
                ensure!(msg.epoch > 0 && msg.width > 0 && msg.height > 0);
                worker.pause();
                worker.size = (msg.width, msg.height);
                worker.started = true;
                worker.control = msg.control;
                worker.access = if msg.lock_screen {
                    Access::LockScreen
                } else {
                    Access::Desktop
                };
                #[cfg(any(windows, target_os = "macos", test))]
                {
                    worker.lock_used |= msg.lock_screen;
                }
                if worker.gate.start(msg.session, msg.epoch) {
                    // Nobody at a locked Mac can answer a dialog. The service grants
                    // a lock screen epoch only under a secure ticket and the local key;
                    // check here that the screen really is locked before skipping it.
                    let locked = msg.lock_screen
                        && desk_capture::session_for(Access::LockScreen).ok() == Some(sid);
                    if locked || local.is_some_and(|hub| hub.preapproved(msg.session)) {
                        approval = None;
                        worker.gate.consent(msg.session);
                    } else {
                        approval = Some((
                            msg.session,
                            Box::pin(timeout(Duration::from_secs(30), platform::confirm())),
                        ));
                    }
                }
            }
            Kind::Pause | Kind::Stop => {
                worker.pause();
                worker.waiting_for_pause = false;
                if msg.kind() == Kind::Stop {
                    approval = None;
                    worker.gate.stop();
                    worker.control = false;
                    worker.access = Access::Desktop;
                    #[cfg(any(windows, target_os = "macos", test))]
                    {
                        worker.lock_on_end = None;
                        worker.lock_used = false;
                    }
                    #[cfg(any(windows, test))]
                    {
                        worker.output_reset = false;
                    }
                }
            }
            Kind::Capture | Kind::Input => {
                #[cfg(windows)]
                let capture = msg.kind() == Kind::Capture;
                match worker.process(msg, sid) {
                    Ok(Some(pkt)) => pkt.send(&mut writer).await?,
                    Ok(None) => {}
                    Err(err) => {
                        #[cfg(windows)]
                        if capture && desk_capture::output_changed(&err) {
                            // Never try an alternate API after access loss.
                            // The report below forces the existing pause handshake.
                            let _ = worker.reset_output();
                        }
                        let state = worker.report(false);
                        if state.status.as_ref().unwrap().desktop_available {
                            return Err(err);
                        }
                        state.send(&mut writer).await?;
                    }
                }
                Packet::new(Kind::Ack).send(&mut writer).await?;
            }
            _ => anyhow::bail!("invalid service message"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_locks_only_the_approved_control_desktop() {
        let mut worker = Worker::default();
        worker.gate.start(11, 1);
        worker.arm_lock(6, 11, 1, true);
        assert!(worker.lock_on_end.is_none());
        worker.gate.consent(11);
        worker.arm_lock(6, 11, 1, false);
        assert!(worker.lock_on_end.is_none());
        worker.arm_lock(6, 11, 2, true);
        assert!(worker.lock_on_end.is_none());
        worker.arm_lock(6, 11, 1, true);
        worker.pause();
        let guard = worker.lock_on_end.take().unwrap();
        assert!(!guard.matches(None));
        assert!(!guard.matches(Some(7)));
        assert!(guard.matches(Some(6)));
        assert!(worker.lock_on_end.is_none());
    }

    #[test]
    fn an_epoch_pauses_when_the_screen_leaves_its_lock_state() {
        let locked = desk_proto::v1::AgentStatus {
            macos_lock_screen_ready: true,
            unavailable_reason: Reason::DesktopUnavailable as _,
            ..Default::default()
        };
        let unlocked = desk_proto::v1::AgentStatus {
            desktop_available: true,
            ..Default::default()
        };
        for (access, same, other) in [
            (Access::LockScreen, &locked, &unlocked),
            (Access::Desktop, &unlocked, &locked),
        ] {
            let mut worker = Worker {
                started: true,
                access,
                ..Default::default()
            };
            let kept = worker.report_with(same.clone(), || Ok((1280, 800)));
            assert!(worker.started && !worker.waiting_for_pause);
            assert_eq!((kept.width, kept.height), (1280, 800));
            let moved = worker.report_with(other.clone(), || Ok((1280, 800)));
            assert!(!worker.started && worker.waiting_for_pause);
            let status = moved.status.unwrap();
            // Neither state may be offered again until the service pauses this epoch.
            assert!(!status.desktop_available && !status.macos_lock_screen_ready);
            let held = worker
                .report_with(same.clone(), || Ok((1280, 800)))
                .status
                .unwrap();
            assert!(!held.desktop_available && !held.macos_lock_screen_ready);
        }
    }

    #[test]
    fn macos_locks_on_end_only_after_serving_the_lock_screen() {
        let mut worker = Worker {
            control: true,
            ..Default::default()
        };
        assert_eq!(worker.locks_on_end(), cfg!(windows));
        worker.lock_used = true;
        assert!(worker.locks_on_end());
        worker.control = false;
        assert!(!worker.locks_on_end());
    }

    #[test]
    fn display_replacement_invalidates_input_until_pause_and_new_epoch() {
        let mut worker = Worker {
            started: true,
            ..Default::default()
        };
        worker.gate.start(13, 1);
        worker.gate.consent(13);
        assert!(worker.gate.allows(13, 1));
        assert!(worker.reset_output());
        assert!(worker.waiting_for_pause);
        assert!(!worker.gate.allows(13, 1));
        let available = desk_proto::v1::AgentStatus {
            desktop_available: true,
            ..Default::default()
        };
        assert!(
            !worker
                .report_with(available, || panic!())
                .status
                .unwrap()
                .desktop_available
        );
        // Repeat errors before the next good frame cannot cause an infinite loop.
        assert!(!worker.reset_output());
    }

    #[test]
    fn display_probe_failure_keeps_worker_alive_until_recovery() {
        let mut worker = Worker::default();
        let active = desk_proto::v1::AgentStatus {
            desktop_available: true,
            ..Default::default()
        };
        let pending = worker.report_with(active.clone(), || anyhow::bail!("display initializing"));
        assert_eq!(
            pending.status.unwrap().unavailable_reason(),
            Reason::DesktopUnavailable
        );
        assert_eq!(pending.width, 0);
        assert!(pending.display_pending);
        let zero = worker.report_with(active.clone(), || Ok((0, 0)));
        assert!(!zero.status.unwrap().desktop_available);
        let ready = worker.report_with(active.clone(), || Ok((2560, 1440)));
        assert!(ready.status.unwrap().desktop_available);
        assert!(!ready.display_pending);
        assert_eq!((ready.width, ready.height), (1920, 1080));
        worker.started = true;
        let failed = worker.report_with(active.clone(), || anyhow::bail!("display reconfigured"));
        assert!(!failed.status.unwrap().desktop_available);
        assert!(worker.waiting_for_pause && !worker.started);
        let held = worker.report_with(active, || panic!("must wait for pause"));
        assert!(!held.status.unwrap().desktop_available);
    }

    #[tokio::test]
    async fn no_activation_no_desktop_calls() -> Result<()> {
        let (mut a, b) = tokio::io::duplex(1024);
        Packet::new(Kind::Capture).send(&mut a).await?;
        assert!(run(b).await.is_err());
        Ok(())
    }

    #[test]
    fn no_consent_never_creates_native_handles() -> Result<()> {
        let mut worker = Worker::default();
        worker.gate.start(7, 1);
        for kind in [Kind::Capture, Kind::Input] {
            let msg = Packet {
                session: 7,
                epoch: 1,
                ..Packet::new(kind)
            };
            assert!(worker.process(msg, 5)?.is_none());
            assert!(worker.input.is_none() && worker.video.is_none());
        }
        Ok(())
    }
}
