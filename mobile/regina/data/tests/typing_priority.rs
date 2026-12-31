//! Typing comes first (docs/instant-typing.md): a key typed while the server streams heavy output is
//! painted and handed to the view within one frame, and the view keeps getting frames.
//!
//! The app's data source answers every source on one thread, the one that also draws typing (a key's
//! answer is the frame with the key in it). This drives the data source itself, `Regina::answer`, as
//! the view does: a frame asked every vsync (16.7 ms), a long sentence typed at 14 keys a second into a
//! Claude-like prompt, while the connection delivers an agent's full-screen synchronized repaint every
//! 5 ms (URLs in its lines, a screenful of output every 40th), a deferred history of 5000 lines, the
//! core saying the grid size again and once changing it, and the find bar open on a query that
//! matches the output.
//!
//! The two threads are simulated, deterministically: the test runs every answer and every unit of the
//! server's sync work itself, in the order the two threads would, and weighs each by the work it did
//! (frames made from the grid, bytes parsed, history read and rebuilt, rows searched; the session
//! counts them) at a mid phone's speed, about four times this machine's (the numbers in
//! docs/instant-typing.md). The sync work holds the sessions' lock while it applies a unit (an answer
//! that comes meanwhile waits for it) and lets an answer that waits go first. No wall clock decides
//! anything: the result is the same on a loaded machine.
//!
//! It asserts that every key is presented (its answer handed to the view, the key drawn in it) within
//! one frame of being typed, that the view is never left without a frame for more than two vsyncs,
//! that no answer applied any of the server's output, that the sync work keeps up, and that once
//! everything is in the screen shows the agent's own line, the PTY got every key unchanged and in
//! order, and find counts the matches.
//!
//! Up to 0.1.47 the output was parsed inside the answers (a key's frame waited for everything that
//! came with it): there, keys waited hundreds of milliseconds and the view went seconds without a frame.

use std::sync::{Arc, Mutex};

use exact_data_seam::{Answer, DataSource, Store, Value};
use regina_app::backend::TermStream;
use regina_data::{Regina, terminal_set_clock, terminal_sync as sync, terminal_work};
use regina_terminal::regina_frame::Frame;
use regina_terminal::regina_frame::frame::modes;
use regina_terminal::{Link, LinkDown, Work};

const KEY: &str = "stress~1";
const COLS: u16 = 50;
const ROWS: u16 = 40;
/// The grid the core changes to part way.
const ROWS_AFTER: u16 = 38;
const TICK: f64 = 1000.0 / 60.0;

// The phone's costs, in milliseconds: about four times what this machine measured in release
// (docs/instant-typing.md, "Typing comes first").
/// Making a frame from the whole grid (drawn, or kept for a synchronized redraw), with its encoding.
const FRAME_MS: f64 = 3.0;
/// Parsing one byte of output (and writing one into a terminal rebuilt with history).
const BYTE_MS: f64 = 0.000_04;
/// Reading one byte of scrollback out to put history in above it.
const READ_BYTE_MS: f64 = 0.000_02;
/// Searching one row.
const ROW_MS: f64 = 0.02;
/// Any answer's own overhead (arguments, the record, the clock).
const ANSWER_MS: f64 = 0.2;

fn cost(w: Work) -> f64 {
    w.frames as f64 * FRAME_MS
        + w.bytes as f64 * BYTE_MS
        + w.history_read as f64 * READ_BYTE_MS
        + w.history_built as f64 * BYTE_MS
        + w.find_rows as f64 * ROW_MS
}

fn diff(a: Work, b: Work) -> Work {
    Work {
        frames: b.frames - a.frames,
        bytes: b.bytes - a.bytes,
        history_read: b.history_read - a.history_read,
        history_built: b.history_built - a.history_built,
        find_rows: b.find_rows - a.find_rows,
    }
}

/// The connection: what is typed, in order.
#[derive(Clone, Default)]
struct Wire {
    sent: Arc<Mutex<Vec<u8>>>,
    seq: Arc<Mutex<u64>>,
}

impl Link for Wire {
    fn supports_echo(&self) -> bool {
        true
    }
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        self.sent.lock().unwrap().extend_from_slice(bytes);
        let mut seq = self.seq.lock().unwrap();
        *seq += 1;
        Ok(*seq)
    }
    fn send_automatic(&mut self, _bytes: &[u8]) {}
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn focus(&mut self, _focused: bool) {}
}

/// The sentence (it wraps over three rows), with a typo fixed on the way.
fn keys() -> Vec<char> {
    let mut k: Vec<char> = "please refactor the parser so every token keeps the smae".chars().collect();
    k.extend(std::iter::repeat_n('\u{8}', 4));
    k.extend("same span, then run the whole test suite and fix whatever breaks".chars());
    k
}

/// A Claude-like program drawing inline (the main screen, so its output scrolls into the scrollback):
/// its output above, then its input box at the bottom of the screen (a rule, `❯ ` and the text wrapped,
/// a rule, a status line), redrawn in one synchronized update each time.
struct Agent {
    text: Vec<char>,
    lines: usize,
    rows: u16,
    /// Rows the box took when last drawn.
    box_rows: usize,
}

const WIDTH: usize = COLS as usize - 4;

impl Agent {
    fn new() -> Agent {
        Agent { text: Vec::new(), lines: 0, rows: ROWS, box_rows: 0 }
    }

    fn wrap(&self) -> Vec<String> {
        let mut rows = vec![String::new()];
        for word in self.text.iter().collect::<String>().split_inclusive(' ') {
            let used = rows.last().unwrap().chars().count();
            if used + word.trim_end().chars().count() > WIDTH && used > 0 {
                rows.push(String::new());
            }
            rows.last_mut().unwrap().push_str(word);
        }
        rows
    }

    fn start(&mut self) -> Vec<u8> {
        let mut out = b"\x1b[?25l\x1b]0;\xe2\x9c\xb3 Claude Code\x07".to_vec();
        for i in 0..self.rows {
            out.extend(format!("  welcome line {i}\r\n").bytes());
        }
        out.extend(self.paint(0, false));
        out
    }

    /// One repaint: `new` lines of output above the box (a screenful when `big`).
    fn paint(&mut self, new: usize, big: bool) -> Vec<u8> {
        let mut out = b"\x1b[?2026h".to_vec();
        if self.box_rows > 0 {
            out.extend(format!("\x1b[{};1H\x1b[J", self.rows as usize - self.box_rows + 1).bytes());
        }
        let n = if big { 600 } else { new };
        for _ in 0..n {
            self.lines += 1;
            let i = self.lines;
            out.extend(format!("  \u{23fa} output {i}: fetched https://example.com/build/{i}/log ok\r\n").bytes());
        }
        let rows = self.wrap();
        let box_rows = rows.len() + 3;
        for _ in box_rows..self.box_rows {
            out.extend(b"\r\n");
        }
        let rule = "\u{2500}".repeat(COLS as usize);
        out.extend(rule.as_bytes());
        for (i, row) in rows.iter().enumerate() {
            let lead = if i == 0 { "\u{276f} " } else { "  " };
            out.extend(format!("\r\n{lead}{row}").bytes());
            if i == rows.len() - 1 {
                out.extend(b"\x1b[7m \x1b[27m");
            }
        }
        out.extend(format!("\r\n{rule}\r\n? for shortcuts").bytes());
        let caret_row = self.rows as usize - 2;
        let caret_col = 2 + rows.last().unwrap().chars().count();
        out.extend(format!("\x1b[{caret_row};{}H\x1b[?2026l", caret_col + 1).bytes());
        self.box_rows = box_rows;
        out
    }

    fn key(&mut self, c: char) {
        if c == '\u{8}' {
            self.text.pop();
        } else {
            self.text.push(c);
        }
    }
}

fn row_text(f: &Frame, row: u16) -> String {
    (0..f.cols).map(|c| f.cell(c, row).map(|x| if x.text.is_empty() { " ".to_string() } else { x.text.clone() }).unwrap_or_default()).collect::<String>().trim_end().to_string()
}

/// The input the frame shows (the last row starting with the prompt mark and the rows that go on from
/// it), blanks taken out (the client and the program may wrap it differently).
fn shown(f: &Frame) -> String {
    let rows: Vec<String> = (0..f.rows).map(|r| row_text(f, r)).collect();
    let Some(p) = rows.iter().rposition(|r| r.starts_with("\u{276f} ")) else { return "<no prompt>".into() };
    let mut s: String = rows[p].chars().skip(2).collect();
    for r in &rows[p + 1..] {
        if !r.starts_with("  ") || r.trim().is_empty() {
            break;
        }
        s.push_str(r);
    }
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn frame_of(v: &Value) -> Frame {
    let Value::Record(fields) = v else { panic!("a TermFrame record: {v:?}") };
    Frame::decode(fields.as_slice()[0].as_str().expect("the frame")).expect("a frame")
}

/// What reaches the client when, from the core.
enum Net {
    Out(Vec<u8>),
    Ack(u64),
    Stream(TermStream),
}

/// What the view asks for, besides a frame every vsync.
enum Ask {
    Key(usize),
    Message(&'static str),
    /// Bytes sent as they are (a key binding's): the attachment's first input, whose ACK tells the PTY's mode.
    Send(&'static str),
}

struct Run {
    /// Key to presented, per key (simulated ms).
    latency: Vec<f64>,
    /// The longest the view went without an answer (simulated ms), while typing.
    gap: f64,
    /// Server output applied inside an answer (bytes, frames kept for a redraw, history bytes, rows searched).
    on_main: Work,
    /// Keys whose answer did not show everything typed so far.
    not_shown: Vec<String>,
    /// From the last delivery to everything applied (simulated ms).
    drain: f64,
    /// The longest a unit of sync work held the sessions' lock (simulated ms).
    longest_unit: f64,
}

fn ask(r: &mut Regina, store: &mut Store, source: &str, args: &[Value]) -> Value {
    match r.answer(store, source, args).unwrap() {
        Answer::Now(v) => v,
        _ => panic!("{source} answered later"),
    }
}

fn press(c: char) -> (String, String) {
    match c {
        ' ' => ("Space".into(), " ".into()),
        ',' => ("Comma".into(), ",".into()),
        '\u{8}' => ("Backspace".into(), "Backspace".into()),
        c => (format!("Key{}", c.to_ascii_uppercase()), c.to_string()),
    }
}

fn run(resize: bool) -> Run {
    sync::set_thread(false);
    // The sessions run on the simulated clock: key times, settle windows, the pause typing makes.
    let t0 = std::time::Instant::now();
    let at = |ms: f64| t0 + std::time::Duration::from_secs_f64(ms / 1000.0);
    terminal_set_clock(Some(at(0.0)));
    let mut r = Regina::default();
    let mut store = Store::new(r.grants(), Vec::new());
    let wire = Wire::default();
    regina_data::attach_terminal(KEY, COLS, ROWS, Box::new(wire.clone())).unwrap();
    let keys = keys();
    let mut agent = Agent::new();

    // What the core sends, and when (ms).
    let mut net: Vec<(f64, usize, Net)> = Vec::new();
    let push = |net: &mut Vec<(f64, usize, Net)>, at: f64, n: Net| {
        let i = net.len();
        net.push((at, i, n));
    };
    push(&mut net, 0.0, Net::Out(agent.start()));
    // The attachment's first input (a focus report) is acknowledged: the PTY reads raw, without echo.
    push(&mut net, 280.0, Net::Ack(1));
    let first_key = 500.0;
    let gap = 1000.0 / 14.0;
    let typing_end = first_key + keys.len() as f64 * gap;
    let stream_end = typing_end + 300.0;
    // The program: each key reaches it 40 ms after it is typed (its ACK comes back 40 ms later) and it
    // redraws its box 30 ms after that; meanwhile its output streams above, a repaint every 5 ms.
    let mut pty: Vec<(f64, usize)> = (0..keys.len()).map(|i| (first_key + i as f64 * gap + 40.0, i)).collect();
    pty.reverse();
    let mut t = 5.0;
    let mut n = 0;
    while t < stream_end {
        while pty.last().is_some_and(|(at, _)| *at + 30.0 <= t) {
            let (_, i) = pty.pop().unwrap();
            agent.key(keys[i]);
            push(&mut net, first_key + i as f64 * gap + 80.0, Net::Ack(i as u64 + 2));
        }
        if resize && t >= 4000.0 && agent.rows != ROWS_AFTER {
            // The core changes the grid (another viewer took the terminal); the program follows.
            push(&mut net, t, Net::Stream(TermStream::Resized { cols: COLS, rows: ROWS_AFTER }));
            agent.rows = ROWS_AFTER;
            agent.box_rows = 0;
            let mut clear = b"\x1b[H\x1b[2J".to_vec();
            clear.extend(agent.paint(ROWS_AFTER as usize, false));
            push(&mut net, t, Net::Out(clear));
        } else {
            n += 1;
            push(&mut net, t, Net::Out(agent.paint(2, n % 40 == 0)));
        }
        if n % 100 == 0 {
            // The core says the grid size again (nothing moved).
            push(&mut net, t, Net::Stream(TermStream::Resized { cols: COLS, rows: agent.rows }));
        }
        t += 5.0;
    }
    // A deferred history of 5000 lines, in chunks of 1000.
    push(&mut net, 1500.0, Net::Stream(TermStream::Ready { cols: COLS, rows: ROWS, lines: 5000 }));
    for c in 0..5 {
        let vt = (0..1000).map(|i| format!("  history {c}-{i}: output https://example.com/h/{i}")).collect::<Vec<_>>().join("\r\n");
        push(&mut net, 1550.0 + c as f64 * 50.0, Net::Stream(TermStream::History { lines: 1000, cols: COLS, vt: vt.into_bytes() }));
    }
    push(&mut net, 1800.0, Net::Stream(TermStream::HistoryEnd { lines: 5000 }));
    net.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let last_delivery = net.last().map_or(0.0, |n| n.0);
    let mut net = std::collections::VecDeque::from(net);

    // What the view asks for, besides a frame every vsync.
    let mut asks: Vec<(f64, Ask)> =
        vec![(200.0, Ask::Send("\x1b[I")), (300.0, Ask::Message("find-open")), (310.0, Ask::Message("find 00 output"))];
    for i in 0..keys.len() {
        asks.push((first_key + i as f64 * gap, Ask::Key(i)));
    }
    let mut asks = std::collections::VecDeque::from(asks);

    let base = 1_800_000_000_000.0;
    let (mut main_free, mut sync_free, mut queued_at) = (0.0f64, 0.0f64, f64::INFINITY);
    // The sessions' lock while the sync work holds it: [from, to).
    let mut held: (f64, f64) = (0.0, 0.0);
    let mut next_vsync = 0.0f64;
    let mut presented: Vec<f64> = Vec::new();
    let mut latency = vec![f64::NAN; keys.len()];
    let mut typed: Vec<char> = Vec::new();
    let mut not_shown = Vec::new();
    let mut on_main = Work::default();
    let mut longest_unit = 0.0f64;
    let mut resized_at = f64::INFINITY;
    let mut applied_all = f64::NAN;
    loop {
        // The next answer: a key or a message when due, else the next vsync's frame.
        let (ready, is_frame) = match asks.front() {
            Some((at, _)) if *at <= next_vsync.max(main_free) => (*at, false),
            _ => (next_vsync, true),
        };
        let main_start = ready.max(main_free);
        // The sync work takes the next unit once something is queued, the lock is free and no answer waits.
        let sync_start = if sync::pending() > 0 { sync_free.max(queued_at).max(main_free) } else { f64::INFINITY };
        if net.is_empty() && asks.is_empty() && sync::pending() == 0 {
            if applied_all.is_nan() {
                applied_all = main_free.max(sync_free);
            }
            break;
        }
        if sync_start < main_start {
            terminal_set_clock(Some(at(sync_start)));
            let before = terminal_work(KEY).unwrap_or_default();
            let unit = sync::step().expect("a unit");
            assert!(terminal_work(KEY).unwrap_or_default() == before || unit.events > 0, "work outside a unit");
            let locked = cost(unit.locked) + ANSWER_MS;
            let built = unit.built as f64 * BYTE_MS;
            assert!(unit.bytes <= sync::UNIT_BYTES + 64 * 1024, "a unit is bounded: {unit:?}");
            longest_unit = longest_unit.max(locked);
            held = (sync_start, sync_start + locked);
            sync_free = sync_start + locked + built;
            if sync::pending() == 0 {
                queued_at = f64::INFINITY;
            }
            continue;
        }
        // An answer: it waits for the unit holding the lock, if one does.
        let start = if main_start >= held.0 && main_start < held.1 { held.1 } else { main_start };
        while net.front().is_some_and(|n| n.0 <= start) {
            let (_, _, n) = net.pop_front().unwrap();
            let ev = match n {
                Net::Out(b) => TermStream::Output(b),
                Net::Ack(seq) => TermStream::PtyState { echo: false, icanon: false, ack_seq: seq },
                Net::Stream(s) => {
                    if matches!(s, TermStream::Resized { rows, .. } if rows != ROWS) && resized_at.is_infinite() {
                        resized_at = start;
                    }
                    s
                }
            };
            r.core_mut().push_stream(KEY, ev);
        }
        let now = Value::Number(base + start);
        terminal_set_clock(Some(at(start)));
        let before = terminal_work(KEY).unwrap_or_default();
        let (answer, key, user) = if is_frame {
            next_vsync = (start / TICK).floor() * TICK + TICK;
            (ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), now]), None, false)
        } else {
            let (_, what) = asks.pop_front().unwrap();
            match what {
                Ask::Key(i) => {
                    let (code, name) = press(keys[i]);
                    let f = Value::Bool(false);
                    (ask(&mut r, &mut store, "terminalKey", &[Value::str(KEY), Value::str(&code), Value::str(&name), f.clone(), f.clone(), f.clone(), f]), Some(i), false)
                }
                // The find bar's own query: searched at once, the person asked for it.
                Ask::Message(m) => (ask(&mut r, &mut store, "terminalMessage", &[Value::str(KEY), Value::str(m)]), None, true),
                Ask::Send(b) => (ask(&mut r, &mut store, "terminalSend", &[Value::str(KEY), Value::str(b)]), None, true),
            }
        };
        let work = diff(before, terminal_work(KEY).unwrap_or_default());
        // The answer's own frame is drawn here; anything else it did is the server's output applied.
        let own = if user { Work::default() } else { Work { frames: work.frames.saturating_sub(1), ..work } };
        on_main = Work {
            frames: on_main.frames + own.frames,
            bytes: on_main.bytes + own.bytes,
            history_read: on_main.history_read + own.history_read,
            history_built: on_main.history_built + own.history_built,
            find_rows: on_main.find_rows + own.find_rows,
        };
        let end = start + ANSWER_MS + cost(work);
        main_free = end;
        if sync::pending() > 0 && queued_at.is_infinite() {
            queued_at = end;
        }
        if (first_key..=typing_end + 100.0).contains(&end) {
            presented.push(end);
        }
        if let Some(i) = key {
            let c = keys[i];
            if c == '\u{8}' {
                typed.pop();
            } else {
                typed.push(c);
            }
            let typed_at = first_key + i as f64 * gap;
            latency[i] = end - typed_at;
            let want: String = typed.iter().filter(|c| !c.is_whitespace()).collect();
            let got = shown(&frame_of(&answer));
            // A resize takes what was drawn early off the screen, and what is drawn after it is the
            // prediction's own business (docs/instant-typing.md): only the time is asserted after one.
            if got != want && typed_at < resized_at {
                not_shown.push(format!("key {i} at {typed_at:.0} ms: shows {got:?}, typed {want:?}"));
            }
        }
        if net.is_empty() && asks.is_empty() && sync::pending() == 0 && applied_all.is_nan() {
            applied_all = end.max(sync_free);
        }
    }
    let gap = presented.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
    // Typing paused: the work that waits for that (history put in above the scrollback, find's
    // rescans) runs, off the drawing thread.
    let paused = applied_all + 60_000.0;
    terminal_set_clock(Some(at(paused)));
    while sync::idle_step(at(paused)).0.iter().any(|u| u.span == "history") {}
    assert_eq!(sync::pending(), 0);
    // Everything is in: the program's own line, every key sent unchanged and in order, and find, once
    // typing paused, counts the output it matches.
    // The person stopped a minute ago: whatever the client drew early has settled to the program's line.
    let end = ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), Value::Number(base + paused)]);
    let want: String = agent.text.iter().filter(|c| !c.is_whitespace()).collect();
    let ef = frame_of(&end);
    assert_eq!(shown(&ef), want, "the program's line at the end");
    assert_eq!(ef.modes & modes::HISTORY_LOADING, 0, "the history is in");
    let sent = String::from_utf8(wire.sent.lock().unwrap().clone()).unwrap();
    let expected: String = "\x1b[I".chars().chain(keys.iter().map(|&c| if c == '\u{8}' { '\x7f' } else { c })).collect();
    assert_eq!(sent, expected, "every key forwarded unchanged and in order");
    let v = ask(&mut r, &mut store, "terminalMessage", &[Value::str(KEY), Value::str("find-next")]);
    let Value::Record(fields) = &v else { panic!("a TermFrame record") };
    // TermFrame's findTotal (terminal.contract).
    let total = fields.as_slice()[19].as_number().unwrap_or_default();
    assert!(total > 100.0, "find counts the output's matches: {total}");
    regina_data::detach_terminal(KEY);
    terminal_set_clock(None);
    Run { latency, gap, on_main, not_shown, drain: applied_all - last_delivery, longest_unit }
}

/// The sessions and the sync work are the process's: one run at a time.
static TURN: Mutex<()> = Mutex::new(());

fn check(name: &str, resize: bool) {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let run = run(resize);
    let mut sorted = run.latency.clone();
    sorted.sort_by(f64::total_cmp);
    let pct = |p: usize| sorted[(sorted.len() - 1) * p / 100];
    eprintln!(
        "{name}: key to presented p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms; longest without a frame {:.1} ms ({:.1} vsyncs); \
         server output applied inside answers {:?}; longest sync unit holding the lock {:.1} ms; everything applied {:.0} ms after the last delivery",
        pct(50),
        pct(95),
        pct(100),
        run.gap,
        run.gap / TICK,
        run.on_main,
        run.longest_unit,
        run.drain
    );
    let late: Vec<String> =
        run.latency.iter().enumerate().filter(|(_, l)| **l > TICK).map(|(i, l)| format!("key {i}: {l:.1} ms")).collect();
    assert!(late.is_empty(), "{name}: keys presented later than one frame ({} of {}):\n{}", late.len(), run.latency.len(), late.join("\n"));
    assert!(run.gap <= 2.0 * TICK, "{name}: the view went {:.1} ms ({:.1} vsyncs) without a frame", run.gap, run.gap / TICK);
    assert_eq!(run.on_main, Work::default(), "{name}: no answer applies the server's output");
    assert!(run.not_shown.is_empty(), "{name}: keys not drawn in their own answer:\n{}", run.not_shown.join("\n"));
    assert!(run.longest_unit <= TICK / 2.0, "{name}: a unit of sync work holds the lock {:.1} ms", run.longest_unit);
    assert!(run.drain <= 250.0, "{name}: the sync work keeps up: everything applied {:.0} ms after the last delivery", run.drain);
}

/// Output streaming, a deferred history, the core saying the grid size again, the find bar open.
#[test]
fn a_key_typed_while_the_server_streams_heavy_output_is_presented_within_one_frame() {
    check("streaming", false);
}

/// The same, and the core changes the grid part way (the program redraws for it).
#[test]
fn a_key_typed_across_a_resize_while_the_server_streams_is_presented_within_one_frame() {
    check("resize", true);
}

/// Bytes of output in what the core sent.
fn output_len(ev: &TermStream) -> u64 {
    match ev {
        TermStream::Output(b) => b.len() as u64,
        _ => 0,
    }
}

/// The same with the two threads real (no simulated clock, no simulated costs): the app's own sync thread
/// applies the stream while this thread answers as the view does, a frame about every vsync and the
/// sentence typed at 14 keys a second, while the agent repaints its whole screen every 5 ms.
///
/// What it asserts does not depend on the machine's speed: an answer lets at most the unit running when
/// it came finish (more only when it ran longer than [`sync::MAX_DEFER`], one unit per that much), the
/// screen keeps up while typing goes on, and every byte of the stream is applied, once, in order: the
/// terminal took exactly the bytes the core sent and ends on the program's own line.
#[test]
fn with_the_real_sync_thread_an_answer_waits_for_one_unit_and_every_byte_is_applied_in_order() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    sync::set_thread(true);
    terminal_set_clock(None);
    let mut r = Regina::default();
    let mut store = Store::new(r.grants(), Vec::new());
    let wire = Wire::default();
    regina_data::attach_terminal(KEY, COLS, ROWS, Box::new(wire.clone())).unwrap();
    let start_work = terminal_work(KEY).unwrap_or_default();
    let keys = keys();
    let mut agent = Agent::new();
    let mut sent_bytes = 0u64;
    let mut send = |r: &mut Regina, ev: TermStream| {
        sent_bytes += output_len(&ev);
        r.core_mut().push_stream(KEY, ev);
    };
    send(&mut r, TermStream::Output(agent.start()));
    let start = std::time::Instant::now();
    let base = 1_800_000_000_000.0;
    let ms = |at: std::time::Instant| base + at.duration_since(start).as_secs_f64() * 1000.0;
    let (mut typed, mut painted) = (0usize, 0usize);
    let mut next_key = std::time::Duration::from_millis(100);
    let mut too_much = Vec::new();
    let mut applied_at_keys = Vec::new();
    // A unit, and a chunk bigger than the rest (a screenful of output).
    let unit = (sync::UNIT_BYTES + 64 * 1024) as u64;
    while typed < keys.len() {
        let due = start.elapsed().as_millis() as usize / 5;
        while painted < due {
            painted += 1;
            send(&mut r, TermStream::Output(agent.paint(2, painted % 40 == 0)));
        }
        if start.elapsed() < next_key {
            ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), Value::Number(ms(std::time::Instant::now()))]);
            std::thread::sleep(std::time::Duration::from_millis(4));
            continue;
        }
        let (code, name) = press(keys[typed]);
        let f = Value::Bool(false);
        let before = terminal_work(KEY).unwrap_or_default();
        let t = std::time::Instant::now();
        ask(&mut r, &mut store, "terminalKey", &[Value::str(KEY), Value::str(&code), Value::str(&name), f.clone(), f.clone(), f.clone(), f]);
        let took = t.elapsed();
        let applied = diff(before, terminal_work(KEY).unwrap_or_default());
        // The unit running when the answer came, and one more for each MAX_DEFER it ran (the sync work's turn).
        let allowed = unit * (2 + (took.as_secs_f64() / sync::MAX_DEFER.as_secs_f64()) as u64);
        if applied.bytes > allowed {
            too_much.push(format!("key {typed}: {} bytes applied during an answer of {took:?}", applied.bytes));
        }
        applied_at_keys.push(terminal_work(KEY).unwrap_or_default().bytes);
        agent.key(keys[typed]);
        typed += 1;
        next_key += std::time::Duration::from_secs_f64(1.0 / 14.0);
    }
    // The program's last repaint, the whole line.
    send(&mut r, TermStream::Output(agent.paint(0, false)));
    ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), Value::Number(ms(std::time::Instant::now()))]);
    assert!(sync::wait_idle(std::time::Duration::from_secs(60)), "the sync thread applies everything");
    assert!(too_much.is_empty(), "answers waited for more than the unit running:\n{}", too_much.join("\n"));
    // The screen kept up while the keys came: output was applied between every pair of keys a second apart.
    let stalled: Vec<usize> = applied_at_keys.windows(15).enumerate().filter(|(_, w)| w[14] == w[0]).map(|(i, _)| i).collect();
    assert!(stalled.is_empty(), "no output applied for a second of typing, from keys {stalled:?}");
    let applied = diff(start_work, terminal_work(KEY).unwrap_or_default());
    assert_eq!(applied.bytes, sent_bytes, "every byte the core sent applied once");
    // Past the settle window: the program's own line.
    let end = ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), Value::Number(ms(std::time::Instant::now()) + 60_000.0)]);
    let want: String = agent.text.iter().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(shown(&frame_of(&end)), want, "the screen ends on the program's line");
    let sent = String::from_utf8(wire.sent.lock().unwrap().clone()).unwrap();
    let expected: String = keys.iter().map(|&c| if c == '\u{8}' { '\x7f' } else { c }).collect();
    assert!(sent.ends_with(&expected), "every key forwarded unchanged and in order: {sent:?}");
    regina_data::detach_terminal(KEY);
}

/// Answers coming back to back (a held key's repeat on a slow phone) delay the server's output and never
/// stop it: the sync work takes its turn at the lock at least every [`sync::MAX_DEFER`].
#[test]
fn answers_back_to_back_never_stop_the_screen_from_updating() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    sync::set_thread(true);
    terminal_set_clock(None);
    let mut r = Regina::default();
    let mut store = Store::new(r.grants(), Vec::new());
    regina_data::attach_terminal(KEY, COLS, ROWS, Box::new(Wire::default())).unwrap();
    let mut agent = Agent::new();
    r.core_mut().push_stream(KEY, TermStream::Output(agent.start()));
    for n in 0..2000 {
        r.core_mut().push_stream(KEY, TermStream::Output(agent.paint(2, n % 40 == 0)));
    }
    let before = terminal_work(KEY).unwrap_or_default();
    let start = std::time::Instant::now();
    let mut answers = 0;
    while start.elapsed() < std::time::Duration::from_secs(1) {
        ask(&mut r, &mut store, "terminalFrame", &[Value::str(KEY), Value::Number(1_800_000_000_000.0 + answers as f64)]);
        answers += 1;
    }
    let applied = diff(before, terminal_work(KEY).unwrap_or_default());
    eprintln!("back to back: {answers} answers in a second, {} bytes applied meanwhile", applied.bytes);
    // A unit at least every MAX_DEFER: 20 in the second; half of that, for a loaded machine.
    assert!(applied.bytes >= 10 * sync::UNIT_BYTES as u64, "the sync work was starved: {} bytes in a second", applied.bytes);
    assert!(sync::wait_idle(std::time::Duration::from_secs(60)));
    regina_data::detach_terminal(KEY);
}
