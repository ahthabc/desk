//! 主控端只接收经过重新排序和桌面代次检查的画面。
use crate::wire::{self, Received};
use anyhow::{Context, Result, ensure};
use desk_auth::DeviceKey;
use desk_codec::{Batch, Pixels, Reorder, Vp9Decoder};
use desk_net::{Link, Network, Offer, quic::Rejected, signal::Signal};
use desk_proto::prost::Message;
use desk_proto::v1::{control_message::Body, input_event::Event, *};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};

type Video = (FrameHeader, Vec<u8>);
pub enum Update {
    Frame(FrameHeader, Pixels),
    Desktop(DesktopState),
    End(Reason),
}

struct Order {
    epoch: u32,
    available: bool,
    next: BTreeMap<u64, Video>,
    queue: Reorder<Video>,
}
impl Order {
    fn new() -> Self {
        Self {
            epoch: 1,
            available: true,
            next: BTreeMap::new(),
            queue: Reorder::new(1),
        }
    }
    fn state(&mut self, state: DesktopState) -> Result<Vec<Received>> {
        if !state.available {
            ensure!(
                state.desktop_epoch == self.epoch || state.desktop_epoch == 0,
                "wrong pause epoch"
            );
            self.available = false;
            self.queue = Reorder::new(1);
            return Ok(vec![]);
        }
        ensure!(
            !self.available && self.epoch.checked_add(1) == Some(state.desktop_epoch),
            "wrong resume epoch"
        );
        self.available = true;
        self.epoch = state.desktop_epoch;
        Ok(std::mem::take(&mut self.next)
            .into_values()
            .map(|(h, bytes)| Received::Frame(h, bytes))
            .collect())
    }
    fn accept(&mut self, msg: Received, now: Instant) -> Batch<Video> {
        match msg {
            Received::Frame(h, bytes) if h.desktop_epoch == self.epoch && self.available => {
                return self.queue.push(h.seq, h.keyframe, (h, bytes), now);
            }
            Received::Frame(h, bytes) if Some(h.desktop_epoch) == self.epoch.checked_add(1) => {
                // 独立视频流可能早于恢复通知完成。保留最新关键帧及它之后的差分帧。
                let stale = self
                    .next
                    .values()
                    .any(|(old, _)| old.keyframe && old.seq >= h.seq);
                if !stale {
                    if h.keyframe {
                        self.next.retain(|&seq, _| seq > h.seq);
                    }
                    self.next.entry(h.seq).or_insert((h, bytes));
                    // 溢出时让重排器看到缺口，避免最后一帧丢失后桌面一直静止。
                    if self.next.len() > 4 {
                        let first_delta = self
                            .next
                            .iter()
                            .find(|(_, (head, _))| !head.keyframe)
                            .map(|(&seq, _)| seq);
                        if let Some(seq) = first_delta {
                            self.next.remove(&seq);
                        }
                    }
                }
            }
            Received::Reset(Some(seq)) if self.available => return self.queue.reset(seq, now),
            Received::Reset(None) if self.available => return self.queue.lost(),
            _ => {}
        }
        Batch {
            ready: vec![],
            request_keyframe: false,
        }
    }
}

fn matches_size(head: &FrameHeader, previous: Option<(u32, u32)>) -> bool {
    head.keyframe || previous == Some((head.width, head.height))
}

async fn retry_busy<T, F, Fut>(original: String, mut attempt: F) -> Result<T>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    match attempt(original.clone()).await {
        Err(e)
            if matches!(
                e.downcast_ref::<Rejected>(),
                Some(Rejected(Reason::DeviceBusy))
            ) =>
        {
            tokio::time::sleep(Duration::from_secs(3)).await;
            attempt(original).await
        }
        result => result,
    }
}

// A failed write may race the peer's ordered SessionEnd. Preserve explicit
// revocation or user-switch reasons before declaring a lost channel.
async fn read_end(rx: &mut mpsc::Receiver<Body>) -> Reason {
    timeout(Duration::from_millis(650), async {
        while let Some(msg) = rx.recv().await {
            if let Body::SessionEnd(end) = msg {
                return end.reason();
            }
        }
        Reason::ChannelLost
    })
    .await
    .unwrap_or(Reason::ChannelLost)
}

pub struct Controller {
    connection: quinn::Connection,
    tx: quinn::SendStream,
    input: Option<quinn::SendStream>,
    held: BTreeMap<(u8, u32), Event>,
    ctrl: mpsc::Receiver<Body>,
    reader: JoinSet<Result<()>>,
    streams: JoinSet<Received>,
    order: Order,
    decoder: Vp9Decoder,
    ack: HelloAck,
    path: ConnectionPath,
    ticker: tokio::time::Interval,
    latest: Option<Update>,
    ended: bool,
    previous: Option<String>,
    decoded_size: Option<(u32, u32)>,
}

impl Controller {
    pub fn new(link: Link) -> Result<Self> {
        let ch = link.channel;
        let ack = ch.ack;
        ensure!(
            ack.ok
                && ack.desktop_epoch == 1
                && ack.codec() == VideoCodec::Vp9
                && matches!(ack.permission(), Permission::Control | Permission::View)
                && (1..=1920).contains(&ack.width)
                && (1..=1080).contains(&ack.height),
            "unsupported desktop"
        );
        let mut rx = ch.recv;
        let (tx, ctrl) = mpsc::channel(8);
        let mut reader = JoinSet::new();
        reader.spawn(async move {
            loop {
                let msg = wire::read::<ControlMessage>(&mut rx).await?;
                tx.send(msg.body.context("empty control")?).await?;
            }
        });
        let mut ticker = interval(Duration::from_millis(10));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Ok(Self {
            connection: ch.connection,
            tx: ch.send,
            input: None,
            held: BTreeMap::new(),
            ctrl,
            reader,
            streams: JoinSet::new(),
            order: Order::new(),
            decoder: Vp9Decoder::new()?,
            ack,
            path: link.path,
            ticker,
            latest: None,
            ended: false,
            previous: Some(link.session_id),
            decoded_size: None,
        })
    }
    /// 仅在 next 返回 ChannelLost 后可调用一次。issue 用原会话编号和新公钥
    /// 申请一张重连票据，返回新的 UDP 端口、登录令牌和签票结果。
    pub async fn reconnect<F, Fut>(&mut self, signal: &Signal, mut issue: F) -> Result<Self>
    where
        F: FnMut(String, [u8; 32]) -> Fut,
        Fut: Future<Output = Result<(Network, String, Offer)>>,
    {
        ensure!(self.ended, "session still running");
        let previous = self.previous.take().context("reconnect unavailable")?;
        let link = retry_busy(previous, |original| {
            let key = DeviceKey::generate();
            let pending = issue(original.clone(), key.public_key_bytes());
            async move {
                let (net, token, offer) = pending.await?;
                // 防止调用方把普通签票响应误作重连。设备仍须独立验签并核对本地记录。
                let ticket = SessionTicket::decode(offer.ticket.ticket.as_slice())?;
                ensure!(
                    !original.is_empty()
                        && ticket.reconnect_of == original
                        && ticket.session_id == offer.session_id
                        && ticket.session_id != original
                        && ticket.controller_pubkey == key.public_key_bytes(),
                    "wrong reconnect ticket"
                );
                net.connect(signal, token, &key, offer).await
            }
        })
        .await?;
        Self::new(link)
    }

    pub fn path(&self) -> ConnectionPath {
        self.path
    }

    pub fn channel_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    pub fn permission(&self) -> Permission {
        self.ack.permission()
    }

    pub fn epoch(&self) -> u32 {
        self.order.epoch
    }

    pub async fn input(&mut self, event: Event) -> Result<()> {
        ensure!(
            self.order.available && !self.ended && self.ack.permission() == Permission::Control,
            "input not authorized"
        );
        let msg = InputEvent {
            desktop_epoch: self.epoch(),
            event: Some(event),
        };
        ensure!(crate::stream::valid(&msg), "invalid input");
        if self.input.is_none() {
            let mut stream = self.connection.open_uni().await?;
            stream.write_all(&wire::header(Service::Input)?).await?;
            self.input = Some(stream);
        }
        self.input
            .as_mut()
            .unwrap()
            .write_all(&wire::pack(&msg)?)
            .await?;
        match event {
            Event::Key(mut k) => {
                let id = (0, k.usb_hid_usage);
                if k.down {
                    k.down = false;
                    self.held.insert(id, Event::Key(k));
                } else {
                    self.held.remove(&id);
                }
            }
            Event::MouseButton(mut b) => {
                let id = (1, b.button as u32);
                if b.down {
                    b.down = false;
                    self.held.insert(id, Event::MouseButton(b));
                } else {
                    self.held.remove(&id);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn focus_lost(&mut self) -> Result<()> {
        for e in self.held.clone().into_values() {
            self.input(e).await?;
        }
        Ok(())
    }
    pub async fn bye(&mut self) -> Result<()> {
        self.previous = None;
        self.focus_lost().await?;
        wire::control(
            &mut self.tx,
            Body::Bye(Bye {
                reason: Reason::Bye as i32,
            }),
        )
        .await
    }
    pub async fn keyframe(&mut self) -> Result<()> {
        wire::control(&mut self.tx, Body::RequestKeyframe(RequestKeyframe {})).await
    }

    async fn decode(&mut self, batch: Batch<Video>) -> Result<()> {
        let mut request = batch.request_keyframe;
        for (head, data) in batch.ready {
            if !matches_size(&head, self.decoded_size) {
                self.order.queue.lost();
                self.decoded_size = None;
                request = true;
                break;
            }
            match self.decoder.decode(&data) {
                Ok(image) if image.width == head.width && image.height == head.height => {
                    self.decoded_size = Some((head.width, head.height));
                    self.latest = Some(Update::Frame(head, image));
                }
                _ => {
                    self.order.queue.lost();
                    self.decoded_size = None;
                    request = true;
                    break;
                }
            }
        }
        if request {
            self.keyframe().await?;
        }
        Ok(())
    }

    fn finish(&mut self, reason: Reason) -> Reason {
        self.ended = true;
        self.reader.abort_all();
        self.streams.abort_all();
        self.held.clear();
        self.latest = None;
        if reason != Reason::ChannelLost {
            self.previous = None;
        }
        reason
    }

    /// A failed input write does not establish why the peer ended its session.
    /// Give a concurrent terminal message a bounded chance to arrive.
    pub async fn finish_transport(&mut self) -> Reason {
        let reason = read_end(&mut self.ctrl).await;
        self.connection.close(0u32.into(), b"end");
        self.finish(reason)
    }

    /// 返回下一次状态变化或最新画面。连续调用以驱动接收和关键帧恢复。
    pub async fn next(&mut self) -> Result<Update> {
        ensure!(!self.ended, "session ended");
        loop {
            tokio::select! {
                biased;
                control = self.ctrl.recv() => match control {
                    Some(Body::DesktopState(state)) => {
                        self.latest = None;
                        self.decoded_size = None;
                        self.held.clear();
                        for frame in self.order.state(state)? {
                            let batch = self.order.accept(frame, Instant::now());
                            self.decode(batch).await?;
                        }
                        return Ok(Update::Desktop(state));
                    }
                    other => {
                        let reason = match other {
                            Some(Body::SessionEnd(e)) => e.reason(),
                            _ => Reason::ChannelLost,
                        };
                        return Ok(Update::End(self.finish(reason)));
                    }
                },
                _ = std::future::ready(()), if self.latest.is_some() => return Ok(self.latest.take().unwrap()),
                _ = self.ticker.tick() => {
                    let batch = self.order.queue.poll(Instant::now());
                    self.decode(batch).await?;
                }
                result = self.streams.join_next(), if !self.streams.is_empty() => {
                    let batch = self.order.accept(result.unwrap()?, Instant::now());
                    self.decode(batch).await?;
                }
                Ok(rx) = self.connection.accept_uni(), if self.streams.len() < 8 => {
                    self.streams.spawn(async move {
                        match timeout(Duration::from_secs(60), wire::receive_frame(rx)).await {
                            Ok(Ok(f)) => f,
                            _ => Received::Reset(None),
                        }
                    });
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_busy_retries_once_with_the_same_parent() {
        use desk_net::quic::Rejected;
        for reason in [
            Reason::DeviceBusy,
            Reason::Revoked,
            Reason::LocalSessionChanged,
            Reason::ReconnectRefused,
        ] {
            let start = tokio::time::Instant::now();
            let mut count = 0;
            let result: Result<()> = retry_busy("original".into(), |id| {
                count += 1;
                assert_eq!(id, "original");
                async move { Err(Rejected(reason).into()) }
            })
            .await;
            assert!(result.is_err());
            let busy = reason == Reason::DeviceBusy;
            assert_eq!(count, if busy { 2 } else { 1 });
            assert_eq!(
                start.elapsed(),
                Duration::from_secs(if busy { 3 } else { 0 })
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn write_failure_observes_pending_terminal_reason_before_reconnecting() {
        let (tx, mut rx) = mpsc::channel(4);
        tx.send(Body::DesktopState(DesktopState::default()))
            .await
            .unwrap();
        tx.send(Body::SessionEnd(SessionEnd {
            reason: Reason::Revoked as i32,
        }))
        .await
        .unwrap();
        assert_eq!(read_end(&mut rx).await, Reason::Revoked);
        assert_eq!(read_end(&mut rx).await, Reason::ChannelLost);
        drop(tx);
        assert_eq!(read_end(&mut rx).await, Reason::ChannelLost);
    }

    #[test]
    fn only_keyframes_can_change_size() {
        let mut head = FrameHeader {
            width: 960,
            height: 540,
            ..Default::default()
        };
        assert!(!matches_size(&head, None));
        assert!(matches_size(&head, Some((960, 540))));
        assert!(!matches_size(&head, Some((1280, 720))));
        head.keyframe = true;
        assert!(matches_size(&head, None));
        assert!(matches_size(&head, Some((1280, 720))));
    }

    fn frame(epoch: u32, seq: u64) -> Received {
        Received::Frame(
            FrameHeader {
                desktop_epoch: epoch,
                seq,
                keyframe: true,
                ..Default::default()
            },
            vec![1, 2, 3],
        )
    }

    fn resumed_order(seqs: &[(u64, bool)]) -> Vec<u64> {
        let mut order = Order::new();
        let now = Instant::now();
        order
            .state(DesktopState {
                desktop_epoch: 1,
                ..Default::default()
            })
            .unwrap();
        for &(seq, keyframe) in seqs {
            let Received::Frame(mut h, data) = frame(2, seq) else {
                unreachable!()
            };
            h.keyframe = keyframe;
            assert!(order.accept(Received::Frame(h, data), now).ready.is_empty());
        }
        let pending = order
            .state(DesktopState {
                available: true,
                desktop_epoch: 2,
                secure: false,
                ..Default::default()
            })
            .unwrap();
        pending
            .into_iter()
            .flat_map(|msg| order.accept(msg, now).ready)
            .map(|(h, _)| h.seq)
            .collect()
    }

    #[test]
    fn resume_preserves_the_last_delta_arriving_before_its_keyframe() {
        assert_eq!(resumed_order(&[(13, false), (12, true)]), [12, 13]);
        assert_eq!(
            resumed_order(&[(12, true), (13, false), (9, true)]),
            [12, 13]
        );
        assert_eq!(
            resumed_order(&[(14, false), (13, false), (11, false), (12, true)]),
            [12, 13, 14]
        );
    }

    #[test]
    fn old_frames_discarded_and_future_frames_deferred() {
        let mut order = Order::new();
        let now = std::time::Instant::now();
        assert_eq!(order.accept(frame(1, 1), now).ready.len(), 1);
        order
            .state(DesktopState {
                available: false,
                desktop_epoch: 1,
                secure: false,
                reason: Reason::DesktopUnavailable as i32,
            })
            .unwrap();
        assert!(order.accept(frame(1, 2), now).ready.is_empty());
        assert!(order.accept(frame(2, 3), now).ready.is_empty());
        let pending = order
            .state(DesktopState {
                available: true,
                desktop_epoch: 2,
                secure: false,
                reason: 0,
            })
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            order
                .accept(pending.into_iter().next().unwrap(), now)
                .ready
                .len(),
            1
        );
        assert!(order.accept(frame(1, 4), now).ready.is_empty());
        assert!(
            order
                .state(DesktopState {
                    available: true,
                    desktop_epoch: 1,
                    secure: false,
                    reason: 0
                })
                .is_err()
        );
    }
}
