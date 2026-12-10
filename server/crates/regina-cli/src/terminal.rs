//! Commands about terminals and the API at large (C3: run, ls, get, read,
//! kill, rm, label, rename, keep, send, keys, mouse, interrupt, wait, put,
//! ports, templates, events, clients, whoami, schema, call).

use crate::Ctx;
use crate::args::{self, Kind::*, Opt, usage};
use crate::out;
use base64::Engine;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Map, Value, json};
use std::io::{IsTerminal, Write};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

const RUN: &[Opt] = &[
    ("name", None, Value),
    ("auto-name", None, Flag),
    ("cwd", None, Value),
    ("on", None, Value),
    ("label", None, Value),
    ("parent", None, Value),
    ("no-parent", None, Flag),
    ("no-notify", None, Flag),
    ("outlive-parent", None, Flag),
    ("rm", None, Flag),
    ("keep", None, Flag),
    ("bg", None, Flag),
    ("in", None, Value),
    ("timeout", None, Value),
];

/// Characters that make one word a shell line.
fn shell_line(word: &str) -> bool {
    word.chars().any(|c| c.is_whitespace() || "|&;<>()$`\\\"'*?[]#~=%{}!".contains(c))
}

/// `$PWD` when it names the current folder (keeps symlinks), else the real one.
pub fn logical_cwd() -> String {
    let real = std::env::current_dir().ok();
    if let Ok(pwd) = std::env::var("PWD")
        && std::path::Path::new(&pwd).is_absolute()
        && std::fs::canonicalize(&pwd).ok() == real.as_ref().and_then(|r| std::fs::canonicalize(r).ok())
    {
        return pwd;
    }
    real.map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
}

pub fn absolute(path: &str) -> String {
    if std::path::Path::new(path).is_absolute() { path.to_string() } else { format!("{}/{path}", logical_cwd().trim_end_matches('/')) }
}

fn needs_target(ctx: &mut Ctx) -> RpcError {
    let live: Vec<String> = ctx
        .call("terminal.list", json!({}))
        .ok()
        .and_then(|l| l["terminals"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|t| t["state"] == "live")
        .filter_map(|t| t["address"].as_str().map(String::from))
        .collect();
    let msg = if live.is_empty() { "no terminal given, and none are live".to_string() } else { format!("which terminal? {}", live.join(" ")) };
    RpcError::new("needs_target", msg).hint("pass an address like t7 or a name")
}

/// The terminal a command acts on: given, else picked by a person (tty).
/// A run id `t3#5` (`box/t3#5`, `build#2`): the terminal and the command id.
fn split_run_id(s: &str) -> Option<(&str, u64)> {
    let (t, n) = s.rsplit_once('#')?;
    let n = n.parse::<u64>().ok().filter(|n| *n > 0)?;
    (!t.is_empty()).then_some((t, n))
}

fn target(ctx: &mut Ctx, given: Option<&str>) -> RpcResult<String> {
    if let Some(t) = given {
        return Ok(t.to_string());
    }
    if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
        return pick(ctx, false).and_then(|t| t.ok_or_else(|| RpcError::new("cancelled", "nothing picked")));
    }
    Err(needs_target(ctx))
}

/// A numbered list of live terminals on stderr; Some(address), or None for "new".
pub fn pick(ctx: &mut Ctx, offer_new: bool) -> RpcResult<Option<String>> {
    let list = ctx.call("terminal.list", json!({}))?;
    let live: Vec<Value> = list["terminals"].as_array().cloned().unwrap_or_default().into_iter().filter(|t| t["state"] == "live").collect();
    if live.is_empty() && !offer_new {
        return Err(needs_target(ctx));
    }
    let mut err = std::io::stderr();
    if offer_new {
        let _ = writeln!(err, "  0  new…");
    }
    for (i, t) in live.iter().enumerate() {
        let name = t["name"].as_str().unwrap_or("");
        let _ = writeln!(err, "{:3}  {} {name}  {}  {}", i + 1, t["address"].as_str().unwrap_or(""), out::agent(t), out::status_cell(t));
    }
    let _ = write!(err, "which? ");
    let _ = err.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
        return Err(RpcError::new("cancelled", "nothing picked"));
    }
    match line.trim().parse::<usize>() {
        Ok(0) if offer_new => Ok(None),
        Ok(n) if n >= 1 && n <= live.len() => Ok(live[n - 1]["address"].as_str().map(String::from)),
        _ => Ok(Some(line.trim().to_string())),
    }
}

/// Bare `rgn`: the list (piped, with the commands) or a picker, then attach.
pub fn bare(ctx: &mut Ctx) -> RpcResult<i32> {
    if ctx.json || !std::io::stdin().is_terminal() {
        let mut list = ctx.call("terminal.list", json!({}))?;
        list["commands"] = json!([
            "run", "ls", "get", "attach", "read", "kill", "rm", "label", "rename", "keep", "send", "keys", "mouse", "interrupt",
            "wait", "put", "ports", "exec", "forward", "file", "cp", "templates", "events", "clients", "script", "server", "update",
            "machine", "pair", "whoami", "connect", "schema", "call", "agent"
        ]);
        println!("{list}");
        return Ok(0);
    }
    let t = match pick(ctx, true)? {
        Some(t) => t,
        None => {
            let caller = ctx.caller();
            let r = ctx.call("terminal.run", json!({"cwd": logical_cwd(), "caller": caller}))?;
            r["address"].as_str().unwrap_or_default().to_string()
        }
    };
    crate::attach::main(ctx, &[t])
}

pub fn run_command(ctx: &mut Ctx, cmd: &str, rest: &[String]) -> RpcResult<i32> {
    match cmd {
        "run" => run(ctx, rest),
        "ls" => {
            let p = args::parse(rest, &[("all", None, Flag), ("label", None, Value), ("table", None, Flag)], false)?;
            if p.has("table") && p.has("json") {
                return Err(usage("the argument '--table' cannot be used with '--json'"));
            }
            no_extra(&p.pos, 0)?;
            let mut params = json!({"all": p.has("all")});
            if !p.all("label").is_empty() {
                params["labels"] = Value::Object(args::kv_map(&p.all("label"), "label")?);
            }
            let list = ctx.call("terminal.list", params)?;
            if ctx.json && !p.has("table") {
                let rows: Vec<Value> = list["terminals"].as_array().into_iter().flatten().map(out::short_row).collect();
                let mut v = json!({"terminals": rows, "hidden_finished": list["hidden_finished"]});
                if list["machines"].as_array().is_some_and(|m| !m.is_empty()) {
                    v["machines"] = list["machines"].clone();
                }
                println!("{v}");
            } else {
                print!("{}", out::table(&list, p.has("all")));
            }
            Ok(0)
        }
        "get" => {
            let p = args::parse(rest, &[("methods", None, Flag), ("process", None, Flag)], false)?;
            no_extra(&p.pos, 1)?;
            let t = target(ctx, p.pos(0))?;
            let caller = ctx.caller();
            let (m, human): (&str, fn(&Value) -> String) = if p.has("methods") {
                ("terminal.describe", |v| pretty(v))
            } else if p.has("process") {
                ("terminal.process", |v| pretty(v))
            } else {
                ("terminal.get", out::record)
            };
            let v = ctx.call(m, json!({"terminal": t, "caller": caller}))?;
            ctx.print(&v, human);
            Ok(0)
        }
        "read" => {
            let p = args::parse(rest, &[("lines", None, Value), ("format", None, Value)], false)?;
            no_extra(&p.pos, 1)?;
            let t = target(ctx, p.pos(0))?;
            let mut params = json!({"terminal": t, "caller": ctx.caller()});
            if let Some(n) = p.num::<u64>("lines")? {
                params["lines"] = n.into();
            }
            if let Some(f) = p.value("format") {
                if !["text", "ansi", "html"].contains(&f) {
                    return Err(usage(format!("invalid value '{f}' for '--format <FORMAT>' [possible values: text, ansi, html]")));
                }
                params["format"] = f.into();
            }
            let v = ctx.call("terminal.read", params)?;
            if p.has("json") {
                println!("{v}");
            } else {
                let mut o = std::io::stdout();
                let text = v["text"].as_str().unwrap_or("");
                let _ = o.write_all(text.as_bytes());
                if !text.is_empty() && !text.ends_with('\n') {
                    let _ = o.write_all(b"\n");
                }
                if let Some(why) = v["why"].as_str() {
                    let _ = writeln!(o, "\n[rgn] {why}");
                }
            }
            Ok(0)
        }
        "kill" | "rm" | "interrupt" => {
            let p = args::parse(rest, &[("timeout", None, Value)], false)?;
            if cmd != "interrupt" && p.value("timeout").is_some() {
                return Err(usage("unexpected argument '--timeout' found"));
            }
            no_extra(&p.pos, 1)?;
            let t = target(ctx, p.pos(0))?;
            let mut params = json!({"terminal": t});
            if cmd != "interrupt" {
                params["caller"] = ctx.caller().into();
            }
            if let Some(s) = p.num::<f64>("timeout")? {
                params["timeout"] = s.into();
            }
            let v = ctx.call(&format!("terminal.{cmd}"), params)?;
            ctx.print(&v, |v| match cmd {
                "kill" => format!("{} finished: {}", v["address"].as_str().unwrap_or(""), out::status_cell(v)),
                "rm" => format!("removed {}", v["removed"].as_str().unwrap_or("")),
                _ => format!("pressed {}: {}", v["key"].as_str().unwrap_or(""), v["outcome"].as_str().unwrap_or("")),
            });
            Ok(0)
        }
        "label" => {
            let p = args::parse(rest, &[], false)?;
            let t = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <TERMINAL> <K=V>..."))?;
            if p.pos.len() < 2 {
                return Err(usage("the following required arguments were not provided: <K=V>..."));
            }
            let labels = args::kv_map(&p.pos[1..], "label")?;
            let v = ctx.call("terminal.label", json!({"terminal": t, "labels": labels}))?;
            ctx.print(&v, out::record);
            Ok(0)
        }
        "rename" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 2)?;
            let (Some(t), Some(n)) = (p.pos(0), p.pos(1)) else {
                return Err(usage("the following required arguments were not provided: <TERMINAL> <NAME>"));
            };
            let v = ctx.call("terminal.rename", json!({"terminal": t, "name": n}))?;
            ctx.print(&v, out::record);
            Ok(0)
        }
        "keep" => {
            let p = args::parse(rest, &[("off", None, Flag)], false)?;
            no_extra(&p.pos, 1)?;
            let t = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <TERMINAL>"))?;
            let v = ctx.call("terminal.keep", json!({"terminal": t, "keep": !p.has("off")}))?;
            ctx.print(&v, |v| format!("{} keep: {}", v["address"].as_str().unwrap_or(""), v["keep"]));
            Ok(0)
        }
        "send" => {
            let p = args::parse(rest, &[("force", None, Flag), ("if", None, Value), ("wait", None, Flag), ("timeout", None, Value)], false)?;
            no_extra(&p.pos, 2)?;
            let (Some(t), Some(text)) = (p.pos(0), p.pos(1)) else {
                return Err(usage("the following required arguments were not provided: <TERMINAL> <TEXT>"));
            };
            let mut params = json!({"terminal": t, "text": text, "caller": ctx.caller()});
            if p.has("force") {
                params["force"] = true.into();
            }
            if let Some(s) = p.value("if") {
                if !["idle", "working"].contains(&s) {
                    return Err(usage(format!("invalid value '{s}' for '--if <STATUS>' [possible values: idle, working]")));
                }
                params["if"] = s.into();
            }
            if p.has("wait") {
                params["wait"] = true.into();
            }
            if let Some(s) = p.num::<f64>("timeout")? {
                params["timeout"] = s.into();
            }
            let v = ctx.call("terminal.send", params)?;
            ctx.print(&v, |v| if v["wait"].is_object() { out::wait_line(&v["wait"]) } else { format!("sent (turn {})", v["turn"]) });
            Ok(0)
        }
        "keys" => {
            let p = args::parse(rest, &[], false)?;
            if p.pos.len() < 2 {
                return Err(usage("the following required arguments were not provided: <TERMINAL> <KEYS>..."));
            }
            let caller = ctx.caller();
            let v = ctx.call("terminal.keys", json!({"terminal": p.pos[0], "keys": p.pos[1..], "caller": caller}))?;
            ctx.print(&v, |v| format!("pressed (turn {})", v["turn"]));
            Ok(0)
        }
        "mouse" => {
            let p = args::parse(rest, &[("at", None, Value), ("button", None, Value), ("mods", None, Value)], false)?;
            no_extra(&p.pos, 2)?;
            let (Some(t), Some(action), Some(at)) = (p.pos(0), p.pos(1), p.value("at")) else {
                return Err(usage("the following required arguments were not provided: --at <ROW,COL> <TERMINAL> <ACTION>"));
            };
            let mut params = json!({"terminal": t, "action": action, "at": at, "caller": ctx.caller()});
            if let Some(b) = p.value("button") {
                params["button"] = b.into();
            }
            if let Some(m) = p.value("mods") {
                params["mods"] = m.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().into();
            }
            let v = ctx.call("terminal.mouse", params)?;
            ctx.print(&v, |v| format!("sent ({} {})", v["mode"].as_str().unwrap_or(""), v["format"].as_str().unwrap_or("")));
            Ok(0)
        }
        "wait" => {
            let p = args::parse(
                rest,
                &[("children", None, Value), ("output", None, Value), ("timeout", None, Value), ("command", None, Flag), ("exit-code", None, Flag)],
                false,
            )?;
            no_extra(&p.pos, 1)?;
            let mut params = json!({"caller": ctx.caller()});
            // `t3#5`: command 5 of t3's shell (what `rgn run --in` prints).
            let run_id = p.pos(0).and_then(split_run_id);
            let command = p.has("command") || run_id.is_some();
            if command && (p.value("children").is_some() || p.value("output").is_some()) {
                return Err(usage("--command cannot be used with --children or --output"));
            }
            if command {
                params["until"] = "command".into();
                match (run_id, p.pos(0)) {
                    (Some((t, n)), _) => {
                        params["terminal"] = t.into();
                        params["command"] = n.into();
                    }
                    (None, Some(t)) => params["terminal"] = t.into(),
                    (None, None) => return Err(usage("--command needs the shell's terminal (or a run id like t3#2)")),
                }
            } else if let Some(c) = p.value("children") {
                if !["any", "all"].contains(&c) {
                    return Err(usage(format!("invalid value '{c}' for '--children <CHILDREN>' [possible values: any, all]")));
                }
                params["children"] = c.into();
                match p.pos(0) {
                    Some(t) => params["terminal"] = t.into(),
                    None => {
                        let me = ctx.caller();
                        match (!me.starts_with("ppid:")).then_some(me) {
                            Some(me) => params["terminal"] = me.into(),
                            None => return Err(RpcError::new("needs_target", "whose children?").hint("run it inside a terminal, or name the parent")),
                        }
                    }
                }
            } else {
                params["terminal"] = target(ctx, p.pos(0))?.into();
            }
            if let Some(o) = p.value("output") {
                params["output"] = o.into();
            }
            if let Some(s) = p.num::<f64>("timeout")? {
                params["timeout"] = s.into();
            }
            let v = ctx.call("terminal.wait", params)?;
            ctx.print(&v, out::wait_line);
            Ok(if p.has("exit-code") { out::wait_exit_code(&v) } else { 0 })
        }
        "put" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 2)?;
            let (Some(t), Some(file)) = (p.pos(0), p.pos(1)) else {
                return Err(usage("the following required arguments were not provided: <TERMINAL> <FILE>"));
            };
            let md = std::fs::metadata(file).map_err(|e| RpcError::new("io", format!("cannot read {file}: {e}")))?;
            if md.len() > 8 << 20 {
                return Err(RpcError::new("too_big", format!("{file} is over 8 MiB")).hint("use rgn cp for big files"));
            }
            let data = std::fs::read(file).map_err(|e| RpcError::new("io", format!("cannot read {file}: {e}")))?;
            let name = std::path::Path::new(file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
            let v = ctx.call("terminal.put", json!({"terminal": t, "name": name, "data": B64.encode(data)}))?;
            ctx.print(&v, |v| v["path"].as_str().unwrap_or("").to_string());
            Ok(0)
        }
        "ports" => {
            let p = args::parse(rest, &[("udp", None, Flag)], false)?;
            no_extra(&p.pos, 1)?;
            let t = target(ctx, p.pos(0))?;
            let v = ctx.call("terminal.ports", json!({"terminal": t, "udp": p.has("udp")}))?;
            ctx.print(&v, |v| {
                v["ports"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| format!("{} {}:{}  {} {}", p["proto"].as_str().unwrap_or(""), p["address"].as_str().unwrap_or(""), p["port"], p["pid"], p["process"].as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            Ok(0)
        }
        "templates" => simple(ctx, rest, "templates.list", |v| {
            v["templates"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| match t["error"].as_str() {
                    Some(e) => format!("{}  (broken: {e})", t["name"].as_str().unwrap_or("")),
                    None => format!("{}  {}", t["name"].as_str().unwrap_or(""), t["description"].as_str().unwrap_or("")),
                })
                .collect::<Vec<_>>()
                .join("\n")
        }),
        "clients" => simple(ctx, rest, "server.clients", pretty),
        "schema" => simple(ctx, rest, "rpc.discover", |v| serde_json::to_string_pretty(v).unwrap()),
        "whoami" => {
            let p = args::parse(rest, &[("on", None, Value)], false)?;
            no_extra(&p.pos, 0)?;
            let mut params = json!({});
            if let Some(m) = p.value("on") {
                params["on"] = m.into();
            }
            let mut v = ctx.call("server.whoami", params)?;
            v["client"] = out::caller_facts();
            ctx.print(&v, |v| {
                format!(
                    "you: {}@{}\ncore: {} ({}) {} pid {}\nsession: {}",
                    v["client"]["user"]["name"].as_str().unwrap_or(""),
                    v["client"]["host"].as_str().unwrap_or(""),
                    v["core"]["name"].as_str().unwrap_or(""),
                    v["core"]["id"].as_str().unwrap_or(""),
                    v["version"].as_str().unwrap_or(""),
                    v["pid"],
                    v["session"].as_str().unwrap_or("")
                )
            });
            Ok(0)
        }
        "call" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 2)?;
            let m = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <METHOD>"))?;
            let params: Value = match p.pos(1) {
                Some(s) => serde_json::from_str(s).map_err(|e| usage(format!("params are not JSON: {e}")))?,
                None => json!({}),
            };
            let v = ctx.call(m, params)?;
            ctx.print(&v, pretty);
            Ok(0)
        }
        "events" => events(ctx, rest),
        _ => Err(usage(format!("unrecognized subcommand '{cmd}'"))),
    }
}

pub fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

pub fn no_extra(pos: &[String], max: usize) -> RpcResult<()> {
    match pos.get(max) {
        Some(x) => Err(usage(format!("unexpected argument '{x}' found"))),
        None => Ok(()),
    }
}

fn simple(ctx: &mut Ctx, rest: &[String], method: &str, human: fn(&Value) -> String) -> RpcResult<i32> {
    let p = args::parse(rest, &[], false)?;
    no_extra(&p.pos, 0)?;
    let v = ctx.call(method, json!({}))?;
    ctx.print(&v, human);
    Ok(0)
}

fn run(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = args::parse(rest, RUN, true)?;
    if let Some(t) = p.value("in").map(String::from) {
        return run_in(ctx, &p, &t);
    }
    // A template's trailing flags after its task are run's own.
    if let Some(first) = p.pos.first().cloned()
        && p.value("on").is_none()
        && regina_core::paths::config_home().join("regina-core/templates").join(format!("{first}.md")).is_file()
    {
        while p.pos.len() > 1 {
            let last = p.pos.len() - 1;
            let tail: Vec<String> = p.pos[last..].to_vec();
            let two: Vec<String> = if last >= 2 { p.pos[last - 1..].to_vec() } else { Vec::new() };
            if let Ok(q) = args::parse(&tail, RUN, false)
                && q.pos.is_empty()
            {
                p.flags.extend(q.flags);
                p.pos.truncate(last);
            } else if !two.is_empty()
                && let Ok(q) = args::parse(&two, RUN, false)
                && q.pos.is_empty()
            {
                for (k, v) in q.values {
                    p.values.entry(k).or_default().extend(v);
                }
                p.flags.extend(q.flags);
                p.pos.truncate(last - 1);
            } else {
                break;
            }
        }
    }
    if let Some(e) = &ctx.config_err
        && p.value("on").is_none()
    {
        return Err(e.clone());
    }
    let mut params = Map::new();
    match p.pos.len() {
        0 => {}
        1 if shell_line(&p.pos[0]) => {
            params.insert("line".into(), p.pos[0].clone().into());
        }
        _ => {
            params.insert("argv".into(), p.pos.clone().into());
        }
    }
    for k in ["name", "parent"] {
        if let Some(v) = p.value(k) {
            params.insert(k.into(), v.into());
        }
    }
    if let Some(on) = p.value("on") {
        params.insert("on".into(), on.into());
    }
    match p.value("cwd") {
        Some(c) => {
            params.insert("cwd".into(), (if p.value("on").is_some() { c.to_string() } else { absolute(c) }).into());
        }
        None if p.value("on").is_none() => {
            params.insert("cwd".into(), logical_cwd().into());
        }
        None => {}
    }
    for (flag, key) in [("auto-name", "auto_name"), ("no-parent", "no_parent"), ("no-notify", "no_notify"), ("outlive-parent", "outlive_parent"), ("rm", "rm"), ("keep", "keep")] {
        if p.has(flag) {
            params.insert(key.into(), true.into());
        }
    }
    if !p.all("label").is_empty() {
        params.insert("labels".into(), Value::Object(args::kv_map(&p.all("label"), "label")?));
    }
    params.insert("caller".into(), ctx.caller().into());
    let bg = p.has("bg");
    if !bg {
        params.insert("wait".into(), true.into());
        if let Some(t) = p.num::<f64>("timeout")? {
            params.insert("timeout".into(), t.into());
        }
    }
    let v = ctx.call("terminal.run", Value::Object(params))?;
    let json_out = p.has("json") || (bg && ctx.json);
    if bg {
        let row = out::short_row(&v);
        if json_out {
            println!("{row}");
        } else {
            println!("{} started", v["address"].as_str().unwrap_or(""));
        }
        return Ok(0);
    }
    if json_out {
        let mut row = out::short_row(&v);
        row["output"] = v["output"].clone();
        row["wait"] = v["wait"].clone();
        println!("{row}");
        return Ok(0);
    }
    let mut o = std::io::stdout();
    let text = v["output"].as_str().unwrap_or("");
    let _ = o.write_all(text.as_bytes());
    if !text.is_empty() && !text.ends_with('\n') {
        let _ = o.write_all(b"\n");
    }
    let (note, code) = out::run_end(&v["wait"]);
    if let Some(n) = note {
        let _ = writeln!(o, "[rgn] {n}");
    }
    Ok(code)
}

/// One shell word: as is when plain, else in single quotes (sh, bash, zsh, fish).
fn shell_word(w: &str) -> String {
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./=:,+@%-".contains(&b)) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// `rgn run --in T -- cmd...`: types the command into T's interactive shell
/// (it must send OSC 133 marks: `rgn shell-integration`) and waits for that
/// command, not the shell, to end; exits with its `$?`. With --bg it prints
/// the run id (`t3#5`) for `rgn wait`.
fn run_in(ctx: &mut Ctx, p: &args::Parsed, t: &str) -> RpcResult<i32> {
    for k in ["name", "cwd", "on", "label", "parent"] {
        if p.value(k).is_some() {
            return Err(usage(format!("--in cannot be used with --{k}")));
        }
    }
    for k in ["auto-name", "no-parent", "no-notify", "outlive-parent", "rm", "keep"] {
        if p.has(k) {
            return Err(usage(format!("--in cannot be used with --{k}")));
        }
    }
    let line = match p.pos.len() {
        0 => return Err(usage("--in needs the command to type into the shell")),
        1 => p.pos[0].clone(),
        _ => p.pos.iter().map(|w| shell_word(w)).collect::<Vec<_>>().join(" "),
    };
    let caller = ctx.caller();
    let v = ctx.call("terminal.command", json!({"terminal": t, "command": line, "caller": caller}))?;
    let addr = v["terminal"].as_str().unwrap_or(t).to_string();
    let n = v["command"].as_u64().unwrap_or(0);
    let id = format!("{addr}#{n}");
    let bg = p.has("bg");
    let json_out = p.has("json") || (bg && ctx.json);
    if bg {
        if json_out {
            println!("{}", json!({"run": id, "terminal": addr, "command": n}));
        } else {
            println!("{id} started: rgn wait {id}");
        }
        return Ok(0);
    }
    let mut params = json!({"terminal": addr, "until": "command", "command": n, "caller": ctx.caller()});
    if let Some(s) = p.num::<f64>("timeout")? {
        params["timeout"] = s.into();
    }
    let w = ctx.call("terminal.wait", params)?;
    if json_out {
        println!("{}", json!({"run": id, "wait": w}));
        return Ok(0);
    }
    let code = out::wait_exit_code(&w);
    match w["reason"].as_str().unwrap_or("") {
        "command" if code == 0 => {}
        "command" => println!("[rgn] {}", out::wait_line(&w)),
        "timeout" => println!("[rgn] still running as {id}: rgn wait {id}, rgn read {addr}"),
        _ => println!("[rgn] the shell in {addr} ended before the command did: {}", out::wait_line(&w)),
    }
    Ok(code)
}

fn events(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("terminal", None, Value), ("children-of", None, Value), ("label", None, Value), ("doc", None, Value)], false)?;
    no_extra(&p.pos, 0)?;
    let mut params = json!({});
    if let Some(t) = p.value("terminal") {
        params["terminal"] = t.into();
    }
    if let Some(t) = p.value("children-of") {
        params["children_of"] = t.into();
    }
    if !p.all("label").is_empty() {
        params["labels"] = Value::Object(args::kv_map(&p.all("label"), "label")?);
    }
    if !p.all("doc").is_empty() {
        params["docs"] = p.all("doc").into();
    }
    let mut c = ctx.client()?;
    let snap = c.call("events.subscribe", params)?;
    let mut o = std::io::stdout();
    if ctx.json {
        let _ = writeln!(o, "{snap}");
    } else {
        let _ = writeln!(o, "{} terminals, seq {}", snap["terminals"].as_array().map_or(0, Vec::len), snap["seq"]);
    }
    let _ = o.flush();
    // The same reader keeps whatever arrived with the reply (quirk 12).
    while let Some(raw) = c.next_raw_line()? {
        let line = if ctx.json {
            raw
        } else {
            let n: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let pr = &n["params"];
            match n["method"].as_str() {
                Some("event") => format!("{} {} {} {}", pr["seq"], pr["type"].as_str().unwrap_or(""), pr["terminal"].as_str().unwrap_or("-"), pr["data"]),
                Some(m) => format!("{m} {pr}"),
                None => n.to_string(),
            }
        };
        if writeln!(o, "{line}").and_then(|_| o.flush()).is_err() {
            break;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_words() {
        assert!(super::shell_line("echo a b"));
        assert!(super::shell_line("ls|wc"));
        assert!(!super::shell_line("claude"));
        assert!(!super::shell_line("./build.sh"));
        assert_eq!(super::absolute("/x"), "/x");
    }

    #[test]
    fn run_ids_and_quoted_words() {
        assert_eq!(super::split_run_id("t3#5"), Some(("t3", 5)));
        assert_eq!(super::split_run_id("box/build#12"), Some(("box/build", 12)));
        assert_eq!(super::split_run_id("t3"), None);
        assert_eq!(super::split_run_id("t3#0"), None);
        assert_eq!(super::split_run_id("#4"), None);
        assert_eq!(super::shell_word("make"), "make");
        assert_eq!(super::shell_word("a b"), "'a b'");
        assert_eq!(super::shell_word("it's"), "'it'\\''s'");
        assert_eq!(super::shell_word(""), "''");
    }
}
