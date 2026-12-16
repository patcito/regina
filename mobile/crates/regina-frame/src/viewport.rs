//! The viewport a canvas shows a grid through when the grid is another screen's and too large
//! to draw whole at a size anyone can read (COMPAT W7a, docs/viewer-size.md).
//!
//! A program in a PTY lays itself out for one size, the size of the screen that has it (the
//! desktop). A phone showing the same terminal cannot get its own layout from the program, so it
//! draws the desktop's grid at a readable cell size and shows the part of it that fits, like a
//! camera over the grid:
//!
//! - across, it shows the content's columns (the blank columns either side of it are cropped,
//!   [`content_cols`]); when they fit, they are drawn as large as the phone's own font allows,
//!   centred; when they do not, the view starts at the content's left edge, and moves only when
//!   what it follows (the cursor, or the place the screen last changed a little: typing in a
//!   program that hides its cursor) leaves it ([`follow_x`]);
//! - down, it shows its own number of rows, anchored to the last row in use (the prompt, the
//!   status line) and moved to keep the cursor in view ([`follow_y`]);
//! - a finger moves it, and it stays where it was put until the cursor moves.
//!
//! Everything here is pure: positions in points from the grid's first column (row), so the
//! canvas's tests and these agree on every number.

use crate::Frame;

/// The narrowest cell, in points, a grid larger than the canvas is drawn at unless a pinch chose
/// another size: about 58 columns of a phone's 390 points in portrait. The font is the smallest
/// whose cell is at least this wide.
pub const MIN_READABLE_CELL: f32 = 6.5;
/// Cells kept between what the view follows and its edge, across.
pub const MARGIN_COLS: f32 = 2.0;
/// Rows kept between what the view follows and its edge, down.
pub const MARGIN_ROWS: f32 = 1.0;
/// Blank columns kept either side of the content when the view crops to it.
pub const CROP_MARGIN: u16 = 1;
/// When what the view follows leaves it on the right, the view moves so it is this far across
/// (from the left): typing then goes on for a third of the view before the next move, instead
/// of moving the view with every key.
pub const LEAD: f32 = 2.0 / 3.0;
/// The view eases toward where it should be with this time constant, in milliseconds.
pub const EASE_MS: f64 = 60.0;
/// A change of the screen on at most this many rows...
pub const SMALL_ROWS: u16 = 2;
/// ...and this many cells is typing (an echo, a caret drawn by the program): its place is followed
/// when the program hides its cursor.
pub const SMALL_CELLS: usize = 16;

fn used(frame: &Frame, col: u16, row: u16) -> bool {
    frame.cell(col, row).is_some_and(|c| !c.text.trim().is_empty())
}

/// The first and last columns holding text over every row of the screen, the cursor's included,
/// widened by [`CROP_MARGIN`] (within the grid). `None` for a blank screen.
pub fn content_cols(frame: &Frame) -> Option<(u16, u16)> {
    let mut span: Option<(u16, u16)> = frame.cursor.map(|c| (c.col, c.col + c.wide as u16));
    for row in 0..frame.rows {
        let first = (0..frame.cols).find(|&c| used(frame, c, row));
        let Some(first) = first else { continue };
        let last = (first..frame.cols).rev().find(|&c| used(frame, c, row)).unwrap_or(first);
        span = Some(span.map_or((first, last), |(a, b)| (a.min(first), b.max(last))));
    }
    let last = frame.cols.saturating_sub(1);
    span.map(|(a, b)| (a.saturating_sub(CROP_MARGIN), b.saturating_add(CROP_MARGIN).min(last)))
}

/// The last row holding text, or the cursor.
pub fn last_used_row(frame: &Frame) -> Option<u16> {
    let text = (0..frame.rows).rev().find(|&r| (0..frame.cols).any(|c| used(frame, c, r)));
    match (text, frame.cursor.map(|c| c.row)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// What changed from one frame of a grid to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    /// The first and last rows that changed.
    pub rows: (u16, u16),
    /// A small change (typing): its last row and the first and last columns that changed there.
    pub small: Option<(u16, u16, u16)>,
}

/// The cells that differ between two frames of one grid shown at one scroll position; `None`
/// when nothing changed, or the two are not comparable (another grid, another scroll position).
pub fn changes(old: &Frame, new: &Frame) -> Option<Change> {
    if (old.cols, old.rows) != (new.cols, new.rows) || old.scroll.offset != new.scroll.offset || old.row_base != new.row_base {
        return None;
    }
    let mut rows: Option<(u16, u16)> = None;
    let mut count = 0usize;
    let mut last: Option<(u16, u16, u16)> = None;
    for r in 0..new.rows {
        let (a, b) = (old.row(r), new.row(r));
        let mut first: Option<usize> = None;
        let mut end = 0usize;
        for c in 0..b.len() {
            let differs = match (a.get(c), b.get(c)) {
                (Some(x), Some(y)) => {
                    x.fg != y.fg || x.bg != y.bg || x.attrs != y.attrs || x.text.trim() != y.text.trim()
                }
                (None, None) => false,
                _ => true,
            };
            if differs {
                if first.is_none() {
                    first = Some(c);
                }
                end = c;
                count += 1;
            }
        }
        let Some(first) = first else { continue };
        rows = Some(rows.map_or((r, r), |(f, _)| (f, r)));
        last = Some((r, first as u16, end as u16));
    }
    let rows = rows?;
    let small = (rows.1 - rows.0 < SMALL_ROWS && count <= SMALL_CELLS).then_some(last).flatten();
    Some(Change { rows, small })
}

/// One axis of the viewport, in points from the grid's first column (row).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    /// How much of it the canvas shows.
    pub view: f32,
    /// The part that may be shown, `lo..hi`: the content's columns, or all the rows.
    pub lo: f32,
    /// Its end.
    pub hi: f32,
}

impl Axis {
    /// Where the view may start: between `lo` and `hi - view`; a part narrower than the view is
    /// centred in it (and does not move).
    pub fn clamp(&self, at: f32) -> f32 {
        let span = self.hi - self.lo;
        if span <= self.view {
            return self.lo - (self.view - span) / 2.0;
        }
        if !at.is_finite() {
            return self.lo;
        }
        at.clamp(self.lo, self.hi - self.view)
    }

    /// Whether there is more than the view shows: a finger can move it.
    pub fn pans(&self) -> bool {
        self.hi - self.lo > self.view + 0.5
    }
}

/// Where the view starts across, from where it is (`at`) and what it follows (`focus`, the
/// cursor's cells or the last small change's, `lo..hi` in points): at the content's left edge
/// whenever the focus is in view from there; else it stays while the focus is in view (less
/// `margin`), and moves to put the focus [`LEAD`] across when it leaves on the right, a third
/// across when it leaves on the left.
pub fn follow_x(axis: &Axis, at: f32, focus: Option<(f32, f32)>, margin: f32) -> f32 {
    let Some((a, b)) = focus else { return axis.clamp(axis.lo) };
    let margin = margin.min(axis.view / 4.0);
    if b <= axis.lo + axis.view - margin {
        return axis.clamp(axis.lo);
    }
    let at = axis.clamp(at);
    if a >= at + margin && b <= at + axis.view - margin {
        return at;
    }
    if b > at + axis.view - margin { axis.clamp(b - axis.view * LEAD) } else { axis.clamp(a - axis.view * (1.0 - LEAD)) }
}

/// Where the view starts down: its bottom on the last row in use (`used`, the bottom of that
/// row; a `margin` below it when there is room), then moved as little as keeps the focus (the
/// cursor's row) in view with `margin` around it. With nothing in use, the grid's bottom.
pub fn follow_y(axis: &Axis, used: Option<f32>, focus: Option<(f32, f32)>, margin: f32) -> f32 {
    let bottom = used.map_or(axis.hi, |b| (b + margin).min(axis.hi));
    let mut at = axis.clamp(bottom - axis.view);
    if let Some((a, b)) = focus {
        let margin = margin.min(axis.view / 4.0);
        if a < at + margin {
            at = a - margin;
        } else if b > at + axis.view - margin {
            at = b + margin - axis.view;
        }
    }
    axis.clamp(at)
}

/// One step of the view toward `goal` over `dt` milliseconds (eased, [`EASE_MS`]); there once
/// within a quarter point.
pub fn ease(at: f32, goal: f32, dt: f64) -> f32 {
    if !at.is_finite() || (goal - at).abs() < 0.25 || dt <= 0.0 && at == goal {
        return goal;
    }
    let k = 1.0 - (-(dt.max(0.0)) / EASE_MS).exp() as f32;
    let next = at + (goal - at) * k;
    if (goal - next).abs() < 0.25 { goal } else { next }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FrameCursor, Rgb};

    fn frame(cols: u16, rows: u16, text: &[(u16, u16, &str)]) -> Frame {
        let mut f = Frame::blank(cols, rows, Rgb::hex24(0xffffff), Rgb::hex24(0));
        for &(c, r, s) in text {
            for (i, ch) in s.chars().enumerate() {
                f.cells[r as usize * cols as usize + c as usize + i].text = ch.to_string();
            }
        }
        f
    }

    /// A TUI's centred column (a 110-column box in a 190-column grid): the view crops to it.
    #[test]
    fn the_content_is_the_columns_in_use_with_a_margin() {
        let f = frame(190, 48, &[(40, 3, "╭──────╮"), (40, 4, "│ text"), (149, 4, "│"), (40, 5, "╰")]);
        assert_eq!(content_cols(&f), Some((39, 150)));
        assert_eq!(content_cols(&frame(190, 48, &[])), None, "a blank screen");
        let mut f = frame(80, 24, &[(0, 0, "$ ls")]);
        assert_eq!(content_cols(&f), Some((0, 4)), "never past the grid's first column");
        f.cursor = Some(FrameCursor { col: 79, row: 1, ..Default::default() });
        assert_eq!(content_cols(&f), Some((0, 79)), "the cursor is content, and never past the last");
        assert_eq!(last_used_row(&f), Some(1));
        assert_eq!(last_used_row(&frame(80, 24, &[(3, 7, "x")])), Some(7));
    }

    #[test]
    fn a_change_of_a_few_cells_is_typing_and_a_redraw_is_not() {
        let a = frame(80, 24, &[(0, 20, "> hello")]);
        let b = frame(80, 24, &[(0, 20, "> hello w")]);
        assert_eq!(changes(&a, &b), Some(Change { rows: (20, 20), small: Some((20, 8, 8)) }));
        assert_eq!(changes(&a, &a), None);
        let many = frame(80, 24, &[(0, 2, "output line one"), (0, 3, "two"), (0, 4, "three"), (0, 20, "> hello")]);
        assert_eq!(changes(&a, &many).unwrap().small, None, "agent output on several rows");
        assert_eq!(changes(&a, &frame(81, 24, &[])), None, "another grid");
    }

    #[test]
    fn a_narrow_part_is_centred_and_a_wide_one_clamped() {
        let x = Axis { view: 100.0, lo: 20.0, hi: 80.0 };
        assert_eq!(x.clamp(0.0), 0.0, "60 in 100: centred");
        assert!(!x.pans());
        let x = Axis { view: 100.0, lo: 0.0, hi: 400.0 };
        assert_eq!((x.clamp(-5.0), x.clamp(350.0), x.clamp(f32::NAN)), (0.0, 300.0, 0.0));
        assert!(x.pans());
    }

    /// Typing past the right edge: the view moves once by two thirds, stays while the caret is in
    /// it, and goes back to the left edge when the caret does (a new line).
    #[test]
    fn across_the_view_favours_the_left_edge_and_follows_the_caret_in_steps() {
        let x = Axis { view: 300.0, lo: 0.0, hi: 1200.0 };
        let caret = |col: f32| Some((col * 6.0, col * 6.0 + 6.0));
        assert_eq!(follow_x(&x, 0.0, None, 12.0), 0.0);
        assert_eq!(follow_x(&x, 0.0, caret(30.0), 12.0), 0.0);
        let moved = follow_x(&x, 0.0, caret(48.0), 12.0);
        assert_eq!(moved, 294.0 - 200.0, "the caret two thirds across");
        assert_eq!(follow_x(&x, moved, caret(60.0), 12.0), moved, "in view: no move");
        assert!(follow_x(&x, moved, caret(80.0), 12.0) > moved);
        assert_eq!(follow_x(&x, moved, caret(2.0), 12.0), 0.0, "back at the start of a line: the left edge");
        // A caret at the far right never puts the view past the content.
        assert_eq!(follow_x(&x, 0.0, caret(199.0), 12.0), 900.0);
    }

    /// Down: the bottom on the last row in use (a prompt, a status line), the caret kept in view.
    #[test]
    fn down_the_view_is_anchored_on_the_last_row_in_use_and_keeps_the_caret() {
        let y = Axis { view: 300.0, lo: 0.0, hi: 48.0 * 14.0 };
        assert_eq!(follow_y(&y, None, None, 14.0), 48.0 * 14.0 - 300.0, "the grid's bottom");
        assert_eq!(follow_y(&y, Some(47.0 * 14.0), None, 14.0), 48.0 * 14.0 - 300.0, "no room below the last row");
        assert_eq!(follow_y(&y, Some(5.0 * 14.0), None, 14.0), 0.0, "a shell near the top");
        // The caret above the view: moved up just enough.
        let at = follow_y(&y, Some(47.0 * 14.0), Some((10.0 * 14.0, 11.0 * 14.0)), 14.0);
        assert_eq!(at, 9.0 * 14.0);
    }

    #[test]
    fn the_view_eases_to_its_goal_and_settles_there() {
        let mut at = 0.0;
        let mut steps = 0;
        while at != 100.0 {
            let next = ease(at, 100.0, 16.0);
            assert!(next > at && next <= 100.0, "monotonic, never past: {at} -> {next}");
            at = next;
            steps += 1;
            assert!(steps < 60);
        }
        assert!(steps > 3, "smooth, not a jump");
        assert_eq!(ease(f32::NAN, 5.0, 16.0), 5.0);
    }
}
