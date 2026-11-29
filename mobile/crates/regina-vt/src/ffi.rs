//! The slice of libghostty-vt's C ABI (include/ghostty/vt/{terminal,render,
//! screen,style}.h) this crate uses, declared by hand: handles are opaque
//! pointers, enums are C `int`s, and the only struct mirrored field by field is
//! `GhosttyStyle`, whose size the library checks (`GHOSTTY_INIT_SIZED`).

use crate::{Error, Grid};

#[cfg(regina_vt_linked)]
mod sys {
    use std::ffi::{c_int, c_void};

    pub type Result = c_int;
    pub const SUCCESS: Result = 0;
    pub const INVALID_VALUE: Result = -2;

    pub type Terminal = *mut c_void;
    pub type RenderState = *mut c_void;
    pub type RowIterator = *mut c_void;
    pub type RowCells = *mut c_void;
    pub type Cell = u64;

    // GhosttyRenderStateData
    pub const RS_COLOR_BACKGROUND: c_int = 5;
    pub const RS_COLOR_FOREGROUND: c_int = 6;
    pub const RS_ROW_ITERATOR: c_int = 4;
    pub const RS_CURSOR_VISIBLE: c_int = 11;
    pub const RS_CURSOR_VIEWPORT_HAS_VALUE: c_int = 14;
    pub const RS_CURSOR_VIEWPORT_X: c_int = 15;
    pub const RS_CURSOR_VIEWPORT_Y: c_int = 16;
    // GhosttyRenderStateRowData
    pub const ROW_CELLS: c_int = 3;
    // GhosttyRenderStateRowCellsData
    pub const CELLS_RAW: c_int = 1;
    pub const CELLS_STYLE: c_int = 2;
    pub const CELLS_GRAPHEMES_LEN: c_int = 3;
    pub const CELLS_GRAPHEMES_BUF: c_int = 4;
    pub const CELLS_BG_COLOR: c_int = 5;
    pub const CELLS_FG_COLOR: c_int = 6;
    // GhosttyCellData / GhosttyCellWide
    pub const CELL_WIDE: c_int = 3;
    pub const WIDE_WIDE: c_int = 1;
    pub const WIDE_SPACER_TAIL: c_int = 2;
    pub const WIDE_SPACER_HEAD: c_int = 3;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct ColorRgb {
        pub r: u8,
        pub g: u8,
        pub b: u8,
    }

    /// GhosttyStyleColor: a tag and a union padded to 64 bits.
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct StyleColor {
        pub tag: c_int,
        pub value: u64,
    }

    /// GhosttyStyle (style.h).
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct Style {
        pub size: usize,
        pub fg_color: StyleColor,
        pub bg_color: StyleColor,
        pub underline_color: StyleColor,
        pub bold: bool,
        pub italic: bool,
        pub faint: bool,
        pub blink: bool,
        pub inverse: bool,
        pub invisible: bool,
        pub strikethrough: bool,
        pub overline: bool,
        pub underline: c_int,
    }

    extern "C" {
        pub fn ghostty_terminal_new(allocator: *const c_void, out: *mut Terminal, cols: u16, rows: u16) -> Result;
        pub fn ghostty_terminal_free(t: Terminal);
        pub fn ghostty_terminal_vt_write(t: Terminal, data: *const u8, len: usize);
        pub fn ghostty_render_state_new(allocator: *const c_void, out: *mut RenderState) -> Result;
        pub fn ghostty_render_state_free(s: RenderState);
        pub fn ghostty_render_state_update(s: RenderState, t: Terminal) -> Result;
        pub fn ghostty_render_state_get(s: RenderState, data: c_int, out: *mut c_void) -> Result;
        pub fn ghostty_render_state_row_iterator_new(allocator: *const c_void, out: *mut RowIterator) -> Result;
        pub fn ghostty_render_state_row_iterator_free(i: RowIterator);
        pub fn ghostty_render_state_row_iterator_next(i: RowIterator) -> bool;
        pub fn ghostty_render_state_row_get(i: RowIterator, data: c_int, out: *mut c_void) -> Result;
        pub fn ghostty_render_state_row_cells_new(allocator: *const c_void, out: *mut RowCells) -> Result;
        pub fn ghostty_render_state_row_cells_free(c: RowCells);
        pub fn ghostty_render_state_row_cells_next(c: RowCells) -> bool;
        pub fn ghostty_render_state_row_cells_get(c: RowCells, data: c_int, out: *mut c_void) -> Result;
        pub fn ghostty_cell_get(cell: Cell, data: c_int, out: *mut c_void) -> Result;
    }
}

#[cfg(regina_vt_linked)]
pub(crate) use linked::Handles;

#[cfg(regina_vt_linked)]
mod linked {
    use super::*;
    use crate::{Cell, Rgb, Width};
    use std::ffi::c_void;
    use std::ptr;

    fn check(call: &'static str, r: sys::Result) -> Result<(), Error> {
        if r == sys::SUCCESS {
            Ok(())
        } else {
            Err(Error::Ghostty(call, r))
        }
    }

    fn out<T>(v: &mut T) -> *mut c_void {
        v as *mut T as *mut c_void
    }

    /// Every libghostty-vt object one terminal needs, freed together.
    pub(crate) struct Handles {
        term: sys::Terminal,
        state: sys::RenderState,
        rows: sys::RowIterator,
        cells: sys::RowCells,
        cols: u16,
        height: u16,
    }

    // The handles are owned exclusively and libghostty-vt keeps no
    // thread-local state for them, so a terminal may move between threads.
    unsafe impl Send for Handles {}

    impl Drop for Handles {
        fn drop(&mut self) {
            unsafe {
                if !self.cells.is_null() {
                    sys::ghostty_render_state_row_cells_free(self.cells);
                }
                if !self.rows.is_null() {
                    sys::ghostty_render_state_row_iterator_free(self.rows);
                }
                if !self.state.is_null() {
                    sys::ghostty_render_state_free(self.state);
                }
                if !self.term.is_null() {
                    sys::ghostty_terminal_free(self.term);
                }
            }
        }
    }

    impl Handles {
        pub(crate) fn new(cols: u16, rows: u16) -> Result<Self, Error> {
            let mut h = Handles {
                term: ptr::null_mut(),
                state: ptr::null_mut(),
                rows: ptr::null_mut(),
                cells: ptr::null_mut(),
                cols,
                height: rows,
            };
            unsafe {
                check("ghostty_terminal_new", sys::ghostty_terminal_new(ptr::null(), &mut h.term, cols, rows))?;
                check("ghostty_render_state_new", sys::ghostty_render_state_new(ptr::null(), &mut h.state))?;
                check(
                    "ghostty_render_state_row_iterator_new",
                    sys::ghostty_render_state_row_iterator_new(ptr::null(), &mut h.rows),
                )?;
                check(
                    "ghostty_render_state_row_cells_new",
                    sys::ghostty_render_state_row_cells_new(ptr::null(), &mut h.cells),
                )?;
            }
            Ok(h)
        }

        pub(crate) fn write(&mut self, bytes: &[u8]) {
            unsafe { sys::ghostty_terminal_vt_write(self.term, bytes.as_ptr(), bytes.len()) }
        }

        fn color(&self, data: std::ffi::c_int) -> Result<Rgb, Error> {
            let mut c = sys::ColorRgb::default();
            check("ghostty_render_state_get(color)", unsafe {
                sys::ghostty_render_state_get(self.state, data, out(&mut c))
            })?;
            Ok(Rgb { r: c.r, g: c.g, b: c.b })
        }

        fn cell_color(&self, data: std::ffi::c_int) -> Result<Option<Rgb>, Error> {
            let mut c = sys::ColorRgb::default();
            match unsafe { sys::ghostty_render_state_row_cells_get(self.cells, data, out(&mut c)) } {
                sys::SUCCESS => Ok(Some(Rgb { r: c.r, g: c.g, b: c.b })),
                // "No explicit colour": the caller uses the default.
                sys::INVALID_VALUE => Ok(None),
                r => Err(Error::Ghostty("ghostty_render_state_row_cells_get(color)", r)),
            }
        }

        pub(crate) fn snapshot(&mut self) -> Result<Grid, Error> {
            unsafe {
                check("ghostty_render_state_update", sys::ghostty_render_state_update(self.state, self.term))?;
            }
            let fg = self.color(sys::RS_COLOR_FOREGROUND)?;
            let bg = self.color(sys::RS_COLOR_BACKGROUND)?;

            let (mut visible, mut in_view, mut cx, mut cy) = (false, false, 0u16, 0u16);
            unsafe {
                check("cursor visible", sys::ghostty_render_state_get(self.state, sys::RS_CURSOR_VISIBLE, out(&mut visible)))?;
                check(
                    "cursor in viewport",
                    sys::ghostty_render_state_get(self.state, sys::RS_CURSOR_VIEWPORT_HAS_VALUE, out(&mut in_view)),
                )?;
                if in_view {
                    check("cursor x", sys::ghostty_render_state_get(self.state, sys::RS_CURSOR_VIEWPORT_X, out(&mut cx)))?;
                    check("cursor y", sys::ghostty_render_state_get(self.state, sys::RS_CURSOR_VIEWPORT_Y, out(&mut cy)))?;
                }
            }

            let mut cells = Vec::with_capacity(self.cols as usize * self.height as usize);
            let mut row_count = 0u16;
            unsafe {
                check(
                    "ghostty_render_state_get(row iterator)",
                    sys::ghostty_render_state_get(self.state, sys::RS_ROW_ITERATOR, out(&mut self.rows)),
                )?;
                while sys::ghostty_render_state_row_iterator_next(self.rows) && row_count < self.height {
                    check(
                        "ghostty_render_state_row_get(cells)",
                        sys::ghostty_render_state_row_get(self.rows, sys::ROW_CELLS, out(&mut self.cells)),
                    )?;
                    let mut col = 0u16;
                    while sys::ghostty_render_state_row_cells_next(self.cells) && col < self.cols {
                        cells.push(self.read_cell()?);
                        col += 1;
                    }
                    // A short row (should not happen) is padded so indexing stays exact.
                    while col < self.cols {
                        cells.push(blank());
                        col += 1;
                    }
                    row_count += 1;
                }
            }
            while row_count < self.height {
                cells.extend((0..self.cols).map(|_| blank()));
                row_count += 1;
            }

            Ok(Grid {
                cols: self.cols,
                rows: self.height,
                fg,
                bg,
                cursor: (visible && in_view).then_some((cx, cy)),
                cells,
            })
        }

        /// The cell the row-cells cursor is on.
        unsafe fn read_cell(&self) -> Result<Cell, Error> {
            let mut len: u32 = 0;
            check(
                "graphemes len",
                sys::ghostty_render_state_row_cells_get(self.cells, sys::CELLS_GRAPHEMES_LEN, out(&mut len)),
            )?;
            let mut text = String::new();
            if len > 0 {
                let mut buf = vec![0u32; len as usize];
                check(
                    "graphemes buf",
                    sys::ghostty_render_state_row_cells_get(
                        self.cells,
                        sys::CELLS_GRAPHEMES_BUF,
                        buf.as_mut_ptr() as *mut c_void,
                    ),
                )?;
                text.extend(buf.into_iter().filter_map(char::from_u32));
            }

            let mut raw: sys::Cell = 0;
            check("raw cell", sys::ghostty_render_state_row_cells_get(self.cells, sys::CELLS_RAW, out(&mut raw)))?;
            let mut wide: std::ffi::c_int = 0;
            check("cell wide", sys::ghostty_cell_get(raw, sys::CELL_WIDE, out(&mut wide)))?;
            let width = match wide {
                sys::WIDE_WIDE => Width::Wide,
                sys::WIDE_SPACER_TAIL => Width::SpacerTail,
                sys::WIDE_SPACER_HEAD => Width::SpacerHead,
                _ => Width::Narrow,
            };

            let mut style = sys::Style { size: std::mem::size_of::<sys::Style>(), ..Default::default() };
            check("cell style", sys::ghostty_render_state_row_cells_get(self.cells, sys::CELLS_STYLE, out(&mut style)))?;

            Ok(Cell {
                text,
                fg: self.cell_color(sys::CELLS_FG_COLOR)?,
                bg: self.cell_color(sys::CELLS_BG_COLOR)?,
                bold: style.bold,
                italic: style.italic,
                underline: style.underline != 0,
                width,
            })
        }
    }

    fn blank() -> Cell {
        Cell {
            text: String::new(),
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            width: Width::Narrow,
        }
    }
}

/// A build without libghostty-vt (see build.rs): every terminal is refused.
#[cfg(not(regina_vt_linked))]
pub(crate) struct Handles;

#[cfg(not(regina_vt_linked))]
impl Handles {
    pub(crate) fn new(_cols: u16, _rows: u16) -> Result<Self, Error> {
        Err(Error::Unavailable)
    }
    pub(crate) fn write(&mut self, _bytes: &[u8]) {}
    pub(crate) fn snapshot(&mut self) -> Result<Grid, Error> {
        Err(Error::Unavailable)
    }
}

#[cfg(all(test, regina_vt_linked))]
mod layout {
    use super::sys::{Style, StyleColor};
    use std::mem::{align_of, offset_of, size_of};

    /// The numbers libghostty-vt's own type manifest gives for 64-bit
    /// targets (aarch64-linux-android and x86_64-linux-gnu builds agree).
    #[test]
    fn style_matches_the_library_manifest() {
        assert_eq!(size_of::<StyleColor>(), 16);
        assert_eq!((size_of::<Style>(), align_of::<Style>()), (72, 8));
        assert_eq!(offset_of!(Style, bold), 56);
        assert_eq!(offset_of!(Style, underline), 64);
    }
}
