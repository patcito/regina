//! Self-signed Ed25519 certificate persistence, the listeners' token check,
//! and (from regina-wire, shared with direct clients) the auth preamble and
//! SHA-256 fingerprint pinning.

use crate::api::DirectClient;
use rustls::crypto::ring;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub use regina_wire::auth::{AUTH_MAGIC, MAX_AUTH_TOKEN_LEN, MIN_AUTH_TOKEN_LEN, constant_time_eq};
pub use regina_wire::pin::{PinnedCertVerifier, cert_sha256_hex, parse_sha256_hex};
pub use regina_wire::quic::client_config;

pub const CERT_FILE: &str = "quic-cert.der";
pub const KEY_FILE: &str = "quic-key.der";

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

/// Writes the pre-RPC transport auth preamble: `b"REGINA-AUTH\n" + len (u32 LE) + token`.
pub async fn write_auth_preamble<W: AsyncWrite + Unpin>(w: &mut W, token: &str) -> io::Result<()> {
    w.write_all(&regina_wire::auth::preamble(token)?).await?;
    w.flush().await
}

/// Who may connect directly: the shared `quic_auth_token`, and clients with
/// their own key (`quic_clients`), which map to a name and what it may do.
pub struct Auth {
    shared: Option<Box<str>>,
    clients: Vec<(DirectClient, [u8; 32])>,
    /// Paired devices and pairing codes (`pairing.rs`), when the core keeps them.
    devices: Option<Arc<crate::pairing::Devices>>,
}

impl Auth {
    pub fn shared(token: &str) -> io::Result<Auth> {
        Ok(Auth { shared: Some(validate_auth_token(Some(token))?.into()), clients: Vec::new(), devices: None })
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
        Ok((Auth { shared, clients: keys, devices: None }, warnings))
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

impl Auth {
    /// Paired devices only: listeners for a core with no shared token and no
    /// `quic_clients`, once a device is paired.
    pub fn devices_only(devices: Arc<crate::pairing::Devices>) -> Auth {
        Auth { shared: None, clients: Vec::new(), devices: Some(devices) }
    }

    /// Also admits paired devices and pairing codes.
    pub fn with_devices(mut self, devices: Arc<crate::pairing::Devices>) -> Auth {
        self.devices = Some(devices);
        self
    }

    /// Every way a token can prove itself: the shared token, a `quic_clients`
    /// key, a paired device, a pairing code.
    pub fn check(&self, token: &[u8]) -> Option<crate::pairing::Verified> {
        use crate::pairing::Verified;
        match self.verify(token) {
            Some(Some(client)) => Some(Verified::Client(client)),
            Some(None) => Some(Verified::Shared),
            None => self.devices.as_ref().and_then(|d| d.verify(token)),
        }
    }

    /// Records on `conn` what its token proved.
    pub fn admit(&self, verified: crate::pairing::Verified, conn: &Arc<crate::wire::Conn>) {
        match &self.devices {
            Some(devices) => devices.admit(verified, conn),
            None => {
                if let crate::pairing::Verified::Client(client) = verified {
                    let _ = conn.client.set(client);
                }
            }
        }
    }
}

/// Reads and verifies the pre-RPC transport auth preamble directly from `r` without
/// buffering ahead into subsequent JSON-RPC / framed bytes. Returns the client
/// its key maps to (None for the shared token); a pairing code is refused here.
pub async fn read_and_verify_auth_preamble<R: AsyncRead + Unpin>(
    r: &mut R,
    auth: &Auth,
) -> io::Result<Option<DirectClient>> {
    use crate::pairing::Verified;
    match read_and_check_auth_preamble(r, auth).await? {
        Verified::Shared => Ok(None),
        Verified::Client(c) | Verified::Device(c) => Ok(Some(c)),
        Verified::Pairing(_) => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "a pairing code cannot connect here"))
        }
    }
}

/// [`read_and_verify_auth_preamble`], telling every kind of token apart.
pub async fn read_and_check_auth_preamble<R: AsyncRead + Unpin>(
    r: &mut R,
    auth: &Auth,
) -> io::Result<crate::pairing::Verified> {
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
    auth.check(&token_buf).ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "invalid REGINA-AUTH token"))
}

/// Persisted self-signed Ed25519 certificate and private key (DER-encoded).
#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub sha256: String,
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
