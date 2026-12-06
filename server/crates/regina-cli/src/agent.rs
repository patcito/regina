//! `rgn agent notify`: an agent's hook tells Regina what its terminal's
//! program does, finished or waits for (`terminal.notify`).
//!
//! Hooks run it with `--from claude` (Claude Code hooks: the event's JSON on
//! stdin) or `--from codex` (Codex's `notify` program: the JSON as the last
//! argument; its hooks: JSON on stdin, like Claude Code's). In that mode it
//! never starts a core, never waits more than two seconds, prints nothing
//! and always exits 0: a hook must not get in an agent's way. Outside a
//! Regina terminal it does nothing.

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::client::Client;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};
use std::time::Duration;

/// The most a hook's JSON may be (a transcript tail can be large).
const STDIN_MAX: u64 = 1 << 20;
/// Text sent per field (the core cuts it much shorter).
const FIELD_MAX: usize = 8 * 1024;
/// The longest a hook waits for its JSON on stdin, and for the core.
const HOOK_WAIT: Duration = Duration::from_secs(2);

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    match rest.first().map(String::as_str) {
        Some("notify") => notify(ctx, &rest[1..]),
        Some(other) => Err(usage(format!("unrecognized subcommand '{other}'"))),
        None => Err(usage("agent needs a subcommand: notify")),
    }
}

fn cut(s: &str) -> String {
    if s.len() <= FIELD_MAX {
        return s.to_string();
    }
    let mut end = FIELD_MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(cut)
}

/// The first line of a prompt that says something.
fn first_line(s: &str) -> Option<String> {
    s.lines().map(str::trim).find(|l| !l.is_empty()).map(cut)
}

/// The `terminal.notify` parameters a hook's JSON stands for (None: nothing
/// to say, such as a subagent stopping or a session starting).
pub fn from_hook(v: &Value) -> Option<Value> {
    // Codex's notify program: {"type": "agent-turn-complete", "last-assistant-message", "input-messages"}.
    if let Some(ty) = v["type"].as_str() {
        return match ty {
            "agent-turn-complete" => {
                let mut p = json!({"event": "done"});
                if let Some(m) = text(&v["last-assistant-message"]) {
                    p["body"] = m.into();
                }
                if let Some(ask) = v["input-messages"].as_array().and_then(|a| a.iter().rev().find_map(|m| m.as_str().and_then(first_line))) {
                    p["doing"] = ask.into();
                }
                Some(p)
            }
            "approval-requested" => {
                let mut p = json!({"event": "waiting", "body": "Approval requested"});
                if let Some(m) = text(&v["message"]).or_else(|| text(&v["command"])) {
                    p["body"] = m.into();
                }
                Some(p)
            }
            _ => None,
        };
    }
    // Claude Code's (and Codex's) hooks: {"hook_event_name": ..., ...}.
    match v["hook_event_name"].as_str()? {
        "Stop" => {
            let mut p = json!({"event": "done"});
            match text(&v["last_assistant_message"]) {
                Some(m) => p["body"] = m.into(),
                None => p["quiet"] = true.into(),
            }
            Some(p)
        }
        "Notification" => {
            let kind = v["notification_type"].as_str().unwrap_or("");
            let msg = text(&v["message"]).unwrap_or_default();
            let lower = msg.to_lowercase();
            // Only a real question is "waiting": a permission prompt or an
            // elicitation dialog. Claude Code also fires `idle_prompt` ("Claude
            // is waiting for your input") after about a minute of idleness when
            // nothing is asked; the Stop hook already told the finish, so that
            // says nothing new.
            if kind == "idle_prompt" {
                return None;
            }
            // Claude Code's other questions are real too: an MCP server's link dialog, a
            // background agent that needs input, a worker's permission (also network access).
            let waiting = matches!(
                kind,
                "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" | "worker_permission_prompt"
            ) || lower.contains("permission");
            if !waiting && lower.contains("waiting for your input") {
                return None;
            }
            let mut p = json!({"event": if waiting { "waiting" } else { "info" }, "body": msg});
            if let Some(t) = text(&v["title"]) {
                p["title"] = t.into();
            }
            Some(p)
        }
        "UserPromptSubmit" => {
            let doing = v["prompt"].as_str().and_then(first_line)?;
            Some(json!({"event": "working", "doing": doing, "quiet": true}))
        }
        _ => None,
    }
}

fn hook_json(from: &str, pos: &[String]) -> Option<Value> {
    // Codex's notify program gets its JSON as the last argument.
    if let Some(v) = pos.last().and_then(|a| serde_json::from_str::<Value>(a).ok()).filter(Value::is_object) {
        return Some(v);
    }
    if from == "codex" && !pos.is_empty() {
        return None;
    }
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    // A hook never waits long: stdin left open without its JSON is given up after the deadline
    // (the reading thread ends with the process).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let ok = std::io::stdin().lock().take(STDIN_MAX).read_to_end(&mut buf).is_ok();
        let _ = tx.send(ok.then_some(buf));
    });
    let buf = rx.recv_timeout(HOOK_WAIT).ok()??;
    serde_json::from_slice::<Value>(&buf).ok().filter(Value::is_object)
}

const OPTS: &[args::Opt] = &[
    ("from", None, Value),
    ("event", None, Value),
    ("title", None, Value),
    ("body", None, Value),
    ("doing", None, Value),
    ("summary", None, Value),
    ("id", None, Value),
    ("terminal", None, Value),
    ("quiet", None, Flag),
];

fn notify(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, OPTS, false)?;
    let from = p.value("from").map(str::to_string);
    if let Some(f) = &from
        && !["claude", "codex", "auto"].contains(&f.as_str())
    {
        return Err(usage(format!("invalid value '{f}' for '--from <AGENT>' [possible values: claude, codex, auto]")));
    }
    let hook = from.is_some();
    let mut params = match &from {
        Some(f) => match hook_json(f, &p.pos).as_ref().and_then(from_hook) {
            Some(v) => v,
            None => return Ok(0),
        },
        None => {
            args_no_extra(&p.pos)?;
            json!({})
        }
    };
    for k in ["event", "title", "body", "doing", "summary", "id"] {
        if let Some(v) = p.value(k) {
            params[k] = cut(v).into();
        }
    }
    if p.has("quiet") {
        params["quiet"] = true.into();
    }
    // The core checks that this process runs inside the terminal REGINA_TERMINAL_ID names
    // (an agent's shared daemon can carry another terminal's environment).
    params["pid"] = std::process::id().into();
    let id = std::env::var("REGINA_TERMINAL_ID").unwrap_or_default();
    let sock = std::env::var("REGINA_TERMINAL_SOCKET").unwrap_or_default();
    match p.value("terminal") {
        Some(t) => params["terminal"] = t.into(),
        None if !id.is_empty() && !sock.is_empty() => params["caller"] = id.into(),
        None if hook => return Ok(0),
        None => return Err(RpcError::new("needs_target", "not inside a Regina terminal").hint("name one with --terminal")),
    }
    let result = if hook || p.value("terminal").is_none() {
        // The terminal's own core, never a new one.
        Client::connect(std::path::Path::new(&sock))
            .map_err(|e| crate::client::unavailable(format!("cannot reach the core: {e}")))
            .and_then(|mut c| {
                let _ = c.stream().set_read_timeout(Some(HOOK_WAIT));
                let _ = c.stream().set_write_timeout(Some(HOOK_WAIT));
                c.call("terminal.notify", params)
            })
    } else {
        ctx.call("terminal.notify", params)
    };
    match result {
        Ok(_) if hook => Ok(0),
        Ok(v) => {
            ctx.print(&v, |_| String::new());
            Ok(0)
        }
        Err(_) if hook => Ok(0),
        Err(e) => Err(e),
    }
}

fn args_no_extra(pos: &[String]) -> RpcResult<()> {
    match pos.first() {
        Some(w) => Err(usage(format!("unexpected argument '{w}' found"))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks() {
        let stop = json!({"session_id": "s", "hook_event_name": "Stop", "stop_hook_active": false,
            "last_assistant_message": "Fixed the typo in README.md.\n\nAll tests pass."});
        assert_eq!(from_hook(&stop).unwrap(), json!({"event": "done", "body": "Fixed the typo in README.md.\n\nAll tests pass."}));
        let quiet = json!({"hook_event_name": "Stop"});
        assert_eq!(from_hook(&quiet).unwrap(), json!({"event": "done", "quiet": true}));
        let n = json!({"hook_event_name": "Notification", "message": "Claude needs your permission to use Bash",
            "title": "Claude Code", "notification_type": "permission_prompt"});
        assert_eq!(from_hook(&n).unwrap(), json!({"event": "waiting", "body": "Claude needs your permission to use Bash", "title": "Claude Code"}));
        let elicit = json!({"hook_event_name": "Notification", "message": "Claude Code needs your input",
            "notification_type": "elicitation_dialog"});
        assert_eq!(from_hook(&elicit).unwrap()["event"], "waiting");
        // Questions whose words do not say "permission": still waiting.
        for (kind, msg) in [
            ("elicitation_url_dialog", "An MCP server needs your input"),
            ("agent_needs_input", "reviewer needs your input"),
            ("worker_permission_prompt", "worker needs network access to example.com"),
        ] {
            let q = json!({"hook_event_name": "Notification", "message": msg, "notification_type": kind});
            assert_eq!(from_hook(&q).unwrap()["event"], "waiting", "{kind}");
        }
        let old_permission = json!({"hook_event_name": "Notification", "message": "Claude needs your permission to use Bash"});
        assert_eq!(from_hook(&old_permission).unwrap()["event"], "waiting");
        let info = json!({"hook_event_name": "Notification", "message": "Compacted", "notification_type": "other"});
        assert_eq!(from_hook(&info).unwrap()["event"], "info");
        let ask = json!({"hook_event_name": "UserPromptSubmit", "prompt": "\n  fix the login bug\nand add a test"});
        assert_eq!(from_hook(&ask).unwrap(), json!({"event": "working", "doing": "fix the login bug", "quiet": true}));
        assert!(from_hook(&json!({"hook_event_name": "SessionStart"})).is_none());
        assert!(from_hook(&json!({"hook_event_name": "SubagentStop"})).is_none());
        assert!(from_hook(&json!({"nothing": 1})).is_none());
    }

    /// Claude Code's idle reminder fires after about a minute without input,
    /// even when nothing is asked (a finished turn, a ghost-text suggestion in
    /// the prompt). It is not a question: no push at all, so no "needs you".
    #[test]
    fn claude_idle_prompt_is_not_a_question() {
        let idle = json!({"hook_event_name": "Notification", "message": "Claude is waiting for your input",
            "title": "Claude Code", "notification_type": "idle_prompt"});
        assert!(from_hook(&idle).is_none());
        // Builds that send no notification_type: the same words say the same thing.
        let untyped = json!({"hook_event_name": "Notification", "message": "Claude is waiting for your input"});
        assert!(from_hook(&untyped).is_none());
        // idle_prompt wins over its words.
        let odd = json!({"hook_event_name": "Notification", "message": "Claude needs your permission", "notification_type": "idle_prompt"});
        assert!(from_hook(&odd).is_none());
    }

    #[test]
    fn codex_notify() {
        let v = json!({"type": "agent-turn-complete", "thread-id": "t", "turn-id": "1", "cwd": "/w",
            "input-messages": ["rename the helper", "\nand update callers"], "last-assistant-message": "Renamed it; tests pass."});
        assert_eq!(from_hook(&v).unwrap(), json!({"event": "done", "body": "Renamed it; tests pass.", "doing": "and update callers"}));
        assert_eq!(from_hook(&json!({"type": "approval-requested"})).unwrap()["event"], "waiting");
        assert!(from_hook(&json!({"type": "other"})).is_none());
    }

    #[test]
    fn fields_are_cut_at_a_character() {
        let long = "é".repeat(FIELD_MAX);
        let c = cut(&long);
        assert!(c.len() <= FIELD_MAX && c.chars().all(|ch| ch == 'é'));
    }
}
