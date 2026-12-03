//! Viewers: raw attach streams on framed connections. First paint, live
//! bytes (minus answered queries), input, and who sets the size.

use crate::holder_proto as proto;
use crate::relay::image_answer_wait;
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
use crate::wire::Conn;
use ghostty_vt::Rgb;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

mod clients;
pub(crate) mod history;
#[cfg(test)]
mod tests;
pub use clients::*;

/// What a viewer's own terminal looks like, reported by the client.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Default, Debug, PartialEq)]
pub struct Display {
    /// Default foreground as `#rrggbb`.
    pub fg: Option<String>,
    /// Default background as `#rrggbb`.
    pub bg: Option<String>,
    /// Cursor color as `#rrggbb`.
    pub cursor: Option<String>,
    /// Cell size in pixels: `[width, height]`.
    pub cell: Option<[u32; 2]>,
}

pub struct Viewer {
    pub conn: Arc<Conn>,
    pub channel: u32,
    pub observe: bool,
    resize_notifications: bool,
    repaint_pending: bool,
    pub focused: bool,
    size: (u16, u16),
    /// None: not active since it came back after a dropped line.
    active_at: Option<Instant>,
    display: Display,
    /// An unfinished sequence exceeded continuation tracking; skip its tail.
    pub(crate) recovering: bool,
    answers: crate::relay::Answers,
    /// Contiguous ordered delivery ledger for `INPUT_SEQ` across stream 0 & datagrams.
    input_ledger: crate::quic::proto::SeqLedger,
    /// Last `(termios_flags, ack_seq)` sent in a `PTY_STATE` frame.
    last_sent_pty_state: Option<(u8, u64)>,
    /// When it attached, ms since the epoch.
    since_ms: u64,
    /// History still owed after READY (`deferred_history`).
    history: Option<history::Feed>,
}

impl Viewer {
    /// Has its first paint and no repaint or deferred history owed: nothing it needs is waiting on the screen.
    pub(crate) fn settled(&self) -> bool {
        !self.repaint_pending && !self.recovering && self.history.is_none()
    }
}

impl Display {
    /// Answer the program's color and cell-size queries with these facts.
    pub(crate) fn apply(&self, screen: &mut ghostty_vt::Terminal) {
        screen.set_display(rgb(&self.fg), rgb(&self.bg), rgb(&self.cursor), self.cell.map(|[w, h]| (w, h)));
    }
}

fn rgb(hex: &Option<String>) -> Option<Rgb> {
    let hex = hex.as_deref()?.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

pub struct AttachRequest {
    pub observe: bool,
    pub resize_notifications: bool,
    pub history: usize,
    pub size: (u16, u16),
    pub display: Display,
    pub resumed: bool,
    pub focused: bool,
    /// Screen first, then READY, then `history` as HISTORY frames.
    pub deferred_history: bool,
}

impl Core {
    /// Adds a viewer: queues the first paint, then every live byte follows in order.
    pub fn attach(&self, conn: &Arc<Conn>, id: u32, req: AttachRequest) -> Result<u32, RpcError> {
        let mut st = self.lock();
        if conn.gone.load(Ordering::Acquire) {
            return Err(RpcError::new("unavailable", "viewer connection closed", ""));
        }
        if let Some(t) = st.reg.terminals.get(&id) {
            t.check_program()?;
        }
        if !st.screens.contains_key(&id) {
            return Err(RpcError::new(
                "finished",
                format!("{} has finished", crate::terminals::address(id)),
                format!("read what it left: rgn read {}", crate::terminals::address(id)),
            ));
        }
        let channel = conn.new_channel();
        let recovering = !st.screens.is_raw(id) && st.screens.get(&id).is_some_and(|s| s.continuation().is_none());
        st.viewers.entry(id).or_default().push(Viewer {
            conn: conn.clone(),
            channel,
            observe: req.observe,
            resize_notifications: req.observe && req.resize_notifications,
            repaint_pending: false,
            focused: req.focused,
            size: req.size,
            active_at: (!req.resumed).then(Instant::now),
            display: req.display,
            recovering,
            answers: Default::default(),
            input_ledger: Default::default(),
            last_sent_pty_state: None,
            since_ms: crate::runtime::now_ms(),
            history: None,
        });
        if !req.observe {
            self.apply_size(&mut st, id);
        }
        // Deferred history requires a live Screen anchor; normal interactive attach
        // streams raw PTY bytes directly from RawRing with zero server emulation.
        if req.deferred_history {
            let _ = st.screens.ensure_live(id);
        }
        // All under the state lock: no output lands between the paint and the history's anchor.
        let paint = first_paint(&st, id, if req.deferred_history { 0 } else { req.history });
        let ready = req.deferred_history.then(|| {
            let screen = st.screens.get(&id).expect("screen");
            let (feed, lines) = history::Feed::start(&screen, req.history);
            let (cols, rows) = screen.size();
            (feed, crate::wire::encode(channel, crate::wire::READY, &crate::wire::encode_ready(cols, rows, lines)))
        });
        let initial_flags = st.termios_flags.get(&id).copied();
        let v = st.viewers.get_mut(&id).unwrap().last_mut().unwrap();
        v.repaint_pending = false;
        let ready = ready.map(|(feed, frame)| {
            v.history = Some(feed);
            conn.history.store(true, Ordering::SeqCst);
            frame
        });
        if let Some(flags) = initial_flags {
            v.last_sent_pty_state = Some((flags, 0));
        }
        conn.with(|out| {
            out.open_paused(channel);
            if req.focused {
                out.set_focused(channel, true);
            }
            if req.observe && req.resize_notifications {
                let t = &st.reg.terminals[&id];
                let size = [t.cols.to_le_bytes(), t.rows.to_le_bytes()].concat();
                out.resize(channel, &size);
            }
            out.data(channel, &paint);
            if let Some(flags) = initial_flags {
                out.pty_state(channel, flags, 0);
            }
            if let Some(frame) = ready {
                out.mark(channel, frame);
            }
        });
        let viewer = self.viewers_of(&st, id).pop().expect("just attached");
        self.emit(&mut st, "attached", id, serde_json::json!({"viewer": viewer}));
        Ok(channel)
    }

    /// A single runtime task owns image deadlines, including output from holder threads.
    pub async fn expire_image_answers(self: Arc<Self>) {
        loop {
            let next = {
                let mut st = self.lock();
                let now = tokio::time::Instant::now();
                let due: Vec<_> = st
                    .image_deadlines
                    .iter()
                    .filter(|(_, (_, at))| *at <= now)
                    .map(|(&id, &(wait, _))| (id, wait))
                    .collect();
                for (id, wait) in due {
                    st.image_deadlines.remove(&id);
                    let late = st.relays.get_mut(&id).map(|r| r.expire(wait)).unwrap_or_default();
                    let Some(gate) = st.gates.get_mut(&id) else { continue };
                    let late = gate.viewer(&late, false);
                    if let Some(link) = st.link(id) {
                        link.input(id, &late);
                    }
                }
                st.image_deadlines.values().map(|&(_, at)| at).min()
            };
            match next {
                Some(at) => tokio::select! {
                    _ = tokio::time::sleep_until(at) => {}
                    _ = self.image_due.notified() => {}
                },
                None => self.image_due.notified().await,
            }
        }
    }

    /// Program output: through the relay to the screen and every viewer,
    /// then whatever status or title it reported.
    pub fn output(self: &Arc<Self>, st: &mut State, id: u32, bytes: &[u8]) {
        // Output is what brings a parked screen back; nothing else needs it in memory.
        self.unpark(st, id);
        self.resume_output(st, id, bytes, crate::runtime::now_ms());
        st.last_output.insert(id, Instant::now());
        *st.output_seq.entry(id).or_default() += 1;
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            t.printed += bytes.iter().filter(|b| **b == b'\n').count() as u64;
        }
        // While a read scrolls the app, its frames are ours alone: viewers get one repaint after.
        let scrolling = st.stitching.contains(&id);
        if st.screens.is_raw(id) {
            let held = st.relays.get(&id).map_or(&[][..], crate::relay::Relay::held);
            if may_contain_cursor_query(held, bytes) {
                // Promote before answering so CSI 6n / CSI ?6n and any other queries in the
                // same chunk (e.g. CSI c / DA1) are answered by Screen in exact wire order.
                st.screens.ensure_live(id);
            } else {
                self.output_raw(st, id, bytes, scrolling);
                return;
            }
        }
        let instance = st.reg.terminals.get(&id).and_then(|t| t.holder.clone());
        let State { screens, relays, viewers, holders, output_watch, gates, .. } = st;
        let holder = holders.iter().find(|l| Some(&l.instance) == instance.as_ref());
        let Some(screen) = screens.get_mut(&id) else { return };
        let relay = relays.entry(id).or_default();
        let recovering = viewers.get(&id).into_iter().flatten().any(|v| v.recovering);
        let (out, recovered) =
            if recovering { relay.feed_to_ground(screen, bytes) } else { (relay.feed(screen, bytes), None) };
        let win32_input = relay.win32_input.take();
        if let Some(watchers) = output_watch.get_mut(&id).filter(|_| !scrolling) {
            watchers.retain(|w| w.send(out.clone()).is_ok());
        }
        relay.expect_answers(viewers.get_mut(&id).into_iter().flatten().filter(|v| !v.observe).map(|v| &mut v.answers));
        let (replies, wait) = relay.take_replies(screen, answering(viewers.get(&id)));
        let replies = ordered_replies(gates.entry(id).or_default(), &replies);
        if let Some(link) = holder {
            link.input(id, &replies);
        }
        if let Some(wait) = wait {
            st.image_deadlines.insert(id, (wait, tokio::time::Instant::now() + image_answer_wait()));
            self.image_due.notify_one();
        }
        let reports = screen.take_status_reports();
        let title = screen.take_title_changed().then(|| screen.title());
        let full_screen = screen.alt_screen();
        // Before any repaint below, so it carries the mode this output just set.
        if let Some(on) = win32_input
            && let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.win32_input != on)
        {
            t.win32_input = on;
            self.save(st);
        }
        let recovered = recovered.map(|(at, paint)| {
            let mut paint = paint_state(st, id, paint);
            paint.extend_from_slice(&out[at..]);
            paint
        });
        let mut behind = Vec::new();
        let termios_flags = st.termios_flags.get(&id).copied().unwrap_or(0);
        for (index, v) in st.viewers.get_mut(&id).into_iter().flatten().enumerate().filter(|_| !scrolling) {
            if v.repaint_pending {
                continue;
            }
            let bytes = if v.recovering {
                let Some(paint) = &recovered else { continue };
                v.recovering = false;
                paint
            } else {
                &out
            };
            let applied_seq = v.input_ledger.applied_seq();
            let send_pty_state =
                !out.is_empty() && applied_seq > 0 && v.last_sent_pty_state != Some((termios_flags, applied_seq));
            if send_pty_state {
                v.last_sent_pty_state = Some((termios_flags, applied_seq));
            }
            v.conn.with(|ob| {
                if !ob.data(v.channel, bytes) {
                    behind.push((index, send_pty_state.then_some((termios_flags, applied_seq))));
                } else if send_pty_state {
                    ob.pty_state(v.channel, termios_flags, applied_seq);
                }
            });
        }
        if !behind.is_empty() {
            let paint = first_paint(st, id, 0);
            let recovering = st.screens.get(&id).is_some_and(|s| s.continuation().is_none());
            let viewers = st.viewers.get_mut(&id).expect("viewers with queued output");
            for (index, pty_state) in behind {
                let v = &mut viewers[index];
                v.recovering = recovering;
                v.conn.with(|ob| {
                    ob.data(v.channel, &paint);
                    if let Some((flags, ack_seq)) = pty_state {
                        ob.pty_state(v.channel, flags, ack_seq);
                    }
                });
            }
        }
        if full_screen && let Some(t) = st.reg.terminals.get_mut(&id) {
            t.full_screen = true;
        }
        if !reports.is_empty() {
            self.report_status(st, id, &reports);
        }
        if let Some(title) = title {
            st.reg.terminals.get_mut(&id).expect("live terminal").title = title.clone();
            self.save_soon();
            self.emit(st, "title", id, serde_json::json!({"title": title}));
        }
    }

    /// Hot-path output for raw-ring terminals: scans protocol duties without
    /// instantiating a server-side `ghostty_vt::Terminal`, appends viewer-safe
    /// bytes to the bounded `RawRing`, and streams them directly to viewers.
    fn output_raw(self: &Arc<Self>, st: &mut State, id: u32, bytes: &[u8], scrolling: bool) {
        let instance = st.reg.terminals.get(&id).and_then(|t| t.holder.clone());
        let win32_current = st.reg.terminals.get(&id).is_some_and(|t| t.win32_input);
        let (cols, rows, identity, display, alt_screen, dec_1004, dec_2004, dec_2026, dec_2031) = {
            let Some(raw) = st.screens.raw(&id) else { return };
            (
                raw.size().0,
                raw.size().1,
                raw.identity().to_string(),
                raw.display().cloned(),
                raw.alt_screen,
                raw.dec_1004,
                raw.dec_2004,
                raw.dec_2026,
                raw.dec_2031,
            )
        };
        let State { screens, relays, viewers, holders, output_watch, gates, .. } = st;
        let holder = holders.iter().find(|l| Some(&l.instance) == instance.as_ref());
        let relay = relays.entry(id).or_default();
        let ctx = crate::relay::ScanContext {
            cols,
            rows,
            identity: &identity,
            display: display.as_ref(),
            alt_screen,
            dec_1004,
            dec_2004,
            dec_2026,
            dec_2031,
            win32_input: win32_current,
        };
        let mut scan = relay.feed_raw(bytes, &ctx);
        let win32_input = relay.win32_input.take();
        {
            let Some(raw) = screens.raw_mut(&id) else { return };
            if let Some(v) = scan.alt_screen { raw.alt_screen = v; }
            if let Some(v) = scan.dec_1004 { raw.dec_1004 = v; }
            if let Some(v) = scan.dec_2004 { raw.dec_2004 = v; }
            if let Some(v) = scan.dec_2026 { raw.dec_2026 = v; }
            if let Some(v) = scan.dec_2031 { raw.dec_2031 = v; }
        }
        // A ring about to evict, or a cursor query, makes this a live screen from here on.
        let cursor_replies = screens.push_raw(id, &scan.out, scan.cursor_query).unwrap_or_default();
        let full_screen = screens.alt_screen(id);
        // The screen answered the cursor query: like a live screen's answers, viewers don't get it.
        if scan.cursor_query {
            scan.out = without_cursor_queries(&scan.out);
        }
        if let Some(watchers) = output_watch.get_mut(&id).filter(|_| !scrolling) {
            watchers.retain(|w| w.send(scan.out.clone()).is_ok());
        }
        relay.expect_answers(viewers.get_mut(&id).into_iter().flatten().filter(|v| !v.observe).map(|v| &mut v.answers));
        let (mut replies, wait) = relay.take_raw_replies(answering(viewers.get(&id)));
        replies.extend_from_slice(&cursor_replies);
        let replies = ordered_replies(gates.entry(id).or_default(), &replies);
        if let Some(link) = holder {
            link.input(id, &replies);
        }
        if let Some(wait) = wait {
            st.image_deadlines.insert(id, (wait, tokio::time::Instant::now() + image_answer_wait()));
            self.image_due.notify_one();
        }
        // Before any repaint below, so it carries the mode this output just set.
        if let Some(on) = win32_input
            && let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.win32_input != on)
        {
            t.win32_input = on;
            self.save(st);
        }
        let mut behind = Vec::new();
        let termios_flags = st.termios_flags.get(&id).copied().unwrap_or(0);
        for (index, v) in st.viewers.get_mut(&id).into_iter().flatten().enumerate().filter(|_| !scrolling) {
            if v.repaint_pending {
                continue;
            }
            v.recovering = false;
            let applied_seq = v.input_ledger.applied_seq();
            let send_pty_state =
                !scan.out.is_empty() && applied_seq > 0 && v.last_sent_pty_state != Some((termios_flags, applied_seq));
            if send_pty_state {
                v.last_sent_pty_state = Some((termios_flags, applied_seq));
            }
            v.conn.with(|ob| {
                if !ob.data(v.channel, &scan.out) {
                    behind.push((index, send_pty_state.then_some((termios_flags, applied_seq))));
                } else if send_pty_state {
                    ob.pty_state(v.channel, termios_flags, applied_seq);
                }
            });
        }
        if !behind.is_empty() {
            let viewers = st.viewers.get_mut(&id).expect("viewers with queued output");
            for (index, pty_state) in behind {
                let v = &mut viewers[index];
                // Defer the repaint to `prepare_repaints` on the writer task so a burst
                // of PTY reads never triggers repeated multi-MiB copies while a viewer
                // is stalled or catching up.
                v.repaint_pending = true;
                v.recovering = false;
                v.conn.repaints.store(true, Ordering::SeqCst);
                if let Some((flags, ack_seq)) = pty_state {
                    v.conn.with(|ob| ob.pty_state(v.channel, flags, ack_seq));
                } else {
                    v.conn.wake.notify_one();
                }
            }
        }
        if full_screen && let Some(t) = st.reg.terminals.get_mut(&id) {
            t.full_screen = true;
        }
        if !scan.reports.is_empty() {
            self.report_status(st, id, &scan.reports);
        }
        if let Some(title) = scan.title {
            st.reg.terminals.get_mut(&id).expect("live terminal").title = title.clone();
            self.save_soon();
            self.emit(st, "title", id, serde_json::json!({"title": title}));
        }
    }

    /// Applies 7501 reports and tells subscribers what changed.
    pub fn report_status(&self, st: &mut State, id: u32, reports: &[ghostty_vt::StatusReport]) {
        let word = |st: &State| st.reg.terminals[&id].status.as_ref().map(|s| s.state.clone());
        let mut word_changed = false;
        for r in reports {
            let was = word(st);
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            let change = crate::status::apply(t, r);
            self.status_changed(st, id, change);
            word_changed |= word(st) != was;
        }
        // Losing the holder too (a reboot) leaves no tail to replay: queue a new word,
        // and with it a turn or news, for immediate persistence. Messages and progress can wait.
        if word_changed { self.save(st) } else { self.save_soon() }
    }

    pub fn status_changed(&self, st: &mut State, id: u32, change: crate::status::Change) {
        let t = st.reg.terminals.get_mut(&id).expect("reported terminal");
        let first_task_finished = t.first_task_turn.is_some_and(|turn| {
            t.turn > turn
                || (change.root_report
                    && t.status.as_ref().is_some_and(|s| matches!(s.state.as_str(), "done" | "blocked" | "error")))
        });
        if first_task_finished {
            t.first_task_turn = None;
        }
        let (status, records, turn, reported) = (t.status.clone(), t.records.clone(), t.turn, t.reported);
        if change.status {
            self.emit(
                st,
                "status",
                id,
                serde_json::json!({"status": status, "records": records, "reported": reported}),
            );
        }
        if change.turn_ended {
            let state = status.map(|s| s.state);
            self.emit(st, "turn", id, serde_json::json!({"turn": turn, "state": state}));
        }
        if (change.turn_ended || change.stuck || first_task_finished) && st.reg.terminals[&id].is_live() {
            self.news(st, id);
        }
    }

    fn viewer<'a>(st: &'a mut State, conn: &Arc<Conn>, channel: u32) -> Option<(u32, &'a mut Viewer)> {
        st.viewers.iter_mut().find_map(|(id, vs)| {
            vs.iter_mut().find(|v| Arc::ptr_eq(&v.conn, conn) && v.channel == channel).map(|v| (*id, v))
        })
    }

    /// Typing, resizing or focusing makes a viewer the one whose size and colors count.
    fn touch(&self, st: &mut State, conn: &Arc<Conn>, channel: u32, f: impl FnOnce(&mut Viewer)) -> Option<u32> {
        let (id, v) = Self::viewer(st, conn, channel)?;
        f(v);
        if v.observe {
            return None;
        }
        v.active_at = Some(Instant::now());
        self.apply_size(st, id);
        Some(id)
    }

    pub fn viewer_input(&self, conn: &Arc<Conn>, channel: u32, bytes: &[u8], automatic: bool) {
        let mut st = self.lock();
        self.viewer_input_locked(&mut st, conn, channel, bytes, automatic);
    }

    fn viewer_input_locked(&self, st: &mut State, conn: &Arc<Conn>, channel: u32, bytes: &[u8], automatic: bool) -> bool {
        let Some(id) = Self::viewer(st, conn, channel).filter(|(_, v)| !v.observe).map(|(id, _)| id) else {
            return false;
        };
        // Check holder availability before mutating touch/answers/gates/relays so a
        // parked frame retried after a relink never double-applies viewer state.
        if st.link(id).is_none() {
            return false;
        }
        if !automatic {
            self.touch(st, conn, channel, |_| {});
        }
        let (bytes, answered) = Self::viewer(st, conn, channel).unwrap().1.answers.input(bytes, automatic);
        let mut now = Vec::new();
        let mut from = 0;
        let viewer = Some((conn, channel));
        // Insert at the complete answer, before any trailing unfinished APC.
        // Queue both through the gate so expiry cannot overtake them.
        for (end, query) in answered {
            now.extend(st.gates.entry(id).or_default().viewer_from(&bytes[from..end], !automatic, viewer));
            let waited = st.relays.get_mut(&id).map(|r| r.answered(&[(end, query)])).unwrap_or_default();
            now.extend(st.gates.entry(id).or_default().viewer(&waited, false));
            from = end;
        }
        now.extend(st.gates.entry(id).or_default().viewer_from(&bytes[from..], !automatic, viewer));
        if now.is_empty() {
            return true;
        }
        if let Some(link) = st.link(id) {
            return link.input(id, &now);
        }
        false
    }

    /// Sequenced human input from unordered datagrams (`KeyDatagram`): enforces strict
    /// contiguous ordered delivery from sequence 1 and returns `(termios_flags, applied_seq)`.
    pub fn viewer_input_seq(&self, conn: &Arc<Conn>, channel: u32, seq: u64, bytes: &[u8]) -> Option<(u8, u64)> {
        if !conn.mixed_input.load(Ordering::Acquire) {
            return None;
        }
        self.viewer_input_seq_inner(conn, channel, seq, bytes)
    }

    /// Stream fallback shares the connection's ordering contract from its first frame.
    pub fn viewer_input_seq_stream(
        &self,
        conn: &Arc<Conn>,
        channel: u32,
        seq: u64,
        bytes: &[u8],
    ) -> Option<(u8, u64)> {
        self.viewer_input_seq_inner(conn, channel, seq, bytes)
    }

    fn viewer_input_seq_inner(&self, conn: &Arc<Conn>, channel: u32, seq: u64, bytes: &[u8]) -> Option<(u8, u64)> {
        let mut st = self.lock();
        let (id, viewer) = Self::viewer(&mut st, conn, channel)?;
        if viewer.observe {
            return None;
        }
        let contiguous = conn.mixed_input.load(Ordering::Acquire);
        let batch = viewer.input_ledger.ready(seq, bytes, contiguous);
        let Ok(batch) = batch else {
            self.close_input(
                &mut st,
                conn,
                channel,
                br#"{"reason":"input reorder buffer full; reattach to continue"}"#,
            );
            return None;
        };
        let mut batch = batch.into_iter();
        while let Some((seq, bytes)) = batch.next() {
            if self.viewer_input_locked(&mut st, conn, channel, &bytes, false) {
                Self::viewer(&mut st, conn, channel)?.1.input_ledger.delivered(seq);
                continue;
            }
            // The holder did not take it. Lost for good, nobody should keep typing into a
            // terminal this core cannot reach: end the attachment and say why. A holder
            // that is relinking (its link is re-made at once after a read failure) is a
            // moment, not a loss: park the tail without advancing the watermark.
            let reason: &[u8] = if Self::holder_lost(&st, id) {
                br#"{"reason":"input handoff failed; check terminal before reattaching"}"#
            } else {
                let mut rest = vec![(seq, bytes)];
                rest.extend(batch);
                let ledger = &mut Self::viewer(&mut st, conn, channel)?.1.input_ledger;
                match ledger.undelivered(rest, contiguous) {
                    Ok(()) => break,
                    Err(()) => br#"{"reason":"input reorder buffer full; reattach to continue"}"#,
                }
            };
            self.close_input(&mut st, conn, channel, reason);
            return None;
        }
        let flags = st.termios_flags.get(&id).copied().unwrap_or(0);
        Some((flags, Self::viewer(&mut st, conn, channel)?.1.input_ledger.applied_seq()))
    }

    /// Delivers any sequenced input parked while `instance` was relinking, so
    /// frames that are never retried (e.g. reliable stream `INPUT_SEQ`) flush as
    /// soon as the holder link returns.
    pub(crate) fn drain_parked_input(&self, instance: &str) {
        let mut st = self.lock();
        let targets: Vec<(u32, Arc<Conn>, u32)> = st
            .viewers
            .iter()
            .filter(|(id, _)| {
                st.reg.terminals.get(id).and_then(|t| t.holder.as_deref()) == Some(instance)
            })
            .flat_map(|(&id, vs)| {
                vs.iter()
                    .filter(|v| !v.observe)
                    .map(move |v| (id, v.conn.clone(), v.channel))
            })
            .collect();
        for (id, conn, channel) in targets {
            let Some((_, viewer)) = Self::viewer(&mut st, &conn, channel) else {
                continue;
            };
            let contiguous = conn.mixed_input.load(Ordering::Acquire);
            if !contiguous {
                continue;
            }
            let batch = viewer.input_ledger.drain_ready();
            if batch.is_empty() {
                continue;
            }
            let mut batch = batch.into_iter();
            while let Some((seq, bytes)) = batch.next() {
                if self.viewer_input_locked(&mut st, &conn, channel, &bytes, false) {
                    if let Some((_, v)) = Self::viewer(&mut st, &conn, channel) {
                        v.input_ledger.delivered(seq);
                    }
                    continue;
                }
                let reason: &[u8] = if Self::holder_lost(&st, id) {
                    br#"{"reason":"input handoff failed; check terminal before reattaching"}"#
                } else {
                    let mut rest = vec![(seq, bytes)];
                    rest.extend(batch);
                    if let Some((_, v)) = Self::viewer(&mut st, &conn, channel) {
                        match v.input_ledger.undelivered(rest, contiguous) {
                            Ok(()) => break,
                            Err(()) => br#"{"reason":"input reorder buffer full; reattach to continue"}"#,
                        }
                    } else {
                        break;
                    }
                };
                self.close_input(&mut st, &conn, channel, reason);
                break;
            }
        }
    }

    /// The holder running `id` closed its link and did not come back (`runtime::relink`):
    /// its terminals wait for the next core start.
    fn holder_lost(st: &State, id: u32) -> bool {
        st.reg.terminals.get(&id).and_then(|t| t.holder.as_deref()).is_some_and(|h| st.disconnected.contains_key(h))
    }

    fn close_input(&self, st: &mut State, conn: &Arc<Conn>, channel: u32, reason: &[u8]) {
        self.detach_locked(st, conn, Some(channel));
        conn.with(|out| out.close(channel, reason));
    }

    /// Returns the last known PTY termios flags for the terminal attached to `(conn, channel)`.
    pub fn viewer_termios_flags(&self, conn: &Arc<Conn>, channel: u32) -> u8 {
        let mut st = self.lock();
        let Some((id, _)) = Self::viewer(&mut st, conn, channel) else { return 0 };
        st.termios_flags.get(&id).copied().unwrap_or(0)
    }

    /// Emits `PTY_STATE` in-order to every viewer of terminal `id` when its termios flags change.
    pub fn termios_changed(&self, st: &mut State, id: u32, flags: u8) {
        for v in st.viewers.get_mut(&id).into_iter().flatten() {
            let ack_seq = v.input_ledger.applied_seq();
            let state = (flags, ack_seq);
            if v.last_sent_pty_state == Some(state) {
                continue;
            }
            v.last_sent_pty_state = Some(state);
            v.conn.with(|ob| {
                ob.pty_state(v.channel, flags, ack_seq);
            });
        }
    }

    pub fn viewer_resize(&self, conn: &Arc<Conn>, channel: u32, cols: u16, rows: u16) {
        let mut st = self.lock();
        self.touch(&mut st, conn, channel, |v| v.size = (cols, rows));
    }

    pub fn viewer_facts(&self, conn: &Arc<Conn>, channel: u32, display: Display) {
        let mut st = self.lock();
        let Some((id, v)) = Self::viewer(&mut st, conn, channel) else { return };
        v.display.fg = display.fg.or(v.display.fg.take());
        v.display.bg = display.bg.or(v.display.bg.take());
        v.display.cursor = display.cursor.or(v.display.cursor.take());
        v.display.cell = display.cell.or(v.display.cell);
        let display = st.viewers[&id]
            .iter()
            .filter(|v| !v.observe)
            .max_by_key(|v| v.active_at)
            .filter(|v| Arc::ptr_eq(&v.conn, conn) && v.channel == channel)
            .map(|v| v.display.clone());
        if let Some(display) = display {
            self.apply_display(&mut st, id, Some(&display));
        }
    }

    pub(crate) fn viewer_schedule_focus(&self, conn: &Arc<Conn>, channel: u32, focused: bool) {
        if let Some((_, v)) = Self::viewer(&mut self.lock(), conn, channel) {
            v.focused = focused;
            conn.with(|out| out.set_focused(channel, focused));
        }
    }

    /// Focus changes count as activity, update scheduling priority, and reach programs that asked for them.
    pub fn viewer_focus(&self, conn: &Arc<Conn>, channel: u32, focused: bool) {
        let mut st = self.lock();
        let mut found = false;
        let id = if focused {
            self.touch(&mut st, conn, channel, |v| {
                v.focused = true;
                found = true;
            })
        } else if let Some((id, v)) = Self::viewer(&mut st, conn, channel) {
            v.focused = false;
            found = true;
            (!v.observe).then_some(id)
        } else {
            None
        };
        if found {
            conn.with(|out| out.set_focused(channel, focused));
        }
        if let Some(id) = id
            && st.screens.dec_mode(id, 1004)
            && let Some(link) = st.link(id)
        {
            link.input(id, if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// Pushes live RTT/loss telemetry from a transport into the connection's `Outbox`.
    pub fn set_conn_link_health(&self, conn: &Arc<Conn>, health: crate::wire::LinkHealth) {
        conn.with(|out| out.set_link_health(health));
    }

    /// A viewer left (`channel` = None: the whole connection went away).
    pub fn detach(&self, conn: &Arc<Conn>, channel: Option<u32>) {
        let mut st = self.lock();
        self.detach_locked(&mut st, conn, channel);
    }

    fn detach_locked(&self, st: &mut State, conn: &Arc<Conn>, channel: Option<u32>) {
        self.unsubscribe(st, conn, channel);
        // Seen as they were (who owned the size), for their `detached` events.
        let leaves = |v: &Viewer| Arc::ptr_eq(&v.conn, conn) && channel.is_none_or(|c| c == v.channel);
        let mut left: Vec<(u32, ViewerView)> = Vec::new();
        for (id, vs) in &st.viewers {
            let views = self.viewers_of(st, *id).into_iter().zip(vs);
            left.extend(views.filter(|(_, v)| leaves(v)).map(|(view, _)| (*id, view)));
        }
        for vs in st.viewers.values_mut() {
            vs.retain(|v| !leaves(v));
        }
        st.viewers.retain(|_, vs| !vs.is_empty());
        let mut touched: Vec<u32> = left.iter().filter(|(_, v)| v.input).map(|(id, _)| *id).collect();
        touched.dedup();
        for (id, view) in left {
            self.emit(st, "detached", id, serde_json::json!({"viewer": view}));
        }
        for id in touched {
            self.apply_size(st, id);
        }
    }

    /// The most recently active typing viewer sets size and display facts;
    /// with none, the terminal runs headless.
    fn apply_size(&self, st: &mut State, id: u32) {
        let leader = st.viewers.get(&id).and_then(|vs| vs.iter().filter(|v| !v.observe).max_by_key(|v| v.active_at));
        let (cols, rows) = leader.map_or_else(|| self.headless(), |v| v.size);
        let display = leader.map(|v| v.display.clone());
        if !st.screens.contains_key(&id) {
            return;
        }
        // A parked screen stays parked unless the program must hear of a change.
        self.unpark_for(st, id, (cols, rows), display.as_ref());
        if st.screens.is_parked(id) {
            return;
        }
        self.apply_display(st, id, display.as_ref());
        let rec = st.reg.terminals.get_mut(&id).expect("live terminal");
        if (rec.cols, rec.rows) == (cols, rows) || cols == 0 || rows == 0 {
            return;
        }
        if let Some(raw) = st.screens.raw_mut(&id) {
            raw.record_resize(cols, rows);
        } else {
            st.screens.get_mut(&id).expect("live screen").resize(cols, rows);
        }
        rec.cols = cols;
        rec.rows = rows;
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::RESIZE, id, &proto::Size { cols, rows }));
        }
        let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| v.resize_notifications) {
            v.repaint_pending = true;
            v.conn.repaints.store(true, Ordering::SeqCst);
            v.conn.with(|out| out.resize(v.channel, &size));
        }
        self.save_soon();
        self.emit(st, "size", id, serde_json::json!({"cols": cols, "rows": rows}));
    }

    /// Serialize only the latest grid, when a viewer has credit to receive it.
    pub fn prepare_repaints(&self, conn: &Arc<Conn>) {
        // Most wakes have nothing to repaint: they must not wait while output is parsed.
        if !conn.repaints.load(Ordering::SeqCst) {
            return;
        }
        let mut st = self.lock();
        let ids: Vec<u32> = st.viewers.keys().copied().collect();
        for id in ids {
            self.queue_resize_paints(&mut st, id, Some(conn));
        }
        // Still set for a viewer without credit: its paint goes when credit wakes the writer.
        let waiting = st.viewers.values().flatten().any(|v| v.repaint_pending && Arc::ptr_eq(&v.conn, conn));
        conn.repaints.store(waiting, Ordering::SeqCst);
    }

    /// On exit there will be no later writer pass over this screen.
    pub(crate) fn queue_resize_paints(&self, st: &mut State, id: u32, conn: Option<&Arc<Conn>>) {
        let ready = |v: &Viewer| {
            v.repaint_pending && conn.is_none_or(|conn| Arc::ptr_eq(&v.conn, conn) && conn.outbox().can_send(v.channel))
        };
        if !st.viewers.get(&id).into_iter().flatten().any(ready) {
            return;
        }
        let paint = first_paint_with_reset(st, id, 0, true);
        let recovering = !st.screens.is_raw(id) && st.screens.get(&id).is_some_and(|s| s.continuation().is_none());
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| ready(v)) {
            v.conn.with(|out| {
                out.data(v.channel, &paint);
            });
            v.repaint_pending = false;
            v.recovering = recovering;
        }
    }

    fn apply_display(&self, st: &mut State, id: u32, display: Option<&Display>) {
        if let Some(raw) = st.screens.raw_mut(&id) {
            let mut replies = Vec::new();
            if let Some(d) = display {
                let mut merged = raw.display().cloned().unwrap_or_default();
                let mut changed = false;
                if let Some(fg) = &d.fg {
                    changed |= merged.fg.as_ref() != Some(fg);
                    merged.fg = Some(fg.clone());
                }
                if let Some(bg) = &d.bg {
                    changed |= merged.bg.as_ref() != Some(bg);
                    merged.bg = Some(bg.clone());
                }
                if let Some(cursor) = &d.cursor {
                    changed |= merged.cursor.as_ref() != Some(cursor);
                    merged.cursor = Some(cursor.clone());
                }
                if let Some(cell) = d.cell {
                    merged.cell = Some(cell);
                }
                if let Some(light) = crate::relay::is_light_bg(Some(&merged)) {
                    raw.light_bg = Some(light);
                }
                raw.set_display(Some(merged));
                if changed && raw.dec_2031 {
                    let light = raw.light_bg.unwrap_or(false);
                    replies.extend_from_slice(crate::relay::color_scheme_report(light));
                }
            }
            if !replies.is_empty() {
                let replies = ordered_replies(st.gates.entry(id).or_default(), &replies);
                if let Some(link) = st.link(id) {
                    link.input(id, &replies);
                }
            }
            return;
        }
        let answering = answering(st.viewers.get(&id));
        let State { screens, relays, .. } = st;
        let Some(screen) = screens.get_mut(&id) else { return };
        if let Some(d) = display {
            d.apply(screen);
        }
        // Display changes can notify an idle program, even without a resize or output.
        // In order behind a viewer's image answer; only output begins a wait.
        let (replies, _) = relays.entry(id).or_default().take_replies(screen, answering);
        let replies = ordered_replies(st.gates.entry(id).or_default(), &replies);
        if let Some(link) = st.link(id) {
            link.input(id, &replies);
        }
    }
}

/// DA1 must follow already queued viewer answers, even after their relay wait ended.
/// Prompt queries and other screen replies remain immediate.
pub(crate) fn ordered_replies(gate: &mut crate::input::Gate, replies: &[u8]) -> Vec<u8> {
    let mut now = Vec::with_capacity(replies.len());
    let mut i = 0;
    while i < replies.len() {
        if let Some(n) = crate::relay::da1_len(&replies[i..]) {
            now.extend(gate.viewer(&replies[i..i + n], false));
            i += n;
        } else {
            now.push(replies[i]);
            i += 1;
        }
    }
    now
}

/// Whether a viewer could answer an image: observers' replies never reach the program.
fn answering(viewers: Option<&Vec<Viewer>>) -> bool {
    viewers.is_some_and(|vs| vs.iter().any(|v| !v.observe))
}

/// The screen, then the latest 7501 report of every record and whether the
/// program wants win32 key events (both pass through to viewers, so a new one
/// must see them too; a viewer repainted after falling behind gets the mode
/// either way).
pub(crate) fn first_paint(st: &State, id: u32, history: usize) -> Vec<u8> {
    first_paint_with_reset(st, id, history, false)
}

/// Paints from a materialized `Screen` (used after `stitch` so intermediate
/// scrollback frames captured while scrolling are never replayed to viewers).
pub(crate) fn screen_paint(st: &State, id: u32, history: usize) -> Vec<u8> {
    #[cfg(test)]
    tests::PAINTS.with(|n| n.set(n.get() + 1));
    let screen = st.screens.view(id, Some(history as u64)).expect("a live or parked screen");
    let mut paint = paint_state(st, id, screen.paint(history));
    if let Some(continuation) = screen.continuation() {
        paint.extend(continuation);
    }
    paint
}

/// The largest raw ring a first paint replays as it is (one credit window).
const RAW_PAINT_MAX: usize = regina_wire::frame::WINDOW;

fn first_paint_with_reset(st: &State, id: u32, history: usize, reset: bool) -> Vec<u8> {
    #[cfg(test)]
    tests::PAINTS.with(|n| n.set(n.get() + 1));
    // A raw ring is replayed to the viewer only whole and small: a tail cut at
    // a line (or an evicted prefix) loses the modes, the alternate screen and
    // the rows set before it, and a large ring costs far more than the screen.
    // Those get the screen's own paint, materialized from the ring, as before.
    let raw_replay = st.screens.raw(&id).and_then(|raw| {
        let (bytes, trimmed) = if history > 0 && !raw.alt_screen {
            raw.tail_lines(history.saturating_add(raw.size().1 as usize))
        } else {
            (raw.all_bytes(), false)
        };
        (!trimmed && raw.base_offset() == 0 && bytes.len() <= RAW_PAINT_MAX).then_some((raw, bytes, trimmed))
    });
    if let Some((raw, bytes, trimmed)) = raw_replay {
        // Emit mode/status prefix BEFORE the raw ring bytes so any unfinished
        // escape/APC sequence at the tail of the ring remains open for live bytes.
        // When resetting a dirty/stalled viewer, send CAN + ST (`\x18\x1b\\`) before
        // RIS (`\x1bc`) so an open APC/DCS/OSC sequence on the client is closed first.
        let mut paint = vec![0x18];
        let mut need_reset = reset || trimmed || raw.base_offset() > 0;
        let mut mode_and_status = Vec::new();
        let t = &st.reg.terminals[&id];
        mode_and_status.extend(if t.win32_input { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
        let root = t.status.iter().map(|s| ("", s));
        for (rid, status) in root.chain(t.records.iter().map(|(k, s)| (k.as_str(), s))) {
            mode_and_status.extend(status.encode(rid).as_bytes());
        }
        // Keep the entire paint strictly within `wire::MAX_PENDING` so `Outbox::data`
        // never drops an initial paint or repaint when the raw ring is full.
        const RESET_SEQ: &[u8] = b"\x1b\\\x1bc";
        let base_prefix_len = paint.len() + if need_reset { RESET_SEQ.len() } else { 0 } + mode_and_status.len();
        let mut sliced = false;
        let mut slice = if base_prefix_len + bytes.len() > crate::wire::MAX_PENDING {
            need_reset = true;
            sliced = true;
            let full_prefix_len = paint.len() + RESET_SEQ.len() + mode_and_status.len();
            let budget = crate::wire::MAX_PENDING.saturating_sub(full_prefix_len);
            let mut start = bytes.len().saturating_sub(budget);
            // Advance past any UTF-8 continuation bytes (10xx_xxxx) to start on a valid UTF-8 boundary.
            while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
                start += 1;
            }
            &bytes[start..]
        } else {
            &bytes[..]
        };
        if sliced || trimmed || raw.base_offset() > 0 {
            slice = skip_orphaned_string_tail(slice);
        }
        if need_reset {
            paint.extend_from_slice(RESET_SEQ);
        }
        paint.extend_from_slice(&mode_and_status);
        paint.extend_from_slice(slice);
        return paint;
    }
    let screen = st.screens.view(id, Some(history as u64)).expect("a live or parked screen");
    let mut paint = paint_state(st, id, screen.paint(history));
    if let Some(continuation) = screen.continuation() {
        paint.extend(continuation);
    }
    paint
}

/// Returns true if `bytes` (or `held` concatenated with the start of `bytes`)
/// may contain a cursor position query (`CSI 6n` or `CSI ?6n`).
fn may_contain_cursor_query(held: &[u8], bytes: &[u8]) -> bool {
    if (held.is_empty() && !bytes.contains(&0x1b)) || !bytes.contains(&b'n') {
        return false;
    }
    let has_query = |buf: &[u8]| buf.windows(4).any(|w| w == b"\x1b[6n") || buf.windows(5).any(|w| w == b"\x1b[?6n");
    if has_query(bytes) {
        return true;
    }
    if !held.is_empty() {
        let take = bytes.len().min(4);
        let mut boundary = Vec::with_capacity(held.len() + take);
        boundary.extend_from_slice(held);
        boundary.extend_from_slice(&bytes[..take]);
        return has_query(&boundary);
    }
    false
}

/// Output without its cursor position requests (`CSI 6n`, `CSI ?6n`), which
/// the core answered: a viewer answering too would type a second report.
pub(crate) fn without_cursor_queries(out: &[u8]) -> Vec<u8> {
    let mut kept = Vec::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        let rest = &out[i..];
        if let Some(n) = [&b"\x1b[6n"[..], &b"\x1b[?6n"[..]].iter().find(|q| rest.starts_with(q)).map(|q| q.len()) {
            i += n;
            continue;
        }
        kept.push(out[i]);
        i += 1;
    }
    kept
}

/// If a truncated raw buffer begins inside an evicted string sequence
/// (APC `\x1b_`, DCS `\x1bP`, OSC `\x1b]`, PM `\x1b^`, SOS `\x1bX`), an
/// unmatched ST (`\x1b\\`) appears before any opener. Skip through that ST
/// so orphaned image/DCS/OSC payloads are never rendered as plain text.
fn skip_orphaned_string_tail(slice: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 1 < slice.len() {
        if slice[i] == 0x1b {
            match slice[i + 1] {
                b'\\' => return &slice[i + 2..],
                b'_' | b'P' | b']' | b'^' | b'X' => return slice,
                _ => {}
            }
        }
        i += 1;
    }
    slice
}

fn paint_state(st: &State, id: u32, screen: Vec<u8>) -> Vec<u8> {
    // A backlog may have ended in any parser state, not at an escape boundary.
    let mut paint = vec![0x18];
    paint.extend(screen);
    let t = &st.reg.terminals[&id];
    paint.extend(if t.win32_input { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
    let root = t.status.iter().map(|s| ("", s));
    for (rid, status) in root.chain(t.records.iter().map(|(k, s)| (k.as_str(), s))) {
        paint.extend(status.encode(rid).as_bytes());
    }
    paint
}

#[cfg(test)]
mod regina_tests {
    use super::*;
    use crate::wire;

    #[test]
    fn viewer_input_seq_enforces_contiguous_ordering_and_duplicate_protection() {
        let root = crate::test_tmp().join(format!("hc-seq-ledger-{}", crate::platform::random_hex()));
        let paths = crate::paths::Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
        let (holder_tx, holder_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let id = {
            let mut st = core.lock();
            st.holders.push(crate::runtime::Link::for_test("test-holder", holder_tx));
            let id = st
                .reg
                .create(
                    crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                    0,
                )
                .unwrap();
            st.reg.terminals.get_mut(&id).unwrap().holder = Some("test-holder".into());
            st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
            st.termios_flags.insert(id, 3);
            id
        };
        let v1 = Arc::new(Conn::default());
        v1.mixed_input.store(true, Ordering::Relaxed);
        let v2 = Arc::new(Conn::default());
        let req = |cols| AttachRequest {
            observe: false,
            resize_notifications: false,
            deferred_history: false,
            history: 0,
            size: (cols, 24),
            display: Display::default(),
            resumed: false,
            focused: false,
        };
        let ch1 = core.attach(&v1, id, req(80)).unwrap();
        let ch2 = core.attach(&v2, id, req(100)).unwrap();

        // Initial attach pauses PTY_STATE behind paint until resumed after attach reply.
        v1.with(|out| {
            assert!(out.next_frame().is_none());
            out.control(wire::encode(0, wire::DATA, b"reply"));
            out.resume(ch1);
            assert_eq!(&out.next_frame().unwrap()[wire::HEADER..], b"reply");
            assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
            let pty = out.next_frame().unwrap();
            assert_eq!(pty[4], wire::PTY_STATE);
            assert_eq!(wire::decode_pty_state(&pty[wire::HEADER..]), Some((3, 0)));
        });

        assert_eq!(core.lock().reg.terminals[&id].cols, 100);
        // Drain attach resize frames so holder_rx only observes subsequent input writes.
        while holder_rx.try_recv().is_ok() {}
        // Out-of-order seq 2 arrives before seq 1 -> buffered, NOT applied, ack remains 0.
        assert_eq!(core.viewer_input_seq_stream(&v1, ch1, 2, b"b"), Some((3, 0)));
        assert_eq!(core.lock().reg.terminals[&id].cols, 100, "buffered seq must not execute yet");
        assert!(holder_rx.try_recv().is_err(), "no PTY write before gap closes");

        // Gap filler seq 1 arrives -> executes 1 then 2 in order to holder, ack becomes 2.
        assert_eq!(core.viewer_input_seq(&v1, ch1, 1, b"a"), Some((3, 2)));
        assert_eq!(core.lock().reg.terminals[&id].cols, 80, "v1 took activity on contiguous delivery");
        let input_frames: Vec<Vec<u8>> = std::iter::from_fn(|| holder_rx.try_recv().ok())
            .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
            .collect();
        assert_eq!(input_frames.len(), 2);
        assert_eq!(&input_frames[0][input_frames[0].len() - 1..], b"a");
        assert_eq!(&input_frames[1][input_frames[1].len() - 1..], b"b");

        // Switch size leader to v2, then replay duplicate seq 1 & seq 2 on v1 -> rejected!
        core.viewer_focus(&v2, ch2, true);
        while holder_rx.try_recv().is_ok() {}
        assert_eq!(core.lock().reg.terminals[&id].cols, 100);
        assert_eq!(core.viewer_input_seq(&v1, ch1, 1, b"a"), Some((3, 2)));
        assert_eq!(core.viewer_input_seq(&v1, ch1, 2, b"b"), Some((3, 2)));
        assert_eq!(core.lock().reg.terminals[&id].cols, 100, "duplicate retries must never execute");
        assert!(holder_rx.try_recv().is_err(), "duplicate retries must not write to PTY");

        // Old-sender / new-receiver rolling upgrade: a fresh viewer receiving first reliable-stream
        // INPUT_SEQ > 1 anchors cleanly instead of stalling behind a missing 1..N-1 prefix.
        let v3 = Arc::new(Conn::default());
        let ch3 = core
            .attach(
                &v3,
                id,
                AttachRequest {
                    observe: false,
                    resize_notifications: false,
                    deferred_history: false,
                    history: 0,
                    size: (60, 24),
                    display: Display::default(),
                    resumed: true,
                    focused: true,
                },
            )
            .unwrap();
        // Resumed focused attach restores scheduling priority WITHOUT stealing size from active v2 (100 cols).
        assert!(v3.outbox().is_focused(ch3));
        core.viewer_schedule_focus(&v3, ch3, false);
        assert!(!v3.outbox().is_focused(ch3));
        core.viewer_schedule_focus(&v3, ch3, true);
        assert!(v3.outbox().is_focused(ch3));
        assert_eq!(core.lock().reg.terminals[&id].cols, 100, "resumed focused attach must not resize away from active viewer");
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 42, b"x"), Some((3, 42)));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 43, b"y"), Some((3, 43)));
        // A key datagram on a connection that never negotiated mixed input is ignored outright:
        // nothing reaches the holder, no ACK is produced and the stream ledger is untouched.
        assert_eq!(core.viewer_input_seq(&v3, ch3, 44, b"q"), None);
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 44, b"q"), Some((3, 44)));
        // Later gap on a reliable stream (e.g. older relay dropped at cap) must NOT stall typing.
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 46, b"z"), Some((3, 46)));
        let legacy_frames: Vec<Vec<u8>> = std::iter::from_fn(|| holder_rx.try_recv().ok())
            .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
            .collect();
        assert_eq!(legacy_frames.len(), 4);
        assert_eq!(&legacy_frames[0][legacy_frames[0].len() - 1..], b"x");
        assert_eq!(&legacy_frames[1][legacy_frames[1].len() - 1..], b"y");
        assert_eq!(&legacy_frames[2][legacy_frames[2].len() - 1..], b"q");
        assert_eq!(&legacy_frames[3][legacy_frames[3].len() - 1..], b"z");

        // Output emits DATA before PTY_STATE in-order.
        core.output(&mut core.lock(), id, b"ab");
        v1.with(|out| {
            let f1 = out.next_frame().unwrap();
            let f2 = out.next_frame().unwrap();
            assert_eq!((f1[4], &f1[wire::HEADER..]), (wire::DATA, b"ab".as_slice()));
            assert_eq!(f2[4], wire::PTY_STATE);
            assert_eq!(wire::decode_pty_state(&f2[wire::HEADER..]), Some((3, 2)));
        });

        // Another viewer leaving the terminal does not disturb the ledgers of those that stay.
        core.detach(&v2, Some(ch2));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 47, b"w"), Some((3, 47)));
        while holder_rx.try_recv().is_ok() {}
        for (conn, _) in [(&v1, ch1), (&v3, ch3)] {
            while conn.outbox().next_frame().is_some() {}
        }

        // The holder's writer is gone while its link is being re-made: a handoff fails,
        // and the watermark must NOT advance. The viewer stays: contiguous mode keeps the
        // frames for the sender's retry, stream-only mode lets later frames through.
        drop(holder_rx);
        assert_eq!(core.viewer_input_seq(&v1, ch1, 3, b"z"), Some((3, 2)));
        assert_eq!(core.viewer_input_seq_stream(&v1, ch1, 4, b"y"), Some((3, 2)));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 48, b"z"), Some((3, 47)));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 48, b"z"), Some((3, 47)));
        for (conn, _) in [(&v1, ch1), (&v3, ch3)] {
            assert!(conn.outbox().next_frame().is_none(), "a relinking holder must not end the attachment");
        }

        // The link is back: the retry of 3 drains 3 and 4 in order and the watermark catches up.
        // The stream-only viewer keeps typing, but its watermark stays below the lost frame 48
        // for the rest of the attachment: no ACK ever claims it.
        let (holder_tx, holder_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        core.lock().holders[0] = crate::runtime::Link::for_test("test-holder", holder_tx);
        assert_eq!(core.viewer_input_seq(&v1, ch1, 3, b"z"), Some((3, 4)));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 49, b"k"), Some((3, 47)));
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 49, b"k"), Some((3, 47)), "stream duplicates still drop");
        let recovered: Vec<Vec<u8>> = std::iter::from_fn(|| holder_rx.try_recv().ok())
            .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
            .collect();
        assert_eq!(recovered.len(), 3);
        assert_eq!(&recovered[0][recovered[0].len() - 1..], b"z");
        assert_eq!(&recovered[1][recovered[1].len() - 1..], b"y");
        assert_eq!(&recovered[2][recovered[2].len() - 1..], b"k");
        v3.with(|out| {
            out.resume(ch3);
            while out.next_frame().is_some() {}
        });
        core.output(&mut core.lock(), id, b"q");
        v3.with(|out| {
            assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
            let pty = out.next_frame().unwrap();
            assert_eq!(wire::decode_pty_state(&pty[wire::HEADER..]), Some((3, 47)), "frozen watermark on the wire");
        });
        while v1.outbox().next_frame().is_some() {}

        // Lost for good (`runtime::relink` gave up): the attachment ends with a reason.
        drop(holder_rx);
        core.lock().disconnected.insert("test-holder".into(), root.join("holder.sock"));
        assert_eq!(core.viewer_input_seq(&v1, ch1, 5, b"z"), None);
        assert_eq!(core.viewer_input_seq_stream(&v1, ch1, 6, b"z"), None);
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 50, b"z"), None);
        assert_eq!(core.viewer_input_seq_stream(&v3, ch3, 50, b"z"), None);
        for (conn, channel) in [(&v1, ch1), (&v3, ch3)] {
            let frame = conn.outbox().next_frame().unwrap();
            assert_eq!(frame[4], wire::CLOSE);
            assert_eq!(&frame[..4], &channel.to_le_bytes());
            assert!(serde_json::from_slice::<serde_json::Value>(&frame[wire::HEADER..]).unwrap()["reason"].is_string());
            assert!(conn.outbox().next_frame().is_none());
        }

        drop(core);
        let _ = std::fs::remove_dir_all(root);
    }
}
