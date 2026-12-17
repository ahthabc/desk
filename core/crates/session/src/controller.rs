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

// One bounded trace per desktop epoch. Keep only counts and fixed error labels,
// never a packet, decoded pixels, an error string or the complete session ID.
struct FirstFrame {
    log: fn(&str),
    prefix: String,
    start: tokio::time::Instant,
    next_report: tokio::time::Instant,
    streams: u64,
    frames: u64,
    deferred: u64,
    rejected: u64,
    decode_errors: u64,
    requests: u64,
    last: &'static str,
}

impl FirstFrame {
    const INTERVAL: Duration = Duration::from_secs(5);

    fn new(log: fn(&str), sid: &str, epoch: u32) -> Self {
        let start = tokio::time::Instant::now();
        let trace = Self {
            log,
            prefix: format!("video sid={} epoch={epoch}", crate::video_sid(sid)),
            start,
            next_report: start + Self::INTERVAL,
            streams: 0,
            frames: 0,
            deferred: 0,
            rejected: 0,
            decode_errors: 0,
            requests: 0,
            last: "none",
        };
        trace.line("rx_start", format_args!(""));
        trace
    }

    fn line(&self, stage: &str, fields: std::fmt::Arguments<'_>) {
        (self.log)(&format!(
            "{} stage={stage} elapsed_ms={} {fields}",
            self.prefix,
            self.start.elapsed().as_millis()
        ));
    }

    fn report(&self, stage: &str) {
        self.line(
            stage,
            format_args!(
                "streams={} frames={} deferred={} rejected={} decode_errors={} requests={} last={}",
                self.streams,
                self.frames,
                self.deferred,
                self.rejected,
                self.decode_errors,
                self.requests,
                self.last
            ),
        );
    }

    fn tick(&mut self) {
        let now = tokio::time::Instant::now();
        if now >= self.next_report {
            self.report("rx_wait");
            self.next_report = now + Self::INTERVAL;
        }
    }

    fn stream(&mut self) {
        self.streams += 1;
        if self.streams == 1 {
            self.line("rx_stream", format_args!(""));
        }
    }

    fn received(&mut self, frame: &Received, epoch: u32, error: Option<&'static str>) {
        self.last = match frame {
            Received::Frame(h, data) if h.desktop_epoch == epoch => {
                self.frames += 1;
                if self.frames == 1 {
                    self.line(
                        "rx_frame",
                        format_args!(
                            "seq={} key={} bytes={} width={} height={}",
                            h.seq,
                            h.keyframe,
                            data.len(),
                            h.width,
                            h.height
                        ),
                    );
                }
                return;
            }
            Received::Frame(h, _) if epoch.checked_add(1) == Some(h.desktop_epoch) => {
                self.deferred += 1;
                self.last = "future_epoch";
                return;
            }
            Received::Frame(h, _) if h.desktop_epoch > epoch => "invalid_epoch",
            Received::Frame(..) => "old_epoch",
            Received::Reset(_) => error.unwrap_or("incomplete"),
            Received::Ignore => "ignored",
        };
        self.rejected += 1;
        if self.rejected == 1 {
            self.report("rx_error");
        }
    }

    fn decode_error(&mut self, seq: u64, reason: &'static str) {
        self.last = reason;
        self.decode_errors += 1;
        if self.decode_errors == 1 {
            self.line("decode_error", format_args!("seq={seq} reason={reason}"));
        }
    }

    fn request(&mut self) {
        self.requests += 1;
        if self.requests == 1 {
            self.report("request_keyframe");
        }
    }
}

pub struct Controller {
    connection: quinn::Connection,
    tx: quinn::SendStream,
    input: Option<quinn::SendStream>,
    held: BTreeMap<(u8, u32), Event>,
    ctrl: mpsc::Receiver<Body>,
    reader: JoinSet<Result<()>>,
    streams: JoinSet<(Received, Option<&'static str>)>,
    order: Order,
    decoder: Vp9Decoder,
    ack: HelloAck,
    path: ConnectionPath,
    ticker: tokio::time::Interval,
    latest: Option<Update>,
    ended: bool,
    previous: Option<String>,
    decoded_size: Option<(u32, u32)>,
    video_logger: Option<fn(&str)>,
    first_frame: Option<FirstFrame>,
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
            video_logger: None,
            first_frame: None,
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
                // The caller records why a reconnection failed.
                net.connect(signal, token, &key, offer, &|_| {}).await
            }
        })
        .await?;
        let mut next = Self::new(link)?;
        if let Some(log) = self.video_logger {
            next.set_video_logger(log);
        }
        Ok(next)
    }

    /// Install a nonblocking sink for first-frame diagnostics only.
    pub fn set_video_logger(&mut self, logger: fn(&str)) {
        self.video_logger = Some(logger);
        self.reset_trace();
    }

    pub fn video_label(&self) -> &str {
        crate::video_sid(self.previous.as_deref().unwrap_or_default())
    }

    fn reset_trace(&mut self) {
        self.first_frame = self
            .video_logger
            .filter(|_| self.order.available)
            .map(|log| {
                FirstFrame::new(
                    log,
                    self.previous.as_deref().unwrap_or_default(),
                    self.epoch(),
                )
            });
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

    fn receive(&mut self, frame: Received, error: Option<&'static str>) -> Batch<Video> {
        let epoch = self.order.epoch;
        let current = matches!(&frame, Received::Frame(h, _) if h.desktop_epoch == epoch);
        if let Some(trace) = &mut self.first_frame {
            trace.received(&frame, epoch, error);
        }
        let batch = self.order.accept(frame, Instant::now());
        if let Some(trace) = self
            .first_frame
            .as_mut()
            .filter(|_| current && batch.ready.is_empty())
        {
            trace.deferred += 1;
            if trace.deferred == 1 {
                trace.report("reorder_wait");
            }
        }
        batch
    }

    async fn decode(&mut self, batch: Batch<Video>) -> Result<()> {
        let mut request = batch.request_keyframe;
        for (head, data) in batch.ready {
            if !matches_size(&head, self.decoded_size) {
                if let Some(trace) = &mut self.first_frame {
                    trace.decode_error(head.seq, "missing_reference_or_size_change");
                }
                self.order.queue.lost();
                self.decoded_size = None;
                request = true;
                break;
            }
            let decoding = self.first_frame.as_ref().map(|_| Instant::now());
            match self.decoder.decode(&data) {
                Ok(image) if image.width == head.width && image.height == head.height => {
                    if let Some(trace) = self.first_frame.take() {
                        trace.line(
                            "decoded",
                            format_args!(
                                "seq={} width={} height={} decode_us={}",
                                head.seq,
                                image.width,
                                image.height,
                                decoding.map_or(0, |start| start.elapsed().as_micros())
                            ),
                        );
                    }
                    self.decoded_size = Some((head.width, head.height));
                    self.latest = Some(Update::Frame(head, image));
                }
                result => {
                    if let Some(trace) = &mut self.first_frame {
                        trace.decode_error(
                            head.seq,
                            if result.is_err() {
                                "vp9"
                            } else {
                                "size_mismatch"
                            },
                        );
                    }
                    self.order.queue.lost();
                    self.decoded_size = None;
                    request = true;
                    break;
                }
            }
        }
        if request {
            if let Some(trace) = &mut self.first_frame {
                trace.request();
            }
            self.keyframe().await?;
        }
        Ok(())
    }

    fn finish(&mut self, reason: Reason) -> Reason {
        if let Some(trace) = self.first_frame.take() {
            trace.report("rx_end");
        }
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
                        let pending = self.order.state(state)?;
                        if let Some(trace) = self.first_frame.take() {
                            trace.report("rx_pause");
                        }
                        self.reset_trace();
                        for frame in pending {
                            let batch = self.receive(frame, None);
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
                    if let Some(trace) = &mut self.first_frame {
                        trace.tick();
                    }
                    let batch = self.order.queue.poll(Instant::now());
                    self.decode(batch).await?;
                }
                result = self.streams.join_next(), if !self.streams.is_empty() => {
                    let (frame, error) = result.unwrap()?;
                    let batch = self.receive(frame, error);
                    self.decode(batch).await?;
                }
                Ok(rx) = self.connection.accept_uni(), if self.streams.len() < 8 => {
                    if let Some(trace) = &mut self.first_frame {
                        trace.stream();
                    }
                    self.streams.spawn(async move {
                        match timeout(Duration::from_secs(60), wire::receive_frame(rx)).await {
                            Ok(Ok(f)) => (f, None),
                            Ok(Err(_)) => (Received::Reset(None), Some("read_error")),
                            Err(_) => (Received::Reset(None), Some("timeout")),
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

    thread_local! {
        static VIDEO_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record(line: &str) {
        VIDEO_LOG.with_borrow_mut(|log| log.push(line.to_owned()));
    }

    fn messages() -> Vec<String> {
        VIDEO_LOG.take()
    }

    #[tokio::test(start_paused = true)]
    async fn first_frame_trace_reports_silence_once_per_interval_and_redacts_id() {
        let mut trace = FirstFrame::new(record, "unsafe\nvalue", 1);
        assert!(messages()[0].starts_with("video sid=unknown epoch=1 stage=rx_start"));
        tokio::time::advance(Duration::from_millis(4999)).await;
        trace.tick();
        assert!(messages().is_empty());
        tokio::time::advance(Duration::from_millis(1)).await;
        trace.tick();
        trace.tick();
        let lines = messages();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("stage=rx_wait elapsed_ms=5000 streams=0 frames=0"));
        tokio::time::advance(Duration::from_secs(30)).await;
        trace.tick();
        trace.tick();
        assert_eq!(messages().len(), 1);
    }

    #[test]
    fn first_frame_trace_bounds_retries_and_distinguishes_read_from_decode() {
        let mut trace = FirstFrame::new(record, "abcdef0123456789abcdef0123456789", 4);
        for _ in 0..100 {
            trace.stream();
            trace.received(&Received::Reset(None), 4, Some("timeout"));
            trace.received(&frame(4, 8), 4, None);
            trace.decode_error(8, "vp9");
            trace.request();
        }
        trace.report("rx_end");
        let lines = messages();
        assert_eq!(lines.len(), 7);
        assert!(
            lines
                .iter()
                .all(|line| line.starts_with("video sid=abcdef01 epoch=4 "))
        );
        assert!(lines[2].contains("last=timeout"));
        assert!(lines[3].contains("seq=8 key=true bytes=3"));
        assert!(lines[4].contains("reason=vp9"));
        assert!(lines[5].contains("stage=request_keyframe"));
        assert!(
            lines[6].contains("frames=100 deferred=0 rejected=100 decode_errors=100 requests=100")
        );
    }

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
