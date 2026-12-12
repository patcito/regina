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
/// Only a missing or empty file is created anew; a file that exists but
/// cannot be read (EACCES, EIO, ...) is an error, so a passing permission
/// problem never rotates the identity paired phones pin.
pub fn load_or_create(state: &Path) -> Result<Identity, String> {
    let (cp, kp) = (state.join("quic-cert.der"), state.join("quic-key.der"));
    let read = |p: &Path| -> Result<Option<Vec<u8>>, String> {
        match std::fs::read(p) {
            Ok(b) if b.is_empty() => Ok(None),
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e} (left as it is: a new certificate would break every pin)", p.display())),
        }
    };
    if let (Some(cert), Some(key)) = (read(&cp)?, read(&kp)?) {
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
    pub fn from_config(
        token: Option<&str>,
        entries: &[Result<(String, String, bool), String>],
        trusted: bool,
        log: &mut dyn FnMut(String),
    ) -> Keys {
        let token = token.filter(|t| token_ok(t)).map(|t| t.as_bytes().to_vec());
        let mut clients: Vec<Client> = Vec::new();
        if trusted {
            for (i, entry) in entries.iter().enumerate() {
                let (name, digest, ro) = match entry {
                    Ok(e) => e,
                    Err(why) => {
                        log(format!("quic_clients[{i}] {why}: left out"));
                        continue;
                    }
                };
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

/// Whether config.toml may grant named keys: owned by the running uid or root,
/// and not writable by group or others. Returns the reason to log when not.
pub fn config_trusted(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(md) = std::fs::metadata(path) else { return Ok(()) };
        let uid = unsafe { libc::getuid() };
        is_trusted_owner_and_mode(md.uid(), uid, md.mode())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(any(unix, test))]
fn is_trusted_owner_and_mode(file_uid: u32, running_uid: u32, mode: u32) -> Result<(), String> {
    if file_uid != running_uid && file_uid != 0 {
        return Err(format!(
            "ignoring quic_clients: config.toml is owned by uid {file_uid} (expected uid {running_uid} or root)"
        ));
    }
    if mode & 0o022 != 0 {
        return Err(format!(
            "ignoring quic_clients: config.toml is group/world-writable (mode {:04o})",
            mode & 0o777
        ));
    }
    Ok(())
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
            Ok(("laptop".to_string(), sha("named-token-0123456789"), false)),
            Ok(("".to_string(), sha("x"), false)),
            Ok(("laptop".to_string(), sha("other"), false)),
            Ok(("dash".to_string(), format!("sha256:{}", sha("reader-token-0123456789").to_uppercase()), true)),
            Ok(("bad".to_string(), "abc".to_string(), false)),
            Ok(("dup".to_string(), sha("named-token-0123456789"), false)),
            Err("has no token_sha256".to_string()),
        ];
        let k = Keys::from_config(Some("shared-token-0123456789"), &entries, true, &mut |l| logs.push(l));
        assert_eq!(k.clients.len(), 2);
        assert_eq!(logs.len(), 5, "{logs:?}");
        assert_eq!(logs[4], "quic_clients[6] has no token_sha256: left out");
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

    #[cfg(unix)]
    #[test]
    fn an_unreadable_certificate_is_an_error_not_a_new_identity() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root reads mode 000 files");
            return;
        }
        let dir = std::env::temp_dir().join(format!("rgn-cert-eacces-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = load_or_create(&dir).unwrap();
        let cert = dir.join("quic-cert.der");
        std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o000)).unwrap();
        let e = load_or_create(&dir).err().expect("EACCES is reported");
        assert!(e.contains("quic-cert.der"), "{e}");
        std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read(&cert).unwrap(), a.cert, "the certificate was not replaced");
        assert_eq!(load_or_create(&dir).unwrap().pin(), a.pin());
        // A missing or empty file is still created anew.
        std::fs::write(&cert, b"").unwrap();
        assert_ne!(load_or_create(&dir).unwrap().pin(), a.pin());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_trusted_owner_and_mode_rules() {
        // Owned by running uid with safe modes.
        assert_eq!(is_trusted_owner_and_mode(1000, 1000, 0o100600), Ok(()));
        assert_eq!(is_trusted_owner_and_mode(1000, 1000, 0o100640), Ok(()));
        assert_eq!(is_trusted_owner_and_mode(1000, 1000, 0o100644), Ok(()));

        // Owned by root (uid 0) with non-group/world-writable mode (e.g. root:reviewer 0640).
        assert_eq!(is_trusted_owner_and_mode(0, 1000, 0o100640), Ok(()));
        assert_eq!(is_trusted_owner_and_mode(0, 1000, 0o100600), Ok(()));
        assert_eq!(is_trusted_owner_and_mode(0, 1000, 0o100644), Ok(()));

        // Owned by root but group-writable or world-writable: rejected.
        for bad_mode in [0o100660, 0o100664, 0o100666, 0o100602] {
            let err = is_trusted_owner_and_mode(0, 1000, bad_mode).unwrap_err();
            assert!(err.contains("ignoring quic_clients"), "{err}");
            assert!(err.contains("writable"), "{err}");
        }

        // Owned by running uid but group/world-writable: rejected.
        for bad_mode in [0o100660, 0o100602] {
            let err = is_trusted_owner_and_mode(1000, 1000, bad_mode).unwrap_err();
            assert!(err.contains("ignoring quic_clients"), "{err}");
            assert!(err.contains("writable"), "{err}");
        }

        // Owned by a different non-root uid: rejected even with 0600/0640.
        let err = is_trusted_owner_and_mode(1001, 1000, 0o100640).unwrap_err();
        assert!(err.contains("ignoring quic_clients"), "{err}");
        assert!(err.contains("uid 1001"), "{err}");
        assert!(err.contains("uid 1000 or root"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn config_trusted_checks_file_permissions_on_disk() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rgn-cfg-trust-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, b"").unwrap();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(config_trusted(&cfg), Ok(()));
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o660)).unwrap();
        let err = config_trusted(&cfg).unwrap_err();
        assert!(err.contains("0660"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
