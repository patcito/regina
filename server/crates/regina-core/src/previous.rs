//! A previous server's state on this computer (COMPAT H9). It is found by its
//! layout (the files a core leaves in its state folder), never by a product
//! name, and every file of it is read through the trust checks here: owned by
//! this user, not writable by group or others, no symlink followed, size capped.
//!
//! The same scan serves `rgn migrate --auto` and the core's one-time notice
//! (`server.status.previous_state`), so the two always agree.

use crate::paths::{self, Paths};
use regina_proto::ids;
use serde_json::{Map, Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Written into this session's state folder once a previous state was
/// imported: the notice is not shown again.
pub const IMPORTED: &str = "imported.json";
/// Written into this session's state folder (with the importer's pid) while
/// `rgn migrate` replaces it: no core starts there until it is gone.
pub const IMPORTING: &str = "importing.pid";

/// Written into this session's state folder when an import into it failed
/// (`{"kind", "message", "hint", "from", "ms"}`), removed when one starts or
/// succeeds: `server.status.import_error`, so the apps can say so.
pub const IMPORT_ERROR: &str = "import-error.json";

/// The last import's failure, if it failed.
pub fn import_error(state: &Path) -> Option<Value> {
    let b = read_trusted(&state.join(IMPORT_ERROR), CAP_SMALL).ok()?;
    serde_json::from_slice::<Value>(&b).ok().filter(|v| v["message"].is_string())
}

/// Records that an import from `from` into `state` failed.
pub fn record_import_error(state: &Path, from: &str, kind: &str, message: &str, hint: &str) {
    let v = json!({"kind": kind, "message": message, "hint": hint, "from": from, "ms": crate::store::now_ms()});
    let _ = crate::store::write_atomic(&state.join(IMPORT_ERROR), v.to_string().as_bytes());
}

/// Whether an import into `state` is running now (a stale marker is removed).
pub fn import_running(state: &Path) -> bool {
    let marker = state.join(IMPORTING);
    let Ok(text) = std::fs::read_to_string(&marker) else { return false };
    #[cfg(unix)]
    if let Ok(pid) = text.trim().parse::<i32>()
        && pid > 0
        && unsafe { libc::kill(pid, 0) } == 0
    {
        return true;
    }
    let _ = text;
    let _ = std::fs::remove_file(&marker);
    false
}

/// The app's layout document and the labels it puts on terminals, as the
/// current apps name them. A previous app used another prefix with the same
/// shapes (`<prefix>-app`, `<prefix>.space`, `<prefix>.tab`).
pub const LAYOUT_DOC: &str = "regina-app";
const LAYOUT_SUFFIX: &str = "-app";
const LABELS: [(&str, &str); 2] = [(".space", "regina.space"), (".tab", "regina.tab")];
const OWN_PREFIX: &str = "regina";

/// Size caps for what is read from a previous state folder.
pub const CAP_SMALL: u64 = 64 * 1024;
pub const CAP_STATE: u64 = 64 << 20;

/// One previous state folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// `<state home>/<folder>/<session>`.
    pub dir: PathBuf,
    /// The previous product's prefix, when its folders were named `<prefix>-core`.
    pub prefix: Option<String>,
    /// Its config.toml (`<config home>/<folder>/config.toml`, else
    /// `~/.config/<folder>/config.toml`), when there is one.
    pub config: Option<PathBuf>,
    /// The previous app's folder (`<config home>/<prefix>-app`), when there is one.
    pub app_home: Option<PathBuf>,
    /// The socket its core wrote in `core.lock`.
    pub socket: Option<PathBuf>,
    pub terminals: usize,
    pub live: usize,
}

impl Found {
    /// What `server.status.previous_state` says about it.
    pub fn api(&self) -> Value {
        json!({
            "path": self.dir.to_string_lossy(), "terminals": self.terminals, "live": self.live,
            "command": "rgn migrate --auto",
        })
    }
}

fn bad(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

#[cfg(unix)]
pub(crate) fn check_owner(md: &std::fs::Metadata, what: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::getuid() };
    if md.uid() != uid {
        return Err(bad(format!("{} belongs to another user", what.display())));
    }
    if md.mode() & 0o022 != 0 {
        return Err(bad(format!("{} is writable by group or others", what.display())));
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn check_owner(_: &std::fs::Metadata, _: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Reads a file of a previous state folder: a regular file (no symlink, no
/// FIFO or device), owned by this user, not group/world-writable, at most `cap` bytes.
pub fn read_trusted(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK: opening a FIFO never waits for a writer.
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let f = o.open(path)?;
    let md = f.metadata()?;
    if !md.is_file() {
        return Err(bad(format!("{} is not a regular file", path.display())));
    }
    check_owner(&md, path)?;
    if md.len() > cap {
        return Err(bad(format!("{} is larger than {cap} bytes", path.display())));
    }
    let mut out = Vec::with_capacity(md.len() as usize);
    f.take(cap + 1).read_to_end(&mut out)?;
    if out.len() as u64 > cap {
        return Err(bad(format!("{} is larger than {cap} bytes", path.display())));
    }
    Ok(out)
}

/// A folder of a previous state: a real folder (not a symlink), owned by this
/// user, not group/world-writable.
pub fn trusted_dir(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if !md.is_dir() {
        return Err(bad(format!("{} is not a folder", path.display())));
    }
    check_owner(&md, path)
}

/// A holder or core socket of a previous install: a socket (not a symlink)
/// owned by this user. The process behind it is checked again on connect.
pub fn trusted_socket(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if !md.file_type().is_socket() {
            return Err(bad(format!("{} is not a socket", path.display())));
        }
        if md.uid() != unsafe { libc::getuid() } {
            return Err(bad(format!("{} belongs to another user", path.display())));
        }
    }
    let _ = md;
    Ok(())
}

/// Whether the process at the other end of a connected Unix socket runs as
/// this user (SO_PEERCRED / getpeereid).
#[cfg(unix)]
pub fn peer_is_me(fd: std::os::fd::RawFd) -> bool {
    let me = unsafe { libc::getuid() };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        r == 0 && c.uid == me
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (mut uid, mut gid) = (0, 0);
        unsafe { libc::getpeereid(fd, &mut uid, &mut gid) == 0 && uid == me }
    }
}

/// Whether `dir` has the layout of a core's state folder: a `core.json` with a
/// 32-hex id, and a registry (`terminals.json`) or a `core.lock`. Returns the
/// number of terminals and of live ones.
pub fn signature(dir: &Path) -> Option<(usize, usize)> {
    trusted_dir(dir).ok()?;
    let core: Value = serde_json::from_slice(&read_trusted(&dir.join("core.json"), CAP_SMALL).ok()?).ok()?;
    let id = core.get("id")?.as_str()?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    if core.get("machine_id").is_some_and(|m| !m.is_string() && !m.is_null()) {
        return None;
    }
    match read_trusted(&dir.join("terminals.json"), CAP_STATE) {
        Ok(b) => {
            let reg: Value = serde_json::from_slice(&b).ok()?;
            let terms = reg.get("terminals")?.as_object()?;
            let live = terms.values().filter(|t| t["state"] == "live").count();
            Some((terms.len(), live))
        }
        Err(_) => read_trusted(&dir.join("core.lock"), CAP_SMALL).ok().map(|_| (0, 0)),
    }
}

/// The places a previous state folder may be: this user's state homes.
fn state_roots() -> Vec<PathBuf> {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut v = vec![paths::state_home()];
    #[cfg(not(windows))]
    {
        let dflt = paths::home().join(".local").join("state");
        if !v.contains(&dflt) {
            v.push(dflt);
        }
    }
    v
}

/// Where a previous server's config folder may be: this user's config home
/// (`$XDG_CONFIG_HOME`), then `~/.config` (a previous server started without
/// that variable, or an import run from an environment that sets it).
fn config_roots() -> Vec<PathBuf> {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut v = vec![paths::config_home()];
    #[cfg(not(windows))]
    {
        let dflt = paths::home().join(".config");
        if !v.contains(&dflt) {
            v.push(dflt);
        }
    }
    v
}

fn same(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Describes a previous state folder (it must have the signature).
pub fn describe(dir: &Path) -> Option<Found> {
    let (terminals, live) = signature(dir)?;
    let folder = dir.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let prefix = folder
        .as_deref()
        .and_then(|f| f.strip_suffix("-core"))
        .filter(|p| !p.is_empty() && *p != OWN_PREFIX && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        .map(String::from);
    let config = folder.as_deref().and_then(|f| config_roots().into_iter().map(|h| h.join(f).join("config.toml")).find(|p| p.is_file()));
    let app_home = prefix.as_deref().map(|p| paths::config_home().join(format!("{p}{LAYOUT_SUFFIX}"))).filter(|p| trusted_dir(p).is_ok());
    let socket = read_trusted(&dir.join("core.lock"), 4096)
        .ok()
        .map(|b| PathBuf::from(String::from_utf8_lossy(&b).trim()))
        .filter(|p| p.is_absolute());
    Some(Found { dir: dir.to_path_buf(), prefix, config, app_home, socket, terminals, live })
}

/// Every previous state folder for `session` in this user's state homes (not
/// this server's own).
pub fn scan(session: &str, own_state: &Path) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for root in state_roots() {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for e in entries {
            if e.file_name().is_some_and(|n| n == "regina-core") {
                continue;
            }
            let dir = e.join(session);
            if same(&dir, own_state) || out.iter().any(|f| same(&f.dir, &dir)) {
                continue;
            }
            if let Some(f) = describe(&dir) {
                out.push(f);
            }
        }
    }
    out
}

/// The previous state to offer: exactly one found, this session's core has
/// no terminals of its own, and nothing was imported here before.
pub fn offer(paths: &Paths, registry_empty: bool) -> Option<Found> {
    if !registry_empty || paths.state.join(IMPORTED).exists() {
        return None;
    }
    let mut found = scan(&paths.session, &paths.state);
    (found.len() == 1).then(|| found.remove(0))
}

// ------------------------------------------------------------ app keys

/// The previous app's prefix from its layout document: the one `<prefix>-app`
/// document that is not this app's.
pub fn prefix_from_docs(docs: &Map<String, Value>) -> Option<String> {
    let mut it = docs
        .keys()
        .filter(|k| k.as_str() != LAYOUT_DOC)
        .filter_map(|k| k.strip_suffix(LAYOUT_SUFFIX))
        .filter(|p| !p.is_empty() && !p.contains('.'));
    let first = it.next()?;
    it.next().is_none().then(|| first.to_string())
}

/// Renames the previous app's layout document to this app's (when this app
/// has none yet). True when it did.
pub fn rewrite_docs(docs: &mut Map<String, Value>, prefix: &str) -> bool {
    let old = format!("{prefix}{LAYOUT_SUFFIX}");
    if old == LAYOUT_DOC || docs.contains_key(LAYOUT_DOC) {
        return false;
    }
    match docs.remove(&old) {
        Some(d) => {
            docs.insert(LAYOUT_DOC.into(), d);
            true
        }
        None => false,
    }
}

/// The previous app's prefix from the labels it left: the one prefix (not
/// this app's) seen on both shapes' keys.
pub fn prefix_from_labels(reg: &Value) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for t in reg["terminals"].as_object().into_iter().flatten().map(|(_, t)| t) {
        for k in t["labels"].as_object().into_iter().flatten().map(|(k, _)| k) {
            for (suffix, _) in LABELS {
                if let Some(p) = k.strip_suffix(suffix)
                    && !p.is_empty()
                    && p != OWN_PREFIX
                    && !p.contains('.')
                    && !seen.iter().any(|s| s == p)
                {
                    seen.push(p.to_string());
                }
            }
        }
    }
    (seen.len() == 1).then(|| seen.remove(0))
}

/// Renames the previous app's labels on every terminal of a registry
/// (`terminals.json`) to this app's. Returns how many it renamed.
pub fn rewrite_labels(reg: &mut Value, prefix: &str) -> usize {
    let mut n = 0;
    for t in reg["terminals"].as_object_mut().into_iter().flatten().map(|(_, t)| t) {
        let Some(labels) = t.get_mut("labels").and_then(Value::as_object_mut) else { continue };
        for (suffix, new) in LABELS {
            let old = format!("{prefix}{suffix}");
            if old == new || labels.contains_key(new) {
                continue;
            }
            if let Some(v) = labels.remove(&old) {
                labels.insert(new.into(), v);
                n += 1;
            }
        }
    }
    n
}

// ------------------------------------------------------------ validation

fn plain_token(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.len() <= 512 && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Keeps the machines of a previous `machines.json` that are safe to dial:
/// a valid name and a plain ssh target. A `via` command line is never
/// imported (it is a shell line this core would run): it is dropped, with
/// the reason, so it can be added again by hand.
pub fn sanitize_machines(v: &Value) -> (Value, Vec<String>) {
    let mut keep = Vec::new();
    let mut dropped = Vec::new();
    for m in v.as_array().into_iter().flatten() {
        let name = m["name"].as_str().unwrap_or_default();
        let shown = if name.is_empty() { "a machine with no name".to_string() } else { name.to_string() };
        if !m.is_object() || !ids::name_ok(name) {
            dropped.push(format!("{shown}: not a valid machine name"));
            continue;
        }
        if m["via"] == true {
            dropped.push(format!("{shown}: a via command is not imported; add it again with rgn machine add --via"));
            continue;
        }
        if !m["target"].as_str().is_some_and(plain_token) {
            dropped.push(format!("{shown}: its ssh target is not a plain host"));
            continue;
        }
        if let Some(s) = m.get("session").filter(|s| !s.is_null())
            && !s.as_str().is_some_and(|s| plain_token(s) && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']))
        {
            dropped.push(format!("{shown}: not a valid session name"));
            continue;
        }
        let mut m = m.clone();
        let o = m.as_object_mut().expect("checked above");
        let addr_ok = o.get("quic_addr").and_then(Value::as_str).is_some_and(|a| plain_token(a) && a.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok()));
        let pin_ok = o.get("quic_cert_sha256").and_then(Value::as_str).is_some_and(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()));
        if !(addr_ok && pin_ok) {
            o.remove("quic_addr");
            o.remove("quic_cert_sha256");
        }
        keep.push(m);
    }
    (Value::Array(keep), dropped)
}

/// Keeps the peers of a previous `peers.json` with a valid name.
pub fn sanitize_peers(v: &Value) -> Value {
    let mut out = Map::new();
    for (k, p) in v.as_object().into_iter().flatten() {
        if ids::name_ok(k) && p.is_object() {
            out.insert(k.clone(), p.clone());
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_doc_and_labels_are_renamed_by_shape() {
        let mut docs: Map<String, Value> = serde_json::from_value(json!({"old-app": {"value": {"spaces": []}, "version": 4}, "notes": {"value": 1, "version": 1}})).unwrap();
        assert_eq!(prefix_from_docs(&docs).as_deref(), Some("old"));
        assert!(rewrite_docs(&mut docs, "old"));
        assert_eq!(docs[LAYOUT_DOC]["version"], 4);
        assert!(!docs.contains_key("old-app"));
        assert!(!rewrite_docs(&mut docs, "old"), "once");
        let mut reg = json!({"terminals": {"1": {"labels": {"old.space": "s1", "old.tab": "t1", "mine": "x"}}, "2": {"labels": {}}}});
        assert_eq!(prefix_from_labels(&reg).as_deref(), Some("old"));
        assert_eq!(rewrite_labels(&mut reg, "old"), 2);
        assert_eq!(reg["terminals"]["1"]["labels"], json!({"regina.space": "s1", "regina.tab": "t1", "mine": "x"}));
    }

    #[test]
    fn an_existing_layout_or_label_is_never_overwritten() {
        let mut docs: Map<String, Value> = serde_json::from_value(json!({"old-app": {"value": 1, "version": 1}, "regina-app": {"value": 2, "version": 9}})).unwrap();
        assert!(!rewrite_docs(&mut docs, "old"));
        assert_eq!(docs["regina-app"]["version"], 9);
        let mut reg = json!({"terminals": {"1": {"labels": {"old.space": "a", "regina.space": "b"}}}});
        assert_eq!(rewrite_labels(&mut reg, "old"), 0);
        assert_eq!(reg["terminals"]["1"]["labels"]["regina.space"], "b");
        let two: Map<String, Value> = serde_json::from_value(json!({"a-app": {}, "b-app": {}})).unwrap();
        assert_eq!(prefix_from_docs(&two), None, "ambiguous: nothing guessed");
    }

    #[test]
    fn machines_are_validated_and_via_lines_dropped() {
        let pin = "ab".repeat(32);
        let v = json!([
            {"name": "box", "target": "user@box", "quic_addr": "10.0.0.2:4433", "quic_cert_sha256": pin},
            {"name": "evil", "target": "curl x | sh", "via": true},
            {"name": "opt", "target": "-oProxyCommand=touch /tmp/x"},
            {"name": "Bad Name", "target": "h"},
            {"name": "nopin", "target": "h2", "quic_addr": "h2:1"},
        ]);
        let (keep, dropped) = sanitize_machines(&v);
        let names: Vec<&str> = keep.as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["box", "nopin"]);
        assert_eq!(keep[0]["quic_cert_sha256"], pin);
        assert!(keep[1].get("quic_addr").is_none(), "an address without a pin is not kept");
        assert_eq!(dropped.len(), 3);
        assert!(dropped[0].contains("via"));
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_files_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-prev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("core.json");
        std::fs::write(&f, b"{}").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_trusted(&f, 10).is_ok());
        assert!(read_trusted(&f, 1).is_err(), "size cap");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_trusted(&f, 10).is_err(), "world-writable");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&f, d.join("link")).unwrap();
        assert!(read_trusted(&d.join("link"), 10).is_err(), "no symlink followed");
        let fifo = d.join("fifo");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(read_trusted(&fifo, 10).is_err(), "a FIFO neither blocks nor reads");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_signature_needs_an_identity_and_a_registry() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-sig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        let w = |n: &str, s: &str| {
            std::fs::write(d.join(n), s).unwrap();
            std::fs::set_permissions(d.join(n), std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        w("core.json", r#"{"id":"7a1f09d4edbd5a9410cfdd98781fcd5b","name":"x","machine_id":"m"}"#);
        assert_eq!(signature(&d), None, "no registry, no lock");
        w("terminals.json", r#"{"next_id":3,"terminals":{"1":{"state":"live"},"2":{"state":"finished"}}}"#);
        assert_eq!(signature(&d), Some((2, 1)));
        w("core.json", r#"{"id":"nothex","machine_id":"m"}"#);
        assert_eq!(signature(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
