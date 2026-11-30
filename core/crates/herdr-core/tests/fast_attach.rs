#![cfg(unix)]
//! Deferred history: the screen and READY first, the scrollback after, newest first.
mod common;

use common::framed::Framed;
use common::*;
use herdr_core::wire;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;

/// A core whose terminals are WIDTH x HEIGHT before anyone attaches, with room for long histories.
fn session() -> Session {
    let s = Session::new();
    let config = s.root.join("config/herdr-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, format!("headless = \"{WIDTH}x{HEIGHT}\"\nhistory_mb = 64\n")).unwrap();
    s
}

/// `lines` numbered lines (`line 00001 xxx…`, 70 columns), PROMPT, then `LIVE n` lines once `live` exists.
fn program(s: &Session, lines: usize) -> String {
    let body = format!(
        "awk 'BEGIN{{x=sprintf(\"%59s\",\"\"); gsub(/ /,\"x\",x); for(i=1;i<={lines};i++) printf \"line %05d %s\\n\", i, x}}'; \
         printf PROMPT; w live; i=0; while [ $i -lt 200 ]; do i=$((i+1)); echo LIVE $i; done; printf DONE; sleep 600"
    );
    let t = run(s, &["sh", "-c", &script(s, &body)]);
    wait_until("the program printed", || s.json(&["read", &t])["text"].as_str().unwrap().contains("PROMPT"));
    t
}

fn line(i: usize) -> String {
    format!("line {i:05} {}", "x".repeat(59))
}

/// A viewer that records the stream as kinds and rebuilds both the screen and the history.
struct Stream {
    conn: Framed,
    channel: u32,
    reply: Value,
    kinds: Vec<u8>,
    screen: ghostty_vt::Terminal,
    /// The first paint: every DATA byte before READY.
    paint: Vec<u8>,
    ready: Option<(u16, u16, u32)>,
    /// History lines oldest first, as a client prepends them.
    history: Vec<String>,
    end: Option<u32>,
    closed: bool,
    /// Hand back credit for what arrives.
    credit: bool,
    owed: usize,
}

impl Stream {
    fn attach(s: &Session, terminal: &str, extra: Value) -> Stream {
        let mut conn = Framed::open(s);
        let mut params = json!({"terminal": terminal, "cols": WIDTH, "rows": HEIGHT});
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let reply = conn.call("terminal.attach", params);
        let channel = reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{reply}")) as u32;
        let mut stream = Stream {
            conn,
            channel,
            reply: reply["result"].clone(),
            kinds: Vec::new(),
            screen: ghostty_vt::Terminal::new(WIDTH, HEIGHT, 64 << 20),
            paint: Vec::new(),
            ready: None,
            history: Vec::new(),
            end: None,
            closed: false,
            credit: true,
            owed: 0,
        };
        while let Some(frame) = stream.conn.stash.pop_front() {
            stream.take(frame);
        }
        stream
    }

    fn take(&mut self, (channel, kind, payload): (u32, u8, Vec<u8>)) {
        if channel != self.channel {
            return;
        }
        self.kinds.push(kind);
        match kind {
            wire::DATA => {
                self.screen.write(&payload);
                if self.ready.is_none() {
                    self.paint.extend(&payload);
                }
                self.owed += payload.len();
            }
            wire::READY => self.ready = Some(wire::decode_ready(&payload).expect("READY payload")),
            wire::HISTORY => {
                assert!(self.ready.is_some() && self.end.is_none(), "HISTORY outside READY..END");
                let (n, cols, vt) = wire::decode_history(&payload).expect("HISTORY payload");
                let mut scratch = ghostty_vt::Terminal::new(cols, n as u16, 1 << 20);
                scratch.write(vt);
                let mut chunk: Vec<String> = scratch.screen_rows().iter().map(|r| r.trim_end().to_string()).collect();
                assert_eq!(chunk.len(), n as usize);
                chunk.append(&mut self.history);
                self.history = chunk;
                self.owed += payload.len();
            }
            wire::HISTORY_END => self.end = Some(u32::from_le_bytes(payload[..4].try_into().unwrap())),
            wire::CLOSE => self.closed = true,
            _ => {}
        }
        if self.credit && self.owed > 0 {
            self.conn.send(self.channel, wire::CREDIT, &(self.owed as u32).to_le_bytes());
            self.owed = 0;
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Stream) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}: {:?}", self.kinds);
            if let Some(frame) = self.conn.read(Duration::from_millis(50)) {
                self.take(frame);
            }
        }
    }

    fn drain(&mut self, quiet: Duration) {
        while let Some(frame) = self.conn.read(quiet) {
            self.take(frame);
        }
    }

    fn closed_ok(&self) -> bool {
        !self.closed
    }

    fn screen(&self) -> Vec<String> {
        self.screen.screen_rows().iter().map(|r| r.trim_end().to_string()).collect()
    }
}

#[test]
fn an_opted_in_viewer_gets_the_screen_then_ready_then_the_history_newest_first() {
    let s = session();
    let t = program(&s, 3000);
    let features = s.connect().call(1, "hello", json!({}))["result"]["features"].clone();
    assert!(features.as_array().unwrap().contains(&json!("deferred_history")), "{features}");
    let mut v = Stream::attach(&s, &t, json!({"history": 2500, "deferred_history": true}));
    assert_eq!(v.reply["deferred_history"], true);
    v.until("the end of the history", |v| v.end.is_some());

    // Screen, READY, then only history (nothing else is printing).
    let ready = v.kinds.iter().position(|k| *k == wire::READY).expect("READY");
    assert!(v.kinds[..ready].contains(&wire::DATA), "the screen comes before READY: {:?}", v.kinds);
    assert!(v.kinds[..ready].iter().all(|k| *k != wire::HISTORY));
    assert_eq!(v.kinds.last(), Some(&wire::HISTORY_END));
    assert_eq!(v.ready, Some((WIDTH, HEIGHT, 2500)));
    let paint = String::from_utf8_lossy(&v.paint);
    assert!(paint.contains("PROMPT") && paint.contains(&line(2990)), "the screen is in the first paint");
    assert!(!paint.contains(&line(2970)), "but none of the history");

    // The history ends right above the first screen row, oldest first after prepending.
    let screen = v.screen();
    let top: usize = screen[0][5..10].parse().unwrap();
    let want: Vec<String> = (top - 2500..top).map(line).collect();
    assert_eq!(v.history, want);
    assert_eq!(v.end, Some(2500));
    let chunks = v.kinds.iter().filter(|k| **k == wire::HISTORY).count();
    assert!(chunks > 1, "streamed in chunks, not one frame: {chunks}");

    // What it shows is what the terminal shows.
    let read = s.json(&["read", &t])["text"].as_str().unwrap().to_string();
    assert_eq!(screen.join("\n").trim_end(), read.trim_end());
}

#[test]
fn a_viewer_that_does_not_opt_in_keeps_the_history_in_its_first_paint() {
    let s = session();
    let t = program(&s, 300);
    let mut v = Stream::attach(&s, &t, json!({"history": 200}));
    assert_eq!(v.reply["deferred_history"], false);
    v.until("the screen", |v| String::from_utf8_lossy(&v.paint).contains("PROMPT"));
    v.drain(Duration::from_millis(300));
    assert!(v.kinds.iter().all(|k| [wire::DATA, wire::PTY_STATE].contains(k)), "no new frame kinds: {:?}", v.kinds);
    let paint = String::from_utf8_lossy(&v.paint);
    assert!(paint.contains(&line(100)), "the history is in the paint, as before");
    assert!(!paint.contains(&line(50)), "only the 200 lines asked for");

    // Asked for and nothing to send: READY says 0 and the end follows at once.
    let mut v = Stream::attach(&s, &t, json!({"deferred_history": true}));
    v.until("the end", |v| v.end.is_some());
    assert_eq!(v.ready, Some((WIDTH, HEIGHT, 0)));
    assert_eq!(v.end, Some(0));
    assert!(v.history.is_empty());
}

#[test]
fn live_output_while_the_history_streams_reaches_the_screen_intact() {
    let s = session();
    let t = program(&s, 6000);
    let mut v = Stream::attach(&s, &t, json!({"history": 100_000, "deferred_history": true}));
    // No credit back: the history stops at the window, part way.
    v.credit = false;
    v.until("READY", |v| v.ready.is_some());
    v.drain(Duration::from_millis(300));
    assert!(v.end.is_none(), "the window must stall the history part way");
    let lines = v.ready.unwrap().2 as usize;
    assert!(lines > 5000, "{lines}");

    // The program prints while the history waits; then the viewer reads it all.
    touch(&s, "live");
    wait_until("live output", || s.json(&["read", &t])["text"].as_str().unwrap().contains("DONE"));
    v.credit = true;
    v.conn.send(v.channel, wire::CREDIT, &(v.owed as u32).to_le_bytes());
    v.owed = 0;
    v.until("the end of the history", |v| v.end.is_some());
    v.until("the live output", |v| v.screen().iter().any(|r| r.contains("DONE")));
    let first_history = v.kinds.iter().position(|k| *k == wire::HISTORY).unwrap();
    assert!(
        v.kinds[first_history..].iter().rposition(|k| *k == wire::DATA).is_some(),
        "live output went out between history chunks"
    );

    let screen = v.screen();
    let read = s.json(&["read", &t])["text"].as_str().unwrap().to_string();
    assert_eq!(screen.join("\n").trim_end(), read.trim_end(), "the live screen is the terminal's");
    // History is what was above the screen at attach time: no LIVE line, no gap, no repeat.
    assert_eq!(v.history.len(), lines);
    assert_eq!(v.end, Some(lines as u32));
    let last: usize = v.history.last().unwrap()[5..10].parse().unwrap();
    let want: Vec<String> = (last + 1 - lines..=last).map(line).collect();
    assert_eq!(v.history, want);
    // The rows the live output scrolled up are in the viewer's own scrollback, after the history.
    let own = v.screen.plain_text();
    assert!(own.contains(&line(6000)) && own.contains("LIVE 1\n"));
}

#[test]
fn a_viewer_too_far_behind_is_repainted_and_still_gets_its_history() {
    let s = session();
    // Past MAX_PENDING (4 MiB) of output once `live` exists.
    let body = "awk 'BEGIN{for(i=1;i<=2000;i++) printf \"line %05d %059d\\n\", i, 0}'; printf PROMPT; w live; \
                awk 'BEGIN{for(i=1;i<=90000;i++) printf \"flood %06d %050d\\n\", i, 0}'; printf DONE; sleep 600";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("the program printed", || s.json(&["read", &t])["text"].as_str().unwrap().contains("PROMPT"));
    let mut v = Stream::attach(&s, &t, json!({"history": 1000, "deferred_history": true}));
    v.credit = false;
    v.until("READY", |v| v.ready.is_some());
    v.drain(Duration::from_millis(300));
    let top: usize = v.screen()[0][5..10].parse().unwrap();
    touch(&s, "live");
    wait_until("the flood", || s.json(&["read", &t])["text"].as_str().unwrap().contains("DONE"));
    v.credit = true;
    v.conn.send(v.channel, wire::CREDIT, &(v.owed as u32).to_le_bytes());
    v.owed = 0;
    v.until("the end of the history", |v| v.end.is_some());
    v.until("the repaint", |v| v.screen().iter().any(|r| r.contains("DONE")));
    let read = s.json(&["read", &t])["text"].as_str().unwrap().to_string();
    assert_eq!(v.screen().join("\n").trim_end(), read.trim_end(), "resynced to the terminal's screen");
    assert_eq!(v.end, Some(1000));
    let want: Vec<String> = (top - 1000..top).map(|i| format!("line {i:05} {}", "0".repeat(59))).collect();
    assert_eq!(v.history, want, "the history is still what was above the screen at attach");
}

/// `rgn connect` to `remote` as the ssh transport, writing its PID so a test can cut the line.
fn cuttable_ssh(local: &Session, remote: &Session) -> std::path::PathBuf {
    let ssh = local.root.join("cut-ssh");
    let pid = local.root.join("line-pid");
    let r = remote.root.display();
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\n[ -e {down} ] && exit 255\necho $$ > {pid}\nexec env -i HOME={r} PATH=/usr/bin:/bin HC_SESSION=test \\
             XDG_RUNTIME_DIR={r}/run XDG_STATE_HOME={r}/state XDG_CONFIG_HOME={r}/config {bin} connect\n",
            down = local.root.join("down").display(),
            pid = pid.display(),
            bin = remote.bin.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let _ = remote.json(&["server", "start"]);
    pid
}

fn with_far(far: &Session) -> (Session, std::path::PathBuf) {
    let mut s = Session::new();
    let pid = cuttable_ssh(&s, far);
    s.env.push(("HC_SSH".into(), s.root.join("cut-ssh").display().to_string()));
    s.json(&["machine", "add", "far"]);
    (s, pid)
}

#[test]
fn through_a_relay_the_screen_ready_and_history_arrive_as_from_the_core_itself() {
    let far = session();
    let t = program(&far, 3000);
    let (s, _) = with_far(&far);
    let mut v = Stream::attach(&s, &format!("far/{t}"), json!({"history": 2500, "deferred_history": true}));
    assert_eq!(v.reply["deferred_history"], true, "the far core knows it: the opt-in goes through");
    v.until("the end of the history", |v| v.end.is_some());
    let ready = v.kinds.iter().position(|k| *k == wire::READY).expect("READY");
    assert!(v.kinds[..ready].contains(&wire::DATA) && !v.kinds[..ready].contains(&wire::HISTORY));
    assert_eq!(v.kinds.last(), Some(&wire::HISTORY_END));
    assert_eq!(v.ready, Some((WIDTH, HEIGHT, 2500)));
    let paint = String::from_utf8_lossy(&v.paint);
    assert!(paint.contains("PROMPT") && !paint.contains(&line(2970)), "screen only before READY");
    let top: usize = v.screen()[0][5..10].parse().unwrap();
    assert_eq!(v.history, (top - 2500..top).map(line).collect::<Vec<_>>(), "newest first, nothing lost");
    assert_eq!(v.end, Some(2500));

    // Flow control holds through the relay: no credit, the history stops at the window.
    let t = program(&far, 6000);
    let mut v = Stream::attach(&s, &format!("far/{t}"), json!({"history": 100_000, "deferred_history": true}));
    v.credit = false;
    v.until("READY", |v| v.ready.is_some());
    v.drain(Duration::from_millis(400));
    assert!(v.end.is_none(), "the far core waits for the viewer's credit");
    touch(&far, "live");
    v.credit = true;
    v.conn.send(v.channel, wire::CREDIT, &(v.owed as u32).to_le_bytes());
    v.owed = 0;
    v.until("the end", |v| v.end.is_some());
    v.until("the live output", |v| v.screen().iter().any(|r| r.contains("DONE")));
    let lines = v.ready.unwrap().2 as usize;
    assert_eq!(v.history.len(), lines);
    let read = far.json(&["read", &t])["text"].as_str().unwrap().to_string();
    assert_eq!(v.screen().join("\n").trim_end(), read.trim_end());
}

#[test]
fn a_relayed_history_cut_short_by_a_lost_line_still_ends() {
    let far = session();
    let t = program(&far, 6000);
    let (s, pid) = with_far(&far);
    let mut v = Stream::attach(&s, &format!("far/{t}"), json!({"history": 100_000, "deferred_history": true}));
    v.credit = false;
    v.until("READY", |v| v.ready.is_some());
    v.drain(Duration::from_millis(400));
    let got = v.history.len() as u32;
    assert!(v.end.is_none() && got > 0);
    std::fs::write(s.root.join("down"), "").unwrap();
    let pid: i32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    v.until("the end", |v| v.end.is_some());
    assert_eq!(v.end, Some(got), "the end says how much came");
    assert!(v.closed_ok(), "the stream stays open for the reattach");
}

#[test]
fn behind_a_full_screen_app_the_main_screens_history_follows_ready() {
    let s = session();
    let body = "awk 'BEGIN{for(i=1;i<=3000;i++) printf \"line %05d %059d\\n\", i, 0}'; \
                printf '\\033[?1049h\\033[5;5HFULL SCREEN'; sleep 600";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("the app", || s.json(&["read", &t])["text"].as_str().unwrap().contains("FULL SCREEN"));
    let mut v = Stream::attach(&s, &t, json!({"history": 500, "deferred_history": true}));
    v.until("the end of the history", |v| v.end.is_some());
    assert!(v.screen().iter().any(|r| r.contains("FULL SCREEN")) && v.screen.alt_screen());
    assert_eq!(v.ready, Some((WIDTH, HEIGHT, 500)));
    assert!(!String::from_utf8_lossy(&v.paint).contains("line 02000"), "no history before READY");
    let want: Vec<String> = (2478..=2977).map(|i| format!("line {i:05} {}", "0".repeat(59))).collect();
    assert_eq!(v.history, want);
    assert_eq!(v.end, Some(500));
}

#[test]
#[ignore = "set HC_OLD_CORE to a herdr-core binary without deferred_history (e.g. main before #17)"]
fn an_older_far_core_gets_no_opt_in_and_the_history_comes_in_the_paint() {
    let mut far = session();
    far.bin = std::env::var("HC_OLD_CORE").expect("HC_OLD_CORE").into();
    let t = program(&far, 300);
    let hello = far.connect().call(1, "hello", json!({}));
    assert!(!hello["result"]["features"].as_array().unwrap().contains(&json!("deferred_history")));
    let (s, _) = with_far(&far);
    let mut v = Stream::attach(&s, &format!("far/{t}"), json!({"history": 200, "deferred_history": true}));
    assert_eq!(v.reply["deferred_history"], false);
    v.until("the screen", |v| String::from_utf8_lossy(&v.paint).contains("PROMPT"));
    v.drain(Duration::from_millis(300));
    assert!(v.kinds.iter().all(|k| [wire::DATA, wire::PTY_STATE].contains(k)), "{:?}", v.kinds);
    assert!(String::from_utf8_lossy(&v.paint).contains(&line(100)), "the history is in the paint");
}

/// Time until a viewer can show the terminal: today's first paint with the history in it,
/// against READY with the history deferred. 40000 lines keep today's paint under
/// MAX_PENDING (4 MiB): a bigger one is dropped whole and never arrives. `cargo test --test fast_attach -- --ignored --nocapture`
#[test]
#[ignore = "benchmark"]
fn bench_time_to_ready_against_the_first_paint() {
    let s = session();
    let t = program(&s, 100_000);
    let mut report = Vec::new();
    for deferred in [false, true, false, true, false, true] {
        let start = Instant::now();
        let mut v = Stream::attach(&s, &t, json!({"history": 40_000, "deferred_history": deferred}));
        let attached = start.elapsed();
        if deferred {
            v.until("READY", |v| v.ready.is_some());
        } else {
            v.until("the screen", |v| v.screen().iter().any(|r| r.contains("PROMPT")));
        }
        let shown = start.elapsed();
        let bytes = v.paint.len();
        if deferred {
            v.until("all of it", |v| v.end.is_some());
        }
        let lines = v.ready.map_or(0, |r| r.2);
        report.push(format!(
            "{:<20} reply {attached:>10.2?}  shown {shown:>10.2?}  first paint {bytes:>9} B  history {lines} lines complete {:>10.2?}",
            if deferred { "deferred (READY)" } else { "today (first paint)" },
            start.elapsed(),
        ));
    }
    eprintln!("{}", report.join("\n"));
}
