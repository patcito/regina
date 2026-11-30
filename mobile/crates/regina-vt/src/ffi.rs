//! The slice of libghostty-vt's C ABI (include/ghostty/vt/{render,screen,
//! style,grid_ref,paste}.h) that `ghostty-vt` (core/crates/ghostty-vt, the
//! one shared binding, which also links the library) does not wrap: the
//! render state a viewer draws from, grid references for single cells, and
//! the paste encoder. Declared by hand: handles are opaque pointers, enums are
//! C `int`s, and the only struct mirrored field by field is `GhosttyStyle`.
//!
//! The library does NOT check that struct's `size` on the render-state style
//! read: it writes all of its own `GhosttyStyle` through the pointer whatever
//! the caller says (src/terminal/c/style.zig, `Style.write`), so a mirror
//! smaller than the library's would be written past its end. The `layout`
//! tests below are therefore the guard: they compare every constant and every
//! mirrored field offset with the type manifest the linked library itself
//! exports (`ghostty_type_json`), so a ghostty bump that moves a field fails
//! the tests instead of corrupting memory.

#![allow(dead_code)]

use std::ffi::{c_int, c_void};

pub type Result = c_int;
pub const SUCCESS: Result = 0;
pub const INVALID_VALUE: Result = -2;
pub const OUT_OF_SPACE: Result = -3;
pub const NO_VALUE: Result = -4;

pub type Terminal = *mut c_void;
pub type RenderState = *mut c_void;
pub type RowIterator = *mut c_void;
pub type RowCells = *mut c_void;
pub type Cell = u64;

// GhosttyRenderStateData
pub const RS_ROW_ITERATOR: c_int = 4;
pub const RS_COLOR_BACKGROUND: c_int = 5;
pub const RS_COLOR_FOREGROUND: c_int = 6;
pub const RS_COLOR_CURSOR: c_int = 7;
pub const RS_COLOR_CURSOR_HAS_VALUE: c_int = 8;
pub const RS_COLOR_PALETTE: c_int = 9;
pub const RS_CURSOR_VISUAL_STYLE: c_int = 10;
pub const RS_CURSOR_VISIBLE: c_int = 11;
pub const RS_CURSOR_BLINKING: c_int = 12;
pub const RS_CURSOR_PASSWORD_INPUT: c_int = 13;
pub const RS_CURSOR_VIEWPORT_HAS_VALUE: c_int = 14;
pub const RS_CURSOR_VIEWPORT_X: c_int = 15;
pub const RS_CURSOR_VIEWPORT_Y: c_int = 16;
pub const RS_CURSOR_VIEWPORT_WIDE_TAIL: c_int = 17;
pub const RS_OVERSCAN: c_int = 20;
// GhosttyRenderStateOption
pub const RS_OPTION_OVERSCAN: c_int = 1;
// GhosttyRenderStateCursorVisualStyle
pub const CURSOR_BAR: c_int = 0;
pub const CURSOR_BLOCK: c_int = 1;
pub const CURSOR_UNDERLINE: c_int = 2;
pub const CURSOR_BLOCK_HOLLOW: c_int = 3;
// GhosttyRenderStateRowData
pub const ROW_CELLS: c_int = 3;
pub const ROW_VIEWPORT_Y: c_int = 6;
// GhosttyRenderStateRowCellsData
pub const CELLS_RAW: c_int = 1;
pub const CELLS_STYLE: c_int = 2;
pub const CELLS_GRAPHEMES_LEN: c_int = 3;
pub const CELLS_GRAPHEMES_BUF: c_int = 4;
pub const CELLS_BG_COLOR: c_int = 5;
pub const CELLS_FG_COLOR: c_int = 6;
// GhosttyCellData / GhosttyCellWide
pub const CELL_WIDE: c_int = 3;
pub const CELL_HAS_HYPERLINK: c_int = 7;
pub const WIDE_NARROW: c_int = 0;
pub const WIDE_WIDE: c_int = 1;
pub const WIDE_SPACER_TAIL: c_int = 2;
pub const WIDE_SPACER_HEAD: c_int = 3;
// GhosttyStyleColorTag
pub const STYLE_COLOR_NONE: c_int = 0;
pub const STYLE_COLOR_PALETTE: c_int = 1;
pub const STYLE_COLOR_RGB: c_int = 2;
// GhosttyPointTag
pub const POINT_ACTIVE: c_int = 0;
pub const POINT_VIEWPORT: c_int = 1;
pub const POINT_SCREEN: c_int = 2;
// GhosttyRowData
pub const ROW_WRAP: c_int = 1;
pub type Row = u64;

#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// GhosttyStyleColor: a tag and a union padded to 64 bits (palette index in
/// the first byte, or r, g, b).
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

/// GhosttyRenderStateOverscan.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overscan {
    pub above: u16,
    pub below: u16,
}

/// GhosttyGridRef (sized).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GridRef {
    pub size: usize,
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Coord {
    pub x: u16,
    pub y: u32,
}

#[repr(C)]
pub union PointValue {
    pub coord: Coord,
    pub pad: [u64; 2],
}

#[repr(C)]
pub struct Point {
    pub tag: c_int,
    pub value: PointValue,
}

unsafe extern "C" {
    pub fn ghostty_render_state_new(allocator: *const c_void, out: *mut RenderState) -> Result;
    pub fn ghostty_render_state_free(s: RenderState);
    pub fn ghostty_render_state_update(s: RenderState, t: Terminal) -> Result;
    pub fn ghostty_render_state_get(s: RenderState, data: c_int, out: *mut c_void) -> Result;
    pub fn ghostty_render_state_set(s: RenderState, option: c_int, value: *const c_void) -> Result;
    pub fn ghostty_render_state_row_iterator_new(allocator: *const c_void, out: *mut RowIterator) -> Result;
    pub fn ghostty_render_state_row_iterator_free(i: RowIterator);
    pub fn ghostty_render_state_row_iterator_next(i: RowIterator) -> bool;
    pub fn ghostty_render_state_row_get(i: RowIterator, data: c_int, out: *mut c_void) -> Result;
    pub fn ghostty_render_state_row_cells_new(allocator: *const c_void, out: *mut RowCells) -> Result;
    pub fn ghostty_render_state_row_cells_free(c: RowCells);
    pub fn ghostty_render_state_row_cells_next(c: RowCells) -> bool;
    pub fn ghostty_render_state_row_cells_get(c: RowCells, data: c_int, out: *mut c_void) -> Result;
    pub fn ghostty_cell_get(cell: Cell, data: c_int, out: *mut c_void) -> Result;
    pub fn ghostty_terminal_grid_ref(t: Terminal, point: Point, out: *mut GridRef) -> Result;
    pub fn ghostty_grid_ref_cell(r: *const GridRef, out: *mut Cell) -> Result;
    pub fn ghostty_grid_ref_row(r: *const GridRef, out: *mut Row) -> Result;
    pub fn ghostty_row_get(row: Row, data: c_int, out: *mut c_void) -> Result;
    pub fn ghostty_grid_ref_style(r: *const GridRef, out: *mut Style) -> Result;
    pub fn ghostty_grid_ref_graphemes(r: *const GridRef, buf: *mut u32, cap: usize, len: *mut usize) -> Result;
    pub fn ghostty_grid_ref_hyperlink_uri(r: *const GridRef, buf: *mut u8, cap: usize, len: *mut usize) -> Result;
    pub fn ghostty_paste_encode(
        data: *mut u8,
        len: usize,
        bracketed: bool,
        buf: *mut u8,
        cap: usize,
        written: *mut usize,
    ) -> Result;
    pub fn ghostty_paste_is_safe(data: *const u8, len: usize) -> bool;
    pub fn ghostty_type_json() -> *const std::ffi::c_char;
}

#[cfg(test)]
mod layout {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    /// The linked library's own type manifest (`ghostty_type_json`).
    fn manifest() -> String {
        let p = unsafe { ghostty_type_json() };
        assert!(!p.is_null(), "ghostty_type_json returned NULL");
        unsafe { std::ffi::CStr::from_ptr(p) }.to_str().expect("utf-8 manifest").to_owned()
    }

    /// The JSON object that is the value of `"<key>":` (first occurrence).
    fn object<'a>(json: &'a str, key: &str) -> &'a str {
        let start = json.find(&format!("\"{key}\":{{")).unwrap_or_else(|| panic!("{key} is not in the manifest"))
            + key.len()
            + 3;
        let mut depth = 0;
        for (i, ch) in json[start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &json[start..=start + i];
                    }
                }
                _ => {}
            }
        }
        panic!("{key}: unterminated object")
    }

    fn has(obj: &str, needle: &str, what: &str) {
        assert!(obj.contains(needle), "{what}: the library says otherwise (wanted {needle} in {obj})");
    }

    fn header(obj: &str, ty: &str, size: usize, align: usize) {
        has(obj, &format!("\"size\":{size},\"align\":{align},"), &format!("{ty} size/align"));
    }

    fn field(obj: &str, ty: &str, name: &str, offset: usize, size: usize) {
        has(obj, &format!("\"{name}\":{{\"offset\":{offset},\"size\":{size},"), &format!("{ty}.{name}"));
    }

    macro_rules! sz {
        ($e:expr) => {
            std::mem::size_of_val(&$e)
        };
    }

    #[test]
    fn style_mirror_matches_the_linked_library() {
        let m = manifest();
        // Field sizes come from the Rust fields themselves, so a retyped field
        // (an `int` mirrored as `u8`) fails even where padding hides it.
        let d = Style::default();
        let s = object(&m, "GhosttyStyle");
        header(s, "GhosttyStyle", size_of::<Style>(), align_of::<Style>());
        field(s, "GhosttyStyle", "size", offset_of!(Style, size), sz!(d.size));
        for (name, off, size) in [
            ("fg_color", offset_of!(Style, fg_color), sz!(d.fg_color)),
            ("bg_color", offset_of!(Style, bg_color), sz!(d.bg_color)),
            ("underline_color", offset_of!(Style, underline_color), sz!(d.underline_color)),
            ("bold", offset_of!(Style, bold), sz!(d.bold)),
            ("italic", offset_of!(Style, italic), sz!(d.italic)),
            ("faint", offset_of!(Style, faint), sz!(d.faint)),
            ("blink", offset_of!(Style, blink), sz!(d.blink)),
            ("inverse", offset_of!(Style, inverse), sz!(d.inverse)),
            ("invisible", offset_of!(Style, invisible), sz!(d.invisible)),
            ("strikethrough", offset_of!(Style, strikethrough), sz!(d.strikethrough)),
            ("overline", offset_of!(Style, overline), sz!(d.overline)),
            ("underline", offset_of!(Style, underline), sz!(d.underline)),
        ] {
            field(s, "GhosttyStyle", name, off, size);
        }
        // Every library field is mirrored: as many `"offset":` as Rust fields.
        assert_eq!(s.matches("\"offset\":").count(), 13, "GhosttyStyle gained or lost a field");

        let c = object(&m, "GhosttyStyleColor");
        header(c, "GhosttyStyleColor", size_of::<StyleColor>(), align_of::<StyleColor>());
        let dc = StyleColor::default();
        field(c, "GhosttyStyleColor", "tag", offset_of!(StyleColor, tag), sz!(dc.tag));
        field(c, "GhosttyStyleColor", "value", offset_of!(StyleColor, value), sz!(dc.value));

        let rgb = object(&m, "GhosttyColorRgb");
        header(rgb, "GhosttyColorRgb", size_of::<ColorRgb>(), align_of::<ColorRgb>());
    }

    #[test]
    fn small_structs_match_the_linked_library() {
        let m = manifest();
        let o = object(&m, "GhosttyRenderStateOverscan");
        header(o, "GhosttyRenderStateOverscan", size_of::<Overscan>(), align_of::<Overscan>());
        let d = Overscan::default();
        field(o, "GhosttyRenderStateOverscan", "above", offset_of!(Overscan, above), sz!(d.above));
        field(o, "GhosttyRenderStateOverscan", "below", offset_of!(Overscan, below), sz!(d.below));
        let g = object(&m, "GhosttyGridRef");
        header(g, "GhosttyGridRef", size_of::<GridRef>(), align_of::<GridRef>());
        for (name, off) in [
            ("size", offset_of!(GridRef, size)),
            ("node", offset_of!(GridRef, node)),
            ("x", offset_of!(GridRef, x)),
            ("y", offset_of!(GridRef, y)),
        ] {
            has(g, &format!("\"{name}\":{{\"offset\":{off},"), &format!("GhosttyGridRef.{name}"));
        }
        let p = object(&m, "GhosttyPoint");
        header(p, "GhosttyPoint", size_of::<Point>(), align_of::<Point>());
    }

    #[test]
    fn enum_values_match_the_linked_library() {
        let m = manifest();
        let check = |ty: &str, pairs: &[(&str, i32)]| {
            let e = object(&m, ty);
            for (name, v) in pairs {
                has(e, &format!("\"{name}\":{v},"), &format!("{ty}::{name}"));
            }
        };
        check(
            "GhosttyResult",
            &[
                ("SUCCESS", SUCCESS),
                ("INVALID_VALUE", INVALID_VALUE),
                ("OUT_OF_SPACE", OUT_OF_SPACE),
                ("NO_VALUE", NO_VALUE),
            ],
        );
        check(
            "GhosttyRenderStateData",
            &[
                ("ROW_ITERATOR", RS_ROW_ITERATOR),
                ("COLOR_BACKGROUND", RS_COLOR_BACKGROUND),
                ("COLOR_FOREGROUND", RS_COLOR_FOREGROUND),
                ("COLOR_CURSOR", RS_COLOR_CURSOR),
                ("COLOR_CURSOR_HAS_VALUE", RS_COLOR_CURSOR_HAS_VALUE),
                ("COLOR_PALETTE", RS_COLOR_PALETTE),
                ("CURSOR_VISUAL_STYLE", RS_CURSOR_VISUAL_STYLE),
                ("CURSOR_VISIBLE", RS_CURSOR_VISIBLE),
                ("CURSOR_BLINKING", RS_CURSOR_BLINKING),
                ("CURSOR_PASSWORD_INPUT", RS_CURSOR_PASSWORD_INPUT),
                ("CURSOR_VIEWPORT_HAS_VALUE", RS_CURSOR_VIEWPORT_HAS_VALUE),
                ("CURSOR_VIEWPORT_X", RS_CURSOR_VIEWPORT_X),
                ("CURSOR_VIEWPORT_Y", RS_CURSOR_VIEWPORT_Y),
                ("CURSOR_VIEWPORT_WIDE_TAIL", RS_CURSOR_VIEWPORT_WIDE_TAIL),
                ("OVERSCAN", RS_OVERSCAN),
            ],
        );
        check("GhosttyRenderStateOption", &[("OVERSCAN", RS_OPTION_OVERSCAN)]);
        check(
            "GhosttyRenderStateCursorVisualStyle",
            &[
                ("BAR", CURSOR_BAR),
                ("BLOCK", CURSOR_BLOCK),
                ("UNDERLINE", CURSOR_UNDERLINE),
                ("BLOCK_HOLLOW", CURSOR_BLOCK_HOLLOW),
            ],
        );
        check("GhosttyRenderStateRowData", &[("CELLS", ROW_CELLS), ("VIEWPORT_Y", ROW_VIEWPORT_Y)]);
        check(
            "GhosttyRenderStateRowCellsData",
            &[
                ("RAW", CELLS_RAW),
                ("STYLE", CELLS_STYLE),
                ("GRAPHEMES_LEN", CELLS_GRAPHEMES_LEN),
                ("GRAPHEMES_BUF", CELLS_GRAPHEMES_BUF),
                ("BG_COLOR", CELLS_BG_COLOR),
                ("FG_COLOR", CELLS_FG_COLOR),
            ],
        );
        check("GhosttyCellData", &[("WIDE", CELL_WIDE), ("HAS_HYPERLINK", CELL_HAS_HYPERLINK)]);
        check(
            "GhosttyCellWide",
            &[
                ("NARROW", WIDE_NARROW),
                ("WIDE", WIDE_WIDE),
                ("SPACER_TAIL", WIDE_SPACER_TAIL),
                ("SPACER_HEAD", WIDE_SPACER_HEAD),
            ],
        );
        check(
            "GhosttyStyleColorTag",
            &[("NONE", STYLE_COLOR_NONE), ("PALETTE", STYLE_COLOR_PALETTE), ("RGB", STYLE_COLOR_RGB)],
        );
        check("GhosttyPointTag", &[("ACTIVE", POINT_ACTIVE), ("VIEWPORT", POINT_VIEWPORT), ("SCREEN", POINT_SCREEN)]);
        check("GhosttyRowData", &[("WRAP", ROW_WRAP)]);
    }

    /// The self-test: the checks above must fail on a wrong number, or a
    /// loosened helper would pass every ghostty bump in silence.
    #[test]
    #[should_panic(expected = "GhosttyStyle.bold")]
    fn a_moved_field_is_caught() {
        let m = manifest();
        field(object(&m, "GhosttyStyle"), "GhosttyStyle", "bold", offset_of!(Style, bold) + 1, 1);
    }
}
