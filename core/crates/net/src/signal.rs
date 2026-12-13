//! WSS 二进制消息。TLS 默认使用公开信任根，内网部署可提供专用的信任根。
use anyhow::{Context, Result, bail, ensure};
use desk_auth::DeviceKey;
use desk_proto::{
    prost::Message as _,
    v1::{signal_message::Body, *},
};
use futures_util::{SinkExt, StreamExt};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{Message, http::Uri, protocol::WebSocketConfig},
};

#[derive(Clone)]
pub struct Signal {
    origin: String,
    tls: Option<Arc<rustls::ClientConfig>>,
}

pub struct Wire {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    queue: VecDeque<Body>,
}

impl Signal {
    pub fn new(origin: &str, tls: Option<Arc<rustls::ClientConfig>>) -> Result<Self> {
        let uri: Uri = origin.parse()?;
        let authority = uri.authority().context("missing control authority")?;
        ensure!(
            uri.scheme_str() == Some("https")
                && !authority.as_str().contains('@')
                && uri.path() == "/"
                && uri.query().is_none()
                && !origin.contains('#'),
            "expected an HTTPS origin"
        );
        Ok(Self {
            origin: format!("wss://{authority}/signal"),
            tls,
        })
    }

    async fn open(&self, role: &str) -> Result<Wire> {
        let limit = Some(64 << 10);
        let cfg = WebSocketConfig::default()
            .max_message_size(limit)
            .max_frame_size(limit);
        let (ws, _) = connect_async_tls_with_config(
            format!("{}/{role}", self.origin),
            Some(cfg),
            true,
            self.tls.clone().map(Connector::Rustls),
        )
        .await?;
        Ok(Wire {
            ws,
            queue: VecDeque::new(),
        })
    }

    pub(crate) async fn controller(&self, token: String) -> Result<Wire> {
        let mut wire = self.open("controller").await?;
        wire.send(Body::ControllerAuth(ControllerAuth {
            access_token: token,
        }))
        .await?;
        Ok(wire)
    }

    /// 调用者从 Wire 读取初次授权答复和随后到达的消息。
    pub async fn device(
        &self,
        id: &str,
        key: &DeviceKey,
        report: SessionReport,
    ) -> Result<(Wire, AuthOk, Instant)> {
        timeout(Duration::from_secs(10), async {
            let mut wire = self.open("device").await?;
            let Body::Challenge(c) = wire.recv().await? else {
                bail!("missing device challenge")
            };
            ensure!(c.nonce.len() == 32, "invalid challenge");
            wire.send(Body::DeviceAuth(DeviceAuth {
                device_id: id.into(),
                signature: key.sign_signal_challenge(&c.nonce).to_vec(),
            }))
            .await?;
            let auth = match wire.recv().await? {
                Body::AuthOk(ok)
                    if ok.server_time_ms >= 0 && ok.device_state() != DeviceState::Unspecified =>
                {
                    ok
                }
                Body::AuthRejected(r) => bail!("device rejected: {:?}", r.reason()),
                _ => bail!("invalid AuthOk"),
            };
            let instant = Instant::now();
            wire.send(Body::SessionReport(report)).await?;
            Ok((wire, auth, instant))
        })
        .await?
    }
}

impl Wire {
    pub async fn send(&mut self, body: Body) -> Result<()> {
        let bytes = SignalMessage { body: Some(body) }.encode_to_vec();
        ensure!(bytes.len() <= 64 << 10, "oversized signal");
        timeout(
            Duration::from_secs(5),
            self.ws.send(Message::Binary(bytes.into())),
        )
        .await??;
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Body> {
        if let Some(body) = self.queue.pop_front() {
            return Ok(body);
        }
        self.read().await
    }

    pub(crate) fn defer(&mut self, msg: Body) -> Result<()> {
        ensure!(self.queue.len() < 64, "signal queue full");
        self.queue.push_back(msg);
        Ok(())
    }

    pub(crate) async fn read(&mut self) -> Result<Body> {
        loop {
            match timeout(Duration::from_secs(60), self.ws.next())
                .await?
                .context("signal closed")??
            {
                Message::Binary(bytes) => {
                    return SignalMessage::decode(bytes)?.body.context("empty signal");
                }
                Message::Ping(_) => self.ws.flush().await?,
                Message::Pong(_) => continue,
                _ => bail!("unexpected frame or closed signal"),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reject_insecure_or_ambiguous_origins() {
        for s in [
            "http://localhost",
            "wss://localhost",
            "https://name@localhost",
            "https://localhost/path",
            "https://localhost?x=y",
        ] {
            assert!(Signal::new(s, None).is_err());
        }
        assert!(Signal::new("https://[::1]:443", None).is_ok());
    }
}
