//! The part of a terminal wrapper the prediction tests read,
//! over the same libghostty-vt build (`ghostty-sys`), with the same calls, so
//! the tests that moved here with the predictor run against exactly what they
//! ran against in the app.

#![allow(dead_code)]

use ghostty_sys::*;
use std::ffi::c_void;

const GRAPHEME_CLUSTER: GhosttyMode = 2027;

pub struct Vt {
    term: GhosttyTerminal,
    pub cols: u16,
    pub rows: u16,
}

impl Drop for Vt {
    fn drop(&mut self) {
        unsafe { ghostty_terminal_free(self.term) }
    }
}

impl Vt {
    pub fn new(cols: u16, rows: u16) -> Vt {
        unsafe {
            let mut term = std::ptr::null_mut();
            assert_eq!(ghostty_terminal_new(std::ptr::null(), &mut term, cols.max(1), rows.max(1)), GHOSTTY_SUCCESS);
            let cluster = GhosttyTerminalModeConfig { mode: GRAPHEME_CLUSTER, value: true };
            ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_MODE_DEFAULT, &cluster as *const _ as *const c_void);
            Vt { term, cols: cols.max(1), rows: rows.max(1) }
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        unsafe { ghostty_terminal_vt_write(self.term, bytes.as_ptr(), bytes.len()) };
    }

    fn get_bool(&self, data: GhosttyTerminalData) -> bool {
        let mut v = false;
        unsafe { ghostty_terminal_get(self.term, data, &mut v as *mut _ as *mut c_void) };
        v
    }

    pub fn kitty_keyboard_flags(&self) -> u8 {
        let mut flags = 0u8;
        unsafe { ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, &mut flags as *mut _ as *mut c_void) };
        flags
    }

    pub fn cursor_xy(&self) -> (u16, u16) {
        let (mut col, mut row) = (0u16, 0u16);
        unsafe {
            ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_CURSOR_X, &mut col as *mut _ as *mut c_void);
            ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_CURSOR_Y, &mut row as *mut _ as *mut c_void);
        }
        (col, row)
    }

    pub fn cursor_visible(&self) -> bool {
        self.get_bool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.get_bool(GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING)
    }

    pub fn alt_screen(&self) -> bool {
        let mut screen: GhosttyTerminalScreen = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        unsafe { ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &mut screen as *mut _ as *mut c_void) };
        screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    /// Synchronized output (mode 2026) is on: the program is half way through a frame.
    pub fn held(&self) -> bool {
        let mut cfg = GhosttyTerminalModeConfig { mode: 2026, value: false };
        // GHOSTTY_TERMINAL_DATA_MODE (ghostty-vt's DATA_MODE).
        unsafe { ghostty_terminal_get(self.term, 37 as GhosttyTerminalData, &mut cfg as *mut _ as *mut c_void) };
        cfg.value
    }

    pub fn at_ground(&self) -> bool {
        let mut consumed = 0;
        unsafe { ghostty_terminal_vt_write_until_ground(self.term, std::ptr::null(), 0, &mut consumed) == GHOSTTY_SUCCESS }
    }

    fn grid_ref(&self, tag: GhosttyPointTag, x: u16, y: u32) -> Option<GhosttyGridRef> {
        let mut r = GhosttyGridRef { size: std::mem::size_of::<GhosttyGridRef>(), ..Default::default() };
        let mut p = GhosttyPoint { tag, ..Default::default() };
        p.value.coordinate = GhosttyPointCoordinate { x, y };
        (unsafe { ghostty_terminal_grid_ref(self.term, p, &mut r) } == GHOSTTY_SUCCESS).then_some(r)
    }

    /// (faint, inverse) of an active-screen cell.
    pub fn style_flags(&self, col: u16, row: u16) -> Option<(bool, bool)> {
        let reference = self.grid_ref(GHOSTTY_POINT_TAG_ACTIVE, col, row.into())?;
        let mut style = GhosttyStyle { size: std::mem::size_of::<GhosttyStyle>(), ..Default::default() };
        (unsafe { ghostty_grid_ref_style(&reference, &mut style) } == GHOSTTY_SUCCESS).then_some((style.faint, style.inverse))
    }

    /// Where a program that hides the cursor draws its caret when the cursor is not on it:
    /// the inverse cell under the hidden cursor (Claude Code), else the one inverse cell on the
    /// screen (Ink's caret), as the app finds it. `None`: the cursor is visible, or no caret.
    pub fn drawn_caret(&self) -> Option<(u16, u16)> {
        if self.cursor_visible() {
            return None;
        }
        let (cx, cy) = self.cursor_xy();
        if self.style_flags(cx, cy).is_some_and(|(_, inverse)| inverse) {
            return Some((cx, cy));
        }
        let mut found = None;
        for row in 0..self.rows {
            for col in 0..self.cols {
                if self.style_flags(col, row).is_some_and(|(_, inverse)| inverse) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((col, row));
                }
            }
        }
        found
    }

    /// Every non-blank cell right of the cursor on its row is faint (and there is one).
    pub fn tail_faint(&self) -> bool {
        self.tail_faint_at(self.drawn_caret().unwrap_or(self.cursor_xy()))
    }

    pub fn tail_faint_at(&self, (col, row): (u16, u16)) -> bool {
        let cells: Vec<u16> = (col..self.cols).filter(|&c| self.prediction_char(c, row) != Some(' ')).collect();
        !cells.is_empty() && cells.iter().all(|&c| self.style_flags(c, row).is_some_and(|(faint, _)| faint))
    }

    /// A single visible, narrow character at an active-screen cell, or a blank.
    pub fn prediction_char(&self, col: u16, row: u16) -> Option<char> {
        let reference = self.grid_ref(GHOSTTY_POINT_TAG_ACTIVE, col, row.into())?;
        unsafe {
            let mut cell = GhosttyCell::default();
            let mut wide: GhosttyCellWide = GHOSTTY_CELL_WIDE_NARROW;
            let mut style = GhosttyStyle { size: std::mem::size_of::<GhosttyStyle>(), ..Default::default() };
            let mut codepoint = 0u32;
            let mut len = 0;
            if ghostty_grid_ref_cell(&reference, &mut cell) != GHOSTTY_SUCCESS
                || ghostty_cell_get(cell, GHOSTTY_CELL_DATA_WIDE, &mut wide as *mut _ as *mut c_void) != GHOSTTY_SUCCESS
                || wide != GHOSTTY_CELL_WIDE_NARROW
                || ghostty_grid_ref_style(&reference, &mut style) != GHOSTTY_SUCCESS
                || style.invisible
                || ghostty_grid_ref_graphemes(&reference, &mut codepoint, 1, &mut len) != GHOSTTY_SUCCESS
            {
                return None;
            }
            if len == 0 { Some(' ') } else { char::from_u32(codepoint) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check of `prediction_char`, kept with this copy.
    #[test]
    fn prediction_char_requires_a_visible_single_width_cell() {
        let mut vt = Vt::new(20, 4);
        vt.write("a\x1b[8mb\x1b[0m界e\u{301}".as_bytes());
        assert_eq!(vt.prediction_char(0, 0), Some('a'));
        assert_eq!(vt.prediction_char(1, 0), None, "concealed character");
        assert_eq!(vt.prediction_char(2, 0), None, "wide character");
        assert_eq!(vt.prediction_char(3, 0), None, "tail of wide character");
        assert_eq!(vt.prediction_char(4, 0), None, "combining sequence");
        assert_eq!(vt.prediction_char(5, 0), Some(' '));
    }
}
