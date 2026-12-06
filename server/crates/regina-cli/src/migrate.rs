//! `rgn migrate (--from <state dir> | --auto) [--force] [--check]`: moves a
//! previous server's session here without ending its programs (COMPAT H9).
//! The previous core hands over (a planned restart), its state files are
//! checked and copied into this session's state folder, its holder sockets are
//! listed in `adopt.json`, and a core starts at once so it adopts those
//! holders before they look for a core of their own.
//!
//! `--auto` finds the previous state folder by its layout in this user's state
//! homes (never by a product name). Everything read from it goes through
//! `regina_core::previous`'s trust checks: owned by this user, not writable by
//! others, no symlink followed, size capped. Machines reached through a `via`
//! command line and the saved restart environment are not imported (both are
//! things this core would run); the app's layout document and the labels the
//! app puts on terminals are renamed to the names the current apps use.

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::client::{Client, unavailable};
use crate::listener::{self, Additions};
use crate::terminal::no_extra;
use regina_core::config::Config;
use regina_core::paths::{self, Paths, mkdir_private};
use regina_core::previous::{self as prev, CAP_SMALL, CAP_STATE, Found};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Copied as they are (after the trust checks).
const VERBATIM: &[&str] = &["core.json", "quic-cert.der", "quic-key.der"];
/// Screens copied at most (a session never has this many terminals).
const MAX_SCREENS: usize = 4096;

fn io(what: &Path, e: std::io::Error) -> RpcError {
    RpcError::new("io", format!("{}: {e}", what.display()))
}

fn read_json(path: &Path, cap: u64) -> RpcResult<Option<Value>> {
    match prev::read_trusted(path, cap) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| RpcError::new("io", format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path, e)),
    }
}

fn write(to: &Path, bytes: &[u8]) -> RpcResult<()> {
    regina_core::store::write_atomic(to, bytes).map_err(|e| io(to, e))
}

/// Holder sockets beside `socket`: `<stem>.holder.<8 or 32 hex>.sock` and `<stem>.holder.sock`.
pub fn holder_sockets(socket: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (socket.parent(), socket.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let stem = name.strip_suffix(".sock").unwrap_or(name);
    let base = format!("{stem}.holder.sock");
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            regina_proto::holder::is_holder_socket(&base, &n).then(|| dir.join(n))
        })
        .collect();
    out.sort();
    out
}

/// The one previous state folder for this session, or None. Several: the
/// person picks one with `--from`.
fn auto(paths: &Paths) -> RpcResult<Option<Found>> {
    let mut found = prev::scan(&paths.session, &paths.state);
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.remove(0))),
        _ => Err(usage(format!(
            "more than one previous server state folder here: {}",
            found.iter().map(|f| f.dir.display().to_string()).collect::<Vec<_>>().join(", ")
        ))
        .hint("pick one with rgn migrate --from <dir>")),
    }
}

/// Terminals, and live ones, in this session's own registry.
fn own_terminals(paths: &Paths) -> (usize, usize) {
    std::fs::read(paths.state.join("terminals.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|r| r["terminals"].as_object().map(|t| (t.len(), t.values().filter(|t| t["state"] == "live").count())))
        .unwrap_or((0, 0))
}

fn own_live(paths: &Paths) -> usize {
    own_terminals(paths).1
}

/// Asks the core at `socket` for a planned handover (`server.restart` with
/// `params`) and waits until it stops answering.
fn hand_over(socket: &Path, what: &str, params: Value) -> RpcResult<()> {
    let Ok(mut c) = Client::connect(socket) else { return Ok(()) };
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if !prev::peer_is_me(c.stream().as_raw_fd()) {
            return Err(RpcError::refused(format!("{what} at {} runs as another user", socket.display())));
        }
    }
    c.call("server.restart", params)?;
    drop(c);
    let deadline = Instant::now() + Duration::from_secs(30);
    while Client::connect(socket).is_ok() {
        if Instant::now() > deadline {
            return Err(unavailable(format!("{what} at {} did not stop within 30 s", socket.display())));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Waits until no process holds the flock on a previous core's `core.lock`
/// (that core has exited, its screens and registry written).
fn wait_unlocked(lock: &Path) -> RpcResult<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(lock) else { return Ok(()) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            if Instant::now() > deadline {
                return Err(unavailable(format!("the previous core still holds {} after 30 s", lock.display())));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let _ = lock;
    Ok(())
}

/// Holds this session's `core.lock` while the state is replaced: no core can
/// start on half-copied files (one that tries exits at once).
struct Lock(#[allow(dead_code)] std::fs::File);

fn lock_state(paths: &Paths) -> RpcResult<Lock> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(paths.lock()).map_err(|e| io(&paths.lock(), e))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let deadline = Instant::now() + Duration::from_secs(30);
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if Instant::now() > deadline {
                return Err(unavailable("this session's core did not let go of its state within 30 s"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(Lock(f))
}

/// `importing.pid` for as long as the import runs.
struct Marker(PathBuf);

impl Marker {
    /// Created only when absent, with its content already in place (a hard
    /// link fails with EEXIST, as O_EXCL does): two imports into one session
    /// never both run. A marker whose importer is gone is stale and replaced.
    fn new(paths: &Paths) -> RpcResult<Marker> {
        let p = paths.state.join(prev::IMPORTING);
        let tmp = paths.state.join(format!(".{}.{}", prev::IMPORTING, std::process::id()));
        write(&tmp, std::process::id().to_string().as_bytes())?;
        let mut linked = std::fs::hard_link(&tmp, &p);
        if linked.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) && !prev::import_running(&paths.state) {
            linked = std::fs::hard_link(&tmp, &p);
        }
        let _ = std::fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(Marker(p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(RpcError::new(ALREADY, "an import into this session is already running").hint("wait for it: rgn server status says when it is done"))
            }
            Err(e) => Err(io(&p, e)),
        }
    }
}

/// The error kind of a second import while one runs: it is not that import's failure.
const ALREADY: &str = "busy";

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the import did, for the report.
#[derive(Default)]
struct Report {
    renamed_docs: bool,
    renamed_labels: usize,
    dropped: Vec<String>,
    config: &'static str,
    app_files: usize,
    screens: usize,
    /// The app's hosts for the previous core's old socket, removed.
    stale_hosts: Vec<String>,
    /// What happened to each direct-listener key of the previous config.toml
    /// (never its value).
    listener: Vec<(&'static str, String)>,
}

impl Report {
    fn listener_json(&self) -> Value {
        Value::Object(self.listener.iter().map(|(k, s)| (k.to_string(), Value::String(s.clone()))).collect())
    }

    /// The keys that were carried, for a sentence ("quic_listen, quic_auth_token (redacted)").
    fn carried(&self) -> Vec<String> {
        self.listener.iter().filter(|(_, s)| s.starts_with(CARRIED)).map(|(k, s)| format!("{k}{}", &s[CARRIED.len()..])).collect()
    }
}

/// What is read from the previous state folder, before anything is written.
struct Read {
    verbatim: Vec<(&'static str, Vec<u8>)>,
    reg: Option<Value>,
    docs: Option<Map<String, Value>>,
    machines: Option<Value>,
    peers: Option<Value>,
}

/// Reads (with the trust checks) everything the import copies but the
/// screens: an untrusted or broken file stops the import before anything is
/// written or any core is asked to hand over.
fn read_state(found: &Found) -> RpcResult<Read> {
    let from = &found.dir;
    let mut verbatim = Vec::new();
    for f in VERBATIM {
        match prev::read_trusted(&from.join(f), CAP_SMALL) {
            Ok(b) => verbatim.push((*f, b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&from.join(f), e)),
        }
    }
    let docs = match read_json(&from.join("docs.json"), CAP_STATE)? {
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err(RpcError::new("io", format!("{}: not a document map", from.join("docs.json").display()))),
        None => None,
    };
    Ok(Read {
        verbatim,
        reg: read_json(&from.join("terminals.json"), CAP_STATE)?,
        docs,
        machines: read_json(&from.join("machines.json"), CAP_STATE)?,
        peers: read_json(&from.join("peers.json"), CAP_STATE)?,
    })
}

/// Writes what was read into `to` (this session's state folder), the app's
/// keys renamed, and copies the screens.
fn import_state(found: &Found, read: Read, to: &Path, r: &mut Report) -> RpcResult<()> {
    let from = &found.dir;
    let Read { verbatim, mut reg, mut docs, machines, peers } = read;
    let prefix = found
        .prefix
        .clone()
        .or_else(|| docs.as_ref().and_then(prev::prefix_from_docs))
        .or_else(|| reg.as_ref().and_then(prev::prefix_from_labels));
    if let Some(p) = &prefix {
        if let Some(reg) = reg.as_mut() {
            r.renamed_labels = prev::rewrite_labels(reg, p);
        }
        if let Some(d) = docs.as_mut() {
            r.renamed_docs = prev::rewrite_docs(d, p);
        }
    }
    for (f, b) in &verbatim {
        write(&to.join(f), b)?;
    }
    if let Some(reg) = &reg {
        write(&to.join("terminals.json"), &serde_json::to_vec(reg).unwrap())?;
    }
    if let Some(d) = &docs {
        write(&to.join("docs.json"), &serde_json::to_vec(d).unwrap())?;
    }
    if let Some(m) = &machines {
        let (keep, dropped) = prev::sanitize_machines(m);
        r.dropped.extend(dropped);
        write(&to.join("machines.json"), &serde_json::to_vec_pretty(&keep).unwrap())?;
    }
    if let Some(p) = &peers {
        write(&to.join("peers.json"), &serde_json::to_vec(&prev::sanitize_peers(p)).unwrap())?;
    }
    if from.join("restart-env.json").exists() {
        r.dropped.push("restart-env.json: the saved restart environment is not imported; the new core takes this shell's".into());
    }
    let screens = from.join("screens");
    if prev::trusted_dir(&screens).is_ok() {
        let dest = to.join("screens");
        mkdir_private(&dest).map_err(|e| io(&dest, e))?;
        for e in std::fs::read_dir(&screens).map_err(|e| io(&screens, e))?.flatten().take(MAX_SCREENS) {
            let name = e.file_name();
            if !name.to_string_lossy().ends_with(".snap") || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            match prev::read_trusted(&e.path(), CAP_STATE) {
                Ok(b) => {
                    write(&dest.join(&name), &b)?;
                    r.screens += 1;
                }
                // A screen that cannot be read comes back inexact: never a reason to stop.
                Err(err) => r.dropped.push(format!("{}: {err}", e.path().display())),
            }
        }
    }
    Ok(())
}

/// The direct-listener keys of the previous config (`old`) that this
/// computer's config (`new`, None when it has none) lacks, and what happens to
/// each key the previous config has: carried, kept existing (this computer's
/// own value wins), or left out (a value the core would refuse). A status
/// names the key, never its value.
fn plan_carry(old: &Config, new: Option<&Config>) -> (Additions, Vec<(&'static str, String)>) {
    let mut add = Additions::default();
    let mut status = Vec::new();
    for (key, value, has) in [
        ("quic_listen", &old.quic_listen, new.is_some_and(|n| n.quic_listen.is_some())),
        ("tcp_listen", &old.tcp_listen, new.is_some_and(|n| n.tcp_listen.is_some())),
    ] {
        let Some(v) = value else { continue };
        let s = if !listener::is_listen_addr(v) {
            "left out: not an IP address and port".to_string()
        } else if has {
            KEPT.to_string()
        } else {
            if key == "quic_listen" {
                add.quic_listen = Some(v.clone());
            } else {
                add.tcp_listen = Some(v.clone());
            }
            CARRIED.to_string()
        };
        status.push((key, s));
    }
    if let Some(t) = &old.quic_auth_token {
        let s = if !listener::token_ok(t) {
            format!("left out: shorter than {} characters (the core refuses it)", listener::MIN_TOKEN)
        } else if new.is_some_and(|n| n.quic_auth_token.is_some()) {
            KEPT.to_string()
        } else {
            add.quic_auth_token = Some(t.clone());
            format!("{CARRIED} {}", listener::REDACTED)
        };
        status.push(("quic_auth_token", s));
    }
    if !old.quic_clients.is_empty() {
        let valid: Vec<listener::Client> = old.quic_clients.iter().filter_map(|c| c.as_ref().ok().cloned()).collect();
        let s = if valid.is_empty() {
            "left out: no entry has a name and a token_sha256".to_string()
        } else if new.is_some_and(|n| !n.quic_clients.is_empty()) {
            KEPT.to_string()
        } else {
            let n = valid.len();
            add.quic_clients = valid;
            format!("{CARRIED} ({n})")
        };
        status.push(("quic_clients", s));
    }
    (add, status)
}

const CARRIED: &str = "carried";
const KEPT: &str = "kept existing";

/// The comment above the keys `rgn migrate` adds to an existing config.toml.
const MIGRATE_HEADER: &str = "Direct listener, carried over from the previous server's config.toml by rgn migrate.";

/// The previous core's config.toml (H9): copied when this computer has none
/// (the direct listener and the pairing token come along, so paired phones
/// keep working); when it has one, only the direct-listener keys it lacks are
/// added (`quic_listen`, `quic_auth_token`, `tcp_listen`, `quic_clients`).
/// `write`: false says what would happen and changes nothing (`--check`).
fn import_config(found: &Found, paths: &Paths, r: &mut Report, write: bool) {
    let Some(old) = &found.config else {
        r.config = "none";
        return;
    };
    if std::fs::canonicalize(old).ok().is_some_and(|o| std::fs::canonicalize(&paths.config).ok() == Some(o)) {
        r.config = "same";
        return;
    }
    let text = match prev::read_trusted(old, CAP_SMALL).map(|b| String::from_utf8(b).map_err(|_| ())) {
        Ok(Ok(t)) => t,
        _ => {
            r.config = "skipped";
            r.dropped.push(format!("{}: not readable as this user's private config", old.display()));
            return;
        }
    };
    let Ok(old_cfg) = Config::parse(&text, &paths.config) else {
        r.config = "skipped";
        r.dropped.push(format!("{}: not a valid config.toml", old.display()));
        return;
    };
    let exists = std::fs::symlink_metadata(&paths.config).is_ok();
    if !exists {
        // Copied whole, less any listener value the core would refuse.
        let (add, mut status) = plan_carry(&old_cfg, None);
        if let Some(why) = listener::managed(&paths.config) {
            r.config = "skipped";
            not_carried(old, &paths.config, &add, &mut status, &format!("{} is managed elsewhere: {why}", paths.config.display()), r);
            r.listener = status;
            return;
        }
        let mut copy = text;
        for (key, s) in &status {
            if s.starts_with("left out") && *key != "quic_clients" {
                match listener::remove_key(&copy, key, &format!("{key} from the previous config was left out: the core would refuse it")) {
                    Some(t) => copy = t,
                    None => {
                        r.config = "skipped";
                        r.dropped.push(format!("{}: its {key} is not usable and could not be left out on its own; nothing was copied", old.display()));
                        return;
                    }
                }
            }
        }
        if write && listener::write(&paths.config, &copy).is_err() {
            r.config = "skipped";
            r.dropped.push(format!("{}: could not be written", paths.config.display()));
            return;
        }
        r.config = "copied";
        r.listener = status;
        return;
    }
    r.config = "kept";
    let new_text = std::fs::read_to_string(&paths.config);
    let new_cfg = new_text.as_ref().ok().and_then(|t| Config::parse(t, &paths.config).ok());
    let Some(new_cfg) = new_cfg else {
        let (_, status) = plan_carry(&old_cfg, None);
        let why = format!("not carried: {} is not a valid config.toml", paths.config.display());
        r.listener = status.into_iter().map(|(k, s)| (k, if s.starts_with(CARRIED) { why.clone() } else { s })).collect();
        r.dropped.push(format!("{}: this computer already has {}, which does not parse; fix it and run rgn migrate again", old.display(), paths.config.display()));
        return;
    };
    let (add, mut status) = plan_carry(&old_cfg, Some(&new_cfg));
    if !add.is_empty() {
        let blocked = listener::managed(&paths.config).map(|why| format!("{} is managed elsewhere: {why}", paths.config.display()));
        let edited = if blocked.is_none() { listener::add(new_text.as_deref().unwrap_or(""), &add, MIGRATE_HEADER) } else { None };
        let failed = match (&blocked, edited) {
            (Some(b), _) => Some(b.clone()),
            (None, None) => Some(format!("the keys could not be added to {} without changing anything else", paths.config.display())),
            (None, Some(t)) if write => listener::write(&paths.config, &t).err().map(|e| format!("{}: {e}", paths.config.display())),
            (None, Some(_)) => None,
        };
        if let Some(why) = failed {
            not_carried(old, &paths.config, &add, &mut status, &why, r);
        }
    }
    r.listener = status;
}

/// Says that the keys in `add` were not carried into `new`, and the lines to
/// add by hand (the token as a placeholder naming where it is).
fn not_carried(old: &Path, new: &Path, add: &Additions, status: &mut [(&'static str, String)], why: &str, r: &mut Report) {
    for (_, s) in status.iter_mut().filter(|(_, s)| s.starts_with(CARRIED)) {
        *s = "not carried (see left_out)".into();
    }
    let lines = add.redacted_lines(&format!("<the quic_auth_token in {}>", old.display()));
    r.dropped.push(format!(
        "{}: the previous direct listener was not carried into {}: {why}; if a managed setup (e.g. agent-infra) owns that file, add these lines there: {}",
        old.display(),
        new.display(),
        lines.join("; ")
    ));
}

/// The previous app's own files (settings), where the current app has none yet.
fn import_app_home(found: &Found, r: &mut Report) {
    let Some(old) = &found.app_home else { return };
    if std::env::var_os("REGINA_APP_HOME").is_some_and(|v| !v.is_empty()) {
        return;
    }
    let new = paths::config_home().join(prev::LAYOUT_DOC);
    let Ok(rd) = std::fs::read_dir(old) else { return };
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let to = new.join(e.file_name());
        if to.exists() {
            continue;
        }
        if let Ok(b) = prev::read_trusted(&e.path(), 1 << 20)
            && mkdir_private(&new).is_ok()
            && regina_core::store::write_atomic(&to, &b).is_ok()
        {
            r.app_files += 1;
        }
    }
}

/// The app's id: its storage (Exact's app storage) is named by it.
const APP_ID: &str = "com.patcito.regina";
/// The app's host list is read up to this size.
const CAP_HOSTS: u64 = 4 << 20;

/// The app's host list on this computer (`app:/data/hosts.json`): Exact
/// keeps an app's storage in `$XDG_DATA_HOME/exact/<app id>/data`
/// (`~/.local/share` when unset or not absolute). None on Windows, where the
/// core is reached over a named pipe and no host carries a socket path.
fn app_hosts_file() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(paths::home().join(".local").join("share")).filter(|p| p.is_absolute()))?;
    Some(base.join("exact").join(APP_ID).join("data").join("hosts.json"))
}

/// Whether `a` and `b` name the same socket: the same path, or the same file
/// name in the same folder once the folders' symlinks are resolved (the socket
/// itself may not exist: this session's core is stopped during an import).
fn same_socket(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let dir = |p: &Path| p.parent().filter(|d| !d.as_os_str().is_empty()).and_then(|d| std::fs::canonicalize(d).ok());
    a.file_name().is_some() && a.file_name() == b.file_name() && dir(a).is_some_and(|d| dir(b) == Some(d))
}

/// Whether a core answers at `socket`. Only a socket that is gone or that
/// nothing listens on counts as not answering: any other failure (a folder
/// that cannot be searched, a busy core) may still be a live core.
fn core_answers(socket: &Path) -> bool {
    match Client::connect(socket) {
        Ok(_) => true,
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused),
    }
}

/// Whether one of the app's hosts is the previous core on this computer, at
/// its old socket: a host with a socket and nothing else (no address, no ssh
/// route, no candidates), whose socket is the one the previous core wrote in
/// its `core.lock` or is this session's socket name in the previous product's
/// runtime folder beside this session's (`<run dir>/<prefix>-core/<session>.sock`),
/// is not this session's own socket, and has no core answering on it. Every
/// other host, a remote one, another session's, or this computer's current
/// core, never matches.
fn is_stale_local_host(host: &Value, own_socket: &Path, found: &Found, answers: &dyn Fn(&Path) -> bool) -> bool {
    let socket = host["local_socket"].as_str().map(str::trim).unwrap_or_default();
    if socket.is_empty() {
        return false;
    }
    let reaches_elsewhere = ["address", "tcp_address", "ssh_target"].iter().any(|k| host[*k].as_str().is_some_and(|v| !v.trim().is_empty()))
        || ["quic_candidates", "tcp_candidates"].iter().any(|k| host[*k].as_array().is_some_and(|v| !v.is_empty()));
    if reaches_elsewhere {
        return false;
    }
    let socket = Path::new(socket);
    if !socket.is_absolute() || same_socket(socket, own_socket) {
        return false;
    }
    let old_socket = found.socket.as_deref() == Some(socket);
    let session = found.dir.file_name().and_then(|n| n.to_str());
    let old_folder = found.prefix.as_deref().zip(session).is_some_and(|(prefix, session)| {
        let folder = socket.parent();
        socket.file_name().and_then(|n| n.to_str()) == Some(format!("{session}.sock").as_str())
            && folder.and_then(Path::file_name).and_then(|n| n.to_str()) == Some(format!("{prefix}-core").as_str())
            && folder.and_then(Path::parent).is_some_and(|run| Some(run) == own_socket.parent().and_then(Path::parent))
    });
    (old_socket || old_folder) && !answers(socket)
}

/// Removes the stale hosts from the app's host list (`hosts`, the parsed
/// file), leaving every other entry and field as it was. Returns what was
/// removed, as "<name> (<socket>)".
fn drop_stale_hosts(doc: &mut Value, own_socket: &Path, found: &Found, answers: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let Some(hosts) = doc.get_mut("hosts").and_then(Value::as_array_mut) else { return Vec::new() };
    let mut dropped = Vec::new();
    hosts.retain(|h| {
        if !is_stale_local_host(h, own_socket, found, answers) {
            return true;
        }
        dropped.push(format!("{} ({})", h["name"].as_str().unwrap_or("?"), h["local_socket"].as_str().unwrap_or_default().trim()));
        false
    });
    dropped
}

/// Drops the app's host for this computer's previous core at its old socket
/// (the app listed it as "This computer" before the import, and would keep
/// listing it, unreachable, in place of this session's core). The file is
/// read with the same trust checks as the previous state; a file that is not
/// there, not this user's or not a host list is left alone. A running app
/// writes its own list back from memory: the next launch reads this one.
fn drop_stale_app_hosts(paths: &Paths, found: &Found, r: &mut Report) {
    let Some(file) = app_hosts_file() else { return };
    let mut doc = match prev::read_trusted(&file, CAP_HOSTS).map(|b| serde_json::from_slice::<Value>(&b)) {
        Ok(Ok(v)) if v.is_object() => v,
        Ok(_) => {
            r.dropped.push(format!("{}: not the app's host list, left as it is", file.display()));
            return;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            r.dropped.push(format!("{}: {e}; the app's hosts were left as they are", file.display()));
            return;
        }
    };
    let gone = drop_stale_hosts(&mut doc, &paths.socket, found, &core_answers);
    if gone.is_empty() {
        return;
    }
    match regina_core::store::write_atomic(&file, &serde_json::to_vec(&doc).unwrap()) {
        Ok(()) => r.stale_hosts = gone,
        Err(e) => r.dropped.push(format!("{}: {e}; the app's stale host was left", file.display())),
    }
}

/// The import itself, while the marker is held: this session's core and the
/// previous one hand over, the state is copied. Returns the holders to
/// adopt, what was done, and the state lock (dropped before a core starts).
fn import(paths: &Paths, found: &Found, force: bool) -> RpcResult<(Vec<String>, Report, Lock)> {
    // A folder that would fail the import fails it now, before any core is
    // asked to hand over (read again below, once the previous core saved).
    read_state(found)?;
    // This session's own core: only a core with no live terminals is
    // replaced. It checks that and stops taking terminals in one step
    // (`server.restart {for_import}`), so none starts in between.
    if Client::connect(&paths.socket).is_ok() {
        if !force {
            return Err(usage("a core already runs in this session").hint("stop it first (rgn server stop), use another REGINA_SESSION, or --force when it has no terminals"));
        }
        hand_over(&paths.socket, "this session's core", json!({"for_import": true}))?;
    } else if own_live(paths) > 0 {
        return Err(RpcError::refused("this session's state has live terminals: importing would end them").hint("start its core and end them, or use another REGINA_SESSION"));
    }
    // The previous core: a planned handover, so its programs keep running.
    if let Some(old) = &found.socket
        && prev::trusted_socket(old).is_ok()
    {
        hand_over(old, "the previous core", json!({}))?;
    }
    // It stops answering before its screens are saved: wait for its exit.
    wait_unlocked(&found.dir.join("core.lock"))?;
    let lock = lock_state(paths)?;
    let mut report = Report::default();
    let read = read_state(found)?;
    import_state(found, read, &paths.state, &mut report)?;
    import_config(found, paths, &mut report, true);
    import_app_home(found, &mut report);
    let holders: Vec<String> = found
        .socket
        .as_deref()
        .map(holder_sockets)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| prev::trusted_socket(s).is_ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let adopt = paths.state.join("adopt.json");
    write(&adopt, json!({"holders": holders}).to_string().as_bytes())?;
    write(
        &paths.state.join(prev::IMPORTED),
        json!({"from": found.dir.to_string_lossy(), "ms": regina_core::store::now_ms()}).to_string().as_bytes(),
    )?;
    // Only once the import is recorded: a failed one leaves the app's hosts
    // as they were. The previous core has stopped answering (handed over above).
    drop_stale_app_hosts(paths, found, &mut report);
    Ok((holders, report, lock))
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("from", None, Value), ("auto", None, Flag), ("check", None, Flag), ("force", None, Flag)], false)?;
    no_extra(&p.pos, 0)?;
    let paths = ctx.paths()?;
    let found = match (p.value("from"), p.has("auto")) {
        (Some(_), true) => return Err(usage("--from and --auto: give one")),
        (Some(dir), false) => {
            let dir = PathBuf::from(dir);
            let Some(f) = prev::describe(&dir) else {
                return Err(usage(format!(
                    "{} is not a server's state folder of this user (core.json with an id, terminals.json or core.lock, nothing writable by others)",
                    dir.display()
                )));
            };
            f
        }
        (None, true) => match auto(&paths)? {
            Some(f) => f,
            None if p.has("check") => {
                ctx.print(&json!({"previous_state": null}), |_| "no previous server state here".into());
                return Ok(0);
            }
            None => return Err(RpcError::not_found("no previous server state folder found in this user's state folders").hint("rgn migrate --from <dir> names one")),
        },
        (None, false) => return Err(usage("the following required arguments were not provided: --from <STATE DIR> (or --auto)")),
    };
    if p.has("check") {
        // What the core offers: nothing once something was imported or this session has terminals.
        let offered = !paths.state.join(prev::IMPORTED).exists() && own_terminals(&paths).0 == 0;
        // What would happen to the previous config's direct listener (never a value).
        let mut r = Report::default();
        import_config(&found, &paths, &mut r, false);
        let preview: Map<String, Value> = r
            .listener
            .iter()
            .map(|(k, s)| (k.to_string(), Value::String(if s.starts_with(CARRIED) { format!("would be {s}") } else { s.clone() })))
            .collect();
        let config = if r.config == "copied" { "would be copied" } else { r.config };
        let v = json!({"previous_state": if offered { found.api() } else { Value::Null }, "config": config, "listener": preview, "left_out": r.dropped});
        ctx.print(&v, |v| {
            let mut s = if v["previous_state"].is_null() { "nothing to import here".to_string() } else { format!("previous server state: {}", found.dir.display()) };
            for (k, st) in v["listener"].as_object().into_iter().flatten() {
                s.push_str(&format!("\nconfig.toml {k}: {}", st.as_str().unwrap_or_default()));
            }
            for d in v["left_out"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                s.push_str(&format!("\nwould leave out: {d}"));
            }
            s
        });
        return Ok(0);
    }
    if std::fs::canonicalize(&found.dir).ok() == std::fs::canonicalize(&paths.state).ok() {
        return Err(usage("that is this session's own state folder"));
    }
    // A session that never had a terminal (a core that only started) is
    // replaced without --force: nothing of it would be lost but its new
    // identity. Not once that identity may be in use: phones pin its
    // certificate (a direct listener made it), other cores know it (peers,
    // machines), or something was imported here already.
    let used: Vec<&str> = [
        (own_terminals(&paths).0 > 0, "terminals"),
        (paths.state.join(prev::IMPORTED).exists(), "an earlier import"),
        (paths.state.join("quic-cert.der").exists(), "a direct-connection certificate that paired devices pin"),
        (paths.state.join("peers.json").exists() || paths.state.join("machines.json").exists(), "other cores it knows"),
    ]
    .into_iter()
    .filter_map(|(has, what)| has.then_some(what))
    .collect();
    let force = p.has("force") || used.is_empty();
    let has_state = paths.state.join("core.json").exists();
    if has_state && !force {
        // Run again after an import from this same folder: the state stays,
        // but the app's host for the previous core's old socket still goes
        // (an app launched in between may have listed it).
        let imported_from = std::fs::read(paths.state.join(prev::IMPORTED))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["from"].as_str().map(PathBuf::from));
        let same_folder = |d: PathBuf| std::fs::canonicalize(d).ok().is_some_and(|d| std::fs::canonicalize(&found.dir).ok() == Some(d));
        let mut r = Report::default();
        if imported_from.is_some_and(same_folder) {
            drop_stale_app_hosts(&paths, &found, &mut r);
            // An import made before the listener keys were carried (or while
            // config.toml could not take them): they are added now, never over
            // a value this computer's config already has.
            import_config(&found, &paths, &mut r, true);
        }
        // Said in the error itself: with --json, stderr stays one JSON line.
        let mut removed: String = r.stale_hosts.iter().map(|h| format!("; removed the app's host for the previous core: {h}")).collect();
        let carried = r.carried();
        if !carried.is_empty() {
            removed.push_str(&format!(
                "; added from the previous config.toml to {}: {} (rgn server restart binds the direct listener)",
                paths.config.display(),
                carried.join(", ")
            ));
        }
        for d in r.dropped.iter().filter(|d| d.contains("direct listener")) {
            removed.push_str(&format!("; {d}"));
        }
        return Err(usage(format!(
            "{} already has a core's state of its own ({}): importing would replace its identity",
            paths.state.display(),
            used.join(", ")
        ))
        .hint(format!("--force replaces it (paired devices pair again){removed}")));
    }
    // No core starts here (an autostart, a holder) until the import is done.
    mkdir_private(&paths.state).map_err(|e| io(&paths.state, e))?;
    let marker = Marker::new(&paths)?;
    let from = found.dir.to_string_lossy().into_owned();
    let (holders, report, lock) = match import(&paths, &found, force) {
        Ok(x) => {
            let _ = std::fs::remove_file(paths.state.join(prev::IMPORT_ERROR));
            x
        }
        Err(e) => {
            // Said where the apps look (server.status.import_error), not only here.
            prev::record_import_error(&paths.state, &from, &e.kind, &e.message, &e.hint);
            return Err(e);
        }
    };
    drop(marker);
    drop(lock);
    let mut v = ctx.call("server.status", json!({}))?;
    v["migrated"] = json!({
        "from": found.dir.to_string_lossy(), "holders": holders.len(), "screens": report.screens,
        "layout_renamed": report.renamed_docs, "labels_renamed": report.renamed_labels,
        "config": report.config, "app_files": report.app_files, "left_out": report.dropped,
        "stale_hosts_removed": report.stale_hosts, "listener": report.listener_json(),
    });
    ctx.print(&v, |v| {
        let mut s = crate::server::human_status(v);
        s.push_str(&format!("\nimported {}", found.dir.display()));
        for h in v["migrated"]["stale_hosts_removed"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            s.push_str(&format!("\nremoved the app's host for the previous core: {h}"));
        }
        for (k, st) in v["migrated"]["listener"].as_object().into_iter().flatten() {
            s.push_str(&format!("\nconfig.toml {k}: {}", st.as_str().unwrap_or_default()));
        }
        for d in v["migrated"]["left_out"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            s.push_str(&format!("\nleft out: {d}"));
        }
        s
    });
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_holder_sockets() {
        let d = std::env::temp_dir().join(format!("rgn-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in ["c.sock", "c.holder.0011aabb.sock", "c.holder.sock", "c.holder.zz.sock", "d.holder.0011aabb.sock"] {
            std::fs::write(d.join(n), "").unwrap();
        }
        let got: Vec<String> = super::holder_sockets(&d.join("c.sock")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(got, vec!["c.holder.0011aabb.sock", "c.holder.sock"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    use super::{Found, drop_stale_hosts};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn found(prefix: Option<&str>, socket: Option<&str>) -> Found {
        Found {
            dir: PathBuf::from("/s/prev-core/default"),
            prefix: prefix.map(String::from),
            config: None,
            app_home: None,
            socket: socket.map(PathBuf::from),
            terminals: 0,
            live: 0,
        }
    }

    const OWN: &str = "/run/user/1000/regina-core/default.sock";
    const OLD: &str = "/run/user/1000/prev-core/default.sock";

    /// The app's host list after a migration: "This computer" still on the
    /// previous core's socket, a paired remote host, this computer's new core.
    fn hosts() -> serde_json::Value {
        json!({
            "version": 1, "next_id": 4, "old_import_version": 2,
            "hosts": [
                {"id": "h1", "name": "This computer", "address": "", "port": 0, "local_socket": OLD, "core_id": "0123456789abcdef0123456789abcdef"},
                {"id": "h2", "name": "the remote host", "address": "100.64.0.3", "port": 7300, "quic_candidates": ["100.64.0.3:7300"], "local_socket": "", "core_id": "fedcba9876543210fedcba9876543210"},
                {"id": "h3", "name": "This computer", "address": "", "port": 0, "local_socket": OWN},
            ]
        })
    }

    fn ids(v: &serde_json::Value) -> Vec<&str> {
        v["hosts"].as_array().unwrap().iter().map(|h| h["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn drops_the_local_host_on_the_previous_cores_socket_only() {
        let mut v = hosts();
        let before = v.clone();
        let gone = drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), None), &|_| false);
        assert_eq!(gone, vec![format!("This computer ({OLD})")]);
        assert_eq!(ids(&v), ["h2", "h3"]);
        // Every other entry and field is untouched.
        assert_eq!(v["hosts"][0], before["hosts"][1]);
        assert_eq!(v["hosts"][1], before["hosts"][2]);
        for k in ["version", "next_id", "old_import_version"] {
            assert_eq!(v[k], before[k]);
        }
    }

    #[test]
    fn matches_the_socket_named_in_core_lock_too() {
        let mut v = hosts();
        v["hosts"][0]["local_socket"] = json!("/tmp/custom/old.sock");
        let gone = drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), Some("/tmp/custom/old.sock")), &|_| false);
        assert_eq!(gone.len(), 1);
        assert_eq!(ids(&v), ["h2", "h3"]);
        // Without the prefix or core.lock naming it, a custom socket is kept.
        let mut v = hosts();
        v["hosts"][0]["local_socket"] = json!("/tmp/custom/old.sock");
        assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), None), &|_| false).is_empty());
        assert_eq!(ids(&v), ["h1", "h2", "h3"]);
    }

    #[test]
    fn keeps_everything_that_is_not_the_stale_local_host() {
        // A core still answering on the old socket is not stale.
        let mut v = hosts();
        assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), Some(OLD)), &|p| p == Path::new(OLD)).is_empty());
        assert_eq!(ids(&v), ["h1", "h2", "h3"]);
        // This session's own socket is never stale, even in an old-looking folder.
        let mut v = hosts();
        assert!(drop_stale_hosts(&mut v, Path::new(OLD), &found(Some("prev"), Some(OLD)), &|_| false).is_empty());
        // A previous folder with another prefix: nothing matches.
        let mut v = hosts();
        assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("other"), None), &|_| false).is_empty());
        // No prefix and no core.lock socket: nothing matches.
        let mut v = hosts();
        assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(None, None), &|_| false).is_empty());
        // A host with a route of its own besides the socket is not touched.
        for (k, val) in [("address", "10.0.0.2"), ("ssh_target", "me@box"), ("tcp_address", "10.0.0.2:7301")] {
            let mut v = hosts();
            v["hosts"][0][k] = json!(val);
            assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), Some(OLD)), &|_| false).is_empty(), "{k}");
            assert_eq!(ids(&v), ["h1", "h2", "h3"]);
        }
        // Not a host list: nothing happens.
        let mut v = json!({"something": "else"});
        assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), Some(OLD)), &|_| false).is_empty());
        assert_eq!(v, json!({"something": "else"}));
        // Candidates are a route too.
        for k in ["quic_candidates", "tcp_candidates"] {
            let mut v = hosts();
            v["hosts"][0][k] = json!(["10.0.0.2:7300"]);
            assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), Some(OLD)), &|_| false).is_empty(), "{k}");
        }
    }

    /// The folder rule names one socket: this session's, beside this
    /// session's own runtime folder. Another session of the previous product,
    /// the same name elsewhere, or a relative path is kept.
    #[test]
    fn the_folder_rule_is_this_sessions_socket_in_the_run_dir_only() {
        for other in [
            "/run/user/1000/prev-core/work.sock",
            "/home/me/prev-core/default.sock",
            "/run/user/1000/x/prev-core/default.sock",
            "prev-core/default.sock",
            "../prev-core/default.sock",
        ] {
            let mut v = hosts();
            v["hosts"][0]["local_socket"] = json!(other);
            assert!(drop_stale_hosts(&mut v, Path::new(OWN), &found(Some("prev"), None), &|_| false).is_empty(), "{other}");
            assert_eq!(ids(&v), ["h1", "h2", "h3"]);
        }
    }

    /// A previous runtime folder that is a symlink to this session's is this
    /// session's socket, even while its core is stopped (no socket file).
    #[cfg(unix)]
    #[test]
    fn a_symlinked_spelling_of_the_own_socket_is_kept() {
        let d = std::env::temp_dir().join(format!("rgn-mig-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("regina-core")).unwrap();
        std::os::unix::fs::symlink(d.join("regina-core"), d.join("prev-core")).unwrap();
        let own = d.join("regina-core/default.sock");
        let mut v = hosts();
        v["hosts"][0]["local_socket"] = json!(d.join("prev-core/default.sock").to_string_lossy());
        let kept = drop_stale_hosts(&mut v, &own, &found(Some("prev"), None), &|_| false);
        std::fs::remove_dir_all(&d).unwrap();
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(ids(&v), ["h1", "h2", "h3"]);
    }

    const OLD_TOKEN: &str = "previous-token-0123456789";

    fn parse(t: &str) -> regina_core::config::Config {
        regina_core::config::Config::parse(t, Path::new("/c/config.toml")).unwrap()
    }

    /// Each listener key of the previous config: carried when this computer's
    /// config lacks it, kept when it has one, left out when the core would
    /// refuse it. No status ever holds a value.
    #[test]
    fn plans_which_listener_keys_to_carry() {
        let old = parse(&format!(
            "quic_listen = \"100.64.0.5:4433\"\ntcp_listen = \"box:4434\"\nquic_auth_token = \"{OLD_TOKEN}\"\n[[quic_clients]]\nname = \"p\"\ntoken_sha256 = \"{}\"\n",
            "ab".repeat(32)
        ));
        let (add, status) = super::plan_carry(&old, Some(&parse("notes = true\n")));
        assert_eq!(add.quic_listen.as_deref(), Some("100.64.0.5:4433"));
        assert_eq!(add.tcp_listen, None, "a host name is not an IP literal");
        assert_eq!(add.quic_auth_token.as_deref(), Some(OLD_TOKEN));
        assert_eq!(add.quic_clients.len(), 1);
        let st: std::collections::HashMap<_, _> = status.into_iter().collect();
        assert_eq!(st["quic_listen"], "carried");
        assert_eq!(st["tcp_listen"], "left out: not an IP address and port");
        assert_eq!(st["quic_auth_token"], "carried (redacted)");
        assert_eq!(st["quic_clients"], "carried (1)");
        assert!(!format!("{st:?}").contains(OLD_TOKEN));
        // This computer's own values win.
        let mine = parse("quic_listen = \"127.0.0.1:9\"\nquic_auth_token = \"this-computers-token-0123\"\n[[quic_clients]]\nname = \"q\"\ntoken_sha256 = \"x\"\n");
        let (add, status) = super::plan_carry(&old, Some(&mine));
        assert!(add.quic_listen.is_none() && add.quic_auth_token.is_none() && add.quic_clients.is_empty());
        assert!(status.iter().filter(|(k, _)| *k != "tcp_listen").all(|(_, s)| s == "kept existing"), "{status:?}");
        // A token the core refuses is never carried.
        let (add, status) = super::plan_carry(&parse("quic_auth_token = \"short-1\"\n"), None);
        assert!(add.quic_auth_token.is_none());
        assert_eq!(status, vec![("quic_auth_token", "left out: shorter than 16 characters (the core refuses it)".to_string())]);
    }

    /// The import adds the keys to an existing config.toml, keeping its own
    /// lines, mode 0600; again, it changes nothing; a managed file is left alone.
    #[cfg(unix)]
    #[test]
    fn carries_the_keys_into_an_existing_config() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-mig-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("prev-core")).unwrap();
        std::fs::create_dir_all(d.join("regina-core")).unwrap();
        let old = d.join("prev-core/config.toml");
        std::fs::write(&old, format!("shell = [\"/bin/old\"]\nquic_listen = \"127.0.0.1:4433\"\nquic_auth_token = \"{OLD_TOKEN}\"\n")).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut f = found(Some("prev"), None);
        f.config = Some(old.clone());
        let paths = super::Paths {
            session: "c".into(),
            state: d.join("state"),
            config_dir: d.join("regina-core"),
            config: d.join("regina-core/config.toml"),
            socket: d.join("c.sock"),
            holder_base: d.join("c.holder.sock"),
        };
        let mine = "# mine\nhistory_mb = 3\n\n[[resume_rules]]\nprogram = \"x\"\n";
        std::fs::write(&paths.config, mine).unwrap();
        std::fs::set_permissions(&paths.config, std::fs::Permissions::from_mode(0o644)).unwrap();
        // --check: says so, writes nothing.
        let mut r = super::Report::default();
        super::import_config(&f, &paths, &mut r, false);
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), mine);
        let mut r = super::Report::default();
        super::import_config(&f, &paths, &mut r, true);
        assert_eq!(r.config, "kept");
        assert_eq!(r.carried(), vec!["quic_listen".to_string(), "quic_auth_token (redacted)".to_string()]);
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert!(text.starts_with("# mine\nhistory_mb = 3\n") && text.contains("[[resume_rules]]") && text.contains(OLD_TOKEN), "{text}");
        assert!(!text.contains("/bin/old"), "only the listener keys");
        assert_eq!(std::fs::metadata(&paths.config).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!format!("{:?}{}", r.dropped, r.listener_json()).contains(OLD_TOKEN));
        // Again: everything is kept, nothing written.
        let mut r = super::Report::default();
        super::import_config(&f, &paths, &mut r, true);
        assert!(r.carried().is_empty() && r.listener.iter().all(|(_, s)| s == "kept existing"), "{:?}", r.listener);
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), text);
        // A managed file: not written, the lines to add said without the token.
        let managed = "# managed by agent-infra\nhistory_mb = 3\n";
        std::fs::write(&paths.config, managed).unwrap();
        let mut r = super::Report::default();
        super::import_config(&f, &paths, &mut r, true);
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), managed);
        assert!(r.carried().is_empty());
        let said = r.dropped.join("\n");
        assert!(said.contains("managed") && said.contains("quic_listen = \"127.0.0.1:4433\"") && !said.contains(OLD_TOKEN), "{said}");
        // No config here yet: copied whole, a short token left out.
        std::fs::remove_file(&paths.config).unwrap();
        std::fs::write(&old, "shell = [\"/bin/old\"]\nquic_auth_token = \"short-1\"\n").unwrap();
        let mut r = super::Report::default();
        super::import_config(&f, &paths, &mut r, true);
        assert_eq!(r.config, "copied");
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert!(text.contains("/bin/old") && !text.contains("short-1"), "{text}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Only a missing socket or one nothing listens on is "not answering".
    #[cfg(unix)]
    #[test]
    fn a_socket_that_cannot_be_checked_counts_as_answering() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-mig-ans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("closed")).unwrap();
        assert!(!super::core_answers(&d.join("missing.sock")));
        // A socket file with no listener.
        drop(std::os::unix::net::UnixListener::bind(d.join("dead.sock")).unwrap());
        assert!(!super::core_answers(&d.join("dead.sock")));
        // A folder that cannot be searched: unknown, so kept (root searches anything).
        std::fs::set_permissions(d.join("closed"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let root = unsafe { libc::getuid() } == 0;
        let closed = super::core_answers(&d.join("closed/x.sock"));
        std::fs::set_permissions(d.join("closed"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert!(root || closed);
    }
}
