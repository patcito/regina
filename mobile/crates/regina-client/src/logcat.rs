//! Diagnostic lines for the person debugging a connection on a device.
//!
//! On Android each line goes to logcat under the tag `regina` (`adb logcat -s
//! regina`), written with liblog's `__android_log_write` directly: Exact's own
//! logcat writer (`exact_painted::android::log`) is the host's and always tags
//! `exact`, and the data crate cannot reach it. Elsewhere a line goes to stderr
//! when `REGINA_LOG` is set (a desktop run, a test), and nowhere otherwise.
//!
//! What is logged: host ids, names and addresses, transports, timings, states
//! and errors. Never a token, a key or a pairing link (it carries the token).

/// `android_LogPriority`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info = 4,
    Warn = 5,
    Error = 6,
}

pub fn info(line: &str) {
    write(Level::Info, line);
}

pub fn warn(line: &str) {
    write(Level::Warn, line);
}

pub fn error(line: &str) {
    write(Level::Error, line);
}

#[cfg(target_os = "android")]
fn write(level: Level, line: &str) {
    use std::ffi::{CString, c_char, c_int};
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    if let Ok(text) = CString::new(line.replace('\0', " ")) {
        // SAFETY: both strings are NUL-terminated and live across the call.
        unsafe { __android_log_write(level as c_int, c"regina".as_ptr(), text.as_ptr()) };
    }
}

#[cfg(not(target_os = "android"))]
fn write(level: Level, line: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("REGINA_LOG").is_some_and(|v| !v.is_empty())) {
        let tag = match level {
            Level::Info => "I",
            Level::Warn => "W",
            Level::Error => "E",
        };
        eprintln!("{tag} regina: {line}");
    }
}

/// The process's own sequence for connections: one number per `Client`, in
/// every line about it, so the lines of a re-paired host's new connection are
/// told from the removed one's.
pub(crate) fn next_serial() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// An error with what caused it, as one line.
pub fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cause = c.source();
    }
    out
}
