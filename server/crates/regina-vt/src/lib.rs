//! The emulator every terminal keeps from its first byte (one mode, COMPAT
//! W5/T7 and ARCH 4.3): libghostty-vt through the raw bindings of
//! shared/ghostty-sys, plus the bookkeeping around it the core needs (which
//! queries it answered, win32-input-mode, OSC 7577).

pub mod html;
pub mod scan;
mod vt;

use ghostty_sys as g;
use vt::Vt;
pub use vt::{Anchor, StatusReport};

/// The Ghostty version programs see as TERM_PROGRAM_VERSION.
pub const GHOSTTY_VERSION: &str = env!("GHOSTTY_VERSION");

/// Display facts a viewer tells (FACTS), or the defaults.
pub const DEFAULT_FG: [u8; 3] = [0xff, 0xff, 0xff];
pub const DEFAULT_BG: [u8; 3] = [0x28, 0x2c, 0x34];
pub const DEFAULT_CELL: (u32, u32) = (10, 20);

/// The answer to `OSC 7501 ; ?` (without its terminator).
const STATUS_QUERY_ANSWER: &[u8] = b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

/// Turns off what a previous program may have left on in a viewer, before a paint.
const PAINT_RESET: &[u8] = b"\x1b[!p\x1b[?2026l\x1b[?9l\x1b[?1000l\x1b[?1001l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\x1b[?2004l\x1b[?1l\x1b[?66l\x1b[?2031l\x1b[?2048l\x1b[=0;1u\x1b[?1049l\x1b[?1047l\x1b[?47l\x1b[0m\x1b[H\x1b[2J";

/// GhosttyMouseAction values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// One mouse event for `encode_mouse`.
#[derive(Clone, Copy, Debug)]
pub struct Mouse {
    pub action: MouseAction,
    /// Left 1, right 2, middle 3, wheel up 4, down 5, left 6, right 7; None for plain motion.
    pub button: Option<i32>,
    /// Shift 1, ctrl 2, alt 4.
    pub mods: u16,
    /// A button is held (motion is then a drag).
    pub pressed: bool,
}

/// What feeding a piece of output produced.
#[derive(Default)]
pub struct Fed {
    /// The bytes viewers get (answered queries removed).
    pub view: Vec<u8>,
    /// Replies for the program, to write to its PTY first.
    pub answers: Vec<u8>,
    pub statuses: Vec<StatusReport>,
    pub title_changed: bool,
    /// OSC 7577 bodies (resume records), unverified.
    pub resume: Vec<Vec<u8>>,
    /// Agent signal OSC bodies (9, 99, 133, 777, 21337), unparsed (`scan::AGENT_OSCS`;
    /// 133 also while agent signals are off).
    pub agent: Vec<Vec<u8>>,
}

pub struct Screen {
    vt: Vt,
    scan: scan::Scanner,
    win32: bool,
    scrollback: usize,
    colors: [Option<[u8; 3]>; 3],
}

impl Screen {
    pub fn new(cols: u16, rows: u16, scrollback: usize, identity: &str) -> Screen {
        let mut vt = Vt::new(cols.max(1), rows.max(1), scrollback, identity);
        vt.set_colors(Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG));
        vt.hooks.cell = DEFAULT_CELL;
        let mut s = Screen { vt, scan: scan::Scanner::default(), win32: false, scrollback, colors: [Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG)] };
        let (c, r) = s.vt.size();
        s.vt.resize(c, r);
        let _ = s.vt.take_responses();
        s
    }

    /// Restores a snapshot (`screens/<a>.snap`); None if it does not decode.
    pub fn restore(bytes: &[u8], scrollback: usize, identity: &str) -> Option<Screen> {
        let t = Vt::decode(bytes)?;
        let mut vt = Vt::adopt(t, scrollback, identity);
        vt.set_colors(Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG));
        vt.hooks.cell = DEFAULT_CELL;
        let (c, r) = vt.size();
        vt.resize(c, r);
        let _ = vt.take_responses();
        Some(Screen { vt, scan: scan::Scanner::default(), win32: false, scrollback, colors: [Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG)] })
    }

    pub fn snapshot(&self) -> Option<Vec<u8>> {
        self.vt.snapshot()
    }

    /// Feeds program output.
    pub fn feed(&mut self, bytes: &[u8]) -> Fed {
        let mut fed = Fed::default();
        let mut seen = scan::Seen::default();
        let pieces = self.scan.feed(bytes, &mut seen);
        for p in pieces {
            match p {
                scan::Piece::Plain(b) => {
                    self.vt.write(&b);
                    if fed.view.is_empty() {
                        fed.view = b;
                    } else {
                        fed.view.extend_from_slice(&b);
                    }
                }
                scan::Piece::Query(q) => {
                    if let Some(term) = q.strip_prefix(b"\x1b]7501;?") {
                        // Program status capabilities: answered here, with the query's terminator.
                        self.vt.hooks.responses.extend_from_slice(STATUS_QUERY_ANSWER);
                        self.vt.hooks.responses.extend_from_slice(term);
                        continue;
                    }
                    let before = self.vt.hooks.responses.len();
                    self.vt.write(&q);
                    if self.vt.hooks.responses.len() == before {
                        // Not one the emulator answers: a viewer may.
                        fed.view.extend_from_slice(&q);
                    }
                }
                scan::Piece::Kitty(k) => {
                    let before = self.vt.hooks.responses.len();
                    self.vt.write(&k);
                    self.vt.hooks.responses.truncate(before);
                    fed.view.extend_from_slice(&k);
                }
            }
        }
        if let Some(w) = seen.win32 {
            self.win32 = w;
        }
        fed.answers = self.vt.take_responses();
        fed.statuses = std::mem::take(&mut self.vt.hooks.statuses);
        fed.title_changed = std::mem::take(&mut self.vt.hooks.title_changed);
        fed.resume = std::mem::take(&mut self.scan.resume);
        if !self.scan.agent.is_empty() {
            fed.agent = std::mem::take(&mut self.scan.agent);
        }
        fed
    }

    pub fn agent_signals(&self) -> bool {
        self.scan.agent_signals
    }

    /// Whether the agent signals are collected (config `agent_signals`).
    pub fn set_agent_signals(&mut self, on: bool) {
        self.scan.agent_signals = on;
        if !on {
            self.scan.agent.clear();
        }
    }

    /// Replies the emulator queued on its own (mode 2031 colour reports).
    pub fn take_answers(&mut self) -> Vec<u8> {
        self.vt.take_responses()
    }

    /// A viewer's display facts (from the size owner). `None` keeps what was known.
    pub fn set_display(&mut self, fg: Option<[u8; 3]>, bg: Option<[u8; 3]>, cursor: Option<[u8; 3]>, cell: Option<(u32, u32)>) {
        let changed = [fg, bg, cursor].iter().zip(self.colors.iter()).any(|(n, o)| n.is_some() && n != o);
        self.vt.set_colors(fg, bg, cursor);
        for (slot, n) in self.colors.iter_mut().zip([fg, bg, cursor]) {
            if n.is_some() {
                *slot = n;
            }
        }
        if let Some(c) = cell
            && c.0 > 0
            && c.1 > 0
            && c != self.vt.hooks.cell
        {
            self.vt.hooks.cell = c;
            let (cols, rows) = self.vt.size();
            self.vt.resize(cols, rows);
        }
        if changed && self.vt.mode(2031, false) {
            let r: &[u8] = if vt::dark(self.vt.hooks.bg) { b"\x1b[?997;1n" } else { b"\x1b[?997;2n" };
            self.vt.hooks.responses.extend_from_slice(r);
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 && (cols, rows) != self.vt.size() {
            self.vt.resize(cols, rows);
        }
    }

    pub fn size(&self) -> (u16, u16) {
        self.vt.size()
    }

    /// The first paint (W5): CAN, a reset, up to `history` scrollback lines
    /// (main screen only), the screen with its modes, cursor and title,
    /// win32-input-mode, and `extra` (status reports).
    pub fn paint(&self, history: usize, extra: &[u8]) -> Vec<u8> {
        let (_, rows) = self.vt.size();
        let mut p = Vec::with_capacity(4096);
        p.push(0x18);
        p.extend_from_slice(PAINT_RESET);
        if history > 0 && !self.vt.alt_screen() {
            let total = self.vt.scrollback_rows();
            let n = (history as u32).min(total);
            if n > 0 {
                p.extend_from_slice(&self.history_vt(total - n, total));
                // Push them off the visible area into the viewer's scrollback.
                for _ in 0..rows {
                    p.extend_from_slice(b"\r\n");
                }
                p.extend_from_slice(b"\x1b[0m\x1b[H");
            }
        }
        p.extend_from_slice(&self.screen_vt());
        let title = self.vt.title();
        if !title.is_empty() {
            p.extend_from_slice(b"\x1b]2;");
            p.extend_from_slice(title.as_bytes());
            p.extend_from_slice(b"\x1b\\");
        }
        p.extend_from_slice(if self.win32 { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
        p.extend_from_slice(extra);
        p
    }

    /// The active area with its modes and cursor, from the top-left corner.
    fn screen_vt(&self) -> Vec<u8> {
        let (_, rows) = self.vt.size();
        let sel = self.vt.rows_selection(g::GHOSTTY_POINT_TAG_ACTIVE, 0, u32::from(rows.saturating_sub(1)));
        let mut out = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_VT, false, false, true, sel.as_ref());
        if !self.vt.cursor_visible() {
            out.extend_from_slice(b"\x1b[?25l");
        }
        out
    }

    /// Scrollback rows of the main screen (of the hidden primary while a
    /// full-screen program runs).
    pub fn history_lines(&self) -> u32 {
        if self.vt.alt_screen() {
            return self.primary().map(|p| p.vt.scrollback_rows()).unwrap_or(0);
        }
        self.vt.scrollback_rows()
    }

    /// The main screen on its own: a copy with the alternate screen left.
    fn primary(&self) -> Option<Screen> {
        let snap = self.vt.snapshot()?;
        let mut copy = Screen::restore(&snap, self.scrollback, "")?;
        copy.vt.write(b"\x1b[?1049l\x1b[?1047l\x1b[?47l");
        Some(copy)
    }

    /// Scrollback rows `from..to` (0 is the oldest), oldest first, one row per
    /// line: CRLF between rows, none after the last, the pen reset at both ends.
    pub fn history_vt(&self, from: u32, to: u32) -> Vec<u8> {
        if self.vt.alt_screen() {
            return self.primary().map(|p| p.history_vt(from, to)).unwrap_or_default();
        }
        let mut out = b"\x1b[0m".to_vec();
        if from >= to {
            out.extend_from_slice(b"\x1b[0m");
            return out;
        }
        let Some(sel) = self.vt.rows_selection(g::GHOSTTY_POINT_TAG_HISTORY, from, to - 1) else {
            out.extend_from_slice(b"\x1b[0m");
            return out;
        };
        let body = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_VT, false, true, false, Some(&sel));
        let body = crlf(&body);
        let body = body.strip_suffix(b"\r\n").unwrap_or(&body);
        out.extend_from_slice(body);
        out.extend_from_slice(b"\x1b[0m");
        out
    }

    pub fn anchor(&self, row: u32) -> Option<Anchor> {
        self.vt.track_history_row(row).map(Anchor)
    }

    pub fn title(&self) -> String {
        self.vt.title()
    }

    pub fn alt_screen(&self) -> bool {
        self.vt.alt_screen()
    }

    /// A DEC private mode (e.g. 1004 focus reporting).
    pub fn dec_mode(&self, mode: u16) -> bool {
        self.vt.mode(mode, false)
    }

    pub fn kitty_flags(&self) -> u8 {
        self.vt.kitty_flags()
    }

    pub fn mouse_tracking(&self) -> bool {
        self.vt.mouse_tracking()
    }

    /// The program's mouse tracking mode (`x10`, `normal`, `button`, `any`;
    /// None when off) and report format (`x10`, `utf8`, `sgr`, `urxvt`, `sgr_pixels`).
    pub fn mouse_mode(&self) -> (Option<&'static str>, &'static str) {
        let m = |n| self.vt.mode(n, false);
        let mode = if m(1003) {
            Some("any")
        } else if m(1002) {
            Some("button")
        } else if m(1000) {
            Some("normal")
        } else if m(9) {
            Some("x10")
        } else {
            None
        };
        let format = if m(1016) {
            "sgr_pixels"
        } else if m(1006) {
            "sgr"
        } else if m(1015) {
            "urxvt"
        } else if m(1005) {
            "utf8"
        } else {
            "x10"
        };
        (mode, format)
    }

    /// A mouse event at cell (`col`, `row`), encoded the way the program asked;
    /// empty when its mode does not report this event (or it asked for none).
    pub fn encode_mouse(&self, m: Mouse, col: u16, row: u16) -> Vec<u8> {
        let action = match m.action {
            MouseAction::Press => g::GHOSTTY_MOUSE_ACTION_PRESS,
            MouseAction::Release => g::GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseAction::Motion => g::GHOSTTY_MOUSE_ACTION_MOTION,
        };
        self.vt.encode_mouse(action, m.button, m.mods, m.pressed, col, row)
    }

    pub fn win32(&self) -> bool {
        self.win32
    }

    /// Screen and scrollback as text lines (soft wraps joined), trimmed at the end.
    pub fn text_lines(&self) -> Vec<String> {
        let b = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_PLAIN, true, true, false, None);
        let s = String::from_utf8_lossy(&b);
        let s = s.strip_suffix('\n').unwrap_or(&s);
        s.split('\n').map(|l| l.trim_end_matches(['\r', ' ']).to_string()).collect()
    }

    /// The last `history` scrollback rows and the visible rows as plain text
    /// lines (soft wraps joined, trailing blanks trimmed), oldest first. A
    /// full-screen program's screen alone (its primary's history is not what
    /// it shows). Cheaper than [`Screen::text_lines`] on a long history: only
    /// the rows asked for are formatted (the Telegram bridge's screen text).
    pub fn tail_text(&self, history: u32) -> Vec<String> {
        let plain = |b: Vec<u8>, out: &mut Vec<String>| {
            let s = String::from_utf8_lossy(&b);
            let s = s.strip_suffix('\n').unwrap_or(&s);
            out.extend(s.split('\n').map(|l| l.trim_end_matches(['\r', ' ']).to_string()));
        };
        let mut out = Vec::new();
        if !self.vt.alt_screen() && history > 0 {
            let n = self.vt.scrollback_rows();
            if n > 0
                && let Some(sel) = self.vt.rows_selection(g::GHOSTTY_POINT_TAG_HISTORY, n.saturating_sub(history), n - 1)
            {
                plain(self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_PLAIN, true, true, false, Some(&sel)), &mut out);
            }
        }
        let rows = u32::from(self.vt.size().1);
        if rows > 0
            && let Some(sel) = self.vt.rows_selection(g::GHOSTTY_POINT_TAG_ACTIVE, 0, rows - 1)
        {
            plain(self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_PLAIN, true, true, false, Some(&sel)), &mut out);
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }

    /// The same lines with SGR styling: each starts `\x1b[0m` and carries
    /// its own styles (never into the next line).
    pub fn styled_lines(&self) -> Vec<String> {
        let b = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_VT, true, true, false, None);
        let s = String::from_utf8_lossy(&b).into_owned();
        let s = s.strip_suffix('\n').unwrap_or(&s);
        let mut out = Vec::new();
        let mut pen: Vec<String> = Vec::new();
        for line in s.split('\n') {
            let line = line.trim_end_matches('\r');
            let mut l = String::from("\x1b[0m");
            for p in &pen {
                l.push_str(p);
            }
            // Follow the SGR state through the line.
            let mut rest = line;
            while let Some(i) = rest.find("\x1b[") {
                let tail = &rest[i + 2..];
                if let Some(end) = tail.find(|c: char| c.is_ascii_alphabetic() || c == '~') {
                    if tail.as_bytes()[end] == b'm' {
                        let params = &tail[..end];
                        if params.is_empty() || params == "0" {
                            pen.clear();
                        } else {
                            pen.push(format!("\x1b[{params}m"));
                        }
                    }
                    rest = &tail[end + 1..];
                } else {
                    break;
                }
            }
            l.push_str(line);
            if !pen.is_empty() {
                l.push_str("\x1b[0m");
            }
            out.push(l);
        }
        out
    }

    /// The visible rows only, each padded to the screen width.
    pub fn screen_rows(&self) -> Vec<String> {
        let (cols, rows) = self.vt.size();
        let sel = self.vt.rows_selection(g::GHOSTTY_POINT_TAG_ACTIVE, 0, u32::from(rows.saturating_sub(1)));
        let b = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_PLAIN, false, false, false, sel.as_ref());
        let s = String::from_utf8_lossy(&b);
        let mut v: Vec<String> = s.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
        v.resize(usize::from(rows), String::new());
        for l in &mut v {
            let w = l.chars().count();
            if w < usize::from(cols) {
                l.push_str(&" ".repeat(usize::from(cols) - w));
            }
        }
        v
    }

    /// The active screen and its scrollback with their colours, but no modes,
    /// cursor or title: what a program left, to show above whatever runs next.
    pub fn replay(&self) -> Vec<u8> {
        let b = self.vt.format(g::GHOSTTY_FORMATTER_FORMAT_VT, false, true, false, None);
        let mut out = crlf(&b);
        out.extend_from_slice(b"\x1b[0m");
        out
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    /// Bytes its pages use now.
    pub fn memory(&self) -> u64 {
        self.vt.memory()
    }
}

/// Lone LF -> CRLF.
fn crlf(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + b.len() / 32);
    let mut prev = 0u8;
    for &c in b {
        if c == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(c);
        prev = c;
    }
    out
}

#[cfg(test)]
mod tests;
