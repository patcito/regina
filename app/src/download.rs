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
/// there) into `dir`, keeping its name.
pub fn request(machine: &str, path: &str, cwd: Option<&str>, dir: &Path) -> Value {
    // Core has no `~`: a relative path there starts at that machine's home.
    let (path, cwd) = match path.strip_prefix("~/") {
        Some(rest) => (rest, None),
        None => (path, cwd),
    };
    let mut from = json!({ "path": path, "on": machine });
    if let Some(cwd) = cwd.filter(|_| !path.starts_with('/')) {
        from["cwd"] = cwd.into();
    }
    let mut to = dir.to_string_lossy().into_owned();
    if !to.ends_with(std::path::MAIN_SEPARATOR) && !to.ends_with('/') {
        to.push('/');
    }
    json!({ "from": from, "to": { "path": to } })
}

/// Copies the file here (blocking: call it off the UI thread) and returns
/// where it landed.
pub fn fetch(core: &Core, machine: &str, path: &str, cwd: Option<&str>) -> Result<String, String> {
    let dir = folder();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let reply = core.call_timeout("file.copy", request(machine, path, cwd, &dir), Duration::from_secs(3600)).map_err(|e| {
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
        let dir = Path::new("/home/me/Downloads");
        assert_eq!(request("vps", "/srv/a.log", Some("/srv"), dir), json!({
            "from": { "path": "/srv/a.log", "on": "vps" }, "to": { "path": "/home/me/Downloads/" }
        }));
        assert_eq!(request("vps", "logs/a.log", Some("/srv/app"), dir)["from"], json!({ "path": "logs/a.log", "on": "vps", "cwd": "/srv/app" }));
        assert_eq!(request("vps", "~/a.log", Some("/srv/app"), dir)["from"], json!({ "path": "a.log", "on": "vps" }));
        assert_eq!(request("vps", "a.log", None, dir)["from"], json!({ "path": "a.log", "on": "vps" }));
        assert_eq!(name("/srv/app/a.log"), "a.log");
    }
}
