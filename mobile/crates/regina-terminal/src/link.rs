//! The seam between a terminal and its connection.
//!
//! `regina-client` (Lane A) owns the connection: QUIC or TCP+TLS to a
//! herdr-core, the hello, attaching to a terminal. An attachment delivers
//! [`StreamEvent`]s, the frames of `core/crates/herdr-core/src/wire.rs` on
//! the attach channel, decoded; and takes what the terminal sends back
//! through [`Link`]. A [`TerminalSession`](crate::TerminalSession) needs
//! nothing else, so it runs against [`RecordingLink`] in the tests and in
//! the app before a host is paired.

/// One frame the core sent on an attach channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// `DATA`: terminal output (the first ones repaint the screen on attach).
    Data(Vec<u8>),
    /// `PTY_STATE`: the PTY's termios `ECHO`/`ICANON` bits (wire `flags`) and the
    /// highest `INPUT_SEQ` the core has written to the PTY. Only cores with
    /// the `regina_echo` feature send it.
    PtyState {
        /// Bit 0 `ECHO`, bit 1 `ICANON`; `0` after a lost line (unknown).
        flags: u8,
        /// The acknowledged input sequence.
        ack_seq: u64,
    },
    /// `READY` of a `deferred_history` attach: the screen is painted, and this
    /// many history lines follow.
    Ready {
        /// History lines announced.
        lines: u32,
    },
    /// `HISTORY`: history lines just above the ones sent before (newest chunk
    /// first), oldest first within the chunk, as VT at `cols` columns.
    History {
        /// Lines in the chunk.
        lines: u32,
        /// The width the chunk was formatted at.
        cols: u16,
        /// The rows as VT.
        vt: Vec<u8>,
    },
    /// `HISTORY_END`: no more history (this many lines in all).
    HistoryEnd {
        /// Lines sent in all.
        lines: u32,
    },
    /// `CLOSE`: the terminal is gone (its program ended, it was closed); the
    /// core's reason.
    Closed(String),
    /// The connection dropped; the client is reconnecting. Input is buffered.
    Lost,
    /// The client re-attached after a loss: the core repaints from scratch.
    Resumed,
}

/// What an attachment takes from the terminal.
pub trait Link {
    /// The core sends `PTY_STATE` and takes `INPUT_SEQ` (the `regina_echo`
    /// hello feature, herdr-core 0.1.26 and later): echo prediction may run.
    fn supports_echo(&self) -> bool;
    /// The core answers `terminal.complete` (Tab prediction's listings).
    fn supports_complete(&self) -> bool;
    /// Human input: `INPUT_SEQ` with `seq` when the core supports it (`Some`),
    /// else plain `DATA`.
    fn send_input(&mut self, seq: Option<u64>, bytes: &[u8]);
    /// `AUTOMATIC_INPUT`: replies the terminal makes for the program (cursor
    /// position, device attributes), which are not human activity.
    fn send_automatic(&mut self, bytes: &[u8]);
    /// `RESIZE`.
    fn resize(&mut self, cols: u16, rows: u16);
    /// `FOCUS`.
    fn focus(&mut self, focused: bool);
    /// `FACTS`: the viewer's colours and cell size, as JSON.
    fn facts(&mut self, facts: &serde_json::Value);
    /// `CREDIT`: this many bytes of output were consumed.
    fn credit(&mut self, bytes: usize);
    /// Ask `terminal.complete` for `dir` (a Tab prediction's listing); the
    /// answer comes back through [`TerminalSession::listing`](crate::TerminalSession::listing)
    /// with the same `generation`.
    fn request_listing(&mut self, dir: &str, generation: u64);
}

/// Everything a [`RecordingLink`] was asked to send, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Sent {
    /// [`Link::send_input`].
    Input(Option<u64>, Vec<u8>),
    /// [`Link::send_automatic`].
    Automatic(Vec<u8>),
    /// [`Link::resize`].
    Resize(u16, u16),
    /// [`Link::focus`].
    Focus(bool),
    /// [`Link::facts`].
    Facts(serde_json::Value),
    /// [`Link::credit`].
    Credit(usize),
    /// [`Link::request_listing`].
    Listing(String, u64),
}

/// A [`Link`] that keeps what it is given: the tests' connection, and the
/// app's before a host is paired.
#[derive(Clone, Debug, Default)]
pub struct RecordingLink {
    /// The core has `regina_echo`.
    pub echo: bool,
    /// The core has `terminal.complete`.
    pub complete: bool,
    /// What was sent.
    pub sent: Vec<Sent>,
}

impl RecordingLink {
    /// A link to a core with (`true`) or without `regina_echo` and `terminal.complete`.
    pub fn new(modern: bool) -> RecordingLink {
        RecordingLink { echo: modern, complete: modern, sent: Vec::new() }
    }

    /// The human input sent, joined.
    pub fn input(&self) -> Vec<u8> {
        self.sent
            .iter()
            .filter_map(|s| match s {
                Sent::Input(_, b) => Some(b.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    /// Takes everything sent so far.
    pub fn take(&mut self) -> Vec<Sent> {
        std::mem::take(&mut self.sent)
    }
}

impl Link for RecordingLink {
    fn supports_echo(&self) -> bool {
        self.echo
    }
    fn supports_complete(&self) -> bool {
        self.complete
    }
    fn send_input(&mut self, seq: Option<u64>, bytes: &[u8]) {
        self.sent.push(Sent::Input(seq, bytes.to_vec()));
    }
    fn send_automatic(&mut self, bytes: &[u8]) {
        self.sent.push(Sent::Automatic(bytes.to_vec()));
    }
    fn resize(&mut self, cols: u16, rows: u16) {
        self.sent.push(Sent::Resize(cols, rows));
    }
    fn focus(&mut self, focused: bool) {
        self.sent.push(Sent::Focus(focused));
    }
    fn facts(&mut self, facts: &serde_json::Value) {
        self.sent.push(Sent::Facts(facts.clone()));
    }
    fn credit(&mut self, bytes: usize) {
        self.sent.push(Sent::Credit(bytes));
    }
    fn request_listing(&mut self, dir: &str, generation: u64) {
        self.sent.push(Sent::Listing(dir.to_string(), generation));
    }
}
