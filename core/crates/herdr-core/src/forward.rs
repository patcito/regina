//! `forward.*`: a port on a machine, reachable here. This core listens on
//! 127.0.0.1:<local> and carries each connection over the machine's line to
//! 127.0.0.1:<port> there (`remote/tunnel.rs`); `tunnel.open` is the far end.
//! Forwards live as long as this core process; they are not saved.

use crate::api::Call;
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::wire::{self, Conn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// Channels with this bit carry a forwarded connection; the side that dials
/// picks them, so they never meet the channels a core hands out.
pub const TUNNEL: u32 = 1 << 31;
/// Bytes read at once from a forwarded socket.
pub const CHUNK: usize = 16 * 1024;

/// CLOSE with this reason: the sender wrote its last, the other way still
/// flows (a half-close). Any other CLOSE ends the tunnel.
pub const EOF: &[u8] = b"eof";

/// Where a tunnel's frames go: the task carrying its socket, and how many
/// bytes wait there unwritten. An honest sender never has more than the
/// window it was granted in flight, so more than that waiting is a sender
/// past its credit: the tunnel is closed rather than queued without end.
pub struct Tunnel {
    tx: mpsc::UnboundedSender<(u8, Vec<u8>)>,
    waiting: Arc<AtomicUsize>,
    data: Arc<AtomicUsize>,
    _keep_alive: oneshot::Sender<()>,
}

/// The task's end of a tunnel: frames, and the count to lower as DATA is written.
pub struct Inbox {
    pub rx: mpsc::UnboundedReceiver<(u8, Vec<u8>)>,
    waiting: Arc<AtomicUsize>,
    data: Arc<AtomicUsize>,
    pub cancelled: oneshot::Receiver<()>,
}

impl Tunnel {
    pub fn new() -> (Tunnel, Inbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let data = Arc::new(AtomicUsize::new(0));
        let (keep_alive, cancelled) = oneshot::channel();
        (
            Tunnel { tx, waiting: waiting.clone(), data: data.clone(), _keep_alive: keep_alive },
            Inbox { rx, waiting, data, cancelled },
        )
    }

    /// Passes a frame on. False: the sender went past its credit, or the task is gone.
    pub fn give(&self, kind: u8, payload: Vec<u8>) -> bool {
        let len = payload.len();
        if kind == wire::DATA && self.data.fetch_add(len, Ordering::Relaxed) + len > wire::WINDOW {
            return false;
        }
        // Count one overhead unit even for an empty frame. A window of
        // one-byte DATA frames plus their EOF must still fit.
        let charge = len + 1;
        if self.waiting.fetch_add(charge, Ordering::Relaxed) + charge > 2 * wire::WINDOW + 1024 {
            return false;
        }
        self.tx.send((kind, payload)).is_ok()
    }
}

impl Inbox {
    pub fn consumed(&self, kind: u8, n: usize) {
        self.waiting.fetch_sub(n + 1, Ordering::Relaxed);
        if kind == wire::DATA {
            self.data.fetch_sub(n, Ordering::Relaxed);
        }
    }
}

pub fn abort_frame(kind: u8, payload: &[u8]) -> bool {
    kind == wire::CLOSE && payload != EOF
}

/// This machine's identity for telling whether a machine is this host, also
/// when the two cores' names differ: a hash of `platform::host_identity`.
pub fn host_id() -> Option<String> {
    static ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use sha2::Digest;
        let id = crate::platform::host_identity()?;
        let hash = sha2::Sha256::digest(format!("hc-host:{id}").as_bytes());
        Some(hash[..12].iter().map(|b| format!("{b:02x}")).collect())
    })
    .clone()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct ForwardAddParams {
    /// The machine whose port it is (see `hc machine ls`).
    #[arg(long, value_name = "MACHINE")]
    pub on: String,
    /// The port there, on its 127.0.0.1 (or ::1).
    pub port: u16,
    /// The port here (default: the same number when free and the machine is
    /// not this host, else any free one).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<u16>,
}

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct ForwardRmParams {
    /// The local port of the forward (see `hc forward ls`).
    pub local: u16,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct ForwardView {
    /// The port here, on 127.0.0.1.
    pub local: u16,
    /// What to open here: `http://127.0.0.1:<local>`.
    pub url: String,
    /// The machine, by its name here.
    pub machine: String,
    /// The port there.
    pub port: u16,
    /// Connections being carried now.
    pub connections: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct ForwardAddResult {
    #[serde(flatten)]
    pub forward: ForwardView,
    /// False: it was already forwarded, and this is that forward.
    pub created: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct ForwardListResult {
    /// By local port.
    pub forwards: Vec<ForwardView>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct TunnelOpenParams {
    /// The port to reach on this machine's loopback.
    pub port: u16,
    /// The channel the caller carries it on, with the TUNNEL bit (1 << 31).
    pub channel: u32,
}

#[derive(Serialize, JsonSchema)]
pub struct TunnelOpenResult {
    pub channel: u32,
    /// The port our connection to it comes from, on this machine's loopback.
    pub from: u16,
}

struct Forward {
    local: u16,
    /// The machine's id: a rename keeps the forward.
    machine: String,
    port: u16,
    connections: Arc<AtomicUsize>,
    task: tokio::task::AbortHandle,
}

#[derive(Default)]
pub struct Forwards(Mutex<Vec<Forward>>);

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort(); // its listener and every connection it carries
    }
}

fn view(core: &Core, f: &Forward) -> ForwardView {
    let st = core.lock();
    let machine = st.machines.iter().find(|m| m.id == f.machine).map_or_else(|| f.machine.clone(), |m| m.name.clone());
    ForwardView {
        local: f.local,
        url: format!("http://127.0.0.1:{}", f.local),
        machine,
        port: f.port,
        connections: f.connections.load(Ordering::SeqCst),
    }
}

/// Tells subscribers: `change` is `added`, `removed` or `connections`.
fn tell(core: &Core, change: &str, v: &ForwardView) {
    let mut data = json!(v);
    data["change"] = change.into();
    let mut st = core.lock();
    core.core_event(&mut st, "forward", data);
}

fn refuse_afar(core: &Call<'_>) -> Result<(), RpcError> {
    match core.conn.is_some_and(|c| crate::remote::is_peer(core, c)) {
        true => Err(RpcError::new("denied", "forwards are set up by the core that listens", "")),
        false => Ok(()),
    }
}

pub(crate) async fn forward_add(core: &Call<'_>, p: ForwardAddParams) -> Result<ForwardAddResult, RpcError> {
    refuse_afar(core)?;
    if p.port == 0 {
        return Err(RpcError::invalid_params("port 0 is not a port"));
    }
    let m = {
        let st = core.lock();
        let found = st.machines.iter().find(|m| m.name == p.on).cloned();
        found.ok_or_else(|| crate::machines::unknown(&st.machines, &p.on))?
    };
    let existing = lock(&core.forwards.0).iter().position(|f| f.machine == m.id && f.port == p.port);
    if let Some(i) = existing {
        let v = view(core, &lock(&core.forwards.0)[i]);
        if p.local.is_some_and(|l| l != v.local) {
            return Err(RpcError::new(
                "taken",
                format!("{}:{} is already forwarded to local port {}", m.name, p.port, v.local),
                format!("use it, or hc forward rm {} first", v.local),
            ));
        }
        return Ok(ForwardAddResult { forward: v, created: false });
    }
    // The same number reads best, unless the machine is this host: there that
    // port is its own, and a forward to it with nothing there would reach itself.
    let same = (m.host != core.info.name).then_some(p.port);
    let listener = bind(p.local, same).await?;
    let local = listener.local_addr().map_err(|e| RpcError::internal(e.to_string()))?.port();
    let connections = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn(accept(core.core.clone(), m.id.clone(), local, p.port, listener, connections.clone()));
    let f = Forward { local, machine: m.id, port: p.port, connections, task: task.abort_handle() };
    let v = view(core, &f);
    lock(&core.forwards.0).push(f);
    tell(core, "added", &v);
    Ok(ForwardAddResult { forward: v, created: true })
}

async fn bind(local: Option<u16>, same: Option<u16>) -> Result<tokio::net::TcpListener, RpcError> {
    let at = |p: u16| tokio::net::TcpListener::bind(("127.0.0.1", p));
    match local {
        Some(l) => at(l).await.map_err(|e| {
            RpcError::new(
                "taken",
                format!("can't listen on local port {l}: {e}"),
                "pick another --local, or leave it out",
            )
        }),
        None => match at(same.unwrap_or(0)).await {
            Ok(listener) => Ok(listener),
            Err(_) => at(0).await.map_err(|e| RpcError::internal(format!("can't listen here: {e}"))),
        },
    }
}

pub(crate) async fn forward_list(core: &Call<'_>, _: crate::api::Empty) -> Result<ForwardListResult, RpcError> {
    let mut forwards: Vec<ForwardView> = lock(&core.forwards.0).iter().map(|f| view(core, f)).collect();
    forwards.sort_by_key(|f| f.local);
    Ok(ForwardListResult { forwards })
}

pub(crate) async fn forward_rm(core: &Call<'_>, p: ForwardRmParams) -> Result<ForwardView, RpcError> {
    refuse_afar(core)?;
    let gone = {
        let mut forwards = lock(&core.forwards.0);
        let i = forwards.iter().position(|f| f.local == p.local).ok_or_else(|| {
            RpcError::new("not_found", format!("no forward on local port {}", p.local), "see hc forward ls")
        })?;
        forwards.remove(i)
    };
    let v = view(core, &gone);
    drop(gone);
    tell(core, "removed", &v);
    Ok(v)
}

/// A machine was forgotten: its forwards go with it.
pub fn forget_machine(core: &Core, id: &str) {
    let gone: Vec<Forward> = {
        let mut forwards = lock(&core.forwards.0);
        let (gone, kept) = std::mem::take(&mut *forwards).into_iter().partition(|f| f.machine == id);
        *forwards = kept;
        gone
    };
    for f in gone {
        let v = view(core, &f);
        drop(f);
        tell(core, "removed", &v);
    }
}

/// Counts a carried connection while it lives, telling subscribers.
struct Counted {
    core: Arc<Core>,
    local: u16,
    count: Arc<AtomicUsize>,
}

impl Counted {
    fn new(core: Arc<Core>, local: u16, count: Arc<AtomicUsize>) -> Counted {
        count.fetch_add(1, Ordering::SeqCst);
        connections_changed(&core, local, &count);
        Counted { core, local, count }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
        connections_changed(&self.core, self.local, &self.count);
    }
}

fn connections_changed(core: &Core, local: u16, count: &Arc<AtomicUsize>) {
    let v = lock(&core.forwards.0)
        .iter()
        .find(|f| f.local == local && Arc::ptr_eq(&f.connections, count))
        .map(|f| view(core, f));
    if let Some(v) = v {
        tell(core, "connections", &v);
    }
}

pub(crate) fn listens_on(core: &Core, port: u16) -> bool {
    lock(&core.forwards.0).iter().any(|f| f.local == port)
}

async fn accept(
    core: Arc<Core>,
    machine: String,
    local: u16,
    port: u16,
    listener: tokio::net::TcpListener,
    n: Arc<AtomicUsize>,
) {
    let mut carried = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((sock, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await; // out of descriptors: let some close
                    continue;
                };
                let _ = sock.set_nodelay(true);
                let (core, machine, n) = (core.clone(), machine.clone(), n.clone());
                carried.spawn(async move {
                    let _counted = Counted::new(core.clone(), local, n);
                    let m = core.lock().machines.iter().find(|m| m.id == machine).cloned();
                    let Some(m) = m else { return };
                    if let Err(e) = crate::remote::carry(&core, &m, port, sock).await {
                        eprintln!("core: forward {local} -> {}:{port}: {}", m.name, e.message);
                    }
                });
            }
            Some(_) = carried.join_next(), if !carried.is_empty() => {}
        }
    }
}

// The far end.

/// A frame on a tunnel channel of a connection to us: to its task. CREDIT is
/// the caller's grant for what we send. False: not a tunnel channel.
pub fn tunnel_in(conn: &Conn, channel: u32, kind: u8, payload: &[u8]) -> bool {
    if channel & TUNNEL == 0 {
        return false;
    }
    if kind == wire::CREDIT && payload.len() == 4 {
        let n = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
        conn.with(|out| out.tunnel_credit(channel, n));
    } else if kind == wire::CLOSE {
        lock(&conn.tunnels).remove(&channel);
        conn.with(|out| out.discard(channel));
    } else if kind == wire::DATA {
        let mut tunnels = lock(&conn.tunnels);
        if let Some(t) = tunnels.get(&channel)
            && !t.give(kind, payload.to_vec())
        {
            tunnels.remove(&channel);
            conn.with(|out| out.close(channel, b""));
        }
    }
    true
}

/// The connection went: its tunnels close.
pub fn conn_gone(conn: &Conn) {
    lock(&conn.tunnels).clear();
}

pub(crate) async fn tunnel_open(core: &Call<'_>, p: TunnelOpenParams) -> Result<TunnelOpenResult, RpcError> {
    let Some(conn) = core.conn else {
        return Err(RpcError::new("needs_framed", "a tunnel needs a framed connection", ""));
    };
    let channel = p.channel;
    if channel & TUNNEL == 0 || lock(&conn.tunnels).contains_key(&channel) {
        return Err(RpcError::invalid_params(format!("channel {channel} is not a free tunnel channel")));
    }
    let sock = loopback(p.port).await?;
    let from = sock.local_addr().map_or(0, |a| a.port());
    let _ = sock.set_nodelay(true);
    let (tunnel, inbox) = Tunnel::new();
    {
        let mut tunnels = lock(&conn.tunnels);
        if conn.gone.load(Ordering::SeqCst) || tunnels.contains_key(&channel) {
            return Err(RpcError::invalid_params(format!("channel {channel} is no longer available")));
        }
        tunnels.insert(channel, tunnel);
    }
    conn.with(|out| out.open(channel));
    tokio::spawn(carry_here(conn.clone(), channel, sock, inbox));
    Ok(TunnelOpenResult { channel, from })
}

/// 127.0.0.1, else ::1 (`localhost` servers may listen on either).
async fn loopback(port: u16) -> Result<tokio::net::TcpStream, RpcError> {
    let dial =
        |host: &'static str| tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect((host, port)));
    let mut why = String::new();
    for host in ["127.0.0.1", "::1"] {
        match dial(host).await {
            Ok(Ok(sock)) => return Ok(sock),
            Ok(Err(e)) => why = e.to_string(),
            Err(_) => why = "no answer within 5 s".into(),
        }
    }
    Err(RpcError::new("refused", format!("nothing answers on port {port} here: {why}"), "start it, or check the port"))
}

/// Each direction ends on its own: the service's last byte goes out as CLOSE
/// `eof` once delivered, the caller's as an empty DATA; the socket goes when
/// both have, or at once on an abort.
async fn carry_here(conn: Arc<Conn>, channel: u32, sock: tokio::net::TcpStream, mut inbox: Inbox) {
    let (mut r, mut w) = sock.into_split();
    let mut buf = vec![0; CHUNK];
    let (mut reading, mut writing) = (true, true);
    while reading || writing {
        // What we queue goes out as the caller grants it; never more than a window waits.
        let room = conn.outbox().queued(channel) < wire::WINDOW;
        tokio::select! {
            _ = &mut inbox.cancelled => return,
            n = r.read(&mut buf), if reading && room => match n {
                Ok(n) if n > 0 => conn.with(|out| {
                    out.data(channel, &buf[..n]);
                }),
                Ok(_) => {
                    reading = false;
                    conn.with(|out| out.finish(channel, EOF)); // once all of it is out
                }
                Err(_) => {
                    conn.with(|out| out.close(channel, b""));
                    break;
                }
            },
            () = tokio::time::sleep(Duration::from_millis(5)), if reading && !room => {}
            msg = inbox.rx.recv() => match msg {
                Some((wire::DATA, bytes)) if bytes.is_empty() => {
                    inbox.consumed(wire::DATA, 0);
                    let _ = w.shutdown().await;
                    writing = false;
                }
                Some((wire::DATA, bytes)) => {
                    let wrote = tokio::select! {
                        _ = &mut inbox.cancelled => return,
                        result = w.write_all(&bytes) => result,
                    };
                    inbox.consumed(wire::DATA, bytes.len());
                    if wrote.is_err() {
                        conn.with(|out| out.close(channel, b""));
                        break;
                    }
                    let granted = wire::encode(channel, wire::CREDIT, &(bytes.len() as u32).to_le_bytes());
                    conn.with(|out| out.control(granted));
                }
                None => return,
                Some((kind, bytes)) => inbox.consumed(kind, bytes.len()),
            },
        }
    }
    lock(&conn.tunnels).remove(&channel);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tunnel_whose_sender_goes_past_its_credit_is_closed_not_queued() {
        let conn = Conn::default();
        let channel = TUNNEL | 1;
        let (tunnel, mut inbox) = Tunnel::new();
        lock(&conn.tunnels).insert(channel, tunnel);
        conn.with(|out| out.open(channel));
        let half = vec![0; wire::WINDOW / 2];
        assert!(tunnel_in(&conn, channel, wire::DATA, &half));
        assert!(tunnel_in(&conn, channel, wire::DATA, &half), "a whole window is what it was granted");
        assert!(lock(&conn.tunnels).contains_key(&channel));
        tunnel_in(&conn, channel, wire::DATA, b"x");
        assert!(!lock(&conn.tunnels).contains_key(&channel), "one byte past it");
        assert_eq!(conn.outbox().next_frame(), Some(wire::encode(channel, wire::CLOSE, b"")));
        let (mut queued, mut ended) = (0, false);
        while let Ok(frame) = inbox.rx.try_recv() {
            queued += frame.1.len();
        }
        if inbox.rx.try_recv() == Err(mpsc::error::TryRecvError::Disconnected) {
            ended = true;
        }
        assert_eq!((queued, ended), (wire::WINDOW, true), "nothing past the window was kept");
        assert!(inbox.cancelled.try_recv().is_err());
    }
    #[test]
    fn an_abort_reaches_a_blocked_tunnel_without_waiting_for_queued_writes() {
        let conn = Conn::default();
        let channel = TUNNEL | 1;
        let (tunnel, mut inbox) = Tunnel::new();
        lock(&conn.tunnels).insert(channel, tunnel);
        conn.with(|out| out.open(channel));
        tunnel_in(&conn, channel, wire::DATA, b"waiting to be written");
        assert!(matches!(inbox.cancelled.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        tunnel_in(&conn, channel, wire::CLOSE, b"");
        assert!(matches!(inbox.cancelled.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        assert!(!lock(&conn.tunnels).contains_key(&channel));
        assert_eq!(inbox.rx.try_recv().unwrap().1, b"waiting to be written");
    }
}
