//! Which desktop notifications the app raises, and what they say.
//!
//! Only structured signals decide (the core's status words, its turn counter
//! and the `activity` it read from titles, OSC 7501, OSC 99/9/777, OSC 9;4,
//! OSC 133 and hooks); nothing here reads terminal text. The matrix is in
//! `docs/agent-notify.md`. In short, a notification is one of:
//!
//! - `done`: an agent finished its turn (status working to done, a hook's
//!   Stop, a notice the program sent with a finish), only when someone typed
//!   into the terminal since its previous finish (the core's
//!   `activity.unasked_turn`, a notice's `unasked`): a turn the program
//!   started on its own (a monitor's wake) is the sidebar's only;
//! - `waiting`: it needs the person (status to blocked, a permission or
//!   input notice);
//! - `error`: it failed (status `error`, a hook's error, progress to error);
//! - `command`: a shell command ran 30 s or more (OSC 133), only while the
//!   person is not looking at that terminal;
//! - `urgent`: a notice the program marked critical (kitty `u=2`);
//! - `message`: any other notice the program sent (off by default: noisy).
//!
//! Never for title or progress churn, a working state, a low urgency notice
//! (kitty `u=0`), or the terminal in front of the focused window (unless
//! urgent). A kind the person turned off, or turned off for one agent, is
//! never told (the sidebar still shows it). Floods are bounded: one
//! notification per terminal per [`COOLDOWN_MS`] (a burst collapses into the
//! most important), one at a time at least [`GAP_MS`] apart, at most
//! [`PER_MINUTE`] a minute and [`PER_TERMINAL_MINUTE`] for one terminal (a
//! terminal that was told less goes first, so one noisy program cannot starve
//! another agent's question), a finish told once per turn, a blocked spell
//! once, a notice id once, and the same words of a message, an urgent notice,
//! a failure or a long command once a minute. Titles and bodies are cleaned
//! here too (no control, bidi or invisible format characters, one line,
//! capped): a terminal's title reaches them unfiltered from older cores.

mod budget;

use budget::{global_room, terminal_room};
pub use budget::{PER_MINUTE, PER_TERMINAL_MINUTE};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{Status, Terminal, title_task};

/// The kinds, most important first: a burst of one terminal collapses into the
/// first of these. The person being needed comes first: whatever else the
/// program said (an urgent notice, a failed progress bar) is on its screen.
pub const KINDS: [&str; 6] = ["waiting", "error", "urgent", "done", "command", "message"];
/// The kinds that are on until the person turns them off.
pub const DEFAULT_ON: [&str; 5] = ["urgent", "error", "waiting", "done", "command"];

/// Waits for the words that follow a status change (a hook's summary, the notice).
pub const SETTLE_MS: f64 = 1500.0;
pub const SETTLE_WAITING_MS: f64 = 700.0;
/// One notification per terminal this often; what comes in between merges.
pub const COOLDOWN_MS: f64 = 5000.0;
/// Between any two notifications.
pub const GAP_MS: f64 = 1000.0;
/// Longest title and body a notification gets (bytes of UTF-8, cut at a character).
pub const TITLE_MAX: usize = 200;
pub const BODY_MAX: usize = 1000;
/// A candidate that could not go out for this long is dropped (it is stale).
pub const STALE_MS: f64 = 120_000.0;
const SAME_WORDS_MS: f64 = 60_000.0;
const REMEMBER: usize = 256;

fn rank(kind: &str) -> usize {
    KINDS.iter().position(|k| *k == kind).unwrap_or(KINDS.len())
}

/// What the person chose, and what is in front of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// Kinds that may raise a notification.
    pub kinds: BTreeSet<String>,
    /// `kind|agent` pairs turned off from a notification's toast.
    pub opt_outs: BTreeSet<String>,
    /// The terminal in front of the focused window (`""`: the window is not focused).
    pub focused: String,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs { kinds: DEFAULT_ON.iter().map(|k| k.to_string()).collect(), opt_outs: BTreeSet::new(), focused: String::new() }
    }
}

/// What a notification needs to know about its terminal when it goes out.
#[derive(Clone, Debug)]
pub struct Subject {
    pub terminal: Terminal,
    /// The session's own name, else its project (workspace), else the program.
    pub name: String,
    pub cwd: String,
    pub host: String,
}

/// One notification to raise.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    /// A stable name for the agent (its program and session): what an opt-out names.
    pub agent: String,
    /// How the toast names it (`Claude Code in regina`).
    pub agent_label: String,
    /// Clicking opens the terminal (kitty `a=-focus` says no).
    pub focus: bool,
}

#[derive(Clone, Debug)]
struct Candidate {
    kind: String,
    since: f64,
    due: f64,
    /// Kitty's `o=`: only while the person is not looking at it.
    when: String,
}

#[derive(Debug, Default)]
pub struct Notifier {
    pub prefs: Prefs,
    pending: BTreeMap<String, Candidate>,
    last_for: BTreeMap<String, f64>,
    /// When each of the last minute's notifications went out, and for which terminal.
    sent: VecDeque<(f64, String)>,
    /// The turn whose finish (or failure) was told, per terminal.
    told_turn: BTreeMap<String, u64>,
    /// Told while this blocked spell lasts (cleared when it is not blocked any more).
    told_blocked: BTreeSet<String>,
    told_ids: VecDeque<(String, String)>,
    told_words: VecDeque<(String, String, f64)>,
    /// Notifications that were due but not raised (counted for the log).
    pub dropped: u64,
}

/// A stable name for an agent: its program and its session's name (or project).
pub fn agent_key(t: &Terminal, name: &str) -> String {
    let p = t.shown();
    let prog = if p.key.is_empty() { t.app().display().to_lowercase() } else { p.key };
    // `|` separates the parts of a notification's token and of an opt-out (`kind|agent|label`).
    clean(&format!("{prog}@{}", name.trim().to_lowercase()), TITLE_MAX).replace('|', "/")
}

/// How a person reads it: `Claude Code in regina`, or the name alone.
pub fn agent_label(t: &Terminal, name: &str) -> String {
    let p = t.shown();
    // An agent by its name; any other program by what it calls itself (its title).
    let prog = if t.is_agent() && !p.name.is_empty() { p.name } else { title_task(&t.display_title()).to_string() };
    let label = if prog.is_empty() || prog.eq_ignore_ascii_case(name) { name.to_string() } else { format!("{prog} in {name}") };
    clean(&label, TITLE_MAX).replace('|', "/")
}

/// Characters that change how text reads without showing: bidi controls, zero-width and
/// invisible format characters, Unicode tags.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// One clean line for a notification: control, bidi and invisible characters become spaces,
/// runs of white space one space, at most `max` bytes (cut at a character, `…`).
pub fn clean(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max + 4));
    let mut space = false;
    for c in text.chars() {
        if c.is_control() || c.is_whitespace() || invisible(c) {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if out.len() + c.len_utf8() > max {
            while !out.is_empty() && out.len() + '…'.len_utf8() > max {
                out.pop();
            }
            out.push('…');
            return out;
        }
        out.push(c);
    }
    out
}

/// The settings' words for a kind (`Turn off notifications about …`).
pub fn kind_words(kind: &str) -> &'static str {
    match kind {
        "done" => "finished turns",
        "waiting" => "permission and input requests",
        "error" => "errors",
        "command" => "long commands",
        "urgent" => "urgent messages",
        _ => "messages",
    }
}

fn first<'a>(v: &[&'a str]) -> &'a str {
    v.iter().map(|s| s.trim()).find(|s| !s.is_empty()).unwrap_or("")
}

fn duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// The words of a notification of `kind` about `s`, from its activity.
pub fn words(kind: &str, s: &Subject) -> (String, String) {
    let t = &s.terminal;
    let a = &t.activity;
    let task = t.task();
    let notice = a.notice.clone().unwrap_or_default();
    // `regina finished: Fix README typo`; without a task, who finished where: `Claude Code in regina finished`.
    let who = agent_label(t, &s.name);
    let with = |verb: &str| {
        if task.is_empty() || task.eq_ignore_ascii_case(&s.name) { format!("{who} {verb}") } else { format!("{} {verb}: {task}", s.name) }
    };
    let place = if s.host.is_empty() { s.cwd.clone() } else { format!("{} on {}", s.cwd, s.host) };
    let program_title = |n: &str| {
        let n = n.trim();
        !n.is_empty() && !n.eq_ignore_ascii_case(t.app().display()) && !n.eq_ignore_ascii_case(&t.shown().name)
    };
    match kind {
        "done" => (with("finished"), first(&[&a.summary, &notice.body, &t.status_message, &place]).to_string()),
        "error" => (with("failed"), first(&[&a.summary, &notice.body, &t.status_message, &place]).to_string()),
        "waiting" => (
            format!("{who} needs you"),
            first(&[&a.waiting, &t.status_message, &notice.body, t.blocked_reason(), &task, &place]).to_string(),
        ),
        "command" => {
            let mut head = format!("{}: command finished", s.name);
            if let Some(code) = notice.exit.filter(|c| *c != 0) {
                head = format!("{}: command failed (exit {code})", s.name);
            }
            let ran = notice.secs.map(|v| format!("ran {}", duration(v))).unwrap_or_default();
            let body = if task.is_empty() { ran } else if ran.is_empty() { task.clone() } else { format!("{task} · {ran}") };
            (head, first(&[&body, &place]).to_string())
        }
        _ => {
            let title = if program_title(&notice.title) { format!("{}: {}", s.name, notice.title) } else { s.name.clone() };
            (title, first(&[&notice.body, &notice.title, &task]).to_string())
        }
    }
}

impl Notifier {
    fn add(&mut self, key: &str, kind: &str, when: &str, now: f64) {
        if !self.prefs.kinds.contains(kind) {
            return;
        }
        let settle = match kind {
            "urgent" => 0.0,
            "waiting" | "message" => SETTLE_WAITING_MS,
            _ => SETTLE_MS,
        };
        let c = self.pending.entry(key.to_string()).or_insert_with(|| Candidate { kind: kind.into(), since: now, due: now + settle, when: when.into() });
        if rank(kind) < rank(&c.kind) {
            c.kind = kind.into();
            c.when = when.into();
            c.due = c.due.min(now + settle);
            // A newer, more important event: it is as fresh as it is (never dropped as stale for the old one).
            c.since = now;
        }
    }

    /// A terminal's status changed (`t` as it is now).
    pub fn on_status(&mut self, key: &str, to: Status, t: &Terminal, now: f64) {
        if to != Status::Blocked {
            self.told_blocked.remove(key);
        }
        match to {
            Status::Done => {
                if self.told_turn.get(key).is_some_and(|&n| n >= t.turn) && t.reported {
                    return;
                }
                let kind = if t.state_word == "error" { "error" } else { "done" };
                self.add(key, kind, "", now);
            }
            Status::Blocked => {
                if !self.told_blocked.contains(key) {
                    self.add(key, "waiting", "", now);
                }
            }
            _ => {
                // It went back to work before a finish was told: nothing to tell.
                if self.pending.get(key).is_some_and(|c| c.kind == "done" || c.kind == "waiting") {
                    self.pending.remove(key);
                }
            }
        }
    }

    /// A terminal's newest notice changed (its `seq` grew).
    pub fn on_notice(&mut self, key: &str, t: &Terminal, now: f64) {
        let Some(n) = t.activity.notice.as_ref() else { return };
        if n.urgency == Some(0) {
            return; // Low urgency: the sidebar only.
        }
        if !n.id.is_empty() {
            let id = (key.to_string(), n.id.clone());
            if self.told_ids.contains(&id) {
                return;
            }
        }
        let kind = match n.kind.as_str() {
            _ if n.urgency == Some(2) => "urgent",
            "error" if n.source == "progress" => "error",
            "done" | "error" => {
                // An agent that reports its status is told by its status: a notice only adds words.
                if t.reported || self.told_turn.get(key).is_some_and(|&n| n >= t.turn) && t.turn > 0 {
                    return;
                }
                // A finish of a turn nobody started (a monitor's wake): the sidebar only.
                if n.kind == "done" && n.unasked {
                    return;
                }
                n.kind.as_str()
            }
            "waiting" => {
                // While the status says it waits, this spell is told (or about to be) by the status: the
                // notice only adds words. Otherwise (no blocked status: a hook, a notice) each new one is
                // a new question; the cooldown and the per-terminal share bound a program that repeats it.
                if t.status == Status::Blocked && (self.told_blocked.contains(key) || self.pending.contains_key(key)) {
                    return;
                }
                "waiting"
            }
            "command" => "command",
            _ => "message",
        };
        self.add(key, kind, &n.when, now);
    }

    /// The next notification to raise now, if one is due. `subject` describes
    /// a terminal (None: it is gone). At most one per call.
    pub fn next(&mut self, now: f64, subject: impl Fn(&str) -> Option<Subject>) -> Option<Told> {
        while self.sent.front().is_some_and(|(at, _)| now - at >= 60_000.0) {
            self.sent.pop_front();
        }
        let stale: Vec<String> = self.pending.iter().filter(|(_, c)| now - c.since > STALE_MS).map(|(k, _)| k.clone()).collect();
        for k in stale {
            self.pending.remove(&k);
            self.dropped += 1;
        }
        if self.sent.back().is_some_and(|(at, _)| now - at < GAP_MS) || !global_room(self.sent.len()) {
            return None;
        }
        let told_lately = |k: &str| self.sent.iter().filter(|(_, s)| s == k).count();
        // Fair: the terminal told least in the last minute first, then the most important, then the oldest.
        let ready = self
            .pending
            .iter()
            .filter(|(k, c)| c.due <= now && self.last_for.get(*k).is_none_or(|&at| now - at >= COOLDOWN_MS) && terminal_room(told_lately(k)))
            .min_by(|a, b| {
                told_lately(a.0).cmp(&told_lately(b.0)).then(rank(&a.1.kind).cmp(&rank(&b.1.kind))).then(a.1.since.total_cmp(&b.1.since))
            })
            .map(|(k, c)| (k.clone(), c.clone()))?;
        let (key, c) = ready;
        self.pending.remove(&key);
        let s = subject(&key)?;
        let t = &s.terminal;
        // A finish of a turn nobody started: no one typed into the terminal since its previous
        // finish (the program woke on its own: a monitor, a timer). Checked here, once the core's
        // `activity` has caught up with the status. A failure is told all the same.
        if c.kind == "done" && t.reported && t.turn > 0 && t.activity.unasked_turn == t.turn {
            self.dropped += 1;
            return None;
        }
        // Whatever the person is looking at needs no notification, unless it is urgent and the
        // sender did not ask for "only when not looking" (kitty o=unfocused / o=invisible).
        let looking = self.prefs.focused == key;
        if looking && (c.kind != "urgent" || !c.when.is_empty()) {
            self.dropped += 1;
            return None;
        }
        let agent = agent_key(t, &s.name);
        if self.prefs.opt_outs.contains(&format!("{}|{agent}", c.kind)) {
            self.dropped += 1;
            return None;
        }
        let (title, body) = words(&c.kind, &s);
        let (title, body) = (clean(&title, TITLE_MAX), clean(&body, BODY_MAX));
        // A question and a finish are told once per blocked spell and per turn already: the same
        // permission asked again, or a turn that finished with the same words, is a new one.
        let words_key = (key.clone(), format!("{title}\n{body}"), now);
        if c.kind != "waiting"
            && c.kind != "done"
            && self.told_words.iter().any(|(k, w, at)| *k == words_key.0 && *w == words_key.1 && now - at < SAME_WORDS_MS)
        {
            self.dropped += 1;
            return None;
        }
        remember(&mut self.told_words, words_key);
        if let Some(n) = t.activity.notice.as_ref().filter(|n| !n.id.is_empty()) {
            remember(&mut self.told_ids, (key.clone(), n.id.clone()));
        }
        match c.kind.as_str() {
            "done" | "error" => {
                self.told_turn.insert(key.clone(), t.turn);
            }
            // A blocked spell is told once; a question without a blocked status is not a spell.
            "waiting" if t.status == Status::Blocked => {
                self.told_blocked.insert(key.clone());
            }
            _ => {}
        }
        self.last_for.insert(key.clone(), now);
        self.sent.push_back((now, key.clone()));
        let focus = t.activity.notice.as_ref().is_none_or(|n| n.focus || !matches!(c.kind.as_str(), "urgent" | "message"));
        Some(Told { key, kind: c.kind, title, body, agent, agent_label: agent_label(t, &s.name), focus })
    }

    /// Terminals with something waiting to be told (one candidate each at most).
    pub fn waiting(&self) -> usize {
        self.pending.len()
    }
}

fn remember<T>(q: &mut VecDeque<T>, v: T) {
    if q.len() >= REMEMBER {
        q.pop_front();
    }
    q.push_back(v);
}

#[cfg(test)]
mod tests;
