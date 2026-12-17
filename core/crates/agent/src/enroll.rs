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

    /// Bind a local approval to the enrollment, without copying the private seed.
    #[cfg(windows)]
    pub(crate) fn service_binding(&self) -> Result<(&str, String)> {
        use sha2::{Digest, Sha256};
        let public = serde_json::to_vec(&(
            &self.server,
            &Sha256::digest(&self.ca)[..],
            &self.reply.device_id,
            self.key().public_key_bytes(),
            &self.reply.key_id,
            &self.reply.ticket_public_key,
        ))?;
        Ok((&self.server, hex::encode(Sha256::digest(public))))
    }

    pub fn signer(&self) -> Result<TrustedKey> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(&self.reply.ticket_public_key, &mut bytes)?;
        Ok(TrustedKey::from_bytes(&self.reply.key_id, &bytes)?)
    }

    pub fn signal(&self) -> Result<Signal> {
        Signal::new(&self.server, Some(tls(&self.ca)?))
    }

    /// The PEM of the CA file given at enrollment, empty for the system roots alone.
    #[cfg(test)]
    pub(crate) fn ca(&self) -> &[u8] {
        &self.ca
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
        certificates(&self.ca)?;
        Ok(())
    }

    pub fn read(store: &Store) -> Result<Self> {
        let id: Self = serde_json::from_slice(&Zeroizing::new(store.load()?))?;
        id.validate()?;
        Ok(id)
    }
}

/// Every certificate of the stored CA file. Empty input means the system roots alone.
pub(crate) fn certificates(ca: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    if ca.is_empty() {
        return Ok(Vec::new());
    }
    let certs = CertificateDer::pem_slice_iter(ca).collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "缺少 PEM CA 证书");
    Ok(certs)
}

fn tls(ca: &[u8]) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    for cert in certificates(ca)? {
        roots.add(cert)?;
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

pub async fn enroll(store: &Store, args: &[String]) -> Result<(String, String)> {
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
    Ok((id.reply.device_id.clone(), id.reply.state.clone()))
}
/// Test material: a private CA from rcgen, and PEM written by hand because the
/// pki-types crate only reads it.
#[cfg(test)]
pub(crate) mod test_support {
    use rcgen::{BasicConstraints, CertificateParams, IsCa};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    /// Parameters of a CA named "Desk Test CA".
    fn ca_params() -> CertificateParams {
        let mut params = CertificateParams::new(vec![]).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Desk Test CA");
        params
    }

    /// One DER certificate as a CA file holds it, without wrapped lines.
    pub(crate) fn pem(der: &[u8]) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = b"-----BEGIN CERTIFICATE-----\n".to_vec();
        for chunk in der.chunks(3) {
            let n = chunk
                .iter()
                .chain([&0, &0])
                .take(3)
                .fold(0u32, |n, b| n << 8 | u32::from(*b));
            for i in 0..4 {
                out.push(if i > chunk.len() {
                    b'='
                } else {
                    TABLE[(n >> (18 - 6 * i)) as usize & 63]
                });
            }
        }
        out.extend_from_slice(b"\n-----END CERTIFICATE-----\n");
        out
    }

    pub(crate) struct Server {
        /// The CA file, as the user would pick it.
        pub ca: Vec<u8>,
        /// A private CA that signed nothing.
        pub other: Vec<u8>,
        pub cert: CertificateDer<'static>,
        pub key: PrivateKeyDer<'static>,
    }

    /// A certificate for 127.0.0.1 issued by a private CA.
    pub(crate) fn server() -> Server {
        let key = rcgen::KeyPair::generate().unwrap();
        let ca = ca_params().self_signed(&key).unwrap();
        let issuer = rcgen::Issuer::new(ca_params(), key);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let other = ca_params()
            .self_signed(&rcgen::KeyPair::generate().unwrap())
            .unwrap();
        Server {
            ca: pem(ca.der()),
            other: pem(other.der()),
            cert: cert.der().clone(),
            key: rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enroll::test_support;
    use tokio::net::TcpListener;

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

    #[cfg(windows)]
    #[test]
    fn service_binding_is_specific_to_one_enrollment() -> Result<()> {
        let (_, initial) = identity().service_binding()?;
        let changes: [fn(&mut Identity); 6] = [
            |id| id.server.push_str(":8443"),
            |id| id.ca.push(1),
            |id| id.reply.device_id.push('1'),
            |id| id.seed[0] ^= 1,
            |id| id.reply.key_id.push('1'),
            |id| id.reply.ticket_public_key.push('1'),
        ];
        for change in changes {
            let mut id = identity();
            change(&mut id);
            assert_ne!(initial, id.service_binding()?.1);
        }
        Ok(())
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
        // A CA file has to hold a PEM certificate; empty means the system roots.
        id = identity();
        id.ca = b"not a certificate".to_vec();
        assert!(id.validate().is_err());
        Ok(())
    }

    /// Serves until aborted. In TLS 1.3 a server cannot tell a client that
    /// rejected its certificate from one that did not, so every connection
    /// counts the same here and the client decides.
    async fn serve(
        cert: CertificateDer<'static>,
        key: rustls::pki_types::PrivateKeyDer<'static>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            while let Ok((stream, _)) = listener.accept().await {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    acceptor.accept(stream),
                )
                .await;
            }
        });
        (port, task)
    }

    #[tokio::test]
    async fn a_device_trusts_the_ca_of_its_enrollment_and_no_other() -> Result<()> {
        let server = test_support::server();
        let (port, task) = serve(server.cert, server.key).await;
        async fn shake(port: u16, ca: &[u8]) -> Result<()> {
            let stream = TcpStream::connect(("127.0.0.1", port)).await?;
            let name = ServerName::try_from("127.0.0.1")?;
            TlsConnector::from(tls(ca)?).connect(name, stream).await?;
            Ok(())
        }
        // Without a CA file, and with another private one, the server is a stranger.
        assert!(shake(port, b"").await.is_err());
        assert!(shake(port, &server.other).await.is_err());
        shake(port, &server.ca).await?;
        task.abort();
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
