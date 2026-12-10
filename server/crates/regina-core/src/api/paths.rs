//! `terminal.paths` (feature `terminal_paths`): whether file paths a terminal printed exist on this
//! machine, so the desktop app links only real ones (docs/file-links.md).
//!
//! A path is resolved the way the terminal's shell would: `~` and `~/…` against this core's home, an
//! absolute path as it is, anything else against the working directory of the program in the
//! terminal's foreground now (else the last one seen, else where the terminal started). Each answer
//! says whether it exists and whether it is a folder, nothing else: no content, no listing, no owner
//! or size. Everything runs as the core's own user, so a path that user cannot reach answers
//! "missing", exactly as a path that does not exist.
//!
//! Bounded on purpose, because a viewer asks for every path on its visible rows: at most
//! [`MAX_PATHS`] paths of at most [`MAX_PATH_BYTES`] each per call, [`SLOTS`] calls at once,
//! [`RATE`] calls per second for the whole core, and answers kept for [`CACHE_TTL`] (at most
//! [`CACHE_MAX`] of them), so a screen that is drawn again costs no new `stat`.
//!
//! The `stat`s run on the blocking pool and a call waits for them at most [`STAT_TIMEOUT`]: a path
//! on a hung network or FUSE mount answers `unavailable` instead of holding the call. The stuck
//! thread keeps its slot until the kernel lets it go, so at most [`SLOTS`] threads can ever be
//! stuck there, and the rest of the core never waits on them.

use super::{Ctx, need_str, strings_param, target};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Paths in one call.
pub const MAX_PATHS: usize = 64;
/// Bytes in one path.
pub const MAX_PATH_BYTES: usize = 4096;
/// Calls answered at once.
pub const SLOTS: usize = 2;
/// Calls per second, for the whole core.
pub const RATE: u32 = 20;
/// How long an answer is reused.
pub const CACHE_TTL: Duration = Duration::from_secs(2);
/// Answers kept at most (the cache is emptied when it is full).
pub const CACHE_MAX: usize = 4096;
/// How long a call waits for its `stat`s (a hung mount answers `unavailable`).
pub const STAT_TIMEOUT: Duration = Duration::from_millis(1500);

/// The core's side of `terminal.paths`: its slots, its rate window and its cache.
pub struct PathChecks {
    /// Held by the blocking task itself, so a `stat` stuck past [`STAT_TIMEOUT`] keeps its slot.
    slots: Arc<tokio::sync::Semaphore>,
    window: Mutex<(Instant, u32)>,
    cache: Mutex<HashMap<PathBuf, (Instant, Kind)>>,
}

impl Default for PathChecks {
    fn default() -> Self {
        PathChecks {
            slots: Arc::new(tokio::sync::Semaphore::new(SLOTS)),
            window: Mutex::new((Instant::now(), 0)),
            cache: Mutex::new(HashMap::new()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Missing,
    Dir,
    File,
    Other,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Missing => "",
            Kind::Dir => "dir",
            Kind::File => "file",
            Kind::Other => "other",
        }
    }
}

impl PathChecks {
    /// One more call in this second, or `false` when the core had [`RATE`] already.
    fn admit(&self, now: Instant) -> bool {
        let mut w = self.window.lock().unwrap();
        if now.duration_since(w.0) >= Duration::from_secs(1) {
            *w = (now, 0);
        }
        if w.1 >= RATE {
            return false;
        }
        w.1 += 1;
        true
    }

    fn cached(&self, p: &Path, now: Instant) -> Option<Kind> {
        let c = self.cache.lock().unwrap();
        c.get(p).filter(|(at, _)| now.duration_since(*at) < CACHE_TTL).map(|(_, k)| *k)
    }

    fn remember(&self, p: PathBuf, k: Kind, now: Instant) {
        let mut c = self.cache.lock().unwrap();
        if c.len() >= CACHE_MAX {
            c.clear();
        }
        c.insert(p, (now, k));
    }
}

/// `path` resolved against `home` and `cwd` and cleaned of `.` and `..` without touching the disk
/// (as a shell's `cd` does by default). `None` when it cannot be (a `~user` form, a relative path
/// with no absolute working directory).
pub fn resolve(path: &str, home: &Path, cwd: &str) -> Option<PathBuf> {
    let joined = if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path.starts_with('~') {
        return None;
    } else if path.starts_with('/') {
        PathBuf::from(path)
    } else if cwd.starts_with('/') {
        Path::new(cwd).join(path)
    } else {
        return None;
    };
    let mut out = PathBuf::from("/");
    for c in joined.components() {
        match c {
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    Some(out)
}

fn kind_of(p: &Path) -> Kind {
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => Kind::Dir,
        Ok(m) if m.is_file() => Kind::File,
        Ok(_) => Kind::Other,
        Err(_) => Kind::Missing,
    }
}

/// `check` run over `todo` on the blocking pool, waited for at most `timeout`. `slot` goes with the
/// task: a check that never returns keeps it, and no more than the slots can pile up.
async fn check_all(
    todo: Vec<PathBuf>,
    slot: tokio::sync::OwnedSemaphorePermit,
    timeout: Duration,
    check: fn(&Path) -> Kind,
) -> Result<Vec<(PathBuf, Kind)>, RpcError> {
    let job = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        todo.into_iter().map(|p| {
            let k = check(&p);
            (p, k)
        }).collect()
    });
    match tokio::time::timeout(timeout, job).await {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(_)) => Err(RpcError::unavailable("the check failed".to_string())),
        Err(_) => Err(RpcError::unavailable("a path check did not finish in time (a slow or hung mount); ask again later".to_string())),
    }
}

fn paths_param(p: &Value) -> Result<Vec<String>, RpcError> {
    let paths = strings_param(p, "paths")?.ok_or_else(|| RpcError::invalid("missing paths"))?;
    if paths.len() > MAX_PATHS {
        return Err(RpcError::invalid(format!("at most {MAX_PATHS} paths in one call")));
    }
    if let Some(bad) = paths.iter().find(|s| s.is_empty() || s.len() > MAX_PATH_BYTES || s.contains('\0')) {
        let why = if bad.is_empty() { "an empty path".to_string() } else if bad.contains('\0') { "a path with a NUL".into() } else { format!("a path longer than {MAX_PATH_BYTES} bytes") };
        return Err(RpcError::invalid(why));
    }
    Ok(paths)
}

/// `terminal.paths {terminal, paths}`: `{cwd, user, host, entries: [{path, abs, exists, kind}]}`, one
/// entry per path asked, in order. `abs` is `""` and `exists` false when a path cannot be resolved.
pub async fn paths(ctx: &Ctx, p: &Value) -> RpcResult {
    need_str(p, "terminal")?;
    let t = target(ctx, p)?;
    let asked = paths_param(p)?;
    let checks = &ctx.core.path_checks;
    let busy = || RpcError::unavailable("too many path checks at once; ask again shortly".to_string());
    if !checks.admit(Instant::now()) {
        return Err(busy());
    }
    let slot = checks.slots.clone().try_acquire_owned().map_err(|_| busy())?;
    // The foreground program's folder now (a shell's `cd`), else the last one seen, else the start's.
    // An empty one (a process whose folder cannot be read: another user's, or Windows) is no folder.
    let fg = super::terminal::refresh_foreground(&t).await;
    let cwd = fg.as_ref().and_then(|f| f["cwd"].as_str().filter(|c| !c.is_empty()).map(str::to_string)).unwrap_or_else(|| {
        let st = t.lock();
        st.rec.last_cwd.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| st.rec.cwd.clone())
    });
    let home = crate::paths::home();
    let resolved: Vec<Option<PathBuf>> = asked.iter().map(|a| resolve(a, &home, &cwd)).collect();
    let now = Instant::now();
    // This call's answers, kept apart from the shared cache (another call may empty it meanwhile).
    let mut kinds: HashMap<PathBuf, Kind> = HashMap::new();
    let mut todo: Vec<PathBuf> = Vec::new();
    for r in resolved.iter().flatten() {
        if kinds.contains_key(r) || todo.contains(r) {
            continue;
        }
        match checks.cached(r, now) {
            Some(k) => {
                kinds.insert(r.clone(), k);
            }
            None => todo.push(r.clone()),
        }
    }
    if !todo.is_empty() {
        for (p, k) in check_all(todo, slot, STAT_TIMEOUT, kind_of).await? {
            checks.remember(p.clone(), k, now);
            kinds.insert(p, k);
        }
    }
    let entries: Vec<Value> = asked
        .iter()
        .zip(&resolved)
        .map(|(a, r)| {
            let kind = r.as_ref().and_then(|r| kinds.get(r).copied()).unwrap_or(Kind::Missing);
            json!({
                "path": a,
                "abs": r.as_ref().map(|r| r.to_string_lossy().into_owned()).unwrap_or_default(),
                "exists": kind != Kind::Missing,
                "kind": kind.word(),
            })
        })
        .collect();
    let (user, _) = super::server::user();
    Ok(json!({"cwd": cwd, "user": user, "host": crate::store::hostname(), "entries": entries}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_like_a_shell() {
        let home = Path::new("/home/u");
        assert_eq!(resolve("~", home, "/w"), Some(PathBuf::from("/home/u")));
        assert_eq!(resolve("~/a/b", home, "/w"), Some(PathBuf::from("/home/u/a/b")));
        assert_eq!(resolve("/etc/./x/../hosts", home, "/w"), Some(PathBuf::from("/etc/hosts")));
        assert_eq!(resolve("./src/a.rs", home, "/w/p"), Some(PathBuf::from("/w/p/src/a.rs")));
        assert_eq!(resolve("../q", home, "/w/p"), Some(PathBuf::from("/w/q")));
        assert_eq!(resolve("src/a.rs", home, "/w"), Some(PathBuf::from("/w/src/a.rs")));
        assert_eq!(resolve("/../../x", home, "/w"), Some(PathBuf::from("/x")), "never above the root");
        assert_eq!(resolve("~root/x", home, "/w"), None, "another user's home is not expanded");
        assert_eq!(resolve("a", home, ""), None, "no folder to resolve against");
    }

    #[test]
    fn the_rate_window_admits_rate_calls_a_second() {
        let c = PathChecks::default();
        let t0 = Instant::now();
        for _ in 0..RATE {
            assert!(c.admit(t0));
        }
        assert!(!c.admit(t0));
        assert!(c.admit(t0 + Duration::from_millis(1001)), "a new second");
    }

    #[test]
    fn the_cache_expires_and_never_grows_past_its_cap() {
        let c = PathChecks::default();
        let t0 = Instant::now();
        c.remember(PathBuf::from("/a"), Kind::Dir, t0);
        assert_eq!(c.cached(Path::new("/a"), t0), Some(Kind::Dir));
        assert_eq!(c.cached(Path::new("/a"), t0 + CACHE_TTL), None);
        for i in 0..CACHE_MAX + 10 {
            c.remember(PathBuf::from(format!("/p{i}")), Kind::File, t0);
        }
        assert!(c.cache.lock().unwrap().len() <= CACHE_MAX);
    }

    /// A `stat` that hangs (a dead NFS or FUSE mount) answers `unavailable` in time, keeps its slot
    /// while it is stuck so stuck threads cannot pile up, and gives it back once it returns.
    #[tokio::test]
    async fn a_hung_stat_times_out_and_keeps_its_slot() {
        static GATE: Mutex<bool> = Mutex::new(false);
        static WAKE: std::sync::Condvar = std::sync::Condvar::new();
        fn hangs(_: &Path) -> Kind {
            let mut open = GATE.lock().unwrap();
            while !*open {
                open = WAKE.wait(open).unwrap();
            }
            Kind::File
        }
        let c = PathChecks::default();
        let slot = c.slots.clone().try_acquire_owned().unwrap();
        let t0 = Instant::now();
        let r = check_all(vec![PathBuf::from("/mnt/dead/x")], slot, Duration::from_millis(100), hangs).await;
        assert!(r.is_err(), "a hung stat is not waited for");
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(c.slots.available_permits(), SLOTS - 1, "the stuck thread still holds its slot");
        *GATE.lock().unwrap() = true;
        WAKE.notify_all();
        for _ in 0..200 {
            if c.slots.available_permits() == SLOTS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(c.slots.available_permits(), SLOTS, "released once the stat returns");
        let slot = c.slots.clone().try_acquire_owned().unwrap();
        let ok = check_all(vec![PathBuf::from("/")], slot, STAT_TIMEOUT, kind_of).await.unwrap();
        assert_eq!(ok, vec![(PathBuf::from("/"), Kind::Dir)]);
    }

    #[test]
    fn bad_parameters_are_refused() {
        assert!(paths_param(&json!({})).is_err());
        assert!(paths_param(&json!({"paths": ["a", 1]})).is_err());
        assert!(paths_param(&json!({"paths": [""]})).is_err());
        assert!(paths_param(&json!({"paths": ["a\u{0}b"]})).is_err());
        assert!(paths_param(&json!({"paths": ["x".repeat(MAX_PATH_BYTES + 1)]})).is_err());
        let many: Vec<String> = (0..=MAX_PATHS).map(|i| format!("/{i}")).collect();
        assert!(paths_param(&json!({"paths": many})).is_err());
        assert_eq!(paths_param(&json!({"paths": ["/a", "~/b"]})).unwrap(), vec!["/a".to_string(), "~/b".to_string()]);
    }
}
