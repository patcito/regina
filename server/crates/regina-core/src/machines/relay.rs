//! Relayed attach (COMPAT M7): a viewer here of a terminal on a machine.
//! Frames pass through in order; credit is end to end; INPUT_SEQ is
//! renumbered per upstream attachment; a lost line keeps the viewer open.

use super::Machine;
use super::line::{Line, LineChan};
use crate::api::Ctx;
use crate::conn::{Chan, Conn};
use crate::core::Core;
use crate::outbox::Outbox;
use bytes::Bytes;
use regina_proto::frame;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const ACK_MAP: usize = 1024;
const OFFLINE_INPUT: usize = 4096;

struct St {
    line: Option<Arc<Line>>,
    remote: Option<u32>,
    /// Saved attach params (terminal = the far name).
    params: Value,
    echo: bool,
    /// (upstream seq, client seq), oldest first.
    map: VecDeque<(u64, u64)>,
    next_up: u64,
    /// Highest client seq forwarded.
    fwd: u64,
    grid: (u16, u16),
    ready_seen: bool,
    deferred: bool,
    history_open: bool,
    history_got: u32,
    size: Option<(u16, u16)>,
    facts: Option<Vec<u8>>,
    focused: bool,
    /// W7a: the far core took `size_policy` for this attach; the viewer's VIEW state.
    size_policy: bool,
    view: Option<u8>,
    /// Input typed while the line is down: whole frames, kind and payload.
    offline: Vec<(u8, Vec<u8>)>,
    offline_bytes: usize,
    closed: bool,
}

pub struct Relay {
    conn: Weak<Conn>,
    machine: Weak<Machine>,
    st: Mutex<St>,
    out: Mutex<Outbox>,
}

/// The line side of a relay.
struct Down(Weak<Relay>);

impl Relay {
    fn wake(&self) {
        if let Some(c) = self.conn.upgrade() {
            c.wake.notify_one();
        }
    }

    fn close_local(&self, payload: Vec<u8>) {
        let line = {
            let mut st = self.st.lock().unwrap();
            st.closed = true;
            st.line.take().zip(st.remote.take())
        };
        if let Some((l, ch)) = line {
            l.drop_channel(ch);
        }
        let mut o = self.out.lock().unwrap();
        o.paused = false;
        o.close(payload);
        drop(o);
        self.wake();
    }

    fn up(&self, kind: u8, payload: &[u8]) {
        let st = self.st.lock().unwrap();
        if let (Some(l), Some(ch)) = (&st.line, st.remote) {
            l.send_frame(ch, kind, payload);
        }
    }

    /// The line went away: tell the viewer, stay open (M7).
    fn line_lost(&self) {
        let (grid, ready, hist, got, name) = {
            let mut st = self.st.lock().unwrap();
            if st.closed {
                return;
            }
            st.line = None;
            st.remote = None;
            let r = (st.grid, st.ready_seen, st.history_open, st.history_got, self.machine.upgrade().map(|m| m.name()).unwrap_or_default());
            st.ready_seen = true;
            st.history_open = false;
            r
        };
        let mut o = self.out.lock().unwrap();
        if !ready && self.st.lock().unwrap().deferred {
            o.push_frame(frame::READY, frame::ready(grid.0, grid.1, 0).to_vec());
        }
        if hist {
            o.push_frame(frame::HISTORY_END, got.to_le_bytes().to_vec());
        }
        o.push_frame(frame::PTY_STATE, frame::pty_state(0, 0).to_vec());
        o.push_data(Bytes::from(format!("\x18\r\n[line to {name} lost; reconnecting...]\r\n")));
        drop(o);
        self.wake();
    }

    /// Reattaches on a new line (params as saved, resumed, no history).
    async fn reattach(self: Arc<Self>, l: Arc<Line>) {
        let mut p = {
            let st = self.st.lock().unwrap();
            if st.closed {
                return;
            }
            st.params.clone()
        };
        p["history"] = json!(0);
        p["resumed"] = json!(true);
        p["deferred_history"] = json!(false);
        p["focused"] = json!(self.st.lock().unwrap().focused);
        // The viewer's VIEW now, not the one it attached with (W7a).
        if let Some(v) = self.st.lock().unwrap().view {
            p["view"] = json!(frame::view_name(v));
        }
        let mut wait = Duration::from_millis(50);
        let mut last = None;
        for _ in 0..13 {
            match l.call("terminal.attach", p.clone(), Some(Duration::from_secs(10)), true, None).await {
                Ok(v) => {
                    let ch = v["channel"].as_u64().unwrap_or(0) as u32;
                    {
                        let mut st = self.st.lock().unwrap();
                        st.line = Some(l.clone());
                        st.remote = Some(ch);
                        st.map.clear();
                        st.next_up = 1;
                    }
                    l.adopt_channel(ch, Arc::new(Down(Arc::downgrade(&self))));
                    let (size, facts, focused, offline) = {
                        let mut st = self.st.lock().unwrap();
                        (st.size, st.facts.clone(), st.focused, std::mem::take(&mut st.offline))
                    };
                    if let Some((c, r)) = size {
                        self.up(frame::RESIZE, &frame::size_payload(c, r));
                    }
                    if let Some(f) = facts {
                        self.up(frame::FACTS, &f);
                    }
                    if focused {
                        self.up(frame::SCHED_FOCUS, &[1]);
                    }
                    for (k, b) in offline {
                        self.input(k, &b);
                    }
                    return;
                }
                Err(e) if matches!(e.kind.as_str(), "finished" | "not_found" | "refused" | "invalid_params") => {
                    self.close_local(serde_json::to_vec(&json!({"reason": e.message})).unwrap());
                    return;
                }
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(1));
        }
        let _ = last;
        self.close_local(serde_json::to_vec(&json!({"reason": "reattach attempts exhausted; attach again"})).unwrap());
    }

    /// Input from the viewer, upstream (renumbered) or buffered while offline.
    fn input(&self, kind: u8, payload: &[u8]) {
        let mut st = self.st.lock().unwrap();
        if st.line.is_none() {
            if payload.contains(&0x03) {
                st.offline.clear();
                st.offline_bytes = 0;
            }
            st.offline_bytes += payload.len();
            st.offline.push((kind, payload.to_vec()));
            if st.offline_bytes > OFFLINE_INPUT {
                drop(st);
                self.close_local(serde_json::to_vec(&json!({"reason": "disconnected input exceeded 4 KiB; buffered input discarded"})).unwrap());
            }
            return;
        }
        let (Some(l), Some(ch)) = (st.line.clone(), st.remote) else { return };
        match kind {
            frame::INPUT_SEQ => {
                let Some((seq, bytes)) = frame::parse_input_seq(payload) else { return };
                if seq == 0 || bytes.is_empty() || seq <= st.fwd {
                    return;
                }
                st.fwd = seq;
                if st.echo {
                    let up = st.next_up;
                    st.next_up += 1;
                    st.map.push_back((up, seq));
                    while st.map.len() > ACK_MAP {
                        st.map.pop_front();
                    }
                    l.send_frame(ch, frame::INPUT_SEQ, &frame::input_seq(up, bytes));
                } else {
                    l.send_frame(ch, frame::DATA, bytes);
                }
            }
            k => l.send_frame(ch, k, payload),
        }
    }

    /// An upstream ack in the client's numbers.
    fn ack_down(&self, up: u64) -> u64 {
        let st = self.st.lock().unwrap();
        st.map.iter().filter(|(u, _)| *u <= up).map(|(_, d)| *d).max().unwrap_or(0)
    }
}

impl LineChan for Down {
    fn frame(&self, kind: u8, payload: &[u8]) {
        let Some(r) = self.0.upgrade() else { return };
        let mut o = r.out.lock().unwrap();
        match kind {
            frame::DATA => o.push_data(Bytes::copy_from_slice(payload)),
            frame::HISTORY => {
                if let Some((n, _, _)) = frame::parse_history(payload) {
                    r.st.lock().unwrap().history_got += n;
                }
                o.push_history(payload.to_vec());
            }
            frame::READY => {
                if let Some((c, rows, lines)) = frame::parse_ready(payload) {
                    let mut st = r.st.lock().unwrap();
                    st.ready_seen = true;
                    st.grid = (c, rows);
                    st.history_open = true;
                    let _ = lines;
                }
                o.push_frame(kind, payload.to_vec());
            }
            frame::HISTORY_END => {
                r.st.lock().unwrap().history_open = false;
                o.push_frame(kind, payload.to_vec());
            }
            frame::RESIZE => {
                if let Some(g) = frame::parse_size(payload) {
                    r.st.lock().unwrap().grid = g;
                }
                o.push_frame(kind, payload.to_vec());
            }
            frame::PTY_STATE => {
                if let Some((flags, up)) = frame::parse_pty_state(payload) {
                    drop(o);
                    let down = if up == 0 { 0 } else { r.ack_down(up) };
                    o = r.out.lock().unwrap();
                    o.push_frame(kind, frame::pty_state(flags, down).to_vec());
                }
            }
            frame::CLOSE => {
                drop(o);
                r.st.lock().unwrap().closed = true;
                let mut o = r.out.lock().unwrap();
                o.paused = false;
                o.close(payload.to_vec());
                drop(o);
                r.wake();
                return;
            }
            _ => {}
        }
        drop(o);
        r.wake();
    }

    fn lost(&self) {
        if let Some(r) = self.0.upgrade() {
            r.line_lost();
        }
    }
}

impl Chan for Relay {
    fn outbox(&self) -> &Mutex<Outbox> {
        &self.out
    }

    fn incoming(&self, kind: u8, payload: &[u8]) {
        match kind {
            frame::CREDIT => {
                if let Some(n) = frame::u32_at(payload, 0) {
                    self.out.lock().unwrap().add_credit(n);
                    self.up(kind, payload);
                    self.wake();
                }
            }
            frame::CLOSE => {
                self.up(frame::CLOSE, b"");
                {
                    let mut o = self.out.lock().unwrap();
                    o.q.clear();
                    o.queued = 0;
                }
                self.close_local(Vec::new());
            }
            frame::RESIZE => {
                self.st.lock().unwrap().size = frame::parse_size(payload);
                self.up(kind, payload);
            }
            frame::FACTS => {
                self.st.lock().unwrap().facts = Some(payload.to_vec());
                self.up(kind, payload);
            }
            frame::FOCUS | frame::SCHED_FOCUS => {
                self.st.lock().unwrap().focused = payload.first() == Some(&1);
                self.up(kind, payload);
            }
            frame::VIEW => {
                let Some(v) = frame::parse_view(payload) else { return };
                let on = {
                    let mut st = self.st.lock().unwrap();
                    st.view = Some(v);
                    st.size_policy
                };
                // A far core without W7a never hears it (the attach fell back to W7).
                if on {
                    self.up(kind, payload);
                }
            }
            frame::DATA | frame::INPUT_SEQ | frame::AUTOMATIC_INPUT => self.input(kind, payload),
            _ => {}
        }
    }

    fn gone(&self) {
        let open = !self.st.lock().unwrap().closed;
        if open {
            self.up(frame::CLOSE, b"");
            self.st.lock().unwrap().closed = true;
        }
        let line = {
            let mut st = self.st.lock().unwrap();
            st.line.take().zip(st.remote.take())
        };
        if let Some((l, ch)) = line {
            l.drop_channel(ch);
        }
    }

    fn focused(&self) -> bool {
        self.st.lock().unwrap().focused
    }
}

/// `terminal.attach` of `machine/x`.
pub async fn attach(ctx: &Ctx, m: &Arc<Machine>, mut p: Value) -> RpcResult {
    if !ctx.framed() {
        return Err(RpcError::new("needs_framed", "terminal.attach needs a framed connection")
            .hint("send hello with framed: true first, or use `rgn attach`"));
    }
    if ctx.conn.info.lock().unwrap().mixed_input {
        return Err(RpcError::refused("relayed terminals require stream-only input"));
    }
    if ctx.conn.read_only {
        p["observe"] = json!(true);
    }
    let core = &ctx.core;
    let l = m.wait_line(Duration::from_millis(core.config.machine_timeout_ms)).await?;
    let want_deferred = p["deferred_history"] == true && l.has("deferred_history");
    p["deferred_history"] = json!(want_deferred);
    p["resize_notifications"] = json!(p["resize_notifications"] == true && l.has("resize_notifications"));
    let asked_policy = p["size_policy"] == true;
    if asked_policy && !l.has("size_policy") {
        // M3: the opt-in forced off; the far core keeps W7 for this viewer.
        p["size_policy"] = json!(false);
        if let Some(o) = p.as_object_mut() {
            o.remove("view");
        }
    }
    let r = l.call("terminal.attach", p.clone(), Some(Duration::from_millis(core.config.machine_timeout_ms)), true, Some(ctx.cancel.clone())).await?;
    let rch = r["channel"].as_u64().unwrap_or(0) as u32;
    let ch = ctx.conn.new_channel();
    let relay = Arc::new(Relay {
        conn: Arc::downgrade(&ctx.conn),
        machine: Arc::downgrade(m),
        st: Mutex::new(St {
            line: Some(l.clone()),
            remote: Some(rch),
            params: p.clone(),
            echo: l.has("regina_echo"),
            map: VecDeque::new(),
            next_up: 1,
            fwd: 0,
            grid: (p["cols"].as_u64().unwrap_or(80) as u16, p["rows"].as_u64().unwrap_or(24) as u16),
            ready_seen: false,
            deferred: r["deferred_history"] == true,
            history_open: false,
            history_got: 0,
            size: None,
            facts: None,
            focused: p["focused"] == true,
            size_policy: r["size_policy"] == true,
            view: p["view"].as_str().and_then(frame::view_state),
            offline: Vec::new(),
            offline_bytes: 0,
            closed: false,
        }),
        out: Mutex::new(Outbox { paused: true, ..Default::default() }),
    });
    l.adopt_channel(rch, Arc::new(Down(Arc::downgrade(&relay))));
    ctx.conn.add_chan(ch, relay.clone());
    m.relays.lock().unwrap().push(Arc::downgrade(&relay));
    let mut terminal = r["terminal"].clone();
    let rec = m.rec.lock().unwrap().clone();
    m.localizer(&rec, core).value(&mut terminal);
    let rr = relay.clone();
    ctx.on_reply(move || {
        rr.out.lock().unwrap().paused = false;
        rr.wake();
    });
    let mut reply = json!({
        "channel": ch, "terminal": terminal,
        "resize_notifications": r["resize_notifications"] == true,
        "automatic_input": r["automatic_input"] == true && l.has("automatic_input"),
        "deferred_history": r["deferred_history"] == true,
    });
    if asked_policy {
        reply["size_policy"] = json!(r["size_policy"] == true);
    }
    Ok(reply)
}

/// A machine's line is back: its relayed viewers attach again.
pub fn reattach_all(_core: &Arc<Core>, m: &Arc<Machine>, l: &Arc<Line>) {
    let relays: Vec<Arc<Relay>> = {
        let mut v = m.relays.lock().unwrap();
        v.retain(|w| w.upgrade().is_some_and(|r| !r.st.lock().unwrap().closed));
        v.iter().filter_map(Weak::upgrade).collect()
    };
    for r in relays {
        if r.st.lock().unwrap().line.is_none() {
            tokio::spawn(r.clone().reattach(l.clone()));
        }
    }
}
