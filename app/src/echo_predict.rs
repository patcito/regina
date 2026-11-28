//! Zero-flash local echo prediction for remote terminals.
//!
//! Pure-Rust state machine (no GPUI dependency) so it can be thoroughly
//! unit-tested without a window system.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Termios flag bit 0: ECHO is enabled on the remote PTY.
pub const FLAG_ECHO: u8 = 1;
/// Termios flag bit 1: ICANON is enabled on the remote PTY.
pub const FLAG_ICANON: u8 = 2;

/// Maximum input bytes buffered during a transient disconnect (4 KiB).
pub const MAX_DISCONNECT_BUFFER: usize = 4096;
/// Maximum age for an acknowledged prediction that has not yet been rendered on the grid.
pub const STALE_ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum acknowledged-but-unrendered predictions retained before expiring stale entries.
const MAX_ACKED_PENDING: usize = 64;

/// Decoded remote PTY termios flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PtyFlags {
    pub echo: bool,
    pub icanon: bool,
}

impl PtyFlags {
    pub fn from_bits(bits: u8) -> Self {
        Self { echo: (bits & FLAG_ECHO) != 0, icanon: (bits & FLAG_ICANON) != 0 }
    }

    #[cfg(test)]
    pub fn to_bits(self) -> u8 {
        (if self.echo { FLAG_ECHO } else { 0 }) | (if self.icanon { FLAG_ICANON } else { 0 })
    }
}

/// Terminal state snapshot needed to decide whether local echo prediction is safe.
#[derive(Clone, Copy, Debug, Default)]
pub struct PredictContext {
    pub alt_screen: bool,
    pub mouse_tracking: bool,
    pub kitty_keyboard_flags: u8,
    pub from_bottom: u64,
    pub marked: bool,
    pub cursor: (u16, u16),
    pub cols: u16,
}

/// A single predicted edit at the current line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredictedOp {
    /// Insert a single-width printable character at the current predicted cursor.
    Char(char),
    /// Erase the previous character within the current predicted run.
    Backspace,
}

/// A predicted cell to overlay on the grid in normal cell fg/bg (no underline/dim/flash).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PredictedCell {
    pub col: u16,
    pub row: u16,
    pub ch: char,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPrediction {
    seq: u64,
    op: PredictedOp,
    acked_at: Option<Instant>,
}

/// Local echo predictor + bounded disconnect input buffer.
pub struct Predictor {
    is_remote: bool,
    server_supports_regina_echo: bool,
    flags: PtyFlags,
    /// True only once the remote PTY has positively echoed a printable character on the
    /// current line while `ECHO && ICANON` are enabled (cleared on attach, line loss,
    /// command/control transitions, or unsolicited server output).
    mode_confirmed: bool,
    /// Pending first-character echo probe `(origin, ch)` used to prove ECHO is actually active
    /// on the current line before enabling prediction for subsequent characters.
    echo_probe: Option<((u16, u16), char)>,
    /// True once fresh authoritative `Stream::Data` has been written to the VT since the last
    /// grid reconciliation. Prevents arbitrary repaints from invalidating `mode_confirmed` or
    /// consuming an un-echoed `echo_probe` before server output arrives.
    output_dirty: bool,
    next_seq: u64,
    ack_seq: u64,
    /// Anchor `(col, row)` where the current predicted run began.
    origin: Option<(u16, u16)>,
    /// Pending unrendered operations with their assigned input sequence numbers.
    pending: VecDeque<PendingPrediction>,
    /// Bounded 4 KiB buffer for keystrokes typed while temporarily disconnected.
    disconnect_buf: Vec<u8>,
}

impl Predictor {
    pub fn new(is_remote: bool, server_supports_regina_echo: bool) -> Self {
        Self {
            is_remote,
            server_supports_regina_echo,
            flags: PtyFlags::default(),
            mode_confirmed: false,
            echo_probe: None,
            output_dirty: false,
            next_seq: 1,
            ack_seq: 0,
            origin: None,
            pending: VecDeque::new(),
            disconnect_buf: Vec::new(),
        }
    }

    /// Resets stream-scoped sequence & prediction state when attaching to a new core/channel,
    /// while keeping `disconnect_buf` intact for replay after attach.
    pub fn reset_for_core(&mut self, server_supports_regina_echo: bool) {
        self.server_supports_regina_echo = server_supports_regina_echo;
        self.flags = PtyFlags::default();
        self.mode_confirmed = false;
        self.echo_probe = None;
        self.output_dirty = false;
        self.next_seq = 1;
        self.ack_seq = 0;
        self.clear_predictions();
    }

    /// Clears cached PTY mode on transport loss so prediction stays suppressed until fresh echo proof.
    pub fn on_line_lost(&mut self) {
        self.flags = PtyFlags::default();
        self.mode_confirmed = false;
        self.echo_probe = None;
        self.output_dirty = false;
        self.clear_predictions();
    }

    /// Records that fresh authoritative `Stream::Data` was ingested into the VT and must be
    /// reconciled on the next frame (even when `pending` is empty, so first-character probes
    /// confirm and unsolicited output invalidates `mode_confirmed`).
    pub fn note_server_output(&mut self) {
        self.output_dirty = true;
    }

    /// True when the renderer should call `reconcile_output` against the latest authoritative grid.
    pub fn needs_reconcile(&self) -> bool {
        self.output_dirty || !self.pending.is_empty()
    }

    /// Whether local echo prediction is currently permitted.
    pub fn is_active(&self, ctx: &PredictContext) -> bool {
        self.is_remote
            && self.server_supports_regina_echo
            && self.mode_confirmed
            && self.flags.echo
            && self.flags.icanon
            && !ctx.alt_screen
            && !ctx.mouse_tracking
            && ctx.kitty_keyboard_flags == 0
            && ctx.from_bottom == 0
            && !ctx.marked
    }

    #[cfg(test)]
    pub fn flags(&self) -> PtyFlags {
        self.flags
    }

    pub fn has_predictions(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn clear_predictions(&mut self) {
        self.pending.clear();
        self.origin = None;
    }

    /// Records outgoing human input and returns the sequence number assigned to it
    /// (`0` if not sequenced / prediction inactive).
    pub fn on_input(&mut self, bytes: &[u8], ctx: &PredictContext) -> u64 {
        if bytes.is_empty() {
            return 0;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);

        // Any line-submit or control transition may quietly switch the remote PTY to
        // ECHO-off (e.g. `sudo`, `ssh`, `read -s`, `stty -echo`) before any output arrives.
        // Require positive echo proof of a printable character on the new line before predicting.
        if bytes.iter().any(|&b| matches!(b, b'\r' | b'\n' | 0x03 | 0x04 | 0x1a | 0x1b)) {
            self.mode_confirmed = false;
            self.echo_probe = None;
            self.clear_predictions();
            return if self.is_remote && self.server_supports_regina_echo { seq } else { 0 };
        }

        if !self.is_active(ctx) {
            self.clear_predictions();
            // Arm a single-character echo probe when ECHO|ICANON are reported on a safe grid
            // context: the character is NOT predicted locally, and only if the remote PTY
            // authoritatively echoes it back do we confirm prediction for the rest of the line.
            if self.is_remote
                && self.server_supports_regina_echo
                && !self.mode_confirmed
                && self.flags.echo
                && self.flags.icanon
                && !ctx.alt_screen
                && !ctx.mouse_tracking
                && ctx.kitty_keyboard_flags == 0
                && ctx.from_bottom == 0
                && !ctx.marked
                && let Ok(s) = std::str::from_utf8(bytes)
            {
                let mut chars = s.chars();
                if let Some(ch) = chars.next()
                    && chars.next().is_none()
                    && is_predictable_char(ch)
                {
                    self.echo_probe = Some((ctx.cursor, ch));
                } else {
                    self.echo_probe = None;
                }
            }
            return if self.is_remote && self.server_supports_regina_echo { seq } else { 0 };
        }

        // Single backspace (DEL 0x7f or BS 0x08): only predict within the current predicted run.
        if bytes == [0x7f] || bytes == [0x08] {
            if self.predicted_chars().is_empty() {
                // Erasing into unpredicted server text: clear predictions and let server paint.
                self.clear_predictions();
            } else {
                self.pending.push_back(PendingPrediction { seq, op: PredictedOp::Backspace, acked_at: None });
            }
            return seq;
        }

        // Multi-byte pastes, control characters, Escape sequences, Enter, Tab, arrows clear predictions.
        let Ok(s) = std::str::from_utf8(bytes) else {
            self.clear_predictions();
            return seq;
        };
        let mut chars = s.chars();
        let Some(ch) = chars.next() else {
            return seq;
        };
        if chars.next().is_some() || !is_predictable_char(ch) {
            self.clear_predictions();
            return seq;
        }

        if self.origin.is_none() {
            self.origin = Some(ctx.cursor);
        }

        // Never predict past the right edge of the viewport (line wrap belongs to the server).
        let (orig_col, _) = self.origin.unwrap();
        let current_len = self.predicted_chars().len() as u16;
        if orig_col.saturating_add(current_len).saturating_add(1) >= ctx.cols {
            self.clear_predictions();
            return seq;
        }

        self.pending.push_back(PendingPrediction { seq, op: PredictedOp::Char(ch), acked_at: None });
        seq
    }

    /// Updates remote PTY termios flags and ack sequence from `Stream::PtyState`.
    /// Immediately suppresses and clears predictions if `!flags.echo` or `!flags.icanon`.
    /// Predicted cells stay visible until authoritative output arrives in `reconcile_grid` /
    /// `reconcile_output`, using `ack_seq` only to bound/expire stale un-rendered predictions.
    pub fn on_pty_state(&mut self, flags_bits: u8, ack_seq: u64) {
        self.on_pty_state_at(flags_bits, ack_seq, Instant::now());
    }

    pub fn on_pty_state_at(&mut self, flags_bits: u8, ack_seq: u64, now: Instant) {
        self.flags = PtyFlags::from_bits(flags_bits);
        self.ack_seq = self.ack_seq.max(ack_seq);
        if !self.flags.echo || !self.flags.icanon {
            self.mode_confirmed = false;
            self.echo_probe = None;
            self.clear_predictions();
            return;
        }
        let mut acked_count = 0usize;
        for entry in &mut self.pending {
            if entry.seq <= self.ack_seq {
                entry.acked_at.get_or_insert(now);
                acked_count += 1;
            }
        }
        if acked_count > MAX_ACKED_PENDING {
            self.clear_predictions();
        }
    }

    /// Expires stale acknowledged predictions whose output has not materialized within `max_age`.
    /// Returns `true` if predictions were cleared.
    pub fn expire_stale_at(&mut self, now: Instant, max_age: Duration) -> bool {
        if self
            .pending
            .front()
            .and_then(|p| p.acked_at)
            .is_some_and(|acked| now.saturating_duration_since(acked) >= max_age)
        {
            self.clear_predictions();
            return true;
        }
        false
    }

    pub fn expire_stale(&mut self) -> bool {
        self.expire_stale_at(Instant::now(), STALE_ACK_TIMEOUT)
    }

    /// Reconciles predictions against authoritative output bytes/cells and expires stale
    /// acknowledged predictions.
    pub fn reconcile_output<F>(&mut self, cursor: (u16, u16), cell_at: F) -> bool
    where
        F: FnMut(u16, u16) -> Option<char>,
    {
        let before = self.pending.len();
        self.reconcile_grid(cursor, cell_at);
        self.expire_stale();
        self.pending.len() != before
    }

    /// Silently reconciles pending predictions against the authoritative terminal
    /// grid cells and cursor position after `Stream::Data` is ingested.
    ///
    /// - Matching prefix is consumed with zero visual change.
    /// - Any mismatch (or cursor jumping to another row / before origin) silently clears predictions.
    pub fn reconcile_grid<F>(&mut self, cursor: (u16, u16), mut cell_at: F)
    where
        F: FnMut(u16, u16) -> Option<char>,
    {
        self.output_dirty = false;
        if let Some(((probe_col, probe_row), probe_ch)) = self.echo_probe.take() {
            if self.flags.echo
                && self.flags.icanon
                && cursor.1 == probe_row
                && cursor.0 > probe_col
                && cell_at(probe_col, probe_row) == Some(probe_ch)
            {
                self.mode_confirmed = true;
            }
        } else if self.pending.is_empty() {
            // Unsolicited server output while idle (e.g. a program printing a password prompt
            // or quietly changing terminal mode): require fresh echo proof on the next line.
            self.mode_confirmed = false;
        }
        let Some((orig_col, orig_row)) = self.origin else {
            return;
        };
        if self.pending.is_empty() {
            self.origin = None;
            return;
        }
        // If the server moved the cursor to a different row or left of origin, discard predictions.
        if cursor.1 != orig_row || cursor.0 < orig_col {
            self.clear_predictions();
            return;
        }

        let predicted = self.predicted_chars();
        let advanced = (cursor.0 - orig_col) as usize;
        if advanced == 0 {
            // Server hasn't echoed our predicted chars yet (e.g. unrelated output or partial wait).
            return;
        }
        if advanced > predicted.len() {
            // Server printed more than we predicted (e.g. autocomplete or prompt redraw).
            self.clear_predictions();
            return;
        }

        // Verify every cell from orig_col..cursor.0 matches our predicted prefix.
        for (i, &expected_ch) in predicted[..advanced].iter().enumerate() {
            let actual = cell_at(orig_col + i as u16, orig_row);
            if actual != Some(expected_ch) {
                self.clear_predictions();
                return;
            }
        }

        // Exact prefix match! Consume the matched operations silently and advance origin.
        let remaining_target = predicted.len() - advanced;
        let mut net = 0usize;
        let mut to_pop = 0usize;
        for entry in &self.pending {
            to_pop += 1;
            match entry.op {
                PredictedOp::Char(_) => net += 1,
                PredictedOp::Backspace => net = net.saturating_sub(1),
            }
            if net == advanced && self.pending.len().saturating_sub(to_pop) >= remaining_target {
                break;
            }
        }
        for _ in 0..to_pop {
            self.pending.pop_front();
        }
        if self.pending.is_empty() {
            self.origin = None;
        } else {
            self.origin = Some((cursor.0, orig_row));
        }
    }

    /// Computes the net visible predicted characters starting from `origin`.
    pub fn predicted_chars(&self) -> Vec<char> {
        let mut chars = Vec::new();
        for entry in &self.pending {
            match entry.op {
                PredictedOp::Char(c) => chars.push(c),
                PredictedOp::Backspace => {
                    chars.pop();
                }
            }
        }
        chars
    }

    /// Returns the predicted cells to render and the predicted cursor `(col, row)`.
    pub fn overlay(&self, ctx: &PredictContext) -> Option<(Vec<PredictedCell>, (u16, u16))> {
        if !self.is_active(ctx) || self.pending.is_empty() {
            return None;
        }
        let (orig_col, orig_row) = self.origin?;
        let chars = self.predicted_chars();
        let cells: Vec<PredictedCell> = chars
            .iter()
            .enumerate()
            .map(|(i, &ch)| PredictedCell { col: orig_col + i as u16, row: orig_row, ch })
            .collect();
        let cursor = (orig_col + cells.len() as u16, orig_row);
        Some((cells, cursor))
    }

    /// Buffers input bytes while disconnected (capped at 4 KiB).
    /// Ctrl+C (`0x03`) clears the buffer immediately.
    pub fn buffer_disconnect(&mut self, bytes: &[u8]) {
        if bytes.contains(&0x03) {
            self.disconnect_buf.clear();
            return;
        }
        let room = MAX_DISCONNECT_BUFFER.saturating_sub(self.disconnect_buf.len());
        self.disconnect_buf.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    /// Takes and clears the disconnect buffer on reconnect.
    pub fn take_disconnect_buffer(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.disconnect_buf)
    }

    #[cfg(test)]
    pub fn disconnect_buffer_len(&self) -> usize {
        self.disconnect_buf.len()
    }
}

/// Printable single-width ASCII / Latin characters safe to predict without width ambiguity.
fn is_predictable_char(ch: char) -> bool {
    if ch.is_control() {
        return false;
    }
    // Single-width printable ASCII (0x20..=0x7e).
    ch.is_ascii_graphic() || ch == ' '
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active_ctx(col: u16, row: u16) -> PredictContext {
        PredictContext {
            alt_screen: false,
            mouse_tracking: false,
            kitty_keyboard_flags: 0,
            from_bottom: 0,
            marked: false,
            cursor: (col, row),
            cols: 80,
        }
    }

    fn remote_predictor() -> Predictor {
        let mut p = Predictor::new(true, true);
        p.on_pty_state(FLAG_ECHO | FLAG_ICANON, 0);
        // Simulate an already-confirmed echoing line for unit tests that exercise mid-line prediction.
        p.mode_confirmed = true;
        p
    }

    #[test]
    fn normal_typing_prediction_and_cursor_offset() {
        let mut p = remote_predictor();
        let ctx = active_ctx(5, 2);
        assert_eq!(p.on_input(b"h", &ctx), 1);
        assert_eq!(p.on_input(b"i", &ctx), 2);
        assert_eq!(p.on_input(b"!", &ctx), 3);

        let (cells, cursor) = p.overlay(&ctx).unwrap();
        assert_eq!(
            cells,
            vec![
                PredictedCell { col: 5, row: 2, ch: 'h' },
                PredictedCell { col: 6, row: 2, ch: 'i' },
                PredictedCell { col: 7, row: 2, ch: '!' },
            ]
        );
        assert_eq!(cursor, (8, 2));
    }

    #[test]
    fn backspace_within_run_and_past_origin() {
        let mut p = remote_predictor();
        let ctx = active_ctx(10, 0);
        p.on_input(b"a", &ctx);
        p.on_input(b"b", &ctx);
        p.on_input(b"\x7f", &ctx); // DEL erases 'b'

        let (cells, cursor) = p.overlay(&ctx).unwrap();
        assert_eq!(cells, vec![PredictedCell { col: 10, row: 0, ch: 'a' }]);
        assert_eq!(cursor, (11, 0));

        // Backspace past origin clears predictions.
        p.on_input(b"\x7f", &ctx); // erases 'a'
        p.on_input(b"\x7f", &ctx); // past origin -> clear
        assert!(!p.has_predictions());
    }

    #[test]
    fn password_prompt_echo_false_immediately_suppresses_and_clears() {
        let mut p = remote_predictor();
        let ctx = active_ctx(10, 1);
        p.on_input(b"s", &ctx);
        assert!(p.has_predictions());

        // Remote PTY turns ECHO off (sudo / ssh password prompt).
        p.on_pty_state(FLAG_ICANON, 1);
        assert!(!p.has_predictions());
        assert!(!p.is_active(&ctx));

        // Further keystrokes are NOT predicted while ECHO is false.
        p.on_input(b"e", &ctx);
        p.on_input(b"c", &ctx);
        assert!(!p.has_predictions());
        assert!(p.overlay(&ctx).is_none());
    }

    #[test]
    fn alt_screen_vim_mouse_kitty_scroll_and_ime_suppress_prediction() {
        let mut p = remote_predictor();
        let base = active_ctx(0, 0);
        assert!(p.is_active(&base));

        let cases = [
            PredictContext { alt_screen: true, ..base },
            PredictContext { mouse_tracking: true, ..base },
            PredictContext { kitty_keyboard_flags: 1, ..base },
            PredictContext { from_bottom: 3, ..base },
            PredictContext { marked: true, ..base },
        ];
        for ctx in cases {
            assert!(!p.is_active(&ctx));
            p.on_input(b"x", &ctx);
            assert!(!p.has_predictions());
        }

        // Local terminal never predicts.
        let mut local = Predictor::new(false, true);
        local.on_pty_state(FLAG_ECHO | FLAG_ICANON, 0);
        assert!(!local.is_active(&base));

        // Control keys / Enter / Tab / Esc / arrows / paste clear predictions.
        p.on_input(b"a", &base);
        assert!(p.has_predictions());
        for clearing in [b"\r".as_slice(), b"\t", b"\x1b", b"\x1b[A", b"\x03", b"pasted"] {
            p.on_input(b"a", &base);
            assert!(p.has_predictions());
            p.on_input(clearing, &base);
            assert!(!p.has_predictions(), "input {clearing:?} must clear predictions");
            // Re-confirm line echo for the next iteration.
            p.mode_confirmed = true;
        }
    }

    #[test]
    fn silent_match_reconciliation_consumes_echoed_prefix() {
        let mut p = remote_predictor();
        let ctx = active_ctx(4, 3);
        p.on_input(b"l", &ctx);
        p.on_input(b"s", &ctx);
        p.on_input(b" ", &ctx);

        // Server echoes "ls" (cursor moved from 4 to 6).
        let grid = [(4u16, 'l'), (5, 's')];
        p.reconcile_grid((6, 3), |col, row| {
            if row != 3 {
                return None;
            }
            grid.iter().find(|(c, _)| *c == col).map(|(_, ch)| *ch)
        });

        // Remaining prediction is just ' ' at col 6, cursor at 7.
        let (cells, cursor) = p.overlay(&active_ctx(6, 3)).unwrap();
        assert_eq!(cells, vec![PredictedCell { col: 6, row: 3, ch: ' ' }]);
        assert_eq!(cursor, (7, 3));

        // Server echoes ' ' (cursor moves to 7) -> predictions fully consumed.
        p.reconcile_grid((7, 3), |col, row| (row == 3 && col == 6).then_some(' '));
        assert!(!p.has_predictions());
    }

    #[test]
    fn mismatch_rollback_silently_clears_predictions() {
        let mut p = remote_predictor();
        let ctx = active_ctx(4, 3);
        p.on_input(b"a", &ctx);
        p.on_input(b"b", &ctx);

        // Server echoed 'X' instead of 'a' -> mismatch clears predictions cleanly.
        p.reconcile_grid((5, 3), |col, row| (row == 3 && col == 4).then_some('X'));
        assert!(!p.has_predictions());
    }

    #[test]
    fn disconnect_buffer_caps_at_4kib_and_ctrl_c_clears() {
        let mut p = remote_predictor();
        p.buffer_disconnect(b"echo hi");
        assert_eq!(p.disconnect_buffer_len(), 7);

        // Ctrl+C clears buffered disconnect input.
        p.buffer_disconnect(b"\x03");
        assert_eq!(p.disconnect_buffer_len(), 0);

        // Bounded at 4 KiB.
        let big = vec![b'a'; MAX_DISCONNECT_BUFFER + 500];
        p.buffer_disconnect(&big);
        assert_eq!(p.disconnect_buffer_len(), MAX_DISCONNECT_BUFFER);

        let flushed = p.take_disconnect_buffer();
        assert_eq!(flushed.len(), MAX_DISCONNECT_BUFFER);
        assert_eq!(p.disconnect_buffer_len(), 0);
    }

    #[test]
    fn ack_seq_keeps_predictions_visible_until_output_renders_and_expires_stale() {
        let mut p = remote_predictor();
        let ctx = active_ctx(4, 1);
        let seq1 = p.on_input(b"h", &ctx);
        let seq2 = p.on_input(b"i", &ctx);
        assert_eq!((seq1, seq2), (1, 2));

        // PTY_STATE acks seq=2 before echoed bytes arrive: cells must NOT disappear!
        let t0 = Instant::now();
        p.on_pty_state_at(FLAG_ECHO | FLAG_ICANON, 2, t0);
        let (cells, cursor) = p.overlay(&ctx).unwrap();
        assert_eq!(
            cells,
            vec![
                PredictedCell { col: 4, row: 1, ch: 'h' },
                PredictedCell { col: 5, row: 1, ch: 'i' },
            ]
        );
        assert_eq!(cursor, (6, 1));

        // Echoed bytes arrive -> reconcile_grid consumes matching prefix silently.
        p.reconcile_grid((5, 1), |col, row| (row == 1 && col == 4).then_some('h'));
        let (cells, cursor) = p.overlay(&active_ctx(5, 1)).unwrap();
        assert_eq!(cells, vec![PredictedCell { col: 5, row: 1, ch: 'i' }]);
        assert_eq!(cursor, (6, 1));

        // Before stale timeout elapses, remaining acked prediction stays visible.
        assert!(!p.expire_stale_at(t0 + Duration::from_millis(500), STALE_ACK_TIMEOUT));
        assert!(p.has_predictions());

        // Past STALE_ACK_TIMEOUT, un-rendered acked prediction is expired cleanly.
        assert!(p.expire_stale_at(t0 + STALE_ACK_TIMEOUT, STALE_ACK_TIMEOUT));
        assert!(!p.has_predictions());
    }

    #[test]
    fn reset_for_core_resets_sequence_and_flags_while_keeping_disconnect_buffer() {
        let mut p = remote_predictor();
        let ctx = active_ctx(0, 0);
        assert_eq!(p.on_input(b"a", &ctx), 1);
        p.buffer_disconnect(b"queued");
        assert!(p.has_predictions());

        p.reset_for_core(false);
        assert!(!p.has_predictions());
        assert_eq!(p.flags(), PtyFlags::default());
        assert_eq!(p.disconnect_buffer_len(), 6);

        p.reset_for_core(true);
        assert_eq!(p.on_input(b"b", &ctx), 1, "sequence restarts at 1 on new core/channel");
    }

    #[test]
    fn quiet_switch_to_password_mode_after_enter_never_echoes_first_char() {
        let mut p = remote_predictor();
        let ctx = active_ctx(4, 1);

        // User types `s` + Enter.
        let s1 = p.on_input(b"s", &ctx);
        assert_eq!(s1, 1);
        assert!(p.has_predictions());
        let s_enter = p.on_input(b"\r", &ctx);
        assert_eq!(s_enter, 2);
        assert!(!p.has_predictions());

        // Even if Enter itself is ACKed with ECHO|ICANON (sampled on newline echo before `sudo`
        // disables ECHO), prediction MUST stay suppressed until a post-Enter printable char is echoed!
        p.on_pty_state(FLAG_ECHO | FLAG_ICANON, s_enter);
        assert!(!p.is_active(&ctx));

        // Program quietly disables ECHO without output: first password char must NOT predict.
        let s_pw = p.on_input(b"p", &ctx);
        assert_eq!(s_pw, 3);
        assert!(!p.has_predictions(), "first character after quiet password switch must never be predicted");

        // When the server does NOT echo 'p', reconcile_grid keeps prediction disabled.
        p.reconcile_grid((4, 1), |_, _| None);
        assert!(!p.is_active(&ctx));

        // On a normal echoing line, typing 'l' probes without predicting, and authoritative
        // server echo of 'l' re-arms prediction for subsequent characters on that line.
        let s_l = p.on_input(b"l", &ctx);
        assert_eq!(s_l, 4);
        assert!(!p.has_predictions(), "probe char itself is not predicted");
        p.reconcile_grid((5, 1), |col, row| (row == 1 && col == 4).then_some('l'));
        assert!(p.is_active(&active_ctx(5, 1)));
        p.on_input(b"s", &active_ctx(5, 1));
        assert!(p.has_predictions(), "subsequent char predicts once echo is proven");

        // Unsolicited server output while idle (e.g. background password prompt) clears confirmed mode.
        p.reconcile_grid((6, 1), |col, row| (row == 1 && col == 5).then_some('s'));
        assert!(!p.has_predictions());
        p.reconcile_grid((10, 2), |_, _| None);
        assert!(!p.is_active(&active_ctx(10, 2)));

        // Line loss also clears confirmed mode.
        p.mode_confirmed = true;
        p.on_line_lost();
        assert!(!p.is_active(&ctx));
    }

    #[test]
    fn production_paint_gate_confirms_first_char_probe_and_ignores_idle_repaints() {
        let mut p = Predictor::new(true, true);
        let ctx = active_ctx(4, 1);
        p.on_pty_state(FLAG_ECHO | FLAG_ICANON, 0);
        assert!(!p.is_active(&ctx));

        // First printable key arms echo_probe with empty pending queue.
        assert_eq!(p.on_input(b"l", &ctx), 1);
        assert!(!p.has_predictions());
        // Arbitrary repaint before server output arrives must NOT consume the probe.
        assert!(!p.needs_reconcile());

        // Authoritative Stream::Data arrives -> paint gate opens even though pending is empty.
        p.note_server_output();
        assert!(p.needs_reconcile());
        p.reconcile_output((5, 1), |col, row| (row == 1 && col == 4).then_some('l'));
        assert!(!p.needs_reconcile());
        assert!(p.is_active(&active_ctx(5, 1)));

        // Subsequent key predicts immediately.
        assert_eq!(p.on_input(b"s", &active_ctx(5, 1)), 2);
        assert!(p.has_predictions());
        assert!(p.needs_reconcile());

        // Server echoes 's' -> predictions drained.
        p.note_server_output();
        p.reconcile_output((6, 1), |col, row| (row == 1 && col == 5).then_some('s'));
        assert!(!p.has_predictions());
        assert!(!p.needs_reconcile());
        // Idle repaint with no new output keeps mode_confirmed intact.
        assert!(p.is_active(&active_ctx(6, 1)));

        // Unsolicited server output while idle invalidates mode_confirmed.
        p.note_server_output();
        assert!(p.needs_reconcile());
        p.reconcile_output((12, 2), |_, _| None);
        assert!(!p.is_active(&active_ctx(12, 2)));
    }
}
