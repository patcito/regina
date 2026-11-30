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
pub mod pairing;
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

/// The command line's name: what people and agents type, and what help and
/// errors say. It is one binary with the core (`herdr-core`); packages and
/// installers link this name to it. The one place to change it.
pub const CLI: &str = "rgn";

/// The command line's name up to 0.1.26. Still linked beside [`CLI`]
/// everywhere it is installed, so scripts, agents and other machines that
/// call it keep working.
pub const LEGACY_CLI: &str = "hc";

/// What `--version` prints before the release number, unless run as [`CLI`]:
/// apps, installers and cores up to 0.1.26 only accept a binary whose
/// `--version` starts `hc `, and they run it as `herdr-core` or `hc`. Version
/// strings in JSON answers keep it too. Read them with [`release_of`].
pub const VERSION_PREFIX: &str = LEGACY_CLI;

/// The prefix `--version` prints when run under the name `argv0`.
pub fn version_prefix(argv0: Option<&std::ffi::OsStr>) -> &'static str {
    let stem = argv0.and_then(|a| std::path::Path::new(a).file_stem()).and_then(|s| s.to_str());
    if stem.is_some_and(|s| s.eq_ignore_ascii_case(CLI)) { CLI } else { VERSION_PREFIX }
}

/// The release in a `--version` line from any build (`hc 0.1.26`,
/// `rgn 0.1.27-dev`): `0.1.26`. None when it is not one of ours, such as an
/// unrelated program's answer.
pub fn release_of(line: &str) -> Option<&str> {
    let line = line.trim();
    let rest = [CLI, LEGACY_CLI].iter().find_map(|name| line.strip_prefix(name)?.strip_prefix(' '))?;
    rest.starts_with(|c: char| c.is_ascii_digit()).then_some(rest)
}

/// The folder tests put their scratch data in: `HC_TEST_TMPDIR` if set, else
/// /var/tmp, whose short path keeps socket paths under the macOS limit.
#[cfg(test)]
pub(crate) fn test_tmp() -> std::path::PathBuf {
    std::env::var_os("HC_TEST_TMPDIR").map_or_else(|| "/var/tmp".into(), Into::into)
}
