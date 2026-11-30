//! The client's public types (the skeleton the other mobile lanes build on).

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A paired core.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// What the person calls it (defaults to the core's own name).
    pub name: String,
    /// QUIC (UDP) `host:port`.
    pub address: String,
    /// Pinned TLS-over-TCP `host:port`, tried when QUIC cannot get through.
    pub tcp_address: Option<String>,
    /// Lowercase hex SHA-256 of the core's certificate (DER).
    pub cert_pin: String,
    /// The bearer token sent before any call (`REGINA-AUTH`). A secret: the
    /// app keeps it in the platform keychain/keystore.
    pub token: String,
    /// The core's permanent id (`hello.core.id`) once known: a different core
    /// answering on the same address is refused.
    pub core_id: Option<String>,
}

/// Which transport a connection uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    Quic,
    TcpTls,
}

/// What the core said it supports (`hello`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features {
    /// The core's version line as sent (`0.1.26`, `hc 0.1.26`, `rgn 0.1.27`).
    pub version: String,
    pub core_id: String,
    pub core_name: String,
    /// `regina_echo`: INPUT_SEQ, PTY_STATE and input ACKs (echo prediction).
    pub regina_echo: bool,
    /// `ordered_key_datagrams` confirmed on this QUIC connection: keys go as datagrams.
    pub key_datagrams: bool,
    pub terminal_complete: bool,
    pub automatic_input: bool,
    pub deferred_history: bool,
    pub resize_notifications: bool,
    /// Every feature string, for anything not named above.
    pub all: Vec<String>,
}

/// Why a connection is not up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    /// No route, refused, timed out: retried with backoff.
    Unreachable,
    /// The certificate does not match the pin. Not retried.
    CertMismatch,
    /// The token was refused. Not retried.
    AuthRejected,
    /// Another protocol generation, or a core this client cannot use. Not retried.
    Incompatible,
    /// A different core (by id) answered at that address. Not retried.
    WrongCore,
    /// The connection dropped after it was up: retried.
    Lost,
    /// The core answered an error (its JSON-RPC `data.kind`).
    Rpc(String),
    /// The core lacks the feature this call needs.
    Unsupported(String),
    /// Not connected right now.
    NotConnected,
    /// No reply in time.
    Timeout,
    /// A pairing code that is malformed or was altered.
    BadPairing,
    /// A pairing code past its expiry (or already used).
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error { kind, message: message.into() }
    }

    /// Whether reconnecting can fix it (a wrong pin, token or core cannot).
    pub fn retryable(&self) -> bool {
        !matches!(
            self.kind,
            ErrorKind::CertMismatch
                | ErrorKind::AuthRejected
                | ErrorKind::Incompatible
                | ErrorKind::WrongCore
                | ErrorKind::BadPairing
                | ErrorKind::Expired
        )
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// The connection's state, as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Idle,
    Connecting {
        attempt: u32,
        transport: Transport,
    },
    Connected {
        transport: Transport,
        features: Features,
        rtt_ms: Option<u32>,
    },
    /// Waiting before the next attempt.
    Backoff {
        attempt: u32,
        retry_in_ms: u64,
        error: Error,
    },
    /// Stopped for good until `reconnect()` (wrong pin, token, core).
    Failed {
        error: Error,
    },
    Disconnected,
}

/// What a program reported (OSC 7501), simplified for a list row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    None,
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

/// One terminal (a "session" on the home screen).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalInfo {
    /// `t7`, or `machine/t7` for a terminal on a machine the core added.
    pub address: String,
    pub name: String,
    /// The program's own title (OSC 0/2).
    pub title: String,
    /// Where it started.
    pub cwd: String,
    /// What runs in the foreground now, and where.
    pub foreground: Option<String>,
    pub foreground_cwd: Option<String>,
    pub status: Status,
    /// The status record's message, if any (what it is doing).
    pub status_message: Option<String>,
    pub live: bool,
    pub cols: u16,
    pub rows: u16,
    /// Last activity (status change or creation), ms since the epoch.
    pub last_activity_ms: u64,
    /// The desktop app's workspace id (`herdr.space` label), if any.
    pub space: Option<String>,
    /// The whole record as the core sent it.
    pub raw: serde_json::Value,
}

/// A project directory holding sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub sessions: Vec<TerminalInfo>,
}

/// A change the client noticed, in order. Kept in a bounded history too.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Event {
    State(ConnectionState),
    /// The terminal list or a record changed.
    Terminals,
    /// The workspace layout changed (the desktop's `herdr-app` document).
    Workspaces,
    /// A core event as it came (`created`, `status`, `finished`, ...).
    Core {
        kind: String,
        terminal: Option<String>,
        data: serde_json::Value,
    },
}

/// One entry in the client's event history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggedEvent {
    pub at_ms: u64,
    pub event: Event,
}

/// How to attach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachOptions {
    pub cols: u16,
    pub rows: u16,
    /// Scrollback lines to fetch.
    pub history: u32,
    /// Watch only: never type or resize.
    pub observe: bool,
}

/// What an attach stream carries, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum TermEvent {
    /// VT bytes: the first paint, then live output.
    Output(Vec<u8>),
    /// The remote PTY's termios (only with `regina_echo`) and the input watermark.
    PtyState {
        echo: bool,
        icanon: bool,
        ack_seq: u64,
    },
    /// Deferred history: the screen is in; `lines` of history follow.
    Ready {
        cols: u16,
        rows: u16,
        lines: u32,
    },
    /// Deferred history: rows above everything sent, oldest first, `cols` wide.
    History {
        lines: u32,
        cols: u16,
        vt: Vec<u8>,
    },
    HistoryEnd {
        lines: u32,
    },
    /// The terminal's grid changed (observers with resize notifications).
    Resized {
        cols: u16,
        rows: u16,
    },
    /// The connection dropped; the attachment resumes when it is back.
    Suspended,
    /// Attached again after a reconnect: a fresh first paint follows, so reset
    /// the screen. Input sequence numbers restart at 1.
    Resumed,
    /// The stream is over (the program ended, or detached).
    Closed {
        reason: String,
        exit_code: Option<i32>,
    },
}

/// A new terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewTerminal {
    /// Empty: the login shell.
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// The desktop workspace to put it in (`herdr.space`).
    pub space: Option<String>,
}

/// `terminal.complete`: what the shell's filename completion would offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Completion {
    pub cwd: String,
    pub shell: String,
    pub dir: String,
    /// (name, kind: `dir`, `file`, `link`).
    pub entries: Vec<(String, String)>,
    pub truncated: bool,
}

/// Default timeout for a call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// One live attachment (implementation lands in a later commit).
pub trait Attachment: Send {
    fn terminal(&self) -> &str;
    /// Next event, waiting at most `timeout`. Taking an Output or History
    /// event gives its bytes back to the core as flow-control credit.
    fn recv_timeout(&self, timeout: Duration) -> Option<TermEvent>;
    fn try_recv(&self) -> Option<TermEvent>;
    /// Typed input. Returns the input sequence number (0: sent unsequenced to
    /// a core without `regina_echo`).
    fn send_input(&self, bytes: &[u8]) -> Result<u64>;
    /// Terminal-generated replies (not typing).
    fn send_automatic(&self, bytes: &[u8]) -> Result<()>;
    fn resize(&self, cols: u16, rows: u16) -> Result<()>;
    fn focus(&self, focused: bool) -> Result<()>;
    fn detach(&self);
}

/// The client surface the app talks to. The UI's `Backend` mirrors it.
pub trait Remote: Send + Sync {
    fn host(&self) -> Host;
    fn state(&self) -> ConnectionState;
    /// Called from the client thread for every [`Event`]; keep it short.
    fn set_listener(&self, listener: Box<dyn Fn(&Event) + Send + Sync>);
    fn terminals(&self) -> Vec<TerminalInfo>;
    fn workspaces(&self) -> Vec<Workspace>;
    fn history(&self) -> Vec<LoggedEvent>;
    fn attach(&self, terminal: &str, options: AttachOptions) -> Result<Box<dyn Attachment>>;
    fn create_terminal(&self, spec: NewTerminal) -> Result<String>;
    fn close_terminal(&self, terminal: &str) -> Result<()>;
    fn complete(&self, terminal: &str, word: &str) -> Result<Completion>;
    /// Any JSON-RPC call.
    fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value>;
    /// Try again now (also after a `Failed` state).
    fn reconnect(&self);
    fn disconnect(&self);
}

/// A pairing code (`regina://pair?...`, shown as a QR code by the core's
/// `pair` command). `pairing::parse` reads one; `pairing::redeem` connects
/// with its one-time secret and returns the [`Host`] with a device token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub version: u32,
    pub name: String,
    pub core_id: String,
    /// QUIC `host:port` candidates, best first.
    pub quic: Vec<String>,
    /// TLS-over-TCP `host:port` candidates.
    pub tcp: Vec<String>,
    pub cert_pin: String,
    pub credential: Credential,
    /// Unix seconds after which the code is refused (0: never, a long-lived token).
    pub expires_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Credential {
    /// Short-lived, single use: exchanged for a device token (`pair.redeem`).
    Secret(String),
    /// A long-lived token used as is (cores without device pairing).
    Token(String),
}
