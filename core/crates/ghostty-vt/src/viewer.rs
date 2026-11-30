//! Calls a terminal *viewer* needs and herdr-core does not: where the cursor
//! is and how it looks, the scrollback viewport, the default palette, and the
//! parser state. The Regina mobile app draws its terminal through these (with
//! the render state, which `regina-vt` binds over [`Terminal::as_raw`]), so
//! one binding of each libghostty call serves both.

use super::{Rgb, Terminal, ffi};
use std::ptr;

const DATA_CURSOR_X: i32 = 3;
const DATA_CURSOR_Y: i32 = 4;
const DATA_CURSOR_VISIBLE: i32 = 7;
const DATA_VT_GROUND: i32 = 38;
const OPT_COLOR_PALETTE: i32 = 14;
const OPT_DEFAULT_CURSOR_STYLE: i32 = 22;
const OPT_DEFAULT_CURSOR_BLINK: i32 = 23;
const SCROLL_TOP: i32 = 0;
const SCROLL_BOTTOM: i32 = 1;
const SCROLL_DELTA: i32 = 2;
const SCROLL_ROW: i32 = 3;

#[repr(C)]
union ScrollValue {
    delta: isize,
    row: usize,
    _pad: [u64; 2],
}

#[repr(C)]
struct ScrollViewport {
    tag: i32,
    value: ScrollValue,
}

unsafe extern "C" {
    fn ghostty_terminal_scroll_viewport(t: ffi::Terminal, behavior: ScrollViewport);
}

/// The scrollable area in rows: `offset` is the viewport's first row counted
/// from the top of the scrollback, `len` the viewport's height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

impl Scrollbar {
    /// Rows between the viewport's bottom and the active screen's bottom.
    pub fn from_bottom(&self) -> u64 {
        self.total.saturating_sub(self.offset.saturating_add(self.len))
    }
}

/// Where to move the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollTo {
    /// The oldest scrollback row.
    Top,
    /// The active screen (where output lands).
    Bottom,
    /// By rows, up negative.
    Delta(isize),
    /// The viewport's first row, from the top of the scrollback.
    Row(usize),
}

/// DECSCUSR's cursor shapes, as the default for a program that sets none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Bar = 0,
    Block = 1,
    Underline = 2,
    BlockHollow = 3,
}

impl Terminal {
    /// The cursor's cell on the active screen (column, row).
    pub fn cursor_xy(&self) -> (u16, u16) {
        let (mut col, mut row) = (0u16, 0u16);
        unsafe {
            ffi::ghostty_terminal_get(self.raw, DATA_CURSOR_X, (&raw mut col).cast());
            ffi::ghostty_terminal_get(self.raw, DATA_CURSOR_Y, (&raw mut row).cast());
        }
        (col, row)
    }

    /// DECTCEM: the program shows the cursor.
    pub fn cursor_visible(&self) -> bool {
        let mut on = false;
        unsafe { ffi::ghostty_terminal_get(self.raw, DATA_CURSOR_VISIBLE, (&raw mut on).cast()) };
        on
    }

    /// The parser holds no unfinished UTF-8 character or escape sequence.
    pub fn at_ground(&self) -> bool {
        let mut ground = true;
        let rc = unsafe { ffi::ghostty_terminal_get(self.raw, DATA_VT_GROUND, (&raw mut ground).cast()) };
        rc != ffi::SUCCESS || ground
    }

    /// The scrollback viewport.
    pub fn scrollbar(&self) -> Scrollbar {
        let mut sb = ffi::Scrollbar::default();
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_SCROLLBAR, (&raw mut sb).cast()) };
        Scrollbar { total: sb.total, offset: sb.offset, len: sb.len }
    }

    /// Moves the viewport through the scrollback (clamped by libghostty).
    pub fn scroll_viewport(&mut self, to: ScrollTo) {
        let behavior = match to {
            ScrollTo::Top => ScrollViewport { tag: SCROLL_TOP, value: ScrollValue { _pad: [0; 2] } },
            ScrollTo::Bottom => ScrollViewport { tag: SCROLL_BOTTOM, value: ScrollValue { _pad: [0; 2] } },
            ScrollTo::Delta(delta) => {
                let mut value = ScrollValue { _pad: [0; 2] };
                value.delta = delta;
                ScrollViewport { tag: SCROLL_DELTA, value }
            }
            ScrollTo::Row(row) => {
                let mut value = ScrollValue { _pad: [0; 2] };
                value.row = row;
                ScrollViewport { tag: SCROLL_ROW, value }
            }
        };
        unsafe { ghostty_terminal_scroll_viewport(self.raw, behavior) }
    }

    /// The default 256-colour palette (a theme's 16 ANSI colours, then the
    /// cube and the greys); `None` restores libghostty's built-in one.
    pub fn set_palette(&mut self, palette: Option<&[Rgb; 256]>) {
        let p = palette.map_or(ptr::null(), |p| p.as_ptr().cast());
        unsafe { ffi::ghostty_terminal_set(self.raw, OPT_COLOR_PALETTE, p) };
    }

    /// The cursor a program that asks for none gets.
    pub fn set_default_cursor(&mut self, style: CursorStyle, blink: bool) {
        let style = style as i32;
        unsafe {
            ffi::ghostty_terminal_set(self.raw, OPT_DEFAULT_CURSOR_STYLE, (&raw const style).cast());
            ffi::ghostty_terminal_set(self.raw, OPT_DEFAULT_CURSOR_BLINK, (&raw const blink).cast());
        }
    }

    /// Answers queries as a viewer of a core's terminal does, the way the
    /// desktop app's own terminal (app/src/vt.rs) answers them: with
    /// libghostty's built-in replies (no device-attributes, XTVERSION or
    /// colour-scheme callbacks; the core's own terminal has those, with the
    /// facts the viewer tells it). The viewer sends what it answers as
    /// `AUTOMATIC_INPUT`, and the core decides which of a viewer's replies
    /// reach the program (`viewers::ordered_replies`).
    pub fn viewer_mode(&mut self) {
        unsafe {
            for opt in [ffi::OPT_DEVICE_ATTRIBUTES, ffi::OPT_XTVERSION, ffi::OPT_COLOR_SCHEME] {
                ffi::ghostty_terminal_set(self.raw, opt, ptr::null());
            }
        }
    }

    /// Resizes to `cols` x `rows` cells of `cell` pixels; later size reports
    /// and pixel mouse positions use that cell.
    pub fn resize_cells(&mut self, cols: u16, rows: u16, cell: (u32, u32)) {
        let cell = (cell.0.max(1), cell.1.max(1));
        self.hooks.cell = cell;
        unsafe { ffi::ghostty_terminal_resize(self.raw, cols.max(1), rows.max(1), cell.0, cell.1) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_ground_and_viewport_follow_the_output() {
        let mut t = Terminal::new(10, 3, 1 << 20);
        t.write(b"ab");
        assert_eq!(t.cursor_xy(), (2, 0));
        assert!(t.cursor_visible() && t.at_ground());
        t.write(b"\x1b[?25l\x1b[");
        assert!(!t.cursor_visible());
        assert!(!t.at_ground(), "half a CSI is not ground");
        t.write(b"m");
        assert!(t.at_ground());
        for i in 0..10 {
            t.write(format!("line{i}\r\n").as_bytes());
        }
        let sb = t.scrollbar();
        assert_eq!((sb.len, sb.from_bottom()), (3, 0));
        assert!(sb.total > 3);
        t.scroll_viewport(ScrollTo::Delta(-2));
        assert_eq!(t.scrollbar().from_bottom(), 2);
        t.scroll_viewport(ScrollTo::Top);
        assert_eq!(t.scrollbar().offset, 0);
        t.scroll_viewport(ScrollTo::Row(1));
        assert_eq!(t.scrollbar().offset, 1);
        t.scroll_viewport(ScrollTo::Bottom);
        assert_eq!(t.scrollbar().from_bottom(), 0);
    }

    #[test]
    fn a_viewer_answers_with_libghosttys_built_in_replies() {
        let mut t = Terminal::new(10, 3, 0);
        t.set_xtversion("rgn 9");
        t.write(b"\x1b[>q");
        assert_eq!(t.take_responses(), b"\x1bP>|rgn 9\x1b\\", "the core's terminal names the core");
        t.viewer_mode();
        t.write(b"\x1b[c\x1b[>q\x1b[?996n");
        assert_eq!(t.take_responses(), b"\x1b[?62;22c\x1bP>|libghostty\x1b\\", "as the desktop's terminal answers");
        t.write(b"\x1b[18t");
        assert_eq!(t.take_responses(), b"\x1b[8;3;10t", "size reports stay");
    }

    #[test]
    fn resize_cells_reports_the_new_cell_size() {
        let mut t = Terminal::new(10, 3, 0);
        t.resize_cells(20, 5, (9, 18));
        assert_eq!(t.size(), (20, 5));
        t.write(b"\x1b[16t");
        assert_eq!(t.take_responses(), b"\x1b[6;18;9t");
    }
}
