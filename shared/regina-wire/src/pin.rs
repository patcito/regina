//! Certificate pinning: a server is trusted by the SHA-256 of its leaf
//! certificate (DER), never by a CA.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;

/// Computes lowercase hex SHA-256 fingerprint of a DER-encoded certificate.
pub fn cert_sha256_hex(cert_der: &[u8]) -> String {
    hex(&Sha256::digest(cert_der))
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Parses a 64-character hex SHA-256 fingerprint (optional `sha256:` prefix or colons).
pub fn parse_sha256_hex(input: &str) -> Result<[u8; 32], String> {
    let cleaned: String =
        input.trim().strip_prefix("sha256:").unwrap_or(input.trim()).chars().filter(|c| *c != ':').collect();
    if cleaned.len() != 64 {
        return Err(format!("invalid SHA-256 fingerprint length: expected 64 hex chars, got {}", cleaned.len()));
    }
    // Hex digits only, checked before slicing: 64 bytes of multi-byte
    // characters would otherwise split one and panic, and from_str_radix
    // would take a leading '+'. A pin can come from a scanned code.
    if let Some(at) = cleaned.bytes().position(|b| !b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex in SHA-256 fingerprint at byte {}", at / 2));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("invalid hex in SHA-256 fingerprint at byte {i}"))?;
    }
    Ok(out)
}

/// Verifies a server's leaf certificate solely by its pinned SHA-256 digest.
#[derive(Debug)]
pub struct PinnedCertVerifier {
    expected: [u8; 32],
    algs: WebPkiSupportedAlgorithms,
}

impl PinnedCertVerifier {
    pub fn new(expected_hex: &str) -> Result<Self, String> {
        let expected = parse_sha256_hex(expected_hex)?;
        let algs = ring::default_provider().signature_verification_algorithms;
        Ok(Self { expected, algs })
    }
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if crate::auth::constant_time_eq(&actual, &self.expected) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(rustls::CertificateError::BadSignature))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// A TLS 1.3 client configuration (ring, ALPN `regina/1`) that trusts only
/// the certificate whose SHA-256 is `expected_sha256`. QUIC and TLS-over-TCP
/// both use it.
pub fn tls_client_config(expected_sha256: &str) -> io::Result<rustls::ClientConfig> {
    let verifier = PinnedCertVerifier::new(expected_sha256).map_err(io::Error::other)?;
    let provider = Arc::new(ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| io::Error::other(format!("rustls client versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    tls.alpn_protocols = vec![crate::ALPN.to_vec()];
    Ok(tls)
}

/// Whether a TLS error is the pin refusing the certificate.
pub fn is_pin_mismatch(e: &TlsError) -> bool {
    matches!(e, TlsError::InvalidCertificate(rustls::CertificateError::BadSignature))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_parse_in_every_accepted_spelling() {
        let h = cert_sha256_hex(b"cert");
        assert_eq!(h.len(), 64);
        let want = parse_sha256_hex(&h).unwrap();
        assert_eq!(parse_sha256_hex(&format!("sha256:{h}")).unwrap(), want);
        let colons: Vec<String> = h.as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
        assert_eq!(parse_sha256_hex(&colons.join(":")).unwrap(), want);
        assert_eq!(parse_sha256_hex(&format!("  {h}\n")).unwrap(), want);
        assert!(parse_sha256_hex(&h[..62]).is_err());
        assert!(parse_sha256_hex(&format!("{}zz", &h[..62])).is_err());
        // 64 bytes that are not 64 hex digits: refused, never a panic.
        assert!(parse_sha256_hex(&"é".repeat(32)).is_err());
        assert!(parse_sha256_hex(&format!("a{}", "é".repeat(31) + "b")).is_err());
        assert!(parse_sha256_hex(&"+f".repeat(32)).is_err());
        assert!(parse_sha256_hex(&format!("{}+f", &h[..62])).is_err());
        assert!(tls_client_config("nope").is_err());
        assert_eq!(tls_client_config(&h).unwrap().alpn_protocols, vec![crate::ALPN.to_vec()]);
    }
}
