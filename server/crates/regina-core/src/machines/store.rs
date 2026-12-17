//! Unified host/machine store: machines.json and peers.json (COMPAT M1, M6, S6).
//!
//! `machines.json` is the single host store owned by `regina-core` and shared
//! by `rgn` and the desktop app. Because paired hosts carry per-machine bearer
//! tokens (`quic_token`), writes are always atomic (`write_atomic`: mode `0600`
//! on Unix, `O_NOFOLLOW`, fsync, rename), `Debug` redacts tokens, and `api()`
//! never exposes tokens over RPC.

use regina_proto::direct::{normalize_pin, token_ok};
use regina_proto::ids;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// One added machine or paired host, as `machines.json` keeps it.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MachineRec {
    pub name: String,
    /// The ssh target, or the `via` command. Empty for QUIC-only paired hosts.
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub via: bool,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub session: Option<String>,
    /// The remote core's id: the routing key.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub keeps_running_after_logout: Option<bool>,
    #[serde(default)]
    pub logout_linger_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_cert_sha256: Option<String>,
    /// Per-machine bearer token (for paired hosts). NEVER shown in `Debug` or RPC replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_token: Option<String>,
    /// All QUIC candidate `host:port` addresses from a pairing link (best first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quic_addrs: Vec<String>,
    /// Primary TLS-over-TCP fallback `host:port`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_addr: Option<String>,
    /// All TLS-over-TCP candidate `host:port` addresses (best first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp_addrs: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Never prints `quic_token`.
impl std::fmt::Debug for MachineRec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachineRec")
            .field("name", &self.name)
            .field("target", &self.target)
            .field("via", &self.via)
            .field("temporary", &self.temporary)
            .field("session", &self.session)
            .field("id", &self.id)
            .field("host", &self.host)
            .field("version", &self.version)
            .field("keeps_running_after_logout", &self.keeps_running_after_logout)
            .field("logout_linger_user", &self.logout_linger_user)
            .field("quic_addr", &self.quic_addr)
            .field("quic_cert_sha256", &self.quic_cert_sha256)
            .field("quic_token", &self.quic_token.as_ref().map(|t| format!("<{} bytes>", t.len())))
            .field("quic_addrs", &self.quic_addrs)
            .field("tcp_addr", &self.tcp_addr)
            .field("tcp_addrs", &self.tcp_addrs)
            .finish()
    }
}

impl MachineRec {
    /// JSON representation returned over RPC (`machine.list`, `machine.add`,
    /// `machine.rename`). Always strips `quic_token` so secrets never leak.
    pub fn api(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("quic_token");
            o.remove("token");
            for k in ["session", "host", "version", "keeps_running_after_logout", "logout_linger_user"] {
                o.entry(k).or_insert(Value::Null);
            }
        }
        v
    }

    /// All QUIC `host:port` candidates, primary first, deduplicated.
    pub fn all_quic_addrs(&self) -> Vec<String> {
        dedup_addrs(self.quic_addr.as_deref(), &self.quic_addrs)
    }

    /// All TLS-over-TCP `host:port` candidates, primary first, deduplicated.
    pub fn all_tcp_addrs(&self) -> Vec<String> {
        dedup_addrs(self.tcp_addr.as_deref(), &self.tcp_addrs)
    }
}

fn dedup_addrs(primary: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for a in primary.into_iter().chain(extra.iter().map(String::as_str)) {
        let a = a.trim();
        if !a.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(a)) {
            out.push(a.to_string());
        }
    }
    out
}

pub fn load(state: &Path) -> Vec<MachineRec> {
    let mut list = crate::store::read_json_or_quarantine::<Vec<MachineRec>>(&state.join("machines.json")).unwrap_or_default();
    // If a legacy hosts.json sits in the state directory, fold it in once without data loss.
    let legacy = state.join("hosts.json");
    if legacy.is_file()
        && let Ok(text) = std::fs::read_to_string(&legacy)
        && merge_legacy_hosts(&mut list, &text, None) > 0
    {
        save(state, &list);
    }
    list
}

pub fn save(state: &Path, list: &[MachineRec]) {
    let keep: Vec<&MachineRec> = list.iter().filter(|m| !m.temporary).collect();
    let bytes = serde_json::to_vec_pretty(&keep).unwrap();
    let _ = crate::store::write_atomic(&state.join("machines.json"), &bytes);
}

// ---------------------------------------------------------------- legacy hosts.json migration

#[derive(Deserialize)]
struct LegacyHostsFile {
    #[serde(default)]
    hosts: Vec<LegacyHostEntry>,
}

#[derive(Deserialize)]
struct LegacyHostEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    cert_sha256: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    tcp_address: String,
    #[serde(default)]
    quic_candidates: Vec<String>,
    #[serde(default)]
    tcp_candidates: Vec<String>,
    #[serde(default)]
    core_id: String,
    #[serde(default)]
    local_socket: String,
    #[serde(default)]
    ssh_target: String,
    #[serde(default)]
    ssh_via: bool,
    #[serde(default)]
    ssh_session: String,
}

#[derive(Deserialize)]
struct LegacyHostSecret {
    #[serde(default)]
    token: String,
    #[serde(default)]
    cert: String,
}

fn format_host_port(host: &str, port: u16) -> Option<String> {
    let host = host.trim();
    if host.is_empty() || port == 0 {
        return None;
    }
    if host.contains(':') && !host.starts_with('[') {
        Some(format!("[{host}]:{port}"))
    } else {
        Some(format!("{host}:{port}"))
    }
}

fn unique_machine_name(existing: &[MachineRec], preferred: &str) -> String {
    let base = ids::clean_name(preferred).unwrap_or_else(|| "host".into());
    let mut candidate = base.clone();
    let mut i = 2u32;
    while existing.iter().any(|m| m.name == candidate) {
        candidate = format!("{base}-{i}");
        i += 1;
    }
    candidate
}

/// Merges entries from an app `hosts.json` (and optional separate `secrets_json`
/// map `{ "<host_id>": { "token": "...", "cert": "..." } }`) into `existing`
/// without duplicates or data loss. Returns the number of entries added or enriched.
pub fn merge_legacy_hosts(existing: &mut Vec<MachineRec>, hosts_json: &str, secrets_json: Option<&str>) -> usize {
    let Ok(parsed) = serde_json::from_str::<LegacyHostsFile>(hosts_json) else {
        return 0;
    };
    let secrets: BTreeMap<String, LegacyHostSecret> = secrets_json
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    let mut changed = 0usize;
    for h in parsed.hosts {
        // Local-socket-only entries represent this machine's own core, not a remote machine.
        if !h.local_socket.trim().is_empty() && h.address.trim().is_empty() && h.ssh_target.trim().is_empty() {
            continue;
        }
        let secret = secrets.get(&h.id);
        let raw_cert = if !h.cert_sha256.trim().is_empty() {
            h.cert_sha256.trim()
        } else {
            secret.map(|s| s.cert.trim()).unwrap_or("")
        };
        let raw_token = if !h.token.trim().is_empty() {
            h.token.trim()
        } else {
            secret.map(|s| s.token.trim()).unwrap_or("")
        };

        let pin = normalize_pin(raw_cert);
        let tok = (!raw_token.is_empty() && token_ok(raw_token)).then(|| raw_token.to_string());
        let primary_quic = format_host_port(&h.address, h.port);
        let quic_addrs = dedup_addrs(primary_quic.as_deref(), &h.quic_candidates);
        let quic_addr = quic_addrs.first().cloned();
        let tcp_primary = (!h.tcp_address.trim().is_empty()).then(|| h.tcp_address.trim().to_string());
        let tcp_addrs = dedup_addrs(tcp_primary.as_deref(), &h.tcp_candidates);
        let tcp_addr = tcp_addrs.first().cloned();
        let ssh_target = h.ssh_target.trim().to_string();
        let session = (!h.ssh_session.trim().is_empty()).then(|| h.ssh_session.trim().to_string());
        let core_id = h.core_id.trim().to_string();

        // Must have at least one usable route (SSH/via or QUIC/TCP with pin).
        let has_direct = (quic_addr.is_some() || tcp_addr.is_some()) && pin.is_some();
        if ssh_target.is_empty() && !has_direct {
            continue;
        }

        // Match existing machine by core_id, quic_addr, or ssh target.
        let matched = existing.iter().position(|m| {
            (!core_id.is_empty() && !m.id.is_empty() && m.id == core_id)
                || (quic_addr.as_deref().is_some_and(|qa| {
                    m.all_quic_addrs().iter().any(|existing_qa| existing_qa.eq_ignore_ascii_case(qa))
                }))
                || (!ssh_target.is_empty() && !m.target.is_empty() && m.target == ssh_target && m.via == h.ssh_via && m.session == session)
        });

        if let Some(idx) = matched {
            let m = &mut existing[idx];
            let before = m.clone();
            if m.id.is_empty() && !core_id.is_empty() {
                m.id = core_id;
            }
            if m.target.is_empty() && !ssh_target.is_empty() {
                m.target = ssh_target;
                m.via = h.ssh_via;
                m.session = session;
            }
            if m.quic_addr.is_none() && quic_addr.is_some() {
                m.quic_addr = quic_addr;
            }
            if m.quic_addrs.is_empty() && !quic_addrs.is_empty() {
                m.quic_addrs = quic_addrs;
            }
            if m.tcp_addr.is_none() && tcp_addr.is_some() {
                m.tcp_addr = tcp_addr;
            }
            if m.tcp_addrs.is_empty() && !tcp_addrs.is_empty() {
                m.tcp_addrs = tcp_addrs;
            }
            if m.quic_cert_sha256.is_none() && pin.is_some() {
                m.quic_cert_sha256 = pin;
            }
            if m.quic_token.is_none() && tok.is_some() {
                m.quic_token = tok;
            }
            if *m != before {
                changed += 1;
            }
            continue;
        }

        let preferred_name = if !h.name.trim().is_empty() {
            h.name.trim()
        } else if !h.address.trim().is_empty() {
            h.address.trim()
        } else {
            &ssh_target
        };
        let name = unique_machine_name(existing, preferred_name);
        existing.push(MachineRec {
            name,
            target: ssh_target,
            via: h.ssh_via,
            temporary: false,
            session,
            id: core_id,
            host: (!h.name.trim().is_empty()).then(|| h.name.trim().to_string()),
            quic_addr,
            quic_cert_sha256: pin,
            quic_token: tok,
            quic_addrs,
            tcp_addr,
            tcp_addrs,
            ..Default::default()
        });
        changed += 1;
    }
    changed
}

/// A core that dialed in (peers.json).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PeerRec {
    pub name: String,
    #[serde(default)]
    pub calls_me: Option<String>,
    #[serde(default)]
    pub outbox: Vec<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub fn load_peers(state: &Path) -> BTreeMap<String, PeerRec> {
    crate::store::read_json_or_quarantine(&state.join("peers.json")).unwrap_or_default()
}

pub fn save_peers(state: &Path, peers: &BTreeMap<String, PeerRec>) {
    let _ = crate::store::write_atomic(&state.join("peers.json"), &serde_json::to_vec(peers).unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SAMPLE_TOKEN: &str = "super-secret-bearer-token-0123456789";

    #[test]
    fn reads_the_fixture() {
        let text = include_str!("../../../../../docs/rewrite/fixtures/state/machines.json");
        let list: Vec<MachineRec> = serde_json::from_str(text).unwrap();
        assert_eq!(list[0].name, "box");
        assert!(!list[0].via);
        let back: Vec<MachineRec> = serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
        assert_eq!(back, list);
        assert_eq!(list[0].api()["session"], Value::Null);
    }

    #[test]
    fn debug_and_api_never_leak_quic_token() {
        let rec = MachineRec {
            name: "louisxivbien".into(),
            quic_addr: Some("192.168.0.7:4433".into()),
            quic_cert_sha256: Some(SAMPLE_PIN.into()),
            quic_token: Some(SAMPLE_TOKEN.into()),
            ..Default::default()
        };
        let dbg = format!("{rec:?}");
        assert!(!dbg.contains(SAMPLE_TOKEN), "Debug leaked token: {dbg}");
        assert!(dbg.contains("<36 bytes>"), "Debug should redact length: {dbg}");

        let api = rec.api();
        let api_str = api.to_string();
        assert!(!api_str.contains(SAMPLE_TOKEN), "api() leaked token: {api_str}");
        assert!(api.get("quic_token").is_none());
        assert_eq!(api["quic_addr"], "192.168.0.7:4433");
    }

    #[test]
    fn save_is_atomic_and_0600_on_unix() {
        let dir = std::env::temp_dir().join(format!("rgn-machines-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let list = vec![MachineRec {
            name: "louisxivbien".into(),
            id: "core-louis".into(),
            quic_addr: Some("192.168.0.7:4433".into()),
            quic_cert_sha256: Some(SAMPLE_PIN.into()),
            quic_token: Some(SAMPLE_TOKEN.into()),
            ..Default::default()
        }];
        save(&dir, &list);

        let path = dir.join("machines.json");
        assert!(path.is_file());
        assert!(!dir.join("machines.json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "machines.json must be 0600");
        }
        let reloaded = load(&dir);
        assert_eq!(reloaded, list);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_hosts_json_and_merges_without_duplicates() {
        let mut existing = vec![
            MachineRec {
                name: "vm-ft".into(),
                target: "pe@vm-ft".into(),
                id: "core-vm-ft".into(),
                ..Default::default()
            },
            MachineRec {
                name: "vm-0xbow".into(),
                target: "pe@vm-0xbow".into(),
                id: "core-0xbow".into(),
                ..Default::default()
            },
        ];

        let hosts_json = serde_json::json!({
            "version": 1,
            "hosts": [
                {
                    "id": "h1",
                    "name": "This computer",
                    "local_socket": "/run/user/1000/regina-core/default.sock"
                },
                {
                    "id": "h2",
                    "name": "louisxivbien",
                    "address": "192.168.0.7",
                    "port": 4433,
                    "quic_candidates": ["192.168.0.7:4433", "100.64.0.7:4433"],
                    "tcp_address": "192.168.0.7:4434",
                    "core_id": "core-louis"
                },
                {
                    "id": "h3",
                    "name": "vm-ft",
                    "address": "10.0.0.5",
                    "port": 4433,
                    "core_id": "core-vm-ft",
                    "ssh_target": "pe@vm-ft"
                }
            ]
        })
        .to_string();

        let secrets_json = serde_json::json!({
            "h2": { "token": SAMPLE_TOKEN, "cert": SAMPLE_PIN },
            "h3": { "token": "vm-ft-token-0123456789abcdef", "cert": SAMPLE_PIN }
        })
        .to_string();

        let n = merge_legacy_hosts(&mut existing, &hosts_json, Some(&secrets_json));
        assert_eq!(n, 2, "one added (louisxivbien), one enriched (vm-ft)");
        assert_eq!(existing.len(), 3, "no duplicates and local socket skipped");

        // vm-ft enriched with QUIC credentials while preserving SSH target
        assert_eq!(existing[0].name, "vm-ft");
        assert_eq!(existing[0].target, "pe@vm-ft");
        assert_eq!(existing[0].quic_addr.as_deref(), Some("10.0.0.5:4433"));
        assert_eq!(existing[0].quic_token.as_deref(), Some("vm-ft-token-0123456789abcdef"));

        // vm-0xbow untouched
        assert_eq!(existing[1].name, "vm-0xbow");

        // louisxivbien added with full QUIC/TCP + token
        assert_eq!(existing[2].name, "louisxivbien");
        assert_eq!(existing[2].target, "");
        assert_eq!(existing[2].id, "core-louis");
        assert_eq!(existing[2].quic_addr.as_deref(), Some("192.168.0.7:4433"));
        assert_eq!(existing[2].all_quic_addrs(), vec!["192.168.0.7:4433", "100.64.0.7:4433"]);
        assert_eq!(existing[2].tcp_addr.as_deref(), Some("192.168.0.7:4434"));
        assert_eq!(existing[2].quic_cert_sha256.as_deref(), Some(SAMPLE_PIN));
        assert_eq!(existing[2].quic_token.as_deref(), Some(SAMPLE_TOKEN));

        // Running migration a second time is idempotent
        assert_eq!(merge_legacy_hosts(&mut existing, &hosts_json, Some(&secrets_json)), 0);
        assert_eq!(existing.len(), 3);
    }
}
