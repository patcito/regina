//! Text selection on the whole screen (scrollback included), by cell, word
//! or line, and the text it copies.
//!
//! Points are in the scrollbar's row space (row 0 the oldest scrollback row),
//! so a selection stays on its text while the view scrolls.

use regina_frame::msg::SelectUnit;

use crate::urls;

/// How many rows a URL is followed over, each way from the one pressed: far
/// more than any sign-in link, and a bound on what a press reads.
const URL_ROWS: u64 = 64;

/// A cell on the whole screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    /// The row, from the top of the scrollback.
    pub row: u64,
    /// The column.
    pub col: u16,
}

impl Point {
    /// (row, col).
    pub fn new(row: u64, col: u16) -> Point {
        Point { row, col }
    }
}

/// Where selection reads the screen's text from.
pub trait Rows {
    /// The width in columns.
    fn cols(&self) -> u16;
    /// One row's cells (empty strings for blanks and wide tails) and whether
    /// it soft-wraps into the next; `None` past the end.
    fn row(&self, row: u64) -> Option<(Vec<String>, bool)>;
}

impl Rows for regina_vt::Terminal {
    fn cols(&self) -> u16 {
        self.size().0
    }
    fn row(&self, row: u64) -> Option<(Vec<String>, bool)> {
        self.screen_row(row)
    }
}

/// Characters that belong to a word: what a path, a URL or an identifier is
/// made of, so a long press on `~/src/regina/main.rs` takes all of it.
pub fn is_word(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_alphanumeric() || "_-./~:@%+=?&#$".contains(c)) || s.chars().count() > 1
}

/// A selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Where it began (a word or line's first and last cells).
    anchor: (Point, Point),
    /// The moving end.
    head: Point,
    unit: SelectUnit,
    /// A finger is still placing it.
    pub placing: bool,
}

impl Selection {
    /// A selection starting at `at`, growing by `unit`.
    pub fn start(rows: &dyn Rows, at: Point, unit: SelectUnit) -> Selection {
        let span = expand(rows, at, unit);
        Selection { anchor: span, head: at, unit, placing: true }
    }

    /// The moving end.
    pub fn head(&self) -> Point {
        self.head
    }

    /// Rows were put in above the scrollback: the text moved down by `rows`.
    pub fn shift(&mut self, rows: u64) {
        self.anchor.0.row += rows;
        self.anchor.1.row += rows;
        self.head.row += rows;
    }

    /// The first row it touches.
    pub fn top(&self) -> u64 {
        self.anchor.0.row.min(self.head.row)
    }

    /// The last row it touches.
    pub fn bottom(&self) -> u64 {
        self.anchor.1.row.max(self.head.row)
    }

    /// Rows were dropped off the top of the scrollback: the text moved up by `rows`.
    pub fn unshift(&mut self, rows: u64) {
        self.anchor.0.row = self.anchor.0.row.saturating_sub(rows);
        self.anchor.1.row = self.anchor.1.row.saturating_sub(rows);
        self.head.row = self.head.row.saturating_sub(rows);
    }

    /// Moves the moving end to `to`.
    pub fn extend(&mut self, to: Point) {
        self.head = to;
    }

    /// Moves one end (a handle): the start or the end of [`Selection::range`].
    /// The selection grows by cells from then on.
    pub fn drag_handle(&mut self, rows: &dyn Rows, end: bool, to: Point) {
        let (start, stop) = self.range(rows);
        let (a, b) = if end { (start, to) } else { (stop, to) };
        self.anchor = (a, a);
        self.head = b;
        self.unit = SelectUnit::Cell;
    }

    /// The first and last selected cells, in order, grown to whole units.
    pub fn range(&self, rows: &dyn Rows) -> (Point, Point) {
        let head = expand(rows, self.head, self.unit);
        if self.head < self.anchor.0 { (head.0, self.anchor.1) } else { (self.anchor.0, head.1.max(self.anchor.1)) }
    }

    /// Whether a cell is selected.
    pub fn contains(&self, rows: &dyn Rows, p: Point) -> bool {
        let (a, b) = self.range(rows);
        a <= p && p <= b
    }

    /// The selected text: rows joined with newlines, except where a row
    /// soft-wraps into the next; each line's trailing blanks dropped.
    pub fn text(&self, rows: &dyn Rows) -> String {
        self.text_up_to(rows, usize::MAX)
    }

    /// The same, read only until it holds `max` bytes (it may end a row
    /// past it): a frame carries a bounded preview of a selection that can
    /// span the whole scrollback, and reads no more rows than that needs.
    pub fn text_up_to(&self, rows: &dyn Rows, max: usize) -> String {
        let (a, b) = self.range(rows);
        // A URL selected whole copies as one line, also where the program
        // broke it over rows itself (no soft-wrap mark, see [`url_span`]).
        let joined = self.unit == SelectUnit::Word && a.row != b.row && url_span(rows, a) == Some((a, b));
        let mut out = String::new();
        let cols = rows.cols();
        for r in a.row..=b.row {
            if out.len() >= max {
                break;
            }
            let Some((cells, wrapped)) = rows.row(r) else { break };
            let from = if r == a.row { a.col as usize } else { 0 };
            let to = if r == b.row { (b.col as usize + 1).min(cells.len()) } else { cells.len().min(cols as usize) };
            let mut line = String::new();
            let span = cells.get(from..to).unwrap_or(&[]);
            for (i, c) in span.iter().enumerate() {
                // A wide character's tail adds nothing of its own.
                if c.is_empty() && i > 0 && is_wide_lead(&span[i - 1]) {
                    continue;
                }
                line.push_str(if c.is_empty() { " " } else { c });
            }
            let soft = (wrapped || joined) && r != b.row;
            if !soft {
                line.truncate(line.trim_end().len());
            }
            out.push_str(&line);
            if r != b.row && !soft {
                out.push('\n');
            }
        }
        out
    }
}

/// The unit around `at`: the cell, the word it is in (or the run of blanks,
/// or the one other character), or the line (a soft-wrapped line whole).
fn expand(rows: &dyn Rows, at: Point, unit: SelectUnit) -> (Point, Point) {
    let cols = rows.cols().max(1);
    match unit {
        SelectUnit::Cell => (at, at),
        SelectUnit::Line => {
            let mut first = at.row;
            while first > 0 && rows.row(first - 1).is_some_and(|(_, w)| w) {
                first -= 1;
            }
            let mut last = at.row;
            while rows.row(last).is_some_and(|(_, w)| w) {
                last += 1;
            }
            (Point::new(first, 0), Point::new(last, cols - 1))
        }
        SelectUnit::Word => {
            let Some((cells, _)) = rows.row(at.row) else { return (at, at) };
            let col = (at.col as usize).min(cells.len().saturating_sub(1));
            // A wide character's tail belongs to the character before it.
            let col = if cells.get(col).is_some_and(String::is_empty) && col > 0 && cells[col - 1].chars().count() > 0
                && is_wide_lead(&cells[col - 1])
            {
                col - 1
            } else {
                col
            };
            let class = |s: &str| -> u8 {
                if s.is_empty() || s == " " {
                    0
                } else if is_word(s) {
                    1
                } else {
                    2
                }
            };
            // On a URL: all of it, over the rows it wraps across (a sign-in link
            // a program printed runs over many), without the punctuation after it.
            if let Some(span) = url_span(rows, Point::new(at.row, col as u16)) {
                return span;
            }
            let want = class(cells.get(col).map_or("", String::as_str));
            if want == 2 {
                return (Point::new(at.row, col as u16), Point::new(at.row, col as u16));
            }
            // A wide tail (empty after a wide lead) counts as its lead's class.
            let class_at = |i: usize| -> u8 {
                let c = &cells[i];
                if c.is_empty() && i > 0 && is_wide_lead(&cells[i - 1]) { class(&cells[i - 1]) } else { class(c) }
            };
            let mut a = col;
            while a > 0 && class_at(a - 1) == want {
                a -= 1;
            }
            let mut b = col;
            while b + 1 < cells.len() && class_at(b + 1) == want {
                b += 1;
            }
            (Point::new(at.row, a as u16), Point::new(at.row, b as u16))
        }
    }
}

/// Whether row `r` runs on into the next as far as a URL goes: the terminal
/// marked it soft-wrapped, or it is full to its right edge with URL
/// characters and the next row goes on with them rather than starting a URL
/// of its own (a program that moves the cursor itself, tmux for one, leaves
/// no soft-wrap mark).
pub(crate) fn url_continues(rows: &dyn Rows, r: u64) -> bool {
    let Some((cells, wrapped)) = rows.row(r) else { return false };
    if wrapped {
        return true;
    }
    let url_cell = |s: Option<&String>| s.is_some_and(|s| s.chars().count() == 1 && s.chars().all(urls::is_url_char));
    if !url_cell(cells.get(rows.cols().max(1) as usize - 1)) {
        return false;
    }
    let Some((next, _)) = rows.row(r + 1) else { return false };
    let head: String = next.iter().take(12).map(|c| if c.is_empty() { " " } else { c.as_str() }).collect();
    // A row that opens with a bracket or a quote before a scheme starts a URL of its own too: `(https://…`.
    url_cell(next.first()) && !urls::starts_with_scheme(head.trim_start_matches(['(', '[', '\'']))
}

/// The URL that covers `at`, from its first cell to its last, followed over
/// the rows it wraps across ([`url_continues`]); `None` when `at` is on none.
fn url_span(rows: &dyn Rows, at: Point) -> Option<(Point, Point)> {
    let (cells, _) = rows.row(at.row)?;
    if !cells.get(at.col as usize).is_some_and(|s| s.chars().next().is_some_and(urls::is_url_char)) {
        return None;
    }
    let mut first = at.row;
    while first > 0 && at.row - first < URL_ROWS && url_continues(rows, first - 1) {
        first -= 1;
    }
    let mut last = at.row;
    while last - at.row < URL_ROWS && url_continues(rows, last) {
        last += 1;
    }
    let cols = rows.cols().max(1) as usize;
    let mut text: Vec<String> = Vec::new();
    let mut points: Vec<Point> = Vec::new();
    for r in first..=last {
        let Some((row, _)) = rows.row(r) else { break };
        for (c, s) in row.into_iter().take(cols).enumerate() {
            points.push(Point::new(r, c as u16));
            text.push(s);
        }
    }
    let i = points.iter().position(|p| *p == at)?;
    let refs: Vec<&str> = text.iter().map(String::as_str).collect();
    let (a, b, _) = urls::find_spans(&refs).into_iter().find(|(a, b, _)| *a <= i && i <= *b)?;
    Some((points[a], points[b]))
}

/// Whether a cell's text is a double-width character (its tail follows).
pub(crate) fn is_wide_lead(s: &str) -> bool {
    s.chars().next().is_some_and(|c| {
        let c = c as u32;
        (0x1100..=0x115F).contains(&c)
            || (0x2E80..=0xA4CF).contains(&c)
            || (0xAC00..=0xD7A3).contains(&c)
            || (0xF900..=0xFAFF).contains(&c)
            || (0xFE30..=0xFE4F).contains(&c)
            || (0xFF00..=0xFF60).contains(&c)
            || (0xFFE0..=0xFFE6).contains(&c)
            || (0x1F300..=0x1FAFF).contains(&c)
            || (0x20000..=0x3FFFD).contains(&c)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows given as text, `\` at the end marking a soft wrap.
    struct Text(Vec<(Vec<String>, bool)>, u16);

    impl Text {
        fn new(cols: u16, lines: &[&str]) -> Text {
            Text(
                lines
                    .iter()
                    .map(|l| {
                        let (l, wrap) = l.strip_suffix('\\').map_or((*l, false), |l| (l, true));
                        let mut cells: Vec<String> = Vec::new();
                        for ch in l.chars() {
                            cells.push(ch.to_string());
                            if is_wide_lead(&ch.to_string()) {
                                cells.push(String::new());
                            }
                        }
                        cells.resize(cols as usize, String::new());
                        (cells, wrap)
                    })
                    .collect(),
                cols,
            )
        }
    }

    impl Rows for Text {
        fn cols(&self) -> u16 {
            self.1
        }
        fn row(&self, row: u64) -> Option<(Vec<String>, bool)> {
            self.0.get(row as usize).cloned()
        }
    }

    #[test]
    fn a_word_is_a_path_or_url_or_identifier() {
        let t = Text::new(40, &["$ vim ~/src/regina/main.rs && ls", "see https://x.example/a?b=1#c now"]);
        let s = Selection::start(&t, Point::new(0, 10), SelectUnit::Word);
        assert_eq!(s.text(&t), "~/src/regina/main.rs");
        let s = Selection::start(&t, Point::new(1, 6), SelectUnit::Word);
        assert_eq!(s.text(&t), "https://x.example/a?b=1#c");
        // On a blank: the run of blanks, which copies as nothing.
        let s = Selection::start(&t, Point::new(0, 38), SelectUnit::Word);
        assert_eq!(s.range(&t), (Point::new(0, 32), Point::new(0, 39)));
        assert_eq!(s.text(&t), "");
        // Another character alone.
        let t = Text::new(10, &["a (b) c"]);
        assert_eq!(Selection::start(&t, Point::new(0, 2), SelectUnit::Word).text(&t), "(");
    }

    #[test]
    fn dragging_grows_by_the_unit_in_both_directions() {
        let t = Text::new(30, &["alpha beta gamma", "delta epsilon"]);
        let mut s = Selection::start(&t, Point::new(0, 7), SelectUnit::Word);
        assert_eq!(s.text(&t), "beta");
        s.extend(Point::new(1, 2));
        assert_eq!(s.text(&t), "beta gamma\ndelta");
        s.extend(Point::new(0, 1));
        assert_eq!(s.text(&t), "alpha beta");
        let mut s = Selection::start(&t, Point::new(0, 3), SelectUnit::Cell);
        s.extend(Point::new(0, 8));
        assert_eq!(s.text(&t), "ha bet");
        assert!(s.contains(&t, Point::new(0, 5)) && !s.contains(&t, Point::new(0, 9)));
    }

    #[test]
    fn lines_follow_soft_wraps_and_copy_without_the_break() {
        let t = Text::new(8, &["first", "a long l\\", "ine here", "last"]);
        let s = Selection::start(&t, Point::new(2, 3), SelectUnit::Line);
        assert_eq!(s.range(&t), (Point::new(1, 0), Point::new(2, 7)));
        assert_eq!(s.text(&t), "a long line here");
        let mut s = Selection::start(&t, Point::new(0, 0), SelectUnit::Line);
        s.extend(Point::new(3, 0));
        assert_eq!(s.text(&t), "first\na long line here\nlast");
    }

    /// What a phone's copy puts on the clipboard (docs/selection.md, "Copying on a phone": the Copy menu's own
    /// text): a word selection dragged over rows drops the trailing blanks of a row the program ended, keeps a
    /// soft-wrapped row's own blanks and joins it to the next with no line break, and a handle's move does too.
    #[test]
    fn a_copied_selection_trims_ended_rows_and_joins_wrapped_ones() {
        // A row wraps once it is full: "say hi there" fills the 12 columns and goes on in "gamma delta".
        let t = Text::new(12, &["ls -l   ", "say hi there\\", " gamma delta", "  "]);
        let mut s = Selection::start(&t, Point::new(0, 0), SelectUnit::Word);
        s.extend(Point::new(2, 3));
        assert_eq!(s.text(&t), "ls -l\nsay hi there gamma");
        s.drag_handle(&t, true, Point::new(3, 1));
        assert_eq!(s.text(&t), "ls -l\nsay hi there gamma delta\n", "a blank last row adds only its break");
        // Blanks alone copy as nothing: the phone never copies such a selection.
        assert_eq!(Selection::start(&t, Point::new(3, 0), SelectUnit::Word).text(&t), "");
    }

    #[test]
    fn handles_move_either_end_by_cells() {
        let t = Text::new(30, &["alpha beta gamma"]);
        let mut s = Selection::start(&t, Point::new(0, 7), SelectUnit::Word);
        s.drag_handle(&t, true, Point::new(0, 12));
        assert_eq!(s.text(&t), "beta ga");
        s.drag_handle(&t, false, Point::new(0, 2));
        assert_eq!(s.text(&t), "pha beta ga");
        // The start handle dragged past the end swaps them.
        s.drag_handle(&t, false, Point::new(0, 14));
        assert_eq!(s.text(&t), "amm", "from the old end through the new point");
    }

    #[test]
    fn wide_characters_select_whole() {
        let t = Text::new(20, &["ab 中文字 cd"]);
        // Columns: a b ' ' 中 _ 文 _ 字 _ ' ' c d; a press on 文's tail takes the word.
        let s = Selection::start(&t, Point::new(0, 6), SelectUnit::Word);
        assert_eq!(s.text(&t), "中文字");
    }


    /// `text` cut into rows of `cols`, each but the last marked soft-wrapped
    /// when `marked` (a terminal's own wrap), else left unmarked (a program that
    /// broke the line itself).
    fn wrapped(cols: usize, text: &str, marked: bool) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let rows: Vec<String> = chars.chunks(cols).map(|c| c.iter().collect()).collect();
        let n = rows.len();
        rows.into_iter().enumerate().map(|(i, r)| if marked && i + 1 < n { format!("{r}\\") } else { r }).collect()
    }

    /// An obviously fake sign-in link, long enough to wrap: percent-encoding, a query, a fragment.
    const LONG: &str = "https://signin.example.invalid/platform/authorize?request_uri=urn%3Aietf%3Aparams%3Aoauth%3Arequest_uri%3Afake-0123456789abcdef&client_id=regina-test&state=x%2Fy#done";

    fn lines(cols: usize, before: &str, url_line: &str, marked: bool, after: &[&str]) -> Vec<String> {
        let mut out = vec![before.to_string()];
        out.extend(wrapped(cols, url_line, marked));
        out.extend(after.iter().map(|s| s.to_string()));
        out
    }

    #[test]
    fn a_double_tap_on_a_wrapped_url_takes_it_whole_over_every_row() {
        for marked in [true, false] {
            let rows = lines(40, "$ aws login", &format!("Open {LONG}"), marked, &["$ "]);
            let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
            let t = Text::new(40, &refs);
            let n = (5 + LONG.len()).div_ceil(40) as u64;
            assert!(n >= 4, "the link wraps over {n} rows");
            // Pressed on any of its rows: the first, a middle one, the last.
            for row in [1, 2, n] {
                let s = Selection::start(&t, Point::new(row, if row == 1 { 10 } else { 0 }), SelectUnit::Word);
                let (a, b) = s.range(&t);
                assert_eq!(a, Point::new(1, 5), "marked={marked} row={row}: starts at the scheme");
                assert_eq!(b.row, n, "marked={marked} row={row}: ends on the last row");
                assert_eq!(s.text(&t), LONG, "marked={marked} row={row}: one line, no break inside");
                assert!(!s.text(&t).contains('\n'));
                // Every row in between is selected, edge to edge.
                for r in 2..n {
                    assert!(s.contains(&t, Point::new(r, 0)) && s.contains(&t, Point::new(r, 39)), "row {r}");
                }
            }
        }
    }

    #[test]
    fn a_url_on_the_last_row_of_the_screen_is_taken_whole() {
        let rows = lines(32, "output", LONG, true, &[]);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let t = Text::new(32, &refs);
        let last = rows.len() as u64 - 1;
        let s = Selection::start(&t, Point::new(last, 0), SelectUnit::Word);
        assert_eq!(s.text(&t), LONG);
        assert_eq!(s.range(&t).0, Point::new(1, 0));
    }

    #[test]
    fn punctuation_after_a_url_is_left_out() {
        let rows = lines(30, "see", &format!("(go to {LONG}).,; then"), true, &[]);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let t = Text::new(30, &refs);
        let s = Selection::start(&t, Point::new(2, 4), SelectUnit::Word);
        assert_eq!(s.text(&t), LONG);
        for tail in [")", ".", ",", ";", ":", "!"] {
            let t = Text::new(80, &[&format!("at https://x.example/a?b=1{tail} next")]);
            assert_eq!(Selection::start(&t, Point::new(0, 8), SelectUnit::Word).text(&t), "https://x.example/a?b=1", "{tail}");
        }
        // A bracket the URL opened stays.
        let t = Text::new(80, &["see https://x.example/wiki/A_(b) now"]);
        assert_eq!(Selection::start(&t, Point::new(0, 8), SelectUnit::Word).text(&t), "https://x.example/wiki/A_(b)");
    }

    #[test]
    fn off_a_url_a_double_tap_still_takes_the_word() {
        let t = Text::new(20, &["abcdefghij klmnopqrs\\", "tuv https://x.exampl\\", "e/a"]);
        assert_eq!(Selection::start(&t, Point::new(0, 3), SelectUnit::Word).text(&t), "abcdefghij");
        assert_eq!(Selection::start(&t, Point::new(1, 1), SelectUnit::Word).text(&t), "tuv");
        // The word path's own wide characters and blanks are untouched.
        let t = Text::new(20, &["ab 中文字 cd"]);
        assert_eq!(Selection::start(&t, Point::new(0, 6), SelectUnit::Word).text(&t), "中文字");
    }

    #[test]
    fn urls_on_rows_next_to_each_other_stay_apart_unless_wrapped() {
        // Short rows, unmarked: two URLs.
        let t = Text::new(40, &["https://one.example/a", "https://two.example/b"]);
        assert_eq!(Selection::start(&t, Point::new(0, 10), SelectUnit::Word).text(&t), "https://one.example/a");
        assert_eq!(Selection::start(&t, Point::new(1, 10), SelectUnit::Word).text(&t), "https://two.example/b");
        // The first full to the right edge, unmarked, the next starting a URL of its own: still two.
        let first = format!("https://one.example/{}", "a".repeat(20));
        assert_eq!(first.len(), 40);
        let t = Text::new(40, &[&first, "https://two.example/b"]);
        assert_eq!(Selection::start(&t, Point::new(0, 10), SelectUnit::Word).text(&t), first);
        assert_eq!(Selection::start(&t, Point::new(1, 3), SelectUnit::Word).text(&t), "https://two.example/b");
        // The next row opening a bracket around a URL of its own: still two.
        let t = Text::new(40, &[&first, "(https://two.example/b)"]);
        assert_eq!(Selection::start(&t, Point::new(0, 10), SelectUnit::Word).text(&t), first);
        assert_eq!(Selection::start(&t, Point::new(1, 5), SelectUnit::Word).text(&t), "https://two.example/b");
        // A row that ends in a blank never runs on, even full of URL characters before it.
        let t = Text::new(24, &["https://one.example/a b", "c/d"]);
        assert_eq!(Selection::start(&t, Point::new(0, 3), SelectUnit::Word).text(&t), "https://one.example/a");
    }

    /// Rows that count how many were read.
    struct Counting(Text, std::cell::Cell<usize>);

    impl Rows for Counting {
        fn cols(&self) -> u16 {
            self.0.cols()
        }
        fn row(&self, row: u64) -> Option<(Vec<String>, bool)> {
            self.1.set(self.1.get() + 1);
            self.0.row(row)
        }
    }

    #[test]
    fn a_bounded_read_of_a_long_selection_stops_early() {
        let lines: Vec<String> = (0..5000).map(|i| format!("{i:05} {}", "x".repeat(30))).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let t = Counting(Text::new(40, &refs), std::cell::Cell::new(0));
        let mut s = Selection::start(&t, Point::new(0, 0), SelectUnit::Cell);
        s.extend(Point::new(4999, 39));
        t.1.set(0);
        let some = s.text_up_to(&t, 1000);
        assert!(some.len() >= 1000 && some.len() < 1100, "{}", some.len());
        assert!(t.1.get() < 40, "read {} rows for 1000 bytes", t.1.get());
        assert!(s.text(&t).starts_with(&some), "the same text, cut short");
    }
}
