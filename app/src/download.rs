//! Downloads: a file on another machine copied into this computer's
//! Downloads folder through herdr-core (`file.copy`, as `hc cp vps:/path ~/Downloads/`).

use crate::hc::Core;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The Downloads folder here: `XDG_DOWNLOAD_DIR` (the environment, then
/// `user-dirs.dirs`) on Linux, else `~/Downloads`.
pub fn folder() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    if cfg!(target_os = "linux") {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).ok();
        if let Some(dir) = std::env::var("XDG_DOWNLOAD_DIR").ok().or_else(|| dirs.as_deref().and_then(user_dirs_download))
            && let Some(dir) = expand_home(&dir, &home)
        {
            return dir;
        }
    }
    home.join("Downloads")
}

/// `XDG_DOWNLOAD_DIR="$HOME/Downloads"` from a user-dirs.dirs file.
fn user_dirs_download(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let value = l.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?;
        Some(value.trim().trim_matches('"').to_owned())
    })
}

fn expand_home(dir: &str, home: &Path) -> Option<PathBuf> {
    let dir = match dir.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(dir),
    };
    // The spec says absolute or $HOME-relative; "$HOME/" alone means no folder.
    (dir.is_absolute() && dir != home).then_some(dir)
}

/// Whether selected terminal text reads as one file path (to offer as the default).
pub fn looks_like_path(text: &str) -> Option<&str> {
    let t = text.trim();
    let ok = !t.is_empty() && !t.contains(['\n', '\r', '\t']) && t.len() < 4096 && !t.ends_with('/')
        && (t.starts_with('/') || t.starts_with("~/") || t.starts_with("./") || t.starts_with("../") || t.contains('/') || t.contains('.'))
        && !t.contains("://");
    ok.then_some(t)
}

/// The file's name, for messages.
pub fn name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(path)
}

/// The `file.copy` request: `path` on `machine` (relative ones from `cwd`
/// there) into the file `to` here, reserved by `reserve`.
pub fn request(machine: &str, path: &str, cwd: Option<&str>, to: &Path) -> Value {
    // Core has no `~`: a relative path there starts at that machine's home.
    let (path, cwd) = match path.strip_prefix("~/") {
        Some(rest) => (rest, None),
        None => (path, cwd),
    };
    let mut from = json!({ "path": path, "on": machine });
    if let Some(cwd) = cwd.filter(|_| !path.starts_with('/')) {
        from["cwd"] = cwd.into();
    }
    json!({ "from": from, "to": { "path": to.to_string_lossy() } })
}

/// A file name safe to make here from another machine's path: its last part,
/// without separators; `download` when there is none.
fn local_name(path: &str) -> String {
    let name = name(path).replace(['/', '\\'], "_");
    let name = if cfg!(windows) { name.replace([':', '*', '?', '"', '<', '>', '|'], "_") } else { name };
    if name.is_empty() || name == "." || name == ".." { "download".into() } else { name }
}

/// A new, empty file in `dir` for `name`: `name`, else `stem (1).ext`,
/// `stem (2).ext`, ... Made exclusively (`create_new` also refuses a link
/// there), so a download never replaces a file or writes through a link, and
/// two downloads of one name get two files.
pub fn reserve(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let name = local_name(name);
    let (stem, ext) = match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&name[..i], &name[i..]),
        None => (name.as_str(), ""),
    };
    for n in 0..10_000u32 {
        let candidate = if n == 0 { dir.join(&name) } else { dir.join(format!("{stem} ({n}){ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("too many files named like {name}")))
}

/// Copies the file into this computer's Downloads (blocking: call it off the
/// UI thread) and returns where it landed.
pub fn fetch(core: &Core, machine: &str, path: &str, cwd: Option<&str>) -> Result<String, String> {
    fetch_into(core, &folder(), machine, path, cwd)
}

fn fetch_into(core: &Core, dir: &Path, machine: &str, path: &str, cwd: Option<&str>) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let to = reserve(dir, path).map_err(|e| format!("cannot make a file in {}: {e}", dir.display()))?;
    let reply = core.call_timeout("file.copy", request(machine, path, cwd, &to), Duration::from_secs(3600)).map_err(|e| {
        // The reserved file is still ours and empty: it goes.
        if std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_file() && m.len() == 0) {
            let _ = std::fs::remove_file(&to);
        }
        let e = format!("{e:#}");
        if e.contains("file.copy") && e.contains("unknown") {
            format!("This herdr-core cannot copy files between machines yet; update it. ({e})")
        } else {
            e
        }
    })?;
    reply.get("path").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("file.copy returned no path: {reply}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_downloads_folder_follows_user_dirs() {
        let home = Path::new("/home/me");
        let file = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n";
        let dir = user_dirs_download(file).unwrap();
        assert_eq!(expand_home(&dir, home), Some(PathBuf::from("/home/me/Téléchargements")));
        assert_eq!(expand_home("/data/dl", home), Some(PathBuf::from("/data/dl")));
        assert_eq!(expand_home("$HOME/", home), None, "no folder: fall back to ~/Downloads");
        assert_eq!(expand_home("relative", home), None);
        assert_eq!(user_dirs_download("XDG_MUSIC_DIR=\"$HOME/Music\""), None);
    }

    #[test]
    fn a_selected_path_is_offered_as_the_file_to_download() {
        for (text, want) in [
            ("/var/log/app.log", Some("/var/log/app.log")),
            ("  ~/notes.md \n", Some("~/notes.md")),
            ("dist/app.tar.gz", Some("dist/app.tar.gz")),
            ("report.pdf", Some("report.pdf")),
            ("hello world", None),
            ("two\nlines/x", None),
            ("https://example.com/a.txt", None),
            ("/srv/folder/", None),
            ("", None),
        ] {
            assert_eq!(looks_like_path(text), want, "{text:?}");
        }
    }

    #[test]
    fn the_copy_request_reads_there_and_keeps_the_name_here() {
        let dir = Path::new("/home/me/Downloads/a (1).log");
        assert_eq!(request("vps", "/srv/a.log", Some("/srv"), dir), json!({
            "from": { "path": "/srv/a.log", "on": "vps" }, "to": { "path": "/home/me/Downloads/a (1).log" }
        }), "into the reserved file, not the folder");
        assert_eq!(request("vps", "logs/a.log", Some("/srv/app"), dir)["from"], json!({ "path": "logs/a.log", "on": "vps", "cwd": "/srv/app" }));
        assert_eq!(request("vps", "~/a.log", Some("/srv/app"), dir)["from"], json!({ "path": "a.log", "on": "vps" }));
        assert_eq!(request("vps", "a.log", None, dir)["from"], json!({ "path": "a.log", "on": "vps" }));
        assert_eq!(name("/srv/app/a.log"), "a.log");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = crate::test_tmp().join(format!("herdr-download-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A download never replaces what is there: two `report.pdf`s (two
    /// remote files dropped at once) get two files, and the old one stays.
    #[test]
    fn a_download_gets_a_name_of_its_own() {
        let dir = scratch("names");
        std::fs::write(dir.join("report.pdf"), b"mine").unwrap();
        let a = reserve(&dir, "/srv/a/report.pdf").unwrap();
        let b = reserve(&dir, "/srv/b/report.pdf").unwrap();
        assert_eq!(a, dir.join("report (1).pdf"));
        assert_eq!(b, dir.join("report (2).pdf"));
        assert_eq!(std::fs::read(dir.join("report.pdf")).unwrap(), b"mine", "untouched");
        assert_eq!(reserve(&dir, "Makefile").unwrap(), dir.join("Makefile"));
        assert_eq!(reserve(&dir, "Makefile").unwrap(), dir.join("Makefile (1)"));
        assert_eq!(reserve(&dir, ".env").unwrap(), dir.join(".env"));
        assert_eq!(reserve(&dir, ".env").unwrap(), dir.join(".env (1)"));
        assert_eq!(reserve(&dir, "/srv/..").unwrap(), dir.join("download"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A link in Downloads is not written through: the download takes another name.
    #[cfg(unix)]
    #[test]
    fn a_download_never_writes_through_a_link() {
        let dir = scratch("link");
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        let downloads = dir.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        std::os::unix::fs::symlink(&outside, downloads.join("notes.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), downloads.join("dangling.txt")).unwrap();
        assert_eq!(reserve(&downloads, "notes.txt").unwrap(), downloads.join("notes (1).txt"));
        assert_eq!(reserve(&downloads, "dangling.txt").unwrap(), downloads.join("dangling (1).txt"));
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        assert!(!dir.join("nowhere").exists(), "a dangling link is not followed either");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A copy that fails leaves no empty file behind.
    #[test]
    fn a_failed_download_leaves_nothing() {
        let dir = scratch("failed");
        let err = fetch_into(&crate::hc::offline(), &dir, "vps", "/srv/a.log", None).unwrap_err();
        assert!(err.contains("lost the core"), "{err}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
