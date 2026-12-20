//! What runs in a terminal as 0.1.27 showed it: a key, a name and a logo, from
//! the old app's own table. `defaults/programs.json` is 0.1.27's
//! `app/defaults/programs.json` byte for byte, and [`of`] is its
//! `app/src/programs.rs` `resolve`, ported: an agent's own report (OSC 7501
//! `app`) first, else the program in front (its argv, through the shells and
//! interpreters that run it). The logos are 0.1.27's `app/defaults/icons`,
//! byte for byte, in `mobile/regina/assets/icons/programs`.
//!
//! The person's own `programs.json` on top of it (0.1.27's `load`) is not read:
//! the Exact app has no programs file yet.

use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

const BUILT_IN: &str = include_str!("../defaults/programs.json");

#[derive(Deserialize, Default)]
struct Table {
    #[serde(default)]
    shells: Vec<String>,
    #[serde(default)]
    interpreters: Vec<String>,
    #[serde(default)]
    programs: BTreeMap<String, Entry>,
    /// Pre-built lowercased name -> canonical key index (preserving exact
    /// non-`agent` key > `match` alias > generic `agent` precedence).
    #[serde(skip)]
    index: HashMap<String, String>,
}

impl Table {
    fn build_index(&mut self) {
        self.index.clear();
        // 1. `match` aliases first (first BTreeMap entry wins, matching `.iter().find()`).
        for (k, e) in &self.programs {
            for alias in &e.also {
                self.index.entry(alias.to_lowercase()).or_insert_with(|| k.clone());
            }
        }
        // 2. Explicit non-`agent` keys win over any `match` alias.
        for k in self.programs.keys() {
            if k != "agent" {
                self.index.insert(k.to_lowercase(), k.clone());
            }
        }
        // 3. Generic `agent` fallback yields to any `match` alias (e.g. Cursor's CLI `agent`).
        if self.programs.contains_key("agent") {
            self.index.entry("agent".to_string()).or_insert_with(|| "agent".to_string());
        }
    }
}

#[derive(Deserialize, Default, Clone)]
struct Entry {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    tint: Option<bool>,
    #[serde(default)]
    tile: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default, rename = "match")]
    also: Vec<String>,
}

/// How a terminal shows.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Program {
    /// The table's key (`claude`, `antigravity`, `shell`, `program`, ...).
    pub key: String,
    /// What it is called: the table's name, or the program's own when nothing listed it.
    pub name: String,
    /// The logo's file (`claude.svg`), in `assets/icons/programs`.
    pub icon: String,
    /// A one-colour glyph drawn in the text colour; else a picture as it is.
    pub tint: bool,
    pub tile: String,
    pub color: String,
    pub shell: bool,
    /// Named by an agent's own report (OSC 7501 `app`).
    pub agent: bool,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let mut t: Table = serde_json::from_str(BUILT_IN).expect("defaults/programs.json");
        t.build_index();
        t
    })
}

/// How a terminal shows: from the agent's own report (`app`), else the program it runs (`argv`).
pub fn of(app: Option<&str>, argv: &[String]) -> Program {
    resolve(table(), app, argv)
}

/// Every logo file the table names (`claude.svg`, ...).
pub fn icon_files() -> Vec<String> {
    let mut v: Vec<String> = table().programs.values().filter_map(|e| e.icon.as_deref()).map(icon_file).collect();
    v.sort();
    v.dedup();
    v
}

/// The agents 0.1.27 ships an entry for: the table's entries up to and including
/// the generic `agent` one (claude ... omp, agent), in its order.
pub fn agent_keys() -> &'static [&'static str] {
    // The table's order is the file's: serde's map sorts, so read the keys from the text.
    static KEYS: OnceLock<Vec<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = Vec::new();
        let programs = BUILT_IN.split("\"programs\"").nth(1).unwrap_or("");
        for line in programs.lines() {
            let line = line.trim_start();
            let Some(rest) = line.strip_prefix('"') else { continue };
            let Some(end) = rest.find('"') else { continue };
            let key = &rest[..end];
            keys.push(key);
            if key == "agent" {
                break;
            }
        }
        keys
    })
    .as_slice()
}

/// Whether the key is one of [`agent_keys`].
pub fn is_agent_key(key: &str) -> bool {
    agent_keys().contains(&key)
}

fn icon_file(icon: &str) -> String {
    icon.strip_prefix("icons/").unwrap_or(icon).to_string()
}

fn base(s: &str) -> &str {
    let s = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let s = s.trim_start_matches('-');
    match s.len().checked_sub(4) {
        Some(i) if s.is_char_boundary(i) && s[i..].eq_ignore_ascii_case(".exe") => &s[..i],
        _ => s,
    }
}

const PS_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];

/// The words of PowerShell's `& 'prog' 'arg 1'` (how 0.1.27 started agents on Windows).
fn powershell_words(line: &str) -> Option<Vec<String>> {
    let mut chars = line.strip_prefix("& ")?.chars().peekable();
    let mut words = Vec::new();
    while let Some(c) = chars.next() {
        if c == ' ' {
            continue;
        }
        if !PS_QUOTES.contains(&c) {
            return None;
        }
        let mut w = String::new();
        while let Some(ch) = chars.next() {
            if PS_QUOTES.contains(&ch) {
                if chars.peek().is_some_and(|n| PS_QUOTES.contains(n)) {
                    w.push(chars.next().unwrap_or(ch));
                    continue;
                }
                break;
            }
            w.push(ch);
        }
        words.push(w);
    }
    Some(words)
}

fn find<'a>(t: &'a Table, name: &str) -> Option<(&'a str, &'a Entry)> {
    // Fast exact-key match (except generic `agent`, which yields to a `match` alias like Cursor's `agent`).
    if name != "agent" {
        if let Some((k, e)) = t.programs.get_key_value(name) {
            return Some((k.as_str(), e));
        }
    }
    let canonical = if name.is_ascii() && !name.bytes().any(|b| b.is_ascii_uppercase()) {
        t.index.get(name)?
    } else {
        t.index.get(&name.to_lowercase())?
    };
    t.programs.get_key_value(canonical).map(|(k, e)| (k.as_str(), e))
}

fn resolve(t: &Table, app: Option<&str>, argv: &[String]) -> Program {
    let none = Entry::default();
    if let Some(app) = app.filter(|a| !a.is_empty()) {
        return match find(t, app) {
            Some((key, e)) => shown(key, e, None, false, true),
            None => shown("agent", t.programs.get("agent").unwrap_or(&none), Some(app), false, true),
        };
    }
    // The old app started commands in the person's shell: `zsh -ic '"$@"; exec "$0" -i' zsh <cmd>...`,
    // or fish's `command $argv[2..]; exec $argv[1] -i`; on macOS both as login shells (`-lic`, `-li`).
    if argv.len() > 4
        && t.shells.iter().any(|s| s == base(&argv[0]))
        && argv[1].starts_with('-')
        && argv[1].ends_with('c')
        && (argv[2].contains("\"$@\"") || matches!(argv[2].as_str(), "command $argv[2..]; exec $argv[1] -i" | "command $argv[2..]; exec $argv[1] -li"))
    {
        return resolve(t, None, &argv[4..]);
    }
    // On Windows: `pwsh -NoExit -Command "& 'codex' ..."`.
    if argv.len() == 4 && t.shells.iter().any(|s| s == base(&argv[0])) && argv[1] == "-NoExit" && argv[2] == "-Command" {
        if let Some(words) = powershell_words(&argv[3]) {
            return resolve(t, None, &words);
        }
    }
    let Some(first) = argv.first().map(|a| base(a)).filter(|a| !a.is_empty()) else {
        return shown("shell", t.programs.get("shell").unwrap_or(&none), None, true, false);
    };
    // `node .../vite.js dev`, `npx vite`, `uv run pytest`: the program they run, when it is known.
    if t.interpreters.iter().any(|i| i == first) {
        for arg in argv[1..].iter().filter(|a| !a.starts_with('-')) {
            let name = base(arg);
            let stem = [".js", ".mjs", ".cjs", ".ts", ".py", ".rb"].iter().find_map(|x| name.strip_suffix(x)).unwrap_or(name);
            if let Some((key, e)) = find(t, stem).filter(|(k, _)| !t.interpreters.iter().any(|i| i == k)) {
                return shown(key, e, None, false, false);
            }
        }
    }
    if let Some((key, e)) = find(t, first) {
        return shown(key, e, None, false, false);
    }
    if t.shells.iter().any(|s| s == first) {
        return shown("shell", t.programs.get("shell").unwrap_or(&none), Some(first), true, false);
    }
    let mut e = t.programs.get("program").cloned().unwrap_or_default();
    e.tile = Some(hash_color(first).into());
    e.color = Some("#ffffff".into());
    shown("program", &e, Some(first), false, false)
}

fn shown(key: &str, e: &Entry, name: Option<&str>, shell: bool, agent: bool) -> Program {
    Program {
        key: key.to_string(),
        name: name.map(str::to_owned).or_else(|| e.name.clone()).unwrap_or_else(|| key.to_owned()),
        icon: e.icon.as_deref().map(icon_file).unwrap_or_default(),
        tint: e.tint.unwrap_or(true),
        tile: e.tile.clone().unwrap_or_default(),
        color: e.color.clone().unwrap_or_default(),
        shell,
        agent,
    }
}

/// A colour for a program nobody listed, the same every time.
fn hash_color(s: &str) -> &'static str {
    const PALETTE: [&str; 8] = ["#6d5bd0", "#2f80ed", "#0f9d8a", "#d9822b", "#c2417d", "#3a7d44", "#8a5a44", "#4e5d94"];
    let h = s.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    PALETTE[(h % PALETTE.len() as u32) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(app: Option<&str>, argv: &[&str]) -> String {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        of(app, &argv).key
    }

    fn powershell_line(cmd: &[&str]) -> String {
        let q = |w: &str| {
            let mut s = String::from("'");
            for ch in w.chars() {
                if PS_QUOTES.contains(&ch) {
                    s.push(ch);
                }
                s.push(ch);
            }
            s + "'"
        };
        format!("& {}", cmd.iter().map(|w| q(w)).collect::<Vec<_>>().join(" "))
    }

    // 0.1.27's `agents_shells_tools_and_what_interpreters_run`, the same cases.
    #[test]
    fn agents_shells_tools_and_what_interpreters_run() {
        assert_eq!(key(Some("claude-code"), &["/bin/zsh"]), "claude");
        assert_eq!(key(Some("grok-build"), &["/bin/zsh"]), "grok");
        assert_eq!(key(Some("deesh"), &["/bin/zsh"]), "deesh");
        assert_eq!(key(None, &["deesh"]), "deesh");
        assert_eq!(key(Some("deepshell"), &["/bin/zsh"]), "deesh");
        assert_eq!(key(Some("dsh-tui"), &["/bin/zsh"]), "deesh");
        assert_eq!(key(None, &["dsh-tui"]), "deesh");
        assert_eq!(key(Some("goose"), &["/bin/zsh"]), "goose");
        assert_eq!(key(None, &["goose"]), "goose");
        assert_eq!(key(None, &["agent"]), "cursor");
        assert_eq!(key(Some("agent"), &[]), "cursor");
        assert_eq!(key(Some("cursor-agent"), &[]), "cursor");
        assert_eq!(key(Some("newagent"), &[]), "agent");
        assert_eq!(key(None, &["/bin/zsh"]), "shell");
        assert_eq!(key(None, &["-zsh"]), "shell");
        assert_eq!(key(None, &["nvim", "x.rs"]), "nvim");
        assert_eq!(key(None, &["vi"]), "vim");
        assert_eq!(key(None, &["node", "/x/node_modules/.bin/vite", "dev"]), "vite");
        assert_eq!(key(None, &["npx", "vitest"]), "vitest");
        assert_eq!(key(None, &["node", "server.js"]), "node");
        assert_eq!(key(None, &["python3", "-m", "http.server", "8799"]), "python");
        assert_eq!(key(None, &["uv", "run", "pytest"]), "pytest");
        assert_eq!(key(None, &["mytool"]), "program");
        assert_eq!(key(None, &["/bin/zsh", "-ic", "\"$@\"; exec \"$0\" -i", "/bin/zsh", "vi", "x"]), "vim");
        assert_eq!(key(None, &["/usr/bin/fish", "-ic", "command $argv[2..]; exec $argv[1] -i", "/usr/bin/fish", "vi", "x"]), "vim");
        assert_eq!(key(None, &["/bin/zsh", "-lic", "\"$@\"; exec \"$0\" -li", "/bin/zsh", "cursor-agent"]), "cursor");
        assert_eq!(
            key(None, &["/opt/homebrew/bin/fish", "-lic", "command $argv[2..]; exec $argv[1] -li", "/opt/homebrew/bin/fish", "cursor-agent"]),
            "cursor"
        );
        let line = powershell_line(&["codex", "fix it"]);
        assert_eq!(key(None, &["pwsh.exe", "-NoExit", "-Command", &line]), "codex");
        assert_eq!(key(None, &[r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoExit", "-Command", &line]), "codex");
        assert_eq!(key(None, &[r"C:\Program Files\PowerShell\7\pwsh.exe"]), "shell");
        assert_eq!(key(None, &[r"C:\Windows\powershell.exe"]), "shell");
    }

    #[test]
    fn the_agents_the_old_sidebar_drew_have_their_own_logo_and_drawing() {
        // antigravity (agy), opencode and prime-agent by their process or their report;
        // claude and antigravity are pictures, opencode and gemini one-colour glyphs.
        let agy = of(None, &["agy".into()]);
        assert_eq!((agy.key.as_str(), agy.icon.as_str(), agy.tint, agy.name.as_str()), ("antigravity", "antigravity.svg", false, "Antigravity"));
        assert_eq!(of(Some("agy"), &[]).key, "antigravity");
        let oc = of(None, &["/usr/local/bin/opencode".into()]);
        assert_eq!((oc.key.as_str(), oc.icon.as_str(), oc.tint), ("opencode", "opencode.svg", true));
        assert_eq!(of(Some("prime-agent"), &[]).icon, "prime-agent.svg");
        let g = of(None, &["gemini".into()]);
        assert_eq!((g.icon.as_str(), g.tint, g.tile.as_str()), ("gemini.svg", true, "#8e75b2"));
        let c = of(Some("claude-code"), &[]);
        assert!(c.agent && !c.tint && c.icon == "claude.svg");
        // A report nobody listed is the generic agent glyph under the agent's own name.
        let other = of(Some("my-bot"), &[]);
        assert_eq!((other.key.as_str(), other.icon.as_str(), other.name.as_str(), other.agent), ("agent", "agent.svg", "my-bot", true));
        // A program nobody listed: the program glyph, a stable tile.
        let p = of(None, &["mytool".into()]);
        assert_eq!((p.icon.as_str(), p.tile.as_str()), ("program.svg", of(None, &["mytool".into()]).tile.as_str()));
    }

    #[test]
    fn the_agent_block_is_the_tables_first_entries_through_agent() {
        let keys = agent_keys();
        assert_eq!(keys.first(), Some(&"claude"));
        assert_eq!(keys.last(), Some(&"agent"));
        for k in ["codex", "opencode", "cursor", "antigravity", "prime-agent", "gemini", "kimi", "omp"] {
            assert!(is_agent_key(k), "{k}");
        }
        for k in ["shell", "program", "nvim", "git"] {
            assert!(!is_agent_key(k), "{k}");
        }
    }

    #[test]
    fn every_entry_has_its_icon_shipped() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../regina/assets/icons/programs");
        for f in icon_files() {
            assert!(dir.join(&f).is_file(), "{f} not in {}", dir.display());
        }
    }

    #[test]
    fn lookup_index_preserves_case_insensitivity_and_precedence() {
        // Case-insensitive exact keys and aliases.
        assert_eq!(key(Some("CLAUDE"), &[]), "claude");
        assert_eq!(key(Some("Claude-Code"), &[]), "claude");
        assert_eq!(key(None, &["NVIM"]), "nvim");
        assert_eq!(key(None, &["VI"]), "vim");
        // Generic `agent` yields to Cursor's `match: ["agent", ...]` alias regardless of case.
        assert_eq!(key(Some("AGENT"), &[]), "cursor");
        assert_eq!(key(None, &["Agent"]), "cursor");
        // Exact non-`agent` key wins over an alias of the same name.
        let mut custom = Table::default();
        custom.programs.insert(
            "alpha".into(),
            Entry { name: Some("Alpha".into()), also: vec!["beta".into()], ..Default::default() },
        );
        custom.programs.insert(
            "beta".into(),
            Entry { name: Some("Beta".into()), also: vec!["gamma".into()], ..Default::default() },
        );
        custom.programs.insert("agent".into(), Entry { name: Some("Generic".into()), ..Default::default() });
        custom.build_index();
        assert_eq!(find(&custom, "beta").map(|(k, _)| k), Some("beta"));
        assert_eq!(find(&custom, "BETA").map(|(k, _)| k), Some("beta"));
        assert_eq!(find(&custom, "GAMMA").map(|(k, _)| k), Some("beta"));
        assert_eq!(find(&custom, "agent").map(|(k, _)| k), Some("agent"));
    }

    #[test]
    fn deepshell_matches_deesh_deepshell_and_legacy_dsh_tui() {
        assert!(is_agent_key("deesh"));
        let by_osc = of(Some("deesh"), &["/bin/zsh".into()]);
        assert_eq!(
            (by_osc.key.as_str(), by_osc.name.as_str(), by_osc.icon.as_str(), by_osc.agent),
            ("deesh", "DeepShell", "dsh-tui.svg", true)
        );
        let by_argv = of(None, &["/usr/local/bin/deesh".into()]);
        assert_eq!(
            (by_argv.key.as_str(), by_argv.name.as_str(), by_argv.icon.as_str(), by_argv.agent),
            ("deesh", "DeepShell", "dsh-tui.svg", false)
        );
        let by_name = of(Some("DeepShell"), &[]);
        assert_eq!((by_name.key.as_str(), by_name.name.as_str()), ("deesh", "DeepShell"));
        let legacy_osc = of(Some("dsh-tui"), &["/bin/zsh".into()]);
        assert_eq!(
            (legacy_osc.key.as_str(), legacy_osc.name.as_str(), legacy_osc.icon.as_str(), legacy_osc.agent),
            ("deesh", "DeepShell", "dsh-tui.svg", true)
        );
        let legacy_argv = of(None, &["dsh-tui".into()]);
        assert_eq!(
            (legacy_argv.key.as_str(), legacy_argv.name.as_str(), legacy_argv.icon.as_str()),
            ("deesh", "DeepShell", "dsh-tui.svg")
        );
    }
}
