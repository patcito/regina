//! The real backend: [`RealBackend`] runs the screens' calls against one
//! remote connection per paired host and reports what changed.
//!
//! The network client is reached through ONE seam, [`ClientPort`], whose
//! traits mirror `regina-client`'s public API (Lane A, branch
//! mobile/p1-transport, `mobile/crates/regina-client/src/lib.rs`):
//!
//! | here | regina-client |
//! |---|---|
//! | [`ClientHost`] | `Host` |
//! | [`RemotePort`] | `Remote` (state, workspaces, attach, create/close, call, reconnect, disconnect, history) |
//! | [`AttachPort`] | `Attachment` (try_recv, send_input, resize, detach) |
//! | [`PortState`] | `ConnectionState` |
//! | [`PortTermEvent`] | `TermEvent` (the parts the screens use) |
//!
//! Binding the client is one adapter, `impl ClientPort for` a wrapper that
//! opens `regina_client::Remote`s and maps their records field for field
//! (mobile/README.md, "Binding regina-client"). Until it is linked, the app
//! uses [`UnboundClient`], whose connections fail saying this build has no
//! transport.

use std::collections::BTreeMap;

use crate::backend::{Attached, Backend, BackendError, BackendEvent, DeviceToken, Diagnostics, ServerInfo};
use crate::model::{ConnectionState, HostConfig, HostId, Status, TerminalKey, Transport, Workspace};
use crate::screen::Screen;

/// `regina_client::Host`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientHost {
    pub name: String,
    /// QUIC `host:port`.
    pub address: String,
    /// The pinned TLS-over-TCP `host:port`, when the core listens on one.
    pub tcp_address: Option<String>,
    /// Lowercase hex SHA-256 of the core's certificate.
    pub cert_pin: String,
    pub token: String,
    /// `token` is a pairing code's one-time secret (`Credential::Secret`):
    /// the adapter redeems it (`regina_client::pairing::redeem`) before the
    /// first dial and reports the device token through
    /// [`RemotePort::issued_token`]. Never dial with it as a bearer token.
    pub one_time: bool,
    /// `Host::core_id`: a different core at the address is refused.
    pub core_id: Option<String>,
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
        /// The hello: version line, feature strings, the core's name, its user's home.
        version: String,
        features: Vec<String>,
        core_name: String,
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

/// `regina_client::TermEvent`, the parts the screens use.
#[derive(Clone, Debug, PartialEq)]
pub enum PortTermEvent {
    Output(Vec<u8>),
    PtyState { echo: bool, icanon: bool, ack_seq: u64 },
    Suspended,
    Resumed,
    Closed { reason: String },
}

/// `regina_client::Attachment`.
pub trait AttachPort {
    fn try_recv(&self) -> Option<PortTermEvent>;
    fn send_input(&self, bytes: &[u8]) -> Result<u64, String>;
    fn resize(&self, cols: u16, rows: u16) -> Result<(), String>;
    fn detach(&self);
}

/// `regina_client::Remote`: one paired core, its connection on the client's thread.
pub trait RemotePort {
    fn state(&self) -> PortState;
    /// The workspaces with their terminals, already in the app's model.
    fn workspaces(&self) -> Vec<Workspace>;
    fn attach(&self, terminal: &str, cols: u16, rows: u16) -> Result<Box<dyn AttachPort>, String>;
    /// A login shell in the workspace's folder; answers its terminal id.
    fn create_terminal(&self, workspace: &Workspace) -> Result<String, String>;
    fn close_terminal(&self, terminal: &str) -> Result<(), String>;
    fn rename_terminal(&self, terminal: &str, name: &str) -> Result<(), String>;
    /// The client's event history, newest last, as log lines.
    fn history(&self) -> Vec<String>;
    fn traffic(&self) -> (u64, u64);
    fn reconnect(&self);
    fn disconnect(&self);
    /// The device token the core issued for a [`ClientHost::one_time`]
    /// secret (`pair.redeem`), once it has; the remote dials with it from
    /// then on. The app keeps it in place of the secret.
    fn issued_token(&self) -> Option<String> {
        None
    }
}

/// Opens connections: the one seam to the network client.
pub trait ClientPort {
    fn open(&mut self, host: &ClientHost) -> Box<dyn RemotePort>;
    fn name(&self) -> &'static str;
}

pub const UNBOUND_REASON: &str = "This build has no network transport yet (regina-client is not linked). Turn on Demo Mode in Settings › Developer to try the app.";

/// The client this build links until regina-client is bound.
#[derive(Default)]
pub struct UnboundClient;

struct UnboundRemote;

impl RemotePort for UnboundRemote {
    fn state(&self) -> PortState {
        PortState::Failed { message: UNBOUND_REASON.into() }
    }
    fn workspaces(&self) -> Vec<Workspace> {
        vec![]
    }
    fn attach(&self, _: &str, _: u16, _: u16) -> Result<Box<dyn AttachPort>, String> {
        Err(UNBOUND_REASON.into())
    }
    fn create_terminal(&self, _: &Workspace) -> Result<String, String> {
        Err(UNBOUND_REASON.into())
    }
    fn close_terminal(&self, _: &str) -> Result<(), String> {
        Err(UNBOUND_REASON.into())
    }
    fn rename_terminal(&self, _: &str, _: &str) -> Result<(), String> {
        Err(UNBOUND_REASON.into())
    }
    fn history(&self) -> Vec<String> {
        vec![]
    }
    fn traffic(&self) -> (u64, u64) {
        (0, 0)
    }
    fn reconnect(&self) {}
    fn disconnect(&self) {}
}

impl ClientPort for UnboundClient {
    fn open(&mut self, _host: &ClientHost) -> Box<dyn RemotePort> {
        Box::new(UnboundRemote)
    }
    fn name(&self) -> &'static str {
        "unbound"
    }
}

struct Link {
    remote: Box<dyn RemotePort>,
    state: ConnectionState,
    statuses: BTreeMap<String, Status>,
    attachments: BTreeMap<String, (Box<dyn AttachPort>, bool)>,
    logged: usize,
    last_error: String,
    /// The issued device token was reported (once per link).
    token_reported: bool,
}

pub struct RealBackend<C: ClientPort> {
    client: C,
    links: BTreeMap<HostId, Link>,
    events: Vec<BackendEvent>,
}

fn map_state(s: &PortState) -> ConnectionState {
    match s {
        PortState::Idle | PortState::Disconnected => ConnectionState::Disconnected,
        PortState::Connecting { attempt, .. } if *attempt > 1 => ConnectionState::Reconnecting { attempt: *attempt },
        PortState::Connecting { .. } => ConnectionState::Connecting,
        PortState::Connected { transport, .. } => ConnectionState::Connected { transport: *transport },
        PortState::Backoff { attempt, .. } => ConnectionState::Reconnecting { attempt: *attempt },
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

    fn link(&self, host: &str) -> Result<&Link, BackendError> {
        let l = self.links.get(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        if l.state.is_connected() { Ok(l) } else { Err(BackendError::NotConnected(host.into())) }
    }
}

impl<C: ClientPort> Backend for RealBackend<C> {
    fn connect(&mut self, host: &HostConfig, _now_ms: f64) {
        if let Some(l) = self.links.get(&host.id) {
            l.remote.reconnect();
            return;
        }
        let remote = self.client.open(&ClientHost {
            name: host.name.clone(),
            address: host.endpoint(),
            tcp_address: (!host.tcp_address.is_empty()).then(|| host.tcp_address.clone()),
            cert_pin: host.cert_sha256.clone(),
            token: host.token.clone(),
            one_time: host.one_time,
            core_id: (!host.core_id.is_empty()).then(|| host.core_id.clone()),
        });
        self.links.insert(
            host.id.clone(),
            Link {
                remote,
                state: ConnectionState::Connecting,
                statuses: BTreeMap::new(),
                attachments: BTreeMap::new(),
                logged: 0,
                last_error: String::new(),
                token_reported: false,
            },
        );
        self.events.push(BackendEvent::State { host: host.id.clone(), state: ConnectionState::Connecting });
    }

    fn disconnect(&mut self, host: &str) {
        if let Some(l) = self.links.get_mut(host) {
            l.remote.disconnect();
            for (_, (a, _)) in std::mem::take(&mut l.attachments) {
                a.detach();
            }
            l.state = ConnectionState::Disconnected;
            self.events.push(BackendEvent::State { host: host.into(), state: ConnectionState::Disconnected });
        }
    }

    fn forget(&mut self, host: &str) {
        self.disconnect(host);
        self.links.remove(host);
    }

    fn state(&self, host: &str) -> ConnectionState {
        self.links.get(host).map(|l| l.state.clone()).unwrap_or(ConnectionState::Disconnected)
    }

    fn workspaces(&self, host: &str) -> Vec<Workspace> {
        self.link(host).map(|l| l.remote.workspaces()).unwrap_or_default()
    }

    fn server_info(&self, host: &str) -> Option<ServerInfo> {
        match self.links.get(host)?.remote.state() {
            PortState::Connected { version, features, core_name, home, cert_sha256, .. } => {
                Some(ServerInfo { version, features, machine: core_name, home, cert_sha256 })
            }
            _ => None,
        }
    }

    fn diagnostics(&self, host: &str) -> Diagnostics {
        let Some(l) = self.links.get(host) else { return Diagnostics::default() };
        let (bytes_in, bytes_out) = l.remote.traffic();
        let mut d = Diagnostics { bytes_in, bytes_out, last_error: l.last_error.clone(), ..Default::default() };
        if let PortState::Connected { transport, rtt_ms, fallback_reason, .. } = l.remote.state() {
            d.transport = Some(transport);
            d.rtt_ms = rtt_ms.map(f64::from);
            d.fallback_reason = fallback_reason;
        }
        d.server = self.server_info(host).unwrap_or_default();
        d
    }

    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError> {
        let echo = self.server_info(&key.host).map(|s| s.features.iter().any(|f| f == "regina_echo")).unwrap_or(false);
        let link = self.links.get_mut(&key.host).ok_or_else(|| BackendError::NotConnected(key.host.clone()))?;
        if !link.state.is_connected() {
            return Err(BackendError::NotConnected(key.host.clone()));
        }
        if !link.attachments.contains_key(&key.terminal) {
            let a = link.remote.attach(&key.terminal, cols, rows).map_err(BackendError::Refused)?;
            link.attachments.insert(key.terminal.clone(), (a, echo));
        } else if let Some((a, _)) = link.attachments.get(&key.terminal) {
            a.resize(cols, rows).map_err(BackendError::Refused)?;
        }
        Ok(Attached { key: key.clone(), cols, rows, echo_channel: echo })
    }

    fn detach(&mut self, key: &TerminalKey) {
        if let Some((a, _)) = self.links.get_mut(&key.host).and_then(|l| l.attachments.remove(&key.terminal)) {
            a.detach();
        }
    }

    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], now_ms: f64) -> Result<u64, BackendError> {
        if !self.links.get(&key.host).is_some_and(|l| l.attachments.contains_key(&key.terminal)) {
            self.attach(key, 80, 24)?;
        }
        let _ = now_ms;
        let link = self.link(&key.host)?;
        let (a, _) = link.attachments.get(&key.terminal).ok_or_else(|| BackendError::NotFound(key.terminal.clone()))?;
        a.send_input(bytes).map_err(BackendError::Refused)
    }

    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError> {
        let link = self.link(&key.host)?;
        let (a, _) = link.attachments.get(&key.terminal).ok_or_else(|| BackendError::NotFound(key.terminal.clone()))?;
        a.resize(cols, rows).map_err(BackendError::Refused)
    }

    fn create_terminal(&mut self, host: &str, workspace: &str, _now_ms: f64) -> Result<TerminalKey, BackendError> {
        let link = self.link(host)?;
        let ws = link
            .remote
            .workspaces()
            .into_iter()
            .find(|w| w.id == workspace)
            .ok_or_else(|| BackendError::NotFound(format!("workspace {workspace}")))?;
        let id = link.remote.create_terminal(&ws).map_err(BackendError::Refused)?;
        self.events.push(BackendEvent::Topology { host: host.into() });
        Ok(TerminalKey::new(host, id))
    }

    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError> {
        self.detach(key);
        self.link(&key.host)?.remote.close_terminal(&key.terminal).map_err(BackendError::Refused)?;
        self.events.push(BackendEvent::Topology { host: key.host.clone() });
        Ok(())
    }

    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError> {
        self.link(&key.host)?.remote.rename_terminal(&key.terminal, title).map_err(BackendError::Refused)
    }

    fn screen(&self, _key: &TerminalKey) -> Option<Screen> {
        // A real terminal's screen is the VT engine's (Lane B's canvas over
        // regina-vt), fed by the Output events; styled runs here are the mock's.
        None
    }

    fn poll(&mut self, _now_ms: f64) -> Vec<BackendEvent> {
        for (host, link) in self.links.iter_mut() {
            let port = link.remote.state();
            let state = if link.state == ConnectionState::Disconnected && matches!(port, PortState::Idle) {
                ConnectionState::Disconnected
            } else {
                map_state(&port)
            };
            if let PortState::Failed { message } | PortState::Backoff { message, .. } = &port {
                link.last_error = message.clone();
            }
            if state != link.state {
                link.state = state.clone();
                self.events.push(BackendEvent::State { host: host.clone(), state });
            }
            let history = link.remote.history();
            for line in history.iter().skip(link.logged) {
                self.events.push(BackendEvent::Log { host: host.clone(), line: line.clone() });
            }
            link.logged = history.len();
            if !link.token_reported {
                if let Some(token) = link.remote.issued_token().filter(|t| !t.is_empty()) {
                    link.token_reported = true;
                    self.events.push(BackendEvent::TokenIssued { host: host.clone(), token: DeviceToken(token) });
                }
            }
            if !link.state.is_connected() {
                continue;
            }
            let mut now: BTreeMap<String, Status> = BTreeMap::new();
            for t in link.remote.workspaces().iter().flat_map(|w| w.terminals.iter()) {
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
            }
            if now.keys().ne(link.statuses.keys()) {
                self.events.push(BackendEvent::Topology { host: host.clone() });
            }
            link.statuses = now;
            let mut closed = vec![];
            for (term, (a, _)) in &link.attachments {
                while let Some(e) = a.try_recv() {
                    let key = TerminalKey::new(host.clone(), term.clone());
                    match e {
                        PortTermEvent::Output(bytes) => self.events.push(BackendEvent::Output { key, bytes }),
                        PortTermEvent::PtyState { ack_seq, .. } => {
                            self.events.push(BackendEvent::InputAck { key, seq: ack_seq })
                        }
                        PortTermEvent::Closed { .. } => closed.push(term.clone()),
                        PortTermEvent::Suspended | PortTermEvent::Resumed => {}
                    }
                }
            }
            for term in closed {
                link.attachments.remove(&term);
                self.events.push(BackendEvent::Topology { host: host.clone() });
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
    use crate::model::Terminal;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Shared {
        state: Option<PortState>,
        workspaces: Vec<Workspace>,
        inputs: Vec<Vec<u8>>,
        output: Vec<PortTermEvent>,
        renamed: Vec<(String, String)>,
        opened: Vec<ClientHost>,
        history: Vec<String>,
        issued: Option<String>,
    }

    struct FakeRemote(Rc<RefCell<Shared>>);
    struct FakeAttach(Rc<RefCell<Shared>>);

    impl AttachPort for FakeAttach {
        fn try_recv(&self) -> Option<PortTermEvent> {
            let mut s = self.0.borrow_mut();
            if s.output.is_empty() { None } else { Some(s.output.remove(0)) }
        }
        fn send_input(&self, bytes: &[u8]) -> Result<u64, String> {
            let mut s = self.0.borrow_mut();
            s.inputs.push(bytes.to_vec());
            Ok(s.inputs.len() as u64)
        }
        fn resize(&self, _: u16, _: u16) -> Result<(), String> {
            Ok(())
        }
        fn detach(&self) {}
    }

    impl RemotePort for FakeRemote {
        fn state(&self) -> PortState {
            self.0.borrow().state.clone().unwrap_or(PortState::Connecting { attempt: 1, transport: Transport::Quic })
        }
        fn workspaces(&self) -> Vec<Workspace> {
            self.0.borrow().workspaces.clone()
        }
        fn attach(&self, _: &str, _: u16, _: u16) -> Result<Box<dyn AttachPort>, String> {
            Ok(Box::new(FakeAttach(self.0.clone())))
        }
        fn create_terminal(&self, _: &Workspace) -> Result<String, String> {
            Ok("t9".into())
        }
        fn close_terminal(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn rename_terminal(&self, t: &str, n: &str) -> Result<(), String> {
            self.0.borrow_mut().renamed.push((t.into(), n.into()));
            Ok(())
        }
        fn history(&self) -> Vec<String> {
            self.0.borrow().history.clone()
        }
        fn traffic(&self) -> (u64, u64) {
            (10, 20)
        }
        fn reconnect(&self) {}
        fn disconnect(&self) {
            self.0.borrow_mut().state = Some(PortState::Disconnected);
        }
        fn issued_token(&self) -> Option<String> {
            self.0.borrow().issued.clone()
        }
    }

    struct FakeClient(Rc<RefCell<Shared>>);

    impl ClientPort for FakeClient {
        fn open(&mut self, host: &ClientHost) -> Box<dyn RemotePort> {
            self.0.borrow_mut().opened.push(host.clone());
            Box::new(FakeRemote(self.0.clone()))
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
            status,
            last_activity_ms: 1.0,
            cols: 80,
            rows: 24,
        }
    }

    fn connected(features: &[&str]) -> PortState {
        PortState::Connected {
            transport: Transport::Tcp,
            version: "hc 0.1.19".into(),
            features: features.iter().map(|s| s.to_string()).collect(),
            core_name: "studio".into(),
            home: "/home/a".into(),
            cert_sha256: "ab".repeat(32),
            rtt_ms: Some(40),
            fallback_reason: "udp blocked".into(),
        }
    }

    #[test]
    fn a_remote_becomes_state_workspaces_and_events() {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let mut b = RealBackend::new(FakeClient(shared.clone()));
        b.connect(&host(), 0.0);
        assert_eq!(shared.borrow().opened[0].address, "10.0.0.2:4433");
        assert_eq!(shared.borrow().opened[0].cert_pin, "ab".repeat(32));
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
            s.history = vec!["connected over TCP".into()];
        }
        let events = b.poll(1.0);
        assert!(events.contains(&BackendEvent::State {
            host: "h1".into(),
            state: ConnectionState::Connected { transport: Transport::Tcp }
        }));
        assert!(events.contains(&BackendEvent::Log { host: "h1".into(), line: "connected over TCP".into() }));
        assert_eq!(b.workspaces("h1")[0].terminals.len(), 1);
        let d = b.diagnostics("h1");
        assert_eq!((d.fallback_reason.as_str(), d.rtt_ms, d.bytes_in), ("udp blocked", Some(40.0), 10));
        assert_eq!(b.server_info("h1").unwrap().home, "/home/a");
        let attached = b.attach(&key, 100, 30).unwrap();
        assert!(!attached.echo_channel, "an old core without regina_echo: no prediction");
        assert_eq!(b.send_input(&key, b"ls\r", 2.0).unwrap(), 1);
        shared.borrow_mut().output = vec![
            PortTermEvent::Output(b"hi".to_vec()),
            PortTermEvent::PtyState { echo: true, icanon: true, ack_seq: 1 },
        ];
        shared.borrow_mut().workspaces[0].terminals[0].status = Status::Blocked;
        let events = b.poll(3.0);
        assert!(events.contains(&BackendEvent::Output { key: key.clone(), bytes: b"hi".to_vec() }));
        assert!(events.contains(&BackendEvent::InputAck { key: key.clone(), seq: 1 }));
        assert!(events.contains(&BackendEvent::StatusChanged {
            key: key.clone(),
            from: Status::Running,
            to: Status::Blocked
        }));
        b.rename_terminal(&key, "x").unwrap();
        assert_eq!(shared.borrow().renamed, vec![("t1".into(), "x".into())]);
        assert_eq!(b.create_terminal("h1", "w", 4.0).unwrap(), TerminalKey::new("h1", "t9"));
        // Backoff is a reconnect; a failure keeps its reason for diagnostics.
        shared.borrow_mut().state =
            Some(PortState::Backoff { attempt: 2, retry_in_ms: 500, message: "timeout".into() });
        b.poll(5.0);
        assert_eq!(b.state("h1"), ConnectionState::Reconnecting { attempt: 2 });
        shared.borrow_mut().state = Some(PortState::Failed { message: "certificate mismatch".into() });
        b.poll(6.0);
        assert_eq!(b.state("h1"), ConnectionState::Failed { reason: "certificate mismatch".into() });
        assert!(b.workspaces("h1").is_empty());
        assert_eq!(b.diagnostics("h1").last_error, "certificate mismatch");
    }

    #[test]
    fn a_one_time_secret_goes_to_the_client_as_such_and_its_device_token_comes_back_once() {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let mut b = RealBackend::new(FakeClient(shared.clone()));
        let h = HostConfig { one_time: true, core_id: "c0ffee".into(), token: "secret-s".into(), ..host() };
        b.connect(&h, 0.0);
        {
            let s = shared.borrow();
            let opened = &s.opened[0];
            assert!(opened.one_time, "the adapter must redeem, not dial with the secret");
            assert_eq!((opened.token.as_str(), opened.core_id.as_deref()), ("secret-s", Some("c0ffee")));
        }
        assert!(!b.poll(1.0).iter().any(|e| matches!(e, BackendEvent::TokenIssued { .. })));
        shared.borrow_mut().issued = Some("device-token-1".into());
        let events = b.poll(2.0);
        assert!(
            events.contains(&BackendEvent::TokenIssued {
                host: "h1".into(),
                token: DeviceToken("device-token-1".into())
            })
        );
        assert!(!format!("{events:?}").contains("device-token-1"), "a printed event never shows the token");
        assert!(!b.poll(3.0).iter().any(|e| matches!(e, BackendEvent::TokenIssued { .. })), "reported once");
        // A host paired with a long-lived token names no core and is not redeemed.
        let shared2 = Rc::new(RefCell::new(Shared::default()));
        let mut b2 = RealBackend::new(FakeClient(shared2.clone()));
        b2.connect(&host(), 0.0);
        assert!(!shared2.borrow().opened[0].one_time);
        assert_eq!(shared2.borrow().opened[0].core_id, None);
    }

    #[test]
    fn the_unbound_client_fails_every_dial_saying_why() {
        let mut b = RealBackend::new(UnboundClient);
        b.connect(&host(), 0.0);
        b.poll(1.0);
        assert_eq!(b.state("h1"), ConnectionState::Failed { reason: UNBOUND_REASON.into() });
        assert_eq!(b.kind(), "unbound");
    }
}
