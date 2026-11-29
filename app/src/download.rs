//! Downloads: a file on another machine copied into this computer's
//! Downloads folder through herdr-core (`file.copy`, as `rgn cp vps:/path ~/Downloads/`).

mod publish;

use crate::hc::Core;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The Downloads folder here: `XDG_DOWNLOAD_DIR` (the environment, then
/// `user-dirs.dirs`) on Linux, else `~/Downloads`.
pub fn folder() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    if cfg!(target_os = "linux") {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).ok();
        if let Some(dir) = std::env::var("XDG_DOWNLOAD_DIR")
            .ok()
            .or_else(|| dirs.as_deref().and_then(user_dirs_download))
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
    let ok = !t.is_empty()
        && !t.contains(['\n', '\r', '\t'])
        && t.len() < 4096
        && !t.ends_with('/')
        && (t.starts_with('/')
            || t.starts_with("~/")
            || t.starts_with("./")
            || t.starts_with("../")
            || t.contains('/')
            || t.contains('.'))
        && !t.contains("://");
    ok.then_some(t)
}

/// The file's name, for messages.
pub fn name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path)
}

/// The `file.copy` request: `path` on `machine` (relative ones from `cwd`
/// there) into a private staging file here.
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
    let name = if cfg!(windows) {
        let name = name.replace(|c: char| c.is_control() || ":*?\"<>|".contains(c), "_");
        let name = name.trim_end_matches([' ', '.']);
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ["COM", "LPT"].iter().any(|&p| {
                stem.strip_prefix(p).is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            });
        if device {
            format!("_{name}")
        } else {
            name.to_owned()
        }
    } else {
        name
    };
    if name.is_empty() || name == "." || name == ".." {
        "download".into()
    } else {
        name
    }
}

/// The core writes in a private directory on the same filesystem, then the
/// app publishes the completed file with a no-clobber operation.
struct Staging(PathBuf);

impl Staging {
    fn new(dir: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut builder = builder;
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        for _ in 0..10_000 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".herdr-download-{}-{id}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate a download staging directory",
        ))
    }

    fn file(&self) -> PathBuf {
        self.0.join("payload")
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Links the completed file into Downloads, choosing another name for any
/// collision, including a file or symlink created during the RPC.
fn publish(stage: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let name = local_name(name);
    let (stem, ext) = match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&name[..i], &name[i..]),
        None => (name.as_str(), ""),
    };
    for n in 0..10_000u32 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!(" ({n})")
        };
        let stem =
            &stem[..stem.floor_char_boundary(255usize.saturating_sub(ext.len() + suffix.len()))];
        let ext = &ext[..ext.floor_char_boundary(255 - stem.len() - suffix.len())];
        let candidate = dir.join(format!("{stem}{suffix}{ext}"));
        match publish::file(stage, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many files named like {name}"),
    ))
}

/// Copies the file into this computer's Downloads (blocking: call it off the
/// UI thread) and returns where it landed.
pub fn fetch(core: &Core, machine: &str, path: &str, cwd: Option<&str>) -> Result<String, String> {
    fetch_into(core, &folder(), machine, path, cwd)
}

fn fetch_into(
    core: &Core,
    dir: &Path,
    machine: &str,
    path: &str,
    cwd: Option<&str>,
) -> Result<String, String> {
    copy_into(dir, machine, path, cwd, |params| {
        core.call_timeout("file.copy", params, Duration::from_secs(3600))
            .map_err(|e| {
                let e = format!("{e:#}");
                if e.contains("file.copy") && e.contains("unknown") {
                    format!(
                        "This herdr-core cannot copy files between machines yet; update it. ({e})"
                    )
                } else {
                    e
                }
            })
    })
}

fn copy_into(
    dir: &Path,
    machine: &str,
    path: &str,
    cwd: Option<&str>,
    copy: impl FnOnce(Value) -> Result<Value, String>,
) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let stage =
        Staging::new(dir).map_err(|e| format!("cannot stage a file in {}: {e}", dir.display()))?;
    let file = stage.file();
    if file.to_str().is_none() {
        return Err(format!(
            "the download path is not valid UTF-8: {}",
            file.display()
        ));
    }
    let reply = copy(request(machine, path, cwd, &file))?;
    let meta = std::fs::symlink_metadata(&file).map_err(|e| format!("incomplete download: {e}"))?;
    if !meta.is_file() || reply["bytes"].as_u64() != Some(meta.len()) {
        return Err("file.copy did not return a complete download".into());
    }
    let final_path = publish(&file, dir, path)
        .map_err(|e| format!("cannot save the download in {}: {e}", dir.display()))?;
    Ok(final_path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_downloads_folder_follows_user_dirs() {
        let home = Path::new("/home/me");
        let file = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n";
        let dir = user_dirs_download(file).unwrap();
        assert_eq!(
            expand_home(&dir, home),
            Some(PathBuf::from("/home/me/Téléchargements"))
        );
        assert_eq!(
            expand_home("/data/dl", home),
            Some(PathBuf::from("/data/dl"))
        );
        assert_eq!(
            expand_home("$HOME/", home),
            None,
            "no folder: fall back to ~/Downloads"
        );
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
        assert_eq!(
            request("vps", "/srv/a.log", Some("/srv"), dir),
            json!({
                "from": { "path": "/srv/a.log", "on": "vps" }, "to": { "path": "/home/me/Downloads/a (1).log" }
            }),
            "into the reserved file, not the folder"
        );
        assert_eq!(
            request("vps", "logs/a.log", Some("/srv/app"), dir)["from"],
            json!({ "path": "logs/a.log", "on": "vps", "cwd": "/srv/app" })
        );
        assert_eq!(
            request("vps", "~/a.log", Some("/srv/app"), dir)["from"],
            json!({ "path": "a.log", "on": "vps" })
        );
        assert_eq!(
            request("vps", "a.log", None, dir)["from"],
            json!({ "path": "a.log", "on": "vps" })
        );
        assert_eq!(name("/srv/app/a.log"), "a.log");
    }

    pub(super) fn scratch(name: &str) -> PathBuf {
        let dir = crate::test_tmp().join(format!("herdr-download-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn copied(bytes: &[u8]) -> impl FnOnce(Value) -> Result<Value, String> {
        move |params| {
            let file = PathBuf::from(params["to"]["path"].as_str().unwrap());
            std::fs::write(&file, bytes).unwrap();
            Ok(json!({"path": file, "bytes": bytes.len()}))
        }
    }

    #[test]
    fn a_download_gets_a_name_of_its_own() {
        let dir = scratch("names");
        std::fs::write(dir.join("report.pdf"), b"mine").unwrap();
        let download =
            |path, bytes| PathBuf::from(copy_into(&dir, "vps", path, None, copied(bytes)).unwrap());
        let a = download("/srv/a/report.pdf", b"first");
        let b = download("/srv/b/report.pdf", b"second");
        assert_eq!(a, dir.join("report (1).pdf"));
        assert_eq!(b, dir.join("report (2).pdf"));
        assert_eq!(std::fs::read(a).unwrap(), b"first");
        assert_eq!(std::fs::read(b).unwrap(), b"second");
        assert_eq!(std::fs::read(dir.join("report.pdf")).unwrap(), b"mine");
        assert_eq!(download("Makefile", b"x"), dir.join("Makefile"));
        assert_eq!(download("Makefile", b"x"), dir.join("Makefile (1)"));
        assert_eq!(download(".env", b"x"), dir.join(".env"));
        assert_eq!(download(".env", b"x"), dir.join(".env (1)"));
        assert_eq!(download("/srv/..", b"x"), dir.join("download"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_download_never_writes_through_a_link() {
        let dir = scratch("link");
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        let downloads = dir.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        let redirected = copy_into(&downloads, "vps", "notes.txt", None, |params| {
            // The original basename becomes occupied while the core is working.
            std::os::unix::fs::symlink(&outside, downloads.join("notes.txt")).unwrap();
            copied(b"private bytes")(params)
        })
        .unwrap();
        assert_eq!(PathBuf::from(redirected), downloads.join("notes (1).txt"));
        std::os::unix::fs::symlink(dir.join("nowhere"), downloads.join("dangling.txt")).unwrap();
        let redirected = copy_into(
            &downloads,
            "vps",
            "dangling.txt",
            None,
            copied(b"other bytes"),
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(redirected),
            downloads.join("dangling (1).txt")
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        assert!(!dir.join("nowhere").exists());
        assert_eq!(std::fs::read_dir(&downloads).unwrap().count(), 4);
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
