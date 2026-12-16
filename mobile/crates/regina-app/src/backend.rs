//! The `Backend` seam: everything the screens ask of a remote core. It mirrors
//! regina-client's polled front, `regina_client::port::Network` (one connection
//! per host, numbered requests answered as events): connect a paired host and
//! follow its state, list its workspaces and terminals with their metadata,
//! attach a terminal and send it input, resize, create, rename and close
//! terminals, disconnect. [`crate::mock::MockBackend`] implements it for
//! development and the tests; [`crate::real::RealBackend`] adapts the real
//! client through the [`crate::real::ClientPort`] seam, which the data crate
//! implements over `Network`.
//!
//! The trait is polled, not callback-driven: the view asks again on a timer
//! (and on the network's wake-up topic), the backend answers from what its
//! connection thread has gathered by then. `poll` drains what happened since
//! the last call. Requests that wait for the core (attach, create, close,
//! rename) are sent at once and answered later, as events: the UI thread never
//! blocks on a round trip, and the screens show the pending state meanwhile.

use crate::layout::{Document, Op as LayoutOp};
use crate::model::{ConnectionState, HostConfig, HostId, Status, TerminalKey, Transport, Workspace};
use crate::screen::Screen;

/// Why a backend call did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendError {
    /// The host is not paired with this backend, or not connected.
    NotConnected(HostId),
    /// No such terminal or workspace (closed meanwhile).
    NotFound(String),
    /// The core refused (read-only client key, a bad request).
    Refused(String),
    /// This build cannot do it (the transport is not linked, a core too old
    /// for the feature).
    Unsupported(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::NotConnected(h) => write!(f, "{h} is not connected"),
            BackendError::NotFound(what) => write!(f, "{what} no longer exists"),
            BackendError::Refused(why) => write!(f, "the host refused: {why}"),
            BackendError::Unsupported(why) => f.write_str(why),
        }
    }
}

/// What the core says about itself once connected (its `hello`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ServerInfo {
    /// `rgn 0.1.26`: the version line as sent.
    pub version: String,
    /// The hello's feature list (`regina_echo`, ...).
    pub features: Vec<String>,
    /// The machine's name as the core knows it.
    pub machine: String,
    /// The core's permanent id.
    pub core_id: String,
    /// The core user's home directory, to shorten cwds (empty when the core
    /// does not report one; cwds then show in full).
    pub home: String,
    /// The certificate fingerprint the connection verified (lowercase hex).
    pub cert_sha256: String,
}

/// A connection's health, for Settings › Developer.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Diagnostics {
    pub transport: Option<Transport>,
    pub rtt_ms: Option<f64>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Why the connection runs over TCP (QUIC blocked, degraded) when it does.
    pub fallback_reason: String,
    pub server: ServerInfo,
    pub last_error: String,
}

/// What attaching a terminal gives the terminal screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    pub key: TerminalKey,
    pub cols: u16,
    pub rows: u16,
    /// Whether the core sends the echo side channel (`regina_echo`: PTY_STATE,
    /// input ACKs), which echo prediction needs.
    pub echo_channel: bool,
    /// The request went to the core and its answer comes later, as
    /// [`BackendEvent::Attached`] (the real client) or [`BackendEvent::Failed`].
    pub pending: bool,
}

impl Attached {
    /// Answered at once (the mock).
    pub fn ready(key: TerminalKey, cols: u16, rows: u16, echo_channel: bool) -> Self {
        Attached { key, cols, rows, echo_channel, pending: false }
    }
    /// Sent to the core; [`BackendEvent::Attached`] follows.
    pub fn pending(key: TerminalKey, cols: u16, rows: u16) -> Self {
        Attached { key, cols, rows, echo_channel: false, pending: true }
    }
}

/// Which request a [`BackendEvent::Failed`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Attach,
    Create,
    Close,
    Rename,
}

impl Op {
    pub fn word(self) -> &'static str {
        match self {
            Op::Attach => "attach",
            Op::Create => "create",
            Op::Close => "close",
            Op::Rename => "rename",
        }
    }
}

/// One frame of an attached terminal's stream, ready for the canvas's session
/// (regina-terminal's `StreamEvent`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermStream {
    /// VT bytes: the first paint, then live output.
    Output(Vec<u8>),
    /// The remote PTY's termios and the input watermark (a core with `regina_echo`).
    PtyState {
        echo: bool,
        icanon: bool,
        ack_seq: u64,
    },
    /// Deferred history: the screen is in, `lines` of history follow.
    Ready {
        cols: u16,
        rows: u16,
        lines: u32,
    },
    /// Deferred history rows, oldest first, `cols` wide.
    History {
        lines: u32,
        cols: u16,
        vt: Vec<u8>,
    },
    HistoryEnd {
        lines: u32,
    },
    /// The terminal's grid changed (another viewer resized it).
    Resized {
        cols: u16,
        rows: u16,
    },
    /// The connection dropped; the attachment resumes when it is back.
    Suspended,
    /// Attached again after a reconnect: a fresh first paint follows.
    Resumed,
    /// The stream is over (the program ended, or it was killed).
    Closed {
        reason: String,
        exit_code: Option<i32>,
    },
}

/// Something that happened since the last [`Backend::poll`].
#[derive(Clone, Debug, PartialEq)]
pub enum BackendEvent {
    State {
        host: HostId,
        state: ConnectionState,
    },
    /// The host's workspace or terminal list changed (added, closed, renamed, moved).
    Topology {
        host: HostId,
    },
    StatusChanged {
        key: TerminalKey,
        from: Status,
        to: Status,
    },
    /// The newest notice a terminal's program (or its hook) sent changed (its `seq` grew).
    Notice {
        key: TerminalKey,
    },
    /// A terminal's attach request was answered: its stream runs from now on.
    Attached {
        key: TerminalKey,
        echo_channel: bool,
    },
    /// A create was answered: the new terminal's address.
    Created {
        host: HostId,
        workspace: String,
        key: TerminalKey,
    },
    /// A request failed (the terminal went away, the core refused, ...).
    Failed {
        key: Option<TerminalKey>,
        op: Op,
        error: String,
    },
    /// One frame of an attached terminal's stream (the canvas's input).
    Term {
        key: TerminalKey,
        event: TermStream,
    },
    /// A core call made with [`Backend::rpc`] was answered (the result is JSON text).
    Rpc {
        host: HostId,
        token: u64,
        result: Result<String, String>,
    },
    /// A line for the connection log.
    Log {
        host: HostId,
        line: String,
    },
}

pub trait Backend {
    /// Starts dialling a paired host, refusing any certificate but `cert_sha256`.
    fn connect(&mut self, host: &HostConfig, now_ms: f64);
    fn disconnect(&mut self, host: &str);
    /// Forgets a host entirely (it was removed from the app).
    fn forget(&mut self, host: &str);
    fn state(&self, host: &str) -> ConnectionState;
    /// The address and transport that last completed a handshake for `host`,
    /// when the backend reports one: kept with the host so the next dial starts
    /// there. No secret is in it.
    fn last_good(&self, _host: &str) -> Option<(String, Transport)> {
        None
    }
    /// The connected host's workspaces with their terminals, in the core's order.
    fn workspaces(&self, host: &str) -> Vec<Workspace>;
    /// Monotonic revision of `workspaces(host)` when tracked by the backend;
    /// `None` means unknown (callers should treat as changed).
    fn workspaces_rev(&self, _host: &str) -> Option<u64> {
        None
    }
    fn server_info(&self, host: &str) -> Option<ServerInfo>;
    fn diagnostics(&self, host: &str) -> Diagnostics;
    /// Asks the core to attach `key` at `cols` x `rows`. With a real client
    /// the answer arrives later ([`BackendEvent::Attached`]); `attached.pending`
    /// says which.
    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError>;
    fn detach(&mut self, key: &TerminalKey);
    /// Sends input bytes; answers the input sequence number the core will ACK.
    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], now_ms: f64) -> Result<u64, BackendError>;
    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError>;
    /// Opens a new shell in a workspace; its key arrives as
    /// [`BackendEvent::Created`].
    fn create_terminal(&mut self, host: &str, workspace: &str, now_ms: f64) -> Result<(), BackendError>;
    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError>;
    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError>;
    /// The terminal's screen as styled runs (thumbnails, the placeholder canvas).
    fn screen(&self, key: &TerminalKey) -> Option<Screen>;
    /// Advances to `now_ms` and drains what happened since the last call.
    fn poll(&mut self, now_ms: f64) -> Vec<BackendEvent>;
    /// The host's spaces and tabs (its `regina-app` document), with our edits on it;
    /// `None` for a backend that has none.
    fn layout(&self, _host: &str) -> Option<LayoutState> {
        None
    }
    /// Edits the document (rename, close, move). They are applied again on a
    /// newer document when someone else wrote first.
    fn layout_edit(&mut self, _host: &str, _ops: Vec<LayoutOp>) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("This host does not keep spaces and tabs.".into()))
    }
    /// Opens a shell for a new space or tab and adds it to the document once the
    /// core answered; [`BackendEvent::Created`] follows.
    fn create_in(&mut self, _host: &str, _plan: NewIn, _now_ms: f64) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("This host does not keep spaces and tabs.".into()))
    }
    /// Calls a core method the seam has no typed request for (`machine.list`,
    /// `machine.add`); `params` is JSON text. The answer arrives later as
    /// [`BackendEvent::Rpc`] with the token this returns.
    fn rpc(&mut self, _host: &str, _method: &str, _params: String) -> Result<u64, BackendError> {
        Err(BackendError::Unsupported("This host cannot be asked for machines.".into()))
    }
    /// Runs a program (or a shell line) on the host's core or a machine it reaches (`machine.exec`). The
    /// answer arrives later as [`BackendEvent::Rpc`] with the token this returns, its output decoded to
    /// text ([`crate::exec::ExecOutput::parse`]). Nothing waits for it here.
    fn exec(&mut self, _host: &str, _call: crate::exec::ExecCall) -> Result<u64, BackendError> {
        Err(BackendError::Unsupported("This host cannot run commands.".into()))
    }
    /// A write that failed, once (shown as a toast).
    fn take_layout_error(&mut self, _host: &str) -> String {
        String::new()
    }
    /// A short name for Settings › Developer: `mock`, `regina-client`.
    fn kind(&self) -> &'static str;
}

/// A host's workspace document as the screens read it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LayoutState {
    pub doc: Document,
    /// Read from the core (false while loading, or when the core's document cannot be read).
    pub loaded: bool,
    /// Why it is not usable, when it is not.
    pub problem: String,
}

/// What a new shell is for.
#[derive(Clone, Debug, PartialEq)]
pub enum NewIn {
    /// A new space with its first tab, named `name` ("": by its folder), in `folder` ("": the core's default).
    /// `machine`: the machine the space is made on (its terminal's `on` and its own document), or `None` for the host core itself.
    Space { space: String, tab: String, pane: String, name: String, folder: String, machine: Option<String> },
    /// A new tab of `space`, at `at` (the end when none).
    Tab { space: String, tab: String, pane: String, name: String, folder: String, at: Option<usize> },
    /// A new pane beside `target` in `tab` of `space`: `pane` is its id in the tree, `container` the id a wrapper gets.
    Pane { space: String, tab: String, target: String, axis: crate::panes::Axis, pane: String, container: String, folder: String },
}
