//! Regina mobile's terminal model: VT bytes in, a drawable grid out.
//!
//! The terminal itself is `ghostty_vt::Terminal` (shared/ghostty-vt), the
//! one safe binding of libghostty-vt the apps share: it
//! parses, answers queries, encodes keys and mouse events the way the program
//! asked, and restores snapshots. With its `prebuilt` feature it links the
//! static library scripts/build-mobile-libs.sh cross-compiles into
//! `mobile/libs/<target>/`, so the phone toolchains only link a `.a`.
//!
//! This crate adds what a *viewer* needs on top, through the calls that
//! binding does not wrap (see `ffi.rs`): the render state, which hands out
//! each viewport cell with its colours resolved and its full style, the
//! cursor's look, the palette, single-cell reads for echo prediction and
//! hyperlinks, and the paste encoder.
//!
//! The grid is plain data ([`Grid`], [`Cell`], [`Run`]) so every host draws it
//! the same way.

#![deny(missing_docs)]

mod ffi;

use std::ffi::c_void;
use std::fmt;
use std::ptr;

pub use ghostty_vt;
pub use ghostty_vt::{CursorStyle, ScrollTo, Scrollbar};

/// Scrollback kept per terminal unless asked otherwise (bytes of libghostty pages).
pub const DEFAULT_SCROLLBACK_BYTES: usize = 10 << 20;

/// A colour as 8-bit RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// A colour from its three channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Rgb { r, g, b }
    }

    /// From `0xrrggbb`.
    pub const fn hex24(v: u32) -> Self {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    /// `#rrggbb`, the form the view's colour attributes take.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    fn from_ffi(c: ffi::ColorRgb) -> Self {
        Rgb { r: c.r, g: c.g, b: c.b }
    }
}

/// How a cell relates to a double-width character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    /// An ordinary one-column cell.
    Narrow,
    /// The first column of a two-column character; it holds the text.
    Wide,
    /// The second column of a wide character; it holds nothing to draw.
    SpacerTail,
    /// A placeholder at a line's end where a wide character wrapped.
    SpacerHead,
}

/// SGR 4's underline styles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Underline {
    /// Not underlined.
    #[default]
    None,
    /// SGR 4 / 4:1.
    Single,
    /// SGR 21 / 4:2.
    Double,
    /// SGR 4:3.
    Curly,
    /// SGR 4:4.
    Dotted,
    /// SGR 4:5.
    Dashed,
}

impl Underline {
    fn from_sgr(v: i32) -> Self {
        match v {
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => Underline::None,
        }
    }
}

/// One cell of the viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// The grapheme cluster, empty for a blank cell.
    pub text: String,
    /// Explicit foreground, `None` for the terminal default.
    pub fg: Option<Rgb>,
    /// Explicit background, `None` for the terminal default.
    pub bg: Option<Rgb>,
    /// Bold (SGR 1).
    pub bold: bool,
    /// Italic (SGR 3).
    pub italic: bool,
    /// Underlined (any SGR 4 style).
    pub underline: bool,
    /// Its relation to a wide character.
    pub width: Width,
    /// Which underline (`Underline::None` when `underline` is false).
    pub underline_style: Underline,
    /// The underline's own colour (SGR 58), `None` for the text's.
    pub underline_color: Option<Rgb>,
    /// Faint / dim (SGR 2).
    pub faint: bool,
    /// Blinking text (SGR 5).
    pub blink: bool,
    /// Foreground and background swapped (SGR 7).
    pub inverse: bool,
    /// Concealed (SGR 8): drawn as blank.
    pub invisible: bool,
    /// Struck through (SGR 9).
    pub strikethrough: bool,
    /// Overlined (SGR 53).
    pub overline: bool,
    /// Part of an OSC 8 hyperlink ([`Terminal::hyperlink_at`] has its URI).
    pub hyperlink: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            text: String::new(),
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            width: Width::Narrow,
            underline_style: Underline::None,
            underline_color: None,
            faint: false,
            blink: false,
            inverse: false,
            invisible: false,
            strikethrough: false,
            overline: false,
            hyperlink: false,
        }
    }
}

/// A horizontal run of cells that share one look, the unit a text-based
/// renderer draws. Spacer tails are folded into the wide character before them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// The run's first column.
    pub col: u16,
    /// How many columns it covers (a wide character counts two).
    pub cols: u16,
    /// Its text; a blank cell contributes a space.
    pub text: String,
    /// Foreground, already resolved against the default.
    pub fg: Rgb,
    /// Background, already resolved against the default.
    pub bg: Rgb,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
}

/// How the cursor looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    /// A vertical bar before the cell.
    Bar,
    /// The whole cell.
    Block,
    /// A line under the cell.
    Underline,
    /// The cell's outline (an unfocused block).
    BlockHollow,
}

/// The cursor as the render state reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The cursor's (column, row) in the viewport, when it is visible there.
    pub at: Option<(u16, u16)>,
    /// The program wants it shown (DECTCEM), whether or not it is in view.
    pub visible: bool,
    /// DECSCUSR blink, or the default blink.
    pub blinking: bool,
    /// Its shape.
    pub shape: CursorShape,
    /// It sits on the tail of a wide character.
    pub wide_tail: bool,
    /// libghostty thinks the cursor is at a password prompt.
    pub password_input: bool,
    /// The cursor colour the program set (OSC 12), `None` for the default.
    pub color: Option<Rgb>,
}

/// A snapshot of the viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grid {
    /// Width in cells.
    pub cols: u16,
    /// Height in cells.
    pub rows: u16,
    /// The terminal's default foreground.
    pub fg: Rgb,
    /// The terminal's default background.
    pub bg: Rgb,
    /// The cursor's (column, row) when it is visible in the viewport.
    pub cursor: Option<(u16, u16)>,
    /// The cursor in full.
    pub cursor_info: Cursor,
    /// `rows * cols` cells, row by row.
    pub cells: Vec<Cell>,
    /// The row above the viewport (overscan), when the scrollback has one.
    pub above: Option<Vec<Cell>>,
    /// The row below the viewport (overscan), when the view is scrolled up.
    pub below: Option<Vec<Cell>>,
}

impl Grid {
    /// The cell at (`col`, `row`).
    pub fn cell(&self, col: u16, row: u16) -> Option<&Cell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        self.cells.get(row as usize * self.cols as usize + col as usize)
    }

    /// One row's cells.
    pub fn row(&self, row: u16) -> &[Cell] {
        let w = self.cols as usize;
        let start = (row as usize * w).min(self.cells.len());
        &self.cells[start..(start + w).min(self.cells.len())]
    }

    /// One row's text, blanks as spaces, spacer tails dropped, trailing
    /// blanks trimmed.
    pub fn row_text(&self, row: u16) -> String {
        row_text(if row < self.rows { self.row(row) } else { &[] })
    }

    /// One row as runs of equal look, covering every column.
    pub fn runs(&self, row: u16) -> Vec<Run> {
        let mut runs: Vec<Run> = Vec::new();
        for col in 0..self.cols {
            let Some(cell) = self.cell(col, row) else { break };
            let fg = cell.fg.unwrap_or(self.fg);
            let bg = cell.bg.unwrap_or(self.bg);
            if cell.width == Width::SpacerTail {
                // The wide character before it already counts this column.
                if let Some(last) = runs.last_mut() {
                    last.cols += 1;
                }
                continue;
            }
            let text = if cell.text.is_empty() { " " } else { cell.text.as_str() };
            if let Some(last) = runs.last_mut()
                && last.fg == fg
                    && last.bg == bg
                    && last.bold == cell.bold
                    && last.italic == cell.italic
                    && last.underline == cell.underline
                {
                    last.text.push_str(text);
                    last.cols += 1;
                    continue;
                }
            runs.push(Run {
                col,
                cols: 1,
                text: text.to_owned(),
                fg,
                bg,
                bold: cell.bold,
                italic: cell.italic,
                underline: cell.underline,
            });
        }
        runs
    }
}

/// A row's text as [`Grid::row_text`] gives it.
pub fn row_text(cells: &[Cell]) -> String {
    let mut s = String::new();
    for cell in cells {
        match cell.width {
            Width::SpacerTail | Width::SpacerHead => {}
            _ if cell.text.is_empty() => s.push(' '),
            _ => s.push_str(&cell.text),
        }
    }
    s.truncate(s.trim_end().len());
    s
}

/// What can go wrong talking to libghostty-vt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A libghostty-vt call failed with this result code.
    Ghostty(&'static str, i32),
    /// The size asked for is not a terminal (a zero dimension).
    BadSize(u16, u16),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Ghostty(call, code) => write!(f, "{call} failed ({code})"),
            Error::BadSize(c, r) => write!(f, "a {c}x{r} terminal has no cells"),
        }
    }
}

impl std::error::Error for Error {}

fn check(call: &'static str, r: ffi::Result) -> Result<(), Error> {
    if r == ffi::SUCCESS { Ok(()) } else { Err(Error::Ghostty(call, r)) }
}

fn out<T>(v: &mut T) -> *mut c_void {
    v as *mut T as *mut c_void
}

/// The render-state objects one terminal reads through, freed together.
struct Render {
    state: ffi::RenderState,
    rows: ffi::RowIterator,
    cells: ffi::RowCells,
}

impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            if !self.cells.is_null() {
                ffi::ghostty_render_state_row_cells_free(self.cells);
            }
            if !self.rows.is_null() {
                ffi::ghostty_render_state_row_iterator_free(self.rows);
            }
            if !self.state.is_null() {
                ffi::ghostty_render_state_free(self.state);
            }
        }
    }
}

impl Render {
    fn new() -> Result<Self, Error> {
        let mut r = Render { state: ptr::null_mut(), rows: ptr::null_mut(), cells: ptr::null_mut() };
        unsafe {
            check("ghostty_render_state_new", ffi::ghostty_render_state_new(ptr::null(), &mut r.state))?;
            check(
                "ghostty_render_state_row_iterator_new",
                ffi::ghostty_render_state_row_iterator_new(ptr::null(), &mut r.rows),
            )?;
            check("ghostty_render_state_row_cells_new", ffi::ghostty_render_state_row_cells_new(ptr::null(), &mut r.cells))?;
            // One row each side, for a grid drawn shifted by part of a row.
            let overscan = ffi::Overscan { above: 1, below: 1 };
            check(
                "ghostty_render_state_set(overscan)",
                ffi::ghostty_render_state_set(r.state, ffi::RS_OPTION_OVERSCAN, (&raw const overscan).cast()),
            )?;
        }
        Ok(r)
    }

    fn get<T>(&self, call: &'static str, data: std::ffi::c_int, v: &mut T) -> Result<(), Error> {
        check(call, unsafe { ffi::ghostty_render_state_get(self.state, data, out(v)) })
    }

    fn color(&self, data: std::ffi::c_int) -> Result<Rgb, Error> {
        let mut c = ffi::ColorRgb::default();
        self.get("ghostty_render_state_get(color)", data, &mut c)?;
        Ok(Rgb::from_ffi(c))
    }

    fn cell_color(&self, data: std::ffi::c_int) -> Result<Option<Rgb>, Error> {
        let mut c = ffi::ColorRgb::default();
        match unsafe { ffi::ghostty_render_state_row_cells_get(self.cells, data, out(&mut c)) } {
            ffi::SUCCESS => Ok(Some(Rgb::from_ffi(c))),
            // "No explicit colour": the caller uses the default.
            ffi::INVALID_VALUE | ffi::NO_VALUE => Ok(None),
            r => Err(Error::Ghostty("ghostty_render_state_row_cells_get(color)", r)),
        }
    }

    /// The cell the row-cells cursor is on.
    unsafe fn read_cell(&self, palette: &[ffi::ColorRgb; 256]) -> Result<Cell, Error> {
        unsafe {
            let mut len: u32 = 0;
            check(
                "graphemes len",
                ffi::ghostty_render_state_row_cells_get(self.cells, ffi::CELLS_GRAPHEMES_LEN, out(&mut len)),
            )?;
            let mut text = String::new();
            if len > 0 {
                let mut buf = vec![0u32; len as usize];
                check(
                    "graphemes buf",
                    ffi::ghostty_render_state_row_cells_get(
                        self.cells,
                        ffi::CELLS_GRAPHEMES_BUF,
                        buf.as_mut_ptr() as *mut c_void,
                    ),
                )?;
                text.extend(buf.into_iter().filter_map(char::from_u32));
            }

            let mut raw: ffi::Cell = 0;
            check("raw cell", ffi::ghostty_render_state_row_cells_get(self.cells, ffi::CELLS_RAW, out(&mut raw)))?;
            let mut wide: std::ffi::c_int = 0;
            check("cell wide", ffi::ghostty_cell_get(raw, ffi::CELL_WIDE, out(&mut wide)))?;
            let width = match wide {
                ffi::WIDE_WIDE => Width::Wide,
                ffi::WIDE_SPACER_TAIL => Width::SpacerTail,
                ffi::WIDE_SPACER_HEAD => Width::SpacerHead,
                _ => Width::Narrow,
            };
            let mut hyperlink = false;
            check("cell hyperlink", ffi::ghostty_cell_get(raw, ffi::CELL_HAS_HYPERLINK, out(&mut hyperlink)))?;

            let mut style = ffi::Style { size: std::mem::size_of::<ffi::Style>(), ..Default::default() };
            check("cell style", ffi::ghostty_render_state_row_cells_get(self.cells, ffi::CELLS_STYLE, out(&mut style)))?;
            let underline_style = Underline::from_sgr(style.underline);
            Ok(Cell {
                text,
                fg: self.cell_color(ffi::CELLS_FG_COLOR)?,
                bg: self.cell_color(ffi::CELLS_BG_COLOR)?,
                bold: style.bold,
                italic: style.italic,
                underline: underline_style != Underline::None,
                width,
                underline_style,
                underline_color: style_color(style.underline_color, palette),
                faint: style.faint,
                blink: style.blink,
                inverse: style.inverse,
                invisible: style.invisible,
                strikethrough: style.strikethrough,
                overline: style.overline,
                hyperlink,
            })
        }
    }
}

/// A style colour resolved against the palette.
fn style_color(c: ffi::StyleColor, palette: &[ffi::ColorRgb; 256]) -> Option<Rgb> {
    let bytes = c.value.to_le_bytes();
    match c.tag {
        ffi::STYLE_COLOR_PALETTE => Some(Rgb::from_ffi(palette[bytes[0] as usize])),
        ffi::STYLE_COLOR_RGB => Some(Rgb { r: bytes[0], g: bytes[1], b: bytes[2] }),
        _ => None,
    }
}

/// A terminal: feed it bytes, take [`Grid`] snapshots.
pub struct Terminal {
    vt: ghostty_vt::Terminal,
    render: Render,
}

// The render handles are owned exclusively with the terminal, and
// libghostty-vt keeps no thread-local state for them.
unsafe impl Send for Terminal {}

impl Terminal {
    /// A terminal of `cols` x `rows` cells with the default scrollback.
    pub fn new(cols: u16, rows: u16) -> Result<Self, Error> {
        Self::with_scrollback(cols, rows, DEFAULT_SCROLLBACK_BYTES)
    }

    /// A terminal of `cols` x `rows` cells keeping `scrollback_bytes` of history.
    pub fn with_scrollback(cols: u16, rows: u16, scrollback_bytes: usize) -> Result<Self, Error> {
        if cols == 0 || rows == 0 {
            return Err(Error::BadSize(cols, rows));
        }
        Self::wrap(ghostty_vt::Terminal::new(cols, rows, scrollback_bytes))
    }

    /// A terminal around one the shared binding made (a restored snapshot).
    pub fn wrap(vt: ghostty_vt::Terminal) -> Result<Self, Error> {
        Ok(Terminal { vt, render: Render::new()? })
    }

    /// The shared binding's terminal: key and mouse encoding, modes, title,
    /// snapshots, replies.
    pub fn vt(&self) -> &ghostty_vt::Terminal {
        &self.vt
    }

    /// The same, mutably.
    pub fn vt_mut(&mut self) -> &mut ghostty_vt::Terminal {
        &mut self.vt
    }

    /// Feeds bytes as if a program wrote them to the tty.
    pub fn write(&mut self, bytes: &[u8]) {
        self.vt.write(bytes);
    }

    /// (cols, rows).
    pub fn size(&self) -> (u16, u16) {
        self.vt.size()
    }

    /// The viewport as it stands.
    pub fn snapshot(&mut self) -> Result<Grid, Error> {
        let r = &self.render;
        let (cols, height) = self.vt.size();
        unsafe {
            check("ghostty_render_state_update", ffi::ghostty_render_state_update(r.state, self.vt.as_raw()))?;
        }
        let fg = r.color(ffi::RS_COLOR_FOREGROUND)?;
        let bg = r.color(ffi::RS_COLOR_BACKGROUND)?;
        let mut palette = [ffi::ColorRgb::default(); 256];
        r.get("palette", ffi::RS_COLOR_PALETTE, &mut palette)?;

        let (mut visible, mut in_view, mut cx, mut cy) = (false, false, 0u16, 0u16);
        let (mut blinking, mut wide_tail, mut password, mut shape) = (false, false, false, 0i32);
        let mut has_cursor_color = false;
        r.get("cursor visible", ffi::RS_CURSOR_VISIBLE, &mut visible)?;
        r.get("cursor in viewport", ffi::RS_CURSOR_VIEWPORT_HAS_VALUE, &mut in_view)?;
        if in_view {
            r.get("cursor x", ffi::RS_CURSOR_VIEWPORT_X, &mut cx)?;
            r.get("cursor y", ffi::RS_CURSOR_VIEWPORT_Y, &mut cy)?;
            r.get("cursor wide tail", ffi::RS_CURSOR_VIEWPORT_WIDE_TAIL, &mut wide_tail)?;
        }
        r.get("cursor blinking", ffi::RS_CURSOR_BLINKING, &mut blinking)?;
        r.get("cursor password", ffi::RS_CURSOR_PASSWORD_INPUT, &mut password)?;
        r.get("cursor style", ffi::RS_CURSOR_VISUAL_STYLE, &mut shape)?;
        r.get("cursor colour set", ffi::RS_COLOR_CURSOR_HAS_VALUE, &mut has_cursor_color)?;
        let color = if has_cursor_color { Some(r.color(ffi::RS_COLOR_CURSOR)?) } else { None };
        let shape = match shape {
            ffi::CURSOR_BAR => CursorShape::Bar,
            ffi::CURSOR_UNDERLINE => CursorShape::Underline,
            ffi::CURSOR_BLOCK_HOLLOW => CursorShape::BlockHollow,
            _ => CursorShape::Block,
        };

        let mut cells = vec![Cell::default(); cols as usize * height as usize];
        let (mut above, mut below) = (None, None);
        let mut rows = r.rows;
        let mut row_cells = r.cells;
        unsafe {
            check(
                "ghostty_render_state_get(row iterator)",
                ffi::ghostty_render_state_get(r.state, ffi::RS_ROW_ITERATOR, out(&mut rows)),
            )?;
            while ffi::ghostty_render_state_row_iterator_next(rows) {
                let mut y: i32 = 0;
                check("row viewport y", ffi::ghostty_render_state_row_get(rows, ffi::ROW_VIEWPORT_Y, out(&mut y)))?;
                check("ghostty_render_state_row_get(cells)", ffi::ghostty_render_state_row_get(rows, ffi::ROW_CELLS, out(&mut row_cells)))?;
                let mut line = Vec::with_capacity(cols as usize);
                while line.len() < cols as usize && ffi::ghostty_render_state_row_cells_next(row_cells) {
                    line.push(r.read_cell(&palette)?);
                }
                // A short row (should not happen) is padded so indexing stays exact.
                line.resize(cols as usize, Cell::default());
                if y < 0 {
                    above = Some(line);
                } else if y >= height as i32 {
                    below.get_or_insert(line);
                } else {
                    let start = y as usize * cols as usize;
                    cells[start..start + cols as usize].clone_from_slice(&line);
                }
            }
        }

        let cursor_info =
            Cursor { at: in_view.then_some((cx, cy)), visible, blinking, shape, wide_tail, password_input: password, color };
        Ok(Grid {
            cols,
            rows: height,
            fg,
            bg,
            cursor: (visible && in_view).then_some((cx, cy)),
            cursor_info,
            cells,
            above,
            below,
        })
    }

    fn grid_ref(&self, tag: std::ffi::c_int, col: u16, row: u32) -> Option<ffi::GridRef> {
        let point = ffi::Point { tag, value: ffi::PointValue { coord: ffi::Coord { x: col, y: row } } };
        let mut r = ffi::GridRef { size: std::mem::size_of::<ffi::GridRef>(), node: ptr::null_mut(), x: 0, y: 0 };
        (unsafe { ffi::ghostty_terminal_grid_ref(self.vt.as_raw(), point, &mut r) } == ffi::SUCCESS && !r.node.is_null())
            .then_some(r)
    }

    /// The OSC 8 URI of the viewport cell (`col`, `row`), if it has one.
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        let r = self.grid_ref(ffi::POINT_VIEWPORT, col, row as u32)?;
        let mut len = 0usize;
        let rc = unsafe { ffi::ghostty_grid_ref_hyperlink_uri(&r, ptr::null_mut(), 0, &mut len) };
        if (rc != ffi::OUT_OF_SPACE && rc != ffi::SUCCESS) || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        let rc = unsafe { ffi::ghostty_grid_ref_hyperlink_uri(&r, buf.as_mut_ptr(), buf.len(), &mut len) };
        (rc == ffi::SUCCESS && len > 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned())
    }

    /// Whether an active-screen cell is (faint, inverse): what instant typing reads to find a
    /// placeholder and a caret a program draws itself.
    pub fn prediction_style(&self, col: u16, row: u16) -> Option<(bool, bool)> {
        let r = self.grid_ref(ffi::POINT_ACTIVE, col, row as u32)?;
        let mut style = ffi::Style { size: std::mem::size_of::<ffi::Style>(), ..Default::default() };
        (unsafe { ffi::ghostty_grid_ref_style(&r, &mut style) } == ffi::SUCCESS).then_some((style.faint, style.inverse))
    }

    /// A single visible, narrow character at an active-screen cell, or a
    /// blank: what echo prediction may compare a key with. `None` for a wide
    /// character or its tail, a combining sequence, a concealed cell, or a
    /// cell off the screen (the desktop's `Vt::prediction_char`).
    pub fn prediction_char(&self, col: u16, row: u16) -> Option<char> {
        let r = self.grid_ref(ffi::POINT_ACTIVE, col, row as u32)?;
        unsafe {
            let mut cell: ffi::Cell = 0;
            let mut wide: std::ffi::c_int = ffi::WIDE_NARROW;
            let mut style = ffi::Style { size: std::mem::size_of::<ffi::Style>(), ..Default::default() };
            let mut cp = [0u32; 2];
            let mut len = 0usize;
            if ffi::ghostty_grid_ref_cell(&r, &mut cell) != ffi::SUCCESS
                || ffi::ghostty_cell_get(cell, ffi::CELL_WIDE, out(&mut wide)) != ffi::SUCCESS
                || wide != ffi::WIDE_NARROW
                || ffi::ghostty_grid_ref_style(&r, &mut style) != ffi::SUCCESS
                || style.invisible
            {
                return None;
            }
            let rc = ffi::ghostty_grid_ref_graphemes(&r, cp.as_mut_ptr(), cp.len(), &mut len);
            if rc != ffi::SUCCESS || len > 1 {
                return None;
            }
            if len == 0 { Some(' ') } else { char::from_u32(cp[0]) }
        }
    }

    /// Row `row` of the whole screen (scrollback first, 0 the oldest; the
    /// scrollbar's row space) as one string per column (empty for a blank and
    /// for a wide character's tail), and whether it soft-wraps into the next
    /// row. `None` past the last row. What selection reads its text from.
    pub fn screen_row(&self, row: u64) -> Option<(Vec<String>, bool)> {
        let row = u32::try_from(row).ok()?;
        let (cols, _) = self.vt.size();
        let first = self.grid_ref(ffi::POINT_SCREEN, 0, row)?;
        let mut wrapped = false;
        unsafe {
            let mut r: ffi::Row = 0;
            if ffi::ghostty_grid_ref_row(&first, &mut r) == ffi::SUCCESS {
                ffi::ghostty_row_get(r, ffi::ROW_WRAP, out(&mut wrapped));
            }
        }
        let mut cells = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            let Some(r) = self.grid_ref(ffi::POINT_SCREEN, col, row) else {
                cells.push(String::new());
                continue;
            };
            let mut text = String::new();
            unsafe {
                let mut cell: ffi::Cell = 0;
                let mut wide: std::ffi::c_int = ffi::WIDE_NARROW;
                if ffi::ghostty_grid_ref_cell(&r, &mut cell) == ffi::SUCCESS
                    && ffi::ghostty_cell_get(cell, ffi::CELL_WIDE, out(&mut wide)) == ffi::SUCCESS
                    && (wide == ffi::WIDE_NARROW || wide == ffi::WIDE_WIDE)
                {
                    let mut buf = [0u32; 16];
                    let mut len = 0usize;
                    if ffi::ghostty_grid_ref_graphemes(&r, buf.as_mut_ptr(), buf.len(), &mut len) == ffi::SUCCESS {
                        text.extend(buf[..len.min(buf.len())].iter().filter_map(|c| char::from_u32(*c)));
                    }
                }
            }
            cells.push(text);
        }
        Some((cells, wrapped))
    }

    /// The scrollback viewport.
    pub fn scrollbar(&self) -> Scrollbar {
        self.vt.scrollbar()
    }

    /// Moves the viewport through the scrollback.
    pub fn scroll(&mut self, to: ScrollTo) {
        self.vt.scroll_viewport(to);
    }
}

/// `text` as a paste sends it: unsafe control bytes replaced with spaces, and
/// wrapped in bracketed-paste markers when the program turned mode 2004 on
/// (newlines become carriage returns otherwise), by libghostty's own encoder.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let mut data = text.as_bytes().to_vec();
    let mut buf = vec![0u8; data.len() + 16];
    let mut written = 0usize;
    loop {
        let mut scratch = data.clone();
        let rc = unsafe {
            ffi::ghostty_paste_encode(
                scratch.as_mut_ptr(),
                scratch.len(),
                bracketed,
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            )
        };
        match rc {
            ffi::SUCCESS => {
                buf.truncate(written);
                return buf;
            }
            ffi::OUT_OF_SPACE if written > buf.len() => buf.resize(written, 0),
            _ => {
                // Never send what the encoder refused: drop every control byte instead.
                data.retain(|b| *b >= 0x20 && *b != 0x7f);
                return data;
            }
        }
    }
}

/// The linked library's own type manifest (`ghostty_type_json`): every C
/// struct's layout and every enum's values, for tests that check a table
/// kept on the Rust side (the key codes, for one) against the library.
pub fn type_manifest() -> String {
    let p = unsafe { ffi::ghostty_type_json() };
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Whether a paste is safe to send without asking (no line break, no end-of-paste marker).
pub fn paste_is_safe(text: &str) -> bool {
    unsafe { ffi::ghostty_paste_is_safe(text.as_ptr(), text.len()) }
}

/// A fixed VT sequence for the proof-of-life screen and the tests: 16-colour,
/// 256-colour and true-colour SGR, bold, an absolute cursor move that
/// overwrites earlier text, a CJK wide character and an emoji, then the cursor
/// left parked at a known place.
pub const PROOF_OF_LIFE: &[u8] = b"\x1b[1;32mregina\x1b[0m mobile \x1b[38;5;208mvt\x1b[0m\r\n\
\x1b[38;2;80;160;255mtrue colour\x1b[0m \x1b[41m bg \x1b[0m\r\n\
wide: \xe4\xb8\xad\xe6\x96\x87 ok \xf0\x9f\x9a\x80\r\n\
xxxxxxxx\x1b[4;3Hmoved\r\n\
\x1b[1mbold\x1b[0m \x1b[4munderline\x1b[0m\x1b[6;10H";

/// Runs [`PROOF_OF_LIFE`] through a fresh terminal of `cols` x `rows`.
pub fn proof_of_life(cols: u16, rows: u16) -> Result<Grid, Error> {
    let mut term = Terminal::new(cols, rows)?;
    term.write(PROOF_OF_LIFE);
    term.snapshot()
}
