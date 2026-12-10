//! Typing at an agent's prompt never freezes: every key typed (characters and the editing keys
//! the client executes) is painted by the client in the very next frame it gives the app, from
//! its own copy of the line, whatever the link and the program do meanwhile. The program's
//! frames only reconcile that line afterwards; they never take typed text off the screen.
//!
//! A long sentence (it wraps over three rows of a phone-wide terminal) is typed at a realistic
//! speed into a Claude-like prompt (alternate screen, hidden cursor, an inverse caret, synchronized
//! output, its box anchored at the bottom of the screen, so it moves up a row when the input
//! wraps) over a simulated link that delays, stalls with a redraw left open, reorders and repeats
//! ACKs, carries large frames, late and repeated (stale) echoes and terminal queries, to a program
//! that takes 15 ms or 300 ms per key, with a selection made part way. After every key the next
//! frame must show everything typed so far, and no frame after it may ever show less (the text
//! never visibly goes back). The PTY gets every key, unchanged and in order.

use std::time::{Duration, Instant};

use regina_frame::Frame;
use regina_frame::frame::modes;
use regina_frame::msg::{KeyAction, Msg, SelectUnit};
use regina_terminal::{RecordingLink, Sent, Settings, StreamEvent, TerminalSession};

type S = TerminalSession<RecordingLink>;

const COLS: u16 = 50;
const ROWS: u16 = 24;
/// The program's own wrap width (its box is narrower than the line the client reads).
const WIDTH: usize = COLS as usize - 4;
/// What the PTY reads in raw mode.
const RAW: u8 = 0;

/// The text typed, with a typo fixed on the way (`smae`, four Backspaces, `same`).
fn keys() -> Vec<Vec<u8>> {
    let mut k: Vec<Vec<u8>> = "please refactor the parser so every token keeps the ".chars().map(|c| c.to_string().into_bytes()).collect();
    k.extend("smae".chars().map(|c| c.to_string().into_bytes()));
    k.extend(std::iter::repeat_n(b"\x7f".to_vec(), 4));
    k.extend("same span, then run the whole test suite and fix whatever breaks".chars().map(|c| c.to_string().into_bytes()));
    k
}

/// The program's input box, word-wrapped at [`WIDTH`] as Ink and ratatui programs wrap theirs.
fn wrap(text: &[char]) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut i = 0;
    while i < text.len() {
        let space = text[i] == ' ';
        let mut j = i;
        while j < text.len() && (text[j] == ' ') == space {
            j += 1;
        }
        let run: String = text[i..j].iter().collect();
        let row = rows.last_mut().unwrap();
        let used = row.chars().count();
        if space {
            if used + run.len() <= WIDTH {
                row.push_str(&run);
            } else {
                rows.push(String::new());
            }
        } else if used + run.len() <= WIDTH {
            row.push_str(&run);
        } else if run.len() <= WIDTH {
            rows.push(run);
        } else {
            for c in run.chars() {
                if rows.last().unwrap().chars().count() == WIDTH {
                    rows.push(String::new());
                }
                rows.last_mut().unwrap().push(c);
            }
        }
        i = j;
    }
    rows
}

/// A Claude-like program: a transcript above, a rule, the input box (`❯ ` and the text, wrapped),
/// a rule and a status line at the bottom of the screen.
#[derive(Clone, Default)]
struct Agent {
    text: Vec<char>,
    transcript: usize,
}

impl Agent {
    fn start() -> Vec<u8> {
        b"\x1b[?1049h\x1b[?1003h\x1b[?1006h\x1b[?25l\x1b]0;\xe2\x9c\xb3 Claude Code\x07".to_vec()
    }

    fn key(&mut self, k: &[u8]) {
        if k == b"\x7f" {
            self.text.pop();
        } else {
            self.text.extend(std::str::from_utf8(k).unwrap().chars());
        }
    }

    /// One repaint, synchronized. `big`: the transcript grew by a screenful of output in the same
    /// frame (a large frame: a tool's output streaming above the prompt).
    fn paint(&mut self, big: bool) -> Vec<u8> {
        let mut out = b"\x1b[?2026h".to_vec();
        let rows = wrap(&self.text);
        let n = rows.len();
        let below = ROWS as usize - 2;
        let first = below - n;
        let above = first - 1;
        if big {
            out.extend(format!("\x1b[1;{above}r\x1b[{above};1H").bytes());
            for i in 0..600 {
                out.extend(format!("\r\n  \u{23fa} output line {} {}", self.transcript + i, "x".repeat(60)).bytes());
            }
            out.extend(b"\x1b[r");
            self.transcript += 600;
        }
        for r in 0..above {
            out.extend(format!("\x1b[{};1H\x1b[2K  transcript {}", r + 1, self.transcript + r).bytes());
        }
        out.extend(format!("\x1b[{};1H\x1b[2K{}", above + 1, "\u{2500}".repeat(COLS as usize)).bytes());
        for (i, row) in rows.iter().enumerate() {
            let lead = if i == 0 { "\u{276f} " } else { "  " };
            out.extend(format!("\x1b[{};1H\x1b[2K{lead}{row}", first + i + 1).bytes());
            if i == n - 1 {
                out.extend(b"\x1b[7m \x1b[27m");
            }
        }
        out.extend(format!("\x1b[{};1H\x1b[2K{}", below + 1, "\u{2500}".repeat(COLS as usize)).bytes());
        out.extend(format!("\x1b[{};1H\x1b[2K? for shortcuts", below + 2).bytes());
        let caret = (2 + rows[n - 1].chars().count(), first + n - 1);
        out.extend(format!("\x1b[{};{}H\x1b[?2026l", caret.1 + 1, caret.0 + 1).bytes());
        out
    }
}

/// How the link and the program behave.
#[derive(Clone, Copy, Debug, Default)]
struct Net {
    rtt_ms: u64,
    think_ms: u64,
    /// Nothing arrives from `.0` ms for `.1` ms (a redraw left open just before), then all of it at once.
    stall: Option<(u64, u64)>,
    /// Every third ACK arrives after the next two (reordered), and every ACK twice.
    reorder: bool,
    /// Every frame carries a screenful of transcript output.
    big: bool,
    /// Every eighth frame arrives a second time a second later (a late, stale echo).
    late: bool,
    /// The program asks for the cursor position and the background colour every tenth frame.
    queries: bool,
    /// The person selects a word of the transcript after the 30th key.
    select: bool,
}

#[derive(Debug)]
enum Ev {
    Key(usize),
    Ack(u64),
    Out(Vec<u8>),
    Select,
}

fn row_text(f: &Frame, row: u16) -> String {
    (0..f.cols).map(|c| f.cell(c, row).map(|x| if x.text.is_empty() { " ".to_string() } else { x.text.clone() }).unwrap_or_default()).collect::<String>().trim_end().to_string()
}

/// The input the frame shows: the last row starting with the prompt mark and the rows that go
/// on from it, with every blank taken out (the client and the program may wrap it differently).
fn shown(f: &Frame) -> String {
    let rows: Vec<String> = (0..f.rows).map(|r| row_text(f, r)).collect();
    let Some(p) = rows.iter().rposition(|r| r.starts_with("\u{276f} ")) else { return String::from("<no prompt>") };
    let mut s: String = rows[p].chars().skip(2).collect();
    for r in &rows[p + 1..] {
        if !r.starts_with("  ") || r.trim().is_empty() {
            break;
        }
        s.push_str(r);
    }
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn press(s: &mut S, k: &[u8], now: Instant) {
    if k == b"\x7f" {
        s.key("Backspace", "Backspace", 0, KeyAction::Down, now);
    } else {
        s.text(std::str::from_utf8(k).unwrap(), now);
    }
}

/// Types the sentence over `net`, checking every frame. Returns the frames that showed less
/// than was typed (empty when typing never froze), and the frames checked.
fn type_over(net: Net) -> (Vec<String>, usize) {
    let mut s: S = TerminalSession::new(COLS, ROWS, RecordingLink::new(true), Settings::default()).unwrap();
    let t0 = Instant::now();
    let mut agent = Agent::default();
    s.ingest(StreamEvent::Data(Agent::start()), t0);
    s.ingest(StreamEvent::Data(agent.paint(false)), t0);
    // The first key of the attachment (a focus report) brings the first ACK, and with it the mode.
    s.send_bytes(b"\x1b[I", t0);
    s.ingest(StreamEvent::PtyState { flags: RAW, ack_seq: 1 }, t0);
    s.link_mut().take();
    // A typing trace records any freeze (docs/typing-trace.md): there must be none.
    let dir = std::env::temp_dir().join(format!("regina-freeze-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&dir);
    s.start_trace(&dir, regina_terminal::trace::TraceOptions { label: "freeze".into(), text: false }, t0).unwrap();
    let keys = keys();
    let gap = 70u64;
    let half = net.rtt_ms / 2;
    let stalled = |at: u64| match net.stall {
        Some((from, len)) if at >= from && at < from + len => from + len,
        _ => at,
    };
    // (ms, order, event): what reaches the client when.
    let mut evs: Vec<(u64, usize, Ev)> = Vec::new();
    let mut busy = 0u64;
    let mut frames = 0;
    let mut program = agent.clone();
    for (i, k) in keys.iter().enumerate() {
        let typed = i as u64 * gap;
        evs.push((typed, evs.len(), Ev::Key(i)));
        // The key reaches the PTY (its ACK goes back), the program takes it and repaints.
        let at_pty = stalled(typed + half);
        let seq = i as u64 + 2;
        let ack_at = stalled(at_pty + half) + if net.reorder && i % 3 == 0 { 2 * gap } else { 0 };
        evs.push((ack_at, evs.len(), Ev::Ack(seq)));
        if net.reorder {
            evs.push((ack_at + 1, evs.len(), Ev::Ack(seq)));
        }
        busy = busy.max(at_pty) + net.think_ms;
        program.key(k);
        frames += 1;
        let mut frame = Vec::new();
        if net.queries && frames % 10 == 0 {
            frame.extend(b"\x1b[6n\x1b]11;?\x07");
        }
        frame.extend(program.paint(net.big));
        let out_at = stalled(busy + half);
        if net.late && frames % 8 == 0 {
            evs.push((out_at + 1000, evs.len(), Ev::Out(frame.clone())));
        }
        evs.push((out_at, evs.len(), Ev::Out(frame)));
        if net.select && i == 30 {
            evs.push((typed + 1, evs.len(), Ev::Select));
        }
    }
    // The program's spinner repaints its current state once more after everything (a late, stale
    // frame is not the last word on the screen).
    let last = evs.iter().map(|e| e.0).max().unwrap_or(0) + 500;
    evs.push((last, evs.len(), Ev::Out(program.paint(false))));
    if let Some((from, len)) = net.stall {
        // A spinner opened a synchronized redraw just before the line stalled; it ends with the stall.
        evs.push((from.saturating_sub(1), evs.len(), Ev::Out(b"\x1b[?2026h\x1b[2;1H\x1b[2K  thinking".to_vec())));
        evs.push((from + len, 0, Ev::Out(b"\x1b[?2026l".to_vec())));
    }
    evs.sort_by_key(|e| (e.0, e.1));
    let mut typed: Vec<char> = Vec::new();
    let mut fails = Vec::new();
    let mut checked = 0;
    let strip = |t: &[char]| t.iter().filter(|c| !c.is_whitespace()).collect::<String>();
    for (ms, _, ev) in evs {
        let now = t0 + Duration::from_millis(ms);
        let what = format!("{ev:?}").chars().take(40).collect::<String>();
        match ev {
            Ev::Key(i) => {
                press(&mut s, &keys[i], now);
                if keys[i] == b"\x7f" {
                    typed.pop();
                } else {
                    typed.extend(std::str::from_utf8(&keys[i]).unwrap().chars());
                }
                // The very next frame the app is given, before any tick.
                let f = s.frame();
                checked += 1;
                if shown(&f) != strip(&typed) {
                    fails.push(format!("{ms} ms, key {i} ({:?}): shows {:?}, typed {:?}", String::from_utf8_lossy(&keys[i]), shown(&f), strip(&typed)));
                }
                continue;
            }
            Ev::Ack(seq) => {
                s.ingest(StreamEvent::PtyState { flags: RAW, ack_seq: seq }, now);
            }
            Ev::Out(bytes) => {
                s.ingest(StreamEvent::Data(bytes), now);
            }
            Ev::Select => {
                s.msg(&Msg::SelectStart { col: 4, row: 2, unit: SelectUnit::Word }, now);
                s.msg(&Msg::SelectDone, now);
            }
        };
        s.tick(now);
        let f = s.frame();
        checked += 1;
        if shown(&f) != strip(&typed) {
            fails.push(format!("{ms} ms, after {what}: shows {:?}, typed {:?}", shown(&f), strip(&typed)));
        }
    }
    // Everything delivered and the person stopped: the program's own screen, the same text.
    let end = t0 + Duration::from_secs(60);
    s.tick(end);
    let f = s.frame();
    assert_eq!(f.modes & modes::PREDICTING, 0, "{net:?}: nothing drawn early once the program shows it all");
    assert_eq!(shown(&f), strip(&typed), "{net:?}: the program's line at the end");
    // The PTY got every key, as typed, in order (automatic replies apart).
    let sent: Vec<u8> = s.link().sent.iter().filter_map(|x| if let Sent::Input(_, b) = x { Some(b.clone()) } else { None }).flatten().collect();
    assert_eq!(sent, keys.concat(), "{net:?}: every key forwarded unchanged and in order");
    let seqs: Vec<u64> = s.link().sent.iter().filter_map(|x| if let Sent::Input(q, _) = x { Some(*q) } else { None }).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{net:?}: sequenced in order: {seqs:?}");
    let report = std::fs::read_to_string(s.stop_trace(end, "test").unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(report.contains(&format!("keys: {} ({} drawn at once)", keys.len(), keys.len())), "{net:?}: {report}");
    // (The paint half of the measure is wall time here, where the keys' times are simulated.)
    assert!(report.contains(" (0 keys not drawn mid-line"), "{net:?}: {report}");
    (fails, checked)
}

fn check(name: &str, net: Net) {
    let (fails, checked) = type_over(net);
    assert!(checked > keys().len(), "{name}: frames were checked");
    assert!(fails.is_empty(), "{name} {net:?}: typing froze or went back in {} of {checked} frames:\n{}", fails.len(), fails.join("\n"));
}

#[test]
fn every_key_is_painted_in_the_next_frame_over_a_steady_link() {
    check("steady", Net { rtt_ms: 80, think_ms: 15, ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_to_a_slow_agent() {
    // 300 ms a key while keys come every 70 ms: the program ends tens of seconds behind.
    check("slow agent", Net { rtt_ms: 150, think_ms: 300, ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_while_the_link_stalls_with_a_redraw_open() {
    check("stall", Net { rtt_ms: 80, think_ms: 15, stall: Some((1500, 2500)), ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_with_reordered_acks_large_frames_and_late_echoes() {
    check("reorder", Net { rtt_ms: 120, think_ms: 40, reorder: true, ..Net::default() });
    check("large frames", Net { rtt_ms: 80, think_ms: 15, big: true, ..Net::default() });
    check("late echoes", Net { rtt_ms: 80, think_ms: 15, late: true, ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_while_the_program_queries_the_terminal() {
    check("queries", Net { rtt_ms: 80, think_ms: 15, queries: true, ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_while_text_is_selected() {
    check("selection", Net { rtt_ms: 80, think_ms: 15, select: true, ..Net::default() });
}

#[test]
fn every_key_is_painted_in_the_next_frame_with_everything_at_once() {
    check("all", Net { rtt_ms: 150, think_ms: 120, stall: Some((2000, 2000)), reorder: true, big: true, late: true, queries: true, select: true });
}
