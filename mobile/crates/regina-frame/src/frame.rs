//! The resolved picture of a terminal's viewport, as the canvas draws it.
//!
//! Every decision that needs the terminal's state is already taken here:
//! colours are final (theme, palette, inverse, faint, selection and the
//! minimum contrast applied), concealed text is blank, a predicted key is a
//! cell like any other with [`Attrs::PREDICTED`], and the cursor is where it
//! shows. What is left to the canvas is what depends on its clock and its
//! pixels: the cursor's and text's blink phase, the smooth-scroll offset,
//! glyphs, and the selection handles.
//!
//! [`Frame::encode`] turns it into one string (the plan carries strings) and
//! [`Frame::decode`] back. The codec is versioned and rejects what it does
//! not understand rather than drawing garbage.

use crate::Rgb;

/// Attribute bits of a [`FrameCell`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Attrs(pub u16);

impl Attrs {
    /// SGR 1.
    pub const BOLD: u16 = 1 << 0;
    /// SGR 3.
    pub const ITALIC: u16 = 1 << 1;
    /// SGR 9.
    pub const STRIKE: u16 = 1 << 2;
    /// SGR 53.
    pub const OVERLINE: u16 = 1 << 3;
    /// SGR 5: the text shows only in the blink's on phase.
    pub const BLINK: u16 = 1 << 4;
    /// The first column of a double-width character.
    pub const WIDE: u16 = 1 << 5;
    /// The second column of one: draw nothing of its own.
    pub const WIDE_TAIL: u16 = 1 << 6;
    /// Part of a link ([`FrameCell::link`] names which).
    pub const LINK: u16 = 1 << 7;
    /// Selected (colours already say so; the canvas uses it for handles).
    pub const SELECTED: u16 = 1 << 8;
    /// A predicted key: drawn as plain text, the remote has not echoed it yet.
    pub const PREDICTED: u16 = 1 << 9;
    /// SGR 2 (the colour is already dimmed; kept for the glyph's weight).
    pub const FAINT: u16 = 1 << 10;
    /// Underline style, 3 bits: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    pub const UNDERLINE_SHIFT: u16 = 12;
    const UNDERLINE_MASK: u16 = 0b111 << Self::UNDERLINE_SHIFT;

    /// Whether every bit of `bits` is set.
    pub fn has(self, bits: u16) -> bool {
        self.0 & bits == bits
    }

    /// Sets or clears `bits`.
    pub fn set(&mut self, bits: u16, on: bool) {
        if on { self.0 |= bits } else { self.0 &= !bits }
    }

    /// The underline style (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed).
    pub fn underline(self) -> u8 {
        ((self.0 & Self::UNDERLINE_MASK) >> Self::UNDERLINE_SHIFT) as u8
    }

    /// Sets the underline style.
    pub fn set_underline(&mut self, style: u8) {
        self.0 = (self.0 & !Self::UNDERLINE_MASK) | (((style.min(7)) as u16) << Self::UNDERLINE_SHIFT);
    }
}

/// One cell, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameCell {
    /// The grapheme cluster; empty for a blank (and for a wide tail).
    pub text: String,
    /// Final foreground.
    pub fg: Rgb,
    /// Final background.
    pub bg: Rgb,
    /// The underline's colour (the foreground unless SGR 58 set one).
    pub underline_color: Rgb,
    /// Attributes.
    pub attrs: Attrs,
    /// Index into [`Frame::links`] plus one; 0 for none.
    pub link: u16,
}

/// How the cursor is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    /// The whole cell, text drawn over it in the background colour.
    #[default]
    Block,
    /// The cell's outline (the canvas is not focused).
    Hollow,
    /// A bar at the cell's left edge.
    Bar,
    /// A line under the cell.
    Underline,
}

impl CursorShape {
    fn code(self) -> u8 {
        match self {
            CursorShape::Block => 0,
            CursorShape::Hollow => 1,
            CursorShape::Bar => 2,
            CursorShape::Underline => 3,
        }
    }

    fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            0 => CursorShape::Block,
            1 => CursorShape::Hollow,
            2 => CursorShape::Bar,
            3 => CursorShape::Underline,
            _ => return None,
        })
    }
}

/// The cursor, when it shows in the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCursor {
    /// Column.
    pub col: u16,
    /// Row.
    pub row: u16,
    /// Shape.
    pub shape: CursorShape,
    /// Its colour.
    pub color: Rgb,
    /// The colour of the text it covers (a block).
    pub text_color: Rgb,
    /// It blinks (the canvas keeps the phase).
    pub blinking: bool,
    /// It covers a double-width character (the block is two cells wide).
    pub wide: bool,
}

/// The scrollback position, for the scroll indicator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollInfo {
    /// All rows, scrollback and screen.
    pub total: u64,
    /// The viewport's first row, from the top of the scrollback.
    pub offset: u64,
    /// The viewport's height.
    pub len: u64,
}

impl ScrollInfo {
    /// Rows between the viewport's bottom and the newest output.
    pub fn from_bottom(&self) -> u64 {
        self.total.saturating_sub(self.offset.saturating_add(self.len))
    }
}

/// Where a selection's ends are, in viewport cells (an end outside the
/// viewport is `None`), so the canvas can draw and grab the handles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionMarks {
    /// The first selected cell (column, row).
    pub start: Option<(u16, u16)>,
    /// The last selected cell (column, row).
    pub end: Option<(u16, u16)>,
}

/// A cell of the whole screen: its row from the top of the scrollback (row 0
/// the oldest row held), and its column.
pub type Abs = (u64, u16);

/// A link a cell belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// What a tap opens.
    pub uri: String,
    /// The program marked it (OSC 8), rather than it being found in the text.
    pub explicit: bool,
}

/// Bits of [`Frame::modes`].
pub mod modes {
    /// The program asked for mouse reports: touches go to it.
    pub const MOUSE: u32 = 1 << 0;
    /// The alternate screen (a full-screen program): no scrollback.
    pub const ALT_SCREEN: u32 = 1 << 1;
    /// Bracketed paste is on.
    pub const BRACKETED_PASTE: u32 = 1 << 2;
    /// The view is scrolled away from the newest output.
    pub const SCROLLED: u32 = 1 << 3;
    /// Ctrl is latched for the next key (the accessory bar's sticky Ctrl).
    pub const CTRL: u32 = 1 << 4;
    /// Ctrl is locked until pressed again.
    pub const CTRL_LOCKED: u32 = 1 << 5;
    /// Alt is latched.
    pub const ALT: u32 = 1 << 6;
    /// Alt is locked.
    pub const ALT_LOCKED: u32 = 1 << 7;
    /// Echo prediction shows keys ahead of the remote.
    pub const PREDICTING: u32 = 1 << 8;
    /// The terminal's program ended or the line is lost: input goes nowhere.
    pub const ENDED: u32 = 1 << 9;
    /// History is still arriving (a deferred-history attach).
    pub const HISTORY_LOADING: u32 = 1 << 10;
    /// The program asked for the Kitty keyboard protocol.
    pub const KITTY_KEYBOARD: u32 = 1 << 11;
    /// The grid's size is the core's, not this canvas's (COMPAT W7a): the
    /// canvas draws it fitted to its own area, at most at its font size,
    /// instead of telling the terminal a size of its own to reflow to.
    pub const FITTED: u32 = 1 << 12;
    /// Shift is latched (the accessory bar's sticky Shift).
    pub const SHIFT: u32 = 1 << 13;
    /// Shift is locked until pressed again.
    pub const SHIFT_LOCKED: u32 = 1 << 14;
}

/// The viewport, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Bumps whenever anything drawn changes; equal generations draw the same.
    pub generation: u64,
    /// Width in cells.
    pub cols: u16,
    /// Height in cells.
    pub rows: u16,
    /// The background behind the grid (and in the margin around it).
    pub bg: Rgb,
    /// The default foreground (the scroll indicator, the margin's text).
    pub fg: Rgb,
    /// The selection's background (the handles).
    pub selection: Rgb,
    /// `rows * cols` cells.
    pub cells: Vec<FrameCell>,
    /// The row just above the viewport, for a grid shifted down by part of a row.
    pub above: Option<Vec<FrameCell>>,
    /// The row just below it.
    pub below: Option<Vec<FrameCell>>,
    /// The cursor, when it shows.
    pub cursor: Option<FrameCursor>,
    /// The scrollback position.
    pub scroll: ScrollInfo,
    /// The selection's ends.
    pub marks: SelectionMarks,
    /// The selection's first and last cells on the whole screen, when there is
    /// one. The producer leaves the cells in their own colours and the canvas
    /// paints the selection over them ([`Frame::paint_selection`]), so it can
    /// draw one it moved itself before the terminal's answer comes back.
    pub sel: Option<(Abs, Abs)>,
    /// What turns a row of this frame's scrollback into a row id that stays
    /// with its text: `id = row + row_base`. The producer moves it when rows
    /// are dropped off the top of a full scrollback (up) or history is put in
    /// above it (down), so an id names the same text across frames.
    pub row_base: i64,
    /// The number of the last canvas message the producer applied
    /// ([`crate::msg::with_origin`]): the canvas keeps drawing its own
    /// selection until the terminal has caught up with it.
    pub sel_ack: u32,
    /// The selected text, when there is a selection (capped by the producer).
    pub selection_text: String,
    /// The links cells point into.
    pub links: Vec<Link>,
    /// Text an input method is composing, drawn at the cursor (not yet sent).
    pub preedit: String,
    /// [`modes`] bits.
    pub modes: u32,
    /// The session the frame is of, unique in the process (0: none): a canvas
    /// kept while the terminal it draws changes knows by this that it shows
    /// another one now (and says again how it shows it, [`crate::msg::Msg::View`]).
    pub session: u32,
}

impl Frame {
    /// A blank frame of `cols` x `rows` in `bg`/`fg`.
    pub fn blank(cols: u16, rows: u16, fg: Rgb, bg: Rgb) -> Frame {
        let cell = FrameCell { fg, bg, underline_color: fg, ..Default::default() };
        Frame {
            cols,
            rows,
            fg,
            bg,
            selection: bg.mix(fg, 0.3),
            cells: vec![cell; cols as usize * rows as usize],
            ..Default::default()
        }
    }

    /// The cell at (`col`, `row`).
    pub fn cell(&self, col: u16, row: u16) -> Option<&FrameCell> {
        (col < self.cols && row < self.rows).then(|| &self.cells[row as usize * self.cols as usize + col as usize])
    }

    /// Whether two frames draw the same thing on screen, ignoring `generation`,
    /// `modes::PREDICTING`, and `Attrs::PREDICTED` (metadata that does not
    /// change pixels; predicted underlines are already in `attrs.underline()`).
    pub fn visually_eq(&self, other: &Frame) -> bool {
        fn cell_eq(a: &FrameCell, b: &FrameCell) -> bool {
            a.text == b.text
                && a.fg == b.fg
                && a.bg == b.bg
                && a.underline_color == b.underline_color
                && a.link == b.link
                && (a.attrs.0 & !Attrs::PREDICTED) == (b.attrs.0 & !Attrs::PREDICTED)
        }
        fn row_eq(a: &Option<Vec<FrameCell>>, b: &Option<Vec<FrameCell>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(x), Some(y)) => x.len() == y.len() && x.iter().zip(y).all(|(c, d)| cell_eq(c, d)),
                _ => false,
            }
        }
        self.cols == other.cols
            && self.rows == other.rows
            && self.bg == other.bg
            && self.fg == other.fg
            && self.selection == other.selection
            && self.cursor == other.cursor
            && self.scroll == other.scroll
            && self.marks == other.marks
            && self.sel == other.sel
            && self.row_base == other.row_base
            && self.sel_ack == other.sel_ack
            && self.selection_text == other.selection_text
            && self.links == other.links
            && self.preedit == other.preedit
            && (self.modes & !modes::PREDICTING) == (other.modes & !modes::PREDICTING)
            && self.session == other.session
            && self.cells.len() == other.cells.len()
            && self.cells.iter().zip(&other.cells).all(|(a, b)| cell_eq(a, b))
            && row_eq(&self.above, &other.above)
            && row_eq(&self.below, &other.below)
    }

    /// One row's cells.
    pub fn row(&self, row: u16) -> &[FrameCell] {
        let w = self.cols as usize;
        let start = (row as usize * w).min(self.cells.len());
        &self.cells[start..(start + w).min(self.cells.len())]
    }

    /// One row's text (blanks as spaces, tails dropped, trailing blanks trimmed).
    pub fn row_text(&self, row: u16) -> String {
        let mut s = String::new();
        for c in self.row(row) {
            if c.attrs.has(Attrs::WIDE_TAIL) {
                continue;
            }
            s.push_str(if c.text.is_empty() { " " } else { &c.text });
        }
        s.truncate(s.trim_end().len());
        s
    }

    /// The link of the cell at (`col`, `row`).
    pub fn link_at(&self, col: u16, row: u16) -> Option<&Link> {
        let c = self.cell(col, row)?;
        (c.link > 0).then(|| self.links.get(c.link as usize - 1)).flatten()
    }

    /// The selection `range` (whole-screen cells, in order) painted over the
    /// cells in the frame's selection colour, with its handles' marks; `None`
    /// leaves every cell in its own colours and no marks. The rows just above
    /// and below the viewport are painted too.
    pub fn paint_selection(&mut self, range: Option<(Abs, Abs)>) {
        let (offset, rows, cols, colour) = (self.scroll.offset, self.rows, self.cols, self.selection);
        self.marks = SelectionMarks::default();
        let Some((a, b)) = range else { return };
        let paint = |cells: &mut [FrameCell], abs: u64| {
            if abs < a.0 || abs > b.0 {
                return;
            }
            for (col, c) in cells.iter_mut().enumerate() {
                let p = (abs, col as u16);
                if a <= p && p <= b {
                    c.bg = colour;
                    c.attrs.set(Attrs::SELECTED, true);
                }
            }
        };
        let w = cols as usize;
        if w > 0 {
            for (r, row) in self.cells.chunks_mut(w).enumerate() {
                paint(row, offset + r as u64);
            }
        }
        if let (Some(row), Some(abs)) = (self.above.as_mut(), offset.checked_sub(1)) {
            paint(row, abs);
        }
        if let Some(row) = self.below.as_mut() {
            paint(row, offset + rows as u64);
        }
        if let Some(c) = self.cursor.as_mut() {
            let p = (offset + c.row as u64, c.col);
            if a <= p && p <= b {
                c.text_color = colour;
            }
        }
        let view = |p: Abs| (p.0 >= offset && p.0 < offset + rows as u64).then(|| (p.1, (p.0 - offset) as u16));
        self.marks = SelectionMarks { start: view(a), end: view(b) };
    }

    /// Whether a [`modes`] bit is set.
    pub fn mode(&self, bit: u32) -> bool {
        self.modes & bit != 0
    }

    /// The frame as one string for the plan.
    pub fn encode(&self) -> String {
        let mut w = Writer::default();
        w.bytes(MAGIC);
        w.u64(self.generation);
        w.u16(self.cols);
        w.u16(self.rows);
        w.rgb(self.bg);
        w.rgb(self.fg);
        w.rgb(self.selection);
        w.u32(self.modes);
        w.u32(self.session);
        w.u64(self.scroll.total);
        w.u64(self.scroll.offset);
        w.u64(self.scroll.len);
        match self.cursor {
            None => w.u8(0),
            Some(c) => {
                w.u8(1);
                w.u16(c.col);
                w.u16(c.row);
                w.u8(c.shape.code() | (c.blinking as u8) << 4 | (c.wide as u8) << 5);
                w.rgb(c.color);
                w.rgb(c.text_color);
            }
        }
        for mark in [self.marks.start, self.marks.end] {
            match mark {
                None => w.u8(0),
                Some((c, r)) => {
                    w.u8(1);
                    w.u16(c);
                    w.u16(r);
                }
            }
        }
        match self.sel {
            None => w.u8(0),
            Some((a, b)) => {
                w.u8(1);
                for (row, col) in [a, b] {
                    w.u64(row);
                    w.u16(col);
                }
            }
        }
        w.u64(self.row_base as u64);
        w.u32(self.sel_ack);
        w.str(&self.preedit);
        w.str(&self.selection_text);
        w.u16(self.links.len() as u16);
        for l in &self.links {
            w.u8(l.explicit as u8);
            w.str(&l.uri);
        }
        // Styles are shared: most screens use a handful.
        let mut styles: Vec<(Rgb, Rgb, Rgb, Attrs, u16)> = Vec::new();
        let mut index = std::collections::HashMap::new();
        let mut style_of = |c: &FrameCell| -> u16 {
            let key = (c.fg, c.bg, c.underline_color, c.attrs, c.link);
            if let Some(i) = index.get(&key) {
                return *i;
            }
            if styles.len() >= u16::MAX as usize {
                // More looks than the count and an index hold (a 500 x 500
                // grid of a gradient): the rest share the last one rather
                // than wrap around to another cell's.
                return u16::MAX - 1;
            }
            styles.push(key);
            let i = (styles.len() - 1) as u16;
            index.insert(key, i);
            i
        };
        let rows: Vec<&[FrameCell]> = std::iter::once(self.above.as_deref())
            .chain(std::iter::once(self.below.as_deref()))
            .flatten()
            .chain((0..self.rows).map(|r| self.row(r)))
            .collect();
        let coded: Vec<Vec<(u16, &str)>> =
            rows.iter().map(|row| row.iter().map(|c| (style_of(c), c.text.as_str())).collect()).collect();
        w.u16(styles.len() as u16);
        for (fg, bg, ul, attrs, link) in &styles {
            w.rgb(*fg);
            w.rgb(*bg);
            w.rgb(*ul);
            w.u16(attrs.0);
            w.u16(*link);
        }
        w.u8(self.above.is_some() as u8 | (self.below.is_some() as u8) << 1);
        for row in &coded {
            // Runs of one style; each cell's text after the run header.
            let mut i = 0;
            let mut runs = Vec::new();
            while i < row.len() {
                let s = row[i].0;
                let start = i;
                while i < row.len() && row[i].0 == s && i - start < u16::MAX as usize {
                    i += 1;
                }
                runs.push((s, start, i));
            }
            w.u16(runs.len() as u16);
            for (s, a, b) in runs {
                w.u16(s);
                w.u16((b - a) as u16);
                for (_, text) in &row[a..b] {
                    w.short_str(text);
                }
            }
        }
        base64_encode(&w.0)
    }

    /// The frame back from [`Frame::encode`]'s string.
    pub fn decode(s: &str) -> Result<Frame, DecodeError> {
        let bytes = base64_decode(s).ok_or(DecodeError("not base64"))?;
        let mut r = Reader { b: &bytes, at: 0 };
        if r.take(MAGIC.len())? != MAGIC {
            return Err(DecodeError("not a frame of this version"));
        }
        let mut f = Frame { generation: r.u64()?, cols: r.u16()?, rows: r.u16()?, ..Default::default() };
        if f.cols as usize * f.rows as usize > MAX_CELLS {
            return Err(DecodeError("too many cells"));
        }
        f.bg = r.rgb()?;
        f.fg = r.rgb()?;
        f.selection = r.rgb()?;
        f.modes = r.u32()?;
        f.session = r.u32()?;
        f.scroll = ScrollInfo { total: r.u64()?, offset: r.u64()?, len: r.u64()? };
        if r.u8()? == 1 {
            let (col, row, bits) = (r.u16()?, r.u16()?, r.u8()?);
            let shape = CursorShape::from_code(bits & 0x0f).ok_or(DecodeError("cursor shape"))?;
            f.cursor = Some(FrameCursor {
                col,
                row,
                shape,
                blinking: bits & 0x10 != 0,
                wide: bits & 0x20 != 0,
                color: r.rgb()?,
                text_color: r.rgb()?,
            });
        }
        let mark = |r: &mut Reader| -> Result<Option<(u16, u16)>, DecodeError> {
            Ok(if r.u8()? == 1 { Some((r.u16()?, r.u16()?)) } else { None })
        };
        f.marks = SelectionMarks { start: mark(&mut r)?, end: mark(&mut r)? };
        if r.u8()? == 1 {
            let a = (r.u64()?, r.u16()?);
            let b = (r.u64()?, r.u16()?);
            f.sel = Some((a, b));
        }
        f.row_base = r.u64()? as i64;
        f.sel_ack = r.u32()?;
        f.preedit = r.str()?;
        f.selection_text = r.str()?;
        let links = r.u16()?;
        for _ in 0..links {
            let explicit = r.u8()? == 1;
            f.links.push(Link { explicit, uri: r.str()? });
        }
        let nstyles = r.u16()? as usize;
        let mut styles = Vec::with_capacity(nstyles);
        for _ in 0..nstyles {
            styles.push((r.rgb()?, r.rgb()?, r.rgb()?, Attrs(r.u16()?), r.u16()?));
        }
        let extra = r.u8()?;
        let row = |r: &mut Reader| -> Result<Vec<FrameCell>, DecodeError> {
            let mut cells = Vec::with_capacity(f.cols as usize);
            for _ in 0..r.u16()? {
                let (s, n) = (r.u16()? as usize, r.u16()?);
                let &(fg, bg, underline_color, attrs, link) = styles.get(s).ok_or(DecodeError("style index"))?;
                if link as usize > f.links.len() {
                    return Err(DecodeError("link index"));
                }
                if cells.len() + n as usize > f.cols as usize {
                    return Err(DecodeError("a row is not the frame's width"));
                }
                for _ in 0..n {
                    cells.push(FrameCell { text: r.short_str()?, fg, bg, underline_color, attrs, link });
                }
            }
            if cells.len() != f.cols as usize {
                return Err(DecodeError("a row is not the frame's width"));
            }
            Ok(cells)
        };
        if extra & 1 != 0 {
            f.above = Some(row(&mut r)?);
        }
        if extra & 2 != 0 {
            f.below = Some(row(&mut r)?);
        }
        f.cells.reserve(f.cols as usize * f.rows as usize);
        for _ in 0..f.rows {
            let cells = row(&mut r)?;
            f.cells.extend(cells);
        }
        if r.at != r.b.len() {
            return Err(DecodeError("trailing bytes"));
        }
        Ok(f)
    }
}

const MAGIC: &[u8] = b"RGF3";
/// A frame larger than any phone grid is refused (500 x 500 cells).
const MAX_CELLS: usize = 250_000;

/// Why a string is not a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad frame: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn bytes(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn rgb(&mut self, c: Rgb) {
        self.bytes(&[c.r, c.g, c.b]);
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.bytes(s.as_bytes());
    }
    /// A grapheme: at most 255 bytes (longer clusters are cut at a char boundary).
    fn short_str(&mut self, s: &str) {
        let mut end = s.len().min(255);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u8(end as u8);
        self.bytes(&s.as_bytes()[..end]);
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).ok_or(DecodeError("truncated"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn rgb(&mut self) -> Result<Rgb, DecodeError> {
        let b = self.take(3)?;
        Ok(Rgb::new(b[0], b[1], b[2]))
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| DecodeError("text is not UTF-8"))
    }
    fn short_str(&mut self) -> Result<String, DecodeError> {
        let n = self.u8()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| DecodeError("text is not UTF-8"))
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// [`base64_encode`]'s inverse; `None` for anything else.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.as_bytes();
    if !s.len().is_multiple_of(4) {
        return None;
    }
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    for (i, q) in s.chunks(4).enumerate() {
        let last = i == s.len() / 4 - 1;
        let pad = q.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for (j, c) in q.iter().enumerate() {
            let v = if j >= 4 - pad { 0 } else { val(*c)? };
            n = n << 6 | v;
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Frame {
        let fg = Rgb::hex24(0xd2d4d9);
        let bg = Rgb::hex24(0x17191d);
        let mut f = Frame::blank(6, 2, fg, bg);
        f.generation = 42;
        for (i, ch) in "ab".chars().enumerate() {
            f.cells[i].text = ch.to_string();
        }
        f.cells[2].text = "中".into();
        f.cells[2].attrs.set(Attrs::WIDE | Attrs::BOLD, true);
        f.cells[3].attrs.set(Attrs::WIDE_TAIL, true);
        f.cells[4].text = "e\u{301}".into();
        f.cells[4].attrs.set_underline(3);
        f.cells[4].underline_color = Rgb::new(255, 0, 0);
        f.cells[6].text = "🚀".into();
        f.cells[6].link = 1;
        f.cells[6].attrs.set(Attrs::LINK, true);
        f.links.push(Link { uri: "https://example.com/a b".into(), explicit: true });
        f.cursor = Some(FrameCursor {
            col: 1,
            row: 1,
            shape: CursorShape::Bar,
            color: fg,
            text_color: bg,
            blinking: true,
            wide: false,
        });
        f.scroll = ScrollInfo { total: 100, offset: 40, len: 2 };
        f.marks = SelectionMarks { start: Some((0, 0)), end: None };
        f.sel = Some(((40, 0), (41, 2)));
        f.row_base = -7;
        f.sel_ack = 9;
        f.selection_text = "ab中".into();
        f.preedit = "にほ".into();
        f.modes = modes::MOUSE | modes::CTRL;
        f.above = Some(vec![FrameCell { text: "x".into(), fg, bg, underline_color: fg, ..Default::default() }; 6]);
        f
    }

    #[test]
    fn a_frame_survives_its_codec_field_for_field() {
        let f = sample();
        let s = f.encode();
        assert!(s.is_ascii());
        assert_eq!(Frame::decode(&s).unwrap(), f);
        let blank = Frame::blank(80, 24, Rgb::default(), Rgb::new(1, 2, 3));
        assert_eq!(Frame::decode(&blank.encode()).unwrap(), blank);
    }

    #[test]
    fn the_canvas_paints_a_selection_over_cells_in_their_own_colours() {
        let mut f = sample();
        f.marks = SelectionMarks::default();
        let own = f.cells[1].bg;
        // Scrollback rows 40 and 41 are the viewport; 39 the row above it.
        f.paint_selection(Some(((39, 3), (40, 1))));
        assert!(f.cells[0].attrs.has(Attrs::SELECTED) && f.cells[1].attrs.has(Attrs::SELECTED));
        assert_eq!(f.cells[1].bg, f.selection);
        assert!(!f.cells[2].attrs.has(Attrs::SELECTED) && f.cells[2].bg == own);
        let above = f.above.as_ref().unwrap();
        assert!(!above[2].attrs.has(Attrs::SELECTED) && above[3].attrs.has(Attrs::SELECTED) && above[5].bg == f.selection);
        assert_eq!(f.marks, SelectionMarks { start: None, end: Some((1, 0)) }, "the start is off the viewport");
        let mut g = sample();
        g.paint_selection(None);
        assert_eq!(g.marks, SelectionMarks::default());
        assert!(g.cells.iter().all(|c| !c.attrs.has(Attrs::SELECTED)));
    }

    #[test]
    fn row_text_and_links_read_back() {
        let f = Frame::decode(&sample().encode()).unwrap();
        assert_eq!(f.row_text(0), "ab中e\u{301}");
        assert_eq!(f.link_at(0, 1).map(|l| l.uri.as_str()), Some("https://example.com/a b"));
        assert_eq!(f.link_at(1, 1), None);
        assert!(f.mode(modes::MOUSE) && !f.mode(modes::ALT_SCREEN));
        assert_eq!(f.cell(4, 0).unwrap().attrs.underline(), 3);
    }

    #[test]
    fn a_full_screen_of_one_style_stays_small() {
        let mut f = Frame::blank(120, 40, Rgb::new(200, 200, 200), Rgb::new(0, 0, 0));
        for c in f.cells.iter_mut() {
            c.text = "x".into();
        }
        let s = f.encode();
        // 4800 one-byte cells: one run per row, two bytes a cell.
        assert!(s.len() < 14_000, "{}", s.len());
    }

    #[test]
    fn more_looks_than_a_style_index_holds_still_decode_in_place() {
        // A 300 x 250 grid, every cell its own colour: more styles than u16 counts.
        let mut f = Frame::blank(300, 250, Rgb::new(200, 200, 200), Rgb::new(0, 0, 0));
        for (i, c) in f.cells.iter_mut().enumerate() {
            c.text = "x".into();
            c.fg = Rgb::hex24(i as u32);
        }
        let back = Frame::decode(&f.encode()).expect("decodes");
        assert_eq!((back.cols, back.rows, back.cells.len()), (300, 250, 75_000));
        let kept = u16::MAX as usize;
        assert!(back.cells[..kept].iter().zip(&f.cells).all(|(a, b)| a == b), "the first looks are each cell's own");
        assert!(back.cells[kept..].iter().all(|c| c.fg == f.cells[kept - 1].fg), "the rest share the last, never another's");
    }

    #[test]
    fn a_run_longer_than_its_row_is_refused_before_it_is_built() {
        let mut w = Writer::default();
        w.bytes(MAGIC);
        w.u64(1);
        w.u16(2); // cols
        w.u16(1); // rows
        for _ in 0..3 {
            w.rgb(Rgb::new(0, 0, 0));
        }
        w.u32(0);
        w.u32(0); // session
        for _ in 0..3 {
            w.u64(0);
        }
        w.u8(0); // no cursor
        w.u8(0);
        w.u8(0); // no marks
        w.u8(0); // no selection
        w.u64(0); // row base
        w.u32(0); // ack
        w.str("");
        w.str("");
        w.u16(0); // links
        w.u16(1); // one style
        for _ in 0..3 {
            w.rgb(Rgb::new(0, 0, 0));
        }
        w.u16(0);
        w.u16(0);
        w.u8(0); // no overscan rows
        w.u16(1); // one run of 65535 cells in a 2-column row
        w.u16(0);
        w.u16(u16::MAX);
        assert_eq!(Frame::decode(&base64_encode(&w.0)).unwrap_err(), DecodeError("a row is not the frame's width"));
    }

    #[test]
    fn garbage_is_refused_not_drawn() {
        let good = sample().encode();
        assert_eq!(Frame::decode("not base64!").unwrap_err(), DecodeError("not base64"));
        assert_eq!(Frame::decode(&base64_encode(b"RGF0....")).unwrap_err(), DecodeError("not a frame of this version"));
        // Every truncation fails cleanly.
        let bytes = base64_decode(&good).unwrap();
        for n in 0..bytes.len() {
            assert!(Frame::decode(&base64_encode(&bytes[..n])).is_err(), "a frame cut at {n} decoded");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Frame::decode(&base64_encode(&longer)).unwrap_err(), DecodeError("trailing bytes"));
        // A huge size is refused before anything is allocated for it.
        let mut huge = bytes.clone();
        huge[12..14].copy_from_slice(&u16::MAX.to_le_bytes());
        huge[14..16].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(Frame::decode(&base64_encode(&huge)).unwrap_err(), DecodeError("too many cells"));
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, coded) in
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
        {
            assert_eq!(base64_encode(plain.as_bytes()), coded);
            assert_eq!(base64_decode(coded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64_decode("Zg="), None);
        assert_eq!(base64_decode("Z===",), None);
        assert_eq!(base64_decode("Zg==Zg=="), None);
    }

    #[test]
    fn underline_bits_do_not_touch_the_others() {
        let mut a = Attrs::default();
        a.set(Attrs::BOLD | Attrs::PREDICTED, true);
        a.set_underline(5);
        assert_eq!(a.underline(), 5);
        assert!(a.has(Attrs::BOLD | Attrs::PREDICTED));
        a.set_underline(0);
        assert_eq!(a.underline(), 0);
        assert!(a.has(Attrs::BOLD));
    }
}
