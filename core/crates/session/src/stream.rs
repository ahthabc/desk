//! 被控端。媒体循环独立于信令重试，所有退出路径都通知本地后端停止。
use crate::{
    Backend, Command,
    state::{Change, Gate},
    wire,
};
use anyhow::{Context, Result};
use desk_codec::{Keyframes, RateControl};
use desk_net::Link;
use desk_proto::v1::{control_message::Body, input_event::Event, *};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};

struct Stop<B: Backend>(Arc<B>);
impl<B: Backend> Drop for Stop<B> {
    fn drop(&mut self) {
        let _ = self.0.command(Command::Stop);
    }
}

pub(crate) fn valid(input: &InputEvent) -> bool {
    match input.event {
        Some(Event::MouseMove(p)) => (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y),
        Some(Event::MouseWheel(w)) => {
            w.dx.is_finite() && w.dy.is_finite() && w.dx.abs() <= 100. && w.dy.abs() <= 100.
        }
        Some(Event::MouseButton(b)) => b.button() != MouseButtonKind::Unspecified,
        Some(Event::RequestSas(request)) => request,
        Some(Event::Key(k)) => (4..=231).contains(&k.usb_hid_usage),
        None => false,
    }
}

async fn inputs(conn: quinn::Connection, tx: mpsc::Sender<InputEvent>) -> Result<()> {
    loop {
        let mut rx = conn.accept_uni().await?;
        if wire::read::<StreamHeader>(&mut rx).await?.service() != Service::Input {
            let _ = rx.stop(1u32.into());
            continue;
        }
        loop {
            let input = wire::read(&mut rx).await?;
            if valid(&input) {
                tx.send(input).await?;
            }
        }
    }
}
async fn controls(mut rx: quinn::RecvStream, tx: mpsc::Sender<Body>) -> Result<()> {
    loop {
        let msg = wire::read::<ControlMessage>(&mut rx).await?;
        tx.send(msg.body.context("empty control")?).await?;
    }
}

pub(crate) async fn serve<B: Backend>(
    link: Link,
    username: String,
    backend: Arc<B>,
    mut gate: Gate,
    mut lease: watch::Receiver<Result<Instant, Reason>>,
) -> (Reason, Instant) {
    let stop = Stop(backend.clone());
    let mut send = link.channel.send;
    let conn = link.channel.connection;
    let (itx, mut input) = mpsc::channel(32);
    let (ctx, mut control) = mpsc::channel(8);
    let mut readers = JoinSet::new();
    readers.spawn(inputs(conn.clone(), itx));
    readers.spawn(controls(link.channel.recv, ctx));
    let start = Instant::now();
    let mut clock = interval(Duration::from_millis(20));
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut rate = RateControl::default();
    let mut keys = Keyframes::default();
    let mut writes = JoinSet::new();
    let mut bytes = 0usize;
    let mut sent = conn.stats().udp_tx.bytes;
    let mut sample = start;
    let (mut dropped, mut expected) = (0, 0);
    let mut next = start;
    let mut seq = 0;
    let result = async {
        let local = |cmd| {
            backend
                .command(cmd)
                .map_err(|_| Reason::LocalSessionChanged)
        };
        gate.check(Instant::now())?;
        let begin = |gate: &Gate| {
            local(Command::Start {
                epoch: gate.epoch,
                desktop: gate.desktop,
                username: username.clone(),
                control: gate.input(gate.epoch),
                secure: gate.secure,
            })
        };
        begin(&gate)?;
        let mut frames = backend.subscribe();
        loop {
            tokio::select! {
                biased;
                _ = sleep_until(gate.deadline()) => gate.check(Instant::now())?,
                changed = lease.changed() => {
                    changed.map_err(|_| Reason::AuthConfirmTimeout)?;
                    gate.confirm((*lease.borrow_and_update())?)?;
                }
                _ = clock.tick() => {
                    let reached = crate::current(&*backend, gate.secure);
                    let lock_screen = matches!(reached, Ok((_, true)));
                    let desktop = reached.map(|(d, _)| d);
                    let now = Instant::now();
                    if matches!(desktop, Err(Reason::DesktopUnavailable))
                        && backend.instance()
                            != Some((gate.desktop.session, gate.desktop.worker))
                    {
                        return Err(Reason::LocalSessionChanged);
                    }
                    let change = gate.observe(desktop, now)?;
                    if change != Change::None {
                        match change {
                            Change::Pause => {
                                local(Command::Pause)?;
                                writes.abort_all();
                                bytes = 0;
                            }
                            Change::Resume => {
                                keys.request();
                                next = now;
                                begin(&gate)?;
                            }
                            Change::None => unreachable!(),
                        }
                        let available = gate.running();
                        let msg = DesktopState {
                            available,
                            desktop_epoch: gate.epoch,
                            // Windows 的第 5 步由安全 worker 的状态填写。
                            secure: available && lock_screen,
                            reason: if available {
                                0
                            } else {
                                Reason::DesktopUnavailable as i32
                            },
                        };
                        // A blocked control write must not postpone local Stop.
                        let sent = tokio::time::timeout_at(
                            gate.deadline(), wire::control(&mut send, Body::DesktopState(msg))
                        ).await;
                        if !matches!(sent, Ok(Ok(()))) {
                            gate.check(Instant::now())?;
                            return Err(Reason::ChannelLost);
                        }
                    }
                    if now.duration_since(sample) >= Duration::from_secs(1) {
                        if expected > 0 {
                            rate.update(dropped, expected);
                        }
                        sample = now;
                        (dropped, expected) = (0, 0);
                    }
                }
                msg = control.recv() => match msg {
                    Some(Body::RequestKeyframe(_)) => keys.request(),
                    Some(Body::Bye(_)) => return Ok(()),
                    _ => return Err(Reason::ChannelLost),
                },
                _ = conn.closed() => return Err(Reason::ChannelLost),
                item = writes.join_next(), if !writes.is_empty() => {
                    if !matches!(item, Some(Ok(true))) {
                        keys.request();
                    }
                    if writes.is_empty() {
                        bytes = 0;
                    }
                }
                _ = sleep_until(next), if gate.running() => {
                    let now = Instant::now();
                    gate.check(now)?;
                    next = now + Duration::from_secs_f64(1. / rate.fps() as f64);
                    expected += 1;
                    // 用实际出站字节估算尚未发送的积压，不能把等待 ACK 的全部内容计为积压。
                    let current = conn.stats().udp_tx.bytes;
                    bytes = bytes.saturating_sub(current.saturating_sub(sent) as usize);
                    sent = current;
                    if rate.backlogged(bytes) || writes.len() >= 32 {
                        dropped += 1;
                        continue;
                    }
                    let force = keys.take(now.into_std());
                    if keys.pending() {
                        continue;
                    }
                    local(Command::Capture {
                        force,
                        bitrate: rate.bitrate(),
                        fps: rate.fps(),
                        epoch: gate.epoch,
                    })?;
                }
                frame = frames.recv() => {
                    let (epoch, frame) = frame.ok_or(Reason::LocalSessionChanged)?;
                    if !gate.running() || epoch != gate.epoch {
                        continue;
                    }
                    if frame.data.is_empty() || frame.data.len() > wire::MAX_VIDEO {
                        return Err(Reason::DesktopUnavailable);
                    }
                    if keys.pending() && !frame.keyframe {
                        continue;
                    }
                    let size = frame.data.len();
                    let deadline = rate.deadline(size, frame.keyframe);
                    bytes += size;
                    seq += 1;
                    let head = FrameHeader {
                        seq,
                        timestamp_us: start.elapsed().as_micros() as u64,
                        keyframe: frame.keyframe,
                        codec: gate.desktop.codec as i32,
                        width: gate.desktop.width,
                        height: gate.desktop.height,
                        desktop_epoch: epoch,
                        payload_len: size as u32,
                    };
                    writes.spawn(wire::send_frame(conn.clone(), head, frame, deadline));
                }
                event = input.recv() => {
                    let event = event.ok_or(Reason::ChannelLost)?;
                    if gate.input(event.desktop_epoch) {
                        local(Command::Input(event))?;
                    }
                }
            }
        }
    }
    .await;
    let reason = result.err().unwrap_or(Reason::Bye);
    drop(stop);
    // 审计记录停止桌面操作的时刻，不包含随后等待对端确认结束消息的时间。
    let stopped = Instant::now();
    drop(writes);
    drop(readers);
    let _ = timeout(Duration::from_millis(400), async {
        wire::control(
            &mut send,
            Body::SessionEnd(SessionEnd {
                reason: reason as i32,
            }),
        )
        .await?;
        send.finish()?;
        let _ = send.stopped().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    conn.close(0u32.into(), b"session end");
    (reason, stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_input_is_not_forwarded() {
        for x in [f32::NAN, f32::INFINITY, -1., 1.001] {
            assert!(!valid(&InputEvent {
                desktop_epoch: 1,
                event: Some(Event::MouseMove(MouseMove { x, y: 0.5 }))
            }));
        }
        assert!(!valid(&InputEvent::default()));
    }
}
