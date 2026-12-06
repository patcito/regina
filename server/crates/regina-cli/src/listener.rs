//! Adding the direct listener's keys (`quic_listen`, `quic_auth_token`,
//! `tcp_listen`, `[[quic_clients]]`) to config.toml, for `rgn pair --setup`
//! and `rgn migrate` (COMPAT R, H9).
//!
//! The core never writes config.toml (S1); these two commands only ever add
//! keys the file does not have yet. Every other line, comment and key stays
//! exactly as it was: the new top-level keys go in before the first table,
//! new `[[quic_clients]]` tables at the end, and the result must parse to the
//! same settings plus exactly the added keys, or nothing is written. The file
//! is replaced atomically and is mode 0600 afterwards (it holds the token).
//! A file another tool manages (a symlink, a "managed by" comment, read-only,
//! not this user's) is never written: the caller prints the lines to add.
//!
//! Secrets: a token value only ever goes into the file. Everything here that
//! describes a change (`describe`, the reports) names the key, never its value.

use regina_core::config::Config;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// The smallest token the core accepts (D1).
pub const MIN_TOKEN: usize = 16;

/// What `rgn pair` and `rgn migrate` print in place of a token.
pub const REDACTED: &str = "(redacted)";

/// One `[[quic_clients]]` entry: name, token_sha256, read_only.
pub type Client = (String, String, bool);

/// Keys to add (values as they go in the file) and quic_clients entries to append.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Additions {
    pub quic_listen: Option<String>,
    pub tcp_listen: Option<String>,
    pub quic_auth_token: Option<String>,
    pub quic_clients: Vec<Client>,
}

impl Additions {
    pub fn is_empty(&self) -> bool {
        self.quic_listen.is_none() && self.tcp_listen.is_none() && self.quic_auth_token.is_none() && self.quic_clients.is_empty()
    }

    fn keys(&self) -> Vec<(&'static str, &str)> {
        [("quic_listen", &self.quic_listen), ("tcp_listen", &self.tcp_listen), ("quic_auth_token", &self.quic_auth_token)]
            .into_iter()
            .filter_map(|(k, v)| v.as_deref().map(|v| (k, v)))
            .collect()
    }

    /// The lines to add, the token replaced by a placeholder: what a person
    /// adds by hand to a file this command may not write. Never the token.
    pub fn redacted_lines(&self, token_placeholder: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .keys()
            .into_iter()
            .map(|(k, v)| if k == "quic_auth_token" { format!("{k} = \"{token_placeholder}\"") } else { format!("{k} = {}", basic_string(v)) })
            .collect();
        for (name, digest, ro) in &self.quic_clients {
            out.push(format!("[[quic_clients]] name = {} token_sha256 = {}{}", basic_string(name), basic_string(digest), if *ro { " read_only = true" } else { "" }));
        }
        out
    }
}

/// A TOML basic string (quotes, backslashes and control characters escaped).
pub fn basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether `v` is what quic_listen / tcp_listen accept: an IP literal and a port (D1).
pub fn is_listen_addr(v: &str) -> bool {
    v.parse::<SocketAddr>().is_ok_and(|a| a.port() != 0)
}

/// Whether the core accepts `t` as the shared token (D1).
pub fn token_ok(t: &str) -> bool {
    regina_proto::direct::token_ok(t)
}

/// `text` (a config.toml, "" when there is none) with `add` added, or None
/// when the result would not parse to `text`'s settings plus exactly `add`
/// (the caller then writes nothing). `header` is a comment put above the new
/// top-level keys (without `# `).
pub fn add(text: &str, add: &Additions, header: &str) -> Option<String> {
    let path = Path::new("config.toml");
    let before = Config::parse(text, path).ok()?;
    let mut base = text.to_string();
    if !base.is_empty() && !base.ends_with('\n') {
        base.push('\n');
    }
    let lines: Vec<&str> = base.split_inclusive('\n').collect();
    let keys = add.keys();
    if !keys.is_empty() {
        let mut block = String::new();
        for l in header.lines() {
            block.push_str(&format!("# {l}\n"));
        }
        for (k, v) in &keys {
            block.push_str(&format!("{k} = {}\n", basic_string(v)));
        }
        // Top-level keys go before the first table header, and before the
        // comments right above it (they belong to that table).
        let first_table = lines.iter().position(|l| l.trim_start().starts_with('['));
        let at = match first_table {
            Some(mut i) => {
                while i > 0 && lines[i - 1].trim_start().starts_with('#') {
                    i -= 1;
                }
                block.push('\n');
                i
            }
            None => {
                if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    block.insert(0, '\n');
                }
                lines.len()
            }
        };
        let mut out = String::new();
        for l in &lines[..at] {
            out.push_str(l);
        }
        out.push_str(&block);
        for l in &lines[at..] {
            out.push_str(l);
        }
        return finish(out, add, &before);
    }
    finish(base, add, &before)
}

/// Appends the quic_clients tables and checks the result.
fn finish(mut out: String, add: &Additions, before: &Config) -> Option<String> {
    for (name, digest, ro) in &add.quic_clients {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
        }
        out.push_str(&format!("[[quic_clients]]\nname = {}\ntoken_sha256 = {}\n", basic_string(name), basic_string(digest)));
        if *ro {
            out.push_str("read_only = true\n");
        }
    }
    let after = Config::parse(&out, Path::new("config.toml")).ok()?;
    let mut want = before.clone();
    if let Some(v) = &add.quic_listen {
        if want.quic_listen.is_some() {
            return None;
        }
        want.quic_listen = Some(v.clone());
    }
    if let Some(v) = &add.tcp_listen {
        if want.tcp_listen.is_some() {
            return None;
        }
        want.tcp_listen = Some(v.clone());
    }
    if let Some(v) = &add.quic_auth_token {
        if want.quic_auth_token.is_some() {
            return None;
        }
        want.quic_auth_token = Some(v.clone());
    }
    want.quic_clients.extend(add.quic_clients.iter().cloned().map(Ok));
    (after == want).then_some(out)
}

/// `text` without its top-level `key = "..."` line (a value that must not be
/// carried), or None when that cannot be done safely (the key is not one
/// plain line, or the result would change anything else).
pub fn remove_key(text: &str, key: &str, note: &str) -> Option<String> {
    let path = Path::new("config.toml");
    let before = Config::parse(text, path).ok()?;
    let mut out = String::new();
    let mut removed = 0;
    let mut in_table = false;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if t.starts_with('[') {
            in_table = true;
        }
        let is_key = !in_table && t.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='));
        if is_key {
            removed += 1;
            out.push_str(&format!("# {note}\n"));
        } else {
            out.push_str(l);
        }
    }
    if removed != 1 {
        return None;
    }
    let after = Config::parse(&out, path).ok()?;
    let mut want = before;
    match key {
        "quic_listen" => want.quic_listen = None,
        "tcp_listen" => want.tcp_listen = None,
        "quic_auth_token" => want.quic_auth_token = None,
        _ => return None,
    }
    (after == want).then_some(out)
}

/// Why config.toml at `path` is not this command's to write, or None. A
/// missing file in a missing or writable folder is ours to create.
pub fn managed(path: &Path) -> Option<String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Some(format!("its folder {} is a symlink (to {})", dir.display(), link_target(dir)));
    }
    let md = match std::fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return dir_not_writable(dir),
        Err(e) => return Some(format!("it cannot be read ({e})")),
    };
    if md.file_type().is_symlink() {
        return Some(format!("it is a symlink (to {})", link_target(path)));
    }
    if !md.is_file() {
        return Some("it is not a regular file".into());
    }
    if let Ok(text) = std::fs::read_to_string(path)
        && let Some(line) = marker(&text)
    {
        return Some(format!("it says so itself ({line})"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if md.uid() != unsafe { libc::getuid() } {
            return Some(format!("it belongs to another user (uid {})", md.uid()));
        }
        if md.mode() & 0o200 == 0 {
            return Some(format!("it is read-only (mode {:o})", md.mode() & 0o777));
        }
    }
    #[cfg(not(unix))]
    if md.permissions().readonly() {
        return Some("it is read-only".into());
    }
    dir_not_writable(dir)
}

fn link_target(p: &Path) -> String {
    std::fs::read_link(p).map(|t| t.display().to_string()).unwrap_or_else(|_| "?".into())
}

/// A comment saying another tool owns the file: "managed by", "do not edit".
fn marker(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('#'))
        .find(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("managed by") || low.contains("do not edit")
        })
        .map(|l| l.chars().take(120).collect())
}

fn dir_not_writable(dir: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        // The nearest folder that exists must take a new file (or folder).
        let mut d = dir.to_path_buf();
        while !d.exists() {
            match d.parent() {
                Some(p) if !p.as_os_str().is_empty() => d = p.to_path_buf(),
                _ => return None,
            }
        }
        let c = std::ffi::CString::new(d.as_os_str().as_bytes()).ok()?;
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return Some(format!("its folder {} is not writable", d.display()));
        }
    }
    let _ = dir;
    None
}

/// Writes `text` to `path` atomically, mode 0600, its folder created 0700.
pub fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        regina_core::paths::mkdir_private(dir)?;
    }
    // The temporary file is created 0600 before anything is written to it.
    regina_core::store::write_atomic(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        // The rename itself survives a crash.
        if let Some(dir) = path.parent()
            && let Ok(d) = std::fs::File::open(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
        {
            let _ = d.sync_all();
        }
    }
    // Windows has no mode: the file keeps the permissions of its folder in
    // the user's profile (%APPDATA%), which only that user can read.
    Ok(())
}

/// The config.toml the core reads (P: `$XDG_CONFIG_HOME/regina-core`, else
/// `~/.config/regina-core`; `%APPDATA%` on Windows).
pub fn config_path() -> PathBuf {
    regina_core::paths::config_home().join("regina-core").join("config.toml")
}

/// The hint for "no direct listener is bound": where the file is, that a
/// managed setup may own it, the keys to set, and `rgn pair --setup`.
pub fn no_listener_hint(path: &Path) -> String {
    format!(
        "set quic_listen (an IP:port, e.g. this computer's Tailscale address and port 4433), quic_auth_token (a random secret of at least {MIN_TOKEN} characters) and, optionally, tcp_listen in {} (if a managed setup such as agent-infra owns that file, set them there), then rgn server restart; or run rgn pair --setup to do it for you",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "secret-token-0123456789abcdef";

    fn adds() -> Additions {
        Additions { quic_listen: Some("100.64.1.2:4433".into()), quic_auth_token: Some(TOKEN.into()), ..Default::default() }
    }

    #[test]
    fn adds_keys_before_the_first_table_keeping_everything_else() {
        let text = "# my settings\nshell = [\"/bin/zsh\"]  # inline\nhistory_mb = 7\n\n# rules for resuming\n[[resume_rules]]\nprogram = \"x\"\nallow = true\n";
        let out = add(text, &adds(), "direct listener").unwrap();
        assert_eq!(
            out,
            "# my settings\nshell = [\"/bin/zsh\"]  # inline\nhistory_mb = 7\n\n# direct listener\nquic_listen = \"100.64.1.2:4433\"\nquic_auth_token = \"secret-token-0123456789abcdef\"\n\n# rules for resuming\n[[resume_rules]]\nprogram = \"x\"\nallow = true\n"
        );
        let c = Config::parse(&out, Path::new("c")).unwrap();
        assert_eq!(c.quic_listen.as_deref(), Some("100.64.1.2:4433"));
        assert_eq!(c.quic_auth_token.as_deref(), Some(TOKEN));
        assert_eq!(c.history_mb, 7.0);
        assert_eq!(c.resume_rules.len(), 1);
    }

    #[test]
    fn adds_to_an_empty_or_unterminated_file_and_appends_clients() {
        let out = add("", &adds(), "h").unwrap();
        assert_eq!(out, "# h\nquic_listen = \"100.64.1.2:4433\"\nquic_auth_token = \"secret-token-0123456789abcdef\"\n");
        let out = add("notes = false", &adds(), "h").unwrap();
        assert!(out.starts_with("notes = false\n\n# h\nquic_listen"), "{out}");
        let a = Additions { quic_clients: vec![("phone".into(), "ab".repeat(32), true)], ..Default::default() };
        let out = add("notes = false\n", &a, "h").unwrap();
        assert_eq!(out, format!("notes = false\n\n[[quic_clients]]\nname = \"phone\"\ntoken_sha256 = \"{}\"\nread_only = true\n", "ab".repeat(32)));
    }

    #[test]
    fn never_overwrites_and_never_writes_into_a_broken_file() {
        assert!(add("quic_listen = \"127.0.0.1:1\"\n", &adds(), "h").is_none(), "already set");
        assert!(add("this is = = not toml", &adds(), "h").is_none());
        // A table whose header is not at the start of a line still parses the
        // same: the check catches anything the line rule gets wrong.
        let tricky = "a = \"\"\"\n[not a table]\n\"\"\"\n";
        let out = add(tricky, &adds(), "h");
        if let Some(o) = out {
            assert!(Config::parse(&o, Path::new("c")).unwrap().quic_auth_token.is_some());
        }
    }

    #[test]
    fn escapes_values() {
        assert_eq!(basic_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000A\"");
        let a = Additions { quic_auth_token: Some("q\"uo\\te-0123456789".into()), ..Default::default() };
        let out = add("", &a, "h").unwrap();
        assert_eq!(Config::parse(&out, Path::new("c")).unwrap().quic_auth_token.as_deref(), Some("q\"uo\\te-0123456789"));
    }

    #[test]
    fn removes_one_key_only() {
        let text = "shell = [\"sh\"]\nquic_auth_token = \"short\"\n[[quic_clients]]\nname = \"a\"\ntoken_sha256 = \"x\"\n";
        let out = remove_key(text, "quic_auth_token", "left out").unwrap();
        assert_eq!(out, "shell = [\"sh\"]\n# left out\n[[quic_clients]]\nname = \"a\"\ntoken_sha256 = \"x\"\n");
        assert!(!out.contains("short"));
        assert!(remove_key("quic_auth_token = \"\"\"\nshort\"\"\"\n", "quic_auth_token", "x").is_none(), "not one plain line");
        assert!(remove_key("notes = true\n", "quic_auth_token", "x").is_none(), "nothing to remove");
    }

    #[test]
    fn redacted_lines_never_hold_the_token() {
        let lines = adds().redacted_lines("<a random secret>");
        assert_eq!(lines, vec!["quic_listen = \"100.64.1.2:4433\"".to_string(), "quic_auth_token = \"<a random secret>\"".to_string()]);
        assert!(!lines.concat().contains(TOKEN));
    }

    #[test]
    fn listen_addresses_are_ip_literals_with_a_port() {
        assert!(is_listen_addr("100.64.0.1:4433"));
        assert!(is_listen_addr("[fd7a:115c:a1e0::1]:4433"));
        assert!(!is_listen_addr("box.ts.net:4433"));
        assert!(!is_listen_addr("100.64.0.1"));
        assert!(!is_listen_addr("100.64.0.1:0"));
    }

    #[cfg(unix)]
    #[test]
    fn managed_files_are_not_ours() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rgn-managed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("cfg")).unwrap();
        let f = d.join("cfg/config.toml");
        assert_eq!(managed(&f), None, "a missing file in a writable folder");
        assert_eq!(managed(&d.join("new/sub/config.toml")), None, "a folder that will be created");
        std::fs::write(&f, "notes = true\n").unwrap();
        assert_eq!(managed(&f), None);
        std::fs::write(&f, "# Managed by agent-infra: changes are overwritten\nnotes = true\n").unwrap();
        assert!(managed(&f).unwrap().contains("Managed by agent-infra"));
        std::fs::write(&f, "notes = true\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(managed(&f).unwrap().contains("read-only"));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(d.join("real.toml"), "").unwrap();
        std::os::unix::fs::symlink(d.join("real.toml"), d.join("cfg/link.toml")).unwrap();
        assert!(managed(&d.join("cfg/link.toml")).unwrap().contains("symlink"));
        std::os::unix::fs::symlink(d.join("cfg"), d.join("linked")).unwrap();
        assert!(managed(&d.join("linked/config.toml")).unwrap().contains("symlink"));
        // write(): 0600, folder 0700, atomic replace keeps no stale mode.
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        write(&f, "notes = false\n").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        write(&d.join("fresh/config.toml"), "").unwrap();
        assert_eq!(std::fs::metadata(d.join("fresh")).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
