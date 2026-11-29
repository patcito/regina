//! `terminal.complete`: the file names a shell's own filename completion would
//! consider for a word, read where that shell is. The desktop app prefetches
//! them so a Tab on a slow link can be drawn before the shell's answer arrives
//! (the shell's answer stays authoritative).

use crate::rpc::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The most entries one answer carries.
pub const MAX_ENTRIES: usize = 512;
/// The most directory entries one answer reads, matching or not.
pub const MAX_SCANNED: usize = 65_536;
/// Listings read at once by this core; more are refused (`unavailable`).
const MAX_IN_FLIGHT: usize = 4;
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Foreground programs whose completion is filename completion by default.
const SHELLS: &[&str] = &["bash", "sh", "dash", "zsh", "fish", "ksh", "mksh"];

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct CompleteParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    #[arg(default_value = "", hide_default_value = true)]
    pub terminal: String,
    /// The word being completed, as typed: relative to the shell's working
    /// directory, or absolute. Its directory part names the directory listed.
    #[arg(long, default_value = "")]
    #[serde(default)]
    pub word: String,
}

#[derive(Serialize, Deserialize, JsonSchema, Debug, PartialEq)]
pub struct CompleteResult {
    /// The foreground shell's working directory now.
    pub cwd: String,
    /// The foreground shell's name (`bash`, `zsh`, ...): completion differs between shells.
    pub shell: String,
    /// The word's directory part as typed (`""` for the working directory), ending in `/`.
    pub dir: String,
    /// Entries of that directory whose names start with the word's last
    /// component, sorted by name; never `.` or `..`. A name that is not UTF-8
    /// comes with U+FFFD in place of what is not.
    pub entries: Vec<CompleteEntry>,
    /// More entries matched than `entries` holds, or the directory had more
    /// entries than one answer reads.
    pub truncated: bool,
}

#[derive(Serialize, Deserialize, JsonSchema, Debug, PartialEq)]
pub struct CompleteEntry {
    pub name: String,
    /// `dir`, `file`, or `link` (a symbolic link, whatever it points at).
    pub kind: String,
}

pub(crate) async fn terminal_complete(core: &crate::api::Call<'_>, p: CompleteParams) -> Result<CompleteResult, RpcError> {
    let id = crate::api::resolve(core, &p.terminal)?;
    let t = crate::api::record(core, id)?;
    let unavailable = |why: &str| RpcError::new("unavailable", why.to_string(), "");
    if !t.is_live() {
        return Err(unavailable("the terminal has finished"));
    }
    let Some(fg) = t.foreground else {
        return Err(unavailable("nothing runs in the foreground"));
    };
    let pid = fg.pid;
    let word = p.word;
    // A slow or hung file system must not pile up blocking threads.
    let slot = InFlight::take().ok_or_else(|| unavailable("too many listings at once"))?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        // The shell's working directory now, not when the foreground last changed.
        let fg = crate::foreground::about(pid).ok_or_else(|| unavailable("the foreground program is gone"))?;
        if !SHELLS.contains(&fg.name.as_str()) {
            return Err(unavailable("no shell in the foreground"));
        }
        let mut result = list(Path::new(&fg.cwd), &word).map_err(|why| unavailable(&why))?;
        result.shell = fg.name;
        Ok(result)
    })
    .await
    .map_err(|e| RpcError::internal(e.to_string()))?
}

/// One of the `MAX_IN_FLIGHT` listings; given back when dropped.
struct InFlight;

impl InFlight {
    fn take() -> Option<Self> {
        use std::sync::atomic::Ordering;
        IN_FLIGHT.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_IN_FLIGHT).then_some(n + 1)).ok().map(|_| InFlight)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// The entries `word` could complete to, from the directory it names under `cwd`.
pub fn list(cwd: &Path, word: &str) -> Result<CompleteResult, String> {
    if word.starts_with('~') || word.contains('$') {
        return Err("the shell expands this word itself".into());
    }
    let (dir, base) = match word.rfind('/') {
        Some(at) => (&word[..=at], &word[at + 1..]),
        None => ("", word),
    };
    let path: PathBuf = if dir.starts_with('/') { PathBuf::from(dir) } else { cwd.join(dir) };
    let mut entries = Vec::new();
    let mut truncated = false;
    for (scanned, entry) in std::fs::read_dir(&path).map_err(|e| e.to_string())?.enumerate() {
        if scanned == MAX_SCANNED {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        // Not skipped: a match the caller cannot see would make one match look unique.
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(base) || name == "." || name == ".." {
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        let kind = match entry.file_type() {
            Ok(t) if t.is_symlink() => "link",
            Ok(t) if t.is_dir() => "dir",
            _ => "file",
        };
        entries.push(CompleteEntry { name, kind: kind.into() });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(CompleteResult { cwd: cwd.to_string_lossy().into_owned(), shell: String::new(), dir: dir.to_string(), entries, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_words_directory_filtered_by_its_last_component() {
        let root = crate::test_tmp().join(format!("hc-complete-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(root.join("sub/alpha")).unwrap();
        std::fs::write(root.join("sub/alps"), "").unwrap();
        std::fs::write(root.join("sub/beta"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("sub/alpha"), root.join("sub/alink")).unwrap();
        let r = list(&root, "sub/al").unwrap();
        assert_eq!(r.dir, "sub/");
        let got: Vec<(&str, &str)> = r.entries.iter().map(|e| (e.name.as_str(), e.kind.as_str())).collect();
        #[cfg(unix)]
        assert_eq!(got, [("alink", "link"), ("alpha", "dir"), ("alps", "file")]);
        assert!(!r.truncated);
        // Absolute words, and the working directory itself.
        let abs = list(Path::new("/"), &format!("{}/sub/b", root.display())).unwrap();
        assert_eq!(abs.entries.len(), 1);
        let here = list(&root.join("sub"), "").unwrap();
        assert!(here.entries.iter().all(|e| e.name != "." && e.name != ".."));
        assert_eq!(list(&root, "~/x").unwrap_err(), "the shell expands this word itself");
        assert!(list(&root, "missing/x").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_are_not_utf8_are_listed_so_no_match_looks_unique() {
        use std::os::unix::ffi::OsStrExt;
        let root = crate::test_tmp().join(format!("hc-complete-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("ab"), "").unwrap();
        std::fs::write(root.join(std::ffi::OsStr::from_bytes(b"a\xff")), "").unwrap();
        let r = list(&root, "a").unwrap();
        let names: Vec<&str> = r.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["ab", "a\u{fffd}"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn at_most_max_in_flight_listings_run_at_once() {
        let slots: Vec<_> = std::iter::from_fn(InFlight::take).take(MAX_IN_FLIGHT + 1).collect();
        assert_eq!(slots.len(), MAX_IN_FLIGHT);
        drop(slots);
        assert!(InFlight::take().is_some(), "given back when done");
    }
}
