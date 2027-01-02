//! The app's one host store, and the screens' `ClientPort` over
//! `regina_client::port::Network`.
//!
//! - **One connection per paired host.** [`Wire::dial`] starts it and answers
//!   its handle; every request is a `Network` request, and the outcomes come
//!   back in one [`Wire::take`] drain (state, lists, numbered replies, the
//!   attachments' streams). Nothing here blocks the view: `Network` runs the
//!   connections and each attachment's stream on threads of its own.
//! - **The terminal canvas's link** ([`WireLink`]): a `regina-terminal` `Link`
//!   for one terminal — input and resize go to that attachment as requests,
//!   and automatic replies (cursor reports, device attributes) too. The
//!   session gets its stream back through [`crate::terminal::ingest`], fed by
//!   the `Term` events of the drain.
//! - **The records** map field for field: `regina_client`'s workspaces and
//!   terminals into `regina_app::model`, its states and frame types into the
//!   app's seam ([`regina_app::real`]).
//!
//! The store itself is `AppCore`'s (`app:/data/hosts.json` plus the
//! `regina-hosts` secret); a build before the integration also kept the
//! transport's own `regina.hosts` secret, which [`crate::Regina`] reads once
//! and folds in (`AppCore::import_legacy`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use exact_runner::Native;
use regina_app::backend::TermStream;
use regina_app::model::{Status, Terminal, TerminalKey, Transport, Workspace};
use regina_app::real::{
    ClientHost, ClientPort, Connection, PortEvent, PortRequest, PortState, PortTermEvent,
};
use regina_client::port::{ConnId, Network, PortEvent as WireEvent, Request as WireRequest};
use regina_client::Remote;
use regina_client::{
    ConnectionState as WireState, Error, Host as WireHost, SshRoute, Status as WireStatus, TermEvent as WireTerm,
    Transport as WireTransport, Workspace as WireWorkspace,
};
use regina_terminal::{Link, LinkDown};

/// Topics the view watches: hosts and lists, and a terminal's stream.
pub const TOPIC_NET: &str = "regina.net";
pub const TOPIC_SCREEN: &str = "regina.screen";

type WorkspacesCache = Arc<Mutex<HashMap<ConnId, (u64, Vec<Workspace>)>>>;
type HistoryCache = Arc<Mutex<HashMap<ConnId, (u64, Vec<String>)>>>;

/// The network, shared by the screens' backend and the terminals' links.
/// `Network`'s calls are non-blocking, so the lock is held for a moment only.
#[derive(Clone)]
pub struct Wire {
    net: Arc<Mutex<Network>>,
    /// The host each connection belongs to, so a terminal's key can be built.
    hosts: Arc<Mutex<HashMap<ConnId, String>>>,
    /// Cached `regina_app::model::Workspace` list per connection, keyed by `Client::workspaces_rev()`.
    /// Avoids cloning `TerminalInfo` (and its `raw: serde_json::Value` `BTreeMap`) and re-running
    /// `programs::of` on every tick / terminal frame when neither layout nor terminals changed.
    workspaces_cache: WorkspacesCache,
    /// Cached formatted history lines per connection, keyed by `Client::history_rev()`.
    history_cache: HistoryCache,
}

impl Wire {
    /// A network that wakes the view on `native` when something arrives.
    pub fn new(native: Native) -> Wire {
        Self::from_network(native, Network::default())
    }

    /// A network wired with a userspace mesh dialer (for example embedded
    /// Headscale) so tailnet QUIC, pinned-TLS TCP, and SSH dials route through
    /// the mesh when active and fall back to OS sockets otherwise.
    pub fn with_mesh(native: Native, mesh: Arc<dyn regina_client::mesh::MeshDialer>) -> Wire {
        Self::from_network(native, Network::with_mesh(regina_client::Options::default(), mesh))
    }

    fn from_network(native: Native, net: Network) -> Wire {
        let hosts: Arc<Mutex<HashMap<ConnId, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let hosts_for_wake = hosts.clone();
        let announce = native;
        net.set_waker(move |kind| match kind {
            regina_client::port::Wake::Topology => announce.changed(TOPIC_NET),
            regina_client::port::Wake::Terminal { conn, terminal } => {
                let host = hosts_for_wake
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&conn)
                    .cloned();
                let visible = match host {
                    Some(host) => {
                        let key = TerminalKey::new(host, terminal).encode();
                        crate::terminal::sync::is_visible(&key)
                    }
                    None => true,
                };
                if visible {
                    announce.changed(TOPIC_SCREEN);
                }
            }
        });
        Wire {
            net: Arc::new(Mutex::new(net)),
            hosts,
            workspaces_cache: Arc::new(Mutex::new(HashMap::new())),
            history_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&Network) -> T) -> T {
        let net = self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&net)
    }

    /// The connection a paired host runs on, if it is dialled.
    pub fn connection(&self, host: &str) -> Option<Connection> {
        self.hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(_, h)| *h == host)
            .map(|(c, _)| *c)
    }

    /// Ensures a loopback-only (`127.0.0.1`) forward to `remote_port` on `host_id`
    /// over its framed `regina-client` connection (`tunnel.open`).
    pub fn forward_localhost(
        &self,
        host_id: &str,
        remote_port: u16,
        remote_host: Option<&str>,
    ) -> Result<regina_client::forward::Forwarded, regina_client::forward::ForwardError> {
        let conn = self
            .connection(host_id)
            .ok_or_else(|| regina_client::forward::ForwardError::TunnelFailed("host is not connected".into()))?;
        self.with(|net| net.forward_localhost(conn, remote_port, remote_host))
    }

    /// Ensures a loopback-only (`127.0.0.1`) forward to `remote_port` on a routed
    /// machine (`machine/tN`) via the host core's `forward.add` RPC (`on`, `local: "127.0.0.1"`,
    /// `persist: false`). If `host_id` itself is remote (`!host_is_local`), chains a
    /// `forward_localhost` hop from `host_id`'s `127.0.0.1:<host_local_port>` onto this laptop.
    pub fn forward_routed_machine(
        &self,
        host_id: &str,
        host_is_local: bool,
        machine: &str,
        remote_port: u16,
        remote_host: Option<&str>,
    ) -> Result<regina_client::forward::Forwarded, regina_client::forward::ForwardError> {
        use regina_client::forward::{ForwardError, Forwarded, forward_add_params};

        let conn = self
            .connection(host_id)
            .ok_or_else(|| ForwardError::TunnelFailed("host is not connected".into()))?;
        let client = self
            .with(|net| net.client(conn))
            .ok_or_else(|| ForwardError::TunnelFailed("host is not connected".into()))?;

        // `forward.add` reuses an existing forward for (on, port, host), tries binding
        // `127.0.0.1:<port>` first, and falls back to an ephemeral `127.0.0.1:0` port.
        let req = forward_add_params(machine, remote_port, remote_host);
        let added = client
            .call_timeout("forward.add", req, Duration::from_secs(10))
            .map_err(|e| ForwardError::TunnelFailed(e.message))?;

        let state = added.get("state").and_then(|v| v.as_str()).unwrap_or("active");
        if state != "active" {
            let reason = added
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("machine is unreachable");
            return Err(ForwardError::TunnelFailed(format!("{machine}: {reason}")));
        }

        let host_local_port = added
            .get("local")
            .and_then(|v| v.as_u64())
            .filter(|&p| (1..=65535).contains(&p))
            .ok_or_else(|| ForwardError::TunnelFailed("core returned no local port".into()))? as u16;
        let reused = added.get("created").and_then(|v| v.as_bool()) == Some(false);

        let forwarded = if host_is_local {
            Forwarded {
                local_port: host_local_port,
                reused,
            }
        } else {
            // Multi-hop: `forward.add` bound `127.0.0.1:<host_local_port>` on the remote host;
            // bring that port onto this laptop's `127.0.0.1` via `tunnel.open`.
            self.forward_localhost(host_id, host_local_port, Some("127.0.0.1"))?
        };

        // `forward.add` binds lazily without probing the far port. Do a brief loopback probe
        // through the forward: if the far `tunnel.open` is refused, `dial_tunnel` immediately
        // closes our socket (EOF / reset), whereas a listening HTTP server keeps it open.
        if !probe_forwarded_port(forwarded.local_port) {
            if !reused {
                let _ = client.call_timeout(
                    "forward.rm",
                    serde_json::json!({ "local": host_local_port }),
                    Duration::from_secs(5),
                );
            }
            return Err(ForwardError::NothingListening {
                port: remote_port,
                reason: "nothing listening".into(),
            });
        }

        Ok(forwarded)
    }

    /// The terminal canvas's link to one attached terminal. `echo` is the
    /// hello's `regina_echo` (the session asks once, at attach).
    pub fn link(&self, host: &str, terminal: &str) -> Option<WireLink> {
        let conn = self.connection(host)?;
        let echo = matches!(
            self.state(conn),
            PortState::Connected { ref features, .. } if features.iter().any(|f| f == "regina_echo")
        );
        Some(WireLink {
            wire: self.clone(),
            conn,
            terminal: terminal.to_string(),
            echo,
        })
    }

    /// Where a terminal's stream belongs: `<host>~<terminal>`.
    pub fn key_of(&self, conn: Connection, terminal: &str) -> Option<String> {
        let host = self
            .hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&conn)
            .cloned()?;
        Some(TerminalKey::new(host, terminal).encode())
    }
}

impl ClientPort for Wire {
    fn dial(&mut self, host: &ClientHost) -> Connection {
        // A core on this machine is reached at its socket; one over ssh by
        // `regina-core connect`'s stdio on the other end. A host can carry both
        // a socket and a route (an old ssh import of this computer): the client
        // dials the socket and nothing else, because a socket path names one
        // core.
        let ssh = host
            .ssh_target
            .as_deref()
            .filter(|target| !target.is_empty())
            .map(|target| SshRoute {
                target: target.to_string(),
                via: host.ssh_via,
                session: host.ssh_session.clone().filter(|s| !s.is_empty()),
            });
        let conn = self.with(|net| {
            net.dial(WireHost {
                name: host.name.clone(),
                address: host.address.clone(),
                tcp_address: host.tcp_address.clone(),
                quic_candidates: host.quic_candidates.clone(),
                tcp_candidates: host.tcp_candidates.clone(),
                local_socket: host.local_socket.clone().filter(|path| !path.is_empty()),
                ssh,
                cert_pin: host.cert_pin.clone(),
                token: host.token.clone(),
                core_id: host.core_id.clone(),
                ..WireHost::default()
            })
        });
        self.hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(conn, host.id.clone());
        conn
    }

    fn hang_up(&mut self, conn: Connection) {
        self.with(|net| net.hang_up(conn));
        self.hosts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&conn);
        self.workspaces_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&conn);
        self.history_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&conn);
    }

    fn reconnect(&mut self, conn: Connection) {
        if let Some(client) = self.with(|net| net.client(conn)) {
            client.reconnect();
        }
    }

    fn state(&self, conn: Connection) -> PortState {
        match self.with(|net| net.state(conn)) {
            Some(s) => port_state(&s),
            None => PortState::Disconnected,
        }
    }

    fn workspaces_rev(&self, conn: Connection) -> Option<u64> {
        Some(self.with(|net| net.workspaces_rev(conn)))
    }

    fn workspaces(&self, conn: Connection) -> Vec<Workspace> {
        let rev = self.with(|net| net.workspaces_rev(conn));
        if rev == 0 {
            return Vec::new();
        }
        {
            let cache = self.workspaces_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_rev, cached)) = cache.get(&conn) {
                if *cached_rev == rev {
                    return cached.clone();
                }
            }
        }
        let fresh: Vec<Workspace> = self.with(|net| net.workspaces(conn)).into_iter().map(workspace).collect();
        let mut cache = self.workspaces_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(conn, (rev, fresh.clone()));
        fresh
    }

    fn history_rev(&self, conn: Connection) -> Option<u64> {
        Some(self.with(|net| net.history_rev(conn)))
    }

    fn history(&self, conn: Connection) -> Vec<String> {
        let rev = self.with(|net| net.history_rev(conn));
        if rev == 0 {
            return Vec::new();
        }
        {
            let cache = self.history_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_rev, cached)) = cache.get(&conn) {
                if *cached_rev == rev {
                    return cached.clone();
                }
            }
        }
        let fresh: Vec<String> = self
            .with(|net| net.client(conn))
            .map(|c| {
                // The newest 200: the backend logs what follows the last line
                // it logged, so the oldest ones would freeze the log.
                let all = c.history();
                let from = all.len().saturating_sub(200);
                all[from..].iter().map(|e| format!("{} {}", e.at_ms, e.event)).collect()
            })
            .unwrap_or_default();
        let mut cache = self.history_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(conn, (rev, fresh.clone()));
        fresh
    }

    fn last_good(&self, conn: Connection) -> Option<(String, Transport)> {
        let good = self.with(|net| net.client(conn)).and_then(|c| c.host().last_good);
        good.map(|g| (g.address, transport_(g.transport)))
    }

    fn traffic(&self, conn: Connection) -> (u64, u64) {
        // regina-client keeps no byte counters; the core's own are not asked
        // for on a phone's link. The rows stay, showing zero.
        let _ = conn;
        (0, 0)
    }

    fn request(&mut self, conn: Connection, request: PortRequest) -> Result<u64, String> {
        let request = wire_request(request);
        self.with(|net| net.request(conn, request)).map_err(|e: Error| e.message)
    }

    fn take(&mut self) -> Vec<(Connection, PortEvent)> {
        self.with(|net| net.drain()).into_iter().map(|(conn, event)| (conn, port_event(event))).collect()
    }

    fn name(&self) -> &'static str {
        "regina-client"
    }
}

fn wire_request(request: PortRequest) -> WireRequest {
    match request {
        PortRequest::Attach { terminal, cols, rows, history } => {
            WireRequest::Attach { terminal, cols, rows, history }
        }
        PortRequest::Detach { terminal } => WireRequest::Detach { terminal },
        PortRequest::Input { terminal, bytes } => WireRequest::Input { terminal, bytes },
        PortRequest::Automatic { terminal, bytes } => WireRequest::Automatic { terminal, bytes },
        PortRequest::Resize { terminal, cols, rows } => WireRequest::Resize { terminal, cols, rows },
        PortRequest::Focus { terminal, focused } => WireRequest::Focus { terminal, focused },
        PortRequest::View { terminal, state } => WireRequest::View { terminal, state },
        PortRequest::Create { cwd, space, tab, cols, rows, on } => {
            WireRequest::Create { cwd, space, tab, cols, rows, on }
        }
        PortRequest::Rpc { method, params } => WireRequest::Rpc { method, params },
        PortRequest::DocGet { name, on } => WireRequest::DocGet { name, on },
        PortRequest::DocSet { name, version, value, on } => WireRequest::DocSet { name, version, value, on },
        PortRequest::Close { terminal } => WireRequest::Close { terminal },
        PortRequest::Rename { terminal, name } => WireRequest::Rename { terminal, name },
        PortRequest::Exec(c) => WireRequest::Exec(regina_client::exec::ExecCall {
            argv: c.argv,
            line: c.line,
            on: c.on,
            cwd: c.cwd,
            env: c.env,
            timeout_secs: c.timeout_secs,
            input: c.input,
        }),
    }
}

fn port_event(event: WireEvent) -> PortEvent {
    match event {
        WireEvent::State(s) => PortEvent::State(port_state(&s)),
        WireEvent::Topology { .. } => PortEvent::Topology,
        WireEvent::Core { kind, terminal, .. } => PortEvent::Core { kind, terminal },
        WireEvent::Term { terminal, event } => PortEvent::Term { terminal, event: term_event(event) },
        WireEvent::Reply { request, result } => {
            PortEvent::Reply { request, result: result.map_err(|e| e.message) }
        }
    }
}

fn port_state(state: &WireState) -> PortState {
    match state {
        WireState::Idle => PortState::Idle,
        WireState::Connecting { attempt, transport } => {
            PortState::Connecting { attempt: *attempt, transport: transport_(*transport) }
        }
        WireState::Connected { transport, features, rtt_ms } => PortState::Connected {
            transport: transport_(*transport),
            version: features.version.clone(),
            features: features.all.clone(),
            core_name: features.core_name.clone(),
            core_id: features.core_id.clone(),
            // The hello carries no home directory: cwds show in full.
            home: String::new(),
            cert_sha256: String::new(),
            rtt_ms: *rtt_ms,
            fallback_reason: String::new(),
        },
        WireState::Backoff { attempt, retry_in_ms, error } => {
            PortState::Backoff { attempt: *attempt, retry_in_ms: *retry_in_ms, message: error.message.clone() }
        }
        WireState::Failed { error } => PortState::Failed { message: error.message.clone() },
        WireState::Disconnected => PortState::Disconnected,
    }
}

fn term_event(event: WireTerm) -> PortTermEvent {
    match event {
        WireTerm::Output(bytes) => PortTermEvent::Output(bytes),
        WireTerm::PtyState { echo, icanon, ack_seq } => PortTermEvent::PtyState { echo, icanon, ack_seq },
        WireTerm::Ready { cols, rows, lines } => PortTermEvent::Ready { cols, rows, lines },
        WireTerm::History { lines, cols, vt } => PortTermEvent::History { lines, cols, vt },
        WireTerm::HistoryEnd { lines } => PortTermEvent::HistoryEnd { lines },
        WireTerm::Resized { cols, rows } => PortTermEvent::Resized { cols, rows },
        WireTerm::Suspended => PortTermEvent::Suspended,
        WireTerm::Resumed => PortTermEvent::Resumed,
        WireTerm::Closed { reason, exit_code } => PortTermEvent::Closed { reason, exit_code },
    }
}

fn transport_(t: WireTransport) -> Transport {
    match t {
        WireTransport::Quic => Transport::Quic,
        WireTransport::TcpTls => Transport::Tcp,
        WireTransport::Local => Transport::Local,
        WireTransport::Ssh => Transport::Ssh,
    }
}

fn status(s: WireStatus) -> Status {
    match s {
        WireStatus::None | WireStatus::Idle => Status::Idle,
        WireStatus::Working => Status::Running,
        WireStatus::Blocked => Status::Blocked,
        WireStatus::Done | WireStatus::Error => Status::Done,
    }
}

fn workspace(w: WireWorkspace) -> Workspace {
    Workspace {
        id: w.id,
        name: w.name,
        cwd: w.folder,
        terminals: w
            .sessions
            .into_iter()
            .map(|t| Terminal {
                id: t.address,
                title: t.title,
                custom_title: t.name,
                cwd: t.foreground_cwd.unwrap_or(t.cwd),
                // An agent's own report (OSC 7501 `app`) and what runs in front, as 0.1.27 read them
                // for the program table (`regina_app::programs`).
                agent: t.raw["status"]["app"].as_str().unwrap_or_default().to_string(),
                argv: t.raw["foreground"]["argv"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                program: t.foreground.unwrap_or_default(),
                status: status(t.status),
                status_kind: t.raw["status"]["kind"].as_str().unwrap_or_default().to_string(),
                status_message: t.status_message.unwrap_or_default(),
                // The core's `activity` (0.1.41 on; absent before): already clean and capped.
                activity: serde_json::from_value(t.raw["activity"].clone()).unwrap_or_default(),
                turn: t.raw["turn"].as_u64().unwrap_or(0),
                reported: t.raw["reported"].as_bool().unwrap_or(false),
                state_word: t.raw["status"]["state"].as_str().unwrap_or_default().to_string(),
                last_activity_ms: t.last_activity_ms as f64,
                cols: t.cols,
                rows: t.rows,
                keep: t.raw["keep"].as_bool().unwrap_or(false),
                has_resume: t.raw["resume_state"].as_str() == Some("saved"),
            })
            .collect(),
    }
}

/// One attached terminal's link to the core: `regina-terminal`'s `Link`
/// over the network's requests for that attachment.
pub struct WireLink {
    wire: Wire,
    conn: Connection,
    terminal: String,
    echo: bool,
}

impl Link for WireLink {
    fn supports_echo(&self) -> bool {
        self.echo
    }

    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        self.wire
            .request(self.conn, PortRequest::Input { terminal: self.terminal.clone(), bytes: bytes.to_vec() })
            .map_err(|_| LinkDown)
    }

    fn send_automatic(&mut self, bytes: &[u8]) {
        _ = self.wire.request(
            self.conn,
            PortRequest::Automatic { terminal: self.terminal.clone(), bytes: bytes.to_vec() },
        );
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        _ = self.wire.request(self.conn, PortRequest::Resize { terminal: self.terminal.clone(), cols, rows });
    }

    fn focus(&mut self, focused: bool) {
        _ = self.wire.request(self.conn, PortRequest::Focus { terminal: self.terminal.clone(), focused });
    }

    fn view(&mut self, state: u8) {
        _ = self.wire.request(self.conn, PortRequest::View { terminal: self.terminal.clone(), state });
    }
}

/// A terminal stream event as the canvas's session takes it.
pub fn stream_event(event: TermStream) -> Option<regina_terminal::StreamEvent> {
    use regina_terminal::StreamEvent;
    Some(match event {
        TermStream::Output(bytes) => StreamEvent::Data(bytes),
        TermStream::PtyState { echo, icanon, ack_seq } => StreamEvent::pty_state(echo, icanon, ack_seq),
        TermStream::Ready { lines, .. } => StreamEvent::Ready { lines },
        TermStream::History { lines, cols, vt } => StreamEvent::History { lines, cols, vt },
        TermStream::HistoryEnd { lines } => StreamEvent::HistoryEnd { lines },
        TermStream::Resized { cols, rows } => StreamEvent::Resized { cols, rows },
        TermStream::Suspended => StreamEvent::Lost,
        TermStream::Resumed => StreamEvent::Resumed,
        TermStream::Closed { reason, .. } => StreamEvent::Closed(reason),
    })
}

/// Briefly probe a local `forward.add` listener to see whether the far end accepts
/// connections. Returns `false` if the connect fails or the forward immediately closes
/// the socket (EOF / reset, which is what `regina-core`'s `dial_tunnel` does when
/// `tunnel.open` is refused). Returns `true` if a banner arrives or the socket stays
/// open past the short read timeout (typical for an HTTP server awaiting a request).
fn probe_forwarded_port(local_port: u16) -> bool {
    use std::io::{ErrorKind, Read};
    use std::net::{SocketAddr, TcpStream};

    let addr = SocketAddr::from(([127, 0, 0, 1], local_port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let mut buf = [0u8; 1];
    match stream.read(&mut buf) {
        Ok(0) => false,
        Ok(_) => true,
        Err(e) => matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}

/// The attach history the canvas asks for (the client's default).
pub const ATTACH_HISTORY: u32 = 1000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_forwarded_port_detects_immediate_close_and_open_listener() {
        use std::net::TcpListener;

        // 1. Listener that immediately drops accepted sockets (simulates refused far tunnel).
        let refused = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let refused_port = refused.local_addr().unwrap().port();
        let t1 = std::thread::spawn(move || {
            if let Ok((sock, _)) = refused.accept() {
                drop(sock);
            }
        });
        assert!(!probe_forwarded_port(refused_port));
        let _ = t1.join();

        // 2. Listener that keeps the socket open (simulates HTTP server waiting for GET).
        let open = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let open_port = open.local_addr().unwrap().port();
        let t2 = std::thread::spawn(move || {
            if let Ok((sock, _)) = open.accept() {
                std::thread::sleep(Duration::from_millis(500));
                drop(sock);
            }
        });
        assert!(probe_forwarded_port(open_port));
        let _ = t2.join();
    }

    #[test]
    fn workspaces_and_history_cache_evicts_on_hang_up() {
        let mut wire = Wire::new(Native::default());
        let conn = 42;
        wire.workspaces_cache.lock().unwrap().insert(conn, (7, vec![]));
        wire.history_cache.lock().unwrap().insert(conn, (9, vec!["100 connected".into()]));
        assert!(wire.workspaces_cache.lock().unwrap().contains_key(&conn));
        assert!(wire.history_cache.lock().unwrap().contains_key(&conn));

        // Unknown connection returns empty without panicking.
        assert!(wire.workspaces(999).is_empty());
        assert!(wire.history(999).is_empty());

        // Hanging up evicts cached entries for that connection.
        wire.hang_up(conn);
        assert!(!wire.workspaces_cache.lock().unwrap().contains_key(&conn));
        assert!(!wire.history_cache.lock().unwrap().contains_key(&conn));
    }
}
