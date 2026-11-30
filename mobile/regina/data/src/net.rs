//! The network, as the view sees it: paired hosts kept in the platform's
//! secret store, one regina-client connection each (QUIC, the TLS-over-TCP
//! fallback, reconnecting by itself), their workspaces and sessions, and live
//! terminals drawn through libghostty-vt (regina-vt).
//!
//! The connections run on regina-client's threads. When something changes
//! there, the network announces an Exact topic from that thread
//! (`Native::changed`): `regina.net` for hosts and lists, `regina.screen`
//! for terminal output. The resources that watch it (`reginaNet`,
//! `reginaScreen`) are asked again and answer from what has arrived. Nothing
//! here blocks the view: pairing and every request that waits for the core
//! run on worker threads (regina_client::port).
//!
//! Shapes are net.contract's; sources and their arguments are listed there.

use crate::shapes::{ContractValue, NetHost, NetReply, NetSession, NetState, NetWorkspace, Screen};
use exact_runner::{Answer, DataError, Native, Store, Value};
use regina_client::port::{ConnId, Network, PortEvent, Request, Wake};
use regina_client::{ConnectionState, Host, Remote, Status, TermEvent, Transport, pairing};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The secret that holds the paired hosts (tokens included), as JSON.
pub const HOSTS_SECRET: &str = "regina.hosts";
pub const TOPIC_NET: &str = "regina.net";
pub const TOPIC_SCREEN: &str = "regina.screen";
/// Every source this module answers.
pub const SOURCES: &[&str] = &[
    "reginaNet",
    "reginaScreen",
    "reginaPair",
    "reginaAddHost",
    "reginaForget",
    "reginaReconnect",
    "reginaInput",
    "reginaKeys",
    "reginaResize",
    "reginaCreate",
    "reginaClose",
    "reginaRename",
];

/// A session id: `<host id>~<terminal address>`.
pub fn session_id(host: &str, address: &str) -> String {
    format!("{host}~{address}")
}

pub fn split_id(id: &str) -> Option<(&str, &str)> {
    id.split_once('~').filter(|(h, a)| !h.is_empty() && !a.is_empty())
}

/// A host's stable id: its core id once known, else its address.
pub fn host_id(host: &Host) -> String {
    host.core_id.clone().filter(|id| !id.is_empty()).unwrap_or_else(|| host.address.clone())
}

struct Paired {
    id: String,
    host: Host,
    conn: ConnId,
}

/// One live terminal on screen.
struct Live {
    vt: regina_vt::Terminal,
    cols: u16,
    rows: u16,
    attach: Option<u64>,
    attached: bool,
    closed: Option<String>,
    echo: bool,
    ack: u64,
}

#[derive(Default)]
struct Pairing {
    /// "", "pairing", "paired".
    state: String,
    error: String,
    done: Vec<Host>,
}

pub struct Net {
    network: Network,
    native: Native,
    hosts: Vec<Paired>,
    /// The secret store was read (it is read once, at the first answer).
    loaded: bool,
    /// Hosts changed: written to the secret store at the next answer.
    dirty: bool,
    live: HashMap<String, Live>,
    pairing: Arc<Mutex<Pairing>>,
}

impl Net {
    pub fn new(native: Native) -> Net {
        let network = Network::default();
        let announce = native.clone();
        network.set_waker(move |kind| {
            announce.changed(match kind {
                Wake::Topology => TOPIC_NET,
                Wake::Terminal => TOPIC_SCREEN,
            })
        });
        Net { network, native, hosts: Vec::new(), loaded: false, dirty: false, live: HashMap::new(), pairing: Arc::default() }
    }

    pub fn grants() -> String {
        format!("secret.keep {HOSTS_SECRET}")
    }

    fn load(&mut self, store: &Store) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let saved: Vec<Host> = store.get(HOSTS_SECRET).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        for host in saved {
            self.add(host);
        }
        self.dirty = false;
    }

    fn save(&mut self, store: &mut Store) {
        if !self.dirty {
            return;
        }
        let hosts: Vec<&Host> = self.hosts.iter().map(|p| &p.host).collect();
        if let Ok(json) = serde_json::to_string(&hosts) {
            if store.set(HOSTS_SECRET, &json).is_ok() {
                self.dirty = false;
            }
        }
    }

    /// Adds (or replaces) a host and dials it.
    fn add(&mut self, host: Host) -> String {
        let id = host_id(&host);
        if let Some(at) = self.hosts.iter().position(|p| p.id == id) {
            let old = self.hosts.remove(at);
            self.network.hang_up(old.conn);
        }
        let conn = self.network.dial(host.clone());
        self.hosts.push(Paired { id: id.clone(), host, conn });
        self.dirty = true;
        id
    }

    fn paired(&self, id: &str) -> Result<&Paired, DataError> {
        self.hosts.iter().find(|p| p.id == id).ok_or_else(|| DataError::Unavailable(format!("no paired host {id}")))
    }

    /// Takes in what the network gathered: terminal output into the screens,
    /// finished pairings into the host list.
    fn pump(&mut self) {
        let done = std::mem::take(&mut self.pairing.lock().unwrap().done);
        for host in done {
            self.add(host);
        }
        for (conn, event) in self.network.drain() {
            let Some(host) = self.hosts.iter().find(|p| p.conn == conn).map(|p| p.id.clone()) else { continue };
            match event {
                PortEvent::Term { terminal, event } => {
                    let Some(live) = self.live.get_mut(&session_id(&host, &terminal)) else { continue };
                    match event {
                        TermEvent::Output(bytes) => live.vt.write(&bytes),
                        // A fresh first paint follows: start from a clean screen.
                        TermEvent::Resumed => {
                            if let Ok(vt) = regina_vt::Terminal::new(live.cols, live.rows) {
                                live.vt = vt;
                            }
                        }
                        TermEvent::PtyState { echo, ack_seq, .. } => {
                            live.echo = echo;
                            live.ack = ack_seq;
                        }
                        TermEvent::Closed { reason, .. } => {
                            live.closed = Some(reason);
                            live.attached = false;
                        }
                        // History is drawn by the terminal canvas's scrollback; the
                        // text-run screen shows the live grid only.
                        _ => {}
                    }
                }
                PortEvent::Reply { request, result } => {
                    for live in self.live.values_mut().filter(|l| l.attach == Some(request)) {
                        live.attach = None;
                        match &result {
                            Ok(_) => live.attached = true,
                            Err(e) => live.closed = Some(e.message.clone()),
                        }
                    }
                }
                PortEvent::State(ConnectionState::Connected { .. }) => {
                    // After a reconnect the client resumes attachments itself.
                }
                _ => {}
            }
        }
    }

    fn state(&self) -> NetState {
        let p = self.pairing.lock().unwrap();
        NetState {
            hosts: self.hosts.iter().map(|h| self.host_value(h)).collect(),
            pairing: p.state.clone(),
            pairing_error: p.error.clone(),
        }
    }

    fn host_value(&self, p: &Paired) -> NetHost {
        let client = self.network.client(p.conn);
        let state = client.as_ref().map(|c| c.state()).unwrap_or(ConnectionState::Disconnected);
        let (word, transport, detail, version, echo, rtt) = match &state {
            ConnectionState::Idle => ("idle", "", String::new(), String::new(), false, 0.0),
            ConnectionState::Connecting { transport, attempt } => {
                ("connecting", tname(*transport), format!("attempt {attempt}"), String::new(), false, 0.0)
            }
            ConnectionState::Connected { transport, features, rtt_ms } => (
                "connected",
                tname(*transport),
                String::new(),
                features.version.clone(),
                features.regina_echo,
                rtt_ms.map_or(0.0, f64::from),
            ),
            ConnectionState::Backoff { retry_in_ms, error, .. } => {
                ("reconnecting", "", format!("{} (again in {} s)", error.message, retry_in_ms.div_ceil(1000)), String::new(), false, 0.0)
            }
            ConnectionState::Failed { error } => ("failed", "", error.message.clone(), String::new(), false, 0.0),
            ConnectionState::Disconnected => ("disconnected", "", String::new(), String::new(), false, 0.0),
        };
        let now = regina_client::pairing::now_secs() as f64 * 1000.0;
        let workspaces = client
            .map(|c| c.workspaces())
            .unwrap_or_default()
            .into_iter()
            .map(|w| NetWorkspace {
                id: w.id,
                name: w.name,
                folder: w.folder,
                sessions: w
                    .sessions
                    .into_iter()
                    .map(|t| NetSession {
                        id: session_id(&p.id, &t.address),
                        host: p.id.clone(),
                        program: t.foreground.clone().unwrap_or_default(),
                        status: status_word(t.status).into(),
                        message: t.status_message.clone().unwrap_or_default(),
                        activity_ms: (t.last_activity_ms as f64).min(now),
                        cols: f64::from(t.cols),
                        rows: f64::from(t.rows),
                        address: t.address,
                        name: t.name,
                        title: t.title,
                        cwd: t.foreground_cwd.unwrap_or(t.cwd),
                    })
                    .collect(),
            })
            .collect();
        NetHost {
            id: p.id.clone(),
            name: p.host.name.clone(),
            address: p.host.address.clone(),
            state: word.into(),
            transport: transport.into(),
            detail,
            version,
            echo,
            rtt_ms: rtt,
            workspaces,
        }
    }

    fn screen(&mut self, id: &str, cols: u16, rows: u16) -> Result<Screen, DataError> {
        let (host, address) = split_id(id).ok_or_else(|| DataError::BadArguments("reginaScreen".into()))?;
        let conn = self.paired(host)?.conn;
        let live = match self.live.entry(id.to_string()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let vt = regina_vt::Terminal::new(cols, rows).map_err(|e| DataError::Unavailable(format!("libghostty-vt: {e}")))?;
                e.insert(Live { vt, cols, rows, attach: None, attached: false, closed: None, echo: false, ack: 0 })
            }
        };
        if !live.attached && live.attach.is_none() && live.closed.is_none() {
            let r = Request::Attach { terminal: address.to_string(), cols, rows, history: 1000 };
            live.attach = self.network.request(conn, r).ok();
        } else if live.attached && (live.cols, live.rows) != (cols, rows) {
            let r = Request::Resize { terminal: address.to_string(), cols, rows };
            if self.network.request(conn, r).is_ok() {
                if let Ok(vt) = regina_vt::Terminal::new(cols, rows) {
                    // The core repaints for the new size; start the grid over.
                    live.vt = vt;
                    live.cols = cols;
                    live.rows = rows;
                }
            }
        }
        let grid = live.vt.snapshot().map_err(|e| DataError::Unavailable(format!("libghostty-vt: {e}")))?;
        let engine = match &live.closed {
            Some(why) => format!("ended: {why}"),
            None if live.attached => "libghostty-vt".to_string(),
            None => "attaching".to_string(),
        };
        Ok(crate::grid_screen(&grid, &engine))
    }

    fn reply(ok: bool, value: f64, message: impl Into<String>) -> Value {
        NetReply { ok, value, message: message.into() }.to_value()
    }

    fn request(&self, id: &str, request: impl FnOnce(String) -> Request) -> Value {
        let Some((host, address)) = split_id(id) else { return Net::reply(false, 0.0, "not a session id") };
        let Ok(p) = self.paired(host) else { return Net::reply(false, 0.0, "that host is not paired") };
        match self.network.request(p.conn, request(address.to_string())) {
            Ok(n) => Net::reply(true, n as f64, ""),
            Err(e) => Net::reply(false, 0.0, e.message),
        }
    }

    /// Answers one of [`SOURCES`].
    pub fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        self.load(store);
        self.pump();
        let bad = || DataError::BadArguments(source.into());
        let s = |i: usize| args.get(i).and_then(Value::as_str).map(str::to_owned).ok_or_else(bad);
        let n = |i: usize| {
            args.get(i).and_then(Value::as_number).filter(|n| n.fract() == 0.0 && (1.0..=1000.0).contains(n)).map(|n| n as u16).ok_or_else(bad)
        };
        let value = match source {
            "reginaNet" => {
                store.observe_topic(TOPIC_NET);
                self.state().to_value()
            }
            "reginaScreen" => {
                store.observe_topic(TOPIC_SCREEN);
                self.screen(&s(0)?, n(1)?, n(2)?)?.to_value()
            }
            "reginaPair" => {
                let (uri, device) = (s(0)?, s(1)?);
                match pairing::parse(&uri) {
                    Err(e) => Net::reply(false, 0.0, e.message),
                    Ok(code) => {
                        let name = code.name.clone();
                        {
                            let mut p = self.pairing.lock().unwrap();
                            p.state = "pairing".into();
                            p.error.clear();
                        }
                        let (slot, announce) = (self.pairing.clone(), self.native.clone());
                        std::thread::spawn(move || {
                            let result = pairing::redeem(&code, &device, Duration::from_secs(8));
                            let mut p = slot.lock().unwrap();
                            match result {
                                Ok(host) => {
                                    p.state = "paired".into();
                                    p.done.push(host);
                                }
                                Err(e) => {
                                    p.state = String::new();
                                    p.error = e.message;
                                }
                            }
                            drop(p);
                            announce.changed(TOPIC_NET);
                        });
                        Net::reply(true, 0.0, name)
                    }
                }
            }
            "reginaAddHost" => {
                let (name, address, tcp, pin, token) = (s(0)?, s(1)?, s(2)?, s(3)?, s(4)?);
                if regina_wire_pin_ok(&pin) && !address.is_empty() && !token.is_empty() {
                    let host = Host {
                        name,
                        address,
                        tcp_address: Some(tcp).filter(|t| !t.is_empty()),
                        cert_pin: pin.to_ascii_lowercase(),
                        token,
                        core_id: None,
                    };
                    let id = self.add(host);
                    Net::reply(true, 0.0, id)
                } else {
                    Net::reply(false, 0.0, "an address, a 64-character certificate fingerprint and a token are needed")
                }
            }
            "reginaForget" => {
                let id = s(0)?;
                match self.hosts.iter().position(|p| p.id == id) {
                    Some(at) => {
                        let p = self.hosts.remove(at);
                        self.network.hang_up(p.conn);
                        self.live.retain(|k, _| !k.starts_with(&format!("{id}~")));
                        self.dirty = true;
                        Net::reply(true, 0.0, "")
                    }
                    None => Net::reply(false, 0.0, "that host is not paired"),
                }
            }
            "reginaReconnect" => {
                let id = s(0)?;
                match self.paired(&id).ok().and_then(|p| self.network.client(p.conn)) {
                    Some(c) => {
                        c.reconnect();
                        Net::reply(true, 0.0, "")
                    }
                    None => Net::reply(false, 0.0, "that host is not paired"),
                }
            }
            "reginaInput" => {
                let (id, text) = (s(0)?, s(1)?);
                self.request(&id, |terminal| Request::Input { terminal, bytes: text.into_bytes() })
            }
            "reginaKeys" => {
                let id = s(0)?;
                let bytes: Vec<u8> = match args.get(1) {
                    Some(Value::List(items)) => items
                        .iter()
                        .map(|v| v.as_number().filter(|n| (0.0..=255.0).contains(n)).map(|n| n as u8).ok_or_else(bad))
                        .collect::<Result<_, _>>()?,
                    _ => return Err(bad()),
                };
                self.request(&id, |terminal| Request::Input { terminal, bytes })
            }
            "reginaResize" => {
                let (id, cols, rows) = (s(0)?, n(1)?, n(2)?);
                self.request(&id, |terminal| Request::Resize { terminal, cols, rows })
            }
            "reginaCreate" => {
                let (host, workspace) = (s(0)?, s(1)?);
                let p = self.paired(&host)?;
                let w = self.network.workspaces(p.conn).into_iter().find(|w| w.id == workspace);
                let (cwd, space) = match &w {
                    Some(w) if w.id.starts_with("dir:") => (Some(w.folder.clone()), None),
                    Some(w) => (Some(w.folder.clone()).filter(|f| !f.is_empty()), Some(w.id.clone())),
                    None => (None, None),
                };
                match self.network.request(p.conn, Request::Create { cwd, space, cols: 80, rows: 24 }) {
                    Ok(n) => Net::reply(true, n as f64, ""),
                    Err(e) => Net::reply(false, 0.0, e.message),
                }
            }
            "reginaClose" => {
                let id = s(0)?;
                self.request(&id, |terminal| Request::Close { terminal })
            }
            "reginaRename" => {
                let (id, name) = (s(0)?, s(1)?);
                self.request(&id, |terminal| Request::Rename { terminal, name })
            }
            _ => return Err(DataError::UnknownSource(source.into())),
        };
        self.save(store);
        Ok(Answer::Now(value))
    }

    /// The ack and echo state the core last reported for a session (echo prediction).
    pub fn echo_state(&self, id: &str) -> Option<(bool, u64)> {
        self.live.get(id).map(|l| (l.echo, l.ack))
    }
}

fn regina_wire_pin_ok(pin: &str) -> bool {
    pin.len() == 64 && pin.chars().all(|c| c.is_ascii_hexdigit())
}

fn tname(t: Transport) -> &'static str {
    match t {
        Transport::Quic => "quic",
        Transport::TcpTls => "tcp",
    }
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::None => "",
        Status::Idle => "idle",
        Status::Working => "working",
        Status::Blocked => "blocked",
        Status::Done => "done",
        Status::Error => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_keep_addresses_with_slashes() {
        let id = session_id("c0ffee", "rohan/t7");
        assert_eq!(split_id(&id), Some(("c0ffee", "rohan/t7")));
        assert_eq!(split_id("nohost"), None);
        assert_eq!(split_id("~t1"), None);
        assert_eq!(split_id("h~"), None);
    }

    #[test]
    fn a_host_is_known_by_its_core_once_paired() {
        let mut h = Host {
            name: "box".into(),
            address: "100.64.0.7:4433".into(),
            tcp_address: None,
            cert_pin: "ab".repeat(32),
            token: "t".into(),
            core_id: None,
        };
        assert_eq!(host_id(&h), "100.64.0.7:4433");
        h.core_id = Some("c0ffee".into());
        assert_eq!(host_id(&h), "c0ffee");
        assert!(regina_wire_pin_ok(&"ab".repeat(32)));
        assert!(!regina_wire_pin_ok("ab"));
    }
}
