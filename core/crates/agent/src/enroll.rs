use anyhow::Result;
use desk_auth::{DeviceKey, TrustedKey};
use desk_net::signal::Signal;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub device_id: String,
    pub state: String,
    key_id: String,
    ticket_public_key: String,
}

#[derive(Serialize, Deserialize)]
pub struct Identity {
    pub reply: Reply,
    server: String,
    ca: Vec<u8>,
    seed: [u8; 32],
}

use crate::storage::Store;
use anyhow::{Context, ensure};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, Uri, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use std::{fs, time::Duration};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::TlsConnector;
use zeroize::{Zeroize, Zeroizing};

impl Drop for Identity {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl Identity {
    pub fn new(reply: Reply, server: String, ca: Vec<u8>, seed: [u8; 32]) -> Result<Self> {
        let id = Self {
            reply,
            server,
            ca,
            seed,
        };
        id.validate()?;
        Ok(id)
    }

    pub fn key(&self) -> DeviceKey {
        DeviceKey::from_seed(self.seed)
    }

    pub fn signer(&self) -> Result<TrustedKey> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(&self.reply.ticket_public_key, &mut bytes)?;
        Ok(TrustedKey::from_bytes(&self.reply.key_id, &bytes)?)
    }

    pub fn signal(&self) -> Result<Signal> {
        Signal::new(&self.server, Some(tls(&self.ca)?))
    }

    fn validate(&self) -> Result<()> {
        Signal::new(&self.server, None)?;
        ensure!(
            !self.reply.device_id.is_empty()
                && !self.reply.device_id.chars().any(char::is_control)
                && !self.reply.key_id.is_empty()
                && matches!(self.reply.state.as_str(), "pending" | "active"),
            "入网响应无效"
        );
        self.signer()?;
        Ok(())
    }

    pub fn read(store: &Store) -> Result<Self> {
        let id: Self = serde_json::from_slice(&Zeroizing::new(store.load()?))?;
        id.validate()?;
        Ok(id)
    }
}

fn tls(ca: &[u8]) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if !ca.is_empty() {
        let certs = CertificateDer::pem_slice_iter(ca).collect::<Result<Vec<_>, _>>()?;
        ensure!(!certs.is_empty(), "缺少 PEM CA 证书");
        for cert in certs {
            roots.add(cert)?;
        }
    }
    ensure!(!roots.is_empty(), "没有可用的 TLS 信任根");
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Ok(Arc::new(
        ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

#[derive(Deserialize)]
struct Response {
    code: i32,
    data: Reply,
}

// 只访问给定 HTTPS 源。入网令牌不得通过重定向或错误输出转发。
async fn post(server: &str, ca: &[u8], body: Vec<u8>) -> Result<Reply> {
    Signal::new(server, None)?;
    let uri: Uri = server.parse()?;
    let host = uri.host().context("缺少主机名")?.trim_matches(['[', ']']);
    let authority = uri.authority().context("缺少服务器地址")?;
    let port = uri.port_u16().unwrap_or(443);
    let stream = TcpStream::connect((host, port)).await?;
    let stream = TlsConnector::from(tls(ca)?)
        .connect(ServerName::try_from(host.to_owned())?, stream)
        .await?;
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let request = Request::post("/api/device/enroll")
        .header("Host", authority.as_str())
        .header("Content-Type", "application/json")
        .header("Connection", "close")
        .body(Full::new(Bytes::from(body)))?;
    let res = sender.send_request(request).await?;
    ensure!(res.status() == 200, "入网失败 HTTP {}", res.status());
    let body = Limited::new(res.into_body(), 65536)
        .collect()
        .await
        .map_err(|_| anyhow::anyhow!("读取入网响应失败"))?
        .to_bytes();
    let res: Response = serde_json::from_slice(&body)?;
    ensure!(res.code == 0, "入网响应无效");
    Ok(res.data)
}

pub async fn enroll(store: &Store, args: &[String]) -> Result<()> {
    let (mut server, mut token, mut ca) = (None, None, None);
    ensure!(args.len() % 2 == 0, "缺少入网参数");
    for pair in args.chunks_exact(2) {
        let slot = match pair[0].as_str() {
            "--server" => &mut server,
            "--token" => &mut token,
            "--ca" => &mut ca,
            _ => anyhow::bail!("未知入网参数"),
        };
        ensure!(
            slot.replace(pair[1].as_str()).is_none() && !pair[1].is_empty(),
            "入网参数重复或为空"
        );
    }
    let server = server.context("缺少 --server")?;
    let ca = if let Some(path) = ca {
        let data = fs::read(path)?;
        ensure!(!data.is_empty() && data.len() <= 256 * 1024, "CA 文件无效");
        data
    } else {
        vec![]
    };
    let _lock = store.lock("enrollment.lock")?;
    ensure!(!store.enrolled()?, "已入网，请先退网");
    let seed = Zeroizing::new(rand::random::<[u8; 32]>());
    let body = serde_json::to_vec(&serde_json::json!({
        "publicKey":hex::encode(DeviceKey::from_seed(*seed).public_key_bytes()),
        "hostname":hostname::get()?.to_string_lossy(),
        "os":std::env::consts::OS, "clientVersion":env!("CARGO_PKG_VERSION"),"token":token
    }))?;
    let reply = timeout(Duration::from_secs(20), post(server, &ca, body)).await??;
    let id = Identity::new(reply, server.into(), ca, *seed)?;
    store.create(&Zeroizing::new(serde_json::to_vec(&id)?))?;
    println!("{} {}", id.reply.device_id, id.reply.state);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            reply: Reply {
                device_id: "device1".into(),
                state: "active".into(),
                key_id: "k1".into(),
                ticket_public_key: hex::encode(DeviceKey::from_seed([0; 32]).public_key_bytes()),
            },
            server: "https://desk.example.org".into(),
            ca: vec![],
            seed: [2; 32],
        }
    }

    #[test]
    fn reject_untrusted_origin_or_invalid_pinning() -> Result<()> {
        identity().validate()?;
        for bad in ["http://desk.example.org", "https://x@y", "https://x/a"] {
            let mut id = identity();
            id.server = bad.into();
            assert!(id.validate().is_err());
        }
        let mut id = identity();
        id.reply.ticket_public_key = "1234".into();
        assert!(id.validate().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reenrollment_does_not_inherit_prior_device_status() -> Result<()> {
        use crate::{bridge::Hub, report, status};
        use desk_proto::v1::DeviceState;
        use desk_session::Backend;
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        let mut id = identity();
        id.reply.state = "pending".into();
        store.create(&serde_json::to_vec(&id)?)?;
        assert!(status(&store)?.contains("state=pending"));
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        report(&store, &id, &hub)?;
        assert!(status(&store)?.contains("state=active signal=online"));
        store.clear()?;
        assert!(!store.0.join("status").exists());
        assert!(status(&store)?.contains("state=unenrolled"));
        Ok(())
    }
}
