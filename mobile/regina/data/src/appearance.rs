//! The system's light or dark appearance, for a light/dark theme pair that follows
//! it (0.1.27's `theme: {"light": ..., "dark": ...}`). Exact's contract has no
//! reading of the system scheme to put in a state, so the data crate asks the
//! system itself, on a thread of its own, at most every few seconds: Linux the
//! freedesktop portal (`org.freedesktop.appearance color-scheme`), then GNOME's
//! `gsettings`; macOS `defaults read -g AppleInterfaceStyle`; Windows the
//! `AppsUseLightTheme` registry value. `REGINA_SYSTEM_APPEARANCE=light|dark`
//! overrides it (tests, a machine whose desktop answers nothing). Nothing found
//! is light, as a window with no preference.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Once;
use std::time::Duration;

// 0: not asked yet, 1: light, 2: dark.
static STATE: AtomicU8 = AtomicU8::new(0);
static START: Once = Once::new();

/// Whether the system is in its dark appearance (the last answer; the first call starts the asking).
pub fn system_dark() -> bool {
    if let Some(v) = std::env::var("REGINA_SYSTEM_APPEARANCE").ok().filter(|v| !v.is_empty()) {
        return v == "dark";
    }
    START.call_once(|| {
        let _ = std::thread::Builder::new().name("regina-appearance".into()).spawn(|| loop {
            STATE.store(if ask() { 2 } else { 1 }, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(4));
        });
    });
    STATE.load(Ordering::Relaxed) == 2
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn ask() -> bool {
    if cfg!(target_os = "macos") {
        return output("defaults", &["read", "-g", "AppleInterfaceStyle"]).is_some_and(|s| s.trim().eq_ignore_ascii_case("dark"));
    }
    if cfg!(windows) {
        return output("reg", &["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "/v", "AppsUseLightTheme"])
            .is_some_and(|s| s.contains("0x0"));
    }
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return false;
    }
    if let Some(s) = output(
        "gdbus",
        &["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop", "--method", "org.freedesktop.portal.Settings.Read", "org.freedesktop.appearance", "color-scheme"],
    ) {
        // `(<<uint32 1>>,)`: 1 dark, 2 light, 0 no preference.
        if let Some(n) = parse_portal(&s) {
            return n == 1;
        }
    }
    output("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"]).is_some_and(|s| s.contains("prefer-dark"))
}

fn parse_portal(s: &str) -> Option<u32> {
    s.rsplit("uint32").next()?.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portal_answers_one_for_dark() {
        assert_eq!(parse_portal("(<<uint32 1>>,)\n"), Some(1));
        assert_eq!(parse_portal("(<<uint32 2>>,)"), Some(2));
        assert_eq!(parse_portal("(<<uint32 0>>,)"), Some(0));
        assert_eq!(parse_portal("garbage"), None);
    }
}
