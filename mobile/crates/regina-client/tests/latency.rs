//! Keystroke latency against a real regina-core, for the typing measurements in the README:
//! a scratch core on loopback (its own XDG directories, never the person's), a program in a
//! real PTY, keys sent as the app sends them (sequenced, as key datagrams over QUIC), and for
//! every key the time until the core's ACK covers it and until the program's echo of it
//! arrives. The programs stand in for a shell and for agent prompts:
//!
//! - `bash`: bash at a `$ ` prompt (readline echoes each key);
//! - `claude-like`: a raw-mode program in the alternate screen that repaints its whole input
//!   box on every key inside synchronized output, after 15 ms of work;
//! - `agy-like`: the same with 300 ms of work per key and no synchronized output (an event loop
//!   that is busy redrawing).
//!
//! Ignored by default (it takes a while). Run it on a slowed loopback, for example 40 ms each
//! way (an 80 ms round trip), in an unprivileged network namespace:
//!
//! ```sh
//! unshare -rn bash -c 'ip link set lo up && tc qdisc add dev lo root netem delay 40ms && \
//!   REGINA_CORE_BIN=server/target/debug/regina-core <latency test binary> --ignored --nocapture'
//! ```
//!
//! What the person sees with prediction is the predictor's business (the app draws an agent's
//! key in the frame it is typed in); this measures what prediction hides: the round trip, the
//! program's own time, and anything the core or the client adds on top.

mod common;

use common::*;
use regina_client::*;
use std::time::{Duration, Instant};

const KEYS: &str = "fixthebugnow";
const GAP: Duration = Duration::from_millis(120);

/// An agent-like prompt in bash: raw mode, the alternate screen, a hidden cursor, an inverse
/// caret, the whole box repainted after `think` seconds per key.
fn agent_script(think: &str, sync: bool) -> String {
    let (on, off) = if sync { ("\\e[?2026h", "\\e[?2026l") } else { ("", "") };
    format!(
        r#"stty raw -echo; printf '\e[?1049h\e[?25l\e]7501;state=idle\a'; t=""
draw() {{ printf '{on}\e[20;1H\e[2K> %s\e[7m \e[27m\e[20;%dH{off}' "$t" $(( ${{#t}} + 3 )); }}
draw
while IFS= read -rsn1 c; do
  read -t {think} <> <(:)
  case "$c" in $'\x03') exit ;; $'\x7f') t=${{t%?}} ;; *) t+="$c" ;; esac
  draw
done"#
    )
}

struct Row {
    name: &'static str,
    ack: Vec<Duration>,
    echo: Vec<Duration>,
}

fn pct(v: &[Duration], p: usize) -> u128 {
    let mut v = v.to_vec();
    v.sort();
    v[((v.len() - 1) * p) / 100].as_millis()
}

fn measure(client: &Client, name: &'static str, argv: Vec<String>, ready: &str, whole_text: bool) -> Row {
    let address = client
        .create_terminal(NewTerminal { argv, cwd: Some("/".into()), cols: 80, rows: 24, space: None, tab: None, on: None })
        .unwrap();
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    screen.until(&att, ready, Duration::from_secs(20));
    let mut sent: Vec<(u64, Instant)> = Vec::new();
    let mut ack: Vec<Option<Duration>> = vec![None; KEYS.len()];
    let mut echo: Vec<Option<Duration>> = vec![None; KEYS.len()];
    let mut out = String::new();
    let start = Instant::now();
    let deadline = start + GAP * KEYS.len() as u32 + Duration::from_secs(15);
    let mut next = 0;
    while Instant::now() < deadline && (echo.iter().any(Option::is_none) || ack.iter().any(Option::is_none)) {
        if next < KEYS.len() && Instant::now() >= start + GAP * next as u32 {
            let seq = att.send_input(&KEYS.as_bytes()[next..next + 1]).unwrap();
            sent.push((seq, Instant::now()));
            next += 1;
        }
        let wait = if next < KEYS.len() { (start + GAP * next as u32).saturating_duration_since(Instant::now()) } else { Duration::from_millis(50) };
        let Some(e) = att.recv_timeout(wait.max(Duration::from_millis(1))) else { continue };
        let now = Instant::now();
        match e {
            TermEvent::PtyState { ack_seq, .. } => {
                for (i, (seq, at)) in sent.iter().enumerate() {
                    if *seq <= ack_seq {
                        ack[i].get_or_insert(now - *at);
                    }
                }
            }
            TermEvent::Output(b) => {
                out.push_str(&String::from_utf8_lossy(&b));
                for (i, (_, at)) in sent.iter().enumerate() {
                    // The program drew the key: the box with the text up to it, or bash's echo.
                    let drawn = if whole_text { out.contains(&format!("> {}", &KEYS[..=i])) } else { out.matches(&KEYS[i..=i]).count() >= KEYS[..=i].matches(&KEYS[i..=i]).count() };
                    if drawn {
                        echo[i].get_or_insert(now - *at);
                    }
                }
            }
            _ => {}
        }
    }
    let _ = att.send_input(b"\x03");
    Row {
        name,
        ack: ack.into_iter().map(|d| d.expect("every key acknowledged")).collect(),
        echo: echo.into_iter().map(|d| d.expect("every key echoed")).collect(),
    }
}

#[test]
#[ignore = "a measurement: run it on a slowed loopback (see the file's documentation)"]
fn keystroke_latency_over_a_real_core() {
    let core = Core::start();
    let client = Client::connect(core.host(), quick());
    let features = connected(&client);
    assert!(features.regina_echo && features.key_datagrams, "{features:?}");
    let sh = |s: String| vec!["bash".to_string(), "--norc".into(), "--noprofile".into(), "-c".into(), s];
    let rows = [
        measure(&client, "bash", sh("PS1='$ ' exec bash --norc --noprofile -i".into()), "$ ", false),
        measure(&client, "claude-like", sh(agent_script("0.015", true)), "> ", true),
        measure(&client, "agy-like", sh(agent_script("0.3", false)), "> ", true),
    ];
    let label = std::env::var("REGINA_LATENCY_LABEL").unwrap_or_default();
    println!("| program {label} | key to ACK p50/p95 (ms) | key to echo p50/p95/max (ms) |");
    println!("|---|---|---|");
    for r in &rows {
        println!("| {} | {}/{} | {}/{}/{} |", r.name, pct(&r.ack, 50), pct(&r.ack, 95), pct(&r.echo, 50), pct(&r.echo, 95), pct(&r.echo, 100));
    }
}
