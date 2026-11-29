//! Regina mobile's terminal model: VT bytes in, a drawable grid out.
//!
//! A thin, safe wrapper over the C ABI of libghostty-vt (the same engine the
//! desktop app draws), linked from the prebuilt static library in
//! `mobile/libs/<target>/` (see `build.rs`). Only the render-state part of the
//! API is used: it hands out resolved colours per cell, so nothing here mirrors
//! ghostty's palette logic.
//!
//! The grid is plain data ([`Grid`], [`Cell`], [`Run`]) so every host draws it
//! the same way: the Exact data crate turns it into the view's records, and a
//! later GPU surface can take it as is.

#![deny(missing_docs)]

mod ffi;

use std::fmt;

/// A colour as 8-bit RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// `#rrggbb`, the form the view's colour attributes take.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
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
    /// `rows * cols` cells, row by row.
    pub cells: Vec<Cell>,
}

impl Grid {
    /// The cell at (`col`, `row`).
    pub fn cell(&self, col: u16, row: u16) -> Option<&Cell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        self.cells.get(row as usize * self.cols as usize + col as usize)
    }

    /// One row's text, blanks as spaces, spacer tails dropped, trailing
    /// blanks trimmed.
    pub fn row_text(&self, row: u16) -> String {
        let mut s = String::new();
        for col in 0..self.cols {
            let Some(cell) = self.cell(col, row) else { break };
            match cell.width {
                Width::SpacerTail | Width::SpacerHead => {}
                _ if cell.text.is_empty() => s.push(' '),
                _ => s.push_str(&cell.text),
            }
        }
        s.truncate(s.trim_end().len());
        s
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
            if let Some(last) = runs.last_mut() {
                if last.fg == fg
                    && last.bg == bg
                    && last.bold == cell.bold
                    && last.italic == cell.italic
                    && last.underline == cell.underline
                {
                    last.text.push_str(text);
                    last.cols += 1;
                    continue;
                }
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

/// What can go wrong talking to libghostty-vt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// This build has no libghostty-vt (a target `build.rs` has no library for).
    Unavailable,
    /// A libghostty-vt call failed with this result code.
    Ghostty(&'static str, i32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unavailable => f.write_str("libghostty-vt is not linked into this build"),
            Error::Ghostty(call, code) => write!(f, "{call} failed ({code})"),
        }
    }
}

impl std::error::Error for Error {}

/// A terminal: feed it bytes, take [`Grid`] snapshots.
pub struct Terminal {
    inner: ffi::Handles,
}

impl Terminal {
    /// A terminal of `cols` x `rows` cells.
    pub fn new(cols: u16, rows: u16) -> Result<Self, Error> {
        Ok(Self { inner: ffi::Handles::new(cols, rows)? })
    }

    /// Feeds bytes as if a program wrote them to the tty.
    pub fn write(&mut self, bytes: &[u8]) {
        self.inner.write(bytes);
    }

    /// The viewport as it stands.
    pub fn snapshot(&mut self) -> Result<Grid, Error> {
        self.inner.snapshot()
    }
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
