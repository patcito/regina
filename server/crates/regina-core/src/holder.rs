//! The core's side of the holder protocol (COMPAT H1, H2): starting holders,
//! talking to them, and adopting the ones a previous core left.

use crate::core::Core;
use crate::local::{ReadHalf, WriteHalf};
use regina_proto::holder::{self as hp, Msg};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, oneshot};

pub struct HolderLink {
    pub instance: String,
    pub pid: u32,
    pub build: String,
    pub socket: PathBuf,
    pub current: AtomicBool,
    pub draining: AtomicBool,
    pub alive: AtomicBool,
    write: WriteHalf,
    /// Bytes waiting for the socket, and whether the flusher owns the order now.
    out: Mutex<(Vec<u8>, bool)>,
    out_wake: Notify,
    spawns: Mutex<HashMap<u32, oneshot::Sender<Result<Value, String>>>>,
    fg: Mutex<HashMap<u32, VecDeque<oneshot::Sender<i32>>>>,
    bye: Mutex<Option<oneshot::Sender<()>>>,
}

/// What a holder said when we said HELLO.
pub struct Welcome {
    pub link: Arc<HolderLink>,
    pub previous: String,
    /// id -> (WELCOME entry, tail bytes)
    pub terminals: Vec<(Value, Vec<u8>)>,
    pub read: ReadHalf,
    pub dec: hp::Decoder,
}

impl HolderLink {
    /// Sends one message; never blocks (a backlog is flushed by a task).
    pub fn send(&self, kind: u8, terminal: u32, payload: &[u8]) -> bool {
        if !self.alive.load(Ordering::Relaxed) {
            return false;
        }
        let mut out = self.out.lock().unwrap();
        if out.0.is_empty() && !out.1 {
            let msg = hp::encode(kind, terminal, payload);
            let mut at = 0;
            while at < msg.len() {
                match self.write.try_write(&msg[at..]) {
                    Ok(n) => at += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.alive.store(false, Ordering::Relaxed);
                        return false;
                    }
                }
            }
            if at < msg.len() {
                out.0.extend_from_slice(&msg[at..]);
                out.1 = true;
                self.out_wake.notify_one();
            }
        } else {
            hp::encode_into(&mut out.0, kind, terminal, payload);
            out.1 = true;
            self.out_wake.notify_one();
        }
        true
    }

    async fn flusher(self: Arc<Self>) {
        loop {
            self.out_wake.notified().await;
            loop {
                if !self.alive.load(Ordering::Relaxed) {
                    return;
                }
                let pending = {
                    let mut o = self.out.lock().unwrap();
                    if o.0.is_empty() {
                        // Direct writes may go again: nothing is waiting.
                        o.1 = false;
                        break;
                    }
                    std::mem::take(&mut o.0)
                };
                // Senders append behind `pending` while `o.1` is set.
                let mut at = 0;
                while at < pending.len() {
                    if self.write.writable().await.is_err() {
                        self.alive.store(false, Ordering::Relaxed);
                        return;
                    }
                    match self.write.try_write(&pending[at..]) {
                        Ok(n) => at += n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => {
                            self.alive.store(false, Ordering::Relaxed);
                            return;
                        }
                    }
                }
            }
        }
    }

    pub async fn spawn(&self, id: u32, req: Value, timeout: Duration) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.spawns.lock().unwrap().insert(id, tx);
        if !self.send(hp::SPAWN, id, &serde_json::to_vec(&req).unwrap()) {
            self.spawns.lock().unwrap().remove(&id);
            return Err("the holder is gone".into());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("the holder is gone".into()),
            Err(_) => {
                self.spawns.lock().unwrap().remove(&id);
                Err("timeout".into())
            }
        }
    }

    /// The foreground process group of a terminal (-1: none or unknown).
    pub async fn foreground(&self, id: u32) -> i32 {
        let (tx, rx) = oneshot::channel();
        self.fg.lock().unwrap().entry(id).or_default().push_back(tx);
        if !self.send(hp::FOREGROUND, id, b"") {
            return -1;
        }
        tokio::time::timeout(Duration::from_secs(2), rx).await.ok().and_then(|r| r.ok()).unwrap_or(-1)
    }

    /// GOODBYE ("handover" or "shutdown"), waiting for BYE.
    pub async fn goodbye(&self, how: &str, wait: Duration) {
        if let Some(rx) = self.send_goodbye(how) {
            let _ = tokio::time::timeout(wait, rx).await;
        }
    }

    /// Sends GOODBYE; the receiver resolves when BYE came back, after every
    /// OUTPUT the holder sent before it was applied (None: the link is gone).
    pub fn send_goodbye(&self, how: &str) -> Option<oneshot::Receiver<()>> {
        let (tx, rx) = oneshot::channel();
        *self.bye.lock().unwrap() = Some(tx);
        self.send(hp::GOODBYE, 0, &serde_json::to_vec(&json!(how)).unwrap()).then_some(rx)
    }

    pub fn info(&self, terminals: usize) -> Value {
        json!({"instance": self.instance, "pid": self.pid, "terminals": terminals, "current": self.current.load(Ordering::Relaxed)})
    }
}

async fn read_msg(r: &mut ReadHalf, dec: &mut hp::Decoder, buf: &mut [u8]) -> Option<Msg> {
    loop {
        match dec.next_msg() {
            Ok(Some(m)) => return Some(m),
            Ok(None) => {}
            Err(_) => return None,
        }
        match r.read(buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => dec.push(&buf[..n]),
        }
    }
}

/// Connects to a holder socket and says HELLO; reads WELCOME and the tails.
pub async fn hello(socket: &Path) -> Option<Welcome> {
    let (mut read, mut write) = tokio::time::timeout(Duration::from_secs(2), crate::local::connect(socket)).await.ok()?.ok()?;
    // A holder runs as this user; anything else at a holder path is not one.
    // (On Windows the pipe client already checked the server's user.)
    #[cfg(unix)]
    if AsRef::<tokio::net::UnixStream>::as_ref(&read).peer_cred().ok().map(|c| c.uid()) != Some(unsafe { libc::getuid() }) {
        crate::log(&format!("{}: not a holder of this user, not adopted", socket.display()));
        return None;
    }
    write.write_all(&hp::encode(hp::HELLO, 0, br#"{"version":1,"tail_offsets":true}"#)).await.ok()?;
    let mut dec = hp::Decoder::default();
    let mut buf = vec![0u8; 256 * 1024];
    let w = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut read, &mut dec, &mut buf)).await.ok()??;
    if w.kind != hp::WELCOME {
        return None;
    }
    let v: Value = serde_json::from_slice(&w.payload).ok()?;
    let mut terminals = Vec::new();
    for t in v["terminals"].as_array().cloned().unwrap_or_default() {
        let m = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut read, &mut dec, &mut buf)).await.ok()??;
        let tail = if m.kind == hp::TAIL { m.payload } else { Vec::new() };
        terminals.push((t, tail));
    }
    let link = Arc::new(HolderLink {
        instance: v["instance"].as_str().unwrap_or_default().to_string(),
        pid: v["pid"].as_u64().unwrap_or(0) as u32,
        build: v["build"].as_str().unwrap_or_default().to_string(),
        socket: socket.to_path_buf(),
        current: AtomicBool::new(false),
        draining: AtomicBool::new(v["draining"] == true),
        alive: AtomicBool::new(true),
        write,
        out: Mutex::new((Vec::new(), false)),
        out_wake: Notify::new(),
        spawns: Mutex::new(HashMap::new()),
        fg: Mutex::new(HashMap::new()),
        bye: Mutex::new(None),
    });
    tokio::spawn(link.clone().flusher());
    Some(Welcome { link, previous: v["previous"].as_str().unwrap_or("none").to_string(), terminals, read, dec })
}

/// Reads holder messages until the link ends, then reports the loss.
pub fn run_reader(core: &Arc<Core>, link: Arc<HolderLink>, mut read: ReadHalf, mut dec: hp::Decoder) {
    let core = Arc::downgrade(core);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 256 * 1024];
        while let Some(m) = read_msg(&mut read, &mut dec, &mut buf).await {
            let Some(core) = core.upgrade() else { return };
            match m.kind {
                hp::OUTPUT => {
                    if let Some(t) = core.term(m.terminal) {
                        t.on_output(&m.payload);
                    }
                }
                hp::SPAWNED | hp::SPAWN_FAILED => {
                    let v: Value = serde_json::from_slice(&m.payload).unwrap_or(Value::Null);
                    let r = if m.kind == hp::SPAWNED { Ok(v) } else { Err(v["error"].as_str().unwrap_or("spawn failed").to_string()) };
                    if let Some(tx) = link.spawns.lock().unwrap().remove(&m.terminal) {
                        let _ = tx.send(r);
                    }
                }
                hp::EXITED => {
                    let v: Value = serde_json::from_slice(&m.payload).unwrap_or(Value::Null);
                    if let Some(t) = core.term(m.terminal) {
                        let held_here = t.lock().holder.as_ref().is_some_and(|h| Arc::ptr_eq(h, &link));
                        if held_here {
                            t.on_exit(v["code"].as_i64().map(|c| c as i32), v["signal"].as_i64().map(|s| s as i32), None);
                        }
                    } else {
                        link.send(hp::RELEASE, m.terminal, b"");
                    }
                }
                hp::TERMIOS => {
                    if let (Some(t), Some(f)) = (core.term(m.terminal), m.payload.first()) {
                        t.on_termios(*f);
                    }
                }
                hp::FOREGROUND_IS => {
                    let pg = serde_json::from_slice::<Value>(&m.payload).ok().and_then(|v| v["pgid"].as_i64()).unwrap_or(-1) as i32;
                    if let Some(q) = link.fg.lock().unwrap().get_mut(&m.terminal)
                        && let Some(tx) = q.pop_front()
                    {
                        let _ = tx.send(pg);
                    }
                }
                hp::BYE => {
                    if let Some(tx) = link.bye.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    link.alive.store(false, Ordering::Relaxed);
                    return;
                }
                _ => {}
            }
        }
        link.alive.store(false, Ordering::Relaxed);
        if let Some(core) = core.upgrade() {
            core.holder_lost(&link);
        }
    });
}

/// Starts a new holder process beside the core's socket and connects to it.
pub async fn start(core: &Arc<Core>) -> Result<Welcome, String> {
    let socket = regina_holder::new_socket_path(&core.paths.holder_base);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(core.paths.holder_log()).map_err(|e| e.to_string())?;
    crate::platform::spawn_detached(&exe, &["hold", "--socket", &socket.to_string_lossy()], log, "regina-hold", core).map_err(|e| e.to_string())?;
    for _ in 0..500 {
        if crate::local::may_listen(&socket)
            && let Some(w) = hello(&socket).await
        {
            #[cfg(windows)]
            record(&core.paths, &socket);
            return Ok(w);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err("the holder did not start".into())
}

/// `<state>/holder-pipes`: the holder pipes this session's cores started,
/// one per line. Windows can list `\\.\pipe\`, but not every system that
/// runs Windows programs can, and adoption must not depend on it.
#[cfg(windows)]
fn recorded_file(paths: &crate::paths::Paths) -> PathBuf {
    paths.file("holder-pipes")
}

/// The recorded holder pipes that still answer to a pipe name (stale ones
/// are dropped from the file).
#[cfg(windows)]
pub fn recorded(paths: &crate::paths::Paths) -> Vec<PathBuf> {
    let base_name = paths.holder_base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let text = std::fs::read_to_string(recorded_file(paths)).unwrap_or_default();
    let mut live: Vec<PathBuf> = text
        .lines()
        .map(PathBuf::from)
        .filter(|p| p.file_name().is_some_and(|n| hp::is_holder_socket(&base_name, &n.to_string_lossy())))
        .filter(|p| regina_holder::pipe::exists(p))
        .collect();
    live.dedup();
    let _ = rewrite_recorded(paths, &live);
    live
}

#[cfg(windows)]
fn record(paths: &crate::paths::Paths, socket: &Path) {
    let text = std::fs::read_to_string(recorded_file(paths)).unwrap_or_default();
    let mut all: Vec<PathBuf> = text.lines().map(PathBuf::from).collect();
    if !all.iter().any(|p| p == socket) {
        all.push(socket.to_path_buf());
        let _ = rewrite_recorded(paths, &all);
    }
}

#[cfg(windows)]
fn rewrite_recorded(paths: &crate::paths::Paths, all: &[PathBuf]) -> std::io::Result<()> {
    let text: String = all.iter().map(|p| format!("{}\n", p.display())).collect();
    crate::store::write_atomic(&recorded_file(paths), text.as_bytes())
}

/// Every holder socket beside the base (P5).
pub fn list_sockets(base: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let base_name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        regina_holder::pipe::list("")
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| hp::is_holder_socket(&base_name, &n.to_string_lossy())))
            .collect()
    }
    #[cfg(not(windows))]
    list_socket_files(base)
}

#[cfg(not(windows))]
fn list_socket_files(base: &Path) -> Vec<PathBuf> {
    let Some(dir) = base.parent() else { return Vec::new() };
    let base_name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| hp::is_holder_socket(&base_name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}
