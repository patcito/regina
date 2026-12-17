//! A line to an added machine (COMPAT M1, M2): the dial (ssh, a `via`
//! command, or QUIC), the hello, then framed mode with this core as client.

use crate::conn::{BoxRead, BoxWrite};
use regina_proto::frame::{self, Decoder};
use regina_proto::rpc::{self, Incoming, RpcError};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot};

/// Something on the far side of a line that takes frames (a relayed viewer,
/// a tunnel, the event mirror).
pub trait LineChan: Send + Sync {
    fn frame(&self, kind: u8, payload: &[u8]);
    /// The line went away.
    fn lost(&self) {}
}

/// A call the far core makes back to us.
pub type Callback = Arc<dyn Fn(Arc<Line>, Option<Value>, String, Value) + Send + Sync>;

pub struct Line {
    /// The machine name at dial time (messages).
    pub name: String,
    out: mpsc::UnboundedSender<Vec<u8>>,
    even: AtomicU64,
    odd: AtomicU64,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>,
    pub chans: Mutex<HashMap<u32, Arc<dyn LineChan>>>,
    buffers: Mutex<HashMap<u32, Arc<Buffer>>>,
    pub hello: Value,
    pub features: Vec<String>,
    pub alive: AtomicBool,
    pub gone: Notify,
    last_heard: Mutex<Instant>,
    /// `quic` or `ssh` / `via`.
    pub how: &'static str,
    keep: Mutex<Vec<Box<dyn std::any::Any + Send>>>,
    next_tunnel: AtomicU64,
}

impl Line {
    pub fn has(&self, f: &str) -> bool {
        self.features.iter().any(|x| x == f)
    }

    pub fn send_frame(&self, ch: u32, kind: u8, payload: &[u8]) {
        if self.alive.load(Ordering::Relaxed) {
            let _ = self.out.send(frame::encode(ch, kind, payload));
        }
    }

    pub fn send_json(&self, v: &Value) {
        self.send_frame(0, frame::DATA, &serde_json::to_vec(v).unwrap());
    }

    /// A tunnel channel (bit 31 set, chosen here).
    pub fn new_tunnel_channel(&self) -> u32 {
        0x8000_0000 | (self.next_tunnel.fetch_add(1, Ordering::Relaxed) as u32 & 0x7fff_ffff)
    }

    pub fn close(&self) {
        if self.alive.swap(false, Ordering::SeqCst) {
            self.gone.notify_waiters();
            for (_, tx) in self.pending.lock().unwrap().drain() {
                let _ = tx.send(Err(RpcError::unavailable(format!("lost the line to {} during the call", self.name))));
            }
            let chans: Vec<_> = self.chans.lock().unwrap().drain().map(|x| x.1).collect();
            for c in chans {
                c.lost();
            }
            self.keep.lock().unwrap().clear();
        }
    }

    /// Calls a method on the far core. `stream`: the reply opens a channel (odd id).
    pub async fn call(&self, method: &str, params: Value, deadline: Option<Duration>, stream: bool, cancel: Option<Arc<Notify>>) -> Result<Value, RpcError> {
        if !self.alive.load(Ordering::Relaxed) {
            return Err(RpcError::unavailable(format!("lost the line to {} during the call", self.name)));
        }
        let n = if stream { self.odd.fetch_add(2, Ordering::Relaxed) } else { self.even.fetch_add(2, Ordering::Relaxed) };
        let id = json!(n);
        let key = id.to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(key.clone(), tx);
        self.send_json(&rpc::request(&id, method, params));
        let gone = self.gone.notified();
        let dl = async {
            match deadline {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending().await,
            }
        };
        let cancelled = async {
            match &cancel {
                Some(c) => c.notified().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = rx => r.unwrap_or_else(|_| Err(RpcError::unavailable(format!("lost the line to {} during the call", self.name)))),
            _ = gone => {
                self.pending.lock().unwrap().remove(&key);
                Err(RpcError::unavailable(format!("lost the line to {} during the call", self.name)))
            }
            _ = dl => {
                self.pending.lock().unwrap().remove(&key);
                self.send_json(&rpc::notification("$/cancelRequest", json!({"id": id})));
                Err(RpcError::unavailable(format!("{} didn't answer within {} s", self.name, deadline.unwrap_or_default().as_secs())))
            }
            _ = cancelled => {
                self.pending.lock().unwrap().remove(&key);
                self.send_json(&rpc::notification("$/cancelRequest", json!({"id": id})));
                Err(RpcError::new("cancelled", "the call was cancelled"))
            }
        }
    }

    pub fn keep_alive(&self, x: Box<dyn std::any::Any + Send>) {
        self.keep.lock().unwrap().push(x);
    }
}

/// How to reach a machine.
pub struct Dial {
    pub name: String,
    pub target: String,
    pub via: bool,
    pub session: Option<String>,
    pub quic_addrs: Vec<String>,
    pub tcp_addrs: Vec<String>,
    pub quic_cert_sha256: Option<String>,
    pub quic_token: Option<String>,
}

/// Never prints `quic_token`.
impl std::fmt::Debug for Dial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dial")
            .field("name", &self.name)
            .field("target", &self.target)
            .field("via", &self.via)
            .field("session", &self.session)
            .field("quic_addrs", &self.quic_addrs)
            .field("tcp_addrs", &self.tcp_addrs)
            .field("quic_cert_sha256", &self.quic_cert_sha256)
            .field("quic_token", &self.quic_token.as_ref().map(|t| format!("<{} bytes>", t.len())))
            .finish()
    }
}

/// The line `regina-core connect` runs behind (byte-exact, M1).
pub fn remote_line(session: Option<&str>) -> String {
    let s = session.map(|s| format!("REGINA_SESSION={s} ")).unwrap_or_default();
    format!(
        "sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x \"$p\" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x \"$p\" ] || {{ echo \"regina-core is not installed here\" >&2; exit 127; }}; {s}exec \"$p\" connect'"
    )
}

/// The argv of the dial command.
pub fn dial_argv(paths: &crate::paths::Paths, d: &Dial) -> Vec<String> {
    let line = remote_line(d.session.as_deref());
    if d.via {
        return vec!["sh".into(), "-c".into(), format!("{} \"$1\"", d.target), "sh".into(), line];
    }
    let ssh = std::env::var("REGINA_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into());
    let mut v = vec![ssh];
    let ctl = paths.ssh_control(&d.target);
    if ctl.exists() {
        v.extend(["-S".into(), ctl.to_string_lossy().into_owned(), "-o".into(), "ControlMaster=no".into()]);
    }
    for o in ["BatchMode=yes", "ConnectTimeout=10", "ServerAliveInterval=15", "ServerAliveCountMax=4"] {
        v.push("-o".into());
        v.push(o.into());
    }
    v.push("-T".into());
    v.push(ssh_target(&d.target));
    v.push(line);
    v
}

/// `user@host:PORT` becomes `ssh://user@host:PORT`.
pub fn ssh_target(t: &str) -> String {
    if !t.contains("://")
        && let Some((h, p)) = t.rsplit_once(':')
        && !p.is_empty()
        && p.bytes().all(|b| b.is_ascii_digit())
        && !h.contains(':')
    {
        return format!("ssh://{t}");
    }
    t.to_string()
}

/// Why a dial failed: (kind, message).
pub fn dial_failure(code: Option<i32>, stderr: &str) -> RpcError {
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    if code == Some(127) || stderr.contains("regina-core is not installed here") {
        return RpcError::new("core_missing", "regina-core is not installed there").hint("rgn machine add --install, or install it there");
    }
    let s = stderr.to_lowercase();
    if s.contains("permission denied") || s.contains("host key verification failed") || s.contains("too many authentication failures") || s.contains("no more authentication methods") {
        return RpcError::new("needs_login", format!("needs a login typed by a person: {last}")).hint("rgn machine login <name>");
    }
    RpcError::new("unreachable", if last.is_empty() { "the line ended before it answered".to_string() } else { last })
}

/// Our hello on a line (M1).
pub fn hello_params(core: &crate::core::Core, calls_you: &str) -> Value {
    json!({
        "generation": 1, "framed": true, "core": core.core_info(), "calls_you": calls_you,
        "features": regina_proto::FEATURES,
    })
}

/// Dials and says hello; returns the started line (its reader running).
pub async fn connect(core: &Arc<crate::core::Core>, d: &Dial, on_call: Callback) -> Result<Arc<Line>, RpcError> {
    let mut direct_err: Option<RpcError> = None;
    let direct_tok = d
        .quic_token
        .as_deref()
        .filter(|t| regina_proto::direct::token_ok(t))
        .or_else(|| core.config.quic_auth_token.as_deref().filter(|t| regina_proto::direct::token_ok(t)));
    if let (Some(pin), Some(tok)) = (d.quic_cert_sha256.as_deref(), direct_tok) {
        for addr in &d.quic_addrs {
            match super::quic::dial(core, &d.name, addr, pin, tok, on_call.clone()).await {
                Ok(l) => return Ok(l),
                Err(e) => direct_err = Some(e),
            }
        }
        for addr in &d.tcp_addrs {
            match super::quic::dial_tcp(core, &d.name, addr, pin, tok, on_call.clone()).await {
                Ok(l) => return Ok(l),
                Err(e) => direct_err = Some(e),
            }
        }
    }
    if d.target.trim().is_empty() {
        return Err(direct_err.unwrap_or_else(|| {
            RpcError::new("unreachable", format!("{} has no ssh target and no usable quic/tcp credentials", d.name))
        }));
    }
    let argv = dial_argv(&core.paths, d);
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for k in ["REGINA_SESSION", "REGINA_SOCKET", "REGINA_TERMINAL_ID", "REGINA_TERMINAL_SOCKET", "REGINA_SCOPE", "REGINA_RUNTIME", "OSC7577_TOKEN"] {
        cmd.env_remove(k);
    }
    let mut child = cmd.spawn().map_err(|e| RpcError::new("unreachable", format!("cannot run {}: {e}", argv[0])))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_buf = Arc::new(Mutex::new(String::new()));
    let eb = err_buf.clone();
    tokio::spawn(async move {
        let mut b = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut b).await {
            if n == 0 {
                break;
            }
            let mut s = eb.lock().unwrap();
            s.push_str(&String::from_utf8_lossy(&b[..n]));
            if s.len() > 16 * 1024 {
                let cut = s.len() - 8 * 1024;
                let cut = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                s.drain(..cut);
            }
        }
    });
    let how = if d.via { "via" } else { "ssh" };
    match handshake(core, &d.name, Box::new(stdout), Box::new(stdin), how, on_call).await {
        Ok(l) => {
            l.keep_alive(Box::new(child));
            Ok(l)
        }
        Err(e) => {
            let code = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(|s| s.ok()).and_then(|s| s.code());
            if e.kind != "unreachable" && e.kind != "dial" {
                return Err(e);
            }
            let stderr = err_buf.lock().unwrap().clone();
            Err(dial_failure(code, &stderr))
        }
    }
}

/// Writes the hello line, finds its reply (skipping banners), then runs framed.
pub async fn handshake(core: &Arc<crate::core::Core>, name: &str, mut read: BoxRead, mut write: BoxWrite, how: &'static str, on_call: Callback) -> Result<Arc<Line>, RpcError> {
    let hello = rpc::request(&json!(1), "hello", hello_params(core, name));
    let mut b = serde_json::to_vec(&hello).unwrap();
    b.push(b'\n');
    write.write_all(&b).await.map_err(|e| RpcError::new("dial", e.to_string()))?;
    let _ = write.flush().await;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    // Bytes of `buf` known to hold no newline: each byte is scanned once.
    let mut scanned = 0usize;
    let reply = loop {
        if let Some(nl) = buf[scanned..].iter().position(|b| *b == b'\n').map(|p| scanned + p) {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            scanned = 0;
            if let Ok(v) = serde_json::from_slice::<Value>(&line)
                && v["id"] == json!(1)
            {
                break v;
            }
            continue;
        }
        scanned = buf.len();
        if buf.len() > crate::conn::MAX_LINE {
            return Err(RpcError::new("dial", format!("{name} sent a line longer than {} bytes before its hello reply", crate::conn::MAX_LINE)));
        }
        match tokio::time::timeout_at(deadline, read.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return Err(RpcError::new("dial", "closed")),
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return Err(RpcError::new("unreachable", format!("{name} did not answer within 20 s"))),
        }
    };
    if let Some(e) = reply.get("error").filter(|e| !e.is_null()) {
        let e = RpcError::from_json(e);
        if e.kind == "unsupported_generation" {
            return Err(RpcError::new("incompatible", format!("{name} speaks another protocol generation: {}", e.message)));
        }
        return Err(e);
    }
    let hello = reply["result"].clone();
    let features = hello["features"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect();
    let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let line = Arc::new(Line {
        name: name.to_string(),
        out: tx,
        even: AtomicU64::new(2),
        odd: AtomicU64::new(3),
        pending: Mutex::new(HashMap::new()),
        chans: Mutex::new(HashMap::new()),
        buffers: Mutex::new(HashMap::new()),
        hello,
        features,
        alive: AtomicBool::new(true),
        gone: Notify::new(),
        last_heard: Mutex::new(Instant::now()),
        how,
        keep: Mutex::new(Vec::new()),
        next_tunnel: AtomicU64::new(1),
    });
    tokio::spawn(writer(line.clone(), rx, write));
    tokio::spawn(reader(line.clone(), read, buf, on_call));
    let timeout = Duration::from_millis(core.config.machine_timeout_ms) + Duration::from_secs(15);
    tokio::spawn(watchdog(line.clone(), timeout));
    Ok(line)
}

async fn writer(line: Arc<Line>, mut rx: mpsc::UnboundedReceiver<Vec<u8>>, mut w: BoxWrite) {
    let mut buf = Vec::new();
    while let Some(b) = rx.recv().await {
        buf.clear();
        buf.extend_from_slice(&b);
        while let Ok(more) = rx.try_recv() {
            buf.extend_from_slice(&more);
            if buf.len() > 1 << 20 {
                break;
            }
        }
        if w.write_all(&buf).await.is_err() || w.flush().await.is_err() {
            break;
        }
        if !line.alive.load(Ordering::Relaxed) {
            break;
        }
    }
    line.close();
    let _ = w.shutdown().await;
}

async fn reader(line: Arc<Line>, mut r: BoxRead, rest: Vec<u8>, on_call: Callback) {
    let mut dec = Decoder::default();
    dec.push(&rest);
    let mut chunk = vec![0u8; 64 * 1024];
    'outer: loop {
        loop {
            match dec.next_frame() {
                Ok(Some(f)) => on_frame(&line, f, &on_call),
                Ok(None) => break,
                Err(_) => break 'outer,
            }
        }
        tokio::select! {
            n = r.read(&mut chunk) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    *line.last_heard.lock().unwrap() = Instant::now();
                    dec.push(&chunk[..n]);
                }
            },
            _ = line.gone.notified() => break,
        }
    }
    line.close();
}

fn on_frame(line: &Arc<Line>, f: frame::Frame, on_call: &Callback) {
    if f.channel == 0 {
        match f.kind {
            frame::PING if f.payload.len() == 8 => line.send_frame(0, frame::PONG, &f.payload),
            frame::DATA => match rpc::classify(&f.payload) {
                Incoming::Reply { id, result } => {
                    let tx = line.pending.lock().unwrap().remove(&id.to_string());
                    match tx {
                        Some(tx) => {
                            // A stream opened: hold its first frames until the caller takes it.
                            if id.as_u64().is_some_and(|n| n % 2 == 1)
                                && let Ok(v) = &result
                                && let Some(ch) = v["channel"].as_u64()
                            {
                                let b = Arc::new(Buffer::default());
                                line.buffers.lock().unwrap().insert(ch as u32, b.clone());
                                line.chans.lock().unwrap().insert(ch as u32, b);
                            }
                            let _ = tx.send(result);
                        }
                        None => {
                            // A late reply that opened a channel nobody waits for.
                            if id.as_u64().is_some_and(|n| n % 2 == 1)
                                && let Ok(v) = result
                                && let Some(ch) = v["channel"].as_u64()
                            {
                                line.send_frame(ch as u32, frame::CLOSE, b"");
                            }
                        }
                    }
                }
                Incoming::Call { id, method, params } => on_call(line.clone(), id, method, params),
                _ => {}
            },
            _ => {}
        }
        return;
    }
    let c = line.chans.lock().unwrap().get(&f.channel).cloned();
    if let Some(c) = c {
        c.frame(f.kind, &f.payload);
    }
}

async fn watchdog(line: Arc<Line>, silence: Duration) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = line.gone.notified() => return,
        }
        if !line.alive.load(Ordering::Relaxed) {
            return;
        }
        let quiet = line.last_heard.lock().unwrap().elapsed();
        if quiet >= silence && line.how != "quic" {
            crate::log(&format!("{} sent nothing for {} s: line given up", line.name, quiet.as_secs()));
            line.close();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_line_is_exact() {
        assert_eq!(
            remote_line(Some("m2")),
            "sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x \"$p\" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x \"$p\" ] || { echo \"regina-core is not installed here\" >&2; exit 127; }; REGINA_SESSION=m2 exec \"$p\" connect'"
        );
        assert!(remote_line(None).contains("; exec \"$p\" connect'"));
    }

    /// A machine still on the previous release has `rgn` (no `regina-core`):
    /// the line finds it, on PATH or in ~/.local/bin, after `regina-core`.
    #[cfg(unix)]
    #[test]
    fn remote_line_falls_back_to_rgn() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rgn-line-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (bin, local) = (root.join("bin"), root.join("home/.local/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        let script = |p: std::path::PathBuf, word: &str| {
            std::fs::write(&p, format!("#!/bin/sh\necho {word} \"$1\"\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = || {
            let out = std::process::Command::new("sh")
                .args(["-c", &remote_line(None)])
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("HOME", root.join("home"))
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        assert_eq!(run().0, Some(127), "nothing installed");
        script(local.join("rgn"), "local-rgn");
        assert_eq!(run(), (Some(0), "local-rgn connect".into()));
        script(bin.join("rgn"), "path-rgn");
        assert_eq!(run(), (Some(0), "path-rgn connect".into()));
        script(local.join("regina-core"), "local-core");
        assert_eq!(run(), (Some(0), "local-core connect".into()), "regina-core first");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn targets_and_failures() {
        assert_eq!(ssh_target("me@box:2222"), "ssh://me@box:2222");
        assert_eq!(ssh_target("me@box"), "me@box");
        assert_eq!(ssh_target("[::1]:22"), "[::1]:22");
        assert_eq!(dial_failure(Some(127), "").kind, "core_missing");
        assert_eq!(dial_failure(Some(255), "me@box: Permission denied (publickey).").kind, "needs_login");
        let e = dial_failure(Some(255), "ssh: connect to host box port 22: Connection refused\n");
        assert_eq!(e.kind, "unreachable");
        assert!(e.message.contains("Connection refused"));
    }
}

/// Frames of a just-opened stream, kept until its owner adopts it.
#[derive(Default)]
struct Buffer {
    frames: Mutex<Vec<(u8, Vec<u8>)>>,
    lost: AtomicBool,
}

impl LineChan for Buffer {
    fn frame(&self, kind: u8, payload: &[u8]) {
        self.frames.lock().unwrap().push((kind, payload.to_vec()));
    }
    fn lost(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }
}

impl Line {
    /// Hands a stream channel to its owner, replaying what came early.
    pub fn adopt_channel(&self, ch: u32, owner: Arc<dyn LineChan>) {
        self.chans.lock().unwrap().insert(ch, owner.clone());
        if let Some(b) = self.buffers.lock().unwrap().remove(&ch) {
            for (k, p) in std::mem::take(&mut *b.frames.lock().unwrap()) {
                owner.frame(k, &p);
            }
            if b.lost.load(Ordering::Relaxed) {
                owner.lost();
            }
        }
    }

    pub fn drop_channel(&self, ch: u32) {
        self.chans.lock().unwrap().remove(&ch);
        self.buffers.lock().unwrap().remove(&ch);
    }
}
