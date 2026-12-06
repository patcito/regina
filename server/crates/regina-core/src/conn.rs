//! One client connection, whatever the transport (COMPAT A1, W1-W3, W14):
//! plain JSON-RPC lines, then optionally framed mode with stream channels.

use crate::api;
use crate::core::Core;
use crate::outbox::{Out, Outbox};
use bytes::Bytes;
use regina_proto::frame::{self, Decoder};
use regina_proto::rpc::{self, Incoming, RpcError};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, oneshot};

pub type BoxRead = Box<dyn AsyncRead + Send + Unpin>;
pub type BoxWrite = Box<dyn AsyncWrite + Send + Unpin>;

/// A stream channel on a connection: something with an outbox that may take frames.
pub trait Chan: Send + Sync {
    fn outbox(&self) -> &Mutex<Outbox>;
    /// A frame from the client on this channel (not channel 0).
    fn incoming(&self, kind: u8, payload: &[u8]);
    /// The writer has credit and an empty queue: produce more (deferred history).
    fn more(&self) {}
    /// The channel ended (CLOSE exchanged or the connection went away).
    fn gone(&self) {}
    /// Scheduling: focused streams go first.
    fn focused(&self) -> bool {
        false
    }
    /// A key datagram for this channel (D6): the (ack, flags) to echo back,
    /// or None when the channel takes none.
    fn key_datagram(&self, _seq: u64, _bytes: &[u8]) -> Option<(u64, u8)> {
        None
    }
}

/// Facts from `hello` and the transport.
#[derive(Default, Clone)]
pub struct Info {
    pub client: Option<String>,
    pub framed: bool,
    /// Another core dialing in: (id, name).
    pub core: Option<(String, String)>,
    pub peer_name: Option<String>,
    pub mixed_input: bool,
    pub per_channel_streams: bool,
}

/// QUIC extras of a direct connection.
pub struct QuicExtra {
    pub conn: quinn::Connection,
}

pub struct Conn {
    pub id: u64,
    pub since_ms: u64,
    /// `local`, `quic`, `tls`.
    pub transport: &'static str,
    pub peer: Option<String>,
    pub read_only: bool,
    /// The named key it authenticated with (D8).
    pub key: Option<String>,
    pub info: Mutex<Info>,
    ctrl: Mutex<VecDeque<Bytes>>,
    ctrl_bytes: AtomicU64,
    pub chans: Mutex<BTreeMap<u32, Arc<dyn Chan>>>,
    pub wake: Notify,
    next_channel: AtomicU32,
    pub closed: AtomicBool,
    pub gone: Notify,
    /// Calls this side made to the client (core-to-core lines).
    pub calls: Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>,
    /// Running calls that `$/cancelRequest` may abort.
    pub cancels: Mutex<HashMap<String, Arc<Notify>>>,
    pub quic: Option<QuicExtra>,
    /// Last PING round trip in µs (0: unknown).
    pub rtt_us: AtomicU64,
    ping_sent: Mutex<Option<(u64, Instant)>>,
    pub subscriptions: AtomicU32,
    next_call: AtomicU64,
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

impl Conn {
    pub fn new(transport: &'static str, peer: Option<String>, read_only: bool, key: Option<String>, quic: Option<QuicExtra>) -> Arc<Conn> {
        Arc::new(Conn {
            id: NEXT_CONN.fetch_add(1, Ordering::Relaxed),
            since_ms: crate::store::now_ms(),
            transport,
            peer,
            read_only,
            key,
            info: Mutex::new(Info::default()),
            ctrl: Mutex::new(VecDeque::new()),
            ctrl_bytes: AtomicU64::new(0),
            chans: Mutex::new(BTreeMap::new()),
            wake: Notify::new(),
            next_channel: AtomicU32::new(1),
            closed: AtomicBool::new(false),
            gone: Notify::new(),
            calls: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            quic,
            rtt_us: AtomicU64::new(0),
            ping_sent: Mutex::new(None),
            subscriptions: AtomicU32::new(0),
            next_call: AtomicU64::new(2),
        })
    }

    pub fn framed(&self) -> bool {
        self.info.lock().unwrap().framed
    }

    /// A new stream channel number (never 0, never with bit 31: tunnels use those).
    pub fn new_channel(&self) -> u32 {
        loop {
            let c = self.next_channel.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff;
            if c != 0 && !self.chans.lock().unwrap().contains_key(&c) {
                return c;
            }
        }
    }

    pub fn add_chan(&self, channel: u32, c: Arc<dyn Chan>) {
        self.chans.lock().unwrap().insert(channel, c);
        self.wake.notify_one();
    }

    pub fn remove_chan(&self, channel: u32) -> Option<Arc<dyn Chan>> {
        self.chans.lock().unwrap().remove(&channel)
    }

    /// Queues a control frame (framed) or a line (plain) for the writer.
    pub fn send_ctrl(&self, bytes: Bytes) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let n = self.ctrl_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed) + bytes.len() as u64;
        if n > 64 << 20 {
            crate::log("a client stopped reading its replies: disconnected");
            self.close();
            return;
        }
        self.ctrl.lock().unwrap().push_back(bytes);
        self.wake.notify_one();
    }

    /// Sends a JSON-RPC message on channel 0 (framed) or as a line (plain).
    pub fn send_json(&self, v: &Value) {
        let body = serde_json::to_vec(v).unwrap();
        if self.framed() {
            self.send_ctrl(Bytes::from(frame::encode(0, frame::DATA, &body)));
        } else {
            let mut b = body;
            b.push(b'\n');
            self.send_ctrl(Bytes::from(b));
        }
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            self.wake.notify_waiters();
            self.wake.notify_one();
            self.gone.notify_waiters();
            let chans: Vec<_> = std::mem::take(&mut *self.chans.lock().unwrap()).into_values().collect();
            for c in chans {
                c.gone();
            }
            for (_, tx) in self.calls.lock().unwrap().drain() {
                let _ = tx.send(Err(RpcError::unavailable("the connection closed")));
            }
            for (_, n) in self.cancels.lock().unwrap().drain() {
                n.notify_waiters();
                n.notify_one();
            }
            if let Some(q) = &self.quic {
                q.conn.close(0u32.into(), b"");
            }
        }
    }

    /// Calls a method on the other end (a core that dialed in).
    pub async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        let id = format!("s{}", self.next_call.fetch_add(2, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.calls.lock().unwrap().insert(json!(id).to_string(), tx);
        self.send_json(&rpc::request(&json!(id), method, params));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(RpcError::unavailable("the connection closed")),
            Err(_) => {
                self.calls.lock().unwrap().remove(&json!(id).to_string());
                Err(RpcError::unavailable("no answer in time"))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send_json(&rpc::notification(method, params));
    }

    fn take_ctrl(&self, out: &mut Vec<u8>) {
        let mut q = self.ctrl.lock().unwrap();
        while let Some(b) = q.pop_front() {
            self.ctrl_bytes.fetch_sub(b.len() as u64, Ordering::Relaxed);
            out.extend_from_slice(&b);
        }
    }

    fn on_pong(&self, payload: &[u8]) {
        let mut p = self.ping_sent.lock().unwrap();
        if let Some((nonce, at)) = *p
            && payload == nonce.to_le_bytes()
        {
            self.rtt_us.store(at.elapsed().as_micros() as u64, Ordering::Relaxed);
            *p = None;
        }
    }

    /// The link is slow: unfocused streams are paced (W14).
    pub fn degraded(&self) -> bool {
        if let Some(q) = &self.quic {
            return q.conn.rtt() >= Duration::from_millis(150);
        }
        self.rtt_us.load(Ordering::Relaxed) >= 150_000
    }
}

fn ping_interval() -> Duration {
    let ms = std::env::var("REGINA_PING_INTERVAL_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(2000).max(10);
    Duration::from_millis(ms)
}

/// Serves one connection until it closes.
pub async fn serve(core: Arc<Core>, conn: Arc<Conn>, read: BoxRead, write: BoxWrite, sink: Option<QuicSink>) {
    core.clients_add(&conn);
    plain(core.clone(), conn.clone(), read, write, sink).await;
    conn.close();
    core.clients_remove(&conn);
}

/// Writes for QUIC connections with per-channel streams.
pub struct QuicSink {
    pub conn: quinn::Connection,
    pub uni: HashMap<u32, quinn::SendStream>,
}

/// Plain mode: one call at a time, replies in order. Switches to framed mode
/// after a framed hello, or to a notification stream after events.subscribe.
async fn plain(core: Arc<Core>, conn: Arc<Conn>, mut read: BoxRead, mut write: BoxWrite, sink: Option<QuicSink>) {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut eof = false;
    // Bytes of `buf` already known to hold no newline (each byte is scanned once).
    let mut scanned = 0usize;
    // Bytes of `buf` already checked for `$/cancelRequest` lines.
    let mut cancel_scanned = 0usize;
    loop {
        // Every whole line in the buffer.
        loop {
            let Some(nl) = buf[scanned..].iter().position(|b| *b == b'\n').map(|p| scanned + p) else {
                scanned = buf.len();
                break;
            };
            let line: Vec<u8> = buf.drain(..=nl).collect();
            scanned = 0;
            cancel_scanned = cancel_scanned.saturating_sub(line.len());
            let line = trim_line(&line);
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match rpc::classify(line) {
                Incoming::NotJson => {
                    if write_line(&mut write, &rpc::reply_err(&Value::Null, &rpc::parse_error())).await.is_err() {
                        return;
                    }
                }
                Incoming::Invalid { id } => {
                    let e = RpcError::new("invalid_request", "invalid request: no method").hint("see `rgn schema`");
                    if write_line(&mut write, &rpc::reply_err(&id, &e)).await.is_err() {
                        return;
                    }
                }
                Incoming::Reply { .. } => {}
                Incoming::Call { id, method, params } => {
                    if method == "$/cancelRequest" {
                        continue;
                    }
                    let ctx = api::Ctx::new(core.clone(), conn.clone(), id.clone());
                    // Watch the read side while the call runs: a client that
                    // goes away cancels exec, send and command (A1).
                    let cancellable = matches!(method.as_str(), "machine.exec" | "terminal.send" | "terminal.command");
                    let result = {
                        let fut = api::dispatch(&ctx, &method, params);
                        tokio::pin!(fut);
                        loop {
                            if eof {
                                break if cancellable { Err(RpcError::new("cancelled", "the client went away")) } else { fut.await };
                            }
                            tokio::select! {
                                r = &mut fut => break r,
                                n = read.read(&mut chunk) => match n {
                                    Ok(0) | Err(_) => eof = true,
                                    Ok(n) => {
                                        buf.extend_from_slice(&chunk[..n]);
                                        if buf.len() > MAX_LINE {
                                            // A line past the bound: the call still answers, then the connection ends.
                                            eof = true;
                                            buf.clear();
                                            scanned = 0;
                                            cancel_scanned = 0;
                                        } else {
                                            cancel_scanned = cancel_lines(&conn, &buf, cancel_scanned);
                                        }
                                    }
                                }
                            }
                        }
                    };
                    let Some(id) = id else { continue };
                    let reply = match &result {
                        Ok(v) => rpc::reply_ok(&id, v.clone()),
                        Err(e) => rpc::reply_err(&id, e),
                    };
                    if write_line(&mut write, &reply).await.is_err() {
                        return;
                    }
                    ctx.after_reply();
                    if let Ok(v) = &result {
                        if method == "hello" && v["framed"] == true {
                            conn.info.lock().unwrap().framed = true;
                            framed(core, conn, read, write, buf, sink).await;
                            return;
                        }
                        if method == "events.subscribe" {
                            if let Some(sub) = ctx.take_plain_sub() {
                                crate::events::plain_stream(sub, read, write, buf).await;
                            }
                            return;
                        }
                    }
                }
            }
        }
        if eof {
            return;
        }
        match read.read(&mut chunk).await {
            Ok(0) | Err(_) => eof = true,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > MAX_LINE && !buf[scanned..].contains(&b'\n') {
            // One line longer than any message the API takes: refuse it and hang up.
            let _ = write_line(&mut write, &rpc::reply_err(&Value::Null, &RpcError::new("invalid_request", "line too long"))).await;
            return;
        }
        if conn.closed.load(Ordering::Relaxed) {
            return;
        }
    }
}

/// The longest plain-mode line (one JSON-RPC message), as large as a frame payload.
pub const MAX_LINE: usize = frame::MAX_PAYLOAD;

/// `$/cancelRequest` lines that arrived while a plain call runs. Whole lines
/// from `from` on are checked; returns where the unchecked rest starts, so
/// every byte is looked at once however the bytes arrive.
fn cancel_lines(conn: &Conn, buf: &[u8], from: usize) -> usize {
    let mut at = from.min(buf.len());
    while let Some(p) = buf[at..].iter().position(|b| *b == b'\n') {
        let line = &buf[at..at + p];
        if let Incoming::Call { method, params, .. } = rpc::classify(line)
            && method == "$/cancelRequest"
        {
            api::cancel(conn, &params["id"]);
        }
        at += p + 1;
    }
    at
}

fn trim_line(l: &[u8]) -> &[u8] {
    let l = l.strip_suffix(b"\n").unwrap_or(l);
    l.strip_suffix(b"\r").unwrap_or(l)
}

async fn write_line(w: &mut BoxWrite, v: &Value) -> std::io::Result<()> {
    let mut b = serde_json::to_vec(v).unwrap();
    b.push(b'\n');
    w.write_all(&b).await?;
    w.flush().await
}

/// Framed mode: a reader (this task) and a writer task.
async fn framed(core: Arc<Core>, conn: Arc<Conn>, mut read: BoxRead, write: BoxWrite, rest: Vec<u8>, sink: Option<QuicSink>) {
    let writer = tokio::spawn(writer(conn.clone(), write, sink));
    let mut dec = Decoder::default();
    dec.push(&rest);
    let mut chunk = vec![0u8; 64 * 1024];
    'outer: loop {
        loop {
            match dec.next_frame() {
                Ok(Some(f)) => on_frame(&core, &conn, f),
                Ok(None) => break,
                Err(_) => break 'outer,
            }
        }
        if conn.closed.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            n = read.read(&mut chunk) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => dec.push(&chunk[..n]),
            },
            _ = conn.gone.notified() => break,
        }
    }
    conn.close();
    let _ = writer.await;
}

/// One frame from the client.
pub fn on_frame(core: &Arc<Core>, conn: &Arc<Conn>, f: frame::Frame) {
    if f.channel == 0 {
        match f.kind {
            frame::DATA => on_message(core, conn, &f.payload),
            frame::PING if f.payload.len() == 8 => conn.send_ctrl(Bytes::from(frame::encode(0, frame::PONG, &f.payload))),
            frame::PONG => conn.on_pong(&f.payload),
            _ => {}
        }
        return;
    }
    let chan = conn.chans.lock().unwrap().get(&f.channel).cloned();
    if let Some(c) = chan {
        if conn.read_only && !matches!(f.kind, frame::CREDIT | frame::CLOSE) {
            return;
        }
        c.incoming(f.kind, &f.payload);
    } else if f.channel & 0x8000_0000 != 0 {
        crate::machines::tunnel_frame(core, conn, f);
    }
}

/// A JSON-RPC message on channel 0: calls run concurrently.
fn on_message(core: &Arc<Core>, conn: &Arc<Conn>, payload: &[u8]) {
    match rpc::classify(payload) {
        Incoming::NotJson => conn.send_json(&rpc::reply_err(&Value::Null, &rpc::parse_error())),
        Incoming::Invalid { id } => {
            conn.send_json(&rpc::reply_err(&id, &RpcError::new("invalid_request", "invalid request: no method").hint("see `rgn schema`")))
        }
        Incoming::Reply { id, result } => {
            if let Some(tx) = conn.calls.lock().unwrap().remove(&id.to_string()) {
                let _ = tx.send(result);
            } else if let Ok(v) = &result {
                crate::machines::late_reply(core, conn, &id, v);
            }
        }
        Incoming::Call { id, method, params } => {
            if method == "$/cancelRequest" {
                api::cancel(conn, &params["id"]);
                return;
            }
            let (core, conn) = (core.clone(), conn.clone());
            tokio::spawn(async move {
                let ctx = api::Ctx::new(core, conn.clone(), id.clone());
                let r = api::dispatch(&ctx, &method, params).await;
                if let Some(id) = id {
                    conn.send_json(&match &r {
                        Ok(v) => rpc::reply_ok(&id, v.clone()),
                        Err(e) => rpc::reply_err(&id, e),
                    });
                }
                ctx.after_reply();
            });
        }
    }
}

/// Pulls control frames first, then stream channels (focused first, round
/// robin), within credit; writes them; pings non-QUIC links.
async fn writer(conn: Arc<Conn>, mut write: BoxWrite, mut sink: Option<QuicSink>) {
    let interval = ping_interval();
    let mut next_ping = Instant::now() + interval;
    let pings = conn.quic.is_none();
    let mut rr: u32 = 0;
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut uni: Vec<(u32, Vec<u8>, bool)> = Vec::new();
    let mut last_paced = Instant::now();
    loop {
        if conn.closed.load(Ordering::Relaxed) {
            break;
        }
        buf.clear();
        uni.clear();
        conn.take_ctrl(&mut buf);
        // Channels.
        let chans: Vec<(u32, Arc<dyn Chan>)> = conn.chans.lock().unwrap().iter().map(|(k, v)| (*k, v.clone())).collect();
        let degraded = conn.degraded();
        let pace_ok = !degraded || last_paced.elapsed() >= Duration::from_millis(250);
        let mut order: Vec<usize> = (0..chans.len()).collect();
        if !chans.is_empty() {
            let start = (rr as usize) % chans.len();
            order.rotate_left(start);
            rr = rr.wrapping_add(1);
        }
        order.sort_by_key(|i| !chans[*i].1.focused());
        let per_channel = sink.is_some() && conn.info.lock().unwrap().per_channel_streams;
        let mut finished = Vec::new();
        let mut sent_unfocused = false;
        let mut more: Vec<Arc<dyn Chan>> = Vec::new();
        for i in order {
            let (ch, c) = &chans[i];
            let focused = c.focused();
            if !focused && degraded && (!pace_ok || sent_unfocused) {
                continue;
            }
            let mut frames: Vec<Out> = Vec::new();
            let (wants_more, closing_done) = {
                let mut o = c.outbox().lock().unwrap();
                o.pull(256 * 1024, &mut frames);
                let wants = o.wants_more && o.q.is_empty() && o.credit > 0 && !o.paused;
                (wants, o.closing && o.q.is_empty())
            };
            if !frames.is_empty() && !focused {
                sent_unfocused = true;
            }
            let target: &mut Vec<u8> = if per_channel {
                uni.push((*ch, Vec::new(), closing_done));
                &mut uni.last_mut().unwrap().1
            } else {
                &mut buf
            };
            for f in &frames {
                target.extend_from_slice(&frame::header(*ch, f.kind, f.payload.len()));
                target.extend_from_slice(&f.payload);
            }
            if wants_more {
                more.push(c.clone());
            }
            if closing_done {
                finished.push(*ch);
            }
        }
        if sent_unfocused {
            last_paced = Instant::now();
        }
        for ch in finished {
            if let Some(c) = conn.remove_chan(ch) {
                c.gone();
            }
        }
        // PING on non-QUIC links, after one full interval.
        if pings && Instant::now() >= next_ping {
            let mut nonce = [0u8; 8];
            regina_holder::random(&mut nonce);
            *conn.ping_sent.lock().unwrap() = Some((u64::from_le_bytes(nonce), Instant::now()));
            buf.extend_from_slice(&frame::encode(0, frame::PING, &nonce));
            next_ping = Instant::now() + interval;
        }
        let has_uni = uni.iter().any(|(_, b, fin)| !b.is_empty() || *fin);
        if buf.is_empty() && !has_uni && !more.is_empty() {
            for c in more.drain(..) {
                c.more();
            }
            continue;
        }
        if buf.is_empty() && !has_uni {
            let wait = if pings { next_ping.saturating_duration_since(Instant::now()) } else { Duration::from_secs(3600) };
            let wait = if degraded { wait.min(Duration::from_millis(250)) } else { wait };
            tokio::select! {
                _ = conn.wake.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
            continue;
        }
        if !buf.is_empty() && (write.write_all(&buf).await.is_err() || write.flush().await.is_err()) {
            break;
        }
        if let Some(s) = sink.as_mut() {
            for (ch, bytes, fin) in uni.drain(..) {
                if bytes.is_empty() && !fin {
                    continue;
                }
                if !s.uni.contains_key(&ch) {
                    match s.conn.open_uni().await {
                        Ok(st) => {
                            s.uni.insert(ch, st);
                        }
                        Err(_) => {
                            conn.close();
                            return;
                        }
                    }
                }
                let st = s.uni.get_mut(&ch).unwrap();
                if st.write_all(&bytes).await.is_err() {
                    conn.close();
                    return;
                }
                if fin {
                    let _ = st.finish();
                    s.uni.remove(&ch);
                }
            }
        }
        // Deferred history after the live bytes went out (they take turns).
        if !more.is_empty() {
            for c in more {
                c.more();
            }
            conn.wake.notify_one();
        }
    }
    conn.close();
    let _ = write.shutdown().await;
}
