//! 流内先写 varint 长度的 Protobuf，视频帧头之后紧跟定长负载。
use anyhow::{Result, bail, ensure};
use desk_codec::Encoded;
use desk_proto::{prost::Message, v1::*};
use quinn::{Connection, RecvStream, SendStream};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::{Duration, timeout},
};

const MAX_MSG: usize = 64 << 10;
pub const MAX_VIDEO: usize = 8 << 20;

pub fn pack(msg: &impl Message) -> Result<Vec<u8>> {
    ensure!(msg.encoded_len() <= MAX_MSG, "oversized protobuf");
    Ok(msg.encode_length_delimited_to_vec())
}

pub async fn read<M: Message + Default>(r: &mut (impl AsyncRead + Unpin)) -> Result<M> {
    let mut len = 0;
    for shift in [0, 7, 14] {
        let b = r.read_u8().await?;
        len |= usize::from(b & 127) << shift;
        if b < 128 {
            ensure!(len <= MAX_MSG, "oversized protobuf");
            let mut buf = vec![0; len];
            r.read_exact(&mut buf).await?;
            return Ok(M::decode(buf.as_slice())?);
        }
    }
    bail!("invalid length")
}

pub async fn control(tx: &mut SendStream, body: control_message::Body) -> Result<()> {
    let msg = ControlMessage { body: Some(body) };
    timeout(Duration::from_secs(1), tx.write_all(&pack(&msg)?)).await??;
    Ok(())
}

pub fn header(service: Service) -> Result<Vec<u8>> {
    pack(&StreamHeader {
        service: service as i32,
    })
}

fn valid(h: &FrameHeader) -> bool {
    h.seq > 0
        && h.desktop_epoch > 0
        && (1..=1920).contains(&h.width)
        && (1..=1080).contains(&h.height)
        && h.codec() == VideoCodec::Vp9
        && (1..=MAX_VIDEO).contains(&(h.payload_len as usize))
}

pub async fn send_frame(
    conn: Connection,
    head: FrameHeader,
    frame: Encoded,
    deadline: Duration,
) -> Result<(), &'static str> {
    let until = tokio::time::Instant::now() + deadline;
    let mut tx = tokio::time::timeout_at(until, conn.open_uni())
        .await
        .map_err(|_| "open_timeout")?
        .map_err(|_| "open_failed")?;
    let send = async {
        tx.write_all(&header(Service::Video).map_err(|_| "header")?)
            .await
            .map_err(|_| "write_header")?;
        tx.write_all(&pack(&head).map_err(|_| "header")?)
            .await
            .map_err(|_| "write_header")?;
        tx.write_all(&frame.data)
            .await
            .map_err(|_| "write_payload")?;
        tx.finish().map_err(|_| "finish")?;
        if tx.stopped().await.map_err(|_| "connection_lost")?.is_some() {
            return Err("peer_stopped");
        }
        Ok(())
    };
    let result = tokio::time::timeout_at(until, send)
        .await
        .unwrap_or(Err("send_timeout"));
    if result.is_err() {
        let _ = tx.reset(1u32.into());
    }
    result
}

pub enum Received {
    Frame(FrameHeader, Vec<u8>),
    Reset(Option<u64>),
    Ignore,
}

pub async fn receive_frame(mut rx: RecvStream) -> Result<Received> {
    if read::<StreamHeader>(&mut rx).await?.service() != Service::Video {
        let _ = rx.stop(1u32.into());
        return Ok(Received::Ignore);
    }
    let h: FrameHeader = read(&mut rx).await?;
    ensure!(valid(&h), "invalid frame header");
    let len = h.payload_len as usize;
    match rx.read_to_end(len).await {
        Ok(bytes) if bytes.len() == len => Ok(Received::Frame(h, bytes)),
        _ => Ok(Received::Reset(Some(h.seq))),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_control_frame() {
        let msg = StreamHeader {
            service: Service::Control as i32,
        };
        let mut bytes = pack(&msg).unwrap();
        bytes.extend(pack(&msg).unwrap());
        let mut slice = &bytes[..];
        assert_eq!(read::<StreamHeader>(&mut slice).await.unwrap(), msg);
        assert_eq!(read::<StreamHeader>(&mut slice).await.unwrap(), msg);
        for invalid in [
            vec![0x80, 0x80, 0x80, 0x01],
            vec![0x81, 0x80, 0x04],
            vec![5, 8, 1],
        ] {
            assert!(read::<StreamHeader>(&mut &invalid[..]).await.is_err());
        }
    }
    #[test]
    fn reject_oversized_or_mismatched_video() {
        let mut f = FrameHeader {
            width: 800,
            height: 600,
            desktop_epoch: 1,
            seq: 1,
            codec: VideoCodec::Vp9 as i32,
            payload_len: 1,
            ..Default::default()
        };
        assert!(valid(&f));
        for (width, height) in [(0, 10), (8, 0), (1921, 1080), (1920, 1081)] {
            assert!(!valid(&FrameHeader { width, height, ..f }));
        }
        assert!(!valid(&FrameHeader { codec: 0, ..f }));
        f.payload_len = u32::MAX;
        assert!(!valid(&f));
    }
}
