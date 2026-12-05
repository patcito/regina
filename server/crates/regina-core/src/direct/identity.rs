//! The TLS identity both direct transports present (COMPAT D2) and the keys
//! that may connect (D4, D8).

use regina_proto::direct::{ct_eq, hex, normalize_pin, token_ok, unhex};
use sha2::Digest;
use std::path::Path;

/// A self-signed Ed25519 certificate and its PKCS#8 key, both DER.
pub struct Identity {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

impl Identity {
    /// Lowercase hex SHA-256 of the certificate: the pin clients keep.
    pub fn pin(&self) -> String {
        hex(&sha2::Sha256::digest(&self.cert))
    }
}

fn generate() -> Result<Identity, String> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).map_err(|e| e.to_string())?;
    let key = pkcs8.as_ref().to_vec();
    let der = rustls::pki_types::PrivatePkcs8KeyDer::from(key.clone());
    let kp = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&der, &rcgen::PKCS_ED25519).map_err(|e| e.to_string())?;
    let mut params = rcgen::CertificateParams::new(vec!["regina.local".to_string()]).map_err(|e| e.to_string())?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "regina");
    params.distinguished_name = dn;
    params.not_before = rcgen::date_time_ymd(1975, 1, 1);
    params.not_after = rcgen::date_time_ymd(4096, 1, 1);
    params.is_ca = rcgen::IsCa::NoCa;
    let cert = params.self_signed(&kp).map_err(|e| e.to_string())?;
    Ok(Identity { cert: cert.der().to_vec(), key })
}

/// Loads `quic-cert.der` / `quic-key.der`, creating them the first time
/// (never replaced while both exist: a new certificate breaks every pin).
pub fn load_or_create(state: &Path) -> Result<Identity, String> {
    let (cp, kp) = (state.join("quic-cert.der"), state.join("quic-key.der"));
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cp), std::fs::read(&kp))
        && !cert.is_empty()
        && !key.is_empty()
    {
        return Ok(Identity { cert, key });
    }
    let id = generate()?;
    crate::store::write_atomic(&kp, &id.key).map_err(|e| format!("{}: {e}", kp.display()))?;
    crate::store::write_atomic(&cp, &id.cert).map_err(|e| format!("{}: {e}", cp.display()))?;
    Ok(id)
}

/// A named key from `quic_clients`.
#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub name: String,
    pub digest: Vec<u8>,
    pub read_only: bool,
}

/// Who may connect: the shared token and the named keys.
#[derive(Default)]
pub struct Keys {
    pub token: Option<Vec<u8>>,
    pub clients: Vec<Client>,
}

/// Who a token belongs to.
#[derive(Debug, PartialEq)]
pub enum Who {
    Shared,
    Named { name: String, read_only: bool },
}

impl Keys {
    /// Builds the key set from the config, logging every entry left out (D8).
    /// `trusted` is false when config.toml may be changed by others.
    pub fn from_config(token: Option<&str>, entries: &[(String, String, bool)], trusted: bool, log: &mut dyn FnMut(String)) -> Keys {
        let token = token.filter(|t| token_ok(t)).map(|t| t.as_bytes().to_vec());
        let mut clients: Vec<Client> = Vec::new();
        if trusted {
            for (i, (name, digest, ro)) in entries.iter().enumerate() {
                let why = if name.is_empty() {
                    Some("has an empty name".to_string())
                } else if clients.iter().any(|c| &c.name == name) {
                    Some(format!("repeats the name {name:?}"))
                } else {
                    match normalize_pin(digest).and_then(|h| unhex(&h)) {
                        None => Some("has a token_sha256 that is not 64 hex digits".to_string()),
                        Some(d) if clients.iter().any(|c| c.digest == d) => Some("repeats another entry's token_sha256".to_string()),
                        Some(d) => {
                            clients.push(Client { name: name.clone(), digest: d, read_only: *ro });
                            None
                        }
                    }
                };
                if let Some(why) = why {
                    log(format!("quic_clients[{i}] {why}: left out"));
                }
            }
        }
        Keys { token, clients }
    }

    pub fn any(&self) -> bool {
        self.token.is_some() || !self.clients.is_empty()
    }

    /// Checks a presented token (constant time; a named key wins).
    pub fn check(&self, presented: &[u8]) -> Option<Who> {
        let d = sha2::Sha256::digest(presented);
        let mut found = None;
        for c in &self.clients {
            if ct_eq(&c.digest, &d) && found.is_none() {
                found = Some(Who::Named { name: c.name.clone(), read_only: c.read_only });
            }
        }
        let shared = self.token.as_ref().is_some_and(|t| ct_eq(t, presented));
        found.or(shared.then_some(Who::Shared))
    }
}

/// Whether config.toml may grant named keys: owned by us, not writable by
/// group or others. Returns the reason to log when not.
pub fn config_trusted(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(md) = std::fs::metadata(path) else { return Ok(()) };
        let uid = unsafe { libc::getuid() };
        if md.uid() != uid {
            return Err(format!("ignoring quic_clients: config.toml is owned by uid {}", md.uid()));
        }
        if md.mode() & 0o022 != 0 {
            return Err(format!("ignoring quic_clients: config.toml is writable by others (mode {:o})", md.mode() & 0o777));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(s: &str) -> String {
        hex(&sha2::Sha256::digest(s.as_bytes()))
    }

    #[test]
    fn keys_validate_and_match() {
        let mut logs = Vec::new();
        let entries = vec![
            ("laptop".to_string(), sha("named-token-0123456789"), false),
            ("".to_string(), sha("x"), false),
            ("laptop".to_string(), sha("other"), false),
            ("dash".to_string(), format!("sha256:{}", sha("reader-token-0123456789").to_uppercase()), true),
            ("bad".to_string(), "abc".to_string(), false),
            ("dup".to_string(), sha("named-token-0123456789"), false),
        ];
        let k = Keys::from_config(Some("shared-token-0123456789"), &entries, true, &mut |l| logs.push(l));
        assert_eq!(k.clients.len(), 2);
        assert_eq!(logs.len(), 4, "{logs:?}");
        assert!(logs[0].starts_with("quic_clients[1] ") && logs[0].ends_with(": left out"));
        assert_eq!(k.check(b"named-token-0123456789"), Some(Who::Named { name: "laptop".into(), read_only: false }));
        assert_eq!(k.check(b"reader-token-0123456789"), Some(Who::Named { name: "dash".into(), read_only: true }));
        assert_eq!(k.check(b"shared-token-0123456789"), Some(Who::Shared));
        assert_eq!(k.check(b"wrong"), None);
        let k = Keys::from_config(Some("short"), &entries, false, &mut |_| {});
        assert!(!k.any(), "a short token and an untrusted config grant nothing");
    }

    #[test]
    fn certificate_properties() {
        let dir = std::env::temp_dir().join(format!("rgn-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = load_or_create(&dir).unwrap();
        // Ed25519 subject key (OID 1.3.101.112), the name, the CN.
        assert!(a.cert.windows(5).any(|w| w == [0x06, 0x03, 0x2b, 0x65, 0x70]));
        assert!(a.cert.windows(12).any(|w| w == b"regina.local"));
        assert_eq!(a.pin().len(), 64);
        let b = load_or_create(&dir).unwrap();
        assert_eq!(a.pin(), b.pin(), "reused, never regenerated");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in ["quic-cert.der", "quic-key.der"] {
                assert_eq!(std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
