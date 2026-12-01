//! Finding text in the whole scrollback and screen: the cells each match
//! covers, in the same row space as a [`Point`], so the view can mark them and
//! step from one to the next.
//!
//! A run of soft-wrapped rows is one logical line, so a match may span a wrap.
//! A wide character's tail cell adds no character of its own, a blank cell is a
//! space, and the trailing blanks of a line that ends without a wrap are
//! padding, not text.

use regex::RegexBuilder;

use crate::selection::{Point, Rows, is_wide_lead};

/// What to look for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// The text, or the pattern when `regex` is set.
    pub text: String,
    /// Whether the case matters. Off, a literal is compared one character for
    /// one against its lowercase and a pattern is case insensitive.
    pub case_sensitive: bool,
    /// Whether `text` is a regular expression.
    pub regex: bool,
}

/// One match.
///
/// Inclusive: `end` is the last cell the match covers. A wide character covers
/// its tail cell as well as its lead, so a match ending on one ends on the
/// tail's column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// The first cell the match covers.
    pub start: Point,
    /// The last cell it covers, inclusive.
    pub end: Point,
}

/// The most matches one search returns, so a common letter in a long
/// scrollback does not fill the memory.
pub const MAX_MATCHES: usize = 10_000;

/// How many matches before the one binary search finds are tried for the point,
/// since a caller may hand over matches that overlap.
const LOOK_BACK: usize = 8;

/// Every match in rows `0..total`, in document order.
///
/// Each run of soft-wrapped rows is read as one logical line, so a match may
/// span a wrap. A wide character's tail cell adds no character, a blank cell is
/// a space, and the trailing blanks of a line that ends without a wrap are
/// dropped, so `foo ` does not match `foo` padded to the edge of the screen.
///
/// A literal is non-overlapping and read left to right, so `aa` in `aaaa` is
/// two matches. A pattern is that of the `regex` crate, and its zero length
/// matches are skipped because they mark no cell.
///
/// `Err` when the pattern does not parse, with the first line of the reason.
pub fn find_all(rows: &dyn Rows, total: u64, q: &Query) -> Result<Vec<Match>, String> {
    let mut out: Vec<Match> = Vec::new();
    if q.text.is_empty() || total == 0 {
        return Ok(out);
    }
    // A literal, folded one for one when the case does not matter.
    let cs = q.case_sensitive;
    let needle: Vec<char> = q.text.chars().map(|c| if cs { c } else { fold(c) }).collect();
    let re = if q.regex {
        let re = RegexBuilder::new(&q.text)
            .case_insensitive(!q.case_sensitive)
            .multi_line(false)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| first_line(&e.to_string()))?;
        Some(re)
    } else {
        None
    };
    let mut row = 0;
    'lines: while row < total {
        // The logical line: its characters and the cell each one is in.
        let mut chars: Vec<char> = Vec::new();
        let mut points: Vec<Point> = Vec::new();
        let mut any = false;
        while row < total {
            let Some((cells, wrapped)) = rows.row(row) else { break };
            any = true;
            for (col, cell) in cells.iter().enumerate() {
                if cell.is_empty() {
                    // A wide character's tail is part of its lead.
                    if col > 0 && is_wide_lead(&cells[col - 1]) {
                        continue;
                    }
                    chars.push(' ');
                    points.push(Point::new(row, col as u16));
                } else {
                    for c in cell.chars() {
                        chars.push(c);
                        points.push(Point::new(row, col as u16));
                    }
                }
            }
            row += 1;
            if !wrapped {
                break;
            }
        }
        if !any {
            break 'lines;
        }
        // The line ends without a wrap here: its trailing blanks are the
        // screen's padding, not text.
        while chars.last() == Some(&' ') {
            chars.pop();
            points.pop();
        }
        if let Some(re) = &re {
            let text: String = chars.iter().collect();
            // The byte offset of each character, then the line's length, so a
            // match's bytes become character indices, which stay aligned.
            let mut bytes: Vec<usize> = Vec::with_capacity(chars.len() + 1);
            let mut at = 0;
            for c in &chars {
                bytes.push(at);
                at += c.len_utf8();
            }
            bytes.push(at);
            for m in re.find_iter(&text) {
                if m.start() == m.end() {
                    continue;
                }
                let first = bytes.partition_point(|b| *b < m.start());
                let last = bytes.partition_point(|b| *b < m.end()) - 1;
                out.push(span(&chars, &points, first, last));
                if out.len() >= MAX_MATCHES {
                    break;
                }
            }
        } else {
            let same = |c: char, want: char| if cs { c == want } else { fold(c) == want };
            let n = needle.len();
            let mut i = 0;
            while i + n <= chars.len() {
                if same(chars[i], needle[0]) && (1..n).all(|k| same(chars[i + k], needle[k])) {
                    out.push(span(&chars, &points, i, i + n - 1));
                    if out.len() >= MAX_MATCHES {
                        break;
                    }
                    i += n;
                } else {
                    i += 1;
                }
            }
        }
        if out.len() >= MAX_MATCHES {
            break 'lines;
        }
    }
    Ok(out)
}

/// The match a run of characters covers, from its first cell to its last.
fn span(chars: &[char], points: &[Point], first: usize, last: usize) -> Match {
    let mut end = points[last];
    if wide(chars[last]) {
        // A wide character covers its tail cell too.
        end.col = end.col.saturating_add(1);
    }
    Match { start: points[first], end }
}

/// The match to go to from `from`: the first one starting at or after it, or
/// with `backwards` the last one starting before it, wrapping around at either
/// end. `None` when there are no matches.
pub fn nearest(matches: &[Match], from: Point, backwards: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let after = matches.partition_point(|m| m.start < from);
    Some(if backwards {
        after.checked_sub(1).unwrap_or(matches.len() - 1)
    } else if after == matches.len() {
        0
    } else {
        after
    })
}

/// (whether `p` is inside any match, whether it is inside `matches[idx]`).
///
/// `matches` is sorted by start, as [`find_all`] returns it, so the match
/// covering a point is found by binary search.
pub fn is_current_or_in(matches: &[Match], idx: Option<usize>, p: Point) -> (bool, bool) {
    let inside = covering(matches, p);
    let current = idx.is_some_and(|i| matches.get(i).is_some_and(|m| m.start <= p && p <= m.end));
    (inside.is_some(), current)
}

/// The index of a match covering `p`, if one does.
fn covering(matches: &[Match], p: Point) -> Option<usize> {
    // The last match starting at or before `p`, then the few before it, which
    // only overlap it when a caller hands over overlapping matches.
    let mut i = matches.partition_point(|m| m.start <= p);
    for _ in 0..LOOK_BACK {
        i = i.checked_sub(1)?;
        if matches[i].end >= p {
            return Some(i);
        }
    }
    None
}

/// One character's lowercase, one for one with the original, so a folded text
/// keeps the same character indices.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Whether a character is drawn two cells wide.
fn wide(c: char) -> bool {
    let mut buf = [0u8; 4];
    is_wide_lead(c.encode_utf8(&mut buf))
}

/// The first line of a message, since a pattern error arrives formatted over
/// several.
fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or_default().trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows given as text, `\` at the end marking a soft wrap, a wide
    /// character followed by its empty tail cell.
    struct Text(Vec<(Vec<String>, bool)>, u16);

    impl Text {
        fn new(cols: u16, lines: &[&str]) -> Text {
            Text(
                lines
                    .iter()
                    .map(|l| {
                        let (l, wrapped) = l.strip_suffix('\\').map_or((*l, false), |l| (l, true));
                        let mut cells: Vec<String> = Vec::new();
                        for c in l.chars() {
                            cells.push(c.to_string());
                            if wide(c) {
                                cells.push(String::new());
                            }
                        }
                        cells.resize(cols as usize, String::new());
                        (cells, wrapped)
                    })
                    .collect(),
                cols,
            )
        }

        /// Every match over the whole text.
        fn all(&self, q: &Query) -> Vec<Match> {
            find_all(self, self.0.len() as u64, q).expect("a pattern that parses")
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

    fn literal(text: &str) -> Query {
        Query { text: text.to_string(), case_sensitive: false, regex: false }
    }

    fn pattern(text: &str) -> Query {
        Query { text: text.to_string(), case_sensitive: false, regex: true }
    }

    fn at(row: u64, col: u16) -> Point {
        Point::new(row, col)
    }

    fn span(row: u64, from: u16, to: u16) -> Match {
        Match { start: at(row, from), end: at(row, to) }
    }

    #[test]
    fn a_literal_ignores_case_until_it_is_told_not_to() {
        let t = Text::new(40, &["Hello World", "hello again"]);
        assert_eq!(t.all(&literal("hello")), vec![span(0, 0, 4), span(1, 0, 4)]);
        assert_eq!(t.all(&literal("WORLD")), vec![span(0, 6, 10)]);
        let mut q = literal("hello");
        q.case_sensitive = true;
        assert_eq!(t.all(&q), vec![span(1, 0, 4)]);
        let mut q = literal("WORLD");
        q.case_sensitive = true;
        assert!(t.all(&q).is_empty(), "the row has no capitals");
    }

    #[test]
    fn a_regex_finds_what_it_describes() {
        let t = Text::new(40, &["vim main.rs", "vim lib.rs 12"]);
        assert_eq!(t.all(&pattern(r"vim (\w+)\.rs")), vec![span(0, 0, 10), span(1, 0, 9)]);
        assert_eq!(t.all(&pattern(r"\d+")), vec![span(1, 11, 12)]);
        // Case insensitive unless asked.
        assert_eq!(t.all(&pattern(r"VIM LIB")).len(), 1);
        let mut q = pattern(r"VIM LIB");
        q.case_sensitive = true;
        assert!(t.all(&q).is_empty());
    }

    #[test]
    fn a_bad_pattern_is_an_error_on_one_line() {
        let t = Text::new(20, &["text"]);
        let err = find_all(&t, 1, &pattern("a(")).expect_err("an unclosed group");
        assert!(!err.is_empty() && !err.contains('\n'), "{err:?}");
    }

    #[test]
    fn a_match_may_span_a_soft_wrap() {
        let t = Text::new(8, &["a long l\\", "ine here", "last"]);
        assert_eq!(t.all(&literal("line")), vec![Match { start: at(0, 7), end: at(1, 2) }]);
        // The wrap is not a line break, so the words either side are one line.
        assert_eq!(t.all(&literal("long line")), vec![Match { start: at(0, 2), end: at(1, 2) }]);
        assert_eq!(t.all(&literal("here")), vec![span(1, 4, 7)]);
        // A line that does not wrap still ends.
        assert!(t.all(&literal("herelast")).is_empty());
    }

    #[test]
    fn cells_after_a_wide_character_are_counted_as_cells() {
        // Columns: a b ' ' 中 _ 文 _ 字 _ ' ' c d
        let t = Text::new(20, &["ab 中文字 cd"]);
        assert_eq!(t.all(&literal("中")), vec![span(0, 3, 4)], "its tail is part of it");
        assert_eq!(t.all(&literal("文字")), vec![span(0, 5, 8)]);
        assert_eq!(t.all(&literal("cd")), vec![span(0, 10, 11)], "after the wide cells");
        assert!(t.all(&literal("c d")).is_empty());
    }

    #[test]
    fn trailing_blanks_are_padding_but_ones_inside_are_text() {
        let t = Text::new(10, &["foo", "a b"]);
        assert_eq!(t.all(&literal("foo")), vec![span(0, 0, 2)]);
        assert!(t.all(&literal("foo ")).is_empty(), "the row is padded with blanks");
        assert_eq!(t.all(&literal("a b")), vec![span(1, 0, 2)]);
    }

    #[test]
    fn literal_matches_do_not_overlap() {
        let t = Text::new(10, &["aaaa"]);
        assert_eq!(t.all(&literal("aa")), vec![span(0, 0, 1), span(0, 2, 3)]);
    }

    #[test]
    fn zero_length_matches_mark_nothing() {
        let t = Text::new(10, &["axb"]);
        assert!(t.all(&pattern("^")).is_empty());
        assert!(t.all(&pattern("")).is_empty());
        assert_eq!(t.all(&pattern("x*")), vec![span(0, 1, 1)], "only the x itself");
        assert_eq!(t.all(&pattern("x?b")), vec![span(0, 1, 2)]);
    }

    #[test]
    fn an_empty_query_finds_nothing() {
        let t = Text::new(10, &["abc"]);
        assert!(t.all(&literal("")).is_empty());
        assert!(t.all(&pattern("")).is_empty());
        assert!(find_all(&t, 0, &literal("abc")).expect("no pattern").is_empty());
    }

    #[test]
    fn nearest_steps_forward_and_backward_and_wraps() {
        let t = Text::new(10, &["a a a"]);
        let m = t.all(&literal("a"));
        assert_eq!(m.len(), 3);
        assert_eq!(nearest(&m, at(0, 0), false), Some(0));
        assert_eq!(nearest(&m, at(0, 1), false), Some(1));
        assert_eq!(nearest(&m, at(0, 2), false), Some(1));
        assert_eq!(nearest(&m, at(0, 5), false), Some(0), "wraps to the first");
        assert_eq!(nearest(&m, at(0, 0), true), Some(2), "wraps to the last");
        assert_eq!(nearest(&m, at(0, 3), true), Some(1));
        assert_eq!(nearest(&m, at(0, 5), true), Some(2));
        assert_eq!(nearest(&[], at(0, 0), false), None);
        assert_eq!(nearest(&[], at(0, 0), true), None);
    }

    #[test]
    fn a_point_is_in_a_match_and_in_the_current_one() {
        let t = Text::new(10, &["a a a"]);
        let m = t.all(&literal("a"));
        assert_eq!(is_current_or_in(&m, Some(0), at(0, 0)), (true, true));
        assert_eq!(is_current_or_in(&m, Some(0), at(0, 2)), (true, false));
        assert_eq!(is_current_or_in(&m, Some(2), at(0, 4)), (true, true));
        assert_eq!(is_current_or_in(&m, None, at(0, 4)), (true, false));
        assert_eq!(is_current_or_in(&m, Some(0), at(0, 1)), (false, false), "the blank between");
        assert_eq!(is_current_or_in(&m, Some(9), at(0, 0)), (true, false), "no such match");
    }
}
