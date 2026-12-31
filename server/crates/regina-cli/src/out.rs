//! Output shapes the CLI owns: the short terminal row (C1), tables and the
//! one-line notes people read.

use serde_json::{Map, Value, json};

/// The word of a status record (`working`), or None.
pub fn status_word(rec: &Value) -> Option<String> {
    match &rec["status"] {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o.get("state").and_then(Value::as_str).map(String::from),
        _ => None,
    }
}

/// What runs in it: the status app, else argv[0]'s base name (maybe "").
pub fn agent(rec: &Value) -> String {
    if let Some(app) = rec["status"]["app"].as_str().filter(|a| !a.is_empty()) {
        return app.to_string();
    }
    let a0 = rec["argv"][0].as_str().unwrap_or("");
    a0.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

/// The short row of `ls --json` and `run --bg` (C1).
pub fn short_row(rec: &Value) -> Value {
    let mut m = Map::new();
    for k in ["address", "name", "template", "parent", "state", "turn", "exit_code", "signal", "reason", "cwd", "keep", "resume_state"] {
        if let Some(v) = rec.get(k).filter(|v| !v.is_null()) {
            m.insert(k.into(), v.clone());
        }
    }
    if let Some(s) = status_word(rec) {
        m.insert("status".into(), s.into());
    }
    m.insert("agent".into(), agent(rec).into());
    if let Some(w) = rec["labels"]["where"].as_str() {
        m.insert("where".into(), w.into());
    }
    Value::Object(m)
}

/// The STATUS column for people.
pub fn status_cell(rec: &Value) -> String {
    if rec["state"] == "finished" {
        if let Some(c) = rec["exit_code"].as_i64() {
            return format!("exit {c}");
        }
        if let Some(s) = rec["signal"].as_i64() {
            return format!("signal {s}");
        }
        return rec["reason"].as_str().unwrap_or("finished").to_string();
    }
    let base_status = if rec["pid"].is_null() && !rec["reason"].is_null() {
        format!("lost ({})", rec["reason"].as_str().unwrap_or(""))
    } else {
        status_word(rec).unwrap_or_else(|| "running".into())
    };
    if rec["keep"].as_bool() == Some(true) && rec["resume_state"].as_str() == Some("none") {
        format!("{base_status} (no saved resume)")
    } else {
        base_status
    }
}

fn base(p: &str) -> &str {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p)
}

/// The `ls` table.
pub fn table(list: &Value, all: bool) -> String {
    let rows: Vec<&Value> = list["terminals"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let mut lines = vec![[String::new(), String::new(), "AGENT".into(), "WHERE".into(), "STATUS".into()]];
    for r in &rows {
        let addr = r["address"].as_str().unwrap_or("");
        let name = r["name"].as_str().map(|n| format!("{addr} {n}")).unwrap_or_else(|| addr.to_string());
        let marker = if r["state"] == "finished" { "○" } else if status_word(r).as_deref() == Some("working") { "●" } else { "○" };
        let wher = r["labels"]["where"].as_str().map(String::from).unwrap_or_else(|| base(r["cwd"].as_str().unwrap_or("")).to_string());
        lines.push([marker.into(), name, agent(r), wher, status_cell(r)]);
    }
    let width = |i: usize| lines.iter().map(|l| l[i].chars().count()).max().unwrap_or(0);
    let (w1, w2, w3) = (width(1), width(2), width(3));
    let mut out = String::new();
    for l in &lines {
        out.push_str(&format!("{:1} {:w1$}  {:w2$}  {:w3$}  {}\n", l[0], l[1], l[2], l[3], l[4]).replace("  \n", "\n"));
    }
    let hidden = list["hidden_finished"].as_u64().unwrap_or(0);
    if hidden > 0 && !all {
        out.push_str(&format!("{hidden} finished hidden (--all)\n"));
    }
    out
}

/// A terminal record, for people.
pub fn record(r: &Value) -> String {
    let addr = r["address"].as_str().unwrap_or("?");
    let mut s = format!("{addr} {}\n", r["state"].as_str().unwrap_or(""));
    let field = |k: &str| r[k].as_str().map(String::from).unwrap_or_else(|| "-".into());
    s.push_str(&format!("  name: {}\n", field("name")));
    s.push_str(&format!("  parent: {}\n", field("parent")));
    let argv: Vec<&str> = r["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    s.push_str(&format!("  command: {}\n", argv.join(" ")));
    s.push_str(&format!("  cwd: {}\n", field("cwd")));
    if let Some(p) = r["pid"].as_i64() {
        s.push_str(&format!("  pid: {p}\n"));
    }
    if r["keep"].as_bool() == Some(true) {
        let rs = match r["resume_state"].as_str() {
            Some("saved") => "saved",
            _ => "none (no saved resume)",
        };
        s.push_str(&format!("  keep: true\n  resume: {rs}\n"));
    }
    if let Some(st) = status_word(r) {
        s.push_str(&format!("  status: {st} (turn {})\n", r["turn"]));
    }
    if r["state"] == "finished" {
        s.push_str(&format!("  ended: {}\n", status_cell(r)));
    }
    if let Some(l) = r["labels"].as_object().filter(|l| !l.is_empty()) {
        let kv: Vec<String> = l.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect();
        s.push_str(&format!("  labels: {}\n", kv.join(" ")));
    }
    if let Some(v) = r["viewers"].as_array().filter(|v| !v.is_empty()) {
        s.push_str(&format!("  viewers: {}\n", v.len()));
    }
    s
}

/// How a wait ended, in one line (`rgn wait` for people).
pub fn wait_line(w: &Value) -> String {
    let t = w["terminal"].as_str().unwrap_or("?");
    let turn = &w["turn"];
    match w["reason"].as_str().unwrap_or("") {
        "exit" => match (w["exit_code"].as_i64(), w["signal"].as_i64()) {
            (Some(c), _) => format!("{t} exited (exit {c}, turn {turn})"),
            (None, Some(s)) => format!("{t} ended by signal {s} (turn {turn})"),
            _ => format!("{t} ended (turn {turn})"),
        },
        "status" => format!("{t} is {} (turn {turn})", w["status"].as_str().unwrap_or("idle")),
        "command" => {
            let n = &w["command"];
            let secs = w["duration_ms"].as_u64().map(|ms| format!(", {:.1} s", ms as f64 / 1000.0)).unwrap_or_default();
            match w["exit_code"].as_i64() {
                Some(c) if w["end"] == "not_run" => format!("{t}#{n} did not run: the shell gave the prompt back without starting it (exit {c})"),
                Some(c) => format!("{t}#{n} ended (exit {c}{secs})"),
                None => format!("{t}#{n} ended, no exit code (the prompt came back{secs})"),
            }
        }
        "output" => format!("{t} printed what you waited for (turn {turn})"),
        "message" => format!("a message for you from {}", w["from"].as_str().unwrap_or("someone")),
        "timeout" => format!("{t} still {} at the timeout: wait again or read it", w["status"].as_str().unwrap_or("running")),
        "not_started" => format!("{t} has not started its work yet"),
        r => format!("{t}: {r}"),
    }
}

/// `rgn wait --exit-code`: a command's own code (`$?`), else what a waiting
/// `run` would exit with (C2): the program's code, 128+n for a signal, 124 at
/// the timeout; 1 when it ended with no code known.
pub fn wait_exit_code(w: &Value) -> i32 {
    match w["reason"].as_str().unwrap_or("") {
        "command" => w["exit_code"].as_i64().map_or(1, |c| c.clamp(0, 255) as i32),
        _ => run_end(w).1,
    }
}

/// The note after a waiting `run`, and the exit code (C2).
pub fn run_end(w: &Value) -> (Option<String>, i32) {
    let t = w["terminal"].as_str().unwrap_or("?");
    match w["reason"].as_str().unwrap_or("") {
        "exit" => match (w["exit_code"].as_i64(), w["signal"].as_i64()) {
            (Some(0), _) => (None, 0),
            (Some(c), _) => (Some(format!("{t} exited (exit {c})")), c as i32),
            (None, Some(s)) => (Some(format!("{t} ended by signal {s}")), 128 + s as i32),
            _ => (Some(format!("{t} ended without an exit code")), 1),
        },
        "timeout" => (Some(format!("still running as {t}: rgn wait {t}, rgn read {t}")), 124),
        "status" => {
            let st = w["status"].as_str().unwrap_or("idle");
            (Some(format!("{t} is {st}: rgn read {t}, rgn send {t} <text>")), 0)
        }
        "message" => (Some(format!("a message for you from {}: still running as {t}", w["from"].as_str().unwrap_or("someone"))), 0),
        other => (Some(format!("{t}: {other}")), 0),
    }
}

/// The login name of `uid` (passwd), else $USER.
#[cfg(unix)]
pub fn user_name(uid: u32) -> String {
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    if unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) } == 0 && !res.is_null() {
        return unsafe { std::ffi::CStr::from_ptr(pw.pw_name) }.to_string_lossy().into_owned();
    }
    std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default()
}

/// `whoami`'s caller facts: the user and host rgn runs as, and the SSH line
/// (Windows has no uid: null there).
pub fn caller_facts() -> Value {
    #[cfg(unix)]
    let (uid, name) = {
        let uid = unsafe { libc::getuid() };
        (Some(uid), user_name(uid))
    };
    #[cfg(windows)]
    let (uid, name) = (None::<u32>, std::env::var("USERNAME").unwrap_or_default());
    let mut c = json!({"host": regina_core::store::hostname(), "user": {"name": name, "uid": uid}});
    if let Ok(s) = std::env::var("SSH_CONNECTION") {
        c["ssh"] = s.into();
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> Value {
        json!({"address":"t1","argv":["/bin/sh","-c","x"],"cwd":"/a/work","name":"w","state":"live","turn":0,
               "exit_code":null,"signal":null,"reason":null,"template":null,"parent":null,"status":null,"labels":{},"pid":4})
    }

    #[test]
    fn short_rows_match_the_golden_shape() {
        let r = short_row(&rec());
        assert_eq!(r, json!({"address":"t1","agent":"sh","cwd":"/a/work","name":"w","state":"live","turn":0}));
        let mut f = rec();
        f["state"] = "finished".into();
        f["exit_code"] = 5.into();
        f["reason"] = "exited".into();
        f["status"] = json!({"state":"done","app":"claude"});
        f["labels"] = json!({"where":"box"});
        let r = short_row(&f);
        assert_eq!(r["exit_code"], 5);
        assert_eq!(r["status"], "done");
        assert_eq!(r["agent"], "claude");
        assert_eq!(r["where"], "box");
        assert_eq!(status_cell(&f), "exit 5");
    }

    #[test]
    fn run_exit_codes() {
        let w = |reason: &str, code: Value, sig: Value| json!({"terminal":"t1","reason":reason,"exit_code":code,"signal":sig,"turn":0});
        assert_eq!(run_end(&w("exit", json!(0), Value::Null)), (None, 0));
        assert_eq!(run_end(&w("exit", json!(5), Value::Null)).1, 5);
        assert_eq!(run_end(&w("exit", Value::Null, json!(9))), (Some("t1 ended by signal 9".into()), 137));
        assert_eq!(run_end(&w("exit", Value::Null, Value::Null)).1, 1);
        assert_eq!(run_end(&w("timeout", Value::Null, Value::Null)).1, 124);
        assert_eq!(run_end(&w("status", Value::Null, Value::Null)).1, 0);
        assert_eq!(wait_line(&w("exit", json!(5), Value::Null)), "t1 exited (exit 5, turn 0)");
    }

    #[test]
    fn command_wait_exit_codes() {
        let c = |code: Value| json!({"terminal":"t1","reason":"command","command":3,"exit_code":code,"duration_ms":1500,"turn":0});
        assert_eq!(wait_exit_code(&c(json!(0))), 0);
        assert_eq!(wait_exit_code(&c(json!(2))), 2);
        assert_eq!(wait_exit_code(&c(json!(143))), 143);
        assert_eq!(wait_exit_code(&c(Value::Null)), 1);
        assert_eq!(wait_line(&c(json!(2))), "t1#3 ended (exit 2, 1.5 s)");
        let mut nr = c(json!(2));
        nr["end"] = json!("not_run");
        assert_eq!(wait_line(&nr), "t1#3 did not run: the shell gave the prompt back without starting it (exit 2)");
        assert_eq!(wait_exit_code(&nr), 2);
        // The shell ended first: its own code; a timeout: 124.
        let w = |reason: &str, code: Value| json!({"terminal":"t1","reason":reason,"exit_code":code,"signal":null,"turn":0});
        assert_eq!(wait_exit_code(&w("exit", json!(3))), 3);
        assert_eq!(wait_exit_code(&w("timeout", Value::Null)), 124);
    }

    #[test]
    fn table_has_a_header_and_hidden_count() {
        let t = table(&json!({"terminals":[rec()],"hidden_finished":2}), false);
        assert!(t.contains("AGENT") && t.contains("t1 w") && t.contains("running") && t.contains("2 finished hidden"));
    }

    #[test]
    fn kept_terminal_without_saved_resume_is_surfaced() {
        let mut r = rec();
        r["keep"] = json!(true);
        r["resume_state"] = json!("none");
        assert_eq!(status_cell(&r), "running (no saved resume)");
        assert!(record(&r).contains("resume: none (no saved resume)"));
        assert_eq!(short_row(&r)["resume_state"], "none");

        r["resume_state"] = json!("saved");
        assert_eq!(status_cell(&r), "running");
        assert!(record(&r).contains("resume: saved"));
    }
}
