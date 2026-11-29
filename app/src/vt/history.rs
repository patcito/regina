//! Deferred history (core `deferred_history`): the screen is shown first and
//! the scrollback arrives afterwards, newest chunk first. Ghostty can't insert
//! rows above its scrollback, so a terminal takes older rows by being rebuilt:
//! a new one gets those rows, then this one's own scrollback and screen with
//! its modes, cursor and title, as the core paints a fresh viewer.

use super::*;

/// The pen reset, then the rows pushed up into the scrollback and the screen cleared.
fn push_into_scrollback(out: &mut Vec<u8>, rows: u16) {
    out.extend(b"\x1b[0m\r\n");
    // With the CRLF, `rows` line feeds: every row written so far goes up, none blank.
    out.extend(b"\n".repeat(rows.saturating_sub(1) as usize));
    out.extend(b"\x1b[H\x1b[2J");
}

/// Sequences that belong to the old screen's viewer, not to a repaint.
fn strip(haystack: &[u8], needles: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if let Some(needle) = needles.iter().find(|needle| haystack[i..].starts_with(needle)) {
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

impl Vt {
    /// The title as the program last set it.
    fn title_now(&self) -> String {
        let mut s = GhosttyString::default();
        unsafe { ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_TITLE, &mut s as *mut _ as *mut c_void) };
        if s.ptr.is_null() {
            return String::new();
        }
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s.ptr, s.len) }).into_owned()
    }

    /// Whether the live parser has an unfinished UTF-8 character or escape sequence.
    pub fn at_ground(&self) -> bool {
        let mut consumed = 0;
        unsafe { ghostty_terminal_vt_write_until_ground(self.term, std::ptr::null(), 0, &mut consumed) == GHOSTTY_SUCCESS }
    }

    /// A rebuild cannot carry Kitty images, including an image uploaded for later placement.
    pub fn has_images(&self) -> bool {
        unsafe {
            let mut graphics: GhosttyKittyGraphics = std::ptr::null_mut();
            if ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, (&raw mut graphics).cast()) != GHOSTTY_SUCCESS
                || graphics.is_null()
            {
                return false;
            }
            let mut generation = 0u64;
            if ghostty_kitty_graphics_get(graphics, GHOSTTY_KITTY_GRAPHICS_DATA_GENERATION, (&raw mut generation).cast()) != GHOSTTY_SUCCESS
                || generation == 0
            {
                return false;
            }
            let mut usage = GhosttyTerminalMemoryUsage { size: std::mem::size_of::<GhosttyTerminalMemoryUsage>(), ..Default::default() };
            ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_MEMORY_USAGE, (&raw mut usage).cast()) != GHOSTTY_SUCCESS
                || usage.primary_image_bytes != 0 || usage.alternate_image_bytes != 0
        }
    }

    /// Decode a chunk at its advertised width before reflowing it for a resized
    /// viewer. At the same width the wire VT is ready to replay as-is.
    pub fn history_chunk_rows(mut chunk: Vec<u8>, lines: u32, cols: u16, target_cols: u16) -> Vec<u8> {
        // Ghostty omits trailing empty rows when formatting. The frame's row
        // count is authoritative, including those rows.
        let encoded = chunk.windows(2).filter(|pair| *pair == b"\r\n").count() as u32 + 1;
        // Bound scratch geometry independently of the sender's chunking policy.
        if lines == 0 || lines > 4096 || cols == 0 || target_cols == 0
            || lines * u32::from(cols.max(target_cols)) > 1 << 20 || encoded > lines
        {
            return Vec::new();
        }
        for _ in encoded..lines {
            chunk.extend(b"\r\n");
        }
        if cols == target_cols {
            return chunk;
        }

        // Leave a marker row after the chunk so that reflow can move it and
        // report the end of the chunk, even when the final lines are blank.
        let rows = lines as u16 + 1;
        let mut scratch = Vt::new(cols, rows);
        scratch.allow_clipboard_write(false);
        scratch.write(&chunk);
        scratch.write(format!("\x1b[{rows};1H*").as_bytes());
        scratch.resize(target_cols, rows, 1, 1);
        let end = scratch.cursor_position().row;
        if end == 0 {
            return Vec::new();
        }
        let Some(sel) = scratch.range(GHOSTTY_POINT_TAG_SCREEN, (0, 0), (target_cols - 1, end - 1)) else {
            return Vec::new();
        };
        let mut vt = scratch.format_range(Some(&sel), false);
        let encoded = vt.windows(2).filter(|pair| *pair == b"\r\n").count() as u32 + 1;
        for _ in encoded..end {
            vt.extend(b"\r\n");
        }
        vt.extend(b"\x1b[0m");
        vt
    }

    /// Selects from `start` to `end` (rows from the top of the history).
    fn set_selection(&mut self, start: CellPosition, end: CellPosition, rectangle: bool) {
        let (Some(a), Some(b)) = (self.grid_ref(GHOSTTY_POINT_TAG_SCREEN, start.col, start.row), self.grid_ref(GHOSTTY_POINT_TAG_SCREEN, end.col, end.row)) else { return };
        let selection = GhosttySelection { size: std::mem::size_of::<GhosttySelection>(), start: a, end: b, rectangle };
        unsafe { ghostty_terminal_set(self.term, GHOSTTY_TERMINAL_OPT_SELECTION, &selection as *const _ as *const c_void) };
    }

    /// Scrollback rows above the screen.
    pub fn history_rows(&self) -> u32 {
        let sb = self.scrollbar();
        sb.total.saturating_sub(self.rows as u64) as u32
    }

    fn format_range(&self, selection: Option<&GhosttySelection>, extras: bool) -> Vec<u8> {
        let screen = GhosttyFormatterScreenExtra {
            size: std::mem::size_of::<GhosttyFormatterScreenExtra>(),
            cursor: extras,
            style: extras,
            hyperlink: extras,
            protection: extras,
            kitty_keyboard: extras,
            charsets: extras,
        };
        let opts = GhosttyFormatterTerminalOptions {
            size: std::mem::size_of::<GhosttyFormatterTerminalOptions>(),
            emit: GHOSTTY_FORMATTER_FORMAT_VT,
            unwrap: false,
            trim: false,
            extra: GhosttyFormatterTerminalExtra {
                size: std::mem::size_of::<GhosttyFormatterTerminalExtra>(),
                // The palette is the viewer's theme, not the program's.
                palette: false,
                modes: extras,
                scrolling_region: extras,
                tabstops: extras,
                pwd: extras,
                keyboard: extras,
                screen,
            },
            selection: selection.map_or(std::ptr::null(), |s| s as *const _),
        };
        unsafe {
            let mut f = std::ptr::null_mut();
            if ghostty_formatter_terminal_new(std::ptr::null(), &mut f, self.term, opts) != GHOSTTY_SUCCESS {
                return Vec::new();
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0usize;
            let rc = ghostty_formatter_format_alloc(f, std::ptr::null(), &mut ptr, &mut len);
            ghostty_formatter_free(f);
            if rc != GHOSTTY_SUCCESS || ptr.is_null() {
                return Vec::new();
            }
            let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
            ghostty_free(std::ptr::null(), ptr, len);
            bytes
        }
    }

    fn range(&self, tag: GhosttyPointTag, from: (u16, u32), to: (u16, u32)) -> Option<GhosttySelection> {
        Some(GhosttySelection {
            size: std::mem::size_of::<GhosttySelection>(),
            start: self.grid_ref(tag, from.0, from.1)?,
            end: self.grid_ref(tag, to.0, to.1)?,
            rectangle: false,
        })
    }

    /// This terminal with `older` (VT rows, oldest first, from the core's
    /// HISTORY frames) above its own scrollback: a new terminal of the same
    /// size, theme and cell, with the same screen, modes, cursor and title.
    /// None on the alternate screen (its scrollback is hidden until the
    /// program leaves it: apply the rows then). The selection stays on its cells
    /// and the view keeps its distance from the bottom. Kitty images and a
    /// search are not carried: callers wait while images are placed
    /// (`has_images`) and restart the search.
    pub fn with_history_above(&self, older: &[u8]) -> Option<Vt> {
        if self.alt_screen() {
            return None;
        }
        let (cols, rows) = (self.cols, self.rows);
        let last = (cols.saturating_sub(1), rows.saturating_sub(1) as u32);
        let mut out = Vec::new();
        out.extend(b"\x1b[0m");
        out.extend(older);
        let own = self.history_rows();
        if own > 0
            && let Some(sel) = self.range(GHOSTTY_POINT_TAG_HISTORY, (0, 0), (last.0, own - 1))
        {
            out.extend(b"\x1b[0m\r\n");
            out.extend(self.format_range(Some(&sel), false));
            while out.ends_with(b"\r\n") {
                out.truncate(out.len() - 2);
            }
        }
        push_into_scrollback(&mut out, rows);
        if let Some(sel) = self.range(GHOSTTY_POINT_TAG_ACTIVE, (0, 0), last) {
            let screen = self.format_range(Some(&sel), true);
            // Synchronized output belongs to the old viewer and would freeze this one.
            out.extend(strip(&screen, &[b"\x1b[?2026h", b"\x1b[?47h", b"\x1b[?1047h", b"\x1b[?1049h"]));
        }
        let mut vt = Vt::new(cols, rows);
        vt.set_theme(self.theme.clone());
        vt.resize(cols, rows, self.shared.size.cell_width, self.shared.size.cell_height);
        vt.shared.clipboard_write = false;
        vt.write(&out);
        vt.shared.clipboard_write = self.shared.clipboard_write;
        // The repaint asked nothing of the program: drop what it would answer.
        vt.shared.replies.clear();
        vt.shared.title_changed = false;
        let title = self.title_now();
        if !title.is_empty() {
            vt.write(format!("\x1b]2;{title}\x1b\\").as_bytes());
            vt.shared.title_changed = false;
        }
        vt.win32 = self.win32.clone();
        vt.shared.title_changed = self.shared.title_changed;
        // The selection stays on its cells: they moved down by the rows put above.
        if let Some(sel) = self.selection_positions() {
            let added = vt.history_rows().saturating_sub(own);
            let shift = |p: CellPosition| CellPosition { row: p.row + added, col: p.col };
            vt.set_selection(shift(sel.start), shift(sel.end), self.selection().is_some_and(|s| s.rectangle));
        }
        // Keep the reader where they were, counted from the bottom.
        let sb = self.scrollbar();
        let from_bottom = sb.total.saturating_sub(sb.offset + sb.len);
        if from_bottom > 0 {
            let total = vt.scrollbar().total;
            vt.scroll_to_row(total.saturating_sub(from_bottom + vt.rows as u64) as usize);
        }
        Some(vt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row, scrollback and screen, as text; blank rows at the end left out.
    fn rows(vt: &mut Vt) -> Vec<String> {
        vt.select_all();
        let text = vt.selection_text().unwrap_or_default();
        vt.clear_selection();
        let mut lines: Vec<String> = text.lines().map(|l| l.trim_end().to_owned()).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    #[test]
    fn older_rows_go_above_the_scrollback_and_the_screen_stays() {
        let mut vt = Vt::new(20, 3);
        // Screen at READY, then two rows of live output scroll the first two up.
        vt.write(b"\x1b[31mscreen1\x1b[0m\r\nscreen2\r\nscreen3\r\nlive1\r\nlive2");
        vt.write(b"\x1b[?2004h\x1b]2;my title\x1b\\");
        let _ = vt.take_title();
        let older = b"\x1b[0mold1\r\nold2\x1b[0m";
        let mut built = vt.with_history_above(older).unwrap();
        let lines = rows(&mut built);
        assert_eq!(lines, ["old1", "old2", "screen1", "screen2", "screen3", "live1", "live2"], "{lines:?}");
        assert_eq!(built.history_rows(), 4);
        assert!(built.paste_bytes("x").starts_with(b"\x1b[200~"), "modes carried over");
        assert_eq!(built.title_now(), "my title");
        assert_eq!(built.take_title(), None, "no title change to report");
        // Twice: the next chunk goes above the first.
        let mut again = built.with_history_above(b"older0").unwrap();
        assert_eq!(rows(&mut again)[..3], ["older0", "old1", "old2"]);
    }

    #[test]
    fn the_cursor_and_the_view_keep_their_place() {
        let mut vt = Vt::new(20, 4);
        for i in 0..10 {
            vt.write(format!("line{i}\r\n").as_bytes());
        }
        vt.write(b"prompt$ ab\x1b[2D");
        vt.scroll_viewport(-3);
        let before = vt.scrollbar();
        let built = vt.with_history_above(b"a\r\nb\r\nc").unwrap();
        let after = built.scrollbar();
        assert_eq!(after.total, before.total + 3);
        assert_eq!(after.total - after.offset - after.len, before.total - before.offset - before.len, "same distance from the bottom");
        let (was, now) = (vt.cursor_position(), built.cursor_position());
        assert_eq!((now.row, now.col), (was.row + 3, was.col), "the cursor stays on its cell, three rows further down the history");
    }

    #[test]
    fn the_alternate_screen_waits() {
        let mut vt = Vt::new(20, 4);
        vt.write(b"shell\r\n\x1b[?1049hvim");
        assert!(vt.with_history_above(b"old").is_none());
        vt.write(b"\x1b[?1049l");
        assert!(vt.with_history_above(b"old").is_some());
    }

    #[test]
    fn ghostty_is_the_authority_on_split_control_strings() {
        let mut vt = Vt::new(20, 3);
        vt.write(b"caf\xc3");
        assert!(!vt.at_ground());
        vt.write(b"\xa9");
        assert!(vt.at_ground());
        // BEL completes OSC, but is data in a DCS string.
        vt.write(b"\x1bPq\x07");
        assert!(!vt.at_ground());
        vt.write(b"\x1b\\");
        assert!(vt.at_ground());
    }

    #[test]
    fn the_selection_stays_on_its_cells() {
        let mut vt = Vt::new(20, 3);
        vt.write(b"one\r\ntwo\r\nthree\r\nfour");
        vt.select_at(Some(CellPosition { row: 1, col: 0 }), "line").unwrap();
        let before = vt.selection_text();
        assert_eq!(before.as_deref().map(str::trim_end), Some("two"));
        let built = vt.with_history_above(b"a\r\nb").unwrap();
        assert_eq!(built.selection_text(), before, "the same text is selected, two rows lower");
        let sel = built.selection_positions().unwrap();
        assert_eq!(sel.start.row, 3);
    }

    #[test]
    fn history_reflows_at_the_viewer_width_without_losing_styled_spaces_or_blank_rows() {
        let chunk = b"\x1b[0mabc\r\n\x1b[41mdefghij   \x1b[0m".to_vec();
        assert_eq!(Vt::history_chunk_rows(chunk.clone(), 2, 10, 10), chunk);
        let older = Vt::history_chunk_rows(chunk, 3, 10, 6);
        let mut vt = Vt::new(6, 3);
        vt.write(b"$ ");
        let mut built = vt.with_history_above(&older).unwrap();
        assert_eq!(built.history_rows(), 4);
        assert_eq!(rows(&mut built), ["abc", "defghi", "j", "", "$"]);
        let red = built.grid_ref(GHOSTTY_POINT_TAG_SCREEN, 1, 2).unwrap();
        let mut style = GhosttyStyle { size: std::mem::size_of::<GhosttyStyle>(), ..Default::default() };
        assert_eq!(unsafe { ghostty_grid_ref_style(&red, &mut style) }, GHOSTTY_SUCCESS);
        assert_ne!(style.bg_color.tag, GHOSTTY_STYLE_COLOR_NONE, "a colored space still has its background");
    }
}
