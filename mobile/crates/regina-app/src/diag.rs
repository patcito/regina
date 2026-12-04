//! Diagnostic lines for a device's own log (Android's logcat, tag `regina`).
//!
//! This crate has no platform code: the app's data crate gives it a sink at
//! start (`regina_client::logcat::info`), and until then, or in a test, a
//! line goes nowhere. Host ids, names, addresses, states and errors only:
//! never a token or a pairing link.

use std::sync::OnceLock;

static SINK: OnceLock<fn(&str)> = OnceLock::new();

/// Where the lines go from now on (the first call wins).
pub fn set_sink(sink: fn(&str)) {
    let _ = SINK.set(sink);
}

pub fn line(text: &str) {
    if let Some(sink) = SINK.get() {
        sink(text);
    }
}
