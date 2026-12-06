//! Commands that need no terminal: exec, file read|write|edit, cp, forward.

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::terminal::{absolute, logical_cwd, no_extra};
use base64::Engine;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{Read, Write};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_STDIN: usize = 8 << 20;

fn b64(s: &Value) -> Vec<u8> {
    B64.decode(s.as_str().unwrap_or("")).unwrap_or_default()
}

/// Reads stdin, refusing more than `max` bytes.
fn read_stdin(max: usize) -> RpcResult<Vec<u8>> {
    let mut buf = Vec::new();
    std::io::stdin().take(max as u64 + 1).read_to_end(&mut buf).map_err(|e| RpcError::new("io", format!("cannot read stdin: {e}")))?;
    if buf.len() > max {
        return Err(RpcError::new("too_big", format!("more than {max} bytes on stdin")));
    }
    Ok(buf)
}

/// `on` and `cwd` for a path argument: relative paths here start where rgn runs.
fn place(params: &mut Value, on: Option<&str>, cwd: Option<&str>) {
    if let Some(m) = on {
        params["on"] = m.into();
    }
    match (cwd, on) {
        (Some(c), None) => params["cwd"] = absolute(c).into(),
        (Some(c), Some(_)) => params["cwd"] = c.into(),
        (None, None) => params["cwd"] = logical_cwd().into(),
        (None, Some(_)) => {}
    }
}

/// The exit code of an exec result (C2).
pub fn exec_code(v: &Value) -> i32 {
    if v["timed_out"] == true {
        return 124;
    }
    match (v["code"].as_i64(), v["signal"].as_i64()) {
        (Some(c), _) => c as i32,
        (None, Some(s)) => 128 + s as i32,
        _ => 1,
    }
}

pub fn main(ctx: &mut Ctx, cmd: &str, rest: &[String]) -> RpcResult<i32> {
    match cmd {
        "exec" => exec(ctx, rest),
        "file" => {
            let sub = rest.first().map(String::as_str).unwrap_or("");
            let rest = rest.get(1..).unwrap_or(&[]);
            match sub {
                "read" => file_read(ctx, rest),
                "write" => file_write(ctx, rest),
                "edit" => file_edit(ctx, rest),
                "" => Err(usage("'rgn file' requires a subcommand: read, write or edit")),
                s => Err(usage(format!("unrecognized subcommand '{s}'"))),
            }
        }
        "cp" => cp(ctx, rest),
        _ => forward(ctx, rest),
    }
}

fn exec(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("on", None, Value), ("cwd", None, Value), ("env", None, Value), ("timeout", None, Value), ("stdin", Some('i'), Flag)], true)?;
    if p.pos.is_empty() {
        return Err(usage("the following required arguments were not provided: <ARGV>..."));
    }
    let mut params = json!({"argv": p.pos});
    place(&mut params, p.value("on"), p.value("cwd"));
    if !p.all("env").is_empty() {
        params["env"] = Value::Object(args::kv_map(&p.all("env"), "env")?);
    }
    if let Some(t) = p.num::<f64>("timeout")? {
        params["timeout"] = t.into();
    }
    if p.has("stdin") {
        params["input"] = B64.encode(read_stdin(MAX_STDIN)?).into();
    }
    let v = ctx.call("machine.exec", params)?;
    if p.has("json") {
        println!("{v}");
        return Ok(0);
    }
    let (mut o, mut e) = (std::io::stdout(), std::io::stderr());
    let _ = o.write_all(&b64(&v["stdout"]));
    let _ = o.flush();
    let _ = e.write_all(&b64(&v["stderr"]));
    if v["truncated"] == true {
        let _ = writeln!(e, "[rgn] output truncated");
    }
    if v["timed_out"] == true {
        let _ = writeln!(e, "[rgn] timed out: it and what it started were ended");
    }
    Ok(exec_code(&v))
}

const PLACE: [args::Opt; 2] = [("on", None, Value), ("cwd", None, Value)];

fn file_read(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[PLACE[0], PLACE[1], ("offset", None, Value), ("limit", None, Value), ("bytes", None, Flag)], false)?;
    no_extra(&p.pos, 1)?;
    let path = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <PATH>"))?;
    let mut params = json!({"path": path});
    place(&mut params, p.value("on"), p.value("cwd"));
    let mut c = ctx.client()?;
    let mut o = std::io::stdout();
    if p.has("bytes") {
        let mut offset = p.num::<u64>("offset")?.unwrap_or(0);
        loop {
            params["offset"] = offset.into();
            params["limit"] = (1u64 << 20).into();
            let v = c.call("file.read_bytes", params.clone())?;
            let data = b64(&v["data"]);
            o.write_all(&data).map_err(|e| RpcError::new("io", e.to_string()))?;
            offset += data.len() as u64;
            if v["eof"] == true || data.is_empty() {
                break;
            }
        }
        let _ = o.flush();
        return Ok(0);
    }
    if let Some(n) = p.num::<u64>("offset")? {
        params["offset"] = n.into();
    }
    if let Some(n) = p.num::<u64>("limit")? {
        params["limit"] = n.into();
    }
    let v = c.call("file.read", params)?;
    if p.has("json") {
        println!("{v}");
    } else {
        let _ = o.write_all(v["text"].as_str().unwrap_or("").as_bytes());
    }
    Ok(0)
}

fn file_write(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &PLACE, false)?;
    no_extra(&p.pos, 1)?;
    let path = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <PATH>"))?;
    let data = read_stdin(usize::MAX - 1)?;
    let mut params = json!({"path": path});
    place(&mut params, p.value("on"), p.value("cwd"));
    let v = if data.len() <= 8 << 20 {
        params["data"] = B64.encode(&data).into();
        ctx.call("file.write", params)?
    } else {
        // Big files go in pieces under a transfer name.
        let mut c = ctx.client()?;
        let transfer = regina_core::store::random_hex(16);
        params["transfer"] = transfer.into();
        let mut last = json!({});
        let pieces: Vec<&[u8]> = data.chunks(1 << 20).collect();
        for (i, piece) in pieces.iter().enumerate() {
            params["offset"] = ((i as u64) << 20).into();
            params["data"] = B64.encode(piece).into();
            params["last"] = (i + 1 == pieces.len()).into();
            last = c.call("file.write_bytes", params.clone())?;
        }
        last
    };
    ctx.print(&v, |v| format!("wrote {} bytes to {}", v["bytes"], v["path"].as_str().unwrap_or("")));
    Ok(0)
}

fn file_edit(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[PLACE[0], PLACE[1], ("old", None, Value), ("new", None, Value)], false)?;
    no_extra(&p.pos, 1)?;
    let path = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <PATH>"))?;
    let (old, new) = (p.all("old"), p.all("new"));
    if old.is_empty() || old.len() != new.len() {
        return Err(usage("give --old and --new in pairs"));
    }
    let edits: Vec<Value> = old.iter().zip(&new).map(|(o, n)| json!({"old": o, "new": n})).collect();
    let mut params = json!({"path": path, "edits": edits});
    place(&mut params, p.value("on"), p.value("cwd"));
    let v = ctx.call("file.edit", params)?;
    ctx.print(&v, |v| format!("edited {}", v["path"].as_str().unwrap_or("")));
    Ok(0)
}

/// `machine:path` or a local path.
pub fn file_at(s: &str) -> Value {
    if let Some((m, path)) = s.split_once(':')
        && !m.is_empty()
        && !m.contains('/')
        && !(m.len() == 1 && cfg!(windows))
    {
        return json!({"path": path, "on": m});
    }
    json!({"path": absolute(s)})
}

fn cp(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[], false)?;
    no_extra(&p.pos, 2)?;
    let (Some(from), Some(to)) = (p.pos(0), p.pos(1)) else {
        return Err(usage("the following required arguments were not provided: <FROM> <TO>"));
    };
    let mut dest = file_at(to);
    if to.ends_with('/')
        && let Some(s) = dest["path"].as_str()
        && !s.ends_with('/')
    {
        dest["path"] = format!("{s}/").into();
    }
    let v = ctx.call("file.copy", json!({"from": file_at(from), "to": dest}))?;
    ctx.print(&v, |v| format!("copied {} bytes to {}", v["bytes"], v["path"].as_str().unwrap_or("")));
    Ok(0)
}

fn forward(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let rest = rest.get(1..).unwrap_or(&[]);
    let line = |f: &Value| {
        let state = match (f["state"].as_str(), f["reason"].as_str()) {
            (Some(s), Some(r)) => format!("  {s}: {r}"),
            (Some(s), None) => format!("  {s}"),
            _ => String::new(),
        };
        let saved = if f["persist"] == false { "  (not saved)" } else { "" };
        format!("{}  ->  {} port {}  ({} connections){state}{saved}", f["url"].as_str().unwrap_or(""), f["machine"].as_str().unwrap_or(""), f["port"], f["connections"])
    };
    match sub {
        "add" => {
            let p = args::parse(rest, &[("on", None, Value), ("host", None, Value), ("local", None, Value), ("no-persist", None, Flag)], false)?;
            no_extra(&p.pos, 1)?;
            let (Some(on), Some(port)) = (p.value("on"), p.pos(0)) else {
                return Err(usage("the following required arguments were not provided: --on <MACHINE> <PORT>"));
            };
            let port: u16 = port.parse().map_err(|_| usage(format!("invalid value '{port}' for '<PORT>'")))?;
            let mut params = json!({"on": on, "port": port});
            if let Some(h) = p.value("host") {
                params["host"] = h.into();
            }
            // The local address (127.0.0.1, ::1 or localhost), as the API takes it.
            if let Some(l) = p.value("local") {
                params["local"] = l.into();
            }
            if p.has("no-persist") {
                params["persist"] = false.into();
            }
            let v = ctx.call("forward.add", params)?;
            ctx.print(&v, |v| v["url"].as_str().unwrap_or("").to_string());
        }
        "ls" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 0)?;
            let v = ctx.call("forward.list", json!({}))?;
            ctx.print(&v, |v| v["forwards"].as_array().into_iter().flatten().map(line).collect::<Vec<_>>().join("\n"));
        }
        "rm" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 1)?;
            let l = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <LOCAL>"))?;
            let l: u16 = l.parse().map_err(|_| usage(format!("invalid value '{l}' for '<LOCAL>'")))?;
            let v = ctx.call("forward.rm", json!({"local": l}))?;
            ctx.print(&v, |v| format!("stopped {}", v["url"].as_str().unwrap_or("")));
        }
        "" => return Err(usage("'rgn forward' requires a subcommand: add, ls or rm")),
        s => return Err(usage(format!("unrecognized subcommand '{s}'"))),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_codes() {
        assert_eq!(exec_code(&json!({"code": 7, "signal": null, "timed_out": false})), 7);
        assert_eq!(exec_code(&json!({"code": null, "signal": 15, "timed_out": false})), 143);
        assert_eq!(exec_code(&json!({"code": null, "signal": 9, "timed_out": true})), 124);
        assert_eq!(exec_code(&json!({"code": null, "signal": null, "timed_out": false})), 1);
    }

    #[test]
    fn copy_sides() {
        assert_eq!(file_at("vps:/etc/x"), json!({"path": "/etc/x", "on": "vps"}));
        assert_eq!(file_at("/a/b:c"), json!({"path": "/a/b:c"}));
    }
}
