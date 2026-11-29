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

/// A row without its trailing blanks; SGR sequences after them (a reset) stay.
fn trim_padding(row: &[u8]) -> Vec<u8> {
    let mut end = row.len();
    let mut tail = Vec::new();
    loop {
        if end > 0 && row[end - 1] == b' ' {
            end -= 1;
        } else if end > 0 && row[end - 1] == b'm'
            && let Some(start) = row[..end].iter().rposition(|&b| b == 0x1b)
            && row[start..end].starts_with(b"\x1b[")
            && row[start + 2..end - 1].iter().all(|b| b.is_ascii_digit() || *b == b';' || *b == b':')
        {
            tail.splice(0..0, row[start..end].iter().copied());
            end = start;
        } else {
            break;
        }
    }
    let mut out = row[..end].to_vec();
    out.extend(tail);
    out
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

    /// Whether any Kitty image is placed (on screen or in the scrollback): a
    /// rebuild could not carry it, so history waits while one is there.
    pub fn has_images(&self) -> bool {
        unsafe {
            let mut g: GhosttyKittyGraphics = std::ptr::null_mut();
            if ghostty_terminal_get(self.term, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &mut g as *mut _ as *mut c_void) != GHOSTTY_SUCCESS || g.is_null() {
                return false;
            }
            let mut it: GhosttyKittyGraphicsPlacementIterator = std::ptr::null_mut();
            if ghostty_kitty_graphics_placement_iterator_new(std::ptr::null(), &mut it) != GHOSTTY_SUCCESS {
                return false;
            }
            let any = ghostty_kitty_graphics_get(g, GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR, &mut it as *mut _ as *mut c_void) == GHOSTTY_SUCCESS
                && ghostty_kitty_graphics_placement_next(it);
            ghostty_kitty_graphics_placement_iterator_free(it);
            any
        }
    }

    /// A HISTORY chunk's rows as made at `cols` (one per screen row there,
    /// CRLF between, schema/README.md), each without the blanks that only
    /// pad it to that width: on a narrower screen those would wrap into rows
    /// of their own. Real text wider than the screen still wraps, as after a resize.
    pub fn history_chunk_rows(chunk: &[u8]) -> Vec<u8> {
        let rows: Vec<Vec<u8>> = chunk.split(|&b| b == b'\n').map(|row| {
            let row = row.strip_suffix(b"\r").unwrap_or(row);
            trim_padding(row)
        }).collect();
        rows.join(&b"\r\n"[..])
    }

    /// Selects from `start` to `end` (rows from the top of the history).
    fn set_selection(&mut self, start: CellPosition, end: CellPosition) {
        let (Some(a), Some(b)) = (self.grid_ref(GHOSTTY_POINT_TAG_SCREEN, start.col, start.row), self.grid_ref(GHOSTTY_POINT_TAG_SCREEN, end.col, end.row)) else { return };
        let selection = GhosttySelection { size: std::mem::size_of::<GhosttySelection>(), start: a, end: b, ..Default::default() };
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
        // The selection stays on its cells: they moved down by the rows put above.
        if let Some(sel) = self.selection_positions() {
            let added = vt.history_rows().saturating_sub(own);
            let shift = |p: CellPosition| CellPosition { row: p.row + added, col: p.col };
            vt.set_selection(shift(sel.start), shift(sel.end));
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

/// Where the program's output stream is between two writes: inside a UTF-8
/// character or an escape sequence (CSI, OSC, DCS, APC, ...), or at ground.
/// A terminal is rebuilt only at ground: a new parser would not know the
/// half of a sequence the old one held, and the rest would be misread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Boundary {
    #[default]
    Ground,
    /// UTF-8 continuation bytes still owed.
    Utf8(u8),
    Esc,
    /// ESC and intermediates (0x20-0x2F), waiting for the final byte.
    EscIntermediate,
    Csi,
    /// OSC, DCS, SOS, PM or APC: until BEL or ST.
    String,
    /// ESC inside a string: `\` ends it.
    StringEsc,
}

impl Boundary {
    pub fn at_ground(self) -> bool {
        self == Boundary::Ground
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            *self = self.step(b);
        }
    }

    fn step(self, b: u8) -> Boundary {
        use Boundary::*;
        // CAN and SUB end any sequence.
        if matches!(b, 0x18 | 0x1a) && !matches!(self, String | StringEsc) {
            return Ground;
        }
        match self {
            Ground | Utf8(_) => {
                if let Utf8(n) = self
                    && (0x80..0xc0).contains(&b)
                {
                    return if n > 1 { Utf8(n - 1) } else { Ground };
                }
                match b {
                    0x1b => Esc,
                    0xc2..=0xdf => Utf8(1),
                    0xe0..=0xef => Utf8(2),
                    0xf0..=0xf4 => Utf8(3),
                    _ => Ground,
                }
            }
            Esc => match b {
                b'[' => Csi,
                b']' | b'P' | b'X' | b'^' | b'_' => String,
                0x1b => Esc,
                0x20..=0x2f => EscIntermediate,
                _ => Ground,
            },
            EscIntermediate => match b {
                0x20..=0x2f => EscIntermediate,
                0x1b => Esc,
                _ => Ground,
            },
            Csi => match b {
                0x40..=0x7e => Ground,
                0x1b => Esc,
                _ => Csi,
            },
            String => match b {
                0x07 => Ground,
                0x1b => StringEsc,
                _ => String,
            },
            StringEsc => match b {
                b'\\' => Ground,
                // Anything else ends the string and starts a new sequence.
                _ => Esc.step(b),
            },
        }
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
    fn the_output_boundary_knows_a_half_character_or_sequence() {
        let at = |chunks: &[&[u8]]| {
            let mut b = Boundary::default();
            for c in chunks {
                b.feed(c);
            }
            b
        };
        assert!(at(&[b"plain text\r\n"]).at_ground());
        assert_eq!(at(&[b"caf\xc3"]), Boundary::Utf8(1), "half of \u{e9}");
        assert!(at(&[b"caf\xc3", b"\xa9"]).at_ground());
        assert_eq!(at(&[b"\xf0\x9f"]), Boundary::Utf8(2));
        assert_eq!(at(&[b"\x1b[3"]), Boundary::Csi);
        assert!(at(&[b"\x1b[3", b"1m"]).at_ground());
        assert_eq!(at(&[b"\x1b]2;title"]), Boundary::String);
        assert!(at(&[b"\x1b]2;title\x07"]).at_ground());
        assert_eq!(at(&[b"\x1b_Ga=T;AAAA\x1b"]), Boundary::StringEsc, "an APC (Kitty image) cut before ST");
        assert!(at(&[b"\x1b_Ga=T;AAAA\x1b", b"\\"]).at_ground());
        assert_eq!(at(&[b"\x1b(", ]), Boundary::EscIntermediate);
        assert!(at(&[b"\x1b(B"]).at_ground());
        assert!(at(&[b"\x1b[12\x18"]).at_ground(), "CAN ends it");
        assert_eq!(at(&[b"\x1b]0;x\x1b["]), Boundary::Csi, "ESC in a string starts a new sequence");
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

    /// A chunk made 10 wide on a 6-wide screen: its trailing blanks are not
    /// text, so they don't wrap into an extra row.
    #[test]
    fn a_chunk_is_read_at_the_width_it_was_made() {
        assert_eq!(trim_padding(b"abc  \x1b[0m  \x1b[0m"), b"abc\x1b[0m\x1b[0m");
        assert_eq!(trim_padding(b"\x1b[31m  "), b"\x1b[31m");
        assert_eq!(trim_padding(b" a b "), b" a b");
        let chunk = b"\x1b[0mabc       \r\ndefghijklm\x1b[0m";
        let rows = Vt::history_chunk_rows(chunk);
        let mut vt = Vt::new(6, 3);
        vt.write(b"$ ");
        let built = vt.with_history_above(&rows).unwrap();
        // "abc" takes one row; "defghijklm" is real text 10 wide and wraps on
        // a 6-wide screen, as after a resize: three rows in all.
        assert_eq!(built.history_rows(), 3);
        let raw = vt.with_history_above(chunk).unwrap();
        assert_eq!(raw.history_rows(), 4, "untrimmed, the blanks wrap into a row of their own");
    }
}
