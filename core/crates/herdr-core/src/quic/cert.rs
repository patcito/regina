//! Self-signed Ed25519 certificate persistence and SHA-256 fingerprint pinning.

use crate::api::DirectClient;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const CERT_FILE: &str = "quic-cert.der";
pub const KEY_FILE: &str = "quic-key.der";
pub const AUTH_MAGIC: &[u8] = b"REGINA-AUTH\n";
pub const MIN_AUTH_TOKEN_LEN: usize = 16;
pub const MAX_AUTH_TOKEN_LEN: usize = 4096;

/// Validates a configured shared bearer token for `quic_listen` / `tcp_listen`.
/// Rejects missing, blank, overly long, or short (< 16 chars) tokens.
pub fn validate_auth_token(token: Option<&str>) -> io::Result<&str> {
    let token = token.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "quic_auth_token must be configured (at least 16 chars)",
        )
    })?;
    if token.trim().is_empty() || token.chars().count() < MIN_AUTH_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("quic_auth_token must be non-empty and at least {MIN_AUTH_TOKEN_LEN} chars"),
        ));
    }
    if token.len() > MAX_AUTH_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("quic_auth_token exceeds {MAX_AUTH_TOKEN_LEN} bytes"),
        ));
    }
    Ok(token)
}

/// Constant-time equality comparison for bearer tokens and fixed-width digests.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = if a.len() == b.len() { 0u8 } else { 1u8 };
    for (i, &expected_byte) in b.iter().enumerate() {
        let actual_byte = a.get(i).copied().unwrap_or(0);
        diff |= actual_byte ^ expected_byte;
    }
    diff == 0
}

/// Writes the pre-RPC transport auth preamble: `b"REGINA-AUTH\n" + len (u32 LE) + token`.
pub async fn write_auth_preamble<W: AsyncWrite + Unpin>(w: &mut W, token: &str) -> io::Result<()> {
    if token.len() > MAX_AUTH_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("auth token exceeds {MAX_AUTH_TOKEN_LEN} bytes"),
        ));
    }
    let mut buf = Vec::with_capacity(AUTH_MAGIC.len() + 4 + token.len());
    buf.extend_from_slice(AUTH_MAGIC);
    buf.extend_from_slice(&(token.len() as u32).to_le_bytes());
    buf.extend_from_slice(token.as_bytes());
    w.write_all(&buf).await?;
    w.flush().await
}

/// Who may connect directly: the shared `quic_auth_token`, and clients with
/// their own key (`quic_clients`), which map to a name and what it may do.
pub struct Auth {
    shared: Option<Box<str>>,
    clients: Vec<(DirectClient, [u8; 32])>,
}

impl Auth {
    pub fn shared(token: &str) -> io::Result<Auth> {
        Ok(Auth { shared: Some(validate_auth_token(Some(token))?.into()), clients: Vec::new() })
    }

    /// From config. A bad entry is left out with a warning (it can only take
    /// access away); with nothing usable left, nobody could connect: an error.
    pub fn new(shared: Option<&str>, clients: &[crate::config::QuicClient]) -> io::Result<(Auth, Vec<String>)> {
        let mut warnings = Vec::new();
        let shared = match shared.map(|token| validate_auth_token(Some(token))) {
            None => None,
            Some(Ok(token)) => Some(token.into()),
            Some(Err(e)) => {
                warnings.push(e.to_string());
                None
            }
        };
        let mut keys: Vec<(DirectClient, [u8; 32])> = Vec::new();
        for (i, c) in clients.iter().enumerate() {
            let name = c.name.trim();
            let refused = match parse_sha256_hex(&c.token_sha256) {
                _ if name.is_empty() => Some("has no name".to_string()),
                _ if keys.iter().any(|(k, _)| k.name == name) => Some(format!("{name:?} is named twice")),
                Err(_) => Some(format!("{name:?}: token_sha256 must be 64 hex characters")),
                Ok(digest) if keys.iter().any(|(_, d)| *d == digest) => Some(format!("{name:?} reuses another key")),
                Ok(digest) => {
                    keys.push((DirectClient { name: name.into(), read_only: c.read_only }, digest));
                    None
                }
            };
            if let Some(why) = refused {
                warnings.push(format!("quic_clients[{i}] {why}: left out"));
            }
        }
        if shared.is_none() && keys.is_empty() {
            warnings.push("quic_auth_token (at least 16 chars) or quic_clients must be configured".into());
            return Err(io::Error::new(io::ErrorKind::InvalidInput, warnings.join("; ")));
        }
        Ok((Auth { shared, clients: keys }, warnings))
    }

    /// Some(None): the shared token. Some(client): its own key. None: refused.
    /// Every key is compared, in constant time, whatever matches.
    pub fn verify(&self, token: &[u8]) -> Option<Option<DirectClient>> {
        let digest: [u8; 32] = Sha256::digest(token).into();
        let mut found = None;
        for (client, key) in &self.clients {
            if constant_time_eq(&digest, key) && found.is_none() {
                found = Some(client.clone());
            }
        }
        let shared = self.shared.as_ref().is_some_and(|s| constant_time_eq(token, s.as_bytes()));
        match found {
            Some(client) => Some(Some(client)),
            None => shared.then_some(None),
        }
    }
}

/// Reads and verifies the pre-RPC transport auth preamble directly from `r` without
/// buffering ahead into subsequent JSON-RPC / framed bytes. Returns the client
/// its key maps to (None for the shared token).
pub async fn read_and_verify_auth_preamble<R: AsyncRead + Unpin>(
    r: &mut R,
    auth: &Auth,
) -> io::Result<Option<DirectClient>> {
    let mut magic = [0u8; 12];
    r.read_exact(&mut magic).await?;
    if !constant_time_eq(&magic, AUTH_MAGIC) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "missing or invalid REGINA-AUTH header"));
    }
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_AUTH_TOKEN_LEN {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "invalid REGINA-AUTH token length"));
    }
    let mut token_buf = vec![0u8; len];
    r.read_exact(&mut token_buf).await?;
    auth.verify(&token_buf).ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "invalid REGINA-AUTH token"))
}

/// Persisted self-signed Ed25519 certificate and private key (DER-encoded).
#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub sha256: String,
}

/// Computes lowercase hex SHA-256 fingerprint of a DER-encoded certificate.
pub fn cert_sha256_hex(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Parses a 64-character hex SHA-256 fingerprint (optional `sha256:` prefix or colons).
pub fn parse_sha256_hex(input: &str) -> Result<[u8; 32], String> {
    let cleaned: String = input
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(input.trim())
        .chars()
        .filter(|c| *c != ':')
        .collect();
    if cleaned.len() != 64 {
        return Err(format!("invalid SHA-256 fingerprint length: expected 64 hex chars, got {}", cleaned.len()));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("invalid hex in SHA-256 fingerprint at byte {i}"))?;
    }
    Ok(out)
}

/// Generates a fresh Ed25519 self-signed certificate in memory.
pub fn generate() -> io::Result<Identity> {
    let key_pair =
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).map_err(|e| io::Error::other(format!("rcgen key: {e}")))?;
    let mut params = rcgen::CertificateParams::new(vec!["regina.local".into()])
        .map_err(|e| io::Error::other(format!("rcgen params: {e}")))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "regina");
    let cert = params.self_signed(&key_pair).map_err(|e| io::Error::other(format!("rcgen cert: {e}")))?;
    let cert_der = cert.der().to_vec();
    let key_der = key_pair.serialize_der();
    let sha256 = cert_sha256_hex(&cert_der);
    Ok(Identity { cert_der, key_der, sha256 })
}

/// Loads `quic-cert.der` and `quic-key.der` from `state_dir`, generating and
/// persisting a new Ed25519 pair if either file is missing.
pub fn load_or_generate(state_dir: &Path) -> io::Result<Identity> {
    let cert_path = state_dir.join(CERT_FILE);
    let key_path = state_dir.join(KEY_FILE);
    if cert_path.exists() && key_path.exists() {
        let cert_der = std::fs::read(&cert_path)?;
        let key_der = std::fs::read(&key_path)?;
        if !cert_der.is_empty() && !key_der.is_empty() {
            let sha256 = cert_sha256_hex(&cert_der);
            return Ok(Identity { cert_der, key_der, sha256 });
        }
    }
    std::fs::create_dir_all(state_dir)?;
    let id = generate()?;
    crate::paths::write_atomic(&cert_path, &id.cert_der)?;
    crate::paths::write_atomic(&key_path, &id.key_der)?;
    Ok(id)
}

/// Builds a `quinn::ServerConfig` using the Ed25519 identity and ring TLS 1.3.
pub fn server_config(id: &Identity) -> io::Result<quinn::ServerConfig> {
    let provider = Arc::new(ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| io::Error::other(format!("rustls server versions: {e}")))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(id.cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_der.clone())),
        )
        .map_err(|e| io::Error::other(format!("rustls server cert: {e}")))?;
    tls.alpn_protocols = vec![super::ALPN.to_vec()];
    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .map_err(|e| io::Error::other(format!("quinn server crypto: {e}")))?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    cfg.transport_config(super::transport_config());
    Ok(cfg)
}

/// Builds a `quinn::ClientConfig` pinned to `expected_sha256` (no CA required).
pub fn client_config(expected_sha256: &str) -> io::Result<quinn::ClientConfig> {
    let verifier = PinnedCertVerifier::new(expected_sha256).map_err(io::Error::other)?;
    let provider = Arc::new(ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| io::Error::other(format!("rustls client versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    tls.alpn_protocols = vec![super::ALPN.to_vec()];
    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| io::Error::other(format!("quinn client crypto: {e}")))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    cfg.transport_config(super::transport_config());
    Ok(cfg)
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
        // Constant-time comparison of the 32-byte digest.
        let mut diff = 0u8;
        for (a, b) in actual.iter().zip(self.expected.iter()) {
            diff |= a ^ b;
        }
        if diff == 0 {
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
