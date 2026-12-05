//! Performance baselines (ARCH.md "Goals"). Not pass/fail: run with
//! `run.sh <binary> --release --test perf -- --ignored --nocapture --test-threads=1`
//! and compare the printed numbers between the legacy and the new server.

use regina_conformance::wire::*;
use regina_conformance::{T, framed_unix};
use regina_conformance::server::Server;
use serde_json::json;
use std::time::{Duration, Instant};

fn rss_kib(pid: i64) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    s.lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn server_rss(s: &Server) -> (u64, u64) {
    let st = s.cli_json(&["server", "status"]);
    let core = rss_kib(st["pid"].as_i64().unwrap());
    let holders: u64 =
        st["holders"].as_array().into_iter().flatten().map(|h| rss_kib(h["pid"].as_i64().unwrap_or(0))).sum();
    (core, holders)
}

fn pct(v: &mut [Duration], p: f64) -> Duration {
    v.sort();
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn perf_baseline() {
    let s = Server::new();
    let t0 = Instant::now();
    s.start();
    println!("PERF start_to_listening_ms {}", t0.elapsed().as_millis());
    let (core, holders) = server_rss(&s);
    println!("PERF idle_rss_kib core={core} holders={holders}");

    let f = framed_unix(&s.socket(), json!({"framed": true})).await;
    // 50 idle shells.
    for i in 0..50 {
        f.call("terminal.run", json!({"argv": ["sh"], "name": format!("s{i}"), "size": {"cols": 120, "rows": 40}})).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (core, holders) = server_rss(&s);
    println!("PERF rss_50_idle_shells_kib core={core} holders={holders}");

    // A terminal with 10 000 lines of history.
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "i=0; while [ $i -lt 10000 ]; do echo \"history line $i with some text to make it realistic\"; i=$((i+1)); done; exec cat"],
                   "name": "hist", "size": {"cols": 120, "rows": 40}}),
        )
        .await;
    let hist = r["address"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let rd = f.call("terminal.read", json!({"terminal": hist})).await;
        if rd["text"].as_str().unwrap_or_default().contains("line 9999") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (core, holders) = server_rss(&s);
    println!("PERF rss_with_10k_history_kib core={core} holders={holders}");

    // Attach to first paint, history in the paint vs deferred.
    for deferred in [false, true] {
        let t = Instant::now();
        let a = f
            .call("terminal.attach", json!({"terminal": hist, "cols": 120, "rows": 40, "history": 10000, "deferred_history": deferred}))
            .await;
        let ch = a["channel"].as_u64().unwrap() as u32;
        let first = f.frame(ch, DATA, T).await.unwrap();
        let paint_ms = t.elapsed().as_secs_f64() * 1000.0;
        let mut bytes = first.payload.len();
        f.send(ch, CREDIT, &(bytes as u32).to_le_bytes());
        let ready = if deferred {
            f.frame(ch, READY, T).await.map(|_| t.elapsed().as_secs_f64() * 1000.0)
        } else {
            None
        };
        // Drain whatever else comes for this attach (history), granting credit.
        while let Some(fr) = f.frame_where(Duration::from_millis(300), |fr| fr.channel == ch).await {
            if fr.kind == DATA || fr.kind == HISTORY {
                bytes += fr.payload.len();
                f.send(ch, CREDIT, &(fr.payload.len() as u32).to_le_bytes());
            }
        }
        println!(
            "PERF attach_10k_history deferred={deferred} first_data_ms={paint_ms:.2} ready_ms={ready:?} total_bytes={bytes}"
        );
        f.send(ch, CLOSE, b"");
    }

    // Keystroke echo round trip through `cat` (local socket, framed).
    let a = f.call("terminal.attach", json!({"terminal": hist, "cols": 120, "rows": 40})).await;
    let ch = a["channel"].as_u64().unwrap() as u32;
    while let Some(fr) = f.frame_where(Duration::from_millis(500), |fr| fr.channel == ch).await {
        if fr.kind == DATA {
            f.send(ch, CREDIT, &(fr.payload.len() as u32).to_le_bytes());
        }
    }
    let mut rtts = Vec::new();
    for i in 0..200u64 {
        let key = [b'a' + (i % 26) as u8];
        let t = Instant::now();
        f.send(ch, INPUT_SEQ, &input_seq(i + 1, &key));
        loop {
            let fr = f.frame(ch, DATA, T).await.expect("echo");
            f.send(ch, CREDIT, &(fr.payload.len() as u32).to_le_bytes());
            if fr.payload.contains(&key[0]) {
                break;
            }
        }
        rtts.push(t.elapsed());
    }
    println!(
        "PERF echo_rtt_local_us p50={} p99={} max={}",
        pct(&mut rtts, 0.5).as_micros(),
        pct(&mut rtts, 0.99).as_micros(),
        pct(&mut rtts, 1.0).as_micros()
    );

    // Restart handover with 51 terminals.
    let t = Instant::now();
    let out = s.cli(&["server", "restart"]);
    assert!(out.status.success());
    println!("PERF restart_51_terminals_ms {}", t.elapsed().as_millis());
    s.refresh_pids();
}

fn cpu_ticks(pid: i64) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let rest = s.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    // utime and stime: fields 14 and 15 of the whole line, 12 and 13 after the name.
    f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
}

/// Core and holders' CPU time (ticks of 10 ms).
fn server_cpu(s: &Server) -> u64 {
    let st = s.cli_json(&["server", "status"]);
    let mut t = cpu_ticks(st["pid"].as_i64().unwrap());
    for h in st["holders"].as_array().into_iter().flatten() {
        t += cpu_ticks(h["pid"].as_i64().unwrap_or(0));
    }
    t
}

/// Runs `script` in a terminal and waits for it: (wall ms, server CPU ms, title events, activity events, max events in any second).
async fn run_counting(s: &Server, script: &str) -> (u128, u64, u64, u64, u64) {
    let mut p = regina_conformance::Plain::unix(&s.socket()).await;
    let mut sub = regina_conformance::Plain::unix(&s.socket()).await;
    sub.call("events.subscribe", json!({})).await;
    let cpu0 = server_cpu(s);
    let t0 = Instant::now();
    let r = p.call("terminal.run", json!({"argv": ["sh", "-c", script], "size": {"cols": 160, "rows": 50}})).await;
    let addr = r["address"].as_str().unwrap().to_string();
    let (mut titles, mut acts) = (0u64, 0u64);
    let mut per_sec: std::collections::BTreeMap<u64, u64> = Default::default();
    loop {
        let Some(n) = sub.next_line(Duration::from_secs(600)).await else { break };
        if n["params"]["terminal"] != addr.as_str() {
            continue;
        }
        let ty = n["params"]["type"].as_str().unwrap_or_default();
        if ty == "title" || ty == "activity" {
            *per_sec.entry(t0.elapsed().as_secs()).or_default() += 1;
        }
        match ty {
            "title" => titles += 1,
            "activity" => acts += 1,
            "finished" => break,
            _ => {}
        }
    }
    let wall = t0.elapsed().as_millis();
    let cpu = (server_cpu(s) - cpu0) * 10;
    (wall, cpu, titles, acts, per_sec.values().copied().max().unwrap_or(0))
}

/// Agent signals on and off (config `agent_signals`): a bulk stream, a title
/// spinner at full speed, and a flood of OSC 99. CPU is the core's and the
/// holders' (the program's own is not counted). Not pass/fail: compare the
/// printed numbers between the two settings.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn perf_agent_signals() {
    let mb: u64 = std::env::var("REGINA_PERF_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let bulk = format!("head -c {} /dev/zero | tr '\\0' 'x' | fold -w 159", mb * 1_000_000);
    // A spinner as agents draw it, 100 frames a second for 10 s (the rate events reach clients), then one at full speed.
    let spinner = r#"perl -e '$|=1; @s=("\xe2\xa0\x8b","\xe2\xa0\x99","\xe2\xa0\xb9","\xe2\xa0\xb8"); for $i (1..1000) { print "\e]0;$s[$i%4] Fix the login bug\a"; select(undef,undef,undef,0.01) } $|=0; for $i (1..1000000) { print "\e]0;$s[$i%4] Fix the login bug\a" }'"#;
    let flood = r#"perl -e 'for $i (1..1000000) { print "\e]99;i=n$i;flood $i\e\\" } for $i (1..1000000) { print "\e]9;4;1;".($i%100)."\a" }'"#;
    for on in [true, false, true, false] {
        let s = Server::new();
        s.write_config(if on { "agent_signals = true\n" } else { "agent_signals = false\n" });
        s.start();
        for (name, script) in [("bulk", bulk.as_str()), ("spinner", spinner), ("osc99_flood", flood)] {
            let (wall, cpu, titles, acts, max_s) = run_counting(&s, script).await;
            let mbps = if name == "bulk" { format!(" throughput_mb_s={:.1}", mb as f64 * 1000.0 / wall as f64) } else { String::new() };
            println!("PERF agent_signals={on} {name} wall_ms={wall} server_cpu_ms={cpu} title_events={titles} activity_events={acts} max_events_per_s={max_s}{mbps}");
        }
        let (core, holders) = server_rss(&s);
        println!("PERF agent_signals={on} rss_kib core={core} holders={holders}");
    }
}
