//! `rgn telegram`: the Telegram bridge from a shell (docs/telegram-bridge.md),
//! for machines without the app. A token is read from standard input, never
//! from the command line (other users of the machine could see it there),
//! and no command ever prints one: the core never gives one back.

use crate::Ctx;
use crate::args::{self, Kind, usage};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};

const LINK_OPTS: &[args::Opt] = &[
    ("chat", None, Kind::Value),
    ("own-token", None, Kind::Flag),
    ("general-token", None, Kind::Flag),
    ("output", None, Kind::Value),
    ("screen", None, Kind::Value),
    ("input", None, Kind::Value),
    ("allow", None, Kind::Value),
    ("confirm", None, Kind::Value),
    ("hear-agents", None, Kind::Value),
    ("unaddressed", None, Kind::Value),
];

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let sub = rest.first().map(String::as_str);
    let rest = rest.get(1..).unwrap_or(&[]);
    match sub {
        Some("status") | None => status(ctx, rest),
        Some("token") => token(ctx, rest),
        Some("link") => link(ctx, rest),
        Some("unlink") => one(ctx, rest, "telegram.link.clear", json!({})),
        Some("test") => one(ctx, rest, "telegram.link.test", json!({})),
        Some("mute") => mute(ctx, rest),
        Some("allow") => allow(ctx, rest),
        Some("on" | "off") => switch(ctx, sub == Some("on"), rest),
        Some(other) => Err(usage(format!("unrecognized subcommand '{other}'"))),
    }
}

fn on_param(p: &args::Parsed, params: &mut Value) {
    if let Some(m) = p.value("on") {
        params["on"] = m.into();
    }
}

fn status(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("on", None, Kind::Value)], false)?;
    let mut params = json!({});
    on_param(&p, &mut params);
    let v = ctx.call("telegram.status", params)?;
    ctx.print(&v, human_status);
    Ok(0)
}

fn bot_name(b: &Value) -> String {
    match b["username"].as_str().filter(|u| !u.is_empty()) {
        Some(u) => format!("@{u}"),
        None => b["id"].as_i64().map(|i| format!("bot {i}")).unwrap_or_else(|| "no bot".into()),
    }
}

fn human_status(v: &Value) -> String {
    let mut s = format!(
        "bridge: {}, input from Telegram: {}, general bot: {}\n",
        if v["enabled"] == true { "on" } else { "off" },
        if v["input"] == true { "allowed" } else { "off" },
        if v["general"]["token"] == true { bot_name(&v["general"]["bot"]) } else { "none".into() }
    );
    for b in v["bots"].as_array().into_iter().flatten() {
        s.push_str(&format!("{}: {}{}\n", bot_name(b), b["state"].as_str().unwrap_or(""), b["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default()));
        for c in b["chats_seen"].as_array().into_iter().flatten() {
            s.push_str(&format!("  saw chat {} {}\n", c["id"], c["title"].as_str().unwrap_or("")));
        }
    }
    for l in v["links"].as_array().into_iter().flatten() {
        s.push_str(&human_link(l));
        s.push('\n');
    }
    s
}

fn human_link(l: &Value) -> String {
    if l["linked"] != true {
        return format!("{}: not linked", l["terminal"].as_str().unwrap_or(""));
    }
    let on = |k: &str| if l[k] == true { "on" } else { "off" };
    let mut s = format!(
        "{}: chat {} via {} ({} token), output {}, screen {}, input {}{}",
        l["terminal"].as_str().unwrap_or(""),
        l["chat"],
        bot_name(&l["bot"]),
        l["token"].as_str().unwrap_or(""),
        on("output"),
        on("screen"),
        on("input"),
        if l["live_input"] == true { " (live)" } else { "" }
    );
    let allow: Vec<String> = l["allow"].as_array().into_iter().flatten().map(|x| x.to_string()).collect();
    s.push_str(&format!("\n  allowed: {}", if allow.is_empty() { "nobody".into() } else { allow.join(", ") }));
    if let Some(m) = l["muted"].as_array().filter(|m| !m.is_empty()) {
        s.push_str(&format!("\n  turned off: {}", m.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    for p in l["pending"].as_array().into_iter().flatten() {
        s.push_str(&format!("\n  waiting to be allowed: {} ({}): {}", p["name"].as_str().unwrap_or(""), p["user"], p["text"].as_str().unwrap_or("")));
    }
    if let Some(e) = l["error"].as_str() {
        s.push_str(&format!("\n  error: {e}"));
    }
    s
}

/// Reads a token from stdin: one line, never echoed (the terminal's echo is off while typing it).
fn read_token() -> RpcResult<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("Bot token (from @BotFather), then Enter: ");
        #[cfg(unix)]
        let _echo = NoEcho::new();
        let mut line = String::new();
        stdin.read_line(&mut line).map_err(|e| RpcError::invalid(format!("cannot read the token: {e}")))?;
        eprintln!();
        return Ok(line.trim().to_string());
    }
    let mut s = String::new();
    stdin.take(4096).read_to_string(&mut s).map_err(|e| RpcError::invalid(format!("cannot read the token: {e}")))?;
    Ok(s.trim().to_string())
}

#[cfg(unix)]
struct NoEcho(Option<libc::termios>);

#[cfg(unix)]
impl NoEcho {
    fn new() -> NoEcho {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return NoEcho(None);
            }
            let saved = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            NoEcho(Some(saved))
        }
    }
}

#[cfg(unix)]
impl Drop for NoEcho {
    fn drop(&mut self) {
        if let Some(t) = self.0 {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &t);
            }
        }
    }
}

/// `rgn telegram token [--clear] [--on M]`: the general token, from stdin.
fn token(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("clear", None, Kind::Flag), ("on", None, Kind::Value)], false)?;
    if !p.pos.is_empty() {
        return Err(usage("the token is read from standard input, never from the command line").hint("echo \"$TOKEN\" | rgn telegram token"));
    }
    let mut params = if p.has("clear") { json!({"token": null}) } else { json!({"token": read_token()?}) };
    on_param(&p, &mut params);
    let v = ctx.call("telegram.general.set", params)?;
    ctx.print(&v, human_status);
    Ok(0)
}

fn onoff(p: &args::Parsed, name: &str) -> RpcResult<Option<bool>> {
    match p.value(name) {
        None => Ok(None),
        Some("on" | "true" | "yes") => Ok(Some(true)),
        Some("off" | "false" | "no") => Ok(Some(false)),
        Some(v) => Err(usage(format!("invalid value '{v}' for '--{name}' [possible values: on, off]"))),
    }
}

fn terminal_pos(p: &args::Parsed) -> RpcResult<String> {
    match &p.pos[..] {
        [t] => Ok(t.clone()),
        [] => Err(usage("name the tab's terminal (tN or its name)")),
        _ => Err(usage(format!("unexpected argument '{}' found", p.pos[1]))),
    }
}

/// `rgn telegram link <tab> ...`.
fn link(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, LINK_OPTS, false)?;
    let mut params = json!({"terminal": terminal_pos(&p)?});
    if let Some(c) = p.num::<i64>("chat")? {
        params["chat"] = c.into();
    }
    match (p.has("own-token"), p.has("general-token")) {
        (true, true) => return Err(usage("--own-token and --general-token cannot be used together")),
        (true, false) => params["token"] = read_token()?.into(),
        (false, true) => params["token"] = Value::Null,
        _ => {}
    }
    for (opt, key) in [("output", "output"), ("screen", "screen"), ("input", "input"), ("confirm", "confirm"), ("hear-agents", "hear_agents")] {
        if let Some(b) = onoff(&p, opt)? {
            params[key] = b.into();
        }
    }
    if let Some(a) = p.value("allow") {
        let ids: Result<Vec<i64>, _> = a.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::parse::<i64>).collect();
        params["allow"] = ids.map_err(|_| usage(format!("invalid value '{a}' for '--allow' (Telegram user ids, comma separated)")))?.into();
    }
    if let Some(u) = p.value("unaddressed") {
        params["unaddressed"] = u.into();
    }
    let v = ctx.call("telegram.link.set", params)?;
    ctx.print(&v, human_link);
    Ok(0)
}

fn one(ctx: &mut Ctx, rest: &[String], method: &str, mut params: Value) -> RpcResult<i32> {
    let p = args::parse(rest, &[], false)?;
    params["terminal"] = terminal_pos(&p)?.into();
    let v = ctx.call(method, params)?;
    ctx.print(&v, |v| if v["cleared"] == false { "not linked".into() } else { "done".into() });
    Ok(0)
}

/// `rgn telegram mute <tab> <kind> [--off]`.
fn mute(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("off", None, Kind::Flag)], false)?;
    let [t, kind] = &p.pos[..] else { return Err(usage("mute needs a tab and a kind (done, waiting, error, urgent, command, message, ended, output)")) };
    let v = ctx.call("telegram.link.mute", json!({"terminal": t, "kind": kind, "muted": !p.has("off")}))?;
    ctx.print(&v, human_link);
    Ok(0)
}

/// `rgn telegram allow <tab> <user> [--refuse]`.
fn allow(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("refuse", None, Kind::Flag)], false)?;
    let [t, user] = &p.pos[..] else { return Err(usage("allow needs a tab and a Telegram user id")) };
    let user: i64 = user.parse().map_err(|_| usage(format!("'{user}' is not a Telegram user id")))?;
    let v = ctx.call("telegram.link.approve", json!({"terminal": t, "user": user, "allow": !p.has("refuse")}))?;
    ctx.print(&v, human_link);
    Ok(0)
}

/// `rgn telegram on|off [--input] [--on M]`: the whole bridge, or only input.
fn switch(ctx: &mut Ctx, on: bool, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("input", None, Kind::Flag), ("on", None, Kind::Value)], false)?;
    let mut params = if p.has("input") { json!({"input": on}) } else { json!({"enabled": on}) };
    on_param(&p, &mut params);
    let v = ctx.call("telegram.general.set", params)?;
    ctx.print(&v, human_status);
    Ok(0)
}
