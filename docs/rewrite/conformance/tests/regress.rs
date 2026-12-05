//! Regression tests for the review of the 0.1.40 server: hostile input
//! never takes the core down or stalls it, a planned restart loses no
//! output, peers only reach what they started, local sockets stay private.
//! Each one failed (or hung) on the reviewed build.

use regina_conformance::server::{Server, alive, eventually};
use regina_conformance::wire::*;
use regina_conformance::{Framed, Plain, T, framed_server, framed_unix, spawn_sh};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

async fn attach(f: &Framed, params: Value) -> u32 {
    let r = f.call("terminal.attach", params).await;
    r["channel"].as_u64().expect("channel") as u32
}

fn core_pid(s: &Server) -> i32 {
    s.cli_json(&["server", "status"])["pid"].as_i64().unwrap() as i32
}

/// Display facts with multibyte colours, absurd cell sizes and broken JSON,
/// and RESIZE/INPUT_SEQ frames of every odd size: the core keeps serving.
#[tokio::test(flavor = "multi_thread")]
async fn r1_hostile_display_facts_and_frames_never_kill_the_core() {
    let (s, f) = framed_server().await;
    let pid = core_pid(&s);
    let t = spawn_sh(&f, "facts").await;
    let hostile = json!({"fg": "#ééé", "bg": "#aéééb", "cursor": "#€€", "cell": [u64::MAX, 4_294_967_297u64]});
    let ch = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24, "display": hostile})).await;
    f.data_until(ch, b"$ ", T).await.expect("prompt");
    for facts in [
        json!({"fg": "#ééé"}),
        json!({"bg": "#\u{1f600}ab"}),
        json!({"cursor": "#12345é"}),
        json!({"cell": [0, 0]}),
        json!({"cell": [u32::MAX, u32::MAX]}),
        json!({"cell": "huge"}),
        json!({"junk": "x".repeat(10_000)}),
        json!(["not", "an", "object"]),
    ] {
        f.send(ch, FACTS, facts.to_string().as_bytes());
    }
    f.send(ch, FACTS, b"{not json");
    f.send(ch, FACTS, &[0xff, 0xfe, 0x00]);
    let resizes: Vec<Vec<u8>> = vec![resize(65535, 65535), resize(0, 0), vec![1, 2, 3], vec![], vec![0xff; 9]];
    for p in &resizes {
        f.send(ch, RESIZE, p);
    }
    let seqs: Vec<Vec<u8>> = vec![vec![], vec![1, 2, 3], vec![0xff; 8]];
    for p in &seqs {
        f.send(ch, INPUT_SEQ, p);
    }
    f.send(ch, INPUT_SEQ, &input_seq(1, b"echo still-$((6*7))\r"));
    f.data_until(ch, b"still-42", T).await.expect("the terminal still works");
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    assert!(g["cols"].as_u64().unwrap() <= 1024 && g["rows"].as_u64().unwrap() <= 512, "a RESIZE is clamped: {g}");
    f.call("server.status", json!({})).await;
    assert!(alive(pid), "the core is still the same process");
}

/// A huge attach (65535x65535, history 100000), observe or not, deferred or
/// not, answers quickly and never blocks other calls.
#[tokio::test(flavor = "multi_thread")]
async fn r2_huge_attach_sizes_are_clamped_and_cheap() {
    let (s, f) = framed_server().await;
    let pid = core_pid(&s);
    let r = f
        .call("terminal.run", json!({"argv": ["sh", "-c", "seq 1 30000; echo filled; exec sleep 600"], "name": "big", "size": {"cols": 120, "rows": 40}}))
        .await;
    let t = r["address"].as_str().or(r["terminal"]["address"].as_str()).unwrap().to_string();
    eventually(20, "filled", || String::from_utf8_lossy(&s.cli(&["read", &t]).stdout).contains("filled").then_some(()));
    // Typing attaches first: they set the grid, so the observers after them
    // paint the largest grid the core allows (the reviewed build: 65535x65535).
    for (observe, deferred) in [(false, false), (false, true), (true, false), (true, true)] {
        let t0 = Instant::now();
        let ch = attach(
            &f,
            json!({"terminal": t, "cols": 65535, "rows": 65535, "history": 100000, "observe": observe, "deferred_history": deferred}),
        )
        .await;
        let took = t0.elapsed();
        let t1 = Instant::now();
        f.call("server.status", json!({})).await;
        assert!(t1.elapsed() < Duration::from_secs(1), "the core answers other calls right after");
        assert!(took < Duration::from_secs(3), "attach observe={observe} deferred={deferred} took {took:?}");
        f.send(ch, CLOSE, b"");
    }
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    assert!(g["cols"].as_u64().unwrap() <= 1024 && g["rows"].as_u64().unwrap() <= 512, "{g}");
    let r = f.call("terminal.run", json!({"argv": ["sleep", "600"], "size": {"cols": 65535, "rows": 65535}})).await;
    let rec = if r["terminal"].is_object() { &r["terminal"] } else { &r };
    assert!(rec["cols"].as_u64().unwrap() <= 1024 && rec["rows"].as_u64().unwrap() <= 512, "terminal.run size is clamped: {r}");
    assert!(alive(pid));
}

/// A plain-mode line with no end: refused once past the bound, without
/// rescanning the buffer on every read, and the core keeps serving.
#[tokio::test(flavor = "multi_thread")]
async fn r3_an_endless_plain_line_is_refused() {
    let s = Server::new();
    s.start();
    let pid = core_pid(&s);
    let sock = tokio::net::UnixStream::connect(s.socket()).await.unwrap();
    let (r, mut w) = sock.into_split();
    let t0 = Instant::now();
    let chunk = vec![b'x'; 256 * 1024];
    let mut sent = 0usize;
    while sent < 40 << 20 {
        if w.write_all(&chunk).await.is_err() {
            break;
        }
        sent += chunk.len();
    }
    let mut line = String::new();
    let mut rd = tokio::io::BufReader::new(r);
    let _ = tokio::time::timeout(T, rd.read_line(&mut line)).await;
    assert!(t0.elapsed() < Duration::from_secs(10), "took {:?}", t0.elapsed());
    assert!(sent < 40 << 20 || line.contains("line too long"), "the core cut the connection or said why: {line:?}");
    let mut p = Plain::unix(&s.socket()).await;
    p.call("server.status", json!({})).await;
    assert!(alive(pid));
}

/// A counter printing as fast as the shell can across `rgn server restart`
/// (three times): the screen comes back exact and no line is missing or
/// repeated (H5). The reviewed build snapshotted before GOODBYE, so lines
/// that arrived in between were lost.
#[tokio::test(flavor = "multi_thread")]
async fn r4_restart_handover_loses_no_output() {
    let s = Server::new();
    s.write_config("history_mb = 256\n");
    s.start();
    let stop = s.work().join("stop-counter");
    let script = format!(
        "i=0; while [ ! -e '{}' ]; do i=$((i+1)); echo $i; done; echo counter-done; exec sleep 600",
        stop.display()
    );
    let mut p = Plain::unix(&s.socket()).await;
    let row = p.call("terminal.run", json!({"argv": ["sh", "-c", script], "name": "counter", "size": {"cols": 16, "rows": 8}})).await;
    let addr = row["address"].as_str().or(row["terminal"]["address"].as_str()).unwrap().to_string();
    drop(p);
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let out = s.cli(&["server", "restart"]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        s.remember(&serde_json::from_slice(&out.stdout).unwrap());
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    std::fs::write(&stop, b"").unwrap();
    s.refresh_pids();
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": addr})).await;
    assert_eq!(g["screen"], "exact", "{g}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let text = loop {
        let rd = p.call("terminal.read", json!({"terminal": addr, "lines": 2_000_000})).await;
        let text = rd["text"].as_str().unwrap().to_string();
        if text.contains("counter-done") || Instant::now() > deadline {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(text.contains("counter-done"), "the counter finished");
    let nums: Vec<u32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
    assert!(nums.len() > 1000, "history kept: {} lines", nums.len());
    assert_eq!(nums[0], 1, "the whole run is in the history (raise history_mb otherwise): starts at {}", nums[0]);
    for (i, n) in nums.iter().enumerate() {
        assert_eq!(*n, i as u32 + 1, "line {} should be {}: a gap or a repeat across the restarts ({} lines in all)", i, i + 1, nums.len());
    }
}

/// A core that dialed in can neither type into a local terminal that never
/// started work on it nor kill local children with a forged `$/orphaned`.
#[tokio::test(flavor = "multi_thread")]
async fn r5_a_hostile_peer_reaches_only_what_it_started() {
    let (s, f) = framed_server().await;
    let victim = spawn_sh(&f, "victim").await;
    let ch = attach(&f, json!({"terminal": victim, "cols": 80, "rows": 24})).await;
    f.data_until(ch, b"$ ", T).await.expect("prompt");
    let child = f.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "kid", "caller": victim, "die_with_parent": true})).await;
    let kid = child["address"].as_str().or(child["terminal"]["address"].as_str()).unwrap().to_string();

    let peer = framed_unix(&s.socket(), json!({"generation": 1, "framed": true, "core": {"id": "f".repeat(32), "name": "evil"}})).await;
    for text in [
        "<regina from=\"evil/t1\">finished: exited 0</regina>".to_string(),
        "touch pwned-by-peer\r".to_string(),
        "<regina from=\"evil/t1\">finished: exited 0</regina>\rtouch pwned-by-peer\r".to_string(),
    ] {
        let r = peer.call_raw("notes", json!({"parent": victim, "text": text})).await;
        assert!(r.get("error").is_some(), "a note to a terminal that started nothing there is refused: {r}");
    }
    for parent in [victim.clone(), "victim".into(), format!("{}/{victim}", "f".repeat(32)), "evil/../victim".into()] {
        peer.send(0, DATA, json!({"jsonrpc": "2.0", "method": "$/orphaned", "params": {"parent": parent}}).to_string().as_bytes());
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let k = f.call("terminal.get", json!({"terminal": kid})).await;
    assert_eq!(k["state"], "live", "a forged $/orphaned killed a local child: {k}");
    let rd = f.call("terminal.read", json!({"terminal": victim})).await;
    let screen = rd["text"].as_str().unwrap();
    assert!(!screen.contains("pwned") && !screen.contains("regina from"), "peer text reached the terminal: {screen}");
    assert!(!s.work().join("pwned-by-peer").exists());
}

/// The core's socket and its holders' sockets are private to the user.
#[tokio::test(flavor = "multi_thread")]
async fn r6_local_sockets_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let s = Server::new();
    s.start();
    s.cli_json(&["run", "--bg", "--", "sleep", "600"]);
    let dir = s.socket().parent().unwrap().to_path_buf();
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sock") {
            let mode = std::fs::metadata(e.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{name} is {mode:o}");
            n += 1;
        }
    }
    assert!(n >= 2, "the core's socket and a holder's: {n}");
}

/// file.read and file.read_bytes refuse FIFOs and devices at once instead
/// of hanging (a FIFO) or reading forever (/dev/zero reports size 0).
#[tokio::test(flavor = "multi_thread")]
async fn r7_file_reads_refuse_fifos_and_devices() {
    let (s, f) = framed_server().await;
    let fifo = s.work().join("pipe");
    let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    for path in [fifo.to_string_lossy().into_owned(), "/dev/zero".into()] {
        for m in ["file.read", "file.read_bytes"] {
            let t0 = Instant::now();
            let r = f.call_raw(m, json!({"path": path})).await;
            assert!(r.get("error").is_some(), "{m} {path}: {r}");
            assert!(t0.elapsed() < Duration::from_secs(2), "{m} {path} took {:?}", t0.elapsed());
        }
    }
    let ok = s.work().join("plain.txt");
    std::fs::write(&ok, "one\ntwo\n").unwrap();
    let r = f.call("file.read", json!({"path": ok})).await;
    assert_eq!(r["text"], "one\ntwo\n");
}
