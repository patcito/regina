//! agent.theme (COMPAT A6, docs/agent-theme.md): lets the coding agents of this machine follow the light or
//! dark theme the apps draw their terminals in.
//!
//! The terminal already tells programs its colours (OSC 10/11 answers and mode 2031 reports from the
//! viewer's FACTS, T7). Some agents only listen when their own setting says so, and some only read a
//! theme from their configuration file. This module changes exactly one theme key per agent, in the
//! user's own configuration of an agent that is installed here, and remembers what it was so turning the
//! feature off puts it back:
//!
//! | agent | file | key | what Regina writes |
//! |---|---|---|---|
//! | Claude Code | `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json` | `theme` | `auto` (follows the terminal live); a colour-blind or ANSI variant is switched between its light and dark form |
//! | Codex | `$CODEX_HOME/config.toml`, else `~/.codex/config.toml` | `[tui] theme` | nothing: with it unset Codex picks its theme from the terminal's background at start |
//! | opencode | `$XDG_CONFIG_HOME/opencode/cli.json`, else `~/.config/opencode/cli.json` | `theme.mode` | `system` when it was `dark` or `light` (follows the terminal live) |
//! | Antigravity (agy) | `~/.gemini/antigravity-cli/settings.json` | `colorScheme` | `adaptive` (follows the terminal when it gets focus) |
//! | Grok | `$GROK_HOME/config.toml`, else `~/.grok/config.toml` | `theme` (and `[ui] theme`) | the light or dark theme (`auto_light_theme` / `auto_dark_theme`, else `grokday` / `groknight`), read when Grok starts |
//!
//! A value Regina does not know (a custom theme) is the user's choice and is left alone, and so is a value
//! the user changed after Regina wrote it. Files are only written when they are regular files that belong
//! to this user, inside the home folder (or a folder the environment names for the agent) with every link
//! resolved; a write goes to a temporary file in the same folder, keeps the file's mode and is renamed
//! over it only when the file still holds what was read.

pub mod edit;

#[cfg(test)]
mod tests;

use edit::Json;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The largest configuration file read (Claude Code's grows with its history of projects).
const MAX_FILE: u64 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Light,
    Dark,
}

impl Scheme {
    pub fn parse(s: &str) -> Option<Scheme> {
        match s {
            "light" => Some(Scheme::Light),
            "dark" => Some(Scheme::Dark),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Scheme::Light => "light",
            Scheme::Dark => "dark",
        }
    }
}

/// What a call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Scheme(Scheme),
    /// Put back every value Regina wrote that is still as Regina left it.
    Restore,
}

/// Where the agents keep their configuration on this machine.
#[derive(Debug, Clone)]
pub struct Env {
    pub home: PathBuf,
    pub xdg_config: Option<PathBuf>,
    pub claude_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub grok_home: Option<PathBuf>,
}

impl Env {
    /// This core's environment.
    pub fn from_process() -> Env {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Env {
            home: crate::paths::home(),
            xdg_config: var("XDG_CONFIG_HOME"),
            claude_dir: var("CLAUDE_CONFIG_DIR"),
            codex_home: var("CODEX_HOME"),
            grok_home: var("GROK_HOME"),
        }
    }

    fn config_home(&self) -> PathBuf {
        self.xdg_config.clone().unwrap_or_else(|| self.home.join(".config"))
    }
}

/// What happened to one agent.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Outcome {
    pub agent: &'static str,
    /// The configuration file looked at (null: the agent is not installed here).
    pub file: Option<String>,
    /// `set` (written now), `already` (Regina's value is in place), `follows` (the agent follows the
    /// terminal with no change), `kept` (the user's own choice, left alone), `restored`, `unchanged`
    /// (nothing to restore), `absent` (not installed) or `error`.
    pub status: &'static str,
    /// The value in the file now (null: not set).
    pub value: Option<String>,
    /// Running sessions switch too (else only sessions started from now on).
    pub live: bool,
    pub note: String,
}

/// What Regina wrote to one agent's file, so it can be put back.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Kept {
    file: String,
    /// The value before Regina's first write (null: the key was not there).
    previous: Option<String>,
    /// What Regina wrote last.
    wrote: String,
    /// Regina created the file.
    #[serde(default)]
    created: bool,
    /// The user changed the value after Regina wrote it: never touched again until the feature is
    /// turned off and on.
    #[serde(default)]
    left_alone: bool,
}

type State = BTreeMap<String, Kept>;

/// One call at a time: two apps switching at once must not interleave edits of one file.
static LOCK: Mutex<()> = Mutex::new(());

/// Applies `want` to every agent and returns what happened, in a fixed order. `state` is the file that
/// remembers what was written (the core's state folder).
pub fn apply(env: &Env, want: Want, state: &Path) -> Vec<Outcome> {
    let _one = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut kept: State = match std::fs::read(state) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
            // A damaged file still holds the values to put back: kept aside for the user, never overwritten.
            let mut bad = state.as_os_str().to_owned();
            bad.push(".bad");
            let _ = std::fs::rename(state, &bad);
            crate::log(&format!("agent.theme: {} cannot be read: moved to {}", state.display(), Path::new(&bad).display()));
            State::new()
        }),
        Err(_) => State::new(),
    };
    let before = kept.clone();
    let out = vec![
        claude(env, want, &mut kept),
        codex(env),
        opencode(env, want, &mut kept),
        agy(env, want, &mut kept),
        grok(env, want, &mut kept),
    ];
    if kept != before {
        let bytes = serde_json::to_vec_pretty(&kept).unwrap_or_default();
        if let Err(e) = crate::store::write_atomic(state, &bytes) {
            crate::log(&format!("agent.theme: cannot save {}: {e}", state.display()));
        }
    }
    out
}

// ------------------------------------------------------------------ the agents

/// What an agent's rule says for the value it has now.
enum Rule {
    /// Write this value.
    Write(String),
    /// The agent follows the terminal as it is.
    Follows,
    /// A value Regina does not know: the user's choice.
    Custom,
}

fn outcome(agent: &'static str, file: Option<&Path>, status: &'static str, value: Option<String>, live: bool, note: impl Into<String>) -> Outcome {
    Outcome { agent, file: file.map(|f| f.to_string_lossy().into_owned()), status, value, live, note: note.into() }
}

/// The file format of an agent's configuration.
#[derive(Clone, Copy)]
enum Format {
    Json,
    Jsonc,
    Toml,
}

struct Agent<'a> {
    name: &'static str,
    /// The agent's own folder: no folder, not installed.
    dir: PathBuf,
    file: PathBuf,
    format: Format,
    /// The key (JSON path; TOML: `theme`).
    path: &'a [&'a str],
    /// The file may be created (in the agent's folder) when it is missing.
    create: bool,
}

fn read_value(a: &Agent, text: &str) -> Result<Option<String>, String> {
    match a.format {
        Format::Json | Format::Jsonc => Json::new(text, matches!(a.format, Format::Jsonc)).string_at(a.path),
        Format::Toml => {
            let doc: toml::Table = toml::from_str(text).map_err(|_| "not valid TOML".to_string())?;
            let (top, ui) = edit::toml_themes(&doc);
            Ok(ui.or(top))
        }
    }
}

fn set_value(a: &Agent, text: &str, v: &str) -> Option<String> {
    match a.format {
        Format::Json => edit::json_set(text, false, a.path, v).filter(|t| serde_json::from_str::<serde_json::Value>(t).is_ok()),
        Format::Jsonc => edit::json_set(text, true, a.path, v),
        Format::Toml => edit::toml_set(text, v),
    }
}

fn remove_value(a: &Agent, text: &str) -> Option<String> {
    match a.format {
        Format::Json => edit::json_remove(text, false, a.path).filter(|t| serde_json::from_str::<serde_json::Value>(t).is_ok()),
        Format::Jsonc => edit::json_remove(text, true, a.path),
        Format::Toml => edit::toml_remove_top(text),
    }
}

fn new_file(a: &Agent, v: &str) -> String {
    match a.format {
        Format::Json | Format::Jsonc => format!("{{\n  {}: {}\n}}\n", serde_json::json!(a.path[0]), serde_json::json!(v)),
        Format::Toml => format!("theme = {}\n", serde_json::json!(v)),
    }
}

/// The common steps: read, decide with `rule`, write or restore, remember.
fn run(env: &Env, a: Agent, want: Want, kept: &mut State, live: bool, rule: impl Fn(Option<&str>, Scheme) -> Rule) -> Outcome {
    let name = a.name;
    if !a.dir.is_dir() {
        kept.remove(name);
        return outcome(name, None, "absent", None, false, "not installed here");
    }
    let file = a.file.as_path();
    let target = match writable_target(env, file) {
        Ok(t) => t,
        Err(e) => return outcome(name, Some(file), "kept", None, live, e),
    };
    let text = match target.as_deref().map(read_small) {
        Some(Ok(t)) => Some(t),
        Some(Err(e)) => return outcome(name, Some(file), "error", None, live, e),
        None => None,
    };
    let now = match text.as_deref().map(|t| read_value(&a, t)) {
        Some(Ok(v)) => v,
        Some(Err(e)) => return outcome(name, Some(file), "error", None, live, format!("cannot read it: {e}")),
        None => None,
    };
    // A record for another file (the folder moved) is not ours to act on.
    if kept.get(name).is_some_and(|k| k.file != file.to_string_lossy()) {
        kept.remove(name);
    }
    match want {
        Want::Restore => {
            let Some(k) = kept.remove(name) else {
                return outcome(name, Some(file), "unchanged", now, live, "nothing to restore");
            };
            if k.left_alone || now.as_deref() != Some(k.wrote.as_str()) {
                return outcome(name, Some(file), "kept", now, live, "changed since Regina wrote it: left as it is");
            }
            let (Some(target), Some(text)) = (target, text) else {
                return outcome(name, Some(file), "unchanged", None, live, "the file is gone");
            };
            // A restore that fails keeps the record: the next restore tries again.
            if k.created && text == new_file(&a, &k.wrote) {
                return match std::fs::remove_file(&target) {
                    Ok(()) => outcome(name, Some(file), "restored", None, live, "removed the file Regina made"),
                    Err(e) => {
                        kept.insert(name.to_string(), k);
                        outcome(name, Some(file), "error", now, live, e.to_string())
                    }
                };
            }
            let edited = match &k.previous {
                Some(p) => set_value(&a, &text, p),
                None => remove_value(&a, &text),
            };
            match edited.map(|t| write_keeping_mode(&target, Some(&text), &t)) {
                Some(Ok(())) => outcome(name, Some(file), "restored", k.previous, live, ""),
                Some(Err(e)) => {
                    kept.insert(name.to_string(), k);
                    outcome(name, Some(file), "error", now, live, e)
                }
                None => {
                    kept.insert(name.to_string(), k);
                    outcome(name, Some(file), "error", now, live, "could not put the previous value back")
                }
            }
        }
        Want::Scheme(s) => {
            if let Some(k) = kept.get_mut(name) {
                if k.left_alone {
                    return outcome(name, Some(file), "kept", now, live, "you changed it after Regina did: left as it is");
                }
                if now.as_deref() != Some(k.wrote.as_str()) {
                    k.left_alone = true;
                    return outcome(name, Some(file), "kept", now, live, "you changed it after Regina did: left as it is");
                }
            }
            let v = match rule(now.as_deref(), s) {
                Rule::Follows => return outcome(name, Some(file), "follows", now, live, "follows the terminal already"),
                Rule::Custom => return outcome(name, Some(file), "kept", now, live, "a theme of your own: left as it is"),
                Rule::Write(v) => v,
            };
            if now.as_deref() == Some(v.as_str()) {
                return outcome(name, Some(file), "already", now, live, "");
            }
            let (target, created, edited) = match (target, text.as_deref()) {
                (Some(t), Some(text)) => (t, false, set_value(&a, text, &v)),
                _ if a.create => match (own_folder(env, &a.dir), file.file_name()) {
                    (Ok(d), Some(n)) => (d.join(n), true, Some(new_file(&a, &v))),
                    (Err(e), _) => return outcome(name, Some(file), "kept", None, live, e),
                    (_, None) => return outcome(name, Some(file), "error", None, live, "no file name"),
                },
                _ => return outcome(name, Some(file), "unchanged", None, live, "no configuration file yet: nothing changed"),
            };
            let Some(edited) = edited else {
                return outcome(name, Some(file), "error", now, live, "could not change it without changing anything else");
            };
            if let Err(e) = write_keeping_mode(&target, if created { None } else { text.as_deref() }, &edited) {
                return outcome(name, Some(file), "error", now, live, e);
            }
            let k = kept.entry(name.to_string()).or_insert_with(|| Kept {
                file: file.to_string_lossy().into_owned(),
                previous: now.clone(),
                wrote: String::new(),
                created,
                left_alone: false,
            });
            k.wrote = v.clone();
            outcome(name, Some(file), "set", Some(v), live, "")
        }
    }
}

fn claude(env: &Env, want: Want, kept: &mut State) -> Outcome {
    let (dir, file) = match &env.claude_dir {
        Some(d) => (d.clone(), d.join(".claude.json")),
        None => (env.home.join(".claude"), env.home.join(".claude.json")),
    };
    // Claude Code's "auto" re-reads the terminal's background on every mode 2031 report: live. Its
    // colour-blind and ANSI themes have no auto form: they are switched in the file (new sessions).
    let now = peek(&file).and_then(|t| Json::new(&t, false).string_at(&["theme"]).ok().flatten());
    let variant = now.as_deref().is_some_and(|v| v.ends_with("-daltonized") || v.ends_with("-ansi"));
    let a = Agent { name: "claude", dir, file, format: Format::Json, path: &["theme"], create: false };
    run(env, a, want, kept, !variant, |now, s| match now {
        None | Some("dark") | Some("light") | Some("auto") => Rule::Write("auto".into()),
        Some(v) => match v.split_once('-') {
            Some(("dark" | "light", kind @ ("daltonized" | "ansi"))) => Rule::Write(format!("{}-{kind}", s.name())),
            _ => Rule::Custom,
        },
    })
}

fn codex(env: &Env) -> Outcome {
    let dir = env.codex_home.clone().unwrap_or_else(|| env.home.join(".codex"));
    if !dir.is_dir() {
        return outcome("codex", None, "absent", None, false, "not installed here");
    }
    let file = dir.join("config.toml");
    let pinned = peek(&file)
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
        .and_then(|d| d.get("tui").and_then(|t| t.get("theme")).and_then(|v| v.as_str()).map(String::from));
    match pinned {
        // Codex reads the terminal's background (OSC 11) when it starts and picks catppuccin-latte or
        // -mocha; it never asks again, so a running session keeps its colours.
        None => outcome("codex", Some(&file), "follows", None, false, "picks light or dark from the terminal when it starts"),
        Some(v) => outcome("codex", Some(&file), "kept", Some(v), false, "[tui] theme is set: Codex uses it in every terminal"),
    }
}

fn opencode(env: &Env, want: Want, kept: &mut State) -> Outcome {
    let dir = env.config_home().join("opencode");
    let file = dir.join("cli.json");
    let a = Agent { name: "opencode", dir, file, format: Format::Jsonc, path: &["theme", "mode"], create: false };
    // theme.mode "system" (the default) follows the terminal: opencode asks for its colours again on
    // every mode 2031 report.
    run(env, a, want, kept, true, |now, _| match now {
        None | Some("system") => Rule::Follows,
        Some("dark") | Some("light") => Rule::Write("system".into()),
        Some(_) => Rule::Custom,
    })
}

fn agy(env: &Env, want: Want, kept: &mut State) -> Outcome {
    let dir = env.home.join(".gemini").join("antigravity-cli");
    let file = dir.join("settings.json");
    let a = Agent { name: "agy", dir, file, format: Format::Json, path: &["colorScheme"], create: true };
    // colorScheme "adaptive" asks for the terminal's background again whenever its window gets focus.
    run(env, a, want, kept, true, |now, _| match now {
        Some("adaptive") => Rule::Follows,
        None | Some("default") | Some("dark") | Some("light") => Rule::Write("adaptive".into()),
        Some(_) => Rule::Custom,
    })
}

fn grok(env: &Env, want: Want, kept: &mut State) -> Outcome {
    let dir = env.grok_home.clone().unwrap_or_else(|| env.home.join(".grok"));
    let file = dir.join("config.toml");
    // Grok's own light and dark pick (theme = auto follows the desktop, not the terminal, on a machine
    // with a desktop): auto_light_theme / auto_dark_theme, top level or in [ui].
    let doc = peek(&file).and_then(|t| toml::from_str::<toml::Table>(&t).ok()).unwrap_or_default();
    let pick = |k: &str| {
        doc.get("ui").and_then(|u| u.get(k)).or_else(|| doc.get(k)).and_then(|v| v.as_str()).map(String::from)
    };
    let light = pick("auto_light_theme").unwrap_or_else(|| "grokday".into());
    let dark = pick("auto_dark_theme").unwrap_or_else(|| "groknight".into());
    let a = Agent { name: "grok", dir, file, format: Format::Toml, path: &["theme"], create: true };
    run(env, a, want, kept, false, |now, s| {
        let known = |v: &str| {
            matches!(v, "auto" | "system" | "grokday" | "grok-day" | "day" | "light" | "groknight" | "grok-night" | "dark")
                || v == light
                || v == dark
        };
        match now {
            Some(v) if !known(v) => Rule::Custom,
            _ => Rule::Write(if s == Scheme::Light { light.clone() } else { dark.clone() }),
        }
    })
}

// ------------------------------------------------------------------ files

/// The folders a configuration file may be in, links resolved: the home folder and the folders the
/// core's environment names for the agents (`XDG_CONFIG_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
/// `GROK_HOME`). A file or a folder that is a link to somewhere else is not written through.
fn allowed_roots(env: &Env) -> Vec<PathBuf> {
    [Some(&env.home), env.xdg_config.as_ref(), env.claude_dir.as_ref(), env.codex_home.as_ref(), env.grok_home.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
}

/// The file to read and write for `file`: itself, or what it resolves to (its own link or a linked
/// folder on its path) when that is still inside [`allowed_roots`]. Ok(None): no file. Err: not the
/// user's to change.
fn writable_target(env: &Env, file: &Path) -> Result<Option<PathBuf>, String> {
    match std::fs::symlink_metadata(file) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let target = std::fs::canonicalize(file).map_err(|_| "a link to nothing: left as it is".to_string())?;
    if !allowed_roots(env).iter().any(|r| target.starts_with(r)) {
        return Err("a link out of the home folder: left as it is".into());
    }
    let m = std::fs::metadata(&target).map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("not a regular file: left as it is".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if m.uid() != unsafe { libc::geteuid() } {
            return Err("belongs to another user: left as it is".into());
        }
    }
    Ok(Some(target))
}

/// A folder a new file may be made in: the user's own, inside [`allowed_roots`] (links resolved).
fn own_folder(env: &Env, dir: &Path) -> Result<PathBuf, String> {
    let d = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    if !allowed_roots(env).iter().any(|r| d.starts_with(r)) {
        return Err("the folder is outside the home folder: nothing made".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if std::fs::metadata(&d).map_err(|e| e.to_string())?.uid() != unsafe { libc::geteuid() } {
            return Err("the folder belongs to another user: nothing made".into());
        }
    }
    Ok(d)
}

/// A regular file of at most [`MAX_FILE`] bytes, read; anything else (a FIFO, a device, a huge file)
/// is not opened at all, so a call never blocks on it or reads without end.
fn read_small(path: &Path) -> Result<String, String> {
    let m = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("not a regular file: left as it is".into());
    }
    if m.len() > MAX_FILE {
        return Err("larger than 16 MiB: left as it is".into());
    }
    let mut b = Vec::new();
    use std::io::Read;
    std::fs::File::open(path).and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut b)).map_err(|e| format!("cannot read it: {e}"))?;
    if b.len() as u64 > MAX_FILE {
        return Err("larger than 16 MiB: left as it is".into());
    }
    String::from_utf8(b).map_err(|_| "cannot read it: not UTF-8".into())
}

/// [`read_small`] for a look before deciding: None when it cannot be read.
fn peek(path: &Path) -> Option<String> {
    read_small(path).ok()
}

/// Writes `text` to a temporary file beside `path` with the file's mode (0600 for a new file), then renames
/// it over `path`, but only when `path` still holds `was` (None: there is no file yet). An agent that
/// rewrote its configuration meanwhile wins: nothing is written and the next call starts again from its
/// file.
fn write_keeping_mode(path: &Path, was: Option<&str>, text: &str) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().ok_or("no folder")?;
    let name = path.file_name().ok_or("no name")?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.regina-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o600);
        o.mode(mode).custom_flags(libc::O_NOFOLLOW);
    }
    let changed = || -> bool {
        match was {
            Some(w) => read_small(path).ok().as_deref() != Some(w),
            None => std::fs::symlink_metadata(path).is_ok(),
        }
    };
    let r = (|| {
        let mut f = o.open(&tmp)?;
        #[cfg(unix)]
        if let Ok(m) = std::fs::metadata(path) {
            use std::os::unix::fs::PermissionsExt;
            // The umask may have narrowed create's mode.
            f.set_permissions(std::fs::Permissions::from_mode(m.permissions().mode() & 0o7777))?;
        }
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        // The window for an agent's own write is now this check to the rename, not the whole call.
        if changed() {
            return Err(std::io::Error::other("it changed while Regina was editing it: left as it is"));
        }
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r.map_err(|e| format!("cannot write it: {e}"))
}
