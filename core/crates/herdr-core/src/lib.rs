pub mod addr;
pub mod api;
pub mod attach;
pub mod cli;
pub mod client;
pub mod config;
pub mod complete;
pub mod copy;
pub mod events;
pub mod exec;
pub mod files;
pub mod foreground;
pub mod forward;
pub mod holder;
pub mod holder_proto;
pub mod html;
pub mod input;
mod kept;
pub mod keys;
pub mod locale;
pub mod machines;
pub mod names;
pub mod notes;
pub mod park;
pub mod paths;
pub mod picker;
pub mod platform;
pub mod ports;
pub mod put;
pub mod quic;
pub mod relay;
pub mod releases;
pub mod remote;
mod restart;
mod resume;
pub mod rpc;
pub mod runtime;
pub mod server;
pub mod status;
pub mod stitch;
pub mod sweep;
pub mod tailnet;
pub mod templates;
pub mod terminals;
pub mod viewers;
pub mod wait;
pub mod wire;

/// The folder tests put their scratch data in: `HC_TEST_TMPDIR` if set, else
/// /var/tmp, whose short path keeps socket paths under the macOS limit.
#[cfg(test)]
pub(crate) fn test_tmp() -> std::path::PathBuf {
    std::env::var_os("HC_TEST_TMPDIR").map_or_else(|| "/var/tmp".into(), Into::into)
}
