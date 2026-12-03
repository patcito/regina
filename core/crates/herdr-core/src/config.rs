//! `~/.config/herdr-core/config.toml`. A missing file means defaults.

use crate::rpc::RpcError;
use serde::Deserialize;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

#[derive(Deserialize, Default)]
pub struct Config {
    /// Executable and arguments for new shells (default: this machine's shell).
    pub shell: Option<Vec<String>>,
    /// The chord that detaches `rgn attach`: `ctrl+<key>`, default `ctrl+\`.
    pub detach_key: Option<String>,
    /// Seconds a `wait` runs before it checks in (default 180).
    pub wait_timeout: Option<f64>,
    /// Notes to parent agents and `<hc>` tags on messages between agents, on
    /// or off (default on). Off: rgn types nothing on its own.
    pub notes: Option<bool>,
    /// Seconds of quiet before a note (default 3); after Enter or a clear it goes in at once.
    #[serde(default, deserialize_with = "seconds")]
    pub notes_quiet: Option<Duration>,
    /// Seconds an unfinished draft holds sends and notes after the last key (default 60); 0 disables it.
    #[serde(default, deserialize_with = "seconds")]
    pub draft_wait: Option<Duration>,
    /// Size of a terminal nobody is typing in, `COLSxROWS` (default 200x120).
    pub headless: Option<String>,
    /// Scrollback kept per live terminal, in MB (default 5).
    pub history_mb: Option<f64>,
    /// Bounded raw PTY byte ring buffer kept per live terminal, in MB (default 4).
    pub raw_ring_mb: Option<f64>,
    /// Seconds a terminal prints nothing before its screen moves to disk (default 60); 0 disables it.
    #[serde(default, deserialize_with = "seconds")]
    pub park_after: Option<Duration>,
    /// After a kept program is lost, show its last saved screen above its replacement (default off).
    pub restore_screen: Option<bool>,
    /// Where the core listens (default under $XDG_RUNTIME_DIR). `HC_SOCKET` wins.
    pub socket: Option<String>,
    /// Seconds another machine gets to answer a call (a wait gets its own
    /// timeout on top), and to send anything at all before its line is
    /// given up and dialed again (default 30).
    pub machine_timeout: Option<f64>,
    /// Optional UDP address (`host:port`) to serve QUIC connections on.
    pub quic_listen: Option<String>,
    /// Optional TCP address (`host:port`) to serve direct pinned-TLS TCP connections on.
    #[serde(default)]
    pub tcp_listen: Option<String>,
    /// Shared secret bearer token required (non-empty) to bind `quic_listen` or `tcp_listen`.
    #[serde(default)]
    pub quic_auth_token: Option<String>,
    /// System login records (`who`, `last`): `remote` (default) for terminals a
    /// core or client on another machine starts, `all` for every terminal, or `off`.
    #[serde(default)]
    pub login_records: Option<String>,
    /// Per-client keys for `quic_listen` / `tcp_listen`: each maps a token (by its
    /// SHA-256) to a client name and what it may do. Also enough to bind alone.
    #[serde(default)]
    pub quic_clients: Vec<QuicClient>,
    /// Explicit opt-in directory roots authorized for Kitty graphics `t=f`/`t=t` file rewriting.
    /// Empty by default (rewriting disabled).
    #[serde(default)]
    pub kitty_file_rewrite_roots: Vec<String>,
    /// Rules controlling OSC 7577 resume and opt-in restart commands for kept terminals.
    #[serde(default)]
    pub resume_rules: Vec<ResumeRule>,
}

/// One direct client: its name, its token's SHA-256, and whether it only watches.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct QuicClient {
    /// Who it is: shown in `hello` (`client`) and in core.log when it connects.
    pub name: String,
    /// Lowercase hex SHA-256 of its token (`printf %s "$TOKEN" | sha256sum`), so
    /// config.toml never holds the secret itself.
    pub token_sha256: String,
    /// Read, list, wait and observe only.
    #[serde(default)]
    pub read_only: bool,
}

/// Opt-in rule controlling OSC 7577 resume and restart commands for kept terminals.
#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
pub struct ResumeRule {
    /// Program basename to match against the candidate argv[0] (e.g. `"nvim"`).
    pub program: Option<String>,
    /// Exact executable path to match against the candidate argv[0].
    pub path: Option<String>,
    /// Directory prefix to match against the working directory (component-wise).
    pub cwd_prefix: Option<String>,
    /// Substring to match against candidate command arguments.
    pub args_contains: Option<String>,
    /// Whether resume is allowed (`true`) or denied (`false`).
    #[serde(default)]
    pub allow: bool,
    /// Optional opt-in restart command to run when `allow` is `true`.
    pub command: Option<Vec<String>>,
}

fn seconds<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
    Option::<f64>::deserialize(d)?
        .map(|s| {
            if !s.is_finite() {
                return Err(serde::de::Error::custom("seconds must be finite and fit in a duration"));
            }
            Duration::try_from_secs_f64(s.max(0.0))
                .map_err(|_| serde::de::Error::custom("seconds must be finite and fit in a duration"))
        })
        .transpose()
}

impl Config {
    pub fn shell(&self) -> Result<Vec<String>, RpcError> {
        match &self.shell {
            None => Ok(crate::platform::own_shell()),
            Some(argv) if argv.first().is_some_and(|exe| !exe.is_empty()) => Ok(argv.clone()),
            Some(_) => Err(invalid("shell: give an executable and optional arguments, like [\"nu\"]".into())),
        }
    }

    pub fn headless(&self) -> Result<(u16, u16), RpcError> {
        let Some(spec) = &self.headless else { return Ok((200, 120)) };
        spec.split_once('x')
            .and_then(|(c, r)| Some((c.trim().parse().ok()?, r.trim().parse().ok()?)))
            .filter(|(c, r): &(u16, u16)| *c > 0 && *r > 0)
            .ok_or_else(|| invalid(format!("headless {spec:?}: use COLSxROWS, like \"200x120\"")))
    }

    pub fn machine_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.machine_timeout.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(30.0))
    }

    pub fn park_after(&self) -> Option<Duration> {
        Some(self.park_after.unwrap_or(Duration::from_secs(60))).filter(|d| !d.is_zero())
    }

    pub fn history_bytes(&self) -> usize {
        (self.history_mb.unwrap_or(5.0).max(0.0) * 1024.0 * 1024.0) as usize
    }

    pub fn raw_ring_bytes(&self) -> usize {
        if let Some(mb) = self.raw_ring_mb.filter(|mb| mb.is_finite()) {
            return (mb.max(0.0) * 1024.0 * 1024.0) as usize;
        }
        let default = crate::runtime::DEFAULT_RAW_RING_BYTES;
        if let Some(h) = self.history_mb.filter(|h| h.is_finite() && *h > 0.0) {
            return default.max((h * 1024.0 * 1024.0) as usize);
        }
        default
    }

    /// The login record a new terminal wants. `from`: where its starter is, as
    /// `remote::login_host` puts it (None: this machine).
    pub fn login(&self, from: Option<String>) -> Result<Option<crate::terminals::Login>, RpcError> {
        login(self.login_records.as_deref(), from)
    }

    pub fn kitty_file_rewrite_roots(&self) -> Vec<std::path::PathBuf> {
        self.kitty_file_rewrite_roots
            .iter()
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .collect()
    }
}

/// `login_records` (`mode`) applied to a terminal started from `from`.
pub fn login(mode: Option<&str>, from: Option<String>) -> Result<Option<crate::terminals::Login>, RpcError> {
    use crate::terminals::Login;
    let all = match mode {
        None | Some("remote") => false,
        Some("all") => true,
        Some("off") => {
            let reason = Some("login_records = \"off\" in config.toml".into());
            return Ok(from.map(|host| Login { host, reason, ..Default::default() }));
        }
        Some(other) => return Err(invalid(format!("login_records {other:?}: use \"remote\", \"all\" or \"off\""))),
    };
    Ok(match from {
        Some(host) => Some(Login::wanted(host)),
        None if all => Some(Login::wanted(String::new())),
        None => None,
    })
}

fn invalid(message: String) -> RpcError {
    RpcError::new("config", message, "fix ~/.config/herdr-core/config.toml")
}

fn format_toml_error(path: &Path, text: &str, err: &toml::de::Error) -> String {
    let location = err.span().map(|span| {
        let prefix = &text[..span.start.min(text.len())];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = prefix.rsplit('\n').next().map_or(1, |s| s.chars().count() + 1);
        format!("line {line}, column {col}")
    });
    // Never include parser source excerpts or Serde unexpected-value messages:
    // config.toml may contain bearer credentials (including unquoted numeric typos).
    match location {
        Some(loc) => format!("{}: invalid configuration at {loc}", path.display()),
        None => format!("{}: invalid configuration", path.display()),
    }
}

pub fn load(path: &Path) -> Result<Config, RpcError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| invalid(format_toml_error(path, &text, &e))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(invalid(format!("{}: {e}", path.display()))),
    }
}

/// Delivery must keep running even while the config is being fixed.
pub fn delivery(path: &Path) -> Config {
    load(path).unwrap_or_else(|error| {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            let _ = writeln!(io::stderr(), "core: {}; using delivery defaults", error.message);
        });
        Config::default()
    })
}

/// A detach chord: the control byte it sends, and its key code for the
/// kitty and modifyOtherKeys encodings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetachKey {
    pub byte: u8,
    pub code: u32,
}

impl Config {
    pub fn detach_key(&self) -> Result<DetachKey, RpcError> {
        let spec = self.detach_key.as_deref().unwrap_or("ctrl+\\");
        let key = spec.strip_prefix("ctrl+").and_then(|k| {
            let mut chars = k.chars();
            let c = chars.next()?.to_ascii_lowercase();
            (chars.next().is_none() && (c.is_ascii_lowercase() || "@[\\]^_".contains(c))).then_some(c)
        });
        let c = key.ok_or_else(|| {
            invalid(format!("detach_key {spec:?}: use a ctrl chord like \"ctrl+\\\\\" or \"ctrl+]\""))
        })?;
        Ok(DetachKey { byte: c as u8 & 0x1f, code: c as u32 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(spec: &str) -> Result<DetachKey, RpcError> {
        Config { detach_key: Some(spec.into()), ..Default::default() }.detach_key()
    }

    #[test]
    fn delivery_seconds_keep_negative_quiet_compatible_and_reject_nonfinite_or_overflow() {
        let c: Config = toml::from_str("notes_quiet = -1\nshell = ['sh']").unwrap();
        assert_eq!(c.notes_quiet, Some(Duration::ZERO));
        assert_eq!(c.shell().unwrap(), ["sh"]);
        for setting in ["notes_quiet", "draft_wait"] {
            for value in ["nan", "inf", "-inf", "1e100"] {
                assert!(toml::from_str::<Config>(&format!("{setting} = {value}")).is_err());
            }
        }
    }

    #[test]
    fn terminals_park_after_a_minute_unless_set_and_zero_turns_it_off() {
        let park = |toml: &str| toml::from_str::<Config>(toml).unwrap().park_after();
        assert_eq!(park(""), Some(Duration::from_secs(60)));
        assert_eq!(park("park_after = 1.5"), Some(Duration::from_millis(1500)));
        assert_eq!(park("park_after = 0"), None);
        assert!(toml::from_str::<Config>("park_after = nan").is_err());
    }

    #[test]
    fn detach_keys_are_ctrl_chords_only() {
        assert_eq!(Config::default().detach_key().unwrap(), DetachKey { byte: 0x1c, code: 92 });
        assert_eq!(key("ctrl+]").unwrap(), DetachKey { byte: 0x1d, code: 93 });
        assert_eq!(key("ctrl+A").unwrap(), DetachKey { byte: 0x01, code: 97 });
        for bad in ["alt+x", "ctrl+", "ctrl+ab", "ctrl+1", "x"] {
            assert_eq!(key(bad).unwrap_err().kind, "config", "{bad}");
        }
    }

    #[test]
    fn resume_rules_parse_from_toml_and_default_empty() {
        assert!(Config::default().resume_rules.is_empty());
        let cfg: Config = toml::from_str(
            r#"
[[resume_rules]]
program = "claude"
cwd_prefix = "/home/user/work"
args_contains = "--model"
allow = true
command = ["claude", "--continue"]

[[resume_rules]]
path = "/usr/local/bin/unsafe-tool"
allow = false
"#,
        )
        .unwrap();
        assert_eq!(cfg.resume_rules.len(), 2);
        assert_eq!(
            cfg.resume_rules[0],
            ResumeRule {
                program: Some("claude".into()),
                path: None,
                cwd_prefix: Some("/home/user/work".into()),
                args_contains: Some("--model".into()),
                allow: true,
                command: Some(vec!["claude".into(), "--continue".into()]),
            }
        );
        assert_eq!(
            cfg.resume_rules[1],
            ResumeRule {
                program: None,
                path: Some("/usr/local/bin/unsafe-tool".into()),
                cwd_prefix: None,
                args_contains: None,
                allow: false,
                command: None,
            }
        );
    }

    #[test]
    fn login_records_default_to_remote_terminals_only() {
        let mode = |m: &str| -> Config { toml::from_str(&format!("login_records = \"{m}\"")).unwrap() };
        let wanted = |host: &str| Some(crate::terminals::Login::wanted(host.into()));
        for cfg in [Config::default(), mode("remote")] {
            assert_eq!(cfg.login(None).unwrap(), None, "a local terminal is no login");
            assert_eq!(cfg.login(Some("100.64.0.7".into())).unwrap(), wanted("100.64.0.7"));
        }
        assert_eq!(mode("all").login(None).unwrap(), wanted(""));
        let off = mode("off").login(Some("box".into())).unwrap().unwrap();
        assert_eq!((off.host.as_str(), off.written), ("box", false));
        assert!(off.reason.unwrap().contains("off"), "off still says why there is no record");
        assert_eq!(mode("off").login(None).unwrap(), None);
        assert_eq!(mode("always").login(None).unwrap_err().kind, "config");
    }

    #[test]
    fn remote_listener_and_kitty_rewrite_config_defaults_and_parses() {
        let def = Config::default();
        assert_eq!(def.tcp_listen, None);
        assert_eq!(def.quic_auth_token, None);
        assert!(def.kitty_file_rewrite_roots.is_empty());
        assert!(def.kitty_file_rewrite_roots().is_empty());

        let cfg: Config = toml::from_str(
            r#"
quic_listen = "127.0.0.1:4433"
tcp_listen = "127.0.0.1:4434"
quic_auth_token = "secret-token"
kitty_file_rewrite_roots = ["/tmp/kitty", ""]
"#,
        )
        .unwrap();
        assert_eq!(cfg.quic_listen.as_deref(), Some("127.0.0.1:4433"));
        assert_eq!(cfg.tcp_listen.as_deref(), Some("127.0.0.1:4434"));
        assert_eq!(cfg.quic_auth_token.as_deref(), Some("secret-token"));
        assert_eq!(cfg.kitty_file_rewrite_roots, vec!["/tmp/kitty", ""]);
        assert_eq!(cfg.kitty_file_rewrite_roots(), vec![std::path::PathBuf::from("/tmp/kitty")]);
    }

    #[test]
    fn config_parse_error_never_leaks_bearer_secret() {
        let dir = crate::test_tmp().join(format!("hc-cfg-redact-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let secret = "super-secret-bearer-token-999999";
        std::fs::write(&path, format!("quic_auth_token = \"{secret}\"\nbad_line = [\n")).unwrap();
        let err = load(&path).err().expect("malformed config must error");
        assert!(!err.message.contains(secret), "config error leaked secret: {}", err.message);
        std::fs::write(&path, format!("quic_auth_token = {secret}\n")).unwrap();
        let err2 = load(&path).err().expect("malformed secret line must error");
        assert!(!err2.message.contains(secret), "config error leaked secret: {}", err2.message);
        let numeric_secret = "987654321098765432";
        std::fs::write(&path, format!("quic_auth_token = {numeric_secret}\n")).unwrap();
        let err3 = load(&path).err().expect("numeric bearer typo must error");
        assert!(!err3.message.contains(numeric_secret), "config error leaked numeric secret: {}", err3.message);
        let _ = std::fs::remove_dir_all(dir);
    }
}
