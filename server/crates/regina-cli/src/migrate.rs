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
use crate::terminal::no_extra;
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

/// The previous core's config.toml, when this session has none: direct
/// listeners and the pairing token come along, so paired phones keep working.
fn import_config(found: &Found, paths: &Paths, r: &mut Report) {
    let Some(old) = &found.config else {
        r.config = "none";
        return;
    };
    if paths.config.exists() {
        r.config = "kept";
        r.dropped.push(format!("{}: this computer already has {}; the previous config was not merged", old.display(), paths.config.display()));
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
    if regina_core::config::Config::parse(&text, &paths.config).is_err() {
        r.config = "skipped";
        r.dropped.push(format!("{}: not a valid config.toml", old.display()));
        return;
    }
    if mkdir_private(&paths.config_dir).is_err() || regina_core::store::write_atomic(&paths.config, text.as_bytes()).is_err() {
        r.config = "skipped";
        r.dropped.push(format!("{}: could not be written", paths.config.display()));
        return;
    }
    r.config = "copied";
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
    import_config(found, paths, &mut report);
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
        let v = json!({"previous_state": if offered { found.api() } else { Value::Null }});
        ctx.print(&v, |v| if v["previous_state"].is_null() { "nothing to import here".into() } else { format!("previous server state: {}", found.dir.display()) });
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
        return Err(usage(format!(
            "{} already has a core's state of its own ({}): importing would replace its identity",
            paths.state.display(),
            used.join(", ")
        ))
        .hint("--force replaces it (paired devices pair again)"));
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
    });
    ctx.print(&v, |v| {
        let mut s = crate::server::human_status(v);
        s.push_str(&format!("\nimported {}", found.dir.display()));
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
}
