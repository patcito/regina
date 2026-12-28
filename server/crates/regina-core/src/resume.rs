//! OSC 7577 resume records (COMPAT T8): a program in a kept terminal names
//! the command that resumes it. Authenticated with the per-terminal token.
//! Body: `pid=P:time=T:argv=B64,B64..[:cwd=B64]:mac=<sha256 hex>`.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Digest;

const MAX: usize = 8192;

/// A kept terminal's resume state as `terminals.json` keeps it (the record's
/// `resume`, COMPAT S3): the token its program was given and the last
/// verified record. Saved with the registry, so a core restart (the program
/// keeps running and may report again with the same token) and a reboot (the
/// next core starts the recorded command) both still have it. Never shown in
/// any API reply.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Saved {
    /// `OSC7577_TOKEN` of the running program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The verified record: the command that resumes the program...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// ...and its folder (empty: the terminal's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    /// The process that reported it (the agent): a record whose process
    /// ended while the terminal still runs is forgotten ([`owner_gone`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    /// Fields of the previous server's format (`user`, `root`, `words`,
    /// `launch`, `rearmed`), read once by [`Saved::command`] and dropped at
    /// the next change.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Reads a record's `resume` without ever failing the whole registry: a
/// value of an unexpected shape is dropped (the terminal then just has no
/// resume record), never a reason to set `terminals.json` aside.
pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Saved>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

impl Saved {
    /// The (argv, cwd) to resume, if a record was verified. A registry the
    /// previous server wrote (`rgn migrate`) names it in `words`: the latest
    /// record whose owner no other record is an ancestor of.
    pub fn command(&self) -> Option<(Vec<String>, String)> {
        if let Some(argv) = self.argv.as_ref().filter(|a| !a.is_empty()) {
            return Some((argv.clone(), self.cwd.clone()));
        }
        let words = self.extra.get("words")?.as_object()?;
        let records: Vec<(u64, &Value)> =
            words.values().filter_map(|w| Some((w["offset"].as_u64().unwrap_or(0), w.get("record").filter(|r| r.is_object())?))).collect();
        let outer = |r: &Value| {
            let anc = r["ancestors"].as_array();
            !records.iter().any(|(_, o)| anc.is_some_and(|a| a.contains(&o["owner"])))
        };
        let (_, r) = records.iter().filter(|(_, r)| outer(r)).max_by_key(|(off, _)| *off)?;
        let argv: Vec<String> = r["argv"].as_array()?.iter().map(|x| x.as_str().map(String::from)).collect::<Option<_>>()?;
        if argv.is_empty() {
            return None;
        }
        let cwd = r["reported_cwd"].as_str().or_else(|| r["owner_cwd"].as_str()).unwrap_or("").to_string();
        Some((argv, cwd))
    }

    /// A new program got `token`: what an earlier one reported still stands
    /// until it is used (or replaced by the new program's own record).
    pub fn set_token(&mut self, token: String) {
        let cmd = self.command();
        *self = Saved { token: Some(token), pid: self.pid, ..Saved::default() };
        if let Some((argv, cwd)) = cmd {
            self.argv = Some(argv);
            self.cwd = cwd;
        } else {
            self.pid = None;
        }
    }

    /// A verified record replaces the previous one.
    pub fn set_command(&mut self, argv: Vec<String>, cwd: String, pid: i32) {
        self.extra.clear();
        self.argv = Some(argv);
        self.cwd = cwd;
        self.pid = Some(i64::from(pid));
    }

    /// What [`Saved::used`] compares: the command and who reported it.
    pub fn mark(&self) -> (Option<(Vec<String>, String)>, Option<i64>) {
        (self.command(), self.pid)
    }

    /// The record `mark` named was used: forget it, unless the program it
    /// started already reported its own since (that one stands).
    pub fn used(&mut self, mark: &(Option<(Vec<String>, String)>, Option<i64>)) {
        if self.mark() == *mark {
            self.clear_command();
        }
    }

    /// The record was used (or its program is gone): forget it.
    pub fn clear_command(&mut self) {
        self.extra.clear();
        self.argv = None;
        self.cwd.clear();
        self.pid = None;
    }
}

/// A saved record is a command the next start runs as this user: keep the
/// records of a registry only when no other user could have written it (the
/// file and its folder are ours and not group/world-writable). Returns how
/// many it dropped.
pub fn drop_unless_private(file: &mut crate::record::RegistryFile, path: &std::path::Path) -> usize {
    let private = |p: &std::path::Path| std::fs::metadata(p).is_ok_and(|md| crate::previous::check_owner(&md, p).is_ok());
    if private(path) && path.parent().is_none_or(private) {
        return 0;
    }
    file.terminals.values_mut().filter_map(|r| r.resume.take()).count()
}

/// The (argv, cwd, reporting pid) a valid record names.
pub fn verify(body: &[u8], token: Option<&str>, root: Option<i64>) -> Option<(Vec<String>, String, i32)> {
    let token = token?;
    if body.len() > MAX {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let (before, mac) = text.rsplit_once(":mac=")?;
    let want = regina_proto::direct::hex(&sha2::Sha256::digest(format!("{before}:{token}").as_bytes()));
    if !regina_proto::direct::ct_eq(want.as_bytes(), mac.trim().as_bytes()) {
        return None;
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mut pid, mut time, mut argv, mut cwd) = (None, None, None, String::new());
    for kv in before.split(':') {
        let (k, v) = kv.split_once('=')?;
        match k {
            "pid" => pid = v.parse::<i32>().ok(),
            "time" => time = v.parse::<i64>().ok(),
            "argv" => {
                let words: Option<Vec<String>> =
                    v.split(',').map(|w| b64.decode(w).ok().and_then(|b| String::from_utf8(b).ok())).collect();
                argv = words.filter(|w| !w.is_empty());
            }
            "cwd" => cwd = String::from_utf8(b64.decode(v).ok()?).ok()?,
            _ => {}
        }
    }
    let now = crate::store::now_ms() as i64 / 1000;
    if (now - time?).abs() > 60 {
        return None;
    }
    let pid = pid?;
    if !owned_descendant(pid, root?) {
        return None;
    }
    Some((argv?, cwd, pid))
}

/// How long the reporting process must have been gone, with the terminal
/// still running, before its record is forgotten. A host shutdown ends the
/// agent a moment before its shell and holder: that must not cost the
/// record the next boot resumes from.
pub const OWNER_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// One look at the reporting process (`alive`) while the terminal runs:
/// true once it has been gone for [`OWNER_GRACE`] (the agent exited and the
/// terminal went on: nothing to resume any more). `gone` holds when it was
/// first seen gone.
pub fn owner_gone(gone: &mut Option<std::time::Instant>, alive: bool, now: std::time::Instant) -> bool {
    if alive {
        *gone = None;
        return false;
    }
    let since = *gone.get_or_insert(now);
    now.duration_since(since) >= OWNER_GRACE
}

/// The process is alive, ours, and under the terminal's root process.
pub(crate) fn owned_descendant(pid: i32, root: i64) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(md) = std::fs::metadata(format!("/proc/{pid}")) else { return false };
        use std::os::unix::fs::MetadataExt;
        if md.uid() != unsafe { libc::getuid() } {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat")) else { return false };
            let Some(after) = stat.rsplit_once(')').map(|x| x.1) else { return false };
            let Some(pp) = after.split_whitespace().nth(1).and_then(|x| x.parse::<i32>().ok()) else { return false };
            if pp <= 1 {
                return false;
            }
            p = pp;
        }
        false
    }
    #[cfg(windows)]
    {
        if pid <= 0 || !regina_holder::pipe::same_user(pid as u32) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_pid(p) {
                Some(pp) if pp > 0 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let me = unsafe { libc::getuid() };
        if !crate::platform::parent_and_uid(pid).is_some_and(|(_, uid)| uid == me) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_and_uid(p) {
                Some((pp, _)) if pp > 1 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (pid, root);
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectedAgent {
    Kimi,
    Opencode,
    Antigravity,
    DshTui,
}

fn prog_base(arg: &str) -> &str {
    let base = arg.rsplit(['/', '\\']).next().unwrap_or(arg);
    base.strip_suffix(".exe").unwrap_or(base)
}

fn valid_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

fn match_agent(argv: &[String]) -> Option<(DetectedAgent, String, &[String])> {
    let first = argv.first()?.as_str();
    let base = prog_base(first);
    let keep_prog = |fallback: &str| {
        if first.contains('/') || first.contains('\\') {
            first.to_string()
        } else {
            fallback.to_string()
        }
    };
    match base {
        "kimi" | "kimi-code" => return Some((DetectedAgent::Kimi, keep_prog("kimi"), &argv[1..])),
        "opencode" => return Some((DetectedAgent::Opencode, keep_prog("opencode"), &argv[1..])),
        "agy" | "antigravity" => return Some((DetectedAgent::Antigravity, keep_prog(base), &argv[1..])),
        "dsh-tui" | "deesh" => return Some((DetectedAgent::DshTui, keep_prog(base), &argv[1..])),
        _ => {}
    }
    if matches!(base, "node" | "bun")
        && let Some(script) = argv.get(1)
    {
        let sbase = prog_base(script);
        let stem = sbase
            .strip_suffix(".ts")
            .or_else(|| sbase.strip_suffix(".js"))
            .or_else(|| sbase.strip_suffix(".mjs"))
            .or_else(|| sbase.strip_suffix(".cjs"))
            .unwrap_or(sbase);
        return match stem {
            "dsh-tui" => Some((DetectedAgent::DshTui, "dsh-tui".into(), &argv[2..])),
            "deesh" => Some((DetectedAgent::DshTui, "deesh".into(), &argv[2..])),
            "kimi" | "kimi-code" => Some((DetectedAgent::Kimi, "kimi".into(), &argv[2..])),
            "opencode" => Some((DetectedAgent::Opencode, "opencode".into(), &argv[2..])),
            "agy" | "antigravity" => Some((DetectedAgent::Antigravity, "agy".into(), &argv[2..])),
            _ => None,
        };
    }
    None
}

/// Synthesizes a resume command for interactive agents that do not emit
/// OSC 7577 hooks (`kimi`, `opencode`, `antigravity`/`agy`, `dsh-tui`/`deesh`).
///
/// Only allowlisted flags are copied from the original invocation so a resumed
/// process never gains more permissions than the original run. Non-interactive
/// subcommands and print/prompt invocations return `None`.
pub fn detect_agent_resume(argv: &[String], cwd: &str) -> Option<(Vec<String>, String)> {
    let (agent, program, args) = match_agent(argv)?;
    let mut out = vec![program];
    let mut session_id: Option<String> = None;
    let mut positional = 0usize;
    let mut i = 0usize;
    let mut dsh_resume_subcmd = false;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        match agent {
            DetectedAgent::Kimi => match a {
                "-p" | "--prompt" | "--stdin" | "--file" | "--output-format" | "-h" | "--help" | "-V" | "--version" => return None,
                s if s.starts_with("--prompt=") || s.starts_with("--file=") || s.starts_with("--output-format=") => return None,
                "-y" | "--yolo" | "--auto" | "--plan" => out.push(a.to_string()),
                "-m" | "--model" | "--skills-dir" | "--add-dir" => {
                    if let Some(v) = args.get(i + 1) {
                        out.push(a.to_string());
                        out.push(v.clone());
                        i += 1;
                    }
                }
                s if s.starts_with("--model=") || s.starts_with("--skills-dir=") || s.starts_with("--add-dir=") => {
                    out.push(a.to_string());
                }
                "-S" | "--session" => {
                    if let Some(v) = args.get(i + 1)
                        && !v.starts_with('-')
                    {
                        if valid_session_id(v) {
                            session_id = Some(v.clone());
                        }
                        i += 1;
                    }
                }
                s if s.starts_with("--session=") => {
                    let v = &s["--session=".len()..];
                    if valid_session_id(v) {
                        session_id = Some(v.to_string());
                    }
                }
                // `--agent` / `--agent-file` cannot be combined with `--session`/`--continue`.
                "--agent" | "--agent-file" => {
                    i += 1;
                }
                "-c" | "--continue" => {}
                s if s.starts_with("--agent=") || s.starts_with("--agent-file=") => {}
                s if !s.starts_with('-') => {
                    positional += 1;
                    if positional == 1
                        && matches!(
                            s,
                            "export"
                                | "fork"
                                | "provider"
                                | "session"
                                | "acp"
                                | "web"
                                | "rc"
                                | "remote"
                                | "login"
                                | "doctor"
                                | "vis"
                                | "install-desktop"
                                | "app"
                                | "migrate"
                                | "import-sessions"
                                | "upgrade"
                                | "update"
                                | "help"
                        )
                    {
                        return None;
                    }
                }
                _ => {}
            },
            DetectedAgent::Opencode => match a {
                "--prompt" | "-h" | "--help" | "-v" | "--version" => return None,
                s if s.starts_with("--prompt=") => return None,
                "--standalone" | "--auto" => out.push(a.to_string()),
                "--server" | "-m" | "--model" | "--agent" => {
                    if let Some(v) = args.get(i + 1) {
                        out.push(a.to_string());
                        out.push(v.clone());
                        i += 1;
                    }
                }
                s if s.starts_with("--server=") || s.starts_with("--model=") || s.starts_with("--agent=") => {
                    out.push(a.to_string());
                }
                "-s" | "--session" => {
                    if let Some(v) = args.get(i + 1) {
                        if valid_session_id(v) {
                            session_id = Some(v.clone());
                        }
                        i += 1;
                    }
                }
                s if s.starts_with("--session=") => {
                    let v = &s["--session=".len()..];
                    if valid_session_id(v) {
                        session_id = Some(v.to_string());
                    }
                }
                "-c" | "--continue" => {}
                s if !s.starts_with('-') => {
                    positional += 1;
                    if positional == 1 {
                        if s == "mini" {
                            out.push("mini".into());
                        } else if matches!(
                            s,
                            "upgrade"
                                | "update"
                                | "uninstall"
                                | "acp"
                                | "api"
                                | "debug"
                                | "auth"
                                | "mcp"
                                | "plugin"
                                | "models"
                                | "stats"
                                | "run"
                                | "session"
                                | "service"
                                | "reload"
                                | "pair"
                                | "serve"
                        ) {
                            return None;
                        }
                    }
                }
                _ => {}
            },
            DetectedAgent::Antigravity => match a {
                "-p" | "--print" | "--prompt" | "-i" | "--prompt-interactive" | "--input-format" | "--output-format" | "-h" | "--help" | "-V" | "--version" => {
                    return None;
                }
                s if s.starts_with("--print=")
                    || s.starts_with("--prompt=")
                    || s.starts_with("--prompt-interactive=")
                    || s.starts_with("--input-format=")
                    || s.starts_with("--output-format=") =>
                {
                    return None;
                }
                "--dangerously-skip-permissions" | "--sandbox" | "--remote-agent" | "--remote-control" => {
                    out.push(a.to_string());
                }
                "--add-dir" | "--agent" | "--effort" | "--mode" | "--model" | "--project" | "--settings" => {
                    if let Some(v) = args.get(i + 1) {
                        out.push(a.to_string());
                        out.push(v.clone());
                        i += 1;
                    }
                }
                s if s.starts_with("--add-dir=")
                    || s.starts_with("--agent=")
                    || s.starts_with("--effort=")
                    || s.starts_with("--mode=")
                    || s.starts_with("--model=")
                    || s.starts_with("--project=")
                    || s.starts_with("--settings=") =>
                {
                    out.push(a.to_string());
                }
                "-r" | "--resume" | "--conversation" => {
                    if let Some(v) = args.get(i + 1) {
                        if valid_session_id(v) {
                            session_id = Some(v.clone());
                        }
                        i += 1;
                    }
                }
                s if s.starts_with("--resume=") => {
                    let v = &s["--resume=".len()..];
                    if valid_session_id(v) {
                        session_id = Some(v.to_string());
                    }
                }
                s if s.starts_with("--conversation=") => {
                    let v = &s["--conversation=".len()..];
                    if valid_session_id(v) {
                        session_id = Some(v.to_string());
                    }
                }
                "-c" | "--continue" | "--new-project" => {}
                s if !s.starts_with('-') => {
                    positional += 1;
                    if positional == 1
                        && matches!(
                            s,
                            "acp"
                                | "agent"
                                | "agents"
                                | "changelog"
                                | "conversations"
                                | "help"
                                | "install"
                                | "login"
                                | "logout"
                                | "mcp"
                                | "mic-serve"
                                | "models"
                                | "plugin"
                                | "plugins"
                                | "remote-control"
                                | "update"
                                | "usage"
                        )
                    {
                        return None;
                    }
                }
                _ => {}
            },
            DetectedAgent::DshTui => match a {
                "--list-sessions" | "--json" | "-h" | "--help" | "-v" | "--version" => return None,
                "--mock" | "--no-detach" | "--spawn" => out.push(a.to_string()),
                "--url" | "--token" | "--bin" | "--profile" | "--cwd" | "--workspace" | "--provider" | "--model" | "--dsh-home" | "--patch" => {
                    if let Some(v) = args.get(i + 1) {
                        out.push(a.to_string());
                        out.push(v.clone());
                        i += 1;
                    }
                }
                s if s.starts_with("--url=")
                    || s.starts_with("--token=")
                    || s.starts_with("--bin=")
                    || s.starts_with("--profile=")
                    || s.starts_with("--cwd=")
                    || s.starts_with("--workspace=")
                    || s.starts_with("--provider=")
                    || s.starts_with("--model=")
                    || s.starts_with("--dsh-home=")
                    || s.starts_with("--patch=") =>
                {
                    out.push(a.to_string());
                }
                "--session" => {
                    if let Some(v) = args.get(i + 1) {
                        if valid_session_id(v) {
                            session_id = Some(v.clone());
                        }
                        i += 1;
                    }
                }
                s if s.starts_with("--session=") => {
                    let v = &s["--session=".len()..];
                    if valid_session_id(v) {
                        session_id = Some(v.to_string());
                    }
                }
                "-c" | "--continue" | "--latest" | "--resume" => {}
                s if !s.starts_with('-') => {
                    positional += 1;
                    if positional == 1 {
                        if s == "resume" {
                            dsh_resume_subcmd = true;
                        } else if matches!(s, "sessions" | "ls" | "daemon") {
                            return None;
                        }
                    } else if positional == 2 && dsh_resume_subcmd && valid_session_id(s) {
                        session_id = Some(s.to_string());
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }

    match (agent, session_id) {
        (DetectedAgent::Kimi, Some(sid)) | (DetectedAgent::Opencode, Some(sid)) => {
            out.push("--session".into());
            out.push(sid);
        }
        (DetectedAgent::Antigravity, Some(sid)) => {
            out.push("--resume".into());
            out.push(sid);
        }
        (DetectedAgent::DshTui, Some(sid)) => {
            out.push("--session".into());
            out.push(sid);
            out.push("--resume".into());
        }
        (_, None) => {
            out.push("--continue".into());
        }
    }

    Some((out, cwd.to_string()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_is_checked() {
        let token = "0123456789abcdef0123456789abcdef";
        let me = std::process::id();
        let body = format!("pid={me}:time={}:argv=Y2xhdWRl,LS1yZXN1bWU=", crate::store::now_ms() / 1000);
        let mac = regina_proto::direct::hex(&<sha2::Sha256 as sha2::Digest>::digest(format!("{body}:{token}").as_bytes()));
        let ok = format!("{body}:mac={mac}");
        let r = super::verify(ok.as_bytes(), Some(token), Some(i64::from(me)));
        assert_eq!(r, Some((vec!["claude".into(), "--resume".into()], String::new(), me as i32)));
        assert!(super::verify(ok.as_bytes(), Some("wrong-token"), Some(i64::from(me))).is_none());
        assert!(super::verify(ok.as_bytes(), Some(token), Some(1)).is_none(), "not under the root");
    }

    use super::Saved;
    use crate::record::{Record, RegistryFile};
    use serde_json::json;

    fn reg(resume: serde_json::Value) -> RegistryFile {
        serde_json::from_value(json!({"next_id": 2, "terminals": {"1": {"address": "t1", "state": "live", "keep": true, "resume": resume}}})).unwrap()
    }

    /// The resume record and the token survive the registry round trip a
    /// core restart or a reboot goes through.
    #[test]
    fn saved_survives_the_registry() {
        let mut rec = Record { address: "t1".into(), state: "live".into(), keep: true, ..Default::default() };
        rec.resume.get_or_insert_default().set_token("ab".repeat(16));
        rec.resume.as_mut().unwrap().set_command(vec!["claude".into(), "--resume".into(), "s1".into()], "/w".into(), 42);
        let mut file = RegistryFile::default();
        file.terminals.insert("1".into(), rec);
        let text = serde_json::to_string(&file).unwrap();
        let back: RegistryFile = serde_json::from_str(&text).unwrap();
        let r = back.terminals["1"].resume.clone().unwrap();
        assert_eq!(r.token.as_deref(), Some("abababababababababababababababab"));
        assert_eq!(r.command(), Some((vec!["claude".into(), "--resume".into(), "s1".into()], "/w".into())));
        assert!(back.terminals["1"].api().get("resume").is_none(), "never in an API reply");
        assert!(!back.terminals["1"].api().to_string().contains("abababab"), "the token is never shown");
    }

    /// A new program (the resumed one) gets a new token; the record stands
    /// until it was used, then it is gone.
    #[test]
    fn token_and_command_lifecycle() {
        let mut s = Saved::default();
        s.set_token("t1".into());
        assert_eq!(s.command(), None);
        s.set_command(vec!["codex".into(), "resume".into(), "x".into()], String::new(), 7);
        s.set_token("t2".into());
        assert_eq!(s.token.as_deref(), Some("t2"));
        assert_eq!(s.command(), Some((vec!["codex".into(), "resume".into(), "x".into()], String::new())));
        s.clear_command();
        assert_eq!(s.command(), None);
        assert_eq!(s.token.as_deref(), Some("t2"));
    }

    /// The used record goes, but not one the resumed program reported before
    /// the core got to forget the used one.
    #[test]
    fn only_the_used_record_is_forgotten() {
        let mut s = Saved::default();
        s.set_token("t1".into());
        s.set_command(vec!["claude".into(), "--resume".into(), "a".into()], "/w".into(), 7);
        let mark = s.mark();
        s.set_token("t2".into());
        let mut quiet = s.clone();
        quiet.used(&mark);
        assert_eq!(quiet.command(), None, "used: gone");
        s.set_command(vec!["claude".into(), "--resume".into(), "a".into()], "/w".into(), 9);
        s.used(&mark);
        assert_eq!(s.command().unwrap().0[2], "a", "the new program's own report stays");
        assert_eq!(s.pid, Some(9));
        // The previous server's record is used the same way.
        let mut old = reg(json!({"token": "x", "words": {"1": {"offset": 1, "record": {"owner": 1, "ancestors": [], "argv": ["codex"]}}}})).terminals["1"].resume.clone().unwrap();
        let mark = old.mark();
        old.set_token("y".into());
        old.used(&mark);
        assert_eq!(old.command(), None);
    }

    /// A registry another user could have written never resumes anything.
    #[cfg(unix)]
    #[test]
    fn records_of_a_registry_others_can_write_are_dropped() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-resume-trust-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("terminals.json");
        let set = |path: &std::path::Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        crate::store::write_atomic(&p, b"{}").unwrap();
        let load = || reg(json!({"token": "t", "argv": ["sh"], "pid": 3}));
        set(&d, 0o700);
        let mut f = load();
        assert_eq!(super::drop_unless_private(&mut f, &p), 0);
        assert!(f.terminals["1"].resume.as_ref().unwrap().command().is_some(), "private: kept");
        set(&p, 0o620);
        let mut f = load();
        assert_eq!(super::drop_unless_private(&mut f, &p), 1, "group-writable file");
        assert!(f.terminals["1"].resume.is_none());
        set(&p, 0o600);
        set(&d, 0o777);
        let mut f = load();
        assert_eq!(super::drop_unless_private(&mut f, &p), 1, "world-writable folder");
        assert!(f.terminals["1"].resume.is_none());
        set(&d, 0o700);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The previous server's format (`rgn migrate`): the outermost, latest record.
    #[test]
    fn reads_the_previous_servers_words() {
        let id = |pid: u32| json!({"pid": pid, "start": 1});
        let r = reg(json!({
            "token": "cd".repeat(16), "user": "1000", "root": id(10), "launch": null, "rearmed": false,
            "words": {
                "20": {"time": 1, "offset": 5, "record": {"owner": id(20), "ancestors": [id(10)], "argv": ["claude", "--resume", "s"], "reported_cwd": "/p", "owner_cwd": "/q", "gone_since": null}},
                "30": {"time": 2, "offset": 9, "record": {"owner": id(30), "ancestors": [id(20), id(10)], "argv": ["inner"], "reported_cwd": null, "owner_cwd": "/i", "gone_since": null}},
                "40": {"time": 3, "offset": 12, "record": null}
            }
        }));
        let mut s = r.terminals["1"].resume.clone().unwrap();
        assert_eq!(s.token.as_deref(), Some("cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"));
        assert_eq!(s.command(), Some((vec!["claude".into(), "--resume".into(), "s".into()], "/p".into())));
        // Kept across a new token until used; the old fields go.
        s.set_token("new".into());
        assert!(s.extra.is_empty());
        assert_eq!(s.command().unwrap().0[0], "claude");
    }

    /// A `resume` of any other shape never costs the registry.
    #[test]
    fn odd_shapes_are_dropped_not_fatal() {
        assert!(reg(json!("x")).terminals["1"].resume.is_none());
        assert!(reg(json!({"token": 7})).terminals["1"].resume.is_none());
        assert!(reg(json!(null)).terminals["1"].resume.is_none());
        let r = reg(json!({"words": {"1": {"record": {"argv": [1]}}}}));
        assert_eq!(r.terminals["1"].resume.as_ref().unwrap().command(), None);
    }

    /// An agent that exited while its terminal goes on is forgotten, but only
    /// after the grace: a shutdown that ends it just before the rest keeps it.
    #[test]
    fn a_gone_owner_is_forgotten_after_the_grace() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut gone = None;
        assert!(!super::owner_gone(&mut gone, true, t0));
        assert!(!super::owner_gone(&mut gone, false, t0), "first seen gone");
        assert!(!super::owner_gone(&mut gone, false, t0 + Duration::from_millis(1900)));
        assert!(super::owner_gone(&mut gone, false, t0 + super::OWNER_GRACE));
        let mut gone = None;
        assert!(!super::owner_gone(&mut gone, false, t0));
        assert!(!super::owner_gone(&mut gone, true, t0 + Duration::from_secs(1)), "back (a new report): reset");
        assert!(!super::owner_gone(&mut gone, false, t0 + Duration::from_secs(3)));
        assert!(super::owner_gone(&mut gone, false, t0 + Duration::from_secs(5)));
    }

    #[test]
    fn detects_kimi_opencode_antigravity_and_dsh_tui_resume() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        // kimi: interactive with safe flags, explicit session, and non-interactive rejection.
        assert_eq!(
            super::detect_agent_resume(&s(&["kimi", "--yolo", "--model", "k2", "--agent", "custom"]), "/w"),
            Some((s(&["kimi", "--yolo", "--model", "k2", "--continue"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["/usr/local/bin/kimi", "-S", "sess_123"]), "/w"),
            Some((s(&["/usr/local/bin/kimi", "--session", "sess_123"]), "/w".into()))
        );
        assert_eq!(super::detect_agent_resume(&s(&["kimi", "-p", "hi"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["kimi", "session", "list"]), "/w"), None);

        // opencode: interactive, explicit session, mini mode, and non-interactive rejection.
        assert_eq!(
            super::detect_agent_resume(&s(&["opencode", "--auto", "--server", "http://127.0.0.1:4096"]), "/w"),
            Some((s(&["opencode", "--auto", "--server", "http://127.0.0.1:4096", "--continue"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["opencode", "-s", "oc-9"]), "/w"),
            Some((s(&["opencode", "--session", "oc-9"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["opencode", "mini"]), "/w"),
            Some((s(&["opencode", "mini", "--continue"]), "/w".into()))
        );
        assert_eq!(super::detect_agent_resume(&s(&["opencode", "run", "hello"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["opencode", "--prompt", "hi"]), "/w"), None);

        // antigravity / agy: interactive, explicit conversation/resume id, and non-interactive rejection.
        assert_eq!(
            super::detect_agent_resume(&s(&["agy", "--dangerously-skip-permissions", "--model", "pro"]), "/w"),
            Some((s(&["agy", "--dangerously-skip-permissions", "--model", "pro", "--continue"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["antigravity", "--conversation=conv_42"]), "/w"),
            Some((s(&["antigravity", "--resume", "conv_42"]), "/w".into()))
        );
        assert_eq!(super::detect_agent_resume(&s(&["agy", "-p", "hi"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["agy", "conversations", "list"]), "/w"), None);

        // dsh-tui / deesh: direct binary, node wrapper, resume subcommand, and non-interactive rejection.
        assert_eq!(
            super::detect_agent_resume(&s(&["dsh-tui", "--provider", "deepseek-official", "--model", "r1"]), "/w"),
            Some((s(&["dsh-tui", "--provider", "deepseek-official", "--model", "r1", "--continue"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["node", "/home/u/deepshell/bin/deesh.ts", "resume", "dsh-7"]), "/w"),
            Some((s(&["deesh", "--session", "dsh-7", "--resume"]), "/w".into()))
        );
        assert_eq!(
            super::detect_agent_resume(&s(&["dsh-tui", "--session", "dsh-8", "--resume"]), "/w"),
            Some((s(&["dsh-tui", "--session", "dsh-8", "--resume"]), "/w".into()))
        );
        assert_eq!(super::detect_agent_resume(&s(&["dsh-tui", "sessions"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["deesh", "daemon", "status"]), "/w"), None);

        // Claude, Codex, and shells do not synthesize fallback resume commands (Claude/Codex use hooks).
        assert_eq!(super::detect_agent_resume(&s(&["claude"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["codex"]), "/w"), None);
        assert_eq!(super::detect_agent_resume(&s(&["/bin/zsh"]), "/w"), None);
    }
}
