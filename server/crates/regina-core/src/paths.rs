//! Where a session lives (COMPAT P1-P9): its state folder, config file and sockets.

use regina_proto::RpcError;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub session: String,
    pub state: PathBuf,
    pub config_dir: PathBuf,
    pub config: PathBuf,
    /// Where clients connect.
    pub socket: PathBuf,
    /// `<dir>/<session>.holder.sock`: holders listen beside it.
    pub holder_base: PathBuf,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn home() -> PathBuf {
    #[cfg(windows)]
    if let Some(p) = var("USERPROFILE") {
        return PathBuf::from(p);
    }
    var("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// The session name (P1): `REGINA_SESSION` trimmed, `default` when empty.
pub fn session() -> Result<String, RpcError> {
    let s = std::env::var("REGINA_SESSION").unwrap_or_default();
    let s = s.trim();
    let s = if s.is_empty() { "default" } else { s };
    if s == "." || s == ".." || s.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)) {
        return Err(RpcError::usage(format!("bad session name {s:?}: no / \\ : * ? \" < > | or control characters, not . or ..")));
    }
    Ok(s.to_string())
}

pub fn state_home() -> PathBuf {
    if let Some(p) = var("XDG_STATE_HOME") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        if let Some(p) = var("LOCALAPPDATA") {
            return PathBuf::from(p);
        }
        home().join("AppData").join("Local")
    }
    #[cfg(not(windows))]
    home().join(".local").join("state")
}

pub fn config_home() -> PathBuf {
    if let Some(p) = var("XDG_CONFIG_HOME") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    if let Some(p) = var("APPDATA") {
        return PathBuf::from(p);
    }
    home().join(".config")
}

/// The OS limit on a socket path (P6).
pub const fn socket_limit() -> usize {
    if cfg!(target_os = "macos") {
        103
    } else if cfg!(windows) {
        256
    } else {
        107
    }
}

impl Paths {
    /// Resolves the session's paths. `socket_key` is the config's `socket`
    /// (when config.toml parses).
    pub fn resolve(socket_key: Option<&str>) -> Result<Paths, RpcError> {
        let session = session()?;
        let state = state_home().join("regina-core").join(&session);
        let config_dir = config_home().join("regina-core");
        let config = config_dir.join("config.toml");
        let custom = std::env::var_os("REGINA_SOCKET").filter(|s| !s.is_empty()).map(PathBuf::from).or_else(|| socket_key.map(PathBuf::from));
        let socket = match &custom {
            Some(p) => p.clone(),
            None => default_socket(&session, &state),
        };
        // Pipe names are machine-wide: on Windows the holders' carry the
        // user's name too (the client pipe's, `.sock` -> `.holder.sock`).
        let holder_base = match &custom {
            Some(p) => p.with_extension("holder.sock"),
            None if cfg!(windows) => socket.with_extension("holder.sock"),
            None => socket.with_file_name(format!("{session}.holder.sock")),
        };
        let p = Paths { session, state, config_dir, config, socket, holder_base };
        p.check_lengths()?;
        Ok(p)
    }

    fn check_lengths(&self) -> Result<(), RpcError> {
        let limit = socket_limit();
        let n = self.socket.as_os_str().len().max(self.holder_base.as_os_str().len() + 9);
        if n > limit {
            return Err(RpcError::usage(format!(
                "the socket path for session {:?} is too long here ({n} bytes; this system allows {limit})",
                self.session
            ))
            .hint("use a shorter REGINA_SESSION (or socket in the config)"));
        }
        Ok(())
    }

    pub fn lock(&self) -> PathBuf {
        self.state.join("core.lock")
    }
    pub fn core_log(&self) -> PathBuf {
        self.state.join("core.log")
    }
    pub fn holder_log(&self) -> PathBuf {
        self.state.join("holder.log")
    }
    pub fn templates(&self) -> PathBuf {
        self.config_dir.join("templates")
    }
    pub fn file(&self, name: &str) -> PathBuf {
        self.state.join(name)
    }

    /// The ssh ControlPath shared by `rgn machine login` (which opens a master
    /// that persists 600 s) and the core's dials to that target (M1): beside
    /// the client socket, named by a hash of the target.
    pub fn ssh_control(&self, target: &str) -> PathBuf {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in target.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.socket.with_file_name(format!("ssh-{h:016x}"))
    }
}

fn default_socket(session: &str, state: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = state;
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        PathBuf::from(format!(r"\\.\pipe\regina-core-{user}-{session}.sock"))
    }
    #[cfg(not(windows))]
    {
        if let Some(rt) = var("XDG_RUNTIME_DIR") {
            return PathBuf::from(rt).join("regina-core").join(format!("{session}.sock"));
        }
        let uid = unsafe { libc::getuid() };
        let run = PathBuf::from(format!("/run/user/{uid}"));
        if run.is_dir() {
            return run.join("regina-core").join(format!("{session}.sock"));
        }
        state.join(format!("{session}.sock"))
    }
}

/// Creates a folder and its missing ancestors with mode 0700 (P7); existing
/// folders are left as they are.
pub fn mkdir_private(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holder_base_follows_custom_socket() {
        let p = PathBuf::from("/x/my.sock").with_extension("holder.sock");
        assert_eq!(p, PathBuf::from("/x/my.holder.sock"));
    }
}
