//! hello, server.*, events.subscribe.

use super::{Ctx, bool_param, str_param, strings_param};
use crate::events::Filter;
use regina_proto::{FEATURES, GENERATION, RpcError, RpcResult, VERSION};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub async fn hello(ctx: &Ctx, p: &Value) -> RpcResult {
    if let Some(g) = p.get("generation").filter(|g| !g.is_null())
        && g.as_u64() != Some(GENERATION)
    {
        return Err(RpcError::new("unsupported_generation", format!("protocol generation {g} not supported"))
            .hint("this core speaks generation 1"));
    }
    let asked_framed = bool_param(p, "framed")?;
    let offered = strings_param(p, "features")?.unwrap_or_default();
    let mut core_hello = p.get("core").filter(|c| c.is_object());
    if core_hello.is_some() && ctx.conn.read_only {
        return Err(RpcError::new("forbidden", "a read-only key cannot dial in as a core"));
    }
    // Once framed, the connection's contract is settled: a later hello
    // answers with it and changes nothing (input contract, streams, client
    // kind, peer identity). Viewers already attached rely on it.
    let settled = ctx.conn.framed();
    let framed = settled || asked_framed;
    let direct_quic = ctx.conn.quic.is_some() && framed && core_hello.is_none();
    let mut features: Vec<Value> = FEATURES.iter().map(|f| json!(f)).collect();
    let (mixed, per_channel) = if settled {
        core_hello = None;
        let info = ctx.conn.info.lock().unwrap();
        (info.mixed_input, info.per_channel_streams)
    } else {
        (
            direct_quic && offered.iter().any(|f| f == "ordered_key_datagrams") && !offered.iter().any(|f| f == "stream_input_only"),
            direct_quic && offered.iter().any(|f| f == "per_channel_streams"),
        )
    };
    if mixed {
        features.push(json!("ordered_key_datagrams"));
    }
    if per_channel {
        features.push(json!("per_channel_streams"));
    }
    if !settled {
        let mut info = ctx.conn.info.lock().unwrap();
        if let Some(c) = str_param(p, "client")? {
            info.client = Some(c.to_string());
        }
        info.mixed_input = mixed;
        info.per_channel_streams = per_channel;
    }
    if let Some(c) = core_hello {
        crate::machines::register_peer(ctx, c, str_param(p, "calls_you")?)?;
        ctx.conn.info.lock().unwrap().client.get_or_insert_with(|| "core".into());
    }
    let core = &ctx.core;
    let (linger, user) = core.linger.lock().unwrap().clone();
    let mut r = json!({
        "generation": GENERATION, "version": VERSION, "core": core.core_info(), "framed": framed,
        "methods": regina_proto::methods(), "features": features, "host_id": core.host_id,
        "keeps_running_after_logout": linger, "logout_linger_user": user,
    });
    let d = core.direct.lock().unwrap().clone();
    if let (Some(a), Some(c)) = (d.quic_addr, d.cert_sha256) {
        r["quic_addr"] = json!(a);
        r["quic_cert_sha256"] = json!(c);
    }
    if let Some(k) = &ctx.conn.key {
        r["client"] = json!({"name": k, "read_only": ctx.conn.read_only});
    }
    Ok(r)
}

pub async fn status(ctx: &Ctx) -> RpcResult {
    let core = &ctx.core;
    let terms = core.terms();
    let (mut live, mut finished) = (0, 0);
    let mut per_holder: std::collections::HashMap<String, usize> = Default::default();
    for t in &terms {
        let st = t.lock();
        if st.rec.live() {
            live += 1;
        } else {
            finished += 1;
        }
        if let Some(h) = &st.holder {
            *per_holder.entry(h.instance.clone()).or_default() += 1;
        }
    }
    let holders: Vec<Value> = core
        .holders
        .lock()
        .unwrap()
        .iter()
        .filter(|h| h.alive.load(Ordering::Relaxed))
        .map(|h| h.info(per_holder.get(&h.instance).copied().unwrap_or(0)))
        .collect();
    let current = holders.iter().find(|h| h["current"] == true).cloned();
    let (linger, user) = core.linger.lock().unwrap().clone();
    let mut r = json!({
        "core": core.core_info(), "version": VERSION, "pid": core.pid,
        "uptime_ms": core.started.elapsed().as_millis() as u64, "live": live, "finished": finished,
        "holder": current, "holders": holders, "installed_by": core.installed_by,
        "keeps_running_after_logout": linger, "logout_linger_user": user,
    });
    let d = core.direct.lock().unwrap().clone();
    if let (Some(a), Some(c)) = (d.quic_addr, d.cert_sha256) {
        r["quic_addr"] = json!(a);
        r["quic_cert_sha256"] = json!(c);
    }
    if let Some(p) = core.previous.lock().unwrap().as_ref().filter(|_| terms.is_empty()) {
        r["previous_state"] = p.api();
    }
    Ok(r)
}

/// `server.import_previous` (H9): imports the previous server's state that
/// `server.status.previous_state` offers, with `rgn migrate` run beside this
/// core. This core hands over to the one that starts on the imported state.
pub async fn import_previous(ctx: &Ctx) -> RpcResult {
    let core = ctx.core.clone();
    let found = core.previous.lock().unwrap().clone();
    let Some(found) = found else {
        return Err(RpcError::not_found("no previous server state to import here"));
    };
    if !core.terms().is_empty() {
        return Err(RpcError::refused("this core has terminals of its own").hint("rgn migrate --from <dir> --force imports it anyway"));
    }
    let exe = std::env::current_exe().map_err(|e| RpcError::new("io", e.to_string()))?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(core.paths.core_log()).map_err(|e| RpcError::new("io", e.to_string()))?;
    let dir = found.dir.to_string_lossy().into_owned();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--json", "migrate", "--from", &dir, "--force"]).stdin(std::process::Stdio::null()).stdout(log.try_clone().map_err(|e| RpcError::new("io", e.to_string()))?).stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| RpcError::new("io", format!("cannot start the import: {e}")))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(json!({"importing": true, "from": dir}))
}

pub async fn whoami(ctx: &Ctx, _p: &Value) -> RpcResult {
    let core = &ctx.core;
    let hop = match ctx.conn.transport {
        "local" => json!({"kind": "local", "addr": core.paths.socket.to_string_lossy()}),
        t => json!({"kind": t, "addr": ctx.conn.peer}),
    };
    let (name, uid) = user();
    Ok(json!({
        "core": core.core_info(), "version": VERSION, "pid": core.pid, "host": crate::store::hostname(),
        "session": core.paths.session, "user": {"name": name, "uid": uid}, "route": [hop],
    }))
}

pub fn user() -> (String, u32) {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::getuid() };
        let name = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_else(|_| {
            let pw = unsafe { libc::getpwuid(uid) };
            if pw.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) }.to_string_lossy().into_owned() }
        });
        (name, uid)
    }
    #[cfg(not(unix))]
    (std::env::var("USERNAME").unwrap_or_default(), 0)
}

pub async fn clients(ctx: &Ctx) -> RpcResult {
    let core = &ctx.core;
    let mut out = Vec::new();
    let terms = core.terms();
    for c in core.connections() {
        if !c.framed() || std::ptr::eq(c.as_ref(), ctx.conn.as_ref()) && !c.framed() {
            continue;
        }
        let info = c.info.lock().unwrap().clone();
        let mut viewers = Vec::new();
        for t in &terms {
            let st = t.lock();
            for v in st.viewers.iter().filter(|v| v.conn_id == c.id) {
                viewers.push(v.view(&t.addr, None));
            }
        }
        out.push(json!({
            "id": c.id, "kind": if info.core.is_some() { Some("core".to_string()) } else { info.client.clone() },
            "transport": c.transport, "since_ms": crate::store::now_ms().saturating_sub(c.since_ms),
            "viewers": viewers, "subscriptions": c.subscriptions.load(Ordering::Relaxed),
            "machine": info.peer_name,
        }));
    }
    Ok(json!({"clients": out}))
}

pub async fn stop(ctx: &Ctx) -> RpcResult {
    let core = ctx.core.clone();
    if core.state.load(Ordering::Relaxed) == crate::core::RESTARTING {
        return Err(RpcError::unavailable("the core is restarting"));
    }
    crate::serve::stop(&core).await;
    let c = core.clone();
    ctx.on_reply(move || {
        c.shutdown.notify_one();
    });
    Ok(json!({"stopped": true}))
}

pub async fn restart(ctx: &Ctx, p: &Value) -> RpcResult {
    let core = ctx.core.clone();
    let env = match p.get("environment") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => {
            if !m.contains_key("PATH") {
                return Err(RpcError::invalid("environment needs PATH"));
            }
            Some(m.clone())
        }
        Some(_) => return Err(RpcError::invalid("environment must be an object of strings")),
    };
    if core.stopping() {
        return Err(RpcError::unavailable("the core is restarting"));
    }
    crate::serve::write_restart_env(&core, env);
    let c = core.clone();
    ctx.on_reply(move || {
        tokio::spawn(async move { crate::serve::handover(&c).await });
    });
    Ok(json!({"stopped": true}))
}

pub async fn subscribe(ctx: &Ctx, p: &Value) -> RpcResult {
    let core = &ctx.core;
    let mut f = Filter { peer: ctx.peer().is_some(), ..Default::default() };
    if let Some(t) = str_param(p, "terminal")? {
        f.terminal = Some(resolve_addr(ctx, t)?);
    }
    if let Some(t) = str_param(p, "children_of")? {
        f.children_of = Some(resolve_addr(ctx, t)?);
    }
    if let Some(l) = p.get("labels").and_then(Value::as_object) {
        for (k, v) in l {
            f.labels.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
        }
    }
    if let Some(d) = strings_param(p, "docs")? {
        f.docs = Some(d);
    }
    if ctx.framed() {
        let ch = ctx.conn.new_channel();
        let (sub, seq) = core.events.subscribe(core, f.clone(), Some((Arc::downgrade(&ctx.conn), ch)));
        let terminals = core.snapshot(&f);
        ctx.conn.add_chan(ch, sub.clone());
        ctx.conn.subscriptions.fetch_add(1, Ordering::Relaxed);
        ctx.on_reply(move || sub.start_framed());
        return Ok(json!({"seq": seq, "terminals": terminals, "channel": ch}));
    }
    let (sub, seq) = core.events.subscribe(core, f.clone(), None);
    let terminals = core.snapshot(&f);
    ctx.conn.subscriptions.fetch_add(1, Ordering::Relaxed);
    ctx.set_plain_sub(sub);
    Ok(json!({"seq": seq, "terminals": terminals, "channel": null}))
}

/// A terminal's address from an id or a name (machine paths stay as given).
fn resolve_addr(ctx: &Ctx, t: &str) -> Result<String, RpcError> {
    if t.contains('/') {
        return Ok(crate::machines::local_part(&ctx.core, t).map(String::from).unwrap_or_else(|| t.to_string()));
    }
    Ok(ctx.core.find(t)?.addr.clone())
}
