//! The real backend: [`RealBackend`] keeps what the screens ask for (each
//! host's state, workspaces, terminals) from the events a network client
//! sends, and turns the screens' calls into the client's requests.
//!
//! The client is reached through ONE trait, [`ClientPort`], shaped like the
//! interface agreed for `regina-client` (Lane A): a dial that runs on the
//! client's own thread (QUIC with the pinned Ed25519 certificate and the
//! token, falling back to TCP+TLS), requests answered by sequence number, and
//! events drained by polling. Binding the real client is one `impl ClientPort
//! for regina_client::...` (see mobile/README.md, "Binding regina-client");
//! nothing else in the app changes. Until then the app links [`UnboundClient`],
//! which says, as a failed connection, that this build has no transport.

use std::collections::BTreeMap;

use crate::backend::{Attached, Backend, BackendError, BackendEvent, Diagnostics, ServerInfo};
use crate::model::{ConnectionState, HostConfig, HostId, Status, Terminal, TerminalKey, Transport, Workspace};
use crate::screen::Screen;

/// One connection of the client.
pub type ConnId = u64;

/// What a dial needs: the pairing record, flattened for the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dial {
    pub address: String,
    pub port: u16,
    /// Lowercase hex SHA-256, or empty to learn it (trust on first use).
    pub cert_sha256: String,
    pub token: String,
    /// The client name the core logs (`hello`'s `client`).
    pub client_name: String,
}

/// A request on a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortRequest {
    Attach { terminal: String, cols: u16, rows: u16 },
    Detach { terminal: String },
    Input { terminal: String, bytes: Vec<u8> },
    Resize { terminal: String, cols: u16, rows: u16 },
    Create { workspace: String },
    Close { terminal: String },
    Rename { terminal: String, title: String },
}

/// What the client reports, per connection.
#[derive(Clone, Debug, PartialEq)]
pub enum PortEvent {
    Connecting,
    Connected {
        transport: Transport,
        server: ServerInfo,
        fallback_reason: String,
    },
    /// Lost; `retrying` with its attempt number, or given up with the reason.
    Lost {
        reason: String,
        retrying: Option<u32>,
    },
    /// The whole workspace list (sent on connect and after any change).
    Workspaces(Vec<Workspace>),
    /// One terminal's metadata changed (title, cwd, program, status, activity).
    Terminal {
        workspace: String,
        terminal: Terminal,
    },
    Output {
        terminal: String,
        bytes: Vec<u8>,
    },
    InputAck {
        terminal: String,
        seq: u64,
    },
    /// A request's outcome; `Ok` carries what it created (a terminal id), else empty.
    Reply {
        request: u64,
        result: Result<String, String>,
    },
    Stats {
        rtt_ms: f64,
        bytes_in: u64,
        bytes_out: u64,
    },
    Log(String),
}

/// The seam to `regina-client`.
pub trait ClientPort {
    /// Starts a connection on the client's thread; its events follow.
    fn dial(&mut self, dial: &Dial) -> Result<ConnId, String>;
    fn hang_up(&mut self, conn: ConnId);
    /// Sends a request; answers its number (an `Input`'s number is its input sequence).
    fn request(&mut self, conn: ConnId, request: PortRequest) -> Result<u64, String>;
    /// What happened since the last call.
    fn drain(&mut self) -> Vec<(ConnId, PortEvent)>;
    /// A short name for diagnostics.
    fn name(&self) -> &'static str;
}

/// The client this build links until regina-client is bound: every dial fails, saying why.
#[derive(Default)]
pub struct UnboundClient {
    pending: Vec<(ConnId, PortEvent)>,
    next: ConnId,
}

pub const UNBOUND_REASON: &str = "This build has no network transport yet (regina-client is not linked). Turn on Demo Mode in Settings › Developer to try the app.";

impl ClientPort for UnboundClient {
    fn dial(&mut self, _dial: &Dial) -> Result<ConnId, String> {
        self.next += 1;
        self.pending.push((self.next, PortEvent::Lost { reason: UNBOUND_REASON.into(), retrying: None }));
        Ok(self.next)
    }
    fn hang_up(&mut self, _conn: ConnId) {}
    fn request(&mut self, _conn: ConnId, _request: PortRequest) -> Result<u64, String> {
        Err(UNBOUND_REASON.into())
    }
    fn drain(&mut self) -> Vec<(ConnId, PortEvent)> {
        std::mem::take(&mut self.pending)
    }
    fn name(&self) -> &'static str {
        "unbound"
    }
}

#[derive(Default)]
struct Link {
    conn: Option<ConnId>,
    state: Option<ConnectionState>,
    workspaces: Vec<Workspace>,
    server: Option<ServerInfo>,
    diag: Diagnostics,
    /// Raw output per attached terminal (the terminal canvas consumes it).
    output: BTreeMap<String, Vec<u8>>,
}

pub struct RealBackend<C: ClientPort> {
    client: C,
    links: BTreeMap<HostId, Link>,
    events: Vec<BackendEvent>,
}

impl<C: ClientPort> RealBackend<C> {
    pub fn new(client: C) -> Self {
        Self { client, links: BTreeMap::new(), events: Vec::new() }
    }

    pub fn client(&self) -> &C {
        &self.client
    }

    fn conn(&self, host: &str) -> Result<ConnId, BackendError> {
        let link = self.links.get(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        match (&link.state, link.conn) {
            (Some(ConnectionState::Connected { .. }), Some(c)) => Ok(c),
            _ => Err(BackendError::NotConnected(host.into())),
        }
    }

    fn host_of(&self, conn: ConnId) -> Option<HostId> {
        self.links.iter().find(|(_, l)| l.conn == Some(conn)).map(|(h, _)| h.clone())
    }

    fn send(&mut self, host: &str, request: PortRequest) -> Result<u64, BackendError> {
        let conn = self.conn(host)?;
        self.client.request(conn, request).map_err(BackendError::Refused)
    }

    fn set_state(&mut self, host: &str, state: ConnectionState) {
        let link = self.links.entry(host.into()).or_default();
        if link.state.as_ref() != Some(&state) {
            if let ConnectionState::Failed { reason } = &state {
                link.diag.last_error = reason.clone();
            }
            link.state = Some(state.clone());
            self.events.push(BackendEvent::State { host: host.into(), state });
        }
    }
}

impl<C: ClientPort> Backend for RealBackend<C> {
    fn connect(&mut self, host: &HostConfig, _now_ms: f64) {
        if let Some(l) = self.links.get(&host.id) {
            if matches!(l.state, Some(ConnectionState::Connected { .. } | ConnectionState::Connecting)) {
                return;
            }
        }
        let dial = Dial {
            address: host.address.clone(),
            port: host.port,
            cert_sha256: host.cert_sha256.clone(),
            token: host.token.clone(),
            client_name: "Regina mobile".into(),
        };
        match self.client.dial(&dial) {
            Ok(conn) => {
                self.links.entry(host.id.clone()).or_default().conn = Some(conn);
                self.set_state(&host.id, ConnectionState::Connecting);
            }
            Err(reason) => self.set_state(&host.id, ConnectionState::Failed { reason }),
        }
    }

    fn disconnect(&mut self, host: &str) {
        if let Some(conn) = self.links.get_mut(host).and_then(|l| l.conn.take()) {
            self.client.hang_up(conn);
        }
        if let Some(l) = self.links.get_mut(host) {
            l.workspaces.clear();
        }
        self.set_state(host, ConnectionState::Disconnected);
    }

    fn forget(&mut self, host: &str) {
        self.disconnect(host);
        self.links.remove(host);
    }

    fn state(&self, host: &str) -> ConnectionState {
        self.links.get(host).and_then(|l| l.state.clone()).unwrap_or(ConnectionState::Disconnected)
    }

    fn workspaces(&self, host: &str) -> Vec<Workspace> {
        self.links.get(host).map(|l| l.workspaces.clone()).unwrap_or_default()
    }

    fn server_info(&self, host: &str) -> Option<ServerInfo> {
        self.links.get(host).and_then(|l| l.server.clone())
    }

    fn diagnostics(&self, host: &str) -> Diagnostics {
        self.links.get(host).map(|l| l.diag.clone()).unwrap_or_default()
    }

    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError> {
        self.send(&key.host, PortRequest::Attach { terminal: key.terminal.clone(), cols, rows })?;
        let echo = self.server_info(&key.host).map(|s| s.features.iter().any(|f| f == "regina_echo")).unwrap_or(false);
        Ok(Attached { key: key.clone(), cols, rows, echo_channel: echo })
    }

    fn detach(&mut self, key: &TerminalKey) {
        let _ = self.send(&key.host, PortRequest::Detach { terminal: key.terminal.clone() });
        if let Some(l) = self.links.get_mut(&key.host) {
            l.output.remove(&key.terminal);
        }
    }

    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], _now_ms: f64) -> Result<u64, BackendError> {
        self.send(&key.host, PortRequest::Input { terminal: key.terminal.clone(), bytes: bytes.to_vec() })
    }

    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError> {
        self.send(&key.host, PortRequest::Resize { terminal: key.terminal.clone(), cols, rows }).map(|_| ())
    }

    fn create_terminal(&mut self, host: &str, workspace: &str, _now_ms: f64) -> Result<TerminalKey, BackendError> {
        // The new terminal's id arrives in the request's Reply and the next
        // Workspaces event; the screens open it from there.
        self.send(host, PortRequest::Create { workspace: workspace.into() })?;
        Err(BackendError::Unsupported("the new terminal appears once the host reports it".into()))
    }

    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError> {
        self.send(&key.host, PortRequest::Close { terminal: key.terminal.clone() }).map(|_| ())
    }

    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError> {
        self.send(&key.host, PortRequest::Rename { terminal: key.terminal.clone(), title: title.into() }).map(|_| ())
    }

    fn screen(&self, _key: &TerminalKey) -> Option<Screen> {
        // A real terminal's screen is the VT engine's (Lane B's canvas over
        // regina-vt), fed by the Output events; the runs here are a mock's.
        None
    }

    fn poll(&mut self, _now_ms: f64) -> Vec<BackendEvent> {
        for (conn, event) in self.client.drain() {
            let Some(host) = self.host_of(conn) else { continue };
            match event {
                PortEvent::Connecting => self.set_state(&host, ConnectionState::Connecting),
                PortEvent::Connected { transport, server, fallback_reason } => {
                    let link = self.links.entry(host.clone()).or_default();
                    link.diag.transport = Some(transport);
                    link.diag.fallback_reason = fallback_reason;
                    link.diag.server = server.clone();
                    link.server = Some(server);
                    self.set_state(&host, ConnectionState::Connected { transport });
                }
                PortEvent::Lost { reason, retrying } => {
                    let link = self.links.entry(host.clone()).or_default();
                    link.diag.last_error = reason.clone();
                    link.diag.transport = None;
                    let state = match retrying {
                        Some(attempt) => ConnectionState::Reconnecting { attempt },
                        None => {
                            link.conn = None;
                            link.workspaces.clear();
                            ConnectionState::Failed { reason: reason.clone() }
                        }
                    };
                    self.events.push(BackendEvent::Log { host: host.clone(), line: reason });
                    self.set_state(&host, state);
                }
                PortEvent::Workspaces(ws) => {
                    let link = self.links.entry(host.clone()).or_default();
                    let before: BTreeMap<String, Status> = link
                        .workspaces
                        .iter()
                        .flat_map(|w| w.terminals.iter().map(|t| (t.id.clone(), t.status)))
                        .collect();
                    for t in ws.iter().flat_map(|w| &w.terminals) {
                        if let Some(&from) = before.get(&t.id) {
                            if from != t.status {
                                self.events.push(BackendEvent::StatusChanged {
                                    key: TerminalKey::new(host.clone(), t.id.clone()),
                                    from,
                                    to: t.status,
                                });
                            }
                        }
                    }
                    self.links.entry(host.clone()).or_default().workspaces = ws;
                    self.events.push(BackendEvent::Topology { host });
                }
                PortEvent::Terminal { workspace, terminal } => {
                    let link = self.links.entry(host.clone()).or_default();
                    if let Some(w) = link.workspaces.iter_mut().find(|w| w.id == workspace) {
                        match w.terminals.iter_mut().find(|t| t.id == terminal.id) {
                            Some(t) => {
                                if t.status != terminal.status {
                                    self.events.push(BackendEvent::StatusChanged {
                                        key: TerminalKey::new(host.clone(), terminal.id.clone()),
                                        from: t.status,
                                        to: terminal.status,
                                    });
                                }
                                *t = terminal;
                            }
                            None => w.terminals.push(terminal),
                        }
                    }
                }
                PortEvent::Output { terminal, bytes } => {
                    let link = self.links.entry(host.clone()).or_default();
                    link.output.entry(terminal.clone()).or_default().extend_from_slice(&bytes);
                    self.events.push(BackendEvent::Output { key: TerminalKey::new(host, terminal), bytes });
                }
                PortEvent::InputAck { terminal, seq } => {
                    self.events.push(BackendEvent::InputAck { key: TerminalKey::new(host, terminal), seq })
                }
                PortEvent::Reply { result: Err(reason), .. } => {
                    self.events.push(BackendEvent::Log { host, line: format!("refused: {reason}") })
                }
                PortEvent::Reply { .. } => {}
                PortEvent::Stats { rtt_ms, bytes_in, bytes_out } => {
                    let d = &mut self.links.entry(host).or_default().diag;
                    d.rtt_ms = Some(rtt_ms);
                    d.bytes_in = bytes_in;
                    d.bytes_out = bytes_out;
                }
                PortEvent::Log(line) => self.events.push(BackendEvent::Log { host, line }),
            }
        }
        std::mem::take(&mut self.events)
    }

    fn kind(&self) -> &'static str {
        self.client.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client that records requests and replays scripted events.
    #[derive(Default)]
    struct FakeClient {
        dials: Vec<Dial>,
        requests: Vec<(ConnId, PortRequest)>,
        queued: Vec<(ConnId, PortEvent)>,
        seq: u64,
    }

    impl ClientPort for FakeClient {
        fn dial(&mut self, dial: &Dial) -> Result<ConnId, String> {
            self.dials.push(dial.clone());
            Ok(self.dials.len() as ConnId)
        }
        fn hang_up(&mut self, _conn: ConnId) {}
        fn request(&mut self, conn: ConnId, request: PortRequest) -> Result<u64, String> {
            self.requests.push((conn, request));
            self.seq += 1;
            Ok(self.seq)
        }
        fn drain(&mut self) -> Vec<(ConnId, PortEvent)> {
            std::mem::take(&mut self.queued)
        }
        fn name(&self) -> &'static str {
            "fake"
        }
    }

    fn host() -> HostConfig {
        HostConfig {
            id: "h1".into(),
            name: "Studio".into(),
            address: "10.0.0.2".into(),
            port: 4433,
            cert_sha256: "ab".repeat(32),
            token: "t".into(),
        }
    }

    fn term(id: &str, status: Status) -> Terminal {
        Terminal {
            id: id.into(),
            title: String::new(),
            custom_title: String::new(),
            cwd: "/".into(),
            program: "zsh".into(),
            status,
            last_activity_ms: 1.0,
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn events_become_state_and_requests_go_out() {
        let mut b = RealBackend::new(FakeClient::default());
        b.connect(&host(), 0.0);
        assert_eq!(b.state("h1"), ConnectionState::Connecting);
        assert_eq!(b.client().dials[0].cert_sha256, "ab".repeat(32));
        // Not connected yet: requests are refused locally, nothing is sent.
        assert!(matches!(b.send_input(&TerminalKey::new("h1", "1"), b"x", 0.0), Err(BackendError::NotConnected(_))));
        b.client.queued = vec![
            (
                1,
                PortEvent::Connected {
                    transport: Transport::Tcp,
                    server: ServerInfo { version: "hc 0.1.19".into(), ..Default::default() },
                    fallback_reason: "udp blocked".into(),
                },
            ),
            (
                1,
                PortEvent::Workspaces(vec![Workspace {
                    id: "w".into(),
                    name: "w".into(),
                    cwd: "/".into(),
                    terminals: vec![term("1", Status::Running)],
                }]),
            ),
        ];
        let events = b.poll(1.0);
        assert!(events.contains(&BackendEvent::State {
            host: "h1".into(),
            state: ConnectionState::Connected { transport: Transport::Tcp }
        }));
        assert_eq!(b.workspaces("h1")[0].terminals.len(), 1);
        assert_eq!(b.diagnostics("h1").fallback_reason, "udp blocked");
        let key = TerminalKey::new("h1", "1");
        let attached = b.attach(&key, 100, 30).unwrap();
        assert!(!attached.echo_channel, "an old core without regina_echo: no prediction");
        assert_eq!(b.send_input(&key, b"ls\r", 2.0).unwrap(), 2);
        assert_eq!(b.client().requests[1].1, PortRequest::Input { terminal: "1".into(), bytes: b"ls\r".to_vec() });
        // A status change in a later list is reported once.
        b.client.queued =
            vec![(1, PortEvent::Terminal { workspace: "w".into(), terminal: term("1", Status::Blocked) })];
        let events = b.poll(3.0);
        assert!(events.contains(&BackendEvent::StatusChanged {
            key: key.clone(),
            from: Status::Running,
            to: Status::Blocked
        }));
        // A loss with retry is Reconnecting; a final one is Failed and clears the list.
        b.client.queued = vec![(1, PortEvent::Lost { reason: "timeout".into(), retrying: Some(2) })];
        b.poll(4.0);
        assert_eq!(b.state("h1"), ConnectionState::Reconnecting { attempt: 2 });
        b.client.queued = vec![(1, PortEvent::Lost { reason: "gone".into(), retrying: None })];
        b.poll(5.0);
        assert_eq!(b.state("h1"), ConnectionState::Failed { reason: "gone".into() });
        assert!(b.workspaces("h1").is_empty());
    }

    #[test]
    fn the_unbound_client_fails_every_dial_saying_why() {
        let mut b = RealBackend::new(UnboundClient::default());
        b.connect(&host(), 0.0);
        b.poll(1.0);
        assert_eq!(b.state("h1"), ConnectionState::Failed { reason: UNBOUND_REASON.into() });
        assert_eq!(b.kind(), "unbound");
    }
}
