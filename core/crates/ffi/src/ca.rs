//! The PEM of the private CA certificates a user chose for one server, see
//! "连接设置" in the app. They come on top of the system roots, never instead.
use anyhow::{Context, Result, ensure};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde::Serialize;
use sha2::{Digest, Sha256};
use x509_cert::{Certificate, der::Decode};

/// A whole bundle, well under the 16 KiB line of the desktop helper's pipe.
pub(crate) const MAX_LEN: usize = 8192;
const MAX_CERTS: usize = 8;

/// Every CERTIFICATE block in file order, each one a real X.509 certificate.
/// A DER file is wrapped into PEM by the app.
pub(crate) fn parse(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    ensure!(pem.len() <= MAX_LEN, "CA too large");
    let certs = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .context("no PEM certificate")?;
    ensure!(
        (1..=MAX_CERTS).contains(&certs.len()),
        "expected 1 to 8 certificates"
    );
    for cert in &certs {
        Certificate::from_der(cert.as_ref()).context("not an X.509 certificate")?;
    }
    Ok(certs)
}

/// What the settings show before a CA is trusted: enough to compare it with
/// what the server's administrator published. `not_after_ms` is Unix time.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Info {
    pub sha256: String,
    pub subject: String,
    pub issuer: String,
    pub not_after_ms: i64,
}

pub(crate) fn describe(pem: &[u8]) -> Result<Vec<Info>> {
    parse(pem)?
        .into_iter()
        .map(|der| {
            let cert = Certificate::from_der(der.as_ref())?;
            Ok(Info {
                sha256: Sha256::digest(der.as_ref())
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(":"),
                subject: cert.tbs_certificate.subject.to_string(),
                issuer: cert.tbs_certificate.issuer.to_string(),
                not_after_ms: cert
                    .tbs_certificate
                    .validity
                    .not_after
                    .to_unix_duration()
                    .as_millis() as i64,
            })
        })
        .collect()
}

/// Test material: private CAs from rcgen, and PEM written by hand because the
/// pki-types crate only reads it.
#[cfg(test)]
pub(crate) mod test_support {
    /// Parameters of a CA named "Desk Test CA".
    pub(crate) fn ca_params() -> rcgen::CertificateParams {
        let mut params = rcgen::CertificateParams::new(vec![]).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_needs_one_to_eight_certificates_and_stays_small() {
        assert!(parse(b"").is_err());
        assert!(parse(b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n").is_err());
        assert!(parse(&vec![b'x'; MAX_LEN + 1]).is_err());
        assert!(parse(&[0u8; MAX_LEN]).is_err());
        let ca = test_support::ca_params()
            .self_signed(&rcgen::KeyPair::generate().unwrap())
            .unwrap();
        let file = test_support::pem(ca.der());
        assert_eq!(parse(&file).unwrap(), vec![ca.der().clone()]);
        assert_eq!(parse(&[file.clone(), file].concat()).unwrap().len(), 2);
    }

    #[test]
    fn the_description_names_the_ca_and_fingerprints_its_der() {
        let ca = test_support::ca_params()
            .self_signed(&rcgen::KeyPair::generate().unwrap())
            .unwrap();
        let info = &describe(&test_support::pem(ca.der())).unwrap()[0];
        assert_eq!(info.subject, "CN=Desk Test CA");
        assert_eq!(info.issuer, "CN=Desk Test CA");
        assert_eq!(
            info.sha256,
            Sha256::digest(ca.der().as_ref())
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        );
        // Ten years from now, at most: this ran after 1970 and before the CA expired.
        assert!(info.not_after_ms > 1_700_000_000_000);
    }
}
