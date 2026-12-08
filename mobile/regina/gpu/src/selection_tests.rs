//! The selection is the canvas's own while it is placed: the highlight follows the pointer in the input
//! event that moved it, whatever stands between the canvas and the terminal's next frame (the view's message
//! queue, the data crate, the plan, a remote program's output). The canvas is driven here against a real
//! terminal session over a line that delays each message and each frame, or never answers.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use exact_gpu::{InputEvent, PointerKind, PointerPhase, Surface, Value};
use regina_frame::gesture::LONG_PRESS_MS;
use regina_frame::{Attrs, Frame};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

use crate::Terminal;

/// The round trip simulated: 150 ms, half each way.
const RTT_MS: f64 = 150.0;

/// A canvas and a session with a line between them.
struct Rig {
    t: Terminal,
    s: TerminalSession<RecordingLink>,
    /// Each way's delay in ms; `None`: nothing gets through (a blocked core, a stalled view).
    delay: Option<f64>,
    to_session: VecDeque<(f64, String)>,
    to_canvas: VecDeque<(f64, String)>,
    t0: Instant,
    now: f64,
    /// When each frame the canvas bound was made, by the session's clock.
    bound: Vec<(f64, Frame)>,
}

impl Rig {
    fn new(text: &str) -> Rig {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 200.0);
        let l = t.layout.unwrap();
        let mut s = TerminalSession::new(l.cols, l.rows, RecordingLink::new(true), Settings::default()).unwrap();
        let t0 = Instant::now();
        s.ingest(StreamEvent::Data(text.as_bytes().to_vec()), t0);
        let mut r = Rig { t, s, delay: Some(0.0), to_session: VecDeque::new(), to_canvas: VecDeque::new(), t0, now: 0.0, bound: Vec::new() };
        let f = r.s.frame();
        r.bind(f);
        r.pump();
        r
    }

    fn bind(&mut self, f: Frame) {
        self.t.bind(
            &[Value::str(&f.encode()), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")],
            None,
        )
        .unwrap();
        self.bound.push((self.now, f));
    }

    fn at(&self) -> Instant {
        self.t0 + Duration::from_micros((self.now * 1000.0) as u64)
    }

    /// Takes the canvas's messages and moves along the line whatever has waited long enough.
    fn pump(&mut self) {
        for m in self.t.messages() {
            self.to_session.push_back((self.now, m));
        }
        let Some(d) = self.delay else { return };
        while self.to_session.front().is_some_and(|(at, _)| at + d <= self.now) {
            let (_, text) = self.to_session.pop_front().unwrap();
            let (msg, origin) = regina_frame::msg::split_origin(&text);
            let Some(msg) = regina_frame::Msg::parse(msg) else { continue };
            let at = self.at();
            self.s.msg_from(&msg, origin, at);
            self.to_canvas.push_back((self.now, self.s.frame().encode()));
        }
        while self.to_canvas.front().is_some_and(|(at, _)| at + d <= self.now) {
            let (_, coded) = self.to_canvas.pop_front().unwrap();
            self.bind(Frame::decode(&coded).unwrap());
        }
    }

    /// Lets `ms` pass, a millisecond at a time.
    fn wait(&mut self, ms: f64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 1.0;
            self.pump();
        }
    }

    /// The program prints `text`; its frame reaches the canvas after the line's delay.
    fn output(&mut self, text: &str) {
        let at = self.at();
        self.s.ingest(StreamEvent::Data(text.as_bytes().to_vec()), at);
        self.to_canvas.push_back((self.now, self.s.frame().encode()));
    }

    /// The centre of a cell of the canvas's grid, in points.
    fn xy(&self, col: u16, row: u16) -> (f32, f32) {
        let l = self.t.layout.unwrap();
        (l.origin.0 + (col as f32 + 0.5) * l.cell_w, l.origin.1 + (row as f32 + 0.5) * l.cell_h)
    }

    fn mouse(&mut self, phase: PointerPhase, (x, y): (f32, f32), buttons: u32, shift: bool) {
        self.t.input(&InputEvent::Pointer {
            id: 0,
            phase,
            x,
            y,
            dx: 0.0,
            dy: 0.0,
            kind: PointerKind::Mouse,
            buttons,
            shift_key: shift,
            ctrl_key: false,
            alt_key: false,
            meta_key: false,
            at_ms: self.now,
        });
    }

    fn finger(&mut self, phase: PointerPhase, (x, y): (f32, f32)) {
        self.t.input(&InputEvent::Pointer {
            id: 7,
            phase,
            x,
            y,
            dx: 0.0,
            dy: 0.0,
            kind: PointerKind::Touch,
            buttons: 0,
            shift_key: false,
            ctrl_key: false,
            alt_key: false,
            meta_key: false,
            at_ms: self.now,
        });
    }
}

/// The text of the cells a frame draws selected, rows joined with newlines (each row's trailing blanks dropped).
fn selected_text(f: &Frame) -> String {
    let mut rows = Vec::new();
    for r in 0..f.rows {
        let s: String = f.row(r).iter().filter(|c| c.attrs.has(Attrs::SELECTED) && !c.attrs.has(Attrs::WIDE_TAIL)).map(|c| if c.text.is_empty() { " " } else { c.text.as_str() }).collect();
        if !s.is_empty() {
            rows.push(s.trim_end().to_string());
        }
    }
    rows.join("\n")
}

/// The last selected cell a frame draws, in the viewport.
fn last_selected(f: &Frame) -> Option<(u16, u16)> {
    (0..f.rows).rev().find_map(|r| (0..f.cols).rev().find(|&c| f.cell(c, r).unwrap().attrs.has(Attrs::SELECTED)).map(|c| (c, r)))
}

#[test]
fn a_mouse_drag_is_highlighted_in_the_event_that_moved_it_over_a_150ms_round_trip() {
    let mut r = Rig::new("$ ls\r\nalpha beta gamma delta\r\nepsilon zeta eta theta\r\niota kappa\r\n");
    r.delay = Some(RTT_MS / 2.0);
    r.mouse(PointerPhase::Down, r.xy(0, 1), 1, false);
    r.pump();
    let mut local_ms = Vec::new();
    let mut frame_ms = Vec::new();
    let path = [(3, 1), (8, 1), (14, 1), (20, 1), (4, 2), (11, 2), (17, 2), (21, 2), (6, 3)];
    for &(col, row) in &path {
        r.wait(16.0);
        let moved = r.now;
        r.mouse(PointerPhase::Move, r.xy(col, row), 1, false);
        // Same event, no frame: the canvas already draws the selection to the pointer.
        assert_eq!(last_selected(r.t.drawn()), Some((col, row)), "the highlight is at ({col}, {row}) in the event's frame");
        local_ms.push(0.0);
        r.pump();
        // What a canvas drawing only the terminal's frames would show: the first frame to reach this cell.
        let seen = r.bound.len();
        let mut waited = 0.0;
        while waited < 1000.0 {
            if r.bound[seen..].iter().any(|(_, f)| f.sel.is_some_and(|(_, b)| b == (f.scroll.offset + row as u64, col))) {
                break;
            }
            r.wait(1.0);
            waited += 1.0;
        }
        frame_ms.push(r.now - moved);
        // The highlight never went back to an older frame's while the button is down.
        assert_eq!(last_selected(r.t.drawn()), Some((col, row)));
    }
    r.mouse(PointerPhase::Up, r.xy(6, 3), 0, false);
    r.pump();
    let held = selected_text(r.t.drawn());
    assert_eq!(held, "alpha beta gamma delta\nepsilon zeta eta theta\niota ka");
    r.wait(RTT_MS + 5.0);
    // The terminal caught up: its own selection is drawn, the same cells, and its text is what is copied.
    assert!(r.t.local.is_none(), "the canvas gave way to the terminal's selection");
    assert_eq!(selected_text(r.t.drawn()), held);
    assert_eq!(r.s.selection_text().as_deref(), Some("alpha beta gamma delta\nepsilon zeta eta theta\niota ka"));
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    eprintln!(
        "selection drag over a {RTT_MS} ms round trip: highlight {:.0} ms after the pointer (canvas), {:.0} ms by the terminal's frames (min {:.0}, max {:.0})",
        mean(&local_ms),
        mean(&frame_ms),
        frame_ms.iter().cloned().fold(f64::MAX, f64::min),
        frame_ms.iter().cloned().fold(0.0, f64::max)
    );
    assert!(frame_ms.iter().all(|ms| *ms >= RTT_MS), "the frames take the round trip: {frame_ms:?}");
}

#[test]
fn a_blocked_line_never_holds_the_highlight_and_the_copy_matches_once_it_flows() {
    let mut r = Rig::new("first line here\r\nsecond line here\r\nthird\r\n");
    r.delay = None;
    let frames = r.bound.len();
    r.mouse(PointerPhase::Down, r.xy(6, 0), 1, false);
    for (c, row) in [(9, 0), (2, 1), (10, 1)] {
        r.now += 16.0;
        r.mouse(PointerPhase::Move, r.xy(c, row), 1, false);
        r.pump();
        assert_eq!(last_selected(r.t.drawn()), Some((c, row)));
    }
    r.mouse(PointerPhase::Up, r.xy(10, 1), 0, false);
    r.pump();
    assert_eq!(r.bound.len(), frames, "nothing came back from the terminal");
    let drawn = selected_text(r.t.drawn());
    assert_eq!(drawn, "line here\nsecond line");
    // Moves the view had not taken yet were folded into the newest: the queue stays short.
    assert!(r.to_session.iter().filter(|(_, m)| m.starts_with("select-to ")).count() <= 3);
    r.delay = Some(10.0);
    r.wait(30.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("line here\nsecond line"), "Copy reads what was drawn");
    assert_eq!(selected_text(r.t.drawn()), drawn);
}

#[test]
fn a_selection_over_a_wrapped_line_is_drawn_on_both_rows_and_copied_as_one_line() {
    let l = Rig::new("").t.layout.unwrap();
    let long: String = (0..l.cols as usize + 10).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let mut r = Rig::new(&format!("{long}\r\nnext\r\n"));
    r.delay = Some(RTT_MS / 2.0);
    r.mouse(PointerPhase::Down, r.xy(l.cols - 5, 0), 1, false);
    r.now += 16.0;
    r.mouse(PointerPhase::Move, r.xy(3, 1), 1, false);
    assert_eq!(last_selected(r.t.drawn()), Some((3, 1)));
    assert!(r.t.drawn().cell(l.cols - 1, 0).unwrap().attrs.has(Attrs::SELECTED), "the wrapped row is selected to its edge");
    r.mouse(PointerPhase::Up, r.xy(3, 1), 0, false);
    r.wait(RTT_MS + 5.0);
    assert_eq!(r.s.selection_text().unwrap(), long[l.cols as usize - 5..l.cols as usize + 4], "no line break where the row wraps");
}

#[test]
fn output_scrolling_the_view_during_a_drag_keeps_the_highlight_on_its_text() {
    let mut r = Rig::new("$ make\r\ntarget-word built\r\n");
    r.delay = Some(RTT_MS / 2.0);
    // A double click selects the word; the drag goes on by words.
    r.mouse(PointerPhase::Down, r.xy(2, 1), 1, false);
    r.mouse(PointerPhase::Up, r.xy(2, 1), 0, false);
    r.now += 50.0;
    r.mouse(PointerPhase::Down, r.xy(2, 1), 1, false);
    assert_eq!(selected_text(r.t.drawn()), "target-word", "the word, at once");
    r.pump();
    // The program prints a screenful while the button is down: the view moves up under the pointer.
    let rows = r.t.layout.unwrap().rows;
    for i in 0..rows {
        r.output(&format!("progress {i}\r\n"));
        r.wait(5.0);
        assert_eq!(selected_text(r.t.drawn()), "target-word", "after {i} lines: the highlight stays on its text");
    }
    r.wait(RTT_MS);
    r.mouse(PointerPhase::Up, r.xy(2, 1), 0, false);
    r.wait(RTT_MS + 5.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("target-word"));
}

#[test]
fn a_program_with_the_mouse_gets_the_drag_and_shift_selects_locally() {
    // The program asked for button and motion reports (tmux, vim, htop).
    let mut r = Rig::new("pane one\r\npane two\r\n\x1b[?1002h");
    r.delay = Some(RTT_MS / 2.0);
    r.mouse(PointerPhase::Down, r.xy(1, 0), 1, false);
    r.now += 16.0;
    r.mouse(PointerPhase::Move, r.xy(6, 1), 1, false);
    r.mouse(PointerPhase::Up, r.xy(6, 1), 0, false);
    let sent = r.t.messages();
    assert!(sent.iter().any(|m| m.starts_with("mouse press left")), "{sent:?}");
    assert!(!sent.iter().any(|m| m.starts_with("select")), "{sent:?}");
    assert_eq!(selected_text(r.t.drawn()), "", "nothing is selected over the program's own drag");
    // With Shift the terminal selects, and the highlight is there at once.
    r.now += 100.0;
    r.mouse(PointerPhase::Down, r.xy(1, 0), 1, true);
    r.now += 16.0;
    r.mouse(PointerPhase::Move, r.xy(5, 1), 1, true);
    assert_eq!(selected_text(r.t.drawn()), "ane one\npane t");
    let sent = r.t.messages();
    assert!(!sent.iter().any(|m| m.starts_with("mouse ")), "{sent:?}");
}

#[test]
fn a_long_press_drag_and_a_handle_follow_the_finger_before_the_terminal_answers() {
    let mut r = Rig::new("$ cat ~/notes/today.md\r\nfirst line\r\nsecond line\r\nthird line\r\n");
    r.delay = Some(RTT_MS / 2.0);
    r.finger(PointerPhase::Down, r.xy(8, 0));
    r.now += LONG_PRESS_MS + 10.0;
    r.finger(PointerPhase::Move, r.xy(8, 0));
    assert_eq!(selected_text(r.t.drawn()), "~/notes/today.md", "the long press selects the word at once");
    r.now += 16.0;
    r.finger(PointerPhase::Move, r.xy(3, 1));
    assert_eq!(selected_text(r.t.drawn()), "~/notes/today.md\nfirst", "the drag grows by words");
    r.now += 16.0;
    r.finger(PointerPhase::Move, r.xy(3, 2));
    assert_eq!(selected_text(r.t.drawn()), "~/notes/today.md\nfirst line\nsecond");
    r.finger(PointerPhase::Up, r.xy(3, 2));
    r.wait(RTT_MS + 5.0);
    assert!(r.t.local.is_none());
    // The end handle hangs under the last cell's right edge: grab it and drag it down a row.
    let (c, row) = r.t.drawn().marks.end.unwrap();
    let l = r.t.layout.unwrap();
    let (hx, hy) = (l.origin.0 + (c + 1) as f32 * l.cell_w, l.origin.1 + (row + 1) as f32 * l.cell_h + 2.0);
    r.finger(PointerPhase::Down, (hx, hy));
    r.now += 16.0;
    r.finger(PointerPhase::Move, r.xy(2, 3));
    assert_eq!(selected_text(r.t.drawn()), "~/notes/today.md\nfirst line\nsecond line\nthi", "the handle moved the end at once");
    assert_eq!(r.t.drawn().marks.end, Some((2, 3)), "the handle is drawn under the finger");
    r.now += 16.0;
    r.finger(PointerPhase::Move, r.xy(9, 1));
    assert_eq!(selected_text(r.t.drawn()), "~/notes/today.md\nfirst line", "and back up, shrinking it");
    r.finger(PointerPhase::Up, r.xy(9, 1));
    r.wait(RTT_MS + 5.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("~/notes/today.md\nfirst line"));
    // A tap (away from the handles) drops it at once too.
    r.now += 400.0;
    r.finger(PointerPhase::Down, r.xy(25, 6));
    r.now += 30.0;
    r.finger(PointerPhase::Up, r.xy(25, 6));
    assert_eq!(selected_text(r.t.drawn()), "");
    assert!(r.t.drawn().marks.start.is_none() && r.t.drawn().marks.end.is_none());
}

/// The owner: a selection on the phone "just stays highlighted", nothing offers to copy it. The canvas asks the
/// view for its menu (the phone's selection bar, and its copy) once each time the finger that placed the
/// selection lifts, after a long press's drag and after a handle's, and never while that finger is still down.
#[test]
fn the_view_is_asked_for_the_menu_once_per_lift_and_never_mid_drag() {
    let mut r = Rig::new("$ cat ~/notes/today.md\r\nfirst line\r\nsecond line\r\nthird line\r\n");
    let menus = |m: &[String]| m.iter().filter(|m| *m == "select-menu").count();
    r.finger(PointerPhase::Down, r.xy(8, 0));
    r.now += LONG_PRESS_MS + 10.0;
    r.finger(PointerPhase::Move, r.xy(8, 0));
    let mut sent = r.t.messages();
    for at in [(3, 1), (6, 1), (3, 2)] {
        r.now += 16.0;
        r.finger(PointerPhase::Move, r.xy(at.0, at.1));
        sent.extend(r.t.messages());
    }
    assert_eq!(menus(&sent), 0, "nothing is offered while the finger drags: {sent:?}");
    r.finger(PointerPhase::Up, r.xy(3, 2));
    let lift = r.t.messages();
    assert_eq!(menus(&lift), 1, "{lift:?}");
    assert!(lift.last().is_some_and(|m| m == "select-menu") && lift.iter().any(|m| m.starts_with("select-done")), "{lift:?}");
    r.to_session.extend(sent.into_iter().chain(lift).map(|m| (r.now, m)));
    r.wait(5.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("~/notes/today.md\nfirst line\nsecond"));
    // The end handle moved and let go: asked once more, at the lift, for the new text.
    let (c, row) = r.t.drawn().marks.end.unwrap();
    let l = r.t.layout.unwrap();
    let (hx, hy) = (l.origin.0 + (c + 1) as f32 * l.cell_w, l.origin.1 + (row + 1) as f32 * l.cell_h + 2.0);
    r.finger(PointerPhase::Down, (hx, hy));
    let mut sent = r.t.messages();
    for at in [(4, 3), (8, 3)] {
        r.now += 16.0;
        r.finger(PointerPhase::Move, r.xy(at.0, at.1));
        sent.extend(r.t.messages());
    }
    assert_eq!(menus(&sent), 0, "nothing is offered while a handle moves: {sent:?}");
    r.finger(PointerPhase::Up, r.xy(8, 3));
    let lift = r.t.messages();
    assert_eq!(menus(&lift), 1, "{lift:?}");
    r.to_session.extend(sent.into_iter().chain(lift).map(|m| (r.now, m)));
    r.wait(5.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("~/notes/today.md\nfirst line\nsecond line\nthird lin"));
}

#[test]
fn a_double_tap_on_a_url_selects_it_at_once_and_the_terminal_completes_it() {
    let mut r = Rig::new("open https://example.com/sign-in?code=abc now\r\n");
    r.delay = Some(RTT_MS / 2.0);
    for _ in 0..2 {
        r.finger(PointerPhase::Down, r.xy(12, 0));
        r.now += 40.0;
        r.finger(PointerPhase::Up, r.xy(12, 0));
        r.now += 60.0;
    }
    assert_eq!(selected_text(r.t.drawn()), "https://example.com/sign-in?code=abc", "the URL, in the tap's frame");
    let sent = r.t.messages();
    assert!(sent.iter().any(|m| m == "select-menu"), "the menu still opens: {sent:?}");
    r.to_session.extend(sent.into_iter().map(|m| (r.now, m)));
    r.wait(RTT_MS + 5.0);
    assert_eq!(r.s.selection_text().as_deref(), Some("https://example.com/sign-in?code=abc"));
    assert_eq!(selected_text(r.t.drawn()), "https://example.com/sign-in?code=abc");
}

#[test]
fn a_drag_past_the_top_scrolls_the_scrollback_and_the_selection_takes_the_rows_in() {
    let text: String = (0..60).map(|i| format!("old {i}\r\n")).collect();
    let mut r = Rig::new(&text);
    r.delay = Some(RTT_MS / 2.0);
    let before = r.t.frame.scroll.offset;
    assert!(before > 10, "there is scrollback to scroll into");
    r.mouse(PointerPhase::Down, r.xy(2, 2), 1, false);
    r.now += 16.0;
    // Out above the canvas's grid, the button held.
    let (x, _) = r.xy(2, 0);
    r.mouse(PointerPhase::Move, (x, -10.0), 1, false);
    assert!(r.t.at_edge().is_some_and(|rows| rows < 0));
    let mut sent = Vec::new();
    for _ in 0..5 {
        r.now += crate::EDGE_EVERY_MS;
        r.t.edge_scroll(r.now);
        sent.extend(r.t.messages());
    }
    let scrolled: i32 = sent.iter().filter_map(|m| m.strip_prefix("scroll ")).map(|n| n.parse::<i32>().unwrap()).sum();
    assert!(scrolled <= -5, "{sent:?}");
    // The highlight's moving end is on the row brought in, by row id: in the frame drawn now it is above the view.
    let top = (r.t.pending_top.unwrap().0 - r.t.frame.row_base) as u64;
    assert_eq!(top as i64, before as i64 + scrolled as i64);
    assert!(r.t.drawn().marks.start.is_none(), "the start went up out of the frame still shown");
    r.to_session.extend(sent.into_iter().map(|m| (r.now, m)));
    r.mouse(PointerPhase::Up, (x, -10.0), 0, false);
    r.wait(RTT_MS + 5.0);
    assert_eq!(r.t.frame.scroll.offset, top, "the terminal scrolled where the canvas did");
    // From the row the drag brought in (its column 2 on) down to where it began (row 2 of the first view, to column 2).
    let text = r.s.selection_text().unwrap();
    assert_eq!(text.lines().next(), Some(format!("d {top}").as_str()), "{text:?}");
    assert_eq!(text.lines().last(), Some("old"), "{text:?}");
    assert_eq!(text.lines().count() as u64, before + 2 - top + 1, "{text:?}");
    assert_eq!(r.t.drawn().marks.start, Some((r.s.frame().sel.unwrap().0.1, 0)), "drawn from the top row of the view");
}

#[test]
fn back_over_the_grid_after_an_edge_scroll_the_pointer_selects_the_text_drawn_under_it() {
    let text: String = (0..60).map(|i| format!("old {i}\r\n")).collect();
    let mut r = Rig::new(&text);
    r.delay = Some(RTT_MS / 2.0);
    r.mouse(PointerPhase::Down, r.xy(2, 2), 1, false);
    r.now += 16.0;
    let (x, _) = r.xy(2, 0);
    r.mouse(PointerPhase::Move, (x, -10.0), 1, false);
    for _ in 0..3 {
        r.now += crate::EDGE_EVERY_MS;
        r.t.edge_scroll(r.now);
    }
    assert!(r.t.pending_top.is_some(), "scrolled ahead of the frames");
    // Back over the grid before any frame came back: the end goes on the row drawn under the pointer,
    // not on the one the scrolls will bring there.
    r.now += 16.0;
    r.mouse(PointerPhase::Move, r.xy(4, 3), 1, false);
    assert_eq!(last_selected(r.t.drawn()), Some((4, 3)));
    let drawn_row = r.t.drawn().row_text(3);
    r.pump();
    // The line delivers the scrolls and the move: the canvas stops scrolling ahead once a frame
    // acknowledges the message after them, the button still down.
    r.wait(RTT_MS + 5.0);
    assert!(r.t.pending_top.is_none());
    let text = r.s.selection_text().unwrap();
    assert_eq!(text.lines().last(), Some(&drawn_row[..5]), "the terminal took the row drawn under the pointer: {text:?}");
    r.mouse(PointerPhase::Up, r.xy(4, 3), 0, false);
}
