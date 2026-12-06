//! Commands of an interactive shell, from its OSC 133 marks (`A` prompt,
//! `C` a command starts, `D;<exit>` it ended). What `terminal.wait
//! {until: "command"}` and `terminal.command` read (A5, feature
//! `wait_command`). Kept in the record, so a restarted core still knows the
//! command in flight and the last few that ended.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// Ended commands remembered per terminal (waits on an older id fail).
pub const KEEP: usize = 16;
/// Longest command line kept (cut at a character).
const CMDLINE_MAX: usize = 1024;

/// One command the shell ran.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Command {
    /// 1, 2, ... per terminal: the order the shell started them in.
    pub id: u64,
    /// Never written to disk (a command line can hold a secret): after a core
    /// restart it is empty.
    #[serde(default, skip_serializing)]
    pub cmdline: String,
    pub started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    /// `$?` as the shell reported it (a signal is 128 + its number).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// How it ended: `exit` (a D mark), `prompt` (a prompt came back
    /// without a D: no exit code is known) or `not_run` (a line typed by
    /// `terminal.command` that the shell did not start, e.g. a syntax error:
    /// the code is the shell's `$?` then).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub end: String,
}

impl Command {
    pub fn duration_ms(&self) -> Option<u64> {
        self.finished_ms.map(|f| f.saturating_sub(self.started_ms))
    }

    pub fn api(&self) -> Value {
        json!({
            "id": self.id, "cmdline": (!self.cmdline.is_empty()).then_some(&self.cmdline),
            "started_ms": self.started_ms, "finished_ms": self.finished_ms,
            "exit_code": self.exit_code, "duration_ms": self.duration_ms(),
            "end": (!self.end.is_empty()).then_some(&self.end),
        })
    }
}

/// A terminal's shell commands.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Commands {
    /// The shell has sent OSC 133 marks since its program started.
    #[serde(default)]
    pub marks: bool,
    /// Commands started so far (the last id given).
    #[serde(default)]
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Command>,
    /// The last [`KEEP`] that ended, oldest first.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub done: VecDeque<Command>,
    /// The id `terminal.command` gave the line it typed, until the shell
    /// answers it: a C mark (it started), a D with nothing running (the
    /// shell did not start it: a syntax error, a comment) or a prompt. While
    /// set, the line may still sit at a continuation prompt (`PS2`), so no
    /// other line is typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<u64>,
}

/// What a mark changed (for events).
#[derive(Debug, PartialEq)]
pub enum Change {
    None,
    /// Marks seen for the first time (nothing else).
    Marks,
    Started(Command),
    Finished(Command),
}

impl Commands {
    pub fn is_empty(&self) -> bool {
        *self == Commands::default()
    }

    /// A new program in the terminal (start, restart): its shell has not
    /// shown marks yet. The ids go on rising.
    pub fn reset(&mut self) {
        self.marks = false;
        self.running = None;
        self.typed = None;
    }

    pub fn find(&self, id: u64) -> Option<&Command> {
        self.done.iter().rev().find(|c| c.id == id)
    }

    /// The id a wait without one means: the command in flight, else the next.
    pub fn current(&self) -> u64 {
        self.running.as_ref().map_or(self.count + 1, |c| c.id)
    }

    fn finish(&mut self, mut c: Command, exit: Option<i64>, end: &str, now: u64) -> Change {
        c.finished_ms = Some(now.max(c.started_ms));
        c.exit_code = exit;
        c.end = end.into();
        self.done.push_back(c.clone());
        while self.done.len() > KEEP {
            self.done.pop_front();
        }
        Change::Finished(c)
    }

    /// One OSC 133 body after `133;`. Returns what changed.
    pub fn on_mark(&mut self, rest: &[u8], now: u64) -> Change {
        let first = !self.marks;
        self.marks = true;
        let change = match rest.first() {
            // A prompt: whatever ran is over (a missed D, a Ctrl+C some shells do not report).
            Some(b'A') => {
                // A prompt (also a repaint) after a typed line: no longer waiting on it.
                self.typed = None;
                match self.running.take() {
                    Some(c) => self.finish(c, None, "prompt", now),
                    None => Change::None,
                }
            }
            Some(b'C') => {
                // A command still in flight ended unseen: it goes to `done` (a wait finds it there).
                if let Some(c) = self.running.take() {
                    self.finish(c, None, "prompt", now);
                }
                self.typed = None;
                self.count += 1;
                let c = Command { id: self.count, cmdline: cmdline(rest.get(1..).unwrap_or_default()), started_ms: now, ..Command::default() };
                self.running = Some(c.clone());
                Change::Started(c)
            }
            // `D` alone or `D;<exit>[;…]`. A D with nothing running (the first prompt) is nothing,
            // unless a typed line waits for an answer: the shell gave the prompt back without
            // starting it (a syntax error, a comment), so a wait on its id ends instead of
            // catching the next command.
            Some(b'D') => {
                let exit = rest.get(2..).and_then(|r| String::from_utf8_lossy(r).split(';').next().and_then(|x| x.trim().parse::<i64>().ok()));
                match (self.running.take(), self.typed.take()) {
                    (Some(c), _) => self.finish(c, exit, "exit", now),
                    (None, Some(id)) if id == self.count + 1 => {
                        self.count = id;
                        let c = Command { id, started_ms: now, ..Command::default() };
                        self.finish(c, exit, "not_run", now)
                    }
                    (None, _) => Change::None,
                }
            }
            _ => Change::None,
        };
        if change == Change::None && first { Change::Marks } else { change }
    }

    /// The record's `shell_marks`, `running_command` and `last_command` fields (A5).
    pub fn api_into(&self, o: &mut serde_json::Map<String, Value>) {
        if self.marks {
            o.insert("shell_marks".into(), true.into());
        }
        if let Some(c) = &self.running {
            o.insert("running_command".into(), c.api());
        }
        if let Some(c) = self.done.back() {
            o.insert("last_command".into(), c.api());
        }
    }
}

/// `;cmdline=<text>` or `;cmdline_url=<percent-encoded>` among a C mark's
/// `;key=value` options; cleaned and cut.
fn cmdline(opts: &[u8]) -> String {
    let text = String::from_utf8_lossy(opts);
    for kv in text.split(';') {
        if let Some(v) = kv.strip_prefix("cmdline_url=") {
            return crate::activity::clean(&percent_decode(v), CMDLINE_MAX);
        }
        if let Some(v) = kv.strip_prefix("cmdline=") {
            return crate::activity::clean(v, CMDLINE_MAX);
        }
    }
    String::new()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|c| (*c as char).to_digit(16)), b.get(i + 2).and_then(|c| (*c as char).to_digit(16)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_starts_and_ends_with_its_code() {
        let mut c = Commands::default();
        assert_eq!(c.on_mark(b"A", 1), Change::Marks);
        assert!(c.marks);
        assert_eq!(c.current(), 1);
        assert!(matches!(c.on_mark(b"C;cmdline_url=make%20test", 10), Change::Started(_)));
        assert_eq!(c.current(), 1);
        assert_eq!(c.running.as_ref().unwrap().cmdline, "make test");
        let Change::Finished(f) = c.on_mark(b"D;2", 250) else { panic!() };
        assert_eq!((f.id, f.exit_code, f.duration_ms(), f.end.as_str()), (1, Some(2), Some(240), "exit"));
        assert_eq!(c.current(), 2);
        assert_eq!(c.find(1).unwrap().exit_code, Some(2));
        // The D every prompt sends with nothing running changes nothing.
        assert_eq!(c.on_mark(b"D;0", 300), Change::None);
        assert_eq!(c.done.len(), 1);
    }

    #[test]
    fn a_prompt_without_d_ends_it_without_a_code() {
        let mut c = Commands::default();
        c.on_mark(b"C", 1);
        let Change::Finished(f) = c.on_mark(b"A", 5) else { panic!() };
        assert_eq!((f.exit_code, f.end.as_str()), (None, "prompt"));
        // Two Cs in a row: the first ended unseen.
        c.on_mark(b"C", 6);
        c.on_mark(b"C", 7);
        assert_eq!(c.find(2).unwrap().end, "prompt");
        assert_eq!(c.running.as_ref().unwrap().id, 3);
    }

    #[test]
    fn only_the_last_ones_are_kept_and_ids_survive_a_new_shell() {
        let mut c = Commands::default();
        for i in 0..(KEEP as u64 + 5) {
            c.on_mark(b"C", i);
            c.on_mark(b"D;0", i);
        }
        assert_eq!(c.done.len(), KEEP);
        assert!(c.find(1).is_none());
        assert!(c.find(KEEP as u64 + 5).is_some());
        c.on_mark(b"C", 100);
        c.reset();
        assert!(!c.marks && c.running.is_none());
        assert_eq!(c.current(), KEEP as u64 + 7);
    }

    #[test]
    fn a_typed_line_the_shell_did_not_start_ends_as_not_run() {
        let mut c = Commands::default();
        c.on_mark(b"D;0", 1);
        c.on_mark(b"A", 1);
        // Typed as id 1; bash answers a syntax error with D;2 and a prompt, no C.
        c.typed = Some(c.count + 1);
        let Change::Finished(f) = c.on_mark(b"D;2", 5) else { panic!() };
        assert_eq!((f.id, f.exit_code, f.end.as_str()), (1, Some(2), "not_run"));
        assert_eq!((c.typed, c.current()), (None, 2));
        // Typed and started: a C answers it, the id is the one given.
        c.typed = Some(2);
        assert!(matches!(c.on_mark(b"C", 6), Change::Started(_)));
        assert_eq!((c.typed, c.current()), (None, 2));
        // A prompt alone (a repaint) clears it without an entry.
        c.on_mark(b"D;0", 7);
        c.typed = Some(3);
        c.on_mark(b"A", 8);
        assert_eq!((c.typed, c.current(), c.done.len()), (None, 3, 2));
    }

    #[test]
    fn cmdlines_are_cleaned_and_bad_escapes_kept() {
        assert_eq!(cmdline(b";cmdline=ls\x1b[31m -l"), "ls [31m -l");
        assert_eq!(cmdline(b";cmdline_url=a%2"), "a%2");
        assert_eq!(cmdline(b";cmdline_url=%e2%9c%93"), "\u{2713}");
        assert_eq!(cmdline(b";aid=1"), "");
    }
}
