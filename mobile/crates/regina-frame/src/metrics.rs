//! Font size to cell size to the grid that fits a canvas, and back from a
//! point on the canvas to a cell.

/// Font sizes the terminal accepts, in points.
pub const MIN_FONT: f32 = 7.0;
/// The largest.
pub const MAX_FONT: f32 = 36.0;
/// What a new terminal uses: 13 pt reads on a phone and fits 40-odd columns
/// in portrait on most of them.
pub const DEFAULT_FONT: f32 = 13.0;

/// A font size clamped to what the terminal accepts (NaN is the default).
pub fn clamp_font(size: f32) -> f32 {
    if size.is_finite() { size.clamp(MIN_FONT, MAX_FONT) } else { DEFAULT_FONT }
}

/// Space the grid leaves free on each side, in points: the safe area (notch,
/// home indicator, rounded corners) plus the terminal's own padding.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    /// Top.
    pub top: f32,
    /// Right.
    pub right: f32,
    /// Bottom.
    pub bottom: f32,
    /// Left.
    pub left: f32,
}

impl Insets {
    /// The same on every side.
    pub fn all(v: f32) -> Insets {
        Insets { top: v, right: v, bottom: v, left: v }
    }

    /// Both, side by side (the larger of each).
    pub fn max(self, o: Insets) -> Insets {
        Insets {
            top: self.top.max(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
            left: self.left.max(o.left),
        }
    }
}

/// Where the grid sits on a canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Columns that fit.
    pub cols: u16,
    /// Rows that fit.
    pub rows: u16,
    /// A cell's width in points.
    pub cell_w: f32,
    /// A cell's height in points.
    pub cell_h: f32,
    /// The grid's top-left corner on the canvas, in points.
    pub origin: (f32, f32),
}

impl Layout {
    /// The grid that fits `width` x `height` points inside `insets`, of cells
    /// `cell_w` x `cell_h` points. At least 2 columns and 1 row, as the
    /// desktop's `grid_size` keeps.
    pub fn fit(width: f32, height: f32, insets: Insets, cell_w: f32, cell_h: f32) -> Layout {
        let cell_w = cell_w.max(1.0);
        let cell_h = cell_h.max(1.0);
        let w = (width - insets.left - insets.right).max(0.0);
        let h = (height - insets.top - insets.bottom).max(0.0);
        let cols = ((w / cell_w).floor() as i64).clamp(2, 500) as u16;
        let rows = ((h / cell_h).floor() as i64).clamp(1, 500) as u16;
        Layout { cols, rows, cell_w, cell_h, origin: (insets.left, insets.top) }
    }

    /// The cell under a point (clamped to the grid), with the grid drawn
    /// `shift` points down (a smooth scroll in progress).
    pub fn cell_at(&self, x: f32, y: f32, shift: f32) -> (u16, u16) {
        let col = ((x - self.origin.0) / self.cell_w).floor();
        let row = ((y - self.origin.1 - shift) / self.cell_h).floor();
        (col.clamp(0.0, self.cols as f32 - 1.0) as u16, row.clamp(0.0, self.rows as f32 - 1.0) as u16)
    }

    /// Whether a point is on the grid at all.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (x0, y0) = self.origin;
        x >= x0 && y >= y0 && x < x0 + self.cols as f32 * self.cell_w && y < y0 + self.rows as f32 * self.cell_h
    }

    /// The top-left corner of a cell, in points.
    pub fn cell_origin(&self, col: u16, row: u16) -> (f32, f32) {
        (self.origin.0 + col as f32 * self.cell_w, self.origin.1 + row as f32 * self.cell_h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_in_portrait_and_landscape() {
        // 390 x 844 pt (an iPhone 15), 47 pt status bar, 34 pt home indicator.
        let insets = Insets { top: 47.0, bottom: 34.0, ..Default::default() }.max(Insets::all(4.0));
        let l = Layout::fit(390.0, 844.0, insets, 7.8, 16.0);
        assert_eq!((l.cols, l.rows), (48, 47));
        assert_eq!(l.origin, (4.0, 47.0));
        let l = Layout::fit(844.0, 390.0, Insets { left: 47.0, right: 47.0, bottom: 21.0, ..Insets::all(4.0) }, 7.8, 16.0);
        assert_eq!((l.cols, l.rows), (96, 22));
    }

    #[test]
    fn never_smaller_than_two_by_one() {
        let l = Layout::fit(3.0, 3.0, Insets::all(10.0), 8.0, 16.0);
        assert_eq!((l.cols, l.rows), (2, 1));
        let l = Layout::fit(100.0, 100.0, Insets::default(), 0.0, f32::NAN);
        assert!(l.cols >= 2 && l.rows >= 1);
    }

    #[test]
    fn points_map_to_cells_and_back() {
        let l = Layout::fit(100.0, 100.0, Insets::all(10.0), 10.0, 20.0);
        assert_eq!((l.cols, l.rows), (8, 4));
        assert_eq!(l.cell_at(10.0, 10.0, 0.0), (0, 0));
        assert_eq!(l.cell_at(29.9, 49.9, 0.0), (1, 1));
        assert_eq!(l.cell_at(-50.0, 500.0, 0.0), (0, 3), "clamped");
        assert_eq!(l.cell_at(15.0, 45.0, 10.0), (0, 1), "shifted grid");
        assert_eq!(l.cell_at(15.0, 45.0, 0.0), (0, 1));
        assert_eq!(l.cell_at(15.0, 35.0, 10.0), (0, 0));
        assert_eq!(l.cell_origin(2, 1), (30.0, 30.0));
        assert!(l.contains(10.0, 10.0) && !l.contains(9.9, 10.0) && !l.contains(90.0, 10.0));
    }

    #[test]
    fn font_sizes_are_clamped() {
        assert_eq!(clamp_font(2.0), MIN_FONT);
        assert_eq!(clamp_font(100.0), MAX_FONT);
        assert_eq!(clamp_font(f32::NAN), DEFAULT_FONT);
        assert_eq!(clamp_font(15.5), 15.5);
    }
}
