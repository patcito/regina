//! `fil            assert_eq!(all.iter().any(|e| e.lossy && e.name.starts_with("bad")), bad_name);.list` (feature `file_list`): one page of a folder of this machine, for the phone app's file
//! browser (docs/file-manager.md). The app opens it at a path the terminal printed and the core
//! confirmed with `terminal.paths`; from there the person walks up and down the tree.
//!
//! What it answers is what `stat` already tells this core's own user, entry by entry: the name, the
//! kind (a symbolic link is `symlink`, with the kind of what it points to in `target`, never the
//! link's text), the size, the time of the last change and the permission bits. It reads no file and
//! never goes into a sub-folder. A folder its user cannot read answers `denied`.
//!
//! Bounded like `terminal.paths`: a path of at most [`MAX_PATH_BYTES`] (absolute, or `~` and `~/…`
//! against this core's home), at most [`MAX_PAGE`] entries a page, at most [`MAX_SCAN`] entries read
//! from one folder (the answer says `truncated` past that), [`SLOTS`] calls at once and [`RATE`] a
//! second for the whole core. The folder is read on the blocking pool and a call waits for it at
//! most [`LIST_TIMEOUT`]: a folder on a hung network or FUSE mount answers `unavailable`, and the
//! stuck thread keeps its slot until the kernel lets it go, so no more than [`SLOTS`] can pile up.
//!
//! Entries are sorted folders first (a link to a folder counts as one), then by name ignoring case.
//! A page goes on after the entry its `next` cursor names, so a file added or removed between two
//! pages moves no entry into or out of a page already shown.

use super::{Ctx, need_str, str_param, u64_param};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bytes in the path (and in a cursor, which holds a name).
pub const MAX_PATH_BYTES: usize = 4096;
/// Entries in one page at most, and when the call names no `limit`.
pub const MAX_PAGE: usize = 500;
pub const DEFAULT_PAGE: usize = 200;
/// Entries read from one folder at most; past it the answer is `truncated`.
pub const MAX_SCAN: usize = 20_000;
/// Calls answered at once.
pub const SLOTS: usize = 2;
/// Calls per second, for the whole core.
pub const RATE: u32 = 20;
/// How long a call waits for its folder (a hung mount answers `unavailable`).
pub const LIST_TIMEOUT: Duration = Duration::from_millis(1500);

/// The core's side of `file.list`: its slots and its rate window.
pub struct Listings {
    /// Held by the blocking task itself, so a read stuck past [`LIST_TIMEOUT`] keeps its slot.
    slots: Arc<tokio::sync::Semaphore>,
    window: Mutex<(Instant, u32)>,
}

impl Default for Listings {
    fn default() -> Self {
        Listings { slots: Arc::new(tokio::sync::Semaphore::new(SLOTS)), window: Mutex::new((Instant::now(), 0)) }
    }
}

impl Listings {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Dir => "dir",
            Kind::File => "file",
            Kind::Symlink => "symlink",
            Kind::Other => "other",
        }
    }
}

/// One entry of a folder, as `lstat` and (for a link) `stat` see it.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    name: String,
    /// The name is not UTF-8 and `name` is a lossy copy: it cannot be asked for by that name.
    lossy: bool,
    kind: Kind,
    /// What a link points to: `dir`, `file`, `other`, or `""` for a link that leads nowhere.
    target: &'static str,
    size: u64,
    mtime_ms: u64,
    /// `rwxr-xr-x` (Unix permission bits), `""` where there are none.
    mode: String,
    /// A regular file (or a link to one) with an execute bit.
    exec: bool,
}

impl Entry {
    /// Sorted with the folders first: a folder, or a link to one.
    fn is_dir(&self) -> bool {
        self.kind == Kind::Dir || (self.kind == Kind::Symlink && self.target == "dir")
    }
}

/// The order of a listing: folders first, then the name ignoring case, then byte for byte.
fn order(a_dir: bool, a: &str, b_dir: bool, b: &str) -> Ordering {
    b_dir.cmp(&a_dir).then_with(|| a.to_lowercase().cmp(&b.to_lowercase())).then_with(|| a.cmp(b))
}

/// A cursor: the entry a page ended on, `d/<name>` for a folder and `f/<name>` otherwise.
fn cursor_of(e: &Entry) -> String {
    format!("{}/{}", if e.is_dir() { "d" } else { "f" }, e.name)
}

fn parse_cursor(c: &str) -> Result<(bool, &str), RpcError> {
    match c.split_at_checked(2) {
        Some(("d/", name)) => Ok((true, name)),
        Some(("f/", name)) => Ok((false, name)),
        _ => Err(RpcError::invalid("cursor is not one this call gave")),
    }
}

/// Permission bits as `ls` writes them (Unix only: Windows has none to show).
#[cfg(any(unix, test))]
fn mode_text(m: u32) -> String {
    let bits = [(0o400, 'r'), (0o200, 'w'), (0o100, 'x'), (0o040, 'r'), (0o020, 'w'), (0o010, 'x'), (0o004, 'r'), (0o002, 'w'), (0o001, 'x')];
    bits.iter().map(|(b, c)| if m & b != 0 { *c } else { '-' }).collect()
}

fn millis(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn entry(dir: &Path, name: &std::ffi::OsStr) -> Entry {
    let shown = name.to_string_lossy();
    let lossy = matches!(shown, std::borrow::Cow::Owned(_));
    let path = dir.join(name);
    let mut e = Entry { name: shown.into_owned(), lossy, kind: Kind::Other, target: "", size: 0, mtime_ms: 0, mode: String::new(), exec: false };
    let Ok(lmd) = std::fs::symlink_metadata(&path) else { return e };
    let ft = lmd.file_type();
    e.kind = if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    };
    // A link is described by what it points to (as `stat`, `terminal.paths` and `file.read` see it),
    // never by the text of the link.
    let md = if e.kind == Kind::Symlink {
        match std::fs::metadata(&path) {
            Ok(m) => {
                e.target = if m.is_dir() { "dir" } else if m.is_file() { "file" } else { "other" };
                m
            }
            Err(_) => lmd,
        }
    } else {
        lmd
    };
    e.size = if md.is_dir() { 0 } else { md.len() };
    e.mtime_ms = millis(md.modified());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = md.permissions().mode();
        e.mode = mode_text(m);
        e.exec = md.is_file() && m & 0o111 != 0;
    }
    e
}

/// Why a folder cannot be listed, as the call answers it.
fn list_err(path: &Path, e: &std::io::Error) -> RpcError {
    match e.kind() {
        std::io::ErrorKind::NotFound => RpcError::not_found(format!("{} does not exist", path.display())),
        std::io::ErrorKind::PermissionDenied => RpcError::new("denied", format!("{} cannot be read by this core's user", path.display())),
        std::io::ErrorKind::NotADirectory => RpcError::invalid(format!("{} is not a folder", path.display())),
        _ => RpcError::new("io", format!("cannot list {}: {e}", path.display())),
    }
}

/// A folder read whole (up to `scan` entries) and sorted. `Err` for a folder that cannot be read.
fn read_folder(dir: &Path, scan: usize) -> Result<(Vec<Entry>, bool), RpcError> {
    let md = std::fs::metadata(dir).map_err(|e| list_err(dir, &e))?;
    if !md.is_dir() {
        return Err(RpcError::invalid(format!("{} is not a folder", dir.display())));
    }
    let rd = std::fs::read_dir(dir).map_err(|e| list_err(dir, &e))?;
    let mut out = Vec::new();
    let mut truncated = false;
    for item in rd {
        if out.len() >= scan {
            truncated = true;
            break;
        }
        let Ok(item) = item else { continue };
        out.push(entry(dir, &item.file_name()));
    }
    // The same order as [`order`], each name folded once rather than at every comparison (20 000 entries).
    out.sort_by_cached_key(|e| (!e.is_dir(), e.name.to_lowercase(), e.name.clone()));
    Ok((out, truncated))
}

/// `read` run on the blocking pool, waited for at most `timeout`. `slot` goes with the task: a read
/// that never returns keeps it, and no more than the slots can pile up.
async fn read_bounded<T: Send + 'static>(
    slot: tokio::sync::OwnedSemaphorePermit,
    timeout: Duration,
    read: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    let job = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        read()
    });
    match tokio::time::timeout(timeout, job).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(RpcError::unavailable("the folder could not be read".to_string())),
        Err(_) => Err(RpcError::unavailable("the folder did not answer in time (a slow or hung mount); ask again later".to_string())),
    }
}

/// The folder a call names: absolute, or `~` and `~/…` against `home`, cleaned of `.` and `..`
/// without touching the disk. Anything else is refused: the app only asks for paths the core gave it.
pub fn folder_param(path: &str, home: &Path) -> Result<PathBuf, RpcError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return Err(RpcError::invalid(if path.contains('\0') { "a path with a NUL".to_string() } else { format!("path must be 1 to {MAX_PATH_BYTES} bytes") }));
    }
    if !(path.starts_with('/') || path == "~" || path.starts_with("~/")) {
        return Err(RpcError::invalid("path must be absolute (or ~/…)"));
    }
    super::paths::resolve(path, home, "").ok_or_else(|| RpcError::invalid("path must be absolute (or ~/…)"))
}

/// One page of `all` after `cursor`, at most `limit` entries, and the cursor of the next page.
fn page(all: &[Entry], cursor: Option<(bool, &str)>, limit: usize) -> (Vec<Entry>, Option<String>) {
    let start = match cursor {
        None => 0,
        Some((dir, name)) => all.partition_point(|e| order(e.is_dir(), &e.name, dir, name) != Ordering::Greater),
    };
    let rest = &all[start.min(all.len())..];
    let shown: Vec<Entry> = rest.iter().take(limit).cloned().collect();
    let next = (rest.len() > shown.len()).then(|| shown.last().map(cursor_of)).flatten();
    (shown, next)
}

/// `file.list {path, cursor?, limit?}` (`on` routes it to a machine): `{path, parent, entries:
/// [{name, kind, target, size, mtime_ms, mode, exec, lossy}], next, total, truncated}`.
pub async fn list(ctx: &Ctx, p: &Value) -> RpcResult {
    let home = crate::paths::home();
    let dir = folder_param(need_str(p, "path")?, &home)?;
    let limit = match u64_param(p, "limit")? {
        None => DEFAULT_PAGE,
        Some(0) => return Err(RpcError::invalid(format!("limit must be 1 to {MAX_PAGE}"))),
        Some(n) => (n as usize).min(MAX_PAGE),
    };
    let cursor = str_param(p, "cursor")?.filter(|c| !c.is_empty());
    if cursor.is_some_and(|c| c.len() > MAX_PATH_BYTES + 2) {
        return Err(RpcError::invalid("cursor is too long"));
    }
    let cursor = cursor.map(parse_cursor).transpose()?;
    let gate = &ctx.core.listings;
    let busy = || RpcError::unavailable("too many folder listings at once; ask again shortly".to_string());
    if !gate.admit(Instant::now()) {
        return Err(busy());
    }
    let slot = gate.slots.clone().try_acquire_owned().map_err(|_| busy())?;
    let at = dir.clone();
    let (all, truncated) = read_bounded(slot, LIST_TIMEOUT, move || read_folder(&at, MAX_SCAN)).await?;
    let (shown, next) = page(&all, cursor, limit);
    let entries: Vec<Value> = shown
        .iter()
        .map(|e| {
            json!({
                "name": e.name, "kind": e.kind.word(), "target": e.target, "size": e.size, "mtime_ms": e.mtime_ms,
                "mode": e.mode, "exec": e.exec, "lossy": e.lossy,
            })
        })
        .collect();
    let parent = dir.parent().map(|p| p.to_string_lossy().into_owned());
    Ok(json!({
        "path": dir.to_string_lossy(), "parent": parent, "entries": entries, "next": next,
        "total": all.len(), "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, kind: Kind, target: &'static str) -> Entry {
        Entry { name: name.into(), lossy: false, kind, target, size: 0, mtime_ms: 0, mode: String::new(), exec: false }
    }

    #[test]
    fn folders_come_first_then_names_ignoring_case() {
        let mut v = [e("b.txt", Kind::File, ""), e("Zed", Kind::Dir, ""), e("A.md", Kind::File, ""), e("link", Kind::Symlink, "dir"), e("alpha", Kind::Dir, ""), e("dead", Kind::Symlink, "")];
        v.sort_by(|a, b| order(a.is_dir(), &a.name, b.is_dir(), &b.name));
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "link", "Zed", "A.md", "b.txt", "dead"]);
    }

    #[test]
    fn pages_follow_their_cursor_whatever_is_added_before_it() {
        let mut all: Vec<Entry> = (0..7).map(|i| e(&format!("f{i}"), Kind::File, "")).collect();
        all.insert(0, e("d", Kind::Dir, ""));
        let (p1, next) = page(&all, None, 3);
        assert_eq!(p1.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["d", "f0", "f1"]);
        let next = next.unwrap();
        assert_eq!(next, "f/f1");
        // A file sorted before the cursor appears meanwhile: the next page is unchanged.
        all.insert(1, e("aaa", Kind::File, ""));
        let (p2, next2) = page(&all, Some(parse_cursor(&next).unwrap()), 3);
        assert_eq!(p2.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["f2", "f3", "f4"]);
        let (p3, end) = page(&all, Some(parse_cursor(&next2.unwrap()).unwrap()), 3);
        assert_eq!(p3.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["f5", "f6"]);
        assert_eq!(end, None, "the last page has no next");
        let (none, end) = page(&all, Some((false, "zzz")), 3);
        assert!(none.is_empty() && end.is_none());
    }

    #[test]
    fn only_absolute_and_home_paths_within_the_limits_are_taken() {
        let home = Path::new("/home/u");
        assert_eq!(folder_param("/srv/./a/../b", home).unwrap(), PathBuf::from("/srv/b"));
        assert_eq!(folder_param("~", home).unwrap(), PathBuf::from("/home/u"));
        assert_eq!(folder_param("~/x", home).unwrap(), PathBuf::from("/home/u/x"));
        assert_eq!(folder_param("/../..", home).unwrap(), PathBuf::from("/"));
        for bad in ["", "rel/a", "./a", "~root", "a\0b"] {
            assert!(folder_param(bad, home).is_err(), "{bad:?}");
        }
        assert!(folder_param(&format!("/{}", "x".repeat(MAX_PATH_BYTES)), home).is_err());
        assert!(folder_param(&format!("/{}", "x".repeat(MAX_PATH_BYTES - 1)), home).is_ok());
        assert!(parse_cursor("x/a").is_err());
        assert_eq!(parse_cursor("d/a b").unwrap(), (true, "a b"));
    }

    #[test]
    fn the_rate_window_admits_rate_calls_a_second() {
        let l = Listings::default();
        let t0 = Instant::now();
        for _ in 0..RATE {
            assert!(l.admit(t0));
        }
        assert!(!l.admit(t0));
        assert!(l.admit(t0 + Duration::from_millis(1001)));
    }

    #[test]
    fn modes_read_as_ls_writes_them() {
        assert_eq!(mode_text(0o755), "rwxr-xr-x");
        assert_eq!(mode_text(0o640), "rw-r-----");
        assert_eq!(mode_text(0), "---------");
    }

    /// A folder read that hangs (a dead NFS or FUSE mount) answers `unavailable` in time and keeps its
    /// slot while it is stuck; once the kernel lets it go, the slot is back.
    #[tokio::test]
    async fn a_hung_folder_times_out_and_keeps_its_slot() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let l = Listings::default();
        let slot = l.slots.clone().try_acquire_owned().unwrap();
        let t0 = Instant::now();
        let r: Result<(), RpcError> = read_bounded(slot, Duration::from_millis(100), move || {
            let _ = rx.recv();
            Ok(())
        })
        .await;
        assert_eq!(r.unwrap_err().kind, "unavailable");
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(l.slots.available_permits(), SLOTS - 1, "the stuck thread still holds its slot");
        tx.send(()).unwrap();
        for _ in 0..200 {
            if l.slots.available_permits() == SLOTS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(l.slots.available_permits(), SLOTS);
    }

    #[test]
    fn a_real_folder_lists_kinds_links_and_odd_names() {
        #[allow(unused_mut, unused_variables)]
        let mut bad_name = false;
        let root = std::env::temp_dir().join(format!("rgn-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("new\nline"), b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(root.join("run.sh"), b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(root.join("sub"), root.join("to-sub")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/x", root.join("dead")).unwrap();
            use std::os::unix::ffi::OsStrExt;
            // APFS (macOS) refuses a name that is not UTF-8 (EILSEQ, "Illegal byte sequence"): such a
            // name only exists where the file system takes any bytes (Linux).
            let odd = std::fs::write(root.join(std::ffi::OsStr::from_bytes(b"bad\xffname")), b"");
            assert!(odd.is_ok() || cfg!(target_os = "macos"), "{odd:?}");
            bad_name = odd.is_ok();
        }
        let (all, truncated) = read_folder(&root, MAX_SCAN).unwrap();
        assert!(!truncated);
        let get = |n: &str| all.iter().find(|e| e.name == n).unwrap_or_else(|| panic!("{n} in {all:?}"));
        assert_eq!(all[0].name, "sub");
        assert_eq!(get("a.txt").size, 5);
        assert_eq!(get("a.txt").kind, Kind::File);
        assert_eq!(get("new\nline").kind, Kind::File);
        #[cfg(unix)]
        {
            assert_eq!((get("to-sub").kind, get("to-sub").target), (Kind::Symlink, "dir"));
            assert_eq!(all[1].name, "to-sub", "a link to a folder is sorted with the folders");
            assert_eq!((get("dead").kind, get("dead").target), (Kind::Symlink, ""));
            assert!(get("run.sh").exec && get("run.sh").mode == "rwxr-xr-x");
            assert!(!get("a.txt").exec);
            assert_eq!(all.iter().any(|e| e.lossy && e.name.starts_with("bad")), bad_name, "a name that is not UTF-8 is listed lossy where it can exist");
        }
        let (few, truncated) = read_folder(&root, 2).unwrap();
        assert!(truncated && few.len() == 2, "the scan stops at its cap");
        assert_eq!(read_folder(&root.join("a.txt"), MAX_SCAN).unwrap_err().kind, "invalid_params");
        assert_eq!(read_folder(&root.join("nope"), MAX_SCAN).unwrap_err().kind, "not_found");
        let _ = std::fs::remove_dir_all(&root);
    }
}
