//! Forwards, tunnels, puts and copies across a line (COMPAT M8).

use super::Machine;
use super::line::{Line, LineChan};
use crate::api::{Ctx, need_str, str_param, u64_param};
use crate::conn::Chan;
use crate::core::Core;
use crate::outbox::Outbox;
use base64::Engine;
use bytes::Bytes;
use regina_proto::frame;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const WINDOW: i64 = 256 * 1024;
const PIECE: usize = 16 * 1024;

/// Forwards one core keeps at most (saved or not): `forward.add` refuses more,
/// and a saved list longer than this restores only the first ones.
pub const MAX_FORWARDS: usize = 64;
/// The saved forwards (COMPAT M8, S6).
const FILE: &str = "forwards.json";
/// Retry delays of a saved forward whose port could not be bound again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

pub struct Forward {
    pub local: u16,
    pub url: String,
    /// The machine's name when the forward was made (the view shows its current one).
    pub machine: String,
    machine_id: String,
    m: Weak<Machine>,
    pub port: u16,
    pub host: Option<String>,
    /// The local address asked for: `127.0.0.1`, `::1` or `localhost` (both).
    bind: &'static str,
    pub connections: AtomicU32,
    pub created_ms: u64,
    /// Kept in forwards.json and made again when the core starts.
    persist: AtomicBool,
    /// Why the local port is not listening (a saved forward whose port is
    /// taken); retried until it binds or the forward is removed.
    error: Mutex<Option<String>>,
    /// The accept loops (one per listener) and a pending retry. Removing the
    /// forward aborts them: an abort is kept until the task next yields, so it
    /// is never lost the way a `notify_waiters` sent while a loop is between
    /// two accepts is.
    listeners: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Set by `stop` under the `listeners` lock: a bind that finishes after
    /// the forward was removed (restore, retry) closes its sockets instead
    /// of starting an accept loop nothing would ever stop.
    stopped: AtomicBool,
}

impl Forward {
    /// Stops accepting: aborts every accept loop and hands their handles back
    /// so a caller can wait until the listening sockets are closed.
    fn stop(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let mut g = self.listeners.lock().unwrap();
        self.stopped.store(true, Ordering::SeqCst);
        let hs = std::mem::take(&mut *g);
        drop(g);
        for h in &hs {
            h.abort();
        }
        hs
    }

    fn machine_name(&self) -> String {
        self.m.upgrade().map(|m| m.name()).unwrap_or_else(|| self.machine.clone())
    }

    /// `active` (listening, the machine's line is up), `waiting` (listening,
    /// the line is down: a new connection waits for the redial) or `failed`
    /// (the local port cannot be listened on; retried), with the reason.
    fn state(&self) -> (&'static str, Option<String>) {
        if let Some(e) = self.error.lock().unwrap().clone() {
            return ("failed", Some(e));
        }
        match self.m.upgrade().map(|m| m.line().is_some()) {
            Some(true) => ("active", None),
            _ => ("waiting", Some("link down".into())),
        }
    }

    fn view(&self) -> Value {
        let (state, reason) = self.state();
        let mut v = json!({
            "local": self.local, "url": self.url, "machine": self.machine_name(), "port": self.port,
            "connections": self.connections.load(Ordering::Relaxed), "created_ms": self.created_ms,
            "persist": self.persist.load(Ordering::Relaxed), "state": state, "reason": reason,
        });
        if let Some(h) = &self.host {
            v["host"] = json!(h);
        }
        v
    }

    fn saved(&self) -> Saved {
        Saved {
            machine: self.machine_name(),
            machine_id: self.machine_id.clone(),
            port: self.port,
            host: self.host.clone(),
            local_addr: self.bind.to_string(),
            local: self.local,
            created_ms: self.created_ms,
        }
    }
}

/// One saved forward (forwards.json).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Saved {
    machine: String,
    #[serde(default)]
    machine_id: String,
    port: u16,
    #[serde(default)]
    host: Option<String>,
    /// `127.0.0.1`, `::1` or `localhost`: never anything else (checked on load).
    local_addr: String,
    local: u16,
    #[serde(default)]
    created_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedFile {
    version: u32,
    forwards: Vec<Saved>,
}

fn event(core: &Core, change: &str, f: &Forward) {
    let mut d = f.view();
    d["change"] = json!(change);
    core.events.emit("forward", None, crate::events::Subject::Core, d, None);
}

fn far_host(h: Option<&str>) -> Result<Option<String>, RpcError> {
    match h {
        None => Ok(None),
        Some("127.0.0.1") => Ok(Some("127.0.0.1".into())),
        Some("::1") | Some("[::1]") => Ok(Some("::1".into())),
        Some(h) => Err(RpcError::invalid(format!("host must be 127.0.0.1, ::1 or [::1], not {h:?}"))),
    }
}

/// The local address asked for: what to bind, how the URL names it. Loopback only.
fn local_addr(local: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match local {
        "127.0.0.1" => Some(("127.0.0.1", "127.0.0.1", "127.0.0.1")),
        "::1" | "[::1]" => Some(("::1", "::1", "[::1]")),
        "localhost" => Some(("localhost", "127.0.0.1", "localhost")),
        _ => None,
    }
}

/// Listens on `bind` port `port` (0: any); `localhost` also on ::1 at the same port.
async fn listen(bind: &str, ip: &str, port: u16) -> std::io::Result<Vec<tokio::net::TcpListener>> {
    let first = tokio::net::TcpListener::bind((ip, port)).await?;
    let lport = first.local_addr()?.port();
    let mut out = vec![first];
    if bind == "localhost"
        && let Ok(l) = tokio::net::TcpListener::bind(("::1", lport)).await
    {
        out.push(l);
    }
    Ok(out)
}

fn spawn_accepts(core: &Arc<Core>, f: &Arc<Forward>, ls: Vec<tokio::net::TcpListener>) {
    // Spawned under the lock: a stop() cannot run between two spawns and miss one,
    // and a forward already stopped gets none (its sockets close here).
    let mut hs = f.listeners.lock().unwrap();
    if f.stopped.load(Ordering::SeqCst) {
        return;
    }
    for lst in ls {
        hs.push(tokio::spawn(accept_loop(Arc::downgrade(core), f.m.clone(), f.clone(), lst)));
    }
}

pub async fn add(ctx: &Ctx, p: &Value) -> RpcResult {
    if ctx.peer().is_some() {
        return Err(RpcError::new("denied", "a core that dialed in cannot add forwards here"));
    }
    let core = &ctx.core;
    let on = need_str(p, "on")?;
    let port = u64_param(p, "port")?.filter(|p| (1..=65535).contains(p)).ok_or_else(|| RpcError::invalid("port must be 1-65535"))? as u16;
    let host = far_host(str_param(p, "host")?)?;
    // Saved and made again at the next start unless asked not to (feature forward_persist).
    let persist = match p.get("persist") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(RpcError::invalid("persist must be true or false")),
    };
    if host.is_some() && let Some(m) = core.machines.find(on) && let Some(l) = m.line() && !l.has("forward_loopback_host") {
        let n = m.name();
        return Err(RpcError::new("needs_update", format!("{n}'s rgn is older and has no forward host")).hint(format!("rgn machine update {n}")));
    }
    if on == core.ident.id || on == core.ident.name {
        return Err(RpcError::refused("a forward onto this core itself would loop").hint("forward a port of another machine"));
    }
    let m = core.machines.find(on).ok_or_else(|| super::route::unknown(&core.machines, on))?;
    // A temporary machine is not saved, so neither are its forwards.
    let persist = persist && !m.rec.lock().unwrap().temporary;
    let existing = core.machines.forwards.lock().unwrap().iter().find(|f| Weak::ptr_eq(&f.m, &Arc::downgrade(&m)) && f.port == port && f.host == host).cloned();
    if let Some(f) = existing {
        // Asked again to keep it: from now on it is saved.
        if persist && !f.persist.swap(true, Ordering::Relaxed) {
            save(core);
        }
        let mut v = f.view();
        v["created"] = json!(false);
        return Ok(v);
    }
    if core.machines.forwards.lock().unwrap().len() >= MAX_FORWARDS {
        return Err(RpcError::new("too_many", format!("at most {MAX_FORWARDS} forwards")).hint("rgn forward rm <local> first"));
    }
    let l = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await?;
    let same_host = l.hello["host_id"].as_str() == Some(core.host_id.as_str());
    let local = str_param(p, "local")?.unwrap_or("127.0.0.1");
    let (bind, ip, url_host) = local_addr(local).ok_or_else(|| RpcError::invalid(format!("local must be 127.0.0.1, ::1 or localhost, not {local:?}")))?;
    let mut ls = None;
    // The same port number here when it is free, and not one another forward
    // owns (a saved one whose port is taken waits to bind it again).
    let owned = core.machines.forwards.lock().unwrap().iter().any(|f| f.local == port);
    if !same_host && !owned {
        ls = listen(bind, ip, port).await.ok();
    }
    let ls = match ls {
        Some(l) => l,
        None => listen(bind, ip, 0).await.map_err(|e| RpcError::new("io", format!("cannot listen: {e}")))?,
    };
    let lport = ls[0].local_addr().map(|a| a.port()).unwrap_or(0);
    let f = Arc::new(Forward {
        local: lport,
        url: format!("http://{url_host}:{lport}"),
        machine: m.name(),
        machine_id: m.id(),
        m: Arc::downgrade(&m),
        port,
        host: host.clone(),
        bind,
        connections: AtomicU32::new(0),
        created_ms: crate::store::now_ms(),
        persist: AtomicBool::new(persist),
        error: Mutex::new(None),
        listeners: Mutex::new(Vec::new()),
        stopped: AtomicBool::new(false),
    });
    {
        // Checked again under the lock: two adds at once (or a restore) must not
        // pass the cap or make the same forward twice.
        let mut fs = core.machines.forwards.lock().unwrap();
        if let Some(e) = fs.iter().find(|e| Weak::ptr_eq(&e.m, &f.m) && e.port == port && e.host == host).cloned() {
            drop(fs);
            if persist && !e.persist.swap(true, Ordering::Relaxed) {
                save(core);
            }
            let mut v = e.view();
            v["created"] = json!(false);
            return Ok(v);
        }
        if fs.len() >= MAX_FORWARDS {
            return Err(RpcError::new("too_many", format!("at most {MAX_FORWARDS} forwards")).hint("rgn forward rm <local> first"));
        }
        fs.push(f.clone());
    }
    spawn_accepts(core, &f, ls);
    if persist {
        save(core);
    }
    event(core, "added", &f);
    let mut v = f.view();
    v["created"] = json!(true);
    Ok(v)
}

async fn accept_loop(core: Weak<Core>, m: Weak<Machine>, f: Arc<Forward>, l: tokio::net::TcpListener) {
    loop {
        let s = match l.accept().await {
            Ok((s, _)) => s,
            Err(_) => {
                // EMFILE and the like: do not spin.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (Some(core), Some(m)) = (core.upgrade(), m.upgrade()) else { return };
        let f2 = f.clone();
        tokio::spawn(async move {
            f2.connections.fetch_add(1, Ordering::Relaxed);
            event(&core, "connections", &f2);
            // The line may be down (a Wi-Fi switch): the listener stays bound and
            // this connection waits for the redial, up to the machine timeout.
            if let Ok(line) = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await {
                dial_tunnel(&line, s, f2.port, f2.host.clone()).await;
            }
            f2.connections.fetch_sub(1, Ordering::Relaxed);
            event(&core, "connections", &f2);
        });
    }
}

// ------------------------------------------------------ saved forwards

/// Writes forwards.json (atomic, 0600, in the private state folder): the
/// forwards made with `persist`, under their machine's current name and id.
fn save(core: &Core) {
    // One writer at a time: write_atomic's fixed `.tmp` name is not safe for two
    // at once, and the list is read inside the lock so the last write is the newest.
    static SAVING: Mutex<()> = Mutex::new(());
    let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let forwards: Vec<Saved> = core.machines.forwards.lock().unwrap().iter().filter(|f| f.persist.load(Ordering::Relaxed)).map(|f| f.saved()).collect();
    let bytes = serde_json::to_vec_pretty(&SavedFile { version: 1, forwards }).unwrap_or_default();
    if let Err(e) = crate::store::write_atomic(&core.paths.state.join(FILE), &bytes) {
        crate::log(&format!("cannot save {FILE}: {e}"));
    }
}

/// forwards.json, when it is safe to read: a regular file (not a link) owned
/// by this user and writable by no one else, that parses. Else a warning and
/// nothing (a damaged file is set aside as `.bad`).
fn load_saved(path: &std::path::Path) -> Vec<Saved> {
    let Ok(md) = std::fs::symlink_metadata(path) else { return Vec::new() };
    if !md.file_type().is_file() {
        crate::log(&format!("{}: not a regular file, ignored (forwards not restored)", path.display()));
        return Vec::new();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::getuid() };
        if md.uid() != uid || md.mode() & 0o022 != 0 {
            crate::log(&format!("{}: owned by another user or writable by others, ignored (forwards not restored)", path.display()));
            return Vec::new();
        }
    }
    crate::store::read_json_or_quarantine::<SavedFile>(path).map(|f| f.forwards).unwrap_or_default()
}

/// At start: makes the saved forwards again, on the same local port. A port
/// that is taken (or any bind error) leaves the forward `failed` with the
/// reason, retried with a back-off until it binds or is removed. Entries that
/// are not loopback, name a machine that is gone, or repeat one are dropped
/// with a log line.
pub fn restore(core: &Arc<Core>) {
    let saved = load_saved(&core.paths.state.join(FILE));
    if saved.is_empty() {
        return;
    }
    // Every forward goes into the list now, before any await: a save (an add or
    // rm meanwhile) never writes a file without the ones not bound yet.
    let mut dropped = false;
    let mut made = Vec::new();
    for (i, s) in saved.into_iter().enumerate() {
        if i >= MAX_FORWARDS {
            crate::log(&format!("{FILE}: more than {MAX_FORWARDS} forwards, the rest are not restored"));
            dropped = true;
            break;
        }
        let Some((bind, ip, url_host)) = local_addr(&s.local_addr) else {
            crate::log(&format!("{FILE}: forward with local address {:?} is not loopback, dropped", s.local_addr));
            dropped = true;
            continue;
        };
        let host = match far_host(s.host.as_deref()) {
            Ok(h) => h,
            Err(_) => {
                crate::log(&format!("{FILE}: forward with host {:?} dropped", s.host));
                dropped = true;
                continue;
            }
        };
        if s.port == 0 || s.local == 0 {
            dropped = true;
            continue;
        }
        // By the machine's id; by name only for an entry written without one. A
        // machine removed and another added under its name does not inherit it.
        let m = if s.machine_id.is_empty() { core.machines.find(&s.machine) } else { core.machines.find(&s.machine_id).filter(|m| m.id() == s.machine_id) };
        let Some(m) = m else {
            crate::log(&format!("{FILE}: machine {:?} is gone, its forward of port {} dropped", s.machine, s.port));
            dropped = true;
            continue;
        };
        let f = Arc::new(Forward {
            local: s.local,
            url: format!("http://{url_host}:{}", s.local),
            machine: m.name(),
            machine_id: m.id(),
            m: Arc::downgrade(&m),
            port: s.port,
            host,
            bind,
            connections: AtomicU32::new(0),
            created_ms: s.created_ms,
            persist: AtomicBool::new(true),
            error: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
        });
        {
            let mut fs = core.machines.forwards.lock().unwrap();
            if fs.iter().any(|e| e.local == f.local || (Weak::ptr_eq(&e.m, &f.m) && e.port == f.port && e.host == f.host)) {
                dropped = true;
                continue;
            }
            fs.push(f.clone());
        }
        made.push((f, ip));
    }
    if dropped {
        save(core);
    }
    let core = core.clone();
    tokio::spawn(async move {
        for (f, ip) in made {
            if f.stopped.load(Ordering::SeqCst) {
                continue;
            }
            match listen(f.bind, ip, f.local).await {
                Ok(ls) => spawn_accepts(&core, &f, ls),
                Err(e) => {
                    crate::log(&format!("forward {} -> {} port {}: cannot listen again: {e}; retrying", f.url, f.machine, f.port));
                    *f.error.lock().unwrap() = Some(bind_reason(&e, f.local));
                    let mut hs = f.listeners.lock().unwrap();
                    if !f.stopped.load(Ordering::SeqCst) {
                        hs.push(tokio::spawn(retry(Arc::downgrade(&core), f.clone(), ip)));
                    }
                }
            }
            event(&core, "added", &f);
        }
    });
}

fn bind_reason(e: &std::io::Error, port: u16) -> String {
    if e.kind() == std::io::ErrorKind::AddrInUse { format!("port {port} is in use here") } else { format!("cannot listen on port {port}: {e}") }
}

/// Binds a saved forward's port again, 1 s, 2 s, ... up to 30 s apart.
async fn retry(core: Weak<Core>, f: Arc<Forward>, ip: &'static str) {
    let mut wait = RETRY_FIRST;
    loop {
        tokio::time::sleep(wait).await;
        let Some(core) = core.upgrade() else { return };
        match listen(f.bind, ip, f.local).await {
            Ok(ls) => {
                *f.error.lock().unwrap() = None;
                crate::log(&format!("forward {} listens again", f.url));
                spawn_accepts(&core, &f, ls);
                event(&core, "state", &f);
                return;
            }
            Err(e) => {
                let reason = bind_reason(&e, f.local);
                let changed = f.error.lock().unwrap().replace(reason.clone()).as_deref() != Some(reason.as_str());
                if changed {
                    event(&core, "state", &f);
                }
            }
        }
        wait = (wait * 2).min(RETRY_MAX);
    }
}

/// The dialer's end of a tunnel: a local socket to a port on the machine.
struct Near {
    tx: mpsc::UnboundedSender<(u8, Vec<u8>)>,
}

impl LineChan for Near {
    fn frame(&self, kind: u8, payload: &[u8]) {
        let _ = self.tx.send((kind, payload.to_vec()));
    }
    fn lost(&self) {
        let _ = self.tx.send((frame::CLOSE, b"lost".to_vec()));
    }
}

async fn dial_tunnel(line: &Arc<Line>, sock: TcpStream, port: u16, host: Option<String>) {
    let ch = line.new_tunnel_channel();
    let (tx, mut rx) = mpsc::unbounded_channel();
    line.adopt_channel(ch, Arc::new(Near { tx }));
    let mut p = json!({"port": port, "channel": ch});
    if let Some(h) = host {
        p["host"] = json!(h);
    }
    if line.call("tunnel.open", p, Some(Duration::from_secs(15)), false, None).await.is_err() {
        line.drop_channel(ch);
        return;
    }
    let (mut rd, mut wr) = sock.into_split();
    let credit = Arc::new(AtomicI64::new(WINDOW));
    let more = Arc::new(Notify::new());
    let (l2, c2, m2) = (line.clone(), credit.clone(), more.clone());
    let up = tokio::spawn(async move {
        let mut buf = vec![0u8; PIECE];
        loop {
            while c2.load(Ordering::Relaxed) <= 0 {
                m2.notified().await;
            }
            let n = match rd.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    l2.send_frame(ch, frame::DATA, b"");
                    return;
                }
                Ok(n) => n,
            };
            c2.fetch_sub(n as i64, Ordering::Relaxed);
            l2.send_frame(ch, frame::DATA, &buf[..n]);
        }
    });
    while let Some((kind, p)) = rx.recv().await {
        match kind {
            frame::DATA => {
                if wr.write_all(&p).await.is_err() {
                    break;
                }
                line.send_frame(ch, frame::CREDIT, &(p.len() as u32).to_le_bytes());
            }
            frame::CREDIT => {
                if let Some(n) = frame::u32_at(&p, 0) {
                    credit.fetch_add(i64::from(n), Ordering::Relaxed);
                    more.notify_one();
                }
            }
            frame::CLOSE => {
                if String::from_utf8_lossy(&p).contains("eof") {
                    let _ = wr.shutdown().await;
                    continue;
                }
                break;
            }
            _ => {}
        }
    }
    up.abort();
    line.send_frame(ch, frame::CLOSE, b"");
    line.drop_channel(ch);
}

pub async fn list(ctx: &Ctx) -> RpcResult {
    let v: Vec<Value> = ctx.core.machines.forwards.lock().unwrap().iter().map(|f| f.view()).collect();
    Ok(json!({"forwards": v}))
}

pub async fn rm(ctx: &Ctx, p: &Value) -> RpcResult {
    let local = u64_param(p, "local")?.ok_or_else(|| RpcError::invalid("missing local"))? as u16;
    let f = {
        let mut fs = ctx.core.machines.forwards.lock().unwrap();
        let i = fs.iter().position(|f| f.local == local).ok_or_else(|| RpcError::not_found(format!("no forward on port {local}")))?;
        fs.remove(i)
    };
    // Answer once nothing listens on the port any more: a caller that
    // connects right after the reply is refused.
    for h in f.stop() {
        let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
    }
    if f.persist.load(Ordering::Relaxed) {
        save(&ctx.core);
    }
    event(&ctx.core, "removed", &f);
    Ok(f.view())
}

/// A machine was removed: its forwards stop and are no longer saved.
pub fn drop_machine(core: &Core, m: &Arc<Machine>) {
    let gone: Vec<Arc<Forward>> = {
        let mut fs = core.machines.forwards.lock().unwrap();
        let (gone, keep) = std::mem::take(&mut *fs).into_iter().partition(|f| Weak::ptr_eq(&f.m, &Arc::downgrade(m)));
        *fs = keep;
        gone
    };
    let saved = gone.iter().any(|f| f.persist.load(Ordering::Relaxed));
    for f in &gone {
        f.stop();
        event(core, "removed", f);
    }
    if saved {
        save(core);
    }
}

/// A machine was renamed: saved forwards follow its new name.
pub fn renamed(core: &Core) {
    if core.machines.forwards.lock().unwrap().iter().any(|f| f.persist.load(Ordering::Relaxed)) {
        save(core);
    }
}

// ---------------------------------------------------------- far side

/// The far end of a tunnel: a loopback socket here, a channel on the client's connection.
struct Far {
    out: Mutex<Outbox>,
    conn: Weak<crate::conn::Conn>,
    tx: mpsc::UnboundedSender<(u8, Vec<u8>)>,
}

impl Chan for Far {
    fn outbox(&self) -> &Mutex<Outbox> {
        &self.out
    }
    fn incoming(&self, kind: u8, payload: &[u8]) {
        if kind == frame::CREDIT
            && let Some(n) = frame::u32_at(payload, 0)
        {
            self.out.lock().unwrap().add_credit(n);
            if let Some(c) = self.conn.upgrade() {
                c.wake.notify_one();
            }
        }
        let _ = self.tx.send((kind, payload.to_vec()));
    }
    fn gone(&self) {
        let _ = self.tx.send((frame::CLOSE, Vec::new()));
    }
}

pub async fn tunnel_open(ctx: &Ctx, p: &Value) -> RpcResult {
    if !ctx.framed() {
        return Err(RpcError::new("needs_framed", "tunnel.open needs a framed connection"));
    }
    let port = u64_param(p, "port")?.filter(|p| (1..=65535).contains(p)).ok_or_else(|| RpcError::invalid("port must be 1-65535"))? as u16;
    let ch = u64_param(p, "channel")?.ok_or_else(|| RpcError::invalid("missing channel"))? as u32;
    if ch & 0x8000_0000 == 0 {
        return Err(RpcError::invalid("a tunnel channel has bit 31 set"));
    }
    let hosts: Vec<&str> = match far_host(str_param(p, "host")?)? {
        Some(h) if h == "::1" => vec!["::1"],
        Some(_) => vec!["127.0.0.1"],
        None => vec!["127.0.0.1", "::1"],
    };
    let mut last = String::new();
    let mut sock = None;
    for h in hosts {
        match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((h, port))).await {
            Ok(Ok(s)) => {
                sock = Some(s);
                break;
            }
            Ok(Err(e)) => last = e.to_string(),
            Err(_) => last = "timed out".into(),
        }
    }
    let sock = sock.ok_or_else(|| RpcError::refused(format!("nothing answers on port {port} here: {last}")))?;
    let from = sock.local_addr().map(|a| a.to_string()).unwrap_or_default();
    let (tx, rx) = mpsc::unbounded_channel();
    let far = Arc::new(Far { out: Mutex::new(Outbox { paused: true, ..Default::default() }), conn: Arc::downgrade(&ctx.conn), tx });
    ctx.conn.add_chan(ch, far.clone());
    let f2 = far.clone();
    ctx.on_reply(move || {
        f2.out.lock().unwrap().paused = false;
    });
    tokio::spawn(pump_far(far, sock, rx, ctx.conn.clone()));
    Ok(json!({"channel": ch, "from": from}))
}

async fn pump_far(far: Arc<Far>, sock: TcpStream, mut rx: mpsc::UnboundedReceiver<(u8, Vec<u8>)>, conn: Arc<crate::conn::Conn>) {
    let (mut rd, mut wr) = sock.into_split();
    let f2 = far.clone();
    let c2 = conn.clone();
    let reader = tokio::spawn(async move {
        let mut buf = vec![0u8; PIECE];
        loop {
            // Backpressure: wait while the client has not taken what we queued.
            loop {
                let q = f2.out.lock().unwrap().queued;
                if q < WINDOW as usize {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    f2.out.lock().unwrap().push_frame(frame::CLOSE, br#"{"reason":"eof"}"#.to_vec());
                    c2.wake.notify_one();
                    return;
                }
                Ok(n) => {
                    f2.out.lock().unwrap().push_data(Bytes::copy_from_slice(&buf[..n]));
                    c2.wake.notify_one();
                }
            }
        }
    });
    while let Some((kind, p)) = rx.recv().await {
        match kind {
            frame::DATA if p.is_empty() => {
                let _ = wr.shutdown().await;
            }
            frame::DATA => {
                if wr.write_all(&p).await.is_err() {
                    break;
                }
                far.out.lock().unwrap().push_frame(frame::CREDIT, (p.len() as u32).to_le_bytes().to_vec());
                conn.wake.notify_one();
            }
            frame::CLOSE => break,
            _ => {}
        }
    }
    reader.abort();
    far.out.lock().unwrap().close(Vec::new());
    conn.wake.notify_one();
}

// --------------------------------------------------------------- puts

/// `terminal.put` to a machine: pieces when it takes them, else one call.
pub async fn put(ctx: &Ctx, m: &Arc<Machine>, p: Value) -> RpcResult {
    let core = &ctx.core;
    let l = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await?;
    let to = Some(Duration::from_millis(core.config.machine_timeout_ms));
    let loc = |mut v: Value| {
        let rec = m.rec.lock().unwrap().clone();
        m.localizer(&rec, core).value(&mut v);
        v
    };
    if !l.has("put_chunks") {
        return l.call("terminal.put", p, to, false, Some(ctx.cancel.clone())).await.map(loc);
    }
    let data = B64.decode(need_str(&p, "data")?).map_err(|_| RpcError::invalid("data is not base64"))?;
    let transfer = crate::store::random_hex(16);
    l.call("terminal.put_begin", json!({"terminal": p["terminal"], "name": p["name"], "bytes": data.len(), "transfer": transfer}), to, false, None).await?;
    for (i, piece) in data.chunks(256 * 1024).enumerate() {
        let r = l.call("terminal.put_chunk", json!({"transfer": transfer, "offset": i * 256 * 1024, "data": B64.encode(piece)}), to, false, Some(ctx.cancel.clone())).await;
        if let Err(e) = r {
            l.send_json(&regina_proto::rpc::notification("terminal.put_abort", json!({"transfer": transfer})));
            return Err(e);
        }
    }
    l.call("terminal.put_finish", json!({"transfer": transfer}), to, false, None).await.map(loc)
}

// ------------------------------------------------------------- copies

enum Side {
    Local,
    Far(Arc<Machine>),
}

fn side(core: &Core, s: &Value) -> Result<Side, RpcError> {
    match s["on"].as_str().filter(|x| !x.is_empty()) {
        None => Ok(Side::Local),
        Some(x) if x == core.ident.id || x == core.ident.name => Ok(Side::Local),
        Some(x) => core.machines.find(x).map(Side::Far).ok_or_else(|| super::route::unknown(&core.machines, x)),
    }
}

async fn file_call(ctx: &Ctx, s: &Side, method: &str, mut p: Value) -> RpcResult {
    match s {
        Side::Local => {
            p.as_object_mut().map(|o| o.remove("on"));
            Box::pin(crate::api::dispatch(ctx, method, p)).await
        }
        Side::Far(m) => {
            p.as_object_mut().map(|o| o.remove("on"));
            super::forward_call(ctx, m, method, p).await
        }
    }
}

/// file.copy across machines, 1 MiB at a time, at most 4 GB.
pub async fn copy(ctx: &Ctx, from: &Value, to: &Value) -> RpcResult {
    let (src, dst) = (side(&ctx.core, from)?, side(&ctx.core, to)?);
    let transfer = crate::store::random_hex(16);
    let mut offset: u64 = 0;
    loop {
        let mut rp = json!({"path": from["path"], "offset": offset, "limit": 1 << 20});
        if let Some(c) = from.get("cwd").filter(|c| !c.is_null()) {
            rp["cwd"] = c.clone();
        }
        let r = file_call(ctx, &src, "file.read_bytes", rp).await?;
        let data = r["data"].as_str().unwrap_or_default().to_string();
        let n = B64.decode(&data).map(|d| d.len()).unwrap_or(0) as u64;
        let eof = r["eof"] == true || n == 0;
        let mut wp = json!({"path": to["path"], "transfer": transfer, "offset": offset, "data": data, "last": eof});
        if let Some(c) = to.get("cwd").filter(|c| !c.is_null()) {
            wp["cwd"] = c.clone();
        }
        let w = file_call(ctx, &dst, "file.write_bytes", wp).await?;
        offset += n;
        if offset > 4_000_000_000 {
            return Err(RpcError::new("too_big", "file.copy moves at most 4 GB"));
        }
        if eof {
            return Ok(json!({"bytes": offset, "from": from["path"], "to": w["path"]}));
        }
    }
}
