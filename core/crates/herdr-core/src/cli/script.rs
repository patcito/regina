//! `rgn script`: Lua 5.4 over the API, on the client connection the CLI uses.
//! Nothing here runs in the core. The `rgn` table is made in `script.lua`.

use super::{caller, from_here};
use crate::client;
use crate::paths::Paths;
use crate::platform::Stream;
use crate::rpc::RpcError;
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, UserData, UserDataMethods, Value as LuaValue};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const PRELUDE: &str = include_str!("script.lua");

/// CLI command names that read better in a script, and the method each is.
pub const ALIASES: &[(&str, &str)] = &[
    ("run", "terminal.run"),
    ("ls", "terminal.list"),
    ("get", "terminal.get"),
    ("kill", "terminal.kill"),
    ("rm", "terminal.rm"),
    ("label", "terminal.label"),
    ("keep", "terminal.keep"),
    ("send", "terminal.send"),
    ("wait", "terminal.wait"),
    ("keys", "terminal.keys"),
    ("interrupt", "terminal.interrupt"),
    ("read", "terminal.read"),
    ("exec", "machine.exec"),
    ("schema", "rpc.discover"),
];

/// Nested deeper than this is a table that contains itself.
const MAX_DEPTH: usize = 128;

/// Events a subscription holds for a script that is busy elsewhere.
const QUEUE: usize = 256;

/// `rgn script [--on m] (-e CODE | FILE) [ARGS...]`: runs it; a core error the
/// script does not catch is the command's error, with that error's exit code.
pub(super) fn script(
    paths: &Paths,
    code: Option<String>,
    on: Option<String>,
    args: Vec<String>,
) -> Result<(), RpcError> {
    let (name, source, args) = match code {
        Some(code) => ("=(command line)".to_string(), code, args),
        None => {
            let mut args = args.into_iter();
            let file = args.next().ok_or_else(|| {
                RpcError::new("usage", "no script given", "rgn script <file.lua> [args...], or rgn script -e '<code>'")
            })?;
            let source = if file == "-" {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).map(|_| s)
            } else {
                std::fs::read_to_string(&file)
            }
            .map_err(|e| RpcError::new("usage", format!("cannot read {file}: {e}"), ""))?;
            (format!("@{file}"), source, args.collect())
        }
    };
    let api = Rc::new(Client { paths: paths.clone(), on, conn: RefCell::new(None), accepts: Default::default() });
    let lua = Lua::new();
    let run = || -> mlua::Result<Option<RpcError>> {
        let (hc, runner) = load(&lua, api.on.clone(), api.clone())?;
        // `rgn` in scripts, and `hc` as scripts written before the rename call it.
        for name in crate::platform::CLI_NAMES {
            lua.globals().set(name, hc.clone())?;
        }
        let arg = lua.create_table()?;
        arg.raw_set(0, name.trim_start_matches(['@', '=']))?;
        for (i, a) in args.iter().enumerate() {
            arg.raw_set(i + 1, a.as_str())?;
        }
        lua.globals().set("arg", arg)?;
        let main = lua.load(without_shebang(&source)).set_name(name.clone()).into_function()?;
        let mut call = MultiValue::new();
        call.push_back(LuaValue::Function(main));
        for a in &args {
            call.push_back(LuaValue::String(lua.create_string(a)?));
        }
        let (kind, message, hint): (Option<String>, Option<String>, Option<String>) = runner.call(call)?;
        Ok(kind.map(|kind| RpcError::new(&kind, message.unwrap_or_default(), hint.unwrap_or_default())))
    };
    match run() {
        Ok(None) => Ok(()),
        Ok(Some(err)) => Err(err),
        Err(e) => Err(RpcError::new("script", e.to_string(), "")),
    }
}

/// `#!/usr/bin/env -S rgn script` stays a comment (lua does the same for files).
fn without_shebang(source: &str) -> String {
    match source.strip_prefix("#!") {
        Some(rest) => rest.find('\n').map_or(String::new(), |i| rest[i..].to_string()),
        None => source.to_string(),
    }
}

/// What a script talks to: the API, as `rgn` would call it.
trait Api {
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError>;
    fn subscribe(&self, params: Value) -> Result<(Sub, Value), RpcError>;
}

/// The CLI's own connection, opened on the first call.
struct Client {
    paths: Paths,
    on: Option<String>,
    conn: RefCell<Option<Stream>>,
    accepts: std::sync::OnceLock<BTreeMap<String, BTreeSet<String>>>,
}

impl Api for Client {
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        if method == "terminal.attach" {
            return Err(RpcError::new(
                "usage",
                "attach takes over a terminal: not a call a script makes",
                "rgn attach",
            ));
        }
        let params = prepare(self.accepts.get_or_init(accepts), method, params, self.on.as_deref(), &caller);
        let mut conn = self.conn.borrow_mut();
        if conn.is_none() {
            *conn = Some(client::connect_or_start(&self.paths)?);
        }
        let stream = conn.as_ref().expect("connected");
        let result = client::call(stream, method, params).map_err(|e| client::explain_closed(&self.paths, e));
        if result.as_ref().is_err_and(|e| e.kind == "unavailable") {
            *conn = None; // the next call connects (and starts the core) again
        }
        result
    }

    fn subscribe(&self, params: Value) -> Result<(Sub, Value), RpcError> {
        let stream = client::connect_or_start(&self.paths)?;
        let req = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe", "params": params});
        (&stream)
            .write_all(format!("{req}\n").as_bytes())
            .map_err(|e| RpcError::new("unavailable", e.to_string(), ""))?;
        // Bounded: a script that stops reading stops this reader, the socket fills, and the
        // core marks it behind (`missed`) instead of rgn holding every event in memory.
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let stream = Arc::new(stream);
        let reading = stream.clone();
        // One reader keeps its buffer: the reply and the first events can come in one read.
        std::thread::spawn(move || {
            for line in BufReader::new(&*reading).lines() {
                let Ok(msg) = line.map_err(drop).and_then(|l| serde_json::from_str::<Value>(&l).map_err(drop)) else {
                    break;
                };
                if msg["method"] == "heartbeat" {
                    continue; // the core saying it is there, not an event
                }
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        let reply = match rx.recv() {
            Ok(reply) => reply,
            Err(_) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return Err(RpcError::new("unavailable", "lost the core", ""));
            }
        };
        match reply.get("error") {
            Some(err) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                Err(RpcError::from_json(err))
            }
            None => Ok((Sub::new(rx, Some(stream)), reply["result"].clone())),
        }
    }
}

/// Every method's param names, from the published schema.
fn accepts() -> BTreeMap<String, BTreeSet<String>> {
    let (methods, _) = crate::api::discover();
    methods
        .iter()
        .map(|m| {
            let names = m["params"]["properties"].as_object().into_iter().flatten().map(|(k, _)| k.clone());
            (m["name"].as_str().unwrap_or_default().to_string(), names.collect())
        })
        .collect()
}

/// What the CLI adds to a call: `--on`'s machine and the caller where the
/// method takes them and the script did not say, and a folder here made whole.
fn prepare(
    accepts: &BTreeMap<String, BTreeSet<String>>,
    method: &str,
    params: Value,
    on: Option<&str>,
    caller: &dyn Fn() -> String,
) -> Value {
    let (Value::Object(mut p), Some(takes)) = (params.clone(), accepts.get(method)) else {
        return params;
    };
    if let Some(on) = on.filter(|_| takes.contains("on") && !p.contains_key("on")) {
        p.insert("on".into(), on.into());
    }
    if takes.contains("caller") && !p.contains_key("caller") {
        p.insert("caller".into(), caller().into());
    }
    if takes.contains("cwd") && p.get("on").is_none_or(Value::is_null) {
        let cwd = p.get("cwd").and_then(Value::as_str).map(String::from);
        if let Some(cwd) = from_here(cwd) {
            p.insert("cwd".into(), cwd.into());
        }
    }
    Value::Object(p)
}

/// A live subscription: what its reader thread received, in order.
struct Sub {
    rx: RefCell<Option<mpsc::Receiver<Value>>>,
    /// Its connection, shut on close so the reader ends now, not at the next event.
    stream: Option<Arc<Stream>>,
}

impl Sub {
    fn new(rx: mpsc::Receiver<Value>, stream: Option<Arc<Stream>>) -> Sub {
        Sub { rx: RefCell::new(Some(rx)), stream }
    }

    fn close(&self) {
        self.rx.borrow_mut().take();
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// A stream the script dropped without closing ends when Lua collects it.
impl Drop for Sub {
    fn drop(&mut self) {
        self.close();
    }
}

impl UserData for Sub {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        // recv(seconds?) -> event | nil, "timeout" | "closed"
        methods.add_method("recv", |lua, sub, timeout: Option<f64>| {
            let rx = sub.rx.borrow();
            let Some(rx) = rx.as_ref() else { return (LuaValue::Nil, "closed").into_lua_multi(lua) };
            let msg = match timeout {
                Some(s) => {
                    let duration = Duration::try_from_secs_f64(s.max(0.0))
                        .ok()
                        .filter(|d| Instant::now().checked_add(*d).is_some())
                        .ok_or_else(|| mlua::Error::runtime("event wait timeout is out of range"))?;
                    rx.recv_timeout(duration).map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => "timeout",
                        mpsc::RecvTimeoutError::Disconnected => "closed",
                    })
                }
                None => rx.recv().map_err(|_| "closed"),
            };
            match msg {
                Ok(msg) => (to_lua(lua, &event(msg))?, LuaValue::Nil).into_lua_multi(lua),
                Err(why) => (LuaValue::Nil, why).into_lua_multi(lua),
            }
        });
        methods.add_method("close", |_, sub, ()| {
            sub.close();
            Ok(())
        });
    }
}

/// A notification as a script sees it: the event, or `missed` with the
/// fresh snapshot as its data.
fn event(msg: Value) -> Value {
    match msg["method"].as_str() {
        Some("event") => msg["params"].clone(),
        Some(other) => serde_json::json!({"type": other, "data": msg["params"]}),
        None => serde_json::json!({"type": "unknown", "data": msg}),
    }
}

/// Makes the `rgn` table over `api`; returns it and the runner from the prelude.
fn load(lua: &Lua, on: Option<String>, api: Rc<dyn Api>) -> mlua::Result<(Table, Function)> {
    let raw = lua.create_table()?;
    let array_mt = lua.create_table()?;
    lua.set_named_registry_value("rgn.array", &array_mt)?;
    raw.set("array_mt", array_mt)?;
    raw.set("null", LuaValue::NULL)?;
    raw.set("on", on)?;
    raw.set("methods", lua.create_sequence_from(crate::api::METHOD_NAMES.iter().copied())?)?;
    raw.set("aliases", lua.create_table_from(ALIASES.iter().copied())?)?;
    let err = |lua: &Lua, e: RpcError| -> mlua::Result<MultiValue> {
        let t =
            to_lua(lua, &serde_json::json!({"kind": e.kind, "message": e.message, "hint": e.hint, "code": e.code}))?;
        (LuaValue::Nil, t).into_lua_multi(lua)
    };
    let calls = api.clone();
    raw.set(
        "call",
        lua.create_function(move |lua, (method, params): (String, LuaValue)| {
            match calls.call(&method, from_lua(lua, &params, 0)?) {
                Ok(r) => (to_lua(lua, &r)?,).into_lua_multi(lua),
                Err(e) => err(lua, e),
            }
        })?,
    )?;
    raw.set(
        "subscribe",
        lua.create_function(move |lua, params: LuaValue| match api.subscribe(from_lua(lua, &params, 0)?) {
            Ok((sub, snapshot)) => {
                (lua.create_userdata(sub)?, LuaValue::Nil, to_lua(lua, &snapshot)?).into_lua_multi(lua)
            }
            Err(e) => err(lua, e),
        })?,
    )?;
    let start = Instant::now();
    raw.set("now", lua.create_function(move |_, ()| Ok(start.elapsed().as_secs_f64()))?)?;
    raw.set(
        "sleep",
        lua.create_function(|_, s: f64| {
            if !s.is_finite() {
                return Err(mlua::Error::runtime("sleep duration is out of range"));
            }
            let duration = Duration::try_from_secs_f64(s.max(0.0))
                .ok()
                .filter(|d| Instant::now().checked_add(*d).is_some())
                .ok_or_else(|| mlua::Error::runtime("sleep duration is out of range"))?;
            std::thread::sleep(duration);
            Ok(())
        })?,
    )?;
    raw.set("json", lua.create_function(|lua, v: LuaValue| Ok(from_lua(lua, &v, 0)?.to_string()))?)?;
    raw.set("traceback", lua.create_function(|lua, msg: String| lua.traceback(Some(&msg), 2))?)?;
    lua.load(PRELUDE).set_name("=rgn").call(raw)
}

/// JSON to Lua: arrays keep a mark so they go back as arrays even when
/// empty, and null is `rgn.null`.
pub(crate) fn to_lua(lua: &Lua, v: &Value) -> mlua::Result<LuaValue> {
    Ok(match v {
        Value::Null => LuaValue::NULL,
        Value::Bool(b) => LuaValue::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => LuaValue::Integer(i),
            None => LuaValue::Number(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => LuaValue::String(lua.create_string(s)?),
        Value::Array(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                t.raw_set(i + 1, to_lua(lua, item)?)?;
            }
            t.set_metatable(Some(lua.named_registry_value("rgn.array")?))?;
            LuaValue::Table(t)
        }
        Value::Object(map) => {
            let t = lua.create_table_with_capacity(0, map.len())?;
            for (k, item) in map {
                t.raw_set(k.as_str(), to_lua(lua, item)?)?;
            }
            LuaValue::Table(t)
        }
    })
}

/// Lua to JSON: a marked table or a sequence 1..n is an array, any other
/// table an object (an empty one too: use `rgn.array()` for `[]`); integral
/// numbers are integers.
pub(crate) fn from_lua(lua: &Lua, v: &LuaValue, depth: usize) -> mlua::Result<Value> {
    if depth > MAX_DEPTH {
        return Err(mlua::Error::runtime("a table nested too deep (does it contain itself?)"));
    }
    Ok(match v {
        LuaValue::Nil => Value::Null,
        v if v.is_null() => Value::Null,
        LuaValue::Boolean(b) => Value::Bool(*b),
        LuaValue::Integer(i) => Value::from(*i),
        LuaValue::Number(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Value::from(*n as i64),
        LuaValue::Number(n) => serde_json::Number::from_f64(*n)
            .map(Value::Number)
            .ok_or_else(|| mlua::Error::runtime(format!("{n} is not a JSON number")))?,
        LuaValue::String(s) => Value::String(s.to_str()?.to_string()),
        LuaValue::Table(t) => {
            let marked =
                t.metatable().is_some_and(|mt| lua.named_registry_value::<Table>("rgn.array").is_ok_and(|a| a == mt));
            let n = t.raw_len();
            let count = t.pairs::<LuaValue, LuaValue>().count();
            if marked || (n > 0 && n == count) {
                (1..=n).map(|i| from_lua(lua, &t.raw_get::<LuaValue>(i)?, depth + 1)).collect::<mlua::Result<_>>()?
            } else {
                let mut map = Map::new();
                for pair in t.pairs::<LuaValue, LuaValue>() {
                    let (k, item) = pair?;
                    let key = match &k {
                        LuaValue::String(s) => s.to_str()?.to_string(),
                        LuaValue::Integer(i) => i.to_string(),
                        other => {
                            return Err(mlua::Error::runtime(format!("a {} key cannot be JSON", other.type_name())));
                        }
                    };
                    map.insert(key, from_lua(lua, &item, depth + 1)?);
                }
                Value::Object(map)
            }
        }
        other => return Err(mlua::Error::runtime(format!("a {} cannot be sent to the core", other.type_name()))),
    })
}

#[cfg(test)]
mod tests;
