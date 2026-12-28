//! The real backend: [`RealBackend`] runs the screens' calls against one
//! remote connection per paired host and reports what changed.
//!
//! The network client is reached through ONE seam, [`ClientPort`], which is
//! `regina_client::port::Network`'s shape (Lane A, `mobile/crates/regina-client`):
//!
//! | here | regina-client |
//! |---|---|
//! | [`ClientHost`] | `Host` |
//! | [`Connection`] | `ConnId` (one host, one connection) |
//! | [`PortRequest`] | `port::Request` |
//! | [`PortEvent`] | `port::PortEvent` |
//! | [`PortTermEvent`] | `TermEvent` |
//! | [`PortState`] | `ConnectionState` |
//!
//! `Network` is the polled front the data crate binds (`mobile/regina/data`,
//! `wire.rs`): it runs the connections and each attachment's stream on its own
//! threads, and answers attach, create, close and rename as numbered replies
//! drained later. So a screen's action never waits for the core: the request
//! goes out, the screens show "Attaching…" or nothing at all, and the outcome
//! arrives as a [`BackendEvent`] on the next [`Backend::poll`].
//!
//! Attached terminals' streams are passed through as [`BackendEvent::Term`];
//! the data crate feeds them to the terminal canvas's session, which is the
//! one consumer (the screens' list is fed by the same poll).

use std::collections::{BTreeMap, BTreeSet};

use crate::backend::{
    Attached, Backend, BackendError, BackendEvent, Diagnostics, LayoutState, NewIn, Op, ServerInfo, TermStream,
};
use crate::layout::{Op as LayoutOp, Space, Tab};
use crate::layout_sync::{Send, SetOutcome, Sync as LayoutSync};
use crate::model::{ConnectionState, HostConfig, HostId, Status, Terminal, TerminalKey, Transport, Workspace};
use crate::screen::Screen;

/// One connection (`regina_client::port::ConnId`).
pub type Connection = u64;

/// `regina_client::Host`, plus the app's own id for the paired host.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ClientHost {
    /// The app's id for the host (`h1`), which keys its terminals and its
    /// records; `regina_client::Host` has no id of its own.
    pub id: String,
    pub name: String,
    /// QUIC `host:port`.
    pub address: String,
    /// The pinned TLS-over-TCP `host:port`, when the core listens on one.
    pub tcp_address: Option<String>,
    /// Every QUIC candidate the pairing code listed, best first (empty: one address).
    pub quic_candidates: Vec<String>,
    /// Every TLS-over-TCP candidate.
    pub tcp_candidates: Vec<String>,
    /// Lowercase hex SHA-256 of the core's certificate.
    pub cert_pin: String,
    pub token: String,
    /// `Host::core_id`: a different core at the address is refused.
    pub core_id: Option<String>,
    /// `Host::local_socket`: a core on this machine, at its own socket.
    pub local_socket: Option<String>,
    /// `Host::ssh`: a core reached over ssh (`regina-core connect`'s stdio).
    pub ssh_target: Option<String>,
    /// `ssh_target` is a command line, not an ssh target (`SshRoute::via`).
    pub ssh_via: bool,
    /// The core-side session to `connect` to (empty: the core's default one).
    pub ssh_session: Option<String>,
}

impl std::fmt::Debug for ClientHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientHost")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("address", &self.address)
            .field("tcp_address", &self.tcp_address)
            .field("quic_candidates", &self.quic_candidates)
            .field("tcp_candidates", &self.tcp_candidates)
            .field("cert_pin", &self.cert_pin)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .field("core_id", &self.core_id)
            .field("local_socket", &self.local_socket)
            .field("ssh_target", &self.ssh_target)
            .field("ssh_via", &self.ssh_via)
            .field("ssh_session", &self.ssh_session)
            .finish()
    }
}

/// `regina_client::ConnectionState`, flattened.
#[derive(Clone, Debug, PartialEq)]
pub enum PortState {
    Idle,
    Connecting {
        attempt: u32,
        transport: Transport,
    },
    Connected {
        transport: Transport,
        /// The hello: version line, feature strings, the core's name and id.
        version: String,
        features: Vec<String>,
        core_name: String,
        core_id: String,
        home: String,
        /// The certificate the connection verified.
        cert_sha256: String,
        rtt_ms: Option<u32>,
        /// Why it is on TCP, when it is.
        fallback_reason: String,
    },
    Backoff {
        attempt: u32,
        retry_in_ms: u64,
        message: String,
    },
    Failed {
        message: String,
    },
    Disconnected,
}

/// `regina_client::TermEvent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortTermEvent {
    Output(Vec<u8>),
    PtyState {
        echo: bool,
        icanon: bool,
        ack_seq: u64,
    },
    Ready {
        cols: u16,
        rows: u16,
        lines: u32,
    },
    History {
        lines: u32,
        cols: u16,
        vt: Vec<u8>,
    },
    HistoryEnd {
        lines: u32,
    },
    Resized {
        cols: u16,
        rows: u16,
    },
    Suspended,
    Resumed,
    Closed {
        reason: String,
        exit_code: Option<i32>,
    },
}

/// `regina_client::port::Request`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortRequest {
    Attach {
        terminal: String,
        cols: u16,
        rows: u16,
        history: u32,
    },
    Detach {
        terminal: String,
    },
    Input {
        terminal: String,
        bytes: Vec<u8>,
    },
    Automatic {
        terminal: String,
        bytes: Vec<u8>,
    },
    Resize {
        terminal: String,
        cols: u16,
        rows: u16,
    },
    Focus {
        terminal: String,
        focused: bool,
    },
    /// How the app shows the terminal (`VIEW_*` of the wire, COMPAT W7a): the
    /// core sizes the PTY for the viewer in use only.
    View {
        terminal: String,
        state: u8,
    },
    Create {
        cwd: Option<String>,
        space: Option<String>,
        tab: Option<String>,
        cols: u16,
        rows: u16,
        on: Option<String>,
    },
    Close {
        terminal: String,
    },
    Rename {
        terminal: String,
        name: String,
    },
    /// A call without a typed request (`machine.list`): `params` and the answer are JSON text.
    Rpc {
        method: String,
        params: String,
    },
    DocGet {
        name: String,
        on: Option<String>,
    },
    DocSet {
        name: String,
        version: u64,
        value: String,
        on: Option<String>,
    },
    /// `machine.exec`, typed: answered with its output as text (`crate::exec::ExecOutput::parse`).
    Exec(crate::exec::ExecCall),
}

/// `regina_client::port::PortEvent`.
#[derive(Clone, Debug, PartialEq)]
pub enum PortEvent {
    State(PortState),
    /// The terminal list or the workspaces changed.
    Topology,
    /// A core event as it came (status, title, finished, ...).
    Core {
        kind: String,
        terminal: Option<String>,
    },
    /// An attachment's stream.
    Term {
        terminal: String,
        event: PortTermEvent,
    },
    /// A request's outcome: a created terminal's address, or empty.
    Reply {
        request: u64,
        result: Result<String, String>,
    },
}

/// The network, as the app needs it: `regina_client::port::Network`, one
/// connection per host, requests answered as events.
pub trait ClientPort {
    /// Starts a connection; its events follow.
    fn dial(&mut self, host: &ClientHost) -> Connection;
    fn hang_up(&mut self, conn: Connection);
    /// Tries again now (also after a `Failed` state).
    fn reconnect(&mut self, conn: Connection);
    fn state(&self, conn: Connection) -> PortState;
    /// The workspaces with their terminals, already in the app's model.
    fn workspaces(&self, conn: Connection) -> Vec<Workspace>;
    /// Monotonic revision of `workspaces(conn)` when tracked; `None` means unknown.
    fn workspaces_rev(&self, _conn: Connection) -> Option<u64> {
        None
    }
    /// The client's event history, newest last, as log lines.
    fn history(&self, conn: Connection) -> Vec<String>;
    /// Monotonic revision of `history(conn)` when tracked; `None` means unknown.
    fn history_rev(&self, _conn: Connection) -> Option<u64> {
        None
    }
    /// The address and transport that last completed a handshake, when the
    /// client reports one (Settings › Developer, and the next dial's order).
    fn last_good(&self, _conn: Connection) -> Option<(String, Transport)> {
        None
    }
    fn traffic(&self, conn: Connection) -> (u64, u64);
    /// Sends a request; answers its number. Input, resize and focus act at
    /// once (an input's number is its input sequence); the rest answer with
    /// a [`PortEvent::Reply`] carrying the same number.
    fn request(&mut self, conn: Connection, request: PortRequest) -> Result<u64, String>;
    /// What happened since the last call.
    fn take(&mut self) -> Vec<(Connection, PortEvent)>;
    /// A short name for Settings › Developer: `regina-client`.
    fn name(&self) -> &'static str;
}

/// The core document that keeps the spaces and tabs (the old desktop app's).
pub const LAYOUT_DOC: &str = "regina-app";

pub const UNLINKED_REASON: &str = "This build has no network transport linked. Turn on Demo Mode in Settings › Developer to try the app.";

/// The client `AppCore::default()` uses, for tests and for the mock-only
/// paths: every dial fails saying the transport is not linked. The app's data
/// source always builds the real one (`mobile/regina/data`, `wire.rs`).
#[derive(Default)]
pub struct UnlinkedClient;

impl ClientPort for UnlinkedClient {
    fn dial(&mut self, _host: &ClientHost) -> Connection {
        1
    }
    fn hang_up(&mut self, _conn: Connection) {}
    fn reconnect(&mut self, _conn: Connection) {}
    fn state(&self, _conn: Connection) -> PortState {
        PortState::Failed { message: UNLINKED_REASON.into() }
    }
    fn workspaces(&self, _conn: Connection) -> Vec<Workspace> {
        vec![]
    }
    fn history(&self, _conn: Connection) -> Vec<String> {
        vec![]
    }
    fn traffic(&self, _conn: Connection) -> (u64, u64) {
        (0, 0)
    }
    fn request(&mut self, _conn: Connection, _request: PortRequest) -> Result<u64, String> {
        Err(UNLINKED_REASON.into())
    }
    fn take(&mut self) -> Vec<(Connection, PortEvent)> {
        vec![]
    }
    fn name(&self) -> &'static str {
        "unlinked"
    }
}

/// A request of ours that the core has not answered yet.
#[derive(Clone, Debug, PartialEq)]
enum PendingOp {
    Attach(TerminalKey),
    Create {
        host: HostId,
        workspace: String,
    },
    Close(TerminalKey),
    Rename(TerminalKey),
    /// A shell for a new space or tab: the document gets it once the core answered.
    CreateIn {
        host: HostId,
        plan: NewIn,
        /// The machine whose document the space lives in (`None`: the host's own).
        machine: Option<String>,
    },
    /// A document read: the machine it is for (`None`: the host's own).
    DocGet(Option<String>),
    /// A document write: the machine it is for (`None`: the host's own).
    DocSet(Option<String>),
    Rpc,
}

struct Link {
    /// `None` after the person disconnected: the next connect dials anew.
    conn: Option<Connection>,
    state: ConnectionState,
    statuses: BTreeMap<String, Status>,
    /// Each terminal's newest notice number, to tell a new one.
    notices: BTreeMap<String, u64>,
    /// Last `ClientPort::workspaces_rev` polled for status/notice/topology diffs.
    last_workspaces_rev: Option<u64>,
    /// Last `ClientPort::history_rev` polled for connection log lines.
    last_history_rev: Option<u64>,
    /// Terminals whose attach reply landed.
    attached: BTreeSet<String>,
    /// Our numbered requests in flight.
    pending: BTreeMap<u64, PendingOp>,
    /// The newest history line already logged: the client's history is a
    /// ring, so a count of lines seen stops meaning anything once it is full.
    last_logged: Option<String>,
    last_error: String,
    /// Why the connection is on TCP, when the client said.
    fallback_reason: String,
    /// The host's workspace document and our edits to it.
    layout: LayoutSync,
    /// Each machine's own document (`regina-app` in that machine's core), reached
    /// with `on`: the machine's spaces and our edits to them.
    machines: BTreeMap<String, LayoutSync>,
    /// A failed edit, until it was shown.
    layout_problem: String,
    /// What the connection was dialled with, to dial it afresh when it stalls.
    dialled: ClientHost,
    /// The client's state as last read and since when (app clock, ms): a
    /// dial that stays in it past [`CONNECT_STALL_MS`] has stalled.
    since: Option<(PortState, f64)>,
    /// Stalled dials replaced in a row; the state says so until one connects.
    stalls: u32,
}

/// How long a connection may sit dialling without its state moving before it is
/// hung up and dialled afresh. regina-client bounds every attempt itself (its
/// slowest plan, about 40 s with ssh), so this only fires when the client stopped
/// moving: what a restart of the app used to be the only way out of.
pub const CONNECT_STALL_MS: f64 = 60_000.0;

pub struct RealBackend<C: ClientPort> {
    client: C,
    links: BTreeMap<HostId, Link>,
    events: Vec<BackendEvent>,
}

/// A folder's last part, for a space that has no name of its own.
fn base_name(folder: &str) -> String {
    let trimmed = folder.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ if folder.is_empty() => "Sessions".to_string(),
        _ => folder.to_string(),
    }
}

fn map_state(s: &PortState) -> ConnectionState {
    match s {
        PortState::Idle | PortState::Disconnected => ConnectionState::Disconnected,
        // The reason the last attempt failed with travels with the state: a
        // bare "Reconnecting (attempt 6)" says nothing about what is wrong.
        PortState::Connecting { attempt, .. } if *attempt > 1 => {
            ConnectionState::Reconnecting { attempt: *attempt, reason: String::new() }
        }
        PortState::Connecting { .. } => ConnectionState::Connecting,
        PortState::Connected { transport, .. } => ConnectionState::Connected { transport: *transport },
        PortState::Backoff { attempt, message, .. } => {
            ConnectionState::Reconnecting { attempt: (*attempt).max(1), reason: message.clone() }
        }
        PortState::Failed { message } => ConnectionState::Failed { reason: message.clone() },
    }
}

impl<C: ClientPort> RealBackend<C> {
    pub fn new(client: C) -> Self {
        Self { client, links: BTreeMap::new(), events: Vec::new() }
    }

    pub fn client(&self) -> &C {
        &self.client
    }

    /// The connection and whether the host speaks `regina_echo`.
    fn link_mut(&mut self, host: &str) -> Result<(Connection, bool), BackendError> {
        let l = self.links.get_mut(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        if !l.state.is_connected() {
            return Err(BackendError::NotConnected(host.into()));
        }
        let conn = l.conn.ok_or_else(|| BackendError::NotConnected(host.into()))?;
        Ok((conn, false))
    }

    fn echo(&self, host: &str) -> bool {
        match self.links.get(host).and_then(|l| l.conn.map(|c| (c, l.conn.is_some()))) {
            Some((conn, true)) => matches!(
                self.client.state(conn),
                PortState::Connected { ref features, .. } if features.iter().any(|f| f == "regina_echo")
            ),
            _ => false,
        }
    }

    /// Sends the next document request of every connected host that has one to send:
    /// the host's own first, then each machine's.
    fn pump_layout(&mut self) {
        let hosts: Vec<HostId> = self.links.keys().cloned().collect();
        for host in hosts {
            let Some(link) = self.links.get_mut(&host) else { continue };
            let (Some(conn), true) = (link.conn, link.state.is_connected()) else { continue };
            if let Some(send) = link.layout.next_request() {
                let (request, op) = match send {
                    Send::Get => (PortRequest::DocGet { name: LAYOUT_DOC.into(), on: None }, PendingOp::DocGet(None)),
                    Send::Set { version, value } => (
                        PortRequest::DocSet { name: LAYOUT_DOC.into(), version, value: value.to_string(), on: None },
                        PendingOp::DocSet(None),
                    ),
                };
                match self.client.request(conn, request) {
                    Ok(n) => {
                        link.pending.insert(n, op);
                    }
                    Err(e) => match op {
                        PendingOp::DocGet(_) => link.layout.got(Err(e)),
                        _ => link.layout.wrote(SetOutcome::Failed(e)),
                    },
                }
            }
            for (machine, sync) in link.machines.iter_mut() {
                let Some(send) = sync.next_request() else { continue };
                let on = Some(machine.clone());
                let (request, op) = match send {
                    Send::Get => (PortRequest::DocGet { name: LAYOUT_DOC.into(), on: on.clone() }, PendingOp::DocGet(on)),
                    Send::Set { version, value } => (
                        PortRequest::DocSet { name: LAYOUT_DOC.into(), version, value: value.to_string(), on: on.clone() },
                        PendingOp::DocSet(on),
                    ),
                };
                match self.client.request(conn, request) {
                    Ok(n) => {
                        link.pending.insert(n, op);
                    }
                    Err(e) => match op {
                        PendingOp::DocGet(_) => sync.got(Err(e)),
                        _ => sync.wrote(SetOutcome::Failed(e)),
                    },
                }
            }
        }
    }

    /// The machine whose document holds `space`, if one does.
    fn machine_of_space(&self, host: &str, space: &str) -> Option<String> {
        let l = self.links.get(host)?;
        l.machines
            .iter()
            .find(|(_, sync)| sync.view().space(space).is_some())
            .map(|(machine, _)| machine.clone())
    }

    /// The document the new shell belongs in: the space it was made for and the edit that adds it.
    fn plan_ops(plan: NewIn, terminal: &str) -> (String, Vec<LayoutOp>) {
        match plan {
            NewIn::Space { space, tab, pane, name, folder, .. } => {
                let t = Tab::new(&tab, &pane, terminal);
                let s = Space { id: space.clone(), name: name.trim().to_string(), folder, tabs: vec![t], ..Default::default() };
                (space, vec![LayoutOp::AddSpace { space: s }])
            }
            NewIn::Tab { space, tab, pane, name, at, .. } => {
                let mut t = Tab::new(&tab, &pane, terminal);
                if !name.trim().is_empty() {
                    t.set_name(&name);
                }
                (space.clone(), vec![LayoutOp::AddTab { space, tab: t, at }])
            }
            NewIn::Pane { space, tab, target, axis, pane, container, .. } => {
                let op = LayoutOp::SplitPane { space: space.clone(), tab, target, axis, new_pane: pane, terminal: terminal.to_string(), container };
                (space, vec![op])
            }
        }
    }

    /// A `doc.get` answer: its value and version.
    fn doc_answer(result: Result<String, String>) -> Result<(serde_json::Value, u64), String> {
        let text = result?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("Cannot read this machine\x27s layout: {e}"))?;
        let version = v["version"].as_u64().ok_or_else(|| "Layout document has no version".to_string())?;
        Ok((v["value"].clone(), version))
    }

    /// A `doc.set` answer.
    fn set_answer(result: Result<String, String>) -> SetOutcome {
        let text = match result {
            Ok(t) => t,
            Err(e) => return SetOutcome::Failed(e),
        };
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return SetOutcome::Failed(format!("Layout write answered badly: {e}")),
        };
        let Some(version) = v["version"].as_u64() else {
            return SetOutcome::Failed("Layout write returned no version".into());
        };
        if v["conflict"].as_bool() == Some(true) {
            SetOutcome::Conflict { value: v["value"].clone(), version }
        } else {
            SetOutcome::Written(version)
        }
    }

    fn host_of(&self, conn: Connection) -> Option<HostId> {
        self.links.iter().find(|(_, l)| l.conn == Some(conn)).map(|(h, _)| h.clone())
    }
}

impl<C: ClientPort> Backend for RealBackend<C> {
    fn connect(&mut self, host: &HostConfig, _now_ms: f64) {
        if let Some(l) = self.links.get_mut(&host.id) {
            if let Some(conn) = l.conn {
                self.client.reconnect(conn);
                return;
            }
        }
        let client_host = ClientHost {
            id: host.id.clone(),
            name: host.name.clone(),
            // An ssh-only or local host has no address: the dial's `address`
            // stays empty rather than carrying the endpoint's display text
            // (a socket path or `ssh <target>`) as if it were a host:port.
            address: if host.has_direct() { host.endpoint() } else { String::new() },
            tcp_address: (!host.tcp_address.is_empty()).then(|| host.tcp_address.clone()),
            quic_candidates: host.quic_candidates(),
            tcp_candidates: host.tcp_candidates(),
            cert_pin: host.cert_sha256.clone(),
            token: host.token.clone(),
            core_id: (!host.core_id.is_empty()).then(|| host.core_id.clone()),
            local_socket: (!host.local_socket.is_empty()).then(|| host.local_socket.clone()),
            ssh_target: (!host.ssh_target.is_empty()).then(|| host.ssh_target.clone()),
            ssh_via: host.ssh_via,
            ssh_session: (!host.ssh_session.is_empty()).then(|| host.ssh_session.clone()),
        };
        crate::diag::line(&format!(
            "host {}: dial {} (quic {:?}, tcp {:?})",
            host.id, host.name, client_host.quic_candidates, client_host.tcp_candidates
        ));
        let conn = self.client.dial(&client_host);
        let link = Link {
            dialled: client_host,
            since: None,
            stalls: 0,
            conn: Some(conn),
            state: ConnectionState::Connecting,
            statuses: BTreeMap::new(),
            notices: BTreeMap::new(),
            last_workspaces_rev: None,
            last_history_rev: None,
            attached: BTreeSet::new(),
            pending: BTreeMap::new(),
            last_logged: None,
            last_error: String::new(),
            fallback_reason: String::new(),
            layout: LayoutSync::default(),
            machines: BTreeMap::new(),
            layout_problem: String::new(),
        };
        self.links.insert(host.id.clone(), link);
        self.events.push(BackendEvent::State { host: host.id.clone(), state: ConnectionState::Connecting });
    }

    fn disconnect(&mut self, host: &str) {
        if let Some(l) = self.links.get_mut(host) {
            l.since = None;
            l.stalls = 0;
            if let Some(conn) = l.conn.take() {
                crate::diag::line(&format!("host {host}: hang up"));
                self.client.hang_up(conn);
            }
            l.attached.clear();
            l.pending.clear();
            l.state = ConnectionState::Disconnected;
            self.events.push(BackendEvent::State { host: host.into(), state: ConnectionState::Disconnected });
        }
    }

    fn forget(&mut self, host: &str) {
        self.disconnect(host);
        self.links.remove(host);
    }

    fn state(&self, host: &str) -> ConnectionState {
        match self.links.get(host) {
            None => ConnectionState::Disconnected,
            // A dial that has not reached the handshake yet is not "offline":
            // reporting it so would make the app dial (and restart it) again.
            Some(l) if l.conn.is_some() && l.state == ConnectionState::Disconnected => ConnectionState::Connecting,
            Some(l) => l.state.clone(),
        }
    }

    fn last_good(&self, host: &str) -> Option<(String, Transport)> {
        let conn = self.links.get(host)?.conn?;
        self.client.last_good(conn)
    }

    fn workspaces_rev(&self, host: &str) -> Option<u64> {
        let l = self.links.get(host)?;
        if !l.state.is_connected() || !l.machines.is_empty() {
            return None;
        }
        let conn = l.conn?;
        self.client.workspaces_rev(conn)
    }

    fn workspaces(&self, host: &str) -> Vec<Workspace> {
        let Some(l) = self.links.get(host) else { return vec![] };
        if !l.state.is_connected() {
            return vec![];
        }
        let Some(conn) = l.conn else { return vec![] };
        let mut out = self.client.workspaces(conn);
        let own = out.len();
        // A machine's spaces come after the host's own workspaces, in the
        // document's order, holding the terminals they list (taken out of
        // whichever group the client had put them in).
        for (machine, sync) in &l.machines {
            if !sync.loaded() {
                continue;
            }
            for space in sync.view().spaces {
                let held: BTreeSet<String> = space.qualified(machine).terminals().into_iter().collect();
                let mut terminals: Vec<Terminal> = Vec::new();
                for w in out[..own].iter_mut() {
                    let mut kept = Vec::with_capacity(w.terminals.len());
                    for t in std::mem::take(&mut w.terminals) {
                        if held.contains(&t.id) {
                            if !terminals.iter().any(|seen| seen.id == t.id) {
                                terminals.push(t);
                            }
                        } else {
                            kept.push(t);
                        }
                    }
                    w.terminals = kept;
                }
                if terminals.is_empty() {
                    continue;
                }
                let name = match space.name.trim() {
                    "" => base_name(&space.folder),
                    name => name.to_string(),
                };
                out.push(Workspace { id: space.id, name, cwd: space.folder, terminals });
            }
        }
        out.retain(|w| !(w.id.starts_with("dir:") && w.terminals.is_empty()));
        out
    }

    fn server_info(&self, host: &str) -> Option<ServerInfo> {
        let l = self.links.get(host)?;
        let conn = l.conn?;
        match self.client.state(conn) {
            PortState::Connected { version, features, core_name, core_id, home, cert_sha256, .. } => {
                Some(ServerInfo { version, features, machine: core_name, core_id, home, cert_sha256 })
            }
            _ => None,
        }
    }

    fn diagnostics(&self, host: &str) -> Diagnostics {
        let Some(l) = self.links.get(host) else { return Diagnostics::default() };
        let (bytes_in, bytes_out) = l.conn.map(|c| self.client.traffic(c)).unwrap_or((0, 0));
        let mut d = Diagnostics {
            bytes_in,
            bytes_out,
            last_error: l.last_error.clone(),
            fallback_reason: l.fallback_reason.clone(),
            ..Default::default()
        };
        if let Some(conn) = l.conn {
            if let PortState::Connected { transport, rtt_ms, ref fallback_reason, .. } = self.client.state(conn) {
                d.transport = Some(transport);
                d.rtt_ms = rtt_ms.map(f64::from);
                if !fallback_reason.is_empty() {
                    d.fallback_reason = fallback_reason.clone();
                }
            }
        }
        d.server = self.server_info(host).unwrap_or_default();
        d
    }

    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError> {
        let (conn, _) = self.link_mut(&key.host)?;
        let echo = self.echo(&key.host);
        let Link { attached, pending, .. } = self.links.get_mut(&key.host).expect("link_mut found it");
        if attached.contains(&key.terminal) {
            // Already attached: the canvas's size is a resize.
            self.client
                .request(conn, PortRequest::Resize { terminal: key.terminal.clone(), cols, rows })
                .map_err(BackendError::Refused)?;
            return Ok(Attached::ready(key.clone(), cols, rows, echo));
        }
        let in_flight = pending
            .values()
            .any(|op| matches!(op, PendingOp::Attach(k) if k == key));
        if in_flight {
            return Ok(Attached::pending(key.clone(), cols, rows));
        }
        let n = self
            .client
            .request(
                conn,
                PortRequest::Attach { terminal: key.terminal.clone(), cols, rows, history: 1000 },
            )
            .map_err(BackendError::Refused)?;
        self.links
            .get_mut(&key.host)
            .expect("link_mut found it")
            .pending
            .insert(n, PendingOp::Attach(key.clone()));
        Ok(Attached::pending(key.clone(), cols, rows))
    }

    fn detach(&mut self, key: &TerminalKey) {
        let Some(l) = self.links.get_mut(&key.host) else { return };
        let Some(conn) = l.conn else { return };
        l.attached.remove(&key.terminal);
        _ = self
            .client
            .request(conn, PortRequest::Detach { terminal: key.terminal.clone() });
    }

    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], now_ms: f64) -> Result<u64, BackendError> {
        let _ = now_ms;
        let (conn, _) = self.link_mut(&key.host)?;
        let attached = self
            .links
            .get(&key.host)
            .is_some_and(|l| l.attached.contains(&key.terminal));
        if !attached {
            // Not attached (or its answer has not come): the bytes have
            // nowhere to go. Say so rather than drop them, and never attach
            // at a guessed size behind the canvas's back.
            return Err(BackendError::Refused(format!("{} is not attached yet", key.terminal)));
        }
        self.client
            .request(conn, PortRequest::Input { terminal: key.terminal.clone(), bytes: bytes.to_vec() })
            .map_err(BackendError::Refused)
    }

    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError> {
        let (conn, _) = self.link_mut(&key.host)?;
        self.client
            .request(conn, PortRequest::Resize { terminal: key.terminal.clone(), cols, rows })
            .map(|_| ())
            .map_err(BackendError::Refused)
    }

    fn layout(&self, host: &str) -> Option<LayoutState> {
        let l = self.links.get(host)?;
        if !l.state.is_connected() {
            return None;
        }
        // The host's own document, then every machine's (loaded) spaces with
        // their terminals under the machine's name.
        let mut doc = l.layout.view();
        let mut problem = l.layout.error().to_string();
        for (machine, sync) in &l.machines {
            if !sync.loaded() {
                continue;
            }
            for space in sync.view().spaces {
                doc.spaces.push(space.qualified(machine));
            }
            if problem.is_empty() {
                problem = sync.error().to_string();
            }
        }
        Some(LayoutState { doc, loaded: l.layout.loaded(), problem })
    }

    fn layout_edit(&mut self, host: &str, ops: Vec<LayoutOp>) -> Result<(), BackendError> {
        self.link_mut(host)?;
        let link = self.links.get_mut(host).expect("link_mut found it");
        // Each edit goes to the document holding its space, in the order it came.
        for op in ops {
            let id = op.space_id().to_string();
            let machine =
                link.machines.iter().find(|(_, sync)| sync.view().space(&id).is_some()).map(|(m, _)| m.clone());
            match machine {
                Some(machine) => {
                    if let Some(sync) = link.machines.get_mut(&machine) {
                        sync.push([op.unqualified(&machine)]);
                    }
                }
                None => link.layout.push([op]),
            }
        }
        self.pump_layout();
        Ok(())
    }

    fn create_in(&mut self, host: &str, plan: NewIn, _now_ms: f64) -> Result<(), BackendError> {
        let (conn, _) = self.link_mut(host)?;
        let (space, tab, folder) = match &plan {
            NewIn::Space { space, tab, folder, .. } | NewIn::Tab { space, tab, folder, .. } | NewIn::Pane { space, tab, folder, .. } => {
                (space.clone(), tab.clone(), folder.clone())
            }
        };
        let cwd = Some(folder).filter(|f| !f.is_empty());
        // A space of a machine is made on that machine, and its own document
        // tracks it (so the create names no space or tab).
        let machine = match &plan {
            NewIn::Space { machine, .. } => machine.clone(),
            NewIn::Tab { space, .. } | NewIn::Pane { space, .. } => self.machine_of_space(host, space),
        };
        let request = match &machine {
            Some(machine) => PortRequest::Create {
                cwd,
                space: None,
                tab: None,
                cols: 80,
                rows: 24,
                on: Some(machine.clone()),
            },
            None => PortRequest::Create { cwd, space: Some(space), tab: Some(tab), cols: 80, rows: 24, on: None },
        };
        let n = self.client.request(conn, request).map_err(BackendError::Refused)?;
        self.links
            .get_mut(host)
            .expect("link_mut found it")
            .pending
            .insert(n, PendingOp::CreateIn { host: host.into(), plan, machine });
        Ok(())
    }

    fn take_layout_error(&mut self, host: &str) -> String {
        match self.links.get_mut(host) {
            Some(l) => {
                let mut e = std::mem::take(&mut l.layout_problem);
                if e.is_empty() {
                    e = l.layout.take_write_error();
                }
                for sync in l.machines.values_mut() {
                    let machine_error = sync.take_write_error();
                    if e.is_empty() {
                        e = machine_error;
                    }
                }
                e
            }
            None => String::new(),
        }
    }

    fn create_terminal(&mut self, host: &str, workspace: &str, _now_ms: f64) -> Result<(), BackendError> {
        let (conn, _) = self.link_mut(host)?;
        let w = self.client.workspaces(conn).into_iter().find(|w| w.id == workspace);
        let (cwd, space) = match &w {
            Some(w) if w.id.starts_with("dir:") => (Some(w.cwd.clone()), None),
            Some(w) => (Some(w.cwd.clone()).filter(|f| !f.is_empty()), Some(w.id.clone())),
            None => (None, None),
        };
        let n = self
            .client
            .request(conn, PortRequest::Create { cwd, space, tab: None, cols: 80, rows: 24, on: None })
            .map_err(BackendError::Refused)?;
        self.links
            .get_mut(host)
            .expect("link_mut found it")
            .pending
            .insert(n, PendingOp::Create { host: host.into(), workspace: workspace.into() });
        Ok(())
    }

    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError> {
        self.detach(key);
        let (conn, _) = self.link_mut(&key.host)?;
        let n = self
            .client
            .request(conn, PortRequest::Close { terminal: key.terminal.clone() })
            .map_err(BackendError::Refused)?;
        self.links
            .get_mut(&key.host)
            .expect("link_mut found it")
            .pending
            .insert(n, PendingOp::Close(key.clone()));
        Ok(())
    }

    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError> {
        let (conn, _) = self.link_mut(&key.host)?;
        let n = self
            .client
            .request(conn, PortRequest::Rename { terminal: key.terminal.clone(), name: title.into() })
            .map_err(BackendError::Refused)?;
        self.links
            .get_mut(&key.host)
            .expect("link_mut found it")
            .pending
            .insert(n, PendingOp::Rename(key.clone()));
        Ok(())
    }

    fn rpc(&mut self, host: &str, method: &str, params: String) -> Result<u64, BackendError> {
        let (conn, _) = self.link_mut(host)?;
        let n = self
            .client
            .request(conn, PortRequest::Rpc { method: method.into(), params })
            .map_err(BackendError::Refused)?;
        self.links.get_mut(host).expect("link_mut found it").pending.insert(n, PendingOp::Rpc);
        Ok(n)
    }

    fn exec(&mut self, host: &str, call: crate::exec::ExecCall) -> Result<u64, BackendError> {
        let (conn, _) = self.link_mut(host)?;
        let n = self.client.request(conn, PortRequest::Exec(call)).map_err(BackendError::Refused)?;
        self.links.get_mut(host).expect("link_mut found it").pending.insert(n, PendingOp::Rpc);
        Ok(n)
    }

    fn screen(&self, _key: &TerminalKey) -> Option<Screen> {
        // A real terminal's screen is the VT engine's (Lane B's canvas over
        // regina-vt), fed by the Term events; styled runs here are the mock's.
        None
    }

    fn poll(&mut self, now_ms: f64) -> Vec<BackendEvent> {
        for (conn, event) in self.client.take() {
            let Some(host) = self.host_of(conn) else { continue };
            match event {
                PortEvent::State(port) => {
                    if let PortState::Failed { message } | PortState::Backoff { message, .. } = &port {
                        if let Some(l) = self.links.get_mut(&host) {
                            l.last_error = message.clone();
                        }
                    }
                    if let PortState::Connected { fallback_reason, .. } = &port {
                        if let Some(l) = self.links.get_mut(&host) {
                            l.fallback_reason = fallback_reason.clone();
                        }
                    }
                }
                PortEvent::Topology => {
                    if self.links.get(&host).is_some_and(|l| l.state.is_connected()) {
                        self.events.push(BackendEvent::Topology { host: host.clone() });
                    }
                }
                PortEvent::Core { kind, terminal } => {
                    if kind == "doc" {
                        if let Some(l) = self.links.get_mut(&host) {
                            // A change is announced without saying which
                            // document: read the host's and the machines' again.
                            l.layout.changed();
                            for sync in l.machines.values_mut() {
                                sync.changed();
                            }
                        }
                    }
                    let line = match terminal {
                        Some(t) => format!("{kind}: {t}"),
                        None => kind,
                    };
                    self.events.push(BackendEvent::Log { host: host.clone(), line });
                }
                PortEvent::Term { terminal, event } => {
                    let key = TerminalKey::new(host.clone(), terminal);
                    let resumed = matches!(event, PortTermEvent::Resumed);
                    if matches!(event, PortTermEvent::Closed { .. }) {
                        if let Some(l) = self.links.get_mut(&host) {
                            l.attached.remove(&key.terminal);
                        }
                    }
                    self.events.push(BackendEvent::Term { key: key.clone(), event: map_term(event) });
                    if resumed {
                        // The client re-attached by itself after a loss: the
                        // attachment (and its echo channel) is live again.
                        let echo = self.echo(&host);
                        self.events.push(BackendEvent::Attached { key, echo_channel: echo });
                    }
                }
                PortEvent::Reply { request, result } => {
                    let op = self.links.get_mut(&host).and_then(|l| l.pending.remove(&request));
                    match (op, result) {
                        (Some(PendingOp::Attach(key)), Ok(_)) => {
                            let echo = self.echo(&key.host);
                            if let Some(l) = self.links.get_mut(&host) {
                                l.attached.insert(key.terminal.clone());
                            }
                            self.events.push(BackendEvent::Attached { key, echo_channel: echo });
                        }
                        (Some(PendingOp::Create { host, workspace }), Ok(id)) => {
                            self.events.push(BackendEvent::Created {
                                key: TerminalKey::new(host.clone(), id),
                                host,
                                workspace,
                            });
                        }
                        (Some(PendingOp::Attach(key)), Err(error)) => {
                            self.events.push(BackendEvent::Failed { key: Some(key), op: Op::Attach, error })
                        }
                        (Some(PendingOp::Close(key)), Err(error)) => {
                            self.events.push(BackendEvent::Failed { key: Some(key), op: Op::Close, error })
                        }
                        (Some(PendingOp::Rename(key)), Err(error)) => {
                            self.events.push(BackendEvent::Failed { key: Some(key), op: Op::Rename, error })
                        }
                        (Some(PendingOp::Create { .. }), Err(error)) => {
                            self.events.push(BackendEvent::Failed { key: None, op: Op::Create, error })
                        }
                        (Some(PendingOp::CreateIn { host, plan, machine }), Ok(id)) => {
                            // A machine's terminal answers under its qualified id
                            // (`M/t7`); its document keeps the local one (`t7`).
                            let local = match &machine {
                                Some(m) => id.strip_prefix(&format!("{m}/")).unwrap_or(&id).to_string(),
                                None => id.clone(),
                            };
                            let (workspace, ops) = Self::plan_ops(plan, &local);
                            if let Some(l) = self.links.get_mut(&host) {
                                match &machine {
                                    Some(m) => l.machines.entry(m.clone()).or_default().push(ops),
                                    None => l.layout.push(ops),
                                }
                            }
                            self.events.push(BackendEvent::Created {
                                key: TerminalKey::new(host.clone(), id),
                                host,
                                workspace,
                            });
                        }
                        (Some(PendingOp::CreateIn { .. }), Err(error)) => {
                            self.events.push(BackendEvent::Failed { key: None, op: Op::Create, error })
                        }
                        (Some(PendingOp::DocGet(machine)), result) => {
                            let answer = Self::doc_answer(result);
                            if let Some(l) = self.links.get_mut(&host) {
                                match machine {
                                    None => l.layout.got(answer),
                                    Some(m) => {
                                        if let Some(sync) = l.machines.get_mut(&m) {
                                            sync.got(answer);
                                        }
                                    }
                                }
                            }
                        }
                        (Some(PendingOp::DocSet(machine)), result) => {
                            let outcome = Self::set_answer(result);
                            if let Some(l) = self.links.get_mut(&host) {
                                match machine {
                                    None => l.layout.wrote(outcome),
                                    Some(m) => {
                                        if let Some(sync) = l.machines.get_mut(&m) {
                                            sync.wrote(outcome);
                                        }
                                    }
                                }
                            }
                        }
                        (Some(PendingOp::Rpc), result) => {
                            self.events.push(BackendEvent::Rpc { host: host.clone(), token: request, result });
                        }
                        (Some(PendingOp::Close(_) | PendingOp::Rename(_)), Ok(_)) => {}
                        (None, _) => {}
                    }
                }
            }
        }
        // What the lists show: each connection's state, its statuses
        // (notifications) and terminals that appeared or went away.
        for (host, link) in self.links.iter_mut() {
            let Some(mut conn) = link.conn else { continue };
            let mut port = self.client.state(conn);
            // A dial whose state has not moved for CONNECT_STALL_MS: hang it up and
            // dial afresh (a new client, a new thread), saying why.
            let dialling = matches!(port, PortState::Idle | PortState::Connecting { .. });
            match &link.since {
                Some((seen, at)) if *seen == port => {
                    if dialling && now_ms.is_finite() && now_ms - at >= CONNECT_STALL_MS {
                        link.stalls += 1;
                        link.last_error = format!(
                            "{} did not answer in {} s and the attempt stopped moving: dialling again",
                            link.dialled.name,
                            (CONNECT_STALL_MS / 1000.0) as u64
                        );
                        crate::diag::line(&format!(
                            "host {host}: connection {conn} stalled in {port:?} for {} ms: hung up, dialling afresh (stall {})",
                            now_ms - at,
                            link.stalls
                        ));
                        self.events.push(BackendEvent::Log { host: host.clone(), line: link.last_error.clone() });
                        self.client.hang_up(conn);
                        conn = self.client.dial(&link.dialled);
                        link.conn = Some(conn);
                        link.attached.clear();
                        link.pending.clear();
                        link.last_logged = None;
                        port = self.client.state(conn);
                        link.since = Some((port.clone(), now_ms));
                    }
                }
                _ => link.since = Some((port.clone(), now_ms)),
            }
            if matches!(port, PortState::Connected { .. }) {
                link.stalls = 0;
            }
            match &port {
                PortState::Failed { message } | PortState::Backoff { message, .. } => link.last_error = message.clone(),
                PortState::Connected { fallback_reason, .. } if !fallback_reason.is_empty() => {
                    link.fallback_reason = fallback_reason.clone();
                }
                _ => {}
            }
            let state = match map_state(&port) {
                // A connection object exists and is dialling: not offline yet.
                ConnectionState::Disconnected | ConnectionState::Connecting if link.stalls > 0 => {
                    ConnectionState::Reconnecting { attempt: link.stalls + 1, reason: link.last_error.clone() }
                }
                ConnectionState::Disconnected if link.conn.is_some() => ConnectionState::Connecting,
                s => s,
            };
            if state != link.state {
                crate::diag::line(&format!("host {host}: {:?} -> {:?} (connection {conn})", link.state, state));
                if state.is_connected() && !link.state.is_connected() {
                    link.layout.reconnected();
                    // The machines' documents are read again too.
                    for sync in link.machines.values_mut() {
                        sync.reconnected();
                    }
                }
                // Attachments outlive a lost connection: regina-client resumes
                // them on the same connection (Suspended, then Resumed) and
                // the canvas's link keeps using them. Forgetting them here
                // would send a second attach, which replaces the stream the
                // canvas is numbering its input on.
                link.state = state.clone();
                self.events.push(BackendEvent::State { host: host.clone(), state });
            }
            let hist_rev = self.client.history_rev(conn);
            if hist_rev.is_none() || link.last_history_rev != hist_rev {
                link.last_history_rev = hist_rev;
                let history = self.client.history(conn);
                let start = link
                    .last_logged
                    .as_ref()
                    .and_then(|l| history.iter().rposition(|h| h == l))
                    .map_or(0, |at| at + 1);
                for line in &history[start..] {
                    self.events.push(BackendEvent::Log { host: host.clone(), line: line.clone() });
                }
                if let Some(newest) = history.last() {
                    link.last_logged = Some(newest.clone());
                }
            }
            if !link.state.is_connected() {
                link.last_workspaces_rev = None;
                continue;
            }
            let ws_rev = self.client.workspaces_rev(conn);
            if ws_rev.is_some() && link.last_workspaces_rev == ws_rev {
                continue;
            }
            link.last_workspaces_rev = ws_rev;
            let workspaces = self.client.workspaces(conn);
            let mut now: BTreeMap<String, Status> = BTreeMap::new();
            let mut notices: BTreeMap<String, u64> = BTreeMap::new();
            for t in workspaces.iter().flat_map(|w| w.terminals.iter()) {
                if let Some(&from) = link.statuses.get(&t.id) {
                    if from != t.status {
                        self.events.push(BackendEvent::StatusChanged {
                            key: TerminalKey::new(host.clone(), t.id.clone()),
                            from,
                            to: t.status,
                        });
                    }
                }
                now.insert(t.id.clone(), t.status);
                // A notice is new when its number grew since the last look (never the one found at connect).
                let seq = t.activity.notice.as_ref().map_or(0, |n| n.seq);
                if link.statuses.contains_key(&t.id) && seq > link.notices.get(&t.id).copied().unwrap_or(0) {
                    self.events.push(BackendEvent::Notice { key: TerminalKey::new(host.clone(), t.id.clone()) });
                }
                notices.insert(t.id.clone(), seq);
            }
            link.notices = notices;
            if now.keys().ne(link.statuses.keys()) {
                self.events.push(BackendEvent::Topology { host: host.clone() });
            }
            link.statuses = now;
            // A terminal the host core reaches on another machine (`box/t7`)
            // brings that machine's own document into play: it is read once.
            for t in workspaces.iter().flat_map(|w| w.terminals.iter()) {
                if let Some((machine, _)) = t.id.split_once('/') {
                    if !machine.is_empty() {
                        link.machines.entry(machine.to_string()).or_default();
                    }
                }
            }
        }
        self.pump_layout();
        std::mem::take(&mut self.events)
    }

    fn kind(&self) -> &'static str {
        self.client.name()
    }
}

fn map_term(event: PortTermEvent) -> TermStream {
    match event {
        PortTermEvent::Output(bytes) => TermStream::Output(bytes),
        PortTermEvent::PtyState { echo, icanon, ack_seq } => TermStream::PtyState { echo, icanon, ack_seq },
        PortTermEvent::Ready { cols, rows, lines } => TermStream::Ready { cols, rows, lines },
        PortTermEvent::History { lines, cols, vt } => TermStream::History { lines, cols, vt },
        PortTermEvent::HistoryEnd { lines } => TermStream::HistoryEnd { lines },
        PortTermEvent::Resized { cols, rows } => TermStream::Resized { cols, rows },
        PortTermEvent::Suspended => TermStream::Suspended,
        PortTermEvent::Resumed => TermStream::Resumed,
        PortTermEvent::Closed { reason, exit_code } => TermStream::Closed { reason, exit_code },
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Terminal;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    #[derive(Default)]
    struct Shared {
        state: Option<PortState>,
        workspaces: Vec<Workspace>,
        inputs: Vec<Vec<u8>>,
        events: Vec<(Connection, PortEvent)>,
        requests: Vec<PortRequest>,
        /// Answers the fake gives the next request that waits for one.
        replies: VecDeque<Result<String, String>>,
        dialled: Vec<ClientHost>,
        next_request: u64,
        hung_up: Vec<Connection>,
        reconnects: Vec<Connection>,
        conn: Connection,
        /// What the client reports as the address and transport that worked.
        last_good: Option<(String, Transport)>,
    }

    struct FakeClient(Rc<RefCell<Shared>>);

    impl Default for FakeClient {
        fn default() -> Self {
            FakeClient(Rc::new(RefCell::new(Shared { conn: 1, ..Shared::default() })))
        }
    }

    impl ClientPort for FakeClient {
        fn dial(&mut self, host: &ClientHost) -> Connection {
            let mut s = self.0.borrow_mut();
            s.dialled.push(host.clone());
            s.conn
        }
        fn hang_up(&mut self, conn: Connection) {
            self.0.borrow_mut().hung_up.push(conn);
        }
        fn reconnect(&mut self, conn: Connection) {
            self.0.borrow_mut().reconnects.push(conn);
        }
        fn state(&self, _conn: Connection) -> PortState {
            self.0.borrow().state.clone().unwrap_or(PortState::Idle)
        }
        fn workspaces(&self, _conn: Connection) -> Vec<Workspace> {
            self.0.borrow().workspaces.clone()
        }
        fn history(&self, _conn: Connection) -> Vec<String> {
            vec![]
        }
        fn last_good(&self, _conn: Connection) -> Option<(String, Transport)> {
            self.0.borrow().last_good.clone()
        }
        fn traffic(&self, _conn: Connection) -> (u64, u64) {
            (10, 20)
        }
        fn request(&mut self, conn: Connection, request: PortRequest) -> Result<u64, String> {
            let mut s = self.0.borrow_mut();
            s.requests.push(request.clone());
            match request {
                PortRequest::Input { bytes, .. } => {
                    s.inputs.push(bytes);
                    Ok(s.inputs.len() as u64)
                }
                PortRequest::Resize { .. } | PortRequest::Focus { .. } | PortRequest::View { .. } | PortRequest::Detach { .. } => Ok(0),
                _ => {
                    s.next_request += 1;
                    let n = s.next_request;
                    if let Some(result) = s.replies.pop_front() {
                        s.events.push((conn, PortEvent::Reply { request: n, result }));
                    }
                    Ok(n)
                }
            }
        }
        fn take(&mut self) -> Vec<(Connection, PortEvent)> {
            std::mem::take(&mut self.0.borrow_mut().events)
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
            ..Default::default()
        }
    }

    fn term(id: &str, status: Status) -> Terminal {
        Terminal {
            id: id.into(),
            title: String::new(),
            custom_title: String::new(),
            cwd: "/".into(),
            program: "zsh".into(),
            agent: String::new(),
            argv: Vec::new(),
            status,
            status_kind: String::new(),
            status_message: String::new(),
            activity: crate::model::Activity::default(),
            turn: 0,
            reported: false,
            state_word: String::new(),
            last_activity_ms: 1.0,
            cols: 80,
            rows: 24,
            keep: false,
            has_resume: false,
        }
    }

    fn connected(features: &[&str]) -> PortState {
        PortState::Connected {
            transport: Transport::Tcp,
            version: "rgn 0.1.27".into(),
            features: features.iter().map(|s| s.to_string()).collect(),
            core_name: "studio".into(),
            core_id: "c0ffee".into(),
            home: "/home/a".into(),
            cert_sha256: "ab".repeat(32),
            rtt_ms: Some(40),
            fallback_reason: "udp blocked".into(),
        }
    }

    /// A connected backend whose client is the fake.
    fn up() -> (RealBackend<FakeClient>, Rc<RefCell<Shared>>) {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut b = RealBackend::new(client);
        b.connect(&host(), 0.0);
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        b.poll(1.0);
        (b, shared)
    }

    fn answer(shared: &Rc<RefCell<Shared>>, request: u64, json: serde_json::Value) {
        shared.borrow_mut().events.push((1, PortEvent::Reply { request, result: Ok(json.to_string()) }));
    }

    fn sent_docs(shared: &Rc<RefCell<Shared>>) -> Vec<PortRequest> {
        shared.borrow().requests.iter().filter(|r| matches!(r, PortRequest::DocGet { .. } | PortRequest::DocSet { .. })).cloned().collect()
    }

    /// The document requests that went to `machine` (`None`: the host's own).
    fn docs_on(shared: &Rc<RefCell<Shared>>, machine: Option<&str>) -> Vec<PortRequest> {
        sent_docs(shared)
            .into_iter()
            .filter(|r| match r {
                PortRequest::DocGet { on, .. } | PortRequest::DocSet { on, .. } => on.as_deref() == machine,
                _ => false,
            })
            .collect()
    }

    /// The document writes that went out, host's and machines'.
    fn document_writes(shared: &Rc<RefCell<Shared>>) -> Vec<PortRequest> {
        sent_docs(shared).into_iter().filter(|r| matches!(r, PortRequest::DocSet { .. })).collect()
    }

    #[test]
    fn the_document_is_read_on_connect_and_an_edit_survives_a_conflict() {
        let (mut b, shared) = up();
        assert_eq!(sent_docs(&shared), vec![PortRequest::DocGet { name: LAYOUT_DOC.into(), on: None }]);
        assert_eq!(b.layout("h1").map(|l| l.loaded), Some(false));
        answer(&shared, 1, serde_json::json!({"value": {"spaces": [{"id": "a", "name": "old", "tabs": []}], "x": 1}, "version": 3}));
        b.poll(2.0);
        assert_eq!(b.layout("h1").unwrap().doc.spaces.len(), 1);
        // A rename goes out against the version read.
        b.layout_edit("h1", vec![LayoutOp::RenameSpace { id: "a".into(), name: "new".into() }]).unwrap();
        let Some(PortRequest::DocSet { version, value, .. }) = sent_docs(&shared).pop() else { panic!("a write") };
        assert_eq!(version, 3);
        assert!(value.contains("\"new\""));
        assert_eq!(b.layout("h1").unwrap().doc.spaces[0].name, "new", "shown before the core answers");
        // Someone wrote first: the same edit is made again on what the core holds.
        answer(
            &shared,
            2,
            serde_json::json!({"conflict": true, "version": 4, "value": {"spaces": [{"id": "a", "name": "old", "tabs": []}, {"id": "b", "tabs": [], "color": "teal"}], "x": 1}}),
        );
        b.poll(3.0);
        let Some(PortRequest::DocSet { version, value, .. }) = sent_docs(&shared).pop() else { panic!("written again") };
        assert_eq!(version, 4);
        let v: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!((v["spaces"][0]["name"].as_str(), v["spaces"][1]["color"].as_str(), v["x"].as_u64()), (Some("new"), Some("teal"), Some(1)));
        answer(&shared, 3, serde_json::json!({"version": 5}));
        b.poll(4.0);
        assert_eq!(b.layout("h1").unwrap().doc.spaces.len(), 2);
        assert_eq!(b.take_layout_error("h1"), "");
    }

    #[test]
    fn a_remote_machine_doc_get_timeout_does_not_toast_or_retry_in_a_loop() {
        let (mut b, shared) = up();
        // Host's own doc loads fine.
        answer(&shared, 1, serde_json::json!({"value": {"spaces": []}, "version": 1}));
        // A remote machine appears in the workspace list; its doc.get goes out as request 2.
        shared.borrow_mut().workspaces.push(Workspace {
            id: "m:box".into(),
            name: "box".into(),
            cwd: "/".into(),
            terminals: vec![term("box/t1", Status::Idle)],
        });
        b.poll(2.0);
        let docs_before = sent_docs(&shared).len();
        assert_eq!(docs_before, 2, "host doc + box machine doc");

        // The remote machine's doc.get times out.
        shared.borrow_mut().events.push((
            1,
            PortEvent::Reply {
                request: 2,
                result: Err("no reply from the core in time".into()),
            },
        ));
        b.poll(3.0);

        // Must NOT pop a global toast and must NOT re-send doc.get on subsequent polls.
        assert_eq!(b.take_layout_error("h1"), "");
        b.poll(4.0);
        b.poll(5.0);
        assert_eq!(sent_docs(&shared).len(), docs_before, "no infinite retry loop");
    }

    #[test]
    fn a_new_space_waits_for_its_terminal_then_goes_into_the_document() {
        let (mut b, shared) = up();
        answer(&shared, 1, serde_json::json!({"value": null, "version": 0}));
        b.poll(2.0);
        let plan = NewIn::Space { space: "sp1".into(), tab: "tb1".into(), pane: "p1".into(), name: "work".into(), folder: "/w".into(), machine: None };
        b.create_in("h1", plan, 2.0).unwrap();
        let Some(PortRequest::Create { cwd, space, tab, .. }) = shared.borrow().requests.last().cloned() else { panic!("a create") };
        assert_eq!((cwd.as_deref(), space.as_deref(), tab.as_deref()), (Some("/w"), Some("sp1"), Some("tb1")));
        assert!(b.layout("h1").unwrap().doc.spaces.is_empty(), "not before the core made the shell");
        shared.borrow_mut().events.push((1, PortEvent::Reply { request: 2, result: Ok("t9".into()) }));
        let events = b.poll(3.0);
        assert!(events.iter().any(|e| matches!(e, BackendEvent::Created { key, workspace, .. } if key.terminal == "t9" && workspace == "sp1")), "{events:?}");
        let doc = b.layout("h1").unwrap().doc;
        assert_eq!(doc.spaces[0].name, "work");
        assert_eq!(doc.spaces[0].tabs[0].terminals(), ["t9"]);
        let Some(PortRequest::DocSet { value, .. }) = sent_docs(&shared).pop() else { panic!("the document is written") };
        assert!(value.contains("t9"));
    }

    #[test]
    fn a_reconnect_reads_the_document_again_and_a_doc_event_does() {
        let (mut b, shared) = up();
        answer(&shared, 1, serde_json::json!({"value": {"spaces": []}, "version": 1}));
        b.poll(2.0);
        assert_eq!(sent_docs(&shared).len(), 1);
        shared.borrow_mut().events.push((1, PortEvent::Core { kind: "doc".into(), terminal: None }));
        b.poll(3.0);
        assert_eq!(sent_docs(&shared).len(), 2, "read again after the core's doc event");
        answer(&shared, 2, serde_json::json!({"value": {"spaces": [{"id": "z", "tabs": []}]}, "version": 2}));
        b.poll(4.0);
        assert_eq!(b.layout("h1").unwrap().doc.spaces[0].id, "z");
    }

    #[test]
    fn a_terminal_on_a_machine_makes_the_host_read_that_machines_document() {
        let (mut b, shared) = up();
        // The host's own document is asked for first, and nothing else.
        assert_eq!(sent_docs(&shared), vec![PortRequest::DocGet { name: LAYOUT_DOC.into(), on: None }]);
        shared.borrow_mut().workspaces = vec![Workspace {
            id: "dir:/w".into(),
            name: "w".into(),
            cwd: "/w".into(),
            terminals: vec![term("box/t1", Status::Running)],
        }];
        b.poll(2.0);
        assert_eq!(
            docs_on(&shared, Some("box")),
            vec![PortRequest::DocGet { name: LAYOUT_DOC.into(), on: Some("box".into()) }],
            "the machine's own document is read"
        );
        assert_eq!(docs_on(&shared, None).len(), 1, "the host's own read is not repeated");
    }

    /// A connected host with a terminal on `box` (`box/t1`), both documents
    /// read: the host's holds `own`, the machine's holds `s1` with terminal `t1`.
    fn on_a_machine() -> (RealBackend<FakeClient>, Rc<RefCell<Shared>>) {
        let (mut b, shared) = up();
        answer(&shared, 1, serde_json::json!({"value": {"spaces": [{"id": "own", "name": "own", "folder": "/w", "tabs": []}]}, "version": 1}));
        b.poll(2.0);
        shared.borrow_mut().workspaces = vec![Workspace {
            id: "dir:/w".into(),
            name: "w".into(),
            cwd: "/w".into(),
            terminals: vec![term("box/t1", Status::Running)],
        }];
        b.poll(3.0);
        let read = shared.borrow().next_request;
        answer(
            &shared,
            read,
            serde_json::json!({"value": {"spaces": [{"id": "s1", "name": "", "folder": "/w/box", "tabs": [{"id": "tb", "root": {"id": "tb", "type": "row", "children": [
                {"id": "p", "type": "block", "content": {"terminal": "t1"}}
            ]}}]}]}, "version": 1}),
        );
        b.poll(4.0);
        (b, shared)
    }

    #[test]
    fn a_machines_spaces_show_with_its_terminals_and_leave_the_hosts_groups() {
        let (b, _shared) = on_a_machine();
        let l = b.layout("h1").unwrap();
        assert!(l.loaded);
        let s1 = l.doc.space("s1").expect("the machine's space is in the layout");
        assert_eq!(s1.machine(), Some("box"));
        assert_eq!(s1.terminals(), vec!["box/t1"], "its terminals under the machine's name");
        assert_eq!(l.doc.spaces[0].id, "own", "the host's spaces stay first");
        assert_eq!(l.doc.spaces[1].id, "s1", "the machine's follow, in its document's order");
        assert_eq!(l.problem, "");

        let ws = b.workspaces("h1");
        let s = ws.iter().find(|w| w.id == "s1").expect("a workspace for the machine's space");
        assert_eq!((s.name.as_str(), s.cwd.as_str()), ("box", "/w/box"), "its name by its folder");
        assert_eq!(s.terminals.len(), 1);
        assert_eq!(s.terminals[0].id, "box/t1");
        assert!(!ws.iter().any(|w| w.id == "dir:/w"), "the group it was in is left empty and dropped");
    }

    #[test]
    fn an_edit_of_a_machines_space_goes_to_that_machines_document() {
        let (mut b, shared) = on_a_machine();
        assert!(document_writes(&shared).is_empty());
        b.layout_edit("h1", vec![LayoutOp::RenameSpace { id: "s1".into(), name: "new".into() }]).unwrap();
        assert_eq!(b.layout("h1").unwrap().doc.space("s1").unwrap().name, "new", "shown before the core answers");
        let writes = document_writes(&shared);
        assert_eq!(writes.len(), 1, "one document is written: {writes:?}");
        let PortRequest::DocSet { on, value, .. } = writes[0].clone() else { panic!("a write") };
        assert_eq!(on.as_deref(), Some("box"));
        let v: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(v["spaces"][0]["name"], serde_json::json!("new"));
        assert_eq!(v["spaces"][0]["tabs"][0]["root"]["children"][0]["content"]["terminal"], serde_json::json!("t1"), "the machine's document keeps local ids");
        assert!(docs_on(&shared, None).iter().all(|r| matches!(r, PortRequest::DocGet { .. })), "nothing is written to the host's own document");
    }

    #[test]
    fn a_new_space_on_a_machine_is_made_there_and_kept_in_its_document() {
        let (mut b, shared) = on_a_machine();
        let plan = NewIn::Space {
            space: "sp1".into(),
            tab: "tb1".into(),
            pane: "p1".into(),
            name: "work".into(),
            folder: "/w".into(),
            machine: Some("box".into()),
        };
        b.create_in("h1", plan, 5.0).unwrap();
        let Some(PortRequest::Create { on, space, tab, .. }) = shared.borrow().requests.last().cloned() else { panic!("a create") };
        assert_eq!((on.as_deref(), space, tab), (Some("box"), None, None), "made on the machine, the machine's document tracks it");
        let created = shared.borrow().next_request;
        shared.borrow_mut().events.push((1, PortEvent::Reply { request: created, result: Ok("box/t9".into()) }));
        let events = b.poll(6.0);
        assert!(
            events.iter().any(|e| matches!(e, BackendEvent::Created { key, workspace, .. } if key.terminal == "box/t9" && workspace == "sp1")),
            "{events:?}"
        );
        let writes = document_writes(&shared);
        assert_eq!(writes.len(), 1, "one document is written: {writes:?}");
        let PortRequest::DocSet { on, value, .. } = writes[0].clone() else { panic!("a write") };
        assert_eq!(on.as_deref(), Some("box"));
        assert!(value.contains("\"t9\""), "{value}");
        assert!(!value.contains("box/t9"), "the machine's document keeps local ids: {value}");
        let doc = b.layout("h1").unwrap().doc;
        let sp1 = doc.space("sp1").expect("the new space is listed");
        assert_eq!(sp1.machine(), Some("box"));
        assert_eq!(sp1.terminals(), vec!["box/t9"]);
        // The core lists the new terminal; the space then shows in the lists.
        shared.borrow_mut().workspaces[0].terminals.push(term("box/t9", Status::Running));
        b.poll(7.0);
        let ws = b.workspaces("h1");
        let sp1 = ws.iter().find(|w| w.id == "sp1").expect("the machine's new space is listed");
        assert_eq!(sp1.name, "work");
        assert_eq!(sp1.terminals.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["box/t9"]);
    }


    /// A dial whose client stops moving (Connecting for ever: a client thread that
    /// died or never got going) is hung up and dialled afresh after
    /// CONNECT_STALL_MS, and the host says why instead of "Connecting…" for ever.
    #[test]
    fn a_dial_that_stops_moving_is_dialled_afresh_and_says_why() {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut b = RealBackend::new(client);
        b.connect(&host(), 0.0);
        shared.borrow_mut().state = Some(PortState::Connecting { attempt: 1, transport: Transport::Quic });
        b.poll(1_000.0);
        assert_eq!(b.state("h1"), ConnectionState::Connecting);
        // Still moving within the bound: nothing happens.
        b.poll(1_000.0 + CONNECT_STALL_MS - 1.0);
        assert!(shared.borrow().hung_up.is_empty());
        assert_eq!(shared.borrow().dialled.len(), 1);
        // Past it: the stuck connection goes, a new one is dialled with the same host.
        shared.borrow_mut().conn = 2;
        let events = b.poll(1_000.0 + CONNECT_STALL_MS);
        assert_eq!(shared.borrow().hung_up, vec![1]);
        assert_eq!(shared.borrow().dialled.len(), 2);
        assert_eq!(shared.borrow().dialled[1], shared.borrow().dialled[0]);
        let state = b.state("h1");
        assert!(
            matches!(&state, ConnectionState::Reconnecting { attempt: 2, reason } if reason.contains("did not answer")),
            "{state:?}"
        );
        assert!(events.iter().any(|e| matches!(e, BackendEvent::Log { line, .. } if line.contains("did not answer"))));
        // The new one connects: the host is online and the count starts over.
        shared.borrow_mut().state = Some(connected(&[]));
        b.poll(1_000.0 + CONNECT_STALL_MS + 10.0);
        assert!(b.state("h1").is_connected());
        // A client that keeps moving (attempts, backoffs) is never replaced.
        shared.borrow_mut().state = Some(PortState::Backoff { attempt: 1, retry_in_ms: 500, message: "x".into() });
        b.poll(200_000.0);
        shared.borrow_mut().state = Some(PortState::Connecting { attempt: 2, transport: Transport::Quic });
        b.poll(200_000.0 + CONNECT_STALL_MS - 1.0);
        shared.borrow_mut().state = Some(PortState::Backoff { attempt: 2, retry_in_ms: 500, message: "x".into() });
        b.poll(200_000.0 + 2.0 * CONNECT_STALL_MS - 2.0);
        assert_eq!(shared.borrow().hung_up, vec![1]);
    }

    #[test]
    fn a_dial_becomes_state_lists_and_numbered_replies() {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut b = RealBackend::new(client);
        b.connect(&host(), 0.0);
        assert_eq!(shared.borrow().dialled[0].address, "10.0.0.2:4433");
        assert_eq!(shared.borrow().dialled[0].cert_pin, "ab".repeat(32));
        assert_eq!(b.state("h1"), ConnectionState::Connecting);
        let key = TerminalKey::new("h1", "t1");
        assert!(matches!(b.send_input(&key, b"x", 0.0), Err(BackendError::NotConnected(_))));
        {
            let mut s = shared.borrow_mut();
            s.state = Some(connected(&[]));
            s.workspaces = vec![Workspace {
                id: "w".into(),
                name: "w".into(),
                cwd: "/".into(),
                terminals: vec![term("t1", Status::Running)],
            }];
        }
        let events = b.poll(1.0);
        assert!(events.contains(&BackendEvent::State {
            host: "h1".into(),
            state: ConnectionState::Connected { transport: Transport::Tcp }
        }));
        assert_eq!(b.workspaces("h1")[0].terminals.len(), 1);
        let info = b.server_info("h1").unwrap();
        assert_eq!((info.home.as_str(), info.core_id.as_str(), info.machine.as_str()), ("/home/a", "c0ffee", "studio"));
        let d = b.diagnostics("h1");
        assert_eq!((d.fallback_reason.as_str(), d.rtt_ms, d.bytes_in), ("udp blocked", Some(40.0), 10));

        // The attach is a request; its answer is the event.
        let a = b.attach(&key, 100, 30).unwrap();
        assert!(a.pending && !a.echo_channel);
        assert!(matches!(shared.borrow().requests.last(), Some(PortRequest::Attach { cols: 100, rows: 30, .. })));
        // A second attach before the reply is not a second request.
        let n = shared.borrow().requests.len();
        assert!(b.attach(&key, 100, 30).unwrap().pending);
        assert_eq!(shared.borrow().requests.len(), n);
        // The reply makes it attached, with the echo channel the hello has.
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        let attach_request = shared.borrow().next_request;
        shared.borrow_mut().events.push((1, PortEvent::Reply { request: attach_request, result: Ok(String::new()) }));
        let events = b.poll(2.0);
        assert!(events.contains(&BackendEvent::Attached { key: key.clone(), echo_channel: true }), "{events:?}");
        // Attached now: the canvas's size is a resize, input goes to the core in order.
        assert!(!b.attach(&key, 90, 25).unwrap().pending);
        assert!(matches!(shared.borrow().requests.last(), Some(PortRequest::Resize { cols: 90, rows: 25, .. })));
        assert_eq!(b.send_input(&key, b"ls\r", 3.0).unwrap(), 1);
        assert_eq!(b.send_input(&key, b"x", 3.1).unwrap(), 2);
        assert_eq!(shared.borrow().inputs, vec![b"ls\r".to_vec(), b"x".to_vec()]);

        // Term stream events pass through, keyed by host and terminal.
        shared.borrow_mut().events.push((
            1,
            PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Output(b"hi".to_vec()) },
        ));
        shared.borrow_mut().events.push((1, PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Suspended }));
        let events = b.poll(4.0);
        assert!(events.contains(&BackendEvent::Term { key: key.clone(), event: TermStream::Output(b"hi".to_vec()) }));
        assert!(events.contains(&BackendEvent::Term { key: key.clone(), event: TermStream::Suspended }));

        // A status change is an event; a terminal appearing is a topology change.
        shared.borrow_mut().workspaces[0].terminals[0].status = Status::Blocked;
        let events = b.poll(5.0);
        assert!(events.contains(&BackendEvent::StatusChanged {
            key: key.clone(),
            from: Status::Running,
            to: Status::Blocked
        }));
        shared.borrow_mut().workspaces[0].terminals.push(term("t2", Status::Idle));
        let events = b.poll(6.0);
        assert!(events.contains(&BackendEvent::Topology { host: "h1".into() }));

        // Create answers a key; a failed rename is reported.
        shared.borrow_mut().replies.push_back(Ok("t9".into()));
        b.create_terminal("h1", "w", 7.0).unwrap();
        let events = b.poll(7.5);
        assert!(
            events.contains(&BackendEvent::Created {
                host: "h1".into(),
                workspace: "w".into(),
                key: TerminalKey::new("h1", "t9")
            }),
            "{events:?}"
        );
        shared.borrow_mut().replies.push_back(Err("no such terminal".into()));
        b.rename_terminal(&key, "x").unwrap();
        let events = b.poll(8.0);
        assert!(events.contains(&BackendEvent::Failed {
            key: Some(key.clone()),
            op: Op::Rename,
            error: "no such terminal".into()
        }));

        // Backoff is a reconnect; a failure keeps its reason.
        shared.borrow_mut().state =
            Some(PortState::Backoff { attempt: 2, retry_in_ms: 500, message: "timeout".into() });
        b.poll(9.0);
        assert_eq!(
            b.state("h1"),
            ConnectionState::Reconnecting { attempt: 2, reason: "timeout".into() },
            "the reason travels with the attempt count"
        );
        shared.borrow_mut().state = Some(PortState::Failed { message: "certificate mismatch".into() });
        let events = b.poll(10.0);
        assert!(events.contains(&BackendEvent::State {
            host: "h1".into(),
            state: ConnectionState::Failed { reason: "certificate mismatch".into() }
        }));
        assert!(b.workspaces("h1").is_empty());
        assert_eq!(b.diagnostics("h1").last_error, "certificate mismatch");

        // A person's disconnect hangs up; the next connect dials anew.
        b.disconnect("h1");
        assert_eq!(shared.borrow().hung_up, vec![1]);
        b.connect(&host(), 11.0);
        assert_eq!(shared.borrow().dialled.len(), 2);
        // A connect while connected reconnects the same connection.
        b.connect(&host(), 12.0);
        assert_eq!(shared.borrow().reconnects, vec![1]);
    }

    #[test]
    fn a_failed_attach_says_so_and_a_new_attach_tries_again() {
        let (mut b, shared) = up();
        let key = TerminalKey::new("h1", "t1");
        shared.borrow_mut().replies.push_back(Err("no such terminal".into()));
        assert!(b.attach(&key, 80, 24).unwrap().pending);
        let events = b.poll(2.0);
        assert!(events.contains(&BackendEvent::Failed {
            key: Some(key.clone()),
            op: Op::Attach,
            error: "no such terminal".into()
        }));
        // Not attached: the next attach sends a new request.
        let before = shared.borrow().requests.len();
        assert!(b.attach(&key, 80, 24).unwrap().pending);
        assert_eq!(shared.borrow().requests.len(), before + 1);
        // Input before the attach answered is refused, not dropped, and no
        // attach at a guessed size goes out behind the canvas.
        let before = shared.borrow().requests.len();
        assert!(matches!(b.send_input(&key, b"x", 3.0), Err(BackendError::Refused(_))));
        assert_eq!(shared.borrow().requests.len(), before);
        assert!(shared.borrow().inputs.is_empty());
    }

    /// A lost connection that comes back resumes the attachment in the
    /// client: no second attach (it would replace the canvas's stream), and
    /// the echo channel is announced again.
    #[test]
    fn a_resumed_attachment_is_not_attached_twice() {
        let (mut b, shared) = up();
        let key = TerminalKey::new("h1", "t1");
        shared.borrow_mut().replies.push_back(Ok(String::new()));
        b.attach(&key, 80, 24).unwrap();
        b.poll(2.0);
        let attaches = |s: &Shared| s.requests.iter().filter(|r| matches!(r, PortRequest::Attach { .. })).count();
        assert_eq!(attaches(&shared.borrow()), 1);
        // The line drops and comes back; the client resumes the attachment.
        shared.borrow_mut().state = Some(PortState::Backoff { attempt: 1, retry_in_ms: 100, message: "lost".into() });
        shared.borrow_mut().events.push((1, PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Suspended }));
        b.poll(3.0);
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        shared.borrow_mut().events.push((1, PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Resumed }));
        let events = b.poll(4.0);
        assert!(events.contains(&BackendEvent::Attached { key: key.clone(), echo_channel: true }), "{events:?}");
        // The canvas's size after the resume is a resize, not a new attach.
        assert!(!b.attach(&key, 90, 30).unwrap().pending);
        assert_eq!(attaches(&shared.borrow()), 1);
        assert_eq!(b.send_input(&key, b"x", 5.0).unwrap(), 1);
        // A stream that ended is no longer attached.
        shared.borrow_mut().events.push((
            1,
            PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Closed { reason: "exited".into(), exit_code: Some(0) } },
        ));
        b.poll(6.0);
        assert!(b.send_input(&key, b"y", 7.0).is_err());
    }

    /// The client's history is a ring of 500: once it is full the log still
    /// follows it (a count of lines seen stopped the log at the ring's size).
    #[test]
    fn the_connection_log_follows_a_full_history() {
        struct Ringed(FakeClient, Rc<RefCell<Vec<String>>>);
        impl ClientPort for Ringed {
            fn dial(&mut self, host: &ClientHost) -> Connection {
                self.0.dial(host)
            }
            fn hang_up(&mut self, conn: Connection) {
                self.0.hang_up(conn)
            }
            fn reconnect(&mut self, conn: Connection) {
                self.0.reconnect(conn)
            }
            fn state(&self, conn: Connection) -> PortState {
                self.0.state(conn)
            }
            fn workspaces(&self, conn: Connection) -> Vec<Workspace> {
                self.0.workspaces(conn)
            }
            fn history(&self, _conn: Connection) -> Vec<String> {
                self.1.borrow().clone()
            }
            fn traffic(&self, conn: Connection) -> (u64, u64) {
                self.0.traffic(conn)
            }
            fn request(&mut self, conn: Connection, request: PortRequest) -> Result<u64, String> {
                self.0.request(conn, request)
            }
            fn take(&mut self) -> Vec<(Connection, PortEvent)> {
                self.0.take()
            }
            fn name(&self) -> &'static str {
                "ringed"
            }
        }
        let ring = Rc::new(RefCell::new(Vec::<String>::new()));
        let mut b = RealBackend::new(Ringed(FakeClient::default(), ring.clone()));
        b.connect(&host(), 0.0);
        let mut logged = Vec::new();
        for n in 0..12u32 {
            {
                let mut r = ring.borrow_mut();
                r.push(format!("{n} event"));
                if r.len() > 5 {
                    r.remove(0);
                }
            }
            for e in b.poll(f64::from(n)) {
                if let BackendEvent::Log { line, .. } = e {
                    logged.push(line);
                }
            }
        }
        let want: Vec<String> = (0..12).map(|n| format!("{n} event")).collect();
        assert_eq!(logged, want, "every line once, in order, past the ring's size");
    }

    #[test]
    fn the_client_gets_the_core_id_and_never_a_printable_token() {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut b = RealBackend::new(client);
        let h = HostConfig { core_id: "c0ffee".into(), token: "long-lived-token-0123".into(), ..host() };
        b.connect(&h, 0.0);
        let opened = shared.borrow().dialled[0].clone();
        assert_eq!((opened.token.as_str(), opened.core_id.as_deref()), ("long-lived-token-0123", Some("c0ffee")));
        let shown = format!("{opened:?}");
        assert!(!shown.contains("long-lived-token-0123") && shown.contains("<21 bytes>"), "{shown}");
        let client2 = FakeClient::default();
        let shared2 = client2.0.clone();
        RealBackend::new(client2).connect(&host(), 0.0);
        assert_eq!(shared2.borrow().dialled[0].core_id, None, "no id named: none sent");
    }

    /// A host on this machine, and one reached over ssh, hand the client their
    /// route; their display text (a socket path, `ssh <target>`) never becomes
    /// the dial's address.
    #[test]
    fn a_local_or_ssh_host_keeps_its_route_and_no_invented_address() {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut b = RealBackend::new(client);
        let local = HostConfig {
            id: "h1".into(),
            name: "This computer".into(),
            local_socket: "/run/user/1000/regina-core/default.sock".into(),
            ..Default::default()
        };
        b.connect(&local, 0.0);
        let ssh = HostConfig {
            id: "h2".into(),
            name: "build".into(),
            ssh_target: "can@build-01.lan".into(),
            ssh_session: "work".into(),
            ..Default::default()
        };
        b.connect(&ssh, 0.0);
        let via = HostConfig {
            id: "h3".into(),
            name: "codespace".into(),
            ssh_target: "gh codespace ssh -c abc --".into(),
            ssh_via: true,
            ..Default::default()
        };
        b.connect(&via, 0.0);
        let dialled = shared.borrow().dialled.clone();
        assert_eq!(dialled[0].address, "", "a socket path is not a host:port");
        assert_eq!(dialled[0].local_socket.as_deref(), Some("/run/user/1000/regina-core/default.sock"));
        assert!(dialled[0].quic_candidates.is_empty() && dialled[0].tcp_candidates.is_empty());
        assert_eq!(dialled[1].address, "", "`ssh <target>` is display text, not an address");
        assert_eq!(dialled[1].ssh_target.as_deref(), Some("can@build-01.lan"));
        assert_eq!(dialled[1].ssh_session.as_deref(), Some("work"));
        assert!(!dialled[1].ssh_via);
        assert!(dialled[2].ssh_via, "a via machine is a command line");
        assert_eq!(dialled[2].local_socket, None);
        // A paired host that also has ssh keeps its address first and its route beside it.
        let paired = HostConfig { id: "h4".into(), ssh_target: "can@build-01.lan".into(), ..host() };
        b.connect(&paired, 0.0);
        let opened = shared.borrow().dialled[3].clone();
        assert_eq!(opened.address, "10.0.0.2:4433");
        assert_eq!(opened.ssh_target.as_deref(), Some("can@build-01.lan"));
        assert_eq!(opened.ssh_session, None);
        assert!(format!("{opened:?}").contains("can@build-01.lan"), "{opened:?}");
    }

    /// A paired host on the fake client, through AppCore, connected.
    fn app_on_fake() -> (crate::core::AppCore, Rc<RefCell<Shared>>, String) {
        let client = FakeClient::default();
        let shared = client.0.clone();
        let mut app = crate::core::AppCore::new(Box::new(RealBackend::new(client)));
        app.load(None, None);
        let info = crate::pairing::validate(&crate::pairing::ManualForm {
            address: "10.0.0.2".into(),
            token: "shared-test-token-0123456789".into(),
            fingerprint: "ab".repeat(32),
            ..Default::default()
        })
        .result
        .unwrap();
        app.pair(info, false).unwrap();
        app.tick(1.0);
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        shared.borrow_mut().workspaces = vec![Workspace {
            id: "w".into(),
            name: "w".into(),
            cwd: "/".into(),
            terminals: vec![term("t1", Status::Running)],
        }];
        app.tick(2.0);
        let host = app.host_rows()[0].id.clone();
        (app, shared, host)
    }

    /// The canvas's stream is never cut: an output storm between two takes
    /// (the terminal screen closed while `yes` runs) is drawn whole later.
    #[test]
    fn every_stream_frame_is_kept_until_the_canvas_takes_it() {
        let (mut app, shared, host) = app_on_fake();
        for i in 0..5_000u32 {
            shared.borrow_mut().events.push((
                1,
                PortEvent::Term { terminal: "t1".into(), event: PortTermEvent::Output(i.to_le_bytes().to_vec()) },
            ));
            if i % 1_000 == 999 {
                app.tick(3.0 + f64::from(i));
            }
        }
        let key = TerminalKey::new(host, "t1").encode();
        let got: Vec<u32> = app
            .take_stream()
            .into_iter()
            .map(|(k, e)| {
                assert_eq!(k, key);
                match e {
                    TermStream::Output(b) => u32::from_le_bytes(b.try_into().unwrap()),
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        assert_eq!(got, (0..5_000).collect::<Vec<_>>(), "every frame, in order");
        assert!(app.take_stream().is_empty());
    }

    #[test]
    fn the_unlinked_client_fails_every_dial_saying_why() {
        let mut b = RealBackend::new(UnlinkedClient);
        b.connect(&host(), 0.0);
        b.poll(1.0);
        assert_eq!(b.state("h1"), ConnectionState::Failed { reason: UNLINKED_REASON.into() });
        assert_eq!(b.kind(), "unlinked");
    }

    /// The address that reached the core is kept with the host (no secret), so
    /// the next launch dials it first instead of the link's first candidate.
    #[test]
    fn where_a_host_last_connected_is_kept_with_it() {
        let (mut app, shared, _host) = app_on_fake();
        assert!(app.paired()[0].last_good.is_none());
        shared.borrow_mut().last_good = Some(("192.168.1.5:4434".into(), Transport::Tcp));
        app.tick(3.0);
        assert_eq!(
            app.paired()[0].last_good,
            Some(crate::model::LastGood { address: "192.168.1.5:4434".into(), transport: Transport::Tcp })
        );
        let file = app.hosts_file();
        assert!(file.contains("192.168.1.5:4434"), "{file}");
        assert!(!file.contains("shared-test-token"), "no token in the hosts file");
        // A relaunch reads it back: the next dial starts there.
        let mut again = crate::core::AppCore::default();
        again.load(Some(&file), Some(&app.secrets()));
        assert_eq!(again.paired()[0].last_good, app.paired()[0].last_good);
    }

    /// A host that is away says why (the transport and the address that timed
    /// out) in the home banner and on the terminal screen, which offers Retry
    /// instead of "Attaching…" for ever.
    #[test]
    fn a_host_that_is_away_says_why_in_the_banner_and_on_the_terminal() {
        let (mut app, shared, host) = app_on_fake();
        let key = TerminalKey::new(host.clone(), "t1").encode();
        shared.borrow_mut().state = Some(PortState::Backoff {
            attempt: 6,
            retry_in_ms: 2000,
            message: "QUIC handshake with 100.64.0.7:4433 timed out".into(),
        });
        app.tick(3.0);
        let home = app.home(&crate::core::HomeQuery { active: host.clone(), ..Default::default() });
        assert_eq!(home.banner_kind, "reconnecting");
        assert!(
            home.banner_text.contains("attempt 6") && home.banner_text.contains("100.64.0.7:4433 timed out"),
            "{}",
            home.banner_text
        );
        let t = app.terminal(&key);
        assert_eq!(t.host, host);
        assert!(!t.connected);
        assert!(t.offline.contains("timed out"), "{}", t.offline);
        assert_eq!(t.pending, "", "no endless Attaching… while the host is away");
        assert!(t.exists, "the last screen is still there to show");
        // Back up: the reason goes away with the state.
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        app.tick(4.0);
        assert!(app.terminal(&key).offline.is_empty());

        // An attach in flight when the line drops never gets its reply: the
        // screen must not sit on "Attaching…" for ever.
        let key2 = TerminalKey::new(host.clone(), "t2").encode();
        app.attach(&key2, 80, 24).unwrap();
        assert_eq!(app.terminal(&key2).pending, "Attaching…");
        shared.borrow_mut().state = Some(PortState::Backoff {
            attempt: 2,
            retry_in_ms: 500,
            message: "nothing heard from the core: the line is dead".into(),
        });
        app.tick(5.0);
        let gone = app.terminal(&key2);
        assert_eq!(gone.pending, "", "the reply will never come: no endless Attaching…");
        assert!(gone.offline.contains("line is dead"), "{}", gone.offline);
    }

    #[test]
    fn tick_skips_workspaces_clone_when_rev_unchanged() {
        use std::cell::Cell;

        struct RevPort {
            inner: FakeClient,
            rev: Rc<Cell<u64>>,
            reads: Rc<Cell<usize>>,
            history_rev: Rc<Cell<u64>>,
            history_reads: Rc<Cell<usize>>,
        }
        impl ClientPort for RevPort {
            fn dial(&mut self, host: &ClientHost) -> Connection {
                self.inner.dial(host)
            }
            fn hang_up(&mut self, conn: Connection) {
                self.inner.hang_up(conn)
            }
            fn reconnect(&mut self, conn: Connection) {
                self.inner.reconnect(conn)
            }
            fn state(&self, conn: Connection) -> PortState {
                self.inner.state(conn)
            }
            fn workspaces_rev(&self, _conn: Connection) -> Option<u64> {
                Some(self.rev.get())
            }
            fn workspaces(&self, conn: Connection) -> Vec<Workspace> {
                self.reads.set(self.reads.get() + 1);
                self.inner.workspaces(conn)
            }
            fn history_rev(&self, _conn: Connection) -> Option<u64> {
                Some(self.history_rev.get())
            }
            fn history(&self, conn: Connection) -> Vec<String> {
                self.history_reads.set(self.history_reads.get() + 1);
                self.inner.history(conn)
            }
            fn traffic(&self, conn: Connection) -> (u64, u64) {
                self.inner.traffic(conn)
            }
            fn request(&mut self, conn: Connection, request: PortRequest) -> Result<u64, String> {
                self.inner.request(conn, request)
            }
            fn take(&mut self) -> Vec<(Connection, PortEvent)> {
                self.inner.take()
            }
            fn name(&self) -> &'static str {
                "rev-port"
            }
        }

        let shared = Rc::new(RefCell::new(Shared::default()));
        shared.borrow_mut().state = Some(connected(&["regina_echo"]));
        let rev = Rc::new(Cell::new(1));
        let reads = Rc::new(Cell::new(0));
        let history_rev = Rc::new(Cell::new(1));
        let history_reads = Rc::new(Cell::new(0));
        let port = RevPort {
            inner: FakeClient(shared.clone()),
            rev: rev.clone(),
            reads: reads.clone(),
            history_rev: history_rev.clone(),
            history_reads: history_reads.clone(),
        };
        let mut app = crate::core::AppCore::new(Box::new(RealBackend::new(port)));
        let _host = app
            .pair(
                crate::pairing::PairingInfo {
                    address: "127.0.0.1".into(),
                    port: 4433,
                    cert_sha256: "00".repeat(32),
                    token: "tok".into(),
                    name: "rev-host".into(),
                    tcp_address: String::new(),
                    quic: vec![],
                    tcp: vec![],
                    core_id: String::new(),
                },
                false,
            )
            .unwrap();
        app.tick(1.0);
        let after_first = reads.get();
        let history_after_first = history_reads.get();
        assert!(after_first > 0, "first tick must populate last_rows");
        assert!(history_after_first > 0, "first tick must read initial history");

        app.tick(2.0);
        app.tick(3.0);
        app.tick(4.0);
        assert_eq!(reads.get(), after_first, "unchanged workspaces_rev must skip workspaces() in tick");
        assert_eq!(history_reads.get(), history_after_first, "unchanged history_rev must skip history() in tick");

        rev.set(2);
        history_rev.set(2);
        app.tick(5.0);
        assert!(reads.get() > after_first, "new workspaces_rev must refresh last_rows");
        assert!(history_reads.get() > history_after_first, "new history_rev must refresh history");
    }
}
