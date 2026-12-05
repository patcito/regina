//! `rgn script <file.lua> [args]` / `-e '<code>'`: Lua 5.4 over the API.
//!
//! ```lua
//! local t = rgn.run("make test")            -- terminal.run (no wait)
//! local w = rgn.call("terminal.wait", {terminal = t.address})
//! rgn.events({terminal = t.address})        -- subscribe on a second connection
//! local e = rgn.wait_event(5)               -- next notification's params, or nil
//! print(rgn.args[1], arg[0])
//! ```

use crate::Ctx;
use crate::args::usage;
use crate::client::Client;
use mlua::{Lua, LuaSerdeExt, Value as LuaValue};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// Methods that take `on` (M5): `--on` fills it in unless the script names one.
const ON_METHODS: &[&str] =
    &["terminal.run", "machine.exec", "file.read", "file.write", "file.edit", "file.read_bytes", "file.write_bytes", "doc.get", "doc.set"];

fn lua_err(e: RpcError) -> mlua::Error {
    mlua::Error::RuntimeError(format!("{}: {}", e.kind, e.message))
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    // `-e CODE` and `--on M` come before the file; everything after the file is the script's.
    let (mut code, mut on, mut pos) = (None, None, Vec::new());
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if !pos.is_empty() || (code.is_some() && !a.starts_with('-')) {
            pos.push(a.clone());
        } else if a == "-e" {
            code = Some(rest.get(i + 1).cloned().ok_or_else(|| usage("a value is required for '-e <CODE>'"))?);
            i += 1;
        } else if a == "--on" {
            on = Some(rest.get(i + 1).cloned().ok_or_else(|| usage("a value is required for '--on <MACHINE>'"))?);
            i += 1;
        } else if a == "--json" {
        } else if a == "--" {
            pos.extend(rest[i + 1..].iter().cloned());
            break;
        } else if a.starts_with("--") {
            return Err(usage(format!("unexpected argument '{a}' found")));
        } else {
            pos.push(a.clone());
        }
        i += 1;
    }
    let (name, source, script_args) = match code {
        Some(c) => ("-e".to_string(), c, pos),
        None => {
            let Some(file) = pos.first().cloned() else {
                return Err(usage("give a script file (or - for stdin, or -e '<code>')"));
            };
            let src = if file == "-" {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| RpcError::new("io", e.to_string()))?;
                s
            } else {
                std::fs::read_to_string(&file).map_err(|e| RpcError::new("io", format!("cannot read {file}: {e}")))?
            };
            (file, src, pos[1..].to_vec())
        }
    };
    let client = Rc::new(RefCell::new(ctx.client()?));
    let paths = ctx.paths()?;
    run(client, paths.socket.clone(), on, &name, &source, &script_args).map_err(|e| RpcError::new("script", e.to_string()))?;
    Ok(0)
}

fn run(client: Rc<RefCell<Client>>, socket: std::path::PathBuf, on: Option<String>, name: &str, source: &str, args: &[String]) -> mlua::Result<()> {
    let lua = Lua::new();
    let rgn = lua.create_table()?;
    let call = {
        let client = client.clone();
        let on = on.clone();
        move |lua: &Lua, (method, params): (String, Option<LuaValue>)| -> mlua::Result<LuaValue> {
            let mut p: Value = match params {
                Some(v) if !v.is_nil() => lua.from_value(v)?,
                _ => json!({}),
            };
            if p.is_array() && p.as_array().is_some_and(Vec::is_empty) {
                p = json!({});
            }
            if let Some(m) = &on
                && ON_METHODS.contains(&method.as_str())
                && p.get("on").is_none()
            {
                p["on"] = m.clone().into();
            }
            let r = client.borrow_mut().call(&method, p).map_err(lua_err)?;
            lua.to_value(&r)
        }
    };
    let call_fn = lua.create_function(call.clone())?;
    rgn.set("call", call_fn)?;
    let run_fn = lua.create_function(move |lua: &Lua, (what, opts): (LuaValue, Option<LuaValue>)| {
        let mut p: Value = match opts {
            Some(v) if !v.is_nil() => lua.from_value(v)?,
            _ => json!({}),
        };
        if !p.is_object() {
            p = json!({});
        }
        match what {
            LuaValue::String(s) => p["line"] = s.to_str()?.to_string().into(),
            LuaValue::Table(_) => p["argv"] = lua.from_value(what)?,
            LuaValue::Nil => {}
            _ => return Err(mlua::Error::RuntimeError("rgn.run takes a command line or a table of words".into())),
        }
        if p.get("cwd").is_none() && p.get("on").is_none() {
            p["cwd"] = crate::terminal::logical_cwd().into();
        }
        let params = lua.to_value(&p)?;
        call(lua, ("terminal.run".into(), Some(params)))
    })?;
    rgn.set("run", run_fn)?;
    let events: Rc<RefCell<Option<Client>>> = Rc::new(RefCell::new(None));
    let ev = events.clone();
    rgn.set(
        "events",
        lua.create_function(move |lua: &Lua, params: Option<LuaValue>| {
            let p: Value = match params {
                Some(v) if !v.is_nil() => lua.from_value(v)?,
                _ => json!({}),
            };
            let p = if p.is_object() { p } else { json!({}) };
            let mut c = Client::connect(&socket).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            let snap = c.call("events.subscribe", p).map_err(lua_err)?;
            *ev.borrow_mut() = Some(c);
            lua.to_value(&snap)
        })?,
    )?;
    rgn.set(
        "wait_event",
        lua.create_function(move |lua: &Lua, secs: Option<f64>| {
            let mut slot = events.borrow_mut();
            let Some(c) = slot.as_mut() else {
                return Err(mlua::Error::RuntimeError("call rgn.events first".into()));
            };
            let ms = secs.map(|s| (s * 1000.0).clamp(0.0, i32::MAX as f64) as i32).unwrap_or(-1);
            let mut closed = false;
            match c.poll_raw_line(ms, &mut closed).map_err(lua_err)? {
                Some(line) => {
                    let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    let mut out = v["params"].clone();
                    if let Some(m) = v["method"].as_str()
                        && out.is_object()
                    {
                        out["method"] = m.into();
                    }
                    lua.to_value(&out)
                }
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    let argt = lua.create_table()?;
    argt.set(0, name)?;
    for (i, a) in args.iter().enumerate() {
        argt.set(i + 1, a.as_str())?;
    }
    rgn.set("args", lua.create_sequence_from(args.iter().map(String::as_str))?)?;
    lua.globals().set("rgn", rgn)?;
    lua.globals().set("arg", argt)?;
    lua.load(source).set_name(name).exec()
}
