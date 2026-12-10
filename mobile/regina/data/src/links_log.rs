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
//! carries a path and a host the person's own terminal printed; a URL's password, query and fragment
//! (where a token travels) are taken out ([`crate::opener::redact`]). The file is private (0600).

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
    // One line: a path's own line breaks are escaped; a URL's password, query and fragment, where a
    // token travels, are taken out.
    let text = format!("regina-link {ms} {}\n", crate::opener::redact(&what()).replace('\n', "\\n").replace('\r', "\\r"));
    match s {
        Sink::Off => {}
        Sink::Stderr => eprint!("{text}"),
        Sink::File(path) => append(path, &text),
    }
}

/// Appends `text` to the log file at `path`: kept under [`MAX_BYTES`] (the full file moves to `.old`),
/// private to this user (0600).
fn append(path: &std::path::Path, text: &str) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Private to this user (0600): it names paths and hosts. A file an earlier build made with
    // the default mode is made private too.
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    if let Ok(mut f) = o.open(path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if f.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o077 != 0) {
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
        }
        let _ = f.write_all(text.as_bytes());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    /// The log is private (0600), also one an earlier build left readable by others, and rotates.
    #[test]
    fn the_log_file_is_private_and_bounded() {
        let dir = std::env::temp_dir().join(format!("regina-links-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("file-links.log");
        super::append(&path, "a\n");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        super::append(&path, "b\n");
        assert_eq!(mode(&path), 0o600, "an older, readable file is made private");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nb\n");
        std::fs::write(&path, vec![b'x'; super::MAX_BYTES as usize + 1]).unwrap();
        super::append(&path, "c\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "c\n");
        assert!(dir.join("file-links.log.old").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
