//! Text selection on the whole screen (scrollback included), by cell, word
//! or line, and the text it copies.
//!
//! Points are in the scrollbar's row space (row 0 the oldest scrollback row),
//! so a selection stays on its text while the view scrolls.

use regina_frame::msg::SelectUnit;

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
            let soft = wrapped && r != b.row;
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
