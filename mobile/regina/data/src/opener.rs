//! Opens a file link in the system's file manager (docs/file-links.md).
//!
//! Exact's `openURL` hands only http, https, mailto and tel (and an app's declared schemes, on
//! Android) to the shell, and never `file:` (its presenter's `requests/open_url.rs`); Exact has no
//! "show in folder" either (checked at the pinned commit: `openURL`, `showFile`, which shows a file of
//! the app's own `app:/` store, and the share sheet). So the data crate, native code in the desktop's
//! process, asks the desktop itself, as it does for the clipboard ([`crate::clipboard`]). The target
//! is always one argument of a program the system ships, never a shell line.
//!
//! - **Linux**: a file is shown selected in its folder through the freedesktop `FileManager1`
//!   `ShowItems` call (`gdbus`; Dolphin, Nautilus, Nemo, Caja and Thunar answer it, also for an
//!   `sftp://` item, which they mount over SSH through GIO's gvfs or KIO). Without it, and for a
//!   folder, `gio open`, else `xdg-open`, opens the folder.
//! - **macOS**: `open -R` shows a file of this Mac selected in Finder and `open` opens a folder.
//!   Finder does not mount `sftp://`: such a link goes to whatever app registered the scheme
//!   (Cyberduck, ForkLift, Transmit, Mountain Duck), and with none macOS says it cannot open it.
//! - **Windows**: `explorer /select,` shows a local file; an `sftp://` link goes to the registered
//!   handler (WinSCP registers one) through `explorer <url>`.
//!
//! `REGINA_NO_OPEN=1` (the headless tests) opens nothing: the call answers what it would have done.

use std::process::{Command, Stdio};

/// What [`open`] handed to the desktop (the path or the URL), or why it could not. The desktop's
/// own failure, which comes later, shows as the terminal's notice.
pub type Opened = Result<String, String>;

/// Shows `target` in the file manager: a folder (`dir`) opens, a file is selected in its folder
/// when the file manager can, else its folder (`folder`) opens. `target` and `folder` are both
/// absolute local paths or both URLs (`sftp://…`).
pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
    if !(target.starts_with('/') || target.contains("://")) || target.contains('\0') || folder.contains('\0') {
        return Err(format!("not a path or a URL: {target:?}"));
    }
    if std::env::var_os("REGINA_NO_OPEN").is_some_and(|v| v == "1") {
        return Ok(target.to_string());
    }
    // The opener runs off the view's thread: a file manager can take a moment to answer. A failure
    // shows as the terminal's notice.
    let (t, f) = (target.to_string(), folder.to_string());
    let started = std::thread::Builder::new().name("regina-open".into()).spawn(move || {
        if let Err(e) = imp::open(&t, &f, dir) {
            crate::terminal::set_notice(&e);
        }
    });
    started.map(|_| target.to_string()).map_err(|e| e.to_string())
}

/// Runs `program args` (on the opener's thread) and says whether it succeeded; one still running
/// after half a second (the file manager itself) counts as started and is not waited for.
#[allow(dead_code)]
fn run(program: &str, args: &[&str]) -> bool {
    let Ok(mut child) = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(_) => return false,
        }
    }
    // Still running (the opener itself is the file manager): it started.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    true
}

/// The `file://` URI of a local path, for `ShowItems`.
#[allow(dead_code)]
fn file_uri(path: &str) -> String {
    format!("file://{}", regina_app::file_links::encode_path(path))
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod imp {
    use super::*;

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if !dir {
            let uri = if target.starts_with('/') { file_uri(target) } else { target.to_string() };
            let items = format!("['{}']", uri.replace('\\', "\\\\").replace('\'', "\\'"));
            if run("gdbus", &["call", "--session", "--dest", "org.freedesktop.FileManager1", "--object-path", "/org/freedesktop/FileManager1", "--method", "org.freedesktop.FileManager1.ShowItems", &items, ""]) {
                return Ok(target.to_string());
            }
        }
        let at = if dir { target } else { folder };
        if run("gio", &["open", at]) || run("xdg-open", &[at]) {
            return Ok(at.to_string());
        }
        Err("no file manager answered (gdbus, gio and xdg-open failed)".into())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if !dir && target.starts_with('/') && run("open", &["-R", target]) {
            return Ok(target.to_string());
        }
        let at = if dir || target.starts_with('/') { if dir { target } else { folder } } else { target };
        if run("open", &[at]) {
            return Ok(at.to_string());
        }
        // A folder URL nothing handles: the file's own.
        if at != folder && run("open", &[folder]) {
            return Ok(folder.to_string());
        }
        Err(format!("macOS has no app for {}", at.split(':').next().unwrap_or("this link")))
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if target.contains("://") {
            // The registered handler of the scheme (explorer hands a URL to it).
            let at = if dir { target } else { folder };
            return if run("explorer.exe", &[at]) { Ok(at.to_string()) } else { Err("Windows has no app for this link".into()) };
        }
        let native = target.replace('/', "\\");
        if dir {
            run("explorer.exe", &[&native]);
            return Ok(target.to_string());
        }
        // explorer answers 1 even when it worked: started is enough.
        run("explorer.exe", &[&format!("/select,{native}")]);
        Ok(target.to_string())
    }
}

#[cfg(not(any(all(target_os = "linux", not(target_os = "android")), target_os = "macos", target_os = "windows")))]
mod imp {
    use super::*;

    pub fn open(_target: &str, _folder: &str, _dir: bool) -> Opened {
        Err("this device has no file manager to open".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_paths_and_urls_are_opened_and_tests_open_nothing() {
        assert!(super::open("relative/x", "relative", false).is_err());
        assert!(super::open("/a\0b", "/a", false).is_err());
        // SAFETY: tests of this module only read it.
        unsafe { std::env::set_var("REGINA_NO_OPEN", "1") };
        assert_eq!(super::open("sftp://u@h/a%20b.txt", "sftp://u@h/", false), Ok("sftp://u@h/a%20b.txt".into()));
        assert_eq!(super::file_uri("/a b/c"), "file:///a%20b/c");
    }
}
