//! COMPAT.md section W: framed mode on the local socket, attach streams,
//! flow control, input sequencing, deferred history, events on a channel.

use regina_conformance::client::contains;
use regina_conformance::wire::{self, *};
use regina_conformance::{Framed, T, framed_server, framed_unix, golden, spawn_sh};
use serde_json::{Value, json};
use std::time::Duration;

async fn attach(f: &Framed, params: Value) -> (u32, Value) {
    let r = f.call("terminal.attach", params).await;
    let ch = r["channel"].as_u64().expect("channel") as u32;
    assert_ne!(ch, 0, "stream channels are never 0");
    (ch, r)
}

/// Waits until a fresh `sh` prompt shows (the shell is reading input).
async fn prompt(f: &Framed, ch: u32) -> Vec<u8> {
    f.data_until(ch, b"$ ", T).await.unwrap_or_else(|got| panic!("no prompt: {:?}", String::from_utf8_lossy(&got)))
}

#[tokio::test(flavor = "multi_thread")]
async fn w1_framed_hello_then_calls_on_channel_0() {
    let (_s, f) = framed_server().await;
    assert_eq!(f.hello["framed"], true);
    golden::check("framed.hello", &f.hello);
    // Calls run side by side: a slow wait does not hold up a quick call.
    let _ = f.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "slow"})).await;
    let f2 = f.clone();
    let slow = tokio::spawn(async move {
        f2.call_raw("terminal.wait", json!({"terminal": "slow", "timeout": 3})).await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t0 = std::time::Instant::now();
    f.call("terminal.list", json!({})).await;
    assert!(t0.elapsed() < Duration::from_secs(2), "a quick call waited behind a slow one");
    let w = slow.await.unwrap();
    assert_eq!(w["result"]["reason"], "timeout", "{w}");
}

#[tokio::test(flavor = "multi_thread")]
async fn w2_ping_pong_on_local_framed() {
    let (_s, f) = framed_server().await;
    // The client may probe: PONG echoes the 8-byte nonce.
    f.send(0, PING, &0x1122_3344_5566_7788u64.to_le_bytes());
    let pong = f.frame(0, PONG, T).await.expect("PONG");
    assert_eq!(pong.payload, 0x1122_3344_5566_7788u64.to_le_bytes());
    golden::check_bytes("framed.pong", &wire::encode(0, PONG, &pong.payload));
    // The core probes non-QUIC framed connections every ~2 s, not before the first interval.
    let ping = f.frame(0, PING, Duration::from_secs(6)).await.expect("server PING within 6 s");
    assert_eq!(ping.payload.len(), 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn w3_unknown_kinds_and_channels_are_ignored() {
    let (_s, f) = framed_server().await;
    f.send(0, 200, b"whatever");
    f.send(77, DATA, b"to no one");
    f.send(77, 201, b"");
    f.call("terminal.list", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn w4_attach_round_trip_resize_close() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "a").await;
    let (ch, r) = attach(&f, json!({"terminal": t, "cols": 90, "rows": 25})).await;
    golden::check("framed.attach_reply", &r);
    assert_eq!(r["terminal"]["address"], t);
    let paint = prompt(&f, ch).await;
    assert!(
        contains(&paint, b"\x1b[?9001l") || contains(&paint, b"\x1b[?9001h"),
        "the first paint states win32-input-mode"
    );
    f.send(ch, DATA, b"echo rt-$((20+1))\r");
    f.data_until(ch, b"rt-21", T).await.expect("echo round trip");
    // An attaching viewer sets the size; RESIZE changes it.
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    assert_eq!((g["cols"].clone(), g["rows"].clone()), (json!(90), json!(25)));
    golden::check("framed.terminal_get_with_viewer", &g);
    f.send(ch, RESIZE, &resize(101, 33));
    f.send(ch, DATA, b"stty size\r");
    f.data_until(ch, b"33 101", T).await.expect("program sees the new size");
    // CLOSE from the viewer: the core answers with an empty CLOSE.
    f.send(ch, CLOSE, b"");
    let c = f.frame(ch, CLOSE, T).await.expect("CLOSE back");
    assert!(c.payload.is_empty(), "{:?}", c.payload);
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    assert_eq!(g["viewers"], json!([]), "detached");
    assert_eq!(g["state"], "live", "detaching never ends the program");
    drop(s);
}

#[tokio::test(flavor = "multi_thread")]
async fn w5_program_exit_closes_the_stream_with_a_reason() {
    let (_s, f) = framed_server().await;
    let t = spawn_sh(&f, "x").await;
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    prompt(&f, ch).await;
    f.send(ch, DATA, b"exit 9\r");
    let c = f.frame(ch, CLOSE, T).await.expect("CLOSE on exit");
    let reason: Value = serde_json::from_slice(&c.payload).unwrap();
    assert_eq!(reason["reason"], "exited");
    assert_eq!(reason["exit_code"], 9);
    assert_eq!(reason["signal"], Value::Null);
    golden::check("framed.close_exited", &reason);
    let e = f.call_raw("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    assert!(e.get("error").is_some(), "a finished terminal cannot be attached: {e}");
    let e = f.call_raw("terminal.attach", json!({"terminal": "t99", "cols": 80, "rows": 24})).await;
    assert_eq!(e["error"]["data"]["kind"], "not_found");
}

#[tokio::test(flavor = "multi_thread")]
async fn w6_credit_window_bounds_unacknowledged_output() {
    let (_s, f) = framed_server().await;
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "read x; head -c 3000000 /dev/zero | tr '\\0' 'y'; sleep 600"], "name": "big"}),
        )
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    f.send(ch, DATA, b"\r");
    // Read without granting credit: the core stops near the 256 KiB window.
    let mut unacked = 0usize;
    while let Some(fr) = f.frame(ch, DATA, Duration::from_millis(1500)).await {
        unacked += fr.payload.len();
    }
    assert!(unacked > 0, "nothing sent");
    assert!(unacked <= WINDOW + 64 * 1024, "{unacked} bytes went out without credit (window {WINDOW})");
    // Credit lets more through.
    f.send(ch, CREDIT, &(unacked as u32).to_le_bytes());
    let more = f.frame(ch, DATA, T).await.expect("output resumes after CREDIT");
    assert!(!more.payload.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn w7_observers_never_type_or_resize() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "o").await;
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    prompt(&f, ch).await;
    let o = framed_unix(&s.socket(), json!({"framed": true, "client": "watcher"})).await;
    let (och, r) = attach(&o, json!({"terminal": t, "cols": 40, "rows": 10, "observe": true})).await;
    assert_eq!(r["resize_notifications"], false, "not asked for");
    o.send(och, DATA, b"echo SHOULD-NOT-RUN\r");
    o.send(och, RESIZE, &resize(41, 11));
    f.send(ch, DATA, b"echo ok-$((1+1))\r");
    let got = f.data_until(ch, b"ok-2", T).await.unwrap();
    assert!(!contains(&got, b"SHOULD-NOT-RUN"));
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    assert_eq!((g["cols"].clone(), g["rows"].clone()), (json!(80), json!(24)), "an observer never sets the size");
    o.data_until(och, b"ok-2", T).await.expect("observers see output");
}

#[tokio::test(flavor = "multi_thread")]
async fn w8_resize_notifications_for_observers() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "rn").await;
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    prompt(&f, ch).await;
    let o = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (och, r) =
        attach(&o, json!({"terminal": t, "cols": 10, "rows": 5, "observe": true, "resize_notifications": true})).await;
    assert_eq!(r["resize_notifications"], true);
    let first = o.frame(och, RESIZE, T).await.expect("RESIZE before the first paint");
    assert_eq!(first.payload, resize(80, 24));
    f.send(ch, RESIZE, &resize(70, 20));
    let next = o.frame_where(T, |fr| fr.channel == och && fr.kind == RESIZE && fr.payload == resize(70, 20)).await;
    assert!(next.is_some(), "observer told the new grid");
}

#[tokio::test(flavor = "multi_thread")]
async fn w9_deferred_history() {
    let (_s, f) = framed_server().await;
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "i=1; while [ $i -le 300 ]; do echo line-$i; i=$((i+1)); done; exec sleep 600"],
                   "name": "h", "size": {"cols": 80, "rows": 24}}),
        )
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    // Let it print.
    for _ in 0..100 {
        let rd = f.call("terminal.read", json!({"terminal": t})).await;
        if rd["text"].as_str().unwrap_or_default().contains("line-300") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (ch, r) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24, "history": 1000, "deferred_history": true})).await;
    assert_eq!(r["deferred_history"], true);
    let paint = f.data_until(ch, b"line-300", T).await.expect("screen first");
    assert!(!contains(&paint, b"line-100"), "history is not in the first paint");
    let ready = f.frame(ch, READY, T).await.expect("READY");
    let (cols, rows, lines) = wire::ready(&ready.payload).expect("8-byte READY");
    assert_eq!((cols, rows), (80, 24));
    assert!(lines >= 250, "announced history lines: {lines}");
    let mut got_lines = 0u32;
    let mut text = Vec::new();
    loop {
        let fr = f
            .frame_where(T, |fr| fr.channel == ch && (fr.kind == HISTORY || fr.kind == HISTORY_END))
            .await
            .expect("HISTORY then HISTORY_END");
        if fr.kind == HISTORY_END {
            assert_eq!(fr.payload.len(), 4);
            assert_eq!(wire::u32_le(&fr.payload, 0), got_lines, "HISTORY_END counts what was sent");
            break;
        }
        let (n, c, vt) = wire::history(&fr.payload).unwrap();
        assert_eq!(c, 80);
        got_lines += n;
        // Newest first: each chunk is above the ones before it.
        let mut chunk = vt.to_vec();
        chunk.extend_from_slice(b"\r\n");
        chunk.extend_from_slice(&text);
        text = chunk;
        f.send(ch, CREDIT, &(fr.payload.len() as u32).to_le_bytes());
    }
    assert_eq!(got_lines, lines);
    let s = String::from_utf8_lossy(&text);
    let a = s.find("line-1\x1b").or(s.find("line-1\r")).expect("oldest line");
    let b = s.find("line-250").expect("a later line");
    assert!(a < b, "history arrives newest chunk first and reassembles oldest first");
}

#[tokio::test(flavor = "multi_thread")]
async fn w10_history_in_the_first_paint_without_opt_in() {
    let (_s, f) = framed_server().await;
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "i=1; while [ $i -le 100 ]; do echo old-$i; i=$((i+1)); done; exec sleep 600"]}),
        )
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (ch, r) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24, "history": 1000})).await;
    assert_eq!(r["deferred_history"], false);
    let paint = f.data_until(ch, b"old-100", T).await.unwrap();
    assert!(contains(&paint, b"old-5\r"), "history comes in the first paint");
    assert!(f.frame(ch, READY, Duration::from_millis(500)).await.is_none(), "no READY without the opt-in");
}

#[tokio::test(flavor = "multi_thread")]
async fn w11_sequenced_input_is_acknowledged_in_pty_state() {
    let (_s, f) = framed_server().await;
    let t = spawn_sh(&f, "seq").await;
    let (ch, r) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    assert_eq!(r["automatic_input"], true);
    prompt(&f, ch).await;
    f.send(ch, INPUT_SEQ, &input_seq(1, b"echo s"));
    f.send(ch, INPUT_SEQ, &input_seq(2, b"q-$((4+4))\r"));
    f.data_until(ch, b"q-8", T).await.expect("sequenced input reaches the program");
    let acked = f
        .frame_where(T, |fr| fr.channel == ch && fr.kind == PTY_STATE && wire::pty_state(&fr.payload).is_some_and(|(_, a)| a >= 2))
        .await
        .expect("PTY_STATE acknowledging seq 2");
    let (flags, _) = wire::pty_state(&acked.payload).unwrap();
    assert_eq!(flags & !(PTY_ECHO | PTY_ICANON), 0, "only ECHO and ICANON bits");
}

#[tokio::test(flavor = "multi_thread")]
async fn w12_pty_state_reports_termios() {
    let (_s, f) = framed_server().await;
    let r = f.call("terminal.run", json!({"argv": ["cat"], "name": "cat"})).await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    f.send(ch, INPUT_SEQ, &input_seq(1, b"hi\r"));
    let st = f
        .frame_where(T, |fr| fr.channel == ch && fr.kind == PTY_STATE && wire::pty_state(&fr.payload).is_some_and(|(_, a)| a >= 1))
        .await
        .expect("PTY_STATE");
    let (flags, _) = wire::pty_state(&st.payload).unwrap();
    assert_eq!(flags, PTY_ECHO | PTY_ICANON, "cat runs in cooked mode with echo");
}

#[tokio::test(flavor = "multi_thread")]
async fn w13_automatic_input_and_focus_reach_the_program() {
    let (_s, f) = framed_server().await;
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "printf '\\033[?1004h'; stty -icanon -echo; od -An -c"], "name": "od"}),
        )
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    f.send(ch, AUTOMATIC_INPUT, b"AUTO");
    f.send(ch, FOCUS, &[0]);
    f.send(ch, FOCUS, &[1]);
    f.send(ch, FACTS, br##"{"fg":"#ffffff","bg":"#000000","cursor":null,"cell":[8,16]}"##);
    f.send(ch, DATA, &[b'Z'; 16]);
    let got = f.data_until(ch, b"Z   Z", T).await.expect("od printed");
    let s = String::from_utf8_lossy(&got);
    assert!(s.contains("A   U   T   O"), "AUTOMATIC_INPUT bytes reach the program unchanged: {s}");
    assert!(s.contains("[   I") || s.contains("[   O"), "focus events reach a program that asked: {s}");
}

#[tokio::test(flavor = "multi_thread")]
async fn w14_events_on_a_framed_channel() {
    let (_s, f) = framed_server().await;
    let r = f.call("events.subscribe", json!({})).await;
    let ch = r["channel"].as_u64().expect("framed subscribe returns a channel") as u32;
    f.send(ch, CREDIT, &(1u32 << 20).to_le_bytes());
    f.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "evf"})).await;
    let mut buf = Vec::new();
    let line = loop {
        let fr = f.frame(ch, DATA, T).await.expect("event DATA");
        buf.extend_from_slice(&fr.payload);
        if let Some(at) = buf.iter().position(|b| *b == b'\n') {
            break serde_json::from_slice::<Value>(&buf[..at]).unwrap();
        }
    };
    assert_eq!(line["method"], "event", "newline-delimited JSON-RPC notifications: {line}");
    assert_eq!(line["params"]["type"], "created");
}

#[tokio::test(flavor = "multi_thread")]
async fn w15_last_active_viewer_owns_the_size() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "own").await;
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    prompt(&f, ch).await;
    let g = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (gch, _) = attach(&g, json!({"terminal": t, "cols": 60, "rows": 20})).await;
    let size = |v: &Value| (v["cols"].as_u64().unwrap(), v["rows"].as_u64().unwrap());
    assert_eq!(size(&f.call("terminal.get", json!({"terminal": t})).await), (60, 20), "the newest attach sets it");
    f.send(ch, DATA, b"\r");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(size(&f.call("terminal.get", json!({"terminal": t})).await), (80, 24), "typing takes it back");
    let _ = gch;
}

#[tokio::test(flavor = "multi_thread")]
async fn w16_plain_attach_needs_framed() {
    let s = regina_conformance::Server::new();
    s.start();
    let mut p = regina_conformance::Plain::unix(&s.socket()).await;
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "z"})).await;
    let e = p.call_raw("terminal.attach", json!({"terminal": "z", "cols": 80, "rows": 24})).await;
    assert_eq!(e["error"]["data"]["kind"], "needs_framed", "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn w17_attach_stream_order_is_reply_paint_state_ready() {
    let (_s, f) = framed_server().await;
    let r = f.call("terminal.run", json!({"argv": ["sleep", "600"], "size": {"cols": 80, "rows": 24}})).await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24, "deferred_history": true})).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let frames: Vec<_> = f.drain().await.into_iter().filter(|fr| fr.channel == ch).collect();
    let mut kinds: Vec<u8> = Vec::new();
    for fr in &frames {
        if kinds.last() != Some(&fr.kind) || fr.kind != DATA {
            kinds.push(fr.kind);
        }
    }
    // PTY_STATE comes between the paint and READY only when the termios flags are known.
    let without_state: Vec<u8> = kinds.iter().copied().filter(|k| *k != PTY_STATE).collect();
    assert_eq!(&without_state[..3], &[DATA, READY, HISTORY_END], "{kinds:?}");
    if let Some(at) = kinds.iter().position(|k| *k == PTY_STATE) {
        assert!(at < kinds.iter().position(|k| *k == READY).unwrap(), "{kinds:?}");
    }
    assert_eq!(frames[0].payload.first(), Some(&0x18), "every paint starts with CAN");
    let ready = frames.iter().find(|fr| fr.kind == READY).unwrap();
    golden::check_bytes("framed.ready_80x24_0", &wire::encode(ch, READY, &ready.payload));
    let end = frames.iter().find(|fr| fr.kind == HISTORY_END).unwrap();
    assert_eq!(end.payload, 0u32.to_le_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn w18_chunked_put() {
    let (s, f) = framed_server().await;
    f.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "pc"})).await;
    let transfer = "0123456789abcdef0123456789abcdef";
    let b = f.call("terminal.put_begin", json!({"terminal": "pc", "name": "big.bin", "bytes": 6, "transfer": transfer})).await;
    golden::check("framed.put_begin", &b);
    let c = f.call("terminal.put_chunk", json!({"transfer": transfer, "offset": 0, "data": "YWJj"})).await;
    golden::check("framed.put_chunk", &c);
    let e = f.call_raw("terminal.put_chunk", json!({"transfer": transfer, "offset": 0, "data": "ZGVm"})).await;
    assert!(e.get("error").is_some(), "a piece must start at the offset received so far: {e}");
    f.call("terminal.put_chunk", json!({"transfer": transfer, "offset": 3, "data": "ZGVm"})).await;
    let done = f.call("terminal.put_finish", json!({"transfer": transfer})).await;
    golden::check("framed.put_finish", &done);
    let path = done["path"].as_str().unwrap();
    assert!(path.starts_with(s.state_dir().join("files/t1").to_str().unwrap()));
    assert_eq!(std::fs::read(path).unwrap(), b"abcdef");
}

/// T7 and W7 (docs/agent-theme.md, layer A): a program that turned mode 2031 on hears
/// `ESC[?997;1n` / `ESC[?997;2n` when the colours of the terminal's size owner change; a viewer that
/// is not the owner changes nothing until it is active again (the most recently active viewer wins);
/// OSC 11 and `CSI ?996n` are answered from the owner's colours.
#[tokio::test(flavor = "multi_thread")]
async fn w19_the_owners_colours_reach_the_program() {
    let (s, f) = framed_server().await;
    let r = f
        .call("terminal.run", json!({"argv": ["sh", "-c", "printf '\\033[?2031h'; stty -icanon -echo; od -An -c"], "name": "scheme"}))
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    f.send(ch, FACTS, br##"{"fg":"#e0e0e0","bg":"#101010"}"##);
    f.send(ch, FACTS, br##"{"fg":"#202020","bg":"#fafafa"}"##);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // A newer viewer owns the terminal: its dark background is reported.
    let g = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (gch, _) = attach(&g, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    g.send(gch, FACTS, br##"{"bg":"#000000"}"##);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The first viewer is no longer the owner: its colours wait (no report), while the owner's still count.
    f.send(ch, FACTS, br##"{"bg":"#ffffff"}"##);
    tokio::time::sleep(Duration::from_millis(200)).await;
    g.send(gch, FACTS, br##"{"bg":"#010101"}"##);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Typing makes it the owner again, and its light background applies.
    f.send(ch, DATA, &[b'Z'; 16]);
    let got = f.data_until(ch, b"Z   Z", T).await.unwrap_or_else(|g| panic!("od: {:?}", String::from_utf8_lossy(&g)));
    let flat: String = String::from_utf8_lossy(&got).chars().filter(|c| !c.is_whitespace()).collect();
    let reports: Vec<&str> = flat.match_indices("997;").map(|(i, _)| &flat[i + 4..i + 6]).collect();
    assert_eq!(
        reports,
        ["1n", "2n", "1n", "1n", "2n"],
        "dark, light, the newer viewer's dark twice, then the first viewer's light once it is active: {flat}"
    );

    // OSC 11 and the scheme query, asked after the owner said its colours.
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "stty -icanon -echo; head -c 1 >/dev/null; printf '\\033]11;?\\007\\033[?996n'; od -An -c"], "name": "ask"}),
        )
        .await;
    let t = r["address"].as_str().unwrap().to_string();
    let (ch, _) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    f.send(ch, FACTS, br##"{"fg":"#202020","bg":"#fafafa"}"##);
    f.send(ch, DATA, b"q");
    tokio::time::sleep(Duration::from_millis(300)).await;
    f.send(ch, DATA, &[b'Z'; 16]);
    let got = f.data_until(ch, b"Z   Z", T).await.unwrap_or_else(|g| panic!("od: {:?}", String::from_utf8_lossy(&g)));
    let flat: String = String::from_utf8_lossy(&got).chars().filter(|c| !c.is_whitespace()).collect();
    assert!(flat.contains("]11;rgb:fafa/fafa/fafa"), "OSC 11 answers the owner's background: {flat}");
    assert!(flat.contains("[?997;2n"), "a light background is the light scheme: {flat}");
}
