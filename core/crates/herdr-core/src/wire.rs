//! Framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.
//! Channel 0 carries JSON-RPC messages; attach streams get their own channels.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};

mod lazy;
pub use lazy::LazyBuf;

// The frame format and its small payload codecs are shared with direct
// clients (the mobile app): one implementation, in regina-wire.
pub use regina_wire::frame::{
    AUTOMATIC_INPUT, CLOSE, CREDIT, DATA, FACTS, FOCUS, HEADER, HISTORY, HISTORY_END, INPUT_SEQ, MAX_PAYLOAD, PING,
    PONG, PTY_STATE, READY, RESIZE, SCHED_FOCUS, WINDOW, decode_header, decode_history, decode_input_seq, decode_ping,
    decode_pty_state, decode_ready, encode, encode_history, encode_input_seq, encode_ping, encode_pty_state,
    encode_ready,
};

/// Output kept for a viewer that stopped reading; past it, it gets a repaint instead.
pub const MAX_PENDING: usize = 4 << 20;
/// Replies kept for a client that stopped reading; past it, it is dropped.
pub const MAX_CONTROL: usize = 64 << 20;
const CHUNK: usize = 16 * 1024;
/// Minimum interval between chunks of an unfocused background stream when the link is degraded.
pub const BACKGROUND_DEGRADED_INTERVAL: Duration = Duration::from_millis(250);
/// RTT threshold (ms) at or above which a connection is considered degraded and
/// background terminal streams are paced.
pub const DEGRADED_RTT_MS: u32 = 150;

/// Live link telemetry pushed by a transport layer into an [`Outbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkHealth {
    pub rtt_ms: u32,
    pub loss_bps: u32,
    pub degraded: bool,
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
    /// Deferred history passed through from there.
    pub history: RelayHistory,
}

/// Where a relayed `deferred_history` stream is, so a lost line can still close it.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayHistory {
    /// The reply here confirmed it: the viewer waits for READY and HISTORY_END.
    pub deferred: bool,
    /// The viewer's grid, for a READY the relay has to make up.
    pub size: (u16, u16),
    pub ready: bool,
    pub ended: bool,
    pub lines: u32,
}

/// Transport-agnostic control-channel RTT probe state (used on TCP-TLS and SSH).
#[derive(Default)]
pub struct RttProbe {
    next_nonce: u64,
    inflight: VecDeque<(u64, Instant)>,
    /// True once this peer has answered at least one `PING` with a `PONG`.
    /// Older peers that ignore `PING` must never be permanently throttled.
    seen_pong: bool,
}

impl RttProbe {
    const MAX_INFLIGHT: usize = 4;

    /// Allocates the next ping nonce and records its send timestamp. If this
    /// peer speaks `PING`/`PONG` (`seen_pong`) and an earlier probe is still
    /// unanswered past `DEGRADED_RTT_MS`, returns a degraded `LinkHealth` sample
    /// immediately so links with `RTT > ping_every()` still engage pacing.
    pub fn next_ping(&mut self, now: Instant) -> (u64, Option<LinkHealth>) {
        let overdue = if self.seen_pong {
            self.inflight.front().and_then(|&(_, sent_at)| {
                let elapsed_ms = now.saturating_duration_since(sent_at).as_millis().min(u128::from(u32::MAX)) as u32;
                (elapsed_ms >= DEGRADED_RTT_MS).then_some(LinkHealth { rtt_ms: elapsed_ms, loss_bps: 0, degraded: true })
            })
        } else {
            None
        };
        self.next_nonce = self.next_nonce.wrapping_add(1).max(1);
        let nonce = self.next_nonce;
        if self.inflight.len() >= Self::MAX_INFLIGHT {
            self.inflight.pop_front();
        }
        self.inflight.push_back((nonce, now));
        (nonce, overdue)
    }

    pub fn on_pong(&mut self, nonce: u64, now: Instant) -> Option<LinkHealth> {
        let pos = self.inflight.iter().position(|&(n, _)| n == nonce)?;
        let (_, sent_at) = self.inflight[pos];
        self.inflight.drain(..=pos);
        self.seen_pong = true;
        let rtt_ms = now.saturating_duration_since(sent_at).as_millis().min(u128::from(u32::MAX)) as u32;
        Some(LinkHealth { rtt_ms, loss_bps: 0, degraded: rtt_ms >= DEGRADED_RTT_MS })
    }
}

/// A framed connection as the rest of the core sees it: queue frames, wake the writer.
#[derive(Default)]
pub struct Conn {
    /// A direct network client: how it came (`quic`, `tls`) and from where.
    pub(crate) arrived: std::sync::OnceLock<(String, String)>,
    /// Set once by QUIC hello, before any attach. All other connections are stream-only.
    pub(crate) mixed_input: std::sync::atomic::AtomicBool,
    /// Set once by QUIC hello when the client opted into per-channel unidirectional streams.
    pub(crate) per_channel_streams: std::sync::atomic::AtomicBool,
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
    /// A viewer on it is still being sent its history (`viewers::history`).
    pub history: std::sync::atomic::AtomicBool,
    /// Per-channel relayed input buffers & sequence translation offsets.
    relay_meta: std::sync::Mutex<std::collections::HashMap<u32, RelayViewerMeta>>,
    /// The other end of a direct (QUIC/TCP) connection.
    pub(crate) peer_addr: std::sync::OnceLock<std::net::SocketAddr>,
    /// The client a direct (QUIC/TCP) connection authenticated as with its own key.
    pub(crate) client: std::sync::OnceLock<crate::api::DirectClient>,
    /// Forwarded TCP connections on it, by channel (`forward.rs`).
    pub tunnels: std::sync::Mutex<std::collections::HashMap<u32, crate::forward::Tunnel>>,
    /// Control-channel RTT probe bookkeeping (for TCP-TLS / SSH / local).
    rtt_probe: std::sync::Mutex<RttProbe>,
    /// Last applied QUIC `SendStream::set_priority` per channel (when `per_channel_streams` is active).
    stream_priorities: std::sync::Mutex<std::collections::HashMap<u32, i32>>,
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
    pub fn record_relayed_send(&self, channel: u32, client_seq: Option<u64>, supports_echo: bool) -> Option<u64> {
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
        let confirmed_keys: Vec<u64> = m.upstream_to_client.range(..=upstream_ack_seq).map(|(&k, _)| k).collect();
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

    /// Notes a deferred-history frame passed through on `channel`.
    pub fn relay_history_frame(&self, channel: u32, kind: u8, payload: &[u8]) {
        let mut meta = self.relay_meta();
        let h = &mut meta.entry(channel).or_default().history;
        match kind {
            READY => h.ready = true,
            HISTORY => h.lines = h.lines.saturating_add(decode_history(payload).map_or(0, |(n, _, _)| n)),
            HISTORY_END => h.ended = true,
            _ => {}
        }
    }

    /// The line there was lost: a reattach sends a plain paint, so whatever of
    /// READY and HISTORY_END the viewer still waits for, the relay sends now.
    pub fn relay_history_cut(&self, channel: u32) -> Vec<Vec<u8>> {
        let mut meta = self.relay_meta();
        let Some(m) = meta.get_mut(&channel) else { return Vec::new() };
        let h = &mut m.history;
        let mut frames = Vec::new();
        if h.deferred && !h.ready {
            frames.push(encode(channel, READY, &encode_ready(h.size.0, h.size.1, 0)));
            h.ready = true;
        }
        if h.ready && !h.ended {
            frames.push(encode(channel, HISTORY_END, &h.lines.to_le_bytes()));
            h.ended = true;
        }
        frames
    }

    pub fn remove_relay_meta(&self, channel: u32) {
        self.relay_meta().remove(&channel);
    }

    pub fn next_ping(&self, now: Instant) -> (u64, Option<LinkHealth>) {
        self.rtt_probe.lock().unwrap_or_else(|p| p.into_inner()).next_ping(now)
    }

    pub fn on_pong(&self, nonce: u64, now: Instant) -> Option<LinkHealth> {
        self.rtt_probe.lock().unwrap_or_else(|p| p.into_inner()).on_pong(nonce, now)
    }

    pub(crate) fn record_stream_priority(&self, channel: u32, priority: i32) {
        self.stream_priorities.lock().unwrap_or_else(|p| p.into_inner()).insert(channel, priority);
    }

    pub(crate) fn clear_stream_priority(&self, channel: u32) {
        self.stream_priorities.lock().unwrap_or_else(|p| p.into_inner()).remove(&channel);
    }

    pub fn channel_stream_priority(&self, channel: u32) -> Option<i32> {
        self.stream_priorities.lock().unwrap_or_else(|p| p.into_inner()).get(&channel).copied()
    }
}

impl Stream {
    /// The output the marks stand behind was dropped for a replacement paint:
    /// they wait for it, and READY takes on a new grid.
    fn supersede_marks(&mut self, size: Option<&[u8]>) {
        if self.marks.is_empty() {
            return;
        }
        self.marks_wait = true;
        for (at, frame) in &mut self.marks {
            *at = 0;
            if let Some(size) = size.filter(|size| size.len() == 4)
                && frame[4] == READY
                && frame.len() == HEADER + 8
            {
                frame[HEADER..HEADER + 4].copy_from_slice(size);
            }
        }
    }

    /// Whole HISTORY frames can exceed the remaining window. Repay that
    /// excess before sending further credit-bearing output.
    fn charge_history(&mut self, frame: &[u8]) {
        if frame[4] == HISTORY {
            let bytes = frame.len() - HEADER;
            self.history_debt = bytes.saturating_sub(self.credit);
            self.credit = self.credit.saturating_sub(bytes);
        }
    }

    fn has_output(&self) -> bool {
        !self.pending.is_empty() || (self.history.is_some() && self.marks.is_empty())
    }

    /// A completed feed may signal its end while waiting for a credit refund.
    fn free_history_end(&self) -> bool {
        self.credit == 0 && self.marks.is_empty()
            && self.history.as_ref().is_some_and(|frame| frame[4] == HISTORY_END)
    }
}

struct Stream {
    pending: VecDeque<u8>,
    resizes: VecDeque<(usize, Vec<u8>)>,
    pty_states: VecDeque<(usize, u8, u64)>,
    /// Whole frames that keep their place among the pending bytes (READY).
    marks: VecDeque<(usize, Vec<u8>)>,
    /// The output the marks followed was dropped: they follow its replacement paint instead.
    marks_wait: bool,
    /// The next HISTORY frame: it goes when no mark waits, taking turns with DATA.
    history: Option<Vec<u8>>,
    history_turn: bool,
    paused: bool,
    credit: usize,
    history_debt: usize,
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
                marks: VecDeque::new(),
                marks_wait: false,
                history: None,
                history_turn: false,
                paused: false,
                credit: WINDOW,
                history_debt: 0,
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

    /// Queues a whole frame behind the output queued so far on `channel`.
    pub fn mark(&mut self, channel: u32, frame: Vec<u8>) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.marks.push_back((s.pending.len(), frame));
        }
    }

    /// Whether `channel` can take its next HISTORY frame now: it is out of
    /// the reply's way, past its marks and has nothing queued. HISTORY_END needs no credit.
    pub fn history_room(&self, channel: u32, finished: bool) -> bool {
        self.streams
            .get(&channel)
            .is_some_and(|s| !s.paused && (finished || s.credit > 0) && s.marks.is_empty() && s.history.is_none())
    }

    pub fn history(&mut self, channel: u32, frame: Vec<u8>) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.history = Some(frame);
        }
    }

    /// Supersede pending output with a new grid and an authoritative repaint.
    /// A partly delivered escape sequence is cancelled by the repaint's CAN.
    pub fn resize(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.pending.clear();
            s.supersede_marks(Some(size));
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
            s.supersede_marks(None);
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
        if std::mem::take(&mut s.marks_wait) {
            let at = s.pending.len();
            s.marks.iter_mut().for_each(|(mark, _)| *mark = at);
        }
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

    #[cfg(test)]
    fn credit_left(&self, channel: u32) -> usize {
        self.streams.get(&channel).map_or(0, |s| s.credit)
    }

    pub fn queued(&self, channel: u32) -> usize {
        self.streams.get(&channel).map_or(0, |s| s.pending.len())
    }

    pub fn credit(&mut self, channel: u32, bytes: usize) {
        if let Some(s) = self.streams.get_mut(&channel) {
            let repaid = bytes.min(s.history_debt);
            s.history_debt -= repaid;
            s.credit = s.credit.saturating_add(bytes - repaid);
        }
    }

    pub(crate) fn tunnel_credit(&mut self, channel: u32, bytes: usize) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.credit = s.credit.saturating_add(bytes).min(WINDOW);
        }
    }

    /// Earliest instant at which a paced background stream becomes eligible to send
    /// when the link is degraded.
    pub fn next_pace_deadline(&self) -> Option<Instant> {
        self.next_pace_deadline_where(|_| true)
    }

    /// Like `next_pace_deadline`, considering only channels for which `allow(ch)` is true.
    pub fn next_pace_deadline_where(&self, mut allow: impl FnMut(u32) -> bool) -> Option<Instant> {
        if self.overflowed || !self.link_health.degraded {
            return None;
        }
        self.streams
            .iter()
            .filter(|(ch, s)| !s.focused && !s.paused && s.credit > 0 && s.has_output() && allow(**ch))
            .filter_map(|(_, s)| s.last_sent.map(|t| t + BACKGROUND_DEGRADED_INTERVAL))
            .min()
    }

    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        self.next_frame_at_where(Instant::now(), |_| true)
    }

    /// Like `next_frame`, skipping non-`CLOSE` stream frames on channels for which
    /// `allow(ch)` returns false (e.g. a backpressured per-channel QUIC stream) so
    /// control frames and other channels are never head-of-line blocked.
    pub fn next_frame_where(&mut self, allow: impl FnMut(u32) -> bool) -> Option<Vec<u8>> {
        self.next_frame_at_where(Instant::now(), allow)
    }

    #[cfg(test)]
    pub(crate) fn next_frame_at(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.next_frame_at_where(now, |_| true)
    }

    pub(crate) fn next_frame_at_where(&mut self, now: Instant, mut allow: impl FnMut(u32) -> bool) -> Option<Vec<u8>> {
        if let Some(frame) = self.control.pop_front() {
            self.control_bytes -= frame.len();
            if self.control.is_empty() {
                self.control = VecDeque::new();
            }
            return Some(frame);
        }
        if let Some((&channel, _)) = self.streams.iter().find(|(ch, s)| {
            !s.paused
                && s.resizes.front().is_none_or(|(at, _)| *at > 0)
                && s.pty_states.front().is_some_and(|(at, _, _)| *at == 0)
                && allow(**ch)
        }) {
            let (_, flags, ack_seq) = self.streams.get_mut(&channel).unwrap().pty_states.pop_front().unwrap();
            return Some(encode(channel, PTY_STATE, &encode_pty_state(flags, ack_seq)));
        }
        if let Some((_, s)) = self.streams.iter_mut().find(|(ch, s)| {
            !s.paused
                && (s.free_history_end()
                    || (!s.marks_wait
                        && s.marks.front().is_some_and(|(at, frame)| *at == 0 && (frame[4] != HISTORY || s.credit > 0))
                        && s.resizes.front().is_none_or(|(at, _)| *at > 0)
                        && s.pty_states.front().is_none_or(|(at, _, _)| *at > 0)))
                && allow(**ch)
        }) {
            if s.free_history_end() {
                return s.history.take();
            }
            let (_, frame) = s.marks.pop_front()?;
            s.charge_history(&frame);
            return Some(frame);
        }
        if let Some((&channel, _)) = self.streams.iter().find(|(_, s)| {
            !s.paused && s.ending.is_some() && s.pending.is_empty() && s.pty_states.is_empty() && s.marks.is_empty()
        }) {
            let reason = self.streams.remove(&channel).and_then(|s| s.ending).unwrap_or_default();
            return Some(encode(channel, CLOSE, &reason));
        }
        let degraded = self.link_health.degraded;
        let focused_ready: Vec<u32> = self
            .streams
            .iter()
            .filter(|(ch, s)| s.focused && !s.paused && s.credit > 0 && s.has_output() && allow(**ch))
            .map(|(ch, _)| *ch)
            .collect();
        let ready: Vec<u32> = if !focused_ready.is_empty() {
            focused_ready
        } else {
            self.streams
                .iter()
                .filter(|(ch, s)| {
                    !s.paused
                        && s.credit > 0
                        && s.has_output()
                        && (!degraded
                            || s.last_sent
                                .is_none_or(|t| now.saturating_duration_since(t) >= BACKGROUND_DEGRADED_INTERVAL))
                        && allow(**ch)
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
        if s.marks.is_empty() && (s.pending.is_empty() || s.history_turn) && s.history.is_some() {
            let frame = s.history.take().expect("history frame");
            s.charge_history(&frame);
            s.history_turn = false;
            if !s.focused {
                s.last_sent = Some(now);
            }
            return Some(frame);
        }
        s.history_turn = s.history.is_some();
        let resize_boundary = s.resizes.front().map_or(usize::MAX, |(at, _)| *at);
        let pty_boundary =
            s.pty_states.front().map_or(usize::MAX, |(at, _, _)| if *at == 0 { usize::MAX } else { *at });
        let mark_boundary = s.marks.front().filter(|_| !s.marks_wait).map_or(usize::MAX, |(at, _)| *at);
        let boundary = resize_boundary.min(pty_boundary).min(mark_boundary);
        let n = s.pending.len().min(s.credit).min(CHUNK).min(boundary);
        for (at, _) in &mut s.resizes {
            *at -= n;
        }
        for (at, _) in &mut s.marks {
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
mod tests;
