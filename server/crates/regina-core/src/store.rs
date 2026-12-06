//! State files: atomic writes (COMPAT S intro), the core's identity (S2), the
//! host id (A3) and the OS machine id.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Writes `<path>.tmp` (no symlink follow, mode 0600, fsync) and renames it over `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = tmp_path(path);
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = o.open(&tmp)?;
    // A failed write or rename (a full disk, an immutable target) leaves no
    // `.tmp` behind: it may hold a secret (config.toml's quic_auth_token).
    let done = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    let done = done.and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    regina_holder::random(&mut b);
    regina_proto::direct::hex(&b)
}

/// The OS machine id (Linux /etc/machine-id, macOS IOPlatformUUID, Windows MachineGuid).
pub fn os_machine_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(s) = std::fs::read_to_string(p) {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("ioreg").args(["-rd1", "-c", "IOPlatformExpertDevice"]).output().ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let line = s.lines().find(|l| l.contains("IOPlatformUUID"))?;
        line.split('"').nth(3).map(String::from)
    }
    #[cfg(windows)]
    {
        crate::platform::machine_guid()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// 24 lowercase hex: two cores with the same host id share loopback.
pub fn host_id() -> String {
    use sha2::Digest;
    #[cfg(target_os = "linux")]
    let identity = {
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let ns = std::fs::read_link("/proc/self/ns/net").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        format!("{}:{ns}", boot.trim())
    };
    #[cfg(not(target_os = "linux"))]
    let identity = os_machine_id().unwrap_or_default();
    let d = sha2::Sha256::digest(format!("regina-host:{identity}").as_bytes());
    regina_proto::direct::hex(&d[..12])
}

pub fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..n]).into_owned();
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "local".into())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Identity {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

/// The name a new core takes: the host's first label, cleaned (S2).
pub fn default_name() -> String {
    let h = hostname();
    let first = h.split('.').next().unwrap_or("");
    regina_proto::ids::clean_name(first).unwrap_or_else(|| "local".into())
}

/// What loading the identity found.
pub enum Loaded {
    Same(Identity),
    New(Identity),
    /// The disk came from another machine: forget its terminals.
    Cloned(Identity),
}

/// Loads `core.json`, creating it on first start. A corrupt file is an error
/// (identity is never silently replaced: pairings would break).
pub fn load_identity(state: &Path) -> std::io::Result<Loaded> {
    let path = state.join("core.json");
    let mid = os_machine_id();
    let fresh = |mid: Option<String>| Identity { id: random_hex(16), name: default_name(), machine_id: mid };
    let loaded = match std::fs::read(&path) {
        Ok(b) => {
            let mut id: Identity = match serde_json::from_slice(&b) {
                Ok(id) => id,
                Err(e) => {
                    // Set aside (Q-3): the core starts with a new identity.
                    let _ = std::fs::rename(&path, state.join("core.json.bad"));
                    crate::log(&format!("cannot read {}, set aside as core.json.bad: {e}", path.display()));
                    let fresh = fresh(mid);
                    write_atomic(&path, serde_json::to_string_pretty(&fresh).unwrap().as_bytes())?;
                    return Ok(Loaded::New(fresh));
                }
            };
            match (&id.machine_id, &mid) {
                (Some(saved), Some(now)) if saved != now => Loaded::Cloned(Identity { name: id.name.clone(), ..fresh(mid) }),
                (None, Some(_)) => {
                    id.machine_id = mid;
                    Loaded::New(id)
                }
                _ => Loaded::Same(id),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::New(fresh(mid)),
        Err(e) => return Err(e),
    };
    if let Loaded::New(id) | Loaded::Cloned(id) = &loaded {
        write_atomic(&path, serde_json::to_string_pretty(id).unwrap().as_bytes())?;
    }
    Ok(loaded)
}

/// Reads a JSON state file; a corrupt one is renamed `<name>.bad` and None
/// returned (the core starts without it). Missing is Ok(None).
pub fn read_json_or_quarantine<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            let _ = std::fs::rename(path, PathBuf::from(&bad));
            crate::log(&format!("cannot load {}, set aside as {}: {e}", path.display(), PathBuf::from(bad).display()));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    /// A rename that fails (the target is a folder with something in it)
    /// leaves the old target and no `.tmp` holding the new bytes.
    #[test]
    fn a_failed_atomic_write_leaves_no_tmp() {
        let d = std::env::temp_dir().join(format!("rgn-store-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("f.toml/inside")).unwrap();
        let p = d.join("f.toml");
        assert!(super::write_atomic(&p, b"quic_auth_token = \"secret\"").is_err());
        assert!(!d.join("f.toml.tmp").exists(), "no secret left behind");
        assert!(p.join("inside").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn atomic_write_is_private() {
        let d = std::env::temp_dir().join(format!("rgn-store-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("f.json");
        super::write_atomic(&p, b"{}").unwrap();
        super::write_atomic(&p, b"{\"a\":1}").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"{\"a\":1}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(super::host_id().len(), 24);
    }
}
