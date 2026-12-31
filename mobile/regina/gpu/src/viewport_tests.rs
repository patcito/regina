//! A desktop's grid on a phone (COMPAT W7a, docs/viewer-size.md): the phone keeps the desktop's
//! size untouched and shows the grid through a readable viewport. The canvas is driven here with
//! frames of a real terminal session sized by the core (`Resized`: the frame says FITTED), with a
//! Claude-Code-like screen in it, at a Pixel's 390 points across and three pixels a point.

use exact_gpu_surface::{Args, Input, Modifiers, Phase as PointerPhase, Pointer, PointerKind, Wheel};
use regina_frame::gesture::LONG_PRESS_MS;
use regina_frame::msg::{Msg, split_origin};
use regina_frame::viewport::{self as vp, MIN_READABLE_CELL};
use regina_frame::Frame;
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

use crate::Terminal;

/// A Pixel in portrait: points across, down (the keyboard down), pixels per point.
const PHONE: (f32, f32, f32) = (390.0, 760.0, 3.0);
/// The desktop's grid the core keeps (the desktop holds the size).
const DESK: (u16, u16) = (190, 48);

fn phone(h: f32) -> Terminal {
    let mut t = Terminal::default();
    t.set_scale(PHONE.2);
    t.size(PHONE.0, h);
    let _ = t.messages();
    t
}

/// A session at the core's `grid` with `bytes` written to it.
fn session(grid: (u16, u16), bytes: &[u8]) -> TerminalSession<RecordingLink> {
    let now = std::time::Instant::now();
    let mut s = TerminalSession::new(grid.0, grid.1, RecordingLink::new(true), Settings::default()).unwrap();
    s.ingest(StreamEvent::Resized { cols: grid.0, rows: grid.1 }, now);
    s.ingest(StreamEvent::Data(bytes.to_vec()), now);
    s
}

fn write(s: &mut TerminalSession<RecordingLink>, bytes: &[u8]) -> Frame {
    s.ingest(StreamEvent::Data(bytes.to_vec()), std::time::Instant::now());
    s.frame()
}

fn inputs(f: &Frame, view_font: Option<f32>) -> Args {
    Args::default()
        .with_string("frame", f.encode())
        .with_number("font", 13.0)
        .with_number("padding", 4.0)
        .with_boolean("focused", true)
        .with_boolean("scrollbar", true)
        .with_number("padding_y", 4.0)
        .with_number("cell_width", 1.0)
        .with_number("scroll_speed", 1.0)
        .with_boolean("ligatures", false)
        .with_string("family", "")
        .with_string("bg", "")
        .with_number("bg_opacity", 0.0)
        .with_string("bg_fit", "cover")
        .with_number("view_font", f64::from(view_font.unwrap_or(0.0)))
}

fn bind(t: &mut Terminal, f: &Frame) {
    t.apply_args(&inputs(f, None)).unwrap();
}

/// Lets the viewport ease to where it is going, as the display's frames would; the number of steps.
fn settle(t: &mut Terminal) -> usize {
    let mut steps = 0;
    while t.ease_camera(t.cam_tick.max(0.0) + 16.0) {
        steps += 1;
        assert!(steps < 200, "the viewport settles");
    }
    steps
}

/// The cells shown whole: columns and rows, first and last.
fn shown(t: &Terminal) -> ((u16, u16), (u16, u16)) {
    let l = t.layout.unwrap();
    let ((x0, y0), (x1, y1)) = t.shown_rect().unwrap();
    let c0 = ((x0 - l.origin.0) / l.cell_w - 0.01).ceil() as u16;
    let c1 = ((x1 - l.origin.0) / l.cell_w + 0.01).floor() as u16 - 1;
    let r0 = ((y0 - l.origin.1) / l.cell_h - 0.01).ceil() as u16;
    let r1 = ((y1 - l.origin.1) / l.cell_h + 0.01).floor() as u16 - 1;
    ((c0, c1), (r0, r1))
}

fn touch(t: &mut Terminal, id: u32, phase: PointerPhase, x: f32, y: f32, at: f64) {
    t.now_ms = t.now_ms.max(at);
    t.handle_input(Input::Pointer(Pointer {
        kind: PointerKind::Touch,
        phase,
        at: [x, y],
        contact: id as u8,
        button: 0,
        modifiers: Modifiers::default(),
    }));
}

fn sent(t: &mut Terminal) -> Vec<Msg> {
    t.messages().iter().filter_map(|m| Msg::parse(split_origin(m).0)).filter(|m| !matches!(m, Msg::View(_))).collect()
}

/// A Claude-Code-like screen laid out for `cols` x `rows`: a transcript wrapped by the program at its
/// width, a tool call, a diff, the input box in box drawing, a status line. `left`..`left + width`
/// are the columns it uses (a centred column when narrower than the grid). The cursor is hidden
/// (Ink draws its own caret) unless `cursor`.
fn agent(cols: u16, rows: u16, left: u16, width: u16, cursor: bool) -> Vec<u8> {
    let (cols, rows, left, width) = (cols as usize, rows as usize, left as usize, width as usize);
    assert!(left + width <= cols);
    let at = |row: usize, text: &str| format!("\x1b[{};{}H{text}", row + 1, left + 1);
    let mut out = String::from("\x1b[2J\x1b[H");
    if !cursor {
        out.push_str("\x1b[?25l");
    }
    let para = "I updated the viewport so the phone draws the desktop's grid at a readable size and follows the caret; the desktop keeps its size and never hears about it, which is what the two screen test proves with zero events.";
    let mut lines = vec![String::new()];
    for word in para.split(' ') {
        let l = lines.last_mut().unwrap();
        if !l.is_empty() && l.chars().count() + 1 + word.len() > width - 2 {
            lines.push(String::new());
        }
        let l = lines.last_mut().unwrap();
        if !l.is_empty() {
            l.push(' ');
        }
        l.push_str(word);
    }
    let mut row = 1;
    for l in &lines {
        out.push_str(&at(row, &format!("\x1b[1m⏺\x1b[0m {l}")));
        row += 1;
    }
    out.push_str(&at(row + 1, "\x1b[32m⏺\x1b[0m Bash(cargo test --lib viewport)"));
    out.push_str(&at(row + 2, "  ⎿  test result: ok. 54 passed; 0 failed"));
    out.push_str(&at(row + 4, "\x1b[32m+    pub view_font: f32,\x1b[0m"));
    out.push_str(&at(row + 5, "\x1b[31m-    pub font: f32,\x1b[0m"));
    // The spinner, the input box, the status line, at the bottom.
    let b = rows - 6;
    out.push_str(&at(b, "\x1b[33m✻\x1b[0m Thinking… (12s · esc to interrupt)"));
    out.push_str(&at(b + 1, &format!("╭{}╮", "─".repeat(width - 2))));
    out.push_str(&at(b + 2, &format!("│ > {}│", " ".repeat(width - 5))));
    out.push_str(&at(b + 3, &format!("╰{}╯", "─".repeat(width - 2))));
    out.push_str(&at(b + 4, "  ⏵⏵ accept edits on (shift+tab to cycle)"));
    // The cursor in the box, after "> ".
    out.push_str(&format!("\x1b[{};{}H", b + 3, left + 5));
    out.into_bytes()
}

/// The prompt's caret position (row, first column of typing) in [`agent`]'s screen.
fn prompt(rows: u16, left: u16) -> (u16, u16) {
    (rows - 6 + 2, left + 4)
}

/// The owner's report: the desktop's 190x48 grid on the phone was drawn whole, about 2 points a
/// column: unreadable. It is drawn at a readable cell now (at least [`MIN_READABLE_CELL`] points:
/// 50 to 65 columns of the phone's width), the canvas still never answers it with a size.
#[test]
fn a_desktop_grid_on_a_phone_is_drawn_readable_not_shrunk_to_fit() {
    let mut t = phone(PHONE.1);
    let natural = t.layout.unwrap();
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let l = t.layout.unwrap();
    assert_eq!((l.cols, l.rows), DESK, "the core's grid, not reflowed");
    assert!(l.cell_w >= MIN_READABLE_CELL, "readable: {l:?}");
    let ((c0, c1), _) = shown(&t);
    let across = c1 - c0 + 1;
    assert!((50..=65).contains(&across), "{across} columns in view");
    assert_eq!(c0, 0, "the text's left edge first");
    assert!(sent(&mut t).iter().all(|m| !matches!(m, Msg::Size { .. })), "no size answers the desktop's grid");
    // The size it reports is still its own (used only if it becomes the holder).
    assert!(t.published().unwrap().contains(&format!(r#""cols":{}"#, natural.cols)));
    // The phone that holds the size (its own grid): drawn as before, no viewport.
    let mut own = phone(PHONE.1);
    let n = own.layout.unwrap();
    let mut s2 = session((n.cols, n.rows), &agent(n.cols, n.rows, 0, n.cols, true));
    let mut f = s2.frame();
    f.modes |= regina_frame::frame::modes::FITTED;
    bind(&mut own, &f);
    assert!(own.cam.is_none());
    assert_eq!(own.layout.unwrap(), n);
    let _ = write(&mut s, b"");
}

/// Typing past the right edge: the view follows the caret in steps (two thirds of the view each),
/// smoothly, and goes back to the left edge with a new line. With the keyboard up (fewer rows than
/// the grid has), the caret's row stays in view too.
#[test]
fn the_viewport_follows_the_caret_while_typing_past_the_right_and_bottom_edges() {
    let mut t = phone(400.0);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let ((_, _), (r0, r1)) = shown(&t);
    assert!(r1 - r0 + 1 < DESK.1, "the keyboard is up: part of the rows");
    let (row, col) = prompt(DESK.1, 0);
    let mut moves = 0;
    let mut eased = 0;
    let mut last = t.cam_at.0;
    for i in 0..150u16 {
        let f = write(&mut s, b"x");
        bind(&mut t, &f);
        eased += settle(&mut t);
        let cur = f.cursor.expect("the cursor shows");
        assert_eq!((cur.col, cur.row), (col + i + 1, row));
        let ((c0, c1), (r0, r1)) = shown(&t);
        assert!(c0 <= cur.col && cur.col <= c1, "typing at {}: the caret is in view {c0}..{c1}", cur.col);
        assert!(r0 <= cur.row && cur.row <= r1, "its row too: {r0}..{r1}");
        if t.cam_at.0 != last {
            moves += 1;
            assert!(t.cam_at.0 > last, "only ever to the right while typing");
            last = t.cam_at.0;
        }
    }
    assert!((2..=6).contains(&moves), "the view moves in steps, not with every key: {moves}");
    assert!(eased > moves * 3, "each move eases over several frames");
    // Enter: the program draws a new prompt, the caret back at its start: back to the left edge.
    let f = write(&mut s, format!("\x1b[{};{}H\x1b[K", row + 1, col + 1).as_bytes());
    bind(&mut t, &f);
    settle(&mut t);
    assert_eq!(shown(&t).0.0, 0);
}

/// Output growing at the bottom of a grid taller than the view: the view stays on the last rows in
/// use, and output written below the caret's row (the program's own status) is followed too.
#[test]
fn the_viewport_is_anchored_on_the_last_rows_in_use() {
    let mut t = phone(400.0);
    let mut s = session(DESK, b"$ ls\r\n");
    bind(&mut t, &s.frame());
    settle(&mut t);
    assert_eq!(shown(&t).1.0, 0, "a shell near the top shows the top");
    let mut f = s.frame();
    for i in 0..60 {
        f = write(&mut s, format!("line {i}\r\n").as_bytes());
    }
    bind(&mut t, &f);
    settle(&mut t);
    let cur = f.cursor.unwrap();
    let (_, (r0, r1)) = shown(&t);
    assert!(r0 <= cur.row && cur.row <= r1 && r1 >= DESK.1 - 2, "the bottom, the caret's row in view: {r0}..{r1}");
}

/// A TUI's centred column (a 110-column box in the 190-column grid): the viewport crops the blank
/// columns either side, starts at the box's left edge and never pans into the blank. A narrow
/// column (48 columns) fits the phone whole: it is drawn larger, up to the phone's own font.
#[test]
fn the_viewport_crops_to_a_centred_column_and_grows_a_narrow_one() {
    let mut t = phone(PHONE.1);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 40, 110, false));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let c = t.cam.unwrap();
    assert_eq!((c.x.lo / c.cell.0).round() as u16, 39, "the box's left edge, less a column");
    assert_eq!((c.x.hi / c.cell.0).round() as u16, 151);
    assert_eq!(shown(&t).0.0, 39, "the view starts at the box");
    // A finger dragging right as far as it goes: the view stops at the box's edge.
    touch(&mut t, 1, PointerPhase::Down, 100.0, 300.0, 0.0);
    touch(&mut t, 1, PointerPhase::Move, 380.0, 300.0, 16.0);
    touch(&mut t, 1, PointerPhase::Up, 380.0, 300.0, 600.0);
    assert_eq!(shown(&t).0.0, 39, "never into the blank columns");
    // And left past the end: the box's right edge is the view's last column.
    for i in 0..10 {
        touch(&mut t, 1, PointerPhase::Down, 380.0, 300.0, 1000.0 + i as f64 * 1000.0);
        touch(&mut t, 1, PointerPhase::Move, 10.0, 300.0, 1016.0 + i as f64 * 1000.0);
        touch(&mut t, 1, PointerPhase::Up, 10.0, 300.0, 1600.0 + i as f64 * 1000.0);
    }
    assert_eq!(shown(&t).0.1, 150);
    let readable = c.cell.0;

    let mut t = phone(PHONE.1);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 70, 48, true));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let c = t.cam.unwrap();
    assert!(c.grown && c.cell.0 > readable, "drawn larger: {} > {readable}", c.cell.0);
    let ((c0, c1), _) = shown(&t);
    assert!(c0 <= 69 && c1 >= 118, "the whole column in view: {c0}..{c1}");
    assert!(t.layout.unwrap().cell_w <= Terminal::default().layout.map_or(100.0, |l| l.cell_w).max(t.cam.unwrap().cell.0), "never past the phone's own font");
}

/// Pan and zoom are clamped: a drag never shows past the grid, the leftover of a vertical drag
/// at the view's edge scrolls the scrollback (as a drag always did), and a pinch settles on a
/// font the terminal accepts (posted as the viewport's, never as the terminal's).
#[test]
fn pan_and_zoom_are_clamped() {
    let mut t = phone(400.0);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let _ = sent(&mut t);
    // Up and left as far as a finger goes, twice over.
    for i in 0..4 {
        let at = i as f64 * 1000.0;
        touch(&mut t, 1, PointerPhase::Down, 20.0, 20.0, at);
        touch(&mut t, 1, PointerPhase::Move, 380.0, 390.0, at + 16.0);
        touch(&mut t, 1, PointerPhase::Up, 380.0, 390.0, at + 600.0);
    }
    assert_eq!(shown(&t).0, (0, shown(&t).0.1), "the first column");
    assert_eq!(shown(&t).1.0, 0, "the first row");
    let scrolled: i32 = sent(&mut t).iter().map(|m| if let Msg::Scroll(n) = m { *n } else { 0 }).sum();
    assert!(scrolled < 0, "past the top: the scrollback scrolls, toward older output");
    // Down and right as far as it goes.
    for i in 0..10 {
        let at = 10_000.0 + i as f64 * 1000.0;
        touch(&mut t, 1, PointerPhase::Down, 380.0, 390.0, at);
        touch(&mut t, 1, PointerPhase::Move, 10.0, 10.0, at + 16.0);
        touch(&mut t, 1, PointerPhase::Up, 10.0, 10.0, at + 600.0);
    }
    assert_eq!(shown(&t).0.1, DESK.0 - 1);
    assert_eq!(shown(&t).1.1, DESK.1 - 1);
    // The view stays where the finger put it while the screen changes but the caret does not.
    let at = t.cam_at;
    let mut f = s.frame();
    f.cells[5].text = "Z".into();
    bind(&mut t, &f);
    settle(&mut t);
    assert_eq!(t.cam_at, at, "pinned by the finger");
    // A pinch out, far: the viewport's font, clamped to the largest the terminal accepts.
    touch(&mut t, 1, PointerPhase::Down, 150.0, 200.0, 30_000.0);
    touch(&mut t, 2, PointerPhase::Down, 200.0, 200.0, 30_005.0);
    touch(&mut t, 2, PointerPhase::Move, 390.0, 200.0, 30_020.0);
    touch(&mut t, 2, PointerPhase::Up, 390.0, 200.0, 30_040.0);
    touch(&mut t, 1, PointerPhase::Up, 150.0, 200.0, 30_050.0);
    let m = sent(&mut t);
    assert!(m.contains(&Msg::ViewFont(regina_frame::metrics::MAX_FONT)), "{m:?}");
    assert!(!m.iter().any(|m| matches!(m, Msg::Font(_) | Msg::Size { .. })), "the terminal's font and size untouched: {m:?}");
    assert_eq!(t.view_font, regina_frame::metrics::MAX_FONT);
    // And in, far: the smallest.
    touch(&mut t, 1, PointerPhase::Down, 100.0, 200.0, 40_000.0);
    touch(&mut t, 2, PointerPhase::Down, 390.0, 200.0, 40_005.0);
    touch(&mut t, 2, PointerPhase::Move, 101.0, 200.0, 40_020.0);
    touch(&mut t, 2, PointerPhase::Up, 101.0, 200.0, 40_040.0);
    touch(&mut t, 1, PointerPhase::Up, 100.0, 200.0, 40_050.0);
    assert!(sent(&mut t).contains(&Msg::ViewFont(regina_frame::metrics::MIN_FONT)));
    // The setting comes back as the input: kept.
    let f = s.frame();
    let _ = t.apply_args(&inputs(&f, Some(regina_frame::metrics::MIN_FONT)));
    assert_eq!(t.view_font, regina_frame::metrics::MIN_FONT);
    assert!(t.cam.is_some_and(|c| c.cell.0 < MIN_READABLE_CELL), "the size chosen wins over the default");
}

/// Selection (#164) and a double tap on a URL (#161) hit the cell under the finger through the
/// viewport: the layout the gestures read is the panned one.
#[test]
fn selection_and_a_double_tap_on_a_url_hit_the_right_cells_under_pan_and_zoom() {
    let mut t = phone(400.0);
    let url = "https://regina.example/a/very/long/sign-in/link";
    let mut bytes = agent(DESK.0, DESK.1, 0, DESK.0, true);
    let (prow, pcol) = prompt(DESK.1, 0);
    bytes.extend(format!("\x1b[11;121HOpen {url} to sign in\x1b[{};{}H", prow + 1, pcol + 1).as_bytes());
    let mut s = session(DESK, &bytes);
    let f = s.frame();
    assert!(f.link_at(126, 10).is_some(), "the session found the link");
    bind(&mut t, &f);
    settle(&mut t);
    // Pan to the link: the finger drags the grid left and up.
    touch(&mut t, 1, PointerPhase::Down, 380.0, 300.0, 0.0);
    touch(&mut t, 1, PointerPhase::Move, 380.0 - 700.0, 300.0 + 400.0, 16.0);
    touch(&mut t, 1, PointerPhase::Up, 380.0 - 700.0, 300.0 + 400.0, 600.0);
    let l = t.layout.unwrap();
    let c = t.cam.unwrap();
    assert!(t.cam_at.0 > 0.0, "panned across");
    let center = |col: u16, row: u16| (l.origin.0 + (col as f32 + 0.5) * l.cell_w, l.origin.1 + (row as f32 + 0.5) * l.cell_h);
    // The cell under a point, worked out from the viewport alone (not the layout the canvas uses).
    let cam_at = t.cam_at;
    let under = |x: f32, y: f32| (((x - c.origin.0 + cam_at.0) / c.cell.0).floor() as u16, ((y - c.origin.1 + cam_at.1) / c.cell.1).floor() as u16);
    let (x, y) = center(130, 10);
    assert!(t.shown_rect().is_some_and(|((x0, y0), (x1, y1))| x > x0 && x < x1 && y > y0 && y < y1), "the link is in view");
    assert_eq!(under(x, y), (130, 10));
    let _ = sent(&mut t);
    // A double tap on the link selects it whole, never opens it.
    touch(&mut t, 1, PointerPhase::Down, x, y, 2000.0);
    touch(&mut t, 1, PointerPhase::Up, x, y, 2040.0);
    touch(&mut t, 1, PointerPhase::Down, x, y, 2150.0);
    touch(&mut t, 1, PointerPhase::Up, x, y, 2190.0);
    let m = sent(&mut t);
    assert!(m.contains(&Msg::SelectStart { col: 130, row: 10, unit: regina_frame::msg::SelectUnit::Word }), "{m:?}");
    assert!(!m.iter().any(|m| matches!(m, Msg::Open(_))));
    assert!(t.drawn().cells.iter().any(|c| c.attrs.has(regina_frame::Attrs::SELECTED)), "highlighted at once");
    // A long press elsewhere starts a selection at that cell, and dragging extends it to the cell under the finger.
    let (x, y) = center(110, 15);
    touch(&mut t, 1, PointerPhase::Down, x, y, 5000.0);
    t.now_ms = 5000.0 + LONG_PRESS_MS;
    let link = |_: u16, _: u16| None;
    let blank = |_: u16, _: u16| false;
    let view = t.gesture_view(&link, &blank).unwrap();
    let msgs = t.gesture.tick(&view, 5000.0 + LONG_PRESS_MS);
    assert_eq!(msgs, vec![Msg::SelectStart { col: 110, row: 15, unit: regina_frame::msg::SelectUnit::Word }]);
    let (x2, y2) = center(118, 16);
    touch(&mut t, 1, PointerPhase::Move, x2, y2, 5400.0);
    assert!(sent(&mut t).contains(&Msg::SelectTo { col: 118, row: 16 }));
    assert_eq!(under(x2, y2), (118, 16));
    touch(&mut t, 1, PointerPhase::Up, x2, y2, 5500.0);
}

/// A double tap on a blank cell toggles the whole grid (the old fit, to see everything at once) and
/// the readable view.
#[test]
fn a_double_tap_on_a_blank_toggles_the_whole_grid_and_the_readable_view() {
    let mut t = phone(PHONE.1);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, 100, true));
    bind(&mut t, &s.frame());
    let readable = t.layout.unwrap().cell_w;
    let blank = (300.0, 10.0);
    let tap2 = |t: &mut Terminal, at: f64| {
        touch(t, 1, PointerPhase::Down, blank.0, blank.1, at);
        touch(t, 1, PointerPhase::Up, blank.0, blank.1, at + 40.0);
        touch(t, 1, PointerPhase::Down, blank.0, blank.1, at + 150.0);
        touch(t, 1, PointerPhase::Up, blank.0, blank.1, at + 190.0);
    };
    tap2(&mut t, 0.0);
    assert!(t.cam.is_none(), "the whole grid");
    let l = t.layout.unwrap();
    assert!(l.cols as f32 * l.cell_w <= PHONE.0 && l.cell_w < readable);
    assert!(!sent(&mut t).iter().any(|m| matches!(m, Msg::SelectStart { .. })), "a toggle selects nothing");
    // A double tap on a blank of the whole grid goes back; a one-finger drag over it scrolls the scrollback.
    let l = t.layout.unwrap();
    let blank = (l.origin.0 + 150.5 * l.cell_w, l.origin.1 + 0.5 * l.cell_h);
    touch(&mut t, 1, PointerPhase::Down, blank.0, blank.1, 1000.0);
    touch(&mut t, 1, PointerPhase::Up, blank.0, blank.1, 1040.0);
    touch(&mut t, 1, PointerPhase::Down, blank.0, blank.1, 1150.0);
    touch(&mut t, 1, PointerPhase::Up, blank.0, blank.1, 1190.0);
    assert!(t.cam.is_some(), "back to the readable view");
    assert_eq!(t.layout.unwrap().cell_w, readable, "and back");
}

/// The viewport keeps the canvas's own size and frame untouched: binding the same frame twice says
/// nothing to the terminal, and a frame of the phone's own grid (it became the holder) drops the viewport.
#[test]
fn the_viewport_never_talks_to_the_terminal_and_goes_when_the_grid_is_the_phones() {
    let mut t = phone(PHONE.1);
    let natural = t.layout.unwrap();
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    bind(&mut t, &s.frame());
    bind(&mut t, &s.frame());
    settle(&mut t);
    assert!(sent(&mut t).is_empty(), "nothing for the terminal");
    let mut own = session((natural.cols, natural.rows), &agent(natural.cols, natural.rows, 0, natural.cols, true));
    bind(&mut t, &own.frame());
    assert!(t.cam.is_none());
    assert_eq!(t.layout.unwrap(), natural);
    // The pure parts agree with the canvas on the readable size.
    assert!(vp::MIN_READABLE_CELL * 65.0 >= PHONE.0 - 8.0 && vp::MIN_READABLE_CELL * 50.0 <= PHONE.0);
}

/// The screen focused last has the size (W7a): reading the viewport (a drag, a pinch, a long press, a double tap
/// to select) is not a focus and says nothing to the core; a tap (or a key, through the field) is, and says so.
#[test]
fn reading_the_viewport_is_not_a_focus_and_a_tap_is() {
    let mut t = phone(400.0);
    let mut s = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    bind(&mut t, &s.frame());
    settle(&mut t);
    let views = |t: &mut Terminal| t.messages().into_iter().filter(|m| m.starts_with("view ")).count();
    let _ = views(&mut t);
    touch(&mut t, 1, PointerPhase::Down, 200.0, 200.0, 10_000.0);
    touch(&mut t, 1, PointerPhase::Move, 100.0, 250.0, 10_016.0);
    touch(&mut t, 1, PointerPhase::Up, 100.0, 250.0, 10_600.0);
    touch(&mut t, 1, PointerPhase::Down, 150.0, 200.0, 12_000.0);
    touch(&mut t, 2, PointerPhase::Down, 250.0, 200.0, 12_005.0);
    touch(&mut t, 2, PointerPhase::Move, 300.0, 200.0, 12_020.0);
    touch(&mut t, 2, PointerPhase::Up, 300.0, 200.0, 12_040.0);
    touch(&mut t, 1, PointerPhase::Up, 150.0, 200.0, 12_050.0);
    assert_eq!(views(&mut t), 0, "a drag and a pinch are reading");
    // A long press to select is reading.
    touch(&mut t, 1, PointerPhase::Down, 120.0, 120.0, 14_000.0);
    t.tap_focus_due(14_000.0 + LONG_PRESS_MS + 10.0);
    touch(&mut t, 1, PointerPhase::Up, 120.0, 120.0, 14_000.0 + LONG_PRESS_MS + 20.0);
    t.tap_focus_due(16_000.0);
    assert_eq!(views(&mut t), 0, "a long press is reading");
    // A double tap selecting a word, or toggling the whole grid on a blank, is reading: its first tap is no
    // focus, even when the second one lifts slowly (the desktop's grid would be reflowed under the selection).
    let word = {
        let f = t.frame.clone();
        let l = t.layout.unwrap();
        let (c, r) = (0..f.rows).flat_map(|r| (0..f.cols).map(move |c| (c, r))).find(|&(c, r)| {
            let x = l.origin.0 + (c as f32 + 0.5) * l.cell_w;
            f.cell(c, r).is_some_and(|x| x.text.trim().chars().all(char::is_alphanumeric) && !x.text.trim().is_empty())
                && x > 10.0 && x < PHONE.0 - 10.0 && f.link_at(c, r).is_none()
        }).expect("a word in view");
        (l.origin.0 + (c as f32 + 0.5) * l.cell_w, l.origin.1 + (r as f32 + 0.5) * l.cell_h)
    };
    let double = |t: &mut Terminal, (x, y): (f32, f32), at: f64, slow: f64| {
        touch(t, 1, PointerPhase::Down, x, y, at);
        touch(t, 1, PointerPhase::Up, x, y, at + 40.0);
        t.tap_focus_due(at + 100.0);
        touch(t, 1, PointerPhase::Down, x, y, at + 200.0);
        t.tap_focus_due(at + 200.0 + slow);
        touch(t, 1, PointerPhase::Up, x, y, at + 240.0 + slow);
        t.tap_focus_due(at + 2_000.0);
    };
    double(&mut t, word, 17_000.0, 0.0);
    assert_eq!(views(&mut t), 0, "a double tap on a word selects, it is not a focus");
    double(&mut t, word, 19_000.0, 400.0);
    assert_eq!(views(&mut t), 0, "nor with a slow second lift");
    let blank = (PHONE.0 - 6.0, 6.0);
    double(&mut t, blank, 21_000.0, 0.0);
    assert!(t.whole, "a double tap on a blank shows the whole grid");
    assert_eq!(views(&mut t), 0, "the toggle is not a focus");
    double(&mut t, blank, 23_000.0, 0.0);
    assert!(!t.whole);
    assert_eq!(views(&mut t), 0);
    // A single tap is a focus once no second tap can follow it.
    touch(&mut t, 1, PointerPhase::Down, 120.0, 120.0, 30_000.0);
    touch(&mut t, 1, PointerPhase::Up, 120.0, 120.0, 30_050.0);
    t.tap_focus_due(30_100.0);
    assert_eq!(views(&mut t), 0, "not before the double tap's window");
    t.tap_focus_due(30_050.0 + regina_frame::gesture::MULTI_TAP_MS + 1.0);
    assert_eq!(views(&mut t), 1, "a tap is a focus");
    // A wheel (a trackpad over the desktop's canvas) is reading: it never says `focused` again.
    t.now_ms = 40_000.0;
    t.handle_input(Input::Wheel(Wheel {
        at: [100.0, 100.0],
        delta: [0.0, 40.0],
        precise: true,
        phase: None,
        modifiers: Modifiers::default(),
        momentum: false,
    }));
    assert_eq!(views(&mut t), 0, "a wheel is not a focus");
}

/// Screenshots of the phone showing the desktop's 190x48 Claude-Code-like grid, before (the whole
/// grid scaled to the phone's width) and after (the readable viewport), keyboard down and up, and
/// a centred column cropped. Drawn by regina-render's CPU compositor from the canvas's own renderer
/// and layout. Ignored by default (it writes files):
/// `REGINA_SHOTS_DIR=/dir cargo test --lib viewport_screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots to REGINA_SHOTS_DIR"]
fn viewport_screenshots() {
    use regina_render::View;
    let dir = std::path::PathBuf::from(std::env::var("REGINA_SHOTS_DIR").expect("REGINA_SHOTS_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let shoot = |name: &str, t: &mut Terminal| {
        let l = t.layout.unwrap();
        let s = t.scale;
        let view = View {
            hover_link: 0,
            scrollbar: false,
            width: (t.size.0 * s).round() as u32,
            height: (t.size.1 * s).round() as u32,
            origin: ((l.origin.0 * s).round() as i32, (l.origin.1 * s).round() as i32),
            shift: 0,
            now_ms: 100.0,
            focused: true,
            indicator: 0.0,
            scale: s,
        };
        let frame = t.frame.clone();
        let img = t.renderer.as_mut().unwrap().draw(&frame, &view);
        let mut ppm = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
        for p in img.pixels.as_chunks::<4>().0 {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
        eprintln!("{name}: grid {}x{}, cell {:.2}x{:.2} pt, shown {:?}", frame.cols, frame.rows, l.cell_w, l.cell_h, shown(t));
    };
    let mut typed = agent(DESK.0, DESK.1, 0, DESK.0, true);
    typed.extend_from_slice(b"make the phone readable while the desktop keeps its size");
    let mut s = session(DESK, &typed);
    let f = s.frame();
    let mut t = phone(PHONE.1);
    bind(&mut t, &f);
    t.whole = true;
    t.relayout();
    shoot("1-before-phone-whole-desktop-grid", &mut t);
    let mut s0 = session(DESK, &agent(DESK.0, DESK.1, 0, DESK.0, true));
    let mut t = phone(PHONE.1);
    bind(&mut t, &s0.frame());
    settle(&mut t);
    shoot("2-after-phone-readable-viewport", &mut t);
    let mut t = phone(420.0);
    bind(&mut t, &f);
    settle(&mut t);
    shoot("3-after-phone-keyboard-up-typing-past-the-right-edge", &mut t);
    let mut s2 = session(DESK, &agent(DESK.0, DESK.1, 40, 110, false));
    let mut t = phone(PHONE.1);
    bind(&mut t, &s2.frame());
    settle(&mut t);
    shoot("4-after-phone-centred-column-cropped", &mut t);
    let _ = (s.frame(), s0.frame(), s2.frame());
}
