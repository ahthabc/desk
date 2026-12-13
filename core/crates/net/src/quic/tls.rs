//! 双向核对证书公钥，并用证书中的密钥验证 TLS 1.3 CertificateVerify。

use std::{sync::Arc, time::Duration};

use desk_auth::{DeviceKey, ed25519_public_key};
use quinn::{
    ClientConfig, ServerConfig, TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        ParsedCertificate,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};

const ALPN: &[u8] = b"desk/1";

// 与 quinn 的 rustls-ring 后端一致。rustls 0.23.48 起将不支持后量子的 ring 标为弃用。
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn transport() -> TransportConfig {
    let mut config = TransportConfig::default();
    config
        .initial_mtu(1200)
        .mtu_discovery_config(None)
        .keep_alive_interval(Some(Duration::from_secs(5)))
        .max_idle_timeout(Some(quinn::VarInt::from_u32(15_000).into()));
    config
}

pub fn client_config(local: &DeviceKey, peer: [u8; 32]) -> anyhow::Result<ClientConfig> {
    let (cert, key) = local.tls_identity()?;
    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?;
    let pin = Pin(
        peer,
        builder.crypto_provider().signature_verification_algorithms,
    );
    let mut tls = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(pin))
        .with_client_auth_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.resumption = rustls::client::Resumption::disabled();
    let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    let mut limits = transport();
    limits.max_concurrent_bidi_streams(0u8.into());
    config.transport_config(Arc::new(limits));
    Ok(config)
}

pub fn server_config(local: &DeviceKey, peer: [u8; 32]) -> anyhow::Result<ServerConfig> {
    let (cert, key) = local.tls_identity()?;
    let builder = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?;
    let pin = Pin(
        peer,
        builder.crypto_provider().signature_verification_algorithms,
    );
    let mut tls = builder
        .with_client_cert_verifier(Arc::new(pin))
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.send_tls13_tickets = 0;
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    // 收到有效 Hello 前只允许主控打开一条双向控制流。
    let mut limits = transport();
    limits
        .max_concurrent_bidi_streams(1u8.into())
        .max_concurrent_uni_streams(0u8.into());
    config.transport_config(Arc::new(limits));
    Ok(config)
}

#[derive(Debug)]
struct Pin([u8; 32], WebPkiSupportedAlgorithms);

impl Pin {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        let spki = ParsedCertificate::try_from(cert)?.subject_public_key_info();
        if ed25519_public_key(&spki) != Some(self.0) {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        Ok(())
    }
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(cert)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("QUIC requires TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signature, &self.1)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for Pin {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(cert)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls12_signature(self, message, cert, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        ServerCertVerifier::verify_tls13_signature(self, message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ServerCertVerifier::supported_verify_schemes(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::Endpoint;
    use rustls::sign::{CertifiedKey, SingleCertAndKey};

    #[tokio::test]
    async fn pinned_certificate_still_requires_the_corresponding_signing_key() -> anyhow::Result<()>
    {
        let device = DeviceKey::generate();
        let controller = DeviceKey::generate();
        let (cert, key) = device.tls_identity()?;
        let (_, wrong) = DeviceKey::generate().tls_identity()?;
        for (signing, expected) in [(key, true), (wrong, false)] {
            let provider = provider();
            let signing = provider.key_provider.load_private_key(signing)?;
            // 使用相同证书，只更换 CertificateVerify 的签名密钥。
            let identity = CertifiedKey::new(vec![cert.clone()], signing);
            let mut tls = rustls::ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(SingleCertAndKey::from(identity)));
            tls.alpn_protocols = vec![ALPN.to_vec()];
            let addr = "127.0.0.1:0".parse()?;
            let config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
            let server = Endpoint::server(config, addr)?;
            let client = Endpoint::client(addr)?;
            let config = client_config(&controller, device.public_key_bytes())?;
            let connecting = client.connect_with(config, server.local_addr()?, "desk")?;
            let (app, agent) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(connecting, async { server.accept().await.unwrap().await })
            })
            .await?;
            assert_eq!(app.is_ok(), expected);
            assert_eq!(agent.is_ok(), expected);
        }
        Ok(())
    }
}
