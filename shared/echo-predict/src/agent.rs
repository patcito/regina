//! Instant typing for agent TUIs (Claude Code, Codex, Antigravity, opencode, ...).
//!
//! The conservative full-screen model ([`super::Tui`]) waits for a proof (an echo and
//! its ACK) before it draws anything, ends its run at every unexpected frame, and
//! draws nothing while the program is half way through a synchronized redraw. Agent
//! prompts repaint the whole input box on every key, often hundreds of milliseconds
//! late, so under that model typing into them feels remote.
//!
//! This model ([`Fast`]) draws every key at once, from the very first one, as an
//! overlay over the program's screen, and keeps it across the program's repaints:
//!
//! - **Start.** A printable key at the program's caret (the terminal cursor, or the
//!   inverse cell a program draws as its caret) starts a run there. Blanks to the right
//!   of the caret, or a placeholder (faint text, or any text right after a key that
//!   empties the input such as Enter), are allowed; other text is not (the key waits for
//!   its echo). `?` and `!` never start a run (they are commands at an empty prompt).
//! - **Edits.** Printable characters, Backspace, Delete, Left, Right, Ctrl+W, Ctrl+U,
//!   Ctrl+K, Home and End (the last four only when the run began at an empty input)
//!   are applied to the run's line; Kitty keyboard encodings (CSI u) are decoded, key
//!   release reports ignored.
//! - **Reconcile.** Every finished frame (at ground, outside synchronized output) is
//!   read at the run's place: a frame showing one of the predicted states confirms the
//!   keys up to it; a frame that is *behind* (the text as it was before the run, or a
//!   prefix of a predicted state: the program has not drawn the latest keys yet, or has
//!   cleared the row to redraw it) keeps the overlay as it is; anything else is a
//!   contradiction and drops the run at once. A run whose row moved (the box was
//!   redrawn a row lower) is re-anchored to the caret's row when that row starts with
//!   the same text left of the run.
//! - **End.** Enter, Escape, Tab, Up and Down, control keys, pastes, mouse clicks and
//!   anything else the model does not know drop the run (the overlay goes at once, never
//!   surviving an Enter); so do a resize, leaving the alternate screen, a mismatch and
//!   a key left unconfirmed for [`AGENT_UNECHOED`] while the program confirmed none. After such a key, a new run starts once
//!   the program has visibly reacted to it (its caret or caret row changed) or, when it
//!   does not, a little later than recent echoes took.
//!
//! Never in front of a secret: only in raw mode (`ICANON` off; a canonical no-echo PTY is
//! a password prompt), never when the caret's row or the two rows above it read like a
//! password, passphrase, token, secret, API key, PIN, OTP or code prompt, never right
//! after a masked character (`*`, `•`), never again on a row whose program drew a mask
//! where a key was predicted, and never after the program asked for no prediction with
//! `CSI ? 7578 h` (until `CSI ? 7578 l` or the next attachment).

use super::*;

/// A run whose oldest unconfirmed key is this old, and whose program confirmed nothing for as
/// long, is dropped (a slow program that keeps taking keys keeps its run).
pub const AGENT_UNECHOED: Duration = Duration::from_millis(1500);
/// After a key that can change the input non-locally (Enter, Escape, ...), a new run waits
/// for the program to react visibly, or at least this long once that key is acknowledged.
const GATE_MIN: Duration = Duration::from_millis(150);
/// ... and at most this long.
const GATE_MAX: Duration = Duration::from_millis(1000);
/// `CSI ? 7578 h`: the program asks the terminal not to predict its input.
pub const NO_PREDICT_ON: &[u8] = b"\x1b[?7578h";
/// `CSI ? 7578 l`: prediction allowed again.
pub const NO_PREDICT_OFF: &[u8] = b"\x1b[?7578l";
/// An OSC 7501 status report (not its `?` query): the program is an agent.
const STATUS_REPORT: &[u8] = b"\x1b]7501;";

/// How aggressively typing is predicted (Settings: "Instant typing prediction").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PredictionMode {
    /// Nothing is predicted.
    Off,
    /// Shells and full-screen programs only after an echo proved the epoch (the rules
    /// of the module documentation of `predict`).
    Conservative,
    /// As `Conservative`, and every key at once in a terminal running a known agent.
    #[default]
    Agents,
    /// As `Agents`, and every key at once in any full-screen program (alternate screen,
    /// mouse tracking, Kitty keyboard mode or a hidden cursor).
    Everywhere,
}

impl PredictionMode {
    pub const ALL: [PredictionMode; 4] = [PredictionMode::Off, PredictionMode::Conservative, PredictionMode::Agents, PredictionMode::Everywhere];

    /// The settings value: `off`, `conservative`, `agents`, `everywhere`.
    pub fn as_str(self) -> &'static str {
        match self {
            PredictionMode::Off => "off",
            PredictionMode::Conservative => "conservative",
            PredictionMode::Agents => "agents",
            PredictionMode::Everywhere => "everywhere",
        }
    }

    pub fn parse(s: &str) -> Option<PredictionMode> {
        PredictionMode::ALL.into_iter().find(|m| m.as_str() == s)
    }
}

/// What a key does to an agent's input line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AgentKey {
    Edit(Op),
    /// A key release (Kitty's report event types): nothing typed.
    Ignore,
    /// Anything else: Enter, Escape, Tab, Up, Down, control keys, pastes.
    Other,
}

/// A character the overlay can draw in one cell: printable ASCII, and the Latin, Greek and
/// Cyrillic letters (single width, no combining marks). Wide (CJK, emoji) are not predicted.
fn narrow(c: char) -> bool {
    matches!(c, ' '..='~' | '\u{a0}'..='\u{2ff}' | '\u{370}'..='\u{52f}')
}

/// A Kitty keyboard (`CSI ... u`) or modified legacy (`CSI 1 ; m : e X`) key.
fn csi_key(params: &[u8], fin: u8) -> AgentKey {
    let Ok(params) = std::str::from_utf8(params) else { return AgentKey::Other };
    let fields: Vec<&str> = params.split(';').collect();
    let mut mods_event = fields.get(1).copied().unwrap_or("1").split(':');
    let mods: u32 = mods_event.next().filter(|s| !s.is_empty()).and_then(|s| s.parse().ok()).unwrap_or(1);
    let event: u32 = mods_event.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    if event == 3 {
        return AgentKey::Ignore;
    }
    // Shift 1, Alt 2, Ctrl 4, Super 8, Hyper 16, Meta 32; Caps Lock 64 and Num Lock 128 do not count.
    let m = mods.saturating_sub(1) & !(64 | 128);
    if fin != b'u' {
        if m != 0 {
            return AgentKey::Other;
        }
        return match (fields.first().copied().unwrap_or(""), fin) {
            (_, b'D') => AgentKey::Edit(Op::Left),
            (_, b'C') => AgentKey::Edit(Op::Right),
            (_, b'H') | ("1" | "7", b'~') => AgentKey::Edit(Op::Home),
            (_, b'F') | ("4" | "8", b'~') => AgentKey::Edit(Op::End),
            ("3", b'~') => AgentKey::Edit(Op::Delete),
            _ => AgentKey::Other,
        };
    }
    let mut codes = fields.first().copied().unwrap_or("").split(':');
    let cp = codes.next().and_then(|s| s.parse::<u32>().ok()).and_then(char::from_u32);
    let shifted = codes.next().and_then(|s| s.parse::<u32>().ok()).and_then(char::from_u32);
    let text: Option<Vec<char>> = fields.get(2).map(|t| t.split(':').filter_map(|s| s.parse::<u32>().ok().and_then(char::from_u32)).collect());
    let Some(cp) = cp else { return AgentKey::Other };
    match (m, cp) {
        (0 | 1, _) if text.as_ref().is_some_and(|t| t.len() == 1 && narrow(t[0])) => AgentKey::Edit(Op::Char(text.unwrap()[0])),
        (0, '\u{7f}' | '\u{8}') => AgentKey::Edit(Op::Backspace),
        (0, c) if narrow(c) => AgentKey::Edit(Op::Char(c)),
        (1, _) => match shifted {
            Some(c) if narrow(c) => AgentKey::Edit(Op::Char(c)),
            _ => AgentKey::Other,
        },
        (4, 'w') => AgentKey::Edit(Op::WordRubout),
        (4, 'u') => AgentKey::Edit(Op::KillToStart),
        (4, 'k') => AgentKey::Edit(Op::KillToEnd),
        (4, 'a') => AgentKey::Edit(Op::Home),
        (4, 'e') => AgentKey::Edit(Op::End),
        (4, 'h') => AgentKey::Edit(Op::Backspace),
        (4, 'b') => AgentKey::Edit(Op::Left),
        (4, 'f') => AgentKey::Edit(Op::Right),
        _ => AgentKey::Other,
    }
}

/// The key typed, as an agent's input line sees it.
pub(super) fn agent_key(bytes: &[u8]) -> AgentKey {
    let op = match bytes {
        [0x7f] | [0x08] => Op::Backspace,
        [0x17] => Op::WordRubout,
        [0x15] => Op::KillToStart,
        [0x0b] => Op::KillToEnd,
        [0x01] => Op::Home,
        [0x05] => Op::End,
        [0x02] | b"\x1bOD" => Op::Left,
        [0x06] | b"\x1bOC" => Op::Right,
        b"\x1bOH" => Op::Home,
        b"\x1bOF" => Op::End,
        [0x1b, b'[', rest @ ..] if !rest.is_empty() => {
            let (params, fin) = rest.split_at(rest.len() - 1);
            let fin = fin[0];
            if !params.iter().all(|b| b.is_ascii_digit() || matches!(b, b';' | b':')) || !(fin.is_ascii_alphabetic() || fin == b'~') {
                return AgentKey::Other;
            }
            return csi_key(params, fin);
        }
        _ => {
            let Ok(s) = std::str::from_utf8(bytes) else { return AgentKey::Other };
            let mut chars = s.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) if narrow(c) => AgentKey::Edit(Op::Char(c)),
                _ => AgentKey::Other,
            };
        }
    };
    AgentKey::Edit(op)
}

/// Words that make a row a secret prompt even without a prompt's punctuation ("Enter your API
/// key", "Passwort für pat"), when on the row right above the caret's. English and
/// the languages sudo, ssh and PAM are translated into most often.
const STRONG_SECRET_WORDS: &[&str] = &[
    "password",
    "passphrase",
    "passcode",
    "passwd",
    "api key",
    "api-key",
    "apikey",
    "private key",
    "secret key",
    "access key",
    "passwort",
    "kennwort",
    "mot de passe",
    "contraseña",
    "contrasena",
    "senha",
    "parola d'ordine",
    "wachtwoord",
    "hasło",
    "haslo",
    "heslo",
    "jelszó",
    "salasana",
    "lösenord",
    "losenord",
    "adgangskode",
    "passord",
    "şifre",
    "sifre",
    "parolă",
    "пароль",
    "κωδικός",
    "סיסמה",
    "كلمة المرور",
    "パスワード",
    "暗証番号",
    "密码",
    "密碼",
    "口令",
    "비밀번호",
    "암호",
    "mật khẩu",
    "รหัสผ่าน",
];

/// Words that make a prompt a secret one.
const SECRET_WORDS: &[&str] = &[
    "parola",
    "clave",
    "secret",
    "token",
    "api key",
    "api-key",
    "apikey",
    "pin",
    "otp",
    "2fa",
    "mfa",
    "one-time",
    "verification code",
    "auth code",
    "security code",
    "code",
];

/// Characters a program masks secret input with.
pub(super) fn mask(c: char) -> bool {
    matches!(c, '*' | '•' | '●' | '∙' | '◦' | '⁕')
}

/// A row that reads like a prompt for a secret: a secret word (whole word, any case) and the
/// row ending in `:`, `?`, `>` or `›` (a prompt waiting for input), or the word followed by `:`.
/// Transcript text that merely mentions a token ("1.2k tokens", "the token is set.") is not.
pub fn looks_secret(row: &str) -> bool {
    secret_in(row, false)
}

/// A row that names a secret outright ("Enter your API key", "Passwort für pat"): a strong
/// secret word, whatever the punctuation. Checked on the row right above the caret's.
pub fn names_secret(row: &str) -> bool {
    secret_in(row, true)
}

fn secret_in(row: &str, strong_alone: bool) -> bool {
    let text: String = row.chars().filter(|c| !('\u{2500}'..='\u{257f}').contains(c)).collect::<String>().to_lowercase();
    let text = text.trim_end();
    let prompt_end = text.ends_with([':', '?', '>', '›', '❯', '：', '？']);
    let alnum = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    // Scripts written without spaces between words (CJK, Thai, ...) have no word boundary to check.
    let spaced = |w: &str| w.chars().all(|c| c.is_ascii() || ('\u{80}'..'\u{530}').contains(&c));
    let found = |w: &str, alone: bool| {
        text.match_indices(w).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after_s = &text[at + w.len()..];
            if spaced(w) && (alnum(before) || alnum(after_s.chars().next())) {
                return false;
            }
            alone || prompt_end || after_s.trim_start().starts_with([':', '：'])
        })
    };
    STRONG_SECRET_WORDS.iter().any(|w| found(w, strong_alone)) || SECRET_WORDS.iter().any(|w| found(w, false))
}

/// The last finished frame, as far as typing at it is concerned. A key typed while the
/// program is half way through a redraw (synchronized output, a split escape) starts its
/// run from here.
#[derive(Clone, Debug)]
pub(super) struct Snap {
    /// The program's caret (the terminal cursor, or the inverse cell it draws).
    pub caret: (u16, u16),
    pub cols: u16,
    pub rows: u16,
    pub alt: bool,
    pub tuiish: bool,
    /// The caret's row, every cell (`UNREADABLE` where it cannot be read).
    pub row: Vec<char>,
    /// Up to two rows above the caret's row, as text.
    pub above: Vec<String>,
    /// The text right of the caret is faint (a placeholder).
    pub tail_faint: bool,
    /// The frame's cells at the caret row and the cursor, to tell whether the program
    /// reacted to a key.
    pub key: (u16, u16, u64),
}

impl Snap {
    pub fn take(ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Option<Snap> {
        if !ctx.cursor_visible && ctx.caret.is_none() {
            // A hidden cursor and no caret drawn: the program is between frames of its own, or its
            // input has no focus. Nothing starts from such a screen.
            return None;
        }
        let (col, r) = ctx.caret.unwrap_or(ctx.cursor);
        if r >= ctx.rows || col >= ctx.cols {
            return None;
        }
        let row: Vec<char> = (0..ctx.cols).map(|c| cell_at(c, r).unwrap_or(UNREADABLE)).collect();
        let above = (1..=2u16).filter_map(|d| r.checked_sub(d)).map(|rr| (0..ctx.cols).map(|c| cell_at(c, rr).unwrap_or(' ')).collect::<String>()).collect();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&row, &mut h);
        Some(Snap {
            caret: (col, r),
            cols: ctx.cols,
            rows: ctx.rows,
            alt: ctx.alt_screen,
            tuiish: ctx.alt_screen || ctx.mouse_tracking || ctx.kitty_keyboard_flags != 0 || !ctx.cursor_visible || ctx.caret.is_some(),
            row,
            above,
            tail_faint: ctx.tail_faint,
            key: (col, r, std::hash::Hasher::finish(&h)),
        })
    }

    /// Any of the caret's row (left of the caret) or the two rows above reads like a secret prompt.
    pub fn secret(&self) -> bool {
        let left: String = self.row[..self.caret.0 as usize].iter().collect();
        // Left of the caret may hold what the person typed ("fix the password check"): only a
        // prompt's punctuation makes it a secret prompt there.
        looks_secret(&left)
            || self.above.iter().any(|r| looks_secret(r))
            || self.above.first().is_some_and(|r| names_secret(r))
    }
}

/// The verdict of a finished frame on a run.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// It shows the line after this many keys.
    Confirm(usize),
    /// It shows the line as it was, or part of a predicted one: the program is behind.
    Behind,
    /// Something else: drop the run. `masked`: a mask was drawn where a key was predicted.
    Contradict { masked: bool },
}

/// A run of keys typed into an agent's input, drawn at once.
#[derive(Debug)]
pub(super) struct Fast {
    pub row: u16,
    pub start: u16,
    pub cols: u16,
    pub rows: u16,
    /// The row left of `start` when the run began.
    pub prefix: Vec<char>,
    /// The text may reach up to (not including) this column.
    pub limit: u16,
    /// The row from `start` as it was when the run began (a placeholder, or blanks), trimmed:
    /// a frame still showing it is behind, and the overlay blanks it.
    pub initial: Vec<char>,
    pub alt: bool,
    /// The run began at an empty input (its start is the line's): Home and Ctrl+U are known.
    pub whole: bool,
    pub ops: VecDeque<Pending>,
    /// `lines[k]`: the line after the first `k` keys.
    pub lines: Vec<Line>,
    pub matched: usize,
    /// When the program last confirmed a key of this run (or the run began).
    pub progress: Option<Instant>,
}

fn trimmed(t: &[char]) -> &[char] {
    &t[..t.iter().rposition(|&c| c != ' ').map_or(0, |i| i + 1)]
}

impl Fast {
    /// A run at the snapshot's caret, or `None` when the caret's row does not allow one.
    /// `fresh`: the last key before this one emptied the input (any text right of the
    /// caret is a placeholder).
    pub fn start(snap: &Snap, fresh: bool) -> Option<Fast> {
        let (col, row) = snap.caret;
        if col >= snap.cols {
            return None;
        }
        let right = &snap.row[col as usize..];
        // Text may reach the last cell before a border on the right (`│`), never the last column.
        let border = right.iter().position(|&c| matches!(c, '│' | '┃' | '║' | '|')).map(|i| col + i as u16);
        let tail = trimmed(&right[..border.map_or(right.len(), |b| (b - col) as usize)]);
        if !tail.is_empty() && !(snap.tail_faint || fresh) {
            return None;
        }
        if tail.contains(&UNREADABLE) || snap.row[..col as usize].last().is_some_and(|&c| mask(c)) {
            return None;
        }
        let limit = border.unwrap_or(snap.cols).min(snap.cols - 1);
        if limit <= col + 1 {
            return None;
        }
        let initial: Vec<char> = trimmed(&snap.row[col as usize..limit as usize]).to_vec();
        Some(Fast {
            row,
            start: col,
            cols: snap.cols,
            rows: snap.rows,
            prefix: snap.row[..col as usize].to_vec(),
            limit,
            initial,
            alt: snap.alt,
            // An empty input: emptied by the last key, or a placeholder right after the program's prompt mark.
            whole: fresh || (trimmed(&snap.row[..col as usize]).last().is_some_and(|c| matches!(c, '>' | '›' | '❯' | '$' | ':' | '»'))),
            ops: VecDeque::new(),
            lines: vec![Line { text: Vec::new(), point: 0 }],
            matched: 0,
            progress: None,
        })
    }

    pub fn last(&self) -> &Line {
        self.lines.last().expect("base line")
    }

    /// The line after `op`, if the model knows it.
    pub fn apply(&self, op: Op) -> Option<Line> {
        let line = self.last();
        if !self.whole && matches!(op, Op::Home | Op::KillToStart) {
            return None;
        }
        let next = line.apply(op, EchoMode::Application)?;
        if self.start as usize + next.text.len() >= self.limit as usize || self.ops.len() >= MAX_OPS {
            return None;
        }
        Some(next)
    }

    fn reads_at(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Option<Vec<char>> {
        let live: Option<Vec<char>> = (self.start..self.limit).map(|c| cell_at(c, row)).collect();
        live.map(|l| trimmed(&l).to_vec())
    }

    fn prefix_at(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        (0..self.start).all(|c| cell_at(c, row).unwrap_or(UNREADABLE) == self.prefix[c as usize])
    }

    /// The row left of the run is blank, or part of its prefix: a program that clears the row
    /// and writes it again (without synchronized output) is half way through.
    fn prefix_partial(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        let live: Vec<char> = (0..self.start).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect();
        let live = trimmed(&live);
        self.prefix.starts_with(live) && trimmed(&self.reads_at(row, cell_at).unwrap_or_default()).is_empty()
    }

    fn judge_live(&self, live: &[char], placeholder: bool, caret: Option<u16>) -> Verdict {
        // States that look alike (a trailing space, a key and its erase): the caret tells them apart.
        let same: Vec<usize> = (self.matched..self.lines.len()).filter(|&k| trimmed(&self.lines[k].text) == live).collect();
        let at = |k: &usize| caret == Some(self.start + self.lines[*k].point as u16);
        if let Some(&k) = same.iter().find(|k| at(k)).or(same.first()) {
            return if k == self.matched { Verdict::Behind } else { Verdict::Confirm(k) };
        }
        if (self.matched == 0 && (live == &self.initial[..] || placeholder)) || self.lines.iter().any(|l| l.text.starts_with(live)) {
            return Verdict::Behind;
        }
        let masked = live.iter().enumerate().any(|(i, &c)| mask(c) && self.lines.iter().any(|l| l.text.get(i).is_some_and(|&p| p != c)));
        Verdict::Contradict { masked }
    }

    /// Reads a finished frame. A run whose row no longer starts with its prefix follows the
    /// caret to its new row when that row does.
    pub fn judge(&mut self, ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Verdict {
        if ctx.cols != self.cols || ctx.rows != self.rows || ctx.alt_screen != self.alt {
            return Verdict::Contradict { masked: false };
        }
        let mut row = self.row;
        if !self.prefix_at(row, cell_at) {
            let caret_row = ctx.caret.unwrap_or(ctx.cursor).1;
            if caret_row != row && caret_row < ctx.rows && self.prefix_at(caret_row, cell_at) {
                row = caret_row;
            } else if self.prefix_partial(row, cell_at) {
                return Verdict::Behind;
            } else {
                return Verdict::Contradict { masked: false };
            }
        }
        let Some(live) = self.reads_at(row, cell_at) else { return Verdict::Contradict { masked: false } };
        // A placeholder still drawn (faint, right of a caret at the run's start): the program has not
        // taken the first key yet, whatever its placeholder says now.
        let placeholder = ctx.tail_faint && ctx.caret.unwrap_or(ctx.cursor) == (self.start, row);
        let caret = ctx.caret.unwrap_or(ctx.cursor);
        let verdict = self.judge_live(&live, placeholder, (caret.1 == row).then_some(caret.0));
        if !matches!(verdict, Verdict::Contradict { .. }) {
            self.row = row;
        }
        verdict
    }

    /// The overlay: the whole predicted line from the run's start, blanks over what the row
    /// showed beyond it (a placeholder, keys erased), the caret after the line's point.
    pub fn overlay(&self) -> Overlay {
        let full = &self.last().text;
        let reach = full.len().max(self.initial.len()).max(self.lines.iter().map(|l| l.text.len()).max().unwrap_or(0));
        let cells = (0..=reach)
            .map(|i| PredictedCell { col: self.start + i as u16, row: self.row, ch: full.get(i).copied().unwrap_or(' ') })
            .filter(|c| c.col < self.limit)
            .collect();
        Overlay { cells, cursor: (self.start + self.last().point as u16, self.row), scroll: false, caret: true, instant: true }
    }
}

/// A run may not start until the program reacted to a key that can change its input non-locally.
#[derive(Clone, Copy, Debug)]
pub(super) struct Gate {
    pub seq: u64,
    pub at: Instant,
    /// The snapshot's key when the key was sent.
    pub before: Option<(u16, u16, u64)>,
    /// The key empties the input (Enter, Ctrl+C): text right of the caret next is a placeholder.
    pub empties: bool,
}

/// The longest unfinished escape sequence kept between two chunks of output.
const SIGNAL_TAIL_MAX: usize = 64;

/// What the escape sequence at the start of `s` says: `Err(())` when it is not finished yet
/// (more bytes may complete it), `Ok(None)` for one that is no signal.
fn signal_at(s: &[u8]) -> Result<Option<usize>, ()> {
    debug_assert_eq!(s.first(), Some(&0x1b));
    match s.get(1) {
        None => Err(()),
        // RIS: a full reset ends an opt-out.
        Some(b'c') => Ok(Some(1)),
        Some(b'[') => {
            if s.get(2).is_none() {
                return Err(());
            }
            if s[2] != b'?' {
                return Ok(None);
            }
            // `CSI ? Pm h` / `CSI ? Pm l`: 7578 anywhere in the list (`CSI ? 25;7578 h`).
            let params = &s[3..];
            let Some(end) = params.iter().position(|b| !(b.is_ascii_digit() || *b == b';')) else { return Err(()) };
            let on = match params[end] {
                b'h' => 0,
                b'l' => 1,
                _ => return Ok(None),
            };
            Ok(params[..end].split(|b| *b == b';').any(|p| p == b"7578").then_some(on))
        }
        Some(b']') => {
            // An OSC 7501 report counts with the byte after its prefix (`?` is the query).
            let n = s.len().min(STATUS_REPORT.len() + 1);
            if s[..n.min(STATUS_REPORT.len())] != STATUS_REPORT[..n.min(STATUS_REPORT.len())] {
                return Ok(None);
            }
            if n <= STATUS_REPORT.len() {
                return Err(());
            }
            Ok((s[STATUS_REPORT.len()] != b'?').then_some(2))
        }
        Some(_) => Ok(None),
    }
}

/// The signals in `tail ++ bytes`, in order: `0` the opt-out on (`CSI ? 7578 h`, also within a
/// list of modes), `1` off (`CSI ? 7578 l`, or a full reset `ESC c`), `2` an OSC 7501 report.
/// `tail` keeps an escape sequence left unfinished at the end of the last chunk, so one split
/// across chunks is found once, in the call whose bytes complete it.
pub(super) fn scan(tail: &mut Vec<u8>, bytes: &[u8]) -> Vec<usize> {
    let mut joined = std::mem::take(tail);
    joined.extend_from_slice(bytes);
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = joined[from..].iter().position(|&b| b == 0x1b) {
        let at = from + at;
        from = at + 1;
        match signal_at(&joined[at..]) {
            Ok(Some(i)) => found.push(i),
            Ok(None) => {}
            Err(()) => {
                if joined.len() - at <= SIGNAL_TAIL_MAX {
                    *tail = joined[at..].to_vec();
                }
                break;
            }
        }
    }
    found
}

impl Predictor {
    /// The prediction mode (Settings: "Instant typing prediction"). `Off` behaves as a
    /// disabled predictor.
    pub fn set_mode(&mut self, mode: PredictionMode) {
        if mode != self.pmode {
            self.pmode = mode;
            self.drop_fast();
            self.invalidate();
        }
    }

    pub fn mode(&self) -> PredictionMode {
        self.pmode
    }

    /// The app knows the terminal's program is an agent (the core's report, the program's
    /// name, a per-terminal override).
    pub fn set_agent(&mut self, agent: bool) {
        self.agent_hint = agent;
    }

    /// The program's window title: agents name themselves there.
    pub fn set_title(&mut self, title: &str) {
        let t = title.to_lowercase();
        let named = ["claude code", "codex", "antigravity", "gemini", "opencode", "aider", "cursor agent", "amp", "grok"].iter().any(|n| {
            t.match_indices(n).any(|(at, _)| {
                !t[..at].chars().next_back().is_some_and(char::is_alphanumeric) && !t[at + n.len()..].chars().next().is_some_and(char::is_alphanumeric)
            })
        });
        if named {
            self.agent_seen = true;
        }
    }

    /// An agent is in front: the app said so, or the program reported an agent status (OSC
    /// 7501) or named one in its title since it took the alternate screen.
    pub fn is_agent(&self) -> bool {
        self.agent_hint || self.agent_seen
    }

    /// Why the last key was or was not drawn early, in words (the typing trace's `why`).
    pub fn decision(&self) -> &'static str {
        if self.is_enabled() { self.decision } else { "prediction off" }
    }

    /// Why the last drawn keys were dropped, in words.
    pub fn last_drop(&self) -> &'static str {
        self.last_drop
    }

    /// How many times drawn keys were dropped (not confirmed) since the predictor was made.
    pub fn drop_count(&self) -> u64 {
        self.drops
    }

    /// What is typed here may be a secret: the PTY reads without echo, the caret is at a row
    /// that reads like a secret prompt, the program masked a key, or it asked for no prediction.
    /// A recorder must not keep typed text then.
    pub fn secret_here(&self) -> bool {
        matches!(self.mode, EchoMode::NoEcho | EchoMode::Unknown)
            || self.opt_out
            || self.masked_row.is_some()
            || self.snap.as_ref().is_some_and(|s| s.secret())
    }

    /// The program asked for no prediction (`CSI ? 7578 h`).
    pub fn opted_out(&self) -> bool {
        self.opt_out
    }

    /// Keys are drawn at once here (the instant model), rather than after a proof.
    pub(super) fn fast_eligible(&self, ctx: &PredictContext) -> bool {
        if !self.enabled || self.opt_out || self.mode != EchoMode::Application || ctx.scrolled || ctx.marked {
            return false;
        }
        let tuiish = self.snap.as_ref().map_or(ctx.alt_screen || ctx.mouse_tracking || ctx.kitty_keyboard_flags != 0 || !ctx.cursor_visible, |s| s.tuiish);
        match self.pmode {
            PredictionMode::Off | PredictionMode::Conservative => false,
            PredictionMode::Agents => self.is_agent(),
            PredictionMode::Everywhere => self.is_agent() || tuiish,
        }
    }

    /// The instant model may be in charge here whatever the screen (an agent, an aggressive mode).
    pub(super) fn fast_eligible_any(&self) -> bool {
        self.enabled && !self.opt_out && matches!(self.pmode, PredictionMode::Agents | PredictionMode::Everywhere) && self.is_agent()
    }

    /// Input that types nothing (a mouse move, a wheel notch the program scrolls its transcript
    /// with): an agent's input stays drawn. Elsewhere it ends the prediction as any other
    /// unpredicted input does.
    pub fn on_passive_input(&mut self, seq: u64, bytes: &[u8]) {
        if !self.is_enabled() {
            return;
        }
        if self.fast.is_some() || self.fast_eligible_any() {
            self.sent_seq = self.sent_seq.max(seq);
            return;
        }
        self.invalidate();
        self.on_unpredicted_input(seq, bytes);
    }

    pub(super) fn drop_fast(&mut self) -> bool {
        let showing = self.fast.as_ref().is_some_and(|f| f.matched < f.ops.len());
        self.fast = None;
        showing
    }

    /// A key while the instant model is in charge. Always handled (`true`): keys it does not
    /// model drop the run and gate the next one.
    pub(super) fn fast_input(&mut self, seq: u64, bytes: &[u8], ctx: &PredictContext, now: Instant, cell_at: &impl Fn(u16, u16) -> Option<char>) {
        // Retire the conservative models: their rules do not apply while this one runs.
        self.run = None;
        self.tui = None;
        let op = match agent_key(bytes) {
            AgentKey::Ignore => {
                self.decision = "ignored: a key release";
                return;
            }
            AgentKey::Edit(op) => op,
            AgentKey::Other => {
                self.decision = "not drawn: a key that can change the input (Enter, Escape, arrows, control, paste)";
                self.end_fast(seq, now, bytes);
                return;
            }
        };
        if ctx.at_ground && !ctx.held {
            // The screen is a finished frame: read it fresh.
            self.snap = Snap::take(ctx, cell_at);
        }
        if self.fast.is_none() {
            let Op::Char(c) = op else {
                // Editing keys only edit a run's own text; the program's answer is awaited.
                self.decision = "not drawn: an editing key outside a run";
                self.end_fast(seq, now, bytes);
                return;
            };
            let gate_open = match self.gate {
                None => true,
                Some(g) => {
                    let reacted = self.snap.as_ref().is_some_and(|s| Some(s.key) != g.before);
                    let slowest = self.echo_rtt.iter().max().copied().unwrap_or(GATE_MIN);
                    let waited = self.ack_seq >= g.seq && now.saturating_duration_since(g.at) >= (slowest * 2).clamp(GATE_MIN, GATE_MAX);
                    reacted || waited
                }
            };
            let fresh = self.gate.is_some_and(|g| g.empties);
            let Some(snap) = self.snap.as_ref().filter(|s| s.cols == ctx.cols && s.rows == ctx.rows) else {
                self.decision = "not drawn: no caret on the last finished frame";
                return self.miss(seq, now);
            };
            let why = if !gate_open {
                Some("not drawn: waiting for the program to answer an earlier key")
            } else if matches!(c, '?' | '!') {
                Some("not drawn: ? or ! as a first key")
            } else if snap.secret() {
                Some("not drawn: a secret prompt")
            } else if self.masked_row == Some(snap.caret.1) {
                Some("not drawn: a masked row")
            } else {
                None
            };
            if let Some(why) = why {
                self.decision = why;
                return self.miss(seq, now);
            }
            let Some(run) = Fast::start(snap, fresh) else {
                self.decision = "not drawn: text right of the caret, a mask or no room";
                return self.miss(seq, now);
            };
            self.gate = None;
            self.fast = Some(run);
        }
        let f = self.fast.as_mut().expect("run");
        let Some(next) = f.apply(op) else {
            self.decision = "not drawn: an edit the model cannot follow here";
            self.end_fast(seq, now, bytes);
            return;
        };
        f.ops.push_back(Pending { seq, op, sent_at: now, acked_at: None });
        f.lines.push(next);
        self.decision = "drawn at once";
        self.line_typed = true;
        self.line_prompt = None;
        self.lose_history_track();
    }

    /// A key that could not be drawn: whatever the program makes of it shows with its echo, and
    /// the next run waits until the program has drawn it (a run started before would sit where
    /// this key is about to go).
    pub(super) fn miss(&mut self, seq: u64, now: Instant) {
        self.untracked_through = self.untracked_through.max(seq);
        let empties = self.gate.is_some_and(|g| g.empties);
        let before = self.snap.as_ref().map(|s| s.key);
        self.gate = Some(Gate { seq, at: now, before, empties });
    }

    /// A key the model does not know: the run goes, and the next waits for the program.
    pub(super) fn end_fast(&mut self, seq: u64, now: Instant, bytes: &[u8]) {
        if self.drop_fast() {
            self.last_drop = "a key that can change the input";
            self.drops += 1;
        }
        let before = self.snap.as_ref().map(|s| s.key);
        let empties = bytes.iter().any(|b| matches!(b, b'\r' | b'\n' | 0x03)) || bytes == b"\x1b[99;5u" || bytes == b"\x1b[13u";
        self.gate = Some(Gate { seq, at: now, before, empties });
        if bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
            self.masked_row = None;
        }
        self.untracked_through = self.untracked_through.max(seq);
    }

    /// Output while the instant model is in charge: signals are read, and a finished frame
    /// is checked against the run. Returns whether the overlay changed.
    pub(super) fn fast_output(&mut self, ctx: &PredictContext, now: Instant, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        if !ctx.at_ground || ctx.held {
            // Half a frame: the overlay stays as it is over the last finished one.
            return false;
        }
        if self.snap.as_ref().is_some_and(|s| s.alt) && !ctx.alt_screen {
            // The program left the alternate screen: it may be gone.
            self.agent_seen = false;
        }
        self.snap = Snap::take(ctx, cell_at);
        let Some(f) = self.fast.as_mut() else { return false };
        let showing = f.matched < f.ops.len();
        match f.judge(ctx, cell_at) {
            Verdict::Behind => false,
            Verdict::Confirm(k) => {
                for p in f.ops.range(f.matched..k) {
                    if self.echo_rtt.len() == ECHO_SAMPLES {
                        self.echo_rtt.pop_front();
                    }
                    self.echo_rtt.push_back(now.saturating_duration_since(p.sent_at));
                }
                f.matched = k;
                f.progress = Some(now);
                if k == f.ops.len() {
                    // Everything predicted is on screen: that is the run's line now.
                    let line = f.lines[k].clone();
                    f.lines = vec![line];
                    f.ops.clear();
                    f.matched = 0;
                    // What the row shows from the start is the line now, not the placeholder.
                    f.initial.clear();
                }
                true
            }
            Verdict::Contradict { masked } => {
                if showing {
                    // Only keys still drawn early are taken back; a run already confirmed just ends.
                    self.last_drop = if masked { "the program masked a key" } else { "the program drew something else" };
                    self.drops += 1;
                }
                if masked {
                    self.masked_row = Some(f.row);
                }
                self.fast = None;
                showing
            }
        }
    }

    /// Program signals in the output: OSC 7501 status reports (an agent) and the opt-out mode.
    pub(super) fn scan_signals(&mut self, bytes: &[u8]) {
        for i in scan(&mut self.signal_tail, bytes) {
            match i {
                0 => {
                    self.opt_out = true;
                    self.drop_fast();
                    self.invalidate();
                }
                1 => self.opt_out = false,
                _ => self.agent_seen = true,
            }
        }
    }

    pub(super) fn fast_expire(&mut self, now: Instant) -> bool {
        if self.fast_deadline().is_some_and(|d| now >= d) {
            self.last_drop = "unconfirmed for 1.5 s";
            self.drops += 1;
            return self.drop_fast();
        }
        false
    }

    pub(super) fn fast_deadline(&self) -> Option<Instant> {
        // A slow program that keeps taking keys keeps its run: the time counts from its last progress.
        let f = self.fast.as_ref()?;
        let oldest = f.ops.get(f.matched)?.sent_at;
        Some(f.progress.map_or(oldest, |p| p.max(oldest)) + AGENT_UNECHOED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded::{CLAUDE, CLAUDE_START, CODEX, CODEX_START};
    use crate::vt::Vt;

    const RAW: u8 = 0;

    /// The context the app gives the predictor (mobile/crates/regina-terminal's `predict_context`).
    fn ctx(vt: &Vt) -> PredictContext {
        let caret = vt.drawn_caret();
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
            caret,
            tail_faint: vt.tail_faint_at(caret.unwrap_or(vt.cursor_xy())),
        }
    }

    /// A row as the app draws it: the frame (the last finished one while the program holds the
    /// screen) with the overlay over it.
    fn shown(row_cells: &[char], p: &Predictor, c: &PredictContext, row: u16) -> String {
        let mut cells = row_cells.to_vec();
        if let Some(o) = p.overlay(c) {
            let n = cells.len();
            for cell in o.cells.iter().filter(|cell| cell.row == row && (cell.col as usize) < n) {
                cells[cell.col as usize] = cell.ch;
            }
        }
        cells.into_iter().collect::<String>().trim_end().to_string()
    }

    fn row_of(vt: &Vt, row: u16) -> Vec<char> {
        (0..vt.cols).map(|c| vt.prediction_char(c, row).unwrap_or('?')).collect()
    }

    /// A terminal and a predictor, wired as the app wires them.
    struct Rig {
        vt: Vt,
        p: Predictor,
        seq: u64,
        now: Instant,
        /// The row of the last finished frame (what the app shows while the program holds the screen).
        finished: Vec<Vec<char>>,
    }

    impl Rig {
        fn new(mode: PredictionMode, agent: bool) -> Rig {
            let mut p = Predictor::new();
            p.set_mode(mode);
            p.set_agent(agent);
            p.attach(true);
            let now = Instant::now();
            // In raw mode the attach's PTY_STATE (0, 0) reads as unknown: the mode is known from
            // the first ACK on (an earlier key, here a focus report).
            p.on_passive_input(1, b"\x1b[I");
            p.on_pty_state(RAW, 1, now);
            let vt = Vt::new(80, 24);
            let finished = (0..24).map(|r| row_of(&vt, r)).collect();
            Rig { vt, p, seq: 1, now, finished }
        }
        fn out(&mut self, bytes: &[u8]) -> bool {
            self.vt.write(bytes);
            let c = ctx(&self.vt);
            if c.at_ground && !c.held {
                self.finished = (0..self.vt.rows).map(|r| row_of(&self.vt, r)).collect();
            }
            let vt = &self.vt;
            self.p.on_output(bytes, &c, self.now, |col, row| vt.prediction_char(col, row))
        }
        fn key(&mut self, bytes: &[u8]) -> u64 {
            self.seq += 1;
            let c = ctx(&self.vt);
            let vt = &self.vt;
            self.p.on_input(self.seq, bytes, &c, self.now, |col, row| vt.prediction_char(col, row));
            self.seq
        }
        fn ack(&mut self) {
            self.p.on_pty_state(RAW, self.seq, self.now);
        }
        fn shows(&self, row: u16) -> String {
            shown(&self.finished[row as usize], &self.p, &ctx(&self.vt), row)
        }
    }

    // ---- a scriptable agent prompt ----

    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        /// Claude Code: alternate screen, hidden cursor kept at the caret, an inverse caret, synchronized output.
        Claude,
        /// Codex: alternate screen, Kitty keys, visible cursor, a faint placeholder, synchronized output.
        Codex,
        /// An Ink program as Antigravity: no synchronized output, the row cleared then written in
        /// pieces, the hidden cursor parked at the bottom, an inverse caret, a box border.
        Agy,
    }

    struct Agent {
        kind: Kind,
        row: u16,
        text: Vec<char>,
        point: usize,
    }

    impl Agent {
        fn new(kind: Kind) -> Agent {
            Agent { kind, row: 20, text: Vec::new(), point: 0 }
        }
        fn start(&self) -> Vec<u8> {
            let mut s = b"\x1b[?1049h".to_vec();
            match self.kind {
                Kind::Claude => s.extend_from_slice(b"\x1b[?1003h\x1b[?25l\x1b]7501;state=idle\x07"),
                Kind::Codex => s.extend_from_slice(b"\x1b[>7u\x1b]7501;state=idle:app=codex\x1b\\"),
                Kind::Agy => s.extend_from_slice(b"\x1b[>5u\x1b[?25l"),
            }
            s
        }
        fn prompt(&self) -> &'static str {
            match self.kind {
                Kind::Claude => "❯ ",
                Kind::Codex => "› ",
                Kind::Agy => "│ > ",
            }
        }
        /// The row as the program draws it for its state (what a correct prediction must show).
        fn truth(&self) -> String {
            let mut s = format!("{}{}", self.prompt(), self.text.iter().collect::<String>());
            if self.kind == Kind::Codex && self.text.is_empty() {
                s.push_str("Ask Codex to do anything");
            }
            if self.kind == Kind::Agy {
                s = format!("{s:<79}│");
            }
            s.trim_end().to_string()
        }
        /// One repaint, in the chunks it arrives in.
        fn paint(&self) -> Vec<Vec<u8>> {
            let r = self.row + 1;
            let text: String = self.text.iter().collect();
            let under = self.text.get(self.point).copied().unwrap_or(' ');
            let (before, after): (String, String) = (self.text[..self.point].iter().collect(), self.text.get(self.point + 1..).unwrap_or(&[]).iter().collect());
            let caret_col = self.prompt().chars().count() + self.point + 1;
            match self.kind {
                Kind::Claude => vec![
                    format!("\x1b[?2026h\x1b[?25l\x1b[{r};1H❯ {before}\x1b[7m{under}\x1b[27m{after}\x1b[K\x1b[{r};{caret_col}H").into_bytes(),
                    b"\x1b[?2026l".to_vec(),
                ],
                Kind::Codex => {
                    let body = if text.is_empty() { "\x1b[2mAsk Codex to do anything\x1b[22m".to_string() } else { text };
                    vec![format!("\x1b[?2026h\x1b[?25l\x1b[{r};1H\x1b[2K› {body}\x1b[{r};{caret_col}H\x1b[?25h\x1b[?2026l").into_bytes()]
                }
                Kind::Agy => vec![
                    format!("\x1b[{r};1H\x1b[2K").into_bytes(),
                    format!("│ > {before}").into_bytes(),
                    format!("\x1b[7m{under}\x1b[27m{after}\x1b[{r};80H│\x1b[24;1H").into_bytes(),
                ],
            }
        }
        /// The program handles a key.
        fn key(&mut self, k: &[u8]) {
            match k {
                [0x7f] if self.point > 0 => {
                    self.point -= 1;
                    self.text.remove(self.point);
                }
                b"\x1b[D" if self.point > 0 => self.point -= 1,
                b"\x1b[C" if self.point < self.text.len() => self.point += 1,
                [b'\r'] => {
                    self.text.clear();
                    self.point = 0;
                }
                _ => {
                    if let Ok(s) = std::str::from_utf8(k)
                        && let AgentKey::Edit(Op::Char(c)) = agent_key(s.as_bytes())
                    {
                        self.text.insert(self.point, c);
                        self.point += 1;
                    }
                }
            }
        }
    }

    fn started(kind: Kind, mode: PredictionMode, hint: bool) -> (Rig, Agent) {
        let mut rig = Rig::new(mode, hint);
        let agent = Agent::new(kind);
        rig.out(&agent.start());
        for c in agent.paint() {
            rig.out(&c);
        }
        (rig, agent)
    }

    fn deliver(rig: &mut Rig, agent: &Agent) {
        for c in agent.paint() {
            rig.out(&c);
        }
    }

    #[test]
    fn every_agent_draws_the_first_key_at_once() {
        for kind in [Kind::Claude, Kind::Codex, Kind::Agy] {
            // Codex names itself in OSC 7501; the others through the app's hint.
            let (mut rig, mut agent) = started(kind, PredictionMode::Agents, kind != Kind::Codex);
            for (i, k) in ["h", "i", " ", "t", "h", "e", "r", "e"].iter().enumerate() {
                rig.key(k.as_bytes());
                let mut ahead = Agent { kind, row: agent.row, text: agent.text.clone(), point: agent.point };
                for _ in 0..1 {
                    ahead.key(k.as_bytes());
                }
                assert_eq!(rig.shows(agent.row), ahead.truth(), "kind {} key {i} drawn before any echo", kind as u8);
                rig.ack();
                agent.key(k.as_bytes());
                deliver(&mut rig, &agent);
                assert_eq!(rig.shows(agent.row), agent.truth());
            }
            assert!(!rig.p.is_showing(), "every key confirmed by the echo");
        }
    }

    #[test]
    fn the_overlay_survives_repaints_that_lag_behind_and_is_confirmed_by_them() {
        for kind in [Kind::Claude, Kind::Codex, Kind::Agy] {
            let (mut rig, mut agent) = started(kind, PredictionMode::Agents, true);
            let keys = ["f", "i", "x", "\x7f", "x", "e", "s"];
            let mut ahead = Agent { kind, row: agent.row, text: Vec::new(), point: 0 };
            // Typed three keys ahead of the program: every repaint of an older state (a spinner tick
            // repaints the whole box, the program has only taken some keys) keeps the overlay.
            for k in &keys[..3] {
                rig.key(k.as_bytes());
                ahead.key(k.as_bytes());
            }
            rig.ack();
            for (i, k) in keys.iter().enumerate() {
                if i + 3 < keys.len() {
                    rig.key(keys[i + 3].as_bytes());
                    ahead.key(keys[i + 3].as_bytes());
                }
                agent.key(k.as_bytes());
                let input = |s: String| s.chars().skip(agent.prompt().chars().count()).collect::<String>().trim_end_matches('│').trim_end().to_string();
                for chunk in agent.paint() {
                    rig.out(&chunk);
                    // Between the program's chunks (Agy's cleared row, half written) the typed text still shows.
                    assert_eq!(input(rig.shows(agent.row)), input(ahead.truth()), "kind {} step {i}", kind as u8);
                }
                // A spinner repaints the same state again.
                deliver(&mut rig, &agent);
                assert_eq!(rig.shows(agent.row), ahead.truth(), "kind {} step {i} after a repaint", kind as u8);
            }
            assert!(!rig.p.is_showing());
        }
    }

    #[test]
    fn a_contradicting_frame_drops_the_run_in_that_frame() {
        let (mut rig, mut agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"a");
        rig.key(b"b");
        assert!(rig.p.is_showing());
        // The program draws something else (an autocomplete replaced the text).
        agent.text = "abc-def".chars().collect();
        agent.point = 7;
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing(), "the contradicting frame ends the prediction");
        assert_eq!(rig.shows(agent.row), "❯ abc-def");
    }

    #[test]
    fn a_box_that_moves_down_takes_the_run_with_it() {
        let (mut rig, mut agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"a");
        rig.key(b"b");
        // The transcript grew: the box is drawn one row lower, the old row blank, with the first key.
        agent.key(b"a");
        agent.row = 21;
        let mut frame = b"\x1b[?2026h\x1b[21;1H\x1b[2K".to_vec();
        for c in agent.paint() {
            frame.extend(c);
        }
        rig.out(&frame);
        assert!(rig.p.is_showing());
        assert_eq!(rig.shows(21), "❯ ab", "re-anchored on the caret's row");
        agent.key(b"b");
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn enter_escape_paste_and_up_drop_the_overlay_at_once() {
        for k in [&b"\r"[..], b"\x1b", b"\x1b[A", b"\x1b[200~hi\x1b[201~", b"\t", b"\x03", b"\x1b[13u"] {
            let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
            rig.key(b"a");
            assert!(rig.p.is_showing());
            rig.key(k);
            assert!(!rig.p.is_showing(), "{k:?}");
            assert_eq!(rig.shows(agent.row), "❯", "{k:?}: nothing predicted survives it");
            // The next key waits for the program to answer that one.
            rig.key(b"b");
            assert!(!rig.p.is_showing(), "{k:?}");
        }
    }

    #[test]
    fn after_enter_the_next_line_is_drawn_once_the_program_answered() {
        let (mut rig, mut agent) = started(Kind::Codex, PredictionMode::Agents, true);
        for k in ["h", "i"] {
            rig.key(k.as_bytes());
            agent.key(k.as_bytes());
        }
        deliver(&mut rig, &agent);
        rig.key(b"\r");
        rig.ack();
        agent.key(b"\r");
        deliver(&mut rig, &agent);
        // The input is empty again, with its placeholder: the next key shows at once, over it.
        rig.key(b"n");
        assert_eq!(rig.shows(agent.row), "› n");
    }

    #[test]
    fn no_instant_keys_at_a_secret_prompt() {
        for above in ["Enter your API key:", "Password for pat@example:", "Paste code here if prompted >", "One-time PIN?"] {
            let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
            rig.out(format!("\x1b[20;1H{above}").as_bytes());
            rig.out(b"\x1b[21;3H");
            rig.key(b"s");
            assert!(!rig.p.is_showing(), "{above}");
            assert_eq!(rig.shows(agent.row), "❯");
        }
        // Mentions of tokens in a transcript are not prompts.
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.out("\x1b[20;1H✻ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)\x1b[21;3H".as_bytes());
        rig.key(b"s");
        assert!(rig.p.is_showing());
    }

    #[test]
    fn no_instant_keys_with_echo_off_or_after_a_mask() {
        // A canonical PTY without ECHO (a password read by the kernel's line discipline).
        let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.p.on_pty_state(FLAG_ICANON, rig.seq, rig.now);
        rig.key(b"s");
        assert!(!rig.p.is_showing());
        assert_eq!(rig.shows(agent.row), "❯");
        // A program that masks what is typed: the first key may show for one round trip, the
        // mask drops it, and that row is never predicted again until Enter.
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"s");
        rig.out("\x1b[21;3H*\x1b[7m \x1b[27m\x1b[21;4H".as_bytes());
        assert!(!rig.p.is_showing());
        rig.key(b"e");
        assert!(!rig.p.is_showing(), "after a mask (left of the caret, and the row remembered)");
        assert_eq!(rig.shows(20), "❯ *");
    }

    #[test]
    fn wide_characters_and_compositions_are_not_drawn() {
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        let mut agent = Agent::new(Kind::Claude);
        rig.key("界".as_bytes());
        assert!(!rig.p.is_showing());
        rig.key("é".as_bytes());
        assert!(!rig.p.is_showing(), "after a key not drawn, the next waits for the program's answer");
        agent.text = vec!['界', 'é'];
        agent.point = 2;
        deliver(&mut rig, &agent);
        rig.key("ü".as_bytes());
        assert!(rig.p.is_showing(), "a narrow letter is drawn");
        let o = rig.p.overlay(&ctx(&rig.vt)).unwrap();
        assert_eq!(o.cells[0].ch, 'ü');
    }

    #[test]
    fn kitty_encoded_keys_are_the_glyphs_they_type_and_releases_are_nothing() {
        assert_eq!(agent_key(b"\x1b[97u"), AgentKey::Edit(Op::Char('a')));
        assert_eq!(agent_key(b"\x1b[97:65;2u"), AgentKey::Edit(Op::Char('A')));
        assert_eq!(agent_key(b"\x1b[97;1;65u"), AgentKey::Edit(Op::Char('A')));
        assert_eq!(agent_key(b"\x1b[97;1:3u"), AgentKey::Ignore);
        assert_eq!(agent_key(b"\x1b[1;1:3D"), AgentKey::Ignore);
        assert_eq!(agent_key(b"\x1b[127u"), AgentKey::Edit(Op::Backspace));
        assert_eq!(agent_key(b"\x1b[119;5u"), AgentKey::Edit(Op::WordRubout));
        assert_eq!(agent_key(b"\x1b[97;3u"), AgentKey::Other, "Alt+a is a command");
        assert_eq!(agent_key(b"\x1b[13u"), AgentKey::Other);
        assert_eq!(agent_key(b"\x1b[27u"), AgentKey::Other);
        assert_eq!(agent_key(b"\x1b[3~"), AgentKey::Edit(Op::Delete));
        assert_eq!(agent_key(b"\x1b[1;5D"), AgentKey::Other);
        let (mut rig, _) = started(Kind::Codex, PredictionMode::Agents, false);
        rig.key(b"\x1b[104u");
        rig.key(b"\x1b[104;1:3u");
        rig.key(b"\x1b[105u");
        assert_eq!(rig.shows(20), "› hi");
    }

    #[test]
    fn editing_keys_inside_the_run() {
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        for k in ["a", "b", "c", "\x1b[D", "\x1b[D", "X", "\x1b[C", "\x7f", "\x1b[3~"] {
            rig.key(k.as_bytes());
        }
        assert_eq!(rig.shows(20), "❯ aX");
        let o = rig.p.overlay(&ctx(&rig.vt)).unwrap();
        assert_eq!(o.cursor, (4, 20));
        // Ctrl+U at an empty input's run: the whole line.
        rig.key(b"\x15");
        assert_eq!(rig.shows(20), "❯");
        assert!(rig.p.is_showing(), "an erase is drawn too");
    }

    #[test]
    fn a_key_typed_while_the_program_holds_the_screen_is_drawn_over_the_held_frame() {
        let (mut rig, mut agent) = started(Kind::Claude, PredictionMode::Agents, true);
        // The program is half way through a synchronized redraw (a spinner frame).
        rig.out(b"\x1b[?2026h\x1b[?25l\x1b[1;1Hspinner");
        assert!(ctx(&rig.vt).held);
        rig.key(b"a");
        assert!(rig.p.is_showing());
        assert_eq!(rig.shows(agent.row), "❯ a", "drawn over the frame kept for the hold");
        rig.out(b"\x1b[21;3H\x1b[?2026l");
        assert_eq!(rig.shows(agent.row), "❯ a");
        agent.key(b"a");
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn an_unechoed_key_goes_after_its_timeout_and_mouse_moves_keep_it() {
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"a");
        rig.seq += 1;
        rig.p.on_passive_input(rig.seq, b"\x1b[<35;10;5M");
        assert!(rig.p.is_showing(), "a mouse move types nothing");
        assert_eq!(rig.p.next_deadline(), Some(rig.now + AGENT_UNECHOED));
        assert!(!rig.p.expire(rig.now + AGENT_UNECHOED - Duration::from_millis(1)));
        assert!(rig.p.expire(rig.now + AGENT_UNECHOED));
        assert!(!rig.p.is_showing());
    }

    #[test]
    fn a_program_can_ask_for_no_prediction() {
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"a");
        // Split across two chunks.
        rig.out(b"\x1b[?75");
        rig.out(b"78h");
        assert!(!rig.p.is_showing());
        assert!(rig.p.opted_out());
        rig.key(b"b");
        assert!(!rig.p.is_showing());
        rig.out(NO_PREDICT_OFF);
        rig.out(b"\x1b[21;3H");
        rig.key(b"c");
        assert!(rig.p.is_showing());
    }

    #[test]
    fn modes_off_and_conservative_draw_no_first_key_and_everywhere_needs_no_agent() {
        for (mode, hint, first) in [
            (PredictionMode::Off, true, false),
            (PredictionMode::Conservative, true, false),
            (PredictionMode::Agents, false, false),
            (PredictionMode::Agents, true, true),
            (PredictionMode::Everywhere, false, true),
        ] {
            let (mut rig, _) = started(Kind::Claude, mode, hint);
            // Claude's start reports a status: forget it, to see what the hint alone does.
            rig.p.agent_seen = false;
            rig.key(b"a");
            assert_eq!(rig.p.is_showing(), first, "{mode:?} hint {hint}");
        }
        assert_eq!(PredictionMode::parse("agents"), Some(PredictionMode::Agents));
        assert_eq!(PredictionMode::default(), PredictionMode::Agents);
    }

    #[test]
    fn status_reports_and_titles_name_an_agent_until_it_leaves_the_alternate_screen() {
        let mut p = Predictor::new();
        p.attach(true);
        let mut tail = Vec::new();
        assert!(scan(&mut tail, b"\x1b]7501;?\x07",).is_empty(), "the query is not a report");
        assert_eq!(scan(&mut tail, b"x\x1b]75"), Vec::<usize>::new());
        assert_eq!(scan(&mut tail, b"01;state=idle\x07"), vec![2]);
        assert_eq!(scan(&mut tail, b"more"), Vec::<usize>::new(), "reported once");
        p.set_title("✳ Claude Code");
        assert!(p.is_agent());
        let mut q = Predictor::new();
        q.set_title("vim README.md");
        q.set_title("scamper");
        assert!(!q.is_agent());
    }

    #[test]
    fn secret_prompts() {
        for s in [
            "Password:",
            "[sudo] password for pat: ",
            "Enter passphrase for key '/x':",
            "API key:",
            "Paste code here if prompted >",
            "Token?",
            "PIN:",
            "Verification code:",
        ] {
            assert!(looks_secret(s), "{s}");
        }
        for s in ["✻ Thinking… (↓ 1.2k tokens · esc to interrupt)", "❯ ", "> fix the pinned version", "Claude Code v2", "I updated the code.", "spinning"]
        {
            assert!(!looks_secret(s), "{s}");
        }
        // Translated prompts (sudo, ssh and PAM are localised), full-width punctuation, scripts
        // without spaces between words.
        for s in [
            "[sudo] Passwort für pat: ",
            "Mot de passe :",
            "Contraseña:",
            "Пароль:",
            "パスワード：",
            "パスワードを入力してください：",
            "请输入密码：",
            "비밀번호:",
            "Şifre:",
            "Hasło:",
            "Parola:",
        ] {
            assert!(looks_secret(s), "{s}");
        }
        // Named outright, without a prompt's punctuation (on the row right above the caret).
        for s in ["Enter your API key", "  Paste your OpenAI API key below", "Passwort für pat", "Private key passphrase"] {
            assert!(names_secret(s), "{s}");
        }
        for s in ["I updated the code.", "Claude Code v2", "1.2k tokens", "the secret sauce", "spinning"] {
            assert!(!names_secret(s), "{s}");
        }
    }

    #[test]
    fn a_secret_named_on_the_row_above_stops_instant_keys_but_not_two_rows_up() {
        let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.out(b"\x1b[20;1H\x1b[2KEnter your API key\x1b[21;3H");
        rig.key(b"s");
        assert!(!rig.p.is_showing(), "named on the row above");
        assert_eq!(rig.shows(agent.row), "❯");
        // A transcript line two rows up that mentions a password, with no prompt's punctuation.
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.out(b"\x1b[19;1H\x1b[2KI fixed the password check\x1b[20;1H\x1b[2K\x1b[21;3H");
        rig.key(b"s");
        assert!(rig.p.is_showing(), "a mention two rows up is not a prompt");
    }

    #[test]
    fn the_opt_out_is_found_in_a_list_of_modes_kept_across_attachments_and_reset() {
        let mut tail = Vec::new();
        assert_eq!(scan(&mut tail, b"\x1b[?25;7578h"), vec![0]);
        assert_eq!(scan(&mut tail, b"\x1b[?1049;7578;25l"), vec![1]);
        assert!(scan(&mut tail, b"\x1b[?17578h\x1b[?75780h\x1b[7578h").is_empty(), "not mode 7578");
        assert!(scan(&mut tail, b"x\x1b[?2").is_empty());
        assert_eq!(scan(&mut tail, b"5;75"), Vec::<usize>::new());
        assert_eq!(scan(&mut tail, b"78h rest"), vec![0], "split across three chunks");
        assert!(scan(&mut tail, b"more").is_empty(), "reported once");
        assert_eq!(scan(&mut tail, b"\x1bc"), vec![1], "a full reset");
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.out(b"\x1b[?2026;7578h\x1b[?2026l");
        assert!(rig.p.opted_out());
        rig.p.attach(true);
        assert!(rig.p.opted_out(), "a program reading a secret when the line dropped still is");
        assert!(rig.p.is_agent());
        rig.p.on_pty_state(RAW, 0, rig.now);
        rig.out(b"\x1b[?7578l");
        assert!(!rig.p.opted_out());
    }

    #[test]
    fn a_line_mode_pty_means_the_agent_is_no_longer_in_front() {
        // The agent named itself in its title, then exited to the shell, which runs a command
        // (canonical mode): a shell or ssh session started from there is not an agent's input.
        let (mut rig, _) = started(Kind::Codex, PredictionMode::Agents, false);
        rig.p.set_title("codex");
        assert!(rig.p.is_agent());
        rig.seq += 1;
        rig.p.on_passive_input(rig.seq, b"\x1b[I");
        rig.p.on_pty_state(FLAG_ICANON | FLAG_ECHO, rig.seq, rig.now);
        assert!(!rig.p.is_agent());
        rig.p.on_pty_state(RAW, rig.seq, rig.now);
        rig.key(b"s");
        assert!(!rig.p.is_showing(), "back in raw mode (ssh, a password read raw): no instant keys");
        // The app's own hint is not a guess from the screen: it stays.
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.p.on_pty_state(FLAG_ICANON, rig.seq, rig.now);
        assert!(rig.p.is_agent());
    }

    #[test]
    fn real_claude_code_and_codex_prompts_draw_every_key_at_once() {
        for (start, steps, hint) in [(CLAUDE_START, CLAUDE, true), (CODEX_START, CODEX, false)] {
            let mut rig = Rig::new(PredictionMode::Agents, hint);
            rig.out(start);
            for (i, (key, chunks)) in steps.iter().enumerate() {
                rig.key(key);
                let row = rig.vt.drawn_caret().unwrap_or(rig.vt.cursor_xy()).1;
                let early = rig.shows(row);
                assert!(rig.p.is_showing(), "key {i} {key:?} drawn at once");
                rig.ack();
                for c in chunks.iter() {
                    rig.out(c);
                }
                assert_eq!(shown(&row_of(&rig.vt, row), &Predictor::new(), &ctx(&rig.vt), row), early, "key {i}: drawn as the program drew it");
                assert!(!rig.p.is_showing(), "key {i} confirmed");
            }
        }
    }

    // ---- keypress-to-display over a simulated link ----

    /// Keys every `gap` over a link of round trip `rtt` to a program that takes `think` per key
    /// (one at a time) and repaints its whole box every `tick` (a spinner) as well. Returns each
    /// key's keypress-to-display latency, and asserts every drawn state is one the program
    /// really reaches.
    fn simulate(kind: Kind, mode: PredictionMode, rtt: Duration, gap: Duration, think: Duration, tick: Option<Duration>) -> (Vec<Duration>, usize) {
        let keys: Vec<&[u8]> = "fix the bug".bytes().map(|b| std::slice::from_ref(Box::leak(Box::new(b)))).chain([&b"\x7f"[..], b"s"]).collect();
        let (mut rig, mut agent) = started(kind, mode, true);
        let t0 = rig.now;
        let half = rtt / 2;
        // The states the program goes through, as drawn.
        let mut truth = vec![agent.truth()];
        let mut a = Agent::new(kind);
        for k in &keys {
            a.key(k);
            truth.push(a.truth());
        }
        // (time, order, event): 0 key i, 1 ack i, 2 the program's repaint after key i, 3 a spinner repaint.
        let mut events: Vec<(Duration, usize, u8, usize)> = Vec::new();
        let mut busy = Duration::ZERO;
        for i in 0..keys.len() {
            let t = gap * i as u32;
            events.push((t, events.len(), 0, i));
            events.push((t + rtt, events.len(), 1, i));
            busy = busy.max(t + half) + think;
            events.push((busy + half, events.len(), 2, i));
        }
        let end = busy + rtt + Duration::from_millis(200);
        if let Some(tick) = tick {
            let mut t = tick;
            while t < end {
                events.push((t, events.len(), 3, 0));
                t += tick;
            }
        }
        events.sort();
        let mut latency: Vec<Option<Duration>> = vec![None; keys.len()];
        let mut sent = 0;
        let mut taken = 0; // keys the program's latest repaint arrived for
        // Times the row showed fewer keys than it showed before (a prediction taken back).
        let mut flicker = 0;
        let mut last = 0;
        for (t, _, kind_, i) in events {
            rig.now = t0 + t;
            rig.p.expire(rig.now);
            match kind_ {
                0 => {
                    rig.key(keys[i]);
                    sent = i + 1;
                }
                1 => rig.p.on_pty_state(RAW, i as u64 + 1, rig.now),
                2 => {
                    agent.key(keys[i]);
                    taken = i + 1;
                    deliver(&mut rig, &agent);
                }
                _ => {
                    let _ = taken;
                    deliver(&mut rig, &agent);
                }
            }
            let shows = rig.shows(agent.row);
            let Some(state) = truth[..=sent].iter().rposition(|s| *s == shows) else {
                panic!("{kind:?} at {t:?} after key {sent}: shows {shows:?}, a state the program never had");
            };
            if state < last && !(kind_ == 0 && keys[i] == b"\x7f") {
                flicker += 1;
            }
            last = state;
            for (k, l) in latency.iter_mut().enumerate().take(state) {
                l.get_or_insert(t.saturating_sub(gap * k as u32));
            }
        }
        (latency.into_iter().map(|l| l.expect("every key displayed")).collect(), flicker)
    }

    impl std::fmt::Debug for Kind {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(match self {
                Kind::Claude => "claude-like",
                Kind::Codex => "codex-like",
                Kind::Agy => "agy-like",
            })
        }
    }

    fn pct(v: &[Duration], p: usize) -> u128 {
        let mut v = v.to_vec();
        v.sort();
        v[((v.len() - 1) * p) / 100].as_millis()
    }

    #[test]
    fn keypress_to_display_latency_table() {
        let gap = Duration::from_millis(120);
        eprintln!("| program | RTT | before p50/p95/max (ms) | before take-backs | after p50/p95/max (ms) | after take-backs |");
        eprintln!("|---|---|---|---|---|---|");
        for (kind, think, tick) in [
            (Kind::Claude, Duration::from_millis(15), Some(Duration::from_millis(100))),
            (Kind::Codex, Duration::from_millis(10), None),
            (Kind::Agy, Duration::from_millis(300), Some(Duration::from_millis(80))),
        ] {
            for rtt in [30, 80, 150].map(Duration::from_millis) {
                let (before, fb) = simulate(kind, PredictionMode::Conservative, rtt, gap, think, tick);
                let (after, fa) = simulate(kind, PredictionMode::Agents, rtt, gap, think, tick);
                eprintln!(
                    "| {kind:?} (think {think:?}) | {} ms | {}/{}/{} | {fb} | {}/{}/{} | {fa} |",
                    rtt.as_millis(),
                    pct(&before, 50),
                    pct(&before, 95),
                    pct(&before, 100),
                    pct(&after, 50),
                    pct(&after, 95),
                    pct(&after, 100)
                );
                assert_eq!(fa, 0, "{kind:?} {rtt:?}: nothing drawn is taken back");
                assert!(after.iter().all(|d| d.is_zero()), "{kind:?} {rtt:?}: every key in the frame it was typed: {after:?}");
                assert!(pct(&before, 100) >= rtt.as_millis(), "{kind:?}: before, some keys waited for their echo");
            }
        }
    }
}
