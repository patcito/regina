//! The emulator every terminal keeps from its first byte (one mode, COMPAT
//! W5/T7 and ARCH 4.3): libghostty-vt, plus the bits of bookkeeping around it
//! the core needs (which queries it answered, win32-input-mode, OSC 7577).

pub mod html;
pub mod scan;

use ghostty_vt::Terminal;
pub use ghostty_vt::{Anchor, Mouse, MouseAction, StatusReport};

/// The Ghostty version programs see as TERM_PROGRAM_VERSION.
pub const GHOSTTY_VERSION: &str = ghostty_vt::VERSION;

/// Display facts a viewer tells (FACTS), or the defaults.
pub const DEFAULT_FG: [u8; 3] = [0xff, 0xff, 0xff];
pub const DEFAULT_BG: [u8; 3] = [0x28, 0x2c, 0x34];
pub const DEFAULT_CELL: (u32, u32) = (10, 20);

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
}

pub struct Screen {
    vt: Terminal,
    scan: scan::Scanner,
    win32: bool,
    scrollback: usize,
}

impl Screen {
    pub fn new(cols: u16, rows: u16, scrollback: usize, identity: &str) -> Screen {
        let mut vt = Terminal::new(cols.max(1), rows.max(1), scrollback);
        vt.set_xtversion(identity);
        vt.set_display(Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG), Some(DEFAULT_CELL));
        let _ = vt.take_responses();
        Screen { vt, scan: scan::Scanner::default(), win32: false, scrollback }
    }

    /// Restores a snapshot (`screens/<a>.snap`); None if it does not decode.
    pub fn restore(bytes: &[u8], scrollback: usize, identity: &str) -> Option<Screen> {
        let mut vt = Terminal::restore(bytes, scrollback)?;
        vt.set_xtversion(identity);
        let _ = vt.take_responses();
        let win32 = vt.dec_mode(9001);
        Some(Screen { vt, scan: scan::Scanner::default(), win32, scrollback })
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
                    let before = self.vt.pending_responses();
                    self.vt.write(&q);
                    if self.vt.pending_responses() == before {
                        // Not one the emulator answers: a viewer may.
                        fed.view.extend_from_slice(&q);
                    }
                }
                scan::Piece::Kitty(k) => {
                    let before = self.vt.pending_responses();
                    self.vt.write(&k);
                    self.vt.drop_responses_after(before);
                    fed.view.extend_from_slice(&k);
                }
            }
        }
        if let Some(w) = seen.win32 {
            self.win32 = w;
        }
        fed.answers = self.vt.take_responses();
        fed.statuses = self.vt.take_status_reports();
        fed.title_changed = self.vt.take_title_changed();
        fed.resume = std::mem::take(&mut self.scan.resume);
        let _ = self.vt.take_clipboard();
        fed
    }

    /// Replies the emulator queued on its own (mode 2031 colour reports).
    pub fn take_answers(&mut self) -> Vec<u8> {
        self.vt.take_responses()
    }

    /// A viewer's display facts (from the size owner).
    pub fn set_display(&mut self, fg: Option<[u8; 3]>, bg: Option<[u8; 3]>, cursor: Option<[u8; 3]>, cell: Option<(u32, u32)>) {
        self.vt.set_display(fg, bg, cursor, cell);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 && (cols, rows) != self.vt.size() {
            self.vt.resize(cols, rows);
        }
    }

    pub fn size(&self) -> (u16, u16) {
        self.vt.size()
    }

    /// The first paint (W5): CAN, then the emulator's repaint with `history`
    /// scrollback lines, win32-input-mode, and `extra` (status reports).
    pub fn paint(&self, history: usize, extra: &[u8]) -> Vec<u8> {
        let body = self.vt.paint(history);
        let mut p = Vec::with_capacity(body.len() + extra.len() + 16);
        p.push(0x18);
        p.extend_from_slice(&body);
        p.extend_from_slice(if self.win32 { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
        p.extend_from_slice(extra);
        p
    }

    pub fn history_lines(&self) -> u32 {
        self.vt.history_lines()
    }

    /// Scrollback rows `from..to`, oldest first (HISTORY chunk body).
    pub fn history_vt(&self, from: u32, to: u32) -> Vec<u8> {
        self.vt.history_vt(from, to)
    }

    pub fn anchor(&self, row: u32) -> Option<Anchor> {
        self.vt.anchor(row)
    }

    pub fn title(&self) -> String {
        self.vt.title()
    }

    pub fn alt_screen(&self) -> bool {
        self.vt.alt_screen()
    }

    pub fn dec_mode(&self, mode: u16) -> bool {
        self.vt.dec_mode(mode)
    }

    pub fn kitty_flags(&self) -> u8 {
        self.vt.kitty_flags()
    }

    pub fn mouse_tracking(&self) -> bool {
        self.vt.mouse_tracking()
    }

    pub fn mouse_mode(&self) -> (Option<&'static str>, &'static str) {
        self.vt.mouse_mode()
    }

    pub fn encode_mouse(&self, m: Mouse, col: u16, row: u16) -> Vec<u8> {
        self.vt.encode_mouse(m, col, row)
    }

    pub fn win32(&self) -> bool {
        self.win32
    }

    /// Screen and scrollback as text lines (soft wraps joined).
    pub fn text_lines(&self) -> Vec<String> {
        self.vt.plain_text().split('\n').map(|l| l.trim_end().to_string()).collect()
    }

    /// The same lines with SGR styling.
    pub fn styled_lines(&self) -> Vec<String> {
        let s = self.vt.styled_text();
        let s = s.strip_suffix('\n').unwrap_or(&s);
        s.split('\n').map(String::from).collect()
    }

    /// The visible rows only.
    pub fn screen_rows(&self) -> Vec<String> {
        self.vt.screen_rows()
    }

    /// What a program left, to show above whatever runs next.
    pub fn replay(&self) -> Vec<u8> {
        self.vt.replay()
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    /// Bytes its pages use (for parking decisions).
    pub fn memory(&self) -> u64 {
        self.vt.memory().0
    }
}
