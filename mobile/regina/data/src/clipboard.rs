//! The system clipboard on a Linux desktop.
//!
//! Exact's Linux host has no clipboard of its own (its `copyText` and its
//! paste event are Windows, Apple, Android and web only), so the data crate,
//! which is native code in the same process, reaches the Wayland or X11
//! selection through the tools every desktop ships: `wl-copy` and `wl-paste`
//! (wl-clipboard), or `xclip` / `xsel` on X11. With none of them the copy
//! stays inside the app, so Ctrl+Shift+C then Ctrl+Shift+V still works there.
//! Every other target answers "not mine": the view then uses Exact's own
//! `copyText` and the field's paste event.

/// Puts `text` on the system clipboard. `false`: this build has no clipboard
/// of its own and the caller should use the view's `copyText`.
pub fn copy(text: &str) -> bool {
    imp::copy(text)
}

/// The system clipboard's text (at most 1 MiB), when this build reads it.
pub fn paste() -> Option<String> {
    imp::paste()
}

/// The clipboard's image (PNG, JPEG, GIF, WebP or BMP bytes, at most 32 MiB)
/// and its file extension, when it holds one.
pub fn image() -> Option<(&'static str, Vec<u8>)> {
    imp::image()
}

/// The files a file manager copied, as paths on this computer (`text/uri-list`,
/// GNOME's and KDE's copied-files types).
pub fn files() -> Vec<String> {
    imp::files()
}

/// `file://` URIs (one per line, `#` lines are comments) as local paths.
pub fn uri_list_paths(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let rest = l.strip_prefix("file://")?;
            let path = rest.find('/').map(|i| &rest[i..])?;
            percent_decode(path)
        })
        .collect()
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod imp {
    use std::io::{Read, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// What the app copied itself, for a machine with no clipboard tool.
    static INTERNAL: Mutex<String> = Mutex::new(String::new());
    const LIMIT: usize = 1 << 20;
    const BUDGET: Duration = Duration::from_millis(1500);

    /// The programs that copy, then paste, for this session.
    fn tools() -> Vec<(&'static str, &'static [&'static str], &'static [&'static str])> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        let mut out: Vec<(&str, &[&str], &[&str])> = Vec::new();
        if wayland {
            out.push(("wl-copy", &["--type", "text/plain;charset=utf-8"], &["--no-newline"]));
        }
        if x11 {
            out.push(("xclip", &["-selection", "clipboard", "-in"], &["-selection", "clipboard", "-out"]));
            out.push(("xsel", &["--clipboard", "--input"], &["--clipboard", "--output"]));
        }
        out
    }

    fn wait(mut child: Child) -> Option<std::process::ExitStatus> {
        let end = Instant::now() + BUDGET;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    const IMAGE_LIMIT: usize = 32 << 20;

    fn have(var: &str) -> bool {
        std::env::var_os(var).is_some_and(|v| !v.is_empty())
    }

    /// The types the clipboard offers (`wl-paste --list-types`, `xclip -t TARGETS`).
    fn types() -> Vec<String> {
        let mut attempts: Vec<(&str, Vec<&str>)> = Vec::new();
        if have("WAYLAND_DISPLAY") {
            attempts.push(("wl-paste", vec!["--list-types"]));
        }
        if have("DISPLAY") {
            attempts.push(("xclip", vec!["-selection", "clipboard", "-t", "TARGETS", "-o"]));
        }
        for (tool, args) in attempts {
            if let Some(out) = run(tool, &args, 1 << 16) {
                return String::from_utf8_lossy(&out).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            }
        }
        Vec::new()
    }

    /// One type's bytes.
    fn read_type(mime: &str, limit: usize) -> Option<Vec<u8>> {
        let mut attempts: Vec<(&str, Vec<&str>)> = Vec::new();
        if have("WAYLAND_DISPLAY") {
            attempts.push(("wl-paste", vec!["--no-newline", "--type", mime]));
        }
        if have("DISPLAY") {
            attempts.push(("xclip", vec!["-selection", "clipboard", "-t", mime, "-o"]));
        }
        attempts.into_iter().find_map(|(tool, args)| run(tool, &args, limit))
    }

    /// A tool's output, read on its own thread so a program that holds the pipe cannot hang the app.
    fn run(tool: &str, args: &[&str], limit: usize) -> Option<Vec<u8>> {
        let mut child = Command::new(tool).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let stdout = child.stdout.take()?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut o = Vec::new();
            let _ = stdout.take(limit as u64 + 1).read_to_end(&mut o);
            let _ = tx.send(o);
        });
        let out = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(o) => o,
            Err(_) => {
                let _ = child.kill();
                Vec::new()
            }
        };
        let ok = wait(child).is_some_and(|s| s.success());
        (ok && !out.is_empty() && out.len() <= limit).then_some(out)
    }

    pub fn image() -> Option<(&'static str, Vec<u8>)> {
        let types = types();
        let mime = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"].into_iter().find(|m| types.iter().any(|t| t == m))?;
        let bytes = read_type(mime, IMAGE_LIMIT)?;
        let ext = match mime {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            _ => "png",
        };
        Some((ext, bytes))
    }

    pub fn files() -> Vec<String> {
        let types = types();
        for t in ["text/uri-list", "x-special/gnome-copied-files", "x-special/KDE-copied-files"] {
            if !types.iter().any(|x| x == t) {
                continue;
            }
            if let Some(bytes) = read_type(t, 1 << 20) {
                let paths = super::uri_list_paths(&String::from_utf8_lossy(&bytes));
                if !paths.is_empty() {
                    return paths;
                }
            }
        }
        Vec::new()
    }

    pub fn copy(text: &str) -> bool {
        *INTERNAL.lock().unwrap_or_else(|e| e.into_inner()) = text.to_string();
        for (tool, args, _) in tools() {
            let Ok(mut child) = Command::new(tool).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
                continue;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if wait(child).is_some_and(|s| s.success()) {
                return true;
            }
        }
        // No tool: the app's own copy is what a paste gives (see `paste`).
        true
    }

    pub fn paste() -> Option<String> {
        // wl-paste is the only paste tool whose arguments differ from copy's.
        let mut attempts: Vec<(&str, Vec<&str>)> = Vec::new();
        for (tool, _, args) in tools() {
            attempts.push((if tool == "wl-copy" { "wl-paste" } else { tool }, args.to_vec()));
        }
        for (tool, args) in attempts {
            let Ok(mut child) = Command::new(tool).args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
                continue;
            };
            let mut out = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                let _ = stdout.take(LIMIT as u64 + 1).read_to_end(&mut out);
            }
            if wait(child).is_some_and(|s| s.success()) && out.len() <= LIMIT {
                return String::from_utf8(out).ok();
            }
        }
        let own = INTERNAL.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (!own.is_empty()).then_some(own)
    }
}

#[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
mod imp {
    pub fn copy(_: &str) -> bool {
        false
    }
    pub fn paste() -> Option<String> {
        None
    }
    pub fn image() -> Option<(&'static str, Vec<u8>)> {
        None
    }
    pub fn files() -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_managers_uri_list_is_paths() {
        let list = "# comment\nfile:///home/pe/My%20Shots/a%C3%A9.png\r\nfile://localhost/tmp/b.txt\nhttps://example.com/x\n\n";
        assert_eq!(uri_list_paths(list), vec!["/home/pe/My Shots/aé.png".to_string(), "/tmp/b.txt".to_string()]);
        assert!(uri_list_paths("file:///bad%zz").is_empty());
    }
}
