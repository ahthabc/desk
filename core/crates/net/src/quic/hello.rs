//! 控制流：以 Protobuf varint 长度前缀分帧。只消费握手帧，保留后续控制消息。

use std::time::Duration;

use anyhow::{Result, bail, ensure};
use desk_proto::{
    prost::{Message, decode_length_delimiter},
    v1::{ControlMessage, Hello, HelloAck, Reason, Service, StreamHeader, control_message::Body},
};
use quinn::{Connecting, Connection, RecvStream, SendStream};

use super::{Channel, Rejected};

const VERSION: u32 = 1;
const MAX_HANDSHAKE_FRAME: usize = 64 * 1024;

async fn read<M: Message + Default>(recv: &mut RecvStream) -> Result<M> {
    // 至多三个字节就能表示允许的最大帧长。分配内存前先检查长度。
    let mut prefix = [0; 3];
    for i in 0..prefix.len() {
        recv.read_exact(&mut prefix[i..=i]).await?;
        if prefix[i] & 0x80 == 0 {
            let len = decode_length_delimiter(&prefix[..=i])?;
            ensure!(len <= MAX_HANDSHAKE_FRAME, "oversized handshake frame");
            let mut payload = vec![0; len];
            recv.read_exact(&mut payload).await?;
            return Ok(M::decode(payload.as_slice())?);
        }
    }
    bail!("invalid handshake frame length")
}

pub(super) async fn open(connection: Connection) -> Result<Channel> {
    let (mut send, mut recv) = connection.open_bi().await?;
    let mut frames = StreamHeader {
        service: Service::Control.into(),
    }
    .encode_length_delimited_to_vec();
    ControlMessage {
        body: Some(Body::Hello(Hello {
            protocol_version: VERSION,
            client_version: env!("CARGO_PKG_VERSION").into(),
        })),
    }
    .encode_length_delimited(&mut frames)?;
    send.write_all(&frames).await?;
    let Some(Body::HelloAck(ack)) = read::<ControlMessage>(&mut recv).await?.body else {
        bail!("expected HelloAck");
    };
    if !ack.ok {
        return Err(Rejected(ack.reason()).into());
    }
    Ok(Channel {
        connection,
        send,
        recv,
        ack,
    })
}

pub(super) struct Candidate {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
    version: u32,
}

pub(super) async fn receive(connecting: Connecting) -> Result<Candidate> {
    let connection = connecting.await?;
    loop {
        let (send, mut recv) = connection.accept_bi().await?;
        if read::<StreamHeader>(&mut recv).await?.service() != Service::Control {
            continue;
        }
        let Some(Body::Hello(hello)) = read::<ControlMessage>(&mut recv).await?.body else {
            bail!("expected Hello");
        };
        return Ok(Candidate {
            connection,
            send,
            recv,
            version: hello.protocol_version,
        });
    }
}

pub(super) async fn reply(
    candidate: Candidate,
    establish: impl FnOnce() -> Result<HelloAck, Reason>,
) -> Result<Channel> {
    let Candidate {
        connection,
        mut send,
        recv,
        version,
    } = candidate;
    let granted = if version == VERSION {
        establish()
    } else {
        Err(Reason::VersionMismatch)
    };
    let ack = granted.unwrap_or_else(|reason| HelloAck {
        reason: reason.into(),
        ..Default::default()
    });
    let frames = ControlMessage {
        body: Some(Body::HelloAck(ack)),
    }
    .encode_length_delimited_to_vec();
    send.write_all(&frames).await?;
    if !ack.ok {
        // 立即丢弃连接可能使 HelloAck 被 CONNECTION_CLOSE 抢先。
        send.finish()?;
        let _ = tokio::time::timeout(Duration::from_secs(1), send.stopped()).await;
        return Err(Rejected(ack.reason()).into());
    }
    connection.set_max_concurrent_uni_streams(1u8.into());
    Ok(Channel {
        connection,
        send,
        recv,
        ack,
    })
}
