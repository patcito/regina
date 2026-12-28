//! config.toml (COMPAT S1). Never written by the server. Unknown keys are
//! ignored; any syntax or type error makes the whole file invalid.

use regina_proto::RpcError;
use std::path::Path;
use toml::Value;

mod duration;

#[derive(Debug, Clone, PartialEq)]
pub struct QuicClient {
    pub name: String,
    /// SHA-256 of the raw token, 32 bytes.
    pub digest: Vec<u8>,
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResumeRule {
    pub program: Option<String>,
    pub path: Option<String>,
    pub cwd_prefix: Option<String>,
    pub args_contains: Option<String>,
    pub allow: Option<bool>,
    pub command: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub shell: Option<Vec<String>>,
    pub detach_key: String,
    pub wait_timeout_ms: u64,
    pub notes: bool,
    pub notes_quiet_ms: u64,
    pub draft_wait_ms: u64,
    pub headless: (u16, u16),
    /// COMPAT W7a before 0.1.48: how long a hidden size holder kept the size.
    /// The size now follows the screen focused last, hidden or not: still read
    /// (a config that sets it loads), no longer used.
    pub size_away_ms: u64,
    pub history_mb: f64,
    pub park_after_ms: u64,
    pub restore_screen: bool,
    pub socket: Option<String>,
    pub machine_timeout_ms: u64,
    pub quic_listen: Option<String>,
    pub tcp_listen: Option<String>,
    pub quic_auth_token: Option<String>,
    /// Raw entries `(name, token_sha256, read_only)`, validated when the
    /// listeners start (D8). An entry of the wrong shape is kept as `Err(why)`
    /// so it alone is left out (with its index in the log line), instead of
    /// breaking the whole file and with it every listener.
    pub quic_clients: Vec<Result<(String, String, bool), String>>,
    pub login_records: String,
    pub resume_rules: Vec<ResumeRule>,
    /// Read agent signals (notifications, progress, tab status) from the
    /// output into the record's `activity` (on by default).
    pub agent_signals: bool,
    /// The Telegram bridge (docs/telegram-bridge.md). `telegram = false`
    /// turns it off for good on this machine: no app can turn it back on.
    pub telegram: bool,
    /// Automatically install and update Claude Code and Codex resume hooks
    /// on install/update and core startup (on by default; explicit opt-out).
    pub auto_resume_hooks: bool,
}

fn env_ms(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

impl Default for Config {
    fn default() -> Config {
        Config {
            shell: None,
            detach_key: "ctrl+\\".into(),
            wait_timeout_ms: 180_000,
            notes: true,
            notes_quiet_ms: env_ms("REGINA_QUIET_MS", 3000),
            draft_wait_ms: env_ms("REGINA_DRAFT_MS", 60_000),
            headless: (200, 120),
            size_away_ms: env_ms("REGINA_SIZE_AWAY_MS", 300_000),
            history_mb: 5.0,
            park_after_ms: 60_000,
            restore_screen: false,
            socket: None,
            machine_timeout_ms: 30_000,
            quic_listen: None,
            tcp_listen: None,
            quic_auth_token: None,
            quic_clients: Vec::new(),
            login_records: "remote".into(),
            resume_rules: Vec::new(),
            agent_signals: true,
            telegram: true,
            auto_resume_hooks: true,
        }
    }
}

/// A broken file, as every command reports it (kind `config`).
pub fn config_error(path: &Path, line: usize, col: usize) -> RpcError {
    RpcError::new("config", format!("{}: invalid configuration at line {line}, column {col}", path.display()))
        .hint("fix ~/.config/regina-core/config.toml")
}

fn line_col(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rfind('\n').map(|i| before.len() - i).unwrap_or(before.len() + 1);
    (line, col)
}

/// Seconds as an integer or a float, in ms.
fn seconds(v: &Value) -> Option<u64> {
    match v {
        Value::Integer(i) => duration::integer_millis(*i),
        Value::Float(f) if *f >= 0.0 && f.is_finite() => Some((f * 1000.0) as u64),
        _ => None,
    }
}

pub fn parse_size(s: &str) -> Option<(u16, u16)> {
    let (c, r) = s.trim().split_once(['x', 'X'])?;
    let (c, r) = (c.trim().parse::<u16>().ok()?, r.trim().parse::<u16>().ok()?);
    (c > 0 && r > 0).then_some((c, r))
}

/// `ctrl+<a-z@[\]^_>` (C3 attach).
pub fn detach_byte(key: &str) -> Option<u8> {
    let k = key.trim().to_lowercase();
    let c = k.strip_prefix("ctrl+").or_else(|| k.strip_prefix("control+"))?;
    let mut ch = c.chars();
    let (Some(c), None) = (ch.next(), ch.next()) else { return None };
    (c.is_ascii_lowercase() || "@[\\]^_".contains(c)).then(|| (c.to_ascii_uppercase() as u8) & 0x1f)
}

impl Config {
    /// Reads config.toml. A missing file is the defaults; a broken one is an error
    /// (callers fall back to defaults where the spec says so).
    pub fn load(path: &Path) -> Result<Config, RpcError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(config_error(path, 1, 1)),
            Err(e) => Err(RpcError::new("config", format!("{}: {e}", path.display())).hint("fix ~/.config/regina-core/config.toml")),
        }
    }

    pub fn parse(text: &str, path: &Path) -> Result<Config, RpcError> {
        let table: toml::Table = match text.parse() {
            Ok(t) => t,
            Err(e) => {
                let (l, c) = e.span().map(|s| line_col(text, s.start)).unwrap_or((1, 1));
                return Err(config_error(path, l, c));
            }
        };
        // Type errors point at the key's line.
        let bad = |key: &str| -> RpcError {
            let at = text.find(&format!("\n{key}")).map(|i| i + 1).or_else(|| text.starts_with(key).then_some(0)).unwrap_or(0);
            let (l, c) = line_col(text, at);
            config_error(path, l, c)
        };
        let mut c = Config::default();
        let str_of = |k: &str| -> Result<Option<String>, RpcError> {
            match table.get(k) {
                None => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(bad(k)),
            }
        };
        let bool_of = |k: &str| -> Result<Option<bool>, RpcError> {
            match table.get(k) {
                None => Ok(None),
                Some(Value::Boolean(b)) => Ok(Some(*b)),
                Some(_) => Err(bad(k)),
            }
        };
        let secs_of = |k: &str| -> Result<Option<u64>, RpcError> {
            match table.get(k) {
                None => Ok(None),
                Some(v) => seconds(v).map(Some).ok_or_else(|| bad(k)),
            }
        };
        if let Some(v) = table.get("shell") {
            let list = v.as_array().ok_or_else(|| bad("shell"))?;
            let words: Option<Vec<String>> = list.iter().map(|x| x.as_str().map(String::from)).collect();
            let words = words.ok_or_else(|| bad("shell"))?;
            if words.is_empty() || words[0].is_empty() {
                return Err(bad("shell"));
            }
            c.shell = Some(words);
        }
        if let Some(k) = str_of("detach_key")? {
            c.detach_key = k;
        }
        if let Some(v) = secs_of("wait_timeout")? {
            c.wait_timeout_ms = v;
        }
        if let Some(v) = bool_of("notes")? {
            c.notes = v;
        }
        if let Some(v) = bool_of("agent_signals")? {
            c.agent_signals = v;
        }
        if let Some(v) = bool_of("telegram")? {
            c.telegram = v;
        }
        if let Some(v) = bool_of("auto_resume_hooks")? {
            c.auto_resume_hooks = v;
        }
        if let Some(v) = secs_of("notes_quiet")? {
            c.notes_quiet_ms = v;
        }
        if let Some(v) = secs_of("draft_wait")? {
            c.draft_wait_ms = v;
        }
        if let Some(v) = secs_of("size_away")? {
            c.size_away_ms = v;
        }
        if let Some(v) = str_of("headless")? {
            c.headless = parse_size(&v).ok_or_else(|| bad("headless"))?;
        }
        match table.get("history_mb") {
            None => {}
            Some(Value::Integer(i)) if *i >= 0 => c.history_mb = *i as f64,
            Some(Value::Float(f)) if *f >= 0.0 => c.history_mb = *f,
            Some(_) => return Err(bad("history_mb")),
        }
        match table.get("raw_ring_mb") {
            None | Some(Value::Integer(_)) | Some(Value::Float(_)) => {}
            Some(_) => return Err(bad("raw_ring_mb")),
        }
        if let Some(v) = secs_of("park_after")? {
            c.park_after_ms = v;
        }
        if let Some(v) = bool_of("restore_screen")? {
            c.restore_screen = v;
        }
        c.socket = str_of("socket")?;
        if let Some(v) = secs_of("machine_timeout")? {
            c.machine_timeout_ms = v;
        }
        c.quic_listen = str_of("quic_listen")?;
        c.tcp_listen = str_of("tcp_listen")?;
        c.quic_auth_token = str_of("quic_auth_token")?;
        if let Some(v) = table.get("quic_clients") {
            let list = v.as_array().ok_or_else(|| bad("[[quic_clients]]"))?;
            for e in list {
                c.quic_clients.push(quic_client_entry(e));
            }
        }
        if let Some(v) = str_of("login_records")? {
            if !["remote", "all", "off"].contains(&v.as_str()) {
                return Err(bad("login_records"));
            }
            c.login_records = v;
        }
        if let Some(v) = table.get("resume_rules") {
            let list = v.as_array().ok_or_else(|| bad("[[resume_rules]]"))?;
            for e in list {
                let t = e.as_table().ok_or_else(|| bad("[[resume_rules]]"))?;
                let s = |k: &str| -> Result<Option<String>, RpcError> {
                    match t.get(k) {
                        None => Ok(None),
                        Some(Value::String(s)) => Ok(Some(s.clone())),
                        Some(_) => Err(bad("[[resume_rules]]")),
                    }
                };
                let command = match t.get("command") {
                    None => None,
                    Some(Value::String(s)) => Some(crate::platform::line_argv(s)),
                    Some(Value::Array(a)) => {
                        Some(a.iter().map(|x| x.as_str().map(String::from)).collect::<Option<Vec<_>>>().ok_or_else(|| bad("[[resume_rules]]"))?)
                    }
                    Some(_) => return Err(bad("[[resume_rules]]")),
                };
                let allow = match t.get("allow") {
                    None => None,
                    Some(Value::Boolean(b)) => Some(*b),
                    Some(_) => return Err(bad("[[resume_rules]]")),
                };
                c.resume_rules.push(ResumeRule {
                    program: s("program")?,
                    path: s("path")?,
                    cwd_prefix: s("cwd_prefix")?,
                    args_contains: s("args_contains")?,
                    allow,
                    command,
                });
            }
        }
        if let Some(v) = table.get("kitty_file_rewrite_roots")
            && !v.as_array().is_some_and(|a| a.iter().all(Value::is_str))
        {
            return Err(bad("kitty_file_rewrite_roots"));
        }
        Ok(c)
    }

    /// The scrollback limit in bytes.
    pub fn scrollback_bytes(&self) -> usize {
        (self.history_mb * 1024.0 * 1024.0) as usize
    }

    /// The shell new terminals get (config `shell`, else `$SHELL`, else
    /// `/bin/sh`; on Windows `%COMSPEC%`, else `cmd.exe`).
    pub fn shell_argv(&self) -> Vec<String> {
        if let Some(s) = &self.shell {
            return s.clone();
        }
        let fallback = if cfg!(windows) { std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into()) } else { "/bin/sh".into() };
        let sh = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or(fallback);
        let mut v = vec![sh];
        if cfg!(target_os = "macos") {
            v.push("-l".into());
        }
        v
    }
}

/// One `[[quic_clients]]` entry, or why it has the wrong shape.
fn quic_client_entry(e: &Value) -> Result<(String, String, bool), String> {
    let t = e.as_table().ok_or("is not a table")?;
    let name = t.get("name").ok_or("has no name")?.as_str().ok_or("has a name that is not a string")?;
    let digest = t.get("token_sha256").ok_or("has no token_sha256")?.as_str().ok_or("has a token_sha256 that is not a string")?;
    let ro = match t.get("read_only") {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(_) => return Err("has a read_only that is not true or false".into()),
    };
    Ok((name.to_string(), digest.to_string(), ro))
}

/// The config, and the error that broke it (then the defaults are in use).
pub fn load_lenient(path: &Path) -> (Config, Option<RpcError>) {
    match Config::load(path) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_types() {
        let p = Path::new("/c/config.toml");
        let c = Config::parse("shell = [\"zsh\"]\nheadless = \"80x24\"\nwait_timeout = 2.5\n[[quic_clients]]\nname = \"a\"\ntoken_sha256 = \"x\"\n", p).unwrap();
        assert_eq!(c.shell, Some(vec!["zsh".into()]));
        assert_eq!(c.headless, (80, 24));
        assert_eq!(c.wait_timeout_ms, 2500);
        assert_eq!(c.quic_clients, vec![Ok(("a".into(), "x".into(), false))]);
        assert_eq!(Config::parse("size_away = 0.5\n", p).unwrap().size_away_ms, 500, "W7a size_away, seconds");
        assert!(Config::parse("size_away = \"long\"\n", p).is_err());
        let e = Config::parse("this is = = not toml [", p).unwrap_err();
        assert_eq!(e.kind, "config");
        assert!(e.message.starts_with("/c/config.toml: invalid configuration at line 1, column "), "{}", e.message);
        let e = Config::parse("a = 1\nnotes = \"yes\"\n", p).unwrap_err();
        assert!(e.message.contains("line 2"), "{}", e.message);
        // One entry of the wrong shape is left out on its own; the file and
        // the other entries stay good.
        let c = Config::parse(
            "quic_auth_token = \"t\"\n[[quic_clients]]\nname = \"a\"\n[[quic_clients]]\nname = \"b\"\ntoken_sha256 = \"y\"\n[[quic_clients]]\nname = \"c\"\ntoken_sha256 = \"z\"\nread_only = \"yes\"\n",
            p,
        )
        .unwrap();
        assert_eq!(c.quic_auth_token.as_deref(), Some("t"));
        assert_eq!(
            c.quic_clients,
            vec![
                Err("has no token_sha256".into()),
                Ok(("b".into(), "y".into(), false)),
                Err("has a read_only that is not true or false".into())
            ]
        );
        assert!(Config::parse("quic_clients = 3\n", p).is_err(), "a quic_clients that is not an array still breaks the file");
        assert!(Config::parse("unknown_key = [1, 2]\n", p).is_ok());
    }

    #[test]
    fn integer_timeouts_must_fit_in_milliseconds() {
        let path = Path::new("/c/config.toml");
        let max_seconds = u64::MAX / 1000;
        let config = Config::parse(&format!("wait_timeout = {max_seconds}"), path).unwrap();
        assert_eq!(config.wait_timeout_ms, max_seconds * 1000);
        let err = Config::parse(&format!("wait_timeout = {}", max_seconds + 1), path).unwrap_err();
        assert_eq!(err.kind, "config");
    }

    #[test]
    fn detach_keys() {
        assert_eq!(detach_byte("ctrl+\\"), Some(0x1c));
        assert_eq!(detach_byte("ctrl+a"), Some(1));
        assert_eq!(detach_byte("ctrl+]"), Some(0x1d));
        assert_eq!(detach_byte("alt+a"), None);
    }
}
