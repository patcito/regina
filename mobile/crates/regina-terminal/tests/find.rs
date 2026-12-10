//! Find in the terminal: what the session searches (the screen and the whole
//! scrollback, wide characters and wrapped lines included), what the frame
//! highlights, and what the bar can step through.

use std::time::Instant;

use regina_frame::msg::Msg;
use regina_frame::{Frame, Rgb};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

type S = TerminalSession<RecordingLink>;

const MATCH_BG: Rgb = Rgb::new(0xf2, 0xcc, 0x60);
const CURRENT_BG: Rgb = Rgb::new(0xff, 0x96, 0x32);

fn session(cols: u16, rows: u16) -> S {
    let mut s = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
    s.link_mut().take();
    s
}

fn feed(s: &mut S, text: &str) {
    s.ingest(StreamEvent::Data(text.as_bytes().to_vec()), Instant::now());
}

/// The cells of a frame row that carry the match colours: (column, is the current one).
fn lit(f: &Frame, row: u16) -> Vec<(u16, bool)> {
    (0..f.cols)
        .filter_map(|c| {
            let bg = f.cell(c, row)?.bg;
            (bg == MATCH_BG || bg == CURRENT_BG).then_some((c, bg == CURRENT_BG))
        })
        .collect()
}

fn all_lit(f: &Frame) -> usize {
    (0..f.rows).map(|r| lit(f, r).len()).sum()
}

/// Thirty numbered lines in a ten row terminal: a `needle` on every fifth.
fn long_output(s: &mut S) {
    for i in 0..30 {
        let line = if i % 5 == 0 { format!("line {i} needle here\r\n") } else { format!("line {i}\r\n") };
        feed(s, &line);
    }
}

#[test]
fn the_whole_scrollback_is_searched_and_the_view_goes_to_a_match() {
    let mut s = session(40, 10);
    long_output(&mut s);
    assert!(!s.find_state().open);
    s.find_set("needle", false, false, Instant::now());
    let st = s.find_state();
    assert!(st.open);
    assert_eq!((st.total, st.error.as_str()), (6, ""), "needles on lines 0, 5, 10, 15, 20, 25");
    assert_eq!(st.index, 6, "from the top of the view, which is at the bottom: the last one that starts there or after");
    let f = s.frame();
    assert!(all_lit(&f) >= 6, "the visible match is lit");
    // Stepping forward wraps to the first, far above the screen: the view follows.
    s.find_step(false, Instant::now());
    assert_eq!(s.find_state().index, 1);
    let f = s.frame();
    assert!(f.scroll.offset < 10, "scrolled up to the first match, offset {}", f.scroll.offset);
    let on_screen: Vec<_> = (0..f.rows).filter(|r| lit(&f, *r).iter().any(|(_, current)| *current)).collect();
    assert_eq!(on_screen.len(), 1, "exactly one current match is lit");
    // Backwards from the first goes round to the last.
    s.find_step(true, Instant::now());
    assert_eq!(s.find_state().index, 6);
    s.find_step(true, Instant::now());
    assert_eq!(s.find_state().index, 5);
}

#[test]
fn a_match_is_lit_on_exactly_its_cells() {
    let mut s = session(40, 10);
    feed(&mut s, "ab needle cd\r\n");
    s.find_set("needle", false, false, Instant::now());
    let f = s.frame();
    assert_eq!(lit(&f, 0), (3..9).map(|c| (c, true)).collect::<Vec<_>>());
    // The text on it stays readable: dark on the highlight.
    assert_ne!(f.cell(3, 0).unwrap().fg, f.cell(3, 0).unwrap().bg);
    s.find_close();
    assert_eq!(all_lit(&s.frame()), 0, "closing the bar takes the highlights away");
}

#[test]
fn wide_characters_and_wrapped_lines_keep_the_columns_true() {
    let mut s = session(20, 6);
    // Two wide characters take four cells: the match starts at column 5.
    feed(&mut s, "\u{4e2d}\u{6587} needle\r\n");
    s.find_set("needle", false, false, Instant::now());
    let f = s.frame();
    assert_eq!(lit(&f, 0).first().map(|(c, _)| *c), Some(5));
    // A word that wraps at the right edge is one match over two rows.
    let mut s = session(20, 6);
    feed(&mut s, "0123456789012345nee");
    feed(&mut s, "dle tail\r\n");
    s.find_set("needle", false, false, Instant::now());
    let st = s.find_state();
    assert_eq!(st.total, 1, "{st:?}");
    let f = s.frame();
    assert_eq!(lit(&f, 0).iter().map(|(c, _)| *c).collect::<Vec<_>>(), vec![16, 17, 18, 19], "the first part, to the edge");
    assert_eq!(lit(&f, 1).iter().map(|(c, _)| *c).collect::<Vec<_>>(), vec![0, 1], "and the rest on the next row");
}

#[test]
fn case_and_regex_are_toggles_and_a_bad_pattern_is_said() {
    let mut s = session(40, 6);
    feed(&mut s, "Foo foo FOO f00\r\n");
    s.find_set("foo", false, false, Instant::now());
    assert_eq!(s.find_state().total, 3);
    s.find_set("foo", true, false, Instant::now());
    assert_eq!(s.find_state().total, 1);
    s.find_set("f[o0]+", true, true, Instant::now());
    assert_eq!(s.find_state().total, 2, "foo and f00");
    s.find_set("f[", true, true, Instant::now());
    let st = s.find_state();
    assert_eq!(st.total, 0);
    assert!(!st.error.is_empty(), "the bar says why");
    assert_eq!(all_lit(&s.frame()), 0);
}

#[test]
fn the_query_stays_with_the_terminal_when_the_bar_closes() {
    let mut s = session(40, 6);
    feed(&mut s, "alpha beta alpha\r\n");
    s.find_set("alpha", false, false, Instant::now());
    s.find_close();
    let st = s.find_state();
    assert!(!st.open && st.text == "alpha" && st.total == 0);
    s.find_open(Instant::now());
    let st = s.find_state();
    assert!(st.open && st.total == 2, "reopened, it searches again");
}

#[test]
fn new_output_is_searched_again_after_a_moment() {
    let mut s = session(40, 6);
    feed(&mut s, "one needle\r\n");
    let t0 = Instant::now();
    s.find_set("needle", false, false, t0);
    assert_eq!(s.find_state().total, 1);
    feed(&mut s, "two needle\r\n");
    assert_eq!(s.find_state().total, 1, "not at once: a busy program is not scanned per chunk");
    assert!(s.next_deadline().is_some(), "but a tick is asked for");
    s.tick(t0 + std::time::Duration::from_millis(500));
    assert_eq!(s.find_state().total, 2);
}

#[test]
fn a_secondary_click_notes_the_link_under_it() {
    let mut s = session(60, 6);
    feed(&mut s, "see https://example.com/a and src/main.rs:12 ok\r\n");
    s.msg(&Msg::Context { col: 8, row: 0 }, Instant::now());
    assert_eq!(s.context_link(), "https://example.com/a");
    // A file path is a link only once the terminal's core confirmed it (docs/file-links.md).
    s.msg(&Msg::Context { col: 36, row: 0 }, Instant::now());
    assert_eq!(s.context_link(), "", "not confirmed yet");
    let t0 = Instant::now();
    assert!(s.path_queries(t0).is_empty(), "the screen must be still first");
    let asked = s.path_queries(t0 + std::time::Duration::from_millis(300));
    assert_eq!(asked, vec!["src/main.rs".to_string()]);
    let info = regina_terminal::paths::PathInfo { abs: "/work/src/main.rs".into(), dir: false };
    assert!(s.paths_answer(vec![("src/main.rs".into(), Some(info.clone()))], t0).frame);
    s.msg(&Msg::Context { col: 36, row: 0 }, Instant::now());
    assert_eq!(s.context_link(), "/work/src/main.rs:12", "the link is the path on the terminal's machine, its line kept for an editor");
    assert_eq!(s.path_info("/work/src/main.rs:12"), Some(info));
    let f = s.frame();
    assert_eq!(f.link_at(30, 0).map(|l| l.uri.as_str()), Some("/work/src/main.rs:12"), "its line suffix underlines too");
    assert_eq!(f.link_at(43, 0).map(|l| l.uri.as_str()), Some("/work/src/main.rs:12"));
    assert_eq!(f.link_at(45, 0), None);
    s.msg(&Msg::Context { col: 1, row: 0 }, Instant::now());
    assert_eq!(s.context_link(), "", "plain text is no link");
}

#[test]
fn the_selection_moves_by_command_and_selects_all() {
    let mut s = session(20, 5);
    feed(&mut s, "hello world\r\nsecond line\r\n");
    assert!(!s.adjust_selection("right").frame, "no selection, nothing to move");
    s.select_all();
    let all = s.selection_text().unwrap();
    assert!(all.contains("hello world") && all.contains("second line"), "{all:?}");
    let mut s = session(20, 5);
    feed(&mut s, "hello world\r\nsecond line\r\n");
    s.msg(&Msg::SelectStart { col: 0, row: 0, unit: regina_frame::msg::SelectUnit::Cell }, Instant::now());
    s.msg(&Msg::SelectDone, Instant::now());
    for _ in 0..4 {
        s.adjust_selection("right");
    }
    assert_eq!(s.selection_text().as_deref(), Some("hello"));
    s.adjust_selection("line_end");
    assert_eq!(s.selection_text().as_deref(), Some("hello world"));
    s.adjust_selection("down");
    let text = s.selection_text().unwrap();
    assert!(text.starts_with("hello world\nsecond"), "{text:?}");
}
