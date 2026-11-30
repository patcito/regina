//! A polled front for an app's UI loop: many hosts, numbered requests whose
//! outcome comes back as an event, attach streams and connection changes
//! drained in one call, and a wake-up when something is waiting.
//!
//! The UI thread never blocks here: requests that wait for the core (attach,
//! create, close, rename, complete) run on a worker thread of the network,
//! and each attachment's stream is pumped by a thread of its own. This is
//! what the Exact data crate binds to (mobile/regina/data/src/net.rs), and
//! what the app state's `ClientPort` seam maps onto one to one.

use crate::client::{Attached, Client, Options};
use crate::types::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

pub type ConnId = u64;

/// What the UI asks of one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Attach { terminal: String, cols: u16, rows: u16, history: u32 },
    Detach { terminal: String },
    /// Answered at once with its input sequence number (0 when unsequenced).
    Input { terminal: String, bytes: Vec<u8> },
    /// Terminal-generated replies (not typing).
    Automatic { terminal: String, bytes: Vec<u8> },
    Resize { terminal: String, cols: u16, rows: u16 },
    Focus { terminal: String, focused: bool },
    /// A shell in `cwd`, in the desktop workspace `space` if any.
    Create { cwd: Option<String>, space: Option<String>, cols: u16, rows: u16 },
    Close { terminal: String },
    Rename { terminal: String, name: String },
    Complete { terminal: String, word: String },
}

/// What happened, per connection, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum PortEvent {
    State(ConnectionState),
    /// The terminal list or the workspaces changed: read them again.
    Topology { workspaces: Vec<Workspace> },
    /// A core event as it came (status, title, finished, ...).
    Core { kind: String, terminal: Option<String>, data: serde_json::Value },
    /// An attachment's stream.
    Term { terminal: String, event: TermEvent },
    /// A request's outcome: a created terminal's address, a completion as
    /// JSON, or empty.
    Reply { request: u64, result: std::result::Result<String, Error> },
}

/// What kind of event is waiting, for a UI that refreshes them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// A connection's state, its lists, a reply.
    Topology,
    /// An attachment's stream.
    Terminal,
}

type Waker = Arc<dyn Fn(Wake) + Send + Sync>;

struct Conn {
    client: Arc<Client>,
    attachments: HashMap<String, (Arc<Attached>, Arc<AtomicBool>)>,
}

struct Shared {
    events: Mutex<Vec<(ConnId, PortEvent)>>,
    waker: Mutex<Option<Waker>>,
}

impl Shared {
    fn push(&self, conn: ConnId, event: PortEvent) {
        self.events.lock().unwrap().push((conn, event));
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
    next_conn: AtomicU64,
    next_request: AtomicU64,
    jobs: mpsc::Sender<Job>,
    options: Options,
}

impl Default for Network {
    fn default() -> Self {
        Network::new(Options::default())
    }
}

impl Network {
    pub fn new(options: Options) -> Network {
        let (jobs, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("regina-requests".into())
            .spawn(move || {
                while let Ok(Job::Run(job)) = rx.recv() {
                    job();
                }
            })
            .expect("spawn the request worker");
        Network {
            shared: Arc::new(Shared { events: Mutex::new(Vec::new()), waker: Mutex::new(None) }),
            conns: Arc::default(),
            next_conn: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
            jobs,
            options,
        }
    }

    /// Called (from a network thread) whenever events are waiting.
    pub fn set_waker(&self, waker: impl Fn(Wake) + Send + Sync + 'static) {
        *self.shared.waker.lock().unwrap() = Some(Arc::new(waker));
    }

    /// Starts a connection; its events follow.
    pub fn dial(&self, host: Host) -> ConnId {
        let id = self.next_conn.fetch_add(1, Ordering::Relaxed);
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
        }));
        self.conns.lock().unwrap().insert(id, Conn { client, attachments: HashMap::new() });
        id
    }

    pub fn hang_up(&self, conn: ConnId) {
        let gone = self.conns.lock().unwrap().remove(&conn);
        if let Some(c) = gone {
            for (_, (_, stop)) in c.attachments {
                stop.store(true, Ordering::Relaxed);
            }
            c.client.disconnect();
            // The client's own thread ends when the last handle goes.
            let _ = self.jobs.send(Job::Run(Box::new(move || drop(c.client))));
        }
    }

    pub fn client(&self, conn: ConnId) -> Option<Arc<Client>> {
        self.conns.lock().unwrap().get(&conn).map(|c| c.client.clone())
    }

    pub fn state(&self, conn: ConnId) -> Option<ConnectionState> {
        self.client(conn).map(|c| c.state())
    }

    pub fn workspaces(&self, conn: ConnId) -> Vec<Workspace> {
        self.client(conn).map(|c| c.workspaces()).unwrap_or_default()
    }

    /// What happened since the last call.
    pub fn drain(&self) -> Vec<(ConnId, PortEvent)> {
        std::mem::take(&mut *self.shared.events.lock().unwrap())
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
            Request::Detach { terminal } => {
                let gone = self.conns.lock().unwrap().get_mut(&conn).and_then(|c| c.attachments.remove(&terminal));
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
                Box::new(move || {
                    let opts = AttachOptions { cols, rows, history, observe: false };
                    match client.attach_terminal(&terminal, opts) {
                        Ok(a) => {
                            let a = Arc::new(a);
                            let stop = Arc::new(AtomicBool::new(false));
                            let previous = conns
                                .lock()
                                .unwrap()
                                .get_mut(&conn)
                                .and_then(|c| c.attachments.insert(terminal.clone(), (a.clone(), stop.clone())));
                            if let Some((old, old_stop)) = previous {
                                old_stop.store(true, Ordering::Relaxed);
                                old.detach();
                            }
                            pump(shared, conn, terminal, a, stop);
                            reply(Ok(String::new()));
                        }
                        Err(e) => reply(Err(e)),
                    }
                })
            }
            Request::Create { cwd, space, cols, rows } => Box::new(move || {
                let spec = NewTerminal { argv: Vec::new(), cwd, cols, rows, space };
                reply(client.create_terminal(spec));
            }),
            Request::Close { terminal } => Box::new(move || reply(client.close_terminal(&terminal).map(|_| String::new()))),
            Request::Rename { terminal, name } => Box::new(move || {
                let r = client.call("terminal.rename", serde_json::json!({"terminal": terminal, "name": name}));
                reply(r.map(|_| String::new()))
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
            {
                let mut events = shared.events.lock().unwrap();
                for event in batch {
                    events.push((conn, PortEvent::Term { terminal: terminal.clone(), event }));
                }
            }
            shared.wake(Wake::Terminal);
            if closed {
                break;
            }
        }
    });
}
