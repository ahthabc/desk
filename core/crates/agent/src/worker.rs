//! worker 始终在用户主线程上操作原生桌面。只有服务激活后才检查系统权限，
//! 本机未预先授权时向用户申请同意。在用户作出选择前继续处理撤销和暂停。
use crate::{
    gate::Gate,
    ipc::{Kind, Packet, VideoSample, VideoStage},
    platform,
};
use anyhow::{Context, Result, ensure};
use desk_capture::{Capture, Scope};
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

/// After sign-in Windows can report a usable desktop before the display
/// driver is ready. Wait between requests, never inside the IPC loop.
#[cfg(any(windows, test))]
#[derive(Default)]
struct CaptureStartup {
    next: Option<tokio::time::Instant>,
    failures: u32,
    previous: Option<u32>,
    consecutive: u32,
}

#[cfg(any(windows, test))]
impl CaptureStartup {
    const MAX_ATTEMPTS: u32 = 9;

    fn open<T>(
        &mut self,
        sample: &mut VideoSample,
        init: impl FnOnce(Option<u32>) -> Result<T>,
        code: impl FnOnce(&anyhow::Error) -> Option<u32>,
    ) -> Result<Option<T>> {
        if self.next.is_some_and(|t| tokio::time::Instant::now() < t) {
            sample.set_stage(VideoStage::Off);
            return Ok(None);
        }
        sample.init_attempt = self.failures + 1;
        let repeated = self.previous.filter(|_| self.consecutive >= 3);
        match init(repeated) {
            Ok(capture) => {
                if self.failures > 0 {
                    sample.set_stage(VideoStage::CaptureInitRecovered);
                }
                *self = Self::default();
                Ok(Some(capture))
            }
            Err(error) => {
                sample.init_hresult = code(&error);
                self.failures += 1;
                if self.failures >= Self::MAX_ATTEMPTS {
                    sample.set_stage(VideoStage::CaptureInitError);
                    return Err(error);
                }
                self.consecutive = if sample.init_hresult == self.previous {
                    self.consecutive + 1
                } else {
                    1
                };
                self.previous = sample.init_hresult;
                let delay = Duration::from_millis(100 << (self.failures - 1).min(3));
                self.next = Some(tokio::time::Instant::now() + delay);
                sample.set_stage(VideoStage::CaptureInitRetry);
                Ok(None)
            }
        }
    }
}

// After the first encoded frame only a transition out of capture is interesting.
#[derive(Default)]
struct VideoProbe {
    enabled: bool,
    seen: u32,
}

impl VideoProbe {
    fn observe(&mut self, sample: VideoSample, session: u64, epoch: u32) -> Option<Packet> {
        let stage = sample.stage();
        let bit = 1 << (stage as u32);
        let after_frame = self.seen & (1 << VideoStage::Encoded as u32) != 0;
        if self.seen & bit != 0
            || (!self.enabled && !(after_frame && stage == VideoStage::CaptureDenied))
        {
            return None;
        }
        self.seen |= bit;
        if stage == VideoStage::Encoded {
            self.enabled = false;
        }
        Some(Packet {
            session,
            epoch,
            sample: Some(sample),
            ..Packet::new(Kind::VideoNote)
        })
    }
}

// Owned by the interactive worker. Dropping the task on a broken pipe or
// a local revocation must have the same effect as a clean Stop.
#[cfg(any(windows, test))]
struct LockOnEnd(u64);
#[cfg(any(windows, test))]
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

#[derive(Default)]
struct Worker {
    scope: Scope,
    gate: Gate,
    size: (u32, u32),
    video: Option<Video>,
    #[cfg(any(windows, test))]
    startup: CaptureStartup,
    probe: VideoProbe,
    input: Option<Input>,
    waiting_for_pause: bool,
    started: bool,
    control: bool,
    #[cfg(any(windows, test))]
    console_gap: Option<tokio::time::Instant>,
    #[cfg(any(windows, test))]
    denied_since: Option<tokio::time::Instant>,
    #[cfg(any(windows, test))]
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
    #[cfg(any(windows, test))]
    fn arm_lock(&mut self, sid: u64, run: u64, epoch: u32, control: bool) {
        // A secure desktop is a lock, a logon screen or a consent prompt already.
        if control && self.scope == Scope::Login && self.gate.allows(run, epoch) {
            // An eagerly constructed spare guard would lock the active desktop on drop.
            self.lock_on_end.get_or_insert_with(|| LockOnEnd(sid));
        }
    }

    /// The desktop this worker serves is still the one the service activated. The secure
    /// worker must be attached to a secure desktop of the console that was named for it.
    fn live(&self, sid: u64) -> bool {
        if self.scope == Scope::Secure {
            console_is(sid) && desk_capture::active_session(Scope::Secure).is_ok()
        } else {
            desk_capture::active_session(Scope::Login).ok() == Some(sid)
        }
    }

    /// Check the desktop underneath before reporting on it, capturing it or typing into
    /// it. The login worker cannot move. The secure worker follows the console's input
    /// desktop: it releases everything on the desktop it leaves, attaches to the next
    /// secure one, and never touches `Default` (design 3.4).
    #[cfg(windows)]
    fn follow(&mut self) -> bool {
        if self.scope == Scope::Login {
            return false;
        }
        let next = desk_capture::follow_secure();
        if next == desk_capture::Follow::Stay {
            return false;
        }
        // Hold the report until the service's Pause has closed the old epoch, even when
        // the next desktop is ready at once. Attach last: a failed attach leaves the
        // worker unavailable on purpose, it never falls back to another desktop.
        self.interrupt();
        match next {
            desk_capture::Follow::Leave => true,
            desk_capture::Follow::Switch(name) => desk_capture::attach_secure(&name).is_ok(),
            _ => false,
        }
    }
    #[cfg(not(windows))]
    fn follow(&mut self) {}

    #[cfg(windows)]
    fn interrupt(&mut self) {
        if self.started {
            self.pause();
            self.waiting_for_pause = true;
        }
    }

    // Windows can withdraw read access before the input desktop changes. Retire
    // this epoch immediately. Do not retry the denied desktop or change backends.
    #[cfg(any(windows, test))]
    fn deny_read(&mut self) -> Packet {
        self.denied_since
            .get_or_insert_with(tokio::time::Instant::now);
        self.unavailable()
    }

    #[cfg(any(windows, test))]
    fn waiting_for_change(&mut self, changed: bool) -> Result<bool> {
        let Some(start) = self.denied_since else {
            return Ok(false);
        };
        ensure!(
            start.elapsed() < crate::bridge::CONSOLE_RECHECK,
            "capture denied without a desktop transition (0x80070005)"
        );
        if changed {
            self.denied_since = None;
        }
        Ok(!changed)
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
        #[cfg(any(windows, test))]
        {
            self.startup = CaptureStartup::default();
        }
        self.input = None; // Input::drop 释放该会话持有的按键。
        self.video = None;
        self.started = false;
    }

    #[cfg(any(windows, test))]
    fn check_attachment(&mut self, sid: u64, current: Option<u64>) -> Result<bool> {
        use crate::bridge::CONSOLE_RECHECK;
        if self
            .console_gap
            .is_some_and(|start| start.elapsed() >= CONSOLE_RECHECK)
        {
            anyhow::bail!("console unavailable during desktop transition");
        }
        if let Some(stamp) = current {
            ensure!(stamp == sid && sid != 0, "console attachment changed");
            self.console_gap = None;
            return Ok(true);
        }
        self.console_gap
            .get_or_insert_with(tokio::time::Instant::now);
        Ok(false)
    }

    fn unavailable(&mut self) -> Packet {
        self.report_with(
            desk_proto::v1::AgentStatus {
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            },
            desk_capture::dimensions,
        )
    }

    fn interrupted_report(&mut self, sid: u64) -> Result<Packet> {
        if self.scope == Scope::Secure {
            // The failed live check must latch a pause even if a second probe
            // would already see the same console again.
            Ok(self.unavailable())
        } else {
            self.report(false, sid)
        }
    }

    fn report(&mut self, prompt: bool, sid: u64) -> Result<Packet> {
        #[cfg(windows)]
        if self.scope == Scope::Secure
            && !self.check_attachment(sid, desk_capture::console_session().map(|c| c.stamp()))?
        {
            // A missing WTS record must never leave an old desktop usable.
            return Ok(self.unavailable());
        }
        #[cfg(not(windows))]
        let _ = sid;
        #[cfg(windows)]
        {
            let changed = self.follow();
            if self.waiting_for_change(changed)? {
                return Ok(self.unavailable());
            }
        }
        #[allow(unused_mut)]
        let mut status = desk_capture::status(self.scope, prompt);
        #[cfg(target_os = "macos")]
        if status.macos_accessibility() == desk_proto::v1::MacosPermissionStatus::Denied
            && self
                .recheck
                .poll(std::time::Instant::now(), fresh_permissions)
        {
            desk_capture::accessibility_granted_late();
            status = desk_capture::status(self.scope, false);
        }
        Ok(self.report_with(status, desk_capture::dimensions))
    }

    fn report_with(
        &mut self,
        mut status: desk_proto::v1::AgentStatus,
        dimensions: impl FnOnce() -> Result<(u32, u32)>,
    ) -> Packet {
        // 显示器重配期间可能暂时没有有效尺寸。保留当前 worker 和会话身份，
        // 由下一次心跳重新探测，已开始的会话仍须经过正常的暂停握手。
        let mut display_pending = false;
        let (width, height) = if status.desktop_available && !self.waiting_for_pause {
            match dimensions() {
                Ok((w, h)) if w > 0 && h > 0 => desk_codec::dimensions(w, h),
                _ => {
                    display_pending = true;
                    status.desktop_available = false;
                    status.unavailable_reason = Reason::DesktopUnavailable as _;
                    (0, 0)
                }
            }
        } else {
            (0, 0)
        };
        if !status.desktop_available && self.started {
            self.pause();
            // 防止瞬间锁屏又解锁，服务尚未收到锁屏消息就恢复旧代次。
            self.waiting_for_pause = true;
        }
        if self.waiting_for_pause && status.desktop_available {
            status.desktop_available = false;
            status.unavailable_reason = Reason::DesktopUnavailable as _;
        }
        Packet {
            status: Some(status),
            display_pending,
            width,
            height,
            // The secure worker names the desktop it serves, for the service's audit
            // (secure desktop design 7). Nothing to name for a login worker.
            #[cfg(windows)]
            desktop: if self.scope == Scope::Secure {
                desk_capture::attached_secure().unwrap_or_default()
            } else {
                String::new()
            },
            #[cfg(windows)]
            probe: Some(desktop_probe()),
            ..Packet::new(Kind::Ready)
        }
    }

    async fn process(
        &mut self,
        msg: Packet,
        sid: u64,
        sample: &mut VideoSample,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<Option<Packet>> {
        sample.set_stage(VideoStage::Deferred);
        if !self.gate.allows(msg.session, msg.epoch) {
            return Ok(None);
        }
        if msg.kind() == Kind::Capture && self.probe.enabled {
            sample.set_stage(VideoStage::Capturing);
            if let Some(note) = self.probe.observe(*sample, msg.session, msg.epoch) {
                note.send(writer).await?;
            }
        }
        self.follow();
        if !self.gate.allows(msg.session, msg.epoch) || !self.live(sid) {
            sample.set_stage(VideoStage::Unavailable);
            return Ok(Some(self.interrupted_report(sid)?));
        }
        #[cfg(any(windows, test))]
        self.arm_lock(sid, msg.session, msg.epoch, self.control);
        if msg.kind() == Kind::Input {
            if !self.control {
                return Ok(None);
            }
            let event = msg.input.context("missing input")?;
            if event.desktop_epoch == msg.epoch {
                if self.input.is_none() {
                    self.input = Some(Input::new(self.scope)?);
                }
                self.input.as_mut().unwrap().apply(&event)?;
            }
            return Ok(None);
        }
        if self.video.is_none() {
            sample.set_stage(VideoStage::CaptureInitError);
            #[cfg(windows)]
            let capture = if self.scope == Scope::Login {
                let Some(capture) = self.startup.open(
                    sample,
                    |previous| Capture::retry_init(Scope::Login, previous),
                    desk_capture::capture_hresult,
                )?
                else {
                    return Ok(None);
                };
                if sample.stage() == VideoStage::CaptureInitRecovered {
                    sample.init_hresult = Some(capture.dxgi_result());
                    if let Some(note) = self.probe.observe(*sample, msg.session, msg.epoch) {
                        note.send(writer).await?;
                    }
                }
                sample.init_attempt = 0;
                sample.init_hresult = None;
                capture
            } else {
                Capture::new(self.scope).inspect_err(|e| {
                    sample.init_attempt = 1;
                    sample.init_hresult = desk_capture::capture_hresult(e);
                })?
            };
            #[cfg(not(windows))]
            let capture = Capture::new(self.scope)?;
            sample.set_stage(VideoStage::EncoderInitError);
            self.video = Some(Video {
                capture,
                encoder: Vp9Encoder::new(self.size.0, self.size.1)?,
                first: true,
            });
        }
        let video = self.video.as_mut().unwrap();
        let force = video.first || msg.keyframe;
        let start = video.first.then(std::time::Instant::now);
        let pixels = video.capture.capture(force);
        sample.capture_us = start.map_or(0, |s| s.elapsed().as_micros() as u64);
        sample.set_stage(VideoStage::CaptureError);
        #[cfg(windows)]
        if self.scope == Scope::Secure
            && !video.first
            && pixels.as_ref().is_err_and(desk_capture::capture_denied)
        {
            sample.set_stage(VideoStage::CaptureDenied);
            return Ok(Some(self.deny_read()));
        }
        let Some(pixels) = pixels? else {
            sample.set_stage(VideoStage::NoFrame);
            return Ok(None);
        };
        sample.set_stage(VideoStage::Captured);
        if let Some(note) = self.probe.observe(*sample, msg.session, msg.epoch) {
            note.send(writer).await?;
        }
        let start = video.first.then(std::time::Instant::now);
        let frame = video.encoder.encode(&pixels, force, msg.bitrate, msg.fps);
        sample.encode_us = start.map_or(0, |s| s.elapsed().as_micros() as u64);
        sample.set_stage(VideoStage::EncodeError);
        let frame = frame?;
        video.first = false;
        #[cfg(windows)]
        let dxgi_result = Some(video.capture.dxgi_result());
        #[cfg(any(windows, test))]
        {
            self.output_reset = false;
        }
        if !self.live(sid) {
            sample.set_stage(VideoStage::FrameDiscarded);
            return Ok(Some(self.interrupted_report(sid)?));
        }
        sample.set_stage(VideoStage::Encoded);
        Ok(Some(Packet {
            session: msg.session,
            epoch: msg.epoch,
            keyframe: frame.keyframe,
            video: frame.data,
            #[cfg(windows)]
            dxgi_result,
            ..Packet::new(Kind::Frame)
        }))
    }
}

/// How this worker sees the lock state and the input desktop right now, for the service's
/// note on a pause that does not end. It decides nothing.
#[cfg(windows)]
fn desktop_probe() -> crate::ipc::DesktopProbe {
    let seen = desk_capture::desktop_probe();
    crate::ipc::DesktopProbe {
        lock: seen.lock,
        thread_default: seen.thread_default,
        input_default: seen.input_default,
        receiving: seen.receiving,
    }
}

/// The console attachment the service named. Only Windows has a secure desktop; the
/// attachment changes on fast user switching and when RDP takes the console.
#[cfg(windows)]
fn console_is(sid: u64) -> bool {
    sid != 0 && desk_capture::console_session().is_some_and(|c| c.stamp() == sid)
}
#[cfg(not(windows))]
fn console_is(_sid: u64) -> bool {
    false
}

pub async fn run(io: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
    run_scoped(io, Scope::Login, None).await
}

/// The secure worker: LocalSystem on the console's secure desktops, started and
/// identified by the service. It never asks anyone for consent (design 4.4).
pub async fn run_secure(io: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
    run_scoped(io, Scope::Secure, None).await
}

pub async fn run_with_policy(
    io: impl AsyncRead + AsyncWrite + Unpin,
    local: Option<&crate::bridge::Hub>,
) -> Result<()> {
    run_scoped(io, Scope::Login, local).await
}

async fn run_scoped(
    mut io: impl AsyncRead + AsyncWrite + Unpin,
    scope: Scope,
    local: Option<&crate::bridge::Hub>,
) -> Result<()> {
    let activation = Packet::read(&mut io, 4096).await?;
    ensure!(activation.kind() == Kind::Activate);
    let sid = activation.session;
    if scope == Scope::Secure {
        ensure!(console_is(sid), "wrong console attachment");
    } else {
        ensure!(
            desk_capture::session_id() == Some(sid),
            "wrong desktop session"
        );
    }
    let (mut reader, mut writer) = tokio::io::split(io);
    let mut worker = Worker {
        scope,
        ..Default::default()
    };
    worker.report(true, sid)?.send(&mut writer).await?;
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
                    if scope == Scope::Login {
                        ensure!(desk_capture::session_id()==Some(sid),"desktop session changed");
                    }
                    worker.report(false, sid)?.send(&mut writer).await?;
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
                worker.probe = VideoProbe {
                    enabled: msg
                        .sample
                        .is_some_and(|s| s.stage() == VideoStage::Requested),
                    seen: 0,
                };
                worker.pause();
                worker.size = (msg.width, msg.height);
                worker.started = true;
                worker.control = msg.control;
                if worker.gate.start(msg.session, msg.epoch) {
                    // A login worker skips the question only when the service that
                    // started it vouches for the session over the verified pipe, or
                    // when the in-process client already approved it.
                    let consented = worker.scope == Scope::Secure
                        || (local.is_none() && msg.consented)
                        || local.is_some_and(|hub| hub.preapproved(msg.session));
                    if consented {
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
                worker.probe = VideoProbe::default();
                worker.pause();
                worker.waiting_for_pause = false;
                if msg.kind() == Kind::Stop {
                    approval = None;
                    worker.gate.stop();
                    worker.control = false;
                    #[cfg(any(windows, test))]
                    {
                        worker.output_reset = false;
                        worker.lock_on_end = None;
                    }
                }
            }
            Kind::Capture | Kind::Input => {
                let capture = msg.kind() == Kind::Capture;
                let (run, epoch) = (msg.session, msg.epoch);
                let mut sample = VideoSample::default();
                let result = worker.process(msg, sid, &mut sample, &mut writer).await;
                if capture {
                    if let Some(note) = worker.probe.observe(sample, run, epoch) {
                        note.send(&mut writer).await?;
                    }
                }
                match result {
                    Ok(Some(pkt)) => pkt.send(&mut writer).await?,
                    Ok(None) => {}
                    Err(err) => {
                        #[cfg(windows)]
                        if capture && desk_capture::output_changed(&err) {
                            // Never try an alternate API after access loss.
                            // The report below forces the existing pause handshake.
                            let _ = worker.reset_output();
                        }
                        let state = worker.report(false, sid)?;
                        if state.status.as_ref().unwrap().desktop_available {
                            return Err(err.context(if capture {
                                "capture request failed"
                            } else {
                                "input request failed"
                            }));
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

    #[tokio::test(start_paused = true)]
    async fn startup_retries_on_later_requests_only_within_the_same_epoch() -> Result<()> {
        let mut worker = Worker::default();
        let code = 0x887a0022;
        for attempt in 1..=3 {
            let mut sample = VideoSample::default();
            let value = worker.startup.open::<()>(
                &mut sample,
                |previous| {
                    assert_eq!(previous, None);
                    anyhow::bail!("display not ready")
                },
                |_| Some(code),
            )?;
            assert!(value.is_none());
            assert_eq!(sample.stage(), VideoStage::CaptureInitRetry);
            assert_eq!(sample.init_hresult, Some(code));
            assert_eq!(sample.init_attempt, attempt);
            assert!(
                worker
                    .startup
                    .open::<()>(&mut sample, |_| panic!("too soon"), |_| None)?
                    .is_none()
            );
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        let mut sample = VideoSample::default();
        assert_eq!(
            worker.startup.open(
                &mut sample,
                |previous| {
                    assert_eq!(previous, Some(code));
                    Ok(42)
                },
                |_| None
            )?,
            Some(42)
        );
        assert_eq!(sample.stage(), VideoStage::CaptureInitRecovered);
        assert_eq!(sample.init_attempt, 4);
        assert_eq!(worker.startup.failures, 0);
        worker
            .startup
            .open::<()>(&mut sample, |_| anyhow::bail!("reset"), |_| Some(code))?;
        worker.pause();
        assert!(worker.startup.next.is_none());
        assert_eq!(worker.startup.previous, None);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn startup_has_a_limit_and_does_not_combine_different_failures() {
        let mut startup = CaptureStartup::default();
        for attempt in 1..=CaptureStartup::MAX_ATTEMPTS {
            let mut sample = VideoSample::default();
            let result = startup.open::<()>(
                &mut sample,
                |previous| {
                    assert_eq!(previous, None);
                    anyhow::bail!("no capture")
                },
                |_| Some(attempt),
            );
            assert_eq!(sample.init_attempt, attempt);
            if attempt == CaptureStartup::MAX_ATTEMPTS {
                assert!(result.is_err());
                assert_eq!(sample.stage(), VideoStage::CaptureInitError);
            } else {
                assert!(result.unwrap().is_none());
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
    }

    #[test]
    fn video_probe_is_opt_in_and_stops_after_first_frame() {
        let mut probe = VideoProbe::default();
        let mut sample = VideoSample::default();
        sample.set_stage(VideoStage::NoFrame);
        assert!(probe.observe(sample, 7, 1).is_none());
        probe.enabled = true;
        let packet = probe.observe(sample, 7, 1).unwrap();
        assert_eq!(
            (packet.kind(), packet.session, packet.epoch),
            (Kind::VideoNote, 7, 1)
        );
        assert!(packet.video.is_empty() && packet.input.is_none());
        assert!(probe.observe(sample, 7, 1).is_none());
        sample.set_stage(VideoStage::Encoded);
        assert!(probe.observe(sample, 7, 1).is_some());
        assert!(probe.observe(sample, 7, 1).is_none());
        sample.set_stage(VideoStage::CaptureDenied);
        assert!(VideoProbe::default().observe(sample, 7, 1).is_none());
        assert!(probe.observe(sample, 7, 1).is_some());
        assert!(probe.observe(sample, 7, 1).is_none());
    }

    // Stand in for LockWorkStation without affecting the developer's desktop.
    thread_local! {
        static LOCK_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    impl Drop for LockOnEnd {
        fn drop(&mut self) {
            LOCK_REQUESTS.set(LOCK_REQUESTS.get() + 1);
        }
    }

    #[test]
    fn repeated_capture_and_resume_only_lock_at_session_end() {
        for stop in [true, false] {
            LOCK_REQUESTS.set(0);
            let mut worker = Worker::default();
            worker.gate.start(11, 1);
            worker.gate.consent(11);
            for _ in 0..3 {
                worker.arm_lock(6, 11, 1, true);
                assert_eq!(LOCK_REQUESTS.get(), 0);
            }
            worker.pause();
            worker.gate.start(11, 2);
            assert!(worker.gate.allows(11, 2));
            worker.arm_lock(6, 11, 2, true);
            assert_eq!(LOCK_REQUESTS.get(), 0);
            if stop {
                worker.lock_on_end = None;
                assert_eq!(LOCK_REQUESTS.get(), 1);
            }
            drop(worker);
            assert_eq!(LOCK_REQUESTS.get(), 1);
        }
    }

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
    fn lost_live_check_discards_the_old_epoch_before_reporting() -> Result<()> {
        let mut worker = Worker {
            started: true,
            scope: Scope::Secure,
            ..Default::default()
        };
        worker.gate.start(11, 1);
        worker.gate.consent(11);
        let report = worker.interrupted_report(42)?;
        assert!(!report.status.unwrap().desktop_available);
        assert!(!worker.started && worker.waiting_for_pause);
        assert!(!worker.gate.allows(11, 1));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn denied_read_stops_the_epoch_until_a_real_desktop_change() -> Result<()> {
        let mut worker = Worker {
            started: true,
            scope: Scope::Secure,
            ..Default::default()
        };
        worker.gate.start(11, 1);
        worker.gate.consent(11);
        let ready = worker.deny_read();
        assert!(!ready.status.unwrap().desktop_available);
        assert!(worker.waiting_for_pause && !worker.started);
        assert!(!worker.gate.allows(11, 1));
        // A Pause ack and a heartbeat still seeing Winlogon do not grant access.
        worker.waiting_for_pause = false;
        assert!(worker.waiting_for_change(false)?);
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(!worker.waiting_for_change(true)?);
        assert!(!worker.gate.allows(11, 1));
        assert!(!worker.waiting_for_change(false)?);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_read_denial_is_bounded() {
        let mut worker = Worker {
            started: true,
            scope: Scope::Secure,
            ..Default::default()
        };
        worker.deny_read();
        tokio::time::advance(crate::bridge::CONSOLE_RECHECK).await;
        assert!(worker.waiting_for_change(false).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn missing_console_sample_is_bounded_and_requires_an_exact_match() -> Result<()> {
        let mut worker = Worker::default();
        assert!(!worker.check_attachment(42, None)?);
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(worker.check_attachment(42, Some(42))?);
        assert!(worker.check_attachment(42, Some(43)).is_err());
        assert!(!worker.check_attachment(42, None)?);
        tokio::time::advance(crate::bridge::CONSOLE_RECHECK).await;
        assert!(worker.check_attachment(42, None).is_err());
        assert!(worker.check_attachment(42, Some(42)).is_err());
        Ok(())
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

    #[tokio::test]
    async fn no_consent_never_creates_native_handles() -> Result<()> {
        let mut worker = Worker::default();
        worker.gate.start(7, 1);
        for kind in [Kind::Capture, Kind::Input] {
            let msg = Packet {
                session: 7,
                epoch: 1,
                ..Packet::new(kind)
            };
            let mut sample = VideoSample::default();
            assert!(
                worker
                    .process(msg, 5, &mut sample, &mut tokio::io::sink())
                    .await?
                    .is_none()
            );
            assert_eq!(sample.stage(), VideoStage::Deferred);
            assert!(worker.input.is_none() && worker.video.is_none());
        }
        Ok(())
    }
}
