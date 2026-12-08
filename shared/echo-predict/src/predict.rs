//! Local echo prediction for remote terminals (mosh style).
//!
//! Pure state machine, no UI, so every rule is unit tested without a window.
//!
//! What it does: keys typed into a remote terminal's input line are drawn at
//! once instead of waiting a round trip for the remote echo. The remote output
//! stays authoritative: every byte of it is run through a one-row model of the
//! input line and compared with the predictions, and any disagreement drops
//! them all (rollback), after which the screen shows only what the remote sent.
//!
//! What it predicts: printable characters, and the line-editing keys of
//! readline's emacs mode (bash's default) whose result follows from the input
//! line alone: Backspace / Ctrl+H, Delete / Ctrl+D (not on an empty line),
//! Ctrl+W, Ctrl+U, Ctrl+K, Ctrl+T, Left / Right / Ctrl+B / Ctrl+F, Home / End /
//! Ctrl+A / Ctrl+E, Alt+B / Alt+F, Alt+D, Alt+Backspace, Enter at the end of the line,
//! Up / Down through the history lines this terminal saw submitted, and Tab
//! (filename completion from a directory listing the remote core sent ahead). In the kernel's own
//! line discipline (cooked mode) only characters, Backspace (DEL), Ctrl+W and
//! Ctrl+U, which the kernel itself edits and echoes. Keys whose result depends
//! on the remote program (other Tabs, history older than this attachment, Ctrl+R, Ctrl+C,
//! Ctrl+L, anything else) are sent as they are and end the prediction.
//!
//! When it shows nothing early:
//! - The terminal is local, the setting is off, or the core lacks `regina_echo`
//!   (older regina cores send plain DATA and no `PTY_STATE`).
//! - No positive input ACK has arrived on this attachment yet (`ack_seq == 0`).
//!   A relay to a hop without `regina_echo` never confirms a sequence, so it
//!   never predicts.
//! - The remote PTY reports canonical no-echo (`ICANON` on, `ECHO` off), or
//!   the sample is unknown or was invalidated (`PTY_STATE` 0/0 after a lost line).
//! - Scrollback view, IME composition, a synchronized redraw in progress, a
//!   resize, or the line would reach the last column.
//! - Alternate screen, mouse tracking, Kitty keyboard mode or a hidden cursor
//!   (full-screen programs such as Claude Code and Codex, which draw their own
//!   input line): the line editor's echo model does not apply. Their input is
//!   predicted from the finished screen instead (`Tui`): printable characters
//!   and Backspace at the caret, with blanks to its right, in raw mode only,
//!   under the same epoch proof, ACK watermark and timeouts, and rolled back as
//!   soon as a finished frame shows anything else on that row.
//! - The epoch is not proven. Enter, Tab, Escape, unmodelled keys, pastes, a
//!   mismatch, a mode change, or remote output arriving while nothing was
//!   predicted start a new epoch. Keys of an unproven epoch are tracked but
//!   hidden until a matching visible echo and its ACK have arrived.
//! - Keys sent while nothing was tracked (after a rollback, a control key, ...)
//!   are still in flight: a new run starts only once the input ACK watermark
//!   covers them, so a run's origin is never computed from a stale cursor.
//!
//! Trusted prompts: when a line typed at a prompt was proven (its keys were
//! echoed where predicted) and submitted with Enter, the prompt's text (the row
//! before the first key) is remembered with the termios mode. The first key at
//! a row that starts with a remembered prompt, in the same mode, is shown at
//! once, still rolled back on mismatch. The memory is dropped when a line had
//! keys typed that were never echoed (a password, masked or silent), on a
//! canonical no-echo sample, on an overdue or mismatched first key, on a lost
//! line and on attach. A password prompt (sudo reads with ECHO and ICANON off)
//! never echoes the keys typed at it, so it is never remembered, and typing
//! there drops every remembered prompt (also when given up with Ctrl+C, typed
//! ahead of a predicted Enter's echo, or after a line running `stty`). Until a
//! key of such a line has echoed, its keys wait for an echo no longer than twice
//! the slowest recent echo (the core sends no ACK for input that prints nothing).
//!
//! Termios: a line editor (bash readline, zsh, fish) switches `ECHO` and
//! `ICANON` off while it edits and echoes keys itself. That state is
//! "application echo": predicted only under the epoch proof or a trusted
//! prompt. Only the cooked no-echo state is distinguishable from application
//! echo. Termios samples and ACKs do not describe how the program will handle
//! the next key.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[path = "agent.rs"]
mod agent;
use agent::{Fast, Gate, Snap};
pub use agent::{
    AGENT_SETTLE, AGENT_SETTLE_MAX, AGENT_SETTLE_MIN, DEFAULT_KEYMAP, KEYMAPS, Keymap, NO_PREDICT_OFF, NO_PREDICT_ON, PredictionMode, Words, keymap_for, looks_secret, names_secret,
};

/// Termios flag bit 0: `ECHO` is enabled on the remote PTY.
pub const FLAG_ECHO: u8 = 1;
/// Termios flag bit 1: `ICANON` is enabled on the remote PTY.
pub const FLAG_ICANON: u8 = 2;

/// An unechoed prediction is dropped this long after its key was sent.
pub const UNMATCHED_AFTER_SEND: Duration = Duration::from_secs(2);
/// An unechoed prediction is dropped this long after the core acknowledged its key.
pub const UNMATCHED_AFTER_ACK: Duration = Duration::from_millis(500);
/// A run with more edits than this is dropped (a run ends at the line's last column anyway).
const MAX_OPS: usize = 256;
/// Remembered prompts.
const MAX_TRUSTED: usize = 8;
/// History entries kept.
const MAX_HISTORY: usize = 500;
/// A prompt cell the predictor cannot read (wide, combining, concealed).
const UNREADABLE: char = '\u{FFFD}';
/// Echo latencies kept to bound how long keys at a remembered prompt show unechoed.
const ECHO_SAMPLES: usize = 8;
/// The shortest time keys at a remembered prompt may wait for their first echo.
const TRUSTED_MIN_WAIT: Duration = Duration::from_millis(300);
/// Slack over twice the slowest recent echo before keys at a remembered prompt are dropped.
const TRUSTED_SLACK: Duration = Duration::from_millis(150);

/// How the remote PTY echoes, from the reported termios flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoMode {
    /// Not reported yet, or invalidated: never predict.
    Unknown,
    /// Cooked mode with `ECHO`: the kernel echoes.
    Kernel,
    /// `ICANON` off: the program (a line editor) echoes, or not.
    Application,
    /// Cooked mode without `ECHO`: secret input. Never predict.
    NoEcho,
}

impl EchoMode {
    pub fn from_bits(bits: u8) -> Self {
        match (bits & FLAG_ECHO != 0, bits & FLAG_ICANON != 0) {
            (true, true) => EchoMode::Kernel,
            (false, true) => EchoMode::NoEcho,
            (_, false) => EchoMode::Application,
        }
    }

    fn allows(self) -> bool {
        matches!(self, EchoMode::Kernel | EchoMode::Application)
    }
}

/// The local terminal state the predictor must respect.
#[derive(Clone, Copy, Debug)]
pub struct PredictContext {
    pub alt_screen: bool,
    pub mouse_tracking: bool,
    pub kitty_keyboard_flags: u8,
    /// The view is scrolled away from the bottom.
    pub scrolled: bool,
    /// IME composition in progress.
    pub marked: bool,
    pub cursor_visible: bool,
    pub at_ground: bool,
    /// The program holds the screen (synchronized output, mode 2026): its
    /// cells and cursor may be half way through a redraw.
    pub held: bool,
    /// The cursor's cell in the active screen.
    pub cursor: (u16, u16),
    pub cols: u16,
    pub rows: u16,
    /// The caret a program draws while it hides the cursor: the inverse cell under the cursor
    /// (Claude Code), or the one inverse cell on the screen when the hidden cursor is parked
    /// elsewhere (Ink programs). `None`: the cursor is visible (it is the caret), or no caret is
    /// drawn.
    pub caret: Option<(u16, u16)>,
    /// The text right of the caret on its row is all faint (SGR 2): a placeholder.
    pub tail_faint: bool,
}

impl PredictContext {
    fn allows(&self) -> bool {
        !self.alt_screen
            && !self.mouse_tracking
            && self.kitty_keyboard_flags == 0
            && !self.scrolled
            && !self.marked
            && self.cursor_visible
            && !self.held
    }

    /// A full-screen program owns the terminal (alternate screen, mouse
    /// tracking, Kitty keyboard mode or a hidden cursor) and the screen is a
    /// finished frame: its input line is predicted by the screen model
    /// ([`Tui`]), not by the line editor's echo.
    fn tui(&self) -> bool {
        (self.alt_screen || self.mouse_tracking || self.kitty_keyboard_flags != 0 || !self.cursor_visible)
            && !self.scrolled
            && !self.marked
            && !self.held
    }
}

/// A key with a known effect on the input line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Char(char),
    /// Backspace, Ctrl+H: the character before the cursor.
    Backspace,
    /// Delete, Ctrl+D: the character under the cursor.
    Delete,
    /// Ctrl+W: back to whitespace (readline unix-word-rubout, kernel WERASE).
    WordRubout,
    /// Ctrl+U: everything before the cursor.
    KillToStart,
    /// Ctrl+K: everything from the cursor.
    KillToEnd,
    /// Ctrl+T.
    Transpose,
    Left,
    Right,
    Home,
    End,
    /// Alt+B, Alt+F: readline words (letters and digits).
    WordLeft,
    WordRight,
    /// Alt+D, Alt+Backspace.
    KillWordRight,
    KillWordLeft,
    /// Enter at the end of a line: the cursor goes to the start of the next row.
    Enter,
    /// Up / Ctrl+P, Down / Ctrl+N: an entry of the shell's history this terminal has seen submitted.
    HistoryPrev,
    HistoryNext,
    /// Tab: filename completion of the last word, from a listing the remote core sent.
    Complete,
}

/// The input line as the line editor holds it: the text after the prompt and the cursor in it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    text: Vec<char>,
    point: usize,
}

/// `op` acts on text before the cursor up to the run's start, where an unknown line may go on.
fn reaches_left(op: Op, next: Option<&Line>) -> bool {
    match (op, next) {
        (Op::Home | Op::KillToStart, _) => true,
        (Op::WordRubout | Op::WordLeft | Op::KillWordLeft, Some(next)) => next.point == 0,
        (Op::Backspace | Op::Left | Op::WordRubout | Op::WordLeft | Op::KillWordLeft | Op::Transpose, None) => true,
        _ => false,
    }
}

/// The line runs `stty` (which can turn the terminal's echo off for the next lines).
fn mentions_stty(text: &[char]) -> bool {
    let text: String = text.iter().collect();
    text.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '`')).any(|w| w == "stty" || w.ends_with("/stty"))
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn word_left(text: &[char], mut p: usize) -> usize {
    while p > 0 && !is_word(text[p - 1]) {
        p -= 1;
    }
    while p > 0 && is_word(text[p - 1]) {
        p -= 1;
    }
    p
}

fn word_right(text: &[char], mut p: usize) -> usize {
    while p < text.len() && !is_word(text[p]) {
        p += 1;
    }
    while p < text.len() && is_word(text[p]) {
        p += 1;
    }
    p
}

impl Line {
    /// The line after `op`, as readline (emacs mode) or the kernel's line discipline edits it.
    /// `None`: the key would do nothing (readline rings the bell) or the effect is not modelled.
    fn apply(&self, op: Op, mode: EchoMode) -> Option<Line> {
        let (text, p) = (&self.text, self.point);
        let mut next = self.clone();
        match op {
            Op::Char(c) => {
                next.text.insert(p, c);
                next.point += 1;
            }
            Op::Backspace if p > 0 => {
                next.text.remove(p - 1);
                next.point -= 1;
            }
            Op::Delete if p < text.len() => {
                next.text.remove(p);
            }
            Op::WordRubout if p > 0 => {
                let mut q = p;
                if mode == EchoMode::Kernel {
                    // Linux n_tty WERASE: trailing non-word characters, then word characters.
                    while q > 0 && !(text[q - 1].is_ascii_alphanumeric() || text[q - 1] == '_') {
                        q -= 1;
                    }
                    while q > 0 && (text[q - 1].is_ascii_alphanumeric() || text[q - 1] == '_') {
                        q -= 1;
                    }
                } else {
                    while q > 0 && matches!(text[q - 1], ' ' | '\t') {
                        q -= 1;
                    }
                    while q > 0 && !matches!(text[q - 1], ' ' | '\t') {
                        q -= 1;
                    }
                }
                next.text.drain(q..p);
                next.point = q;
            }
            Op::KillToStart if p > 0 => {
                next.text.drain(..p);
                next.point = 0;
            }
            Op::KillToEnd if p < text.len() => {
                next.text.truncate(p);
            }
            Op::Transpose if p > 0 && text.len() >= 2 => {
                if p == text.len() {
                    next.text.swap(p - 2, p - 1);
                } else {
                    next.text.swap(p - 1, p);
                    next.point += 1;
                }
            }
            Op::Left if p > 0 => next.point -= 1,
            Op::Right if p < text.len() => next.point += 1,
            Op::Home if p > 0 => next.point = 0,
            Op::End if p < text.len() => next.point = text.len(),
            Op::WordLeft if word_left(text, p) < p => next.point = word_left(text, p),
            Op::WordRight if word_right(text, p) > p => next.point = word_right(text, p),
            Op::KillWordRight if word_right(text, p) > p => {
                next.text.drain(p..word_right(text, p));
            }
            Op::KillWordLeft if word_left(text, p) < p => {
                let q = word_left(text, p);
                next.text.drain(q..p);
                next.point = q;
            }
            _ => return None,
        }
        Some(next)
    }
}

/// What a listed directory entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Link,
}

/// A `terminal.complete` answer as entries, or `None` when it is not a complete listing
/// for bash (the only shell whose completion is modelled; zsh, fish and ksh differ).
pub fn parse_listing(answer: &serde_json::Value) -> Option<Vec<(String, EntryKind)>> {
    if answer["truncated"].as_bool() != Some(false) || answer["shell"].as_str() != Some("bash") {
        return None;
    }
    answer["entries"]
        .as_array()?
        .iter()
        .map(|e| {
            let kind = match e["kind"].as_str()? {
                "dir" => EntryKind::Dir,
                "file" => EntryKind::File,
                _ => EntryKind::Link,
            };
            Some((e["name"].as_str()?.to_string(), kind))
        })
        .collect()
}

/// Characters readline completes without escaping (and the line model can follow). Not
/// `@`: bash quotes it in file names and breaks words at it (hostname completion).
fn completable(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '/' | '%' | ',')
}

/// A key the predictor can model in `mode`.
fn classify(bytes: &[u8], mode: EchoMode) -> Option<Op> {
    let op = match bytes {
        [b] if b.is_ascii_graphic() || *b == b' ' => Op::Char(*b as char),
        [0x7f] => Op::Backspace,
        [0x17] => Op::WordRubout,
        [0x15] => Op::KillToStart,
        [b'\r'] => Op::Enter,
        _ if mode != EchoMode::Application => return None,
        [0x08] => Op::Backspace,
        [0x04] | b"\x1b[3~" => Op::Delete,
        [0x0b] => Op::KillToEnd,
        [0x14] => Op::Transpose,
        [0x10] | b"\x1b[A" | b"\x1bOA" => Op::HistoryPrev,
        [0x0e] | b"\x1b[B" | b"\x1bOB" => Op::HistoryNext,
        [b'\t'] => Op::Complete,
        [0x02] | b"\x1b[D" | b"\x1bOD" => Op::Left,
        [0x06] | b"\x1b[C" | b"\x1bOC" => Op::Right,
        [0x01] | b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" => Op::Home,
        [0x05] | b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" => Op::End,
        b"\x1bb" => Op::WordLeft,
        b"\x1bf" => Op::WordRight,
        b"\x1bd" => Op::KillWordRight,
        b"\x1b\x7f" | b"\x1b\x08" => Op::KillWordLeft,
        _ => return None,
    };
    Some(op)
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    seq: u64,
    op: Op,
    sent_at: Instant,
    acked_at: Option<Instant>,
}

/// The input line on one row, its predicted edits, and a model of the row as
/// the remote's output has drawn it so far.
#[derive(Debug)]
struct Run {
    row: u16,
    /// First column of the input line; the prompt is everything before it.
    start: u16,
    prompt: Vec<char>,
    cols: u16,
    /// The line as the remote's output last showed it, before `ops`.
    base: Line,
    ops: VecDeque<Pending>,
    /// `lines[k]`: the line after the first `k` ops.
    lines: Vec<Line>,
    /// The first `matched` ops are on the authoritative screen.
    matched: usize,
    /// The row as the remote's output drew it: cells from column 0, and the cursor column.
    drawn: Vec<char>,
    col: u16,
    /// An escape sequence split across output frames.
    esc: Vec<u8>,
    /// Keys sent that do nothing here: readline answers each with at most a bell.
    bells: usize,
    /// The echo of a predicted Enter has begun with its carriage return.
    cr: bool,
    /// The run starts where the line starts (a remembered prompt, or the line's first key),
    /// so a key at its start is at the line's start. Otherwise the line may go on to the
    /// left of `start`, and keys that reach there are not modelled.
    whole: bool,
    /// When the remote last confirmed part of this run (used to keep the grace window alive
    /// while chunked echoes are actively catching up).
    progress: Option<Instant>,
}

impl Run {
    fn new(row: u16, start: u16, prompt: Vec<char>, cols: u16, base: Line) -> Self {
        let mut drawn = prompt.clone();
        drawn.extend(&base.text);
        let col = start + base.point as u16;
        Run { row, start, prompt, cols, lines: vec![base.clone()], base, ops: VecDeque::new(), matched: 0, drawn, col, esc: Vec::new(), bells: 0, cr: false, whole: false, progress: None }
    }

    /// The last predicted key is an Enter.
    fn entering(&self) -> bool {
        self.ops.back().is_some_and(|p| p.op == Op::Enter)
    }

    fn last(&self) -> &Line {
        self.lines.last().expect("base line")
    }

    /// The drawn row shows `line` with the cursor at its point.
    fn shows(&self, line: &Line) -> bool {
        let start = self.start as usize;
        self.col as usize == start + line.point
            && self.drawn.len() >= start + line.text.len()
            && self.drawn[start..start + line.text.len()] == line.text[..]
            && self.drawn[start + line.text.len()..].iter().all(|&c| c == ' ')
    }

    /// Settled: the drawn row is exactly the line after the matched ops.
    fn settled(&self) -> bool {
        self.esc.is_empty() && !self.cr && self.shows(&self.lines[self.matched])
    }

    /// The remote's output drew one more byte. `Err`: not an echo this model can follow.
    /// `floor`: the ops confirmed before this frame; any later state may be on its way.
    fn draw(&mut self, byte: u8, floor: usize) -> Result<(), ()> {
        if !self.esc.is_empty() {
            self.esc.push(byte);
            return self.escape();
        }
        let start = self.start as usize;
        match byte {
            0x1b => self.esc.push(byte),
            0x07 if self.bells > 0 => self.bells -= 1,
            0x08 => self.col = self.col.checked_sub(1).ok_or(())?,
            b'\r' => self.col = 0,
            b' '..=b'~' => {
                let ch = byte as char;
                let at = self.col as usize;
                if self.col + 1 >= self.cols {
                    return Err(());
                }
                if at < start {
                    // Readline rewrites the prompt when it returns to column 0.
                    if self.prompt[at] != ch {
                        return Err(());
                    }
                } else {
                    let i = at - start;
                    let same = self.drawn.get(at) == Some(&ch);
                    let expected = self.lines[floor..].iter().any(|l| l.text.get(i) == Some(&ch));
                    if !(same || ch == ' ' || expected) {
                        return Err(());
                    }
                    if self.drawn.len() <= at {
                        self.drawn.resize(at + 1, ' ');
                    }
                    self.drawn[at] = ch;
                }
                self.col += 1;
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// CSI sequences a line editor uses on its own row: K, D, C, P, @ and SGR.
    fn escape(&mut self) -> Result<(), ()> {
        let esc = &self.esc;
        if esc.len() == 2 {
            return if esc[1] == b'[' { Ok(()) } else { Err(()) };
        }
        let last = *esc.last().expect("escape");
        if !(0x40..=0x7e).contains(&last) {
            return if last.is_ascii_digit() || last == b';' { Ok(()) } else { Err(()) };
        }
        let params = std::str::from_utf8(&esc[2..esc.len() - 1]).map_err(|_| ())?.to_owned();
        self.esc.clear();
        if last == b'm' {
            return Ok(());
        }
        let n: usize = if params.is_empty() { 1 } else { params.parse().map_err(|_| ())? };
        let at = self.col as usize;
        let start = self.start as usize;
        match last {
            b'K' if params.is_empty() || params == "0" => {
                if at < start {
                    return Err(());
                }
                self.drawn.truncate(at);
            }
            b'D' => self.col = self.col.checked_sub(n as u16).ok_or(())?,
            b'C' => {
                self.col = self.col.saturating_add(n as u16);
                if self.col + 1 >= self.cols {
                    return Err(());
                }
            }
            b'P' if at >= start => {
                let end = (at + n).min(self.drawn.len());
                if at < end {
                    self.drawn.drain(at..end);
                }
            }
            b'@' if at >= start => {
                if at <= self.drawn.len() {
                    self.drawn.splice(at..at, std::iter::repeat_n(' ', n));
                }
                if self.drawn.len() + 1 >= self.cols as usize {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

/// The input line of a full-screen program (Claude Code, Codex, an editor in
/// insert mode), predicted from the screen rather than from the bytes of its
/// echo: these programs redraw their input with absolute cursor moves, inside
/// synchronized output, around a caret of their own, so no byte model of a
/// line editor follows them. What every one of them does with a typed letter
/// at the end of its input is the same on the finished screen: the letter
/// appears at the caret and the caret moves one cell right (Backspace: the
/// last letter goes and the caret moves back).
///
/// A run is only that: printable characters and Backspace appended at the
/// caret, on one row, with nothing but blanks to the right of the caret (a
/// placeholder or any other text there, and the first key is not predicted),
/// never into the last blank cell before that text or the last column. Each
/// finished frame (at ground, outside synchronized output) is checked:
/// the cells left of the run must be unchanged, and the run's cells must read
/// as one of the predicted states, or the whole run is rolled back. A state
/// counts as echoed only with the cursor (the program's, also when hidden:
/// Claude Code keeps it at its caret) right after its text. Anything else
/// typed (Enter, Tab, Escape, arrows, control keys, a paste) ends the run, so
/// a key that is a command to the program (vim's normal mode, a menu) is never
/// shown: the epoch must be proven again by an echo first.
#[derive(Debug)]
struct Tui {
    row: u16,
    cols: u16,
    /// The caret's column when the run began: the run's text starts here.
    start: u16,
    /// The row left of `start` when the run began (`UNREADABLE` for a cell that cannot be read).
    prefix: Vec<char>,
    /// The run's text may reach up to (not including) this column: the blanks right of the
    /// caret when the run began, less one cell for the caret, never the last column.
    limit: u16,
    /// The terminal cursor is hidden: the program draws its own caret.
    own_caret: bool,
    ops: VecDeque<Pending>,
    /// `texts[k]`: the run's text after the first `k` ops (`texts[0]`: as the screen shows it).
    texts: Vec<Vec<char>>,
    /// The first `matched` ops are on the authoritative screen.
    matched: usize,
    /// When the remote last confirmed part of this run.
    progress: Option<Instant>,
}

impl Tui {
    /// A run at the caret, when the rest of its row is blank.
    fn start(ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Option<Tui> {
        let (col, row) = ctx.cursor;
        if row >= ctx.rows || col >= ctx.cols {
            return None;
        }
        let blank_end = (col..ctx.cols).find(|&c| cell_at(c, row) != Some(' ')).unwrap_or(ctx.cols);
        let limit = blank_end.min(ctx.cols).saturating_sub(1);
        if limit <= col {
            return None;
        }
        let prefix = (0..col).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect();
        Some(Tui {
            row,
            cols: ctx.cols,
            start: col,
            prefix,
            limit,
            own_caret: !ctx.cursor_visible,
            ops: VecDeque::new(),
            texts: vec![Vec::new()],
            matched: 0,
            progress: None,
        })
    }

    fn last(&self) -> &Vec<char> {
        self.texts.last().expect("base text")
    }

    /// What the finished screen shows of the run: `Err` when it is none of the predicted
    /// states (or the row left of the run changed), `Ok(Some(k))` when it shows state `k`
    /// with the cursor after it, `Ok(None)` when its text is a predicted state's but the
    /// cursor is elsewhere (a frame the program has not finished positioning).
    fn reads(&self, ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Result<Option<usize>, ()> {
        if ctx.cols != self.cols || self.row >= ctx.rows {
            return Err(());
        }
        let row = self.row;
        if (0..self.start).any(|c| cell_at(c, row).unwrap_or(UNREADABLE) != self.prefix[c as usize]) {
            return Err(());
        }
        let mut live = Vec::with_capacity((self.limit + 1 - self.start) as usize);
        // One cell past `limit`: the caret's when the text reaches it, blank otherwise.
        for c in self.start..=self.limit.min(self.cols - 1) {
            live.push(cell_at(c, row).ok_or(())?);
        }
        while live.last() == Some(&' ') {
            live.pop();
        }
        let trimmed = |t: &[char]| t.iter().rposition(|&c| c != ' ').map_or(0, |i| i + 1);
        let states: Vec<usize> = (self.matched..self.texts.len()).filter(|&k| self.texts[k][..trimmed(&self.texts[k])] == live[..]).collect();
        if states.is_empty() {
            return Err(());
        }
        let at = |k: usize| ctx.cursor == (self.start + self.texts[k].len() as u16, row);
        if states.first() == Some(&self.matched) && at(self.matched) {
            // The screen as it already was is no echo of a later state that looks the same (a
            // key and its erase, or keys a password prompt never draws): nothing advanced.
            return Ok(Some(self.matched));
        }
        Ok(states.into_iter().rev().find(|&k| at(k)))
    }
}

/// A cell to draw over the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PredictedCell {
    pub col: u16,
    pub row: u16,
    /// `' '` for a predicted erase.
    pub ch: char,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Overlay {
    /// In the authoritative screen's coordinates.
    pub cells: Vec<PredictedCell>,
    /// Where the cursor is drawn, after `scroll`.
    pub cursor: (u16, u16),
    /// A predicted Enter on the last row: draw the screen scrolled up by one row.
    pub scroll: bool,
    /// The program hides the terminal's cursor and draws a caret of its own (Claude
    /// Code's inverse cell): draw the predicted caret as such a cell at `cursor`, even
    /// though the terminal's cursor is hidden. The program's caret where the text was
    /// is among `cells`, as a blank.
    pub caret: bool,
    /// An agent's input drawn at once (the instant model): draw it over any frame, also the one
    /// kept while the program holds the screen, with the caret even where the program hides
    /// its cursor, and never check it against the cells under it.
    pub instant: bool,
}

#[derive(Debug)]
pub struct Predictor {
    enabled: bool,
    /// How aggressively to predict (kept across attachments).
    pmode: PredictionMode,
    /// The app says the program is an agent (kept across attachments).
    agent_hint: bool,
    /// The program reported an agent status (OSC 7501) or named an agent in its title.
    agent_seen: bool,
    /// The program asked for no prediction (`CSI ? 7578 h`).
    opt_out: bool,
    /// The last output bytes, for signals split across chunks.
    signal_tail: Vec<u8>,
    /// The last finished frame at the caret (instant model).
    snap: Option<Snap>,
    /// An agent's input drawn at once (never with `run` or `tui`).
    fast: Option<Fast>,
    /// After a key that can change the input non-locally, no run starts before the program reacted.
    gate: Option<Gate>,
    /// The program masked a key on this row (a secret field): no instant run here until Enter.
    masked_row: Option<u16>,
    /// Why the last key was or was not drawn early (for the typing trace).
    decision: &'static str,
    /// Why the last drawn keys were dropped (for the typing trace).
    last_drop: &'static str,
    /// Drops counted (kept across attachments, for the typing trace).
    drops: u64,
    /// The program in front, by the name it gave (its keymap): `claude`, `gemini`, `codex` or `""`.
    app: &'static str,
    /// Editing rules set by the app whatever the program.
    keymap_override: Option<Keymap>,
    /// The settle window of the instant model.
    settle: Duration,
    /// The editing key of the last key typed (for the typing trace).
    last_edit: Option<&'static str>,
    /// Editing keys executed in the client, and lines corrected after the settle window
    /// (kept across attachments, for the typing trace).
    local_edits: u64,
    corrections: u64,
    mode: EchoMode,
    ack_seq: u64,
    sent_seq: u64,
    /// Keys up to this sequence were sent without being tracked; no run starts before they are acknowledged.
    untracked_through: u64,
    /// The current epoch was proven by an authoritative echo, or started at a trusted prompt.
    confirmed: bool,
    /// `confirmed` comes from a remembered prompt only: nothing typed on this line has been
    /// echoed yet. Its keys are dropped as soon as their echo is later than recent echoes
    /// were (a program that prints a remembered prompt and reads silently, `read -s -n1`
    /// or a shell after `stty -echo`, would otherwise show up to 2 s of keys).
    trust_only: bool,
    /// The latest echo latencies (key sent to its echo matched), newest last.
    echo_rtt: VecDeque<Duration>,
    run: Option<Run>,
    /// A full-screen program's input line, predicted from the screen (never with `run`).
    tui: Option<Tui>,
    /// Earliest matching visible key in this epoch, awaiting its ACK.
    proof_seq: Option<u64>,
    /// Prompts where a typed line was echoed, with the mode they were proven in.
    trusted: Vec<(Vec<char>, EchoMode)>,
    /// History: lines this terminal saw submitted at a remembered or proven prompt, oldest
    /// first, as readline holds them (it keeps edits made to a recalled entry until that
    /// entry is submitted, which restores it). Only the newest entries the shell has are
    /// known; Up past them is not predicted.
    history: Vec<HistEntry>,
    /// How far back readline's history position is (0: the line being typed). `None`: lost
    /// track (an unmodelled key, a rollback); no history key is predicted until Enter.
    hist_pos: Option<usize>,
    /// The line being typed, kept by readline while the user browses history.
    hist_saved: Vec<char>,
    /// Directory listings for Tab, by the word's directory part as typed (`""`: the
    /// shell's working directory). `None`: asked, no answer yet. Cleared on Enter.
    listings: std::collections::HashMap<String, Option<Vec<(String, EntryKind)>>>,
    /// Counts the times `listings` was dropped: an answer asked for before is not this line's.
    listing_gen: u64,
    /// The remote core cannot list (an older core, no shell in front): no Tab predictions.
    tab_off: bool,
    /// Commands whose Tab was answered differently (programmable completion): not predicted again.
    no_tab: Vec<String>,
    /// The command word of the line with a predicted Tab.
    tab_command: String,
    /// Since the last Enter: characters were typed, a typed character was echoed, the line's prompt.
    line_typed: bool,
    line_proven: bool,
    line_prompt: Option<Vec<char>>,
    /// The mode the line was proven in (remembered with its prompt).
    proven_mode: EchoMode,
    /// A predicted Enter awaits its echo; the line ends when it arrives.
    closing: bool,
    /// Characters typed after a predicted Enter, for the next line.
    typed_ahead: bool,
    /// A line was submitted after a predicted Enter, before its echo: never observed.
    ahead_submitted: bool,
    /// Other keys (history, editing) were typed after a predicted Enter.
    ahead_moved: bool,
}

/// A history entry as readline holds it: its text now, and as it was submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HistEntry {
    text: Vec<char>,
    original: Vec<char>,
}

impl Default for Predictor {
    fn default() -> Self {
        Self::new()
    }
}

impl Predictor {
    pub fn new() -> Self {
        Self {
            enabled: false,
            pmode: PredictionMode::default(),
            agent_hint: false,
            agent_seen: false,
            opt_out: false,
            signal_tail: Vec::new(),
            snap: None,
            fast: None,
            gate: None,
            masked_row: None,
            decision: "",
            last_drop: "",
            drops: 0,
            app: "",
            keymap_override: None,
            settle: AGENT_SETTLE,
            last_edit: None,
            local_edits: 0,
            corrections: 0,
            mode: EchoMode::Unknown,
            ack_seq: 0,
            sent_seq: 0,
            untracked_through: 0,
            confirmed: false,
            trust_only: false,
            echo_rtt: VecDeque::new(),
            run: None,
            tui: None,
            proof_seq: None,
            trusted: Vec::new(),
            history: Vec::new(),
            hist_pos: Some(0),
            hist_saved: Vec::new(),
            listings: std::collections::HashMap::new(),
            listing_gen: 0,
            tab_off: false,
            no_tab: Vec::new(),
            tab_command: String::new(),
            line_typed: false,
            line_proven: false,
            line_prompt: None,
            proven_mode: EchoMode::Unknown,
            closing: false,
            typed_ahead: false,
            ahead_submitted: false,
            ahead_moved: false,
        }
    }

    /// A new attachment: sequences restart at 1, nothing reported is trusted.
    /// `enabled`: the setting is on, the terminal is remote and the core speaks `regina_echo`.
    /// What the program said about itself is kept: its opt-out (`CSI ? 7578 h`: a program
    /// reading a secret when the line dropped still is) and that it is an agent (until the PTY
    /// is seen in canonical mode).
    pub fn attach(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            pmode: self.pmode,
            agent_hint: self.agent_hint,
            agent_seen: self.agent_seen,
            opt_out: self.opt_out,
            drops: self.drops,
            app: self.app,
            keymap_override: self.keymap_override,
            settle: self.settle,
            local_edits: self.local_edits,
            corrections: self.corrections,
            ..Self::new()
        };
    }

    /// The line to the core dropped: nothing more is known about the remote PTY.
    pub fn line_lost(&mut self) {
        self.mode = EchoMode::Unknown;
        self.ack_seq = 0;
        self.forget_prompts();
        self.history.clear();
        self.invalidate();
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled && self.pmode != PredictionMode::Off
    }

    /// Something is drawn early right now (given a context that allows it).
    pub fn is_showing(&self) -> bool {
        self.fast.as_ref().is_some_and(|f| f.matched < f.ops.len() || f.ahead)
            || self.confirmed
            && (self.run.as_ref().is_some_and(|r| r.matched < r.ops.len() && r.settled())
                || self.tui.as_ref().is_some_and(|t| t.matched < t.ops.len()))
    }

    /// Drops every prediction and starts a new, unproven epoch. Everything sent so
    /// far must be acknowledged before a new run starts.
    pub fn invalidate(&mut self) {
        if self.closing {
            // The predicted Enter was not confirmed: the line still ended. Its prompt is
            // remembered only if the line was proven; nothing is forgotten here (a mode
            // change after Enter is normal), a mismatch has already forgotten.
            self.closing = false;
            let submitted = self.submitted();
            if self.line_proven {
                self.end_line(submitted);
            } else {
                self.end_history(submitted);
                self.line_proven = false;
                self.line_prompt = None;
            }
            self.after_close();
        }
        self.run = None;
        self.tui = None;
        self.fast = None;
        self.confirmed = false;
        self.trust_only = false;
        self.proof_seq = None;
        self.untracked_through = self.untracked_through.max(self.sent_seq);
    }

    /// The line after a predicted Enter begins. A line submitted in between was never seen,
    /// echoed or not (a password typed ahead at sudo's prompt): every prompt is forgotten.
    fn after_close(&mut self) {
        self.line_typed = std::mem::take(&mut self.typed_ahead);
        let moved = std::mem::take(&mut self.ahead_moved);
        if std::mem::take(&mut self.ahead_submitted) {
            self.forget_prompts();
            // The shell recorded a line this terminal never saw.
            self.history.clear();
            self.line_typed = true;
        } else if moved {
            self.lose_history_track();
        }
    }

    /// Input arrived while a predicted Enter awaits its echo: it belongs to the next line(s).
    fn type_ahead(&mut self, bytes: &[u8]) {
        if bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
            self.ahead_submitted = true;
        }
        if bytes.iter().any(|b| b.is_ascii_graphic() || *b == b' ') {
            self.typed_ahead = true;
        }
        if bytes.iter().any(|b| !(b.is_ascii_graphic() || matches!(b, b' ' | b'\r' | b'\n'))) {
            self.ahead_moved = true;
        }
    }

    /// Ctrl+C: the line editor discards the line, a cooked program is interrupted. A line
    /// whose keys were never echoed (a password given up) forgets every prompt, as Enter would.
    fn abandon_line(&mut self) {
        if self.line_typed && !self.line_proven {
            self.forget_prompts();
        }
        self.line_typed = false;
        self.line_proven = false;
        self.line_prompt = None;
    }

    fn forget_prompts(&mut self) {
        self.trusted.clear();
        self.line_prompt = None;
    }

    /// A rollback. When nothing typed on this line has been echoed yet, the
    /// prompt cannot be trusted either (a first key shown at a remembered prompt
    /// that did not echo it).
    fn mismatch(&mut self) {
        if self.run.as_ref().is_some_and(|r| r.ops.iter().skip(r.matched).any(|p| p.op == Op::Complete))
            && !self.no_tab.contains(&self.tab_command)
        {
            self.no_tab.push(std::mem::take(&mut self.tab_command));
        }
        // A predicted Enter that was not echoed as a newline is as suspect as an unechoed key.
        if !self.line_proven || self.closing {
            self.forget_prompts();
        }
        self.lose_history_track();
        self.invalidate();
    }

    /// Enter: the line is submitted. A proven line's prompt is remembered; a line
    /// whose typed keys were never echoed (a password) drops every remembered prompt.
    fn end_line(&mut self, submitted: Option<Vec<char>>) {
        self.end_history(submitted);
        if self.run.as_ref().is_some_and(|r| mentions_stty(&r.last().text)) {
            // `stty -echo` stops readline's echo without changing what termios reports.
            self.forget_prompts();
        }
        if self.line_typed {
            if self.line_proven {
                if let Some(text) = self.line_prompt.take()
                    && text.iter().any(|c| c.is_ascii_graphic())
                    && self.proven_mode.allows()
                {
                    let prompt = (text, self.proven_mode);
                    self.trusted.retain(|t| *t != prompt);
                    self.trusted.push(prompt);
                    if self.trusted.len() > MAX_TRUSTED {
                        self.trusted.remove(0);
                    }
                }
            } else {
                self.forget_prompts();
            }
        }
        self.line_typed = false;
        self.line_proven = false;
        self.line_prompt = None;
    }

    /// The line the shell gets on Enter, if the run knows all of it.
    fn submitted(&self) -> Option<Vec<char>> {
        self.run.as_ref().filter(|r| r.whole).map(|r| r.last().text.clone())
    }

    /// History after Enter: the submitted line is the newest entry (bash does not record
    /// an empty line), and a recalled entry it was edited from gets its old text back. A
    /// line whose text or recording is not known makes the whole history unknown.
    fn end_history(&mut self, submitted: Option<Vec<char>>) {
        if self.mode == EchoMode::Kernel {
            // Input to a cooked program (`cat`, `read`): the shell's history is unchanged.
            self.hist_pos = Some(0);
            self.hist_saved.clear();
            return;
        }
        // A leading space (HISTCONTROL=ignorespace), a history expansion (`!!`, `!$`, `^a^b`:
        // bash records what it expands to) leave what bash records unknown.
        let unknown = |t: &[char]| {
            t.first().is_some_and(|c| matches!(c, ' ' | '^'))
                || t.iter().enumerate().any(|(i, &c)| c == '!' && t.get(i + 1).is_some_and(|n| !matches!(n, ' ' | '\t' | '=' | '(')))
        };
        match (self.hist_pos, submitted) {
            // Only an echoed line: keys typed at a prompt that never echoed them (a password)
            // are never history, and their text cannot be trusted anyway.
            (Some(pos), Some(text)) if (self.line_proven || text.is_empty()) && !unknown(&text) => {
                let len = self.history.len();
                if pos > 0 && pos <= len {
                    let entry = &mut self.history[len - pos];
                    entry.text = entry.original.clone();
                }
                if !text.is_empty() {
                    self.history.push(HistEntry { original: text.clone(), text });
                    if self.history.len() > MAX_HISTORY {
                        self.history.remove(0);
                    }
                }
            }
            (Some(0), None) if !self.line_typed && self.run.is_none() => {}
            _ => self.history.clear(),
        }
        self.hist_pos = Some(0);
        self.hist_saved.clear();
        // A command may have changed the directory or its files.
        self.listings.clear();
        self.listing_gen += 1;
    }

    /// An unmodelled key or a rollback: the position in the history is unknown until
    /// Enter, and a recalled entry may have been edited in ways the model did not see.
    fn lose_history_track(&mut self) {
        if self.hist_pos.is_some_and(|p| p > 0) {
            self.history.clear();
        }
        self.hist_pos = None;
    }

    pub fn on_unpredicted_input(&mut self, seq: u64, bytes: &[u8]) {
        if self.is_enabled() {
            self.sent_seq = self.sent_seq.max(seq);
            if self.fast.is_some() || self.gate.is_some() || self.fast_eligible_any() {
                self.end_fast(seq, Instant::now(), bytes);
            }
            if self.closing {
                self.type_ahead(bytes);
                self.invalidate();
                return;
            }
            // A paste or a key binding may carry a password or a submitted line.
            self.line_typed = true;
            self.lose_history_track();
            if bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
                self.end_line(None);
            }
            self.invalidate();
        }
    }

    /// Records human input sent as `INPUT_SEQ` number `seq`. `cell_at(col, row)`
    /// reads the authoritative screen (`None`: a cell the predictor cannot read).
    pub fn on_input(&mut self, seq: u64, bytes: &[u8], ctx: &PredictContext, now: Instant, cell_at: impl Fn(u16, u16) -> Option<char>) {
        self.last_edit = None;
        if !self.is_enabled() || bytes.is_empty() {
            return;
        }
        if seq <= self.sent_seq {
            // Sequences only grow within an attachment; anything else is not ours to model.
            self.invalidate();
            return;
        }
        self.sent_seq = seq;
        if self.fast_eligible(ctx) {
            self.fast_input(seq, bytes, ctx, now, &cell_at);
            return;
        }
        self.decision = "conservative rules";
        if self.tui_input(seq, bytes, ctx, now, &cell_at) {
            return;
        }
        let Some(op) = classify(bytes, self.mode) else {
            // Enter, Tab, Escape, history, control keys, pastes: the remote may change mode now.
            if self.closing {
                self.type_ahead(bytes);
                self.invalidate();
                if bytes == [0x03] {
                    self.abandon_line();
                }
                return;
            }
            if bytes == [0x03] {
                self.lose_history_track();
                self.invalidate();
                self.abandon_line();
                return;
            }
            if bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
                self.end_line(None);
            } else {
                self.lose_history_track();
            }
            self.invalidate();
            return;
        };
        if self.run.as_ref().is_some_and(Run::entering) {
            // A key typed after a predicted Enter belongs to the next line: not predicted.
            self.type_ahead(bytes);
            self.untracked_through = seq;
            return;
        }
        if op == Op::Enter {
            let mode = self.mode;
            let at_end = |r: &Run| r.last().point == r.last().text.len();
            if self.confirmed
                && mode.allows()
                && ctx.allows()
                && ctx.at_ground
                && let Some(run) = self.run.as_mut().filter(|r| r.row == ctx.cursor.1 && r.cols == ctx.cols && at_end(r))
            {
                let line = run.last().clone();
                run.ops.push_back(Pending { seq, op, sent_at: now, acked_at: None });
                run.lines.push(line);
                self.closing = true;
                return;
            }
            let submitted = self.submitted();
            self.end_line(submitted);
            self.invalidate();
            return;
        }
        let fresh = !self.line_typed && self.hist_pos == Some(0);
        if matches!(op, Op::Char(_)) && !self.line_typed {
            // The first key of a line: the row before the cursor is its prompt, if the
            // screen is current (nothing typed before is still in flight).
            if self.ack_seq >= self.untracked_through && self.run.is_none() && ctx.at_ground {
                let (col, row) = ctx.cursor;
                self.line_prompt = Some((0..col).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect());
            }
            self.line_typed = true;
        }
        let history = matches!(op, Op::HistoryPrev | Op::HistoryNext);
        if !self.mode.allows() || !ctx.allows() || !ctx.at_ground {
            if history {
                self.lose_history_track();
            }
            self.invalidate();
            return;
        }
        if self.run.as_ref().is_some_and(|r| r.cols != ctx.cols || (r.row != ctx.cursor.1)) {
            if history {
                self.lose_history_track();
            }
            self.invalidate();
            return;
        }
        if self.run.is_none() {
            // A run needs a positive ACK on this attachment and nothing untracked in flight.
            if self.ack_seq == 0 || self.ack_seq < self.untracked_through || !self.start_run(ctx, fresh, &cell_at) {
                if history {
                    self.lose_history_track();
                }
                self.invalidate();
                return;
            }
        }
        if history {
            self.recall(op, seq, now);
            return;
        }
        if op == Op::Complete {
            self.complete(seq, now);
            return;
        }
        let mode = self.mode;
        let run = self.run.as_mut().expect("run");
        let next = run.last().apply(op, mode);
        if !run.whole && reaches_left(op, next.as_ref()) {
            // Text before the run's start may be the line's: readline would edit it.
            self.invalidate();
            return;
        }
        let Some(next) = next else {
            // The key does nothing here: readline rings the bell, or prints nothing.
            run.bells += 1;
            return;
        };
        if run.start as usize + next.text.len() + 1 >= run.cols as usize || run.ops.len() >= MAX_OPS {
            // Line wrap belongs to the remote.
            self.invalidate();
            return;
        }
        run.ops.push_back(Pending { seq, op, sent_at: now, acked_at: None });
        run.lines.push(next);
    }

    /// The current line, when Tab could complete its last word as a file name:
    /// (command word, word's directory part, word's last component).
    fn tab_word(&self) -> Option<(String, String, String)> {
        let run = self.run.as_ref().filter(|r| r.whole && self.confirmed && self.mode == EchoMode::Application && !self.tab_off)?;
        let line = run.last();
        if line.point != line.text.len() {
            return None;
        }
        let text: String = line.text.iter().collect();
        // A simple command only: anything the shell parses (quotes, expansions,
        // redirections, pipes, assignments) changes what Tab completes.
        if !text.chars().all(|c| c == ' ' || completable(c)) {
            return None;
        }
        let at = text.rfind(' ')?;
        let command = text.split(' ').find(|w| !w.is_empty())?.to_string();
        if self.no_tab.contains(&command) || text[..at].trim().is_empty() {
            return None;
        }
        let word = &text[at + 1..];
        let (dir, base) = match word.rfind('/') {
            Some(slash) => (&word[..=slash], &word[slash + 1..]),
            None => ("", word),
        };
        if base == "." || base == ".." {
            return None;
        }
        Some((command, dir.to_string(), base.to_string()))
    }

    /// A directory listing the app should fetch now for a later Tab, once per directory,
    /// with the generation to hand back with the answer. The directory is typed text: it
    /// is sent only once something typed on this line has echoed (not a silent prompt).
    pub fn listing_wanted(&mut self) -> Option<(String, u64)> {
        let (_, dir, _) = self.tab_word()?;
        if self.listings.contains_key(&dir) || !(self.line_proven || dir.is_empty()) {
            return None;
        }
        self.listings.insert(dir.clone(), None);
        Some((dir, self.listing_gen))
    }

    /// The remote core's answer for `dir`, asked for in `generation`. `None` (no shell in
    /// front, an incomplete or failed answer): Tab stays unpredicted in that directory until
    /// Enter. An answer asked for before the last Enter is dropped: the working directory
    /// or the files may have changed since.
    pub fn listing(&mut self, dir: String, generation: u64, entries: Option<Vec<(String, EntryKind)>>) {
        if generation != self.listing_gen {
            return;
        }
        if let (Some(entries), Some(slot)) = (entries, self.listings.get_mut(&dir)) {
            *slot = Some(entries);
        }
    }

    /// The remote core has no `terminal.complete` (an older core): no Tab predictions.
    pub fn listing_unsupported(&mut self) {
        self.tab_off = true;
        self.listings.clear();
    }

    /// Tab: readline's default filename completion of the last word, from the listing.
    /// One match: its rest, then `/` for a directory or a space. Several: their common
    /// prefix, after a bell. None: a bell. Anything else is sent as usual.
    fn complete(&mut self, seq: u64, now: Instant) {
        let Some((command, dir, base)) = self.tab_word() else {
            self.lose_history_track();
            self.invalidate();
            return;
        };
        let Some(Some(entries)) = self.listings.get(&dir) else {
            self.lose_history_track();
            self.invalidate();
            return;
        };
        let matches: Vec<&(String, EntryKind)> = entries.iter().filter(|(name, _)| name.starts_with(&base)).collect();
        // readline escapes names with special characters; a symbolic link's suffix depends on its target.
        if matches.iter().any(|(name, kind)| !name.chars().all(completable) || *kind == EntryKind::Link && matches.len() == 1) {
            self.lose_history_track();
            self.invalidate();
            return;
        }
        let run = self.run.as_mut().expect("run");
        let insert: String = match matches.as_slice() {
            [] => {
                run.bells += 1;
                return;
            }
            [(name, kind)] => format!("{}{}", &name[base.len()..], if *kind == EntryKind::Dir { '/' } else { ' ' }),
            [(first, _), rest @ ..] => {
                let common = rest.iter().fold(first.len(), |n, (name, _)| {
                    first.bytes().zip(name.bytes()).take(n).take_while(|(a, b)| a == b).count()
                });
                // Ambiguous: readline rings the bell, then inserts what they share.
                run.bells += 1;
                if common == base.len() {
                    return;
                }
                first[base.len()..common].to_string()
            }
        };
        let mut line = run.last().clone();
        line.text.extend(insert.chars());
        line.point = line.text.len();
        if run.start as usize + line.text.len() + 1 >= run.cols as usize || run.ops.len() >= MAX_OPS {
            self.invalidate();
            return;
        }
        self.tab_command = command;
        run.ops.push_back(Pending { seq, op: Op::Complete, sent_at: now, acked_at: None });
        run.lines.push(line);
    }

    /// Up or Down: the line becomes the neighbouring history entry, cursor at its end.
    /// The line left behind is kept where readline keeps it (an edited entry stays edited).
    fn recall(&mut self, op: Op, seq: u64, now: Instant) {
        let run = self.run.as_mut().expect("run");
        let (Some(pos), true) = (self.hist_pos, run.whole) else {
            self.lose_history_track();
            self.invalidate();
            return;
        };
        let len = self.history.len();
        let next = match op {
            // Older entries than the ones seen here come from the shell's history file.
            Op::HistoryPrev if pos < len => pos + 1,
            Op::HistoryNext if pos > 0 => pos - 1,
            // Down on the line being typed: readline rings the bell.
            Op::HistoryNext => {
                run.bells += 1;
                return;
            }
            _ => {
                self.lose_history_track();
                self.invalidate();
                return;
            }
        };
        let current = run.last().text.clone();
        if pos == 0 {
            self.hist_saved = current;
        } else {
            self.history[len - pos].text = current;
        }
        let text = if next == 0 { self.hist_saved.clone() } else { self.history[len - next].text.clone() };
        if run.start as usize + text.len() + 1 >= run.cols as usize || run.ops.len() >= MAX_OPS {
            self.lose_history_track();
            self.invalidate();
            return;
        }
        self.hist_pos = Some(next);
        let point = text.len();
        run.ops.push_back(Pending { seq, op, sent_at: now, acked_at: None });
        run.lines.push(Line { text, point });
    }

    /// A key typed into a full-screen program ([`Tui`]): a printable character or
    /// Backspace, appended at the caret. `false`: not this model's (the caller's rules
    /// then end any run and the epoch).
    fn tui_input(&mut self, seq: u64, bytes: &[u8], ctx: &PredictContext, now: Instant, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        if self.closing || self.run.is_some() || self.mode != EchoMode::Application || ctx.allows() || !ctx.tui() || !ctx.at_ground {
            return false;
        }
        let backspace = match bytes {
            [b' '..=b'~'] => false,
            [0x7f] => true,
            _ => return false,
        };
        if self.tui.as_ref().is_some_and(|t| t.row != ctx.cursor.1 || t.cols != ctx.cols) {
            return false;
        }
        if self.tui.is_none() {
            // A run needs a positive ACK on this attachment and nothing untracked in flight,
            // and starts at a caret with blanks to its right: Backspace never starts one.
            if backspace || self.ack_seq == 0 || self.ack_seq < self.untracked_through {
                return false;
            }
            let Some(t) = Tui::start(ctx, cell_at) else { return false };
            self.tui = Some(t);
        } else if !backspace && self.tui.as_ref().is_some_and(|t| t.last().is_empty()) {
            // Erased back to where the run began, maybe an empty input, where programs bind
            // keys to commands (`?` in Claude Code and Codex): the key waits for its echo.
            return false;
        }
        // The row left of the caret is the program's, not a shell prompt to remember.
        self.line_prompt = None;
        let t = self.tui.as_mut().expect("tui run");
        let mut next = t.last().clone();
        if backspace {
            if next.pop().is_none() {
                // Text left of the run's start: not the run's to erase.
                return false;
            }
        } else {
            next.push(bytes[0] as char);
        }
        if t.start as usize + next.len() > t.limit as usize || t.ops.len() >= MAX_OPS {
            // The program wraps or scrolls its input from here.
            return false;
        }
        t.ops.push_back(Pending { seq, op: if backspace { Op::Backspace } else { Op::Char(bytes[0] as char) }, sent_at: now, acked_at: None });
        t.texts.push(next);
        // As at a prompt: typed text (it may be a password the program masks), not history.
        self.line_typed = true;
        self.lose_history_track();
        true
    }

    /// A finished frame of a full-screen program, checked against the run: the
    /// predicted states it shows are confirmed, anything else rolls the run back.
    /// Unrelated output (a spinner, a transcript above) never ends it.
    fn tui_output(&mut self, ctx: &PredictContext, now: Instant, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        let showing = self.is_showing();
        if !ctx.at_ground || ctx.held {
            // Half a frame: judged when it is finished. Nothing is drawn meanwhile.
            return false;
        }
        let read = match self.tui.as_ref() {
            Some(t) if ctx.tui() && !ctx.allows() && self.mode == EchoMode::Application => t.reads(ctx, cell_at),
            _ => Err(()),
        };
        let k = match read {
            Ok(Some(k)) => k,
            Ok(None) => return false,
            Err(()) => {
                self.invalidate();
                return showing;
            }
        };
        let t = self.tui.as_mut().expect("tui run");
        let before = t.matched;
        if k == before {
            return false;
        }
        for p in t.ops.range(before..k) {
            if self.echo_rtt.len() == ECHO_SAMPLES {
                self.echo_rtt.pop_front();
            }
            self.echo_rtt.push_back(now.saturating_duration_since(p.sent_at));
        }
        let echoed = t.ops.range(before..k).filter(|p| matches!(p.op, Op::Char(c) if c.is_ascii_graphic() && c != '*')).map(|p| p.seq).min();
        t.matched = k;
        t.progress = Some(now);
        if k == t.ops.len() {
            // Everything predicted is on screen: that is the run's text now.
            let text = t.texts[k].clone();
            t.texts = vec![text];
            t.ops.clear();
            t.matched = 0;
            t.progress = None;
        }
        if let Some(seq) = echoed
            && !self.confirmed
            && self.proof_seq.is_none()
        {
            self.proof_seq = Some(seq);
        }
        self.confirm_proof();
        self.is_showing() != showing || showing
    }

    /// Starts the model of the input line at the cursor. At a row that begins with
    /// a remembered prompt the line's text after the prompt is known and the epoch
    /// is trusted; anywhere else the line starts at the cursor and must be proven.
    fn start_run(&mut self, ctx: &PredictContext, fresh: bool, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        let (col, row) = ctx.cursor;
        let before: Vec<char> = (0..col).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect();
        let trusted = self
            .trusted
            .iter()
            .filter(|(prompt, mode)| *mode == self.mode && before.starts_with(prompt))
            .map(|(prompt, _)| prompt.len())
            .max();
        let readable = |c: &char| *c == ' ' || c.is_ascii_graphic();
        let (start, line) = match trusted {
            Some(len) if before[len..].iter().all(readable) => {
                // The whole line after the prompt, also any text right of the cursor.
                let mut end = col;
                let mut tail = Vec::new();
                while end + 1 < ctx.cols {
                    match cell_at(end, row) {
                        Some(c) if readable(&c) => tail.push(c),
                        _ => return false,
                    }
                    end += 1;
                }
                while tail.last() == Some(&' ') {
                    tail.pop();
                }
                let mut text = before[len..].to_vec();
                let point = text.len();
                text.extend(tail);
                (len as u16, Line { text, point })
            }
            _ => {
                // Unknown line: model it from the cursor, with nothing to its right (text there
                // would move with an insert).
                if (col..ctx.cols).any(|c| cell_at(c, row) != Some(' ')) {
                    return false;
                }
                (col, Line { text: Vec::new(), point: 0 })
            }
        };
        if trusted.is_some() && !self.confirmed {
            self.confirmed = true;
            self.trust_only = true;
        }
        let mut run = Run::new(row, start, before[..start as usize].to_vec(), ctx.cols, line);
        run.whole = trusted.is_some() || fresh;
        self.run = Some(run);
        true
    }

    /// `PTY_STATE`: sampled termios flags and the cumulative input ACK.
    pub fn on_pty_state(&mut self, flags: u8, ack_seq: u64, now: Instant) {
        if !self.is_enabled() {
            return;
        }
        if ack_seq > self.sent_seq || flags & !(FLAG_ECHO | FLAG_ICANON) != 0 || (flags == 0 && ack_seq == 0) {
            self.line_lost();
            return;
        }
        let mode = EchoMode::from_bits(flags);
        if ack_seq < self.ack_seq && mode.allows() {
            // A stale ACK cannot re-enable prediction or replace a newer mode.
            return;
        }
        if flags & FLAG_ICANON != 0 {
            // Agents read their input raw. A line-mode PTY is a shell running a command (the
            // agent exited, or something it ran reads the terminal): what the program said
            // about itself before (a status report, its name in the title) no longer counts.
            self.agent_seen = false;
            // Nor does its keymap: the next agent started here may be another.
            self.app = "";
        }
        if mode == EchoMode::NoEcho {
            self.forget_prompts();
        }
        if mode != self.mode {
            self.mode = mode;
            self.invalidate();
        }
        // Reordered or repeated ACKs never move the watermark back.
        self.ack_seq = self.ack_seq.max(ack_seq);
        let ops = self.run.as_mut().map(|r| &mut r.ops).into_iter().chain(self.tui.as_mut().map(|t| &mut t.ops));
        for p in ops.flat_map(|ops| ops.iter_mut()).filter(|p| p.seq <= ack_seq) {
            p.acked_at.get_or_insert(now);
        }
        self.confirm_proof();
    }

    fn prove_line(&mut self) {
        self.trust_only = false;
        self.line_proven = true;
        self.proven_mode = self.mode;
    }

    fn confirm_proof(&mut self) {
        if self.proof_seq.is_some_and(|seq| seq <= self.ack_seq) {
            self.confirmed = true;
            self.prove_line();
            self.proof_seq = None;
        }
    }

    /// Runs the remote's output through the model of the input line and checks the
    /// live screen whenever the model settles. Output the model cannot follow, and
    /// any output while nothing is predicted, drop the predictions. This runs on
    /// receipt, even if the pane is never painted.
    pub fn on_output(&mut self, bytes: &[u8], ctx: &PredictContext, now: Instant, cell_at: impl Fn(u16, u16) -> Option<char>) -> bool {
        if !self.is_enabled() || bytes.is_empty() {
            return false;
        }
        self.scan_signals(bytes);
        if self.fast.is_some() || self.fast_eligible(ctx) {
            return self.fast_output(ctx, now, &cell_at);
        }
        if self.tui.is_some() {
            return self.tui_output(ctx, now, &cell_at);
        }
        let showing = self.is_showing();
        let Some(run) = self.run.as_mut().filter(|run| ctx.allows() && self.mode.allows() && run.cols == ctx.cols) else {
            if self.run.is_some() {
                self.mismatch();
            } else {
                self.invalidate();
            }
            return showing;
        };
        let before = run.matched;
        let limit = run.ops.len() - usize::from(run.entering());
        let idle = before == run.ops.len();
        let mut entered = false;
        for &byte in bytes {
            if run.entering() && run.matched == limit && (run.cr || byte == b'\r') {
                // The predicted Enter's echo: a carriage return, then a line feed.
                match (run.cr, byte) {
                    (false, b'\r') => {
                        run.cr = true;
                        continue;
                    }
                    (true, b'\n') => {
                        entered = true;
                        break;
                    }
                    _ => {
                        // The line editor's own carriage return: with several keys in flight a
                        // state before the Enter can look like the last one for a moment.
                        run.cr = false;
                        if run.draw(b'\r', before).is_err() {
                            self.mismatch();
                            return showing;
                        }
                    }
                }
            }
            let bell = byte == 0x07 && run.bells > 0 && run.esc.is_empty();
            if (idle && !bell) || run.draw(byte, before).is_err() {
                self.mismatch();
                return showing;
            }
            // The earliest predicted state the row shows. Not final until the frame ends: the
            // echo of several keys passes through cursor positions of later keys.
            if run.esc.is_empty()
                && let Some(k) = (before + 1..=limit).find(|&k| run.shows(&run.lines[k]))
            {
                run.matched = k;
            }
        }
        if !entered && !run.cr {
            run.matched = (before + 1..=limit).find(|&k| run.shows(&run.lines[k])).unwrap_or(before);
        }
        let latencies: Vec<Duration> =
            run.ops.range(before..if entered { limit } else { run.matched }).map(|p| now.saturating_duration_since(p.sent_at)).collect();
        for latency in latencies {
            if self.echo_rtt.len() == ECHO_SAMPLES {
                self.echo_rtt.pop_front();
            }
            self.echo_rtt.push_back(latency);
        }
        let run = self.run.as_mut().expect("run");
        if entered {
            // The line was submitted as predicted. What follows is the program's.
            let echoed = run.ops.range(before..limit).any(|p| matches!(p.op, Op::Char(c) if c.is_ascii_graphic() && c != '*'));
            if echoed && self.confirmed {
                self.prove_line();
            }
            self.closing = false;
            let submitted = self.submitted();
            self.end_line(submitted);
            self.after_close();
            self.invalidate();
            return showing;
        }
        if !run.settled() {
            // An echo split across frames: hidden until it is complete.
            return showing;
        }
        let row = run.row;
        let live_ok = ctx.at_ground
            && ctx.cursor == (run.col, row)
            && run.drawn.iter().enumerate().all(|(i, &c)| {
                let live = cell_at(i as u16, row);
                live == Some(c) || (c == UNREADABLE && live.is_none())
            });
        if !live_ok {
            self.mismatch();
            return showing;
        }
        let echoed: Vec<u64> = run
            .ops
            .range(before..run.matched)
            .filter(|p| matches!(p.op, Op::Char(c) if c.is_ascii_graphic() && c != '*'))
            .map(|p| p.seq)
            .collect();
        let advanced = run.matched > before;
        if advanced {
            run.progress = Some(now);
        }
        if run.matched == run.ops.len() && advanced && !run.entering() {
            // Everything predicted is on screen: that is the line now.
            run.base = run.lines[run.matched].clone();
            run.lines = vec![run.base.clone()];
            run.ops.clear();
            run.matched = 0;
            run.progress = None;
        }
        if !echoed.is_empty() {
            if self.confirmed {
                self.prove_line();
            } else if self.proof_seq.is_none() {
                self.proof_seq = echoed.into_iter().min();
            }
        }
        self.confirm_proof();
        self.is_showing() != showing || (showing && advanced)
    }

    /// Drops predictions whose echo is overdue. Returns whether anything was dropped.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.fast_expire(now) {
            return true;
        }
        let wait = self.unechoed_wait();
        let floor = if self.confirmed && !self.trust_only {
            self.run.as_ref().and_then(|r| r.progress).or_else(|| self.tui.as_ref().and_then(|t| t.progress))
        } else {
            None
        };
        let late = |p: &Pending| {
            let sent = floor.map_or(p.sent_at, |t| p.sent_at.max(t));
            let acked = p.acked_at.map(|at| floor.map_or(at, |t| at.max(t)));
            now.saturating_duration_since(sent) >= wait || acked.is_some_and(|at| now.saturating_duration_since(at) >= UNMATCHED_AFTER_ACK)
        };
        let overdue = self.run.as_ref().is_some_and(|run| run.ops.iter().skip(run.matched).any(late));
        if overdue {
            let showing = self.is_showing();
            self.mismatch();
            return showing;
        }
        if self.tui.as_ref().is_some_and(|t| t.ops.iter().skip(t.matched).any(late)) {
            // The program did not draw the key where predicted (in time): back to its screen.
            let showing = self.is_showing();
            self.invalidate();
            return showing;
        }
        false
    }

    /// How long a key may wait for its echo after it was sent. At a remembered prompt, before
    /// anything on the line was echoed, no longer than twice the slowest recent echo.
    fn unechoed_wait(&self) -> Duration {
        match self.echo_rtt.iter().max() {
            Some(&slowest) if self.trust_only => (slowest * 2 + TRUSTED_SLACK).clamp(TRUSTED_MIN_WAIT, UNMATCHED_AFTER_SEND),
            _ => UNMATCHED_AFTER_SEND,
        }
    }

    /// When `expire` may next drop something.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.fast.is_some() {
            return self.fast_deadline();
        }
        let (pending, progress) = match (&self.run, &self.tui) {
            (Some(run), _) => (run.ops.iter().skip(run.matched), run.progress),
            (None, Some(t)) => (t.ops.iter().skip(t.matched), t.progress),
            (None, None) => return None,
        };
        let floor = if self.confirmed && !self.trust_only { progress } else { None };
        let wait = self.unechoed_wait();
        pending
            .flat_map(|p| {
                let sent = floor.map_or(p.sent_at, |t| p.sent_at.max(t));
                let acked = p.acked_at.map(|at| floor.map_or(at, |t| at.max(t)));
                [Some(sent + wait), acked.map(|at| at + UNMATCHED_AFTER_ACK)]
            })
            .flatten()
            .min()
    }

    /// What to draw over the authoritative grid: predicted cells and the predicted cursor.
    pub fn overlay(&self, ctx: &PredictContext) -> Option<Overlay> {
        if let Some(f) = &self.fast {
            return ((f.matched < f.ops.len() || f.ahead) && f.cols == ctx.cols && !ctx.scrolled).then(|| f.overlay());
        }
        if let Some(t) = &self.tui {
            return self.tui_overlay(t, ctx);
        }
        if !self.is_showing() || !self.mode.allows() || !ctx.allows() || !ctx.at_ground {
            return None;
        }
        let run = self.run.as_ref()?;
        if run.cols != ctx.cols {
            return None;
        }
        let shown = &run.lines[run.matched].text;
        let full = run.last();
        let (col0, row) = (run.start, run.row);
        let cells = (0..full.text.len().max(shown.len()))
            .filter(|&i| full.text.get(i) != shown.get(i))
            .map(|i| PredictedCell { col: col0 + i as u16, row, ch: full.text.get(i).copied().unwrap_or(' ') })
            .collect();
        if run.entering() {
            let scroll = row + 1 >= ctx.rows;
            return Some(Overlay { cells, cursor: (0, if scroll { row } else { row + 1 }), scroll, caret: false, instant: false });
        }
        Some(Overlay { cells, cursor: (col0 + full.point as u16, row), scroll: false, caret: false, instant: false })
    }

    /// A full-screen program's run: the predicted text over the confirmed one, the caret
    /// after it, and where the program hides its cursor, its own caret cell blanked.
    fn tui_overlay(&self, t: &Tui, ctx: &PredictContext) -> Option<Overlay> {
        if !self.is_showing() || self.mode != EchoMode::Application || ctx.allows() || !ctx.tui() || !ctx.at_ground || ctx.cols != t.cols {
            return None;
        }
        let shown = &t.texts[t.matched];
        let full = t.last();
        let cells = (0..=full.len().max(shown.len()))
            .filter(|&i| full.get(i) != shown.get(i) || (t.own_caret && i == shown.len()))
            .map(|i| PredictedCell { col: t.start + i as u16, row: t.row, ch: full.get(i).copied().unwrap_or(' ') })
            .collect();
        Some(Overlay { cells, cursor: (t.start + full.len() as u16, t.row), scroll: false, caret: t.own_caret, instant: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded::{
        BASH, BASH_START, BASH2, BASH2_START, CLAUDE, CLAUDE_START, CODEX, CODEX_START, HIST, HIST_START, HIST2, HIST2_START, TAB,
        TAB_START,
    };

    const RAW: u8 = 0;
    const COOKED: u8 = FLAG_ECHO | FLAG_ICANON;
    const SECRET: u8 = FLAG_ICANON;

    fn ctx(col: u16, row: u16) -> PredictContext {
        PredictContext {
            alt_screen: false,
            mouse_tracking: false,
            kitty_keyboard_flags: 0,
            scrolled: false,
            marked: false,
            cursor_visible: true,
            at_ground: true,
            held: false,
            cursor: (col, row),
            cols: 80,
            rows: 24,
            caret: None,
            tail_faint: false,
        }
    }

    /// A tiny remote screen: one row of text and a cursor.
    struct Screen {
        row: u16,
        cols: u16,
        text: Vec<char>,
        cursor: (u16, u16),
        output: Vec<u8>,
    }

    impl Screen {
        fn new(prompt: &str, row: u16) -> Self {
            let text: Vec<char> = prompt.chars().collect();
            Self { row, cols: 80, cursor: (text.len() as u16, row), text, output: prompt.as_bytes().to_vec() }
        }
        fn echo(&mut self, s: &str) {
            for c in s.chars() {
                if c == '\x7f' {
                    self.text.pop();
                    self.output.extend_from_slice(b"\x08 \x08");
                } else {
                    self.text.push(c);
                    let mut utf8 = [0; 4];
                    self.output.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
                }
            }
            self.cursor = (self.text.len() as u16, self.row);
        }
        fn reconcile(&mut self, p: &mut Predictor) -> bool {
            self.reconcile_at(p, Instant::now())
        }
        fn reconcile_at(&mut self, p: &mut Predictor, now: Instant) -> bool {
            let (text, row) = (&self.text, self.row);
            let c = PredictContext { cols: self.cols, ..ctx(self.cursor.0, self.cursor.1) };
            p.on_output(&std::mem::take(&mut self.output), &c, now, |c, r| {
                (r == row).then(|| text.get(c as usize).copied().unwrap_or(' '))
            })
        }
    }

    struct Rig {
        p: Predictor,
        seq: u64,
        now: Instant,
    }

    impl Rig {
        /// Attached, with one key already echoed and acknowledged (the ACK is positive).
        fn proven(flags: u8, screen: &mut Screen) -> Self {
            let mut rig = Rig { p: Predictor::new(), seq: 0, now: Instant::now() };
            rig.p.attach(true);
            rig.p.on_pty_state(flags, 0, rig.now);
            screen.reconcile(&mut rig.p);
            rig.key("x", screen);
            screen.echo("x");
            rig.ack(flags);
            screen.reconcile(&mut rig.p);
            // Two keys: the first is tracked hidden, its echo proves the epoch.
            rig.key("y", screen);
            rig.key("z", screen);
            assert!(!rig.p.is_showing(), "an unproven epoch shows nothing");
            screen.echo("y");
            rig.ack_through(rig.seq - 1, flags);
            screen.reconcile(&mut rig.p);
            assert!(rig.p.is_showing(), "the echo proved the epoch: the rest shows");
            screen.echo("z");
            rig.ack(flags);
            screen.reconcile(&mut rig.p);
            assert!(!rig.p.is_showing());
            rig
        }
        fn key(&mut self, s: &str, screen: &Screen) {
            self.seq += 1;
            let (text, row) = (&screen.text, screen.row);
            let c = PredictContext { cols: screen.cols, ..ctx(screen.cursor.0, screen.cursor.1) };
            self.p.on_input(self.seq, s.as_bytes(), &c, self.now, |col, r| {
                (r == row).then(|| text.get(col as usize).copied().unwrap_or(' '))
            });
        }
        fn key_ctx(&mut self, s: &str, c: PredictContext) {
            self.seq += 1;
            self.p.on_input(self.seq, s.as_bytes(), &c, self.now, |_, _| Some(' '));
        }
        fn ack(&mut self, flags: u8) {
            self.ack_through(self.seq, flags);
        }
        fn ack_through(&mut self, seq: u64, flags: u8) {
            self.p.on_pty_state(flags, seq, self.now);
        }
    }

    #[test]
    fn echo_mode_from_termios() {
        assert_eq!(EchoMode::from_bits(COOKED), EchoMode::Kernel);
        assert_eq!(EchoMode::from_bits(SECRET), EchoMode::NoEcho);
        assert_eq!(EchoMode::from_bits(RAW), EchoMode::Application);
        assert_eq!(EchoMode::from_bits(FLAG_ECHO), EchoMode::Application);
    }

    #[test]
    fn proven_epoch_predicts_and_echo_confirms_silently() {
        for flags in [COOKED, RAW] {
            let mut screen = Screen::new("$ ", 3);
            let mut rig = Rig::proven(flags, &mut screen);
            rig.key("l", &screen);
            rig.key("s", &screen);
            let c = ctx(screen.cursor.0, 3);
            let o = rig.p.overlay(&c).expect("predicted");
            let start = screen.cursor.0;
            assert_eq!(
                o.cells,
                vec![PredictedCell { col: start, row: 3, ch: 'l' }, PredictedCell { col: start + 1, row: 3, ch: 's' }]
            );
            assert_eq!(o.cursor, (start + 2, 3));
            // Partial echo: only the unechoed part stays drawn.
            screen.echo("l");
            screen.reconcile(&mut rig.p);
            let o = rig.p.overlay(&ctx(screen.cursor.0, 3)).unwrap();
            assert_eq!(o.cells, vec![PredictedCell { col: start + 1, row: 3, ch: 's' }]);
            screen.echo("s");
            rig.ack(flags);
            screen.reconcile(&mut rig.p);
            assert!(rig.p.overlay(&ctx(screen.cursor.0, 3)).is_none(), "fully echoed: nothing left to draw");
        }
    }

    #[test]
    fn password_prompt_with_echo_off_never_shows_a_key() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        // Enter starts a new epoch, then a canonical password reader disables ECHO.
        rig.key("\r", &screen);
        rig.ack(SECRET);
        let mut prompt = Screen::new("Password: ", 1);
        prompt.reconcile(&mut rig.p);
        for k in ["h", "u", "n", "t", "e", "r", "2"] {
            rig.key(k, &prompt);
            assert!(rig.p.overlay(&ctx(prompt.cursor.0, 1)).is_none(), "secret key {k} drawn");
        }
        // Even an ACK carrying a stale echo-on sample cannot reveal them: nothing was echoed.
        rig.ack(COOKED);
        prompt.reconcile(&mut rig.p);
        rig.key("x", &prompt);
        assert!(rig.p.overlay(&ctx(prompt.cursor.0, 1)).is_none());
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn a_key_drawn_at_a_prompt_that_turns_out_silent_or_masked_is_removed_at_once() {
        // False negative: at a remembered prompt the first keys are drawn before the
        // client can know the program reads a secret. As soon as it knows, nothing
        // predicted stays on screen.
        // A canonical no-echo sample (getpass, ssh, `read -s`) arrives.
        let (mut rig, screen) = trusted_prompt();
        rig.key("h", &screen);
        rig.key("u", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_some());
        rig.ack(SECRET);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none(), "removed when the sample arrives");
        assert!(!rig.p.is_showing());
        assert!(rig.p.trusted.is_empty());
        rig.key("n", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none(), "and nothing after it is drawn");
        // The program masks the key.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("h", &screen);
        rig.key("u", &screen);
        screen.draw(b"*", "$ *", 3);
        assert!(screen.reconcile(&mut rig.p), "the drawn keys change: removed");
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());
        assert!(rig.p.trusted.is_empty());
        rig.key("n", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());
        // Nothing comes back at all: removed at the echo deadline.
        let (mut rig, screen) = trusted_prompt();
        rig.key("h", &screen);
        let due = rig.p.next_deadline().expect("a deadline");
        assert!(rig.p.expire(due));
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());
        assert!(rig.p.trusted.is_empty());
    }

    #[test]
    fn keys_hidden_wrongly_show_as_soon_as_the_remote_echoes_them() {
        // False positive: the client holds keys back (a stale no-echo sample) but the line
        // editor echoes them. The authoritative screen shows them; no overlay hides or
        // blanks any of it.
        use crate::vt::Vt;
        let mut vt = Vt::new(80, 24);
        let now = Instant::now();
        let live = |vt: &Vt| PredictContext { cursor: vt.cursor_xy(), at_ground: vt.at_ground(), ..ctx(0, 0) };
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"$ ");
        p.on_pty_state(SECRET, 0, now);
        for (i, k) in "ls".bytes().enumerate() {
            p.on_input(i as u64 + 1, &[k], &live(&vt), now, |c, r| vt.prediction_char(c, r));
            assert!(p.overlay(&live(&vt)).is_none());
        }
        vt.write(b"ls");
        p.on_output(b"ls", &live(&vt), now, |c, r| vt.prediction_char(c, r));
        p.on_pty_state(RAW, 2, now);
        assert!(p.overlay(&live(&vt)).is_none());
        assert_eq!((vt.prediction_char(2, 0), vt.prediction_char(3, 0)), (Some('l'), Some('s')));
        assert_eq!(vt.cursor_xy(), (4, 0));
        // A predicted erase the remote does not do: the real character is what shows.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("a", &screen);
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x7f", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap().cells, vec![PredictedCell { col: 2, row: 1, ch: ' ' }]);
        screen.draw(b"*", "$ a*", 4);
        screen.reconcile(&mut rig.p);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none(), "no stale blank over 'a'");
    }

    #[test]
    fn no_echo_termios_wins_over_any_echo_proof() {
        // Even if the screen shows the keys where they would be predicted, ICANON without
        // ECHO is secret input: nothing is tracked or drawn.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.ack(SECRET);
        for k in ["a", "b", "c"] {
            rig.key(k, &screen);
            screen.echo(k);
            rig.ack(SECRET);
            screen.reconcile(&mut rig.p);
            rig.key("d", &screen);
            assert!(rig.p.run.is_none(), "a run started in the no-echo state");
            assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none());
        }
    }

    #[test]
    fn quiet_switch_to_no_echo_after_enter_shows_nothing() {
        // The program turns ECHO off without printing anything and without a fresh sample.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("\r", &screen);
        screen.echo(""); // no output at all
        for k in ["s", "e", "c"] {
            rig.key(k, &screen);
            // Only the predicted Enter shows (the cursor on the next row), never the keys after it.
            let o = rig.p.overlay(&ctx(screen.cursor.0, 0));
            assert!(o.as_ref().is_none_or(|o| o.cells.is_empty() && o.cursor == (0, 1)), "drew {k}: {o:?}");
        }
        // The Enter is never echoed: it is dropped, and the keys stay hidden.
        assert!(rig.p.expire(rig.now + UNMATCHED_AFTER_SEND));
        rig.ack(COOKED);
        rig.key("x", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none());
    }

    #[test]
    fn raw_mode_password_that_masks_or_hides_never_proves_an_epoch() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(RAW, &mut screen);
        rig.key("\r", &screen);
        rig.ack(RAW);
        let mut prompt = Screen::new("Password: ", 1);
        prompt.reconcile(&mut rig.p);
        // Masked: each key is echoed as '*'.
        rig.key("a", &prompt);
        rig.key("b", &prompt);
        prompt.echo("*");
        rig.ack_through(rig.seq - 1, RAW);
        prompt.reconcile(&mut rig.p);
        rig.key("c", &prompt);
        assert!(!rig.p.is_showing());
        assert!(rig.p.overlay(&ctx(prompt.cursor.0, 1)).is_none());
        // A password starting with '*' echoed as '*' still proves nothing.
        let mut rig2 = Rig::proven(RAW, &mut screen);
        rig2.key("\r", &screen);
        rig2.ack(RAW);
        let mut p2 = Screen::new("Password: ", 1);
        p2.reconcile(&mut rig2.p);
        rig2.key("*", &p2);
        rig2.key("k", &p2);
        p2.echo("*");
        rig2.ack_through(rig2.seq - 1, RAW);
        p2.reconcile(&mut rig2.p);
        assert!(!rig2.p.is_showing(), "a '*' echo is a mask, not proof");
    }

    #[test]
    fn mismatch_rolls_back_everything() {
        let mut screen = Screen::new("$ ", 2);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.key("b", &screen);
        assert!(rig.p.is_showing());
        screen.echo("X");
        assert!(screen.reconcile(&mut rig.p), "rollback changes what is drawn");
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 2)).is_none());
        // The epoch is unproven again and 'b' is still in flight: the next key is hidden.
        rig.key("c", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 2)).is_none());
    }

    #[test]
    fn a_matching_cell_needs_the_ack_for_its_key_to_prove_an_epoch() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(RAW, &mut screen);
        screen.output.extend_from_slice(b"\x07");
        screen.reconcile(&mut rig.p);
        rig.key("a", &screen);
        let a = rig.seq;
        rig.key("b", &screen);
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
        rig.ack_through(a - 1, RAW);
        assert!(!rig.p.is_showing(), "an old positive ACK cannot prove the new key");
        rig.ack_through(a, RAW);
        assert!(rig.p.is_showing());
    }

    #[test]
    fn a_frame_with_the_right_cursor_and_cell_can_still_be_a_redraw() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(RAW, &mut screen);
        rig.key("a", &screen);
        rig.key("b", &screen);
        screen.output.extend_from_slice(b"\x1b7\x1b[2J\x1b8");
        screen.echo("a");
        rig.ack(RAW);
        assert!(screen.reconcile(&mut rig.p));
        assert!(!rig.p.is_showing(), "a redraw must drop even predictions with matching cells");
    }

    #[test]
    fn an_unchanged_frame_cannot_confirm_unreceived_input_or_an_erase() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.key("\x7f", &screen);
        rig.ack(COOKED);
        assert!(rig.p.is_showing());
        assert!(!screen.reconcile(&mut rig.p));
        assert!(rig.p.is_showing(), "no echo has arrived for either edit");
        let start = screen.cursor.0;

        screen.echo("a");
        screen.reconcile(&mut rig.p);
        assert_eq!(rig.p.overlay(&ctx(start + 1, 0)).unwrap().cells[0].ch, ' ');
        rig.p.on_output(b"\x08\x1b", &PredictContext { at_ground: false, ..ctx(start, 0) }, rig.now, |_, _| Some('a'));
        assert!(!rig.p.is_showing(), "do not draw over a partially received erase");
        assert!(rig.p.next_deadline().is_some(), "its echo has not finished");
        rig.p.on_output(b"[K", &ctx(start, 0), rig.now, |_, _| Some(' '));
        assert!(rig.p.next_deadline().is_none());
    }

    #[test]
    fn cursor_leaving_the_row_or_a_redraw_rolls_back() {
        let mut screen = Screen::new("$ ", 2);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        screen.cursor = (0, 5); // full-screen redraw moved the cursor
        screen.output.extend_from_slice(b"\x1b[6;1H");
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn unsolicited_output_while_idle_starts_a_new_epoch() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        let mut other = Screen::new("Password: ", 4);
        other.reconcile(&mut rig.p);
        rig.ack(COOKED);
        rig.key("a", &other);
        assert!(rig.p.overlay(&ctx(other.cursor.0, 4)).is_none());
    }

    #[test]
    fn control_keys_and_pastes_start_a_new_epoch() {
        for k in ["\t", "\x1b", "\x1b[A", "\x03", "\x04", "pasted text", "é"] {
            let mut screen = Screen::new("$ ", 0);
            let mut rig = Rig::proven(COOKED, &mut screen);
            rig.key("a", &screen);
            assert!(rig.p.is_showing());
            rig.key(k, &screen);
            assert!(!rig.p.is_showing(), "{k:?} must drop predictions");
            rig.ack(COOKED);
            rig.key("b", &screen);
            assert!(!rig.p.is_showing(), "{k:?} must start an unproven epoch");
        }
    }

    #[test]
    fn backspace_is_predicted_only_within_the_run() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        let start = screen.cursor.0;
        rig.key("a", &screen);
        rig.key("b", &screen);
        rig.key("\x7f", &screen);
        let o = rig.p.overlay(&ctx(start, 0)).unwrap();
        assert_eq!(o.cells, vec![PredictedCell { col: start, row: 0, ch: 'a' }]);
        assert_eq!(o.cursor, (start + 1, 0));
        // The echo can land in between: 'a' and 'b' are on screen, the erase is not yet.
        screen.echo("ab");
        screen.reconcile(&mut rig.p);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 0)).unwrap();
        assert_eq!(o.cells, vec![PredictedCell { col: start + 1, row: 0, ch: ' ' }], "a predicted erase blanks the cell");
        assert_eq!(o.cursor, (start + 1, 0));
        screen.echo("\x7f");
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
        // Echoed text of the line is erased at once too, but never the text before the line's start.
        rig.key("\x7f", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 0)).unwrap().cursor, (start, 0));
        rig.key("\x7f", &screen);
        rig.key("\x7f", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 0)).unwrap().cursor, (start - 2, 0), "the run began after 'x'");
        // 'x' was typed before the run began: it is the line's, and bash erases it. The run
        // does not know what is left of its start, so the key is sent as usual.
        rig.key("\x7f", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none(), "not a bell: the line goes on to the left");
        assert!(rig.p.run.is_none());
    }

    #[test]
    fn keys_reaching_past_the_start_of_an_unknown_line_are_not_predicted() {
        for k in ["\x7f", "\x17", "\x15", "\x01", "\x1b[D", "\x1bb", "\x1b\x7f", "\x14"] {
            let mut screen = Screen::new("$ ", 0);
            let mut rig = Rig::proven(RAW, &mut screen);
            assert!(!rig.p.run.as_ref().unwrap().whole, "the run began after 'x'");
            // The run holds "yz"; to its start, then the key.
            rig.key("\x02", &screen);
            rig.key("\x02", &screen);
            assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 0)).map(|o| o.cursor), Some((3, 0)));
            rig.key(k, &screen);
            assert!(rig.p.run.is_none(), "{k:?}");
            assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none(), "{k:?}");
        }
        // At a line's start (its first key at an unknown prompt) they are bells.
        let mut rig = Rig { p: Predictor::new(), seq: 0, now: Instant::now() };
        rig.p.attach(true);
        rig.p.on_pty_state(RAW, 0, rig.now);
        let screen = Screen::new("? ", 0);
        rig.seq += 1;
        rig.p.on_unpredicted_input(rig.seq, b"");
        rig.p.line_typed = false;
        rig.p.hist_pos = Some(0);
        rig.ack(RAW);
        rig.key("\x7f", &screen);
        assert!(rig.p.run.as_ref().is_some_and(|r| r.whole && r.bells == 1));
        // A cursor with text to its right does not start an unknown line.
        let mut screen = Screen::new("$ ab", 0);
        screen.cursor = (2, 0);
        let mut rig = Rig { p: Predictor::new(), seq: 0, now: Instant::now() };
        rig.p.attach(true);
        rig.p.on_pty_state(RAW, 0, rig.now);
        rig.seq = 1;
        rig.p.on_unpredicted_input(1, b"");
        rig.ack(RAW);
        rig.key("x", &screen);
        assert!(rig.p.run.is_none());
    }

    #[test]
    fn screen_modes_tuis_and_last_column_suppress() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        let base = ctx(screen.cursor.0, 0);
        let cases = [
            PredictContext { alt_screen: true, ..base },
            PredictContext { mouse_tracking: true, ..base },
            PredictContext { kitty_keyboard_flags: 1, ..base },
            PredictContext { scrolled: true, ..base },
            PredictContext { marked: true, ..base },
            PredictContext { cursor_visible: false, ..base },
        ];
        for c in cases {
            rig.key_ctx("a", c);
            assert!(rig.p.overlay(&c).is_none(), "{c:?}");
        }
        // A context change after predicting drops them.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        assert!(rig.p.on_output(b"a", &PredictContext { alt_screen: true, ..ctx(screen.cursor.0, 0) }, rig.now, |_, _| Some('a')));
        assert!(!rig.p.is_showing());
        // A screen that was resized cannot reconcile an old prediction.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        assert!(rig.p.on_output(b"a", &PredictContext { cols: 40, ..ctx(screen.cursor.0, 0) }, rig.now, |_, _| Some('a')));
        // Never predicts into the last column: wrapping is the remote's.
        let mut screen = Screen::new("$ ", 0);
        screen.cols = 8;
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        assert!(rig.p.is_showing());
        rig.key("b", &screen);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn a_hidden_cursor_program_whose_redraw_never_shows_the_key_is_never_predicted() {
        // A full-screen program with a hidden cursor that answers every key with a redraw
        // where the key is not at the caret: the screen model never sees its echo, so the
        // epoch is never proven (the recorded Claude Code and Codex sessions below are).
        let mut p = Predictor::new();
        p.attach(true);
        let now = Instant::now();
        let tui = PredictContext { cursor_visible: false, ..ctx(4, 10) };
        p.on_pty_state(RAW, 0, now);
        let mut seq = 0;
        for k in "hello".chars() {
            seq += 1;
            p.on_input(seq, k.to_string().as_bytes(), &tui, now, |_, _| Some(' '));
            p.on_pty_state(RAW, seq, now);
            p.on_output(b"\x1b[3A\x1b[J", &tui, now, |_, _| Some('x'));
            assert!(p.overlay(&tui).is_none());
            assert!(p.overlay(&PredictContext { cursor_visible: true, ..tui }).is_none());
        }
        // Visible-cursor variant: Ink redraws the box (cursor jumps rows) after each key.
        let mut screen = Screen::new("> ", 10);
        let mut rig = Rig::proven(RAW, &mut screen);
        rig.key("h", &screen);
        assert!(rig.p.is_showing());
        screen.cursor = (0, 7); // erase-lines redraw moves up
        screen.output.extend_from_slice(b"\x1b[3A\x1b[J");
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing(), "a redraw the predictor cannot model rolls back");
    }

    #[test]
    fn acks_lost_reordered_or_bogus() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        let high = rig.seq;
        // Reordered: an older ACK after a newer one never moves the watermark back.
        rig.p.on_pty_state(COOKED, high - 2, rig.now);
        assert_eq!(rig.p.ack_seq, high);
        // Duplicates are harmless.
        rig.p.on_pty_state(COOKED, high, rig.now);
        rig.key("a", &screen);
        assert!(rig.p.is_showing());
        // An ACK for keys never sent: trust nothing.
        rig.p.on_pty_state(COOKED, rig.seq + 5, rig.now);
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.mode, EchoMode::Unknown);
        assert_eq!(rig.p.ack_seq, 0);

        // Lost: the echo never comes. The prediction is dropped after its deadline.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        let t0 = rig.now;
        assert_eq!(rig.p.next_deadline(), Some(t0 + UNMATCHED_AFTER_SEND));
        assert!(!rig.p.expire(t0 + Duration::from_millis(100)));
        assert!(rig.p.expire(t0 + UNMATCHED_AFTER_SEND));
        assert!(!rig.p.is_showing());
        // Acknowledged but never echoed: dropped sooner.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.ack(COOKED);
        assert!(rig.p.expire(rig.now + UNMATCHED_AFTER_ACK));

        // Out-of-order sequences on input are not modeled.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.p.on_input(rig.seq, b"b", &ctx(screen.cursor.0, 0), rig.now, |_, _| Some(' '));
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn a_stale_echo_on_sample_cannot_replace_an_echo_off_sample() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        let previous = rig.seq;
        rig.key("b", &screen);
        rig.ack(SECRET);
        rig.ack_through(previous, COOKED);
        assert_eq!(rig.p.mode, EchoMode::NoEcho);
        rig.key("c", &screen);
        assert!(rig.p.run.is_none());
        // State changes can legitimately share a watermark on this ordered stream.
        rig.ack_through(previous + 1, COOKED);
        assert_eq!(rig.p.mode, EchoMode::Kernel);
    }

    #[test]
    fn out_of_order_echo_drops_the_run_even_when_both_keys_were_acked() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.key("b", &screen);
        rig.ack(COOKED);
        screen.echo("b");
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        rig.ack(COOKED);
        rig.key("c", &screen);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn keys_in_flight_after_a_rollback_block_a_new_run_until_acknowledged() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("\x03", &screen); // in flight, untracked
        let enter = rig.seq;
        rig.key("a", &screen); // the cursor here is stale (still on the old row)
        rig.key("b", &screen);
        assert!(rig.p.run.is_none(), "no run while Enter is unacknowledged");
        let mut next = Screen::new("$ ", 1);
        rig.ack_through(enter, COOKED);
        next.reconcile(&mut rig.p);
        // 'a' and 'b' are still unacknowledged: still no run from a stale origin.
        rig.key("c", &next);
        assert!(rig.p.run.is_none());
        next.echo("abc");
        rig.ack(COOKED);
        next.reconcile(&mut rig.p);
        rig.key("d", &next);
        assert!(rig.p.run.is_some());
    }

    #[test]
    fn line_lost_and_relay_invalidation_stop_prediction() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.p.line_lost();
        assert!(!rig.p.is_showing());
        rig.key("b", &screen);
        assert!(!rig.p.is_showing());

        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.p.on_pty_state(0, 0, rig.now); // the relay lost its line
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.mode, EchoMode::Unknown);
        assert_eq!(rig.p.ack_seq, 0);
    }

    #[test]
    fn older_cores_and_unconfirmed_relays_never_predict() {
        // regina 0.1.19: no regina_echo, input goes as DATA (seq 0), no PTY_STATE.
        let mut p = Predictor::new();
        p.attach(false);
        let now = Instant::now();
        p.on_pty_state(COOKED, 0, now);
        for k in "echo hi".bytes() {
            p.on_input(0, &[k], &ctx(2, 0), now, |_, _| Some(' '));
            p.on_output(b" ", &ctx(2, 0), now, |_, _| Some(' '));
        }
        assert!(!p.is_showing());
        assert!(p.overlay(&ctx(2, 0)).is_none());

        // A regina core relaying to an old hop: sequenced locally, but never acknowledged.
        let mut p = Predictor::new();
        p.attach(true);
        p.on_pty_state(COOKED, 0, now);
        let mut col = 2;
        for (i, k) in "echo hi".chars().enumerate() {
            p.on_input(i as u64 + 1, k.to_string().as_bytes(), &ctx(col, 0), now, |_, _| Some(' '));
            col += 1;
            p.on_pty_state(COOKED, 0, now);
            p.on_output(k.to_string().as_bytes(), &ctx(col, 0), now, |_, _| Some(k));
            assert!(p.overlay(&ctx(col, 0)).is_none());
        }

        // Disabled by the setting (or a local terminal): never.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.p.attach(false);
        rig.seq = 0;
        rig.p.on_pty_state(COOKED, 0, rig.now);
        rig.key("a", &screen);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn attach_resets_sequences_and_trust() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        rig.p.attach(true);
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.mode, EchoMode::Unknown);
        assert_eq!((rig.p.ack_seq, rig.p.sent_seq), (0, 0));
        rig.seq = 0;
        rig.key("b", &screen);
        assert!(rig.p.run.is_none(), "no positive ACK on the new attachment yet");
    }

    // ---- Line editing, trusted prompts and Enter ----

    impl Screen {
        /// The remote printed `out`, leaving `text` on the row and the cursor at `col`.
        fn draw(&mut self, out: &[u8], text: &str, col: u16) {
            self.output.extend_from_slice(out);
            self.text = text.chars().collect();
            self.cursor = (col, self.row);
        }
    }

    /// Attached at a bash prompt (`$ ` on row 0, readline: ECHO and ICANON off),
    /// with one line typed, proven, submitted, and the next prompt on row 1.
    fn trusted_prompt() -> (Rig, Screen) {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig { p: Predictor::new(), seq: 0, now: Instant::now() };
        rig.p.attach(true);
        rig.p.on_pty_state(FLAG_ECHO, 0, rig.now);
        screen.reconcile(&mut rig.p);
        for k in ["l", "s"] {
            rig.key(k, &screen);
            screen.echo(k);
            screen.reconcile(&mut rig.p);
            rig.ack(RAW);
        }
        assert!(rig.p.line_proven, "the echo of 'l' and its ACK proved the line");
        rig.key("\r", &screen);
        let mut next = Screen::new("$ ", 1);
        next.output = b"\r\nfile\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert_eq!(rig.p.trusted, vec![("$ ".chars().collect::<Vec<_>>(), EchoMode::Application)]);
        (rig, next)
    }

    #[test]
    fn first_key_after_a_proven_line_shows_at_once() {
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("x", &screen);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).expect("the first key of the new line");
        assert_eq!(o.cells, vec![PredictedCell { col: 2, row: 1, ch: 'x' }]);
        // Its echo confirms it silently; the next keys follow.
        screen.echo("x");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        rig.key("y", &screen);
        assert!(rig.p.is_showing());
    }

    #[test]
    fn a_trusted_first_key_that_is_not_echoed_rolls_back_and_forgets_the_prompt() {
        // Mismatch: the program at the same prompt answered with something else.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("x", &screen);
        screen.draw(b"*", "$ *", 3);
        assert!(screen.reconcile(&mut rig.p));
        assert!(!rig.p.is_showing());
        assert!(rig.p.trusted.is_empty());
        // Silence: the echo never comes.
        let (mut rig, screen) = trusted_prompt();
        rig.key("x", &screen);
        assert!(rig.p.expire(rig.now + UNMATCHED_AFTER_SEND));
        assert!(rig.p.trusted.is_empty());
    }

    #[test]
    fn first_key_after_a_password_prompt_stays_hidden() {
        let (mut rig, screen) = trusted_prompt();
        // `sudo ls`: proven, submitted.
        for k in "sudo ls".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        let mut screen = screen;
        screen.echo("sudo ls");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        // sudo reads the password with ECHO and ICANON off, like readline.
        let mut prompt = Screen::new("[sudo] password for pe: ", 2);
        prompt.output = b"\r\n[sudo] password for pe: ".to_vec();
        prompt.reconcile(&mut rig.p);
        rig.ack(RAW);
        for k in ["h", "u", "n", "t", "e", "r"] {
            rig.key(k, &prompt);
            assert!(rig.p.overlay(&ctx(prompt.cursor.0, 2)).is_none(), "secret key {k} drawn");
        }
        rig.ack(RAW);
        rig.key("\r", &prompt);
        assert!(rig.p.trusted.is_empty(), "keys typed and never echoed: no prompt is trusted any more");
        // Back at the shell prompt, even the very same one: the first key waits for its echo.
        let mut shell = Screen::new("$ ", 3);
        shell.output = b"\r\n$ ".to_vec();
        shell.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("x", &shell);
        assert!(rig.p.overlay(&ctx(shell.cursor.0, 3)).is_none());
    }

    #[test]
    fn a_prompt_that_is_not_remembered_or_a_no_echo_sample_keeps_the_first_key_hidden() {
        let (mut rig, _) = trusted_prompt();
        let other = Screen::new("Password: ", 1);
        rig.key("x", &other);
        assert!(rig.p.overlay(&ctx(other.cursor.0, 1)).is_none());

        let (mut rig, screen) = trusted_prompt();
        rig.p.on_pty_state(FLAG_ICANON, rig.seq, rig.now);
        assert!(rig.p.trusted.is_empty(), "a canonical no-echo sample forgets every prompt");
        rig.ack(RAW);
        rig.key("x", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());

        // Masked: keys echoed as '*' never prove the line, so its Enter forgets the prompts.
        let (mut rig, mut screen) = trusted_prompt();
        let mut masked = Screen::new("Passphrase: ", 1);
        masked.output = b"\x1b[2K\rPassphrase: ".to_vec();
        masked.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("a", &masked);
        masked.draw(b"*", "Passphrase: *", 13);
        masked.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &masked);
        assert!(rig.p.trusted.is_empty());
        screen.output.clear();
        let _ = &mut screen;
    }

    #[test]
    fn backspace_over_echoed_text() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in ["e", "c", "h", "o"] {
            rig.key(k, &screen);
            screen.echo(k);
            screen.reconcile(&mut rig.p);
            rig.ack(RAW);
        }
        // All four are the remote's now. Backspace erases them at once.
        rig.key("\x7f", &screen);
        rig.key("\x7f", &screen);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cells, vec![PredictedCell { col: 4, row: 1, ch: ' ' }, PredictedCell { col: 5, row: 1, ch: ' ' }]);
        assert_eq!(o.cursor, (4, 1));
        // readline: "\b \b" at the end of the line.
        screen.draw(b"\x08 \x08\x08 \x08", "$ ec", 4);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        // Never into the prompt: at the line's start, Backspace only rings the bell.
        rig.key("\x7f", &screen);
        rig.key("\x7f", &screen);
        rig.key("\x7f", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap().cursor, (2, 1));
        screen.draw(b"\x08\x1b[K\x08\x1b[K\x07", "$ ", 2);
        screen.reconcile(&mut rig.p);
        assert!(rig.p.run.is_some(), "the bell was expected");
    }

    #[test]
    fn backspace_mismatch_rolls_back() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in ["a", "b"] {
            rig.key(k, &screen);
            screen.echo(k);
            screen.reconcile(&mut rig.p);
            rig.ack(RAW);
        }
        rig.key("\x7f", &screen);
        assert!(rig.p.is_showing());
        // vi command mode (or another editor) answers Backspace by moving left only.
        screen.draw(b"\x08", "$ ab", 3);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing(), "a cursor move is not the predicted erase");
        assert!(rig.p.expire(rig.now + UNMATCHED_AFTER_ACK) || rig.p.run.is_none());
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none(), "no stale erase left drawn");
    }

    #[test]
    fn ctrl_w_over_words_and_trailing_spaces() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in "echo foo  bar  ".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("echo foo  bar  ");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        // Trailing spaces, then the word: "bar  " goes.
        rig.key("\x17", &screen);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cursor, (12, 1));
        // Again: "foo  " goes, before the echo of the first.
        rig.key("\x17", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap().cursor, (7, 1));
        // readline's own bytes, from bash 5: backspaces, then erase to the end of the line.
        screen.draw(b"\x08\x08\x08\x08\x08\x1b[K", "$ echo foo  ", 12);
        screen.reconcile(&mut rig.p);
        assert!(rig.p.is_showing(), "the second word is still predicted");
        screen.draw(b"\x08\x08\x08\x08\x08\x1b[K", "$ echo ", 7);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        assert!(rig.p.run.is_some());
    }

    #[test]
    fn ctrl_w_mismatch_rolls_back() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in "a bc".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("a bc");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x17", &screen);
        assert!(rig.p.is_showing());
        // Another editor erased one character only.
        screen.draw(b"\x08 \x08", "$ a b", 5);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing(), "an echo it cannot settle hides the prediction at once");
        rig.p.expire(rig.now + UNMATCHED_AFTER_ACK);
        assert!(rig.p.run.is_none(), "and drops it when overdue");
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());
    }

    #[test]
    fn kernel_line_discipline_erases_words_and_lines() {
        // `cat`: cooked mode, the kernel echoes WERASE and KILL as "\b \b" per character.
        let mut screen = Screen::new("", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        for k in [" ", "a", "b"] {
            rig.key(k, &screen);
            screen.echo(k);
            screen.reconcile(&mut rig.p);
            rig.ack(COOKED);
        }
        rig.key("\x17", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 0)).unwrap().cursor, (4, 0));
        screen.draw(b"\x08 \x08\x08 \x08", "xyz ", 4);
        screen.reconcile(&mut rig.p);
        rig.ack(COOKED);
        // The kernel's KILL takes the whole line, 'x' too, which was typed before the run began.
        rig.key("\x15", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none(), "the run does not know where the line starts");
        // Readline-only keys are not the kernel's: not predicted in cooked mode.
        let (mut rig2, screen2) = {
            let mut s = Screen::new("", 0);
            (Rig::proven(COOKED, &mut s), s)
        };
        rig2.key("\x01", &screen2);
        assert!(!rig2.p.is_showing());
    }

    #[test]
    fn cursor_moves_and_edits_follow_readline() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in "ab cd".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("ab cd");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        let cursor = |rig: &Rig, s: &Screen| rig.p.overlay(&ctx(s.cursor.0, 1)).map(|o| o.cursor);
        rig.key("\x1bb", &screen); // Alt+B: start of "cd"
        assert_eq!(cursor(&rig, &screen), Some((5, 1)));
        rig.key("\x02", &screen); // Ctrl+B
        assert_eq!(cursor(&rig, &screen), Some((4, 1)));
        rig.key("X", &screen); // insert in the middle
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cursor, (5, 1));
        assert_eq!(o.cells.iter().map(|c| c.ch).collect::<String>(), "X cd");
        // bash 5's bytes for those three keys.
        screen.draw(b"\x08\x08\x08", "$ ab cd", 5);
        screen.draw(b"\x08", "$ ab cd", 4);
        screen.draw(b"\x1b[1@X", "$ abX cd", 5);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        rig.key("\x01", &screen); // Ctrl+A
        assert_eq!(cursor(&rig, &screen), Some((2, 1)));
        rig.key("\x0b", &screen); // Ctrl+K
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cells.len(), 6, "the whole line blanked");
        screen.draw(b"\r$ \x1b[K", "$ ", 2);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        assert!(rig.p.run.is_some());
    }

    #[test]
    fn line_editing_keys_change_the_line_like_readline() {
        let line = |s: &str, p: usize| Line { text: s.chars().collect(), point: p };
        let app = EchoMode::Application;
        type Case = (&'static [u8], (&'static str, usize), (&'static str, usize));
        let cases: &[Case] = &[
            (b"\x7f", ("abc", 2), ("ac", 1)),
            (b"\x08", ("abc", 3), ("ab", 2)),
            (b"\x04", ("abc", 1), ("ac", 1)),
            (b"\x1b[3~", ("abc", 0), ("bc", 0)),
            (b"\x17", ("echo foo  bar  ", 15), ("echo foo  ", 10)),
            (b"\x17", ("a b-c", 5), ("a ", 2)),
            (b"\x15", ("abc def", 4), ("def", 0)),
            (b"\x0b", ("abc def", 4), ("abc ", 4)),
            (b"\x14", ("abcd", 2), ("acbd", 3)),
            (b"\x14", ("abcd", 4), ("abdc", 4)),
            (b"\x1b[D", ("ab", 2), ("ab", 1)),
            (b"\x06", ("ab", 1), ("ab", 2)),
            (b"\x1bOH", ("ab", 2), ("ab", 0)),
            (b"\x05", ("ab", 0), ("ab", 2)),
            (b"\x1bb", ("foo bar-baz", 11), ("foo bar-baz", 8)),
            (b"\x1bf", ("foo bar-baz", 0), ("foo bar-baz", 3)),
            (b"\x1bd", ("foo bar", 3), ("foo", 3)),
            (b"\x1b\x7f", ("foo bar-baz", 11), ("foo bar-", 8)),
        ];
        for (key, from, to) in cases {
            let op = classify(key, app).unwrap_or_else(|| panic!("{key:?} not classified"));
            assert_eq!(line(from.0, from.1).apply(op, app), Some(line(to.0, to.1)), "{key:?} on {from:?}");
        }
        // Keys that would only ring the bell are not predictions.
        for (key, from) in [(&b"\x7f"[..], ("ab", 0)), (b"\x04", ("ab", 2)), (b"\x04", ("", 0)), (b"\x1b[C", ("ab", 2)), (b"\x15", ("ab", 0))] {
            let op = classify(key, app).unwrap();
            assert_eq!(line(from.0, from.1).apply(op, app), None, "{key:?}");
        }
        // Remote-dependent keys are never classified.
        for key in [&b"\x12"[..], b"\x03", b"\x0c", b"\x19", b"\n"] {
            assert_eq!(classify(key, app), None, "{key:?}");
        }
    }

    #[test]
    fn enter_moves_to_the_next_row_and_is_confirmed_by_its_echo() {
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("l", &screen);
        rig.key("s", &screen);
        rig.key("\r", &screen);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cursor, (0, 2));
        assert!(!o.scroll);
        assert_eq!(o.cells.len(), 2, "the typed keys are drawn too");
        // A key typed after Enter belongs to the next line: never drawn on this one.
        rig.key("x", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap().cells.len(), 2);
        screen.draw(b"ls\r\n\x1b[?2004l\rfile\r\n\x1b[?2004h$ ", "$ ", 2);
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
        assert!(rig.p.trusted.len() == 1, "the line was proven: its prompt stays trusted");
        assert!(rig.p.line_typed, "'x' was typed on the new line");
    }

    #[test]
    fn enter_on_the_last_row_scrolls_and_rolls_back_on_mismatch() {
        let (mut rig, mut screen) = trusted_prompt();
        let last = PredictContext { rows: 2, ..ctx(screen.cursor.0, 1) };
        rig.key("a", &screen);
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        let o = rig.p.overlay(&last).unwrap();
        assert!(o.scroll);
        assert_eq!(o.cursor, (0, 1));
        // The remote answered with something other than a newline: rolled back.
        screen.draw(b"\x07", "$ a", 3);
        screen.reconcile(&mut rig.p);
        assert!(rig.p.overlay(&last).is_none());
        assert!(rig.p.run.is_none());
    }

    #[test]
    fn enter_is_not_predicted_mid_line_unproven_or_in_no_echo() {
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("a", &screen);
        rig.key("b", &screen);
        screen.echo("ab");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x02", &screen);
        rig.key("\r", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none_or(|o| o.cursor != (0, 2)), "readline redraws the rest first");
        // Unproven: a prompt nobody remembers.
        let mut rig = Rig { p: Predictor::new(), seq: 0, now: Instant::now() };
        rig.p.attach(true);
        let s = Screen::new("? ", 0);
        rig.p.on_pty_state(FLAG_ECHO, 0, rig.now);
        rig.key("y", &s);
        rig.key("\r", &s);
        assert!(rig.p.overlay(&ctx(s.cursor.0, 0)).is_none());
    }

    /// Replays a recorded bash session through the real terminal engine: keys as the
    /// app sends them, bash's bytes as the core relays them, the ACK after each.
    /// Every prediction drawn must be exactly what bash then drew. Returns which keys
    /// were drawn before their echo.
    fn replay(start: &[u8], steps: &[(&[u8], &[u8])]) -> Vec<bool> {
        replay_with(start, steps, |_| None)
    }

    /// As `replay`, answering each directory listing the predictor asks for at once.
    fn replay_with(start: &[u8], steps: &[(&[u8], &[u8])], listing: impl Fn(&str) -> Option<Vec<(String, EntryKind)>>) -> Vec<bool> {
        use crate::vt::Vt;
        let mut vt = Vt::new(80, 24);
        let now = Instant::now();
        let live = |vt: &Vt| PredictContext {
            alt_screen: vt.alt_screen(),
            mouse_tracking: vt.mouse_tracking(),
            kitty_keyboard_flags: vt.kitty_keyboard_flags(),
            scrolled: false,
            marked: false,
            cursor_visible: vt.cursor_visible(),
            at_ground: vt.at_ground(),
            held: vt.held(),
            cursor: vt.cursor_xy(),
            cols: vt.cols,
            rows: vt.rows,
            caret: None,
            tail_faint: vt.tail_faint(),
        };
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(start);
        p.on_pty_state(RAW, 0, now);
        p.on_output(start, &live(&vt), now, |c, r| vt.prediction_char(c, r));
        let mut shown = Vec::new();
        for (i, (key, out)) in steps.iter().enumerate() {
            let seq = i as u64 + 1;
            p.on_input(seq, key, &live(&vt), now, |c, r| vt.prediction_char(c, r));
            if let Some((dir, generation)) = p.listing_wanted() {
                let entries = listing(&dir);
                p.listing(dir, generation, entries);
            }
            let overlay = p.overlay(&live(&vt));
            vt.write(out);
            p.on_output(out, &live(&vt), now, |c, r| vt.prediction_char(c, r));
            p.on_pty_state(RAW, seq, now);
            if let Some(o) = &overlay {
                if *key == b"\r" {
                    assert!(out.starts_with(b"\r\n"), "step {i}");
                } else {
                    // What was drawn early is exactly what bash drew.
                    for c in &o.cells {
                        assert_eq!(vt.prediction_char(c.col, c.row), Some(c.ch), "step {i} key {key:?} cell {c:?}");
                    }
                    assert_eq!(vt.cursor_xy(), o.cursor, "step {i} key {key:?}");
                }
            }
            shown.push(overlay.is_some());
        }
        shown
    }

    #[test]
    fn real_bash_session_replays_without_a_single_rollback() {
        let shown = replay(BASH_START, BASH);
        let line1 = 8; // "echo hi" + Enter
        assert!(!shown[0] && !shown[1], "the first line after attach must prove its echo");
        assert!(shown[2..line1].iter().all(|s| *s), "{shown:?}");
        // The second line, from its very first key, and the keys after it.
        let first_of_line2 = line1;
        assert!(shown[first_of_line2], "first key at the remembered prompt");
        let hidden: Vec<_> = (line1..BASH.len()).filter(|&i| !shown[i]).map(|i| BASH[i].0).collect();
        // Only keys that change nothing are not drawn (bash prints nothing or rings the bell).
        let noop: &[&[u8]] = &[b"\x05", b"\x15", b"\x7f", b"\x1b[D"];
        assert!(hidden.iter().all(|k| noop.contains(k)), "hidden: {hidden:?}");
        assert!(*shown.last().unwrap(), "the first key after the second Enter");
    }

    #[test]
    fn real_bash_session_with_a_colored_prompt_and_mid_line_edits() {
        let shown = replay(BASH2_START, BASH2);
        assert!(!shown[0] && !shown[1]);
        assert!(shown[2..].iter().all(|s| *s), "every key after the first echo, both Enters, the first key of each new line: {shown:?}");
    }

    #[test]
    fn keys_at_a_remembered_prompt_wait_for_an_echo_no_longer_than_recent_echoes_took() {
        // A program prints the remembered prompt in the same mode and reads silently
        // (`read -s -n1 -p '$ '`, or bash after `stty -echo`). The core sends no ACK
        // without output, so only the echo deadline bounds what is shown.
        let (mut rig, screen) = trusted_prompt();
        rig.p.echo_rtt = [Duration::from_millis(100)].into();
        rig.key("h", &screen);
        rig.key("u", &screen);
        assert!(rig.p.is_showing());
        let wait = Duration::from_millis(100) * 2 + TRUSTED_SLACK;
        assert_eq!(rig.p.next_deadline(), Some(rig.now + wait));
        assert!(!rig.p.expire(rig.now + wait - Duration::from_millis(1)));
        assert!(rig.p.expire(rig.now + wait));
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none());
        assert!(rig.p.trusted.is_empty(), "the prompt did not echo: forgotten");

        // Once the line has echoed, its keys get the usual time.
        let (mut rig, mut screen) = trusted_prompt();
        rig.p.echo_rtt = [Duration::from_millis(100)].into();
        rig.key("a", &screen);
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.p.echo_rtt = [Duration::from_millis(100)].into();
        rig.key("b", &screen);
        assert_eq!(rig.p.next_deadline(), Some(rig.now + UNMATCHED_AFTER_SEND));
        // Without any measured echo, the usual time too; never less than the floor.
        let (mut rig, screen) = trusted_prompt();
        rig.p.echo_rtt.clear();
        rig.key("a", &screen);
        assert_eq!(rig.p.next_deadline(), Some(rig.now + UNMATCHED_AFTER_SEND));
        rig.p.echo_rtt = [Duration::from_millis(1)].into();
        assert_eq!(rig.p.next_deadline(), Some(rig.now + TRUSTED_MIN_WAIT));
    }

    #[test]
    fn echo_latency_is_measured_from_matched_keys() {
        let (mut rig, mut screen) = trusted_prompt();
        rig.p.echo_rtt.clear();
        rig.key("a", &screen);
        screen.echo("a");
        let c = ctx(screen.cursor.0, 1);
        let text = screen.text.clone();
        rig.p.on_output(&std::mem::take(&mut screen.output), &c, rig.now + Duration::from_millis(240), |col, r| {
            (r == 1).then(|| text.get(col as usize).copied().unwrap_or(' '))
        });
        assert_eq!(rig.p.echo_rtt.iter().copied().collect::<Vec<_>>(), [Duration::from_millis(240)]);
    }

    #[test]
    fn ctrl_c_on_a_line_that_never_echoed_forgets_the_prompts() {
        let (mut rig, screen) = trusted_prompt();
        let mut sudo = Screen::new("[sudo] password for pe: ", screen.row);
        sudo.output = b"[sudo] password for pe: ".to_vec();
        sudo.reconcile(&mut rig.p);
        rig.ack(RAW);
        for k in ["h", "u", "n"] {
            rig.key(k, &sudo);
        }
        rig.key("\x03", &sudo);
        assert!(rig.p.trusted.is_empty(), "a password given up with Ctrl+C is still a line that never echoed");
        assert!(!rig.p.line_typed, "bash starts a new line");
        // Ctrl+C on an echoed line keeps them.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("a", &screen);
        screen.echo("a");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x03", &screen);
        assert_eq!(rig.p.trusted.len(), 1);
    }

    #[test]
    fn a_line_submitted_before_a_predicted_enter_echoed_forgets_the_prompts() {
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("l", &screen);
        screen.echo("l");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        // Typed ahead: a password and its Enter, before the newline arrives.
        for k in ["p", "w", "\r"] {
            rig.key(k, &screen);
        }
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_some_and(|o| o.cells.is_empty()));
        let mut next = Screen::new("$ ", 2);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        assert!(rig.p.trusted.is_empty(), "the typed-ahead line was never seen echoed");
        rig.ack(RAW);
        rig.key("x", &next);
        assert!(rig.p.overlay(&ctx(next.cursor.0, 2)).is_none());
        // The same through a paste after the predicted Enter.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("l", &screen);
        screen.echo("l");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        rig.seq += 1;
        rig.p.on_unpredicted_input(rig.seq, b"secret\r");
        assert!(rig.p.trusted.is_empty());
    }

    #[test]
    fn a_line_running_stty_forgets_the_prompts() {
        assert!(mentions_stty(&"stty -echo".chars().collect::<Vec<_>>()));
        assert!(mentions_stty(&"ls; /bin/stty -echo".chars().collect::<Vec<_>>()));
        assert!(!mentions_stty(&"echo sttyx".chars().collect::<Vec<_>>()));
        let (mut rig, mut screen) = trusted_prompt();
        for k in "stty -echo".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("stty -echo");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        let mut next = Screen::new("$ ", 2);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(rig.p.trusted.is_empty(), "readline stops echoing; termios reports the same mode");
        rig.key("x", &next);
        assert!(rig.p.overlay(&ctx(next.cursor.0, 2)).is_none());
    }

    /// As `replay`, but `lag` keys are in flight at once (a slow link): all are sent,
    /// then bash's replies to all of them arrive together, then one ACK. Whatever was
    /// drawn before the replies must be exactly what bash then drew.
    fn replay_lagged(start: &[u8], steps: &[(&[u8], &[u8])], lag: usize) -> usize {
        use crate::vt::Vt;
        let mut vt = Vt::new(80, 24);
        let now = Instant::now();
        let live = |vt: &Vt| PredictContext {
            alt_screen: vt.alt_screen(),
            mouse_tracking: vt.mouse_tracking(),
            kitty_keyboard_flags: vt.kitty_keyboard_flags(),
            scrolled: false,
            marked: false,
            cursor_visible: vt.cursor_visible(),
            at_ground: vt.at_ground(),
            held: vt.held(),
            cursor: vt.cursor_xy(),
            cols: vt.cols,
            rows: vt.rows,
            caret: None,
            tail_faint: vt.tail_faint(),
        };
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(start);
        p.on_pty_state(RAW, 0, now);
        p.on_output(start, &live(&vt), now, |c, r| vt.prediction_char(c, r));
        let (mut seq, mut drawn) = (0, 0);
        for (n, chunk) in steps.chunks(lag).enumerate() {
            for (key, _) in chunk {
                seq += 1;
                p.on_input(seq, key, &live(&vt), now, |c, r| vt.prediction_char(c, r));
            }
            let overlay = p.overlay(&live(&vt));
            for (_, out) in chunk {
                vt.write(out);
                p.on_output(out, &live(&vt), now, |c, r| vt.prediction_char(c, r));
            }
            p.on_pty_state(RAW, seq, now);
            if let Some(o) = overlay {
                drawn += 1;
                for c in &o.cells {
                    assert_eq!(vt.prediction_char(c.col, c.row), Some(c.ch), "lag {lag} chunk {n} cell {c:?}");
                }
                if !chunk.iter().any(|(k, _)| *k == b"\r") {
                    assert_eq!(vt.cursor_xy(), o.cursor, "lag {lag} chunk {n}");
                }
            }
        }
        drawn
    }

    #[test]
    fn real_bash_sessions_replay_with_several_keys_in_flight() {
        for lag in 2..=5 {
            for (start, steps) in [(BASH_START, BASH), (BASH2_START, BASH2)] {
                let chunks = steps.len().div_ceil(lag);
                let drawn = replay_lagged(start, steps, lag);
                // From lag 5 on the first line is never proven (its keys are all in flight
                // before the first ACK) and the later lines start unknown: correct, not much.
                assert!(lag >= 5 || drawn * 2 >= chunks, "lag {lag}: only {drawn} of {chunks} drawn early");
            }
            // History: whatever is drawn is right (recalls need whole runs, fewer are drawn).
            replay_lagged(HIST_START, HIST, lag);
            replay_lagged(HIST2_START, HIST2, lag);
        }
    }

    #[test]
    fn a_remembered_prompt_is_trusted_only_in_the_mode_it_was_proven_in() {
        // `read -p '$ '` in cooked mode prints the shell's prompt: not the line editor that echoed.
        let (mut rig, screen) = trusted_prompt();
        rig.ack(COOKED);
        assert_eq!(rig.p.mode, EchoMode::Kernel);
        rig.key("x", &screen);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, 1)).is_none(), "trusted in Application mode only");
    }

    #[test]
    fn a_rewritten_prompt_or_a_screen_that_disagrees_with_the_model_rolls_back() {
        // Readline returns to column 0 and rewrites the row: a different prompt is not an echo.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("x", &screen);
        assert!(rig.p.is_showing());
        screen.draw(b"\r# x", "# x", 3);
        screen.reconcile(&mut rig.p);
        assert!(!rig.p.is_showing());
        assert!(rig.p.run.is_none());
        // The bytes follow the model, but the live screen shows something else.
        let (mut rig, screen) = trusted_prompt();
        rig.key("x", &screen);
        rig.p.on_output(b"x", &ctx(3, 1), rig.now, |c, r| (r == 1).then(|| ['$', ' ', 'y'].get(c as usize).copied().unwrap_or(' ')));
        assert!(!rig.p.is_showing());
        assert!(rig.p.run.is_none());
    }

    #[test]
    fn real_bash_history_recall() {
        let shown = replay(HIST_START, HIST);
        let up = 29; // after "echo one", "echo two!" and "ls -d /tm"
        assert_eq!(HIST[up].0, b"\x1b[A");
        assert!(shown[up] && shown[up + 1], "Up twice: the two lines this terminal saw submitted");
        // The first line after attach was not whole (its first key had no ACK yet), so
        // bash's third entry is unknown here: Up does not guess it.
        assert!(!shown[up + 2]);
        assert!(*shown.last().unwrap());
    }

    /// A proven bash line typed at the trusted prompt on `row` and submitted; the next prompt below.
    fn submit(rig: &mut Rig, screen: &mut Screen, line: &str) {
        for k in line.chars().map(String::from) {
            rig.key(&k, screen);
        }
        screen.echo(line);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", screen);
        let mut next = Screen::new("$ ", screen.row + 1);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        rig.ack(RAW);
        *screen = next;
    }

    #[test]
    fn up_and_down_recall_lines_this_terminal_submitted() {
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "echo one");
        submit(&mut rig, &mut screen, "make");
        let row = screen.row;
        let text = |rig: &Rig| rig.p.run.as_ref().map(|r| r.last().text.iter().collect::<String>());
        rig.key("g", &screen);
        rig.key("\x1b[A", &screen);
        assert_eq!(text(&rig).as_deref(), Some("make"));
        let o = rig.p.overlay(&ctx(screen.cursor.0, row)).unwrap();
        assert_eq!(o.cursor, (6, row));
        rig.key("\x10", &screen); // Ctrl+P
        assert_eq!(text(&rig).as_deref(), Some("echo one"));
        rig.key("\x7f", &screen); // edit the recalled entry: readline keeps the edit
        rig.key("\x1b[B", &screen);
        assert_eq!(text(&rig).as_deref(), Some("make"));
        rig.key("\x1b[A", &screen);
        assert_eq!(text(&rig).as_deref(), Some("echo on"), "the edited entry");
        rig.key("\x0e", &screen);
        rig.key("\x0e", &screen); // back to the line being typed
        assert_eq!(text(&rig).as_deref(), Some("g"));
        rig.key("\x0e", &screen); // Down on it: a bell, nothing predicted
        assert_eq!(text(&rig).as_deref(), Some("g"));
        // Past what this terminal saw (older entries come from the history file): not guessed.
        rig.key("\x1b[A", &screen);
        rig.key("\x1b[A", &screen);
        rig.key("\x1b[A", &screen);
        rig.key("\x1b[A", &screen);
        assert_eq!(rig.p.hist_pos, None);
        assert!(rig.p.overlay(&ctx(screen.cursor.0, row)).is_none_or(|o| o.cells.iter().all(|c| c.ch != 'X')));
    }

    #[test]
    fn readline_echo_of_a_recall_confirms_it_and_a_mismatch_forgets_the_history() {
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "ls -d /tm");
        rig.key("\x1b[A", &screen);
        assert!(rig.p.is_showing());
        screen.draw(b"ls -d /tm", "$ ls -d /tm", 11);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        assert!(rig.p.run.is_some(), "confirmed, no rollback");
        // Another shell (or HISTCONTROL) recalls something else: rolled back, history dropped.
        rig.key("\x0e", &screen);
        rig.key("\x1b[A", &screen);
        assert!(rig.p.is_showing());
        screen.draw(b"\r$ \x1b[K", "$ ", 2);
        screen.draw(b"\r$ cd /", "$ cd /", 6);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.p.expire(rig.now + UNMATCHED_AFTER_SEND);
        assert!(rig.p.run.is_none());
        assert!(rig.p.history.is_empty());
        assert_eq!(rig.p.hist_pos, None);
    }

    #[test]
    fn history_never_holds_a_line_whose_text_is_not_known() {
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "whoami");
        assert_eq!(rig.p.history.len(), 1, "'whoami' (the first line after attach was not seen whole)");
        // A password typed at sudo's prompt: never echoed. The secret never enters the
        // history, and since bash's history is now unknown, it is dropped.
        let mut sudo = Screen::new("[sudo] password for pe: ", screen.row);
        sudo.output = b"[sudo] password for pe: ".to_vec();
        sudo.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("s", &sudo);
        rig.key("\r", &sudo);
        assert!(rig.p.history.is_empty());
        let _ = &mut screen;
        // A paste with a newline: unknown too.
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "whoami");
        rig.seq += 1;
        rig.p.on_unpredicted_input(rig.seq, b"pasted\r");
        assert!(rig.p.history.is_empty());
        // An empty Enter adds nothing and keeps what is known.
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "whoami");
        rig.key("\r", &screen);
        assert_eq!(rig.p.history.len(), 1);
        // Tab (unmodelled) on a recalled entry: position and edits unknown, history dropped.
        rig.ack(RAW);
        let mut next = Screen::new("$ ", screen.row + 1);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x1b[A", &next);
        rig.key("\t", &next);
        assert!(rig.p.history.is_empty());
        assert_eq!(rig.p.hist_pos, None);
        // Cooked mode has no history: Up is not a prediction there.
        assert_eq!(classify(b"\x1b[A", EchoMode::Kernel), None);
    }

    #[test]
    fn real_bash_submitting_an_edited_entry_restores_it() {
        let shown = replay(HIST2_START, HIST2);
        assert!(shown[21] && shown[24] && shown[25], "Up, Up over the edit, Down back to it");
        // bash put "echo b" back when the edit of it was submitted.
        assert!(shown[27] && shown[28] && shown[29], "{shown:?}");
        assert!(*shown.last().unwrap());
    }

    #[test]
    fn history_skips_cooked_input_and_forgets_what_bash_may_record_differently() {
        // Lines typed to `cat` (cooked mode) are not the shell's history.
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "make");
        rig.ack(COOKED);
        let mut cat = Screen::new("", screen.row);
        for k in ["a", "b"] {
            rig.key(k, &cat);
            cat.echo(k);
            cat.reconcile(&mut rig.p);
            rig.ack(COOKED);
        }
        rig.key("\r", &cat);
        let mut next = Screen::new("$ ", cat.row + 1);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\x1b[A", &next);
        assert_eq!(rig.p.run.as_ref().map(|r| r.last().text.iter().collect::<String>()).as_deref(), Some("make"));
        // A leading space or a history expansion: what bash recorded is unknown.
        for line in [" export K=v", "echo !!", "sudo !$", "^a^b"] {
            let (mut rig, mut screen) = trusted_prompt();
            submit(&mut rig, &mut screen, "make");
            submit(&mut rig, &mut screen, line);
            assert!(rig.p.history.is_empty(), "{line:?}");
        }
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "make");
        submit(&mut rig, &mut screen, "echo hi!");
        assert_eq!(rig.p.history.len(), 2, "a '!' before the end is not an expansion");
        // A line submitted ahead of a predicted Enter's echo.
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "make");
        rig.key("l", &screen);
        screen.echo("l");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        rig.key("x", &screen);
        rig.key("\r", &screen);
        let mut next = Screen::new("$ ", screen.row + 1);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        assert!(rig.p.history.is_empty());
        // Up typed ahead of it: the position is unknown.
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "make");
        rig.key("l", &screen);
        screen.echo("l");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        rig.key("\r", &screen);
        rig.key("\x1b[A", &screen);
        let mut next = Screen::new("$ ", screen.row + 1);
        next.output = b"\r\n$ ".to_vec();
        next.reconcile(&mut rig.p);
        assert_eq!(rig.p.hist_pos, None);
        assert_eq!(rig.p.history.len(), 2);
    }

    #[test]
    fn up_is_not_predicted_when_the_run_does_not_hold_the_whole_line() {
        let (mut rig, mut screen) = trusted_prompt();
        submit(&mut rig, &mut screen, "make");
        let mut other = Screen::new("> ", screen.row);
        other.output = b"> ".to_vec();
        other.reconcile(&mut rig.p);
        rig.key("a", &other);
        // The cursor hides for a moment: the run ends, the history position is still known.
        rig.key_ctx("b", PredictContext { cursor_visible: false, ..ctx(3, other.row) });
        other.echo("ab");
        other.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert_eq!(rig.p.hist_pos, Some(0));
        // Up now: the run would start after "ab", which readline would keep as the line being typed.
        rig.key("\x1b[A", &other);
        assert!(rig.p.run.as_ref().is_none_or(|r| !r.ops.iter().any(|p| p.op == Op::HistoryPrev)));
        assert_eq!(rig.p.hist_pos, None);
    }

    fn t_listing(dir: &str) -> Option<Vec<(String, EntryKind)>> {
        let entries: &[(&str, EntryKind)] = match dir {
            "t/" => &[
                ("alpha", EntryKind::Dir),
                ("alps", EntryKind::Dir),
                ("beta.txt", EntryKind::File),
                ("betamax", EntryKind::File),
                ("del ta", EntryKind::File),
                ("gamma", EntryKind::File),
            ],
            "" => &[("t", EntryKind::Dir), ("hist.py", EntryKind::File)],
            _ => return None,
        };
        Some(entries.iter().map(|(n, k)| (n.to_string(), *k)).collect())
    }

    #[test]
    fn real_bash_tab_completion() {
        let shown = replay_with(TAB_START, TAB, t_listing);
        let tab = |i: usize| {
            assert_eq!(TAB[i].0, b"\t", "step {i}");
            shown[i]
        };
        assert!(tab(12), "t/al: bell, then the common prefix 'alp'");
        assert!(tab(21), "t/g: the one match and a space");
        assert!(tab(31), "t/bet: bell, then 'beta'");
        assert!(!tab(40), "'del ta' needs escaping: not predicted");
        assert!(!tab(49), "t/zz: no match, only a bell");
        assert!(!tab(53), "the command word: completion of commands is the shell's");
        assert!(tab(64), "t/alph: the directory and its slash");
        assert!(*shown.last().unwrap());
    }

    #[test]
    fn tab_is_predicted_only_from_a_listing_and_learns_from_a_mismatch() {
        let (mut rig, mut screen) = trusted_prompt();
        for k in "git ch".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("git ch");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        // No listing yet: Tab is sent as usual.
        assert_eq!(rig.p.listing_wanted(), Some((String::new(), rig.p.listing_gen)));
        assert_eq!(rig.p.listing_wanted(), None, "asked once");
        rig.key("\t", &screen);
        assert!(!rig.p.is_showing());

        // With the listing, a file completes; bash-completion answers with a subcommand instead.
        let (mut rig, mut screen) = trusted_prompt();
        for k in "git ch".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("git ch");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("changes.md".into(), EntryKind::File)]));
        rig.key("\t", &screen);
        assert!(rig.p.is_showing());
        screen.draw(b"eckout ", "$ git checkout ", 15);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.no_tab, vec!["git".to_string()], "git's Tab is not predicted again");
        rig.p.expire(rig.now + UNMATCHED_AFTER_SEND);

        // Older cores without terminal.complete: never.
        let (mut rig, screen) = trusted_prompt();
        rig.p.listing_unsupported();
        rig.key("c", &screen);
        rig.key("a", &screen);
        rig.key("t", &screen);
        rig.key(" ", &screen);
        assert_eq!(rig.p.listing_wanted(), None);
    }

    #[test]
    fn tab_is_not_predicted_on_words_the_shell_parses() {
        for line in ["cat 'q", "echo $HO", "ls ~/do", "a=b c", "ls | gr", "ls x>f", "echo a\\ b"] {
            let (mut rig, mut screen) = trusted_prompt();
            for k in line.chars().map(String::from) {
                rig.key(&k, &screen);
            }
            screen.echo(line);
            screen.reconcile(&mut rig.p);
            rig.ack(RAW);
            assert_eq!(rig.p.listing_wanted(), None, "{line}");
        }
        // The command word itself.
        let (mut rig, mut screen) = trusted_prompt();
        rig.key("g", &screen);
        screen.echo("g");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        assert_eq!(rig.p.listing_wanted(), None);
        // Listings are dropped on Enter: a command may change the directory.
        let (mut rig, mut screen) = trusted_prompt();
        for k in "cd ".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("cd ");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("src".into(), EntryKind::Dir)]));
        submit(&mut rig, &mut screen, "");
        assert!(rig.p.listings.is_empty());
    }

    #[test]
    fn listing_answers_parse_only_when_complete() {
        let ok = serde_json::json!({"cwd": "/w", "dir": "", "shell": "bash", "truncated": false, "entries": [{"name": "a", "kind": "dir"}, {"name": "b", "kind": "file"}, {"name": "c", "kind": "link"}]});
        assert_eq!(parse_listing(&ok), Some(vec![("a".into(), EntryKind::Dir), ("b".into(), EntryKind::File), ("c".into(), EntryKind::Link)]));
        let cut = serde_json::json!({"shell": "bash", "truncated": true, "entries": []});
        assert_eq!(parse_listing(&cut), None);
        for shell in ["zsh", "fish", "ksh", "dash", "sh"] {
            let other = serde_json::json!({"shell": shell, "truncated": false, "entries": []});
            assert_eq!(parse_listing(&other), None, "{shell} completes differently");
        }
        let unnamed = serde_json::json!({"truncated": false, "entries": []});
        assert_eq!(parse_listing(&unnamed), None);
        assert_eq!(parse_listing(&serde_json::json!({})), None);
    }

    /// At the trusted prompt: `line` typed and echoed (the line is proven).
    fn typed(line: &str) -> (Rig, Screen) {
        let (mut rig, mut screen) = trusted_prompt();
        for k in line.chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo(line);
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        (rig, screen)
    }

    #[test]
    fn tab_is_not_predicted_over_names_bash_quotes() {
        // bash 5.3 answers `ls u<Tab>` with "ser\@host " for a file `user@host`.
        let (mut rig, screen) = typed("ls u");
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("user@host".into(), EntryKind::File)]));
        rig.key("\t", &screen);
        assert!(!rig.p.is_showing(), "'@' is quoted by bash");
        // `ls p<Tab>` with `plus+x`: "lus+x " (recorded), predicted.
        let (mut rig, screen) = typed("ls p");
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("plus+x".into(), EntryKind::File)]));
        rig.key("\t", &screen);
        let o = rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap();
        assert_eq!(o.cells.iter().map(|c| c.ch).collect::<String>(), "lus+x ");
        // A word with '@' is not completed at all (bash breaks words there).
        let (mut rig, _) = typed("ssh pe@h");
        assert_eq!(rig.p.listing_wanted(), None);
    }

    #[test]
    fn a_listing_asked_for_before_enter_is_not_used_after_it() {
        let (mut rig, mut screen) = typed("cd sub");
        let (dir, old) = rig.p.listing_wanted().unwrap();
        assert_eq!(dir, "");
        // Enter: `cd` changes the directory. The next line asks for "" again.
        submit(&mut rig, &mut screen, "");
        for k in "ls a".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        screen.echo("ls a");
        screen.reconcile(&mut rig.p);
        rig.ack(RAW);
        let (dir, new) = rig.p.listing_wanted().unwrap();
        assert_eq!(dir, "");
        assert_ne!(old, new);
        // The first answer (the old directory) arrives late: dropped.
        rig.p.listing(String::new(), old, Some(vec![("alpha".into(), EntryKind::File)]));
        rig.key("\t", &screen);
        assert!(!rig.p.is_showing(), "a listing of the directory before `cd`");
    }

    #[test]
    fn no_typed_directory_is_sent_before_the_line_has_echoed() {
        // At a remembered prompt the keys show at once, but a program that does not echo
        // them (a password) must not have them sent anywhere else.
        let (mut rig, screen) = trusted_prompt();
        for k in "pw sec/".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        assert!(rig.p.is_showing());
        assert!(!rig.p.line_proven);
        assert_eq!(rig.p.listing_wanted(), None, "the directory part is typed text");
        // Only the working directory, which says nothing typed, may be asked for.
        let (mut rig, screen) = trusted_prompt();
        for k in "ls ".chars().map(String::from) {
            rig.key(&k, &screen);
        }
        assert_eq!(rig.p.listing_wanted().map(|(d, _)| d), Some(String::new()));
    }

    #[test]
    fn tab_to_a_single_symbolic_link_is_not_predicted() {
        // Its suffix (`/` or a space) depends on what it points at.
        let (mut rig, screen) = typed("ls l");
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("lnk".into(), EntryKind::Link)]));
        rig.key("\t", &screen);
        assert!(!rig.p.is_showing());
        // Among several matches only the common prefix is inserted: no suffix to guess.
        let (mut rig, screen) = typed("ls l");
        let (dir, generation) = rig.p.listing_wanted().unwrap();
        rig.p.listing(dir, generation, Some(vec![("lnk".into(), EntryKind::Link), ("lnkb".into(), EntryKind::File)]));
        rig.key("\t", &screen);
        assert_eq!(rig.p.overlay(&ctx(screen.cursor.0, 1)).unwrap().cells.iter().map(|c| c.ch).collect::<String>(), "nk");
    }

    // ---- full-screen programs (Claude Code, Codex) ----

    fn tui_ctx(vt: &crate::vt::Vt) -> PredictContext {
        PredictContext {
            alt_screen: vt.alt_screen(),
            mouse_tracking: vt.mouse_tracking(),
            kitty_keyboard_flags: vt.kitty_keyboard_flags(),
            scrolled: false,
            marked: false,
            cursor_visible: vt.cursor_visible() && !vt.held(),
            at_ground: vt.at_ground(),
            held: vt.held(),
            cursor: vt.cursor_xy(),
            cols: vt.cols,
            rows: vt.rows,
            caret: None,
            tail_faint: vt.tail_faint(),
        }
    }

    /// The row as displayed: the terminal's cells with the overlay's over them, and the caret.
    fn displayed(vt: &crate::vt::Vt, p: &Predictor, row: u16) -> (String, (u16, u16)) {
        let c = tui_ctx(vt);
        let mut cells: Vec<char> = (0..vt.cols).map(|col| vt.prediction_char(col, row).unwrap_or('?')).collect();
        let mut cursor = vt.cursor_xy();
        if let Some(o) = p.overlay(&c) {
            for cell in o.cells.iter().filter(|cell| cell.row == row) {
                cells[cell.col as usize] = cell.ch;
            }
            cursor = o.cursor;
        }
        (cells.into_iter().collect::<String>().trim_end().to_string(), cursor)
    }

    /// Replays a recorded full-screen session through the real terminal engine: each key
    /// as the app sends it, the core's ACK, then the program's reply chunk by chunk. Every
    /// prediction drawn must be exactly what the program then drew, caret included.
    /// Returns which keys were drawn before their echo.
    fn replay_tui(start: &[u8], steps: &[(&[u8], &[&[u8]])]) -> Vec<bool> {
        use crate::vt::Vt;
        let mut vt = Vt::new(80, 24);
        let now = Instant::now();
        let mut p = Predictor::new();
        p.set_mode(PredictionMode::Conservative);
        p.attach(true);
        vt.write(start);
        p.on_pty_state(RAW, 0, now);
        p.on_output(start, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        let mut shown = Vec::new();
        for (i, (key, chunks)) in steps.iter().enumerate() {
            let seq = i as u64 + 1;
            p.on_input(seq, key, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
            let overlay = p.overlay(&tui_ctx(&vt));
            let early = overlay.as_ref().map(|o| displayed(&vt, &p, o.cursor.1));
            p.on_pty_state(RAW, seq, now);
            for chunk in chunks.iter() {
                vt.write(chunk);
                p.on_output(chunk, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
            }
            if let (Some(o), Some(early)) = (&overlay, early) {
                // What was drawn early is exactly what the program drew.
                assert_eq!(displayed(&vt, &Predictor::new(), o.cursor.1), early, "step {i} key {key:?}");
                assert!(!p.is_showing(), "step {i}: confirmed by the echo");
            }
            shown.push(overlay.is_some());
        }
        shown
    }

    #[test]
    fn real_claude_code_prompt_is_predicted_after_its_first_echo() {
        let shown = replay_tui(CLAUDE_START, CLAUDE);
        // As at a shell: the first key waits for the attachment's first ACK, the second
        // proves the echo.
        assert!(!shown[0] && !shown[1], "{shown:?}");
        assert!(shown[2..].iter().all(|s| *s), "every key after them, Backspaces included: {shown:?}");
    }

    #[test]
    fn real_codex_prompt_is_predicted_after_its_placeholder_goes() {
        let shown = replay_tui(CODEX_START, CODEX);
        // The first key lands on the placeholder (not modelled), the second proves the echo.
        assert!(!shown[0] && !shown[1], "{shown:?}");
        assert!(shown[2..].iter().all(|s| *s), "{shown:?}");
    }

    /// Keypress-to-display with a simulated network: keys every `gap`, the core's ACK one
    /// round trip later, the program's recorded reply `proc` after that. Every displayed
    /// state of the input row (terminal plus overlay) must be one the program really went
    /// through; returns each key's display latency.
    fn simulate(start: &[u8], steps: &[(&[u8], &[&[u8]])], predict: bool, mode: PredictionMode, rtt: Duration, gap: Duration) -> Vec<Duration> {
        use crate::vt::Vt;
        const PROC: Duration = Duration::from_millis(15);
        let mut vt = Vt::new(80, 24);
        let t0 = Instant::now();
        let mut p = Predictor::new();
        p.set_mode(mode);
        p.attach(predict);
        vt.write(start);
        p.on_pty_state(RAW, 0, t0);
        p.on_output(start, &tui_ctx(&vt), t0, |c, r| vt.prediction_char(c, r));
        let row = vt.cursor_xy().1;
        // The program's states of the row, and the caret after each: what the terminal shows
        // once each key's reply is in.
        let mut truth = vec![displayed(&vt, &Predictor::new(), row)];
        {
            let mut v = Vt::new(80, 24);
            v.write(start);
            for (_, chunks) in steps {
                for c in chunks.iter() {
                    v.write(c);
                }
                truth.push(displayed(&v, &Predictor::new(), row));
            }
        }
        // Events: (time, order, kind, step). Kinds: 0 key, 1 ACK, 2 output chunk.
        let mut events: Vec<(Duration, usize, u8, usize, usize)> = Vec::new();
        for (i, (_, chunks)) in steps.iter().enumerate() {
            let t = gap * i as u32;
            events.push((t, events.len(), 0, i, 0));
            events.push((t + rtt, events.len(), 1, i, 0));
            for c in 0..chunks.len() {
                events.push((t + rtt + PROC, events.len(), 2, i, c));
            }
        }
        events.sort();
        let mut latency: Vec<Option<Duration>> = vec![None; steps.len()];
        let mut sent = 0;
        for (t, _, kind, i, c) in events {
            let now = t0 + t;
            p.expire(now);
            match kind {
                0 => {
                    p.on_input(i as u64 + 1, steps[i].0, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
                    sent = i + 1;
                }
                1 => p.on_pty_state(RAW, i as u64 + 1, now),
                _ => {
                    let chunk = steps[i].1[c];
                    vt.write(chunk);
                    p.on_output(chunk, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
                }
            }
            if !vt.at_ground() || vt.held() {
                continue; // the app does not paint half a frame
            }
            let shows = displayed(&vt, &p, row);
            // The latest state the program had by now that looks like this (a state can repeat:
            // Backspace back to an earlier text).
            let Some(state) = truth[..=sent].iter().rposition(|s| *s == shows) else {
                assert!(
                    p.overlay(&tui_ctx(&vt)).is_none(),
                    "at {t:?} after key {sent}: the overlay shows {shows:?}, a state the program never had by then"
                );
                continue; // the program's own frame between two states (a cursor move)
            };
            for (k, l) in latency.iter_mut().enumerate().take(state) {
                l.get_or_insert(t.saturating_sub(gap * k as u32));
            }
        }
        latency.into_iter().map(|l| l.expect("every key displayed")).collect()
    }

    fn median(v: &[Duration]) -> Duration {
        let mut v = v.to_vec();
        v.sort();
        v[v.len() / 2]
    }

    #[test]
    fn keypress_to_display_with_a_simulated_round_trip() {
        // A key every 150 ms (about 80 words a minute) over a 100 ms round trip. Keys typed
        // faster than the round trip wait for their ACKs before a run starts, as at a shell.
        let rtt = Duration::from_millis(100);
        let gap = Duration::from_millis(150);
        for (name, start, steps) in [("Claude Code", CLAUDE_START, CLAUDE), ("Codex", CODEX_START, CODEX)] {
            let off = simulate(start, steps, false, PredictionMode::Conservative, rtt, gap);
            let on = simulate(start, steps, true, PredictionMode::Conservative, rtt, gap);
            let ms = |v: &[Duration]| v.iter().map(|d| d.as_millis()).collect::<Vec<_>>();
            eprintln!("{name}: rtt {rtt:?}, a key every {gap:?}");
            eprintln!("  without prediction: median {:?}, per key (ms) {:?}", median(&off), ms(&off));
            eprintln!("  with prediction:    median {:?}, per key (ms) {:?}", median(&on), ms(&on));
            assert!(median(&off) >= rtt, "{name}: without prediction a key shows with its echo");
            // Typed faster than the round trip: once the epoch is proven, every key shows at once.
            let proven = on.iter().position(|d| d.is_zero()).expect("a key shown at once");
            assert!(on[proven..].iter().all(|d| d.is_zero()), "{name}: {:?}", ms(&on));
            assert!(proven <= 4, "{name}: proven by the first echoes: {:?}", ms(&on));
            assert!(median(&on) < median(&off), "{name}");
        }
    }

    #[test]
    fn a_full_screen_program_that_draws_something_else_rolls_back_at_once() {
        use crate::vt::Vt;
        let mut vt = Vt::new(80, 24);
        let now = Instant::now();
        let mut p = Predictor::new();
        p.attach(true);
        // A full-screen program's input row: "> " and a caret, nothing to its right.
        vt.write(b"\x1b[?1049h\x1b[>1u\x1b[10;1H> ");
        p.on_pty_state(RAW, 0, now);
        let out = |p: &mut Predictor, vt: &mut Vt, bytes: &[u8]| {
            vt.write(bytes);
            p.on_output(bytes, &tui_ctx(vt), now, |c, r| vt.prediction_char(c, r));
        };
        let key = |p: &mut Predictor, vt: &Vt, seq: u64, k: &[u8]| {
            p.on_input(seq, k, &tui_ctx(vt), now, |c, r| vt.prediction_char(c, r));
            p.on_pty_state(RAW, seq, now);
        };
        // The attachment's first key (no ACK yet) and the one that proves the echo.
        key(&mut p, &vt, 1, b"a");
        out(&mut p, &mut vt, b"a");
        key(&mut p, &vt, 2, b"b");
        assert!(p.overlay(&tui_ctx(&vt)).is_none(), "unproven");
        out(&mut p, &mut vt, b"b");
        key(&mut p, &vt, 3, b"c");
        assert_eq!(p.overlay(&tui_ctx(&vt)).unwrap().cells, vec![PredictedCell { col: 4, row: 9, ch: 'c' }]);
        // The program answers with something else at the caret (a menu, a mode it entered).
        out(&mut p, &mut vt, b"?");
        assert!(p.overlay(&tui_ctx(&vt)).is_none(), "rolled back");
        assert!(!p.is_showing());
        // And the next key must prove the echo again.
        key(&mut p, &vt, 4, b"d");
        assert!(p.overlay(&tui_ctx(&vt)).is_none());

        // The row left of the run changing (the input moved, a dialog took its place) rolls back.
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[?25l\x1b[10;1H> ");
        p.on_pty_state(RAW, 0, now);
        for (seq, k) in [(1, b"a"), (2, b"b")] {
            key(&mut p, &vt, seq, k);
            out(&mut p, &mut vt, k);
        }
        key(&mut p, &vt, 3, b"c");
        assert!(p.is_showing());
        out(&mut p, &mut vt, b"\x1b[10;1HAllow? \x1b[10;5H");
        assert!(!p.is_showing());

        // An echo that never comes is dropped half a second after the ACK.
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[10;1H> ");
        p.on_pty_state(RAW, 0, now);
        for (seq, k) in [(1, b"a"), (2, b"b")] {
            key(&mut p, &vt, seq, k);
            out(&mut p, &mut vt, k);
        }
        key(&mut p, &vt, 3, b"c");
        assert!(p.is_showing());
        assert!(p.next_deadline().is_some_and(|d| d <= now + UNMATCHED_AFTER_ACK));
        assert!(p.expire(now + UNMATCHED_AFTER_ACK));
        assert!(!p.is_showing());
    }

    #[test]
    fn full_screen_keys_that_are_not_typed_text_are_never_predicted() {
        use crate::vt::Vt;
        let now = Instant::now();
        let setup = || {
            let mut vt = Vt::new(80, 24);
            let mut p = Predictor::new();
            p.attach(true);
            vt.write(b"\x1b[?1049h\x1b[10;1H> ");
            p.on_pty_state(RAW, 0, now);
            for (seq, k) in [(1, b"a"), (2, b"b")] {
                p.on_input(seq, k, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
                p.on_pty_state(RAW, seq, now);
                vt.write(k);
                p.on_output(k, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
            }
            assert!(p.confirmed && p.tui.is_some());
            (vt, p)
        };
        // Enter, Tab, Escape, arrows, control keys, a Kitty-encoded key, a paste: each ends the
        // run and the epoch, so the key after it is not shown before its own echo.
        for k in [&b"\r"[..], b"\t", b"\x1b", b"\x1b[D", b"\x01", b"\x15", b"\x1b[97;5u", b"\x1b[200~hi\x1b[201~", b"ab"] {
            let (vt, mut p) = setup();
            p.on_input(3, k, &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
            assert!(!p.is_showing(), "{k:?}");
            p.on_pty_state(RAW, 3, now);
            p.on_input(4, b"x", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
            assert!(p.overlay(&tui_ctx(&vt)).is_none(), "after {k:?}");
        }
        // Backspace within the run is predicted, past its start (text typed before it) not.
        let (vt, mut p) = setup();
        p.on_input(3, b"\x7f", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert_eq!(p.overlay(&tui_ctx(&vt)).unwrap().cells, vec![PredictedCell { col: 3, row: 9, ch: ' ' }]);
        p.on_input(4, b"\x7f", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert!(!p.is_showing(), "the run began at b: a is not its to erase");
        // Cooked or secret input (a password prompt) is never a full-screen run.
        let (vt, mut p) = setup();
        p.on_pty_state(SECRET, 2, now);
        p.on_input(3, b"x", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert!(p.overlay(&tui_ctx(&vt)).is_none());
        // Text right of the caret (a placeholder, a suggestion): the run does not start.
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[10;1H> \x1b[2mAsk anything\x1b[0m\x1b[10;3H");
        p.on_pty_state(RAW, 0, now);
        p.on_input(1, b"a", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert!(p.tui.is_none());
        // Mid-frame (synchronized output) nothing is drawn or judged.
        let (mut vt, mut p) = setup();
        p.on_input(3, b"c", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        p.on_pty_state(RAW, 3, now);
        assert!(p.overlay(&tui_ctx(&vt)).is_some());
        vt.write(b"\x1b[?2026h\x1b[10;1H\x1b[2K");
        assert!(p.overlay(&tui_ctx(&vt)).is_none(), "held");
        p.on_output(b"x", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert!(p.tui.is_some(), "half a frame is not judged");
        vt.write(b"> abc\x1b[?2026l");
        p.on_output(b"x", &tui_ctx(&vt), now, |c, r| vt.prediction_char(c, r));
        assert!(!p.is_showing(), "the finished frame confirmed it");
        assert!(p.tui.is_some(), "and the run goes on");
    }

    #[test]
    fn a_full_screen_row_that_never_changed_proves_nothing() {
        use crate::vt::Vt;
        let now = Instant::now();
        let key = |p: &mut Predictor, vt: &Vt, seq: u64, k: &[u8]| {
            p.on_input(seq, k, &tui_ctx(vt), now, |c, r| vt.prediction_char(c, r));
        };
        let out = |p: &mut Predictor, vt: &mut Vt, bytes: &[u8]| {
            vt.write(bytes);
            p.on_output(bytes, &tui_ctx(vt), now, |c, r| vt.prediction_char(c, r));
        };
        // A password prompt in a full-screen program (sudo in a tmux pane): raw mode, nothing
        // echoed. A key and its Backspace leave the row as it was, and a frame drawn elsewhere
        // (a status line clock) must not count as their echo.
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[10;1HPassword: ");
        p.on_pty_state(RAW, 0, now);
        key(&mut p, &vt, 1, b"x");
        p.on_pty_state(RAW, 1, now);
        key(&mut p, &vt, 2, b"a");
        key(&mut p, &vt, 3, b"\x7f");
        p.on_pty_state(RAW, 3, now);
        out(&mut p, &mut vt, b"\x1b7\x1b[24;70H12:00\x1b8");
        assert!(!p.confirmed, "nothing was echoed");
        key(&mut p, &vt, 4, b"s");
        p.on_pty_state(RAW, 4, now);
        assert!(p.overlay(&tui_ctx(&vt)).is_none(), "a password key drawn");

        // A proven run erased back to its start: the next key may be a command to the program
        // (`?` at an empty prompt shows Claude Code's shortcuts) and waits for its echo.
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[10;1H> ");
        p.on_pty_state(RAW, 0, now);
        for (seq, k) in [(1, b"a"), (2, b"b")] {
            key(&mut p, &vt, seq, k);
            p.on_pty_state(RAW, seq, now);
            out(&mut p, &mut vt, k);
        }
        assert!(p.confirmed);
        key(&mut p, &vt, 3, b"\x7f");
        p.on_pty_state(RAW, 3, now);
        out(&mut p, &mut vt, b"\x08 \x08");
        key(&mut p, &vt, 4, b"?");
        assert!(p.overlay(&tui_ctx(&vt)).is_none(), "? drawn on an emptied run");
        // And the program's row is never remembered as a shell prompt.
        let enter = |p: &mut Predictor, vt: &Vt, seq: u64| key(p, vt, seq, b"\r");
        let mut vt = Vt::new(80, 24);
        let mut p = Predictor::new();
        p.attach(true);
        vt.write(b"\x1b[?1049h\x1b[10;1H> ");
        p.on_pty_state(RAW, 0, now);
        for (seq, k) in [(1, b"a"), (2, b"b")] {
            key(&mut p, &vt, seq, k);
            p.on_pty_state(RAW, seq, now);
            out(&mut p, &mut vt, k);
        }
        assert!(p.line_proven);
        enter(&mut p, &vt, 3);
        assert!(p.trusted.is_empty(), "{:?}", p.trusted);
    }

    #[test]
    fn partial_prefix_echo_keeps_unconfirmed_suffix_alive_past_initial_ack_timeout() {
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        // Type a word quickly; the server ACKs all keys at t=0.
        for k in ["h", "e", "l", "l", "o"] {
            rig.key(k, &screen);
        }
        rig.ack(COOKED);
        assert!(rig.p.is_showing());
        // At t=400ms (before UNMATCHED_AFTER_ACK=500ms), remote echoes "he" (partial prefix).
        rig.now += Duration::from_millis(400);
        screen.echo("he");
        screen.reconcile_at(&mut rig.p, rig.now);
        assert!(rig.p.is_showing(), "remaining suffix 'llo' stays drawn");
        // At t=600ms (past initial ack + 500ms, but only 200ms since last progress at t=400ms):
        // must NOT expire and tear down the remaining suffix!
        rig.now += Duration::from_millis(200);
        assert!(!rig.p.expire(rig.now), "active partial-prefix echo keeps the grace window alive");
        assert!(rig.p.is_showing());
        // Remaining suffix "llo" arrives at t=650ms and confirms cleanly without rollback.
        rig.now += Duration::from_millis(50);
        screen.echo("llo");
        screen.reconcile_at(&mut rig.p, rig.now);
        assert!(!rig.p.is_showing(), "fully confirmed");
        assert!(rig.p.confirmed, "epoch stayed proven with zero rollback");
        // If no further progress arrives for UNMATCHED_AFTER_ACK after progress, it still expires.
        rig.key("!", &screen);
        rig.ack(COOKED);
        assert!(rig.p.is_showing());
        assert!(rig.p.expire(rig.now + UNMATCHED_AFTER_ACK), "true timeout still expires");
        assert!(!rig.p.is_showing());
    }
}
