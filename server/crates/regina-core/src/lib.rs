//! The Regina core (`herdr-core serve`). See docs/rewrite/ARCH.md for the
//! shape and docs/rewrite/COMPAT.md for the contract.

pub mod config;
pub mod paths;
pub mod serve;
pub mod store;

/// One line in core.log (stderr is appended there): `core: <msg>`.
pub fn log(msg: &str) {
    eprintln!("core: {msg}");
}
