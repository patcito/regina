//! The Regina core (`regina-core serve`). See docs/rewrite/ARCH.md for the
//! shape and docs/rewrite/COMPAT.md for the contract.

pub mod api;
pub mod config;
pub mod conn;
pub mod core;
pub mod direct;
pub mod docs;
pub mod events;
pub mod holder;
pub mod keep;
pub mod machines;
pub mod outbox;
pub mod paths;
pub mod platform;
pub mod record;
pub mod resume;
pub mod serve;
pub mod store;
pub mod term;
pub mod viewer;

/// One line in core.log (stderr is appended there): `core: <msg>`.
pub fn log(msg: &str) {
    eprintln!("core: {msg}");
}

/// `REGINA_TRACE=1` (or /tmp/regina-trace-on): log the input path (diagnostics).
pub fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("REGINA_TRACE").is_some_and(|v| v == "1") || std::path::Path::new("/tmp/regina-trace-on").exists())
}
