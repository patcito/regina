//! The monospace font families installed on this computer, for Settings' Font list
//! (fontconfig's `fc-list`; none where it is not installed: the list then keeps the
//! families the app has always offered and the one the settings file names).

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The families the app always offers: the bundled ones (JetBrains Mono first, and Geist Mono, which 0.1.27 shipped).
pub const BASE: &[&str] = &["System Mono", "JetBrains Mono", "Geist Mono"];

/// What `fc-list :spacing=mono family` printed, as family names (the first name of each line), sorted, once each.
pub fn parse_list(out: &str) -> Vec<String> {
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty() && !n.contains("Emoji") && !n.contains("SignWriting"))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

struct Cache {
    at: Option<Instant>,
    names: Vec<String>,
    loading: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { at: None, names: Vec::new(), loading: false });

/// Runs `fc-list` off the caller's thread and updates [`CACHE`].
fn probe() -> Vec<String> {
    Command::new("fc-list")
        .args([":spacing=mono", "family"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_list(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// The installed monospace families, refreshed from fontconfig in the background at most
/// every half minute so the UI thread never blocks on `fc-list`.
pub fn installed() -> Vec<String> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let stale = cache.at.is_none_or(|at| at.elapsed() >= Duration::from_secs(30));
    if stale && !cache.loading {
        cache.loading = true;
        let spawned = std::thread::Builder::new().name("regina-fonts".into()).spawn(|| {
            let names = probe();
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.names = names;
            cache.at = Some(Instant::now());
            cache.loading = false;
        });
        if spawned.is_err() {
            cache.loading = false;
        }
    }
    cache.names.clone()
}

/// What the Font list shows: [`BASE`], the installed families, and `current` when it is neither (a family the
/// settings file names that is not installed here stays selectable instead of silently changing).
pub fn choices(current: &str) -> Vec<String> {
    let mut all: Vec<String> = BASE.iter().map(|s| s.to_string()).collect();
    for n in installed() {
        if !all.contains(&n) {
            all.push(n);
        }
    }
    if !current.trim().is_empty() && !all.iter().any(|n| n == current) {
        all.push(current.to_string());
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_names_sorted_once_each_without_the_symbol_fonts() {
        let out = "JetBrainsMono Nerd Font,JetBrainsMono NF\nLiberation Mono\nNoto Color Emoji\nAdwaita Mono\nLiberation Mono\nNoto Sans SignWriting\n";
        assert_eq!(parse_list(out), vec!["Adwaita Mono", "JetBrainsMono Nerd Font", "Liberation Mono"]);
    }

    #[test]
    fn a_family_the_file_names_stays_selectable() {
        let c = choices("Some Family Not Here 1234");
        assert_eq!(&c[..2], ["System Mono", "JetBrains Mono"]);
        assert_eq!(c.last().map(String::as_str), Some("Some Family Not Here 1234"));
        assert_eq!(choices("JetBrains Mono").iter().filter(|n| *n == "JetBrains Mono").count(), 1);
    }

    #[test]
    fn installed_returns_without_blocking_the_caller() {
        let t0 = Instant::now();
        let _ = installed();
        assert!(t0.elapsed() < Duration::from_millis(100), "installed() blocked caller for {:?}", t0.elapsed());
    }
}
