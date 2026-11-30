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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot};

/// Channels with this bit carry a forwarded connection; the side that dials
/// picks them, so they never meet the channels a core hands out.
pub const TUNNEL: u32 = 1 << 31;
/// Bytes read at once from a forwarded socket.
pub const CHUNK: usize = 16 * 1024;

pub(crate) const LOOPBACK_HOST: &str = "forward_loopback_host";

/// CLOSE with this reason: the sender wrote its last, the other way still
/// flows (a half-close). Any other CLOSE ends the tunnel.
pub const EOF: &[u8] = b"eof";

/// A tunnel's ordered payload plus an out-of-band abort. Every queued frame
/// carries at least one byte except for its single, terminal EOF marker.
pub struct Tunnel {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    flow: Arc<Flow>,
    eof: AtomicBool,
    _keep_alive: oneshot::Sender<()>,
}

pub struct Inbox {
    pub rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pub flow: Arc<Flow>,
    pub cancelled: oneshot::Receiver<()>,
}

pub struct Flow {
    waiting: AtomicUsize,
    credit: Mutex<usize>,
    granted: Notify,
}

impl Tunnel {
    pub fn new() -> (Tunnel, Inbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        let flow =
            Arc::new(Flow { waiting: AtomicUsize::new(0), credit: Mutex::new(wire::WINDOW), granted: Notify::new() });
        let (keep_alive, cancelled) = oneshot::channel();
        let tunnel = Tunnel { tx, flow: flow.clone(), eof: AtomicBool::new(false), _keep_alive: keep_alive };
        (tunnel, Inbox { rx, flow, cancelled })
    }

    /// False if this direction ended or the sender exceeded the granted window.
    pub fn give(&self, payload: Vec<u8>) -> bool {
        if self.eof.load(Ordering::Relaxed) {
            return false;
        }
        if payload.is_empty() {
            self.eof.store(true, Ordering::Relaxed);
        } else if self.flow.waiting.fetch_add(payload.len(), Ordering::Relaxed) + payload.len() > wire::WINDOW {
            return false;
        }
        self.tx.send(payload).is_ok()
    }

    /// CREDIT never sits behind a stalled write to the local socket.
    pub fn grant(&self, bytes: usize) {
        {
            let mut credit = lock(&self.flow.credit);
            *credit = credit.saturating_add(bytes).min(wire::WINDOW);
        }
        self.flow.granted.notify_one();
    }
}

impl Flow {
    pub async fn room(&self) -> usize {
        loop {
            let credit = *lock(&self.credit);
            if credit > 0 {
                return credit.min(CHUNK);
            }
            self.granted.notified().await;
        }
    }

    pub fn spent(&self, bytes: usize) {
        *lock(&self.credit) -= bytes;
    }
}

/// Writes a received TCP stream in order, returning credit after its bytes
/// reach the socket. An empty payload shuts down only this direction.
pub async fn receive(
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    flow: &Flow,
    mut socket: impl AsyncWrite + Unpin,
    mut grant: impl FnMut(usize) -> std::io::Result<()>,
) -> std::io::Result<()> {
    while let Some(bytes) = rx.recv().await {
        if bytes.is_empty() {
            return socket.shutdown().await;
        }
        socket.write_all(&bytes).await?;
        flow.waiting.fetch_sub(bytes.len(), Ordering::Relaxed);
        grant(bytes.len())?;
    }
    Err(std::io::ErrorKind::ConnectionAborted.into())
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
    /// The machine whose port it is (see `rgn machine ls`).
    #[arg(long, value_name = "MACHINE")]
    pub on: String,
    /// The port there, on its 127.0.0.1 (or ::1).
    pub port: u16,
    /// Keep this loopback address here and there: `localhost`, `127.0.0.1`
    /// or `::1`. The default listens on IPv4 here and accepts either there.
    #[arg(long, value_name = "LOOPBACK")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The port here (default: the same number when free and the machine is
    /// not this host, else any free one).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<u16>,
}

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct ForwardRmParams {
    /// The local port of the forward (see `rgn forward ls`).
    pub local: u16,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct ForwardView {
    /// The local loopback port.
    pub local: u16,
    /// The URL of the local listener.
    pub url: String,
    /// The machine, by its name here.
    pub machine: String,
    /// The port there.
    pub port: u16,
    /// The chosen loopback address, when one was specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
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
    /// Only this loopback (`127.0.0.1` or `::1`); default: 127.0.0.1, else ::1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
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
    host: Option<String>,
    connections: Arc<AtomicUsize>,
    tasks: Vec<tokio::task::AbortHandle>,
}

#[derive(Default)]
pub struct Forwards(Mutex<Vec<Forward>>);

impl Drop for Forward {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort(); // its listener and every connection it carries
        }
    }
}

fn view(core: &Core, f: &Forward) -> ForwardView {
    let st = core.lock();
    let machine = st.machines.iter().find(|m| m.id == f.machine).map_or_else(|| f.machine.clone(), |m| m.name.clone());
    ForwardView {
        local: f.local,
        url: format!(
            "http://{}:{}",
            match f.host.as_deref() {
                Some("::1") => "[::1]",
                Some("localhost") => "localhost",
                _ => "127.0.0.1",
            },
            f.local
        ),
        machine,
        port: f.port,
        host: f.host.clone(),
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
    let host = loopback_host(p.host.as_deref())?;
    let m = {
        let st = core.lock();
        let found = st.machines.iter().find(|m| m.name == p.on).cloned();
        found.ok_or_else(|| crate::machines::unknown(&st.machines, &p.on))?
    };
    if matches!(host.as_deref(), Some("127.0.0.1" | "::1")) {
        crate::remote::require_loopback_host(core, &m).await?;
    }
    let existing_reply = |v: ForwardView| -> Result<ForwardAddResult, RpcError> {
        if p.local.is_some_and(|l| l != v.local) {
            return Err(RpcError::new(
                "taken",
                format!("{}:{} is already forwarded to local port {}", m.name, p.port, v.local),
                format!("use it, or rgn forward rm {} first", v.local),
            ));
        }
        Ok(ForwardAddResult { forward: v, created: false })
    };
    if let Some(v) = lock(&core.forwards.0)
        .iter()
        .find(|f| f.machine == m.id && f.port == p.port && f.host == host)
        .map(|f| view(core, f))
    {
        return existing_reply(v);
    }
    // The same number reads best, unless the machine is this host: there that
    // port is its own, and a forward to it with nothing there would reach itself.
    let same = (m.host != core.info.name).then_some(p.port);
    let (local, listeners) = bind(core, p.local, same, host.as_deref())?;
    let v = {
        let mut forwards = lock(&core.forwards.0);
        if let Some(v) = forwards
            .iter()
            .find(|f| f.machine == m.id && f.port == p.port && f.host == host)
            .map(|f| view(core, f))
        {
            return existing_reply(v);
        }
        let connections = Arc::new(AtomicUsize::new(0));
        let tasks = listeners
            .into_iter()
            .map(|listener| {
                tokio::spawn(accept(
                    core.core.clone(),
                    m.id.clone(),
                    local,
                    (p.port, host.clone()),
                    listener,
                    connections.clone(),
                ))
                .abort_handle()
            })
            .collect();
        let f = Forward { local, machine: m.id, port: p.port, host, connections, tasks };
        let v = view(core, &f);
        forwards.push(f);
        v
    };
    tell(core, "added", &v);
    Ok(ForwardAddResult { forward: v, created: true })
}

fn bind(
    core: &Core,
    local: Option<u16>,
    same: Option<u16>,
    host: Option<&str>,
) -> Result<(u16, Vec<tokio::net::TcpListener>), RpcError> {
    use std::io;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};

    let at = |port: u16| -> io::Result<(u16, Vec<tokio::net::TcpListener>)> {
        let addr = if host == Some("::1") {
            SocketAddr::from((Ipv6Addr::LOCALHOST, port))
        } else {
            SocketAddr::from((Ipv4Addr::LOCALHOST, port))
        };
        let primary = TcpListener::bind(addr)?;
        let port = primary.local_addr()?.port();
        // Forward stop identifies a forward by its port, across both families.
        if listens_on(core, port, None) {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let mut listeners = vec![primary];
        if host == Some("localhost") {
            match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
                Ok(listener) => listeners.push(listener),
                Err(e) if matches!(e.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied) => {
                    return Err(e);
                }
                // Some systems have no IPv6 loopback (or no IPv6 stack).
                Err(_) => {}
            }
        }
        let listeners = listeners
            .into_iter()
            .map(|listener| {
                listener.set_nonblocking(true)?;
                tokio::net::TcpListener::from_std(listener)
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok((port, listeners))
    };
    if let Some(port) = local {
        return at(port).map_err(|e| {
            RpcError::new("taken", format!("can't listen on local port {port}: {e}"), "pick another --local")
        });
    }
    if let Some(port) = same
        && let Ok(listeners) = at(port)
    {
        return Ok(listeners);
    }
    for _ in 0..8 {
        match at(0) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            result => return result.map_err(|e| RpcError::internal(format!("can't listen here: {e}"))),
        }
    }
    Err(RpcError::internal("could not find an available local port"))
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
            RpcError::new("not_found", format!("no forward on local port {}", p.local), "see rgn forward ls")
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

pub(crate) fn listens_on(core: &Core, port: u16, host: Option<&str>) -> bool {
    lock(&core.forwards.0).iter().any(|f| {
        f.local == port
            && match (host, f.host.as_deref()) {
                (Some("::1"), None | Some("127.0.0.1")) | (Some("127.0.0.1"), Some("::1")) => false,
                _ => true,
            }
    })
}

async fn accept(
    core: Arc<Core>,
    machine: String,
    local: u16,
    (port, host): (u16, Option<String>),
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
                let (core, machine, n, host) = (core.clone(), machine.clone(), n.clone(), host.clone());
                carried.spawn(async move {
                    let _counted = Counted::new(core.clone(), local, n);
                    let m = core.lock().machines.iter().find(|m| m.id == machine).cloned();
                    let Some(m) = m else { return };
                    if let Err(e) = crate::remote::carry(&core, &m, port, host.as_deref(), sock).await {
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
            && !t.give(payload.to_vec())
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
    let sock = loopback(p.port, loopback_host(p.host.as_deref())?.as_deref()).await?;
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

/// A chosen loopback (`127.0.0.1` or `::1`; `[::1]` as URLs write it), or none.
pub(crate) fn loopback_host(host: Option<&str>) -> Result<Option<String>, RpcError> {
    match host.map(|h| if h == "[::1]" { "::1" } else { h }) {
        None => Ok(None),
        Some(h @ ("127.0.0.1" | "::1" | "localhost")) => Ok(Some(h.to_owned())),
        Some(h) => Err(RpcError::invalid_params(format!("host is localhost, 127.0.0.1 or ::1, not {h:?}"))),
    }
}

/// `host`, or 127.0.0.1, else ::1 (`localhost` servers may listen on either).
async fn loopback(port: u16, host: Option<&str>) -> Result<tokio::net::TcpStream, RpcError> {
    let dial =
        |host: &'static str| tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect((host, port)));
    let mut why = String::new();
    let hosts: &[&'static str] = match host {
        Some("::1") => &["::1"],
        Some("127.0.0.1") => &["127.0.0.1"],
        _ => &["127.0.0.1", "::1"],
    };
    for &host in hosts {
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
async fn carry_here(conn: Arc<Conn>, channel: u32, sock: tokio::net::TcpStream, inbox: Inbox) {
    let Inbox { rx, flow, mut cancelled } = inbox;
    let (mut r, w) = sock.into_split();
    let send = async {
        let mut buf = vec![0; CHUNK];
        loop {
            let room = wire::WINDOW.saturating_sub(conn.outbox().queued(channel)).min(CHUNK);
            if room == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            let n = r.read(&mut buf[..room]).await?;
            if n == 0 {
                conn.with(|out| out.finish(channel, EOF));
                return Ok(());
            }
            conn.with(|out| {
                out.data(channel, &buf[..n]);
            });
        }
    };
    let recv = receive(rx, &flow, w, |n| {
        let granted = wire::encode(channel, wire::CREDIT, &(n as u32).to_le_bytes());
        conn.with(|out| out.control(granted));
        Ok(())
    });
    tokio::select! {
        biased;
        _ = &mut cancelled => return,
        result = async { tokio::try_join!(send, recv) } => {
            if result.is_err() {
                conn.with(|out| out.close(channel, b""));
            }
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
            queued += frame.len();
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
        assert_eq!(inbox.rx.try_recv().unwrap(), b"waiting to be written");
    }
    #[tokio::test]
    async fn tunnel_credit_remains_available_when_writes_are_waiting() {
        let (tunnel, mut inbox) = Tunnel::new();
        inbox.flow.spent(wire::WINDOW);
        assert!(tunnel.give(vec![1; wire::WINDOW]));
        tunnel.grant(23);
        assert_eq!(inbox.flow.room().await, 23);
        assert_eq!(inbox.rx.try_recv().unwrap().len(), wire::WINDOW);
        assert!(tunnel.give(Vec::new()), "EOF is allowed after a full window");
        assert!(!tunnel.give(Vec::new()), "only one EOF can be buffered");
    }
}
