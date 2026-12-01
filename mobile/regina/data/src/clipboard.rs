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
}
