//! Viewer streams relayed to other cores, including reattachment.

use super::*;
use std::time::Instant;

/// Maximum bytes buffered per relayed viewer during transient reconnects.
const MAX_PENDING_INPUT: usize = 4096;

/// A viewer here on a terminal there. It outlives a dropped line: when the
/// line is back, it is attached again on the same channel here.
#[derive(Clone)]
pub struct Relayed {
    pub automatic_input: bool,
    pub line: Arc<Line>,
    pub there: u32,
    pub conn: Arc<Conn>,
    pub machine: String,
    pub terminal: String,
    pub params: Value,
    pub active_at: Instant,
    pub size_pending: bool,
    /// When it attached, ms since the epoch (`rgn clients`).
    pub since_ms: u64,
}

/// Why an opted-in stream was refused: a hop on the way lost resize support.
pub(super) const RESIZE_LOST: &str = "resize notifications lost";

/// Viewers left waiting by a dropped line to `m` get their terminal back.
pub(super) async fn reattach(core: Arc<Core>, m: Machine, line: Arc<Line>) {
    // A slow terminal must not keep other terminals offline. Viewers of the same
    // terminal resume oldest first because the final resumed viewer wins size ties.
    let mut terminals = HashMap::<String, Vec<_>>::new();
    for (&key, r) in &core.lock().relayed {
        if r.machine == m.id && !Arc::ptr_eq(&r.line, &line) {
            terminals.entry(r.terminal.clone()).or_default().push((key, r.active_at, r.line.clone()));
        }
    }
    let mut tasks = tokio::task::JoinSet::new();
    for mut viewers in terminals.into_values() {
        viewers.sort_by_key(|(_, active_at, _)| *active_at);
        let (core, m, line) = (core.clone(), m.clone(), line.clone());
        tasks.spawn(async move {
            for (key, active_at, previous) in viewers {
                reattach_viewer(&core, &m, &line, key, active_at, &previous).await;
            }
        });
    }
    while tasks.join_next().await.is_some() {}
}

async fn reattach_viewer(
    core: &Core,
    m: &Machine,
    line: &Arc<Line>,
    key @ (_, here): (usize, u32),
    was_active_at: Instant,
    previous: &Arc<Line>,
) {
    let mut attempts = 0u32;
    loop {
        if line.closed.load(Ordering::Acquire) {
            break;
        }
        let Some(r) = core.lock().relayed.get(&key).filter(|v| Arc::ptr_eq(&v.line, previous)).cloned() else { break };
        // The screen is painted again; the viewer already has its history.
        let mut params = r.params.clone();
        params["history"] = 0.into();
        params["resumed"] = true.into();
        params["deferred_history"] = false.into();
        let sent_focused = r.conn.outbox().is_focused(here);
        params["focused"] = sent_focused.into();
        negotiate_resize(line, &mut params);
        let deadline = deadline_for(core, "terminal.attach", &params);
        let sink = ((r.conn.clone(), here), r.params["resize_notifications"] == true);
        let reply = line.call_into(&m.name, "terminal.attach", params, Some(sink), deadline).await;
        let lost_resize = matches!(&reply, Err(e) if e.message == RESIZE_LOST);
        let permanent_error = matches!(&reply, Err(e) if e.message == RESIZE_LOST || matches!(e.kind.as_str(), "finished" | "not_found" | "refused" | "invalid_params"));
        let retry = {
            let mut st = core.lock();
            // Gone meanwhile (the viewer detached): nothing to resume.
            let Some(current) =
                st.relayed.get(&key).filter(|v| Arc::ptr_eq(&v.line, previous) && !line.closed.load(Ordering::Acquire))
            else {
                if let Ok(reply) = reply {
                    close_remote_viewer(line, &reply);
                }
                break;
            };
            // CLOSE may follow the reply before this future gets its next turn.
            let reply = reply
                .ok()
                .filter(|v| v["channel"].as_u64().is_some_and(|ch| lock(&line.streams).contains_key(&(ch as u32))));
            if r.automatic_input && reply.as_ref().is_some_and(|reply| !automatic_input(line, reply)) {
                st.relayed.remove(&key);
                r.conn.remove_relay_meta(here);
                close_remote_viewer(line, reply.as_ref().unwrap());
                r.conn.with(|out| out.close(here, b""));
                break;
            }
            match reply.as_ref().and_then(|reply| reply["channel"].as_u64()) {
                Some(there) => {
                    let there = there as u32;
                    let terminal =
                        reply.as_ref().and_then(|r| r["terminal"]["address"].as_str()).unwrap_or(&current.terminal);
                    let missed = current.active_at != was_active_at;
                    let newer = missed
                        && st.relayed.values().any(|v| {
                            Arc::ptr_eq(&v.line, line)
                                && v.terminal == terminal
                                && v.params["observe"] != true
                                && v.active_at > current.active_at
                        });
                    let terminal = terminal.to_owned();
                    let current = st.relayed.get_mut(&key).expect("still attached");
                    current.line = line.clone();
                    current.there = there;
                    current.terminal = terminal;
                    let supports_echo = line.supports_regina_echo();
                    current.conn.on_relayed_reattach(here);
                    if r.line.supports_regina_echo() && !supports_echo {
                        current.conn.with(|out| out.pty_state(here, 0, 0));
                    }
                    current.size_pending =
                        current.params["cols"] != r.params["cols"] || current.params["rows"] != r.params["rows"];
                    // A resize also claims size control. Replay only missed activity,
                    // and leave a newer viewer on the same terminal in control.
                    if !newer && (missed || current.size_pending) {
                        resend_size(current);
                        current.size_pending = false;
                    }
                    if current.params["display"] != r.params["display"] {
                        let _ = line.frames.send(wire::encode(
                            there,
                            wire::FACTS,
                            current.params["display"].to_string().as_bytes(),
                        ));
                    }
                    // Reconcile focus if it changed while the attach RPC was in flight.
                    let now_focused = current.conn.outbox().is_focused(here);
                    if now_focused != sent_focused {
                        let _ = line.frames.send(wire::encode(there, wire::SCHED_FOCUS, &[u8::from(now_focused)]));
                    }
                    flush_pending_input(current, here, line, there, supports_echo);
                    false
                }
                None => {
                    if !permanent_error {
                        true
                    } else {
                        st.relayed.remove(&key);
                        r.conn.remove_relay_meta(here);
                        // A downgraded path must not deliver paints sized for the old
                        // contract; any other failure still hands over what arrived.
                        if lost_resize {
                            r.conn.with(|out| out.close(here, b""));
                        } else {
                            r.conn.with(|out| out.finish(here, b""));
                        }
                        false
                    }
                }
            }
        };
        if retry {
            attempts += 1;
            if !line.closed.load(Ordering::Acquire) && attempts < 14 {
                let backoff_ms = (50u64.saturating_mul(1u64 << (attempts - 1).min(5))).min(1000);
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                continue;
            }
            if !line.closed.load(Ordering::Acquire) {
                let mut st = core.lock();
                if st.relayed.get(&key).is_some_and(|v| Arc::ptr_eq(&v.line, &r.line)) {
                    st.relayed.remove(&key);
                    r.conn.remove_relay_meta(here);
                    r.conn.outbox().set_relayed(here, false);
                    r.conn.with(|out| out.finish(here, br#"{"reason":"reattach attempts exhausted; attach again"}"#));
                }
            }
        }
        break;
    }
}

/// No part of a rejected frame may reach the upstream queue. End the attachment
/// on overflow so a later frame cannot complete a truncated command or acknowledge it.
fn buffer_pending_input(st: &mut State, conn: &Arc<Conn>, here: u32, seq: Option<u64>, raw: &[u8]) {
    let mut meta = conn.relay_meta();
    let m = meta.entry(here).or_default();
    if raw.contains(&0x03) {
        m.ack_blocked |= seq.is_some() || m.pending_input.iter().any(|e| e.client_seq.is_some());
        m.pending_input.clear();
        m.pending_bytes = 0;
    } else if raw.len() > MAX_PENDING_INPUT - m.pending_bytes {
        meta.remove(&here);
        drop(meta);
        if let Some(r) = st.relayed.remove(&(conn_key(conn), here)) {
            lock(&r.line.streams).remove(&r.there);
        }
        conn.with(|out| {
            out.close(here, br#"{"reason":"disconnected input exceeded 4 KiB; buffered input discarded"}"#)
        });
    } else if !raw.is_empty() {
        m.pending_bytes += raw.len();
        m.pending_input.push_back(wire::RelayInputEntry { client_seq: seq, bytes: raw.to_vec() });
    }
}

fn flush_pending_input(current: &Relayed, here: u32, line: &Arc<Line>, there: u32, supports_echo: bool) {
    loop {
        if line.closed.load(Ordering::Acquire) {
            return;
        }
        let next = current.conn.relay_meta().get(&here).and_then(|m| m.pending_input.front().cloned());
        let Some(entry) = next else {
            break;
        };
        let upstream_seq = current.conn.record_relayed_send(here, entry.client_seq, supports_echo);
        let frame = match (upstream_seq, supports_echo) {
            (Some(seq), true) => wire::encode(there, wire::INPUT_SEQ, &wire::encode_input_seq(seq, &entry.bytes)),
            _ => wire::encode(there, wire::DATA, &entry.bytes),
        };
        if line.frames.send(frame).is_err() {
            current.conn.undo_relayed_send(here, upstream_seq);
            line.close();
            return;
        }
        if upstream_seq.is_none() {
            current.conn.mark_relayed_unconfirmed_data(here, entry.client_seq.is_some());
        }
        let mut meta = current.conn.relay_meta();
        if let Some(m) = meta.get_mut(&here)
            && let Some(popped) = m.pending_input.pop_front()
        {
            m.pending_bytes = m.pending_bytes.saturating_sub(popped.bytes.len());
        }
    }
}

fn resend_size(viewer: &Relayed) {
    let cols = viewer.params["cols"].as_u64().unwrap_or_default() as u16;
    let rows = viewer.params["rows"].as_u64().unwrap_or_default() as u16;
    let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
    let _ = viewer.line.frames.send(wire::encode(viewer.there, wire::RESIZE, &size));
}

fn close_remote_viewer(line: &Line, reply: &Value) {
    if let Some(there) = reply["channel"].as_u64() {
        line.close_viewer(there as u32);
    }
}

pub(super) fn automatic_input(line: &Line, reply: &Value) -> bool {
    line.features.iter().any(|f| f == "automatic_input") && reply["automatic_input"] == true
}

pub(super) fn negotiate_resize(line: &Line, params: &mut Value) {
    if params["resize_notifications"] == true && !line.features.iter().any(|f| f == "resize_notifications") {
        params["resize_notifications"] = false.into();
    }
}

/// Only a core that knows READY and HISTORY gets the opt-in; an older one sends
/// the history in the first paint, as it always did.
pub(super) fn negotiate_deferred(line: &Line, params: &mut Value) -> bool {
    let deferred = params["deferred_history"] == true && line.features.iter().any(|f| f == "deferred_history");
    params["deferred_history"] = deferred.into();
    deferred
}

/// Attach is cancellable even when the next hop is still allocating a stream.
struct PausedChannel<'a>(&'a Conn, Option<u32>);

impl Drop for PausedChannel<'_> {
    fn drop(&mut self) {
        if let Some(ch) = self.1 {
            self.0.with(|out| out.discard(ch));
        }
    }
}

/// Opens a viewer here on a terminal there: the stream channel there is
/// relayed to a new channel on this connection, both ways.
pub async fn attach(core: &Core, conn: &Arc<Conn>, m: &Machine, mut params: Value) -> Result<Value, RpcError> {
    if conn.mixed_input.load(Ordering::Acquire) {
        return Err(RpcError::new(
            "refused",
            "relayed terminals require stream-only input",
            "redial with stream_input_only in hello features",
        ));
    }
    let line = line(core, m).await?;
    negotiate_resize(&line, &mut params);
    let deferred = negotiate_deferred(&line, &mut params);
    let here = conn.new_channel();
    conn.with(|out| out.open_paused(here));
    let mut paused = PausedChannel(conn, Some(here));
    let deadline = deadline_for(core, "terminal.attach", &params);
    match line
        .call_into(&m.name, "terminal.attach", params.clone(), Some(((conn.clone(), here), false)), deadline)
        .await
    {
        Ok(mut r) => {
            let there = r["channel"].as_u64().expect("validated attach reply") as u32;
            let mut st = core.lock();
            if conn.gone.load(Ordering::Acquire)
                || line.closed.load(Ordering::Acquire)
                || !lock(&line.streams).contains_key(&there)
            {
                line.close_viewer(there);
                return Err(RpcError::new("unavailable", "viewer closed during attach", "attach again"));
            }
            let enabled = params["observe"] == true
                && params["resize_notifications"] == true
                && r["resize_notifications"] == true;
            r["resize_notifications"] = enabled.into();
            params["resize_notifications"] = enabled.into();
            let automatic_input = automatic_input(&line, &r);
            r["automatic_input"] = automatic_input.into();
            let deferred = deferred && r["deferred_history"] == true;
            r["deferred_history"] = deferred.into();
            if deferred {
                let size = |k: &str| params[k].as_u64().unwrap_or_default() as u16;
                let mut meta = conn.relay_meta();
                let history = &mut meta.entry(here).or_default().history;
                history.deferred = true;
                history.size = (size("cols"), size("rows"));
            }
            let initial_focused = params["focused"] == true;
            let viewer = Relayed {
                automatic_input,
                line,
                there,
                conn: conn.clone(),
                machine: m.id.clone(),
                terminal: r["terminal"]["address"]
                    .as_str()
                    .or_else(|| params["terminal"].as_str())
                    .unwrap_or_default()
                    .into(),
                params,
                active_at: Instant::now(),
                size_pending: false,
                since_ms: crate::runtime::now_ms(),
            };
            conn.outbox().set_relayed(here, true);
            conn.with(|out| out.set_focused(here, initial_focused));
            st.relayed.insert((conn_key(conn), here), viewer);
            paused.1 = None;
            drop(st);
            r["channel"] = here.into();
            Ok(localize(core, &m.name, &[], r))
        }
        Err(e) => Err(e),
    }
}

/// A viewer's frame for a relayed stream goes there. False: not relayed.
pub fn relay_in(core: &Core, conn: &Arc<Conn>, here: u32, kind: u8, payload: &[u8]) -> bool {
    // Local channels never relay: their credit must not wait while output is parsed.
    if !conn.outbox().is_relayed(here) {
        return false;
    }
    let mut st = core.lock();
    if kind == wire::CLOSE {
        if let Some(r) = st.relayed.remove(&(conn_key(conn), here)) {
            conn.remove_relay_meta(here);
            conn.outbox().set_relayed(here, false);
            conn.with(|out| out.close(here, b""));
            if !r.line.closed.load(Ordering::Acquire) {
                lock(&r.line.streams).remove(&r.there);
                let _ = r.line.frames.send(wire::encode(r.there, wire::CLOSE, b""));
            }
            return true;
        }
        return false;
    }
    let Some(r) = st.relayed.get_mut(&(conn_key(conn), here)) else { return false };
    let (seq_opt, raw) = if kind == wire::INPUT_SEQ {
        let Some((seq, bytes)) = wire::decode_input_seq(payload) else { return true };
        let mut meta = conn.relay_meta();
        let m = meta.entry(here).or_default();
        if seq <= m.highest_client_seq || bytes.is_empty() {
            return true;
        }
        m.highest_client_seq = seq;
        (Some(seq), bytes)
    } else {
        (None, payload)
    };
    let resize = kind == wire::RESIZE && payload.len() == 4;
    let is_input = kind == wire::DATA || kind == wire::INPUT_SEQ;
    if matches!(kind, wire::FOCUS | wire::SCHED_FOCUS) {
        let focused = payload.first() == Some(&1);
        conn.with(|out| out.set_focused(here, focused));
    }
    if r.params["observe"] != true
        && (is_input || resize || (kind == wire::FOCUS && payload.first() == Some(&1)))
    {
        r.active_at = Instant::now();
        if r.size_pending && !resize {
            resend_size(r);
            r.size_pending = false;
        }
    }
    // What a reattach after a dropped line brings back.
    if resize {
        r.params["cols"] = u16::from_le_bytes([payload[0], payload[1]]).into();
        r.params["rows"] = u16::from_le_bytes([payload[2], payload[3]]).into();
        r.size_pending = false;
    } else if kind == wire::FACTS
        && let Ok(display) = serde_json::from_slice::<Value>(payload)
    {
        r.params["display"] = display;
    }
    // Read here: our stream to the viewer may send more, and so may the one there to us.
    if kind == wire::CREDIT && payload.len() == 4 {
        conn.with(|out| out.credit(here, u32::from_le_bytes(payload.try_into().unwrap()) as usize));
    }
    // During transient reconnects, buffer up to 4 KiB of human input instead of dropping keystrokes.
    if r.line.closed.load(Ordering::Acquire) {
        if is_input {
            buffer_pending_input(&mut st, conn, here, seq_opt, raw);
        }
        return true;
    }
    let supports_echo = r.line.supports_regina_echo();
    let (frame, recorded_seq, unsequenced_data) = match (kind, seq_opt, supports_echo) {
        (wire::INPUT_SEQ, Some(seq), true) => {
            let upstream_seq = conn.record_relayed_send(here, Some(seq), true).unwrap();
            (
                wire::encode(r.there, wire::INPUT_SEQ, &wire::encode_input_seq(upstream_seq, raw)),
                Some(upstream_seq),
                false,
            )
        }
        (wire::INPUT_SEQ, Some(_), false) => (wire::encode(r.there, wire::DATA, raw), None, true),
        (wire::DATA, _, _) if !raw.is_empty() => (wire::encode(r.there, kind, payload), None, true),
        _ => (wire::encode(r.there, kind, payload), None, false),
    };
    if r.line.frames.send(frame).is_err() {
        if let Some(upstream_seq) = recorded_seq {
            conn.undo_relayed_send(here, Some(upstream_seq));
        }
        r.line.close();
        if is_input {
            buffer_pending_input(&mut st, conn, here, seq_opt, raw);
        }
    } else if unsequenced_data {
        conn.mark_relayed_unconfirmed_data(here, seq_opt.is_some());
    }
    true
}

/// A viewer's connection closed: its relayed streams there end.
pub fn conn_gone(core: &Core, conn: &Arc<Conn>) {
    let key = conn_key(conn);
    let mut st = core.lock();
    let gone: Vec<(u32, Arc<Line>, u32)> = st
        .relayed
        .iter()
        .filter(|((k, _), _)| *k == key)
        .map(|((_, here), r)| (*here, r.line.clone(), r.there))
        .collect();
    for (here, line, there) in gone {
        st.relayed.remove(&(key, here));
        conn.remove_relay_meta(here);
        lock(&line.streams).remove(&there);
        let _ = line.frames.send(wire::encode(there, wire::CLOSE, b""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;

    fn test_machine() -> Machine {
        Machine {
            name: "away".into(),
            target: "away".into(),
            via: false,
            temporary: false,
            session: None,
            id: "remote".into(),
            host: "away".into(),
            version: "test".into(),
            keeps_running_after_logout: None,
            logout_linger_user: None,
            quic_addr: None,
            quic_cert_sha256: None,
        }
    }

    #[tokio::test]
    async fn relayed_input_seq_drops_malformed_and_stale_frames_and_refuses_oversized_buffering() {
        let root = crate::test_tmp().join(format!("hc-relay-seq-edges-{}", crate::platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
        let conn = Arc::new(Conn::default());
        conn.with(|out| {
            out.open(7);
            out.set_relayed(7, true);
        });
        let (frames, mut rx) = mpsc::unbounded_channel();
        let line = Line::new(frames, &json!({"features": ["regina_echo"]}));
        core.lock().relayed.insert(
            (conn_key(&conn), 7),
            Relayed {
                automatic_input: false,
                line: line.clone(),
                there: 9,
                conn: conn.clone(),
                machine: test_machine().id,
                terminal: "t1".into(),
                params: json!({"terminal": "t1"}),
                active_at: Instant::now(),
                size_pending: false,
                since_ms: 0,
            },
        );
        // Too short for a sequence: swallowed on this hop, nothing forwarded, no state.
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &[1, 2, 3]));
        assert!(rx.try_recv().is_err());
        assert!(!conn.relay_meta().contains_key(&7));
        // Zero is never a sequence, and empty input is nothing to type.
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(0, b"a")));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(5, b"")));
        assert!(rx.try_recv().is_err());
        // A legacy offset is fine. Anything not above the highest taken is a duplicate.
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(40, b"a")));
        assert_eq!(rx.try_recv().unwrap(), wire::encode(9, wire::INPUT_SEQ, &wire::encode_input_seq(1, b"a")));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(40, b"a")));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(7, b"b")));
        assert!(rx.try_recv().is_err());
        // The same holds while the line is down: duplicates are not buffered either.
        line.close();
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(40, b"a")));
        assert!(conn.relay_meta()[&7].pending_input.is_empty());
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(41, b"c")));
        assert_eq!(conn.relay_meta()[&7].pending_input.len(), 1);
        // A frame that cannot fit the disconnected buffer whole ends the attachment: no
        // truncated command may be completed by a later frame.
        let paste = vec![b'x'; MAX_PENDING_INPUT];
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(42, &paste)));
        assert!(!core.lock().relayed.contains_key(&(conn_key(&conn), 7)));
        assert!(!conn.relay_meta().contains_key(&7));
        let close = conn.outbox().next_frame().unwrap();
        assert_eq!((close[4], &close[..4]), (wire::CLOSE, &7u32.to_le_bytes()[..]));
        // Frames for an attachment that no longer exists are not relayed and not buffered.
        assert!(!relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(43, b"d")));
        assert!(!conn.relay_meta().contains_key(&7));
        drop(core);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn input_seq_falls_back_to_data_without_regina_echo_and_survives_reconnect() {
        let root = crate::test_tmp().join(format!("hc-relay-echo-{}", crate::platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, crate::api::CoreInfo { id: "here".into(), name: "here".into() }).unwrap();
        let machine = test_machine();
        let conn = Arc::new(Conn::default());
        conn.with(|out| {
            out.open(7);
            out.set_relayed(7, true);
        });

        // 1. Legacy remote (without regina_echo): INPUT_SEQ converts to DATA.
        let (legacy_frames, mut legacy_rx) = mpsc::unbounded_channel();
        let legacy_line = Line::new(legacy_frames, &json!({"features": []}));
        core.lock().relayed.insert(
            (conn_key(&conn), 7),
            Relayed {
                automatic_input: false,
                line: legacy_line.clone(),
                there: 9,
                conn: conn.clone(),
                machine: machine.id.clone(),
                terminal: "t1".into(),
                params: json!({"terminal": "t1"}),
                active_at: Instant::now(),
                size_pending: false,
                since_ms: 0,
            },
        );
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(1, b"ab")));
        assert_eq!(legacy_rx.recv().await.unwrap(), wire::encode(9, wire::DATA, b"ab"));

        // 2. Focus persists across disconnect, and buffered input is retained if reattach send fails.
        assert!(relay_in(&core, &conn, 7, wire::FOCUS, &[1]));
        let _ = legacy_rx.recv().await.unwrap();
        legacy_line.close();
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(2, b"cd")));
        assert_eq!(conn.relay_meta()[&7].pending_input.front().unwrap().bytes, b"cd");

        // Reattach receives channel 11, then upstream receiver drops before flush -> buffered input retained!
        let (drop_frames, mut drop_rx) = mpsc::unbounded_channel();
        let drop_line = Line::new(drop_frames, &json!({"features": ["regina_echo"]}));
        let t1 = tokio::spawn(reattach(core.clone(), machine.clone(), drop_line.clone()));
        let req1 = drop_rx.recv().await.unwrap();
        let req1: Value = serde_json::from_slice(&req1[wire::HEADER..]).unwrap();
        drop(drop_rx);
        drop_line.take_reply(json!({"id": req1["id"], "result": {"channel": 11}}));
        t1.await.unwrap();
        assert_eq!(conn.relay_meta()[&7].pending_input.front().unwrap().bytes, b"cd");

        // Reattach to healthy regina_echo line -> passes focused=true in attach params (no wire::FOCUS resize hijack)
        // and preserves INPUT_SEQ (allocated contiguously starting at 1).
        let (echo_frames, mut echo_rx) = mpsc::unbounded_channel();
        let echo_line = Line::new(echo_frames, &json!({"features": ["regina_echo"]}));
        let t2 = tokio::spawn(reattach(core.clone(), machine.clone(), echo_line.clone()));
        let req2 = echo_rx.recv().await.unwrap();
        let req2: Value = serde_json::from_slice(&req2[wire::HEADER..]).unwrap();
        assert_eq!(req2["params"]["focused"], true);
        echo_line.take_reply(json!({"id": req2["id"], "result": {"channel": 12}}));
        t2.await.unwrap();
        assert_eq!(
            echo_rx.recv().await.unwrap(),
            wire::encode(12, wire::INPUT_SEQ, &wire::encode_input_seq(1, b"cd"))
        );
        assert!(conn.relay_meta()[&7].pending_input.is_empty());

        // 3. Unconfirmed live writes (both stock DATA and INPUT_SEQ with lost ACK) are NEVER
        // automatically replayed on a new channel (avoiding duplicate execution), and line loss
        // reports ambiguity instead.
        assert!(relay_in(&core, &conn, 7, wire::DATA, b"ls\r"));
        assert_eq!(echo_rx.recv().await.unwrap(), wire::encode(12, wire::DATA, b"ls\r"));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(3, b"ef")));
        assert_eq!(
            echo_rx.recv().await.unwrap(),
            wire::encode(12, wire::INPUT_SEQ, &wire::encode_input_seq(2, b"ef"))
        );
        // Peer confirmed seq 1 ("cd"), NOT seq 2 ("ef") or DATA ("ls\r") before line drops.
        assert_eq!(conn.confirm_relayed_ack(7, 1), 0, "earlier downgraded input has no sequence ACK");
        echo_line.close();
        assert!(conn.on_relayed_line_lost(7), "unconfirmed wire writes must report ambiguity");
        assert!(conn.relay_meta()[&7].pending_input.is_empty(), "already-sent writes must not be replayed");

        // 4. Ctrl-C while disconnected cancels buffered input permanently without creating a sequence gap.
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(4, b"drop")));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(5, b"\x03")));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(6, b"gh")));

        // 5. Transient attach RPC error on a healthy replacement line retries and succeeds!
        let (retry_frames, mut retry_rx) = mpsc::unbounded_channel();
        let retry_line = Line::new(retry_frames, &json!({"features": ["regina_echo"]}));
        let t_retry = tokio::spawn(reattach(core.clone(), machine.clone(), retry_line.clone()));
        let req_fail = retry_rx.recv().await.unwrap();
        let req_fail: Value = serde_json::from_slice(&req_fail[wire::HEADER..]).unwrap();
        retry_line.take_reply(json!({"id": req_fail["id"], "error": {"code": -32000, "message": "temporary", "data": {"kind": "unavailable", "hint": "retry"}}}));
        let req_ok2 = retry_rx.recv().await.unwrap();
        let req_ok2: Value = serde_json::from_slice(&req_ok2[wire::HEADER..]).unwrap();
        retry_line.take_reply(json!({"id": req_ok2["id"], "result": {"channel": 14}}));
        t_retry.await.unwrap();
        // Replays ONLY unsent "gh" at contiguous seq 1 (never "ls\r" or "ef", no hole from cancelled seq 4/5).
        assert_eq!(
            retry_rx.recv().await.unwrap(),
            wire::encode(14, wire::INPUT_SEQ, &wire::encode_input_seq(1, b"gh"))
        );

        // Capability downgrade on subsequent reattach to legacy line clears downstream flags and converts live INPUT_SEQ -> DATA.
        retry_line.close();
        let (ok_frames, mut ok_rx) = mpsc::unbounded_channel();
        let ok_line = Line::new(ok_frames, &json!({"features": []}));
        let t3 = tokio::spawn(reattach(core.clone(), machine, ok_line.clone()));
        let req3 = ok_rx.recv().await.unwrap();
        let req3: Value = serde_json::from_slice(&req3[wire::HEADER..]).unwrap();
        ok_line.take_reply(json!({"id": req3["id"], "result": {"channel": 13}}));
        t3.await.unwrap();
        let pty_reset = conn.outbox().next_frame().unwrap();
        assert_eq!(pty_reset[4], wire::PTY_STATE);
        assert_eq!(wire::decode_pty_state(&pty_reset[wire::HEADER..]), Some((0, 0)));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(7, b"ij")));
        assert_eq!(ok_rx.recv().await.unwrap(), wire::encode(13, wire::DATA, b"ij"));

        // A retry on the same downstream attachment cannot enqueue another copy.
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(7, b"ij")));
        assert!(ok_rx.try_recv().is_err());
        ok_line.close();
        assert!(relay_in(&core, &conn, 7, wire::DATA, &vec![b'x'; MAX_PENDING_INPUT - 1]));
        assert!(relay_in(&core, &conn, 7, wire::INPUT_SEQ, &wire::encode_input_seq(8, b"ab")));
        assert!(!core.lock().relayed.contains_key(&(conn_key(&conn), 7)));
        assert!(!conn.relay_meta().contains_key(&7));
        let close = conn.outbox().next_frame().unwrap();
        assert_eq!(close[4], wire::CLOSE);
        assert!(std::str::from_utf8(&close[wire::HEADER..]).unwrap().contains("discarded"));

        drop(core);
        let _ = std::fs::remove_dir_all(root);
    }
}
