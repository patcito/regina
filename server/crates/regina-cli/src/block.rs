//! `rgn block`: manage and interact with Regina Custom Blocks.

use crate::args;
use crate::Ctx;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{Read, Write};

struct Parser<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, pos: 0 }
    }
    fn next_arg(&mut self) -> Option<&'a str> {
        let s = self.args.get(self.pos)?.as_str();
        self.pos += 1;
        Some(s)
    }
    fn value(&mut self, flag: &str) -> RpcResult<String> {
        self.next_arg()
            .map(String::from)
            .ok_or_else(|| args::usage(format!("{flag} requires a value")))
    }
}

fn unknown_flag(flag: &str) -> RpcError {
    args::usage(format!("unknown option '{flag}'"))
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let Some(sub) = rest.first().map(String::as_str) else {
        return Err(args::usage(
            "block types|list|new|get|draw|render|attach|key|input|action|call|paradigm|register|unregister|reload|close",
        ));
    };
    let tail = &rest[1..];
    match sub {
        "types" => cmd_types(ctx, tail),
        "list" | "ls" => cmd_list(ctx, tail),
        "new" => cmd_new(ctx, tail),
        "get" => cmd_get(ctx, tail),
        "draw" => cmd_draw(ctx, tail),
        "render" => cmd_render(ctx, tail),
        "attach" => cmd_attach(ctx, tail),
        "key" => cmd_key(ctx, tail),
        "input" => cmd_input(ctx, tail),
        "action" => cmd_action(ctx, tail),
        "call" => cmd_call(ctx, tail),
        "paradigm" => cmd_paradigm(ctx, tail),
        "register" => cmd_register(ctx, tail),
        "unregister" => cmd_unregister(ctx, tail),
        "reload" => cmd_reload(ctx, tail),
        "close" | "rm" => cmd_close(ctx, tail),
        "server-info" => cmd_server_info(ctx),
        other => Err(args::usage(format!("unknown block subcommand '{other}'"))),
    }
}

fn cmd_types(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--table" => ctx.json = false,
            _ => return Err(unknown_flag(a)),
        }
    }
    let v = ctx.call("block.types", json!({}))?;
    ctx.print(&v, |v| {
        let arr = v.get("types").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        if arr.is_empty() {
            return "no custom block types registered".into();
        }
        let mut out = String::new();
        out.push_str(&format!("{:<24} {:<12} {:<10} {}\n", "TYPE", "PARADIGMS", "RUNTIME", "TITLE"));
        for t in arr {
            let ty = t.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let title = t.get("title").and_then(|x| x.as_str()).unwrap_or("");
            let runtime = t.get("runtime").and_then(|x| x.as_str()).unwrap_or("-");
            let paradigms = t
                .get("paradigms")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            out.push_str(&format!("{ty:<24} {paradigms:<12} {runtime:<10} {title}\n"));
        }
        out
    });
    Ok(0)
}

fn cmd_list(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--table" => ctx.json = false,
            _ => return Err(unknown_flag(a)),
        }
    }
    let v = ctx.call("block.list", json!({}))?;
    ctx.print(&v, |v| {
        let arr = v.get("blocks").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        if arr.is_empty() {
            return "no open blocks".into();
        }
        let mut out = String::new();
        out.push_str(&format!(
            "{:<8} {:<24} {:<10} {:<10} {}\n",
            "ID", "TYPE", "PARADIGM", "STATUS", "TITLE"
        ));
        for b in arr {
            let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let ty = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let paradigm = b.get("paradigm").and_then(|x| x.as_str()).unwrap_or("");
            let status = b.get("status").and_then(|x| x.as_str()).unwrap_or("online");
            let title = b.get("title").and_then(|x| x.as_str()).unwrap_or("");
            out.push_str(&format!("{id:<8} {ty:<24} {paradigm:<10} {status:<10} {title}\n"));
        }
        out
    });
    Ok(0)
}

fn cmd_new(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    let mut block_type: Option<String> = None;
    let mut paradigm: Option<String> = None;
    let mut title: Option<String> = None;
    let mut params: Option<Value> = None;
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--paradigm" | "-p" => paradigm = Some(p.value("--paradigm")?),
            "--title" | "-t" => title = Some(p.value("--title")?),
            "--params" => {
                let raw = p.value("--params")?;
                params = Some(
                    serde_json::from_str(&raw)
                        .map_err(|e| args::usage(format!("invalid --params JSON: {e}")))?,
                );
            }
            a if a.starts_with('-') => return Err(unknown_flag(a)),
            a => {
                if block_type.is_none() {
                    block_type = Some(a.to_string());
                } else {
                    return Err(args::usage(format!("unexpected argument '{a}'")));
                }
            }
        }
    }
    let Some(ty) = block_type else {
        return Err(args::usage("block new <type> [--paradigm tui|gui] [--title T] [--params JSON]"));
    };
    let mut req = json!({ "type": ty });
    if let Some(par) = paradigm {
        req["paradigm"] = json!(par);
    }
    if let Some(t) = title {
        req["title"] = json!(t);
    }
    if let Some(pr) = params {
        req["params"] = pr;
    }
    let v = ctx.call("block.new", req)?;
    ctx.print(&v, |v| {
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let title = v.get("title").and_then(|x| x.as_str()).unwrap_or("");
        let par = v.get("paradigm").and_then(|x| x.as_str()).unwrap_or("");
        format!("{id}  ({par})  {title}")
    });
    Ok(0)
}

fn cmd_get(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let id = rest.first().ok_or_else(|| args::usage("block get <id>"))?;
    let v = ctx.call("block.get", json!({ "id": id }))?;
    ctx.print(&v, |v| serde_json::to_string_pretty(v).unwrap_or_default());
    Ok(0)
}

fn cmd_draw(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    let mut id: Option<String> = None;
    let mut cols: u64 = 100;
    let mut rows: u64 = 28;
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--cols" => cols = p.value("--cols")?.parse().map_err(|_| args::usage("bad --cols"))?,
            "--rows" => rows = p.value("--rows")?.parse().map_err(|_| args::usage("bad --rows"))?,
            a if a.starts_with('-') => return Err(unknown_flag(a)),
            a => id = Some(a.to_string()),
        }
    }
    let Some(id) = id else {
        return Err(args::usage("block draw <id> [--cols N] [--rows N]"));
    };
    let v = ctx.call("block.draw", json!({ "id": id, "cols": cols, "rows": rows, "focused": true }))?;
    ctx.print(&v, format_tui_frame);
    Ok(0)
}

fn cmd_render(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let id = rest.first().ok_or_else(|| args::usage("block render <id>"))?;
    let v = ctx.call("block.render", json!({ "id": id }))?;
    ctx.print(&v, |v| serde_json::to_string_pretty(v).unwrap_or_default());
    Ok(0)
}

fn cmd_key(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    let mut pos = Vec::new();
    let mut mods: Vec<String> = Vec::new();
    let mut text: Option<String> = None;
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--mods" => {
                mods = p
                    .value("--mods")?
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "--text" => text = Some(p.value("--text")?),
            a if a.starts_with('-') => return Err(unknown_flag(a)),
            a => pos.push(a.to_string()),
        }
    }
    if pos.len() < 2 {
        return Err(args::usage("block key <id> <key> [--mods m1,m2]"));
    }
    let v = ctx.call(
        "block.key",
        json!({ "id": pos[0], "key": pos[1], "modifiers": mods, "text": text }),
    )?;
    ctx.print(&v, |v| serde_json::to_string(v).unwrap_or_default());
    Ok(0)
}

fn cmd_input(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    if rest.len() < 2 {
        return Err(args::usage("block input <id> <text>"));
    }
    let id = &rest[0];
    let text = rest[1..].join(" ");
    let v = ctx.call("block.input", json!({ "id": id, "text": text }))?;
    ctx.print(&v, |v| serde_json::to_string(v).unwrap_or_default());
    Ok(0)
}

fn cmd_action(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    let mut pos = Vec::new();
    let mut payload = json!({});
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--payload" => {
                let raw = p.value("--payload")?;
                payload = serde_json::from_str(&raw)
                    .map_err(|e| args::usage(format!("invalid --payload JSON: {e}")))?;
            }
            a if a.starts_with('-') => return Err(unknown_flag(a)),
            a => pos.push(a.to_string()),
        }
    }
    if pos.len() < 2 {
        return Err(args::usage("block action <id> <action> [--payload JSON]"));
    }
    let v = ctx.call(
        "block.action",
        json!({ "id": pos[0], "action": pos[1], "payload": payload }),
    )?;
    ctx.print(&v, |v| serde_json::to_string_pretty(v).unwrap_or_default());
    Ok(0)
}

fn cmd_call(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let mut p = Parser::new(rest);
    let mut pos = Vec::new();
    let mut params = json!({});
    while let Some(a) = p.next_arg() {
        match a {
            "--json" => ctx.json = true,
            "--params" => {
                let raw = p.value("--params")?;
                params = serde_json::from_str(&raw)
                    .map_err(|e| args::usage(format!("invalid --params JSON: {e}")))?;
            }
            a if a.starts_with('-') => return Err(unknown_flag(a)),
            a => pos.push(a.to_string()),
        }
    }
    if pos.len() < 2 {
        return Err(args::usage("block call <id> <method> [--params JSON]"));
    }
    let v = ctx.call(
        "block.call",
        json!({ "id": pos[0], "method": pos[1], "params": params }),
    )?;
    ctx.print(&v, |v| serde_json::to_string_pretty(v).unwrap_or_default());
    Ok(0)
}

fn cmd_paradigm(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    if rest.len() < 2 {
        return Err(args::usage("block paradigm <id> <tui|gui>"));
    }
    let v = ctx.call("block.paradigm", json!({ "id": rest[0], "paradigm": rest[1] }))?;
    ctx.print(&v, |v| {
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let par = v.get("paradigm").and_then(|x| x.as_str()).unwrap_or("");
        format!("{id} -> {par}")
    });
    Ok(0)
}

fn cmd_register(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let url = rest.first().ok_or_else(|| args::usage("block register <http://127.0.0.1:PORT>"))?;
    let v = ctx.call("block.register", json!({ "url": url }))?;
    ctx.print(&v, |v| {
        let name = v
            .pointer("/provider/name")
            .and_then(|x| x.as_str())
            .unwrap_or("provider");
        let n = v
            .get("types")
            .and_then(|x| x.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        format!("registered {name} ({n} block type(s))")
    });
    Ok(0)
}

fn cmd_unregister(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let url = rest.first().ok_or_else(|| args::usage("block unregister <url>"))?;
    let v = ctx.call("block.unregister", json!({ "url": url }))?;
    ctx.print(&v, |_| format!("unregistered {url}"));
    Ok(0)
}

fn cmd_reload(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let url = rest.first().cloned();
    let req = match url {
        Some(u) => json!({ "url": u }),
        None => json!({}),
    };
    let v = ctx.call("block.reload", req)?;
    ctx.print(&v, |v| {
        let arr = v.get("reloaded").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        if arr.is_empty() {
            return "no providers to reload".into();
        }
        arr.iter()
            .map(|r| {
                let u = r.get("url").and_then(|x| x.as_str()).unwrap_or("");
                let ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                if ok {
                    format!("reloaded {u}")
                } else {
                    let err = r.get("error").and_then(|x| x.as_str()).unwrap_or("error");
                    format!("failed {u}: {err}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    Ok(0)
}

fn cmd_close(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let id = rest.first().ok_or_else(|| args::usage("block close <id>"))?;
    let v = ctx.call("block.close", json!({ "id": id }))?;
    ctx.print(&v, |_| format!("closed {id}"));
    Ok(0)
}

fn cmd_server_info(ctx: &mut Ctx) -> RpcResult<i32> {
    let v = ctx.call("block.server_info", json!({}))?;
    ctx.print(&v, |v| serde_json::to_string_pretty(v).unwrap_or_default());
    Ok(0)
}

/// Interactive TUI attach for a custom block (renders frames in raw terminal mode,
/// forwards keys to `block.key`, detaches on Ctrl+Q or Ctrl+\).
fn cmd_attach(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let id = rest.first().ok_or_else(|| args::usage("block attach <id>"))?.clone();
    let _raw = crate::tty::Raw::on();
    let mut stdout = std::io::stdout();
    let mut stdin = std::io::stdin();
    let _ = write!(stdout, "\x1b[?1049h\x1b[?25l");
    let _ = stdout.flush();

    let result = (|| -> RpcResult<i32> {
        loop {
            let (cols, rows) = crate::tty::size();
            let frame = ctx.call(
                "block.draw",
                json!({ "id": id, "cols": cols, "rows": rows, "focused": true }),
            )?;
            let rendered = format_tui_frame(&frame);
            let _ = write!(stdout, "\x1b[H\x1b[2J{rendered}");
            let _ = stdout.flush();

            let mut buf = [0u8; 8];
            let n = stdin.read(&mut buf).map_err(|e| RpcError::internal(e.to_string()))?;
            if n == 0 {
                break;
            }
            // Detach on Ctrl+Q (0x11) or Ctrl+\ (0x1c).
            if buf[0] == 0x11 || buf[0] == 0x1c {
                break;
            }
            let (key, text) = decode_raw_key(&buf[..n]);
            let _ = ctx.call(
                "block.key",
                json!({ "id": id, "key": key, "modifiers": [], "text": text }),
            );
        }
        Ok(0)
    })();

    let _ = write!(stdout, "\x1b[?25h\x1b[?1049l");
    let _ = stdout.flush();
    result
}

fn decode_raw_key(bytes: &[u8]) -> (String, Option<String>) {
    match bytes {
        [b'\r'] | [b'\n'] => ("Enter".into(), None),
        [0x7f] | [0x08] => ("Backspace".into(), None),
        [b'\t'] => ("Tab".into(), None),
        [0x1b] => ("Escape".into(), None),
        [0x1b, b'[', b'A'] => ("ArrowUp".into(), None),
        [0x1b, b'[', b'B'] => ("ArrowDown".into(), None),
        [0x1b, b'[', b'C'] => ("ArrowRight".into(), None),
        [0x1b, b'[', b'D'] => ("ArrowLeft".into(), None),
        [b] if *b >= 0x20 && *b < 0x7f => {
            let s = (*b as char).to_string();
            (s.clone(), Some(s))
        }
        _ => {
            let s = String::from_utf8_lossy(bytes).into_owned();
            (s.clone(), Some(s))
        }
    }
}

pub fn format_tui_frame(v: &Value) -> String {
    if let Some(ansi) = v.get("ansi").and_then(|x| x.as_str()) {
        return ansi.to_string();
    }
    let mut out = String::new();
    if let Some(lines) = v.get("lines").and_then(|x| x.as_array()) {
        for line in lines {
            if let Some(spans) = line.get("spans").and_then(|x| x.as_array())
                && !spans.is_empty()
            {
                for sp in spans {
                    let bold = sp.get("bold").and_then(|x| x.as_bool()).unwrap_or(false);
                    let dim = sp.get("dim").and_then(|x| x.as_bool()).unwrap_or(false);
                    let inverse = sp.get("inverse").and_then(|x| x.as_bool()).unwrap_or(false);
                    if bold {
                        out.push_str("\x1b[1m");
                    }
                    if dim {
                        out.push_str("\x1b[2m");
                    }
                    if inverse {
                        out.push_str("\x1b[7m");
                    }
                    if let Some(t) = sp.get("text").and_then(|x| x.as_str()) {
                        out.push_str(t);
                    }
                    if bold || dim || inverse {
                        out.push_str("\x1b[0m");
                    }
                }
                out.push_str("\r\n");
                continue;
            }
            if let Some(t) = line.get("text").and_then(|x| x.as_str()) {
                out.push_str(t);
            }
            out.push_str("\r\n");
        }
    }
    if let Some(prompt) = v.get("prompt").and_then(|x| x.as_object()) {
        let label = prompt.get("label").and_then(|x| x.as_str()).unwrap_or(">");
        let val = prompt.get("value").and_then(|x| x.as_str()).unwrap_or("");
        out.push_str(&format!("\x1b[1m{label}\x1b[0m {val}\r\n"));
    }
    if let Some(status) = v.get("status_bar").and_then(|x| x.as_str()) {
        out.push_str(&format!("\x1b[7m{status}\x1b[0m"));
    }
    out
}
