//! Unified host store bridge: reads, writes, merges, and reconciles
//! `regina-core`'s `<state>/regina-core/<session>/machines.json` so the desktop
//! app (`regina-app` + UI) and the `rgn` CLI share ONE host store.
//!
//! Security:
//! - Bearer tokens (`quic_token`) are NEVER shown in `Debug` or error messages.
//! - Direct disk writes are always atomic (temp file with `create_new` + mode
//!   `0600` on Unix, `sync_all`, rename; `.tmp` removed on error).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::model::HostConfig;
use crate::pairing;

/// One entry in `regina-core`'s `machines.json`. Unknown fields are preserved
/// in `extra` so round-trips never drop server metadata.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CoreMachineRec {
    pub name: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub via: bool,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub session: Option<String>,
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
    /// Per-machine bearer token. NEVER printed in `Debug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_token: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quic_addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp_addrs: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Never prints `quic_token`.
impl std::fmt::Debug for CoreMachineRec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreMachineRec")
            .field("name", &self.name)
            .field("target", &self.target)
            .field("via", &self.via)
            .field("temporary", &self.temporary)
            .field("session", &self.session)
            .field("id", &self.id)
            .field("host", &self.host)
            .field("version", &self.version)
            .field("quic_addr", &self.quic_addr)
            .field("quic_cert_sha256", &self.quic_cert_sha256)
            .field("quic_token", &self.quic_token.as_ref().map(|t| format!("<{} bytes>", t.len())))
            .field("quic_addrs", &self.quic_addrs)
            .field("tcp_addr", &self.tcp_addr)
            .field("tcp_addrs", &self.tcp_addrs)
            .finish()
    }
}

impl CoreMachineRec {
    pub fn all_quic_addrs(&self) -> Vec<String> {
        dedup_addrs(self.quic_addr.as_deref(), &self.quic_addrs)
    }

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

/// The unified host store file inside `regina-core`'s state directory.
pub fn store_path(state_dir: &Path) -> PathBuf {
    state_dir.join("machines.json")
}

/// Reads `machines.json`. Missing file returns `Ok(vec![])`.
pub fn read_store(path: &Path) -> Result<Vec<CoreMachineRec>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Vec<CoreMachineRec>>(&bytes)
            .map_err(|_| "cannot parse regina-core machines.json".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes `machines.json` atomically with mode `0600` on Unix (`create_new`
/// avoids following symlinks, `sync_all` flushes before `rename`, and `.tmp`
/// is removed on any error so tokens are never left behind).
pub fn write_store_atomic(path: &Path, list: &[CoreMachineRec]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent);
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let keep: Vec<&CoreMachineRec> = list.iter().filter(|m| !m.temporary).collect();
    let bytes = serde_json::to_vec_pretty(&keep).map_err(|_| "cannot serialize machines.json".to_string())?;

    let mut tmp_os = path.as_os_str().to_owned();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let _ = std::fs::remove_file(&tmp);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
    let done = f.write_all(&bytes).and_then(|()| f.sync_all());
    drop(f);
    let done = done.and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", path.display()));
    }
    Ok(())
}

/// Returns `(mtime, len)` for cheap change detection.
pub fn file_stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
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

/// Cleans a host display name into a valid `regina-core` machine name.
pub fn clean_machine_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
            out.push(c);
            prev_dash = false;
        } else if (c == '-' || c.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() { "host".to_string() } else { trimmed }
}

fn unique_machine_name(existing: &[CoreMachineRec], preferred: &str) -> String {
    let base = clean_machine_name(preferred);
    let mut candidate = base.clone();
    let mut i = 2u32;
    while existing.iter().any(|m| m.name == candidate) {
        candidate = format!("{base}-{i}");
        i += 1;
    }
    candidate
}

fn matches_host_and_rec(h: &HostConfig, m: &CoreMachineRec) -> bool {
    if !h.core_id.is_empty() && !m.id.is_empty() && h.core_id == m.id {
        return true;
    }
    if let Some(hp) = format_host_port(&h.address, h.port) {
        if m.all_quic_addrs().iter().any(|qa| qa.eq_ignore_ascii_case(&hp)) {
            return true;
        }
    }
    if !h.ssh_target.trim().is_empty()
        && !m.target.trim().is_empty()
        && h.ssh_target.trim() == m.target.trim()
        && h.ssh_via == m.via
        && h.ssh_session.trim() == m.session.as_deref().unwrap_or("").trim()
    {
        return true;
    }
    false
}

/// Converts a remote `HostConfig` into a `CoreMachineRec`, optionally preserving
/// server-learned fields from `existing`. Returns `None` for local-socket hosts.
pub fn host_to_core_machine(host: &HostConfig, existing: Option<&CoreMachineRec>) -> Option<CoreMachineRec> {
    let is_local_only = !host.local_socket.trim().is_empty() && !host.has_direct() && host.ssh_target.trim().is_empty();
    if is_local_only {
        return None;
    }
    let primary_quic = format_host_port(&host.address, host.port);
    let quic_addrs = dedup_addrs(primary_quic.as_deref(), &host.quic_candidates);
    let quic_addr = quic_addrs.first().cloned();
    let tcp_primary = (!host.tcp_address.trim().is_empty()).then(|| host.tcp_address.trim().to_string());
    let tcp_addrs = dedup_addrs(tcp_primary.as_deref(), &host.tcp_candidates);
    let tcp_addr = tcp_addrs.first().cloned();
    let pin = pairing::normalize_fingerprint(&host.cert_sha256).ok().filter(|p| !p.is_empty());
    let tok = (!host.token.trim().is_empty()).then(|| host.token.trim().to_string());
    let ssh_target = host.ssh_target.trim().to_string();
    let session = (!host.ssh_session.trim().is_empty()).then(|| host.ssh_session.trim().to_string());

    if ssh_target.is_empty() && ((quic_addr.is_none() && tcp_addr.is_none()) || pin.is_none()) {
        return None;
    }

    let mut rec = existing.cloned().unwrap_or_default();
    if rec.name.is_empty() {
        rec.name = clean_machine_name(if !host.name.trim().is_empty() {
            &host.name
        } else if !host.address.trim().is_empty() {
            &host.address
        } else {
            &ssh_target
        });
    }
    if !ssh_target.is_empty() {
        rec.target = ssh_target;
        rec.via = host.ssh_via;
        rec.session = session;
    }
    if !host.core_id.trim().is_empty() {
        rec.id = host.core_id.trim().to_string();
    }
    if existing.is_none() && !host.name.trim().is_empty() {
        rec.host = Some(host.name.trim().to_string());
    }
    if quic_addr.is_some() {
        rec.quic_addr = quic_addr;
        rec.quic_addrs = quic_addrs;
    }
    if tcp_addr.is_some() {
        rec.tcp_addr = tcp_addr;
        rec.tcp_addrs = tcp_addrs;
    }
    if pin.is_some() {
        rec.quic_cert_sha256 = pin;
    }
    if tok.is_some() {
        rec.quic_token = tok;
    }
    Some(rec)
}

/// Converts a `CoreMachineRec` from `regina-core` into an app `HostConfig`.
pub fn core_machine_to_host(rec: &CoreMachineRec, id: String) -> Option<HostConfig> {
    let quic_addrs = rec.all_quic_addrs();
    let tcp_addrs = rec.all_tcp_addrs();
    let (address, port) = quic_addrs
        .first()
        .and_then(|hp| pairing::split_host_port(hp).ok())
        .map(|(h, p)| (h, p.unwrap_or(0)))
        .unwrap_or_default();
    let pin = rec
        .quic_cert_sha256
        .as_deref()
        .and_then(|p| pairing::normalize_fingerprint(p).ok())
        .unwrap_or_default();
    let token = rec.quic_token.clone().unwrap_or_default();
    let ssh_target = rec.target.trim().to_string();

    let has_direct = !address.is_empty() && port > 0 && !pin.is_empty() && !token.is_empty();
    if !has_direct && ssh_target.is_empty() {
        return None;
    }

    let (address, port, cert_sha256, token, tcp_address, quic_candidates, tcp_candidates) = if has_direct {
        (
            address,
            port,
            pin,
            token,
            tcp_addrs.first().cloned().unwrap_or_default(),
            quic_addrs,
            tcp_addrs,
        )
    } else {
        (String::new(), 0, String::new(), String::new(), String::new(), Vec::new(), Vec::new())
    };

    Some(HostConfig {
        id,
        name: if !rec.name.trim().is_empty() {
            rec.name.trim().to_string()
        } else {
            rec.host.clone().unwrap_or_else(|| ssh_target.clone())
        },
        address,
        port,
        cert_sha256,
        token,
        tcp_address,
        quic_candidates,
        tcp_candidates,
        last_good: None,
        core_id: rec.id.clone(),
        local_socket: String::new(),
        ssh_target,
        ssh_via: rec.via,
        ssh_session: rec.session.clone().unwrap_or_default(),
    })
}

/// Migrates/merges remote hosts from the app's `HostConfig` list into
/// `regina-core`'s `machines.json` list without duplicates or data loss.
pub fn merge_app_hosts_into_core(mut existing: Vec<CoreMachineRec>, app_hosts: &[HostConfig]) -> (Vec<CoreMachineRec>, bool) {
    let mut changed = false;
    for h in app_hosts {
        if !h.local_socket.trim().is_empty() && !h.has_direct() && h.ssh_target.trim().is_empty() {
            continue;
        }
        if let Some(pos) = existing.iter().position(|m| matches_host_and_rec(h, m)) {
            if let Some(updated) = host_to_core_machine(h, Some(&existing[pos])) {
                if updated != existing[pos] {
                    existing[pos] = updated;
                    changed = true;
                }
            }
        } else if let Some(mut rec) = host_to_core_machine(h, None) {
            rec.name = unique_machine_name(&existing, &rec.name);
            existing.push(rec);
            changed = true;
        }
    }
    (existing, changed)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub changed: bool,
    pub added_ids: Vec<String>,
    pub updated_ids: Vec<String>,
    pub removed_ids: Vec<String>,
}

/// Reconciles `app_hosts` (in `AppCore`) against `regina-core`'s `machines.json`:
/// - Local-socket hosts (`"This computer"`) are kept untouched.
/// - Remote hosts present in `core_machines` are added or updated while
///   preserving existing `HostId`s and `last_good`.
/// - Remote hosts removed from `core_machines` are removed from `app_hosts`.
pub fn reconcile_app_hosts_from_core(
    app_hosts: &mut Vec<HostConfig>,
    next_id: &mut u64,
    core_machines: &[CoreMachineRec],
) -> ReconcileReport {
    let mut report = ReconcileReport::default();
    let mut kept_indices = vec![false; app_hosts.len()];

    // Always keep local-socket hosts untouched.
    for (i, h) in app_hosts.iter().enumerate() {
        if !h.local_socket.trim().is_empty() {
            kept_indices[i] = true;
        }
    }

    let mut to_add = Vec::new();
    for rec in core_machines {
        if let Some(pos) = app_hosts
            .iter()
            .enumerate()
            .position(|(i, h)| !kept_indices[i] && (matches_host_and_rec(h, rec) || (!rec.name.is_empty() && h.name == rec.name)))
        {
            kept_indices[pos] = true;
            let existing_id = app_hosts[pos].id.clone();
            let last_good = app_hosts[pos].last_good.clone();
            if let Some(mut mapped) = core_machine_to_host(rec, existing_id.clone()) {
                mapped.last_good = last_good;
                if app_hosts[pos] != mapped {
                    app_hosts[pos] = mapped;
                    report.updated_ids.push(existing_id);
                    report.changed = true;
                }
            }
        } else {
            let id = format!("h{}", *next_id);
            if let Some(mapped) = core_machine_to_host(rec, id.clone()) {
                *next_id += 1;
                report.added_ids.push(id);
                report.changed = true;
                to_add.push(mapped);
            }
        }
    }

    // Remove remote hosts no longer in regina-core's store.
    let mut i = 0;
    app_hosts.retain(|h| {
        let keep = kept_indices[i];
        i += 1;
        if !keep {
            report.removed_ids.push(h.id.clone());
            report.changed = true;
        }
        keep
    });
    app_hosts.extend(to_add);
    report
}

/// Sends a single JSON-RPC call to a running local `regina-core` over its Unix socket.
#[cfg(unix)]
pub fn rpc_call(socket: &str, method: &str, params: &Value) -> Result<Value, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("cannot connect to core socket: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"generation": 1}});
    stream
        .write_all(format!("{hello}\n").as_bytes())
        .map_err(|e| format!("hello write failed: {e}"))?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| format!("hello read failed: {e}"))?;

    let req = json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params});
    stream
        .write_all(format!("{req}\n").as_bytes())
        .map_err(|e| format!("{method} write failed: {e}"))?;
    line.clear();
    reader.read_line(&mut line).map_err(|e| format!("{method} read failed: {e}"))?;
    let reply: Value = serde_json::from_str(&line).map_err(|_| format!("{method}: invalid JSON reply"))?;
    if let Some(err) = reply.get("error").filter(|e| !e.is_null()) {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("rpc error");
        return Err(msg.to_string());
    }
    Ok(reply.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(not(unix))]
pub fn rpc_call(_socket: &str, _method: &str, _params: &Value) -> Result<Value, String> {
    Err("core socket rpc sync is unix-only".into())
}

/// Syncs an added/updated remote host to `regina-core` (live RPC if running,
/// falling back to atomic `0600` write of `machines.json`).
pub fn sync_upsert_to_core(state_dir: &Path, local_socket: Option<&str>, host: &HostConfig, replace: bool) -> Result<(), String> {
    let Some(rec) = host_to_core_machine(host, None) else {
        return Ok(());
    };
    if let Some(sock) = local_socket.filter(|s| !s.is_empty()) {
        let mut params = json!({
            "name": rec.name,
            "offline_ok": true,
            "replace": replace,
        });
        if !rec.target.is_empty() {
            if rec.via {
                params["via"] = json!(rec.target);
            } else {
                params["target"] = json!(rec.target);
            }
        }
        if let Some(s) = &rec.session {
            params["session"] = json!(s);
        }
        if !rec.id.is_empty() {
            params["core_id"] = json!(rec.id);
        }
        if let Some(qa) = &rec.quic_addr {
            params["quic_addr"] = json!(qa);
        }
        if !rec.quic_addrs.is_empty() {
            params["quic_addrs"] = json!(rec.quic_addrs);
        }
        if let Some(ta) = &rec.tcp_addr {
            params["tcp_addr"] = json!(ta);
        }
        if !rec.tcp_addrs.is_empty() {
            params["tcp_addrs"] = json!(rec.tcp_addrs);
        }
        if let Some(pin) = &rec.quic_cert_sha256 {
            params["quic_cert_sha256"] = json!(pin);
        }
        if let Some(tok) = &rec.quic_token {
            params["quic_token"] = json!(tok);
        }
        if rpc_call(sock, "machine.add", &params).is_ok() {
            return Ok(());
        }
    }
    let path = store_path(state_dir);
    let existing = read_store(&path).unwrap_or_default();
    let (merged, changed) = merge_app_hosts_into_core(existing, std::slice::from_ref(host));
    if changed {
        write_store_atomic(&path, &merged)?;
    }
    Ok(())
}

/// Syncs a host removal to `regina-core` (live RPC if running, else atomic file write).
pub fn sync_remove_from_core(state_dir: &Path, local_socket: Option<&str>, removed: &HostConfig) -> Result<(), String> {
    if !removed.local_socket.trim().is_empty() && !removed.has_direct() && removed.ssh_target.trim().is_empty() {
        return Ok(());
    }
    if let Some(sock) = local_socket.filter(|s| !s.is_empty()) {
        let key = if !removed.core_id.trim().is_empty() {
            removed.core_id.trim()
        } else {
            removed.name.trim()
        };
        if !key.is_empty() && rpc_call(sock, "machine.rm", &json!({"machine": key})).is_ok() {
            return Ok(());
        }
        let cleaned = clean_machine_name(&removed.name);
        if rpc_call(sock, "machine.rm", &json!({"machine": cleaned})).is_ok() {
            return Ok(());
        }
    }
    let path = store_path(state_dir);
    let mut existing = read_store(&path).unwrap_or_default();
    let before = existing.len();
    existing.retain(|m| !matches_host_and_rec(removed, m) && m.name != removed.name);
    if existing.len() != before {
        write_store_atomic(&path, &existing)?;
    }
    Ok(())
}

/// Syncs a host rename to `regina-core` (live RPC if running, else atomic file write).
pub fn sync_rename_to_core(state_dir: &Path, local_socket: Option<&str>, old_name: &str, host: &HostConfig) -> Result<(), String> {
    if !host.local_socket.trim().is_empty() && !host.has_direct() && host.ssh_target.trim().is_empty() {
        return Ok(());
    }
    let new_name = clean_machine_name(&host.name);
    if let Some(sock) = local_socket.filter(|s| !s.is_empty()) {
        let key = if !host.core_id.trim().is_empty() {
            host.core_id.trim()
        } else {
            old_name
        };
        if rpc_call(sock, "machine.rename", &json!({"machine": key, "new_name": new_name})).is_ok() {
            return Ok(());
        }
    }
    let path = store_path(state_dir);
    let mut existing = read_store(&path).unwrap_or_default();
    if let Some(m) = existing.iter_mut().find(|m| matches_host_and_rec(host, m) || m.name == old_name) {
        m.name = new_name;
        write_store_atomic(&path, &existing)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";
    const TOKEN: &str = "app-sync-secret-token-0123456789abcdef";

    #[test]
    fn debug_redacts_token_and_atomic_write_sets_0600() {
        let dir = std::env::temp_dir().join(format!("regina-core-hosts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = store_path(&dir);

        let rec = CoreMachineRec {
            name: "louisxivbien".into(),
            id: "core-louis".into(),
            quic_addr: Some("192.168.0.7:4433".into()),
            quic_cert_sha256: Some(PIN.into()),
            quic_token: Some(TOKEN.into()),
            ..Default::default()
        };
        let dbg = format!("{rec:?}");
        assert!(!dbg.contains(TOKEN), "Debug leaked token: {dbg}");
        assert!(dbg.contains("<38 bytes>"));

        write_store_atomic(&path, std::slice::from_ref(&rec)).unwrap();
        assert!(!dir.join("machines.json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let back = read_store(&path).unwrap();
        assert_eq!(back, vec![rec]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_and_reconcile_preserve_all_hosts_without_duplicates() {
        let core_initial = vec![
            CoreMachineRec {
                name: "vm-ft".into(),
                target: "pe@vm-ft".into(),
                id: "core-vm-ft".into(),
                ..Default::default()
            },
            CoreMachineRec {
                name: "vm-0xbow".into(),
                target: "pe@vm-0xbow".into(),
                id: "core-0xbow".into(),
                ..Default::default()
            },
        ];

        let mut app_hosts = vec![
            HostConfig {
                id: "h1".into(),
                name: "This computer".into(),
                local_socket: "/run/user/1000/regina-core/default.sock".into(),
                ..Default::default()
            },
            HostConfig {
                id: "h2".into(),
                name: "louisxivbien".into(),
                address: "192.168.0.7".into(),
                port: 4433,
                cert_sha256: PIN.into(),
                token: TOKEN.into(),
                core_id: "core-louis".into(),
                ..Default::default()
            },
        ];

        let (merged, changed) = merge_app_hosts_into_core(core_initial, &app_hosts);
        assert!(changed);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2].name, "louisxivbien");
        assert_eq!(merged[2].quic_token.as_deref(), Some(TOKEN));

        // Reconcile back into AppCore: AppCore now sees This computer + louisxivbien + vm-ft + vm-0xbow!
        let mut next_id = 3u64;
        let report = reconcile_app_hosts_from_core(&mut app_hosts, &mut next_id, &merged);
        assert!(report.changed);
        assert_eq!(report.added_ids.len(), 2);
        assert!(report.removed_ids.is_empty());
        assert_eq!(app_hosts.len(), 4);
        assert_eq!(app_hosts[0].name, "This computer");
        assert_eq!(app_hosts[1].id, "h2");
        assert_eq!(app_hosts[1].name, "louisxivbien");
        assert_eq!(app_hosts[2].name, "vm-ft");
        assert_eq!(app_hosts[3].name, "vm-0xbow");

        // Remove vm-0xbow from core_machines -> reconcile removes it from AppCore!
        let reduced: Vec<CoreMachineRec> = merged.into_iter().filter(|m| m.name != "vm-0xbow").collect();
        let report2 = reconcile_app_hosts_from_core(&mut app_hosts, &mut next_id, &reduced);
        assert!(report2.changed);
        assert_eq!(report2.removed_ids.len(), 1);
        assert_eq!(app_hosts.len(), 3);
        assert!(!app_hosts.iter().any(|h| h.name == "vm-0xbow"));
    }
}
