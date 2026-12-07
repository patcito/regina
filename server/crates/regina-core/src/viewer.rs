//! An attach stream (COMPAT W4-W12): one viewer of one terminal on one
//! connection channel.

use crate::conn::{Chan, Conn};
use crate::outbox::{BEHIND_LIMIT, Outbox};
use crate::record::Record;
use crate::term::Term;
use bytes::Bytes;
use regina_proto::frame;
use regina_vt::{Anchor, Screen};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

/// Mixed contract (D6): waiting frames and bytes before the viewer is closed.
const REORDER_FRAMES: usize = 64;
const REORDER_BYTES: usize = 4 << 20;
/// The Display fields a viewer may report (W2 FACTS).
const DISPLAY_KEYS: [&str; 4] = ["fg", "bg", "cursor", "cell"];

pub struct Opts {
    pub observe: bool,
    pub resize_notifications: bool,
    pub automatic_input: bool,
    pub deferred: bool,
    /// Mixed input contract (ordered key datagrams on direct QUIC).
    pub mixed: bool,
    pub relay: Option<String>,
    /// The viewer size policy (W7a): the size follows the viewer in use; this
    /// one reports how it shows the terminal (VIEW) and is told every grid.
    pub size_policy: bool,
    /// Its VIEW state at attach (`frame::VIEW_*`).
    pub view: u8,
}

struct History {
    /// Rows still to send are those above this anchor (it marks the last sent row's top).
    anchor: Option<Anchor>,
    /// Rows above `anchor` still to send (`None` before the first chunk).
    next_top: u32,
    left: u32,
    sent: u32,
}

struct State {
    size: (u16, u16),
    focused: bool,
    active: u64,
    /// When it was last used (`set_active`), for the W7a handover.
    used_at: Option<std::time::Instant>,
    /// Highest accepted input sequence (the ACK watermark).
    ack: u64,
    last_pty: Option<(u8, u64)>,
    display: Value,
    pending: BTreeMap<u64, Vec<u8>>,
    pending_bytes: usize,
    history: Option<History>,
    /// W7a: how the viewer shows the terminal (`frame::VIEW_*`).
    view: u8,
    /// W7a: the grid this viewer was last told (RESIZE), from its first frames on.
    told: Option<(u16, u16)>,
}

pub struct Viewer {
    pub conn: Weak<Conn>,
    pub conn_id: u64,
    pub channel: u32,
    pub term: Weak<Term>,
    pub kind: Option<String>,
    pub observe: bool,
    pub resize_notifications: bool,
    pub automatic_input: bool,
    pub mixed: bool,
    pub relay: Option<String>,
    pub size_policy: bool,
    pub since_ms: u64,
    st: Mutex<State>,
    out: Mutex<Outbox>,
    /// Serializes sequenced input from the stream and from key datagrams
    /// (D6): numbering, delivery and the ACK move together.
    input: Mutex<()>,
}

impl Viewer {
    pub fn new(conn: &Arc<Conn>, channel: u32, term: &Arc<Term>, size: (u16, u16), o: Opts) -> Arc<Viewer> {
        let kind = conn.info.lock().unwrap().client.clone();
        Arc::new(Viewer {
            conn: Arc::downgrade(conn),
            conn_id: conn.id,
            channel,
            term: Arc::downgrade(term),
            kind,
            observe: o.observe,
            resize_notifications: o.resize_notifications && o.observe,
            automatic_input: o.automatic_input,
            mixed: o.mixed,
            relay: o.relay,
            size_policy: o.size_policy && !o.observe,
            since_ms: crate::store::now_ms(),
            st: Mutex::new(State {
                size: crate::term::clamp_size(size.0, size.1),
                focused: false,
                active: 0,
                used_at: None,
                ack: 0,
                last_pty: None,
                display: json!({}),
                pending: BTreeMap::new(),
                pending_bytes: 0,
                history: None,
                view: if o.size_policy { o.view } else { frame::VIEW_VISIBLE },
                told: None,
            }),
            out: Mutex::new(Outbox { paused: true, ..Default::default() }),
            input: Mutex::new(()),
        })
    }

    fn wake(&self) {
        if let Some(c) = self.conn.upgrade() {
            c.wake.notify_one();
        }
    }

    pub fn active(&self) -> u64 {
        self.st.lock().unwrap().active
    }
    /// It was used now: it is the newest (`n`, the core's activity stamp).
    pub fn set_active(&self, n: u64) {
        let mut st = self.st.lock().unwrap();
        st.active = n;
        st.used_at = Some(std::time::Instant::now());
    }
    /// When it was last used, if ever.
    pub fn used_at(&self) -> Option<std::time::Instant> {
        self.st.lock().unwrap().used_at
    }
    pub fn size(&self) -> (u16, u16) {
        self.st.lock().unwrap().size
    }
    pub fn set_size(&self, c: u16, r: u16) {
        self.st.lock().unwrap().size = crate::term::clamp_size(c, r);
    }
    pub fn set_focused(&self, on: bool) {
        self.st.lock().unwrap().focused = on;
    }
    /// W7a: how it shows the terminal (`frame::VIEW_*`).
    pub fn view_state(&self) -> u8 {
        self.st.lock().unwrap().view
    }
    pub fn set_view_state(&self, s: u8) {
        self.st.lock().unwrap().view = s;
    }
    /// W7a: whether this viewer may set the size, and in which tier: 2 for one
    /// in use now (a focused size-policy viewer, or any legacy attach once
    /// active), 1 for one only on screen, 0 never (observers, hidden viewers,
    /// and viewers that were never used).
    pub fn size_tier(&self) -> u8 {
        if self.observe {
            return 0;
        }
        let st = self.st.lock().unwrap();
        if st.active == 0 {
            return 0;
        }
        if !self.size_policy {
            return 2;
        }
        match st.view {
            frame::VIEW_FOCUSED => 2,
            frame::VIEW_VISIBLE => 1,
            _ => 0,
        }
    }
    /// W7a: tells a size-policy viewer the grid when it has not heard it yet:
    /// RESIZE, then an authoritative repaint (as for observers, W8).
    pub fn tell_grid(&self, cols: u16, rows: u16, paint: impl FnOnce() -> Vec<u8>) {
        if !self.size_policy {
            return;
        }
        {
            let mut st = self.st.lock().unwrap();
            if st.told.is_none_or(|t| t == (cols, rows)) {
                return;
            }
            st.told = Some((cols, rows));
        }
        self.push_resize_repaint(cols, rows, paint());
    }
    pub fn ack(&self) -> u64 {
        self.st.lock().unwrap().ack
    }
    pub fn display(&self) -> Value {
        self.st.lock().unwrap().display.clone()
    }
    /// A Display update (W2 FACTS, attach `display`): only the known keys are
    /// kept, so a client cannot grow the core's memory with FACTS.
    pub fn merge_display(&self, d: &Value) {
        let mut st = self.st.lock().unwrap();
        if let (Some(o), Some(n)) = (st.display.as_object_mut(), d.as_object()) {
            for k in DISPLAY_KEYS {
                if let Some(v) = n.get(k) {
                    o.insert(k.to_string(), v.clone());
                }
            }
        }
    }

    /// ViewerView (A5 terminal.get).
    pub fn view(&self, addr: &str, owns: Option<bool>) -> Value {
        let (size, focused, view) = {
            let st = self.st.lock().unwrap();
            (st.size, st.focused, st.view)
        };
        let mut v = json!({
            "terminal": addr, "client": self.conn_id, "channel": self.channel, "kind": self.kind,
            "mode": if self.observe { "observe" } else { "attach" }, "relay": self.relay,
            "size": [size.0, size.1], "owns_size": owns, "input": !self.observe,
            "focused": focused, "since_ms": crate::store::now_ms().saturating_sub(self.since_ms),
        });
        // Only for size-policy viewers: the legacy ViewerView keeps its shape.
        if self.size_policy {
            v["size_policy"] = true.into();
            v["view"] = frame::view_name(view).into();
        }
        v
    }

    // ------------------------------------------------------------ output

    /// Starts the stream: everything the attach queued goes out after the reply.
    pub fn start(&self) {
        self.out.lock().unwrap().paused = false;
        self.wake();
    }

    /// The first frames (W4): RESIZE for confirmed observers, the paint,
    /// PTY_STATE if known, READY with deferred history.
    pub fn begin(&self, screen: Option<&Screen>, paint: Vec<u8>, flags: Option<u8>, deferred: Option<u32>, grid: (u16, u16)) {
        let mut o = self.out.lock().unwrap();
        if self.resize_notifications || self.size_policy {
            o.push_frame(frame::RESIZE, frame::size_payload(grid.0, grid.1).to_vec());
            self.st.lock().unwrap().told = Some(grid);
        }
        o.push_data(Bytes::from(paint));
        if let Some(f) = flags {
            o.push_frame(frame::PTY_STATE, frame::pty_state(f, 0).to_vec());
            self.st.lock().unwrap().last_pty = Some((f, 0));
        }
        if let Some(wanted) = deferred {
            let total = screen.map(|s| s.history_lines()).unwrap_or(0);
            let lines = wanted.min(total);
            o.push_frame(frame::READY, frame::ready(grid.0, grid.1, lines).to_vec());
            let anchor = if total > 0 { screen.and_then(|s| s.anchor(total - 1)) } else { None };
            self.st.lock().unwrap().history = Some(History { anchor, next_top: total, left: lines, sent: 0 });
            o.wants_more = true;
        }
    }

    /// Program output for this viewer.
    pub fn push_output(&self, b: Bytes, flags: u8, screen: Option<&Screen>, rec: &Record) {
        let mut st = self.st.lock().unwrap();
        let mut o = self.out.lock().unwrap();
        if o.closing {
            return;
        }
        if o.queued + b.len() > BEHIND_LIMIT {
            // Too far behind: drop the output backlog, repaint (W11). A READY
            // still queued follows the new paint with its grid (W10).
            let ready = o.drop_backlog();
            let extra = rec.status_oscs();
            let paint = screen.map(|s| s.paint(0, &extra)).unwrap_or_else(|| vec![0x18]);
            o.push_data(Bytes::from(paint));
            if let Some(r) = ready {
                o.push_frame(frame::READY, regrid_ready(&r, screen.map(Screen::size)));
            }
        } else {
            o.push_data(b);
        }
        if st.ack > 0 && st.last_pty != Some((flags, st.ack)) {
            st.last_pty = Some((flags, st.ack));
            o.push_frame(frame::PTY_STATE, frame::pty_state(flags, st.ack).to_vec());
        }
        drop(st);
        drop(o);
        self.wake();
    }

    pub fn push_pty_state(&self, flags: u8, _always: bool) {
        let mut st = self.st.lock().unwrap();
        let ack = st.ack;
        st.last_pty = Some((flags, ack));
        drop(st);
        self.out.lock().unwrap().push_frame(frame::PTY_STATE, frame::pty_state(flags, ack).to_vec());
        self.wake();
    }

    /// A grid change for a confirmed observer: unsent output is superseded.
    pub fn push_resize_repaint(&self, cols: u16, rows: u16, paint: Vec<u8>) {
        let mut o = self.out.lock().unwrap();
        if o.closing {
            return;
        }
        let ready = o.supersede_for_resize();
        o.push_frame(frame::RESIZE, frame::size_payload(cols, rows).to_vec());
        o.push_data(Bytes::from(paint));
        if let Some(r) = ready {
            o.push_frame(frame::READY, regrid_ready(&r, Some((cols, rows))));
        }
        drop(o);
        self.wake();
    }

    pub fn close_with(&self, payload: Vec<u8>) {
        let mut o = self.out.lock().unwrap();
        o.paused = false;
        o.close(payload);
        drop(o);
        self.wake();
    }

    // ----------------------------------------------------------- history

    pub fn finish_history(&self) {
        let mut st = self.st.lock().unwrap();
        if let Some(h) = st.history.take() {
            let mut o = self.out.lock().unwrap();
            o.push_frame(frame::HISTORY_END, h.sent.to_le_bytes().to_vec());
            o.wants_more = false;
        }
    }

    /// Queues the next HISTORY chunk (newest first), or HISTORY_END.
    pub fn next_history_chunk(&self, screen: &Screen) {
        let mut st = self.st.lock().unwrap();
        let cols = st.size.0;
        let Some(h) = st.history.as_mut() else { return };
        // Where the not-yet-sent rows end now (rows may have been dropped above).
        let top = match &h.anchor {
            Some(a) => match a.history_row() {
                Some(r) => (r + 1).min(h.next_top),
                None => 0,
            },
            None => 0,
        };
        let grid_cols = screen.size().0;
        let n = regina_proto::frame::history_rows_per_chunk(grid_cols).min(h.left).min(top);
        if n == 0 {
            let sent = h.sent;
            st.history = None;
            let mut o = self.out.lock().unwrap();
            o.push_frame(frame::HISTORY_END, sent.to_le_bytes().to_vec());
            o.wants_more = false;
            return;
        }
        let from = top - n;
        let vt = screen.history_vt(from, top);
        h.left -= n;
        h.sent += n;
        h.next_top = from;
        if from > 0 {
            h.anchor = screen.anchor(from - 1);
            if h.anchor.is_none() {
                h.left = 0;
            }
        } else {
            h.left = 0;
        }
        let _ = cols;
        let mut o = self.out.lock().unwrap();
        o.push_history(frame::history(n, grid_cols, &vt));
        o.wants_more = true;
    }

    // ------------------------------------------------------------- input

    /// Records an accepted input sequence number.
    pub fn accept_seq(&self, seq: u64) {
        let mut st = self.st.lock().unwrap();
        if seq > st.ack {
            st.ack = seq;
        }
    }

    /// INPUT_SEQ (and key datagrams on the mixed contract). Returns false
    /// when the viewer had to be closed.
    pub fn input_seq(self: &Arc<Self>, term: &Arc<Term>, seq: u64, bytes: &[u8]) -> bool {
        if seq == 0 || bytes.is_empty() {
            return true;
        }
        // One sequenced input at a time per viewer, whichever path it came
        // by: a key datagram and a stream frame never interleave their
        // delivery, and a number is never delivered twice.
        let _turn = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if !self.mixed {
            let ack = self.ack();
            if seq > ack {
                term.viewer_input(self, bytes, false, Some(seq));
            }
            return true;
        }
        let mut deliver = Vec::new();
        {
            let mut st = self.st.lock().unwrap();
            if seq <= st.ack || st.pending.contains_key(&seq) {
                return true;
            }
            st.pending_bytes += bytes.len();
            st.pending.insert(seq, bytes.to_vec());
            if st.pending.len() > REORDER_FRAMES || st.pending_bytes > REORDER_BYTES {
                drop(st);
                self.close_with(serde_json::to_vec(&json!({"reason": "input reorder buffer full; reattach to continue"})).unwrap());
                return false;
            }
            let mut next = st.ack + 1;
            while let Some(b) = st.pending.remove(&next) {
                st.pending_bytes -= b.len();
                deliver.push((next, b));
                // Taken into the server's input handling: the watermark moves
                // now, so a retry of this number is a duplicate (W9).
                st.ack = next;
                next += 1;
            }
        }
        for (s, b) in deliver {
            term.viewer_input(self, &b, false, Some(s));
        }
        true
    }

    /// The (ack, flags) an EchoSync datagram carries.
    pub fn echo_state(&self, term: &Term) -> (u64, u8) {
        let flags = term.lock().flags.unwrap_or(0);
        (self.ack(), flags)
    }
}

/// A READY that waited for a replacement paint carries that paint's grid (W10).
fn regrid_ready(old: &[u8], grid: Option<(u16, u16)>) -> Vec<u8> {
    match (frame::parse_ready(old), grid) {
        (Some((_, _, lines)), Some((c, r))) => frame::ready(c, r, lines).to_vec(),
        _ => old.to_vec(),
    }
}

impl Chan for Viewer {
    fn outbox(&self) -> &Mutex<Outbox> {
        &self.out
    }

    fn incoming(&self, kind: u8, payload: &[u8]) {
        let Some(term) = self.term.upgrade() else { return };
        let me = {
            let st = term.lock();
            st.viewers.iter().find(|v| std::ptr::eq(v.as_ref(), self)).cloned()
        };
        match kind {
            frame::CREDIT => {
                if let Some(n) = frame::u32_at(payload, 0) {
                    self.out.lock().unwrap().add_credit(n);
                    self.wake();
                }
                return;
            }
            frame::CLOSE => {
                {
                    let mut o = self.out.lock().unwrap();
                    o.q.clear();
                    o.queued = 0;
                    o.paused = false;
                    o.close(Vec::new());
                }
                self.st.lock().unwrap().history = None;
                if let Some(me) = me {
                    term.remove_viewer(&me);
                }
                self.wake();
                return;
            }
            _ => {}
        }
        if crate::trace() {
            crate::log(&format!("trace: frame kind {kind} on {} ({} bytes) viewer={}", self.channel, payload.len(), me.is_some()));
        }
        let Some(me) = me else { return };
        if self.observe && !matches!(kind, frame::SCHED_FOCUS) {
            return;
        }
        match kind {
            frame::DATA => term.viewer_input(&me, payload, false, None),
            frame::AUTOMATIC_INPUT => term.viewer_input(&me, payload, true, None),
            frame::INPUT_SEQ => {
                if let Some((seq, bytes)) = frame::parse_input_seq(payload) {
                    me.input_seq(&term, seq, bytes);
                }
            }
            frame::RESIZE => {
                if let Some((c, r)) = frame::parse_size(payload) {
                    term.viewer_resize(&me, c, r);
                }
            }
            frame::FOCUS => term.focus(&me, payload.first() == Some(&1)),
            frame::VIEW => {
                if let Some(s) = frame::parse_view(payload) {
                    term.view(&me, s);
                }
            }
            frame::SCHED_FOCUS => self.set_focused(payload.first() == Some(&1)),
            frame::FACTS => {
                if let Ok(d) = serde_json::from_slice::<Value>(payload) {
                    term.facts(&me, &d);
                }
            }
            _ => {}
        }
    }

    fn more(&self) {
        let Some(term) = self.term.upgrade() else { return };
        let me = term.lock().viewers.iter().find(|v| std::ptr::eq(v.as_ref(), self)).cloned();
        match me {
            Some(me) => term.more_history(&me),
            None => self.finish_history(),
        }
    }

    fn gone(&self) {
        let Some(term) = self.term.upgrade() else { return };
        let me = term.lock().viewers.iter().find(|v| std::ptr::eq(v.as_ref(), self)).cloned();
        if let Some(me) = me {
            term.remove_viewer(&me);
        }
    }

    fn focused(&self) -> bool {
        self.st.lock().unwrap().focused
    }

    fn key_datagram(&self, seq: u64, bytes: &[u8]) -> Option<(u64, u8)> {
        if !self.mixed {
            return None;
        }
        let term = self.term.upgrade()?;
        let me = term.lock().viewers.iter().find(|v| std::ptr::eq(v.as_ref(), self)).cloned()?;
        if !self.observe {
            me.input_seq(&term, seq, bytes);
        }
        Some(me.echo_state(&term))
    }
}
