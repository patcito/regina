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
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const WINDOW: i64 = 256 * 1024;
const PIECE: usize = 16 * 1024;

pub struct Forward {
    pub local: u16,
    pub url: String,
    pub machine: String,
    pub port: u16,
    pub host: Option<String>,
    pub connections: AtomicU32,
    pub created_ms: u64,
    /// The accept loops (one per listener). Removing the forward aborts
    /// them: an abort is kept until the task next yields, so it is never lost
    /// the way a `notify_waiters` sent while a loop is between two accepts is.
    listeners: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Forward {
    /// Stops accepting: aborts every accept loop and hands their handles back
    /// so a caller can wait until the listening sockets are closed.
    fn stop(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let hs = std::mem::take(&mut *self.listeners.lock().unwrap());
        for h in &hs {
            h.abort();
        }
        hs
    }

    fn view(&self) -> Value {
        let mut v = json!({
            "local": self.local, "url": self.url, "machine": self.machine, "port": self.port,
            "connections": self.connections.load(Ordering::Relaxed), "created_ms": self.created_ms,
        });
        if let Some(h) = &self.host {
            v["host"] = json!(h);
        }
        v
    }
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

pub async fn add(ctx: &Ctx, p: &Value) -> RpcResult {
    if ctx.peer().is_some() {
        return Err(RpcError::new("denied", "a core that dialed in cannot add forwards here"));
    }
    let core = &ctx.core;
    let on = need_str(p, "on")?;
    let port = u64_param(p, "port")?.filter(|p| (1..=65535).contains(p)).ok_or_else(|| RpcError::invalid("port must be 1-65535"))? as u16;
    let host = far_host(str_param(p, "host")?)?;
    if host.is_some() && let Some(m) = core.machines.find(on) && let Some(l) = m.line() && !l.has("forward_loopback_host") {
        let n = m.name();
        return Err(RpcError::new("needs_update", format!("{n}'s rgn is older and has no forward host")).hint(format!("rgn machine update {n}")));
    }
    if on == core.ident.id || on == core.ident.name {
        return Err(RpcError::refused("a forward onto this core itself would loop").hint("forward a port of another machine"));
    }
    let m = core.machines.find(on).ok_or_else(|| super::route::unknown(&core.machines, on))?;
    let name = m.name();
    if let Some(f) = core.machines.forwards.lock().unwrap().iter().find(|f| f.machine == name && f.port == port && f.host == host) {
        let mut v = f.view();
        v["created"] = json!(false);
        return Ok(v);
    }
    let l = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await?;
    let same_host = l.hello["host_id"].as_str() == Some(core.host_id.as_str());
    let local = str_param(p, "local")?.unwrap_or("127.0.0.1");
    let (bind, url_host) = match local {
        "127.0.0.1" => ("127.0.0.1", "127.0.0.1"),
        "::1" | "[::1]" => ("::1", "[::1]"),
        "localhost" => ("127.0.0.1", "localhost"),
        x => return Err(RpcError::invalid(format!("local must be 127.0.0.1, ::1 or localhost, not {x:?}"))),
    };
    let mut listener = None;
    if !same_host {
        listener = tokio::net::TcpListener::bind((bind, port)).await.ok();
    }
    let listener = match listener {
        Some(l) => l,
        None => tokio::net::TcpListener::bind((bind, 0)).await.map_err(|e| RpcError::new("io", format!("cannot listen: {e}")))?,
    };
    let lport = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let mut extra = None;
    if local == "localhost" {
        extra = tokio::net::TcpListener::bind(("::1", lport)).await.ok();
    }
    let f = Arc::new(Forward {
        local: lport,
        url: format!("http://{url_host}:{lport}"),
        machine: name,
        port,
        host: host.clone(),
        connections: AtomicU32::new(0),
        created_ms: crate::store::now_ms(),
        listeners: Mutex::new(Vec::new()),
    });
    {
        // Spawned under the lock: a stop() cannot run between two spawns and miss one.
        let mut hs = f.listeners.lock().unwrap();
        for lst in std::iter::once(listener).chain(extra) {
            hs.push(tokio::spawn(accept_loop(Arc::downgrade(core), Arc::downgrade(&m), f.clone(), lst)));
        }
    }
    core.machines.forwards.lock().unwrap().push(f.clone());
    event(core, "added", &f);
    let mut v = f.view();
    v["created"] = json!(true);
    Ok(v)
}

async fn accept_loop(core: Weak<Core>, m: Weak<Machine>, f: Arc<Forward>, l: tokio::net::TcpListener) {
    loop {
        let s = match l.accept().await {
            Ok((s, _)) => s,
            Err(_) => continue,
        };
        let (Some(core), Some(m)) = (core.upgrade(), m.upgrade()) else { return };
        let f2 = f.clone();
        tokio::spawn(async move {
            f2.connections.fetch_add(1, Ordering::Relaxed);
            event(&core, "connections", &f2);
            if let Ok(line) = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await {
                dial_tunnel(&line, s, f2.port, f2.host.clone()).await;
            }
            f2.connections.fetch_sub(1, Ordering::Relaxed);
            event(&core, "connections", &f2);
        });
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
    event(&ctx.core, "removed", &f);
    Ok(f.view())
}

pub fn drop_machine(core: &Core, name: &str) {
    let gone: Vec<Arc<Forward>> = {
        let mut fs = core.machines.forwards.lock().unwrap();
        let (gone, keep) = std::mem::take(&mut *fs).into_iter().partition(|f| f.machine == name);
        *fs = keep;
        gone
    };
    for f in gone {
        f.stop();
        event(core, "removed", &f);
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
