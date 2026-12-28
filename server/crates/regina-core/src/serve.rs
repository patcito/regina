//! `regina-core serve`: the core process. Lock, listen, adopt holders,
//! serve until stopped (H6) or handed over (H5).

use crate::config::{self, Config};
use crate::conn::{self, Conn};
use crate::core::{Core, RESTARTING, STOPPING};
use crate::paths::{self, Paths};
use crate::record::Record;
use crate::store::{self, Loaded};
use crate::term::Term;
use regina_proto::holder as hp;
use serde_json::{Value, json};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Runs the core; returns the process exit code.
pub fn main() -> i32 {
    let cfg_path = paths::config_home().join("regina-core").join("config.toml");
    let (cfg, cfg_err) = config::load_lenient(&cfg_path);
    let paths = match Paths::resolve(cfg.socket.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("core: {}", e.message);
            return 2;
        }
    };
    if paths::mkdir_private(&paths.state).is_err() {
        return 1;
    }
    if let Some(dir) = paths.socket.parent().filter(|_| cfg!(unix)) {
        let _ = paths::mkdir_private(dir);
    }
    redirect_stderr(&paths.core_log());
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let Some(lock) = take_lock(&paths) else { return 0 };
    if crate::previous::import_running(&paths.state) {
        crate::log("a previous server's state is being imported here: this core does not start");
        return 0;
    }
    if crate::local::answers(&paths.socket) {
        crate::log(&format!("another core already listens at {}", paths.socket.display()));
        return 1;
    }
    let ident = match store::load_identity(&paths.state) {
        Ok(Loaded::Same(i)) | Ok(Loaded::New(i)) => i,
        Ok(Loaded::Cloned(i)) => {
            crate::log("this disk came from another machine: a new identity, its terminals forgotten");
            for f in ["terminals.json", "peers.json"] {
                let _ = std::fs::remove_file(paths.state.join(f));
            }
            for d in ["screens", "files", "execs"] {
                let _ = std::fs::remove_dir_all(paths.state.join(d));
            }
            i
        }
        Err(e) => {
            crate::log(&format!("cannot read the core identity: {e}"));
            return 1;
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let code = rt.block_on(run(paths, cfg, cfg_err, ident, lock));
    rt.shutdown_timeout(Duration::from_millis(300));
    code
}

fn redirect_stderr(log: &std::path::Path) {
    #[cfg(unix)]
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        use std::os::fd::AsRawFd;
        unsafe { libc::dup2(f.as_raw_fd(), 2) };
    }
    #[cfg(windows)]
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
        // The handle stays open for the process's life, as fd 2 does.
        unsafe { SetStdHandle(STD_ERROR_HANDLE, f.into_raw_handle()) };
    }
}

/// `core.lock`: an exclusive flock for the core's life (P8). None: another core has it.
fn take_lock(p: &Paths) -> Option<std::fs::File> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p.lock()).ok()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return None;
        }
    }
    #[cfg(windows)]
    if !crate::platform::lock_exclusive(&f) {
        return None;
    }
    Some(f)
}

async fn run(paths: Paths, cfg: Config, cfg_err: Option<regina_proto::RpcError>, ident: store::Identity, mut lock: std::fs::File) -> i32 {
    let mut listener = match crate::local::Listener::bind(&paths.socket) {
        Ok(l) => l,
        Err(e) => {
            crate::log(&format!("cannot listen at {}: {e}", paths.socket.display()));
            return 1;
        }
    };
    #[cfg(unix)]
    regina_holder::make_socket_private(&paths.socket);
    let _ = lock.set_len(0);
    let _ = lock.write_all(paths.socket.as_os_str().as_encoded_bytes());
    let core = Core::new(paths, cfg, cfg_err, ident);
    let hooks_status = crate::resume_hooks::ensure_installed(
        &crate::resume_hooks::Env::from_process(),
        core.config.auto_resume_hooks,
        Some(&core.paths.state),
    );
    if hooks_status.codex_trust_needed {
        crate::log(&hooks_status.codex_trust_message);
    }
    *core.resume_hooks.lock().unwrap() = hooks_status;
    let terms = core.load_registry();
    adopt(&core, terms).await;
    look_for_previous(&core);
    core.start_writer();
    crate::direct::start(&core).await;
    crate::machines::start(&core);
    crate::telegram::start(&core);
    crate::blocks::start(&core);
    linger_watch(&core);
    // Accept loop.
    let c2 = core.clone();
    tokio::spawn(async move {
        let mut logged = false;
        loop {
            let (r, w) = match listener.accept().await {
                Ok(rw) => {
                    logged = false;
                    rw
                }
                Err(e) => {
                    // Out of descriptors (EMFILE) and the like: wait instead of spinning.
                    if !logged {
                        crate::log(&format!("accept failed on the local socket: {e} (retrying)"));
                        logged = true;
                    }
                    tokio::time::sleep(crate::direct::ACCEPT_BACKOFF).await;
                    continue;
                }
            };
            if c2.stopping() {
                continue;
            }
            let conn = Conn::new("local", None, false, None, None);
            tokio::spawn(conn::serve(c2.clone(), conn, r, w, None));
        }
    });
    #[cfg(unix)]
    {
        let c3 = core.clone();
        tokio::spawn(async move {
            if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                s.recv().await;
                handover(&c3).await;
            }
        });
    }
    core.shutdown.notified().await;
    crate::direct::stop(&core).await;
    let _ = std::fs::remove_file(&core.paths.socket);
    drop(lock);
    0
}

/// Adopts the holders a previous core left (H2) and settles the registry.
async fn adopt(core: &Arc<Core>, terms: Vec<Arc<Term>>) {
    let mut sockets = crate::holder::list_sockets(&core.paths.holder_base);
    #[cfg(windows)]
    for s in crate::holder::recorded(&core.paths) {
        if !sockets.contains(&s) {
            sockets.push(s);
        }
    }
    // Holders of a previous server handed over by `rgn migrate`.
    let adopt_file = core.paths.state.join("adopt.json");
    // The first start on an imported state: the registry is the previous
    // server's, so a program a holder here runs that it does not list is not
    // one this core may end (H9); it is left running, never killed.
    let imported = adopt_file.exists();
    if let Ok(b) = std::fs::read(&adopt_file) {
        if let Ok(v) = serde_json::from_slice::<Value>(&b) {
            // Only sockets of this user (the holder is checked again on connect).
            for s in v["holders"].as_array().into_iter().flatten().filter_map(Value::as_str).map(std::path::PathBuf::from) {
                match crate::previous::trusted_socket(&s) {
                    Ok(()) if s.is_absolute() && !sockets.contains(&s) => sockets.push(s),
                    Ok(()) => {}
                    Err(e) => crate::log(&format!("adopt.json: not adopting {}: {e}", s.display())),
                }
            }
        }
        let _ = std::fs::remove_file(&adopt_file);
    }
    let build = regina_holder::build_id();
    let hellos = futures_all(sockets.iter().map(|s| crate::holder::hello(s)).collect()).await;
    let mut have_current = false;
    for w in hellos.into_iter().flatten() {
        let link = w.link.clone();
        for (entry, tail) in w.terminals {
            let id = entry["id"].as_u64().unwrap_or(0) as u32;
            let t = core.term(id).filter(|t| {
                let st = t.lock();
                st.rec.live() && st.rec.holder.as_deref().is_none_or(|h| h == link.instance)
            });
            let Some(t) = t else {
                if imported {
                    crate::log(&format!(
                        "after the import: holder {} runs terminal {id} (pid {}) that the imported registry does not list: left running",
                        link.instance,
                        entry["pid"]
                    ));
                    // Its id is never given to a new terminal: a holder
                    // answers a SPAWN of an id it holds with that program.
                    let mut r = core.reg.lock().unwrap();
                    r.next_id = r.next_id.max(u64::from(id) + 1);
                    continue;
                }
                link.send(hp::SIGNAL, id, br#"{"signal":9}"#);
                link.send(hp::RELEASE, id, b"");
                continue;
            };
            restore_screen(core, &t, &entry, &tail, &w.previous);
            let exit = entry["exit"].clone();
            {
                let mut st = t.lock();
                st.holder = Some(link.clone());
                st.rec.holder = Some(link.instance.clone());
                st.rec.pid = entry["pid"].as_i64();
                st.flags = entry["termios_flags"].as_u64().map(|f| f as u8);
                st.lost = false;
            }
            if !exit.is_null() {
                t.on_exit(exit["code"].as_i64().map(|c| c as i32), exit["signal"].as_i64().map(|s| s as i32), None);
            }
        }
        if link.build != build || link.draining.load(Ordering::Relaxed) {
            link.send(hp::DRAIN, 0, b"");
            link.draining.store(true, Ordering::Relaxed);
        } else if !have_current {
            link.current.store(true, Ordering::Relaxed);
            have_current = true;
        } else {
            link.send(hp::DRAIN, 0, b"");
        }
        core.holders.lock().unwrap().push(link.clone());
        crate::holder::run_reader(core, link, w.read, w.dec);
    }
    // Live records nobody holds: kept ones get a new shell, others end.
    for t in terms {
        let (live, held, keep) = {
            let st = t.lock();
            (st.rec.live(), st.holder.is_some(), st.rec.keep)
        };
        if !live || held {
            continue;
        }
        if keep {
            {
                let mut st = t.lock();
                st.rec.pid = None;
                st.lost = true;
                if st.rec.reason.is_none() {
                    st.rec.reason = Some("stopped_by_restart".into());
                }
                let ident = st.rec.identity.clone();
                let (c, r) = (st.rec.cols, st.rec.rows);
                st.screen = Some(regina_vt::Screen::new(c, r, core.config.scrollback_bytes(), &ident));
            }
            let (c, t) = (core.clone(), t.clone());
            tokio::spawn(async move { crate::keep::replace_now(&c, &t).await });
        } else {
            let mut st = t.lock();
            st.rec.state = "finished".into();
            st.rec.reason = Some("stopped_by_restart".into());
            st.rec.pid = None;
            st.rec.finished_ms = Some(store::now_ms());
        }
    }
    core.dirty();
}

/// A previous server's state on this computer, when this session's core has
/// none of its own yet (H9): logged once and offered in `server.status`.
/// Looked for before the first client is accepted (a few directory reads),
/// so the first `server.status` already carries it: an app asks once per
/// connection.
fn look_for_previous(core: &Arc<Core>) {
    if !core.terms().is_empty() {
        return;
    }
    let Some(found) = crate::previous::offer(&core.paths, true) else { return };
    crate::log(&format!(
        "a previous server's state is at {} ({} terminals, {} running): `rgn migrate --auto` imports it, its programs keep running",
        found.dir.display(),
        found.terminals,
        found.live
    ));
    *core.previous.lock().unwrap() = Some(found);
}

async fn futures_all<F: std::future::Future>(fs: Vec<F>) -> Vec<F::Output> {
    let mut out = Vec::with_capacity(fs.len());
    for f in fs {
        out.push(f.await);
    }
    out
}

/// Rebuilds an adopted terminal's screen: its snapshot plus the output
/// since (exact), or the whole tail (inexact, then a nudge to redraw).
fn restore_screen(core: &Core, t: &Term, entry: &Value, tail: &[u8], previous: &str) {
    let snap = core.paths.state.join("screens").join(format!("{}.snap", t.addr));
    let raw = entry["raw_offset"].as_u64().unwrap_or(0);
    let saved = entry["saved_offset"].as_u64().unwrap_or(0);
    let cols = entry["cols"].as_u64().unwrap_or(80) as u16;
    let rows = entry["rows"].as_u64().unwrap_or(24) as u16;
    let mut st = t.lock();
    let ident = st.rec.identity.clone();
    let restored = std::fs::read(&snap).ok().and_then(|b| regina_vt::Screen::restore(&b, core.config.scrollback_bytes(), &ident));
    let _ = std::fs::remove_file(&snap);
    let exact = restored.is_some() && previous == "handover" && saved >= raw && saved - raw <= tail.len() as u64;
    let mut screen = match restored {
        Some(s) if exact => s,
        _ => regina_vt::Screen::new(cols, rows, core.config.scrollback_bytes(), &ident),
    };
    let from = if exact { (saved - raw) as usize } else { 0 };
    let _ = screen.feed(&tail[from..]);
    screen.resize(cols, rows);
    st.screen = Some(screen);
    st.rec.cols = cols;
    st.rec.rows = rows;
    st.rec.screen = if exact { "exact" } else { "inexact" }.into();
    st.base_size = (cols, rows);
    if !exact
        && let Some(h) = &st.holder
    {
        let nudge = |c: u16, r: u16| serde_json::to_vec(&json!({"cols": c, "rows": r})).unwrap();
        h.send(hp::RESIZE, t.num, &nudge(cols, rows.saturating_sub(1).max(1)));
        h.send(hp::RESIZE, t.num, &nudge(cols, rows));
    }
}

/// `server.stop` (H6): programs end, kept terminals are parked, holders shut down.
pub async fn stop(core: &Arc<Core>) {
    core.state.store(STOPPING, Ordering::SeqCst);
    let live: Vec<Arc<Term>> = core.terms().into_iter().filter(|t| t.live() && t.lock().rec.pid.is_some()).collect();
    let mut tasks = Vec::new();
    for t in live {
        tasks.push(tokio::spawn(async move {
            let mut rx = t.changed.subscribe();
            for (sig, wait) in [(hp::SIGHUP, 500), (hp::SIGTERM, 500), (hp::SIGKILL, 2000)] {
                let h = t.lock().holder.clone();
                if let Some(h) = h {
                    h.send(hp::SIGNAL, t.num, &serde_json::to_vec(&json!({"signal": sig})).unwrap());
                }
                let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
                while t.lock().holder.is_some() && tokio::time::Instant::now() < deadline {
                    let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
                }
                if t.lock().holder.is_none() {
                    break;
                }
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
    let holders: Vec<_> = core.holders.lock().unwrap().clone();
    for h in &holders {
        h.goodbye("shutdown", Duration::from_secs(2)).await;
    }
    for t in core.terms() {
        let mut st = t.lock();
        if !st.rec.live() {
            continue;
        }
        st.holder = None;
        if st.rec.keep {
            st.rec.pid = None;
            st.rec.reason = Some("server_stop".into());
        } else if st.rec.pid.is_some() {
            st.rec.state = "finished".into();
            st.rec.reason = Some("server_stop".into());
            st.rec.finished_ms = Some(store::now_ms());
        }
    }
    save_now(core);
}

fn save_now(core: &Core) {
    let file = core.registry_file();
    let _ = store::write_atomic(&core.paths.file("terminals.json"), &serde_json::to_vec(&file).unwrap());
}

/// A planned handover (`server.restart`, SIGTERM; H5): screens and registry
/// saved, holders keep the programs, the next core adopts them.
pub async fn handover(core: &Arc<Core>) {
    if core.state.swap(RESTARTING, Ordering::SeqCst) != crate::core::RUNNING {
        return;
    }
    let _ = std::fs::remove_file(&core.paths.socket);
    // GOODBYE first, to every holder at once: each records `saved_offset` at
    // the end of what it sent us and answers BYE behind that output. Our
    // reader applies every OUTPUT before the BYE, so once a holder said BYE
    // its screens hold exactly the bytes up to `saved_offset`: the snapshot
    // taken now plus the tail after it is the whole stream (H5, "exact").
    // Snapshotting first would lose whatever arrived in between.
    let holders: Vec<_> = core.holders.lock().unwrap().clone();
    let byes: Vec<_> = holders.iter().map(|h| h.send_goodbye("handover")).collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut said_bye: Vec<String> = Vec::new();
    for (h, rx) in holders.iter().zip(byes) {
        if let Some(rx) = rx
            && tokio::time::timeout_at(deadline, rx).await.is_ok_and(|r| r.is_ok())
        {
            said_bye.push(h.instance.clone());
        }
    }
    let dir = core.paths.state.join("screens");
    let _ = paths::mkdir_private(&dir);
    let snaps: Vec<(String, Vec<u8>)> = core
        .terms()
        .iter()
        .filter_map(|t| {
            let st = t.lock();
            if !st.rec.live() {
                return None;
            }
            // A holder that never said BYE may have sent output we did not
            // read: no snapshot, so the next core rebuilds from its tail (inexact).
            let held = st.holder.as_ref()?;
            if !said_bye.contains(&held.instance) {
                return None;
            }
            st.screen.as_ref().and_then(|s| s.snapshot()).map(|b| (t.addr.clone(), b))
        })
        .collect();
    let d2 = dir.clone();
    let _ = tokio::task::spawn_blocking(move || {
        for (a, b) in snaps {
            let _ = store::write_atomic(&d2.join(format!("{a}.snap")), &b);
        }
    })
    .await;
    save_now(core);
    core.shutdown.notify_one();
}

/// `restart-env.json` (H5): the environment for the next core.
pub fn write_restart_env(core: &Core, env: Option<serde_json::Map<String, Value>>) {
    let Some(env) = env else { return };
    let vars: Vec<Value> = env
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|v| json!([{"Unix": k.as_bytes()}, {"Unix": v.as_bytes()}])))
        .collect();
    let doc = json!({
        "machine_id": store::os_machine_id(), "boot_id": std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim(),
        "written_ms": store::now_ms(), "vars": vars, "fresh": true,
    });
    let _ = store::write_atomic(&core.paths.file("restart-env.json"), &serde_json::to_vec(&doc).unwrap());
}

fn linger_watch(core: &Arc<Core>) {
    let c = Arc::downgrade(core);
    tokio::spawn(async move {
        loop {
            let Some(core) = c.upgrade() else { return };
            let l = tokio::task::spawn_blocking(crate::platform::linger).await.unwrap_or((None, None));
            *core.linger.lock().unwrap() = l;
            drop(core);
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[allow(dead_code)]
fn _record(_: &Record) {}
