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
//! - **The line.** A run models the program's whole input line, learned from the last
//!   finished frame ([`Fast::learn`]): the text after the prompt mark (`❯ `, `› `, `> `,
//!   inside a box border or not), the caret's place in it, and the rows it wraps onto when
//!   the program wraps it at the edge of its box. A frame whose line cannot be read for
//!   sure (text right of a possible placeholder, a wide gap, a continuation row the model
//!   cannot place) has no model, and its keys wait for the program. On a wrapped line only
//!   edits and moves within its last row are executed (the programs wrap at words).
//! - **Local text is the truth.** Once a run is drawn, typing into it is never held back by
//!   the program, the link or the screen: a line that reaches the end of its row goes on to
//!   the next row (laid out by words, as the agents wrap theirs, and moved up when the box sits
//!   at the bottom of the screen), a run never fills up (its oldest states are folded), a
//!   terminal query's reply leaves it alone, and a frame where its prompt is not found keeps it
//!   as a frame showing other text does.
//! - **Edits.** Printable characters, Backspace and Delete (also mid-line, the tail moving),
//!   Left, Right, Home, End, Ctrl+A, Ctrl+E, Ctrl+U, Ctrl+K, Ctrl+W, Alt+B, Alt+F, Alt+D,
//!   Alt+Backspace and Ctrl/Alt+Left/Right are executed on the run's line in the client, as
//!   if it were the terminal. What a word is, and which of Ctrl+B, Ctrl+F and Ctrl+D edit,
//!   is the program's own (a [`Keymap`] per program, [`KEYMAPS`]); for a program whose rules
//!   are not known, a word key is executed only where the whitespace rule and the
//!   letters-and-digits rule give the same result. Kitty keyboard encodings (CSI u) are
//!   decoded, key release reports ignored.
//! - **Reconcile, lazily.** Every finished frame (at ground, outside synchronized output)
//!   is read at the run's place: a frame showing one of the predicted states confirms the
//!   keys up to it; a frame that is *behind* keeps the overlay; a frame showing other text
//!   in the input also keeps it (the program redraws in between, late, or in pieces): the
//!   client's line stays the truth until the program confirmed nothing for the settle window
//!   ([`AGENT_SETTLE`], `prediction_settle_ms`) since the last key typed or the last
//!   confirmation (typing on keeps the client's line: it is never taken away while keys
//!   come), and only then the overlay goes and the screen shows the program's line (a
//!   correction, counted for the typing trace). A resize, leaving the alternate screen, or a
//!   mask where the program drew a key drops the run at once. A run whose row moved (the box
//!   was redrawn a row lower or higher) is re-anchored to the row that starts with the same
//!   text left of the run.
//! - **End.** Enter, Escape, Tab, Up and Down, control keys, pastes, mouse clicks and
//!   anything else the model does not know drop the run (the overlay goes at once, never
//!   surviving an Enter); so do a resize, leaving the alternate screen, and the settle
//!   window passing with keys the program never showed. A correction is made only once typing
//!   paused for the settle window, so the next key starts a new run from the program's line at
//!   once. After Enter and the other keys above, a new run starts once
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

/// The settle window (default): once the program confirmed nothing for this long since the
/// last key typed (typing on keeps the client's line), a run is corrected to the program's line
/// (a slow program that keeps taking keys keeps its run). `Predictor::set_settle` changes it.
pub const AGENT_SETTLE: Duration = Duration::from_millis(2000);
/// The shortest and longest settle window a setting may ask for.
pub const AGENT_SETTLE_MIN: Duration = Duration::from_millis(300);
pub const AGENT_SETTLE_MAX: Duration = Duration::from_millis(10_000);
/// A run the program only lags behind (it never drew other text) is corrected after this many
/// settle windows: a late echo is let catch up rather than taken back and typed again.
const BEHIND_SETTLES: u32 = 4;
/// Rows read above and below the caret's for an input line the program wraps.
const MAX_WRAP: u16 = 6;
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

/// What a word is, for one word key of one program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Words {
    /// Whitespace-delimited (readline's unix-word-rubout, Ctrl+W).
    Space,
    /// Letters and digits (readline's Alt+B, Alt+F, Alt+D, Alt+Backspace).
    Alnum,
    /// A run of word characters (letters, digits, `_`) or a run of punctuation, after the
    /// whitespace before it (vim's `b`; Gemini CLI's word deletes). Not predicted on a line
    /// with characters outside ASCII (its script boundaries are not modelled).
    Vim,
    /// The Unicode word segments a JavaScript `Intl.Segmenter` finds (Gemini CLI's word
    /// moves): not predicted on a line where they may differ from letters-and-digits runs
    /// (`_`, `.`, `'`, `:`, `,`, `;` inside a word, or anything outside ASCII).
    Segment,
    /// The program's rule is not known: executed only where `Space` and `Alnum` agree.
    Agree,
    /// Never executed in the client.
    Off,
}

/// How one program edits its input line: the data-driven part of the instant model, one per
/// program ([`KEYMAPS`], `Predictor::set_keymap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keymap {
    /// Ctrl+W.
    pub rubout: Words,
    /// Alt+Backspace.
    pub kill_word_left: Words,
    /// Alt+D.
    pub kill_word_right: Words,
    /// Alt+B, Ctrl+Left, Alt+Left.
    pub word_left: Words,
    /// Alt+F, Ctrl+Right, Alt+Right.
    pub word_right: Words,
    /// Ctrl+B moves left a character.
    pub ctrl_b_left: bool,
    /// Ctrl+F moves right a character.
    pub ctrl_f_right: bool,
    /// Ctrl+D deletes the character under the caret (on a non-empty line).
    pub ctrl_d_delete: bool,
}

/// A program whose editing rules are not known (Claude Code, Codex, ... : their word keys
/// are executed only where the common rules agree; Ctrl+D, which may exit, never).
pub const DEFAULT_KEYMAP: Keymap = Keymap {
    rubout: Words::Agree,
    kill_word_left: Words::Agree,
    kill_word_right: Words::Agree,
    word_left: Words::Agree,
    word_right: Words::Agree,
    ctrl_b_left: true,
    ctrl_f_right: true,
    ctrl_d_delete: false,
};

/// The keymaps known per program (the name an agent gives in its title or its OSC 7501
/// report's `app=`). Gemini CLI's from its source (`text-buffer.ts`, `keyBindings.ts`):
/// Ctrl+W and Alt+Backspace delete a vim word, Alt+D deletes to the next vim word's start,
/// word moves follow `Intl.Segmenter`, Ctrl+B is not a move, Ctrl+D deletes forward.
pub const KEYMAPS: &[(&str, Keymap)] = &[
    ("claude", DEFAULT_KEYMAP),
    ("codex", DEFAULT_KEYMAP),
    (
        "gemini",
        Keymap {
            rubout: Words::Vim,
            kill_word_left: Words::Vim,
            kill_word_right: Words::Vim,
            word_left: Words::Segment,
            word_right: Words::Segment,
            ctrl_b_left: false,
            ctrl_f_right: true,
            ctrl_d_delete: true,
        },
    ),
];

/// The keymap of a program by name (`DEFAULT_KEYMAP` for one not listed).
pub fn keymap_for(app: &str) -> Keymap {
    KEYMAPS.iter().find(|(n, _)| *n == app).map_or(DEFAULT_KEYMAP, |(_, k)| *k)
}

/// The program a window title names, for its keymap (`""`: none with a known keymap). Strict:
/// an agent's title is often the task at hand ("✳ Port the gemini client"), so only the names
/// the programs themselves put there count. Gemini CLI's title without dynamic titles is
/// `Gemini CLI (folder)`; its dynamic titles name no program and leave the keymap as it was.
fn app_named_by_title(title: &str) -> &'static str {
    let t = title.trim_start().to_lowercase();
    if t.starts_with("gemini cli") {
        "gemini"
    } else if t.contains("claude code") {
        "claude"
    } else {
        ""
    }
}

/// The program an OSC 7501 report's `app=` names (`""` when none is known).
fn app_in_title(title: &str) -> &'static str {
    let t = title.to_lowercase();
    if t.contains("claude") {
        "claude"
    } else if t.contains("gemini") {
        "gemini"
    } else if t.contains("codex") {
        "codex"
    } else {
        ""
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t')
}

/// readline's unix-word-rubout: back over whitespace, then over the rest.
fn space_left(t: &[char], mut p: usize) -> usize {
    while p > 0 && is_space(t[p - 1]) {
        p -= 1;
    }
    while p > 0 && !is_space(t[p - 1]) {
        p -= 1;
    }
    p
}

fn space_right(t: &[char], mut p: usize) -> usize {
    while p < t.len() && is_space(t[p]) {
        p += 1;
    }
    while p < t.len() && !is_space(t[p]) {
        p += 1;
    }
    p
}

fn vim_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Gemini CLI's `findPrevWordStartInLine`.
fn vim_left(t: &[char], p: usize) -> Option<usize> {
    if t.iter().any(|c| !c.is_ascii()) {
        return None;
    }
    let mut i = p;
    while i > 0 && t[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    if i > 0 && vim_word(t[i - 1]) {
        while i > 0 && vim_word(t[i - 1]) {
            i -= 1;
        }
    } else {
        while i > 0 && !vim_word(t[i - 1]) && !t[i - 1].is_ascii_whitespace() {
            i -= 1;
        }
    }
    Some(i)
}

/// Gemini CLI's `findNextWordStartInLine` (the line's end when there is none).
fn vim_right(t: &[char], p: usize) -> Option<usize> {
    if t.iter().any(|c| !c.is_ascii()) {
        return None;
    }
    let mut i = p;
    if i < t.len() && vim_word(t[i]) {
        while i < t.len() && vim_word(t[i]) {
            i += 1;
        }
    } else if i < t.len() && !t[i].is_ascii_whitespace() {
        while i < t.len() && !vim_word(t[i]) && !t[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    while i < t.len() && t[i].is_ascii_whitespace() {
        i += 1;
    }
    Some(i)
}

/// The letters-and-digits runs of a line, when they are what `Intl.Segmenter` calls words.
fn segments(t: &[char]) -> Option<Vec<(usize, usize)>> {
    if t.iter().any(|&c| !c.is_ascii() || c == '_') {
        return None;
    }
    let mid = (1..t.len().saturating_sub(1))
        .any(|i| matches!(t[i], '.' | '\'' | ':' | ',' | ';') && t[i - 1].is_ascii_alphanumeric() && t[i + 1].is_ascii_alphanumeric());
    if mid {
        return None;
    }
    let mut runs = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i].is_ascii_alphanumeric() {
            let s = i;
            while i < t.len() && t[i].is_ascii_alphanumeric() {
                i += 1;
            }
            runs.push((s, i));
        } else {
            i += 1;
        }
    }
    Some(runs)
}

/// Where a word key moving or deleting left lands, by `w`'s rule (`None`: not predicted).
fn words_left(w: Words, t: &[char], p: usize) -> Option<usize> {
    match w {
        Words::Space => Some(space_left(t, p)),
        Words::Alnum => Some(word_left(t, p)),
        Words::Vim => vim_left(t, p),
        Words::Segment => Some(segments(t)?.iter().rev().find(|r| r.0 < p).map_or(0, |r| r.0)),
        Words::Agree => {
            let a = space_left(t, p);
            (a == word_left(t, p)).then_some(a)
        }
        Words::Off => None,
    }
}

/// Where a word key moving or deleting right lands, by `w`'s rule (`None`: not predicted).
fn words_right(w: Words, t: &[char], p: usize) -> Option<usize> {
    match w {
        Words::Space => Some(space_right(t, p)),
        Words::Alnum => Some(word_right(t, p)),
        Words::Vim => vim_right(t, p),
        Words::Segment => Some(segments(t)?.iter().find(|r| r.1 > p).map_or(t.len(), |r| r.1)),
        Words::Agree => {
            let a = space_right(t, p);
            (a == word_right(t, p)).then_some(a)
        }
        Words::Off => None,
    }
}

/// The name of an editing key (`None` for a character), for the typing trace.
pub(super) fn op_name(op: Op) -> Option<&'static str> {
    Some(match op {
        Op::Char(_) => return None,
        Op::Backspace => "backspace",
        Op::Delete => "delete",
        Op::WordRubout => "word_rubout",
        Op::KillToStart => "kill_to_start",
        Op::KillToEnd => "kill_to_end",
        Op::Transpose => "transpose",
        Op::Left => "left",
        Op::Right => "right",
        Op::Home => "home",
        Op::End => "end",
        Op::WordLeft => "word_left",
        Op::WordRight => "word_right",
        Op::KillWordRight => "kill_word_right",
        Op::KillWordLeft => "kill_word_left",
        Op::Enter | Op::HistoryPrev | Op::HistoryNext | Op::Complete => return None,
    })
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
            // Ctrl+Left/Right and Alt+Left/Right: a word.
            return match (m, fin) {
                (2 | 4, b'D') => AgentKey::Edit(Op::WordLeft),
                (2 | 4, b'C') => AgentKey::Edit(Op::WordRight),
                _ => AgentKey::Other,
            };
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
        (2, 'b') => AgentKey::Edit(Op::WordLeft),
        (2, 'f') => AgentKey::Edit(Op::WordRight),
        (2, 'd') => AgentKey::Edit(Op::KillWordRight),
        (2, '\u{7f}' | '\u{8}') => AgentKey::Edit(Op::KillWordLeft),
        _ => AgentKey::Other,
    }
}

/// Ctrl+B, Ctrl+F or Ctrl+D, as a legacy control byte or a Kitty key: the keys whose meaning
/// differs between programs.
fn ctrl_chord(bytes: &[u8]) -> Option<char> {
    match bytes {
        [0x02] => return Some('b'),
        [0x06] => return Some('f'),
        [0x04] => return Some('d'),
        _ => {}
    }
    // Kitty: Ctrl alone (Caps Lock and Num Lock aside), pressed or repeated, any extra fields.
    let params = bytes.strip_prefix(b"\x1b[")?.strip_suffix(b"u")?;
    let params = std::str::from_utf8(params).ok()?;
    let fields: Vec<&str> = params.split(';').collect();
    let cp: u32 = fields.first()?.split(':').next()?.parse().ok()?;
    let mut mods_event = fields.get(1)?.split(':');
    let mods: u32 = mods_event.next()?.parse().ok()?;
    let event: u32 = mods_event.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    if event == 3 || mods.saturating_sub(1) & !(64 | 128) != 4 {
        return None;
    }
    match char::from_u32(cp)? {
        c @ ('b' | 'f' | 'd') => Some(c),
        _ => None,
    }
}

/// The key typed, as the input line of a program with keymap `km` sees it.
pub(super) fn agent_key_in(bytes: &[u8], km: &Keymap) -> AgentKey {
    match ctrl_chord(bytes) {
        Some('b') if !km.ctrl_b_left => AgentKey::Other,
        Some('f') if !km.ctrl_f_right => AgentKey::Other,
        Some('d') if km.ctrl_d_delete => AgentKey::Edit(Op::Delete),
        Some('d') => AgentKey::Other,
        _ => agent_key(bytes),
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
        b"\x1bb" => Op::WordLeft,
        b"\x1bf" => Op::WordRight,
        b"\x1bd" => Op::KillWordRight,
        b"\x1b\x7f" | b"\x1b\x08" => Op::KillWordLeft,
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
    /// Up to [`MAX_WRAP`] rows above the caret's row (nearest first) and below it, every cell:
    /// where a wrapped input line goes on.
    pub up: Vec<Vec<char>>,
    pub down: Vec<Vec<char>>,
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
        let read = |rr: u16| -> Vec<char> { (0..ctx.cols).map(|c| cell_at(c, rr).unwrap_or(UNREADABLE)).collect() };
        let row = read(r);
        let above = (1..=2u16).filter_map(|d| r.checked_sub(d)).map(|rr| (0..ctx.cols).map(|c| cell_at(c, rr).unwrap_or(' ')).collect::<String>()).collect();
        let up = (1..=MAX_WRAP).filter_map(|d| r.checked_sub(d)).map(read).collect();
        let down = (1..=MAX_WRAP).map(|d| r + d).take_while(|&rr| rr < ctx.rows).map(read).collect();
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
            up,
            down,
            tail_faint: ctx.tail_faint,
            key: (col, r, std::hash::Hasher::finish(&h)),
        })
    }

    /// A row relative to the caret's (`0`: the caret's, negative: above).
    fn rel(&self, d: i32) -> Option<&[char]> {
        match d {
            0 => Some(&self.row),
            d if d < 0 => self.up.get((-d - 1) as usize).map(|r| &r[..]),
            d => self.down.get((d - 1) as usize).map(|r| &r[..]),
        }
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
    /// The input shows other text. `masked`: a mask was drawn where a key was predicted (the
    /// run goes at once); otherwise the client's line is kept until the settle window.
    Differs { masked: bool },
    /// The screen is not the one the run was typed on (a resize, the alternate screen left):
    /// the run goes at once.
    Gone,
    /// The line's prompt is not found where it was nor on a row near it (the program drew
    /// something else there, or moved its box): kept as a frame showing other text is.
    Lost,
}

/// A run of keys typed into an agent's input, executed in the client and drawn at once.
#[derive(Debug)]
pub(super) struct Fast {
    pub row: u16,
    pub start: u16,
    pub cols: u16,
    pub rows: u16,
    /// The row left of `start` when the run began.
    pub prefix: Vec<char>,
    /// The row from `limit` to its end when the run began (blanks, a box's right border): what a
    /// row the client adds below the line has there.
    pub suffix: Vec<char>,
    /// Each row the line wraps onto, left of `start` (blanks or a box border); a row the client
    /// adds, left of `indent`.
    pub cont: Vec<Vec<char>>,
    /// Where a row the client adds below the line begins: the input's left edge. `start`,
    /// unless the run began after text on its row (the caret at the end of a line the program
    /// wrapped), where the program's next row begins at the input's edge, not at the caret.
    pub indent: u16,
    /// The text may reach up to (not including) this column (one row), or fills the rows
    /// `start..start + width` (a wrapped line, `cont` not empty).
    pub limit: u16,
    pub width: u16,
    /// The row from `start` as it was when the run began (a placeholder, or blanks), trimmed:
    /// a frame still showing it is behind, and the overlay blanks it.
    pub initial: Vec<char>,
    pub alt: bool,
    /// The run's start is the line's (an empty input, or a line learned from its prompt
    /// mark): Home and Ctrl+U are known.
    pub whole: bool,
    /// Faint text right of the caret when the run began (a placeholder or a suggestion):
    /// keys that act right of the line's end are the program's (they may accept it).
    pub ghost: bool,
    pub keymap: Keymap,
    pub ops: VecDeque<Pending>,
    /// `lines[k]`: the line after the first `k` keys.
    pub lines: Vec<Line>,
    pub matched: usize,
    /// When the program last confirmed a key of this run (or the run began).
    pub progress: Option<Instant>,
    /// A frame showed other text in the input since the last confirmation: the client's
    /// line is kept, and corrected if the settle window passes without the program showing it.
    pub stale: bool,
    /// The longest text the program drew in the line's cells during the run: the overlay
    /// blanks it all while the client's line is drawn.
    pub seen: usize,
    /// Rows the client added below the line it read (the last `grown` of `cont`): the line grew
    /// past them. Their left part was made (blanks, a border), not read.
    pub grown: usize,
    /// The line is laid out by words, as the agents wrap their input: a one-row line that grew
    /// past its row. Otherwise it is cut at the edge of its rows.
    pub words: bool,
    /// The client moved the line up to make room for its rows at the bottom of the screen (as a
    /// box anchored there moves): its first row's prompt is drawn by the overlay too.
    pub shifted: bool,
    /// Where the program's own rows began in the line it last confirmed (`breaks_text`), so the
    /// client lays that text out as the program did and only places what follows.
    pub breaks: Vec<usize>,
    pub breaks_text: Vec<char>,
    /// Lines the program showed and confirmed before (the newest last, at most [`HISTORY`]): a
    /// frame showing one of them again is a late, stale frame, behind the client's line.
    pub history: VecDeque<Vec<char>>,
    /// The last frame read showed the run's confirmed line itself (not an older state of it).
    pub at_base: bool,
    /// Nothing is waiting for the program, but its last frame shows an older state of the line
    /// than the client's (a late frame): the client's line is drawn over it.
    pub ahead: bool,
    /// Since when `ahead` holds.
    pub ahead_since: Option<Instant>,
}

/// How many confirmed lines a run remembers to know a late frame for what it is.
const HISTORY: usize = 64;

/// A line's layout: each character's cell (row from the run's, column from `start`; `None` for a
/// blank the wrap swallowed at a row's end), and the caret's cell.
type Layout = (Vec<Option<(usize, usize)>>, (usize, usize));

/// A run's line with blanks collapsed: what a frame shows of it however it is wrapped.
fn collapsed(t: &[char]) -> String {
    let mut s = String::with_capacity(t.len());
    for c in t.iter().copied() {
        if c == ' ' {
            if !s.is_empty() && !s.ends_with(' ') {
                s.push(' ');
            }
        } else {
            s.push(c);
        }
    }
    s.trim_end().to_string()
}

fn trimmed(t: &[char]) -> &[char] {
    &t[..t.iter().rposition(|&c| c != ' ').map_or(0, |i| i + 1)]
}

/// A blank cell in a prompt or margin: ASCII space or non-breaking space (Claude Code's `❯\u{a0}`).
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}')
}

/// A horizontal rule or box-drawing divider (e.g. Claude Code's `────`), never a continuation of typed input.
fn is_rule(row: &[char]) -> bool {
    let t = trimmed(row);
    !t.is_empty() && t.iter().all(|&c| is_blank(c) || ('\u{2500}'..='\u{257f}').contains(&c))
}

/// A box border a program draws around its input.
fn is_border(c: char) -> bool {
    matches!(c, '│' | '┃' | '║')
}

/// Where the input starts on a row that holds a prompt mark: the first cell that is no
/// blank or border must be a mark (`❯`, `›`, `>`, `»`) followed by a blank.
fn mark_end(row: &[char]) -> Option<usize> {
    let i = row.iter().position(|&c| !is_blank(c) && !is_border(c))?;
    (matches!(row[i], '❯' | '›' | '>' | '»') && row.get(i + 1).is_some_and(|&c| is_blank(c))).then_some(i + 2)
}

impl Fast {
    /// A run at the snapshot's caret, or `None` when the caret's row does not allow one.
    /// `fresh`: the last key before this one emptied the input (any text right of the
    /// caret is a placeholder). The run's text starts at the caret (the line left of it is
    /// not known): see [`Fast::learn`] for a run over the whole line.
    pub fn start(snap: &Snap, fresh: bool, keymap: Keymap) -> Option<Fast> {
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
        // The input's left edge on this row: after the prompt mark, or where the row's text
        // begins (a row the program wrapped the input onto).
        let left = &snap.row[..col as usize];
        let indent = match left.iter().position(|&c| !is_blank(c) && !is_border(c)) {
            Some(i) => mark_end(&snap.row).filter(|&s| s <= col as usize).unwrap_or(i) as u16,
            None => col,
        };
        let left_trimmed = &left[..left.iter().rposition(|&c| !is_blank(c)).map_or(0, |i| i + 1)];
        Some(Fast {
            row,
            start: col,
            cols: snap.cols,
            rows: snap.rows,
            prefix: snap.row[..col as usize].to_vec(),
            suffix: snap.row[limit as usize..].to_vec(),
            cont: Vec::new(),
            indent,
            limit,
            width: limit - col,
            ghost: !initial.is_empty(),
            initial,
            alt: snap.alt,
            // An empty input: emptied by the last key, or a placeholder right after the program's prompt mark.
            whole: fresh || left_trimmed.last().is_some_and(|c| matches!(c, '>' | '›' | '❯' | '$' | ':' | '»')),
            keymap,
            ops: VecDeque::new(),
            lines: vec![Line { text: Vec::new(), point: 0 }],
            matched: 0,
            progress: None,
            stale: false,
            seen: 0,
            grown: 0,
            words: false,
            shifted: false,
            breaks: Vec::new(),
            breaks_text: Vec::new(),
            history: VecDeque::new(),
            at_base: true,
            ahead: false,
            ahead_since: None,
        })
    }

    /// A run over the program's whole input line as the snapshot shows it: the text after the
    /// prompt mark on the caret's row (or on a row above that the caret's row continues), and
    /// the caret's place in it. `None` when the line cannot be read for sure:
    ///
    /// - no prompt mark, or an unreadable cell in the input;
    /// - text right of a caret at the input's start that is not known to be a placeholder
    ///   (it may be one: Backspace, Delete there would edit text that is not there);
    /// - a run of three blanks or more inside the text (a hint drawn on the same row);
    /// - a row below the line that looks like its continuation without the line filling its
    ///   row to the edge (the program wraps at words, or somewhere this model does not know);
    /// - a mask right before the caret.
    ///
    /// The line wraps onto the next row only when it fills its row to the box's edge (or the
    /// last column) and the next row has blanks or the same border left of the input.
    pub fn learn(snap: &Snap, fresh: bool, keymap: Keymap) -> Option<Fast> {
        let (ccol, crow) = snap.caret;
        let cols = snap.cols as usize;
        let mut d0 = 0i32;
        let s = loop {
            if let Some(s) = mark_end(snap.rel(d0)?) {
                break s;
            }
            d0 -= 1;
            if -d0 > MAX_WRAP as i32 {
                return None;
            }
        };
        let first = snap.rel(d0)?;
        if first.len() != cols || s >= cols {
            return None;
        }
        let edge = first[s..].iter().position(|&c| is_border(c)).map_or(cols, |i| s + i);
        if edge < s + 2 {
            return None;
        }
        let cont = |row: &[char]| row.len() == cols && row[..s].iter().all(|&c| is_blank(c) || is_border(c)) && (edge == cols || row[edge] == first[edge]);
        let has_text = |row: &[char]| row[s..edge].iter().any(|&c| c != ' ');
        let filled = |row: &[char]| row[edge - 1] != ' ';
        let mut dn = d0;
        while filled(snap.rel(dn)?) {
            match snap.rel(dn + 1) {
                Some(next) if cont(next) && (dn < 0 || has_text(next)) => dn += 1,
                _ => break,
            }
        }
        if dn < 0 {
            // The caret's row is not part of the line.
            return None;
        }
        if snap.rel(dn + 1).is_some_and(|next| cont(next) && has_text(next)) {
            return None;
        }
        let n = (dn - d0 + 1) as usize;
        let limit = if n == 1 { edge.min(cols - 1) } else { edge };
        let width = limit - s;
        let k = (-d0) as usize;
        if (ccol as usize) < s || ccol as usize >= limit {
            return None;
        }
        let point = k * width + ccol as usize - s;
        let mut raw = Vec::with_capacity(n * width);
        for d in d0..=dn {
            raw.extend_from_slice(&snap.rel(d)?[s..limit]);
        }
        if raw.contains(&UNREADABLE) || (point > 0 && mask(raw[point - 1])) {
            return None;
        }
        let initial = trimmed(&raw).to_vec();
        let placeholder = n == 1 && (snap.tail_faint || (fresh && point == 0));
        let len = if placeholder {
            point
        } else {
            if snap.tail_faint || (point == 0 && !initial.is_empty()) {
                return None;
            }
            initial.len().max(point)
        };
        let text = raw[..len].to_vec();
        let inner = trimmed(&text);
        if inner.windows(4).any(|w| w[..3] == [' ', ' ', ' '] && w[3] != ' ') {
            return None;
        }
        let row = (crow as i32 + d0) as u16;
        let run = Fast {
            row,
            start: s as u16,
            cols: snap.cols,
            rows: snap.rows,
            prefix: first[..s].to_vec(),
            suffix: first[limit..].to_vec(),
            cont: (d0 + 1..=dn).map(|d| snap.rel(d).map(|r| r[..s].to_vec())).collect::<Option<_>>()?,
            indent: s as u16,
            limit: limit as u16,
            width: width as u16,
            initial,
            alt: snap.alt,
            whole: true,
            ghost: placeholder && snap.tail_faint,
            keymap,
            ops: VecDeque::new(),
            lines: vec![Line { text, point }],
            matched: 0,
            progress: None,
            stale: false,
            seen: 0,
            grown: 0,
            words: false,
            shifted: false,
            breaks: Vec::new(),
            breaks_text: Vec::new(),
            history: VecDeque::new(),
            at_base: true,
            ahead: false,
            ahead_since: None,
        };
        // `initial`: what the row shows (with a placeholder, not the line), blanked by the overlay.
        run.fits(len).then_some(run)
    }

    /// Rows the line takes (`1` unless it wraps).
    fn nrows(&self) -> usize {
        self.cont.len() + 1
    }

    /// A line of `len` characters, with the caret after it, takes exactly the run's rows.
    fn fits(&self, len: usize) -> bool {
        let (n, w) = (self.nrows(), self.width as usize);
        if n == 1 { (self.start as usize) + len < self.limit as usize } else { (n - 1) * w < len && len < n * w }
    }

    /// The cell of the line's `i`-th character.
    fn pos(&self, i: usize) -> (u16, u16) {
        if self.cont.is_empty() {
            (self.start + i as u16, self.row)
        } else {
            let w = self.width as usize;
            (self.start + (i % w) as u16, self.row + (i / w) as u16)
        }
    }

    /// The line's cells.
    fn cells(&self) -> usize {
        self.nrows() * self.width as usize
    }

    pub fn last(&self) -> &Line {
        self.lines.last().expect("base line")
    }

    /// The line after `op`, executed by the program's rules, if the model knows it.
    pub fn apply(&self, op: Op) -> Option<Line> {
        let line = self.last();
        let (t, p) = (&line.text, line.point);
        if !self.whole && matches!(op, Op::Home | Op::KillToStart) {
            return None;
        }
        if self.ghost && p == t.len() && matches!(op, Op::Right | Op::End | Op::Delete | Op::KillToEnd | Op::WordRight | Op::KillWordRight) {
            // At the end of a line followed by a suggestion, these may take the suggestion.
            return None;
        }
        let km = &self.keymap;
        let next = match op {
            Op::WordRubout | Op::KillWordLeft | Op::WordLeft => {
                let w = match op {
                    Op::WordRubout => km.rubout,
                    Op::KillWordLeft => km.kill_word_left,
                    _ => km.word_left,
                };
                let q = words_left(w, t, p)?;
                if q >= p || (!self.whole && q == 0) {
                    return None;
                }
                let mut next = line.clone();
                if op != Op::WordLeft {
                    next.text.drain(q..p);
                }
                next.point = q;
                next
            }
            Op::WordRight | Op::KillWordRight => {
                let w = if op == Op::WordRight { km.word_right } else { km.kill_word_right };
                let q = words_right(w, t, p)?;
                if q <= p {
                    return None;
                }
                let mut next = line.clone();
                if op == Op::WordRight {
                    next.point = q;
                } else {
                    next.text.drain(p..q);
                }
                next
            }
            _ => line.apply(op, EchoMode::Application)?,
        };
        if self.words {
            // A line the client lays out by words itself: any edit is drawn as the client wraps
            // it. Home, End and the kills to them are the start or end of a row in some agents.
            if self.nrows() > 1 && matches!(op, Op::Home | Op::End | Op::KillToStart | Op::KillToEnd) {
                return None;
            }
        } else if !self.cont.is_empty() {
            // A wrapped line read from the screen: the agents wrap at words (and some drop the
            // blank a row breaks at), so an edit on an earlier row reflows the rows in ways this
            // model does not know, and Home goes to the start of the row in some of them (Gemini
            // CLI). Only edits and moves within the last row (End too: the row's end is the
            // line's) are executed in the client.
            let last_row = (self.nrows() - 1) * self.width as usize;
            let changed = t.iter().zip(&next.text).position(|(a, b)| a != b).unwrap_or(t.len().min(next.text.len()));
            if op == Op::Home || p < last_row || next.point < last_row || changed < last_row {
                return None;
            }
        }
        // A line longer than its rows goes on to the next row ([`Fast::make_room`]): only one
        // taller than the screen does not fit.
        if self.rows_needed(&next) > self.rows as usize {
            return None;
        }
        Some(next)
    }

    /// Whether the line is laid out by words once it needs `line`'s rows: a one-row line that
    /// grows past its row is (the agents wrap at words); a line read over several rows keeps
    /// how it was read.
    fn words_for(&self, line: &Line) -> bool {
        self.words || (self.cont.is_empty() && !self.fits(line.text.len()))
    }

    /// The rows `line` takes, laid out as it would be.
    fn rows_needed(&self, line: &Line) -> usize {
        let (cells, caret) = self.layout_as(line, self.words_for(line));
        cells.iter().flatten().map(|c| c.0 + 1).max().unwrap_or(1).max(caret.0 + 1)
    }

    /// Gives `line` the rows it takes: rows added below the line (their left part blanks, or the
    /// border the line's rows have), and the line moved up when the screen ends below it, as a
    /// box anchored at the bottom of the screen moves when its input grows.
    pub fn make_room(&mut self, line: &Line) {
        let words = self.words_for(line);
        let need = self.rows_needed(line);
        if need > self.nrows() {
            self.words = words;
            let blank: Vec<char> = self.prefix[..self.indent as usize].iter().map(|&c| if is_border(c) { c } else { ' ' }).collect();
            while self.nrows() < need {
                self.cont.push(blank.clone());
                self.grown += 1;
            }
        }
        let over = (self.row as usize + self.nrows()).saturating_sub(self.rows as usize);
        if over > 0 {
            self.row -= over.min(self.row as usize) as u16;
            self.shifted = true;
        }
    }

    /// The line's layout ([`Layout`]): cut at the edge of its rows, or by words.
    fn layout(&self, line: &Line) -> Layout {
        self.layout_as(line, self.words)
    }

    fn layout_as(&self, line: &Line, words: bool) -> Layout {
        let t = &line.text;
        let w = self.width.max(1) as usize;
        if !words {
            let at = |i: usize| if self.cont.is_empty() { (0, i) } else { (i / w, i % w) };
            return ((0..t.len()).map(|i| Some(at(i))).collect(), at(line.point));
        }
        // Row 0 runs from `start`, the rows below from `indent` (the input's edge), all to `limit`.
        let w0 = w;
        let w1 = (self.limit.saturating_sub(self.indent) as usize).max(1);
        let wr = |r: usize| if r == 0 { w0 } else { w1 };
        // A run that began after text on its row: a word that does not fit at its start goes on
        // to the next row too (the program moves it there with the text before it).
        let mid = self.indent < self.start;
        // The program's own rows for the text it confirmed, as long as the line still starts so.
        let breaks: Vec<usize> = self
            .breaks
            .iter()
            .copied()
            .take_while(|&b| b <= t.len() && b <= self.breaks_text.len() && t[..b] == self.breaks_text[..b])
            .collect();
        let mut cells = vec![None; t.len()];
        let (mut r, mut c) = (0usize, 0usize);
        let mut next_break = breaks.iter().peekable();
        let mut i = 0;
        while i < t.len() {
            if next_break.peek().is_some_and(|&&b| b == i) {
                next_break.next();
                if c > 0 {
                    r += 1;
                    c = 0;
                }
            }
            let space = t[i] == ' ';
            let stop = next_break.peek().map_or(t.len(), |&&b| b);
            let mut j = i + 1;
            while j < stop && (t[j] == ' ') == space {
                j += 1;
            }
            if space {
                for cell in cells.iter_mut().take(j).skip(i) {
                    if c < wr(r) {
                        *cell = Some((r, c));
                        c += 1;
                    }
                }
            } else {
                if (c > 0 || (r == 0 && mid)) && c + (j - i) > wr(r) {
                    r += 1;
                    c = 0;
                }
                for cell in cells.iter_mut().take(j).skip(i) {
                    if c >= wr(r) {
                        r += 1;
                        c = 0;
                    }
                    *cell = Some((r, c));
                    c += 1;
                }
            }
            i = j;
        }
        let end = if c >= wr(r) { (r + 1, 0) } else { (r, c) };
        let caret = cells.get(line.point..).and_then(|rest| rest.iter().flatten().next().copied()).unwrap_or(end);
        (cells, caret)
    }

    /// `op` leaves the whole line as it is (a move or a delete past one of its ends): the
    /// program does nothing either. Not at the end of a line followed by a suggestion (the
    /// program may take it), nor at the start of a run that is not the line's start.
    pub fn noop(&self, op: Op) -> bool {
        let line = self.last();
        let (start, end) = (line.point == 0, line.point == line.text.len());
        let left = matches!(op, Op::Backspace | Op::Left | Op::Home | Op::WordLeft | Op::WordRubout | Op::KillWordLeft | Op::KillToStart);
        let right = matches!(op, Op::Delete | Op::Right | Op::End | Op::WordRight | Op::KillWordRight | Op::KillToEnd);
        (self.whole && start && left) || (end && !self.ghost && right)
    }

    /// Keeps a run from filling up: a program that confirms nothing while keys keep coming (it
    /// lags, or draws its input otherwise) never ends the run. The states it confirmed are
    /// forgotten, then the older half of those it has not.
    pub fn fold(&mut self) {
        if self.ops.len() < MAX_OPS {
            return;
        }
        if self.matched > 0 {
            self.ops.drain(..self.matched);
            self.lines.drain(..self.matched);
            self.matched = 0;
            self.initial.clear();
        }
        if self.ops.len() >= MAX_OPS {
            let half = self.ops.len() / 2;
            self.ops.drain(..half);
            self.lines.drain(1..=half);
            self.initial.clear();
        }
    }

    /// The line's cells on the screen from `row`, trimmed (`None`: a cell that cannot be read).
    fn reads_at(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Option<Vec<char>> {
        let mut live = Vec::with_capacity(self.cells());
        if self.cont.is_empty() {
            for c in self.start..self.limit {
                live.push(cell_at(c, row)?);
            }
        } else {
            for r in 0..self.nrows() as u16 {
                for c in self.start..self.start + self.width {
                    live.push(cell_at(c, row + r)?);
                }
            }
        }
        Some(trimmed(&live).to_vec())
    }

    fn prefix_at(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        let same = |r: u16, prefix: &[char]| (0..self.start).all(|c| cell_at(c, r).unwrap_or(UNREADABLE) == prefix[c as usize]);
        let read = self.cont.len() - self.grown;
        row as usize + 1 + read <= self.rows as usize
            && same(row, &self.prefix)
            && self.cont[..read].iter().enumerate().all(|(i, p)| same(row + 1 + i as u16, p))
    }

    /// The row left of the run is blank, or part of its prefix: a program that clears the row
    /// and writes it again (without synchronized output) is half way through.
    fn prefix_partial(&self, row: u16, cell_at: &impl Fn(u16, u16) -> Option<char>) -> bool {
        let live: Vec<char> = (0..self.start).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect();
        let live = trimmed(&live);
        let rest: Vec<char> = (self.start..self.limit.min(self.start + self.width)).map(|c| cell_at(c, row).unwrap_or(UNREADABLE)).collect();
        self.prefix.starts_with(live) && trimmed(&rest).is_empty()
    }

    fn judge_live(&mut self, live: &[char], placeholder: bool, caret: Option<usize>) -> Verdict {
        // The confirmed line itself, or (an empty one, or the run's start) under the placeholder the
        // program draws there.
        let base = &self.lines[self.matched].text;
        self.at_base = trimmed(base) == live || (placeholder && base.is_empty()) || (self.matched == 0 && base.is_empty() && live == &self.initial[..]);
        // States that look alike (a trailing space, a key and its erase, a caret move): the caret tells them apart.
        let same: Vec<usize> = (self.matched..self.lines.len()).filter(|&k| trimmed(&self.lines[k].text) == live).collect();
        let at = |k: &usize| caret == Some(self.lines[*k].point);
        // Of states that look the same, the latest: a key and its undoing (Backspace, then the
        // same key again) bring back a line already drawn, and the program showing it is the
        // client's line caught up, never a state behind it to correct later.
        if let Some(&k) = same.iter().rev().find(|k| at(k)).or(same.last()) {
            return if k == self.matched { Verdict::Behind } else { Verdict::Confirm(k) };
        }
        if placeholder && let Some(k) = (self.matched..self.lines.len()).rev().find(|&k| self.lines[k].text.is_empty()) {
            // The program's placeholder over an empty input: the latest empty state.
            return if k == self.matched { Verdict::Behind } else { Verdict::Confirm(k) };
        }
        if (self.matched == 0 && (live == &self.initial[..] || placeholder)) || self.lines.iter().any(|l| l.text.starts_with(live)) {
            return Verdict::Behind;
        }
        if self.history.iter().any(|h| h.starts_with(live)) {
            // A line the program showed before, drawn again late: behind the client's.
            return Verdict::Behind;
        }
        let masked = live.iter().enumerate().any(|(i, &c)| mask(c) && self.lines.iter().any(|l| l.text.get(i).is_some_and(|&p| p != c)));
        Verdict::Differs { masked }
    }

    /// Reads a finished frame. A one-row run whose row no longer starts with its prefix follows
    /// the caret to its new row when that row does.
    pub fn judge(&mut self, ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Verdict {
        if ctx.cols != self.cols || ctx.rows != self.rows || ctx.alt_screen != self.alt {
            return Verdict::Gone;
        }
        if self.words || self.grown > 0 {
            return self.judge_flow(ctx, cell_at);
        }
        let mut row = self.row;
        let caret = ctx.caret.unwrap_or(ctx.cursor);
        if !self.prefix_at(row, cell_at) {
            if self.cont.is_empty() && caret.1 != row && caret.1 < ctx.rows && self.prefix_at(caret.1, cell_at) {
                row = caret.1;
            } else if self.prefix_partial(row, cell_at) {
                self.at_base = false;
                return Verdict::Behind;
            } else if self.cont.is_empty() {
                return self.judge_flow(ctx, cell_at);
            } else {
                return Verdict::Lost;
            }
        } else if self.cont.is_empty() && caret.1 > row && caret.1 - row <= MAX_WRAP {
            return self.judge_flow(ctx, cell_at);
        }
        let Some(live) = self.reads_at(row, cell_at) else { return Verdict::Gone };
        self.seen = self.seen.max(live.len());
        // A placeholder still drawn (faint, right of a caret at the run's start): the program has not
        // taken the first key yet, whatever its placeholder says now.
        let placeholder = ctx.tail_faint && caret == (self.start, row);
        let w = self.width as usize;
        let idx = if self.cont.is_empty() {
            (caret.1 == row && caret.0 >= self.start).then(|| (caret.0 - self.start) as usize)
        } else {
            (caret.1 >= row && ((caret.1 - row) as usize) < self.nrows() && caret.0 >= self.start && caret.0 < self.start + self.width)
                .then(|| (caret.1 - row) as usize * w + (caret.0 - self.start) as usize)
        };
        let verdict = self.judge_live(&live, placeholder, idx);
        if !matches!(verdict, Verdict::Differs { .. } | Verdict::Gone) {
            self.row = row;
        }
        verdict
    }

    /// Reads a finished frame for a line that grew past the rows it was read from (or is laid
    /// out by words): the program may wrap it otherwise than the client, so the text is compared
    /// with its blanks collapsed, wherever the program's rows break. The line is looked for on
    /// its row, the caret's, then the rows near it (a box anchored at the bottom of the screen
    /// moves up as its input grows).
    fn judge_flow(&mut self, ctx: &PredictContext, cell_at: &impl Fn(u16, u16) -> Option<char>) -> Verdict {
        let caret = ctx.caret.unwrap_or(ctx.cursor);
        let reach = MAX_WRAP + self.nrows() as u16;
        let above_caret = (1..=MAX_WRAP).filter_map(|d| caret.1.checked_sub(d));
        let near = (1..=reach).flat_map(|d| [self.row.checked_sub(d), self.row.checked_add(d)]).flatten();
        let mut candidates = Vec::new();
        for r in [self.row, caret.1].into_iter().chain(above_caret).chain(near) {
            if r < ctx.rows && !candidates.contains(&r) && self.prefix_at(r, cell_at) {
                candidates.push(r);
            }
        }
        if candidates.is_empty() {
            return Verdict::Lost;
        }
        // The program's rows of the line: the first after the prompt, then each row whose left
        // part is the line's (blanks, the border) and that holds text.
        let blank: Vec<char> = self.prefix[..self.indent as usize].iter().map(|&c| if is_border(c) { c } else { ' ' }).collect();
        let read = |from: u16, r: u16| -> Option<Vec<char>> { (from..self.limit).map(|c| cell_at(c, r)).collect() };
        let states: Vec<String> = self.lines.iter().map(|l| collapsed(&l.text)).collect();
        let eval_slice = |slice: &[Vec<char>], join_space: bool| -> (Vec<char>, bool, Verdict) {
            let mut live = Vec::new();
            for (i, t) in slice.iter().enumerate() {
                if i > 0 && join_space {
                    live.push(' ');
                }
                live.extend_from_slice(t);
            }
            let shown = collapsed(&live);
            let at_base = states[self.matched] == shown;
            let verdict = if let Some(k) = (self.matched..self.lines.len()).rev().find(|&k| states[k] == shown) {
                if k == self.matched { Verdict::Behind } else { Verdict::Confirm(k) }
            } else if shown.is_empty()
                || states.iter().any(|s| s.starts_with(&shown))
                || (self.matched == 0 && shown == collapsed(&self.initial))
                || self.history.iter().any(|h| collapsed(h).starts_with(&shown))
            {
                Verdict::Behind
            } else {
                let masked = live.iter().any(|&c| mask(c)) && !self.lines.iter().any(|l| l.text.iter().any(|&c| mask(c)));
                Verdict::Differs { masked }
            };
            (live, at_base, verdict)
        };

        struct FlowMatch {
            row: u16,
            rows: Vec<Vec<char>>,
            live: Vec<char>,
            at_base: bool,
            verdict: Verdict,
        }
        let mut best: Option<FlowMatch> = None;
        for row in candidates {
            let Some(first) = read(self.start, row) else { continue };
            let mut rows = vec![trimmed(&first).to_vec()];
            let mut r = row + 1;
            while r < ctx.rows && rows.len() <= self.nrows() + MAX_WRAP as usize {
                let left: Option<Vec<char>> = (0..self.indent).map(|c| cell_at(c, r).map(|ch| if is_blank(ch) { ' ' } else { ch })).collect();
                let Some(text) = read(self.indent, r) else { break };
                if left.as_deref() != Some(&blank[..]) || trimmed(&text).is_empty() || is_rule(&text) {
                    break;
                }
                rows.push(trimmed(&text).to_vec());
                r += 1;
            }
            let join_space = self.words || self.cont.is_empty();
            let (mut live, mut at_base, mut verdict) = eval_slice(&rows, join_space);
            if matches!(verdict, Verdict::Differs { .. }) && rows.len() > 1 && join_space {
                let alt = eval_slice(&rows, false);
                if !matches!(alt.2, Verdict::Differs { .. }) {
                    (live, at_base, verdict) = alt;
                }
            }
            // If an indented status/footer line sits directly below the input without a divider,
            // trim rows strictly below the caret row when the rows up to it match our line.
            if matches!(verdict, Verdict::Differs { .. }) && rows.len() > 1 {
                let min_rows = if caret.1 >= row && (caret.1 - row) < rows.len() as u16 { (caret.1 - row) as usize + 1 } else { 1 };
                for m in (min_rows..rows.len()).rev() {
                    let cand = eval_slice(&rows[..m], join_space);
                    if !matches!(cand.2, Verdict::Differs { .. }) {
                        rows.truncate(m);
                        (live, at_base, verdict) = cand;
                        break;
                    }
                }
            }
            let matched = !matches!(verdict, Verdict::Differs { .. });
            if matched {
                best = Some(FlowMatch { row, rows, live, at_base, verdict });
                break;
            }
            if best.is_none() {
                best = Some(FlowMatch { row, rows, live, at_base, verdict });
            }
        }
        let Some(FlowMatch { row, rows, live, at_base, verdict }) = best else {
            return Verdict::Lost;
        };
        self.seen = self.seen.max(live.len());
        self.at_base = at_base;
        // Re-anchored where the program draws the line, unless its rows would then run off the
        // screen (the program has not moved its box up for them yet).
        if !matches!(verdict, Verdict::Differs { .. }) {
            let need = self.nrows().max(rows.len());
            if row as usize + need <= self.rows as usize {
                self.row = row;
                self.shifted = false;
                if rows.len() > 1 {
                    self.words = true;
                    while self.nrows() < rows.len() {
                        self.cont.push(blank.clone());
                        self.grown += 1;
                    }
                }
            }
        }
        if let Verdict::Confirm(k) = verdict
            && self.words
        {
            self.learn_breaks(&rows, k);
        }
        verdict
    }

    /// Keeps where the program broke the rows of the line it confirmed (state `k`), so the client
    /// lays that text out as the program does. Rows that do not spell the line are left alone.
    fn learn_breaks(&mut self, rows: &[Vec<char>], k: usize) {
        let t = &self.lines[k].text;
        let mut breaks = Vec::new();
        let mut i = 0;
        for (n, row) in rows.iter().enumerate() {
            if n > 0 {
                while t.get(i) == Some(&' ') {
                    i += 1;
                }
                breaks.push(i);
            }
            if t.len() < i + row.len() || t[i..i + row.len()] != row[..] {
                return;
            }
            i += row.len();
        }
        self.breaks = breaks;
        self.breaks_text = t.clone();
    }

    /// The overlay: the whole predicted line from the run's start, blanks over what the row
    /// showed beyond it (a placeholder, keys erased, a tail moved left), the caret at the
    /// line's point.
    pub fn overlay(&self) -> Overlay {
        if self.words || self.grown > 0 {
            return self.overlay_flow();
        }
        let full = &self.last().text;
        let reach = full.len().max(self.initial.len()).max(self.seen).max(self.lines.iter().map(|l| l.text.len()).max().unwrap_or(0));
        let cells = (0..=reach.min(self.cells().saturating_sub(1)))
            .map(|i| {
                let (col, row) = self.pos(i);
                PredictedCell { col, row, ch: full.get(i).copied().unwrap_or(' ') }
            })
            .filter(|c| c.col < self.limit)
            .collect();
        Overlay { cells, cursor: self.pos(self.last().point), scroll: false, caret: true, instant: true }
    }

    /// The overlay of a line laid out by the client over rows it added: every cell of its rows
    /// (the text where the layout puts it, blanks elsewhere), the left part of the rows the
    /// program has not drawn as the line's (and of the first, when the client moved it up).
    fn overlay_flow(&self) -> Overlay {
        let line = self.last();
        let (cells, caret) = self.layout(line);
        let n = self.nrows();
        // Row 0 from `start`, the rows below from `indent`, all to `limit`.
        let left_of = |r: usize| if r == 0 { self.start } else { self.indent };
        let width_of = |r: usize| (self.limit.saturating_sub(left_of(r)) as usize).max(1);
        let mut grid: Vec<Vec<char>> = (0..n).map(|r| vec![' '; width_of(r)]).collect();
        for (k, cell) in cells.iter().enumerate() {
            if let Some((r, c)) = *cell
                && r < n
                && c < grid[r].len()
            {
                grid[r][c] = line.text[k];
            }
        }
        let mut out = Vec::with_capacity(n * self.cols as usize);
        let own = n - self.grown;
        for (r, text) in grid.iter().enumerate() {
            let row = self.row + r as u16;
            if r >= own || self.shifted {
                let left = if r == 0 { &self.prefix } else { &self.cont[r - 1] };
                out.extend(left.iter().enumerate().map(|(c, &ch)| PredictedCell { col: c as u16, row, ch }));
            }
            let from = left_of(r);
            out.extend(text.iter().enumerate().map(|(c, &ch)| PredictedCell { col: from + c as u16, row, ch }).filter(|p| p.col < self.cols));
            if r >= own {
                let right = self.limit;
                out.extend(self.suffix.iter().enumerate().map(|(i, &c)| PredictedCell { col: right + i as u16, row, ch: if is_border(c) || c == '|' { c } else { ' ' } }).filter(|p| p.col < self.cols));
            }
        }
        let r = caret.0.min(n - 1);
        let cursor = (left_of(r) + caret.1.min(width_of(r) - 1) as u16, self.row + r as u16);
        Overlay { cells: out, cursor, scroll: false, caret: true, instant: true }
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
            // A title naming an agent names the program in front: its keymap, or none known
            // (the rules every agent shares), never the one of a program seen before.
            self.app = app_named_by_title(title);
        }
    }

    /// The program in front, by the name it gave (`claude`, `gemini`, `codex`; `""`: not known).
    pub fn app(&self) -> &'static str {
        self.app
    }

    /// Editing rules to use whatever the program (`None`: the program's own, [`KEYMAPS`]).
    pub fn set_keymap(&mut self, keymap: Option<Keymap>) {
        self.keymap_override = keymap;
    }

    /// The editing rules in use.
    pub fn keymap(&self) -> Keymap {
        self.keymap_override.unwrap_or_else(|| keymap_for(self.app))
    }

    /// The settle window: how long after the oldest key the program does not show (or its last
    /// confirmation) a line the program does not show is corrected (clamped to 300 ms .. 10 s).
    pub fn set_settle(&mut self, settle: Duration) {
        self.settle = settle.clamp(AGENT_SETTLE_MIN, AGENT_SETTLE_MAX);
    }

    pub fn settle(&self) -> Duration {
        self.settle
    }

    /// The editing key of the last key typed (`backspace`, `word_rubout`, `home`, ...), whether
    /// or not it was executed in the client; `None` for a character or any other key.
    pub fn last_edit(&self) -> Option<&'static str> {
        self.last_edit
    }

    /// Editing keys executed in the client (drawn at once) since the predictor was made.
    pub fn local_edit_count(&self) -> u64 {
        self.local_edits
    }

    /// Lines corrected to the program's after the settle window since the predictor was made.
    pub fn correction_count(&self) -> u64 {
        self.corrections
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

    /// The terminal answered a query of the program's (the cursor's position, device attributes,
    /// a colour): no key typed, the input line unchanged. An agent's line drawn at once stays
    /// drawn (the agents query the terminal as they redraw); elsewhere prediction starts over, as
    /// for any input that is not typing.
    pub fn on_automatic_reply(&mut self) {
        if self.fast.is_some() || self.fast_eligible_any() {
            return;
        }
        self.invalidate();
    }

    pub(super) fn drop_fast(&mut self) -> bool {
        let showing = self.fast.as_ref().is_some_and(|f| f.matched < f.ops.len() || f.ahead);
        self.fast = None;
        showing
    }

    /// A key while the instant model is in charge. Always handled (`true`): keys it does not
    /// model drop the run and gate the next one.
    pub(super) fn fast_input(&mut self, seq: u64, bytes: &[u8], ctx: &PredictContext, now: Instant, cell_at: &impl Fn(u16, u16) -> Option<char>) {
        // Retire the conservative models: their rules do not apply while this one runs.
        self.run = None;
        self.tui = None;
        let keymap = self.keymap();
        let op = match agent_key_in(bytes, &keymap) {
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
        self.last_edit = op_name(op);
        if ctx.at_ground && !ctx.held {
            // The screen is a finished frame: read it fresh.
            self.snap = Snap::take(ctx, cell_at);
        }
        if self.fast.is_some() && self.snap.as_ref().is_some_and(Snap::secret) {
            // A secret prompt appeared while a run lives on (a run is kept over differing frames):
            // nothing more is executed in the client here.
            if self.drop_fast() {
                self.last_drop = "a secret prompt";
                self.drops += 1;
            }
        }
        if self.fast.is_none() {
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
            if !gate_open {
                // Keep the original gate's timestamp and snapshot key intact so a burst of keys
                // typed right after Enter/Escape does not push the gate forward in a cascade.
                self.decision = "not drawn: waiting for the program to answer an earlier key";
                self.untracked_through = self.untracked_through.max(seq);
                return;
            }
            let why = if snap.secret() {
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
            // The whole input line, read from the frame; for a character, else a run from the caret.
            let run = Fast::learn(snap, fresh, keymap).or_else(|| if matches!(op, Op::Char(_)) { Fast::start(snap, fresh, keymap) } else { None });
            let Some(run) = run else {
                self.decision = if matches!(op, Op::Char(_)) {
                    "not drawn: text right of the caret, a mask or no room"
                } else {
                    "not drawn: the input line could not be read for sure"
                };
                return self.miss(seq, now);
            };
            if matches!(op, Op::Char('?' | '!')) && run.last().text.is_empty() {
                self.decision = "not drawn: ? or ! as a first key";
                return self.miss(seq, now);
            }
            self.gate = None;
            self.fast = Some(run);
        }
        let f = self.fast.as_mut().expect("run");
        if ctrl_chord(bytes) == Some('d') && f.last().point >= f.last().text.len() {
            // Ctrl+D with nothing under the caret is the program's (an empty input: it exits).
            self.decision = "not drawn: Ctrl+D with nothing to delete";
            self.end_fast(seq, now, bytes);
            return;
        }
        if f.noop(op) {
            // Backspace at the line's start, End at its end, ...: the program does nothing either.
            self.decision = "drawn at once: the key changes nothing here";
            return;
        }
        let Some(next) = f.apply(op) else {
            self.decision = "not drawn: an edit the model cannot follow here";
            self.end_fast(seq, now, bytes);
            return;
        };
        if !matches!(op, Op::Char(_)) {
            self.local_edits += 1;
        }
        f.make_room(&next);
        f.fold();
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
            self.app = "";
        }
        self.snap = Snap::take(ctx, cell_at);
        if self.fast.is_some() && self.snap.as_ref().is_some_and(Snap::secret) {
            // A secret prompt came up where a run lives on: nothing typed is drawn over it.
            let showing = self.drop_fast();
            if showing {
                self.last_drop = "a secret prompt";
                self.drops += 1;
            }
            return showing;
        }
        let settle = self.settle;
        let Some(f) = self.fast.as_mut() else { return false };
        let showing = f.matched < f.ops.len();
        match f.judge(ctx, cell_at) {
            Verdict::Behind if showing => false,
            Verdict::Behind if !f.at_base && !f.ahead && f.ops.back().map(|p| p.sent_at).max(f.progress).is_none_or(|t| now.saturating_duration_since(t) >= settle) => {
                // An older state of the line long after anything was typed or confirmed here is no
                // late frame: the program changed its line itself (another screen typed into it,
                // or it cleared it). Its line shows, and the next key starts from it.
                self.fast = None;
                false
            }
            Verdict::Behind => {
                // Nothing waits for the program: a frame of the line itself, or a late one showing
                // an older state of it, which never takes typed text off the screen.
                let was = f.ahead;
                f.ahead = !f.at_base;
                if f.ahead && !was {
                    f.ahead_since = Some(now);
                }
                was != f.ahead
            }
            Verdict::Confirm(k) => {
                for l in &f.lines[f.matched..k] {
                    if f.history.len() == HISTORY {
                        f.history.pop_front();
                    }
                    f.history.push_back(trimmed(&l.text).to_vec());
                }
                f.ahead = false;
                for p in f.ops.range(f.matched..k) {
                    if self.echo_rtt.len() == ECHO_SAMPLES {
                        self.echo_rtt.pop_front();
                    }
                    self.echo_rtt.push_back(now.saturating_duration_since(p.sent_at));
                }
                f.matched = k;
                f.progress = Some(now);
                f.stale = false;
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
            Verdict::Differs { masked: false } | Verdict::Lost if showing || f.ahead => {
                // The program drew its input otherwise in between (late, in pieces, a state of
                // its own), or something else where it was: the client's line stays drawn; the
                // settle window, once typing paused, decides.
                f.stale = true;
                false
            }
            verdict @ (Verdict::Differs { .. } | Verdict::Gone | Verdict::Lost) => {
                let masked = verdict == Verdict::Differs { masked: true };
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
        // An OSC 7501 report's `app=` names the program (its keymap).
        if let Some(at) = bytes.windows(STATUS_REPORT.len()).position(|w| w == STATUS_REPORT) {
            let rest = &bytes[at + STATUS_REPORT.len()..];
            let end = rest.iter().position(|&b| b == 0x07 || b == 0x1b).unwrap_or(rest.len());
            if let Some(app) = std::str::from_utf8(&rest[..end]).ok().and_then(|s| s.split([';', ':']).find_map(|f| f.strip_prefix("app="))) {
                let app = app_in_title(app);
                if !app.is_empty() {
                    self.app = app;
                }
            }
        }
    }

    pub(super) fn fast_expire(&mut self, now: Instant) -> bool {
        if self.fast_deadline().is_some_and(|d| now >= d) {
            // The settle window passed and the program does not show the client's line: back to
            // the program's (a correction).
            let stale = self.fast.as_ref().is_some_and(|f| f.stale);
            self.last_drop = if stale {
                "corrected after the settle window: the program drew something else"
            } else {
                "corrected after the settle window: the program drew none of it"
            };
            self.drops += 1;
            self.corrections += 1;
            // Typing paused for the settle window: the next key starts from the program's line
            // at once, nothing waits.
            return self.drop_fast();
        }
        false
    }

    pub(super) fn fast_deadline(&self) -> Option<Instant> {
        // What is typed is drawn, period: the client's line is never taken away while keys
        // come. The window counts from the last key typed or the program's last progress,
        // whichever is later, so a correction only ever happens once typing paused. A program
        // that drew its line otherwise is corrected after one window; one that only lags (every
        // frame an older state of the client's line) is given `BEHIND_SETTLES` windows: its late
        // echo then catches up with what is drawn, where a correction would take the keys off
        // the screen and type them again when it comes.
        let f = self.fast.as_ref()?;
        if f.matched >= f.ops.len() && !f.ahead {
            return None;
        }
        let newest = [f.ops.back().map(|p| p.sent_at), f.progress, f.ahead_since].into_iter().flatten().max()?;
        let window = if f.stale { self.settle } else { self.settle * BEHIND_SETTLES };
        Some(newest + window)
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

    #[derive(Clone)]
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
        /// The program handles a key: as readline's emacs mode does (Ctrl+W to whitespace, the
        /// Alt word keys by letters and digits).
        fn key(&mut self, k: &[u8]) {
            if k == b"\r" {
                self.text.clear();
                self.point = 0;
                return;
            }
            if let AgentKey::Edit(op) = agent_key(k) {
                let line = Line { text: self.text.clone(), point: self.point };
                if let Some(next) = line.apply(op, EchoMode::Application) {
                    self.text = next.text;
                    self.point = next.point;
                }
            }
        }
        /// The caret's cell for the program's state.
        fn caret(&self) -> (u16, u16) {
            ((self.prompt().chars().count() + self.point) as u16, self.row)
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
    fn a_differing_frame_keeps_the_line_until_the_settle_window_then_corrects_it() {
        let (mut rig, mut agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.key(b"a");
        rig.key(b"b");
        assert!(rig.p.is_showing());
        // The program draws something else (an autocomplete replaced the text): the client's
        // line stays drawn, no flicker, until the settle window passed with no key and no
        // confirmation.
        agent.text = "abc-def".chars().collect();
        agent.point = 7;
        deliver(&mut rig, &agent);
        assert!(rig.p.is_showing(), "kept over a differing frame");
        assert_eq!(rig.shows(agent.row), "❯ ab");
        let settle = rig.p.settle();
        assert_eq!(settle, AGENT_SETTLE);
        assert!(!rig.p.expire(rig.now + settle - Duration::from_millis(1)));
        assert!(rig.p.expire(rig.now + settle), "corrected after the settle window");
        assert!(!rig.p.is_showing());
        assert_eq!(rig.shows(agent.row), "❯ abc-def", "the program's line");
        assert_eq!(rig.p.correction_count(), 1);
        assert!(rig.p.last_drop().starts_with("corrected after the settle window"), "{}", rig.p.last_drop());
    }

    /// A rig whose program shows `text` with its caret at `point`, nothing typed yet.
    fn showing(kind: Kind, text: &str, point: usize) -> (Rig, Agent) {
        let (mut rig, mut agent) = started(kind, PredictionMode::Agents, true);
        agent.text = text.chars().collect();
        agent.point = point;
        deliver(&mut rig, &agent);
        (rig, agent)
    }

    /// Types `key`: it must be drawn at once as the program will draw it, with the caret where the
    /// program will put it; then the program draws it, which confirms it.
    fn executes(rig: &mut Rig, agent: &mut Agent, key: &[u8], what: &str) {
        let mut ahead = agent.clone();
        ahead.key(key);
        rig.key(key);
        assert!(rig.p.is_showing(), "{what}: drawn at once ({})", rig.p.decision());
        // An emptied input is drawn blank; the program draws its placeholder there.
        let want = if ahead.kind == Kind::Codex && ahead.text.is_empty() { "›".to_string() } else { ahead.truth() };
        assert_eq!(rig.shows(agent.row), want, "{what}");
        assert_eq!(rig.p.overlay(&ctx(&rig.vt)).unwrap().cursor, ahead.caret(), "{what}: the caret");
        assert!(rig.p.last_edit().is_some(), "{what}: an editing key");
        rig.ack();
        *agent = ahead;
        deliver(rig, agent);
        assert!(!rig.p.is_showing(), "{what}: confirmed by the program's frame");
        assert_eq!(rig.shows(agent.row), agent.truth(), "{what}");
    }

    #[test]
    fn every_editing_key_is_executed_in_the_client_on_a_line_read_from_the_screen() {
        let line = "fix the bug in parser now";
        let keys: &[(&[u8], &str)] = &[
            (b"\x7f", "Backspace at the end"),
            (b"\x08", "Ctrl+H"),
            (b"\x17", "Ctrl+W"),
            (b"\x01", "Ctrl+A"),
            (b"\x05", "Ctrl+E"),
            (b"\x1b[H", "Home"),
            (b"\x1b[F", "End"),
            (b"\x1bOH", "Home (SS3)"),
            (b"\x1b[D", "Left"),
            (b"\x1b[C", "Right"),
            (b"\x02", "Ctrl+B"),
            (b"\x06", "Ctrl+F"),
            (b"\x1bb", "Alt+B"),
            (b"\x1bf", "Alt+F"),
            (b"\x1b[1;5D", "Ctrl+Left"),
            (b"\x1b[1;5C", "Ctrl+Right"),
            (b"\x1b[1;3D", "Alt+Left"),
            (b"\x1b\x7f", "Alt+Backspace"),
            (b"\x1bd", "Alt+D"),
            (b"\x1b[3~", "Delete"),
            (b"\x15", "Ctrl+U"),
            (b"\x0b", "Ctrl+K"),
        ];
        for kind in [Kind::Claude, Kind::Codex, Kind::Agy] {
            for &(key, what) in keys {
                // The caret at the end, and mid-line (in "parser").
                for point in [line.chars().count(), 17] {
                    let (mut rig, mut agent) = showing(kind, line, point);
                    let ahead = {
                        let mut a = agent.clone();
                        a.key(key);
                        a
                    };
                    if (ahead.text.clone(), ahead.point) == (agent.text.clone(), agent.point) {
                        // The key does nothing here (End at the end, Delete past the line).
                        rig.key(key);
                        assert!(!rig.p.is_showing(), "kind {} {what} at {point}: nothing to draw", kind as u8);
                        continue;
                    }
                    executes(&mut rig, &mut agent, key, &format!("kind {} {what} at {point}", kind as u8));
                    assert_eq!(rig.p.local_edit_count(), 1);
                }
            }
        }
    }

    #[test]
    fn backspace_mid_line_shifts_the_tail_and_a_burst_of_edits_shows_only_the_last_state() {
        let (mut rig, mut agent) = showing(Kind::Claude, "hello world", 5);
        // Mid-line Backspace: the tail moves left.
        executes(&mut rig, &mut agent, b"\x7f", "Backspace mid-line");
        assert_eq!(rig.shows(agent.row), "❯ hell world");
        // A fast burst over a slow link: every key typed before the program has drawn any.
        let burst: &[&[u8]] = &[b"\x17", b"o", b"k", b"\x01", b"\x1bf", b"\x0b", b"\x05", b"!", b"\x7f", b"\x1b[D", b"\x1b[D", b"\x1b[3~"];
        let mut ahead = agent.clone();
        for k in burst {
            rig.key(k);
            ahead.key(k);
            assert_eq!(rig.shows(agent.row), ahead.truth(), "{k:?} drawn at once ({})", rig.p.decision());
        }
        rig.ack();
        // The program takes them one at a time, late, each a frame: the screen shows the last
        // state throughout, never an older one.
        for k in burst {
            agent.key(k);
            deliver(&mut rig, &agent);
            assert_eq!(rig.shows(agent.row), ahead.truth(), "after the program drew {k:?}");
            assert_eq!(rig.p.overlay(&ctx(&rig.vt)).map_or(agent.caret(), |o| o.cursor), ahead.caret());
        }
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.correction_count(), 0);
    }

    #[test]
    fn a_redraw_mid_burst_does_not_flicker_and_a_real_mismatch_is_corrected_after_the_settle_window() {
        let (mut rig, agent) = showing(Kind::Agy, "deploy the app", 14);
        let mut ahead = agent.clone();
        for k in [&b"\x17"[..], b"\x17", b"x"] {
            rig.key(k);
            ahead.key(k);
        }
        rig.ack();
        let input = |s: String| s.chars().skip(4).collect::<String>().trim_end_matches('│').trim_end().to_string();
        let want = input(ahead.truth());
        // A spinner redraws the old state, in pieces (Agy clears the row first), then a state of the
        // program's own in between: the client's line stays drawn through all of it.
        for c in agent.paint() {
            rig.out(&c);
            assert_eq!(input(rig.shows(agent.row)), want, "old state, in pieces");
        }
        let mut other = agent.clone();
        other.text = "deploy th".chars().collect();
        other.point = 9;
        for c in other.paint() {
            rig.out(&c);
            assert_eq!(input(rig.shows(agent.row)), want, "a state of the program's own");
        }
        // A key 1.5 s later, then the program catches up within the window, which counts from the
        // last key typed (typing on keeps the client's line drawn); every frame so far was an
        // older state of the line (the program lags), so it has the longer window.
        rig.now += Duration::from_millis(1500);
        assert!(!rig.p.expire(rig.now));
        rig.key(b"y");
        ahead.key(b"y");
        assert_eq!(rig.p.next_deadline(), Some(rig.now + AGENT_SETTLE * BEHIND_SETTLES));
        rig.ack();
        deliver(&mut rig, &ahead);
        assert!(!rig.p.is_showing(), "confirmed");
        assert_eq!(rig.shows(agent.row), ahead.truth());
        assert_eq!(rig.p.correction_count(), 0, "nothing was corrected");
        // A real mismatch: the program's Ctrl+W did something else than the client's (a line that is
        // no earlier state of the client's: a prefix would read as lagging). Kept until the window
        // passed, then the program's line.
        let mut agent = ahead;
        rig.key(b"\x17");
        agent.text = "dex".chars().collect();
        agent.point = 3;
        deliver(&mut rig, &agent);
        assert_eq!(rig.shows(agent.row), format!("{:<79}│", "│ > deploy"));
        rig.p.set_settle(Duration::from_millis(500));
        assert!(rig.p.expire(rig.now + Duration::from_millis(500)));
        assert_eq!(rig.shows(agent.row), agent.truth());
        assert_eq!(rig.p.correction_count(), 1);
        assert_eq!(rig.p.local_edit_count(), 3, "three Ctrl+W executed in the client");
    }

    #[test]
    fn a_wrapped_line_is_edited_across_its_rows() {
        // A program that wraps its input at the last column, the caret on the second row (Codex's
        // visible cursor).
        let (mut rig, _) = started(Kind::Codex, PredictionMode::Agents, true);
        let first: String = (0..78).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let draw = |rig: &mut Rig, text: &str, point: usize| {
            let chars: Vec<char> = text.chars().collect();
            let (a, b): (String, String) = (chars[..chars.len().min(78)].iter().collect(), chars[chars.len().min(78)..].iter().collect());
            let (col, row) = (2 + point % 78, 21 + point / 78);
            rig.out(format!("\x1b[?2026h\x1b[21;1H\x1b[2K› {a}\x1b[22;1H\x1b[2K  {b}\x1b[{row};{}H\x1b[?2026l", col + 1).as_bytes());
        };
        let text = format!("{first}tail");
        draw(&mut rig, &text, 82);
        let mut ahead = Line { text: text.chars().collect(), point: 82 };
        let expect = |rig: &Rig, line: &Line, what: &str| {
            let t: String = line.text.iter().collect();
            assert_eq!(rig.shows(20), format!("› {}", &t[..78]), "{what}: first row");
            assert_eq!(rig.shows(21), format!("  {}", &t[78..]).trim_end(), "{what}: second row");
            assert_eq!(rig.p.overlay(&ctx(&rig.vt)).unwrap().cursor, ((2 + line.point % 78) as u16, (20 + line.point / 78) as u16), "{what}: caret");
        };
        for (k, what) in [(&b"\x1b[D"[..], "Left on the second row"), (b"\x7f", "Backspace mid-row on the second row"), (b"\x05", "Ctrl+E"), (b"\x7f", "Backspace at the end")] {
            rig.key(k);
            let AgentKey::Edit(op) = agent_key(k) else { unreachable!() };
            ahead = ahead.apply(op, EchoMode::Application).unwrap();
            assert!(rig.p.is_showing(), "{what}: {}", rig.p.decision());
            expect(&rig, &ahead, what);
        }
        assert_eq!(ahead.text[78..], ['t', 'a']);
        // The program draws the same: confirmed.
        rig.ack();
        draw(&mut rig, &ahead.text.iter().collect::<String>(), ahead.point);
        assert!(!rig.p.is_showing());
        // The agents wrap at words: an edit on an earlier row reflows the rows otherwise, Home goes
        // to the row's start in some, and a key that would take the line off its second row is
        // the program's to draw. None of them is executed in the client.
        let line: String = ahead.text.iter().collect();
        for (k, at, what) in [
            (&b"\x01"[..], ahead.point, "Ctrl+A"),
            (b"\x1b[H", ahead.point, "Home"),
            (b"\x17", ahead.point, "Ctrl+W into the first row"),
            (b"\x15", ahead.point, "Ctrl+U"),
            (b"\x7f", 40, "Backspace on the first row"),
            (b"a", 40, "a character on the first row"),
            (b"\x1b[D", 78, "Left from the second row to the first"),
        ] {
            let (mut rig, _) = started(Kind::Codex, PredictionMode::Agents, true);
            draw(&mut rig, &line, at);
            rig.key(k);
            assert!(!rig.p.is_showing(), "{what}");
        }
    }

    #[test]
    fn a_line_that_cannot_be_read_for_sure_is_not_edited_in_the_client() {
        // A wide character in the input: its cells cannot be compared.
        let (mut rig, _) = showing(Kind::Claude, "fix 界 now", 9);
        rig.key(b"\x7f");
        assert!(!rig.p.is_showing());
        assert_eq!(rig.p.decision(), "not drawn: the input line could not be read for sure");
        // Text right of a caret at the input's start: maybe a placeholder.
        let (mut rig, _) = showing(Kind::Claude, "Try \"fix lint\"", 0);
        rig.key(b"\x1b[3~");
        assert!(!rig.p.is_showing());
        // A hint drawn after a gap on the same row.
        let (mut rig, agent) = showing(Kind::Claude, "fix it", 6);
        rig.out(format!("\x1b[21;60H? for help\x1b[21;{}H", agent.caret().0 + 1).as_bytes());
        rig.key(b"\x7f");
        assert!(!rig.p.is_showing());
        // The input wraps onto a row the model cannot place (wrapped at a word).
        let (mut rig, agent) = showing(Kind::Claude, "fix it", 6);
        rig.out(format!("\x1b[22;3Hmore words\x1b[21;{}H", agent.caret().0 + 1).as_bytes());
        rig.key(b"\x7f");
        assert!(!rig.p.is_showing());
        // Word rules that disagree, in a program whose rules are not known.
        let (mut rig, _) = showing(Kind::Claude, "cd foo.bar", 10);
        rig.key(b"\x17");
        assert!(!rig.p.is_showing(), "Ctrl+W: whitespace and letters-and-digits words differ");
        assert_eq!(rig.p.decision(), "not drawn: an edit the model cannot follow here");
    }

    #[test]
    fn editing_keys_are_never_executed_at_a_secret_prompt_or_where_prediction_is_off() {
        let (mut rig, agent) = showing(Kind::Claude, "sk-abc", 6);
        rig.out(format!("\x1b[20;1H\x1b[2KEnter your API key\x1b[21;{}H", agent.caret().0 + 1).as_bytes());
        for k in [&b"\x7f"[..], b"\x17", b"\x01", b"\x1b[D"] {
            rig.key(k);
            assert!(!rig.p.is_showing(), "{k:?}");
        }
        assert!(rig.p.secret_here());
        // A secret prompt drawn above a line that is still being edited ends the run there.
        let (mut rig, agent) = showing(Kind::Claude, "abc", 3);
        rig.key(b"\x7f");
        assert!(rig.p.is_showing());
        rig.out(format!("\x1b[20;1H\x1b[2KPassword:\x1b[21;{}H", agent.caret().0 + 1).as_bytes());
        rig.key(b"\x7f");
        assert!(!rig.p.is_showing(), "nothing more executed under a secret prompt");
        // The program asked for no prediction.
        let (mut rig, _) = showing(Kind::Claude, "abc", 3);
        rig.out(NO_PREDICT_ON);
        rig.key(b"\x7f");
        assert!(!rig.p.is_showing());
        // Not an agent, conservative mode, or off: a full-screen program's editing keys are its own.
        for (mode, hint) in [(PredictionMode::Agents, false), (PredictionMode::Conservative, true), (PredictionMode::Off, true)] {
            let (mut rig, mut agent) = started(Kind::Claude, mode, hint);
            rig.p.agent_seen = false;
            agent.text = "abc".chars().collect();
            agent.point = 3;
            deliver(&mut rig, &agent);
            rig.key(b"\x7f");
            assert!(!rig.p.is_showing(), "{mode:?} {hint}");
        }
    }

    #[test]
    fn keymaps_are_per_program() {
        let mut p = Predictor::new();
        p.attach(true);
        assert_eq!(p.keymap(), DEFAULT_KEYMAP);
        p.set_title("Gemini CLI");
        assert_eq!(p.app(), "gemini");
        assert_eq!(p.keymap(), keymap_for("gemini"));
        let mut q = Predictor::new();
        q.attach(true);
        q.scan_signals(b"\x1b]7501;state=idle:app=codex\x1b\\");
        assert_eq!(q.app(), "codex");
        q.set_keymap(Some(Keymap { rubout: Words::Space, ..DEFAULT_KEYMAP }));
        assert_eq!(q.keymap().rubout, Words::Space);
        // The word rules.
        let t: Vec<char> = "git commit -m foo.bar,".chars().collect();
        let p = t.len();
        assert_eq!(words_left(Words::Space, &t, p), Some(14));
        assert_eq!(words_left(Words::Alnum, &t, p), Some(18));
        assert_eq!(words_left(Words::Vim, &t, p), Some(21), "the punctuation run");
        assert_eq!(words_left(Words::Agree, &t, p), None);
        assert_eq!(words_left(Words::Segment, &t, p), None, "foo.bar is one segment");
        assert_eq!(words_left(Words::Off, &t, p), None);
        assert_eq!(words_right(Words::Vim, &t, 4), Some(11), "past commit and its blank");
        assert_eq!(words_right(Words::Alnum, &t, 4), Some(10));
        assert_eq!(words_right(Words::Space, &t, 4), Some(10));
        let t: Vec<char> = "say hi now".chars().collect();
        assert_eq!(words_left(Words::Segment, &t, 6), Some(4));
        assert_eq!(words_right(Words::Segment, &t, 6), Some(10));
        assert_eq!(words_left(Words::Agree, &t, 10), Some(7));
        let wide: Vec<char> = "é foo".chars().collect();
        assert_eq!(words_left(Words::Vim, &wide, 5), None, "script boundaries are not modelled");
    }

    #[test]
    fn gemini_uses_its_own_word_rules_and_ctrl_b_is_not_a_move_there() {
        let (mut rig, mut agent) = showing(Kind::Agy, "open src/main.rs", 16);
        rig.p.set_title("Gemini CLI");
        // Ctrl+W deletes "rs" (a vim word), not "src/main.rs".
        rig.key(b"\x17");
        assert!(rig.p.is_showing());
        assert_eq!(rig.shows(agent.row), format!("{:<79}│", "│ > open src/main."));
        agent.text = "open src/main.".chars().collect();
        agent.point = 14;
        rig.ack();
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing());
        rig.key(b"\x02");
        assert!(!rig.p.is_showing(), "Ctrl+B is a command in Gemini CLI");
        assert_eq!(rig.p.last_edit(), None);
    }

    #[test]
    fn kitty_and_legacy_encodings_of_the_editing_keys_and_their_keymap_gates() {
        let km = DEFAULT_KEYMAP;
        assert_eq!(agent_key_in(b"\x04", &km), AgentKey::Other, "Ctrl+D may exit: not by default");
        assert_eq!(agent_key_in(b"\x1b[100;5u", &keymap_for("gemini")), AgentKey::Edit(Op::Delete));
        assert_eq!(agent_key_in(b"\x02", &keymap_for("gemini")), AgentKey::Other);
        assert_eq!(agent_key_in(b"\x1b[98;5u", &km), AgentKey::Edit(Op::Left));
        assert_eq!(agent_key_in(b"\x1b[119;5u", &km), AgentKey::Edit(Op::WordRubout));
        assert_eq!(agent_key_in(b"\x1b[97;5u", &km), AgentKey::Edit(Op::Home));
        assert_eq!(agent_key_in(b"\x1b[1;5C", &km), AgentKey::Edit(Op::WordRight));
        assert_eq!(agent_key_in(b"\x1b[3;5~", &km), AgentKey::Other, "Ctrl+Delete differs between programs");
        // Kitty Backspace mid-line in Codex.
        let (mut rig, mut agent) = showing(Kind::Codex, "abcd", 2);
        executes(&mut rig, &mut agent, b"\x1b[127u", "Kitty Backspace");
        assert_eq!(rig.shows(20), "› acd");
        executes(&mut rig, &mut agent, b"\x1b[102;3u", "Kitty Alt+F");
        // Kitty Ctrl+B, Ctrl+F and Ctrl+D with Caps Lock or Num Lock on, repeated, or with event
        // types reported are the same chords: the keymap's gates hold for them too.
        let gemini = keymap_for("gemini");
        for b in [&b"\x1b[98;69u"[..], b"\x1b[98;133u", b"\x1b[98;5:2u", b"\x1b[98;5:1u"] {
            assert_eq!(agent_key_in(b, &gemini), AgentKey::Other, "{b:?}: Ctrl+B is a command in Gemini CLI");
        }
        for b in [&b"\x1b[100;69u"[..], b"\x1b[100;5:2u"] {
            assert_eq!(agent_key_in(b, &km), AgentKey::Other, "{b:?}: Ctrl+D may exit");
            assert_eq!(agent_key_in(b, &gemini), AgentKey::Edit(Op::Delete), "{b:?}");
        }
        assert_eq!(agent_key_in(b"\x1b[98;5:3u", &gemini), AgentKey::Ignore, "a release is nothing");
        assert_eq!(agent_key_in(b"\x1b[98;7u", &km), AgentKey::Other, "Ctrl+Alt+B is no Ctrl+B");
    }

    #[test]
    fn ctrl_d_with_nothing_under_the_caret_is_the_programs() {
        // Gemini CLI deletes forward with Ctrl+D, but exits with it at an empty input.
        for text in ["", "abc"] {
            let (mut rig, _) = showing(Kind::Agy, text, text.len());
            rig.p.set_title("Gemini CLI (regina)");
            rig.key(b"\x04");
            assert!(!rig.p.is_showing(), "{text:?}");
            assert_eq!(rig.p.decision(), "not drawn: Ctrl+D with nothing to delete");
        }
        let (mut rig, agent) = showing(Kind::Agy, "abc", 1);
        rig.p.set_title("Gemini CLI (regina)");
        rig.key(b"\x04");
        assert!(rig.p.is_showing(), "{}", rig.p.decision());
        assert_eq!(rig.shows(agent.row), format!("{:<79}│", "│ > ac"));
    }

    #[test]
    fn typing_on_keeps_the_clients_line_and_a_pause_corrects_it() {
        // The client moves a word left; the program does not (it does not bind the key) and
        // appends every next key at its end. What is typed is drawn, period: typing on every
        // 300 ms keeps the client's line drawn, however long; once typing paused for the settle
        // window with the program still showing its own line, its line shows.
        let (mut rig, mut agent) = showing(Kind::Claude, "fix the bug", 11);
        let t0 = rig.now;
        rig.key(b"\x1b[1;5D");
        assert!(rig.p.is_showing());
        rig.ack();
        deliver(&mut rig, &agent);
        for i in 1..=20 {
            rig.now = t0 + Duration::from_millis(300 * i);
            assert!(!rig.p.expire(rig.now), "never corrected while keys come (key {i})");
            rig.key(b"x");
            assert!(rig.p.is_showing(), "key {i} drawn at once ({})", rig.p.decision());
            agent.key(b"x");
            rig.ack();
            deliver(&mut rig, &agent);
            assert_ne!(rig.shows(agent.row), agent.truth(), "the client's line is drawn meanwhile");
        }
        let last = rig.now;
        assert!(!rig.p.expire(last + AGENT_SETTLE - Duration::from_millis(1)));
        assert!(rig.p.expire(last + AGENT_SETTLE), "corrected once typing paused for the settle window");
        assert_eq!(rig.shows(agent.row), agent.truth());
        assert_eq!(rig.p.correction_count(), 1);
        // The next key is drawn at once, on the program's line: nothing waits.
        rig.now = last + AGENT_SETTLE;
        rig.key(b"y");
        assert!(rig.p.is_showing(), "drawn at once after a correction ({})", rig.p.decision());
        let mut ahead = agent.clone();
        ahead.key(b"y");
        assert_eq!(rig.shows(agent.row), ahead.truth());
    }

    #[test]
    fn a_line_reaching_the_end_of_its_row_goes_on_to_the_next_row_at_once() {
        // Before, the key past the row's end ended the run: the keys not echoed yet went off the
        // screen and the next ones waited for the program (typing froze mid-sentence).
        let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
        let words = "fix the parser so that every token keeps its span and run the tests again please now";
        for (i, c) in words.chars().enumerate() {
            rig.key(c.to_string().as_bytes());
            assert!(rig.p.is_showing(), "key {i} {c:?} drawn at once ({})", rig.p.decision());
            assert_eq!(rig.p.decision(), "drawn at once", "key {i}");
        }
        // Laid out by words over two rows, as the agents wrap their input.
        let first = rig.shows(agent.row);
        let second = rig.shows(agent.row + 1);
        assert!(first.starts_with("❯ fix the parser") && !first.ends_with(" ag"), "{first:?}");
        assert_eq!(format!("{} {}", first.trim_start_matches("❯ ").trim_end(), second.trim()), words);
        let caret = rig.p.overlay(&ctx(&rig.vt)).unwrap().cursor;
        assert_eq!(caret, (2 + second.trim().chars().count() as u16, agent.row + 1), "the caret after the text, on the second row");
        // The program draws it wrapped its own way, its box moved up a row: confirmed, whatever
        // its row breaks.
        rig.ack();
        let r = agent.row;
        let (a, b) = words.split_at(40);
        rig.out(format!("\x1b[?2026h\x1b[{r};1H\x1b[2K❯ {a}\x1b[{};1H\x1b[2K  {}\x1b[7m \x1b[27m\x1b[?2026l", r + 1, b.trim_start()).as_bytes());
        assert!(!rig.p.is_showing(), "confirmed");
        // The next key goes on from the program's own rows.
        rig.key(b"!");
        assert!(rig.p.is_showing());
        assert_eq!(rig.shows(agent.row - 1), format!("❯ {a}"));
        assert_eq!(rig.shows(agent.row).trim(), format!("{}!", b.trim_start()));
    }

    #[test]
    fn a_run_never_fills_up_and_a_terminal_query_leaves_it_drawn() {
        let (mut rig, agent) = started(Kind::Claude, PredictionMode::Agents, true);
        // 600 keys and the program shows none of them (it hangs): every one is drawn at once,
        // the line moving up the screen as a box at the bottom does.
        for i in 0..600 {
            rig.key(if i % 7 == 6 { b" " } else { b"a" });
            assert_eq!(rig.p.decision(), "drawn at once", "key {i}");
            assert!(rig.p.is_showing());
            if i % 100 == 0 {
                // The program asks for the cursor's position: the terminal's reply types nothing.
                rig.p.on_automatic_reply();
            }
        }
        // The line moved up to stay on the screen, its prompt drawn on its first row.
        let o = rig.p.overlay(&ctx(&rig.vt)).unwrap();
        assert!(o.cursor.1 < rig.vt.rows && o.cells.iter().all(|c| c.row < rig.vt.rows), "on the screen");
        let top = o.cells.iter().map(|c| c.row).min().unwrap();
        assert!(top < agent.row, "moved up from row {}: {top}", agent.row);
        assert_eq!(rig.shows(top).chars().take(3).collect::<String>(), "❯ a");
        // The program's frame, its box still where it was (it has not drawn the keys): the line
        // stays where it is, on the screen.
        deliver(&mut rig, &agent);
        let o = rig.p.overlay(&ctx(&rig.vt)).unwrap();
        assert!(o.cells.iter().all(|c| c.row < rig.vt.rows), "still on the screen");
    }

    #[test]
    fn a_late_frame_of_an_older_line_never_takes_typed_text_back() {
        let (mut rig, mut agent) = showing(Kind::Claude, "abc", 3);
        let older = agent.clone();
        for k in ["d", "e"] {
            rig.key(k.as_bytes());
            agent.key(k.as_bytes());
        }
        rig.ack();
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing(), "confirmed");
        // A spinner repaints a state from before the keys (late): the client's line stays.
        deliver(&mut rig, &older);
        assert_eq!(rig.shows(agent.row), "❯ abcde", "not taken back");
        // The next key goes on from the client's line, not from the late frame.
        rig.key(b"f");
        assert_eq!(rig.shows(agent.row), "❯ abcdef");
        agent.key(b"f");
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing());
        assert_eq!(rig.shows(agent.row), "❯ abcdef");
    }

    #[test]
    fn a_late_echo_of_the_drawn_line_confirms_it_even_after_the_settle_window() {
        // Backspace and the same key again bring back the line as it was, then a key more. The
        // program draws nothing for 3 s (it lags), then everything at once.
        let (mut rig, agent) = showing(Kind::Claude, "abc", 3);
        let mut ahead = agent.clone();
        for k in [&b"\x7f"[..], b"c", b"d"] {
            rig.key(k);
            ahead.key(k);
        }
        let drawn = rig.shows(agent.row);
        assert_eq!(drawn, "❯ abcd");
        rig.ack();
        rig.now += Duration::from_millis(3000);
        assert!(!rig.p.expire(rig.now), "a lagging program is not corrected at the settle window");
        assert_eq!(rig.shows(agent.row), drawn);
        // Its first frames: Backspace, then the line as it was (the same text as an earlier state).
        let mut late = agent.clone();
        for k in [&b"\x7f"[..], b"c"] {
            late.key(k);
            deliver(&mut rig, &late);
            assert_eq!(rig.shows(agent.row), drawn, "a partial echo changes nothing drawn");
            assert!(rig.p.is_showing());
        }
        deliver(&mut rig, &ahead);
        assert!(!rig.p.is_showing(), "confirmed");
        assert_eq!(rig.shows(agent.row), drawn, "the same cells");
        assert_eq!((rig.p.correction_count(), rig.p.drop_count()), (0, 0), "confirmed, never corrected");
        // A key and its undoing, echoed at once: the line the program shows is the latest state.
        rig.key(b"\x7f");
        rig.key(b"d");
        rig.ack();
        deliver(&mut rig, &ahead);
        assert!(!rig.p.is_showing(), "the program's line is the client's: nothing left to settle");
        assert_eq!(rig.p.next_deadline(), None);
    }

    #[test]
    fn a_key_the_instant_model_cannot_take_ends_its_run() {
        // A composition starts while a run is drawn: the run goes at once.
        let (mut rig, _) = showing(Kind::Claude, "abc", 3);
        rig.key(b"\x7f");
        assert!(rig.p.is_showing());
        rig.seq += 1;
        let c = PredictContext { marked: true, ..ctx(&rig.vt) };
        let vt = &rig.vt;
        rig.p.on_input(rig.seq, "é".as_bytes(), &c, rig.now, |col, row| vt.prediction_char(col, row));
        assert!(!rig.p.is_showing(), "not kept drawn until the settle window without the key");
    }

    #[test]
    fn the_keymap_follows_the_program_named_and_goes_with_it() {
        let mut p = Predictor::new();
        p.attach(true);
        p.set_title("✳ Port the gemini client");
        assert!(p.is_agent(), "an agent's name");
        assert_eq!(p.app(), "", "a task in an agent's title is not the program's name");
        p.set_title("Gemini CLI (regina)");
        assert_eq!(p.app(), "gemini");
        p.set_title("◇  Ready (regina)");
        assert_eq!(p.app(), "gemini", "Gemini CLI's dynamic title names no program");
        p.set_title("opencode");
        assert_eq!(p.app(), "", "another agent: not Gemini CLI's keymap");
        p.set_title("Gemini CLI (regina)");
        p.on_passive_input(1, b"\x1b[I");
        p.on_pty_state(FLAG_ECHO | FLAG_ICANON, 1, Instant::now());
        assert_eq!(p.app(), "", "a line-mode PTY: the agent is gone, and its keymap with it");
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
        assert_eq!(agent_key(b"\x1b[1;5D"), AgentKey::Edit(Op::WordLeft), "Ctrl+Left");
        assert_eq!(agent_key(b"\x1b[1;3C"), AgentKey::Edit(Op::WordRight), "Alt+Right");
        assert_eq!(agent_key(b"\x1b[98;3u"), AgentKey::Edit(Op::WordLeft), "Alt+B");
        assert_eq!(agent_key(b"\x1b[127;3u"), AgentKey::Edit(Op::KillWordLeft), "Alt+Backspace");
        assert_eq!(agent_key(b"\x1b[100;3u"), AgentKey::Edit(Op::KillWordRight), "Alt+D");
        assert_eq!(agent_key(b"\x1b[1;2D"), AgentKey::Other, "Shift+Left selects");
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
        // The program drew nothing (it lags): the longer window.
        let window = AGENT_SETTLE * BEHIND_SETTLES;
        assert_eq!(rig.p.next_deadline(), Some(rig.now + window));
        assert!(!rig.p.expire(rig.now + window - Duration::from_millis(1)));
        assert!(rig.p.expire(rig.now + window));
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

    #[test]
    fn a_run_begun_on_a_wrapped_row_goes_on_at_the_inputs_edge() {
        // The program shows a line it wrapped at words over two rows (typed before, or pasted):
        // a run begun at the caret, at the end of its second row, reaches the row's end. The next
        // row begins where the program begins it (the input's edge), not under the caret.
        let (mut rig, _) = started(Kind::Claude, PredictionMode::Agents, true);
        let r = 20u16;
        let a = "fix the parser so that every token keeps its span and run the tests";
        let b = "now and also";
        let paint = |rows: &[String], caret: (usize, usize)| {
            let mut s = String::from("\x1b[?2026h");
            for (i, t) in rows.iter().enumerate() {
                let lead = if i == 0 { "❯ " } else { "  " };
                s.push_str(&format!("\x1b[{};1H\x1b[2K{lead}{t}", r as usize + i));
            }
            s.push_str(&format!("\x1b[{};{}H\x1b[7m \x1b[27m\x1b[?2026l", caret.1, caret.0));
            s
        };
        rig.out(paint(&[a.to_string(), b.to_string()], (3 + b.len(), r as usize + 1)).as_bytes());
        let more = " the whole suite with every single flag turned on and then report back";
        for c in more.chars() {
            rig.key(c.to_string().as_bytes());
            assert_eq!(rig.p.decision(), "drawn at once", "{c:?}");
        }
        // Row r+1 holds what fits; `back` goes on to the next row at the input's edge.
        let second = format!("{b}{}", &more[..more.len() - " back".len()]);
        assert_eq!(rig.shows(r), format!("  {second}"));
        assert_eq!(rig.shows(r + 1), "  back");
        assert_eq!(rig.p.overlay(&ctx(&rig.vt)).unwrap().cursor, (6, r + 1), "the caret after `back`");
        // The program draws the same: confirmed, nothing moves.
        rig.ack();
        rig.out(paint(&[a.to_string(), second.clone(), "back".to_string()], (7, r as usize + 2)).as_bytes());
        assert!(!rig.p.is_showing(), "confirmed ({})", rig.p.last_drop());
        assert_eq!(rig.shows(r + 1), "  back");
    }

    #[test]
    fn the_program_changing_its_line_long_after_typing_is_shown() {
        // A late frame of an older line right after typing keeps the client's line (above); the
        // same frame long after anything was typed or confirmed is the program's own change (another
        // screen deleted text, or the line was sent): its line shows, and typing goes on from it.
        let (mut rig, mut agent) = showing(Kind::Claude, "abc", 3);
        for k in ["d", "e"] {
            rig.key(k.as_bytes());
            agent.key(k.as_bytes());
        }
        rig.ack();
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing(), "confirmed");
        rig.now += AGENT_SETTLE;
        agent.key(b"\x7f");
        agent.key(b"\x7f");
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing(), "nothing drawn over the program's line");
        assert_eq!(rig.shows(agent.row), "❯ abc");
        rig.key(b"x");
        assert!(rig.p.is_showing(), "drawn at once ({})", rig.p.decision());
        assert_eq!(rig.shows(agent.row), "❯ abcx");
    }

    #[test]
    fn a_frame_without_the_prompt_keeps_the_keys_typed_drawn() {
        // The program redraws the screen with its output where the input was (it scrolled its
        // transcript, or moved its box) before it draws the keys: what is typed stays drawn,
        // and its frame of the line confirms it.
        let (mut rig, mut agent) = showing(Kind::Claude, "abc", 3);
        for k in ["d", "e"] {
            rig.key(k.as_bytes());
            agent.key(k.as_bytes());
        }
        let mut other = String::from("\x1b[?2026h\x1b[2J");
        for r in 1..=24 {
            other.push_str(&format!("\x1b[{r};1H  output line {r}"));
        }
        other.push_str("\x1b[24;1H\x1b[?2026l");
        rig.out(other.as_bytes());
        assert!(rig.p.is_showing(), "kept ({})", rig.p.last_drop());
        assert!(rig.shows(agent.row).starts_with("  abcde"), "{:?}", rig.shows(agent.row));
        rig.ack();
        deliver(&mut rig, &agent);
        assert!(!rig.p.is_showing(), "confirmed");
        assert_eq!(rig.shows(agent.row), "❯ abcde");
    }

    #[test]
    fn a_secret_prompt_in_a_frame_ends_the_run_at_once() {
        // Frames that do not show the input keep a run; one that shows a secret prompt ends it:
        // nothing typed is drawn over a password.
        let (mut rig, agent) = showing(Kind::Claude, "abc", 3);
        rig.key(b"d");
        assert!(rig.p.is_showing());
        rig.out(b"\x1b[?2026h\x1b[2J\x1b[21;1HPassword: \x1b[?25h\x1b[?2026l");
        assert!(!rig.p.is_showing(), "dropped");
        assert_eq!(rig.p.last_drop(), "a secret prompt");
        assert_eq!(rig.shows(agent.row), "Password:");
    }

    #[test]
    fn typing_immediately_after_enter_does_not_push_gate_forward_in_a_cascade() {
        // After Enter, a burst of keys typed before the gate opens must not reset the gate's
        // seq/timestamp on every miss — once the original Enter's gate window elapses, the very
        // next key predicts immediately instead of missing the entire word.
        let (mut rig, mut agent) = started(Kind::Claude, PredictionMode::Agents, false);
        rig.key(b"a");
        agent.key(b"a");
        rig.ack();
        deliver(&mut rig, &agent);
        // Submit the line: gate opens after GATE_MIN (or a visible screen reaction).
        rig.key(b"\r");
        rig.ack();
        // Type 'h' 60 ms later (before GATE_MIN): misses, but must NOT push gate.at forward.
        rig.now += Duration::from_millis(60);
        rig.key(b"h");
        assert!(!rig.p.is_showing());
        // Type 'e' 60 ms later (still 120 ms < GATE_MIN): misses, still must NOT push gate.at.
        rig.now += Duration::from_millis(60);
        rig.key(b"e");
        assert!(!rig.p.is_showing());
        // 50 ms later (170 ms >= GATE_MIN since Enter): original gate opens!
        rig.now += Duration::from_millis(50);
        rig.key(b"l");
        assert!(rig.p.is_showing(), "gate opened on time without cascading ({})", rig.p.decision());
    }

    #[test]
    fn claude_nbsp_prompt_wrapping_and_shifting_up_does_not_double_line() {
        // Reproduces Pat's screenshot bug: Claude Code prints `❯\u{a0}` (NBSP), a top and bottom
        // horizontal divider `────`, and indented status lines below. When typing a long prompt
        // that Claude Code wraps at a slightly narrower width (moving `❯\u{a0}` up by 1 row), the
        // predictor must recognize `\u{a0}`, re-anchor to the moved prompt, and adopt the wrapped
        // layout — never leaving a ghost/duplicate line on the old row or overwriting the divider
        // at column 0.
        let mut rig = Rig::new(PredictionMode::Agents, true);
        rig.vt = Vt::new(117, 31);
        rig.finished = (0..31).map(|r| row_of(&rig.vt, r)).collect();
        let divider = "─".repeat(117);
        let paint_claude = |rig: &mut Rig, prompt_row: u16, lines: &[&str], caret: (u16, u16)| {
            let mut s = String::from("\x1b[?2026h\x1b[?1049h\x1b[?1003h\x1b[?25l");
            // Submitted user message in transcript above the divider (also starts with `❯ `).
            s.push_str("\x1b[20;1H\x1b[2K❯\u{a0}pour avoir un truc photorealiste");
            // Clear the prompt region and draw divider, prompt rows, bottom divider, status lines.
            for r in (prompt_row - 2)..=30 {
                s.push_str(&format!("\x1b[{};1H\x1b[2K", r + 1));
            }
            s.push_str(&format!("\x1b[{};1H{divider}", prompt_row));
            for (i, line) in lines.iter().enumerate() {
                let lead = if i == 0 { "❯\u{a0}" } else { "  " };
                s.push_str(&format!("\x1b[{};1H{lead}{line}", prompt_row as usize + 1 + i));
            }
            let bottom_div = prompt_row as usize + lines.len();
            s.push_str(&format!("\x1b[{};1H{divider}", bottom_div + 1));
            s.push_str(&format!("\x1b[{};1H   Fable 5.2 · effort: high", bottom_div + 2));
            s.push_str(&format!("\x1b[{};1H    bypass permissions on · 1 shell", bottom_div + 3));
            // Claude Code draws an inverse caret and parks its hidden cursor there.
            s.push_str(&format!("\x1b[{};{}H\x1b[7m \x1b[27m\x1b[{};{}H\x1b[?2026l", caret.1 + 1, caret.0 + 1, caret.1 + 1, caret.0 + 1));
            rig.out(s.as_bytes());
        };

        // Initial 1-row prompt on row 27 (0-indexed), bottom divider on row 28.
        paint_claude(&mut rig, 27, &[""], (2, 27));
        let first_part = "rajoute loption pour que je puisse pouvoir voir mon joueur de derriere en entier, fait un gars phtorealiste";
        for c in first_part.chars() {
            rig.key(c.to_string().as_bytes());
        }
        rig.ack();
        paint_claude(&mut rig, 27, &[first_part], (2 + first_part.len() as u16, 27));
        assert!(!rig.p.is_showing(), "first part confirmed on row 27");

        // User types " avec": still fits within cols-1 (116), so Fast is still 1 row at row 27,
        // but Claude Code wraps "avec" onto row 27 and shifts `❯\u{a0}` UP to row 26!
        for c in " avec".chars() {
            rig.key(c.to_string().as_bytes());
        }
        rig.ack();
        paint_claude(&mut rig, 26, &[first_part, "avec"], (6, 27));
        assert!(!rig.p.is_showing(), "wrapped prompt at row 26..27 must confirm, not stay stuck on row 27");
        assert_eq!(rig.shows(26), format!("❯\u{a0}{first_part}"));
        assert_eq!(rig.shows(27), "  avec", "no duplicate of first_part on row 27");

        // User continues typing " full ri": predicted on row 27 at col 6, NEVER duplicating row 26
        // and NEVER overwriting the bottom divider on row 28.
        for c in " full ri".chars() {
            rig.key(c.to_string().as_bytes());
        }
        assert!(rig.p.is_showing());
        assert_eq!(rig.shows(26), format!("❯\u{a0}{first_part}"));
        assert_eq!(rig.shows(27), "  avec full ri", "continued on row 27 at indent 2, no double line");
        assert_eq!(rig.shows(28), divider, "bottom divider on row 28 must stay intact");

        // Even if Claude Code lags and repaints while streaming (still showing only `avec`),
        // there must still be no double line and the divider must stay intact.
        paint_claude(&mut rig, 26, &[first_part, "avec"], (6, 27));
        assert_eq!(rig.shows(26), format!("❯\u{a0}{first_part}"));
        assert_eq!(rig.shows(27), "  avec full ri");
        assert_eq!(rig.shows(28), divider);
    }

    #[test]
    fn prompt_shifted_while_streaming_with_parked_cursor_reanchors_without_double_line() {
        // While Claude Code streams/scrolls output, the 1-row prompt moves up by 1 row and the
        // hidden cursor is parked at the bottom row (no inverse cell during a frame). The run must
        // re-anchor to the moved prompt instead of returning Lost and painting a duplicate line on
        // the old row.
        let (mut rig, _agent) = started(Kind::Claude, PredictionMode::Agents, true);
        rig.out(b"\x1b[?2026h\x1b[21;1H\x1b[2K\xe2\x9d\xaf\xc2\xa0\x1b[7m \x1b[27m\x1b[21;3H\x1b[?2026l");
        for c in "hello world".chars() {
            rig.key(c.to_string().as_bytes());
        }
        // Claude Code shifts the prompt up from row 20 (1-indexed 21) to row 19 (1-indexed 20)
        // while streaming, with an earlier `❯` message in the transcript above and cursor parked
        // at row 24.
        rig.out(
            b"\x1b[?2026h\x1b[15;1H\x1b[2K\xe2\x9d\xaf\xc2\xa0older message\x1b[20;1H\x1b[2K\xe2\x9d\xaf\xc2\xa0hello\x1b[21;1H\x1b[2K\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\x1b[24;1H\x1b[?2026l",
        );
        assert_eq!(rig.shows(19), "❯\u{a0}hello world", "overlay re-anchored to row 19");
        assert_eq!(rig.shows(20), "────", "old row 20 not overwritten with a duplicate line");
    }

    #[test]
    fn fast_grown_before_claude_wraps_reanchors_without_footer_interference() {
        // User types past cols-1 before Claude Code echoes (so Fast grows to 2 rows first), and
        // Claude Code then renders the wrapped prompt 1 row higher with an indented status line
        // directly below (no bottom divider). Fast must re-anchor to the new row, keep indent 2,
        // and not slurp the indented status line into a Differs verdict.
        let mut rig = Rig::new(PredictionMode::Agents, true);
        rig.vt = Vt::new(117, 31);
        rig.finished = (0..31).map(|r| row_of(&rig.vt, r)).collect();
        let divider = "─".repeat(117);
        rig.out(
            format!(
                "\x1b[?2026h\x1b[?1049h\x1b[?1003h\x1b[?25l\x1b[27;1H{divider}\x1b[28;1H❯\u{a0}\x1b[7m \x1b[27m\x1b[29;1H   Fable 5.2 · effort: high\x1b[28;3H\x1b[?2026l"
            )
            .as_bytes(),
        );
        let first_part = "rajoute loption pour que je puisse pouvoir voir mon joueur de derriere en entier, fait un gars phtorealiste";
        let full = format!("{first_part} avec full ri");
        for c in full.chars() {
            rig.key(c.to_string().as_bytes());
        }
        // Before Claude Code echoes, Fast's wrapped continuation row must be indented to col 2 (not col 0).
        assert!(rig.shows(28).starts_with("  full ri"), "continuation indented to col 2: {:?}", rig.shows(28));
        // Now Claude Code echoes wrapped at `first_part` / `avec full ri`, shifted up 1 row, with
        // an indented status line directly below.
        rig.ack();
        rig.out(
            format!(
                "\x1b[?2026h\x1b[26;1H\x1b[2K{divider}\x1b[27;1H\x1b[2K❯\u{a0}{first_part}\x1b[28;1H\x1b[2K  avec full ri\x1b[7m \x1b[27m\x1b[29;1H\x1b[2K   Fable 5.2 · effort: high\x1b[28;15H\x1b[?2026l"
            )
            .as_bytes(),
        );
        assert!(!rig.p.is_showing(), "confirmed despite indented status line below");
        assert_eq!(rig.shows(26), format!("❯\u{a0}{first_part}"));
        assert_eq!(rig.shows(27), "  avec full ri");
        assert_eq!(rig.shows(28), "   Fable 5.2 · effort: high");
    }
}
