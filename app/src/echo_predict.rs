//! Local echo prediction for remote terminals (mosh style).
//!
//! Pure state machine, no GPUI, so every rule is unit tested without a window.
//!
//! What it does: printable keys typed into a remote terminal are drawn at once,
//! underlined, instead of waiting a round trip for the remote echo. The remote
//! output stays authoritative: every frame is compared with the predictions and
//! any disagreement drops them all (rollback), after which the screen shows only
//! what the remote sent.
//!
//! When it shows nothing early:
//! - The terminal is local, the setting is off, or the core lacks `regina_echo`
//!   (older herdr cores send plain DATA and no `PTY_STATE`).
//! - No positive input ACK has arrived on this attachment yet (`ack_seq == 0`).
//!   A relay to a hop without `regina_echo` never confirms a sequence, so it
//!   never predicts.
//! - The remote PTY reports canonical no-echo (`ICANON` on, `ECHO` off), or
//!   the sample is unknown or was invalidated (`PTY_STATE` 0/0 after a lost line).
//! - Alternate screen, mouse tracking, Kitty keyboard mode, a hidden cursor
//!   (TUIs such as Claude Code's input box draw their own), scrollback view,
//!   IME composition, a resize, or the run would reach the last column.
//! - A new epoch has not been proven yet. Enter, Tab, Escape, arrows, control
//!   keys, pastes, a mismatch, a mode change, or remote output arriving while
//!   nothing was predicted all start a new epoch. Keys of an unproven epoch are
//!   tracked but hidden until a matching visible echo and its ACK have arrived.
//! - Keys sent while nothing was tracked (after a rollback, a control key, ...)
//!   are still in flight: a new run starts only once the input ACK watermark
//!   covers them, so a run's origin is never computed from a stale cursor.
//!
//! Termios: a line editor (bash readline, zsh, fish) switches `ECHO` and
//! `ICANON` off while it edits and echoes keys itself. That state is
//! "application echo": predicted only under the same epoch proof. Only the
//! cooked no-echo state is distinguishable from application echo. Termios
//! samples and ACKs do not describe how the program will handle the next key.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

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
    /// The cursor's cell in the active screen.
    pub cursor: (u16, u16),
    pub cols: u16,
}

impl PredictContext {
    fn allows(&self) -> bool {
        !self.alt_screen
            && !self.mouse_tracking
            && self.kitty_keyboard_flags == 0
            && !self.scrolled
            && !self.marked
            && self.cursor_visible
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Char(char),
    Backspace,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    seq: u64,
    op: Op,
    sent_at: Instant,
    acked_at: Option<Instant>,
}

/// Predicted edits on one row, from one origin.
#[derive(Debug)]
struct Run {
    origin: (u16, u16),
    cols: u16,
    ops: VecDeque<Pending>,
    /// The first `matched` ops are already on the authoritative screen.
    matched: usize,
    /// A backspace echo can be split across DATA frames.
    erase: &'static [u8],
}

impl Run {
    fn text(&self, ops: usize) -> Vec<char> {
        let mut text = Vec::new();
        for p in self.ops.iter().take(ops) {
            match p.op {
                Op::Char(c) => text.push(c),
                Op::Backspace => {
                    text.pop();
                }
            }
        }
        text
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
    pub cells: Vec<PredictedCell>,
    pub cursor: (u16, u16),
}

#[derive(Debug)]
pub struct Predictor {
    enabled: bool,
    mode: EchoMode,
    ack_seq: u64,
    sent_seq: u64,
    /// Keys up to this sequence were sent without being tracked; no run starts before they are acknowledged.
    untracked_through: u64,
    /// The current epoch was proven by an authoritative echo.
    confirmed: bool,
    run: Option<Run>,
    /// Earliest matching visible key in this epoch, awaiting its ACK.
    proof_seq: Option<u64>,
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
            mode: EchoMode::Unknown,
            ack_seq: 0,
            sent_seq: 0,
            untracked_through: 0,
            confirmed: false,
            run: None,
            proof_seq: None,
        }
    }

    /// A new attachment: sequences restart at 1, nothing reported is trusted.
    /// `enabled`: the setting is on, the terminal is remote and the core speaks `regina_echo`.
    pub fn attach(&mut self, enabled: bool) {
        *self = Self { enabled, ..Self::new() };
    }

    /// The line to the core dropped: nothing more is known about the remote PTY.
    pub fn line_lost(&mut self) {
        self.mode = EchoMode::Unknown;
        self.ack_seq = 0;
        self.invalidate();
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Something is drawn early right now (given a context that allows it).
    pub fn is_showing(&self) -> bool {
        self.confirmed && self.run.as_ref().is_some_and(|r| r.matched < r.ops.len() && r.erase.is_empty())
    }

    /// Drops every prediction and starts a new, unproven epoch. Everything sent so
    /// far must be acknowledged before a new run starts.
    pub fn invalidate(&mut self) {
        self.run = None;
        self.confirmed = false;
        self.proof_seq = None;
        self.untracked_through = self.untracked_through.max(self.sent_seq);
    }

    pub fn on_unpredicted_input(&mut self, seq: u64) {
        if self.enabled {
            self.sent_seq = self.sent_seq.max(seq);
            self.invalidate();
        }
    }

    /// Records human input sent as `INPUT_SEQ` number `seq` (0: sent as legacy DATA).
    pub fn on_input(&mut self, seq: u64, bytes: &[u8], ctx: &PredictContext, now: Instant) {
        if !self.enabled || bytes.is_empty() {
            return;
        }
        if seq <= self.sent_seq {
            // Sequences only grow within an attachment; anything else is not ours to model.
            self.invalidate();
            return;
        }
        self.sent_seq = seq;
        let Some(op) = classify(bytes) else {
            // Enter, Tab, Escape, arrows, control keys, pastes: the remote may change mode now.
            self.invalidate();
            return;
        };
        if !self.mode.allows() || !ctx.allows() || !ctx.at_ground {
            self.invalidate();
            return;
        }
        if self.run.as_ref().is_some_and(|r| r.cols != ctx.cols) {
            self.invalidate();
            return;
        }
        if self.run.is_none() {
            // A run needs a positive ACK on this attachment and nothing untracked in flight.
            if op == Op::Backspace || self.ack_seq == 0 || self.ack_seq < self.untracked_through {
                self.invalidate();
                return;
            }
            self.run = Some(Run { origin: ctx.cursor, cols: ctx.cols, ops: VecDeque::new(), matched: 0, erase: &[] });
        }
        let run = self.run.as_mut().expect("run");
        let len = run.text(run.ops.len()).len() as u16;
        let fits = match op {
            Op::Char(_) => run.origin.0.saturating_add(len).saturating_add(1) < run.cols,
            Op::Backspace => len > 0,
        };
        if !fits || run.ops.len() >= MAX_OPS {
            // Line wrap and erasing into text it did not predict belong to the remote.
            self.invalidate();
            return;
        }
        run.ops.push_back(Pending { seq, op, sent_at: now, acked_at: None });
    }

    /// `PTY_STATE`: sampled termios flags and the cumulative input ACK.
    pub fn on_pty_state(&mut self, flags: u8, ack_seq: u64, now: Instant) {
        if !self.enabled {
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
        if mode != self.mode {
            self.mode = mode;
            self.invalidate();
        }
        // Reordered or repeated ACKs never move the watermark back.
        self.ack_seq = self.ack_seq.max(ack_seq);
        if let Some(run) = self.run.as_mut() {
            for p in run.ops.iter_mut().filter(|p| p.seq <= ack_seq) {
                p.acked_at.get_or_insert(now);
            }
        }
        self.confirm_proof();
    }

    fn confirm_proof(&mut self) {
        if self.proof_seq.is_some_and(|seq| seq <= self.ack_seq) {
            self.confirmed = true;
            self.proof_seq = None;
        }
    }

    /// Accepts only ordered, modelled echo bytes and verifies the resulting live
    /// screen. A redraw that happens to leave the expected cursor and cells is
    /// still a redraw. This runs on receipt, even if the pane is never painted.
    pub fn on_output(&mut self, bytes: &[u8], ctx: &PredictContext, mut cell_at: impl FnMut(u16, u16) -> Option<char>) -> bool {
        if !self.enabled || bytes.is_empty() {
            return false;
        }
        let showing = self.is_showing();
        let Some(run) = self.run.as_mut().filter(|run| ctx.allows() && self.mode.allows() && run.cols == ctx.cols) else {
            self.invalidate();
            return showing;
        };
        let before = run.matched;
        let old_len = run.text(before).len();
        for &byte in bytes {
            let Some(p) = run.ops.get(run.matched) else {
                self.invalidate();
                return showing;
            };
            match (p.op, run.erase, byte) {
                (Op::Char(ch), [], b) if ch as u8 == b => run.matched += 1,
                (Op::Backspace, [], 8) => run.erase = b" ",
                (Op::Backspace, b" ", b' ') => run.erase = b"\x08",
                (Op::Backspace, b" ", 0x1b) => run.erase = b"[K",
                (Op::Backspace, [next, rest @ ..], b) if b == *next => {
                    run.erase = rest;
                    if rest.is_empty() {
                        run.matched += 1;
                    }
                }
                _ => {
                    self.invalidate();
                    return showing;
                }
            }
        }
        if !run.erase.is_empty() {
            return showing;
        }
        let (col, row) = run.origin;
        let text = run.text(run.matched);
        if !ctx.at_ground || ctx.cursor != (col + text.len() as u16, row)
            || (0..text.len().max(old_len)).any(|i| cell_at(col + i as u16, row) != Some(text.get(i).copied().unwrap_or(' ')))
        {
            self.invalidate();
            return showing;
        }
        if !self.confirmed && self.proof_seq.is_none() {
            let mut erased = 0;
            for p in run.ops.range(before..run.matched).rev() {
                match p.op {
                    Op::Backspace => erased += 1,
                    Op::Char(_) if erased > 0 => erased -= 1,
                    Op::Char(ch) if ch.is_ascii_graphic() && ch != '*' => self.proof_seq = Some(p.seq),
                    Op::Char(_) => {}
                }
            }
        }
        let advanced = run.matched > before;
        if run.matched == run.ops.len() {
            self.run = None;
        }
        self.confirm_proof();
        self.is_showing() != showing || (showing && advanced)
    }

    /// Drops predictions whose echo is overdue. Returns whether anything was dropped.
    pub fn expire(&mut self, now: Instant) -> bool {
        let overdue = self.run.as_ref().is_some_and(|run| {
            run.ops.iter().skip(run.matched).any(|p| {
                now.saturating_duration_since(p.sent_at) >= UNMATCHED_AFTER_SEND
                    || p.acked_at.is_some_and(|at| now.saturating_duration_since(at) >= UNMATCHED_AFTER_ACK)
            })
        });
        if overdue {
            let showing = self.is_showing();
            self.invalidate();
            return showing;
        }
        false
    }

    /// When `expire` may next drop something.
    pub fn next_deadline(&self) -> Option<Instant> {
        let run = self.run.as_ref()?;
        run.ops
            .iter()
            .skip(run.matched)
            .flat_map(|p| [Some(p.sent_at + UNMATCHED_AFTER_SEND), p.acked_at.map(|at| at + UNMATCHED_AFTER_ACK)])
            .flatten()
            .min()
    }

    /// What to draw over the authoritative grid: predicted cells (underlined by
    /// the renderer) and the predicted cursor.
    pub fn overlay(&self, ctx: &PredictContext) -> Option<Overlay> {
        if !self.is_showing() || !self.mode.allows() || !ctx.allows() || !ctx.at_ground {
            return None;
        }
        let run = self.run.as_ref()?;
        if run.cols != ctx.cols {
            return None;
        }
        let shown = run.text(run.matched);
        let full = run.text(run.ops.len());
        let (col0, row) = run.origin;
        let cells = (0..full.len().max(shown.len()))
            .filter(|&i| full.get(i) != shown.get(i))
            .map(|i| PredictedCell { col: col0 + i as u16, row, ch: full.get(i).copied().unwrap_or(' ') })
            .collect();
        Some(Overlay { cells, cursor: (col0 + full.len() as u16, row) })
    }
}

/// A key the predictor can model: one printable ASCII character, or one backspace.
fn classify(bytes: &[u8]) -> Option<Op> {
    match bytes {
        [0x7f] | [0x08] => Some(Op::Backspace),
        [b] if b.is_ascii_graphic() || *b == b' ' => Some(Op::Char(*b as char)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            cursor: (col, row),
            cols: 80,
        }
    }

    /// A tiny remote screen: one row of text and a cursor.
    struct Screen {
        row: u16,
        text: Vec<char>,
        cursor: (u16, u16),
        output: Vec<u8>,
    }

    impl Screen {
        fn new(prompt: &str, row: u16) -> Self {
            let text: Vec<char> = prompt.chars().collect();
            Self { row, cursor: (text.len() as u16, row), text, output: prompt.as_bytes().to_vec() }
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
            let (text, row) = (&self.text, self.row);
            p.on_output(&std::mem::take(&mut self.output), &ctx(self.cursor.0, self.cursor.1), |c, r| {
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
            self.key_ctx(s, ctx(screen.cursor.0, screen.cursor.1));
        }
        fn key_ctx(&mut self, s: &str, c: PredictContext) {
            self.seq += 1;
            self.p.on_input(self.seq, s.as_bytes(), &c, self.now);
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
            assert!(rig.p.overlay(&ctx(screen.cursor.0, 0)).is_none(), "unproven epoch drew {k}");
        }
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
        rig.p.on_output(b"\x08\x1b", &PredictContext { at_ground: false, ..ctx(start, 0) }, |_, _| Some('a'));
        assert!(!rig.p.is_showing(), "do not draw over a partially received erase");
        assert!(rig.p.next_deadline().is_some(), "its echo has not finished");
        rig.p.on_output(b"[K", &ctx(start, 0), |_, _| Some(' '));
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
        for k in ["\r", "\t", "\x1b", "\x1b[A", "\x03", "\x04", "pasted text", "é"] {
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
        // Erasing text it did not predict is left to the remote.
        rig.key("\x7f", &screen);
        assert!(!rig.p.is_showing());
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
        assert!(rig.p.on_output(b"a", &PredictContext { alt_screen: true, ..ctx(screen.cursor.0, 0) }, |_, _| Some('a')));
        assert!(!rig.p.is_showing());
        // A screen that was resized cannot reconcile an old prediction.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        rig.key("a", &screen);
        assert!(rig.p.on_output(b"a", &PredictContext { cols: 40, ..ctx(screen.cursor.0, 0) }, |_, _| Some('a')));
        // Never predicts into the last column: wrapping is the remote's.
        let mut screen = Screen::new("$ ", 0);
        let mut rig = Rig::proven(COOKED, &mut screen);
        let narrow = |col| PredictContext { cols: screen.cursor.0 + 2, ..ctx(col, 0) };
        rig.key_ctx("a", narrow(screen.cursor.0));
        assert!(rig.p.is_showing());
        rig.key_ctx("b", narrow(screen.cursor.0));
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn claude_code_input_box_is_never_predicted() {
        // Claude Code (Ink): raw mode, hidden terminal cursor, its own inverse-video caret,
        // and every key redraws the box from rows above.
        let mut p = Predictor::new();
        p.attach(true);
        let now = Instant::now();
        let tui = PredictContext { cursor_visible: false, ..ctx(4, 10) };
        p.on_pty_state(RAW, 0, now);
        let mut seq = 0;
        for k in "hello".chars() {
            seq += 1;
            p.on_input(seq, k.to_string().as_bytes(), &tui, now);
            p.on_pty_state(RAW, seq, now);
            p.on_output(b"\x1b[3A\x1b[J", &tui, |_, _| Some('x'));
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
        rig.p.on_input(rig.seq, b"b", &ctx(screen.cursor.0, 0), rig.now);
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
        rig.key("\r", &screen); // in flight, untracked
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
        // herdr 0.1.19: no regina_echo, input goes as DATA (seq 0), no PTY_STATE.
        let mut p = Predictor::new();
        p.attach(false);
        let now = Instant::now();
        p.on_pty_state(COOKED, 0, now);
        for k in "echo hi".bytes() {
            p.on_input(0, &[k], &ctx(2, 0), now);
            p.on_output(b" ", &ctx(2, 0), |_, _| Some(' '));
        }
        assert!(!p.is_showing());
        assert!(p.overlay(&ctx(2, 0)).is_none());

        // A regina core relaying to an old hop: sequenced locally, but never acknowledged.
        let mut p = Predictor::new();
        p.attach(true);
        p.on_pty_state(COOKED, 0, now);
        let mut col = 2;
        for (i, k) in "echo hi".chars().enumerate() {
            p.on_input(i as u64 + 1, k.to_string().as_bytes(), &ctx(col, 0), now);
            col += 1;
            p.on_pty_state(COOKED, 0, now);
            p.on_output(k.to_string().as_bytes(), &ctx(col, 0), |_, _| Some(k));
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
}
