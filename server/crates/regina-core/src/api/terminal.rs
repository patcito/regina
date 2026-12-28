//! terminal.run / list / get / kill / rm / keep / label / rename / read /
//! attach / describe / process / ports / complete.

use super::{Ctx, bool_param, need_str, str_param, strings_param, target, u64_param};
use crate::core::Core;
use crate::record::Record;
use crate::store::now_ms;
use crate::term::Term;
use crate::viewer::{Opts, Viewer};
use regina_proto::holder as hp;
use regina_proto::{RpcError, RpcResult, ids};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// What starting a program needs.
pub struct Launch {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: Map<String, Value>,
    pub cols: u16,
    pub rows: u16,
    pub login: Option<String>,
}

const STRIP_ENV: &[&str] = &[
    "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "INVOCATION_ID", "RUNTIME_DIRECTORY", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID",
    "MANAGERPID", "MANAGERPIDFDID", "NOTIFY_SOCKET", "XPC_FLAGS", "TERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION",
    "COLORTERM", "REGINA_TERMINAL_ID", "REGINA_SCOPE", "REGINA_RUNTIME", "OSC7577_TOKEN",
];

fn dead_display(k: &str, v: &str) -> bool {
    match k {
        "DISPLAY" => {
            let n = v.trim_start_matches(|c: char| c != ':').trim_start_matches(':').split('.').next().unwrap_or("");
            v.starts_with(':') && !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
        }
        "WAYLAND_DISPLAY" => {
            let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
            !Path::new(v).is_absolute() && !Path::new(&rt).join(v).exists()
        }
        "XAUTHORITY" => !Path::new(v).exists(),
        _ => false,
    }
}

/// The scope token for a new program (sweeps find its processes by it).
pub fn new_scope() -> String {
    format!("{}-{}", boot_centis(), crate::store::random_hex(16))
}

/// Hundredths of a second since boot (0 where not known).
#[cfg(target_os = "linux")]
fn boot_centis() -> u64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as u64 * 100 + ts.tv_nsec as u64 / 10_000_000
}

#[cfg(windows)]
fn boot_centis() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() / 10 }
}

/// macOS: CLOCK_MONOTONIC counts from boot and, unlike Linux's, through sleep.
#[cfg(target_os = "macos")]
fn boot_centis() -> u64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 100 + ts.tv_nsec as u64 / 10_000_000
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn boot_centis() -> u64 {
    0
}

/// `rgn.cmd` on Windows (T4).
#[cfg(windows)]
const CLI_SHIM: &str = "@setlocal DisableDelayedExpansion\r\n@\"%REGINA_CLI_EXE%\" %*\r\n";

/// The folder with `rgn` for PATH (T4).
fn cli_dir(core: &Core) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    let names: &[&str] = if cfg!(windows) { &["rgn.exe", "rgn.cmd"] } else { &["rgn"] };
    if names.iter().any(|n| dir.join(n).exists()) {
        return Some(dir);
    }
    let bin = core.paths.state.join("bin");
    let _ = crate::paths::mkdir_private(&bin);
    #[cfg(unix)]
    {
        let l = bin.join("rgn");
        if std::fs::read_link(&l).ok().as_deref() != Some(exe.as_path()) {
            let _ = std::fs::remove_file(&l);
            let _ = std::os::unix::fs::symlink(&exe, &l);
        }
    }
    #[cfg(windows)]
    {
        // The shim runs whatever REGINA_CLI_EXE names (program_env sets it).
        let shim = bin.join("rgn.cmd");
        if std::fs::read(&shim).ok().as_deref() != Some(CLI_SHIM.as_bytes()) {
            let _ = std::fs::write(&shim, CLI_SHIM);
        }
    }
    Some(bin)
}

/// The environment of a program (T4).
pub fn program_env(core: &Core, addr: &str, cwd: &str, extra: Option<&Map<String, Value>>, scope: &str, token: &str) -> Map<String, Value> {
    let mut env = Map::new();
    for (k, v) in std::env::vars() {
        if STRIP_ENV.contains(&k.as_str())
            || k.starts_with("MEMORY_PRESSURE_")
            || k.starts_with("WATCHDOG_")
            || k.starts_with("LISTEN_")
            || dead_display(&k, &v)
        {
            continue;
        }
        env.insert(k, json!(v));
    }
    env.insert("TERM".into(), json!("xterm-256color"));
    env.insert("COLORTERM".into(), json!("truecolor"));
    env.insert("TERM_PROGRAM".into(), json!("ghostty"));
    env.insert("TERM_PROGRAM_VERSION".into(), json!(regina_vt::GHOSTTY_VERSION));
    if let Some(x) = extra {
        for (k, v) in x {
            if k == "OSC7577_TOKEN" {
                continue;
            }
            if let Some(s) = v.as_str() {
                env.insert(k.clone(), json!(s));
            }
        }
    }
    if let Ok(s) = std::env::var("REGINA_SESSION") {
        env.insert("REGINA_SESSION".into(), json!(s));
    }
    env.insert("REGINA_TERMINAL_ID".into(), json!(addr));
    env.insert("REGINA_TERMINAL_SOCKET".into(), json!(core.paths.socket.to_string_lossy()));
    env.insert("REGINA_SCOPE".into(), json!(scope));
    env.insert("PWD".into(), json!(cwd));
    env.insert("OSC7577_TOKEN".into(), json!(token));
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        env.insert("REGINA_CLI_EXE".into(), json!(exe.to_string_lossy()));
    }
    if let Some(dir) = cli_dir(core) {
        // Windows spells it Path, and any case is the same variable there.
        let key = if cfg!(windows) { env.keys().find(|k| k.eq_ignore_ascii_case("PATH")).cloned() } else { None }.unwrap_or_else(|| "PATH".into());
        let (sep, fallback) = if cfg!(windows) { (';', "") } else { (':', "/usr/local/bin:/usr/bin:/bin") };
        let path = env.get(&key).and_then(Value::as_str).unwrap_or(fallback).to_string();
        let d = dir.to_string_lossy();
        if !path.split(sep).any(|p| p == d) {
            env.insert(key, json!(format!("{d}{sep}{path}")));
        }
    }
    env
}

/// Starts (or restarts) the program of `t` on the current holder.
pub async fn spawn_program(core: &Arc<Core>, t: &Arc<Term>, l: Launch) -> Result<i64, RpcError> {
    let holder = core.current_holder().await?;
    let scope = new_scope();
    let token = crate::store::random_hex(16);
    let env = program_env(core, &t.addr, &l.cwd, Some(&l.env), &scope, &token);
    let identity = format!(
        "{} {}",
        env.get("TERM_PROGRAM").and_then(Value::as_str).unwrap_or("ghostty"),
        env.get("TERM_PROGRAM_VERSION").and_then(Value::as_str).unwrap_or("")
    );
    {
        let mut st = t.lock();
        st.rec.scope = Some(scope);
        st.rec.identity = identity;
        // Kept with the record: after a core restart the program still has
        // this token and may report again.
        st.rec.resume.get_or_insert_default().set_token(token.clone());
        st.holder = Some(holder.clone());
        st.rec.holder = Some(holder.instance.clone());
        st.flags = None;
        st.lost = false;
    }
    let mut req = json!({"argv": l.argv, "env": env, "cwd": l.cwd, "cols": l.cols, "rows": l.rows});
    if let Some(host) = &l.login {
        req["login"] = json!({"host": host});
    }
    let spawn_ms = std::env::var("REGINA_SPAWN_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000);
    let r = holder.spawn(t.num, req, Duration::from_millis(spawn_ms)).await;
    match r {
        Ok(v) => {
            let pid = v["pid"].as_i64().unwrap_or(0);
            let mut st = t.lock();
            st.rec.pid = Some(pid);
            st.rec.program_started_ms = now_ms();
            st.rec.commands.reset();
            st.born = std::time::Instant::now();
            if v.get("login").is_some() {
                st.rec.login = v.get("login").cloned();
            }
            Ok(pid)
        }
        Err(e) => {
            t.lock().holder = None;
            if e == "timeout" {
                return Err(RpcError::unavailable(format!("{} did not start within {} s", t.addr, spawn_ms / 1000)));
            }
            Err(RpcError::new("spawn_failed", e))
        }
    }
}

fn resolve_cwd(ctx: &Ctx, cwd: Option<&str>) -> String {
    let base = if ctx.peer().is_some() {
        crate::paths::home()
    } else {
        std::env::current_dir().unwrap_or_else(|_| crate::paths::home())
    };
    match cwd {
        Some(c) if !c.is_empty() => {
            let p = Path::new(c);
            if p.is_absolute() { c.to_string() } else { base.join(p).to_string_lossy().into_owned() }
        }
        _ => base.to_string_lossy().into_owned(),
    }
}

/// The caller as a terminal address (A5 `caller`), if it is a local terminal.
pub fn caller_term(ctx: &Ctx, p: &Value) -> Option<Arc<Term>> {
    let c = p.get("caller")?.as_str()?;
    if c.starts_with("ppid:") || ctx.peer().is_some() {
        return None;
    }
    ctx.core.find(c).ok()
}

pub async fn run(ctx: &Ctx, p: &Value) -> RpcResult {
    let core = &ctx.core;
    if let Some(e) = &core.config_error {
        return Err(e.clone());
    }
    let argv = strings_param(p, "argv")?;
    let line = str_param(p, "line")?;
    if argv.is_some() && line.is_some() {
        return Err(RpcError::invalid("give argv or line, not both"));
    }
    let (cols, rows) = match p.get("size").filter(|v| !v.is_null()) {
        Some(s) => {
            let c = s["cols"].as_u64().unwrap_or(0);
            let r = s["rows"].as_u64().unwrap_or(0);
            if c == 0 || r == 0 || c > 65535 || r > 65535 {
                return Err(RpcError::invalid("size needs cols and rows of at least 1"));
            }
            crate::term::clamp_size(c as u16, r as u16)
        }
        None => core.config.headless,
    };
    let mut name = str_param(p, "name")?.map(String::from);
    if let Some(n) = &name
        && !ids::name_ok(n)
    {
        return Err(ids::bad_name(n));
    }
    if bool_param(p, "auto_name")? && name.is_none() {
        let seed = now_ms() ^ u64::from(std::process::id());
        name = Some(ids::auto_name(seed, |n| core.name_taken(n, None)));
    }
    if let Some(n) = &name
        && core.name_taken(n, None)
    {
        return Err(RpcError::new("name_taken", format!("a live terminal is already named {n:?}")));
    }
    let mut labels = BTreeMap::new();
    if let Some(l) = p.get("labels").filter(|v| !v.is_null()) {
        let o = l.as_object().ok_or_else(|| RpcError::invalid("labels must be an object of strings"))?;
        for (k, v) in o {
            let v = v.as_str().ok_or_else(|| RpcError::invalid("labels must be an object of strings"))?;
            if k.is_empty() || k.contains('=') {
                return Err(RpcError::invalid(format!("bad label key {k:?}")));
            }
            if !v.is_empty() {
                labels.insert(k.clone(), v.to_string());
            }
        }
    }
    let env_extra = match p.get("env") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(RpcError::invalid("env must be an object of strings")),
    };
    let wait = bool_param(p, "wait")?;
    let mut env_extra = env_extra;
    if wait {
        for k in ["PAGER", "GIT_PAGER", "GH_PAGER"] {
            env_extra.entry(k).or_insert(json!("cat"));
        }
    }
    let cwd = resolve_cwd(ctx, str_param(p, "cwd")?);
    // Template, line or argv; the shell when none.
    let mut template = None;
    let argv = match (argv, line) {
        (Some(a), _) if !a.is_empty() => {
            if let Some(t) = crate::api::agent::find_template(core, &a[0])? {
                let a2 = vec!["sh".to_string(), "-c".to_string(), t.command.clone()];
                template = Some((t, a[1..].join(" ")));
                a2
            } else {
                a
            }
        }
        (_, Some(l)) => vec!["sh".into(), "-c".into(), l.to_string()],
        _ => core.config.shell_argv(),
    };
    let caller = caller_term(ctx, p);
    let parent = if bool_param(p, "no_parent")? {
        None
    } else if let Some(par) = str_param(p, "parent")? {
        Some(core.find(par)?.addr.clone())
    } else {
        match (ctx.peer(), str_param(p, "caller")?) {
            // A terminal on the core that dialed in: `<peer>/tN` (M6). The
            // dialer names it `<its core id>/tN` (0.1.39 and 0.1.40 alike);
            // a bare `tN` is taken too.
            (Some(peer), Some(c)) if !c.starts_with("ppid:") => {
                let dialer = ctx.conn.info.lock().unwrap().core.clone().map(|c| c.0).unwrap_or_default();
                let c = c.strip_prefix(dialer.as_str()).and_then(|r| r.strip_prefix('/')).filter(|_| !dialer.is_empty()).unwrap_or(c);
                Some(format!("{peer}/{c}"))
            }
            _ => caller.as_ref().map(|c| c.addr.clone()),
        }
    };
    let keep = bool_param(p, "keep")?;
    // H9: this session's state is being replaced by an import; a terminal
    // started now would be lost with it. Checked with no await before the
    // terminal is registered, so `server.restart {for_import}` sees it or it sees that.
    if core.importing.load(std::sync::atomic::Ordering::Relaxed) || crate::previous::import_running(&core.paths.state) {
        return Err(RpcError::unavailable("a previous server's state is being imported into this session").hint("try again once the import is done"));
    }
    let num = core.alloc_id()?;
    let addr = ids::address(u64::from(num));
    let peer = ctx.peer();
    let peer_id = ctx.conn.info.lock().unwrap().core.clone().map(|c| c.0);
    let login = match core.config.login_records.as_str() {
        "all" => Some(peer.clone().unwrap_or_else(|| "local".into())),
        "remote" => peer_id.clone(),
        _ => None,
    };
    let mut rec = Record {
        address: addr.clone(),
        name,
        labels,
        argv: argv.clone(),
        cwd: cwd.clone(),
        keep,
        state: "live".into(),
        created_ms: now_ms(),
        screen: "exact".into(),
        cols,
        rows,
        identity: format!("ghostty {}", regina_vt::GHOSTTY_VERSION),
        parent: parent.clone(),
        notify: !bool_param(p, "no_notify")?,
        die_with_parent: parent.is_some() && !bool_param(p, "outlive_parent")? || bool_param(p, "die_with_parent")?,
        rm: bool_param(p, "rm")?,
        ..Default::default()
    };
    if let Some((t, _)) = &template {
        rec.template = Some(t.name.clone());
        rec.submit = t.submit.clone();
        rec.stop = t.stop.clone();
        rec.paste_gap_ms = t.paste_gap_ms;
    }
    let screen = regina_vt::Screen::new(cols, rows, core.config.scrollback_bytes(), &rec.identity);
    let t = Term::new(core, num, rec, Some(screen));
    core.insert(t.clone());
    let launch = Launch { argv, cwd, env: env_extra, cols, rows, login };
    if let Err(e) = spawn_program(core, &t, launch).await {
        if keep && e.kind == "unavailable" {
            t.lock().rec.reason = Some("spawn_pending".into());
        } else {
            core.remove(&t);
            core.dirty();
            return Err(e);
        }
    }
    t.emit("created", t.api());
    core.save().await;
    if let Some((tpl, task)) = template {
        crate::api::agent::start_first_message(core, &t, tpl, task);
    }
    if let Some(c) = &caller {
        let mut st = c.lock();
        st.rec.news = st.rec.news.max(st.rec.news);
    }
    let mut out = t.api();
    if wait {
        let w = crate::api::agent::wait_for(ctx, &t, &json!({"timeout": p.get("timeout")})).await?;
        out["wait"] = w;
        out["output"] = json!(read_text(&t, 1000).0);
    }
    Ok(out)
}

pub async fn list(ctx: &Ctx, p: &Value) -> RpcResult {
    let core = &ctx.core;
    let all = bool_param(p, "all")?;
    let labels: BTreeMap<String, String> = p
        .get("labels")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
        .unwrap_or_default();
    let mut hidden = 0;
    let mut terminals = Vec::new();
    for t in core.terms() {
        let st = t.lock();
        if !labels.iter().all(|(k, v)| st.rec.labels.get(k) == Some(v)) {
            continue;
        }
        if !st.rec.live() && !all {
            hidden += 1;
            continue;
        }
        terminals.push(st.rec.api());
    }
    let mut machines = Vec::new();
    if ctx.peer().is_none() {
        let (mt, mm) = crate::machines::list_terminals(ctx, all, &labels).await;
        terminals.extend(mt);
        machines = mm;
    }
    Ok(json!({"terminals": terminals, "hidden_finished": hidden, "machines": machines}))
}

pub async fn get(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    refresh_foreground(&t).await;
    let st = t.lock();
    let mut v = st.rec.api();
    let owner = t.owner(&st);
    v["viewers"] = Value::Array(
        st.viewers
            .iter()
            .map(|x| x.view(&t.addr, Some(owner.as_ref().is_some_and(|o| Arc::ptr_eq(o, x)))))
            .collect(),
    );
    Ok(v)
}

/// The foreground program now (`foreground` field and event).
pub async fn refresh_foreground(t: &Arc<Term>) -> Option<Value> {
    let holder = {
        let st = t.lock();
        if !st.rec.live() {
            return None;
        }
        st.holder.clone()?
    };
    let pg = holder.foreground(t.num).await;
    let fg = if pg > 0 { crate::platform::process_facts(pg) } else { None };
    let (changed, dirty, resume_state_changed) = {
        let mut st = t.lock();
        let prev_rs = st.rec.resume_state();
        let mut fg_argv_changed = false;
        if let Some(f) = &fg {
            if let Some(c) = f["cwd"].as_str() {
                st.rec.last_cwd = Some(c.to_string());
            }
            if let Some(argv) = f["argv"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>())
                .filter(|v| !v.is_empty())
                && st.rec.last_foreground_argv.as_ref() != Some(&argv)
            {
                st.rec.last_foreground_argv = Some(argv);
                fg_argv_changed = st.rec.keep;
            }
        }
        let ch = st.rec.foreground != fg;
        st.rec.foreground = fg.clone();
        let next_rs = st.rec.resume_state();
        (ch, fg_argv_changed, (prev_rs != next_rs).then_some(next_rs))
    };
    if changed {
        t.emit("foreground", fg.clone().unwrap_or(Value::Null));
    }
    if let Some(rs) = resume_state_changed {
        t.emit("resume_state", json!({"resume_state": rs}));
    }
    if dirty && let Some(c) = t.core() {
        c.dirty();
    }
    fg
}

pub async fn describe(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let doc = regina_proto::openrpc();
    let methods: Vec<Value> = doc["methods"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["params"].as_array().is_some_and(|ps| ps.iter().any(|x| x["name"] == "terminal")))
        .map(|m| json!({"name": m["name"], "description": m["summary"].as_str().or(m["description"].as_str()).unwrap_or("")}))
        .collect();
    let events = [
        ("created", "it started: the whole record"),
        ("restarted", "a kept terminal has its new shell: the whole record"),
        ("lost", "a kept terminal lost its program and waits for a new shell"),
        ("finished", "its program ended: reason, exit_code, signal, finished_ms"),
        ("removed", "its record is gone"),
        ("keep", "keep was turned on or off"),
        ("status", "its program reported a status (OSC 7501)"),
        ("turn", "a turn ended: the turn counter and the word it ended on"),
        ("title", "its title changed"),
        ("labels", "its labels changed"),
        ("name", "its name changed"),
        ("size", "its size changed: cols, rows"),
        ("foreground", "what runs in front changed: pid, name, argv, cwd"),
        ("ports", "listening TCP sockets changed: ports, added, removed"),
        ("attached", "a viewer attached: viewer"),
        ("detached", "a viewer detached: viewer"),
        ("activity", "what its program says it does, finished or waits for changed: activity (at most 4 a second)"),
    ];
    Ok(json!({
        "kind": "terminal",
        "terminal": t.addr,
        "methods": methods,
        "events": events.iter().map(|(t, d)| json!({"type": t, "description": d})).collect::<Vec<_>>(),
    }))
}

pub async fn process(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let (live, pid, info) = {
        let st = t.lock();
        (st.rec.live(), st.rec.pid, st.rec.exit_info())
    };
    if !live || pid.is_none() {
        return Ok(json!({"exit": info}));
    }
    let fg = refresh_foreground(&t).await;
    let pid = pid.unwrap() as i32;
    Ok(json!({"child": crate::platform::process_facts(pid), "foreground": fg, "tree": crate::platform::tree(pid, 0)}))
}

/// HUP, 500 ms, TERM, 500 ms, KILL, 2 s (A5).
pub async fn kill_term(t: &Arc<Term>) {
    let mut rx = t.changed.subscribe();
    {
        let mut st = t.lock();
        if !st.rec.live() {
            return;
        }
        if st.rec.pid.is_none() {
            // A kept terminal waiting for its new shell: an explicit kill is final.
            st.rec.state = "finished".into();
            st.rec.reason = Some("killed".into());
            st.rec.finished_ms = Some(now_ms());
            st.lost = false;
            let info = st.rec.exit_info();
            drop(st);
            t.emit("finished", info);
            return;
        }
        st.killing = true;
    }
    for (sig, wait) in [(hp::SIGHUP, 500), (hp::SIGTERM, 500), (hp::SIGKILL, 2000)] {
        let h = t.lock().holder.clone();
        if let Some(h) = h {
            h.send(hp::SIGNAL, t.num, &serde_json::to_vec(&json!({"signal": sig})).unwrap());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
        while t.live() && tokio::time::Instant::now() < deadline {
            let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
        }
        if !t.live() {
            break;
        }
    }
}

pub async fn kill(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    kill_term(&t).await;
    ctx.core.save().await;
    Ok(t.api())
}

pub async fn rm(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    if t.live() {
        return Err(RpcError::new("live", format!("{} is still running", t.addr)).hint(format!("rgn kill {} first", t.addr)));
    }
    ctx.core.remove(&t);
    t.emit("removed", json!({}));
    ctx.core.save().await;
    Ok(json!({"removed": t.addr}))
}

pub async fn keep(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let on = p.get("keep").and_then(Value::as_bool).ok_or_else(|| RpcError::invalid("keep must be true or false"))?;
    if on {
        refresh_foreground(&t).await;
    }
    let (changed, rs) = {
        let mut st = t.lock();
        let c = st.rec.keep != on;
        st.rec.keep = on;
        (c, st.rec.resume_state())
    };
    if changed {
        t.emit("keep", json!({"keep": on, "resume_state": rs}));
    }
    ctx.core.save().await;
    Ok(t.api())
}

pub async fn label(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let o = p.get("labels").and_then(Value::as_object).ok_or_else(|| RpcError::invalid("labels must be an object"))?;
    let labels = {
        let mut st = t.lock();
        for (k, v) in o {
            if k.is_empty() || k.contains('=') {
                return Err(RpcError::invalid(format!("bad label key {k:?}")));
            }
            match v.as_str() {
                Some("") | None => {
                    st.rec.labels.remove(k);
                }
                Some(v) => {
                    st.rec.labels.insert(k.clone(), v.to_string());
                }
            }
        }
        st.rec.labels.clone()
    };
    t.emit("labels", json!({"labels": labels}));
    ctx.core.save().await;
    Ok(t.api())
}

pub async fn rename(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let name = need_str(p, "name")?;
    if !ids::name_ok(name) {
        return Err(ids::bad_name(name));
    }
    if !t.live() {
        return Err(RpcError::new("finished", format!("{} has finished: only live terminals are renamed", t.addr)));
    }
    if t.lock().rec.name.as_deref() == Some(name) {
        return Ok(t.api());
    }
    if ctx.core.name_taken(name, Some(t.num)) {
        return Err(RpcError::new("name_taken", format!("a live terminal is already named {name:?}")));
    }
    t.lock().rec.name = Some(name.to_string());
    t.emit("name", json!({"name": name}));
    ctx.core.save().await;
    Ok(t.api())
}

/// A finished terminal's screen: the one in memory, else its saved snapshot.
fn ensure_screen(core: &Core, t: &Term) {
    let mut st = t.lock();
    if st.screen.is_none() {
        let path = core.paths.state.join("screens").join(format!("{}.snap", t.addr));
        if let Ok(b) = std::fs::read(&path) {
            st.screen = regina_vt::Screen::restore(&b, core.config.scrollback_bytes(), &st.rec.identity);
        }
    }
}

/// Text of the last rows+lines logical lines, trailing blanks removed.
pub fn read_text(t: &Term, lines: usize) -> (String, bool) {
    let st = t.lock();
    let Some(s) = st.screen.as_ref() else { return (String::new(), false) };
    let all = s.text_lines();
    let want = usize::from(st.rec.rows) + lines;
    let start = all.len().saturating_sub(want);
    let mut v: Vec<&str> = all[start..].iter().map(|l| l.as_str()).collect();
    while v.last().is_some_and(|l| l.trim().is_empty()) {
        v.pop();
    }
    (v.join("\n"), start > 0 || lines == 0)
}

pub async fn read(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    ensure_screen(&ctx.core, &t);
    let live = t.live();
    let mut lines = u64_param(p, "lines")?.unwrap_or(0) as usize;
    if !live {
        lines = lines.min(1000);
    }
    let format = str_param(p, "format")?.unwrap_or("text");
    let (alt, rows, have) = {
        let st = t.lock();
        let s = st.screen.as_ref();
        (s.is_some_and(|s| s.alt_screen()), usize::from(st.rec.rows), s.map(|s| s.history_lines() as usize).unwrap_or(0))
    };
    let lines_eff = if alt { 0 } else { lines };
    let pick = |all: Vec<String>| -> String {
        let start = all.len().saturating_sub(rows + lines_eff);
        let mut v: Vec<String> = all[start..].to_vec();
        while v.last().is_some_and(|l| l.trim().is_empty() || l.trim() == "\x1b[0m") {
            v.pop();
        }
        v.join("\n")
    };
    let text = {
        let st = t.lock();
        match (st.screen.as_ref(), format) {
            (None, _) => String::new(),
            (Some(s), "text") => pick(s.text_lines()),
            (Some(s), "ansi") => pick(s.styled_lines()),
            (Some(s), "html") => {
                let all = s.styled_lines();
                let start = all.len().saturating_sub(rows + lines_eff);
                let mut v: Vec<String> = all[start..].to_vec();
                while v.last().is_some_and(|l| l.replace("\x1b[0m", "").trim().is_empty()) {
                    v.pop();
                }
                regina_vt::html::from_styled(&v)
            }
            (Some(_), f) => return Err(RpcError::invalid(format!("format must be text, ansi or html, not {f:?}"))),
        }
    };
    let how = if lines == 0 || alt { "screen" } else { "history" };
    let complete = !(alt && lines > 0) && (lines == 0 || have > 0 || live);
    let mut r = json!({"text": text, "format": format, "how": how, "complete": complete});
    if alt && lines > 0 {
        r["complete"] = json!(false);
        r["why"] = json!("a full-screen program is running: only its screen is available");
    }
    Ok(r)
}

pub async fn attach(ctx: &Ctx, p: &Value) -> RpcResult {
    if !ctx.framed() {
        return Err(RpcError::new("needs_framed", "terminal.attach needs a framed connection")
            .hint("send hello with framed: true first, or use `rgn attach`"));
    }
    let t = target(ctx, p)?;
    let cols = u64_param(p, "cols")?.ok_or_else(|| RpcError::invalid("missing cols"))?;
    let rows = u64_param(p, "rows")?.ok_or_else(|| RpcError::invalid("missing rows"))?;
    if cols == 0 || rows == 0 || cols > 65535 || rows > 65535 {
        return Err(RpcError::invalid("cols and rows must be 1-65535"));
    }
    let observe = bool_param(p, "observe")? || ctx.conn.read_only;
    let deferred = bool_param(p, "deferred_history")?;
    let resumed = bool_param(p, "resumed")?;
    // W7a: the viewer size policy, opted into per attach (old clients keep W7).
    let size_policy = bool_param(p, "size_policy")?;
    let view = match str_param(p, "view")? {
        None => regina_proto::frame::VIEW_VISIBLE,
        Some(name) => regina_proto::frame::view_state(name)
            .ok_or_else(|| RpcError::invalid("view must be hidden, visible or focused"))?,
    };
    let history = u64_param(p, "history")?.unwrap_or(0).min(crate::term::MAX_HISTORY as u64) as usize;
    let (cols, rows) = crate::term::clamp_size(cols as u16, rows as u16);
    let mixed = ctx.conn.info.lock().unwrap().mixed_input;
    {
        let st = t.lock();
        if !st.rec.live() {
            return Err(RpcError::new("finished", format!("{} has finished", t.addr)).hint(format!("rgn read {}", t.addr)));
        }
        if st.rec.pid.is_none() && st.rec.reason.is_some() {
            return Err(RpcError::unavailable(format!("{} is lost, waiting for its new shell", t.addr))
                .hint("retry after the restarted event"));
        }
    }
    let ch = ctx.conn.new_channel();
    let opts = Opts {
        observe,
        resize_notifications: bool_param(p, "resize_notifications")? && observe,
        automatic_input: true,
        deferred,
        mixed,
        relay: None,
        size_policy: size_policy && !observe,
        view,
    };
    let v = Viewer::new(&ctx.conn, ch, &t, (cols, rows), opts);
    if let Some(d) = p.get("display").filter(|d| d.is_object()) {
        v.merge_display(d);
    }
    let reply;
    {
        let mut st = t.lock();
        t.add_viewer(&mut st, v.clone(), resumed);
        if bool_param(p, "focused")? {
            v.set_focused(true);
        }
        let grid = (st.rec.cols, st.rec.rows);
        let paint = t.paint(&st, if deferred { 0 } else { history });
        let wanted = deferred.then_some(history as u32);
        v.begin(st.screen.as_ref(), paint, st.flags, wanted, grid);
        ctx.conn.add_chan(ch, v.clone());
        let mut r = json!({
            "channel": ch, "terminal": st.rec.api(), "resize_notifications": v.resize_notifications,
            "automatic_input": true, "deferred_history": deferred,
        });
        // Answered only when asked, so the legacy reply keeps its shape.
        if size_policy {
            r["size_policy"] = v.size_policy.into();
        }
        reply = r;
    }
    t.emit("attached", json!({"viewer": v.view(&t.addr, Some(!observe))}));
    let vv = v.clone();
    ctx.on_reply(move || vv.start());
    Ok(reply)
}

pub async fn ports(ctx: &Ctx, p: &Value) -> RpcResult {
    if cfg!(windows) {
        return Err(RpcError::new("unsupported", "terminal.ports is not available on Windows"));
    }
    let t = target(ctx, p)?;
    let udp = bool_param(p, "udp")?;
    let (scope, pid) = {
        let st = t.lock();
        (st.rec.scope.clone(), st.rec.pid)
    };
    let mut pids = scope.map(|s| crate::platform::scope_pids(&s)).unwrap_or_default();
    if let Some(pid) = pid {
        let mut stack = vec![pid as i32];
        while let Some(x) = stack.pop() {
            if !pids.contains(&x) {
                pids.push(x);
            }
            stack.extend(crate::platform::children(x));
        }
    }
    let ports = tokio::task::spawn_blocking(move || crate::platform::ports(&pids, udp)).await.unwrap_or_default();
    Ok(json!({"ports": ports}))
}

const SHELLS: &[&str] = &["bash", "sh", "dash", "zsh", "fish", "ksh", "mksh"];

pub async fn complete(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let word = str_param(p, "word")?.unwrap_or("");
    let un = |m: &str| RpcError::unavailable(m.to_string());
    if word.starts_with('~') || word.contains('$') {
        return Err(un("completion does not expand ~ or $"));
    }
    let _slot = ctx.core.complete_slots.try_acquire().map_err(|_| un("too many completions at once"))?;
    let fg = refresh_foreground(&t).await.ok_or_else(|| un("no shell in the foreground"))?;
    let shell = fg["name"].as_str().unwrap_or_default().to_string();
    if !SHELLS.contains(&shell.as_str()) {
        return Err(un("only while a shell is in the foreground"));
    }
    let cwd = fg["cwd"].as_str().unwrap_or("/").to_string();
    let (dir, prefix) = match word.rfind('/') {
        Some(i) => (&word[..=i], &word[i + 1..]),
        None => ("", word),
    };
    let base = if dir.starts_with('/') { PathBuf::from(dir) } else { Path::new(&cwd).join(dir) };
    let prefix = prefix.to_string();
    let dir_s = dir.to_string();
    let r = tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        let mut scanned = 0;
        let rd = std::fs::read_dir(&base).map_err(|e| format!("cannot list {}: {e}", base.display()))?;
        for e in rd.flatten() {
            scanned += 1;
            if scanned > 65_536 {
                break;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "." || name == ".." || !name.starts_with(&prefix) {
                continue;
            }
            let ft = e.file_type().ok();
            let kind = match ft {
                Some(f) if f.is_symlink() => "link",
                Some(f) if f.is_dir() => "dir",
                _ => "file",
            };
            entries.push((name, kind));
        }
        entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let truncated = entries.len() > 512;
        entries.truncate(512);
        Ok::<_, String>((entries, truncated))
    })
    .await
    .map_err(|_| un("listing failed"))?
    .map_err(|e| un(&e))?;
    Ok(json!({
        "cwd": cwd, "shell": shell, "dir": dir_s,
        "entries": r.0.iter().map(|(n, k)| json!({"name": n, "kind": k})).collect::<Vec<_>>(),
        "truncated": r.1,
    }))
}
