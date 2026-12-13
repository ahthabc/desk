use super::*;
use rustls::{
    CertificateError, DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use x509_cert::{Certificate, der::Decode};

// An administrator-provided SHA-256 leaf fingerprint is an explicit identity
// for a self-signed host. Never learn it from an untrusted first connection.
#[derive(Debug)]
struct Pin([u8; 32], WebPkiSupportedAlgorithms);
impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        if Sha256::digest(cert.as_ref())[..] != self.0 {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        let validity = Certificate::from_der(cert)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?
            .tbs_certificate
            .validity;
        if now.as_secs() < validity.not_before.to_unix_duration().as_secs() {
            return Err(Error::InvalidCertificate(CertificateError::NotValidYet));
        }
        if now.as_secs() > validity.not_after.to_unix_duration().as_secs() {
            return Err(Error::InvalidCertificate(CertificateError::Expired));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, signature, &self.1)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signature, &self.1)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.supported_schemes()
    }
}

pub(super) async fn connect(
    socket: TcpStream,
    name: &str,
    pin: &str,
) -> Result<(TlsStream<TcpStream>, Vec<u8>)> {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| "RDP_TLS")?;
    let config = if pin.is_empty() {
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        builder.with_root_certificates(roots)
    } else {
        let mut hash = [0; 32];
        hex::decode_to_slice(pin, &mut hash).map_err(|_| "RDP_TLS")?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pin(hash, algorithms)))
    }
    .with_no_client_auth();
    let server = ServerName::try_from(name.to_owned()).map_err(|_| "RDP_TLS")?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(server, socket)
        .await
        .map_err(|_| "RDP_TLS")?;
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or("RDP_TLS")?;
    let cert = Certificate::from_der(leaf).map_err(|_| "RDP_TLS")?;
    let public = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or("RDP_TLS")?
        .to_vec();
    Ok((stream, public))
}
