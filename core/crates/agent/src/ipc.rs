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
