//! The links log (docs/file-links.md, "When a click does nothing"): one line for each step of a
//! Ctrl+click or a menu's Open on a link (what was under the pointer, what the core said of a path,
//! the link built, the program started and how it ended), so a click that opened nothing can be
//! explained from the log afterwards.
//!
//! Where it goes, by `REGINA_LINK_LOG`:
//! - unset: `file-links.log` in the app's folder (`~/.config/regina-app/` on Linux), kept under
//!   256 KiB (the older half moves to `file-links.log.old`);
//! - `1` or `stderr`: standard error;
//! - `0` or `off`: nowhere;
//! - anything else: that file.
//!
//! The headless tests (`REGINA_NO_OPEN=1`) write it only when `REGINA_LINK_LOG` names a place. A line
//! carries a path and a host the person's own terminal printed, never a token or a key.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const MAX_BYTES: u64 = 256 * 1024;

enum Sink {
    Off,
    Stderr,
    File(PathBuf),
}

fn sink() -> &'static Sink {
    static SINK: OnceLock<Sink> = OnceLock::new();
    SINK.get_or_init(|| match std::env::var("REGINA_LINK_LOG").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(v) if v == "0" || v == "off" => Sink::Off,
        Some(v) if v == "1" || v == "stderr" => Sink::Stderr,
        Some(v) => Sink::File(PathBuf::from(v)),
        None if std::env::var_os("REGINA_NO_OPEN").is_some_and(|v| v == "1") => Sink::Off,
        None => Sink::File(regina_app::settings_file::app_dir().join("file-links.log")),
    })
}

/// Writes `regina-link <unix ms> <what>` to the links log; `what` is only built when it goes somewhere.
pub fn line(what: impl FnOnce() -> String) {
    let s = sink();
    if matches!(s, Sink::Off) {
        return;
    }
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    // One line: a path's own line breaks are escaped.
    let text = format!("regina-link {ms} {}\n", what().replace('\n', "\\n").replace('\r', "\\r"));
    match s {
        Sink::Off => {}
        Sink::Stderr => eprint!("{text}"),
        Sink::File(path) => {
            static LOCK: Mutex<()> = Mutex::new(());
            let _held = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
                let _ = std::fs::rename(path, path.with_extension("log.old"));
            }
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(text.as_bytes());
            }
        }
    }
}
