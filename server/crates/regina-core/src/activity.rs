//! What the program in a terminal (an agent, usually) says it is doing now,
//! what it last finished and what it waits for: the record's `activity`.
//!
//! Only structured signals feed it, never the screen's text:
//!
//! - the window title (OSC 0/2), without the spinner glyphs agents put in
//!   front of it, unless it only names the program or its folder;
//! - the OSC 7501 status message (working, blocked, done);
//! - desktop notifications: kitty's OSC 99 (with its identifier, chunks,
//!   `a=focus` and `o=`), iTerm2's OSC 9 and OSC 777;notify;
//! - ConEmu progress (OSC 9;4) and the tab status line (OSC 21337);
//! - an agent's hooks through `terminal.notify` (`rgn agent notify`).
//!
//! The scanner that already splits the output for the emulator hands over
//! these OSC bodies whole (`regina_vt::scan::AGENT_OSCS`); this module only
//! parses what it is given. Every text is cleaned (no control or bidi
//! characters, one line, capped) and every buffer is bounded. Message
//! bodies are never logged.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Caps, in bytes of UTF-8 (a cut text ends with `…`).
pub const DOING_MAX: usize = 200;
pub const SUMMARY_MAX: usize = 1000;
pub const WAITING_MAX: usize = 300;
pub const TITLE_MAX: usize = 200;
pub const BODY_MAX: usize = 1000;
/// Raw bytes one kitty notification may gather over its chunks.
const KITTY_RAW_MAX: usize = 8192;
/// Kitty notifications being assembled at once (the oldest goes).
const KITTY_PENDING: usize = 4;
const ID_MAX: usize = 64;
/// A shell command that ran this long is worth a notice when it ends.
pub const LONG_COMMAND_MS: u64 = 30_000;

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}

/// A desktop notification the program (or its hook) asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// Kitty's `i=` (or the hook's id): the same id updates, never repeats.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// `osc99`, `osc9`, `osc777` or `hook`.
    pub source: String,
    /// What it is about, from structured signals only: `done` (a hook said
    /// the turn finished), `waiting` (it needs the person: a hook said, or the
    /// program's status was `blocked` when it came), `error` (a hook said, the
    /// status was `error`, or the progress turned to error), `command` (a
    /// shell command ran at least 30 s, OSC 133). Empty: a plain message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// Kitty's `u=`: 0 low (never a desktop notification), 2 critical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<u8>,
    /// A command that ran long (`kind` `command`, OSC 133 C to D): its exit
    /// code when the shell said, and how long it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
    /// Raised notices of this terminal, counting this one: a client shows a
    /// notice when this grows (never for the one it found at connect).
    pub seq: u64,
    pub ms: u64,
    /// Clicking it opens the terminal (kitty `a=-focus` turns that off).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub focus: bool,
    /// Kitty's `o=`: `unfocused` or `invisible` (empty: always).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub when: String,
    /// A hook's finish (`kind` `done`) of a turn nobody started: no one
    /// typed into the terminal since its previous finish. Not told.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unasked: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Default for Notice {
    fn default() -> Notice {
        Notice {
            id: String::new(),
            title: String::new(),
            body: String::new(),
            source: String::new(),
            kind: String::new(),
            urgency: None,
            exit: None,
            secs: None,
            seq: 0,
            ms: 0,
            // Kitty's default action: a click opens the terminal.
            focus: true,
            when: String::new(),
            unasked: false,
        }
    }
}

/// ConEmu progress (OSC 9;4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// `set`, `error`, `indeterminate` or `pause`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
}

/// The record's `activity`: every field is optional and capped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// What it works on now (or last worked on).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing: String,
    /// Where `doing` came from: `hook`, `status`, `tab` or `title`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing_from: String,
    /// What its last turn finished with, in its own words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Why it waits for a person (while its status is `blocked`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub waiting: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Notice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
    /// The last turn (the record's `turn`) that finished with nobody having
    /// typed into the terminal since the previous finish: the program started
    /// it on its own (a monitor's wake, a timer), so its finish is not told.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unasked_turn: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Activity {
    pub fn is_empty(&self) -> bool {
        *self == Activity::default()
    }

    pub fn api(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    fn notices(&self) -> u64 {
        self.notice.as_ref().map_or(0, |n| n.seq)
    }

    /// Raises `n` (its seq and time set here), unless it repeats the current
    /// one: the same id (or no id within 2 s) with the same words only
    /// updates how it is shown. Returns whether anything changed.
    fn raise(&mut self, mut n: Notice, now: u64) -> bool {
        if n.title.is_empty() && n.body.is_empty() && n.kind.is_empty() {
            return false;
        }
        if let Some(cur) = &mut self.notice {
            let same_id = !n.id.is_empty() && cur.id == n.id;
            let repeat = (same_id || (n.id.is_empty() && cur.id.is_empty() && now.saturating_sub(cur.ms) < 2000))
                && cur.title == n.title
                && cur.body == n.body
                && cur.source == n.source
                && cur.kind == n.kind;
            if repeat {
                let before = cur.clone();
                cur.focus = n.focus;
                cur.when = n.when;
                return *cur != before;
            }
        }
        n.seq = self.notices() + 1;
        n.ms = now;
        self.notice = Some(n);
        true
    }
}

/// One kitty notification being assembled.
#[derive(Debug, Clone, Default)]
struct Pending {
    id: String,
    title: Vec<u8>,
    body: Vec<u8>,
    focus: bool,
    when: String,
    urgency: Option<u8>,
}

/// Per-terminal state that is not kept on disk: the candidates `doing` is
/// chosen from, and kitty notifications still arriving.
#[derive(Debug, Default)]
pub struct Tracker {
    kitty: Vec<Pending>,
    from_hook: String,
    from_status: String,
    from_tab: String,
    from_title: String,
    /// When the running command started (OSC 133 C).
    command_since: Option<u64>,
}

impl Tracker {
    /// After a restart: the hook's word stays until a newer one.
    pub fn resume(a: &Activity) -> Tracker {
        let mut t = Tracker::default();
        match a.doing_from.as_str() {
            "hook" => t.from_hook = a.doing.clone(),
            "status" => t.from_status = a.doing.clone(),
            "tab" => t.from_tab = a.doing.clone(),
            "title" => t.from_title = a.doing.clone(),
            _ => {}
        }
        t
    }

    /// Picks `doing`, highest source first. Returns whether it changed.
    fn choose(&self, a: &mut Activity) -> bool {
        let (doing, from) = [(&self.from_hook, "hook"), (&self.from_status, "status"), (&self.from_tab, "tab"), (&self.from_title, "title")]
            .into_iter()
            .find(|(d, _)| !d.is_empty())
            .map(|(d, f)| (d.clone(), f))
            .unwrap_or_default();
        if a.doing == doing && a.doing_from == from {
            return false;
        }
        a.doing = doing;
        a.doing_from = from.into();
        true
    }
}

// ------------------------------------------------------------------ text

/// Characters that change how text reads without showing: bidi controls
/// (they could reorder what a notification shows), zero-width and invisible
/// format characters, Unicode tags (hidden text).
fn bidi(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// One clean line: control and bidi characters become spaces, runs of
/// white space one space, at most `max` bytes (cut at a character, `…`).
pub fn clean(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max + 4));
    let mut space = false;
    for c in text.chars() {
        let c = if c.is_control() || bidi(c) || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c };
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if out.len() + c.len_utf8() > max {
            while out.len() + '…'.len_utf8() > max {
                out.pop();
            }
            out.push('…');
            return out;
        }
        out.push(c);
    }
    out
}

/// The first line of a message that is not empty, cleaned.
pub fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    clean(line.trim_start_matches(['#', '*', '-', '>', ' ']), max)
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A title without what agents draw in front of it (a spinner, a status
/// dot): every leading character that is not a letter, a digit or a quote.
pub fn title_task(title: &str) -> &str {
    title.trim_start_matches(|c: char| !(c.is_alphanumeric() || "\"'([{<#@/~.$`".contains(c))).trim()
}

/// Words that only name a program or say it is busy: no `doing` from them.
fn generic(word: &str, names: &[&str]) -> bool {
    const PROGRAMS: &[&str] = &[
        "claude", "claude code", "codex", "openai codex", "gemini", "gemini cli", "opencode", "aider", "amp", "goose", "cursor",
        "cursor agent", "copilot", "qwen", "qwen code", "crush", "droid", "kiro", "deesh", "deepshell",
    ];
    const BUSY: &[&str] = &["idle", "working", "working…", "working...", "waiting", "ready", "busy", "thinking", "running", "done"];
    let w = word.trim().trim_end_matches(['…', '.']).to_lowercase();
    w.is_empty()
        || PROGRAMS.contains(&w.as_str())
        || BUSY.contains(&w.as_str())
        || BUSY.contains(&word.trim().to_lowercase().as_str())
        || names.iter().any(|n| !n.is_empty() && n.eq_ignore_ascii_case(word.trim()))
}

// ------------------------------------------------------------- signals

/// The title changed (OSC 0/2). `names` are words that only name the
/// terminal (its program, its folder). Returns whether `a` changed.
pub fn on_title(a: &mut Activity, t: &mut Tracker, title: &str, names: &[&str]) -> bool {
    let task = title_task(title);
    let task = if generic(task, names) { String::new() } else { clean(task, DOING_MAX) };
    if task == t.from_title {
        return false;
    }
    t.from_title = task;
    t.choose(a)
}

/// The root status changed (OSC 7501): its message feeds `doing` while
/// working, `waiting` while blocked and `summary` when done.
pub fn on_status(a: &mut Activity, t: &mut Tracker, state: Option<&str>, msg: &str) -> bool {
    let before = a.clone();
    let msg = clean(msg, SUMMARY_MAX);
    let working = state == Some("working");
    let from_status = if working && !msg.is_empty() { clean(&msg, DOING_MAX) } else { String::new() };
    if from_status != t.from_status {
        t.from_status = from_status;
        t.choose(a);
    }
    match state {
        Some("blocked") => {
            if !msg.is_empty() {
                a.waiting = clean(&msg, WAITING_MAX);
            }
        }
        _ => a.waiting.clear(),
    }
    if state == Some("done") && !msg.is_empty() {
        a.summary = msg;
    }
    if !working && !matches!(state, Some("blocked")) {
        // Progress belongs to a turn.
        a.progress = None;
    }
    *a != before
}

/// The program ended: nothing is being done or waited for any more.
pub fn on_exit(a: &mut Activity, t: &mut Tracker) -> bool {
    let before = a.clone();
    t.from_status.clear();
    t.from_tab.clear();
    t.from_title.clear();
    t.kitty.clear();
    t.choose(a);
    a.waiting.clear();
    a.progress = None;
    *a != before
}

/// The kind a notification gets from the program's status when it came.
fn kind_of(state: Option<&str>) -> &'static str {
    match state {
        Some("blocked") => "waiting",
        Some("error") => "error",
        _ => "",
    }
}

/// One OSC body from the scanner (`9;…`, `99;…`, `777;…`, `21337;…`).
/// `state`: the program's status word (a notice while `blocked` says why
/// it waits).
pub fn on_osc(a: &mut Activity, t: &mut Tracker, body: &[u8], state: Option<&str>, now: u64) -> bool {
    let kind = kind_of(state);
    if let Some(rest) = body.strip_prefix(b"99;") {
        return kitty(a, t, rest, kind, now);
    }
    if let Some(rest) = body.strip_prefix(b"777;") {
        let Some(rest) = rest.strip_prefix(b"notify;") else { return false };
        let text = lossy(rest);
        let (title, body) = text.split_once(';').unwrap_or((text.as_str(), ""));
        return notify(a, Notice { title: title.into(), body: body.into(), source: "osc777".into(), kind: kind.into(), ..Notice::default() }, now);
    }
    if let Some(rest) = body.strip_prefix(b"133;") {
        return semantic(a, t, rest, now);
    }
    if let Some(rest) = body.strip_prefix(b"21337;") {
        return tab_status(a, t, rest);
    }
    if let Some(rest) = body.strip_prefix(b"9;") {
        // ConEmu's OSC 9;<n>;… (9;4 is progress); anything else is iTerm2's notification.
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && (digits == rest.len() || rest[digits] == b';') {
            return match rest.strip_prefix(b"4;").or_else(|| (rest == b"4").then_some(&b""[..])) {
                Some(p) => progress(a, p, now),
                None => false,
            };
        }
        return notify(a, Notice { body: lossy(rest), source: "osc9".into(), kind: kind.into(), ..Notice::default() }, now);
    }
    false
}

/// Raises a notice from an OSC (texts cleaned here; `focus` defaults on).
fn notify(a: &mut Activity, mut n: Notice, now: u64) -> bool {
    n.title = clean(&n.title, TITLE_MAX);
    n.body = clean(&n.body, BODY_MAX);
    if n.title.is_empty() && n.body.is_empty() {
        return false;
    }
    let mut changed = false;
    if n.kind == "waiting" && !n.body.is_empty() && a.waiting.is_empty() {
        a.waiting = clean(&n.body, WAITING_MAX);
        changed = true;
    }
    a.raise(n, now) || changed
}

fn progress(a: &mut Activity, p: &[u8], now: u64) -> bool {
    let text = lossy(p);
    let mut parts = text.split(';');
    let st = parts.next().unwrap_or("").trim();
    let pct = parts.next().and_then(|v| v.trim().parse::<u32>().ok()).map(|v| v.min(100) as u8);
    let next = match st {
        "" | "0" => None,
        "1" => Some(Progress { state: "set".into(), percent: Some(pct.unwrap_or(0)) }),
        "2" => Some(Progress { state: "error".into(), percent: pct }),
        "3" => Some(Progress { state: "indeterminate".into(), percent: None }),
        "4" => Some(Progress { state: "pause".into(), percent: pct }),
        _ => return false,
    };
    if a.progress == next {
        return false;
    }
    let failed = next.as_ref().is_some_and(|p| p.state == "error") && a.progress.as_ref().is_none_or(|p| p.state != "error");
    a.progress = next;
    if failed {
        // Turning to error is a failure worth telling; a percentage moving is not.
        a.raise(Notice { source: "progress".into(), kind: "error".into(), ..Notice::default() }, now);
    }
    true
}

/// OSC 21337 `k=v;k=v` (`\` escapes the next character): `detail`, else a
/// `status` that says more than "Working".
fn tab_status(a: &mut Activity, t: &mut Tracker, rest: &[u8]) -> bool {
    let text = lossy(rest);
    let (mut status, mut detail) = (None::<String>, None::<String>);
    let (mut key, mut val, mut in_val, mut esc) = (String::new(), String::new(), false, false);
    let mut take = |k: &str, v: &str| match k {
        "status" => status = Some(v.to_string()),
        "detail" => detail = Some(v.to_string()),
        _ => {}
    };
    for c in text.chars() {
        if esc {
            if in_val { val.push(c) } else { key.push(c) }
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ';' {
            take(&key, &val);
            key.clear();
            val.clear();
            in_val = false;
        } else if c == '=' && !in_val {
            in_val = true;
        } else if in_val {
            val.push(c);
        } else {
            key.push(c);
        }
        if key.len() > 32 || val.len() > 4096 {
            return false;
        }
    }
    if !key.is_empty() || in_val {
        take(&key, &val);
    }
    if status.is_none() && detail.is_none() {
        return false;
    }
    let pick = |s: Option<String>| s.map(|s| clean(&s, DOING_MAX)).filter(|s| !generic(s, &[])).unwrap_or_default();
    let d = pick(detail);
    let next = if d.is_empty() { pick(status) } else { d };
    if next == t.from_tab {
        return false;
    }
    t.from_tab = next;
    t.choose(a)
}

/// OSC 133 (shell integration): C starts a command, D ends it (`D;<exit>`).
/// Only a command of at least [`LONG_COMMAND_MS`] raises a notice.
fn semantic(a: &mut Activity, t: &mut Tracker, rest: &[u8], now: u64) -> bool {
    match rest.first() {
        Some(b'C') => {
            t.command_since = Some(now);
            false
        }
        Some(b'D') => {
            let Some(since) = t.command_since.take() else { return false };
            let ms = now.saturating_sub(since);
            if ms < LONG_COMMAND_MS {
                return false;
            }
            let exit = rest.get(2..).and_then(|r| lossy(r).split(';').next().and_then(|c| c.trim().parse::<i64>().ok()));
            let n = Notice { source: "osc133".into(), kind: "command".into(), exit, secs: Some(ms / 1000), ..Notice::default() };
            a.raise(n, now)
        }
        // A prompt: whatever ran is over (a missed D, a Ctrl+C).
        Some(b'A') => {
            t.command_since = None;
            false
        }
        _ => false,
    }
}

fn kitty_id(v: &str) -> Option<String> {
    (!v.is_empty() && v.len() <= ID_MAX && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(&b))).then(|| v.to_string())
}

/// Kitty's OSC 99 `metadata;payload`: title and body chunks gathered by
/// `i=` until `d=1` (the default), then raised. `p=close`, `p=?`, `p=alive`,
/// icons and buttons change nothing here. Invalid ids are dropped (spec).
fn kitty(a: &mut Activity, t: &mut Tracker, rest: &[u8], kind: &str, now: u64) -> bool {
    let (meta, payload) = match rest.iter().position(|b| *b == b';') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, &b""[..]),
    };
    let meta = lossy(meta);
    let (mut id, mut done, mut p, mut b64) = (String::new(), true, "title".to_string(), false);
    let (mut focus, mut when, mut urgency) = (None::<bool>, String::new(), None::<u8>);
    for kv in meta.split(':') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        match k {
            "i" => id = kitty_id(v).unwrap_or_default(),
            "d" => done = v != "0",
            "p" => p = v.to_string(),
            "e" => b64 = v == "1",
            "a" => {
                for act in v.split(',') {
                    match act {
                        "focus" => focus = Some(true),
                        "-focus" => focus = Some(false),
                        _ => {}
                    }
                }
            }
            "u" => urgency = v.parse::<u8>().ok().filter(|u| *u <= 2),
            "o" if v == "unfocused" || v == "invisible" => when = v.to_string(),
            "o" => when.clear(),
            _ => {}
        }
    }
    if p != "title" && p != "body" {
        return false;
    }
    let data: Vec<u8> = if b64 {
        use base64::Engine;
        let trimmed: Vec<u8> = payload.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
        let engine = base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent));
        match engine.decode(&trimmed) {
            Ok(d) => d,
            Err(_) => return false,
        }
    } else {
        payload.to_vec()
    };
    let slot = match t.kitty.iter().position(|k| k.id == id) {
        Some(i) => i,
        None => {
            if t.kitty.len() >= KITTY_PENDING {
                t.kitty.remove(0);
            }
            t.kitty.push(Pending { id: id.clone(), focus: true, ..Pending::default() });
            t.kitty.len() - 1
        }
    };
    {
        let k = &mut t.kitty[slot];
        let used = k.title.len() + k.body.len();
        let room = KITTY_RAW_MAX.saturating_sub(used);
        let part = &data[..data.len().min(room)];
        if p == "title" { k.title.extend_from_slice(part) } else { k.body.extend_from_slice(part) }
        if let Some(f) = focus {
            k.focus = f;
        }
        if !when.is_empty() {
            k.when = when;
        }
        if urgency.is_some() {
            k.urgency = urgency;
        }
    }
    if !done {
        return false;
    }
    let k = t.kitty.remove(slot);
    let (mut title, mut body) = (lossy(&k.title), lossy(&k.body));
    // A later chunk set for the same id (Claude Code sends `d=1:a=focus;` with
    // nothing after its title and body) keeps the words it already had.
    if let Some(cur) = a.notice.as_ref().filter(|c| !k.id.is_empty() && c.id == k.id && c.source == "osc99") {
        if title.is_empty() {
            title = cur.title.clone();
        }
        if body.is_empty() {
            body = cur.body.clone();
        }
    }
    // The spec: a body without a title is shown as the title. Keep it a body here,
    // the client makes the title from the terminal.
    let n = Notice { id: k.id, title, body, source: "osc99".into(), kind: kind.into(), focus: k.focus, when: k.when, urgency: k.urgency, ..Notice::default() };
    notify(a, n, now)
}

// ---------------------------------------------------------------- hooks

/// What a hook pushes (`terminal.notify`), already parsed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Push {
    /// `done`, `waiting`, `error`, `working` or `info`.
    pub event: String,
    pub title: String,
    pub body: String,
    pub doing: Option<String>,
    pub summary: Option<String>,
    pub id: String,
    /// Update the activity without raising a notice.
    pub quiet: bool,
    /// A `done` of a turn nobody started (see [`Notice::unasked`]).
    pub unasked: bool,
}

/// The status left `working` on `word` and the turn counter is now `turn`.
/// A finish (`done`, `error`; not a pause on `blocked` or `idle`) with
/// `untouched` set (nobody typed into the terminal since the previous
/// finish) is of a turn the program started on its own (a monitor's wake, a
/// timer): it is marked in `unasked_turn`, and `untouched` is set again for
/// the next turn. Returns whether `a` changed.
pub fn on_turn_end(a: &mut Activity, untouched: &mut bool, typed_busy: &mut bool, turn: u64, word: &str) -> bool {
    if !matches!(word, "done" | "error") || !finish(untouched, typed_busy) {
        return false;
    }
    a.unasked_turn = turn;
    true
}

/// A finish: whether nobody typed since the previous one (the turn was the
/// program's own). Input typed while the turn ran (`typed_busy`) may be
/// queued behind it and start the next turn (a prompt sent while the agent
/// was busy, an Enter that raced the finish), so the next finish is the
/// person's as well; otherwise it needs new typing.
pub fn finish(untouched: &mut bool, typed_busy: &mut bool) -> bool {
    std::mem::replace(untouched, !std::mem::take(typed_busy))
}

/// Whether input a person's viewer sent is typing: anything but focus
/// reports (`CSI I`, `CSI O`) and mouse reports (SGR `CSI < … M/m`, urxvt
/// `CSI n;n;n M`, X10 `CSI M` and three bytes). Clicking a notification, or
/// scrolling and clicking in a program that asked for the mouse, does not
/// start a turn.
pub fn typed(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let Some(rest) = bytes[i..].strip_prefix(b"\x1b[") else { return true };
        match rest.first() {
            Some(b'I' | b'O') => i += 3,
            Some(b'M') if rest.len() >= 4 => i += 6,
            Some(b'<' | b'0'..=b'9') => {
                let body = if rest[0] == b'<' { &rest[1..] } else { rest };
                let n = body.iter().take_while(|c| c.is_ascii_digit() || **c == b';').count();
                match body.get(n) {
                    Some(b'M' | b'm') if rest[0] == b'<' && n > 0 => i += 2 + 1 + n + 1,
                    Some(b'M') if rest[0] != b'<' && body[..n].iter().filter(|c| **c == b';').count() == 2 => i += 2 + n + 1,
                    _ => return true,
                }
            }
            _ => return true,
        }
    }
    false
}

pub const EVENTS: &[&str] = &["done", "waiting", "error", "working", "info"];

/// Applies a hook's push. Returns whether `a` changed.
pub fn on_push(a: &mut Activity, t: &mut Tracker, p: &Push, now: u64) -> bool {
    let before = a.clone();
    if let Some(d) = &p.doing {
        t.from_hook = clean(d, DOING_MAX);
        t.choose(a);
    }
    let body = clean(&p.body, BODY_MAX);
    match p.event.as_str() {
        "done" => {
            let s = p.summary.as_deref().map(|s| clean(s, SUMMARY_MAX)).unwrap_or_else(|| clean(&body, SUMMARY_MAX));
            if !s.is_empty() {
                a.summary = s;
            }
            a.waiting.clear();
        }
        "waiting" => {
            if !body.is_empty() {
                a.waiting = clean(&body, WAITING_MAX);
            }
        }
        "working" => a.waiting.clear(),
        "error" if !body.is_empty() => a.summary = clean(&body, SUMMARY_MAX),
        _ => {}
    }
    if p.event != "done"
        && let Some(s) = &p.summary
    {
        a.summary = clean(s, SUMMARY_MAX);
    }
    let kind = match p.event.as_str() {
        k @ ("done" | "waiting" | "error") => k,
        _ => "",
    };
    // A finish, a question or a failure is a notice even without words (the
    // client words it); anything else only when it says something.
    if !p.quiet && (!kind.is_empty() || !p.title.is_empty() || !body.is_empty()) {
        let n = Notice {
            id: kitty_id(&p.id).unwrap_or_default(),
            title: clean(&p.title, TITLE_MAX),
            body,
            source: "hook".into(),
            kind: kind.into(),
            unasked: p.unasked && kind == "done",
            ..Notice::default()
        };
        a.raise(n, now);
    }
    *a != before
}

#[cfg(test)]
mod tests;
