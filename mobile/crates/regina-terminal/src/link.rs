//! The seam between a terminal and its connection.
//!
//! `regina-client` owns the connection: QUIC or TCP+TLS to a regina-core, the
//! hello, attaching to a terminal. An attachment delivers [`StreamEvent`]s,
//! the frames of the attach channel (docs/rewrite/COMPAT.md, section W)
//! decoded (regina-client's `TermEvent` maps onto them one for one, see
//! [`StreamEvent::pty_state`]), and takes what the terminal sends back
//! through [`Link`], which `regina_client::Attachment` covers: its
//! `send_input` numbers human input itself and answers the sequence, which
//! is what [`Link::send_input`] answers here. A
//! [`TerminalSession`](crate::TerminalSession) needs nothing else, so it
//! runs against [`RecordingLink`] in the tests and in the app before a host
//! is paired.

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
    /// `RESIZE` from the core: the terminal's grid is this size now. An
    /// observer hears it, and so does every viewer of a core with the size
    /// policy (COMPAT W7a): such a session draws the core's grid fitted to its
    /// canvas and never resizes its own screen ahead of the core.
    Resized {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
    },
    /// `CLOSE`: the terminal is gone (its program ended, it was closed); the
    /// core's reason.
    Closed(String),
    /// The connection dropped; the client is reconnecting. Input is buffered.
    Lost,
    /// The client re-attached after a loss: the core repaints from scratch and
    /// input sequence numbers restart at 1.
    Resumed,
}

impl StreamEvent {
    /// A `PTY_STATE` from regina-client's decoded form.
    pub fn pty_state(echo: bool, icanon: bool, ack_seq: u64) -> StreamEvent {
        let flags = ((echo as u8) * regina_echo::FLAG_ECHO) | ((icanon as u8) * regina_echo::FLAG_ICANON);
        StreamEvent::PtyState { flags, ack_seq }
    }
}

/// The attachment cannot take input now (reconnecting, detached, ended).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkDown;

/// What an attachment takes from the terminal.
pub trait Link {
    /// The core sends `PTY_STATE` and takes `INPUT_SEQ` (the `regina_echo`
    /// hello feature, regina-core 0.1.26 and later): echo prediction may run.
    fn supports_echo(&self) -> bool;
    /// Human input. Answers the sequence number it went with (`INPUT_SEQ`,
    /// counting from 1 on each attachment), or 0 when it went as plain `DATA`
    /// (a core without `regina_echo`).
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown>;
    /// `AUTOMATIC_INPUT`: replies the terminal makes for the program (cursor
    /// position, device attributes), which are not human activity.
    fn send_automatic(&mut self, bytes: &[u8]);
    /// `RESIZE`.
    fn resize(&mut self, cols: u16, rows: u16);
    /// `FOCUS`.
    fn focus(&mut self, focused: bool);
    /// `VIEW` (COMPAT W7a): how the app shows the terminal now
    /// (`regina_frame::msg::view`). A core without the size policy never hears it.
    fn view(&mut self, _state: u8) {}
    /// The core answers `terminal.complete` (Tab prediction's listings).
    fn supports_complete(&self) -> bool {
        false
    }
    /// `FACTS`: the viewer's colours and cell size, as JSON (the desktop's
    /// `{"fg","bg","cursor","cell":[w,h]}`).
    fn facts(&mut self, _facts: &serde_json::Value) {}
    /// `CREDIT`: this many bytes of output were consumed. regina-client
    /// credits as events are taken, so its link does nothing here.
    fn credit(&mut self, _bytes: usize) {}
    /// Ask `terminal.complete` for `dir` (a Tab prediction's listing); the
    /// answer comes back through [`TerminalSession::listing`](crate::TerminalSession::listing)
    /// with the same `generation`.
    fn request_listing(&mut self, _dir: &str, _generation: u64) {}
    /// A new attachment began (after [`StreamEvent::Resumed`]).
    fn new_attachment(&mut self) {}
}

/// Everything a [`RecordingLink`] was asked to send, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Sent {
    /// [`Link::send_input`]: the sequence it went with (0: plain DATA), and the bytes.
    Input(u64, Vec<u8>),
    /// [`Link::send_automatic`].
    Automatic(Vec<u8>),
    /// [`Link::resize`].
    Resize(u16, u16),
    /// [`Link::focus`].
    Focus(bool),
    /// [`Link::view`].
    View(u8),
    /// [`Link::facts`].
    Facts(serde_json::Value),
    /// [`Link::credit`].
    Credit(usize),
    /// [`Link::request_listing`].
    Listing(String, u64),
}

/// A [`Link`] that keeps what it is given: the tests' connection, and the
/// app's before a host is paired. It numbers input as regina-client does.
#[derive(Clone, Debug, Default)]
pub struct RecordingLink {
    /// The core has `regina_echo`.
    pub echo: bool,
    /// The core has `terminal.complete`.
    pub complete: bool,
    /// Input is refused (the line is down).
    pub down: bool,
    /// What was sent.
    pub sent: Vec<Sent>,
    next_seq: u64,
}

impl RecordingLink {
    /// A link to a core with (`true`) or without `regina_echo` and `terminal.complete`.
    pub fn new(modern: bool) -> RecordingLink {
        RecordingLink { echo: modern, complete: modern, down: false, sent: Vec::new(), next_seq: 1 }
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
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        if self.down {
            return Err(LinkDown);
        }
        let seq = if self.echo {
            let s = self.next_seq.max(1);
            self.next_seq = s + 1;
            s
        } else {
            0
        };
        self.sent.push(Sent::Input(seq, bytes.to_vec()));
        Ok(seq)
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
    fn view(&mut self, state: u8) {
        self.sent.push(Sent::View(state));
    }
    fn supports_complete(&self) -> bool {
        self.complete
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
    fn new_attachment(&mut self) {
        self.next_seq = 1;
    }
}

/// A boxed link (`Box<dyn Link + Send>`, the data crate's), as the link it holds.
impl<L: Link + ?Sized> Link for Box<L> {
    fn supports_echo(&self) -> bool {
        (**self).supports_echo()
    }
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        (**self).send_input(bytes)
    }
    fn send_automatic(&mut self, bytes: &[u8]) {
        (**self).send_automatic(bytes)
    }
    fn resize(&mut self, cols: u16, rows: u16) {
        (**self).resize(cols, rows)
    }
    fn focus(&mut self, focused: bool) {
        (**self).focus(focused)
    }
    fn view(&mut self, state: u8) {
        (**self).view(state)
    }
    fn supports_complete(&self) -> bool {
        (**self).supports_complete()
    }
    fn facts(&mut self, facts: &serde_json::Value) {
        (**self).facts(facts)
    }
    fn credit(&mut self, bytes: usize) {
        (**self).credit(bytes)
    }
    fn request_listing(&mut self, dir: &str, generation: u64) {
        (**self).request_listing(dir, generation)
    }
    fn new_attachment(&mut self) {
        (**self).new_attachment()
    }
}
