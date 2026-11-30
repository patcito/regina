//! The `Backend` seam: everything the screens ask of a remote core. It mirrors
//! regina-client's surface (Lane A, `mobile/crates/regina-client`): connect a
//! paired host and follow its state, list its workspaces and terminals with
//! their metadata, attach a terminal and send it input, resize, create, rename
//! and close terminals, disconnect. [`crate::mock::MockBackend`] implements it
//! for development and the tests; [`crate::real::RealBackend`] adapts the real
//! client through one trait, [`crate::real::ClientPort`].
//!
//! The trait is polled, not callback-driven: the view asks again on a timer
//! (the data crate's `tick`), the backend answers from what its network thread
//! has gathered by then. `poll` drains what happened since the last call.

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
    /// `rgn 0.1.26` or `hc 0.1.19`: the version line as sent.
    pub version: String,
    /// The hello's feature list (`regina_echo`, ...).
    pub features: Vec<String>,
    /// The machine's name as the core knows it.
    pub machine: String,
    /// The core user's home directory, to shorten cwds.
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
    /// Output for an attached terminal, as VT bytes.
    Output {
        key: TerminalKey,
        bytes: Vec<u8>,
    },
    /// The core acknowledged input up to this sequence number.
    InputAck {
        key: TerminalKey,
        seq: u64,
    },
    /// A line for the connection log.
    Log {
        host: HostId,
        line: String,
    },
    /// The client traded the host's one-time pairing secret for this
    /// device's own token (regina-client's `pairing::redeem`, the core's
    /// `pair.redeem`): the app keeps it in place of the secret, which the
    /// core will not accept again.
    TokenIssued {
        host: HostId,
        token: DeviceToken,
    },
}

/// A device token in transit. Its `Debug` never shows the value, so an event
/// printed for a log or a failed assertion leaks nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceToken(pub String);

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceToken(<redacted>)")
    }
}

pub trait Backend {
    /// Starts dialling a paired host, refusing any certificate but
    /// `cert_sha256`. A [`HostConfig::one_time`] host is first redeemed: its
    /// secret is traded for a device token, reported as
    /// [`BackendEvent::TokenIssued`].
    fn connect(&mut self, host: &HostConfig, now_ms: f64);
    fn disconnect(&mut self, host: &str);
    /// Forgets a host entirely (it was removed from the app).
    fn forget(&mut self, host: &str);
    fn state(&self, host: &str) -> ConnectionState;
    /// The connected host's workspaces with their terminals, in the core's order.
    fn workspaces(&self, host: &str) -> Vec<Workspace>;
    fn server_info(&self, host: &str) -> Option<ServerInfo>;
    fn diagnostics(&self, host: &str) -> Diagnostics;
    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError>;
    fn detach(&mut self, key: &TerminalKey);
    /// Sends input bytes; answers the input sequence number the core will ACK.
    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], now_ms: f64) -> Result<u64, BackendError>;
    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError>;
    /// Opens a new shell in a workspace; answers its key.
    fn create_terminal(&mut self, host: &str, workspace: &str, now_ms: f64) -> Result<TerminalKey, BackendError>;
    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError>;
    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError>;
    /// The terminal's screen as styled runs (thumbnails, the placeholder canvas).
    fn screen(&self, key: &TerminalKey) -> Option<Screen>;
    /// Advances to `now_ms` and drains what happened since the last call.
    fn poll(&mut self, now_ms: f64) -> Vec<BackendEvent>;
    /// A short name for Settings › Developer: `mock`, `regina-client`.
    fn kind(&self) -> &'static str;
}
