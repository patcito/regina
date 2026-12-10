//! The canvas's own copy of a selection while it is being placed.
//!
//! The terminal's selection lives with its session (regina-terminal), on the
//! data side of the plan, and comes back in each [`Frame`] ([`Frame::sel`]).
//! Between a touch and that frame lie the view's message queue, the data
//! crate and the plan, whatever the program is printing meanwhile, so a drag
//! drawn only from frames trails the finger. The canvas therefore moves its
//! own copy at once, from the same messages it posts, and draws that until
//! the terminal reports it has applied them ([`Frame::sel_ack`]).
//!
//! Points are row ids ([`Frame::row_base`] plus the scrollback row), which
//! stay with their text while output scrolls, old rows are dropped or history
//! is put in above, so the copy and the frames it is drawn over always agree
//! on which text is selected.
//!
//! A word or a line is grown from the frame's own cells, as the terminal grows
//! it from its grid: a word by the same classes, a URL found in the text over
//! the rows on screen. Where the terminal can see more (a URL running off the
//! screen, a soft-wrapped line), its answer replaces the copy a moment later.

use crate::frame::{Abs, Attrs, Frame};
use crate::msg::SelectUnit;

/// A cell by row id: (row id, column).
pub type Id = (i64, u16);

/// A selection the canvas placed ahead of the terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    /// `None`: cleared (a tap, Clear), until the terminal says so too.
    span: Option<Span>,
    /// The number of the last message this copy is ahead by.
    pub seq: u32,
    /// A finger or a button is still placing it.
    pub placing: bool,
    /// When it was let go, on the canvas's clock (ms).
    pub done_at: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    anchor: (Id, Id),
    head: Id,
    unit: SelectUnit,
}

impl Local {
    /// A selection starting at `at`, grown by `unit` over `frame`'s cells.
    pub fn start(frame: &Frame, at: Id, unit: SelectUnit, seq: u32) -> Local {
        Local { span: Some(Span { anchor: expand(frame, at, unit), head: at, unit }), seq, placing: true, done_at: 0.0 }
    }

    /// No selection (a tap, Clear).
    pub fn cleared(seq: u32) -> Local {
        Local { span: None, seq, placing: false, done_at: 0.0 }
    }

    /// The moving end goes to `to`. A copy with nothing to extend (the
    /// terminal's own selection, `current`) starts from that one, kept whole
    /// as the anchor, cell by cell.
    pub fn extend(&mut self, current: Option<(Id, Id)>, to: Id, seq: u32) {
        self.seq = seq;
        match self.span.as_mut() {
            Some(s) => s.head = to,
            None => {
                if let Some(anchor) = current {
                    self.span = Some(Span { anchor, head: to, unit: SelectUnit::Cell });
                }
            }
        }
    }

    /// A handle dragged to `to`: the start one (`end` false) or the end one
    /// of `current` (this copy's range, else the terminal's). The other end
    /// stays, and the selection grows by cells from then on, as the terminal's.
    pub fn handle(current: Option<(Id, Id)>, end: bool, to: Id, seq: u32) -> Local {
        let span = current.map(|(a, b)| {
            let stays = if end { a } else { b };
            Span { anchor: (stays, stays), head: to, unit: SelectUnit::Cell }
        });
        Local { span, seq, placing: true, done_at: 0.0 }
    }

    /// The first and last selected cells, in order, grown to whole units over
    /// `frame`'s cells; `None` when cleared.
    pub fn range(&self, frame: &Frame) -> Option<(Id, Id)> {
        let s = self.span?;
        let head = expand(frame, s.head, s.unit);
        Some(if s.head < s.anchor.0 { (head.0, s.anchor.1) } else { (s.anchor.0, head.1.max(s.anchor.1)) })
    }
}

/// The row id of a frame's scrollback row.
pub fn id(frame: &Frame, abs: Abs) -> Id {
    (abs.0 as i64 + frame.row_base, abs.1)
}

/// A row id back to `frame`'s scrollback rows (clamped to its first row).
pub fn abs(frame: &Frame, id: Id) -> Abs {
    ((id.0 - frame.row_base).max(0) as u64, id.1)
}

/// A range by row id on `frame`'s scrollback rows: `None` when all of it was
/// dropped off the top, from the first cell when only its start was.
pub fn abs_range(frame: &Frame, (a, b): (Id, Id)) -> Option<(Abs, Abs)> {
    if b.0 < frame.row_base {
        return None;
    }
    let a = if a.0 < frame.row_base { (0, 0) } else { abs(frame, a) };
    Some((a, abs(frame, b)))
}

/// The cells of a row id on `frame` (the viewport and the rows just above and
/// below it), or `None` when it is not drawn there.
fn row_cells(frame: &Frame, row: i64) -> Option<&[crate::FrameCell]> {
    let view = row - frame.row_base - frame.scroll.offset as i64;
    if view >= 0 && view < frame.rows as i64 {
        return Some(frame.row(view as u16));
    }
    if view == -1 {
        return frame.above.as_deref();
    }
    if view == frame.rows as i64 {
        return frame.below.as_deref();
    }
    None
}

/// Characters that belong to a word, as the terminal's selection has them: a
/// path, a URL or an identifier is one word.
fn is_word(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_alphanumeric() || "_-./~:@%+=?&#$".contains(c)) || s.chars().count() > 1
}

/// The unit around `at` on `frame`: the cell, the word (or URL, or run of
/// blanks, or the one other character), or the row. A row not on the frame
/// grows nothing: the terminal's answer has it.
fn expand(frame: &Frame, at: Id, unit: SelectUnit) -> (Id, Id) {
    let cols = frame.cols.max(1);
    match unit {
        SelectUnit::Cell => (at, at),
        SelectUnit::Line => ((at.0, 0), (at.0, cols - 1)),
        SelectUnit::Word => {
            let Some(cells) = row_cells(frame, at.0) else { return (at, at) };
            if cells.is_empty() {
                return (at, at);
            }
            let mut col = (at.1 as usize).min(cells.len() - 1);
            // A wide character's tail belongs to the character before it.
            if cells[col].attrs.has(Attrs::WIDE_TAIL) && col > 0 {
                col -= 1;
            }
            // On a URL found in the text: all of it, over the rows on the frame it runs across.
            let link = cells[col].link;
            if link > 0 && frame.links.get(link as usize - 1).is_some_and(|l| !l.explicit) {
                return url_span(frame, (at.0, col as u16), link);
            }
            let class = |c: &crate::FrameCell| -> u8 {
                let t = c.text.as_str();
                if t.is_empty() || t == " " {
                    0
                } else if is_word(t) {
                    1
                } else {
                    2
                }
            };
            let class_at = |i: usize| -> u8 {
                if cells[i].attrs.has(Attrs::WIDE_TAIL) && i > 0 { class(&cells[i - 1]) } else { class(&cells[i]) }
            };
            let want = class_at(col);
            if want == 2 {
                return ((at.0, col as u16), (at.0, col as u16));
            }
            let mut a = col;
            while a > 0 && class_at(a - 1) == want {
                a -= 1;
            }
            let mut b = col;
            while b + 1 < cells.len() && class_at(b + 1) == want {
                b += 1;
            }
            ((at.0, a as u16), (at.0, b as u16))
        }
    }
}

/// The cells of the link `link` around `at`, followed across rows while a row
/// ends in it and the next begins with it.
fn url_span(frame: &Frame, at: Id, link: u16) -> (Id, Id) {
    let cells = row_cells(frame, at.0).unwrap_or(&[]);
    let last = cells.len().saturating_sub(1);
    let mut a = (at.0, at.1);
    while a.1 > 0 && cells[a.1 as usize - 1].link == link {
        a.1 -= 1;
    }
    while a.1 == 0 {
        let Some(prev) = row_cells(frame, a.0 - 1) else { break };
        if prev.last().is_none_or(|c| c.link != link) {
            break;
        }
        let mut c = prev.len() - 1;
        while c > 0 && prev[c - 1].link == link {
            c -= 1;
        }
        a = (a.0 - 1, c as u16);
    }
    let mut b = (at.0, at.1);
    while (b.1 as usize) < last && cells[b.1 as usize + 1].link == link {
        b.1 += 1;
    }
    let mut row_last = last;
    while b.1 as usize == row_last {
        let Some(next) = row_cells(frame, b.0 + 1) else { break };
        if next.first().is_none_or(|c| c.link != link) {
            break;
        }
        let mut c = 0;
        while c + 1 < next.len() && next[c + 1].link == link {
            c += 1;
        }
        row_last = next.len() - 1;
        b = (b.0 + 1, c as u16);
    }
    (a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Link, ScrollInfo};
    use crate::Rgb;

    /// A frame of `lines`, its first row at scrollback row `offset`, row ids `base` ahead.
    fn frame(cols: u16, lines: &[&str], offset: u64, base: i64) -> Frame {
        let mut f = Frame::blank(cols, lines.len() as u16, Rgb::new(200, 200, 200), Rgb::new(0, 0, 0));
        for (r, l) in lines.iter().enumerate() {
            for (c, ch) in l.chars().enumerate() {
                f.cells[r * cols as usize + c].text = ch.to_string();
            }
        }
        f.scroll = ScrollInfo { total: offset + lines.len() as u64, offset, len: lines.len() as u64 };
        f.row_base = base;
        f
    }

    #[test]
    fn a_word_grows_as_the_terminals_and_the_drag_extends_it() {
        let f = frame(30, &["$ cat ~/notes/today.md", "first line", "second"], 100, 5);
        let at = id(&f, (100, 8));
        assert_eq!(at, (105, 8));
        let mut l = Local::start(&f, at, SelectUnit::Word, 1);
        assert_eq!(l.range(&f), Some(((105, 6), (105, 21))));
        // The drag extends by words: the end grows to the end of "first".
        l.extend(None, (106, 2), 2);
        assert_eq!(l.range(&f), Some(((105, 6), (106, 4))));
        // Back above the anchor: the start grows to the word's start, the anchor's end stays.
        l.extend(None, (105, 3), 3);
        assert_eq!(l.range(&f), Some(((105, 2), (105, 21))));
        assert_eq!(l.seq, 3);
        // The frame scrolled (and its rows were renumbered): the same ids, the same text.
        let g = frame(30, &["", "$ cat ~/notes/today.md", "first line", "second"], 40, 64);
        assert_eq!(l.range(&g), Some(((105, 2), (105, 21))));
        assert_eq!(abs(&g, (105, 2)), (41, 2));
    }

    #[test]
    fn a_handle_keeps_the_other_end_and_grows_by_cells() {
        let f = frame(20, &["alpha beta gamma", "delta"], 0, 0);
        let l = Local::handle(Some(((0, 6), (0, 9))), true, (1, 2), 4);
        assert_eq!(l.range(&f), Some(((0, 6), (1, 2))));
        let l = Local::handle(Some(((0, 6), (0, 9))), false, (0, 1), 5);
        assert_eq!(l.range(&f), Some(((0, 1), (0, 9))));
        assert_eq!(Local::cleared(6).range(&f), None);
    }

    #[test]
    fn a_url_is_selected_whole_over_the_rows_it_runs_across() {
        let mut f = frame(10, &["see https:", "//x.examp", "le/a ok"], 0, 0);
        f.links.push(Link { uri: "https://x.example/a".into(), explicit: false });
        for (r, cols) in [(0usize, 4..10), (1, 0..9), (2, 0..4)] {
            for c in cols {
                f.cells[r * 10 + c].link = 1;
            }
        }
        // Row 1 ends before the edge: its last cell is not the link, so it does not run on.
        assert_eq!(Local::start(&f, (0, 6), SelectUnit::Word, 1).range(&f), Some(((0, 4), (1, 8))));
        f.cells[19].link = 1;
        f.cells[19].text = "l".into();
        assert_eq!(Local::start(&f, (1, 3), SelectUnit::Word, 1).range(&f), Some(((0, 4), (2, 3))));
    }

    #[test]
    fn rows_dropped_off_the_top_are_never_drawn_on_the_first_row() {
        let f = frame(10, &["one", "two"], 0, 50);
        assert_eq!(abs_range(&f, ((40, 3), (45, 2))), None, "all of it dropped");
        assert_eq!(abs_range(&f, ((40, 3), (51, 2))), Some(((0, 0), (1, 2))), "its start dropped");
        assert_eq!(abs_range(&f, ((50, 1), (51, 2))), Some(((0, 1), (1, 2))));
        // Extending the terminal's own selection keeps it whole as the anchor.
        let mut l = Local::cleared(1);
        l.extend(Some(((50, 1), (50, 2))), (51, 0), 2);
        assert_eq!(l.range(&f), Some(((50, 1), (51, 0))));
        l.extend(None, (50, 0), 3);
        assert_eq!(l.range(&f), Some(((50, 0), (50, 2))));
    }

    #[test]
    fn a_line_and_a_row_off_the_frame() {
        let f = frame(12, &["one two"], 0, 0);
        assert_eq!(Local::start(&f, (0, 2), SelectUnit::Line, 1).range(&f), Some(((0, 0), (0, 11))));
        // Not on the frame: the cell itself until the terminal answers.
        assert_eq!(Local::start(&f, (9, 2), SelectUnit::Word, 1).range(&f), Some(((9, 2), (9, 2))));
    }
}
