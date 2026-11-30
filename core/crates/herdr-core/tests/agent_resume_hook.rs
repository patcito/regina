//! scripts/agent-resume/agent-resume-hook on its own: what it reports, and when it stays silent.
#![cfg(target_os = "linux")]

use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TOKEN: &str = "test-token-0123456789abcdef";

fn hook() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/agent-resume/agent-resume-hook"))
        .unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hc-agent-hook-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the hook for `agent` as if `argv` started it; returns what it wrote to the terminal.
fn report(name: &str, agent: &str, token: Option<&str>, input: &str, argv: &[&str]) -> String {
    let dir = scratch(name);
    let tty = dir.join("tty");
    std::fs::write(&tty, "").unwrap();
    let cmdline = dir.join("cmdline");
    std::fs::write(&cmdline, argv.iter().flat_map(|a| [a.as_bytes(), b"\0"].concat()).collect::<Vec<u8>>()).unwrap();
    let mut cmd = Command::new(hook());
    cmd.arg(agent)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("AGENT_RESUME_PID", std::process::id().to_string())
        .env("AGENT_RESUME_TTY", &tty)
        .env("AGENT_RESUME_CMDLINE", &cmdline)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(token) = token {
        cmd.env("OSC7577_TOKEN", token);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "a SessionStart hook's output reaches the agent");
    let written = std::fs::read_to_string(&tty).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    written
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut n = 0;
    for c in text.bytes().filter(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("not base64: {text}"),
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    String::from_utf8(out).unwrap()
}

/// Checks the frame and the MAC; returns the argv and cwd it carries.
fn parse(written: &str) -> (Vec<String>, String) {
    let body = written.strip_prefix("\x1b]7577;").and_then(|s| s.strip_suffix("\x1b\\")).expect("one OSC 7577 frame");
    let (signed, mac) = body.rsplit_once(":mac=").unwrap();
    let mut hash = Sha256::new();
    hash.update(signed);
    hash.update(b":");
    hash.update(TOKEN);
    assert_eq!(mac, format!("{:x}", hash.finalize()));
    let field = |key: &str| signed.split(':').find_map(|p| p.strip_prefix(key)).unwrap_or_else(|| panic!("{key}"));
    assert_eq!(field("pid="), std::process::id().to_string());
    let time: u64 = field("time=").parse().unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(now.abs_diff(time) <= 5);
    let argv = field("argv=").split(',').map(decode).collect();
    (argv, decode(field("cwd=")))
}

const START: &str = r#"{"session_id":"0b7c-11e9.x_y","hook_event_name":"UserPromptSubmit"}"#;

#[test]
fn claude_resumes_its_session_with_only_the_flags_it_started_with() {
    let written = report(
        "claude",
        "claude",
        Some(TOKEN),
        START,
        &[
            "/opt/bin/claude",
            "--dangerously-skip-permissions",
            "--resume",
            "older-session",
            "--model",
            "opus",
            "--add-dir",
            "/a",
            "/b",
            "--settings=/s.json",
            "--continue",
            "-d",
            "first prompt",
        ],
    );
    let (argv, cwd) = parse(&written);
    assert_eq!(
        argv,
        [
            "/opt/bin/claude",
            "--dangerously-skip-permissions",
            "--model",
            "opus",
            "--add-dir",
            "/a",
            "/b",
            "--settings=/s.json",
            "--resume",
            "0b7c-11e9.x_y"
        ]
    );
    assert_eq!(cwd, std::env::current_dir().unwrap().to_str().unwrap());
    // Run through an interpreter (npm installs run as node): the program is the bare command.
    let (argv, _) =
        parse(&report("node", "claude", Some(TOKEN), START, &["node", "/lib/claude-code/cli.js", "--model", "x"]));
    assert_eq!(argv, ["claude", "--model", "x", "--resume", "0b7c-11e9.x_y"]);
}

#[test]
fn codex_resumes_with_the_same_permissions_spelled_out() {
    let input = r#"{"session_id":"019a-77","cwd":"/x","hook_event_name":"UserPromptSubmit"}"#;
    let (argv, _) = parse(&report("codex", "codex", Some(TOKEN), input, &["codex", "--full-auto", "-m", "o3", "do x"]));
    assert_eq!(
        argv,
        ["codex", "resume", "--sandbox", "workspace-write", "--ask-for-approval", "on-request", "-m", "o3", "019a-77"]
    );
    let (argv, _) = parse(&report("yolo", "codex", Some(TOKEN), input, &["codex", "resume", "old", "--yolo"]));
    assert_eq!(argv, ["codex", "resume", "--dangerously-bypass-approvals-and-sandbox", "019a-77"]);
}

#[test]
fn an_argument_with_a_newline_keeps_only_the_bare_command() {
    let (argv, _) = parse(&report("newline", "claude", Some(TOKEN), START, &["claude", "--model", "a\nb"]));
    assert_eq!(argv, ["claude", "--resume", "0b7c-11e9.x_y"]);
}

#[test]
fn silent_outside_a_resume_terminal_and_for_sessions_it_cannot_resume() {
    let claude = ["claude", "--model", "opus"];
    assert_eq!(report("no-token", "claude", None, START, &claude), "");
    assert_eq!(report("short-token", "claude", Some("short"), START, &claude), "");
    assert_eq!(report("bad-token", "claude", Some("bad token with spaces 0123456789"), START, &claude), "");
    assert_eq!(report("agent", "vim", Some(TOKEN), START, &claude), "");
    assert_eq!(report("print", "claude", Some(TOKEN), START, &["claude", "-p", "hi"]), "");
    assert_eq!(report("exec", "codex", Some(TOKEN), START, &["codex", "exec", "hi"]), "");
    for input in [
        "",
        "not json",
        r#"{"session_id":""}"#,
        r#"{"session_id":"-rf"}"#,
        r#"{"session_id":"a b"}"#,
        r#"{"session_id":"a;b"}"#,
    ] {
        assert_eq!(report("input", "claude", Some(TOKEN), input, &claude), "", "{input}");
    }
}

#[test]
fn a_session_not_saved_yet_starts_fresh_and_a_saved_one_resumes() {
    let dir = scratch("transcript");
    let saved = dir.join("saved.jsonl");
    std::fs::write(&saved, "{}\n").unwrap();
    let empty = dir.join("empty.jsonl");
    std::fs::write(&empty, "").unwrap();
    let start = |source: &str, transcript: &Path| {
        format!(
            r#"{{"session_id":"s-1","transcript_path":"{}","hook_event_name":"SessionStart","source":"{source}"}}"#,
            transcript.display()
        )
    };
    let missing = dir.join("missing.jsonl");
    let claude = ["claude", "--model", "opus", "first prompt"];
    let argv = |name, agent, input: String, args: &[&str]| parse(&report(name, agent, Some(TOKEN), &input, args)).0;
    assert_eq!(argv("fresh", "claude", start("startup", &missing), &claude), ["claude", "--model", "opus"]);
    assert_eq!(argv("empty", "claude", start("clear", &empty), &claude), ["claude", "--model", "opus"]);
    let resumed = ["claude", "--model", "opus", "--resume", "s-1"];
    assert_eq!(argv("saved", "claude", start("startup", &saved), &claude), resumed);
    assert_eq!(argv("resume", "claude", start("resume", &missing), &claude), resumed);
    assert_eq!(argv("compact", "claude", start("compact", &missing), &claude), resumed);
    let codex = ["codex", "-m", "o3"];
    assert_eq!(argv("codex-fresh", "codex", start("startup", &missing), &codex), ["codex", "-m", "o3"]);
    assert_eq!(argv("codex-saved", "codex", start("startup", &saved), &codex), ["codex", "resume", "-m", "o3", "s-1"]);
    std::fs::remove_dir_all(dir).unwrap();
}
