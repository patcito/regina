//! The request/response API (COMPAT A): routing, permissions, dispatch.

pub mod agent;
pub mod agent_theme;
pub mod blocks;
pub mod files;
pub mod listing;
pub mod paths;
pub mod project;
pub mod server;
pub mod telegram;
pub mod terminal;

use crate::conn::Conn;
use crate::core::Core;
use regina_proto::{RpcError, RpcResult};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// One call: who made it and on which connection.
pub struct Ctx {
    pub core: Arc<Core>,
    pub conn: Arc<Conn>,
    pub id: Option<Value>,
    /// Channels to start once the reply is out (attach, subscribe).
    after: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    plain_sub: Mutex<Option<Arc<crate::events::Sub>>>,
    /// Fires when the client cancels this call (`$/cancelRequest`).
    pub cancel: Arc<Notify>,
}

impl Ctx {
    pub fn new(core: Arc<Core>, conn: Arc<Conn>, id: Option<Value>) -> Ctx {
        let cancel = Arc::new(Notify::new());
        if let Some(id) = &id {
            conn.cancels.lock().unwrap().insert(id.to_string(), cancel.clone());
        }
        Ctx { core, conn, id, after: Mutex::new(Vec::new()), plain_sub: Mutex::new(None), cancel }
    }

    pub fn after_reply(&self) {
        if let Some(id) = &self.id {
            self.conn.cancels.lock().unwrap().remove(&id.to_string());
        }
        for f in std::mem::take(&mut *self.after.lock().unwrap()) {
            f();
        }
    }

    pub fn on_reply(&self, f: impl FnOnce() + Send + 'static) {
        self.after.lock().unwrap().push(Box::new(f));
    }

    pub fn set_plain_sub(&self, s: Arc<crate::events::Sub>) {
        *self.plain_sub.lock().unwrap() = Some(s);
    }

    pub fn take_plain_sub(&self) -> Option<Arc<crate::events::Sub>> {
        self.plain_sub.lock().unwrap().take()
    }

    pub fn framed(&self) -> bool {
        self.conn.framed()
    }

    /// A core that dialed in (M6).
    pub fn peer(&self) -> Option<String> {
        self.conn.info.lock().unwrap().peer_name.clone()
    }

    /// Resolves when the call is cancelled or the client goes away.
    pub async fn cancelled(&self) {
        tokio::select! {
            _ = self.cancel.notified() => {}
            _ = self.conn.gone.notified() => {}
        }
    }
}

/// `$/cancelRequest {id}`.
pub fn cancel(conn: &Conn, id: &Value) {
    if let Some(n) = conn.cancels.lock().unwrap().get(&id.to_string()) {
        n.notify_waiters();
        n.notify_one();
    }
}

/// What a read-only key may call (D8).
const READ_ONLY: &[&str] = &[
    "hello", "server.status", "templates.list", "terminal.list", "terminal.get", "terminal.read", "terminal.attach",
    "terminal.wait", "doc.get", "events.subscribe", "machine.list", "rpc.discover",
    "block.types", "block.list", "block.get", "block.draw", "block.render",
];

pub async fn dispatch(ctx: &Ctx, method: &str, params: Value) -> RpcResult {
    if !params.is_object() {
        return Err(RpcError::invalid("params must be an object"));
    }
    if ctx.conn.read_only && !READ_ONLY.contains(&method) {
        return Err(RpcError::new("forbidden", format!("{method}: this client's key is read-only")));
    }
    // Calls that belong to another machine go there (M5).
    if let Some(r) = crate::machines::route(ctx, method, &params).await {
        return r;
    }
    let p = &params;
    match method {
        "hello" => server::hello(ctx, p).await,
        "server.status" => server::status(ctx).await,
        "server.whoami" => server::whoami(ctx, p).await,
        "server.clients" => server::clients(ctx).await,
        "server.stop" => server::stop(ctx).await,
        "server.restart" => server::restart(ctx, p).await,
        "server.import_previous" => server::import_previous(ctx).await,
        "rpc.discover" => Ok(regina_proto::openrpc()),
        "templates.list" => agent::templates_list(ctx).await,
        "terminal.run" => terminal::run(ctx, p).await,
        "terminal.list" => terminal::list(ctx, p).await,
        "terminal.get" => terminal::get(ctx, p).await,
        "terminal.describe" => terminal::describe(ctx, p).await,
        "terminal.process" => terminal::process(ctx, p).await,
        "terminal.kill" => terminal::kill(ctx, p).await,
        "terminal.rm" => terminal::rm(ctx, p).await,
        "terminal.keep" => terminal::keep(ctx, p).await,
        "terminal.label" => terminal::label(ctx, p).await,
        "terminal.rename" => terminal::rename(ctx, p).await,
        "terminal.read" => terminal::read(ctx, p).await,
        "terminal.attach" => terminal::attach(ctx, p).await,
        "terminal.ports" => terminal::ports(ctx, p).await,
        "terminal.complete" => terminal::complete(ctx, p).await,
        "terminal.paths" => paths::paths(ctx, p).await,
        "terminal.send" => agent::send(ctx, p).await,
        "terminal.wait" => agent::wait(ctx, p).await,
        "terminal.command" => agent::command(ctx, p).await,
        "terminal.keys" => agent::keys(ctx, p).await,
        "terminal.mouse" => agent::mouse(ctx, p).await,
        "terminal.interrupt" => agent::interrupt(ctx, p).await,
        "terminal.notify" => agent::notify(ctx, p).await,
        "terminal.put" => files::put(ctx, p).await,
        "terminal.put_begin" => files::put_begin(ctx, p).await,
        "terminal.put_chunk" => files::put_chunk(ctx, p).await,
        "terminal.put_finish" => files::put_finish(ctx, p).await,
        "terminal.put_abort" => files::put_abort(ctx, p).await,
        "machine.exec" => files::exec(ctx, p).await,
        "project.icon" => project::icon(ctx, p).await,
        "agent.theme" => agent_theme::theme(ctx, p).await,
        "telegram.status" => telegram::status(ctx).await,
        "telegram.general.set" => telegram::general_set(ctx, p).await,
        "telegram.link.get" => telegram::link_get(ctx, p).await,
        "telegram.link.set" => telegram::link_set(ctx, p).await,
        "telegram.link.clear" => telegram::link_clear(ctx, p).await,
        "telegram.link.mute" => telegram::link_mute(ctx, p).await,
        "telegram.link.approve" => telegram::link_approve(ctx, p).await,
        "telegram.link.test" => telegram::link_test(ctx, p).await,
        "file.read" => files::read(ctx, p).await,
        "file.read_bytes" => files::read_bytes(ctx, p).await,
        "file.write" => files::write(ctx, p).await,
        "file.write_bytes" => files::write_bytes(ctx, p).await,
        "file.edit" => files::edit(ctx, p).await,
        "file.copy" => files::copy(ctx, p).await,
        "file.list" => listing::list(ctx, p).await,
        "block.register" => blocks::register(ctx, p).await,
        "block.unregister" => blocks::unregister(ctx, p).await,
        "block.types" => blocks::types(ctx).await,
        "block.list" => blocks::list(ctx).await,
        "block.new" => blocks::new_block(ctx, p).await,
        "block.get" => blocks::get(ctx, p).await,
        "block.draw" => blocks::draw(ctx, p).await,
        "block.render" => blocks::render(ctx, p).await,
        "block.key" => blocks::key(ctx, p).await,
        "block.input" => blocks::input(ctx, p).await,
        "block.action" => blocks::action(ctx, p).await,
        "block.call" => blocks::call(ctx, p).await,
        "block.paradigm" => blocks::paradigm(ctx, p).await,
        "block.reload" => blocks::reload(ctx, p).await,
        "block.close" => blocks::close(ctx, p).await,
        "block.server_info" => blocks::server_info(ctx).await,
        "doc.get" => files::doc_get(ctx, p).await,
        "doc.set" => files::doc_set(ctx, p).await,
        "events.subscribe" => server::subscribe(ctx, p).await,
        "notes" | "$/orphaned" => agent::from_peer(ctx, method, p).await,
        m if m.starts_with("machine.") || m.starts_with("forward.") || m == "tunnel.open" => {
            crate::machines::call(ctx, method, p).await
        }
        _ => Err(regina_proto::rpc::unknown_method(method)),
    }
}

// ------------------------------------------------------------- params

pub fn str_param<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(RpcError::invalid(format!("{k} must be a string"))),
    }
}

pub fn need_str<'a>(p: &'a Value, k: &str) -> Result<&'a str, RpcError> {
    str_param(p, k)?.ok_or_else(|| RpcError::invalid(format!("missing {k}")))
}

pub fn bool_param(p: &Value, k: &str) -> Result<bool, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(RpcError::invalid(format!("{k} must be true or false"))),
    }
}

pub fn u64_param(p: &Value, k: &str) -> Result<Option<u64>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| RpcError::invalid(format!("{k} must be a whole number >= 0"))),
    }
}

/// Seconds as a number (integer or fraction) in ms.
pub fn secs_param(p: &Value, k: &str) -> Result<Option<u64>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(f) if f >= 0.0 && f.is_finite() => Ok(Some((f * 1000.0) as u64)),
            _ => Err(RpcError::invalid(format!("{k} must be a number of seconds >= 0"))),
        },
    }
}

pub fn strings_param(p: &Value, k: &str) -> Result<Option<Vec<String>>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(String::from).ok_or_else(|| RpcError::invalid(format!("{k} must be a list of strings"))))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(RpcError::invalid(format!("{k} must be a list of strings"))),
    }
}

/// The terminal a call names (local only; machine paths were routed before).
pub fn target(ctx: &Ctx, p: &Value) -> Result<Arc<crate::term::Term>, RpcError> {
    let t = need_str(p, "terminal")?;
    let t = crate::machines::local_part(&ctx.core, t).unwrap_or(t);
    ctx.core.find(t)
}
