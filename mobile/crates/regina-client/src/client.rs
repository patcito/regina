//! The client: a thread of its own running one current-thread tokio runtime,
//! which keeps one connection to the core up (reconnecting with backoff,
//! resuming attachments), and the handles the app calls from any thread.

use crate::conn::{self, Link};
use crate::model::{self, Terminals};
use crate::types::*;
use regina_wire::datagram::{Datagram, KeyDatagram, MAX_DATAGRAM_BYTES};
use regina_wire::frame::{self, Decoder};
use regina_wire::retransmit::{RETRANSMIT_INTERVAL, RetransmitQueue};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc as tmpsc;

/// How the client behaves; the defaults suit a phone.
#[derive(Clone)]
pub struct Options {
    /// What `hello` says is connecting (`server.clients`, viewers).
    pub client_name: String,
    /// Offer QUIC key datagrams (they need `ordered_key_datagrams` on the core).
    pub key_datagrams: bool,
    /// One dial's whole budget, cap for the per-transport budgets below.
    pub connect_timeout: Duration,
    /// QUIC's own budget per address: a UDP path that answers nothing in this
    /// long is a dead path (a carrier or a VPN dropping it), not a slow one.
    pub quic_budget: Duration,
    /// The pinned TLS-over-TCP budget per address.
    pub tcp_budget: Duration,
    /// The budget of a dial to a core on this machine (its socket answers at
    /// once, or nothing is there).
    pub local_budget: Duration,
    /// The budget of an ssh dial: the whole handshake, login banner and all.
    /// Never capped by `connect_timeout` (ssh may have to start, resolve and
    /// run a shell first).
    pub ssh_budget: Duration,
    /// QUIC starts first; TCP joins this long after, if QUIC has not finished
    /// (happy eyeballs: a black-holed UDP path costs a fraction of a second).
    pub tcp_head_start: Duration,
    /// How long ssh waits behind a direct (QUIC or TCP) path before it starts,
    /// when the host has both: a reachable direct path should not pay for ssh.
    pub ssh_delay: Duration,
    /// Between one address of the link and the next.
    pub candidate_stagger: Duration,
    /// First and largest wait between attempts.
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    /// Nothing heard for this long: the line is dead (the core's event
    /// heartbeat comes every 15 s).
    pub liveness: Duration,
    /// While on the TCP fallback, try QUIC again this often.
    pub quic_probe_every: Duration,
    /// Events kept for `history()`.
    pub history_len: usize,
    /// Optional embedded Headscale userspace mesh dialer (defaults to `None`).
    pub mesh: Option<Arc<dyn crate::mesh::MeshDialer>>,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("client_name", &self.client_name)
            .field("key_datagrams", &self.key_datagrams)
            .field("connect_timeout", &self.connect_timeout)
            .field("quic_budget", &self.quic_budget)
            .field("tcp_budget", &self.tcp_budget)
            .field("local_budget", &self.local_budget)
            .field("ssh_budget", &self.ssh_budget)
            .field("tcp_head_start", &self.tcp_head_start)
            .field("ssh_delay", &self.ssh_delay)
            .field("candidate_stagger", &self.candidate_stagger)
            .field("backoff_initial", &self.backoff_initial)
            .field("backoff_max", &self.backoff_max)
            .field("liveness", &self.liveness)
            .field("quic_probe_every", &self.quic_probe_every)
            .field("history_len", &self.history_len)
            .field("mesh", &self.mesh.as_ref().map(|m| if m.is_active() { "active" } else { "inactive" }))
            .finish()
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            client_name: "regina-mobile".into(),
            key_datagrams: true,
            connect_timeout: Duration::from_secs(6),
            quic_budget: Duration::from_secs(3),
            tcp_budget: Duration::from_secs(4),
            local_budget: Duration::from_secs(2),
            ssh_budget: Duration::from_secs(25),
            tcp_head_start: Duration::from_millis(400),
            ssh_delay: Duration::from_secs(4),
            candidate_stagger: Duration::from_millis(250),
            backoff_initial: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            liveness: Duration::from_secs(45),
            quic_probe_every: Duration::from_secs(120),
            history_len: 500,
            mesh: None,
        }
    }
}

type Listener = Box<dyn Fn(&Event) + Send + Sync>;

struct Inner {
    state: ConnectionState,
    terminals: Vec<TerminalInfo>,
    layout: Value,
    history: VecDeque<LoggedEvent>,
    /// Bumped whenever `terminals` or `layout` changes so callers can cache derived workspace views.
    workspaces_rev: u64,
    /// Bumped whenever `history` appends an event so callers can skip re-formatting unchanged logs.
    history_rev: u64,
    /// Bumped whenever the core emits a `block.*` event.
    blocks_rev: u64,
}

/// One attachment's bookkeeping, shared by its handle and the client thread.
struct Slot {
    terminal: String,
    options: AttachOptions,
    tx: mpsc::Sender<TermEvent>,
    /// The channel on the current connection, while attached there.
    channel: Option<u32>,
    /// Bumped at every (re)attach: input, frames and credit of an older one are dropped.
    epoch: u64,
    next_seq: u64,
    regina_echo: bool,
    automatic_input: bool,
    closed: bool,
    /// How the app shows the terminal now (`frame::VIEW_*`), for the core's
    /// size policy (W7a); None until the app said (an attach says visible).
    view: Option<u8>,
}

struct Shared {
    host: Mutex<Host>,
    options: Options,
    inner: Mutex<Inner>,
    listener: RwLock<Option<Listener>>,
    slots: Mutex<HashMap<u64, Slot>>,
    next_slot: AtomicU64,
    io_thread: OnceLock<ThreadId>,
    /// This connection's number in the process (`crate::logcat`), in each of its log lines.
    serial: u64,
}

impl Shared {
    /// `#<serial> <host name>`: who a log line is about (never the token).
    fn who(&self) -> String {
        format!("#{} {}", self.serial, self.host.lock().unwrap_or_else(std::sync::PoisonError::into_inner).name)
    }

    fn who_unlocked(&self, host: &Host) -> String {
        format!("#{} {}", self.serial, host.name)
    }

    fn emit(&self, event: Event) {
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.history.len() >= self.options.history_len.max(1) {
                inner.history.pop_front();
            }
            inner.history.push_back(LoggedEvent { at_ms: model::now_ms(), event: event.clone() });
            inner.history_rev = inner.history_rev.wrapping_add(1).max(1);
        }
        if let Some(listener) = self.listener.read().unwrap().as_ref() {
            listener(&event);
        }
    }

    fn set_state(&self, state: ConnectionState) {
        let changed = {
            let mut inner = self.inner.lock().unwrap();
            let changed = inner.state != state;
            inner.state = state.clone();
            changed
        };
        if changed {
            let line = format!("{}: state {state}", self.who());
            match &state {
                ConnectionState::Failed { .. } => crate::logcat::error(&line),
                ConnectionState::Backoff { .. } => crate::logcat::warn(&line),
                _ => crate::logcat::info(&line),
            }
            self.emit(Event::State(state));
        }
    }

    fn bump_blocks(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.blocks_rev = inner.blocks_rev.wrapping_add(1).max(1);
    }

    fn set_layout(&self, layout: Value) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.layout = layout;
            inner.workspaces_rev = inner.workspaces_rev.wrapping_add(1).max(1);
        }
        self.emit(Event::Workspaces);
    }

    fn set_terminals(&self, terminals: Vec<TerminalInfo>) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.terminals = terminals;
            inner.workspaces_rev = inner.workspaces_rev.wrapping_add(1).max(1);
        }
        self.emit(Event::Terminals);
        self.emit(Event::Workspaces);
    }

    fn connected(&self) -> bool {
        matches!(self.inner.lock().unwrap().state, ConnectionState::Connected { .. })
    }

    fn features(&self) -> Option<Features> {
        match &self.inner.lock().unwrap().state {
            ConnectionState::Connected { features, .. } => Some(features.clone()),
            _ => None,
        }
    }

    fn on_io_thread(&self) -> bool {
        self.io_thread.get() == Some(&std::thread::current().id())
    }
}

enum Cmd {
    Call { method: String, params: Value, reply: mpsc::Sender<Result<Value>> },
    Attach { id: u64, reply: mpsc::Sender<Result<()>> },
    Input { id: u64, epoch: u64, seq: u64, bytes: Vec<u8>, automatic: bool },
    Frame { id: u64, epoch: u64, kind: u8, payload: Vec<u8> },
    Credit { id: u64, epoch: u64, n: usize },
    Detach { id: u64 },
    TunnelOpen {
        port: u16,
        host: Option<String>,
        tx: mpsc::Sender<Option<Vec<u8>>>,
        reply: mpsc::Sender<Result<u32>>,
    },
    TunnelData { channel: u32, data: Vec<u8> },
    TunnelClose { channel: u32 },
    Reconnect,
    Disconnect,
    Shutdown,
}

/// A connection to one core. Cheap calls, safe from any thread; blocking
/// ones (`call`, `attach`, ...) wait at most their timeout and refuse to run
/// on the client's own thread (inside a listener), where they would deadlock.
pub struct Client {
    shared: Arc<Shared>,
    cmd: tmpsc::UnboundedSender<Cmd>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Client {
    /// Starts connecting to `host` at once, on a thread of its own.
    pub fn connect(host: Host, options: Options) -> Client {
        let shared = Arc::new(Shared {
            host: Mutex::new(host),
            options,
            inner: Mutex::new(Inner {
                state: ConnectionState::Idle,
                terminals: Vec::new(),
                layout: Value::Null,
                history: VecDeque::new(),
                workspaces_rev: 1,
                history_rev: 1,
                blocks_rev: 1,
            }),
            listener: RwLock::new(None),
            slots: Mutex::new(HashMap::new()),
            next_slot: AtomicU64::new(1),
            io_thread: OnceLock::new(),
            serial: crate::logcat::next_serial(),
        });
        {
            let h = shared.host.lock().unwrap();
            crate::logcat::info(&format!(
                "{}: new connection: quic {:?}, tcp {:?}, local {}, ssh {}, last good {:?}",
                shared.who_unlocked(&h),
                h.quic(),
                h.tcp(),
                h.local().is_some(),
                h.ssh.as_ref().map_or("none", |r| r.target.as_str()),
                h.last_good.as_ref().map(|g| (g.address.as_str(), transport_label(g.transport))),
            ));
        }
        let (cmd, rx) = tmpsc::unbounded_channel();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("regina-client".into())
            .spawn(move || {
                let _ = worker.io_thread.set(std::thread::current().id());
                let mut rx = rx;
                let mut runtime_rebuilt = false;
                loop {
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
                    match runtime {
                        Ok(rt) => {
                            // A panic here used to end the thread in silence and leave the
                            // state where it was (Connecting, for ever): say it and stop.
                            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                rt.block_on(supervise(worker.clone(), rx, runtime_rebuilt))
                            }));
                            match run {
                                Ok(SuperviseExit::RebuildRuntime(next_rx)) => {
                                    // Detach teardown so a wedged blocking DNS lookup on the old
                                    // runtime cannot stall recovery on the fresh runtime.
                                    rt.shutdown_background();
                                    rx = next_rx;
                                    runtime_rebuilt = true;
                                    continue;
                                }
                                Ok(SuperviseExit::Shutdown) => {
                                    rt.shutdown_background();
                                }
                                Err(panic) => {
                                    rt.shutdown_background();
                                    let why = panic
                                        .downcast_ref::<&str>()
                                        .map(|s| s.to_string())
                                        .or_else(|| panic.downcast_ref::<String>().cloned())
                                        .unwrap_or_else(|| "unknown panic".into());
                                    crate::logcat::error(&format!(
                                        "{}: the network thread panicked: {why}",
                                        worker.who()
                                    ));
                                    worker.set_state(ConnectionState::Failed {
                                        error: Error::new(
                                            ErrorKind::Unreachable,
                                            format!("the connection stopped: {why}"),
                                        ),
                                    });
                                }
                            }
                            crate::logcat::info(&format!("{}: network thread ends", worker.who()));
                            break;
                        }
                        Err(e) => {
                            worker.set_state(ConnectionState::Failed {
                                error: Error::new(
                                    ErrorKind::Unreachable,
                                    format!("cannot start the network runtime: {e}"),
                                ),
                            });
                            break;
                        }
                    }
                }
            })
            .expect("spawn the client thread");
        Client { shared, cmd, thread: Mutex::new(Some(thread)) }
    }

    /// Monotonic revision bumped whenever `terminals` or `layout` changes.
    pub fn workspaces_rev(&self) -> u64 {
        self.shared.inner.lock().unwrap().workspaces_rev
    }

    /// Monotonic revision bumped whenever `history` appends a new event.
    pub fn history_rev(&self) -> u64 {
        self.shared.inner.lock().unwrap().history_rev
    }

    /// Monotonically bumped whenever the core emits a `block.*` event.
    pub fn blocks_rev(&self) -> u64 {
        self.shared.inner.lock().unwrap().blocks_rev
    }

    fn blocking<T>(&self, timeout: Duration, make: impl FnOnce(mpsc::Sender<Result<T>>) -> Cmd) -> Result<T> {
        if self.shared.on_io_thread() {
            return Err(Error::new(ErrorKind::Timeout, "blocking call made from the client's own thread"));
        }
        let (tx, rx) = mpsc::channel();
        if self.cmd.send(make(tx)).is_err() {
            return Err(Error::new(ErrorKind::NotConnected, "the client has stopped"));
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(Error::new(ErrorKind::Timeout, "no reply from the core in time"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::new(ErrorKind::NotConnected, "the connection dropped"))
            }
        }
    }

    /// A call with its own timeout.
    pub fn call_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let method = method.to_string();
        self.blocking(timeout, |reply| Cmd::Call { method, params, reply })
    }

    /// Opens a framed TCP tunnel (`tunnel.open`) to loopback `port` on the remote core.
    pub fn open_tunnel(&self, port: u16, host: Option<&str>) -> Result<Box<dyn crate::forward::TunnelStream>> {
        let (data_tx, data_rx) = mpsc::channel::<Option<Vec<u8>>>();
        let host_owned = host.map(str::to_string);
        let channel = self.blocking(Duration::from_secs(10), |reply| Cmd::TunnelOpen {
            port,
            host: host_owned,
            tx: data_tx,
            reply,
        })?;
        Ok(Box::new(ClientTunnel {
            channel,
            cmd: self.cmd.clone(),
            rx: data_rx,
            closed: false,
        }))
    }

    /// What the core said in `hello` on this connection, while connected.
    pub fn features(&self) -> Option<Features> {
        self.shared.features()
    }

    /// Replaces the host (e.g. a renamed one, or a rotated token); takes
    /// effect on the next connection. Call `reconnect` to apply it now.
    pub fn set_host(&self, host: Host) {
        *self.shared.host.lock().unwrap() = host;
    }

    /// Attaches and returns the concrete handle (the trait method boxes it).
    pub fn attach_terminal(&self, terminal: &str, options: AttachOptions) -> Result<Attached> {
        if !self.shared.connected() {
            return Err(Error::new(ErrorKind::NotConnected, "not connected to the core"));
        }
        let id = self.shared.next_slot.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.shared.slots.lock().unwrap().insert(
            id,
            Slot {
                terminal: terminal.to_string(),
                options,
                tx,
                channel: None,
                epoch: 0,
                next_seq: 1,
                regina_echo: false,
                automatic_input: false,
                closed: false,
                view: None,
            },
        );
        match self.blocking(CALL_TIMEOUT, |reply| Cmd::Attach { id, reply }) {
            Ok(()) => Ok(Attached {
                id,
                terminal: terminal.to_string(),
                rx: Mutex::new(rx),
                shared: self.shared.clone(),
                cmd: self.cmd.clone(),
            }),
            Err(e) => {
                self.shared.slots.lock().unwrap().remove(&id);
                Err(e)
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        crate::logcat::info(&format!("{}: client dropped, shutting down", self.shared.who()));
        let _ = self.cmd.send(Cmd::Shutdown);
        if let Some(thread) = self.thread.lock().unwrap().take()
            && !self.shared.on_io_thread()
        {
            let _ = thread.join();
        }
    }
}

impl Remote for Client {
    fn host(&self) -> Host {
        self.shared.host.lock().unwrap().clone()
    }

    fn state(&self) -> ConnectionState {
        self.shared.inner.lock().unwrap().state.clone()
    }

    fn set_listener(&self, listener: Box<dyn Fn(&Event) + Send + Sync>) {
        *self.shared.listener.write().unwrap() = Some(listener);
    }

    fn terminals(&self) -> Vec<TerminalInfo> {
        self.shared.inner.lock().unwrap().terminals.clone()
    }

    fn workspaces(&self) -> Vec<Workspace> {
        let inner = self.shared.inner.lock().unwrap();
        model::workspaces(&inner.layout, &inner.terminals)
    }

    fn history(&self) -> Vec<LoggedEvent> {
        self.shared.inner.lock().unwrap().history.iter().cloned().collect()
    }

    fn attach(&self, terminal: &str, options: AttachOptions) -> Result<Box<dyn Attachment>> {
        Ok(Box::new(self.attach_terminal(terminal, options)?))
    }

    fn create_terminal(&self, spec: NewTerminal) -> Result<String> {
        let params = create_params(&spec);
        let r = self.call("terminal.run", params)?;
        r["address"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::new(ErrorKind::Rpc("bad_reply".into()), "terminal.run returned no address"))
    }

    fn close_terminal(&self, terminal: &str) -> Result<()> {
        self.call("terminal.kill", json!({"terminal": terminal})).map(|_| ())
    }

    fn complete(&self, terminal: &str, word: &str) -> Result<Completion> {
        if !self.features().is_some_and(|f| f.terminal_complete) {
            return Err(Error::new(
                ErrorKind::Unsupported("terminal_complete".into()),
                "this core has no terminal.complete",
            ));
        }
        let r = self.call("terminal.complete", json!({"terminal": terminal, "word": word}))?;
        Ok(Completion {
            cwd: r["cwd"].as_str().unwrap_or_default().into(),
            shell: r["shell"].as_str().unwrap_or_default().into(),
            dir: r["dir"].as_str().unwrap_or_default().into(),
            entries: r["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| (e["name"].as_str().unwrap_or_default().into(), e["kind"].as_str().unwrap_or_default().into()))
                .collect(),
            truncated: r["truncated"] == true,
        })
    }

    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_timeout(method, params, CALL_TIMEOUT)
    }

    fn reconnect(&self) {
        let _ = self.cmd.send(Cmd::Reconnect);
    }

    fn disconnect(&self) {
        let _ = self.cmd.send(Cmd::Disconnect);
    }
}

/// One attachment. Dropping it detaches.
pub struct Attached {
    id: u64,
    terminal: String,
    // Behind a lock so a handle can be shared between threads (Attached is Sync).
    rx: Mutex<mpsc::Receiver<TermEvent>>,
    shared: Arc<Shared>,
    cmd: tmpsc::UnboundedSender<Cmd>,
}

impl Attached {
    fn took(&self, event: TermEvent) -> TermEvent {
        let n = match &event {
            TermEvent::Output(b) => b.len(),
            // HISTORY credit covers the whole payload, header included.
            TermEvent::History { vt, .. } => vt.len() + 6,
            _ => 0,
        };
        if n > 0 {
            let epoch = self.shared.slots.lock().unwrap().get(&self.id).map_or(0, |s| s.epoch);
            let _ = self.cmd.send(Cmd::Credit { id: self.id, epoch, n });
        }
        event
    }

    /// The slot, if it can take input now: (epoch, channel known).
    fn live<T>(&self, f: impl FnOnce(&mut Slot) -> Result<T>) -> Result<T> {
        let mut slots = self.shared.slots.lock().unwrap();
        let Some(slot) = slots.get_mut(&self.id) else {
            return Err(Error::new(ErrorKind::NotConnected, "detached"));
        };
        if slot.closed {
            return Err(Error::new(ErrorKind::NotConnected, "the terminal stream has ended"));
        }
        if slot.channel.is_none() {
            return Err(Error::new(ErrorKind::NotConnected, "reconnecting to the core"));
        }
        f(slot)
    }

    fn frame(&self, kind: u8, payload: Vec<u8>) -> Result<()> {
        let epoch = self.live(|s| {
            if s.options.observe && kind != frame::FOCUS {
                return Err(Error::new(ErrorKind::Rpc("forbidden".into()), "an observer cannot change the terminal"));
            }
            Ok(s.epoch)
        })?;
        self.cmd
            .send(Cmd::Frame { id: self.id, epoch, kind, payload })
            .map_err(|_| Error::new(ErrorKind::NotConnected, "the client has stopped"))
    }

    fn input(&self, bytes: &[u8], automatic: bool) -> Result<u64> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let (epoch, seq) = self.live(|s| {
            if s.options.observe {
                return Err(Error::new(ErrorKind::Rpc("forbidden".into()), "an observer cannot type"));
            }
            let seq = if !automatic && s.regina_echo {
                let seq = s.next_seq;
                s.next_seq += 1;
                seq
            } else {
                0
            };
            Ok((s.epoch, seq))
        })?;
        self.cmd
            .send(Cmd::Input { id: self.id, epoch, seq, bytes: bytes.to_vec(), automatic })
            .map_err(|_| Error::new(ErrorKind::NotConnected, "the client has stopped"))?;
        Ok(seq)
    }
}

impl Attachment for Attached {
    fn terminal(&self) -> &str {
        &self.terminal
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<TermEvent> {
        self.rx.lock().unwrap().recv_timeout(timeout).ok().map(|e| self.took(e))
    }

    fn try_recv(&self) -> Option<TermEvent> {
        self.rx.lock().unwrap().try_recv().ok().map(|e| self.took(e))
    }

    fn send_input(&self, bytes: &[u8]) -> Result<u64> {
        self.input(bytes, false)
    }

    fn send_automatic(&self, bytes: &[u8]) -> Result<()> {
        self.input(bytes, true).map(|_| ())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        if cols == 0 || rows == 0 {
            return Err(Error::new(ErrorKind::Rpc("invalid_params".into()), "a terminal needs at least one cell"));
        }
        self.frame(frame::RESIZE, frame::encode_resize(cols, rows).to_vec())?;
        if let Some(slot) = self.shared.slots.lock().unwrap().get_mut(&self.id) {
            slot.options.cols = cols;
            slot.options.rows = rows;
        }
        Ok(())
    }

    fn focus(&self, focused: bool) -> Result<()> {
        self.frame(frame::FOCUS, vec![u8::from(focused)])
    }

    fn view(&self, state: u8) -> Result<()> {
        if let Some(slot) = self.shared.slots.lock().unwrap().get_mut(&self.id) {
            if slot.options.observe {
                return Ok(());
            }
            // Kept for a reattach (it says how the app shows it then).
            slot.view = Some(state);
        }
        if !self.shared.features().is_some_and(|f| f.size_policy) {
            return Ok(());
        }
        self.frame(frame::VIEW, vec![state])
    }

    fn detach(&self) {
        let _ = self.cmd.send(Cmd::Detach { id: self.id });
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Detach { id: self.id });
    }
}

// ---------------------------------------------------------------------------
// The client thread.

/// Why a session ended.
enum End {
    Lost(Error),
    /// Reconnect now, over this transport.
    Migrate(Transport),
    Reconnect,
    Disconnect,
    Shutdown,
}

/// Transport preference, with the fallback's memory.
struct Choice {
    quic_failures: u32,
    on_tcp_since: Option<Instant>,
}

impl Choice {
    /// The transport this attempt prefers: it starts, and the other one gets
    /// the head start behind it.
    fn preferred(&self, host: &Host, forced: Option<Transport>) -> Transport {
        // A core on this machine is only ever reached there (its plan is one
        // local dial): saying otherwise would name a transport the attempt
        // never used. There is nothing to race and nothing to fall back to.
        if host.local().is_some() {
            return Transport::Local;
        }
        if !host.direct() && host.ssh.is_some() {
            return Transport::Ssh;
        }
        let has_tcp = !host.tcp().is_empty();
        match forced {
            // A forced transport only means something where there are two.
            Some(Transport::TcpTls) if has_tcp => Transport::TcpTls,
            Some(_) => Transport::Quic,
            None if !has_tcp => Transport::Quic,
            // After QUIC failed twice in a row (UDP blocked), start with TCP.
            None if self.quic_failures >= 2 => Transport::TcpTls,
            None => Transport::Quic,
        }
    }
}

/// `terminal.run`'s params for a [`NewTerminal`]: the labels, the size, and the
/// machine to make it on (`on`) only when one was named.
fn create_params(spec: &NewTerminal) -> Value {
    let mut params = json!({"argv": spec.argv, "auto_name": true, "keep": true});
    if let Some(cwd) = &spec.cwd {
        params["cwd"] = cwd.as_str().into();
    }
    if spec.cols > 0 && spec.rows > 0 {
        params["size"] = json!({"cols": spec.cols, "rows": spec.rows});
    }
    let mut labels = serde_json::Map::new();
    if let Some(space) = &spec.space {
        labels.insert("regina.space".into(), space.as_str().into());
    }
    if let Some(tab) = &spec.tab {
        labels.insert("regina.tab".into(), tab.as_str().into());
    }
    if !labels.is_empty() {
        params["labels"] = labels.into();
    }
    if let Some(on) = spec.on.as_deref().filter(|m| !m.is_empty()) {
        params["on"] = on.into();
    }
    params
}

/// The dial schedule of one attempt: every address of the link on every
/// transport, the preferred transport leading and the other a head start
/// behind, one address every stagger (so a dead first address costs its own
/// short budget, not the attempt), and the address that worked last first.
/// A core on this machine, or one over ssh, is one attempt with no address to
/// resolve.
fn plan(host: &Host, options: &Options, preferred: Transport) -> Vec<conn::Plan> {
    // A host with a local socket is only ever local: a socket path names one
    // core, and mixing in a network candidate would connect somewhere else.
    if let Some(path) = host.local() {
        return vec![conn::Plan {
            delay: Duration::ZERO,
            transport: Transport::Local,
            addr: path.to_string(),
            timeout: options.local_budget,
            ssh: None,
        }];
    }
    let quic_budget = options.quic_budget.min(options.connect_timeout);
    let tcp_budget = options.tcp_budget.min(options.connect_timeout);
    let (quic, tcp) = (host.quic(), host.tcp());
    let mut plans: Vec<conn::Plan> = Vec::new();
    for i in 0..quic.len().max(tcp.len()) {
        let start = options.candidate_stagger.mul_f64(i as f64);
        if let Some(addr) = quic.get(i) {
            let delay = if preferred == Transport::Quic { start } else { start + options.tcp_head_start };
            plans.push(conn::Plan {
                delay,
                transport: Transport::Quic,
                addr: addr.clone(),
                timeout: quic_budget,
                ssh: None,
            });
        }
        if let Some(addr) = tcp.get(i) {
            let delay = if preferred == Transport::TcpTls { start } else { start + options.tcp_head_start };
            plans.push(conn::Plan {
                delay,
                transport: Transport::TcpTls,
                addr: addr.clone(),
                timeout: tcp_budget,
                ssh: None,
            });
        }
    }
    // ssh is the last way in, not the first: behind a direct path by
    // `ssh_delay`, and at once when there is no direct path to wait for.
    if let Some(route) = &host.ssh {
        let delay = if host.direct() { options.ssh_delay } else { Duration::ZERO };
        plans.push(conn::Plan {
            delay,
            transport: Transport::Ssh,
            addr: route.target.clone(),
            timeout: options.ssh_budget,
            ssh: Some(route.clone()),
        });
    }
    if let Some(good) = &host.last_good {
        for p in plans.iter_mut() {
            if p.transport == good.transport && p.addr == good.address {
                p.delay = Duration::ZERO;
            }
        }
    }
    plans
}

/// How long a whole attempt may take: its slowest plan (head start and
/// budget), the name lookups before it, and a margin for an ssh child's
/// report. Past it the attempt is over, whatever is still in flight.
fn attempt_deadline(plans: &[conn::Plan], resolve_timeout: Duration) -> Duration {
    let slowest = plans.iter().map(|p| p.delay + p.timeout).max().unwrap_or_default();
    slowest + resolve_timeout + Duration::from_secs(5)
}

/// A duration in whole milliseconds (the log's unit).
fn ms(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

/// One dial attempt in the connection log (Settings › Developer). An attempt
/// that never went out (another one connected while it waited its turn) is not
/// logged: nothing was tried.
fn log_dial(shared: &Shared, t: &conn::Tried) {
    if t.outcome == conn::Outcome::Skipped {
        return;
    }
    let line = format!(
        "{}: dial {} {} {} in {} ms (at {} ms){}",
        shared.who(),
        transport_label(t.transport),
        t.addr,
        if t.outcome == conn::Outcome::Connected { "connected" } else { "failed" },
        ms(t.duration),
        ms(t.elapsed),
        t.error.as_ref().map(|e| format!(": {e}")).unwrap_or_default(),
    );
    if t.outcome == conn::Outcome::Connected { crate::logcat::info(&line) } else { crate::logcat::warn(&line) }
    shared.emit(Event::Dial {
        address: t.addr.clone(),
        transport: t.transport,
        duration_ms: ms(t.duration),
        elapsed_ms: ms(t.elapsed),
        error: t.error.as_ref().map(|e| e.message.clone()).unwrap_or_default(),
    });
}

fn backoff(options: &Options, attempt: u32) -> Duration {
    let base = options.backoff_initial.as_millis() as u64;
    let exp = base.saturating_mul(1u64 << attempt.saturating_sub(1).min(16));
    let capped = exp.min(options.backoff_max.as_millis() as u64);
    // +-20% jitter from the clock, so a fleet of phones does not reconnect in step.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let jitter = (u64::from(nanos) % 401) as i64 - 200; // per mille
    Duration::from_millis((capped as i64 + capped as i64 * jitter / 1000).max(50) as u64)
}

fn features_of(hello: &Value, mixed: bool, per_channel_streams: bool) -> Features {
    let all: Vec<String> =
        hello["features"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let has = |f: &str| all.iter().any(|x| x == f);
    Features {
        version: hello["version"].as_str().unwrap_or_default().to_string(),
        core_id: hello["core"]["id"].as_str().unwrap_or_default().to_string(),
        core_name: hello["core"]["name"].as_str().unwrap_or_default().to_string(),
        regina_echo: has("regina_echo"),
        key_datagrams: mixed,
        per_channel_streams,
        terminal_complete: has("terminal_complete"),
        automatic_input: has("automatic_input"),
        deferred_history: has("deferred_history"),
        resize_notifications: has("resize_notifications"),
        size_policy: has("size_policy"),
        all,
    }
}

/// Answers what arrives while there is no connection.
fn refuse_while_down(shared: &Shared, cmd: Cmd) -> Option<End> {
    let down = || Error::new(ErrorKind::NotConnected, "not connected to the core");
    match cmd {
        Cmd::Call { reply, .. } => {
            let _ = reply.send(Err(down()));
        }
        Cmd::Attach { reply, .. } => {
            let _ = reply.send(Err(down()));
        }
        Cmd::Detach { id } => {
            shared.slots.lock().unwrap().remove(&id);
        }
        Cmd::TunnelOpen { reply, .. } => {
            let _ = reply.send(Err(down()));
        }
        Cmd::Input { .. } | Cmd::Frame { .. } | Cmd::Credit { .. } | Cmd::TunnelData { .. } | Cmd::TunnelClose { .. } => {}
        Cmd::Reconnect => return Some(End::Reconnect),
        Cmd::Disconnect => return Some(End::Disconnect),
        Cmd::Shutdown => return Some(End::Shutdown),
    }
    None
}

fn suspend_all(shared: &Shared) {
    let mut slots = shared.slots.lock().unwrap();
    for slot in slots.values_mut() {
        if slot.channel.take().is_some() && !slot.closed {
            let _ = slot.tx.send(TermEvent::Suspended);
        }
    }
}

enum SuperviseExit {
    Shutdown,
    RebuildRuntime(tmpsc::UnboundedReceiver<Cmd>),
}

/// How [`supervise`] reacts when `conn::race` overruns its outer `deadline`.
/// Every lookup and dial inside `conn::race` has its own inner timeout well
/// below `deadline`, so hitting the outer bound means either the OS froze the
/// process across the deadline (Android Cached App Freezer / Doze) or the
/// current-thread Tokio runtime is wedged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundOverrunAction {
    /// First overrun: drop the stale race and retry immediately without backoff.
    RetryNow,
    /// Second consecutive overrun: rebuild the Tokio runtime from scratch.
    RebuildRuntime,
    /// Even a freshly rebuilt runtime overran: report the timeout and back off.
    FailAndBackoff,
}

fn bound_overrun_action(consecutive_overruns: u32, runtime_rebuilt: bool) -> BoundOverrunAction {
    if consecutive_overruns <= 1 && !runtime_rebuilt {
        BoundOverrunAction::RetryNow
    } else if !runtime_rebuilt {
        BoundOverrunAction::RebuildRuntime
    } else {
        BoundOverrunAction::FailAndBackoff
    }
}

async fn supervise(
    shared: Arc<Shared>,
    mut rx: tmpsc::UnboundedReceiver<Cmd>,
    mut runtime_rebuilt: bool,
) -> SuperviseExit {
    let mut attempt = 0u32;
    let mut auth_strikes = 0u32;
    let mut bound_overruns = 0u32;
    let mut choice = Choice { quic_failures: 0, on_tcp_since: None };
    let mut forced: Option<Transport> = None;
    let mut stopped = false;
    'supervise: loop {
        if stopped {
            shared.set_state(ConnectionState::Disconnected);
            suspend_all(&shared);
            loop {
                match rx.recv().await {
                    None | Some(Cmd::Shutdown) => return SuperviseExit::Shutdown,
                    Some(Cmd::Reconnect) => break,
                    Some(other) => {
                        let _ = refuse_while_down(&shared, other);
                    }
                }
            }
            stopped = false;
            attempt = 0;
            bound_overruns = 0;
            runtime_rebuilt = false;
        }
        attempt += 1;
        let host = shared.host.lock().unwrap().clone();
        let preferred = choice.preferred(&host, forced.take());
        let plans = plan(&host, &shared.options, preferred);
        shared.set_state(ConnectionState::Connecting { attempt, transport: preferred });
        let resolve_timeout = shared.options.quic_budget.min(shared.options.connect_timeout);
        let since = Instant::now();
        // Every attempt has a budget of its own, so the race ends by itself; this
        // bound on the whole of it is the guarantee that a connection is never
        // left "Connecting" for ever, whatever a dial does.
        let deadline = attempt_deadline(&plans, resolve_timeout);
        for p in &plans {
            crate::logcat::info(&format!(
                "{}: attempt {attempt} plans {} {} after {} ms, budget {} ms",
                shared.who(),
                transport_label(p.transport),
                p.addr,
                ms(p.delay),
                ms(p.timeout)
            ));
        }
        let (dialed, tried, strays) = {
            let bound = tokio::time::sleep(deadline);
            tokio::pin!(bound);
            let dialing = conn::race(
                plans,
                &host.cert_pin,
                &host.token,
                &shared.options.client_name,
                shared.options.key_datagrams,
                resolve_timeout,
                since,
                shared.options.mesh.clone(),
            );
            tokio::pin!(dialing);
            loop {
                // Biased: explicit commands (Reconnect on foreground resume, Shutdown)
                // and an already-finished dial always take precedence over an expired
                // outer deadline after an OS freeze/suspend.
                tokio::select! {
                    biased;
                    cmd = rx.recv() => match cmd {
                        None => return SuperviseExit::Shutdown,
                        Some(cmd) => match refuse_while_down(&shared, cmd) {
                            Some(End::Shutdown) => return SuperviseExit::Shutdown,
                            Some(End::Disconnect) => {
                                stopped = true;
                                bound_overruns = 0;
                                runtime_rebuilt = false;
                                continue 'supervise;
                            }
                            // Reconnect: start over now, with the host as it is now.
                            Some(_) => {
                                attempt = 0;
                                bound_overruns = 0;
                                runtime_rebuilt = false;
                                continue 'supervise;
                            }
                            None => {}
                        },
                    },
                    r = &mut dialing => {
                        bound_overruns = 0;
                        runtime_rebuilt = false;
                        break r;
                    }
                    () = &mut bound => {
                        bound_overruns += 1;
                        match bound_overrun_action(bound_overruns, runtime_rebuilt) {
                            BoundOverrunAction::RetryNow => {
                                crate::logcat::warn(&format!(
                                    "{}: attempt {attempt} overran its {} ms bound (elapsed {} ms; likely OS freeze/suspend): retrying immediately",
                                    shared.who(),
                                    ms(deadline),
                                    ms(since.elapsed()),
                                ));
                                attempt = 0;
                                continue 'supervise;
                            }
                            BoundOverrunAction::RebuildRuntime => {
                                crate::logcat::error(&format!(
                                    "{}: attempt {attempt} overran its bound {bound_overruns} times in a row: rebuilding network runtime",
                                    shared.who(),
                                ));
                                return SuperviseExit::RebuildRuntime(rx);
                            }
                            BoundOverrunAction::FailAndBackoff => {
                                let e = Error::new(
                                    ErrorKind::Timeout,
                                    format!("no address answered within {} s", deadline.as_secs().max(1)),
                                );
                                crate::logcat::error(&format!("{}: attempt {attempt} overran its bound: {e}", shared.who()));
                                break (Err(e), Vec::new(), tokio::task::JoinSet::new());
                            }
                        }
                    }
                }
            }
        };
        // The connection log: each address tried, how long it took, and the one
        // that won (with the time-to-connect).
        for t in &tried {
            log_dial(&shared, t);
        }
        // An attempt still in flight when another won keeps its own budget and
        // reports when it ends, so the log names a QUIC timeout even though
        // TCP+TLS came up first. A late success is closed, not leaked.
        if !strays.is_empty() {
            let shared = shared.clone();
            tokio::spawn(async move {
                let mut strays = strays;
                while let Some(joined) = strays.join_next().await {
                    let Ok((_, t, r)) = joined else { continue };
                    if let Ok(link) = r
                        && let Some(c) = link.quic
                    {
                        c.close(0u32.into(), b"bye");
                    }
                    log_dial(&shared, &t);
                }
            });
        }
        // Which transport the reported failure came from (a QUIC failure is
        // remembered, and a refused token on TCP needs two strikes).
        let failed_transport = |e: &Error| {
            tried
                .iter()
                .find(|t| t.error.as_ref().is_some_and(|x| x == e))
                .map(|t| t.transport)
                .unwrap_or(preferred)
        };
        let outcome = match dialed {
            Ok(link) => {
                if let Some(want) = host.core_id.as_deref().filter(|id| !id.is_empty())
                    && link.hello["core"]["id"].as_str() != Some(want)
                {
                    Err(Error::new(ErrorKind::WrongCore, "a different core answered at this address"))
                } else {
                    Ok(link)
                }
            }
            Err(e) => {
                if failed_transport(&e) == Transport::Quic
                    && matches!(e.kind, ErrorKind::Unreachable | ErrorKind::Timeout)
                {
                    choice.quic_failures += 1;
                }
                Err(e)
            }
        };
        match outcome {
            Ok(link) => {
                attempt = 0;
                auth_strikes = 0;
                // What reached the core, so the next attempt starts there.
                shared.host.lock().unwrap().last_good =
                    Some(LastGood { address: link.addr.clone(), transport: link.transport });
                if link.transport == Transport::Quic {
                    choice.quic_failures = 0;
                    choice.on_tcp_since = None;
                } else if choice.on_tcp_since.is_none() {
                    choice.on_tcp_since = Some(Instant::now());
                }
                crate::logcat::info(&format!(
                    "{}: hello from {} over {}: version {:?}, core {:?}, features {}",
                    shared.who(),
                    link.addr,
                    transport_label(link.transport),
                    link.hello["version"].as_str().unwrap_or_default(),
                    link.hello["core"]["name"].as_str().unwrap_or_default(),
                    link.hello["features"].as_array().map_or(0, Vec::len),
                ));
                let end = Session::run(&shared, link, &mut rx, &host).await;
                crate::logcat::info(&format!(
                    "{}: session ended: {}",
                    shared.who(),
                    match &end {
                        End::Shutdown => "shutdown".to_string(),
                        End::Disconnect => "disconnected".to_string(),
                        End::Reconnect => "reconnect asked".to_string(),
                        End::Migrate(t) => format!("moving to {}", transport_label(*t)),
                        End::Lost(e) => format!("lost: {e}"),
                    }
                ));
                suspend_all(&shared);
                match end {
                    End::Shutdown => return SuperviseExit::Shutdown,
                    End::Disconnect => stopped = true,
                    End::Reconnect => {}
                    End::Migrate(t) => forced = Some(t),
                    End::Lost(e) => {
                        shared.set_state(ConnectionState::Backoff { attempt: 0, retry_in_ms: 0, error: e });
                    }
                }
                continue;
            }
            Err(e) => {
                // QUIC says "unauthorized" in its close. TCP cannot tell a
                // refused token from a dropped line: refuse for good only
                // when it happens twice in a row. A core that is busy or
                // throttles this network's address (COMPAT D3) refuses before
                // the handshake (QUIC CONNECTION_REFUSED, TCP closed before
                // TLS): that is Unreachable, retried with backoff below.
                let fatal = match e.kind {
                    ErrorKind::AuthRejected if failed_transport(&e) == Transport::TcpTls => {
                        auth_strikes += 1;
                        auth_strikes >= 2
                    }
                    _ => !e.retryable(),
                };
                if fatal {
                    shared.set_state(ConnectionState::Failed { error: e });
                    loop {
                        match rx.recv().await {
                            None | Some(Cmd::Shutdown) => return SuperviseExit::Shutdown,
                            Some(Cmd::Reconnect) => break,
                            Some(Cmd::Disconnect) => {
                                stopped = true;
                                break;
                            }
                            Some(other) => {
                                let _ = refuse_while_down(&shared, other);
                            }
                        }
                    }
                    attempt = 0;
                    auth_strikes = 0;
                    bound_overruns = 0;
                    runtime_rebuilt = false;
                    continue;
                }
                let wait = if e.kind == ErrorKind::AuthRejected {
                    Duration::from_millis(300)
                } else {
                    backoff(&shared.options, attempt)
                };
                shared.set_state(ConnectionState::Backoff { attempt, retry_in_ms: wait.as_millis() as u64, error: e });
                let sleep = tokio::time::sleep(wait);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        biased;
                        cmd = rx.recv() => match cmd {
                            None => return SuperviseExit::Shutdown,
                            Some(cmd) => match refuse_while_down(&shared, cmd) {
                                Some(End::Shutdown) => return SuperviseExit::Shutdown,
                                Some(End::Disconnect) => {
                                    stopped = true;
                                    bound_overruns = 0;
                                    runtime_rebuilt = false;
                                    break;
                                }
                                Some(_) => {
                                    attempt = 0;
                                    bound_overruns = 0;
                                    runtime_rebuilt = false;
                                    break;
                                }
                                None => {}
                            },
                        },
                        _ = &mut sleep => break,
                    }
                }
            }
        }
    }
}

enum Pending {
    External(mpsc::Sender<Result<Value>>),
    Subscribe,
    Layout,
    Attach { id: u64, epoch: u64, resumed: bool, reply: Option<mpsc::Sender<Result<()>>> },
    Tunnel { channel: u32, tx: mpsc::Sender<Option<Vec<u8>>>, reply: mpsc::Sender<Result<u32>> },
}

fn rpc_error(e: &Value) -> Error {
    let kind = e["data"]["kind"].as_str().unwrap_or("error").to_string();
    let mut message = e["message"].as_str().unwrap_or("the core refused the call").to_string();
    if let Some(hint) = e["data"]["hint"].as_str().filter(|h| !h.is_empty()) {
        message = format!("{message} ({hint})");
    }
    Error::new(ErrorKind::Rpc(kind), message)
}

struct Session<'a> {
    shared: &'a Arc<Shared>,
    write: tmpsc::UnboundedSender<Vec<u8>>,
    quic: Option<quinn::Connection>,
    features: Features,
    transport: Transport,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    events_channel: Option<u32>,
    terminals: Terminals,
    channels: HashMap<u32, u64>,
    /// Active `tunnel.open` channels (bit-31 channel ids) -> data receiver in forwarder.
    tunnels: HashMap<u32, mpsc::Sender<Option<Vec<u8>>>>,
    next_tunnel: u32,
    /// Frames that arrived on a per-channel QUIC uni stream slightly ahead of the
    /// channel-0 `terminal.attach` / `events.subscribe` reply that installs the channel.
    early_frames: HashMap<u32, Vec<frame::Frame>>,
    retransmit: RetransmitQueue,
    last_rx: Instant,
    last_pty: HashMap<u32, (u8, u64)>,
    has_tcp: bool,
    severe: u32,
    stats: (u64, u64),
    probe_ok: u32,
}

impl<'a> Session<'a> {
    async fn run(shared: &'a Arc<Shared>, link: Link, rx: &mut tmpsc::UnboundedReceiver<Cmd>, host: &Host) -> End {
        let Link {
            transport,
            mut reader,
            mut writer,
            leftover,
            hello,
            quic,
            _endpoint,
            guard,
            mixed,
            per_channel_streams,
            addr: _,
        } = link;
        // The ssh child (when there is one) must outlive the whole session: its
        // stdio is the connection.
        let _guard = guard;
        let features = features_of(&hello, mixed, per_channel_streams);

        // Writer: frames go out in order; a stalled socket never blocks the session.
        let (write, mut outgoing) = tmpsc::unbounded_channel::<Vec<u8>>();
        let writer_task = tokio::spawn(async move {
            while let Some(first) = outgoing.recv().await {
                let mut batch = first;
                while batch.len() < 64 * 1024 {
                    match outgoing.try_recv() {
                        Ok(more) => batch.extend(more),
                        Err(_) => break,
                    }
                }
                if writer.write_all(&batch).await.is_err() || writer.flush().await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });
        // Reader: whole frames, in order.
        let (frames_tx, mut frames) = tmpsc::unbounded_channel::<std::result::Result<frame::Frame, String>>();
        let reader_tx = frames_tx.clone();
        let reader_task = tokio::spawn(async move {
            let mut decoder = Decoder::default();
            decoder.push(&leftover);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                loop {
                    match decoder.next_frame() {
                        Ok(Some(f)) => {
                            if reader_tx.send(Ok(f)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = reader_tx.send(Err(e));
                            return;
                        }
                    }
                }
                match reader.read(&mut buf).await {
                    Ok(0) => {
                        let _ = reader_tx.send(Err("the core closed the connection".into()));
                        return;
                    }
                    Ok(n) => decoder.push(&buf[..n]),
                    Err(e) => {
                        let _ = reader_tx.send(Err(e.to_string()));
                        return;
                    }
                }
            }
        });
        // Per-channel unidirectional QUIC streams (when negotiated): each channel
        // arrives on its own QUIC stream so loss on a background terminal never
        // head-of-line blocks the focused terminal or stream 0 control frames.
        let uni_task = if per_channel_streams {
            quic.clone().map(|c| {
                let uni_frames_tx = frames_tx.clone();
                tokio::spawn(async move {
                    let mut readers = tokio::task::JoinSet::new();
                    while let Ok(mut recv) = c.accept_uni().await {
                        let tx = uni_frames_tx.clone();
                        readers.spawn(async move {
                            let mut decoder = Decoder::default();
                            let mut buf = vec![0u8; 64 * 1024];
                            loop {
                                loop {
                                    match decoder.next_frame() {
                                        Ok(Some(f)) => {
                                            if tx.send(Ok(f)).is_err() {
                                                return;
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(e) => {
                                            let _ = tx.send(Err(e));
                                            return;
                                        }
                                    }
                                }
                                match recv.read(&mut buf).await {
                                    Ok(Some(n)) => decoder.push(&buf[..n]),
                                    Ok(None) | Err(_) => return,
                                }
                            }
                        });
                        // Reap completed uni-stream readers so the JoinSet stays bounded.
                        while readers.try_join_next().is_some() {}
                    }
                    readers.abort_all();
                })
            })
        } else {
            None
        };
        drop(frames_tx);
        // Datagrams (QUIC only): echo-sync ACKs for keys sent as datagrams.
        let (dg_tx, mut datagrams) = tmpsc::unbounded_channel::<Vec<u8>>();
        let dg_task = quic.clone().map(|c| {
            tokio::spawn(async move {
                while let Ok(raw) = c.read_datagram().await {
                    if dg_tx.send(raw.to_vec()).is_err() {
                        break;
                    }
                }
            })
        });

        let mut s = Session {
            shared,
            write,
            quic,
            features: features.clone(),
            transport,
            pending: HashMap::new(),
            next_id: 2,
            events_channel: None,
            terminals: Terminals::default(),
            channels: HashMap::new(),
            tunnels: HashMap::new(),
            next_tunnel: 1,
            early_frames: HashMap::new(),
            retransmit: RetransmitQueue::default(),
            last_rx: Instant::now(),
            last_pty: HashMap::new(),
            has_tcp: !host.tcp().is_empty(),
            severe: 0,
            stats: (0, 0),
            probe_ok: 0,
        };
        if let Some(c) = &s.quic {
            let st = c.stats();
            s.stats = (st.path.sent_packets, st.path.lost_packets);
        }
        shared.set_state(ConnectionState::Connected { transport, features, rtt_ms: s.rtt() });
        s.request("events.subscribe", json!({}), Pending::Subscribe);
        s.request("doc.get", json!({"name": model::LAYOUT_DOC}), Pending::Layout);
        s.resume_all();

        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut retransmit_tick = tokio::time::interval(RETRANSMIT_INTERVAL);
        retransmit_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut probe: Option<tokio::task::JoinHandle<bool>> = None;
        let mut last_probe = Instant::now();
        let started = Instant::now();
        let mut first_frame = false;
        let end = loop {
            tokio::select! {
                f = frames.recv() => match f {
                    Some(Ok(f)) => {
                        if !first_frame {
                            first_frame = true;
                            crate::logcat::info(&format!(
                                "{}: first frame (channel {}, kind {}) {} ms after hello",
                                shared.who(),
                                f.channel,
                                f.kind,
                                started.elapsed().as_millis()
                            ));
                        }
                        s.last_rx = Instant::now();
                        s.frame(f);
                    }
                    Some(Err(e)) => break End::Lost(Error::new(ErrorKind::Lost, format!("the connection broke: {e}"))),
                    None => break End::Lost(Error::new(ErrorKind::Lost, "the core closed the connection")),
                },
                cmd = rx.recv() => match cmd {
                    None => break End::Shutdown,
                    Some(cmd) => if let Some(end) = s.command(cmd) { break end },
                },
                Some(raw) = datagrams.recv() => { s.last_rx = Instant::now(); s.datagram(&raw); }
                _ = retransmit_tick.tick(), if s.features.key_datagrams => s.retransmit_due(),
                _ = tick.tick() => {
                    if s.last_rx.elapsed() > shared.options.liveness {
                        break End::Lost(Error::new(ErrorKind::Lost, "nothing heard from the core: the line is dead"));
                    }
                    if let Some(end) = s.health() { break end }
                    // On the TCP fallback, or an ssh line to a core that also
                    // has QUIC, see now and then whether QUIC gets through.
                    let quic_again = match s.transport {
                        Transport::TcpTls => true,
                        Transport::Ssh => !host.quic().is_empty(),
                        _ => false,
                    };
                    if quic_again && last_probe.elapsed() >= shared.options.quic_probe_every && probe.is_none() {
                        last_probe = Instant::now();
                        let host = host.clone();
                        let options = shared.options.clone();
                        probe = Some(tokio::spawn(async move {
                            let mut plans = plan(&host, &options, Transport::Quic);
                            plans.retain(|p| p.transport == Transport::Quic);
                            let resolve_timeout = options.quic_budget.min(options.connect_timeout);
                            let (r, _, mut strays) = conn::race(
                                plans,
                                &host.cert_pin,
                                &host.token,
                                &options.client_name,
                                options.key_datagrams,
                                resolve_timeout,
                                Instant::now(),
                                options.mesh.clone(),
                            )
                            .await;
                            strays.abort_all();
                            r.is_ok()
                        }));
                    }
                    if probe.as_ref().is_some_and(|p| p.is_finished()) {
                        let ok = probe.take().unwrap().await.unwrap_or(false);
                        s.probe_ok = if ok { s.probe_ok + 1 } else { 0 };
                        if s.probe_ok >= 2 {
                            break End::Migrate(Transport::Quic);
                        }
                        if ok {
                            last_probe = Instant::now() - shared.options.quic_probe_every + Duration::from_secs(5);
                        }
                    }
                }
            }
        };
        if let Some(p) = probe {
            p.abort();
        }
        // Calls still waiting will not get their reply.
        for (_, p) in s.pending.drain() {
            match p {
                Pending::External(tx) => {
                    let _ = tx.send(Err(Error::new(ErrorKind::NotConnected, "the connection dropped")));
                }
                Pending::Attach { reply: Some(tx), .. } => {
                    let _ = tx.send(Err(Error::new(ErrorKind::NotConnected, "the connection dropped")));
                }
                _ => {}
            }
        }
        if let Some(c) = &s.quic {
            c.close(0u32.into(), b"bye");
        }
        drop(s);
        reader_task.abort();
        if let Some(t) = uni_task {
            t.abort();
        }
        if let Some(t) = dg_task {
            t.abort();
        }
        let mut writer_task = writer_task;
        if tokio::time::timeout(Duration::from_millis(200), &mut writer_task).await.is_err() {
            writer_task.abort();
        }
        end
    }

    fn rtt(&self) -> Option<u32> {
        self.quic.as_ref().map(|c| c.rtt().as_millis().min(u128::from(u32::MAX)) as u32)
    }

    fn send(&self, channel: u32, kind: u8, payload: &[u8]) {
        let _ = self.write.send(frame::encode(channel, kind, payload));
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(0, frame::DATA, req.to_string().as_bytes());
    }

    fn attach_params(&self, slot: &Slot, resumed: bool) -> Value {
        let o = &slot.options;
        let mut p = json!({"terminal": slot.terminal, "cols": o.cols, "rows": o.rows, "history": o.history, "focused": !o.observe});
        if o.observe {
            p["observe"] = true.into();
            if self.features.resize_notifications {
                p["resize_notifications"] = true.into();
            }
        }
        if self.features.deferred_history {
            p["deferred_history"] = true.into();
        }
        // W7a: the size follows the viewer in use; this one says how it shows the terminal.
        if self.features.size_policy && !o.observe {
            p["size_policy"] = true.into();
            p["view"] = frame::view_name(slot.view.unwrap_or(frame::VIEW_VISIBLE)).into();
        }
        if resumed {
            p["resumed"] = true.into();
        }
        p
    }

    fn attach(&mut self, id: u64, resumed: bool, reply: Option<mpsc::Sender<Result<()>>>) {
        let (params, epoch) = {
            let mut slots = self.shared.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(&id) else {
                if let Some(tx) = reply {
                    let _ = tx.send(Err(Error::new(ErrorKind::NotConnected, "detached")));
                }
                return;
            };
            slot.epoch += 1;
            slot.channel = None;
            (self.attach_params(slot, resumed), slot.epoch)
        };
        self.request("terminal.attach", params, Pending::Attach { id, epoch, resumed, reply });
    }

    fn resume_all(&mut self) {
        let ids: Vec<u64> = {
            let slots = self.shared.slots.lock().unwrap();
            let mut live: Vec<(u64, u64)> =
                slots.iter().filter(|(_, s)| !s.closed).map(|(id, s)| (*id, s.epoch)).collect();
            live.sort();
            live.into_iter().map(|(id, _)| id).collect()
        };
        for id in ids {
            self.attach(id, true, None);
        }
    }

    fn command(&mut self, cmd: Cmd) -> Option<End> {
        match cmd {
            Cmd::Call { method, params, reply } => self.request(&method, params, Pending::External(reply)),
            Cmd::Attach { id, reply } => self.attach(id, false, Some(reply)),
            Cmd::Input { id, epoch, seq, bytes, automatic } => self.input(id, epoch, seq, bytes, automatic),
            Cmd::Frame { id, epoch, kind, payload } => {
                if let Some(ch) = self.channel_of(id, epoch) {
                    self.send(ch, kind, &payload);
                }
            }
            Cmd::Credit { id, epoch, n } => {
                if let Some(ch) = self.channel_of(id, epoch) {
                    self.send(ch, frame::CREDIT, &(n.min(u32::MAX as usize) as u32).to_le_bytes());
                }
            }
            Cmd::Detach { id } => {
                let slot = self.shared.slots.lock().unwrap().remove(&id);
                if let Some(ch) = slot.and_then(|s| s.channel) {
                    self.channels.remove(&ch);
                    self.retransmit.forget(ch);
                    self.send(ch, frame::CLOSE, &[]);
                }
            }
            Cmd::TunnelOpen { port, host, tx, reply } => {
                let seq = self.next_tunnel;
                self.next_tunnel = self.next_tunnel.wrapping_add(1).max(1) & 0x7fff_ffff;
                let channel = 0x8000_0000 | seq;
                let mut params = json!({ "port": port, "channel": channel });
                if let Some(h) = host {
                    params["host"] = json!(h);
                }
                self.request("tunnel.open", params, Pending::Tunnel { channel, tx, reply });
            }
            Cmd::TunnelData { channel, data } => {
                if self.tunnels.contains_key(&channel) {
                    self.send(channel, frame::DATA, &data);
                }
            }
            Cmd::TunnelClose { channel } => {
                if self.tunnels.remove(&channel).is_some() {
                    self.send(channel, frame::CLOSE, &[]);
                }
            }
            Cmd::Reconnect => return Some(End::Reconnect),
            Cmd::Disconnect => return Some(End::Disconnect),
            Cmd::Shutdown => return Some(End::Shutdown),
        }
        None
    }

    fn channel_of(&self, id: u64, epoch: u64) -> Option<u32> {
        let slots = self.shared.slots.lock().unwrap();
        slots.get(&id).filter(|s| s.epoch == epoch && !s.closed).and_then(|s| s.channel)
    }

    fn input(&mut self, id: u64, epoch: u64, seq: u64, bytes: Vec<u8>, automatic: bool) {
        let (ch, automatic_ok) = {
            let slots = self.shared.slots.lock().unwrap();
            match slots.get(&id).filter(|s| s.epoch == epoch && !s.closed) {
                Some(s) => match s.channel {
                    Some(ch) => (ch, s.automatic_input),
                    None => return,
                },
                None => return,
            }
        };
        if automatic {
            let kind = if automatic_ok { frame::AUTOMATIC_INPUT } else { frame::DATA };
            self.send(ch, kind, &bytes);
            return;
        }
        if seq == 0 {
            self.send(ch, frame::DATA, &bytes);
            return;
        }
        if self.features.key_datagrams
            && let Some(c) = &self.quic
        {
            let dg = KeyDatagram { channel: ch, seq, bytes };
            if let Ok(encoded) = dg.encode()
                && encoded.len() <= MAX_DATAGRAM_BYTES
                && c.send_datagram(encoded.into()).is_ok()
            {
                self.retransmit.push(dg, Instant::now());
                return;
            }
            // Too big for a datagram (a paste), or datagrams unavailable: the stream, same number.
            self.send(ch, frame::INPUT_SEQ, &frame::encode_input_seq(seq, &dg.bytes));
            return;
        }
        self.send(ch, frame::INPUT_SEQ, &frame::encode_input_seq(seq, &bytes));
    }

    fn retransmit_due(&mut self) {
        let Some(c) = self.quic.clone() else { return };
        for dg in self.retransmit.due(Instant::now(), RETRANSMIT_INTERVAL) {
            if let Ok(encoded) = dg.encode() {
                let _ = c.send_datagram(encoded.into());
            }
        }
        // Keys whose datagram never got an ACK go on the reliable stream with
        // the same number; the core's ledger delivers each number once.
        for ch in self.retransmit.exhausted_channels() {
            for dg in self.retransmit.take_exhausted(ch) {
                if self.channels.contains_key(&ch) {
                    self.send(ch, frame::INPUT_SEQ, &frame::encode_input_seq(dg.seq, &dg.bytes));
                }
            }
        }
    }

    fn datagram(&mut self, raw: &[u8]) {
        if let Ok(Datagram::EchoSync(ack)) = Datagram::decode(raw) {
            self.retransmit.ack(ack.channel, ack.ack_seq);
            self.pty_state(ack.channel, ack.flags, ack.ack_seq);
        }
    }

    fn pty_state(&mut self, ch: u32, flags: u8, ack_seq: u64) {
        let Some(&id) = self.channels.get(&ch) else { return };
        // The stream and the datagram ACK report the same watermark: pass each change on once.
        let last = self.last_pty.get(&ch).copied();
        if last.is_some_and(|(f, a)| f == flags && a >= ack_seq) {
            return;
        }
        let ack = last.map_or(ack_seq, |(_, a)| a.max(ack_seq));
        self.last_pty.insert(ch, (flags, ack));
        self.to_slot(
            id,
            TermEvent::PtyState {
                echo: flags & frame::PTY_ECHO != 0,
                icanon: flags & frame::PTY_ICANON != 0,
                ack_seq: ack,
            },
        );
    }

    fn to_slot(&self, id: u64, event: TermEvent) {
        if let Some(slot) = self.shared.slots.lock().unwrap().get(&id) {
            let _ = slot.tx.send(event);
        }
    }

    fn health(&mut self) -> Option<End> {
        let c = self.quic.clone()?;
        let st = c.stats();
        let (sent, lost) = (st.path.sent_packets, st.path.lost_packets);
        let (ds, dl) = (sent.saturating_sub(self.stats.0), lost.saturating_sub(self.stats.1));
        self.stats = (sent, lost);
        let loss_bps = (dl * 10_000).checked_div(ds).map_or(0, |v| v.min(10_000) as u32);
        let rtt = self.rtt().unwrap_or(0);
        // The core's thresholds (quic/tcp.rs TransportSelector): severe loss, or a
        // slow and lossy path, three seconds running.
        let severe = loss_bps >= 500 || (rtt >= 250 && loss_bps >= 200);
        self.severe = if severe { self.severe + 1 } else { 0 };
        {
            let mut inner = self.shared.inner.lock().unwrap();
            if let ConnectionState::Connected { rtt_ms, .. } = &mut inner.state {
                *rtt_ms = Some(rtt);
            }
        }
        if self.severe >= 3 && self.has_tcp {
            return Some(End::Migrate(Transport::TcpTls));
        }
        None
    }

    fn frame(&mut self, f: frame::Frame) {
        if f.channel == 0 {
            match f.kind {
                frame::DATA => self.reply(&f.payload),
                frame::PING if f.payload.len() == 8 => self.send(0, frame::PONG, &f.payload),
                _ => {}
            }
            return;
        }
        if Some(f.channel) == self.events_channel {
            if f.kind == frame::DATA {
                self.send(f.channel, frame::CREDIT, &(f.payload.len() as u32).to_le_bytes());
                self.events(&f.payload);
            }
            return;
        }
        if let Some(tx) = self.tunnels.get(&f.channel) {
            match f.kind {
                frame::DATA => {
                    if !f.payload.is_empty() {
                        self.send(f.channel, frame::CREDIT, &(f.payload.len() as u32).to_le_bytes());
                        if tx.send(Some(f.payload)).is_err() {
                            self.tunnels.remove(&f.channel);
                            self.send(f.channel, frame::CLOSE, &[]);
                        }
                    }
                }
                frame::CLOSE => {
                    let _ = tx.send(None);
                    self.tunnels.remove(&f.channel);
                }
                _ => {}
            }
            return;
        }
        let Some(&id) = self.channels.get(&f.channel) else {
            // On QUIC with per-channel uni streams, a stream's initial frame can
            // overtake the stream-0 attach/subscribe reply; buffer briefly while
            // any channel-opening RPC is in flight.
            if self.features.per_channel_streams
                && self
                    .pending
                    .values()
                    .any(|p| matches!(p, Pending::Attach { .. } | Pending::Subscribe | Pending::Tunnel { .. }))
            {
                let q = self.early_frames.entry(f.channel).or_default();
                if q.len() < 256 {
                    q.push(f);
                }
            }
            return;
        };
        let event = match f.kind {
            frame::DATA => TermEvent::Output(f.payload),
            frame::PTY_STATE => {
                let (flags, ack) = frame::decode_pty_state(&f.payload).unwrap_or((0, 0));
                self.retransmit.ack(f.channel, ack);
                self.pty_state(f.channel, flags, ack);
                return;
            }
            frame::READY => match frame::decode_ready(&f.payload) {
                Some((cols, rows, lines)) => TermEvent::Ready { cols, rows, lines },
                None => return,
            },
            frame::HISTORY => match frame::decode_history(&f.payload) {
                Some((lines, cols, vt)) => TermEvent::History { lines, cols, vt: vt.to_vec() },
                None => return,
            },
            frame::HISTORY_END => match f.payload.get(..4) {
                Some(b) => TermEvent::HistoryEnd { lines: u32::from_le_bytes(b.try_into().unwrap()) },
                None => return,
            },
            frame::RESIZE => match frame::decode_resize(&f.payload) {
                Some((cols, rows)) => TermEvent::Resized { cols, rows },
                None => return,
            },
            frame::CLOSE => {
                let why: Value = serde_json::from_slice(&f.payload).unwrap_or(Value::Null);
                self.channels.remove(&f.channel);
                self.retransmit.forget(f.channel);
                self.last_pty.remove(&f.channel);
                let mut slots = self.shared.slots.lock().unwrap();
                if let Some(slot) = slots.get_mut(&id) {
                    slot.closed = true;
                    slot.channel = None;
                    let _ = slot.tx.send(TermEvent::Closed {
                        reason: why["reason"].as_str().unwrap_or("closed").to_string(),
                        exit_code: why["exit_code"].as_i64().map(|c| c as i32),
                    });
                }
                return;
            }
            _ => return,
        };
        self.to_slot(id, event);
    }

    fn reply(&mut self, payload: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<Value>(payload) else { return };
        let Some(id) = msg["id"].as_u64() else { return };
        let Some(pending) = self.pending.remove(&id) else { return };
        let result = match msg.get("error") {
            Some(e) => Err(rpc_error(e)),
            None => Ok(msg["result"].clone()),
        };
        match pending {
            Pending::External(tx) => {
                let _ = tx.send(result);
            }
            Pending::Subscribe => match result {
                Ok(r) => {
                    self.events_channel = r["channel"].as_u64().map(|c| c as u32);
                    self.terminals = Terminals::from_snapshot(&r);
                    crate::logcat::info(&format!(
                        "{}: subscribed (events channel {:?}, {} terminals)",
                        self.shared.who(),
                        self.events_channel,
                        self.terminals.live().len()
                    ));
                    if let Some(ch) = self.events_channel {
                        self.send(ch, frame::CREDIT, &(1u32 << 20).to_le_bytes());
                        if let Some(early) = self.early_frames.remove(&ch) {
                            for f in early {
                                self.frame(f);
                            }
                        }
                    }
                    self.prune_early_frames();
                    self.publish_terminals();
                }
                Err(e) => {
                    crate::logcat::error(&format!("{}: events.subscribe refused: {e}", self.shared.who()));
                    self.prune_early_frames();
                    self.shared.emit(Event::Core {
                        kind: "subscribe_failed".into(),
                        terminal: None,
                        data: json!(e.message),
                    });
                }
            },
            Pending::Layout => {
                // A core without doc.get, or no layout written: no desktop spaces.
                let layout = result.ok().map(|r| r["value"].clone()).unwrap_or(Value::Null);
                self.shared.set_layout(layout);
            }
            Pending::Tunnel { channel, tx, reply } => match result {
                Ok(_) => {
                    self.tunnels.insert(channel, tx);
                    self.send(channel, frame::CREDIT, &(256u32 * 1024).to_le_bytes());
                    if let Some(early) = self.early_frames.remove(&channel) {
                        for f in early {
                            self.frame(f);
                        }
                    }
                    self.prune_early_frames();
                    let _ = reply.send(Ok(channel));
                }
                Err(e) => {
                    self.early_frames.remove(&channel);
                    self.prune_early_frames();
                    let _ = reply.send(Err(e));
                }
            },
            Pending::Attach { id, epoch, resumed, reply } => {
                let mut slots = self.shared.slots.lock().unwrap();
                let Some(slot) = slots.get_mut(&id).filter(|s| s.epoch == epoch) else {
                    // Detached meanwhile: close the stream we just got.
                    drop(slots);
                    if let Ok(r) = &result
                        && let Some(ch) = r["channel"].as_u64()
                    {
                        let ch = ch as u32;
                        self.early_frames.remove(&ch);
                        self.send(ch, frame::CLOSE, &[]);
                    }
                    self.prune_early_frames();
                    if let Some(tx) = reply {
                        let _ = tx.send(Err(Error::new(ErrorKind::NotConnected, "detached")));
                    }
                    return;
                };
                match result {
                    Ok(r) => {
                        let Some(ch) = r["channel"].as_u64().map(|c| c as u32) else {
                            drop(slots);
                            self.prune_early_frames();
                            if let Some(tx) = reply {
                                let _ = tx.send(Err(Error::new(
                                    ErrorKind::Rpc("bad_reply".into()),
                                    "attach returned no channel",
                                )));
                            }
                            return;
                        };
                        slot.channel = Some(ch);
                        slot.next_seq = 1;
                        slot.regina_echo = self.features.regina_echo;
                        slot.automatic_input = self.features.automatic_input && r["automatic_input"] == true;
                        if resumed {
                            let _ = slot.tx.send(TermEvent::Resumed);
                        }
                        drop(slots);
                        self.channels.insert(ch, id);
                        self.last_pty.remove(&ch);
                        if let Some(early) = self.early_frames.remove(&ch) {
                            for f in early {
                                self.frame(f);
                            }
                        }
                        self.prune_early_frames();
                        if let Some(tx) = reply {
                            let _ = tx.send(Ok(()));
                        }
                    }
                    Err(e) => {
                        if resumed {
                            slot.closed = true;
                            let reason = match &e.kind {
                                ErrorKind::Rpc(k) => k.clone(),
                                _ => "gone".into(),
                            };
                            let _ = slot.tx.send(TermEvent::Closed { reason, exit_code: None });
                        }
                        drop(slots);
                        self.prune_early_frames();
                        if let Some(tx) = reply {
                            let _ = tx.send(Err(e));
                        }
                    }
                }
            }
        }
    }

    fn prune_early_frames(&mut self) {
        if !self.early_frames.is_empty()
            && !self
                .pending
                .values()
                .any(|p| matches!(p, Pending::Attach { .. } | Pending::Subscribe | Pending::Tunnel { .. }))
        {
            self.early_frames.clear();
        }
    }

    fn publish_terminals(&self) {
        self.shared.set_terminals(self.terminals.live());
    }

    fn events(&mut self, bytes: &[u8]) {
        let pushed = self.terminals.push(bytes);
        for (kind, terminal, data) in pushed.events {
            if kind.starts_with("block.") {
                self.shared.bump_blocks();
            }
            self.shared.emit(Event::Core { kind, terminal, data });
        }
        if pushed.terminals {
            self.publish_terminals();
        }
        if pushed.layout {
            self.request("doc.get", json!({"name": model::LAYOUT_DOC}), Pending::Layout);
        }
    }
}

struct ClientTunnel {
    channel: u32,
    cmd: tmpsc::UnboundedSender<Cmd>,
    rx: mpsc::Receiver<Option<Vec<u8>>>,
    closed: bool,
}

impl Drop for ClientTunnel {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.cmd.send(Cmd::TunnelClose { channel: self.channel });
        }
    }
}

struct ClientTunnelReader {
    rx: mpsc::Receiver<Option<Vec<u8>>>,
}

impl crate::forward::TunnelReader for ClientTunnelReader {
    fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        match self.rx.recv() {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            Ok(None) | Err(_) => Ok(None),
        }
    }
}

struct ClientTunnelWriter {
    channel: u32,
    cmd: tmpsc::UnboundedSender<Cmd>,
    closed: bool,
}

impl crate::forward::TunnelWriter for ClientTunnelWriter {
    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.cmd
            .send(Cmd::TunnelData {
                channel: self.channel,
                data: data.to_vec(),
            })
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client closed"))
    }

    fn shutdown_write(&mut self) {
        let _ = self.cmd.send(Cmd::TunnelData {
            channel: self.channel,
            data: Vec::new(),
        });
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd.send(Cmd::TunnelClose { channel: self.channel });
        }
    }
}

impl Drop for ClientTunnelWriter {
    fn drop(&mut self) {
        crate::forward::TunnelWriter::close(self);
    }
}

impl crate::forward::TunnelStream for ClientTunnel {
    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.cmd
            .send(Cmd::TunnelData {
                channel: self.channel,
                data: data.to_vec(),
            })
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client closed"))
    }

    fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        match self.rx.recv() {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            Ok(None) | Err(_) => Ok(None),
        }
    }

    fn shutdown_write(&mut self) {
        let _ = self.cmd.send(Cmd::TunnelData {
            channel: self.channel,
            data: Vec::new(),
        });
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd.send(Cmd::TunnelClose { channel: self.channel });
        }
    }

    fn into_split(mut self: Box<Self>) -> (Box<dyn crate::forward::TunnelReader>, Box<dyn crate::forward::TunnelWriter>) {
        self.closed = true;
        let ch = self.channel;
        let cmd = self.cmd.clone();
        // Move rx out by swapping with a dummy channel.
        let (_, dummy_rx) = mpsc::channel();
        let rx = std::mem::replace(&mut self.rx, dummy_rx);
        (
            Box::new(ClientTunnelReader { rx }),
            Box::new(ClientTunnelWriter {
                channel: ch,
                cmd,
                closed: false,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `terminal.run` names the machine only when one was asked for: a None or
    /// empty `on` is left out of the params entirely, never sent as null.
    #[test]
    fn the_create_params_name_the_machine_only_when_there_is_one() {
        let spec = NewTerminal {
            argv: Vec::new(),
            cwd: Some("/w".into()),
            cols: 80,
            rows: 24,
            space: Some("sp1".into()),
            tab: None,
            on: Some("buildbox".into()),
        };
        let params = create_params(&spec);
        assert_eq!(params["on"], json!("buildbox"));
        assert_eq!(params["cwd"], json!("/w"));
        assert_eq!(params["labels"], json!({"regina.space": "sp1"}));
        assert_eq!(params["size"], json!({"cols": 80, "rows": 24}));

        let none = create_params(&NewTerminal { on: None, ..spec.clone() });
        assert!(none.get("on").is_none(), "no machine named: no on at all, not null: {none}");
        let empty = create_params(&NewTerminal { on: Some(String::new()), ..spec });
        assert!(empty.get("on").is_none(), "an empty name is no machine: {empty}");
    }

    #[test]
    fn backoff_grows_to_its_cap_with_jitter() {
        let o = Options::default();
        let first = backoff(&o, 1).as_millis();
        assert!((400..=600).contains(&first), "{first}");
        let tenth = backoff(&o, 10).as_millis();
        assert!((24_000..=36_000).contains(&tenth), "{tenth}");
        assert!(backoff(&o, 200).as_millis() <= 36_000);
    }

    #[test]
    fn transport_preference_falls_back_and_remembers() {
        let mut host = Host {
            name: "h".into(),
            address: "a:1".into(),
            tcp_address: Some("a:2".into()),
            ..Host::default()
        };
        let mut c = Choice { quic_failures: 0, on_tcp_since: None };
        assert_eq!(c.preferred(&host, None), Transport::Quic);
        c.quic_failures = 2;
        assert_eq!(c.preferred(&host, None), Transport::TcpTls, "two QUIC failures in a row: start with TCP");
        assert_eq!(c.preferred(&host, Some(Transport::Quic)), Transport::Quic);
        host.tcp_address = None;
        assert_eq!(c.preferred(&host, Some(Transport::TcpTls)), Transport::Quic, "nothing to fall back to");
        assert_eq!(c.preferred(&host, None), Transport::Quic);
    }

    /// The schedule covers every address on every transport, QUIC leads with
    /// TCP a head start behind, later addresses start a stagger later (a dead
    /// first address cannot eat the attempt), and what worked last is first.
    #[test]
    fn the_plan_races_every_address_and_transport() {
        let o = Options::default();
        let host = Host {
            name: "h".into(),
            address: "100.64.0.7:4433".into(),
            tcp_address: Some("100.64.0.7:4434".into()),
            quic_candidates: vec!["100.64.0.7:4433".into(), "192.168.1.5:4433".into()],
            tcp_candidates: vec!["100.64.0.7:4434".into(), "192.168.1.5:4434".into()],
            ..Host::default()
        };
        let p = plan(&host, &o, Transport::Quic);
        assert_eq!(p.len(), 4, "{:?}", p.iter().map(|p| (&p.addr, p.transport)).collect::<Vec<_>>());
        assert_eq!((p[0].addr.as_str(), p[0].transport, p[0].delay), ("100.64.0.7:4433", Transport::Quic, Duration::ZERO));
        assert_eq!(
            (p[1].addr.as_str(), p[1].transport, p[1].delay),
            ("100.64.0.7:4434", Transport::TcpTls, o.tcp_head_start),
            "TCP joins QUIC after the head start"
        );
        assert_eq!((p[2].addr.as_str(), p[2].delay), ("192.168.1.5:4433", o.candidate_stagger));
        assert_eq!((p[3].transport, p[3].delay), (Transport::TcpTls, o.candidate_stagger + o.tcp_head_start));
        assert_eq!(p[0].timeout, o.quic_budget);
        assert_eq!(p[1].timeout, o.tcp_budget);
        // On the TCP fallback TCP leads, QUIC a head start behind.
        let p = plan(&host, &o, Transport::TcpTls);
        let first_tcp = p.iter().find(|p| p.transport == Transport::TcpTls && p.addr == "100.64.0.7:4434").unwrap();
        let first_quic = p.iter().find(|p| p.transport == Transport::Quic && p.addr == "100.64.0.7:4433").unwrap();
        assert_eq!(first_tcp.delay, Duration::ZERO);
        assert_eq!(first_quic.delay, o.tcp_head_start);
        // The address that worked last starts at once, whatever its transport.
        let mut host = host;
        host.last_good = Some(LastGood { address: "192.168.1.5:4434".into(), transport: Transport::TcpTls });
        let p = plan(&host, &o, Transport::Quic);
        let good = p.iter().find(|p| p.addr == "192.168.1.5:4434").unwrap();
        assert_eq!(good.delay, Duration::ZERO, "the address known to be reachable is tried first");
        // A host with one address and no fallback: one attempt, the QUIC one.
        let old = Host { address: "10.0.0.2:4433".into(), ..Host::default() };
        let p = plan(&old, &o, Transport::Quic);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].transport, p[0].delay), (Transport::Quic, Duration::ZERO));
    }

    /// The bound on a whole attempt covers its slowest plan (an ssh dial behind
    /// its head start, a late candidate's stagger) plus the name lookups.
    #[test]
    fn an_attempt_is_bounded_by_its_slowest_plan() {
        let host = Host {
            name: "h".into(),
            address: "10.0.0.1:4433".into(),
            quic_candidates: vec!["10.0.0.1:4433".into(), "10.0.0.2:4433".into(), "10.0.0.3:4433".into()],
            tcp_address: Some("10.0.0.1:4434".into()),
            ssh: Some(SshRoute { target: "box".into(), via: false, session: None }),
            ..Host::default()
        };
        let o = Options::default();
        let plans = plan(&host, &o, Transport::Quic);
        let d = attempt_deadline(&plans, Duration::from_secs(3));
        // ssh: 4 s behind, 25 s of its own; then 3 s of lookups and 5 s of margin.
        assert_eq!(d, o.ssh_delay + o.ssh_budget + Duration::from_secs(3) + Duration::from_secs(5));
        for p in &plans {
            assert!(p.delay + p.timeout < d);
        }
        assert_eq!(attempt_deadline(&[], Duration::from_secs(1)), Duration::from_secs(6));
    }

    #[test]
    fn features_read_from_hello_and_old_cores_lack_them() {
        let new = json!({"version": "rgn 0.1.27", "core": {"id": "c1", "name": "box"}, "features": ["regina_echo", "terminal_complete", "automatic_input", "deferred_history"]});
        let f = features_of(&new, true, true);
        assert!(
            f.regina_echo
                && f.terminal_complete
                && f.automatic_input
                && f.deferred_history
                && f.key_datagrams
                && f.per_channel_streams
        );
        assert_eq!(regina_wire::hello::version(&f.version), (0, 1, 27));
        let old = json!({"version": "0.1.19", "core": {"id": "c1", "name": "box"}, "features": ["framed", "attach"]});
        let f = features_of(&old, false, false);
        assert!(
            !f.regina_echo && !f.terminal_complete && !f.automatic_input && !f.key_datagrams && !f.per_channel_streams
        );
    }

    /// A core lists features this client does not know (`project_icon`, anything later): they are
    /// kept for the app to read and change nothing else.
    #[test]
    fn features_this_client_does_not_know_are_kept_and_ignored() {
        let hello = json!({"version": "0.1.42", "core": {"id": "c1", "name": "box"}, "later_field": {"x": 1},
            "features": ["regina_echo", "terminal_complete", "project_icon", "something_from_2030"]});
        let f = features_of(&hello, false, false);
        assert!(f.regina_echo && f.terminal_complete);
        assert!(f.all.iter().any(|x| x == "project_icon") && f.all.iter().any(|x| x == "something_from_2030"));
        let old = json!({"version": "0.1.41", "core": {"id": "c1", "name": "box"}, "features": ["regina_echo"]});
        assert!(!features_of(&old, false, false).all.iter().any(|x| x == "project_icon"));
    }

    fn ssh_route(target: &str) -> SshRoute {
        SshRoute { target: target.into(), ..SshRoute::default() }
    }

    /// A socket path names exactly one core: nothing else is dialled, and no
    /// forced transport can send it to the network.
    #[test]
    fn a_local_host_is_only_local() {
        let o = Options::default();
        let host = Host {
            name: "here".into(),
            address: "100.64.0.7:4433".into(),
            tcp_address: Some("100.64.0.7:4434".into()),
            local_socket: Some("/run/regina/core.sock".into()),
            ssh: Some(ssh_route("can@rohan")),
            ..Host::default()
        };
        assert!(host.direct(), "the candidates are still there, they are just not used");
        assert_eq!(host.local(), Some("/run/regina/core.sock"));
        let p = plan(&host, &o, Transport::Local);
        assert_eq!(p.len(), 1, "nothing else is planned: {:?}", p.iter().map(|p| p.transport).collect::<Vec<_>>());
        assert_eq!(p[0].transport, Transport::Local);
        assert_eq!(p[0].addr, "/run/regina/core.sock");
        assert_eq!(p[0].delay, Duration::ZERO);
        assert_eq!(p[0].timeout, o.local_budget);
        assert!(p[0].ssh.is_none());
        let mut c = Choice { quic_failures: 0, on_tcp_since: None };
        assert_eq!(c.preferred(&host, None), Transport::Local);
        assert_eq!(
            c.preferred(&host, Some(Transport::TcpTls)),
            Transport::Local,
            "a forced transport means nothing here"
        );
        // A host with a direct path but no local socket keeps the old rule.
        let host = Host { local_socket: None, ..host };
        c.quic_failures = 2;
        assert_eq!(c.preferred(&host, None), Transport::TcpTls);
        // An empty socket path is no socket at all.
        let host = Host { local_socket: Some(String::new()), ..host };
        assert_eq!(plan(&host, &o, Transport::Quic)[0].transport, Transport::Quic);
    }

    /// A host with only ssh has nothing to race: ssh starts at once and keeps
    /// its own budget (ssh may have to start, resolve and run a shell first).
    #[test]
    fn an_ssh_only_host_starts_ssh_at_once() {
        let o = Options::default();
        let host = Host { name: "box".into(), ssh: Some(ssh_route("can@rohan")), ..Host::default() };
        assert!(!host.direct());
        let p = plan(&host, &o, Transport::Ssh);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].transport, p[0].addr.as_str()), (Transport::Ssh, "can@rohan"));
        assert_eq!(p[0].delay, Duration::ZERO);
        assert_eq!(p[0].timeout, o.ssh_budget);
        assert!(o.ssh_budget > o.connect_timeout, "ssh is not capped by the direct budget");
        assert_eq!(p[0].ssh.as_ref().expect("the route rides with the plan").target, "can@rohan");
        let c = Choice { quic_failures: 0, on_tcp_since: None };
        assert_eq!(c.preferred(&host, None), Transport::Ssh);
        assert_eq!(c.preferred(&host, Some(Transport::Quic)), Transport::Ssh);
    }

    /// A host with both keeps its direct path first and lets ssh start only
    /// after the direct path had its chance.
    #[test]
    fn ssh_waits_behind_a_direct_path() {
        let o = Options::default();
        let host = Host {
            name: "box".into(),
            address: "100.64.0.7:4433".into(),
            tcp_address: Some("100.64.0.7:4434".into()),
            ssh: Some(ssh_route("can@rohan")),
            ..Host::default()
        };
        let p = plan(&host, &o, Transport::Quic);
        assert!(p[0].transport == Transport::Quic && p[0].delay == Duration::ZERO, "the direct path still leads");
        let ssh = p.iter().find(|p| p.transport == Transport::Ssh).expect("ssh is still a way in");
        assert_eq!(ssh.delay, o.ssh_delay);
        assert_eq!(ssh.timeout, o.ssh_budget);
        // It is last: an attempt that gets through directly never starts it.
        assert_eq!(p.last().map(|p| p.transport), Some(Transport::Ssh));
        let c = Choice { quic_failures: 0, on_tcp_since: None };
        assert_eq!(c.preferred(&host, None), Transport::Quic);
        // The way in that worked last starts at once.
        let mut host = host;
        host.last_good = Some(LastGood { address: "can@rohan".into(), transport: Transport::Ssh });
        let p = plan(&host, &o, Transport::Quic);
        let ssh = p.iter().find(|p| p.transport == Transport::Ssh).unwrap();
        assert_eq!(ssh.delay, Duration::ZERO);
    }

    #[test]
    fn set_layout_and_set_terminals_release_inner_lock_before_emit_and_bump_revisions() {
        let shared = Shared {
            host: Mutex::new(Host::default()),
            options: Options::default(),
            inner: Mutex::new(Inner {
                state: ConnectionState::Idle,
                terminals: Vec::new(),
                layout: Value::Null,
                history: VecDeque::new(),
                workspaces_rev: 1,
                history_rev: 1,
                blocks_rev: 1,
            }),
            listener: RwLock::new(None),
            slots: Mutex::new(HashMap::new()),
            next_slot: AtomicU64::new(1),
            io_thread: OnceLock::new(),
            serial: 1,
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_c = events.clone();
        *shared.listener.write().unwrap() = Some(Box::new(move |ev| {
            events_c.lock().unwrap().push(ev.clone());
        }));

        shared.set_layout(serde_json::json!({"spaces": []}));
        {
            let inner = shared.inner.lock().unwrap();
            assert_eq!(inner.workspaces_rev, 2);
            assert_eq!(inner.history_rev, 2);
        }

        shared.set_terminals(Vec::new());
        {
            let inner = shared.inner.lock().unwrap();
            assert_eq!(inner.workspaces_rev, 3);
            assert_eq!(inner.history_rev, 4);
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![Event::Workspaces, Event::Terminals, Event::Workspaces]
        );
    }

    #[test]
    fn bound_overrun_retries_immediately_then_rebuilds_runtime_then_backs_off() {
        // First overrun (e.g. waking from an OS freeze across `deadline`): retry at once.
        assert_eq!(bound_overrun_action(1, false), BoundOverrunAction::RetryNow);
        // Second consecutive overrun without a normal dial: rebuild the Tokio runtime.
        assert_eq!(bound_overrun_action(2, false), BoundOverrunAction::RebuildRuntime);
        // Even a freshly rebuilt runtime overrunning must surface the timeout and back off.
        assert_eq!(bound_overrun_action(1, true), BoundOverrunAction::FailAndBackoff);
        assert_eq!(bound_overrun_action(2, true), BoundOverrunAction::FailAndBackoff);
    }

    #[test]
    fn early_quic_frames_for_pending_tunnel_are_buffered_and_drained_on_reply() {
        let shared = Arc::new(Shared {
            host: Mutex::new(Host::default()),
            options: Options::default(),
            inner: Mutex::new(Inner {
                state: ConnectionState::Idle,
                terminals: Vec::new(),
                layout: Value::Null,
                history: VecDeque::new(),
                workspaces_rev: 1,
                history_rev: 1,
                blocks_rev: 1,
            }),
            listener: RwLock::new(None),
            slots: Mutex::new(HashMap::new()),
            next_slot: AtomicU64::new(1),
            io_thread: OnceLock::new(),
            serial: 1,
        });
        let (out_tx, mut out_rx) = tmpsc::unbounded_channel();
        let mut session = Session {
            shared: &shared,
            write: out_tx,
            quic: None,
            features: Features {
                per_channel_streams: true,
                ..Features::default()
            },
            transport: Transport::Quic,
            pending: HashMap::new(),
            next_id: 1,
            events_channel: None,
            terminals: Terminals::from_snapshot(&Value::Null),
            channels: HashMap::new(),
            tunnels: HashMap::new(),
            next_tunnel: 1,
            early_frames: HashMap::new(),
            retransmit: RetransmitQueue::default(),
            last_rx: Instant::now(),
            last_pty: HashMap::new(),
            has_tcp: false,
            severe: 0,
            stats: (0, 0),
            probe_ok: 0,
        };

        let channel = 0x8000_0007u32;
        let (data_tx, data_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        session.pending.insert(
            42,
            Pending::Tunnel {
                channel,
                tx: data_tx,
                reply: reply_tx,
            },
        );

        // Simulate QUIC per-channel DATA and CLOSE overtaking the stream-0 RPC reply.
        session.frame(frame::Frame {
            channel,
            kind: frame::DATA,
            payload: b"hello".to_vec(),
        });
        session.frame(frame::Frame {
            channel,
            kind: frame::CLOSE,
            payload: Vec::new(),
        });
        assert_eq!(session.early_frames.get(&channel).map(Vec::len), Some(2));
        assert!(data_rx.try_recv().is_err());

        // Now the stream-0 `tunnel.open` RPC reply arrives.
        let reply_bytes = serde_json::to_vec(&json!({
            "id": 42,
            "result": { "channel": channel }
        }))
        .unwrap();
        session.reply(&reply_bytes);

        assert_eq!(reply_rx.try_recv().unwrap().unwrap(), channel);
        assert_eq!(data_rx.try_recv().unwrap(), Some(b"hello".to_vec()));
        assert_eq!(data_rx.try_recv().unwrap(), None);
        assert!(session.early_frames.is_empty());
        assert!(!session.tunnels.contains_key(&channel));

        // Initial CREDIT + replenished CREDIT for the drained DATA frame were both sent.
        let mut dec = frame::Decoder::default();
        let mut credits = Vec::new();
        while let Ok(bytes) = out_rx.try_recv() {
            dec.push(&bytes);
            while let Some(f) = dec.next_frame().unwrap() {
                if f.channel == channel && f.kind == frame::CREDIT && f.payload.len() == 4 {
                    credits.push(u32::from_le_bytes(f.payload.try_into().unwrap()));
                }
            }
        }
        assert_eq!(credits, vec![256 * 1024, 5]);
    }
}
