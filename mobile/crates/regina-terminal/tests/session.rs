//! A terminal session against recorded bash sessions and scripted streams:
//! what it sends, what it predicts and when it must not, and what the frame
//! shows.

use std::time::{Duration, Instant};

use regina_echo::recorded::{BASH, BASH_START, BASH2, BASH2_START, CLAUDE, CLAUDE_START, CODEX, CODEX_START, HIST, HIST_START, TAB, TAB_START};
use regina_echo::{FLAG_ECHO, FLAG_ICANON, PredictionMode};
use regina_frame::frame::modes;
use regina_frame::msg::{KeyAction, Msg, SelectUnit, mods};
use regina_frame::{Attrs, CursorShape, Frame, Rgb};
use regina_terminal::{CLEAR_HOLD, MAX_HOLD, RecordingLink, Sent, Settings, StreamEvent, TerminalSession};

/// What bash's line editor leaves the PTY in while it reads a line.
const RAW: u8 = 0;
const COOKED: u8 = FLAG_ECHO | FLAG_ICANON;
/// `sudo`'s password read: canonical, no echo.
const SECRET: u8 = FLAG_ICANON;

type S = TerminalSession<RecordingLink>;

fn session(cols: u16, rows: u16) -> S {
    let mut s = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
    s.link_mut().take();
    s
}

fn data(s: &mut S, bytes: &[u8], now: Instant) {
    s.ingest(StreamEvent::Data(bytes.to_vec()), now);
}

fn pty(s: &mut S, flags: u8, ack: u64, now: Instant) {
    s.ingest(StreamEvent::PtyState { flags, ack_seq: ack }, now);
}

/// Presses the key that sends `bytes`, as a person on the phone would:
/// characters through the soft keyboard, the rest as keys.
fn press(s: &mut S, bytes: &[u8], now: Instant) {
    let key = |s: &mut S, code: &str, m: u16| {
        s.key(code, code, m, KeyAction::Down, now);
    };
    match bytes {
        b"\r" => key(s, "Enter", 0),
        b"\x7f" => key(s, "Backspace", 0),
        b"\t" => key(s, "Tab", 0),
        b"\x1b[A" => key(s, "ArrowUp", 0),
        b"\x1b[B" => key(s, "ArrowDown", 0),
        b"\x1b[C" => key(s, "ArrowRight", 0),
        b"\x1b[D" => key(s, "ArrowLeft", 0),
        b"\x1b[H" => key(s, "Home", 0),
        b"\x1b[F" => key(s, "End", 0),
        b"\x1b[3~" => key(s, "Delete", 0),
        b"\x1b\x7f" => key(s, "Backspace", mods::ALT),
        [0x1b, c] if c.is_ascii_lowercase() => {
            s.key(&format!("Key{}", (*c as char).to_ascii_uppercase()), &(*c as char).to_string(), mods::ALT, KeyAction::Down, now);
        }
        [c] if (1..=26).contains(c) => {
            let l = (b'a' + c - 1) as char;
            s.key(&format!("Key{}", l.to_ascii_uppercase()), &l.to_string(), mods::CTRL, KeyAction::Down, now);
        }
        _ => {
            s.text(std::str::from_utf8(bytes).unwrap(), now);
        }
    }
}

/// The predicted cells a frame draws: (col, row, text).
fn predicted(f: &Frame) -> Vec<(u16, u16, String)> {
    let mut out = Vec::new();
    for r in 0..f.rows {
        for c in 0..f.cols {
            let cell = f.cell(c, r).unwrap();
            if cell.attrs.has(Attrs::PREDICTED) {
                out.push((c, r, cell.text.clone()));
            }
        }
    }
    out
}

/// Replays a recorded session through a TerminalSession: each key pressed as
/// the phone would press it must send exactly the recorded bytes; whatever
/// the frame predicts must be exactly what bash then drew. Returns which keys
/// were drawn before their echo.
fn replay(start: &[u8], steps: &[(&[u8], &[u8])], listing: impl Fn(&str) -> Option<serde_json::Value>) -> Vec<bool> {
    let mut s = session(80, 24);
    let now = Instant::now();
    data(&mut s, start, now);
    pty(&mut s, RAW, 0, now);
    s.link_mut().take();
    let mut shown = Vec::new();
    for (i, (key, out)) in steps.iter().enumerate() {
        let seq = i as u64 + 1;
        press(&mut s, key, now);
        let sent = s.link_mut().take();
        let mut input: Vec<u8> = Vec::new();
        for item in &sent {
            match item {
                Sent::Input(n, b) if *n > 0 => {
                    assert_eq!(*n, seq, "step {i}: sequence");
                    input.extend(b);
                }
                Sent::Listing(dir, generation) => {
                    let answer = listing(dir);
                    s.listing(dir.clone(), *generation, answer.as_ref());
                }
                other => panic!("step {i}: unexpected {other:?}"),
            }
        }
        assert_eq!(input, *key, "step {i}: the phone sends what the desktop recording did");
        let before = s.frame();
        let early = predicted(&before);
        let cursor = before.cursor.map(|c| (c.col, c.row));
        data(&mut s, out, now);
        pty(&mut s, RAW, seq, now);
        s.link_mut().take();
        let after = s.frame();
        if !early.is_empty() && *key != b"\r" {
            for (c, r, text) in &early {
                // A blank and a written space look the same (prediction_char reads both as a space).
                let blank = |t: &str| if t.is_empty() { " ".to_string() } else { t.to_string() };
                assert_eq!(blank(&after.cell(*c, *r).unwrap().text), blank(text), "step {i} key {key:?}: predicted {text:?} at {c},{r}");
            }
            assert_eq!(after.cursor.map(|c| (c.col, c.row)), cursor, "step {i} key {key:?}: cursor");
        }
        shown.push(!early.is_empty() || before.mode(modes::PREDICTING));
    }
    shown
}

fn no_listing(_: &str) -> Option<serde_json::Value> {
    None
}

/// Replays a recorded full-screen program (Claude Code, Codex) through a TerminalSession:
/// each key sent as recorded (also under the program's Kitty keyboard mode), the core's
/// ACK, then the program's reply chunk by chunk. Whatever the frame predicts (text, and
/// the caret: the cursor, or the program's own inverse cell) must be what the program
/// then drew. Returns which keys were drawn before their echo.
fn replay_tui(start: &[u8], steps: &[(&[u8], &[&[u8]])], mode: PredictionMode) -> Vec<bool> {
    let mut s = TerminalSession::new(80, 24, RecordingLink::new(true), Settings { prediction_mode: mode, ..Settings::default() }).unwrap();
    s.link_mut().take();
    let now = Instant::now();
    data(&mut s, start, now);
    pty(&mut s, RAW, 0, now);
    s.link_mut().take();
    let mut shown = Vec::new();
    for (i, (key, chunks)) in steps.iter().enumerate() {
        let seq = i as u64 + 1;
        press(&mut s, key, now);
        let input: Vec<u8> = s
            .link_mut()
            .take()
            .into_iter()
            .flat_map(|item| match item {
                Sent::Input(n, b) if n > 0 => {
                    assert_eq!(n, seq, "step {i}: sequence");
                    b
                }
                other => panic!("step {i}: unexpected {other:?}"),
            })
            .collect();
        assert_eq!(input, *key, "step {i}: sent as recorded");
        let before = s.frame();
        let early = predicted(&before);
        pty(&mut s, RAW, seq, now);
        for chunk in chunks.iter() {
            data(&mut s, chunk, now);
        }
        s.link_mut().take();
        let after = s.frame();
        assert!(predicted(&after).is_empty(), "step {i}: the echo confirmed everything");
        if !early.is_empty() {
            let blank = |t: &str| if t.is_empty() { " ".to_string() } else { t.to_string() };
            for (c, r, text) in &early {
                assert_eq!(blank(&after.cell(*c, *r).unwrap().text), blank(text), "step {i} key {key:?}: predicted {text:?} at {c},{r}");
            }
            match (before.cursor, after.cursor) {
                (Some(b), Some(a)) => assert_eq!((b.col, b.row), (a.col, a.row), "step {i}: cursor"),
                (None, None) => {
                    // The program's own caret: the cell right after the predicted text is drawn
                    // as the program then drew it (inverse), and the cell before it is not.
                    let r = early[0].1;
                    let (lo, hi) = (early.iter().map(|e| e.0).min().unwrap(), early.iter().map(|e| e.0).max().unwrap());
                    let carets: Vec<u16> = (lo.saturating_sub(1)..=hi + 1).filter(|&c| before.cell(c, r).unwrap().bg != before.bg).collect();
                    assert_eq!(carets.len(), 1, "step {i}: one caret drawn, at {carets:?}");
                    let caret = carets[0];
                    let (b, a) = (before.cell(caret, r).unwrap(), after.cell(caret, r).unwrap());
                    assert_eq!((b.fg, b.bg), (a.fg, a.bg), "step {i}: the caret at {caret},{r}");
                    assert_ne!(a.bg, after.bg, "step {i}: the program's caret is an inverse cell");
                }
                other => panic!("step {i}: cursor {other:?}"),
            }
        }
        shown.push(!early.is_empty());
    }
    shown
}

#[test]
fn recorded_claude_code_and_codex_prompts_predict_after_their_first_echoes() {
    // The conservative mode: the first key waits for the attachment's first ACK, the second proves the echo.
    let claude = replay_tui(CLAUDE_START, CLAUDE, PredictionMode::Conservative);
    assert!(!claude[0] && !claude[1] && claude[2..].iter().all(|s| *s), "{claude:?}");
    let codex = replay_tui(CODEX_START, CODEX, PredictionMode::Conservative);
    assert!(!codex[0] && !codex[1] && codex[2..].iter().all(|s| *s), "{codex:?}");
}

#[test]
fn recorded_claude_code_and_codex_prompts_draw_every_key_at_once_in_the_default_mode() {
    // Claude Code names itself in its title, Codex in its status report. Only the first key after
    // the attach waits: a raw PTY's attach PTY_STATE (0, 0) reads as unknown until an ACK.
    for (start, steps) in [(CLAUDE_START, CLAUDE), (CODEX_START, CODEX)] {
        let shown = replay_tui(start, steps, PredictionMode::default());
        assert!(!shown[0] && shown[1..].iter().all(|s| *s), "{shown:?}");
    }
}

#[test]
fn a_hidden_cursor_program_gets_a_predicted_caret_only_where_it_draws_one() {
    // Keys at "> " on row 10 of a program that hides the cursor; `caret` draws its own
    // inverse cell after the text (as Claude Code), or none at all.
    let typed = |caret: bool| {
        let mut s = session(80, 24);
        let now = Instant::now();
        let after = |col: u16| if caret { format!("\x1b[7m \x1b[27m\x1b[10;{col}H") } else { String::new() };
        data(&mut s, format!("\x1b[?1049h\x1b[?25l\x1b[10;1H> {}", after(3)).as_bytes(), now);
        pty(&mut s, RAW, 0, now);
        for (seq, k) in [(1u64, "a"), (2, "b")] {
            press(&mut s, k.as_bytes(), now);
            pty(&mut s, RAW, seq, now);
            data(&mut s, format!("{k}{}", after(seq as u16 + 3)).as_bytes(), now);
        }
        press(&mut s, b"c", now);
        pty(&mut s, RAW, 3, now);
        s.link_mut().take();
        s.frame()
    };
    let f = typed(true);
    assert_eq!(predicted(&f).iter().map(|p| p.2.as_str()).collect::<String>(), "c");
    assert_ne!(f.cell(5, 9).unwrap().bg, f.bg, "the caret moved after the c");
    // No caret of the program's to move: nothing drawn early, no caret it would never draw.
    let f = typed(false);
    assert!(predicted(&f).is_empty(), "{:?}", predicted(&f));
    assert!((0..80).all(|c| f.cell(c, 9).unwrap().bg == f.bg), "no caret invented");
}

#[test]
fn a_recorded_bash_session_predicts_as_on_the_desktop() {
    let shown = replay(BASH_START, BASH, no_listing);
    let line1 = 8; // "echo hi" + Enter
    assert!(!shown[0] && !shown[1], "the first line after attach must prove its echo");
    assert!(shown[2..line1].iter().all(|s| *s), "{shown:?}");
    assert!(shown[line1], "first key at the remembered prompt");
    let hidden: Vec<_> = (line1..BASH.len()).filter(|&i| !shown[i]).map(|i| BASH[i].0).collect();
    let noop: &[&[u8]] = &[b"\x05", b"\x15", b"\x7f", b"\x1b[D"];
    assert!(hidden.iter().all(|k| noop.contains(k)), "hidden: {hidden:?}");
}

#[test]
fn a_colored_prompt_and_history_recall_replay_cleanly() {
    let shown = replay(BASH2_START, BASH2, no_listing);
    assert!(!shown[0] && !shown[1]);
    assert!(shown[2..].iter().all(|s| *s), "{shown:?}");
    // History: every key is sent as recorded and nothing predicted is ever wrong.
    let shown = replay(HIST_START, HIST, no_listing);
    assert!(shown.iter().filter(|s| **s).count() > HIST.len() / 2, "{shown:?}");
}

#[test]
fn tab_completion_is_predicted_from_the_cores_listing() {
    // The directory of the recording: alpha/ alps/ beta.txt betamax gamma `del ta`.
    let listing = |_: &str| {
        Some(serde_json::json!({"cwd": "/t", "dir": "", "shell": "bash", "truncated": false, "entries": [
            {"name": "alpha", "kind": "dir"}, {"name": "alps", "kind": "dir"}, {"name": "beta.txt", "kind": "file"},
            {"name": "betamax", "kind": "file"}, {"name": "gamma", "kind": "file"}, {"name": "del ta", "kind": "file"}]}))
    };
    let shown = replay(TAB_START, TAB, listing);
    let tabs: Vec<usize> = (0..TAB.len()).filter(|&i| TAB[i].0 == b"\x09").collect();
    assert!(tabs.iter().any(|&i| shown[i]), "some Tab was predicted: {shown:?}");
}

#[test]
fn a_password_prompt_never_shows_a_key() {
    let mut s = session(80, 24);
    let now = Instant::now();
    // A proven line first, so the prompt would otherwise be trusted.
    data(&mut s, b"$ ", now);
    pty(&mut s, COOKED, 0, now);
    for (i, k) in "ls".chars().enumerate() {
        s.text(&k.to_string(), now);
        data(&mut s, k.to_string().as_bytes(), now);
        pty(&mut s, COOKED, i as u64 + 1, now);
    }
    s.text("x", now);
    assert!(!predicted(&s.frame()).is_empty(), "a proven line predicts");
    data(&mut s, b"x", now);
    pty(&mut s, COOKED, 3, now);
    // sudo asks for a password: ECHO off, the cursor after the prompt.
    s.key("Enter", "Enter", 0, KeyAction::Down, now);
    data(&mut s, b"\r\n[sudo] password for pe: ", now);
    pty(&mut s, SECRET, 4, now);
    for (i, k) in "hunter2".chars().enumerate() {
        s.text(&k.to_string(), now);
        let f = s.frame();
        assert!(predicted(&f).is_empty(), "key {i} of a password was drawn");
        assert!(!f.mode(modes::PREDICTING));
        assert_eq!(f.row_text(1), "[sudo] password for pe:", "the password shows");
        pty(&mut s, SECRET, 5 + i as u64, now);
    }
}

#[test]
fn a_wrong_prediction_rolls_back_to_what_the_remote_drew() {
    let mut s = session(80, 24);
    let now = Instant::now();
    data(&mut s, b"$ ", now);
    pty(&mut s, RAW, 0, now);
    // Prove the line: two keys echoed.
    for (i, k) in ["e", "c"].iter().enumerate() {
        s.text(k, now);
        data(&mut s, k.as_bytes(), now);
        pty(&mut s, RAW, i as u64 + 1, now);
    }
    s.text("h", now);
    assert_eq!(predicted(&s.frame()), vec![(4, 0, "h".into())]);
    // The program draws something else (a vi-mode shell, an autocorrect).
    data(&mut s, b"H", now);
    let f = s.frame();
    assert!(predicted(&f).is_empty(), "rolled back");
    assert_eq!(f.row_text(0), "$ ecH");
    assert_eq!(f.cursor.map(|c| (c.col, c.row)), Some((5, 0)));
}

#[test]
fn lost_acks_and_a_lost_line_drop_what_was_predicted() {
    let mut s = session(80, 24);
    let t0 = Instant::now();
    data(&mut s, b"$ ", t0);
    pty(&mut s, RAW, 0, t0);
    for (i, k) in ["a", "b"].iter().enumerate() {
        s.text(k, t0);
        data(&mut s, k.as_bytes(), t0);
        pty(&mut s, RAW, i as u64 + 1, t0);
    }
    s.text("c", t0);
    assert!(!predicted(&s.frame()).is_empty());
    // No echo and no ACK: dropped at the deadline.
    let due = s.next_deadline().expect("a deadline for the unechoed key");
    assert!(due <= t0 + Duration::from_secs(2));
    assert!(s.tick(due).frame);
    assert!(predicted(&s.frame()).is_empty(), "an unechoed key is not drawn forever");
    // A lost line drops prediction, and input waits for the line to come back.
    s.text("d", t0);
    s.ingest(StreamEvent::Lost, t0);
    let f = s.frame();
    assert!(predicted(&f).is_empty() && f.mode(modes::ENDED));
    assert!(s.offline());
    s.link_mut().take();
    s.text("ls", t0);
    assert!(s.link().sent.is_empty(), "nothing is sent while offline");
    s.ingest(StreamEvent::Resumed, t0);
    assert!(!s.offline());
    let sent = s.link_mut().take();
    assert!(sent.contains(&Sent::Input(1, b"ls".to_vec())), "buffered input goes first after resuming, renumbered: {sent:?}");
    assert!(sent.iter().any(|x| matches!(x, Sent::Resize(80, 24))), "the core hears the size again");
}

#[test]
fn an_old_core_never_predicts() {
    let mut s = TerminalSession::new(80, 24, RecordingLink::new(false), Settings::default()).unwrap();
    let now = Instant::now();
    data(&mut s, b"$ ", now);
    for k in ["e", "c", "h", "o"] {
        s.text(k, now);
        assert!(predicted(&s.frame()).is_empty());
        data(&mut s, k.as_bytes(), now);
    }
    assert!(!s.predictor().is_enabled());
}

#[test]
fn prediction_is_off_when_the_setting_is_and_underlined_only_when_asked() {
    let off = Settings { echo_prediction: false, ..Settings::default() };
    let mut s = TerminalSession::new(80, 24, RecordingLink::new(true), off).unwrap();
    assert!(!s.predictor().is_enabled());
    // Underline setting: off by default (plain predicted text), on draws an underline.
    let run = |underline: bool| {
        let set = Settings { echo_prediction_underline: underline, ..Settings::default() };
        let mut s = TerminalSession::new(80, 24, RecordingLink::new(true), set).unwrap();
        let now = Instant::now();
        data(&mut s, b"$ ", now);
        pty(&mut s, RAW, 0, now);
        for (i, k) in ["a", "b"].iter().enumerate() {
            s.text(k, now);
            data(&mut s, k.as_bytes(), now);
            pty(&mut s, RAW, i as u64 + 1, now);
        }
        s.text("c", now);
        let f = s.frame();
        f.cell(4, 0).unwrap().attrs.underline()
    };
    assert_eq!(run(false), 0);
    assert_eq!(run(true), 1);
    let _ = s.frame();
}

#[test]
fn the_frame_resolves_colours_and_attributes() {
    let mut s = session(40, 6);
    let now = Instant::now();
    data(&mut s, b"\x1b[31mred\x1b[0m \x1b[38;5;208mo\x1b[0m \x1b[38;2;1;2;3mt\x1b[0m \x1b[1;3;4;9mx\x1b[0m\r\n", now);
    data(&mut s, b"\x1b[7minv\x1b[0m \x1b[2mdim\x1b[0m \x1b[8msecret\x1b[0m \x1b[4:3mcurly\x1b[0m \x1b[58;2;255;0;0;4mu\x1b[0m\r\n", now);
    data(&mut s, "wide 中 e\u{301} 🚀\r\n".as_bytes(), now);
    data(&mut s, b"\x1b]8;;https://regina.example/x\x1b\\link\x1b]8;;\x1b\\ and https://plain.example/y.\r\n", now);
    let f = s.frame();
    let theme = &Settings::default().theme;
    let c = |col, row| f.cell(col, row).unwrap().clone();
    assert_eq!(c(0, 0).fg, theme.ansi[1], "16 colours from the theme");
    assert_eq!(c(4, 0).fg, Rgb::hex24(0xff8700), "256 colours");
    assert_eq!(c(6, 0).fg, Rgb::new(1, 2, 3), "true colour");
    let x = c(8, 0).attrs;
    assert!(x.has(Attrs::BOLD | Attrs::ITALIC | Attrs::STRIKE) && x.underline() == 1);
    assert_eq!((c(0, 1).fg, c(0, 1).bg), (theme.bg, theme.fg), "inverse swaps");
    assert_eq!(c(4, 1).fg, theme.fg.mix(theme.bg, 0.5), "faint is dimmed");
    assert!(c(8, 1).text.is_empty(), "concealed text is blank");
    assert_eq!(c(15, 1).attrs.underline(), 3, "curly");
    assert_eq!(c(21, 1).underline_color, Rgb::new(255, 0, 0), "SGR 58");
    assert!(c(5, 2).attrs.has(Attrs::WIDE) && c(6, 2).attrs.has(Attrs::WIDE_TAIL));
    assert_eq!(c(8, 2).text, "e\u{301}", "combining marks stay with their base");
    assert_eq!(c(10, 2).text, "🚀");
    assert_eq!(f.link_at(0, 3).map(|l| (l.uri.as_str(), l.explicit)), Some(("https://regina.example/x", true)));
    assert_eq!(f.link_at(9, 3).map(|l| (l.uri.as_str(), l.explicit)), Some(("https://plain.example/y", false)));
    assert_eq!(f.link_at(5, 3), None);
    assert_eq!(f.bg, theme.bg);
    // It survives its codec whole.
    assert_eq!(Frame::decode(&f.encode()).unwrap(), f);
}

#[test]
fn cursor_shapes_and_themes() {
    let mut s = session(20, 4);
    let now = Instant::now();
    data(&mut s, b"ab", now);
    let f = s.frame();
    let cur = f.cursor.unwrap();
    assert_eq!((cur.col, cur.row, cur.shape), (2, 0, CursorShape::Block));
    data(&mut s, b"\x1b[6 q", now);
    let cur = s.frame().cursor.unwrap();
    assert_eq!(cur.shape, CursorShape::Bar);
    assert!(!cur.blinking, "DECSCUSR 6 is a steady bar");
    data(&mut s, b"\x1b[3 q", now);
    let cur = s.frame().cursor.unwrap();
    assert_eq!(cur.shape, CursorShape::Underline);
    assert!(cur.blinking);
    s.focus(false);
    assert_eq!(s.frame().cursor.unwrap().shape, CursorShape::Hollow, "an unfocused terminal shows a hollow cursor");
    data(&mut s, b"\x1b[?25l", now);
    assert!(s.frame().cursor.is_none(), "a hidden cursor is not drawn");
    // A light theme recolours the terminal at once.
    let mut set = s.settings().clone();
    set.theme = regina_frame::theme::PAPER.clone();
    s.set_settings(set);
    let f = s.frame();
    assert_eq!((f.bg, f.cell(0, 0).unwrap().fg), (regina_frame::theme::PAPER.bg, regina_frame::theme::PAPER.fg));
    assert!(s.link().sent.iter().any(|x| matches!(x, Sent::Facts(v) if v["bg"] == "#ffffff")), "the core hears the colours");
}

#[test]
fn scrollback_scrolls_and_the_frame_says_where() {
    let mut s = session(20, 5);
    let now = Instant::now();
    for i in 0..30 {
        data(&mut s, format!("line {i}\r\n").as_bytes(), now);
    }
    let f = s.frame();
    assert_eq!(f.row_text(3), "line 29");
    assert!(!f.mode(modes::SCROLLED));
    assert!(f.above.is_some() && f.below.is_none(), "an overscan row above, none below at the bottom");
    s.msg(&Msg::Scroll(-10), now);
    let f = s.frame();
    assert!(f.mode(modes::SCROLLED));
    assert_eq!(f.row_text(3), "line 19");
    assert_eq!(f.scroll.from_bottom(), 10);
    assert!(f.below.is_some(), "scrolled up: a row below too");
    assert!(s.can_scroll(-1) && s.can_scroll(1));
    // Typing returns to the bottom.
    s.text("x", now);
    let f = s.frame();
    assert!(!f.mode(modes::SCROLLED));
    s.msg(&Msg::Scroll(-1000), now);
    assert!(!s.can_scroll(-1));
    s.msg(&Msg::ScrollBottom, now);
    assert!(!s.can_scroll(1));
}

#[test]
fn selection_selects_copies_and_shows_handles() {
    let mut s = session(30, 4);
    let now = Instant::now();
    data(&mut s, b"$ cat ~/notes/today.md\r\nfirst line\r\nsecond", now);
    s.msg(&Msg::SelectStart { col: 8, row: 0, unit: SelectUnit::Word }, now);
    let f = s.frame();
    assert_eq!(f.selection_text, "~/notes/today.md");
    assert_eq!(f.marks.start, Some((6, 0)));
    assert_eq!(f.marks.end, Some((21, 0)));
    // The cells keep their own colours: the canvas paints the selection over them.
    assert_eq!(f.sel, Some(((0, 6), (0, 21))));
    assert!(!f.cell(10, 0).unwrap().attrs.has(Attrs::SELECTED));
    let mut painted = f.clone();
    painted.paint_selection(f.sel);
    assert!(painted.cell(10, 0).unwrap().attrs.has(Attrs::SELECTED));
    assert_eq!(painted.cell(10, 0).unwrap().bg, Settings::default().theme.selection);
    assert_eq!(painted.marks, f.marks);
    s.msg(&Msg::SelectTo { col: 4, row: 1 }, now);
    assert_eq!(s.frame().selection_text, "~/notes/today.md\nfirst");
    s.msg(&Msg::SelectDone, now);
    s.msg(&Msg::SelectHandle { end: true, col: 2, row: 2 }, now);
    assert_eq!(s.selection_text().unwrap(), "~/notes/today.md\nfirst line\nsec");
    s.msg(&Msg::Tap { col: 0, row: 3 }, now);
    assert!(s.frame().selection_text.is_empty(), "a tap drops it");
    s.select_all();
    assert!(s.selection_text().unwrap().starts_with("$ cat"));
    assert!(s.all_text().contains("second"));
}

#[test]
fn resize_tells_the_core_and_ends_prediction() {
    let mut s = session(80, 24);
    s.msg(&Msg::Size { cols: 48, rows: 40, cell_w: 23, cell_h: 48 }, Instant::now());
    let sent = s.link_mut().take();
    assert!(sent.contains(&Sent::Resize(48, 40)));
    assert!(sent.iter().any(|x| matches!(x, Sent::Facts(v) if v["cell"] == serde_json::json!([23, 48]))));
    let f = s.frame();
    assert_eq!((f.cols, f.rows), (48, 40));
    // The same size again is nothing.
    s.msg(&Msg::Size { cols: 48, rows: 40, cell_w: 23, cell_h: 48 }, Instant::now());
    assert!(s.link().sent.is_empty());
}

#[test]
fn deferred_history_goes_above_the_scrollback() {
    let mut s = session(20, 3);
    let now = Instant::now();
    data(&mut s, b"s1\r\n$ ls\r\nout\r\n$ ", now);
    s.ingest(StreamEvent::Ready { lines: 2 }, now);
    assert!(s.frame().mode(modes::HISTORY_LOADING));
    s.ingest(StreamEvent::History { lines: 2, cols: 20, vt: b"h1\r\nh2".to_vec() }, now);
    s.ingest(StreamEvent::HistoryEnd { lines: 2 }, now);
    let f = s.frame();
    assert!(!f.mode(modes::HISTORY_LOADING));
    assert!(s.all_text().starts_with("h1\nh2\ns1"), "{:?}", s.all_text());
    assert_eq!(f.row_text(2), "$");
    assert!(s.link().sent.iter().any(|x| matches!(x, Sent::Credit(6))), "history is credited");
}

#[test]
fn the_soft_keyboard_field_types_and_composes() {
    let mut s = session(40, 4);
    let now = Instant::now();
    // The view holds the stock of sentinels the session asked for; what the
    // keyboard types and deletes is an edit of that field.
    let mut native = s.field_reset().expect("nothing composes");
    native.push_str("ls");
    s.field_input(&native, false, now);
    native.pop();
    s.field_input(&native, false, now);
    assert_eq!(s.link().input(), b"ls\x7f");
    s.link_mut().take();
    native.push('\n');
    s.field_input(&native, false, now);
    assert_eq!(s.link().input(), b"\r", "Enter is a key, not text");
    s.link_mut().take();
    // An input method composes after what the field holds.
    let base = native;
    for step in ["に", "にほ", "にほん"] {
        s.field_input(&format!("{base}{step}"), true, now);
        assert_eq!(s.frame().preedit, step, "the composition shows at the cursor");
        assert_eq!(s.field_reset(), None, "a composition is the field's own");
        assert!(s.link().sent.is_empty(), "nothing sent while composing");
    }
    s.field_input(&format!("{base}日本"), false, now);
    assert_eq!(s.link().input(), "日本".as_bytes());
    assert_eq!(s.frame().preedit, "");
}

/// The owner: pasting from the Android keyboard's clipboard "does not do
/// anything". On the emulator with Gboard the clip reached the field whole and
/// went out as typed keys: each line break pressed Enter (zsh ran the half
/// commands, "command not found"), and the program's bracketed paste never
/// held it. Now a clip the keyboard commits is a paste, as Ctrl+Shift+V's.
#[test]
fn a_clip_the_soft_keyboard_commits_is_pasted_bracketed() {
    let mut s = session(40, 4);
    let now = Instant::now();
    data(&mut s, b"\x1b[?2004h$ ", now);
    s.link_mut().take();
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}echo one\necho two"), false, now);
    assert_eq!(s.link().input(), b"\x1b[200~echo one\necho two\x1b[201~");
    s.link_mut().take();
    // The program turned bracketed paste off: the clip still goes whole, as a paste does.
    data(&mut s, b"\x1b[?2004l", now);
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}ls\nrm x"), false, now);
    assert_eq!(s.link().input(), b"ls\rrm x");
    s.link_mut().take();
    // A control character in the clip cannot reach the program raw.
    data(&mut s, b"\x1b[?2004h", now);
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}a\x1b[201~\nb"), false, now);
    let sent = s.link().input();
    let inner = &sent[6..sent.len() - 6];
    assert!(!inner.windows(6).any(|w| w == b"\x1b[201~"), "{:?}", String::from_utf8_lossy(&sent));
    s.link_mut().take();
    // Typing after it is typing.
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}x"), false, now);
    assert_eq!(s.link().input(), b"x");
}

/// A paste larger than the desktop reads off its clipboard is refused whole, with a notice.
#[test]
fn a_keyboard_paste_over_the_limit_is_refused_with_a_notice() {
    let mut s = session(40, 4);
    let now = Instant::now();
    let z = s.field_reset().unwrap();
    let huge = "y\n".repeat(regina_terminal::MAX_KEYBOARD_PASTE / 2 + 1);
    s.field_input(&format!("{z}{huge}"), false, now);
    assert!(s.link().input().is_empty(), "nothing of it is sent");
    assert!(s.take_notice().is_some_and(|n| n.contains("too long")));
}

#[test]
fn replies_go_back_as_automatic_input_as_the_desktops_do() {
    let mut s = session(20, 4);
    let now = Instant::now();
    // The viewer answers as the desktop's terminal does (libghostty's built-in
    // replies), as AUTOMATIC_INPUT: the core decides what reaches the program.
    data(&mut s, b"ab\x1b[6n", now);
    let sent = s.link_mut().take();
    assert!(sent.contains(&Sent::Automatic(b"\x1b[1;3R".to_vec())), "{sent:?}");
    assert!(!sent.iter().any(|x| matches!(x, Sent::Input(..))), "a reply is never human input");
    data(&mut s, b"\x1b[c", now);
    assert!(s.link().sent.contains(&Sent::Automatic(b"\x1b[?62;22c".to_vec())));
    // XTVERSION is libghostty's built-in answer, as the desktop's terminal gives: the core's own terminal names itself.
    data(&mut s, b"\x1b[>q", now);
    assert!(s.link().sent.contains(&Sent::Automatic(b"\x1bP>|libghostty\x1b\\".to_vec())), "{:?}", s.link().sent);
}

#[test]
fn the_program_ending_is_shown_and_takes_no_input() {
    let mut s = session(20, 4);
    let now = Instant::now();
    let c = s.ingest(StreamEvent::Closed("exited 0".into()), now);
    assert!(c.ended);
    assert_eq!(s.ended(), Some("exited 0"));
    assert!(s.frame().mode(modes::ENDED));
    s.link_mut().take();
    s.text("x", now);
    assert!(s.link().sent.is_empty());
    // A title the program set reaches the header.
    let mut s = session(20, 4);
    let c = s.ingest(StreamEvent::Data(b"\x1b]2;vim notes\x07".to_vec()), now);
    assert!(c.title);
    assert_eq!(s.title(), "vim notes");
}

/// BUG-02: Exact drops the view's reset when the next key arrives first, so
/// the field keeps what was typed. Every key still reaches the core once, and
/// Backspaces on that field are each heard.
#[test]
fn a_fast_keyboard_sends_each_key_once_whether_or_not_the_reset_lands() {
    let mut s = session(40, 4);
    let now = Instant::now();
    let mut native = s.field_reset().unwrap();
    for (i, ch) in "echo hello world".chars().enumerate() {
        native.push(ch);
        s.field_input(&native, false, now);
        // Every third reset lands; the others are dropped.
        if i % 3 == 2 {
            native = s.field_reset().unwrap();
        }
    }
    assert_eq!(s.link().input(), b"echo hello world");
    s.link_mut().take();
    // Three Backspaces in a row on whatever the field holds.
    for _ in 0..3 {
        if native.chars().count() == 1 {
            // The bare sentinel: its deletion empties the field.
            native.clear();
            s.field_input(&native, false, now);
            native = s.field_reset().unwrap();
        } else {
            native.pop();
            s.field_input(&native, false, now);
        }
    }
    assert_eq!(s.link().input(), b"\x7f\x7f\x7f");
}

/// The owner's Pixel: the value write-back never lands (Exact refuses a value
/// that does not answer the newest edit, and on Android the field keeps what
/// was typed for the whole life of a focus), so once the field's sentinels are
/// deleted it is empty, and an empty field gives the keyboard nothing to
/// delete: no edit is told and every later Backspace is lost. The restock
/// command (`setRangeText`) is what the view does, and a burst of ten
/// Backspaces, on an empty field too, is ten DELs.
#[test]
fn a_burst_of_backspaces_on_a_field_whose_resets_never_land_is_a_del_each() {
    let mut s = session(40, 4);
    let now = Instant::now();
    let mut native = s.field_reset().expect("nothing composes");
    assert!(native.chars().count() > 1, "the field starts with a stock of sentinels");
    for tap in 1..=10 {
        native.pop();
        s.field_input(&native, false, now);
        // The app's value write-back never lands; the view's restock does.
        if let Some(restock) = s.field_restock() {
            assert!(native.is_empty(), "tap {tap}: a restock comes only for an emptied field");
            native = restock;
            s.field_input(&native, false, now);
        }
    }
    assert_eq!(s.link().input(), b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
    // Typed text goes as text, and deleting it back is one DEL per character.
    s.link_mut().take();
    native.push_str("hi");
    s.field_input(&native, false, now);
    assert_eq!(s.link().input(), b"hi");
    s.link_mut().take();
    for _ in 0..2 {
        native.pop();
        s.field_input(&native, false, now);
        if let Some(restock) = s.field_restock() {
            native = restock;
            s.field_input(&native, false, now);
        }
    }
    assert_eq!(s.link().input(), b"\x7f\x7f");
}

/// Keys typed while the link refuses them although the stream did not say it
/// was lost (the attach's answer still on its way) are sent once it takes
/// input, before anything typed later, and not only at the next reconnect.
#[test]
fn keys_the_link_refused_before_it_was_up_go_first_once_it_is() {
    let mut s = session(40, 4);
    let now = Instant::now();
    s.link_mut().down = true;
    s.text("l", now);
    assert!(s.link().input().is_empty());
    s.link_mut().down = false;
    s.text("s", now);
    assert_eq!(s.link().input(), b"ls", "in the order typed");
    // Refused again, then the view's next frame flushes them.
    s.link_mut().take();
    s.link_mut().down = true;
    s.text("x", now);
    s.link_mut().down = false;
    s.flush_input();
    assert_eq!(s.link().input(), b"x");
    s.flush_input();
    assert_eq!(s.link().input(), b"x", "once");
}

/// An input method that commits without an edit of its own (the action key
/// commits what composes, then submits; a keyboard keeps its last word
/// marked): the text goes before the key, never dropped, and never twice.
/// An ASCII composition is sent as it composes (it used to be held until the
/// key; this test asserted nothing was sent while it composed).
#[test]
fn a_composition_the_field_committed_in_place_goes_before_the_next_key() {
    let mut s = session(40, 4);
    let now = Instant::now();
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}echo tapped"), true, now);
    assert_eq!(s.link().input(), b"echo tapped", "every letter of an ASCII composition goes as it composes");
    s.key("Enter", "Enter", 0, KeyAction::Down, now);
    assert_eq!(s.link().input(), b"echo tapped\r", "the Enter alone, nothing sent twice");
    assert!(s.field_reset().is_some(), "the key ended the live composition: the view may write the field");
    // The keyboard ends the composition on the same text: no edit.
    s.link_mut().take();
    s.field_input(&format!("{z}echo tapped"), false, now);
    assert!(s.link().input().is_empty(), "the same text is no edit");
    // Then the view writes its reset back, and typing goes on from there.
    let z = s.field_reset().expect("nothing composes any more");
    s.field_input(&format!("{z}ls"), false, now);
    assert_eq!(s.link().input(), b"ls");
}

/// Ctrl latched on the bar, then a letter the keyboard starts composing:
/// the chord goes at once (it waited for a space, then Ctrl took that key).
#[test]
fn a_latched_ctrl_and_a_composing_letter_is_the_chord_at_once() {
    let mut s = session(40, 4);
    let now = Instant::now();
    s.accessory("ctrl", now);
    let z = s.field_reset().unwrap();
    s.field_input(&format!("{z}c"), true, now);
    assert_eq!(s.link().input(), b"\x03");
    assert!(!s.sticky().ctrl.held(), "the latch let go");
    // The keyboard then ends its composition of that letter: nothing more.
    s.field_input(&format!("{z}c"), false, now);
    assert_eq!(s.link().input(), b"\x03");
}

#[test]
fn a_composition_commit_is_sent_but_not_predicted_as_on_the_desktop() {
    // The desktop sends an input method's commit with prediction off
    // (`replace_text_in_range`: `send(text, !was_composing)`); typed keys predict.
    let mut s = session(40, 4);
    let now = Instant::now();
    data(&mut s, b"$ ", now);
    pty(&mut s, RAW, 0, now);
    for (i, k) in ["a", "b"].iter().enumerate() {
        s.text(k, now);
        data(&mut s, k.as_bytes(), now);
        pty(&mut s, RAW, i as u64 + 1, now);
    }
    let z = s.field_reset().expect("nothing composes");
    s.field_input(&format!("{z}c"), false, now);
    assert!(!predicted(&s.frame()).is_empty(), "a typed key is predicted");
    data(&mut s, b"c", now);
    pty(&mut s, RAW, 3, now);
    let z = s.field_reset().expect("nothing composes");
    s.link_mut().take();
    s.field_input(&format!("{z}é"), true, now);
    s.field_input(&format!("{z}é"), false, now);
    assert_eq!(s.link().input(), "é".as_bytes(), "the commit alone, no Backspace before it");
    assert!(predicted(&s.frame()).is_empty(), "a commit is not predicted");
}

#[test]
fn composed_keys_are_predicted_at_once_at_a_proven_prompt() {
    // At a prompt with 350 ms RTT, a composition used to sit in the field
    // until its space: the host saw a word's keys one word late, and nothing
    // was drawn (the field is invisible). A composing key is a typed key now:
    // it is on the wire at once, and drawn at once, with no echo needed.
    let mut s = session(40, 4);
    let now = Instant::now();
    data(&mut s, b"$ ", now);
    pty(&mut s, RAW, 0, now);
    // Prove the line: two keys echoed.
    for (i, k) in ["a", "b"].iter().enumerate() {
        s.text(k, now);
        data(&mut s, k.as_bytes(), now);
        pty(&mut s, RAW, i as u64 + 1, now);
    }
    s.link_mut().take();
    // Gboard composes "cde": each composing value is one key, and no echo of
    // it ever arrives here.
    let mut native = s.field_reset().expect("nothing composes");
    for (i, k) in ["c", "d", "e"].iter().enumerate() {
        native.push_str(k);
        s.field_input(&native, true, now);
        assert_eq!(s.link().input(), k.as_bytes(), "key {k}: sent as it composes");
        s.link_mut().take();
        let col = 4 + i as u16;
        let f = s.frame();
        assert_eq!(f.cell(col, 0).unwrap().text, *k, "key {k}: in the frame before any echo");
        let shown: Vec<(u16, u16, String)> =
            (0..=i as u16).map(|n| (4 + n, 0, ["c", "d", "e"][n as usize].to_string())).collect();
        assert_eq!(predicted(&f), shown, "key {k}: every composing key since is drawn");
    }
}

#[test]
fn a_colour_scheme_query_is_left_to_the_core() {
    let mut s = session(20, 4);
    s.link_mut().take();
    data(&mut s, b"\x1b[?996n", Instant::now());
    assert!(!s.link().sent.iter().any(|x| matches!(x, Sent::Automatic(_))), "{:?}", s.link().sent);
}

#[test]
fn a_synchronized_redraw_is_shown_whole_and_never_predicted_over() {
    // Synchronized output (mode 2026), as the desktop's render hold: the frame
    // from before the redraw stays until it ends, and nothing is predicted.
    let mut s = session(40, 6);
    let t0 = Instant::now();
    data(&mut s, b"$ ", t0);
    pty(&mut s, RAW, 0, t0);
    for (i, k) in ["a", "b"].iter().enumerate() {
        s.text(k, t0);
        data(&mut s, k.as_bytes(), t0);
        pty(&mut s, RAW, i as u64 + 1, t0);
    }
    s.text("c", t0);
    assert_eq!(predicted(&s.frame()), vec![(4, 0, "c".into())]);
    // The echo, then half of a synchronized redraw, in one chunk.
    data(&mut s, b"c\x1b[?2026h\x1b[2J\x1b[Hhalf", t0);
    pty(&mut s, RAW, 3, t0);
    let f = s.frame();
    assert_eq!(f.row_text(0), "$ abc", "the frame from just before the redraw");
    assert_eq!(f.cursor.map(|c| (c.col, c.row)), Some((5, 0)));
    assert!(predicted(&f).is_empty() && !f.mode(modes::PREDICTING));
    // The accessory bar still answers during the hold.
    s.accessory("ctrl", t0);
    assert!(s.frame().mode(modes::CTRL), "the latch shows over a held frame");
    s.accessory("ctrl", t0);
    s.accessory("ctrl", t0);
    // The redraw ends: all of it shows at once.
    data(&mut s, b" done\x1b[?2026l", t0);
    assert_eq!(s.frame().row_text(0), "half done");
    // A redraw that never ends is drawn when the hold runs out.
    data(&mut s, b"\x1b[?2026h\x1b[2J\x1b[Hstuck", t0);
    assert_eq!(s.frame().row_text(0), "half done");
    assert_eq!(s.next_deadline(), Some(t0 + MAX_HOLD));
    assert!(!s.tick(t0 + MAX_HOLD - Duration::from_millis(1)).frame);
    assert!(s.tick(t0 + MAX_HOLD).frame);
    assert_eq!(s.frame().row_text(0), "stuck");
    assert_eq!(s.next_deadline(), None);
}

#[test]
fn keys_typed_inside_a_synchronized_update_are_never_drawn_early() {
    // The desktop's predict_context: no prediction while the program holds the
    // screen, even where every key is echoed as typed.
    let mut s = session(40, 6);
    let t0 = Instant::now();
    data(&mut s, b"$ \x1b[?2026h", t0);
    pty(&mut s, RAW, 0, t0);
    for (i, k) in ["a", "b", "c", "d"].iter().enumerate() {
        s.text(k, t0);
        assert!(!s.predictor().is_showing(), "key {k}: predicted during a hold");
        data(&mut s, k.as_bytes(), t0);
        pty(&mut s, RAW, i as u64 + 1, t0);
    }
    // Once the hold ends the same line predicts again.
    data(&mut s, b"\x1b[?2026l", t0);
    for (i, k) in ["e", "f"].iter().enumerate() {
        s.text(k, t0);
        data(&mut s, k.as_bytes(), t0);
        pty(&mut s, RAW, i as u64 + 5, t0);
    }
    s.text("g", t0);
    assert!(s.predictor().is_showing(), "prediction is back after the hold");
}

#[test]
fn an_animating_program_shows_each_finished_redraw() {
    // One chunk ends a redraw and begins the next, as a program animating at
    // the line's pace sends them: the frame is the redraw just finished, and
    // each new hold gets its own MAX_HOLD.
    let mut s = session(20, 3);
    let t0 = Instant::now();
    data(&mut s, b"\x1b[?2026h\x1b[2J\x1b[Hone", t0);
    for (i, word) in ["two", "three", "four"].iter().enumerate() {
        let at = t0 + Duration::from_millis(400 * (i as u64 + 1));
        let chunk = format!("\x1b[?2026l\x1b[?2026h\x1b[2J\x1b[H{word}\x1b[?2026l\x1b[?2026h\x1b[2J\x1b[Hhalf-");
        data(&mut s, chunk.as_bytes(), at);
        assert_eq!(s.frame().row_text(0), *word, "the newest finished redraw");
        assert_eq!(s.next_deadline(), Some(at + MAX_HOLD), "a new hold, a new deadline");
        assert!(!s.tick(at + Duration::from_millis(399)).frame);
    }
}

/// What one hardware key press sends the program (`code` is the scancode's
/// name, `key` what it typed).
fn sent_by(code: &str, key: &str, m: u16) -> Vec<u8> {
    let mut s = session(40, 4);
    s.key(code, key, m, KeyAction::Down, Instant::now());
    s.link().input().to_vec()
}

/// Pat's report: Ctrl+W, Ctrl+A, Ctrl+E and the rest did nothing in a desktop
/// terminal. Every Ctrl+letter must reach the program as the control byte a
/// terminal sends, on the key's own scancode and, as on another layout or a
/// host with no scancode for a synthetic key, on any other one.
#[test]
fn every_ctrl_letter_reaches_the_program_as_its_control_byte() {
    for (i, l) in ('a'..='z').enumerate() {
        let byte = vec![i as u8 + 1];
        let own = format!("Key{}", l.to_ascii_uppercase());
        assert_eq!(sent_by(&own, &l.to_string(), mods::CTRL), byte, "Ctrl+{l} on its own key");
        // The scancode of another key (AZERTY's A is QWERTY's Q; wtype's every key is Digit1).
        assert_eq!(sent_by("Digit1", &l.to_string(), mods::CTRL), byte, "Ctrl+{l} on a foreign scancode");
        assert_eq!(sent_by("KeyQ", &l.to_string(), mods::CTRL), byte, "Ctrl+{l} on KeyQ");
    }
}

#[test]
fn alt_letters_send_escape_then_the_letter_on_any_scancode() {
    for l in ['b', 'f', 'd', 'x'] {
        let want = vec![0x1b, l as u8];
        assert_eq!(sent_by(&format!("Key{}", l.to_ascii_uppercase()), &l.to_string(), mods::ALT), want);
        assert_eq!(sent_by("Digit1", &l.to_string(), mods::ALT), want, "Alt+{l} on a foreign scancode");
    }
}

#[test]
fn plain_keys_a_space_and_the_named_keys_reach_the_program() {
    assert_eq!(sent_by("Space", " ", 0), b" ");
    assert_eq!(sent_by("Digit1", " ", 0), b" ", "a space on a foreign scancode is still a space");
    assert_eq!(sent_by("KeyW", "w", 0), b"w");
    assert_eq!(sent_by("Enter", "Enter", 0), b"\r");
    assert_eq!(sent_by("Tab", "Tab", 0), b"\t");
    assert_eq!(sent_by("Backspace", "Backspace", 0), b"\x7f");
    assert_eq!(sent_by("Escape", "Escape", 0), b"\x1b");
    assert_eq!(sent_by("ArrowLeft", "ArrowLeft", 0), b"\x1b[D");
    assert_eq!(sent_by("ArrowRight", "ArrowRight", mods::CTRL), b"\x1b[1;5C");
    assert_eq!(sent_by("Home", "Home", 0), b"\x1b[H");
    assert_eq!(sent_by("Delete", "Delete", 0), b"\x1b[3~");
}

#[test]
fn a_named_key_is_found_by_its_name_whatever_the_scancode() {
    // wtype and remote desktops report one scancode (Digit1) for every key.
    assert_eq!(sent_by("Digit1", "Enter", 0), b"\r");
    assert_eq!(sent_by("Digit1", "Tab", 0), b"\t");
    assert_eq!(sent_by("Digit1", "ArrowUp", 0), b"\x1b[A");
    assert_eq!(sent_by("Digit1", "Backspace", 0), b"\x7f");
    assert_eq!(sent_by("Digit1", "ArrowLeft", mods::CTRL), b"\x1b[1;5D");
}

#[test]
fn ctrl_i_and_ctrl_m_are_tab_and_return() {
    assert_eq!(sent_by("KeyI", "i", mods::CTRL), b"\t");
    assert_eq!(sent_by("KeyM", "m", mods::CTRL), b"\r");
}

/// The Linux host names the space bar `Space` (winit's named key), not " ": the canvas path
/// sends the host's names. Pat: "even the space bar does not work in the terminal".
#[test]
fn the_space_bar_named_space_types_a_space() {
    assert_eq!(sent_by("Space", "Space", 0), b" ");
    assert_eq!(sent_by("Digit4", "Space", 0), b" ", "on any scancode");
    assert_eq!(sent_by("Space", "Space", mods::SHIFT), b" ");
    assert_eq!(sent_by("Space", "Space", mods::CTRL), b"\0", "Ctrl+Space is NUL");
    assert_eq!(sent_by("Space", "Space", mods::ALT), b"\x1b ");
}

/// An agent prompt like Claude Code's on row 20 (alternate screen, hidden cursor, an inverse caret,
/// mouse tracking), its first ACK in.
fn agent_prompt() -> S {
    let mut s = session(80, 24);
    let now = Instant::now();
    s.set_agent(true);
    data(&mut s, b"\x1b[?1049h\x1b[?1003h\x1b[?1006h\x1b[?25l\x1b[21;1H\xe2\x9d\xaf \x1b[7m \x1b[27m\x1b[21;3H", now);
    // The first key of the attachment (a focus report here) brings the first ACK, and with it the mode.
    s.focus(false);
    s.focus(true);
    pty(&mut s, RAW, 0, now);
    s.send_bytes(b"\x1b[I", now);
    pty(&mut s, RAW, 1, now);
    s.link_mut().take();
    s
}

#[test]
fn an_agents_first_key_shows_at_once_and_stays_over_a_redraw_in_progress() {
    let mut s = agent_prompt();
    let now = Instant::now();
    press(&mut s, b"a", now);
    let f = s.frame();
    assert_eq!(predicted(&f).first().map(|p| (p.0, p.1, p.2.as_str())), Some((2, 20, "a")), "drawn in the frame of the key");
    assert!(f.modes & modes::PREDICTING != 0);
    let caret = f.cell(3, 20).unwrap();
    assert_eq!((caret.fg, caret.bg), (f.bg, Settings::default().theme.fg), "the caret moved with the key");
    // The program starts a synchronized redraw (a spinner tick) and is not done yet: the frame kept
    // for the hold still carries the key.
    data(&mut s, b"\x1b[?2026h\x1b[1;1Hthinking", now);
    let held = s.frame();
    assert_eq!(predicted(&held).first().map(|p| p.2.clone()), Some("a".to_string()), "over the held frame");
    // A mouse moving over the window types nothing: the key stays.
    s.msg(&Msg::Mouse { action: regina_frame::msg::MouseAction::Motion, button: regina_frame::msg::Button::None, col: 5, row: 5, mods: 0 }, now);
    assert!(!predicted(&s.frame()).is_empty(), "a hover keeps the prediction");
    // The program's frame, with the key in it, confirms it.
    data(&mut s, b"\x1b[21;3Ha\x1b[7m \x1b[27m\x1b[21;4H\x1b[?2026l", now);
    assert!(predicted(&s.frame()).is_empty());
    assert_eq!(s.frame().cell(2, 20).unwrap().text, "a");
}

#[test]
fn an_agents_keys_wait_in_the_conservative_mode_and_never_when_off() {
    for (mode, on, first) in [(PredictionMode::Conservative, true, false), (PredictionMode::Agents, false, false), (PredictionMode::Everywhere, true, true)] {
        let mut s = agent_prompt();
        let set = Settings { prediction_mode: mode, echo_prediction: on, ..Settings::default() };
        s.set_settings(set);
        let now = Instant::now();
        // A new mode is a new attachment for the predictor: its next ACK gives the mode again.
        s.send_bytes(b"\x1b[O", now);
        pty(&mut s, RAW, 2, now);
        press(&mut s, b"a", now);
        assert_eq!(!predicted(&s.frame()).is_empty(), first, "{mode:?} on={on}");
    }
}

fn trace_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("regina-session-trace-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn a_typing_trace_records_keys_drawn_at_once_and_its_report_says_so() {
    let mut s = agent_prompt();
    let d = trace_dir("report");
    let t0 = Instant::now();
    let log = s.start_trace(&d, regina_terminal::trace::TraceOptions { label: "claude".into(), text: false }, t0).unwrap();
    assert!(s.tracing());
    for (i, k) in ["h", "i"].iter().enumerate() {
        let at = t0 + Duration::from_millis(10 * i as u64);
        press(&mut s, k.as_bytes(), at);
        pty(&mut s, RAW, 2 + i as u64, at + Duration::from_millis(80));
        let text = if i == 0 { "h" } else { "hi" };
        data(&mut s, format!("\x1b[?2026h\x1b[21;3H{text}\x1b[7m \x1b[27m\x1b[21;{}H\x1b[?2026l", 3 + text.len()).as_bytes(), at + Duration::from_millis(95));
    }
    let report = s.stop_trace(t0 + Duration::from_millis(200), "test").unwrap();
    assert!(!s.tracing());
    let raw = std::fs::read_to_string(&log).unwrap();
    let keys: Vec<serde_json::Value> =
        raw.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).filter(|e| e["ev"] == "key").collect();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|k| k["predicted"] == true && k["why"] == "drawn at once" && k.get("text").is_none()), "{keys:?}");
    let r = std::fs::read_to_string(&report).unwrap();
    eprintln!("{r}");
    assert!(r.contains("keys: 2 (2 drawn at once)"), "{r}");
    assert!(r.contains("keystroke to visible         p50      0 ms"), "{r}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_trace_keeping_text_keeps_none_at_a_password_prompt_and_the_marker_is_not_read_there() {
    let d = trace_dir("secret");
    let mut s = session(80, 24);
    let now = Instant::now();
    data(&mut s, b"$ ", now);
    pty(&mut s, FLAG_ECHO | FLAG_ICANON, 0, now);
    s.start_trace(&d, regina_terminal::trace::TraceOptions { label: "sh".into(), text: true }, now).unwrap();
    press(&mut s, b"l", now);
    // sudo's prompt: canonical, no echo.
    data(&mut s, b"\r\n[sudo] password for pat: ", now);
    pty(&mut s, FLAG_ICANON, 1, now);
    press(&mut s, b"s", now);
    press(&mut s, b"3", now);
    // The marker armed at a prompt that reads like a secret one is not read either.
    s.arm_trace(Some((d.clone(), true)));
    s.stop_trace(now, "test");
    for b in b"typing from agent x\r" {
        press(&mut s, &[*b], now);
    }
    assert!(!s.tracing(), "no trace started from a secret prompt");
    let log = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "jsonl")).unwrap();
    let keys: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e["ev"] == "key")
        .collect();
    assert_eq!(keys[0]["text"], "l", "kept when asked, at a shell prompt");
    assert!(keys[1..].iter().all(|k| k.get("text").is_none() && k["secret"] == true), "{keys:?}");
    let raw = std::fs::read_to_string(&log).unwrap();
    assert!(!raw.contains("\"s\"") && !raw.contains("\"3\""), "{raw}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_trace_that_ran_out_is_not_started_again_until_turned_off() {
    let d = trace_dir("limit");
    let mut s = session(80, 24);
    let t0 = Instant::now();
    s.start_trace(&d, regina_terminal::trace::TraceOptions { label: "x".into(), text: false }, t0).unwrap();
    s.tick(t0 + regina_terminal::trace::MAX_DURATION);
    assert!(!s.tracing() && s.trace_spent(), "stopped at its limit, and remembered");
    s.trace_off(t0);
    assert!(!s.trace_spent(), "turned off: the next \"on\" starts a new trace");
    let _ = std::fs::remove_dir_all(&d);
}

/// A Claude-like repaint of the input line: `❯ ` and the text, its caret an inverse cell.
fn claude_line(s: &mut S, text: &str, point: usize, now: Instant) {
    let chars: Vec<char> = text.chars().collect();
    let before: String = chars[..point].iter().collect();
    let under = chars.get(point).copied().unwrap_or(' ');
    let after: String = chars.get(point + 1..).unwrap_or(&[]).iter().collect();
    data(s, format!("\x1b[?2026h\x1b[21;1H\x1b[2K\u{276f} {before}\x1b[7m{under}\x1b[27m{after}\x1b[21;{}H\x1b[?2026l", point + 3).as_bytes(), now);
}

fn row_text(f: &Frame, row: u16) -> String {
    (0..f.cols).map(|c| f.cell(c, row).map(|x| if x.text.is_empty() { " ".to_string() } else { x.text.clone() }).unwrap_or_default()).collect::<String>().trim_end().to_string()
}

/// The column of the caret the frame draws: the cursor, or a cell painted as the caret.
fn caret_col(f: &Frame, row: u16) -> Option<u16> {
    f.cursor.map(|c| c.col).or_else(|| (0..f.cols).find(|&c| f.cell(c, row).is_some_and(|x| x.bg == Settings::default().theme.fg)))
}

#[test]
fn editing_keys_at_an_agent_prompt_are_executed_at_once_and_corrected_only_after_the_settle_window() {
    let mut s = agent_prompt();
    let d = trace_dir("edits");
    let t0 = Instant::now();
    let log = s.start_trace(&d, regina_terminal::trace::TraceOptions { label: "claude".into(), text: false }, t0).unwrap();
    claude_line(&mut s, "fix the bug", 11, t0);
    // Ctrl+W, Ctrl+A, Delete: each drawn in the frame it is typed in, before any echo.
    press(&mut s, b"\x17", t0);
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} fix the");
    press(&mut s, b"\x01", t0);
    assert_eq!(caret_col(&s.frame(), 20), Some(2), "Ctrl+A: the caret at the input's start");
    press(&mut s, b"\x1b[3~", t0);
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} ix the");
    // A redraw of the old line in between (late): no flicker.
    claude_line(&mut s, "fix the bug", 11, t0);
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} ix the");
    // The program catches up: confirmed, nothing drawn early any more.
    pty(&mut s, RAW, 4, t0);
    claude_line(&mut s, "ix the ", 0, t0);
    assert!(predicted(&s.frame()).is_empty());
    // Ctrl+E and Backspace, then the program draws a line of its own: the client's stays until
    // the settle window passed, then the program's is shown.
    let t1 = t0 + Duration::from_millis(100);
    press(&mut s, b"\x05", t1);
    press(&mut s, b"\x7f", t1);
    pty(&mut s, RAW, 6, t1);
    claude_line(&mut s, "zzz", 3, t1);
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} ix the", "kept over a differing frame");
    s.tick(t1 + regina_echo_settle() - Duration::from_millis(1));
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} ix the");
    s.tick(t1 + regina_echo_settle());
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} zzz", "corrected to the program's line");
    let report = s.stop_trace(t1 + Duration::from_secs(3), "test").unwrap();
    let keys: Vec<serde_json::Value> =
        std::fs::read_to_string(&log).unwrap().lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).filter(|e| e["ev"] == "key").collect();
    let edits: Vec<&str> = keys.iter().filter_map(|k| k["edit"].as_str()).collect();
    assert_eq!(edits, ["word_rubout", "home", "delete", "end", "backspace"]);
    assert!(keys.iter().all(|k| k["predicted"] == true), "{keys:?}");
    let r = std::fs::read_to_string(&report).unwrap();
    eprintln!("{r}");
    assert!(r.contains("editing keys: 5 (5 executed in the client at once)"), "{r}");
    assert!(r.contains("backspace 1/1, delete 1/1, end 1/1, home 1/1, word_rubout 1/1"), "{r}");
    assert!(r.contains("corrected after the settle window: 1"), "{r}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_settle_window_follows_the_setting() {
    let mut s = agent_prompt();
    let set = Settings { prediction_settle: Duration::from_millis(500), ..Settings::default() };
    s.set_settings(set);
    let now = Instant::now();
    s.send_bytes(b"\x1b[O", now);
    pty(&mut s, RAW, 2, now);
    claude_line(&mut s, "abc", 3, now);
    press(&mut s, b"\x7f", now);
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} ab");
    claude_line(&mut s, "xyz", 3, now);
    s.tick(now + Duration::from_millis(500));
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} xyz");
}

fn regina_echo_settle() -> Duration {
    Settings::default().prediction_settle
}

/// The cells two frames show differently, as a person sees them (the predicted mark aside), and
/// whether the cursor moved.
fn visible_changes(a: &Frame, b: &Frame) -> (usize, bool) {
    let seen = |f: &Frame, c: u16, r: u16| {
        let mut x = f.cell(c, r).unwrap().clone();
        x.attrs.set(Attrs::PREDICTED, false);
        x
    };
    let cells = (0..a.rows).flat_map(|r| (0..a.cols).map(move |c| (c, r))).filter(|&(c, r)| seen(a, c, r) != seen(b, c, r)).count();
    (cells, a.cursor != b.cursor)
}

#[test]
fn a_late_echo_of_keys_drawn_at_once_changes_no_cell_and_is_no_correction() {
    let mut s = agent_prompt();
    let d = trace_dir("late-echo");
    let t0 = Instant::now();
    s.start_trace(&d, regina_terminal::trace::TraceOptions { label: "claude".into(), text: false }, t0).unwrap();
    claude_line(&mut s, "abc", 3, t0);
    press(&mut s, b"d", t0);
    press(&mut s, b"e", t0);
    let drawn = s.frame();
    assert_eq!(row_text(&drawn, 20), "\u{276f} abcde");
    pty(&mut s, RAW, 3, t0);
    // The echo of the first key only: nothing that shows changes.
    claude_line(&mut s, "abcd", 4, t0 + Duration::from_millis(100));
    assert_eq!(visible_changes(&drawn, &s.frame()), (0, false), "a partial echo paints nothing");
    // The program lags past the settle window: the keys stay as they are, and its echo, when it
    // comes, is the same cells.
    s.tick(t0 + Duration::from_secs(3));
    assert_eq!(visible_changes(&drawn, &s.frame()), (0, false), "not taken back at the settle window");
    claude_line(&mut s, "abcde", 5, t0 + Duration::from_secs(3));
    let after = s.frame();
    assert!(predicted(&after).is_empty(), "confirmed: the program's own cells now");
    assert_eq!(visible_changes(&drawn, &after), (0, false), "the late echo paints nothing");
    let report = std::fs::read_to_string(s.stop_trace(t0 + Duration::from_secs(4), "test").unwrap()).unwrap();
    assert!(report.contains("corrected after the settle window: 0"), "{report}");
    assert!(report.contains("predictions dropped: 0"), "{report}");
    assert!(report.contains("key to local paint"), "{report}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn partial_reconciliation_preserves_styled_prefix_and_genuine_diff_updates() {
    let mut s = agent_prompt();
    let t0 = Instant::now();
    // Agent draws a prompt with a colored (cyan) confirmed prefix "abc" and inverse caret.
    data(&mut s, "\x1b[?2026h\x1b[21;1H\x1b[2K\u{276f} \x1b[36mabc\x1b[0m\x1b[7m \x1b[27m\x1b[21;6H\x1b[?2026l".as_bytes(), t0);
    let prefix_fg = s.frame().cell(2, 20).unwrap().fg;
    // Type "de" instantly: predicted suffix renders immediately while confirmed prefix keeps its cyan fg.
    press(&mut s, b"d", t0);
    press(&mut s, b"e", t0);
    let drawn = s.frame();
    assert_eq!(row_text(&drawn, 20), "\u{276f} abcde");
    assert_eq!(drawn.cell(2, 20).unwrap().fg, prefix_fg, "confirmed prefix keeps its remote styling");
    // Partial echo of "d" with same styling: visually identical to drawn frame (zero flicker).
    data(&mut s, "\x1b[?2026h\x1b[21;1H\x1b[2K\u{276f} \x1b[36mabc\x1b[0md\x1b[7m \x1b[27m\x1b[21;7H\x1b[?2026l".as_bytes(), t0 + Duration::from_millis(50));
    let partial = s.frame();
    assert!(drawn.visually_eq(&partial), "partial prefix echo must be visually identical");
    // Full echo of "de": visually identical to drawn frame (zero flicker when overlay clears).
    data(&mut s, "\x1b[?2026h\x1b[21;1H\x1b[2K\u{276f} \x1b[36mabc\x1b[0mde\x1b[7m \x1b[27m\x1b[21;8H\x1b[?2026l".as_bytes(), t0 + Duration::from_millis(100));
    let confirmed = s.frame();
    assert!(predicted(&confirmed).is_empty());
    assert!(drawn.visually_eq(&confirmed), "full confirmation must be visually identical");
    // Genuine diff (remote rewrites the line to "xyz"): reconciles cleanly after settle window without freezing.
    press(&mut s, b"f", t0 + Duration::from_millis(120));
    assert_eq!(row_text(&s.frame(), 20), "\u{276f} abcdef");
    claude_line(&mut s, "xyz", 3, t0 + Duration::from_millis(200));
    s.tick(t0 + Duration::from_secs(3));
    let after_diff = s.frame();
    assert!(!drawn.visually_eq(&after_diff), "genuine diff must update the frame");
    assert_eq!(row_text(&after_diff, 20), "\u{276f} xyz");
}

#[test]
fn a_selection_follows_the_finger_while_a_program_holds_its_redraw() {
    // An agent animating at the line's pace (Claude Code's spinner) leaves a
    // synchronized redraw open at the end of nearly every chunk. The frame the
    // canvas draws is the one kept for the hold, and the selection must move in
    // it at once, not when the next chunk of output arrives.
    let mut s = session(30, 4);
    let t0 = Instant::now();
    data(&mut s, b"$ cat ~/notes/today.md\r\nfirst line\r\nsecond", t0);
    data(&mut s, b"\x1b[?2026h\x1b[4;1Hspin-", t0);
    assert!(s.next_deadline().is_some(), "a redraw is held");
    s.msg(&Msg::SelectStart { col: 8, row: 0, unit: SelectUnit::Word }, t0);
    let f = s.frame();
    assert_eq!(f.selection_text, "~/notes/today.md", "the selection shows in the held frame");
    assert_eq!(f.marks.start, Some((6, 0)));
    s.msg(&Msg::SelectTo { col: 4, row: 1 }, t0);
    let f = s.frame();
    assert_eq!(f.selection_text, "~/notes/today.md\nfirst");
    assert_eq!(f.marks.end, Some((4, 1)), "the moving end follows during the hold");
    s.msg(&Msg::Tap { col: 0, row: 3 }, t0);
    assert!(s.frame().selection_text.is_empty() && s.frame().marks.start.is_none(), "a tap clears it during the hold too");
}

#[test]
fn a_selection_stays_on_its_text_while_output_scrolls_and_old_rows_are_dropped() {
    // A small scrollback fills: the oldest rows are dropped and every row moves up. The selection
    // (and the row ids the canvas draws by) move with the text, until the selected rows are dropped.
    let settings = Settings { scrollback_bytes: 20_000, ..Settings::default() };
    let mut s = TerminalSession::new(30, 4, RecordingLink::new(true), settings).unwrap();
    let t0 = Instant::now();
    // Filled close to where the first rows are dropped, so the selected row is not among them.
    let mut filled = 0;
    while s.frame().scroll.total < 2_700 {
        data(&mut s, format!("filler {filled} xxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        filled += 1;
    }
    data(&mut s, b"target-word here\r\n", t0);
    s.msg(&Msg::SelectStart { col: 2, row: 2, unit: SelectUnit::Word }, t0);
    assert_eq!(s.selection_text().as_deref(), Some("target-word"));
    let first = s.frame();
    // Output below the scrollback's limit: the rows keep their numbers.
    for i in 0..20 {
        data(&mut s, format!("more {i}\r\n").as_bytes(), t0);
    }
    assert_eq!(s.selection_text().as_deref(), Some("target-word"));
    assert_eq!(s.frame().sel, first.sel, "nothing dropped: the same rows");
    // Past it: rows are dropped off the top and the selection follows its text.
    let mut dropped = false;
    for i in 0..20_000 {
        data(&mut s, format!("output {i} xxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        let f = s.frame();
        if f.row_base != 0 && !dropped {
            dropped = true;
            assert_eq!(s.selection_text().as_deref(), Some("target-word"), "chunk {i}: the selection kept its text");
            let ((row, _), _) = f.sel.unwrap();
            let ((was, _), _) = first.sel.unwrap();
            assert_eq!(row as i64 + f.row_base, was as i64, "the row id is the one the canvas drew it at");
        }
        if s.selection_text().is_none() {
            break;
        }
        assert_eq!(s.selection_text().as_deref(), Some("target-word"), "chunk {i}");
    }
    assert!(dropped, "the scrollback never dropped a row");
    // In the end its own rows were dropped: nothing is selected, never another text.
    assert_eq!(s.selection_text(), None);
}

#[test]
fn a_press_made_before_old_rows_were_dropped_lands_on_the_text_under_the_finger() {
    // No selection yet: the canvas pressed a row of the view it drew, then the program's output filled
    // the scrollback and its oldest rows were dropped before the press arrived. The row id the canvas
    // sent still names the text it showed.
    let settings = Settings { scrollback_bytes: 20_000, ..Settings::default() };
    let mut s = TerminalSession::new(30, 4, RecordingLink::new(true), settings).unwrap();
    let t0 = Instant::now();
    let mut i = 0;
    while s.frame().scroll.total < 2_700 {
        data(&mut s, format!("filler {i} xxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        i += 1;
    }
    data(&mut s, b"pressed-word\r\nnext\r\n", t0);
    let shown = s.frame();
    assert_eq!(shown.row_text(1), "pressed-word");
    let top = shown.scroll.offset as i64 + shown.row_base;
    // Output until rows are dropped, with the press still on its way.
    let mut more = 0;
    while s.frame().row_base == shown.row_base {
        data(&mut s, format!("output {more} xxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        more += 1;
        assert!(more < 20_000, "no row was ever dropped");
    }
    s.msg_from(&Msg::SelectStart { col: 3, row: 1, unit: SelectUnit::Word }, Some((top, 1)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("pressed-word"));
}

#[test]
fn a_canvas_message_selects_what_the_canvas_showed_and_is_acknowledged() {
    // The canvas pressed row 1 of the view it drew; output scrolled the view by two rows before the
    // message arrived. The cell is the one under the finger, by the row id the canvas sent.
    let mut s = session(20, 4);
    let t0 = Instant::now();
    for i in 0..8 {
        data(&mut s, format!("row-{i}\r\n").as_bytes(), t0);
    }
    let shown = s.frame();
    let top = shown.scroll.offset as i64 + shown.row_base;
    assert_eq!(shown.row_text(1), "row-6");
    data(&mut s, b"row-8\r\nrow-9\r\n", t0);
    assert_eq!(s.frame().row_text(1), "row-8", "the view moved on");
    s.msg_from(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, Some((top, 7)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-6"));
    assert_eq!(s.frame().sel_ack, 7);
    s.msg_from(&Msg::SelectTo { col: 4, row: 2 }, Some((top, 8)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-6\nrow-7"));
    s.msg_from(&Msg::SelectDone, Some((top, 9)), t0);
    assert_eq!(s.frame().sel_ack, 9);
    // A message without one (the view's own, the text grid's) uses the view as it is.
    s.msg(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-8"));
    assert_eq!(s.frame().sel_ack, 9);
}

/// A session whose small scrollback is filled close to where its oldest rows are dropped.
fn nearly_full(t0: Instant) -> S {
    let settings = Settings { scrollback_bytes: 20_000, ..Settings::default() };
    let mut s = TerminalSession::new(30, 4, RecordingLink::new(true), settings).unwrap();
    let mut i = 0;
    while s.frame().scroll.total < 2_700 {
        data(&mut s, format!("filler {i} xxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        i += 1;
    }
    s
}

#[test]
fn a_frame_kept_for_a_redraw_names_its_own_rows_while_old_rows_are_dropped_under_it() {
    // A program holds its redraw open (an agent's spinner) while its output fills the scrollback: the
    // frame the canvas draws is the one kept for the hold, and the selection's range and row ids must name
    // that frame's rows, not the rows as they are after the drops.
    let t0 = Instant::now();
    let mut s = nearly_full(t0);
    data(&mut s, b"target-word here\r\nnext\r\n", t0);
    data(&mut s, b"\x1b[?2026hspin", t0);
    let held = s.frame();
    let row = (0..held.rows).find(|&r| held.row_text(r) == "target-word here").expect("the target is shown");
    let top = held.scroll.offset as i64 + held.row_base;
    // Output under the hold until rows are dropped off the top. The kept frame does not move, so a twin
    // session fed the same output (with no hold) says how much that takes.
    let mut twin = nearly_full(t0);
    data(&mut twin, b"target-word here\r\nnext\r\n", t0);
    let base = twin.frame().row_base;
    let line = |i: usize| format!("out {i} xxxxxxxxxxxxxxxxxxxxxxxx\r\n");
    let mut more = 0;
    while twin.frame().row_base == base {
        data(&mut twin, line(more).as_bytes(), t0);
        more += 1;
        assert!(more < 20_000, "no row was ever dropped");
    }
    for i in 0..more + 3 {
        data(&mut s, line(i).as_bytes(), t0);
    }
    s.msg_from(&Msg::SelectStart { col: 2, row, unit: SelectUnit::Word }, Some((top, 1)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("target-word"));
    let f = s.frame();
    assert!(s.next_deadline().is_some(), "still held");
    assert_eq!(f.row_text(row), "target-word here", "the kept frame");
    assert_eq!(f.row_base, held.row_base, "the kept frame's rows keep their base");
    assert_eq!(f.sel, Some(((held.scroll.offset + row as u64, 0), (held.scroll.offset + row as u64, 10))));
    assert_eq!(f.marks.start, Some((0, row)));
    let mut painted = f.clone();
    painted.paint_selection(f.sel);
    let shown: String = painted.row(row).iter().filter(|c| c.attrs.has(Attrs::SELECTED)).map(|c| c.text.as_str()).collect();
    assert_eq!(shown, "target-word");
}

#[test]
fn output_that_wipes_the_scrollback_ends_the_selection_and_retires_its_rows() {
    for wipe in [&b"\x1bc"[..], b"\x1b[H\x1b[2J\x1b[3J"] {
        let mut s = session(20, 4);
        let t0 = Instant::now();
        for i in 0..10 {
            data(&mut s, format!("row-{i}\r\n").as_bytes(), t0);
        }
        let shown = s.frame();
        let top = shown.scroll.offset as i64 + shown.row_base;
        s.msg_from(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, Some((top, 1)), t0);
        assert_eq!(s.selection_text().as_deref(), Some("row-8"));
        data(&mut s, wipe, t0);
        data(&mut s, b"fresh\r\n", t0);
        assert_eq!(s.selection_text(), None, "{wipe:?}: never another text");
        assert_eq!(s.frame().sel, None);
        // A press made on the view from before lands on nothing, not on what now has its numbers.
        s.msg_from(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, Some((top, 2)), t0);
        assert_eq!(s.selection_text(), None, "{wipe:?}");
        assert_eq!(s.frame().sel_ack, 2);
    }
}

#[test]
fn a_press_on_rows_dropped_before_it_arrived_selects_nothing() {
    let t0 = Instant::now();
    let mut s = nearly_full(t0);
    let shown = s.frame();
    // The canvas showed the oldest rows (scrolled to the very top).
    let top = shown.row_base;
    let mut more = 0;
    while s.frame().row_base == shown.row_base {
        data(&mut s, format!("out {more} xxxxxxxxxxxxxxxxxxxxxxxx\r\n").as_bytes(), t0);
        more += 1;
        assert!(more < 20_000, "no row was ever dropped");
    }
    s.msg_from(&Msg::SelectStart { col: 1, row: 0, unit: SelectUnit::Word }, Some((top, 1)), t0);
    assert_eq!(s.selection_text(), None, "the pressed row is gone: no other row is taken");
}

#[test]
fn a_reflow_retires_the_row_ids_drawn_before_it() {
    let mut s = session(20, 4);
    let t0 = Instant::now();
    for i in 0..10 {
        data(&mut s, format!("row-{i} with some words\r\n").as_bytes(), t0);
    }
    let shown = s.frame();
    let top = shown.scroll.offset as i64 + shown.row_base;
    s.resize(12, 4, (8, 16));
    s.msg_from(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, Some((top, 1)), t0);
    assert_eq!(s.selection_text(), None, "the rows were laid out again: the old numbers name nothing");
    // A message made on the new layout lands where it was made.
    let f = s.frame();
    assert!(f.row_base > shown.row_base);
    let row = (0..f.rows).find(|&r| f.row_text(r).starts_with("row-9")).unwrap();
    s.msg_from(&Msg::SelectStart { col: 1, row, unit: SelectUnit::Word }, Some((f.scroll.offset as i64 + f.row_base, 2)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-9"));
}

#[test]
fn an_erased_screen_ends_a_selection_on_it_and_keeps_one_in_the_scrollback() {
    let t0 = Instant::now();
    let mut s = session(20, 4);
    for i in 0..10 {
        data(&mut s, format!("row-{i}\r\n").as_bytes(), t0);
    }
    // On the screen: erased with it.
    s.msg(&Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }, t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-8"));
    data(&mut s, b"\x1b[H\x1b[2J", t0);
    assert_eq!(s.selection_text(), None);
    // In the scrollback: the screen's erase leaves it on its text.
    let f = s.frame();
    let top = f.row_base;
    s.msg_from(&Msg::SelectStart { col: 1, row: 0, unit: SelectUnit::Word }, Some((top, 1)), t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-0"));
    data(&mut s, b"\x1b[H\x1b[2Jfresh\r\n", t0);
    assert_eq!(s.selection_text().as_deref(), Some("row-0"));
}

#[test]
fn resumed_stream_clears_ended_and_accepts_input() {
    let mut s = session(40, 4);
    let now = Instant::now();
    s.ingest(StreamEvent::Closed("gone".into()), now);
    assert_eq!(s.ended(), Some("gone"));
    s.ingest(StreamEvent::Resumed, now);
    assert_eq!(s.ended(), None, "Resumed must clear ended so typing works again");
    s.link_mut().take();
    s.key("KeyA", "a", 0, KeyAction::Down, now);
    assert!(s.link().sent.iter().any(|x| matches!(x, Sent::Input(_, b) if b == b"a")), "input sent after resume");
}

#[test]
fn focus_loss_clears_pending_osc52_clipboard_write() {
    let mut s = session(40, 4);
    let now = Instant::now();
    assert!(s.is_focused());
    // Base64 of "secret".
    data(&mut s, b"\x1b]52;c;c2VjcmV0\x07", now);
    // Losing focus drops any untaken OSC 52 write so it cannot fire later.
    s.focus(false);
    assert!(!s.is_focused());
    assert_eq!(s.take_clipboard_write(), None);

    // Regaining focus accepts a fresh OSC 52 write.
    s.focus(true);
    assert!(s.is_focused());
    data(&mut s, b"\x1b]52;c;ZnJlc2g=\x07", now);
    assert_eq!(s.take_clipboard_write().as_deref(), Some("fresh"));
}

#[test]
fn codex_alt_screen_clear_before_sync_redraw_never_flashes_blank() {
    // Reproduces Codex CLI's alt-screen render sequence across split TCP/PTY reads:
    // an unsynchronized `ESC [ 1 ; 1 H ESC [ J` arrives before `ESC [ ? 2026 h` + redraw.
    let mut s = session(40, 6);
    let t0 = Instant::now();
    data(&mut s, b"\x1b[?1049h\x1b[1;1HOpenAI Codex\x1b[5;1H> prompt", t0);
    assert_eq!(s.frame().row_text(0), "OpenAI Codex");

    // Chunk 1: unsynchronized full-screen clear (Codex's terminal.clear()).
    data(&mut s, b"\x1b[1;1H\x1b[J", t0 + Duration::from_millis(1));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "must not flash blank after clear");

    // Chunk 2: title spinner update while screen is still blank.
    data(&mut s, b"\x1b]0;\xe2\xa0\x8b project\x07", t0 + Duration::from_millis(2));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "title update must not drop held frame");

    // Chunk 3: second clear before synchronized redraw begins.
    data(&mut s, b"\x1b[1;1H\x1b[J", t0 + Duration::from_millis(3));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "repeated clear must keep last non-blank frame");

    // Chunk 4: synchronized redraw opens while the underlying grid is blank.
    data(&mut s, b"\x1b[?2026h\x1b[?25l", t0 + Duration::from_millis(4));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "opening mode 2026 must preserve pre-clear frame");

    // Chunk 5: partial redraw inside mode 2026.
    data(&mut s, b"\x1b[1;1HOpenAI Codex v2", t0 + Duration::from_millis(5));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "partial sync frame stays held");

    // Chunk 6: rest of redraw + end synchronized update.
    data(&mut s, b"\x1b[5;1H> updated\x1b[?25h\x1b[?2026l", t0 + Duration::from_millis(6));
    let f = s.frame();
    assert_eq!(f.row_text(0), "OpenAI Codex v2");
    assert_eq!(f.row_text(4), "> updated");
}

#[test]
fn codex_inline_clear_and_sync_open_in_same_chunk_never_flashes_blank() {
    // Reproduces Codex CLI's inline-mode sequence where `ESC [ 2 J ESC [ 3 J` precedes
    // `ESC [ ? 2026 h` in the very same read chunk, followed by the redraw in later chunks.
    let mut s = session(40, 6);
    let t0 = Instant::now();
    data(&mut s, b"OpenAI Codex\r\n> existing line", t0);
    assert_eq!(s.frame().row_text(0), "OpenAI Codex");

    // Clear + open sync update in one chunk (no closing `ESC [ ? 2026 l` yet).
    data(&mut s, b"\x1b[2J\x1b[3J\x1b[2J\x1b[3J\x1b[?2026h", t0 + Duration::from_millis(1));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "must hold pre-clear frame, not blank post-clear grid");

    // Erase-below and partial content while mode 2026 is active.
    data(&mut s, b"\x1b[1;1H\x1b[J\x1b[1;1HNew frame", t0 + Duration::from_millis(2));
    assert_eq!(s.frame().row_text(0), "OpenAI Codex", "still held until mode 2026 closes");

    // Sync update closes: new content appears atomically.
    data(&mut s, b"\r\n> next\x1b[?2026l", t0 + Duration::from_millis(3));
    let f = s.frame();
    assert_eq!(f.row_text(0), "New frame");
    assert_eq!(f.row_text(1), "> next");
}

#[test]
fn split_and_combined_dec_2026_sequences_never_flash_blank() {
    // 1. `ESC [ ? 2026 h` split across two byte chunks.
    let mut s = session(40, 4);
    let t0 = Instant::now();
    data(&mut s, b"stable content\x1b[?202", t0);
    assert_eq!(s.frame().row_text(0), "stable content");

    data(&mut s, b"6h\x1b[2J\x1b[Hpartial", t0 + Duration::from_millis(1));
    assert_eq!(s.frame().row_text(0), "stable content", "split DECSET 2026 must still hold pre-update frame");

    data(&mut s, b" finished\x1b[?2026l", t0 + Duration::from_millis(2));
    assert_eq!(s.frame().row_text(0), "partial finished");

    // 2. Combined DECSET parameter list (`ESC [ ? 25 ; 2026 h`).
    data(&mut s, b"\x1b[?25;2026h\x1b[2J\x1b[Hhalf-combined", t0 + Duration::from_millis(3));
    assert_eq!(s.frame().row_text(0), "partial finished", "combined DECSET 2026 must hold pre-update frame");

    data(&mut s, b" done\x1b[?25;2026l", t0 + Duration::from_millis(4));
    assert_eq!(s.frame().row_text(0), "half-combined done");
}

#[test]
fn genuine_clear_without_redraw_releases_after_clear_hold() {
    let mut s = session(40, 4);
    let t0 = Instant::now();
    data(&mut s, b"before clear", t0);
    assert_eq!(s.frame().row_text(0), "before clear");

    // Screen cleared with no follow-up output: held briefly, then released cleanly.
    data(&mut s, b"\x1b[H\x1b[2J", t0);
    assert_eq!(s.frame().row_text(0), "before clear");
    assert_eq!(s.next_deadline(), Some(t0 + CLEAR_HOLD));
    assert!(!s.tick(t0 + CLEAR_HOLD - Duration::from_millis(1)).frame);
    assert!(s.tick(t0 + CLEAR_HOLD).frame);
    assert_eq!(s.frame().row_text(0), "");
    assert_eq!(s.next_deadline(), None);
}
