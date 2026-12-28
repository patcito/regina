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
    // H9: an import this core started and that still runs, and the last
    // import's failure (so an app does not take a failed import for success).
    if let Some(from) = core.import_running.lock().unwrap().clone() {
        r["importing"] = json!({"from": from});
    }
    if let Some(e) = crate::previous::import_error(&core.paths.state) {
        r["import_error"] = e;
    }
    r["resume_hooks"] = core.resume_hooks.lock().unwrap().api();
    Ok(r)
}

/// `server.import_previous` (H9): imports the previous server's state that
/// `server.status.previous_state` offers, with `rgn migrate` run beside this
/// core. This core hands over to the one that starts on the imported state.
/// One import at a time: a second call while one runs answers its status.
/// A failed import is recorded (`server.status.import_error`).
pub async fn import_previous(ctx: &Ctx) -> RpcResult {
    let core = ctx.core.clone();
    let found = core.previous.lock().unwrap().clone();
    let Some(found) = found else {
        return Err(RpcError::not_found("no previous server state to import here"));
    };
    let dir = found.dir.to_string_lossy().into_owned();
    let mut running = core.import_running.lock().unwrap();
    if let Some(from) = running.as_ref() {
        return Ok(json!({"importing": true, "from": from}));
    }
    // One started from a shell (`rgn migrate`) holds the marker.
    if crate::previous::import_running(&core.paths.state) {
        return Ok(json!({"importing": true, "from": dir}));
    }
    if !core.terms().is_empty() {
        return Err(RpcError::refused("this core has terminals of its own").hint("rgn migrate --from <dir> --force imports it anyway"));
    }
    let exe = std::env::current_exe().map_err(|e| RpcError::new("io", e.to_string()))?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(core.paths.core_log()).map_err(|e| RpcError::new("io", e.to_string()))?;
    let mut cmd = std::process::Command::new(exe);
    let out = log.try_clone().map_err(|e| RpcError::new("io", e.to_string()))?;
    cmd.args(["--json", "migrate", "--from", &dir, "--force"])
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = std::fs::remove_file(core.paths.state.join(crate::previous::IMPORT_ERROR));
    let mut child = cmd.spawn().map_err(|e| RpcError::new("io", format!("cannot start the import: {e}")))?;
    *running = Some(dir.clone());
    drop(running);
    let (c, from) = (core.clone(), dir.clone());
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        // Its error output goes to core.log; its last error (one JSON line
        // with --json) is kept. A successful import hands this core over:
        // only a failure is seen here.
        let mut said: Option<Value> = None;
        let mut log = log;
        if let Some(err) = child.stderr.take() {
            for line in std::io::BufReader::new(err).split(b'\n').map_while(Result::ok).take(10_000) {
                let line = &line[..line.len().min(16 * 1024)];
                let _ = log.write_all(line).and_then(|_| log.write_all(b"\n"));
                if let Ok(v) = serde_json::from_slice::<Value>(line)
                    && v["error"]["message"].is_string()
                {
                    said = Some(v["error"].clone());
                }
            }
        }
        let status = child.wait();
        // `rgn migrate` records a failure of the import itself; one before
        // it started (the folder changed since it was offered) is recorded here.
        // Another import that was already running (`busy`, from a shell
        // between the check above and the marker) is not this one failing.
        let busy = said.as_ref().is_some_and(|e| e["kind"] == "busy");
        if !busy && !status.as_ref().is_ok_and(|s| s.success()) && crate::previous::import_error(&c.paths.state).is_none() {
            let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
            let (kind, message, hint) = match &said {
                Some(e) => (s(e, "kind"), s(e, "message"), s(e, "hint")),
                None => {
                    let how = status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                    ("error".into(), format!("the import stopped ({how})"), "core.log says why".into())
                }
            };
            crate::previous::record_import_error(&c.paths.state, &from, &kind, &message, &hint);
        }
        *c.import_running.lock().unwrap() = None;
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
    // `rgn migrate` replacing this session's state (H9): the live check and
    // the promise to start no terminal are one step, so none can start
    // between them (the core runs one task at a time; nothing here awaits).
    if bool_param(p, "for_import")? {
        let live = core.terms().iter().filter(|t| t.lock().rec.live()).count();
        if live > 0 {
            return Err(RpcError::refused(format!("this session's core runs {live} terminals: importing would end them"))
                .hint("end them, or import into another REGINA_SESSION"));
        }
        core.importing.store(true, Ordering::Relaxed);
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
