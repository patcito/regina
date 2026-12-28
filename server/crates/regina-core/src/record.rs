//! A terminal's record: what `terminals.json` keeps (COMPAT S3) and what the
//! API shows (the `Terminal` schema), plus its OSC 7501 status (T8).

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn yes() -> bool {
    true
}
fn exact() -> String {
    "exact".into()
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One status record (the root or a child), as the program reported it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Status {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
}

impl Status {
    /// `ESC ] 7501 ; state=..[:id=..][:kind=..][:progress=N][:app=..][:title=B64][:msg=B64] ESC \`
    pub fn osc(&self, id: &str) -> Vec<u8> {
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut s = format!("\x1b]7501;state={}", self.state);
        if !id.is_empty() {
            s.push_str(&format!(":id={id}"));
        }
        if let Some(k) = &self.kind {
            s.push_str(&format!(":kind={k}"));
        }
        if let Some(p) = self.progress {
            s.push_str(&format!(":progress={p}"));
        }
        if !self.app.is_empty() {
            s.push_str(&format!(":app={}", self.app));
        }
        if !self.title.is_empty() {
            s.push_str(&format!(":title={}", b64.encode(&self.title)));
        }
        if !self.msg.is_empty() {
            s.push_str(&format!(":msg={}", b64.encode(&self.msg)));
        }
        s.push_str("\x1b\\");
        s.into_bytes()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Record {
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub keep: bool,
    #[serde(default)]
    pub restart_after_ms: u64,
    #[serde(default)]
    pub restart_delay_ms: u64,
    #[serde(default)]
    pub program_started_ms: u64,
    pub state: String,
    #[serde(default)]
    pub pid: Option<i64>,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub signal: Option<i64>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub finished_ms: Option<u64>,
    #[serde(default = "exact")]
    pub screen: String,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub status: Option<Status>,
    #[serde(default)]
    pub status_ms: Option<u64>,
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub reported: bool,
    /// Nobody typed into it since its program last finished a turn: the next
    /// finish is of a turn the program started on its own (a monitor's wake,
    /// a timer), marked in `activity.unasked_turn` so clients do not tell it.
    /// False for a new terminal (its first turn is the person's). Not in the API.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untouched: bool,
    /// Someone typed while a turn ran: what they typed may be queued behind
    /// it and start the next turn, so the finish after this one is theirs too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typed_busy: bool,
    /// A hook said a turn started (`working`, Claude Code's UserPromptSubmit)
    /// and no finish came yet: the busy state of a program without a status.
    #[serde(skip)]
    pub hook_busy: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default = "yes")]
    pub notify: bool,
    #[serde(default)]
    pub die_with_parent: bool,
    #[serde(default)]
    pub rm: bool,
    #[serde(default)]
    pub news: u64,
    #[serde(default)]
    pub seen: u64,
    #[serde(default)]
    pub noted: u64,
    #[serde(default)]
    pub seen_ms: Option<u64>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_foreground_argv: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub records: BTreeMap<String, Status>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub told_parent: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub win32_input: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// OSC 7577 state (token and the verified record): kept on disk so a
    /// kept terminal resumes its program after a core restart or a reboot.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::resume::lenient")]
    pub resume: Option<crate::resume::Saved>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_task_turn: Option<u64>,
    /// The holder instance that runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_gap_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<Value>,
    /// Machines this terminal started work on (they may call back).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub afar: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_env: Option<Value>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub printed: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_screen: bool,
    /// What its program says it does, finished or waits for (structured
    /// signals only: titles, OSC 7501 messages, notifications, hooks).
    #[serde(default, skip_serializing_if = "crate::activity::Activity::is_empty")]
    pub activity: crate::activity::Activity,
    /// Its shell's commands, from OSC 133 marks (`terminal.wait {until: "command"}`).
    #[serde(default, skip_serializing_if = "crate::commands::Commands::is_empty")]
    pub commands: crate::commands::Commands,
    /// Fields of other versions, kept as they were.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Record {
    pub fn live(&self) -> bool {
        self.state == "live"
    }

    /// The `Terminal` record of the API.
    pub fn api(&self) -> Value {
        let mut v = json!({
            "address": self.address, "argv": self.argv, "cols": self.cols, "created_ms": self.created_ms,
            "cwd": self.cwd, "die_with_parent": self.die_with_parent, "exit_code": self.exit_code,
            "finished_ms": self.finished_ms, "identity": self.identity, "keep": self.keep, "labels": self.labels,
            "name": self.name, "notify": self.notify, "parent": self.parent, "pid": self.pid, "reason": self.reason,
            "reported": self.reported, "rm": self.rm, "rows": self.rows, "screen": self.screen, "signal": self.signal,
            "state": self.state, "status": self.status, "status_ms": self.status_ms, "template": self.template,
            "title": self.title, "turn": self.turn,
        });
        let o = v.as_object_mut().unwrap();
        if !self.records.is_empty() {
            o.insert("records".into(), json!(self.records));
        }
        for (k, val) in [
            ("first_message", &self.first_message),
            ("foreground", &self.foreground),
            ("login", &self.login),
        ] {
            if let Some(x) = val {
                o.insert(k.into(), x.clone());
            }
        }
        if let Some(s) = &self.submit {
            o.insert("submit".into(), json!(s));
        }
        if let Some(s) = &self.stop {
            o.insert("stop".into(), json!(s));
        }
        if let Some(g) = self.paste_gap_ms {
            o.insert("paste_gap_ms".into(), json!(g));
        }
        if !self.activity.is_empty() {
            o.insert("activity".into(), self.activity.api());
        }
        if let Some(rs) = self.resume_state() {
            o.insert("resume_state".into(), json!(rs));
        }
        self.commands.api_into(o);
        v
    }

    /// Fallback resume command for interactive agents (`kimi`, `opencode`,
    /// `antigravity`/`agy`, `dsh-tui`/`deesh`) inferred from foreground or
    /// launch argv when no OSC 7577 record was reported.
    pub fn detected_agent_resume(&self) -> Option<(Vec<String>, String)> {
        let fg_cwd = self
            .foreground
            .as_ref()
            .and_then(|f| f["cwd"].as_str())
            .filter(|s| !s.is_empty());
        let cwd = fg_cwd
            .or(self.last_cwd.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or(&self.cwd);
        let fg_argv: Option<Vec<String>> = self.foreground.as_ref().and_then(|f| {
            f["argv"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>())
                .filter(|v| !v.is_empty())
        });
        for candidate in [fg_argv.as_deref(), self.last_foreground_argv.as_deref(), Some(self.argv.as_slice())] {
            if let Some(argv) = candidate
                && let Some(res) = crate::resume::detect_agent_resume(argv, cwd)
            {
                return Some(res);
            }
        }
        None
    }

    /// Safe API summary of a kept terminal's resume availability: `"saved"`
    /// when a verified OSC 7577 record or supported interactive agent can be
    /// resumed, `"none"` when a kept terminal has no saved resume, or `None`
    /// for non-kept terminals. Never exposes tokens or raw secrets.
    pub fn resume_state(&self) -> Option<&'static str> {
        if !self.keep {
            return None;
        }
        if self.resume.as_ref().and_then(crate::resume::Saved::command).is_some()
            || self.detected_agent_resume().is_some()
        {
            Some("saved")
        } else {
            Some("none")
        }
    }

    /// The status word (`working`, ...), or None.
    pub fn status_word(&self) -> Option<&str> {
        self.status.as_ref().map(|s| s.state.as_str())
    }

    /// A person typed into it (or asked it by name): the next finish is theirs.
    /// While a turn runs, also the one after (see `typed_busy`).
    pub fn touch(&mut self) {
        self.untouched = false;
        if self.status_word() == Some("working") || (!self.reported && self.hook_busy) {
            self.typed_busy = true;
        }
    }

    /// The `exit` facts of `finished` events and CLOSE reasons.
    pub fn exit_info(&self) -> Value {
        json!({"reason": self.reason, "exit_code": self.exit_code, "signal": self.signal, "finished_ms": self.finished_ms})
    }

    /// Statuses as OSC 7501 for a paint: root first, then children by key.
    pub fn status_oscs(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(s) = &self.status {
            out.extend_from_slice(&s.osc(""));
        }
        for (id, s) in &self.records {
            out.extend_from_slice(&s.osc(id));
        }
        out
    }
}

/// What applying a status report changed.
pub struct StatusChange {
    pub changed: bool,
    /// The turn ended (the root left `working`): the word it ended on.
    pub turn_ended: Option<String>,
}

const MAX_CHILDREN: usize = 255;

/// Applies one OSC 7501 report to the record (T8).
pub fn apply_status(rec: &mut Record, r: &regina_vt::StatusReport, now: u64) -> StatusChange {
    let was_working = rec.status_word() == Some("working");
    rec.reported = true;
    let mut change = StatusChange { changed: true, turn_ended: None };
    if r.state == "clear" {
        if r.id.is_empty() {
            rec.status = None;
            rec.records.clear();
        } else {
            let prefix = format!("{}/", r.id);
            rec.records.retain(|k, _| k != &r.id && !k.starts_with(&prefix));
        }
    } else {
        let st = Status {
            state: r.state.to_string(),
            kind: if r.state == "blocked" { r.kind.map(String::from) } else { None },
            progress: if r.state == "working" || r.state == "blocked" { r.progress } else { None },
            app: r.app.clone(),
            title: r.title.clone(),
            msg: r.message.clone(),
        };
        if r.id.is_empty() {
            change.changed = rec.status.as_ref() != Some(&st) || !change.changed;
            rec.status = Some(st);
        } else {
            if !rec.records.contains_key(&r.id) && rec.records.len() >= MAX_CHILDREN {
                let smallest = rec.records.keys().next().cloned();
                if let Some(k) = smallest {
                    rec.records.remove(&k);
                }
            }
            rec.records.insert(r.id.clone(), st);
        }
    }
    rec.status_ms = Some(now);
    let now_working = rec.status_word() == Some("working");
    if was_working && !now_working {
        rec.turn += 1;
        change.turn_ended = Some(rec.status_word().unwrap_or("clear").to_string());
    }
    change.changed = true;
    change
}

/// The program ended: a root still `working` ends its turn.
pub fn end_turn_on_exit(rec: &mut Record) -> Option<String> {
    if rec.status_word() == Some("working") {
        rec.turn += 1;
        return Some("exit".into());
    }
    None
}

/// `terminals.json` (S3).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RegistryFile {
    #[serde(default = "one")]
    pub next_id: u64,
    #[serde(default)]
    pub holder: Option<String>,
    #[serde(default)]
    pub terminals: BTreeMap<String, Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafts: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn one() -> u64 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_legacy_fixture() {
        let text = include_str!("../../../../docs/rewrite/fixtures/state/terminals.json");
        let reg: RegistryFile = serde_json::from_str(text).unwrap();
        assert!(reg.next_id >= 2);
        let r = reg.terminals.values().next().unwrap();
        assert_eq!(r.state, "finished");
        assert_eq!(r.exit_code, Some(7));
        let api = r.api();
        assert_eq!(api["name"], "old");
        // Round trip keeps fields we do not model.
        let back: RegistryFile = serde_json::from_str(&serde_json::to_string(&reg).unwrap()).unwrap();
        assert_eq!(back.terminals.len(), reg.terminals.len());
    }

    #[test]
    fn status_osc_and_turns() {
        let mut rec = Record { state: "live".into(), ..Default::default() };
        let rep = |state: &'static str, id: &str| regina_vt::StatusReport {
            state,
            kind: None,
            progress: None,
            id: id.into(),
            app: String::new(),
            title: "hi".into(),
            message: String::new(),
        };
        apply_status(&mut rec, &rep("working", ""), 1);
        let c = apply_status(&mut rec, &rep("idle", ""), 2);
        assert_eq!(c.turn_ended.as_deref(), Some("idle"));
        assert_eq!(rec.turn, 1);
        apply_status(&mut rec, &rep("done", "a"), 3);
        apply_status(&mut rec, &rep("done", "a/b"), 3);
        apply_status(&mut rec, &rep("clear", "a"), 4);
        assert!(rec.records.is_empty());
        assert_eq!(rec.status.as_ref().unwrap().osc(""), b"\x1b]7501;state=idle:title=aGk=\x1b\\");
    }

    /// A person types while the agent runs a turn of its own (a monitor's wake): what they typed
    /// is queued and starts the next turn. Both finishes are told, then the agent's own again not.
    #[test]
    fn typing_during_a_turn_asks_for_the_next_one_too() {
        let mut rec = Record { state: "live".into(), untouched: true, ..Default::default() };
        let rep = |state: &'static str| regina_vt::StatusReport {
            state,
            kind: None,
            progress: None,
            id: String::new(),
            app: String::new(),
            title: String::new(),
            message: String::new(),
        };
        let mut a = crate::activity::Activity::default();
        let mut end = |rec: &mut Record, word: &'static str| {
            let c = apply_status(rec, &rep(word), 1);
            let word = c.turn_ended.unwrap();
            crate::activity::on_turn_end(&mut a, &mut rec.untouched, &mut rec.typed_busy, rec.turn, &word)
        };
        apply_status(&mut rec, &rep("working"), 1);
        rec.touch(); // the prompt, typed while the wake runs
        assert!(!end(&mut rec, "done"), "the running turn: typed for");
        apply_status(&mut rec, &rep("working"), 1);
        assert!(!end(&mut rec, "done"), "the queued prompt's turn is the person's");
        apply_status(&mut rec, &rep("working"), 1);
        assert!(end(&mut rec, "done"), "then a wake of its own again");
        // Typed while idle (or answering a question while blocked): only the next finish.
        rec.touch();
        assert!(!rec.typed_busy);
        apply_status(&mut rec, &rep("working"), 1);
        assert!(!end(&mut rec, "done"));
        apply_status(&mut rec, &rep("working"), 1);
        assert!(end(&mut rec, "done"));
        // Without a status, a hook's `working` (UserPromptSubmit) marks the turn as running.
        let mut hook = Record { state: "live".into(), untouched: true, hook_busy: true, ..Default::default() };
        hook.touch();
        assert!(hook.typed_busy && !hook.untouched);
    }

    #[test]
    fn resume_state_surfaces_missing_and_saved_resume_without_leaking_secrets() {
        let non_kept = Record { state: "live".into(), keep: false, ..Default::default() };
        assert_eq!(non_kept.resume_state(), None);
        assert!(non_kept.api().get("resume_state").is_none());

        let mut kept = Record { state: "live".into(), keep: true, cwd: "/w".into(), argv: vec!["/bin/zsh".into()], ..Default::default() };
        assert_eq!(kept.resume_state(), Some("none"));
        assert_eq!(kept.api()["resume_state"], "none");

        kept.foreground = Some(json!({"name": "kimi", "argv": ["kimi", "--yolo"], "cwd": "/w"}));
        assert_eq!(kept.resume_state(), Some("saved"));
        assert_eq!(kept.api()["resume_state"], "saved");

        let mut hooked = Record { state: "live".into(), keep: true, cwd: "/w".into(), ..Default::default() };
        hooked.resume.get_or_insert_default().set_token("secret-token-1234567890".into());
        assert_eq!(hooked.resume_state(), Some("none"));
        hooked.resume.as_mut().unwrap().set_command(vec!["claude".into(), "--resume".into(), "s1".into()], "/w".into(), 10);
        assert_eq!(hooked.resume_state(), Some("saved"));
        let api = hooked.api();
        assert_eq!(api["resume_state"], "saved");
        assert!(api.get("resume").is_none());
        assert!(!api.to_string().contains("secret-token"));
    }
}
