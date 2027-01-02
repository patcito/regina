//! A polled front for an app's UI loop: many hosts, numbered requests whose
//! outcome comes back as an event, attach streams and connection changes
//! drained in one call, and a wake-up when something is waiting.
//!
//! The UI thread never blocks here: requests that wait for the core (attach,
//! create, close, rename, complete) run on worker threads of the network,
//! and each attachment's stream is pumped by a thread of its own.
//!
//! The workers are lanes, so a slow request never holds up an attach: a click
//! on a terminal used to wait behind every `machine.exec` the sidebar's git
//! had queued (six local `git rev-parse` runs put an attach at 550 ms instead
//! of 15 ms; on a machine that answers in 300 ms, 2.3 s). Attaches run on a
//! thread each (the latest one asked for a terminal wins), `machine.exec` on a
//! lane of its own, and everything else in order on the main worker. This is
//! what the Exact data crate binds to (mobile/regina/data/src/wire.rs), and
//! what the app state's `ClientPort` seam maps onto one to one.

use crate::client::{Attached, Client, Options};
use crate::types::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

pub type ConnId = u64;

/// How long a [`Request::Rpc`] waits for the core: adding a machine may copy `rgn` there.
const RPC_TIMEOUT: Duration = Duration::from_secs(180);

/// What the UI asks of one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Attach {
        terminal: String,
        cols: u16,
        rows: u16,
        history: u32,
    },
    Detach {
        terminal: String,
    },
    /// Answered at once with its input sequence number (0 when unsequenced).
    Input {
        terminal: String,
        bytes: Vec<u8>,
    },
    /// Terminal-generated replies (not typing).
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
    /// How the app shows the terminal now (`frame::VIEW_*`, COMPAT W7a).
    View {
        terminal: String,
        state: u8,
    },
    /// A shell in `cwd`, in the desktop workspace `space` if any, on the
    /// machine `on` if one is named (`terminal.run`'s `on`).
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
    Complete {
        terminal: String,
        word: String,
    },
    /// A call the network has no typed request for (`machine.list`, `machine.add`):
    /// `params` is JSON text, the answer the core's result as JSON text. It waits as long as
    /// an install over ssh may take.
    Rpc {
        method: String,
        params: String,
    },
    /// Reads a core document; answered with `{"value":..,"version":n}` as JSON text.
    /// `on` is the machine whose document it is (`doc.get`'s `on`); None: the core's.
    DocGet {
        name: String,
        on: Option<String>,
    },
    /// Writes it against `version`; answered `{"version":n}`, or `{"conflict":true,"value":..,"version":n}`
    /// with what the core holds when someone wrote first. `value` is JSON text.
    DocSet {
        name: String,
        version: u64,
        value: String,
        on: Option<String>,
    },
    /// `machine.exec` (typed): answered with [`crate::exec::ExecOutput::to_json_text`], its
    /// output decoded on the worker thread. It waits for the run's own timeout and a little more.
    Exec(crate::exec::ExecCall),
}

/// What happened, per connection, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum PortEvent {
    State(ConnectionState),
    /// The terminal list or the workspaces changed: read them again.
    Topology {
        workspaces: Vec<Workspace>,
    },
    /// A core event as it came (status, title, finished, ...).
    Core {
        kind: String,
        terminal: Option<String>,
        data: serde_json::Value,
    },
    /// An attachment's stream.
    Term {
        terminal: String,
        event: TermEvent,
    },
    /// A request's outcome: a created terminal's address, a completion as
    /// JSON, or empty.
    Reply {
        request: u64,
        result: std::result::Result<String, Error>,
    },
}

/// What kind of event is waiting, for a UI that refreshes them apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wake {
    /// A connection's state, its lists, a reply.
    Topology,
    /// An attachment's stream (connection and terminal id so a UI can ignore
    /// background warm-attached terminals when deciding whether to wake).
    Terminal { conn: ConnId, terminal: String },
}

type Waker = Arc<dyn Fn(Wake) + Send + Sync>;

struct Conn {
    client: Arc<Client>,
    attachments: HashMap<String, (Arc<Attached>, Arc<AtomicBool>)>,
    /// The latest attach asked for each terminal: an older one that completes
    /// after it (attaches run side by side) is dropped, not installed.
    wanted: HashMap<String, u64>,
    /// How the app shows each terminal (VIEW, COMPAT W7a), the latest: one said
    /// while its attach is still on its way is applied once it lands.
    views: HashMap<String, u8>,
}

struct Shared {
    events: Mutex<Vec<(ConnId, PortEvent)>>,
    /// Terminal output bytes waiting in `events`; past [`MAX_QUEUED_OUTPUT`]
    /// the attachments stop taking from their streams until a drain.
    queued: Mutex<usize>,
    room: Condvar,
    waker: Mutex<Option<Waker>>,
}

/// Terminal output held for a UI that is not draining (in the background,
/// or busy). An attachment takes no more while past it, so it gives the core
/// no more credit: the core holds the rest and repaints a viewer that fell
/// far behind (wire.rs MAX_PENDING) instead of the phone buffering without end.
pub const MAX_QUEUED_OUTPUT: usize = 2 << 20;
/// Other events held without a drain: the oldest core events go first.
pub const MAX_QUEUED_EVENTS: usize = 4096;

impl Shared {
    fn push(&self, conn: ConnId, event: PortEvent) {
        {
            let mut events = self.events.lock().unwrap();
            // Only the latest state and the latest lists of a connection matter.
            match &event {
                PortEvent::State(_) => events.retain(|(c, e)| *c != conn || !matches!(e, PortEvent::State(_))),
                PortEvent::Topology { .. } => {
                    events.retain(|(c, e)| *c != conn || !matches!(e, PortEvent::Topology { .. }))
                }
                _ => {}
            }
            if events.len() >= MAX_QUEUED_EVENTS
                && let Some(at) = events.iter().position(|(_, e)| matches!(e, PortEvent::Core { .. }))
            {
                events.remove(at);
            }
            events.push((conn, event));
        }
        self.wake(Wake::Topology);
    }

    fn wake(&self, kind: Wake) {
        let waker = self.waker.lock().unwrap().clone();
        if let Some(w) = waker {
            w(kind);
        }
    }
}

enum Job {
    Run(Box<dyn FnOnce() + Send>),
}

/// Every connection of the app.
pub struct Network {
    shared: Arc<Shared>,
    conns: Arc<Mutex<HashMap<ConnId, Conn>>>,
    next_request: AtomicU64,
    jobs: mpsc::Sender<Job>,
    /// `machine.exec` (the sidebar's git, the worktree dialogs): a lane of its own.
    exec_jobs: mpsc::Sender<Job>,
    forwards: Arc<crate::forward::ForwardManager>,
    options: Options,
}

/// A worker thread running jobs in the order they come.
fn lane(name: &str) -> mpsc::Sender<Job> {
    let (jobs, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while let Ok(Job::Run(job)) = rx.recv() {
                job();
            }
        })
        .expect("spawn a request worker");
    jobs
}

impl Default for Network {
    fn default() -> Self {
        Network::new(Options::default())
    }
}

impl Network {
    pub fn new(options: Options) -> Network {
        let jobs = lane("regina-requests");
        let exec_jobs = lane("regina-exec");
        Network {
            shared: Arc::new(Shared {
                events: Mutex::new(Vec::new()),
                queued: Mutex::new(0),
                room: Condvar::new(),
                waker: Mutex::new(None),
            }),
            conns: Arc::default(),
            next_request: AtomicU64::new(1),
            jobs,
            exec_jobs,
            forwards: Arc::new(crate::forward::ForwardManager::new()),
            options,
        }
    }

    /// Creates a network wired with an optional userspace mesh dialer.
    pub fn with_mesh(mut options: Options, mesh: Arc<dyn crate::mesh::MeshDialer>) -> Network {
        options.mesh = Some(mesh);
        Network::new(options)
    }

    /// Updates the mesh dialer used for subsequent connections.
    pub fn set_mesh(&mut self, mesh: Option<Arc<dyn crate::mesh::MeshDialer>>) {
        self.options.mesh = mesh;
    }

    /// Called (from a network thread) whenever events are waiting.
    pub fn set_waker(&self, waker: impl Fn(Wake) + Send + Sync + 'static) {
        *self.shared.waker.lock().unwrap() = Some(Arc::new(waker));
    }

    /// Starts a connection; its events follow.
    pub fn dial(&self, host: Host) -> ConnId {
        // Unique in the process, not only in this network: a terminal's session is tagged with the
        // connection it is attached on, and a tag a second network gave out again would pass for it.
        static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
        crate::logcat::info(&format!("network: dial connection {id} to {}", host.name));
        let client = Arc::new(Client::connect(host, self.options.clone()));
        let shared = self.shared.clone();
        let weak = Arc::downgrade(&client);
        client.set_listener(Box::new(move |event| match event {
            Event::State(s) => shared.push(id, PortEvent::State(s.clone())),
            Event::Terminals | Event::Workspaces => {
                if let Some(c) = weak.upgrade() {
                    shared.push(id, PortEvent::Topology { workspaces: c.workspaces() });
                }
            }
            Event::Core { kind, terminal, data } => {
                shared.push(id, PortEvent::Core { kind: kind.clone(), terminal: terminal.clone(), data: data.clone() })
            }
            // A dial attempt: the connection log reads it from `history()`.
            Event::Dial { .. } => {}
        }));
        self.conns.lock().unwrap().insert(id, Conn { client, attachments: HashMap::new(), wanted: HashMap::new(), views: HashMap::new() });
        id
    }

    pub fn hang_up(&self, conn: ConnId) {
        self.forwards.drop_target(&conn.to_string());
        let gone = self.conns.lock().unwrap().remove(&conn);
        if let Some(c) = gone {
            for (_, (_, stop)) in c.attachments {
                stop.store(true, Ordering::Relaxed);
            }
            c.client.disconnect();
            crate::logcat::info(&format!("network: hang up connection {conn}"));
            // The client's own thread ends when the last handle goes. Dropping it
            // waits for that thread: on a thread of its own, so a connection that
            // is slow to end never holds up the requests of the others (a host
            // paired again right after it was removed among them).
            let client = c.client;
            let _ = std::thread::Builder::new().name("regina-hangup".into()).spawn(move || {
                let started = std::time::Instant::now();
                drop(client);
                crate::logcat::info(&format!(
                    "network: connection {conn} torn down in {} ms",
                    started.elapsed().as_millis()
                ));
            });
        }
    }

    pub fn client(&self, conn: ConnId) -> Option<Arc<Client>> {
        self.conns.lock().unwrap().get(&conn).map(|c| c.client.clone())
    }

    /// Ensures a loopback-only (`127.0.0.1`) forward exists to `remote_port` on `conn`.
    pub fn forward_localhost(
        &self,
        conn: ConnId,
        remote_port: u16,
        remote_host: Option<&str>,
    ) -> std::result::Result<crate::forward::Forwarded, crate::forward::ForwardError> {
        let client = self
            .client(conn)
            .ok_or_else(|| crate::forward::ForwardError::TunnelFailed("host is not connected".into()))?;
        let key = crate::forward::ForwardKey {
            target: conn.to_string(),
            remote_port,
            remote_host: remote_host.map(str::to_string),
        };
        let opener = Arc::new(ClientOpener(client));
        self.forwards.ensure_forward(key, opener)
    }

    pub fn state(&self, conn: ConnId) -> Option<ConnectionState> {
        self.client(conn).map(|c| c.state())
    }

    pub fn workspaces(&self, conn: ConnId) -> Vec<Workspace> {
        self.client(conn).map(|c| c.workspaces()).unwrap_or_default()
    }

    pub fn workspaces_rev(&self, conn: ConnId) -> u64 {
        self.client(conn).map(|c| c.workspaces_rev()).unwrap_or(0)
    }

    pub fn history_rev(&self, conn: ConnId) -> u64 {
        self.client(conn).map(|c| c.history_rev()).unwrap_or(0)
    }

    /// What happened since the last call.
    pub fn drain(&self) -> Vec<(ConnId, PortEvent)> {
        let mut events = self.shared.events.lock().unwrap();
        let drained = std::mem::take(&mut *events);
        *self.shared.queued.lock().unwrap() = 0;
        drop(events);
        self.shared.room.notify_all();
        drained
    }

    fn attachment(&self, conn: ConnId, terminal: &str) -> Result<Arc<Attached>> {
        let conns = self.conns.lock().unwrap();
        let c = conns.get(&conn).ok_or_else(|| Error::new(ErrorKind::NotConnected, "no such connection"))?;
        c.attachments
            .get(terminal)
            .map(|(a, _)| a.clone())
            .ok_or_else(|| Error::new(ErrorKind::NotConnected, format!("{terminal} is not attached")))
    }

    /// Sends a request; answers its number. Input, resize and focus act at
    /// once (an `Input`'s number is its input sequence); the rest answer
    /// with a [`PortEvent::Reply`] carrying the same number.
    pub fn request(&self, conn: ConnId, request: Request) -> Result<u64> {
        let client = self.client(conn).ok_or_else(|| Error::new(ErrorKind::NotConnected, "no such connection"))?;
        match request {
            Request::Input { terminal, bytes } => return self.attachment(conn, &terminal)?.send_input(&bytes),
            Request::Automatic { terminal, bytes } => {
                self.attachment(conn, &terminal)?.send_automatic(&bytes)?;
                return Ok(0);
            }
            Request::Resize { terminal, cols, rows } => {
                self.attachment(conn, &terminal)?.resize(cols, rows)?;
                return Ok(0);
            }
            Request::Focus { terminal, focused } => {
                self.attachment(conn, &terminal)?.focus(focused)?;
                return Ok(0);
            }
            Request::View { terminal, state } => {
                if let Some(c) = self.conns.lock().unwrap().get_mut(&conn) {
                    c.views.insert(terminal.clone(), state);
                }
                // Not attached yet: the attach applies it when it lands.
                if let Ok(a) = self.attachment(conn, &terminal) {
                    a.view(state)?;
                }
                return Ok(0);
            }
            Request::Detach { terminal } => {
                let gone = self.conns.lock().unwrap().get_mut(&conn).and_then(|c| {
                    c.wanted.remove(&terminal);
                    c.views.remove(&terminal);
                    c.attachments.remove(&terminal)
                });
                if let Some((a, stop)) = gone {
                    stop.store(true, Ordering::Relaxed);
                    a.detach();
                }
                return Ok(0);
            }
            _ => {}
        }
        let number = self.next_request.fetch_add(1, Ordering::Relaxed);
        let shared = self.shared.clone();
        let conns = self.conns.clone();
        let reply = move |result: Result<String>| shared.push(conn, PortEvent::Reply { request: number, result });
        let job: Box<dyn FnOnce() + Send> = match request {
            Request::Attach { terminal, cols, rows, history } => {
                let shared = self.shared.clone();
                if let Some(c) = self.conns.lock().unwrap().get_mut(&conn) {
                    c.wanted.insert(terminal.clone(), number);
                }
                let job = move || {
                    let opts = AttachOptions { cols, rows, history, observe: false };
                    match client.attach_terminal(&terminal, opts) {
                        Ok(a) => {
                            let a = Arc::new(a);
                            let stop = Arc::new(AtomicBool::new(false));
                            let mut conns = conns.lock().unwrap();
                            let c = conns.get_mut(&conn);
                            // A later attach of this terminal was asked meanwhile (it is the one kept), or it was
                            // detached, or its connection hung up: this one goes.
                            if !c.as_ref().is_some_and(|c| c.wanted.get(&terminal) == Some(&number)) {
                                drop(conns);
                                a.detach();
                                reply(Ok(String::new()));
                                return;
                            }
                            let view = c.as_ref().and_then(|c| c.views.get(&terminal).copied());
                            let previous = c.and_then(|c| c.attachments.insert(terminal.clone(), (a.clone(), stop.clone())));
                            drop(conns);
                            if let Some(v) = view {
                                let _ = a.view(v);
                            }
                            if let Some((old, old_stop)) = previous {
                                old_stop.store(true, Ordering::Relaxed);
                                old.detach();
                            }
                            pump(shared, conn, terminal, a, stop);
                            reply(Ok(String::new()));
                        }
                        Err(e) => reply(Err(e)),
                    }
                };
                // Its own thread: an attach waits for nothing but its own answer.
                return match std::thread::Builder::new().name("regina-attaching".into()).spawn(job) {
                    Ok(_) => Ok(number),
                    Err(_) => Err(Error::new(ErrorKind::NotConnected, "the network has stopped")),
                };
            }
            Request::Create { cwd, space, tab, cols, rows, on } => Box::new(move || {
                let spec = NewTerminal { argv: Vec::new(), cwd, cols, rows, space, tab, on };
                reply(client.create_terminal(spec));
            }),
            Request::Close { terminal } => {
                Box::new(move || reply(client.close_terminal(&terminal).map(|_| String::new())))
            }
            Request::Rename { terminal, name } => Box::new(move || {
                let r = client.call("terminal.rename", serde_json::json!({"terminal": terminal, "name": name}));
                reply(r.map(|_| String::new()))
            }),
            Request::Rpc { method, params } => Box::new(move || {
                let parsed: serde_json::Value = serde_json::from_str(&params).unwrap_or(serde_json::Value::Null);
                let r = client.call_timeout(&method, parsed, RPC_TIMEOUT);
                reply(r.map(|v| v.to_string()))
            }),
            Request::Exec(call) => {
                let job = Box::new(move || {
                    let r = call.params().map_err(|e| Error::new(ErrorKind::Rpc("invalid_params".into()), e)).and_then(|params| {
                        let secs = u64::from(call.timeout_secs.unwrap_or(60).clamp(1, crate::exec::MAX_TIMEOUT_SECS));
                        let v = client.call_timeout(crate::exec::METHOD, params, Duration::from_secs(secs + 15))?;
                        crate::exec::ExecOutput::from_reply(&v)
                            .map(|o| o.to_json_text())
                            .map_err(|e| Error::new(ErrorKind::Rpc("bad_reply".into()), e))
                    });
                    reply(r)
                });
                // On its own lane: a slow machine's git never holds up the rest.
                self.exec_jobs.send(Job::Run(job)).map_err(|_| Error::new(ErrorKind::NotConnected, "the network has stopped"))?;
                return Ok(number);
            }
            Request::DocGet { name, on } => Box::new(move || {
                let mut params = serde_json::json!({"name": name});
                if let Some(on) = on {
                    params["on"] = on.into();
                }
                let r = client.call("doc.get", params);
                reply(r.map(|v| serde_json::json!({"value": v["value"], "version": v["version"]}).to_string()))
            }),
            Request::DocSet { name, version, value, on } => Box::new(move || {
                let parsed: serde_json::Value = serde_json::from_str(&value).unwrap_or(serde_json::Value::Null);
                let mut params = serde_json::json!({"name": name, "version": version, "value": parsed});
                if let Some(on) = &on {
                    params["on"] = on.as_str().into();
                }
                match client.call("doc.set", params) {
                    Ok(v) => reply(Ok(serde_json::json!({"version": v["version"]}).to_string())),
                    Err(e) if matches!(&e.kind, ErrorKind::Rpc(k) if k == "conflict") => {
                        let mut read = serde_json::json!({"name": name});
                        if let Some(on) = on {
                            read["on"] = on.into();
                        }
                        match client.call("doc.get", read) {
                            Ok(v) => reply(Ok(serde_json::json!({"conflict": true, "value": v["value"], "version": v["version"]}).to_string())),
                            Err(e) => reply(Err(e)),
                        }
                    }
                    Err(e) => reply(Err(e)),
                }
            }),
            Request::Complete { terminal, word } => Box::new(move || {
                let r = client.complete(&terminal, &word).map(|c| {
                    serde_json::json!({
                        "cwd": c.cwd, "shell": c.shell, "dir": c.dir, "truncated": c.truncated,
                        "entries": c.entries.iter().map(|(n, k)| serde_json::json!({"name": n, "kind": k})).collect::<Vec<_>>(),
                    })
                    .to_string()
                });
                reply(r)
            }),
            Request::Input { .. }
            | Request::Automatic { .. }
            | Request::Resize { .. }
            | Request::Focus { .. }
            | Request::View { .. }
            | Request::Detach { .. } => unreachable!("answered above"),
        };
        self.jobs.send(Job::Run(job)).map_err(|_| Error::new(ErrorKind::NotConnected, "the network has stopped"))?;
        Ok(number)
    }
}

/// Moves an attachment's events into the network's queue until it ends.
fn pump(shared: Arc<Shared>, conn: ConnId, terminal: String, a: Arc<Attached>, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new().name("regina-attach".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            // Hold off while the UI has not taken what is waiting: what is not
            // taken here is not credited, so the core stops sending.
            {
                let mut queued = shared.queued.lock().unwrap();
                while *queued >= MAX_QUEUED_OUTPUT && !stop.load(Ordering::Relaxed) {
                    queued = shared.room.wait_timeout(queued, Duration::from_millis(200)).unwrap().0;
                }
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(first) = a.recv_timeout(Duration::from_millis(200)) else { continue };
            // Coalesce what is already waiting into one wake-up.
            let mut batch = vec![first];
            while batch.len() < 256 {
                match a.try_recv() {
                    Some(e) => batch.push(e),
                    None => break,
                }
            }
            let closed = batch.iter().any(|e| matches!(e, TermEvent::Closed { .. }));
            let bytes: usize = batch
                .iter()
                .map(|e| match e {
                    TermEvent::Output(b) => b.len(),
                    TermEvent::History { vt, .. } => vt.len(),
                    _ => 0,
                })
                .sum();
            {
                let mut events = shared.events.lock().unwrap();
                for event in batch {
                    events.push((conn, PortEvent::Term { terminal: terminal.clone(), event }));
                }
                *shared.queued.lock().unwrap() += bytes;
            }
            shared.wake(Wake::Terminal { conn, terminal: terminal.clone() });
            if closed {
                break;
            }
        }
    });
}

struct ClientOpener(Arc<Client>);

impl crate::forward::TunnelOpener for ClientOpener {
    fn open_tunnel(&self, port: u16, host: Option<&str>) -> Result<Box<dyn crate::forward::TunnelStream>> {
        self.0.open_tunnel(port, host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        Shared { events: Mutex::new(Vec::new()), queued: Mutex::new(0), room: Condvar::new(), waker: Mutex::new(None) }
    }

    #[test]
    fn undrained_events_keep_the_latest_state_and_lists_and_stay_bounded() {
        let s = shared();
        for attempt in 0..100 {
            s.push(1, PortEvent::State(ConnectionState::Connecting { attempt, transport: Transport::Quic }));
            s.push(2, PortEvent::State(ConnectionState::Idle));
            s.push(1, PortEvent::Topology { workspaces: Vec::new() });
        }
        {
            let events = s.events.lock().unwrap();
            assert_eq!(events.len(), 3, "one state per connection and one list: {events:?}");
            assert!(events.iter().any(
                |(c, e)| *c == 1 && matches!(e, PortEvent::State(ConnectionState::Connecting { attempt: 99, .. }))
            ));
        }
        for i in 0..(MAX_QUEUED_EVENTS * 2) {
            s.push(1, PortEvent::Core { kind: "status".into(), terminal: None, data: serde_json::json!(i) });
        }
        let events = s.events.lock().unwrap();
        assert!(events.len() <= MAX_QUEUED_EVENTS, "{}", events.len());
        // The newest core event is kept, the state is not dropped for it.
        assert!(
            matches!(&events.last().unwrap().1, PortEvent::Core { data, .. } if *data == serde_json::json!(MAX_QUEUED_EVENTS * 2 - 1))
        );
        assert!(events.iter().any(|(_, e)| matches!(e, PortEvent::State(_))));
    }

    #[test]
    fn unknown_connection_revisions_are_zero() {
        let net = Network::default();
        assert_eq!(net.workspaces_rev(999), 0);
        assert_eq!(net.history_rev(999), 0);
    }

    #[test]
    fn wake_terminal_identifies_connection_and_terminal() {
        let s = shared();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen.clone();
        *s.waker.lock().unwrap() = Some(Arc::new(move |w| seen_clone.lock().unwrap().push(w)));
        s.wake(Wake::Terminal { conn: 7, terminal: "bg-1".into() });
        s.wake(Wake::Topology);
        let got = seen.lock().unwrap();
        assert_eq!(
            *got,
            vec![Wake::Terminal { conn: 7, terminal: "bg-1".into() }, Wake::Topology],
            "waker must receive the terminal identity so invisible terminals can skip screen wakeups"
        );
    }
}
