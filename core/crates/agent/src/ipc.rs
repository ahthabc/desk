//! 本地 IPC 只传压缩后的视频。每条消息单独限长，截断或出错即断开。
use anyhow::{Result, ensure};
use desk_proto::v1::{AgentStatus, InputEvent};
use prost::{Enumeration, Message};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Duration, timeout};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enumeration)]
#[repr(i32)]
pub enum Kind {
    Unknown = 0,
    Activate = 1,
    Ready = 2,
    Start = 3,
    Capture = 4,
    Input = 5,
    Pause = 6,
    Stop = 7,
    Frame = 8,
    Ack = 9,
    VideoNote = 10,
}

// Diagnostic metadata only. No worker-supplied strings or pixel buffers in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enumeration)]
#[repr(i32)]
pub enum VideoStage {
    Off = 0,
    Requested = 1,
    Deferred = 2,
    Unavailable = 3,
    CaptureInitError = 4,
    EncoderInitError = 5,
    CaptureError = 6,
    NoFrame = 7,
    EncodeError = 8,
    FrameDiscarded = 9,
    Encoded = 10,
    Capturing = 11,
    Captured = 12,
    CaptureDenied = 13,
    CaptureInitRetry = 14,
    CaptureInitRecovered = 15,
}

#[derive(Clone, Copy, Message)]
pub struct VideoSample {
    #[prost(enumeration = "VideoStage", tag = "1")]
    pub stage: i32,
    #[prost(uint64, tag = "2")]
    pub capture_us: u64,
    #[prost(uint64, tag = "3")]
    pub encode_us: u64,
    #[prost(uint32, optional, tag = "4")]
    pub init_hresult: Option<u32>,
    #[prost(uint32, tag = "5")]
    pub init_attempt: u32,
}

/// Windows only, worker to service on Ready. How the worker saw its session's lock state
/// and the input desktop when it built the report, for the service's note on a pause that
/// does not end. Numbers and flags only, and it decides nothing.
#[derive(Clone, Copy, Message)]
pub struct DesktopProbe {
    /// WTS session flags of the worker's session: 0 locked, 1 unlocked. Missing when
    /// Windows gave no record.
    #[prost(uint32, optional, tag = "1")]
    pub lock: Option<u32>,
    /// Whether the worker's thread is on `Default`. Missing when its desktop has no name.
    #[prost(bool, optional, tag = "2")]
    pub thread_default: Option<bool>,
    /// Whether the input desktop is `Default`. Missing when the worker cannot open it.
    #[prost(bool, optional, tag = "3")]
    pub input_default: Option<bool>,
    /// Whether that desktop receives input. Missing when the worker cannot open it.
    #[prost(bool, optional, tag = "4")]
    pub receiving: Option<bool>,
}

#[derive(Clone, Message)]
pub struct Packet {
    #[prost(enumeration = "Kind", tag = "1")]
    pub kind: i32,
    #[prost(uint64, tag = "2")]
    pub session: u64,
    #[prost(uint32, tag = "3")]
    pub epoch: u32,
    #[prost(message, optional, tag = "4")]
    pub status: Option<AgentStatus>,
    #[prost(uint32, tag = "5")]
    pub width: u32,
    #[prost(uint32, tag = "6")]
    pub height: u32,
    #[prost(bool, tag = "7")]
    pub keyframe: bool,
    #[prost(uint32, tag = "8")]
    pub bitrate: u32,
    #[prost(uint32, tag = "9")]
    pub fps: u32,
    #[prost(message, optional, tag = "10")]
    pub input: Option<InputEvent>,
    #[prost(bytes, tag = "11")]
    pub video: Vec<u8>,
    /// 仅用于本机提示和首次就绪等待，不改变网络协议的授权判定。
    #[prost(bool, tag = "12")]
    pub display_pending: bool,
    // From the signed permission, never supplied by the remote input stream.
    #[prost(bool, tag = "13")]
    pub control: bool,
    // Windows only, local diagnostics. Missing on old workers or non-frame packets.
    #[prost(uint32, optional, tag = "14")]
    pub dxgi_result: Option<u32>,
    // Service to worker, Start only. The service already vouches for this session: a
    // login that followed the remote's own sign-in on the logon screen (design 4.4).
    #[prost(bool, tag = "15")]
    pub consented: bool,
    // Windows only, secure worker to service. The secure desktop the worker is attached
    // to, for the audit of a session that enters it (design 7). Empty elsewhere.
    #[prost(string, tag = "16")]
    pub desktop: String,
    // Opt in on Start. Only the local worker and service exchange these samples.
    #[prost(message, optional, tag = "17")]
    pub sample: Option<VideoSample>,
    // Windows only, worker to service on Ready. Local diagnostics, never an access decision.
    #[prost(message, optional, tag = "18")]
    pub probe: Option<DesktopProbe>,
}

impl Packet {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind: kind as _,
            ..Default::default()
        }
    }
    pub async fn send(&self, w: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        let bytes = self.encode_to_vec();
        timeout(Duration::from_secs(1), async {
            w.write_u32(bytes.len().try_into()?).await?;
            w.write_all(&bytes).await?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    pub async fn read(r: &mut (impl AsyncRead + Unpin), limit: usize) -> Result<Self> {
        let len = r.read_u32().await? as usize;
        ensure!(len <= limit, "IPC 消息过长");
        let mut data = vec![0; len];
        r.read_exact(&mut data).await?;
        Ok(Self::decode(data.as_slice())?)
    }
}
