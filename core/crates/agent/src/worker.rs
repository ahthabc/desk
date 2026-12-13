//! worker 始终在用户主线程上操作原生桌面。只有服务激活后才检查系统权限，
//! 本机未预先授权时向用户申请同意。在用户作出选择前继续处理撤销和暂停。
use crate::{
    gate::Gate,
    ipc::{Kind, Packet},
    platform,
};
use anyhow::{Context, Result, ensure};
use desk_capture::Capture;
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

#[derive(Default)]
struct Worker {
    gate: Gate,
    size: (u32, u32),
    video: Option<Video>,
    input: Option<Input>,
    waiting_for_pause: bool,
    started: bool,
}

impl Worker {
    fn pause(&mut self) {
        self.gate.pause();
        self.input = None; // Input::drop 释放该会话持有的按键。
        self.video = None;
        self.started = false;
    }

    fn report(&mut self, prompt: bool) -> Packet {
        self.report_with(desk_capture::status(prompt), desk_capture::dimensions)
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
            ..Packet::new(Kind::Ready)
        }
    }

    fn process(&mut self, msg: Packet, sid: u64) -> Result<Option<Packet>> {
        if !self.gate.allows(msg.session, msg.epoch) {
            return Ok(None);
        }
        if desk_capture::active_session().ok() != Some(sid) {
            return Ok(Some(self.report(false)));
        }
        if msg.kind() == Kind::Input {
            let event = msg.input.context("missing input")?;
            if event.desktop_epoch == msg.epoch {
                if self.input.is_none() {
                    self.input = Some(Input::new()?);
                }
                self.input.as_mut().unwrap().apply(&event)?;
            }
            return Ok(None);
        }
        if self.video.is_none() {
            self.video = Some(Video {
                capture: Capture::new()?,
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
        if desk_capture::active_session().ok() != Some(sid) {
            return Ok(Some(self.report(false)));
        }
        Ok(Some(Packet {
            session: msg.session,
            epoch: msg.epoch,
            keyframe: frame.keyframe,
            video: frame.data,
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
                if worker.gate.start(msg.session, msg.epoch) {
                    if local.is_some_and(|hub| hub.preapproved(msg.session)) {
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
                }
            }
            Kind::Capture | Kind::Input => {
                match worker.process(msg, sid) {
                    Ok(Some(pkt)) => pkt.send(&mut writer).await?,
                    Ok(None) => {}
                    Err(err) => {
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
