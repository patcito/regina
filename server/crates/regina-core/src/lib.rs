//! The Regina core (`regina-core serve`). See docs/rewrite/ARCH.md for the
//! shape and docs/rewrite/COMPAT.md for the contract.

pub mod activity;
pub mod agent_theme;
pub mod api;
pub mod blocks;
pub mod commands;
pub mod config;
pub mod conn;
pub mod core;
pub mod direct;
pub mod docs;
pub mod events;
pub mod holder;
pub mod keep;
pub mod local;
pub mod machines;
pub mod outbox;
pub mod paths;
pub mod platform;
pub mod previous;
pub mod project_icon;
pub mod record;
pub mod resume;
pub mod resume_hooks;
pub mod serve;
pub mod store;
pub mod telegram;
pub mod term;
pub mod viewer;

/// One line in core.log (stderr is appended there): `core: <msg>`.
pub fn log(msg: &str) {
    eprintln!("core: {msg}");
}

/// `REGINA_TRACE=1`: log the input path to core.log (diagnostics).
pub fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("REGINA_TRACE").is_some_and(|v| v == "1"))
}
