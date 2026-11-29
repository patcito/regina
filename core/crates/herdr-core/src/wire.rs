//! Framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.
//! Channel 0 carries JSON-RPC messages; attach streams get their own channels.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};

mod lazy;
pub use lazy::LazyBuf;

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16 << 20;

/// Payload bytes: JSON-RPC on channel 0, terminal bytes on streams.
pub const DATA: u8 = 0;
/// u32 LE: the receiver consumed this many bytes; the sender may send more.
pub const CREDIT: u8 = 1;
/// The channel is over (JSON reason from the core, empty from a client).
pub const CLOSE: u8 = 2;
/// u16 LE cols, u16 LE rows: viewer → core, core → observer.
pub const RESIZE: u8 = 3;
/// Viewer → core: 1 = gained focus, 0 = lost it.
pub const FOCUS: u8 = 4;
/// Viewer → core: JSON display facts (colors, cell size).
pub const FACTS: u8 = 5;
/// Viewer → core: terminal-generated replies, not human activity.
pub const AUTOMATIC_INPUT: u8 = 6;
/// Core → viewer: `[flags: u8][ack_seq: u64 LE]` (PTY termios ECHO/ICANON + last acked input seq).
pub const PTY_STATE: u8 = 7;
/// Viewer → core: `[seq: u64 LE][bytes...]` (sequenced human input for local echo reconciliation).
pub const INPUT_SEQ: u8 = 8;
/// Restore scheduling priority after a resumed attach, without reporting terminal activity.
pub const SCHED_FOCUS: u8 = 9;

pub fn encode_pty_state(flags: u8, ack_seq: u64) -> [u8; 9] {
    let mut buf = [0u8; 9];
    buf[0] = flags;
    buf[1..9].copy_from_slice(&ack_seq.to_le_bytes());
    buf
}

pub fn decode_pty_state(payload: &[u8]) -> Option<(u8, u64)> {
    if payload.len() != 9 {
        return None;
    }
    let flags = payload[0];
    let ack_seq = u64::from_le_bytes(payload[1..9].try_into().ok()?);
    Some((flags, ack_seq))
}

pub fn encode_input_seq(seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

pub fn decode_input_seq(payload: &[u8]) -> Option<(u64, &[u8])> {
    if payload.len() < 8 {
        return None;
    }
    let seq = u64::from_le_bytes(payload[..8].try_into().ok()?);
    Some((seq, &payload[8..]))
}

/// Credit a stream starts with before the viewer acknowledges anything.
pub const WINDOW: usize = 256 * 1024;
/// Output kept for a viewer that stopped reading; past it, it gets a repaint instead.
pub const MAX_PENDING: usize = 4 << 20;
/// Replies kept for a client that stopped reading; past it, it is dropped.
pub const MAX_CONTROL: usize = 64 << 20;
const CHUNK: usize = 16 * 1024;
/// Minimum interval between chunks of an unfocused background stream when the link is degraded.
pub const BACKGROUND_DEGRADED_INTERVAL: Duration = Duration::from_millis(250);

/// Live link telemetry pushed by a transport layer into an [`Outbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkHealth {
    pub rtt_ms: u32,
    pub loss_bps: u32,
    pub degraded: bool,
}

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_header(h: &[u8; HEADER]) -> Result<(u32, u8, usize), String> {
    let channel = u32::from_le_bytes(h[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(h[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}"));
    }
    Ok((channel, h[4], len))
}

/// Reads one frame; `Ok(None)` on a clean end of stream between frames.
pub async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<(u32, u8, Vec<u8>)>> {
    let mut header = [0u8; HEADER];
    match r.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let (channel, kind, len) = decode_header(&header).map_err(std::io::Error::other)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).await?;
    Ok(Some((channel, kind, payload)))
}

/// When bytes last came in on the readers it watches.
pub struct Heard {
    since: tokio::time::Instant,
    ms: std::sync::atomic::AtomicU64,
}

impl Default for Heard {
    fn default() -> Heard {
        Heard { since: tokio::time::Instant::now(), ms: Default::default() }
    }
}

impl Heard {
    pub fn watch<'a, R: AsyncRead + Unpin>(&'a self, inner: &'a mut R) -> Watched<'a, R> {
        Watched { inner, heard: self }
    }

    /// Returns once nothing came for `quiet`.
    pub async fn silent_for(&self, quiet: std::time::Duration) {
        loop {
            let ms = self.ms.load(std::sync::atomic::Ordering::Relaxed);
            let until = self.since + std::time::Duration::from_millis(ms) + quiet;
            if tokio::time::Instant::now() >= until {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    }
}

pub struct Watched<'a, R> {
    inner: &'a mut R,
    heard: &'a Heard,
}

impl<R: AsyncRead + Unpin> AsyncRead for Watched<'_, R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut *self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            let ms = self.heard.since.elapsed().as_millis() as u64;
            self.heard.ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        }
        polled
    }
}

/// One unsent relayed input chunk buffered strictly while the remote line is closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayInputEntry {
    pub client_seq: Option<u64>,
    pub bytes: Vec<u8>,
}

/// Per-channel state for relayed viewers:
/// - `pending_input` holds ONLY keystrokes typed while disconnected (bounded at 4 KiB).
/// - Unconfirmed wire writes are tracked in O(1) without retaining payloads and are
///   NEVER automatically replayed on a new channel (preventing duplicate execution).
#[derive(Default)]
pub struct RelayViewerMeta {
    pub pending_input: VecDeque<RelayInputEntry>,
    pub pending_bytes: usize,
    pub next_upstream_seq: u64,
    pub highest_sent_upstream_seq: u64,
    pub confirmed_upstream_seq: u64,
    pub has_unconfirmed_data: bool,
    pub upstream_to_client: BTreeMap<u64, u64>,
    pub confirmed_client_seq: u64,
    /// Downstream stream numbers may have legacy offsets, but are monotonically increasing.
    pub highest_client_seq: u64,
    /// An earlier client sequence can no longer be confirmed on this downstream attachment.
    pub ack_blocked: bool,
}

/// A framed connection as the rest of the core sees it: queue frames, wake the writer.
#[derive(Default)]
pub struct Conn {
    /// A direct network client: how it came (`quic`, `tls`) and from where.
    pub(crate) arrived: std::sync::OnceLock<(String, String)>,
    /// Set once by QUIC hello, before any attach. All other connections are stream-only.
    pub(crate) mixed_input: std::sync::atomic::AtomicBool,
    outbox: std::sync::Mutex<Outbox>,
    pub wake: tokio::sync::Notify,
    /// It fell too far behind (`MAX_CONTROL`): the connection must end.
    pub overflowed: tokio::sync::Notify,
    next_channel: std::sync::atomic::AtomicU32,
    /// Its reader ended: calls still running for it must not leave state behind.
    pub gone: std::sync::atomic::AtomicBool,
    /// Puts whose begin was read here and hasn't finished: how many such
    /// begins, and whether an abort for it came meanwhile (calls run side by side).
    pub puts_pending: std::sync::Mutex<std::collections::HashMap<String, (usize, bool)>>,
    /// The core ends it: it misbehaved.
    pub end: tokio::sync::Notify,
    /// A viewer on it may have a resize repaint waiting, so its writer must look in the state.
    pub repaints: std::sync::atomic::AtomicBool,
    /// Per-channel relayed input buffers & sequence translation offsets.
    relay_meta: std::sync::Mutex<std::collections::HashMap<u32, RelayViewerMeta>>,
    /// The other end of a direct (QUIC/TCP) connection.
    pub(crate) peer_addr: std::sync::OnceLock<std::net::SocketAddr>,
    /// The client a direct (QUIC/TCP) connection authenticated as with its own key.
    pub(crate) client: std::sync::OnceLock<crate::api::DirectClient>,
}

impl Conn {
    pub fn outbox(&self) -> std::sync::MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn new_channel(&self) -> u32 {
        self.next_channel.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Queue frames under the outbox lock, then wake the writer.
    pub fn with(&self, f: impl FnOnce(&mut Outbox)) {
        let mut out = self.outbox();
        f(&mut out);
        if out.overflowed {
            self.overflowed.notify_one();
        }
        drop(out);
        self.wake.notify_one();
    }

    pub fn relay_meta(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u32, RelayViewerMeta>> {
        self.relay_meta.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Allocates the next contiguous 1-based upstream sequence for `channel` (when `supports_echo`
    /// and `client_seq.is_some()`) and records in O(1) that an unconfirmed write was enqueued.
    pub fn record_relayed_send(
        &self,
        channel: u32,
        client_seq: Option<u64>,
        supports_echo: bool,
    ) -> Option<u64> {
        let mut meta = self.relay_meta();
        let m = meta.entry(channel).or_default();
        if supports_echo && let Some(cs) = client_seq {
            let next = m.next_upstream_seq.max(1);
            m.next_upstream_seq = next.saturating_add(1);
            m.highest_sent_upstream_seq = m.highest_sent_upstream_seq.max(next);
            // Bound mapping size even if a quiet peer never sends PTY_STATE.
            if m.upstream_to_client.len() >= 1024 {
                m.upstream_to_client.pop_first();
            }
            m.upstream_to_client.insert(next, cs);
            Some(next)
        } else {
            None
        }
    }

    /// Marks that an unsequenced `DATA` frame was successfully handed to the upstream writer.
    /// Called only after enqueue succeeds so a failed send can never clear prior ambiguity state.
    pub fn mark_relayed_unconfirmed_data(&self, channel: u32, downgraded_seq: bool) {
        let mut meta = self.relay_meta();
        let m = meta.entry(channel).or_default();
        m.has_unconfirmed_data = true;
        m.ack_blocked |= downgraded_seq;
    }

    /// Reverts the O(1) sequence bookkeeping from `record_relayed_send` when local channel send fails
    /// before enqueue (the frame was never handed to the writer). Never clears `has_unconfirmed_data`.
    pub fn undo_relayed_send(&self, channel: u32, upstream_seq: Option<u64>) {
        let Some(u) = upstream_seq else { return };
        let mut meta = self.relay_meta();
        let Some(m) = meta.get_mut(&channel) else { return };
        m.upstream_to_client.remove(&u);
        if m.next_upstream_seq == u.saturating_add(1) {
            m.next_upstream_seq = u;
        }
        if m.highest_sent_upstream_seq == u {
            m.highest_sent_upstream_seq = u.saturating_sub(1);
        }
    }

    /// Retires confirmed upstream sequence numbers up to `upstream_ack_seq` and returns
    /// the translated client `ack_seq` to forward downstream.
    pub fn confirm_relayed_ack(&self, channel: u32, upstream_ack_seq: u64) -> u64 {
        if upstream_ack_seq == 0 {
            return 0;
        }
        let mut meta = self.relay_meta();
        let Some(m) = meta.get_mut(&channel) else {
            return 0;
        };
        if upstream_ack_seq > m.highest_sent_upstream_seq {
            return m.confirmed_client_seq;
        }
        m.confirmed_upstream_seq = m.confirmed_upstream_seq.max(upstream_ack_seq);
        let confirmed_keys: Vec<u64> =
            m.upstream_to_client.range(..=upstream_ack_seq).map(|(&k, _)| k).collect();
        for k in confirmed_keys {
            if let Some(cs) = m.upstream_to_client.remove(&k)
                && !m.ack_blocked
            {
                m.confirmed_client_seq = m.confirmed_client_seq.max(cs);
            }
        }
        m.confirmed_client_seq
    }

    /// Resets per-attachment upstream sequence numbering when a relayed viewer attaches.
    pub fn on_relayed_reattach(&self, channel: u32) {
        let mut meta = self.relay_meta();
        let m = meta.entry(channel).or_default();
        m.ack_blocked |= m.highest_sent_upstream_seq > m.confirmed_upstream_seq;
        m.next_upstream_seq = 1;
        m.highest_sent_upstream_seq = 0;
        m.confirmed_upstream_seq = 0;
        m.has_unconfirmed_data = false;
        m.upstream_to_client.clear();
    }

    /// Handles a dropped upstream line: never restores already-sent writes into `pending_input`
    /// (avoiding duplicate execution on a new channel and Ctrl-C cancellation races). Returns
    /// `true` iff unconfirmed writes were in flight so the user is notified of ambiguous delivery.
    pub fn on_relayed_line_lost(&self, channel: u32) -> bool {
        let mut meta = self.relay_meta();
        let Some(m) = meta.get_mut(&channel) else { return false };
        m.ack_blocked |= m.highest_sent_upstream_seq > m.confirmed_upstream_seq;
        let ambiguous = m.has_unconfirmed_data || m.highest_sent_upstream_seq > m.confirmed_upstream_seq;
        m.has_unconfirmed_data = false;
        m.highest_sent_upstream_seq = 0;
        m.confirmed_upstream_seq = 0;
        m.upstream_to_client.clear();
        ambiguous
    }

    pub fn remove_relay_meta(&self, channel: u32) {
        self.relay_meta().remove(&channel);
    }
}

struct Stream {
    pending: VecDeque<u8>,
    resizes: VecDeque<(usize, Vec<u8>)>,
    pty_states: VecDeque<(usize, u8, u64)>,
    paused: bool,
    credit: usize,
    /// The program ended: CLOSE (with this reason) once `pending` is out.
    ending: Option<Vec<u8>>,
    /// This channel is relayed to another core.
    relayed: bool,
    /// Focused streams always drain before unfocused background streams.
    focused: bool,
    /// Last time a `DATA` chunk was emitted for this stream (for degraded pacing).
    last_sent: Option<Instant>,
}

/// What one connection still has to send. Control frames always go first;
/// focused streams always drain before unfocused background streams (and when
/// the link is degraded, unfocused streams are paced to `BACKGROUND_DEGRADED_INTERVAL`),
/// each limited by its own credit, so a viewer that stops reading never holds up
/// typing, replies, focused panes, or other viewers.
#[derive(Default)]
pub struct Outbox {
    control: VecDeque<Vec<u8>>,
    control_bytes: usize,
    /// Past `MAX_CONTROL`: everything dropped, nothing more taken or sent.
    overflowed: bool,
    streams: BTreeMap<u32, Stream>,
    turn: u32,
    link_health: LinkHealth,
}

impl Outbox {
    pub fn control(&mut self, frame: Vec<u8>) {
        if self.overflowed {
            return;
        }
        self.control_bytes += frame.len();
        if self.control_bytes > MAX_CONTROL {
            *self = Outbox { overflowed: true, ..Outbox::default() };
            return;
        }
        self.control.push_back(frame);
    }

    pub fn open(&mut self, channel: u32) {
        self.streams.insert(
            channel,
            Stream {
                pending: VecDeque::new(),
                resizes: VecDeque::new(),
                pty_states: VecDeque::new(),
                paused: false,
                credit: WINDOW,
                ending: None,
                relayed: false,
                focused: false,
                last_sent: None,
            },
        );
    }

    pub fn set_focused(&mut self, channel: u32, focused: bool) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.focused = focused;
        }
    }

    pub fn is_focused(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| s.focused)
    }

    pub fn set_link_health(&mut self, health: LinkHealth) {
        self.link_health = health;
    }

    pub fn link_health(&self) -> LinkHealth {
        self.link_health
    }

    pub fn set_relayed(&mut self, channel: u32, relayed: bool) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.relayed = relayed;
        }
    }

    pub fn is_relayed(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| s.relayed)
    }

    /// Attach output must wait until the reply installs the receiver's channel mapping.
    pub fn open_paused(&mut self, channel: u32) {
        self.open(channel);
        self.streams.get_mut(&channel).unwrap().paused = true;
    }

    pub fn resume(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.paused = false;
        }
    }

    pub fn can_send(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| !s.paused && s.credit > 0)
    }

    /// Queues a `PTY_STATE` frame in-order behind previously queued `DATA` on `channel`
    /// so it cannot overtake output bytes or fire ahead of an attach reply.
    pub fn pty_state(&mut self, channel: u32, flags: u8, ack_seq: u64) {
        if let Some(s) = self.streams.get_mut(&channel) {
            let at = s.pending.len();
            if let Some(last) = s.pty_states.back_mut().filter(|(pos, _, _)| *pos == at) {
                *last = (at, flags, ack_seq);
            } else {
                s.pty_states.push_back((at, flags, ack_seq));
            }
        }
    }

    /// Supersede pending output with a new grid and an authoritative repaint.
    /// A partly delivered escape sequence is cancelled by the repaint's CAN.
    pub fn resize(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.pending.clear();
            s.resizes.clear();
            s.resizes.push_back((0, size.to_vec()));
            if let Some((_, flags, ack_seq)) = s.pty_states.pop_back() {
                s.pty_states.clear();
                s.pty_states.push_back((0, flags, ack_seq));
            }
        }
    }

    /// Relay boundaries keep bytes already charged to the upstream credit window.
    pub fn ordered_resize(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.resizes.push_back((s.pending.len(), size.to_vec()));
        }
    }

    /// Discard a paused allocation that was never returned to its client.
    pub(crate) fn discard(&mut self, channel: u32) {
        self.streams.remove(&channel);
    }

    /// Ends a stream now (the viewer detached): whatever is queued is dropped.
    pub fn close(&mut self, channel: u32, reason: &[u8]) {
        self.streams.remove(&channel);
        self.control(encode(channel, CLOSE, reason));
    }

    /// Ends a stream once its queued output is delivered (the program ended:
    /// its last screen is what the viewer most wants to see).
    pub fn finish(&mut self, channel: u32, reason: &[u8]) {
        match self.streams.get_mut(&channel) {
            Some(s) => {
                s.relayed = false;
                s.ending = Some(reason.to_vec());
            }
            None => self.control(encode(channel, CLOSE, reason)),
        }
    }

    /// Queues stream output. Returns false (and drops the backlog) when the
    /// viewer is too far behind: the caller replaces it with a repaint.
    pub fn data(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.pending.len() + bytes.len() > MAX_PENDING {
            s.pending.clear();
            let latest = s.resizes.pop_back();
            s.resizes.clear();
            if let Some((_, size)) = latest {
                s.resizes.push_back((0, size));
            }
            if let Some((_, flags, ack_seq)) = s.pty_states.pop_back() {
                s.pty_states.clear();
                s.pty_states.push_back((0, flags, ack_seq));
            }
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    /// `data` for a stream of whole lines (events): too far behind, it keeps
    /// the rest of a line whose start may be out already, so what replaces
    /// the backlog starts on a line of its own.
    pub fn data_lines(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.pending.len() + bytes.len() > MAX_PENDING {
            let rest = s.pending.iter().position(|b| *b == b'\n').map_or(s.pending.len(), |at| at + 1);
            s.pending.truncate(rest);
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    /// Bytes of buffer this outbox holds now, sent or not.
    pub fn held(&self) -> usize {
        self.control.capacity() * size_of::<Vec<u8>>()
            + self.control.iter().map(Vec::capacity).sum::<usize>()
            + self.streams.values().map(|s| s.pending.capacity()).sum::<usize>()
    }

    pub fn queued(&self, channel: u32) -> usize {
        self.streams.get(&channel).map_or(0, |s| s.pending.len())
    }

    pub fn credit(&mut self, channel: u32, bytes: usize) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.credit = s.credit.saturating_add(bytes);
        }
    }

    /// Earliest instant at which a paced background stream becomes eligible to send
    /// when the link is degraded.
    pub fn next_pace_deadline(&self) -> Option<Instant> {
        if self.overflowed || !self.link_health.degraded {
            return None;
        }
        self.streams
            .values()
            .filter(|s| !s.focused && !s.paused && s.credit > 0 && !s.pending.is_empty())
            .filter_map(|s| s.last_sent.map(|t| t + BACKGROUND_DEGRADED_INTERVAL))
            .min()
    }

    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        self.next_frame_at(Instant::now())
    }

    pub(crate) fn next_frame_at(&mut self, now: Instant) -> Option<Vec<u8>> {
        if let Some(frame) = self.control.pop_front() {
            self.control_bytes -= frame.len();
            if self.control.is_empty() {
                self.control = VecDeque::new();
            }
            return Some(frame);
        }
        if let Some((&channel, _)) = self.streams.iter().find(|(_, s)| {
            !s.paused
                && s.resizes.front().is_none_or(|(at, _)| *at > 0)
                && s.pty_states.front().is_some_and(|(at, _, _)| *at == 0)
        }) {
            let (_, flags, ack_seq) = self.streams.get_mut(&channel).unwrap().pty_states.pop_front().unwrap();
            return Some(encode(channel, PTY_STATE, &encode_pty_state(flags, ack_seq)));
        }
        if let Some((&channel, _)) = self
            .streams
            .iter()
            .find(|(_, s)| !s.paused && s.ending.is_some() && s.pending.is_empty() && s.pty_states.is_empty())
        {
            let reason = self.streams.remove(&channel).and_then(|s| s.ending).unwrap_or_default();
            return Some(encode(channel, CLOSE, &reason));
        }
        let degraded = self.link_health.degraded;
        let focused_ready: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, s)| s.focused && !s.paused && s.credit > 0 && !s.pending.is_empty())
            .map(|(ch, _)| *ch)
            .collect();
        let ready: Vec<u32> = if !focused_ready.is_empty() {
            focused_ready
        } else {
            self.streams
                .iter()
                .filter(|(_, s)| {
                    !s.paused
                        && s.credit > 0
                        && !s.pending.is_empty()
                        && (!degraded
                            || s.last_sent
                                .is_none_or(|t| now.saturating_duration_since(t) >= BACKGROUND_DEGRADED_INTERVAL))
                })
                .map(|(ch, _)| *ch)
                .collect()
        };
        let channel = *ready.iter().find(|ch| **ch > self.turn).or(ready.first())?;
        self.turn = channel;
        let s = self.streams.get_mut(&channel).expect("ready stream");
        if s.resizes.front().is_some_and(|(at, _)| *at == 0) {
            let (_, size) = s.resizes.pop_front().unwrap();
            return Some(encode(channel, RESIZE, &size));
        }
        let resize_boundary = s.resizes.front().map_or(usize::MAX, |(at, _)| *at);
        let pty_boundary = s.pty_states.front().map_or(usize::MAX, |(at, _, _)| if *at == 0 { usize::MAX } else { *at });
        let boundary = resize_boundary.min(pty_boundary);
        let n = s.pending.len().min(s.credit).min(CHUNK).min(boundary);
        for (at, _) in &mut s.resizes {
            *at -= n;
        }
        for (at, _, _) in &mut s.pty_states {
            *at = at.saturating_sub(n);
        }
        s.credit -= n;
        if !s.focused {
            s.last_sent = Some(now);
        }
        let chunk: Vec<u8> = s.pending.drain(..n).collect();
        // Sent all it had (a first paint, a burst): an idle viewer keeps no buffer.
        if s.pending.is_empty() {
            s.pending = VecDeque::new();
        }
        Some(encode(channel, DATA, &chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_that_got_everything_holds_no_buffer_until_more_comes() {
        let mut out = Outbox::default();
        out.open(1);
        out.control(encode(0, DATA, b"attach reply"));
        out.data(1, &vec![b'p'; 200 << 10]); // a first paint with history
        assert!(out.held() >= 200 << 10);
        let mut sent = 0;
        while let Some(frame) = out.next_frame() {
            sent += frame.len();
            out.credit(1, WINDOW);
        }
        assert!(sent > 200 << 10);
        assert_eq!(out.held(), 0, "idle after its first paint");
        out.data(1, b"more");
        assert!(out.held() > 0);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"more");
        assert_eq!(out.held(), 0);
    }

    #[test]
    fn resize_replaces_stalled_and_partially_sent_paints_atomically() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint A");
        out.resize(1, &[90, 0, 30, 0]);
        out.data(1, &vec![b'b'; CHUNK * 2]);
        assert!(out.next_frame().is_none(), "no size transition ahead of stalled DATA");
        out.credit(1, CHUNK);
        let size = out.next_frame().unwrap();
        assert_eq!(size[4], RESIZE);
        assert_eq!(&size[HEADER..], &[90, 0, 30, 0]);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
        out.resize(1, &[100, 0, 40, 0]);
        assert!(!out.data(1, &vec![0; MAX_PENDING + 1]));
        out.data(1, b"\x18latest");
        assert!(out.next_frame().is_none());
        out.credit(1, 100);
        let size = out.next_frame().unwrap();
        assert_eq!(size[4], RESIZE);
        assert_eq!(&size[HEADER..], &[100, 0, 40, 0]);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"\x18latest");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn a_relay_keeps_charged_bytes_before_their_resize_boundary() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.ordered_resize(1, &[90, 0, 30, 0]);
        out.data(1, b"paint");
        assert_eq!(out.queued(1), 15, "upstream bytes must not lose their eventual CREDIT");
        assert!(out.next_frame().is_none());
        out.credit(1, 15);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], &[b'a'; 10]);
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn attach_stream_waits_for_its_reply_before_announcing_the_grid() {
        let mut out = Outbox::default();
        out.open_paused(1);
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint");
        assert!(out.next_frame().is_none());
        out.control(encode(0, DATA, b"attach reply"));
        out.resume(1);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
    }

    #[test]
    fn round_trips_and_rejects_oversized_frames() {
        let frame = encode(7, DATA, b"hi");
        let (channel, kind, len) = decode_header(frame[..HEADER].try_into().unwrap()).unwrap();
        assert_eq!((channel, kind, len, &frame[HEADER..]), (7, DATA, 2, &b"hi"[..]));

        let mut huge = [0u8; HEADER];
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_header(&huge).is_err());
    }

    #[test]
    fn replies_past_the_cap_drop_everything_and_take_nothing_more() {
        let mut out = Outbox::default();
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(out.next_frame().is_some(), "what is sent stops counting");
        out.control(vec![0; MAX_CONTROL / 2]);
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(!out.overflowed);
        out.control(vec![0; 1]);
        out.control(vec![0; 1]);
        assert!(out.overflowed && out.next_frame().is_none());
    }

    #[test]
    fn a_program_that_ends_still_delivers_its_last_output_first() {
        let mut out = Outbox::default();
        out.open(1);
        assert!(out.data(1, &vec![b'a'; WINDOW]));
        assert!(out.data(1, b"FINAL"));
        out.finish(1, b"{}");
        let kinds = |out: &mut Outbox| {
            std::iter::from_fn(|| out.next_frame()).map(|f| (f[4], f.len() - HEADER)).collect::<Vec<_>>()
        };
        let first = kinds(&mut out);
        assert!(first.iter().all(|(kind, _)| *kind == DATA), "no CLOSE while output waits for credit");
        out.credit(1, 5);
        let rest = kinds(&mut out);
        assert_eq!(rest, [(DATA, 5), (CLOSE, 2)], "the last output, then the end");
    }

    #[test]
    fn a_line_stream_that_falls_behind_still_delivers_whole_lines() {
        let mut out = Outbox::default();
        out.open(1);
        let line = [vec![b'x'; 99], b"\n".to_vec()].concat();
        let mut overflowed = false;
        let mut sent = Vec::new();
        for _ in 0..MAX_PENDING / line.len() + 10_000 {
            if !out.data_lines(1, &line) {
                overflowed = out.data(1, b"MISSED\n");
                break;
            }
            while let Some(f) = out.next_frame() {
                sent.extend(&f[HEADER..]); // the window, ending mid-line
            }
        }
        assert!(overflowed);
        out.credit(1, usize::MAX / 2);
        while let Some(f) = out.next_frame() {
            sent.extend(&f[HEADER..]);
        }
        let text = String::from_utf8(sent).unwrap();
        assert!(text.ends_with("MISSED\n"));
        assert!(text.lines().all(|l| l == "MISSED" || l.len() == 99), "a line was cut");
    }

    #[test]
    fn a_stalled_stream_never_blocks_control_or_other_streams() {
        let mut out = Outbox::default();
        out.open(1);
        out.open(2);
        assert!(out.data(1, &vec![b'a'; WINDOW * 2]));
        // Drain stream 1's whole window: it's now stalled waiting for credit.
        let mut sent = 0;
        while let Some(f) = out.next_frame() {
            sent += f.len() - HEADER;
        }
        assert_eq!(sent, WINDOW);

        out.control(encode(0, DATA, b"reply"));
        assert!(out.data(2, b"other viewer"));
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"reply");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"other viewer");
        assert!(out.next_frame().is_none());

        // Streams take turns rather than one starving the other.
        out.credit(1, 100);
        assert!(out.data(2, b"more"));
        let first = out.next_frame().unwrap();
        let second = out.next_frame().unwrap();
        assert_ne!(first[..4], second[..4]);

        // Too far behind: the backlog is dropped so the caller can repaint.
        assert!(!out.data(1, &vec![b'b'; MAX_PENDING]));
    }

    #[test]
    fn relay_ack_requires_a_known_mapping_in_the_current_attachment() {
        let conn = Conn::default();
        assert_eq!(conn.confirm_relayed_ack(1, 30), 0);
        assert_eq!(conn.record_relayed_send(1, Some(30), true), Some(1));
        assert_eq!(conn.confirm_relayed_ack(1, 2), 0);
        assert_eq!(conn.confirm_relayed_ack(1, 1), 30);
        assert_eq!(conn.record_relayed_send(1, Some(31), true), Some(2));
        assert!(conn.on_relayed_line_lost(1));
        conn.on_relayed_reattach(1);
        assert_eq!(conn.record_relayed_send(1, Some(32), true), Some(1));
        assert_eq!(conn.confirm_relayed_ack(1, 1), 30);
    }

    #[test]
    fn relay_ack_edges_never_confirm_more_than_was_sent() {
        let conn = Conn::default();
        // An ACK beyond anything sent (a peer counting its own numbers) confirms nothing new.
        assert_eq!(conn.confirm_relayed_ack(1, u64::MAX), 0);
        assert_eq!(conn.record_relayed_send(1, Some(u64::MAX - 1), true), Some(1));
        assert_eq!(conn.record_relayed_send(1, Some(u64::MAX), true), Some(2));
        assert_eq!(conn.confirm_relayed_ack(1, u64::MAX), 0, "out of range upstream numbers are not cumulative");
        assert_eq!(conn.confirm_relayed_ack(1, 2), u64::MAX);
        assert_eq!(conn.confirm_relayed_ack(1, 1), u64::MAX, "a stale lower ACK never lowers the translation");
        // A downgraded (unsequenced) write blocks every later confirmation for the attachment.
        let conn = Conn::default();
        assert_eq!(conn.record_relayed_send(1, Some(1), true), Some(1));
        conn.mark_relayed_unconfirmed_data(1, true);
        assert_eq!(conn.record_relayed_send(1, Some(3), true), Some(2));
        assert_eq!(conn.confirm_relayed_ack(1, 2), 0);
        // Legacy DATA without a sequence does not block, and a relay without a sequence
        // mapping (no regina_echo there) never invents one.
        let conn = Conn::default();
        conn.mark_relayed_unconfirmed_data(1, false);
        assert_eq!(conn.record_relayed_send(1, Some(9), false), None);
        assert_eq!(conn.confirm_relayed_ack(1, 1), 0);
    }

    fn rng(state: &mut u64) -> u64 {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[tokio::test]
    async fn frame_and_payload_codecs_survive_arbitrary_bytes() {
        let mut state = 0xA076_1D64_78BD_642Fu64;
        for _ in 0..20_000 {
            let len = (rng(&mut state) % 40) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| rng(&mut state) as u8).collect();
            match decode_input_seq(&bytes) {
                Some((seq, rest)) => {
                    assert!(bytes.len() >= 8);
                    assert_eq!(encode_input_seq(seq, rest), bytes);
                }
                None => assert!(bytes.len() < 8),
            }
            match decode_pty_state(&bytes) {
                Some((flags, ack)) => assert_eq!(encode_pty_state(flags, ack).as_slice(), bytes.as_slice()),
                None => assert_ne!(bytes.len(), 9),
            }
            if let Ok(header) = <[u8; HEADER]>::try_from(bytes.as_slice()) {
                match decode_header(&header) {
                    Ok((_, _, len)) => assert!(len <= MAX_PAYLOAD),
                    Err(_) => assert!(u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize > MAX_PAYLOAD),
                }
            }
        }
        // A header announcing more than a frame may carry is an error before any allocation,
        // and a frame cut anywhere is a clean end or an error, never a panic or a hang.
        let (mut client, mut server) = tokio::io::duplex(1 << 16);
        let mut oversized = encode(1, DATA, b"");
        oversized[5..9].copy_from_slice(&((MAX_PAYLOAD as u32) + 1).to_le_bytes());
        tokio::io::AsyncWriteExt::write_all(&mut client, &oversized).await.unwrap();
        assert!(read_frame(&mut server).await.is_err());
        let frame = encode(7, INPUT_SEQ, &encode_input_seq(3, b"abc"));
        for cut in 0..=frame.len() {
            let (mut client, mut server) = tokio::io::duplex(1 << 16);
            tokio::io::AsyncWriteExt::write_all(&mut client, &frame[..cut]).await.unwrap();
            drop(client);
            match read_frame(&mut server).await {
                Ok(Some(whole)) => {
                    assert_eq!(cut, frame.len());
                    assert_eq!(whole, (7, INPUT_SEQ, encode_input_seq(3, b"abc")));
                }
                Ok(None) => assert!(cut < HEADER, "a clean end is only between frames"),
                Err(e) => assert!(cut >= HEADER && cut < frame.len(), "{e} at cut {cut}"),
            }
        }
    }

    #[test]
    fn focused_streams_always_drain_before_background_streams() {
        let mut out = Outbox::default();
        out.open(1); // unfocused background
        out.open(2); // focused
        out.open(3); // unfocused background
        out.open(4); // focused
        out.set_focused(2, true);
        out.set_focused(4, true);
        assert!(!out.is_focused(1));
        assert!(out.is_focused(2));

        // Queue multi-chunk output on background streams first, then focused streams.
        assert!(out.data(1, &vec![b'1'; CHUNK * 2]));
        assert!(out.data(3, &vec![b'3'; CHUNK * 2]));
        assert!(out.data(2, &vec![b'2'; CHUNK * 2]));
        assert!(out.data(4, &vec![b'4'; CHUNK * 2]));

        let t0 = Instant::now();
        let mut channels = Vec::new();
        while let Some(f) = out.next_frame_at(t0) {
            channels.push(u32::from_le_bytes(f[..4].try_into().unwrap()));
        }
        assert_eq!(channels.len(), 8);
        assert!(
            channels[..4].iter().all(|ch| *ch == 2 || *ch == 4),
            "focused streams must drain completely before background: {channels:?}"
        );
        assert!(
            channels[4..].iter().all(|ch| *ch == 1 || *ch == 3),
            "background streams drain after focused streams: {channels:?}"
        );

        // Dynamic focus flip immediately reprioritizes the newly focused channel.
        out.set_focused(2, false);
        out.set_focused(1, true);
        assert!(out.data(2, &vec![b'2'; CHUNK * 2]));
        assert!(out.data(1, &vec![b'1'; CHUNK * 2]));
        let mut flipped = Vec::new();
        while let Some(f) = out.next_frame_at(t0) {
            flipped.push(u32::from_le_bytes(f[..4].try_into().unwrap()));
        }
        assert_eq!(flipped, vec![1, 1, 2, 2]);
    }

    #[test]
    fn degraded_link_paces_background_streams_while_focused_stays_unthrottled() {
        let mut out = Outbox::default();
        out.open(1); // focused
        out.open(2); // unfocused background
        out.open(3); // unfocused background
        out.set_focused(1, true);
        let degraded = LinkHealth { rtt_ms: 180, loss_bps: 300, degraded: true };
        out.set_link_health(degraded);
        assert_eq!(out.link_health(), degraded);

        assert!(out.data(1, &vec![b'f'; CHUNK * 3]));
        assert!(out.data(2, &vec![b'b'; CHUNK * 3]));
        assert!(out.data(3, &vec![b'c'; CHUNK * 3]));

        let t0 = Instant::now();
        // Focused stream drains all 3 chunks immediately without pacing.
        for _ in 0..3 {
            let f = out.next_frame_at(t0).expect("focused stream unthrottled");
            assert_eq!(u32::from_le_bytes(f[..4].try_into().unwrap()), 1);
        }

        // Each unfocused stream gets at most 1 chunk in this 250ms window.
        let b1 = out.next_frame_at(t0).expect("first chunk for background stream 2");
        assert_eq!(u32::from_le_bytes(b1[..4].try_into().unwrap()), 2);
        let b2 = out.next_frame_at(t0 + Duration::from_millis(10)).expect("first chunk for background stream 3");
        assert_eq!(u32::from_le_bytes(b2[..4].try_into().unwrap()), 3);

        // Before 250ms elapses, both background streams are throttled.
        assert!(out.next_frame_at(t0 + Duration::from_millis(200)).is_none());
        assert!(out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL - Duration::from_millis(1)).is_none());

        // Stream 2 becomes eligible again at t0 + 250ms, while stream 3 waits until t0 + 260ms.
        let b1_next = out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL).expect("stream 2 paced chunk");
        assert_eq!(u32::from_le_bytes(b1_next[..4].try_into().unwrap()), 2);
        assert!(out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL).is_none());

        let b2_next =
            out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL + Duration::from_millis(10)).expect("stream 3 paced");
        assert_eq!(u32::from_le_bytes(b2_next[..4].try_into().unwrap()), 3);

        // If paced background chatter fills past MAX_PENDING, the backlog naturally coalesces.
        assert!(!out.data(2, &vec![b'z'; MAX_PENDING]));
        assert_eq!(out.queued(2), 0);
    }

    #[test]
    fn healthy_link_delivers_background_streams_unthrottled() {
        let mut out = Outbox::default();
        out.open(1);
        out.open(2);
        out.set_link_health(LinkHealth { rtt_ms: 25, loss_bps: 0, degraded: false });

        assert!(out.data(1, &vec![b'a'; CHUNK * 4]));
        assert!(out.data(2, &vec![b'b'; CHUNK * 4]));

        let t0 = Instant::now();
        let mut count = 0usize;
        while out.next_frame_at(t0).is_some() {
            count += 1;
        }
        assert_eq!(count, 8, "all background chunks must drain without pacing when degraded == false");

        // Recovering from degraded -> healthy immediately releases throttled chunks.
        out.set_link_health(LinkHealth { rtt_ms: 200, loss_bps: 0, degraded: true });
        assert!(out.data(1, &vec![b'x'; CHUNK * 3]));
        let t1 = t0 + BACKGROUND_DEGRADED_INTERVAL;
        assert!(out.next_frame_at(t1).is_some());
        assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_none(), "throttled while degraded");

        out.set_link_health(LinkHealth { rtt_ms: 30, loss_bps: 0, degraded: false });
        assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_some());
        assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_some());
        assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_none());
    }

    #[test]
    fn pty_state_drains_in_order_after_attach_reply_and_preceding_data() {
        let mut out = Outbox::default();
        out.open_paused(1);
        out.data(1, b"paint");
        out.pty_state(1, 3, 0);
        // Must not emit PTY_STATE while channel is paused ahead of attach reply.
        assert!(out.next_frame().is_none());

        out.control(encode(0, DATA, b"attach reply"));
        out.resume(1);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
        let data = out.next_frame().unwrap();
        assert_eq!((data[4], &data[HEADER..]), (DATA, b"paint".as_slice()));
        let state = out.next_frame().unwrap();
        assert_eq!(state[4], PTY_STATE);
        assert_eq!(decode_pty_state(&state[HEADER..]), Some((3, 0)));

        // Subsequent live output followed by PTY_STATE preserves DATA -> PTY_STATE ordering.
        out.data(1, b"echo");
        out.pty_state(1, 3, 5);
        out.data(1, b"more");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"echo");
        let st = out.next_frame().unwrap();
        assert_eq!(decode_pty_state(&st[HEADER..]), Some((3, 5)));
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"more");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn next_pace_deadline_reports_earliest_throttled_background_stream() {
        let mut out = Outbox::default();
        out.open(2);
        out.open(3);
        out.set_link_health(LinkHealth { rtt_ms: 200, loss_bps: 300, degraded: true });
        assert!(out.next_pace_deadline().is_none());

        out.data(2, &vec![b'b'; CHUNK * 2]);
        out.data(3, &vec![b'c'; CHUNK * 2]);
        let t0 = Instant::now();
        assert!(out.next_frame_at(t0).is_some());
        assert!(out.next_frame_at(t0 + Duration::from_millis(10)).is_some());
        assert!(out.next_frame_at(t0 + Duration::from_millis(20)).is_none());
        assert_eq!(out.next_pace_deadline(), Some(t0 + BACKGROUND_DEGRADED_INTERVAL));

        out.set_link_health(LinkHealth { rtt_ms: 20, loss_bps: 0, degraded: false });
        assert!(out.next_pace_deadline().is_none());
    }
}
