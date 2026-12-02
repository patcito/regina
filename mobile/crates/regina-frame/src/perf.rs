//! Timestamps for the terminal's open path, off unless `REGINA_PERF=1`.
//!
//! The data crate (attach, stream, frame encode) and the GPU module (surface,
//! renderer, pipeline, render) are separate libraries in one process, so each
//! line goes to stderr with the wall clock in milliseconds: one log orders
//! both sides, and a driver that clicks at a known time can measure a click to
//! its first painted frame. A disabled log costs one cached env read.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Whether `REGINA_PERF` is set to anything but `0` or empty.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("REGINA_PERF").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// Milliseconds since the Unix epoch, with a fractional part.
pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Writes `regina-perf <ms> <what> <detail>` to stderr when the log is on.
/// `detail` is only built when it is.
pub fn mark(what: &str, detail: impl FnOnce() -> String) {
    if on() {
        eprintln!("regina-perf {:.1} {what} {}", now_ms(), detail());
    }
}
