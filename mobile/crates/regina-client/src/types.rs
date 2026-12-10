//! The client's public types (the skeleton the other mobile lanes build on).

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The address and transport that last completed a handshake, so the next
/// attempt starts there instead of at whatever the link listed first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastGood {
    pub address: String,
    pub transport: Transport,
}

/// A paired core.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Host {
    /// What the person calls it (defaults to the core's own name).
    pub name: String,
    /// QUIC (UDP) `host:port`: the first candidate of the link (or, for a code
    /// with no QUIC candidate, its first TCP one).
    pub address: String,
    /// Pinned TLS-over-TCP `host:port`, tried when QUIC cannot get through.
    pub tcp_address: Option<String>,
    /// Every QUIC candidate the link named, best first (`address` is one of
    /// them). Empty in a host kept by an older build, which had one address.
    #[serde(default)]
    pub quic_candidates: Vec<String>,
    /// Every TLS-over-TCP candidate the link named (`tcp_address` is one of them).
    #[serde(default)]
    pub tcp_candidates: Vec<String>,
    /// A core on this very machine: a unix socket path, or a Windows named
    /// pipe (`\\.\pipe\...`). A host that has one is only ever reached there.
    #[serde(default)]
    pub local_socket: Option<String>,
    /// A core reached over ssh: `regina-core connect`'s own stdio is the line.
    #[serde(default)]
    pub ssh: Option<SshRoute>,
    /// Where the last handshake completed, tried first next time.
    #[serde(default)]
    pub last_good: Option<LastGood>,
    /// Lowercase hex SHA-256 of the core's certificate (DER).
    pub cert_pin: String,
    /// The bearer token sent before any call (`REGINA-AUTH`). A secret: the
    /// app keeps it in the platform keychain/keystore.
    pub token: String,
    /// The core's permanent id (`hello.core.id`) once known: a different core
    /// answering on the same address is refused.
    pub core_id: Option<String>,
}

/// How to reach a core over ssh: `regina-core connect`'s own stdio is the line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshRoute {
    /// An ssh target (`user@host`, `ssh://u@h:2222`, a config alias), or (with
    /// `via`) a local command line that runs a shell line on a remote given as
    /// its last argument: the old core's `via` machines.
    pub target: String,
    /// `target` is a local command line, not an ssh target.
    #[serde(default)]
    pub via: bool,
    /// The core-side session to `connect` to (empty: the core's own default).
    #[serde(default)]
    pub session: Option<String>,
}

impl Host {
    /// Every QUIC address to try, the one that worked last first, then the
    /// link's own order, without repeats.
    pub fn quic(&self) -> Vec<String> {
        let last = self.last_good.as_ref().filter(|g| g.transport == Transport::Quic);
        ordered(Some(self.address.as_str()), &self.quic_candidates, last)
    }

    /// Every TLS-over-TCP address to try, in the same order.
    pub fn tcp(&self) -> Vec<String> {
        let last = self.last_good.as_ref().filter(|g| g.transport == Transport::TcpTls);
        ordered(self.tcp_address.as_deref(), &self.tcp_candidates, last)
    }

    /// Whether there is any network candidate at all (QUIC or TCP). A host
    /// with none is reached only by its local socket or over ssh, and there is
    /// nothing to race or fall back to.
    pub fn direct(&self) -> bool {
        !self.quic().is_empty() || !self.tcp().is_empty()
    }

    /// The local socket path, if this is a core on this machine.
    pub fn local(&self) -> Option<&str> {
        self.local_socket.as_deref().filter(|p| !p.is_empty())
    }
}

/// The order candidates are dialled in: the one that worked last first, then
/// `primary`, then the rest in the order the link listed them, no repeats and
/// no empty names.
pub fn ordered(primary: Option<&str>, extra: &[String], last_good: Option<&LastGood>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |a: &str, out: &mut Vec<String>| {
        if !a.is_empty() && !out.iter().any(|x| x == a) {
            out.push(a.to_string());
        }
    };
    if let Some(g) = last_good {
        push(&g.address, &mut out);
    }
    if let Some(p) = primary {
        push(p, &mut out);
    }
    for a in extra {
        push(a, &mut out);
    }
    out
}

/// Everything but the token, which a `{:?}` in a log must never show.
impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("name", &self.name)
            .field("address", &self.address)
            .field("tcp_address", &self.tcp_address)
            .field("quic_candidates", &self.quic_candidates)
            .field("tcp_candidates", &self.tcp_candidates)
            .field("local_socket", &self.local_socket)
            .field("ssh", &self.ssh)
            .field("last_good", &self.last_good)
            .field("cert_pin", &self.cert_pin)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .field("core_id", &self.core_id)
            .finish()
    }
}

/// Which transport a connection uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    Quic,
    TcpTls,
    /// A core on this machine, over its unix socket (or Windows named pipe).
    Local,
    /// `regina-core connect`'s stdio on the other end of ssh.
    Ssh,
}

/// What the core said it supports (`hello`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features {
    /// The core's version line as sent (`0.1.26`, `rgn 0.1.27`).
    pub version: String,
    pub core_id: String,
    pub core_name: String,
    /// `regina_echo`: INPUT_SEQ, PTY_STATE and input ACKs (echo prediction).
    pub regina_echo: bool,
    /// `ordered_key_datagrams` confirmed on this QUIC connection: keys go as datagrams.
    pub key_datagrams: bool,
    /// `per_channel_streams` confirmed on this QUIC connection: each channel gets its own uni stream.
    pub per_channel_streams: bool,
    pub terminal_complete: bool,
    pub automatic_input: bool,
    pub deferred_history: bool,
    pub resize_notifications: bool,
    /// `size_policy` (COMPAT W7a): the PTY's size follows the viewer in use; every
    /// viewer is told the grid (RESIZE) and draws it, and says how it shows the terminal (VIEW).
    pub size_policy: bool,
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
    /// The ssh login would need a person (a password, a code, a host key to
    /// accept, or no usable key). Not retried: retrying only hammers sshd.
    NeedsLogin,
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
    /// A pairing code that is malformed.
    BadPairing,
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
                | ErrorKind::NeedsLogin
                | ErrorKind::BadPairing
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
    /// The desktop app's workspace id (`regina.space` label), if any.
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
    /// The workspace layout changed (the desktop's `regina-app` document).
    Workspaces,
    /// A core event as it came (`created`, `status`, `finished`, ...).
    Core {
        kind: String,
        terminal: Option<String>,
        data: serde_json::Value,
    },
    /// One dial attempt: which address on which transport, how long it took
    /// and how it ended. The whole connection log Settings › Developer shows,
    /// with no token in it.
    Dial {
        address: String,
        transport: Transport,
        /// This attempt's own dial time.
        duration_ms: u64,
        /// Time since the attempt began (its address list, transports and all).
        elapsed_ms: u64,
        /// Why it did not connect; empty when it did.
        error: String,
    },
}

/// `QUIC` or `TCP+TLS`, as the log, the state and the banner say it.
pub fn transport_label(transport: Transport) -> &'static str {
    match transport {
        Transport::Quic => "QUIC",
        Transport::TcpTls => "TCP+TLS",
        Transport::Local => "local socket",
        Transport::Ssh => "ssh",
    }
}

impl std::fmt::Display for ConnectionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectionState::Idle => f.write_str("Idle"),
            ConnectionState::Connecting { attempt, transport } => {
                write!(f, "Connecting (attempt {attempt}) over {}", transport_label(*transport))
            }
            ConnectionState::Connected { transport, rtt_ms, .. } => {
                write!(f, "Connected over {}", transport_label(*transport))?;
                if let Some(ms) = rtt_ms {
                    write!(f, ", {ms} ms")?;
                }
                Ok(())
            }
            ConnectionState::Backoff { attempt, retry_in_ms, error } => {
                write!(f, "Waiting {retry_in_ms} ms (attempt {attempt}): {error}")
            }
            ConnectionState::Failed { error } => write!(f, "Failed: {error}"),
            ConnectionState::Disconnected => f.write_str("Disconnected"),
        }
    }
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::State(s) => write!(f, "state: {s}"),
            Event::Terminals => f.write_str("terminals changed"),
            Event::Workspaces => f.write_str("workspaces changed"),
            Event::Core { kind, terminal: Some(t), .. } => write!(f, "{kind}: {t}"),
            Event::Core { kind, terminal: None, .. } => f.write_str(kind),
            Event::Dial { address, transport, duration_ms, elapsed_ms, error } => {
                let what = transport_label(*transport);
                if error.is_empty() {
                    write!(f, "dial: {what} {address} connected in {duration_ms} ms ({elapsed_ms} ms into the attempt)")
                } else {
                    write!(f, "dial: {what} {address} failed in {duration_ms} ms: {error}")
                }
            }
        }
    }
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
    /// The desktop workspace to put it in (`regina.space`).
    pub space: Option<String>,
    /// The tab of that workspace it opens in (`regina.tab`).
    pub tab: Option<String>,
    /// The machine to make it on (`terminal.run`'s `on`); None: the core itself.
    pub on: Option<String>,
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
    /// How the app shows the terminal now (`frame::VIEW_*`, COMPAT W7a): only
    /// sent to a core with `size_policy`; kept for a reattach either way.
    fn view(&self, state: u8) -> Result<()> {
        let _ = state;
        Ok(())
    }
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
/// `pair` command): [`crate::pairing::parse`] reads one and
/// [`crate::pairing::host`] turns it into the [`Host`] to connect to.
pub use regina_wire::pairing::Pairing;

#[cfg(test)]
mod tests {
    use super::*;

    fn good(address: &str, transport: Transport) -> LastGood {
        LastGood { address: address.into(), transport }
    }

    /// The link's own order is kept, the address that worked last comes first,
    /// a host kept by an older build (one address) still lists that one, and
    /// nothing repeats or is empty.
    #[test]
    fn candidates_put_the_last_good_first_and_keep_the_links_order() {
        let link = ["100.64.0.7:4433".to_string(), "192.168.1.5:4433".into(), "box.tail.ts.net:4433".into()];
        assert_eq!(
            ordered(Some("100.64.0.7:4433"), &link, None),
            ["100.64.0.7:4433", "192.168.1.5:4433", "box.tail.ts.net:4433"]
        );
        assert_eq!(
            ordered(Some("100.64.0.7:4433"), &link, Some(&good("box.tail.ts.net:4433", Transport::Quic))),
            ["box.tail.ts.net:4433", "100.64.0.7:4433", "192.168.1.5:4433"],
            "the address that worked last is dialled first"
        );
        // An older store: one address, no candidate list.
        assert_eq!(ordered(Some("10.0.0.2:4433"), &[], None), ["10.0.0.2:4433"]);
        assert!(ordered(Some(""), &[], None).is_empty());
        // A last-good address the link no longer names is still tried (it was
        // reachable once), once.
        assert_eq!(
            ordered(Some("a:1"), &["a:1".into()], Some(&good("b:2", Transport::Quic))),
            ["b:2", "a:1"]
        );
    }

    #[test]
    fn a_host_dials_every_candidate_of_its_transport() {
        let host = Host {
            name: "box".into(),
            address: "100.64.0.7:4433".into(),
            tcp_address: Some("100.64.0.7:4434".into()),
            quic_candidates: vec!["100.64.0.7:4433".into(), "192.168.1.5:4433".into()],
            tcp_candidates: vec!["100.64.0.7:4434".into(), "192.168.1.5:4434".into()],
            last_good: Some(good("192.168.1.5:4434", Transport::TcpTls)),
            ..Host::default()
        };
        assert_eq!(host.quic(), ["100.64.0.7:4433", "192.168.1.5:4433"]);
        assert_eq!(host.tcp(), ["192.168.1.5:4434", "100.64.0.7:4434"], "the transport that worked last leads");
        // A host from a build with one address each.
        let old = Host { address: "10.0.0.2:4433".into(), tcp_address: None, ..Host::default() };
        assert_eq!(old.quic(), ["10.0.0.2:4433"]);
        assert!(old.tcp().is_empty());
    }

    #[test]
    fn the_log_line_names_the_transport_the_address_the_time_and_the_reason() {
        let ok = Event::Dial {
            address: "192.168.1.5:4434".into(),
            transport: Transport::TcpTls,
            duration_ms: 42,
            elapsed_ms: 512,
            error: String::new(),
        };
        assert_eq!(ok.to_string(), "dial: TCP+TLS 192.168.1.5:4434 connected in 42 ms (512 ms into the attempt)");
        let bad = Event::Dial {
            address: "100.64.0.7:4433".into(),
            transport: Transport::Quic,
            duration_ms: 3001,
            elapsed_ms: 3001,
            error: "QUIC handshake with 100.64.0.7:4433 timed out".into(),
        };
        assert_eq!(bad.to_string(), "dial: QUIC 100.64.0.7:4433 failed in 3001 ms: QUIC handshake with 100.64.0.7:4433 timed out");
    }
}
