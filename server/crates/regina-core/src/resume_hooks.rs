//! Automatic, on-by-default installation and maintenance of agent resume hooks
//! for Claude Code and Codex.
//!
//! Runs idempotently on install/update (`regina-core __install-hooks`) and on
//! every `regina-core serve` startup so agents installed after Regina are also
//! covered. Explicit opt-out only: set `REGINA_NO_AUTO_HOOKS=1` or
//! `auto_resume_hooks = false` in `~/.config/regina-core/config.toml`.
//!
//! Every existing user file touched (`settings.json`, `hooks.json`,
//! `config.toml`) is backed up first as `<file>.bak-agent-resume-<stamp>` and
//! all unrelated settings, comments, and hooks are preserved.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Digest;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The hook script shipped with Regina, embedded so every install and core
/// binary can deploy or update it without external files or `jq`.
pub const HOOK_SCRIPT: &str = include_str!("../../../../scripts/agent-resume/agent-resume-hook");

const HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit"];
const TRUST_STATE_FILE: &str = "resume-hooks.json";

/// Environment inputs for hook installation (injectable for unit tests).
#[derive(Debug, Clone)]
pub struct Env {
    pub home: PathBuf,
    pub xdg_data_home: Option<PathBuf>,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub agent_resume_dest: Option<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    pub no_auto_hooks: bool,
}

impl Env {
    pub fn from_process() -> Self {
        let var_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let path_dirs = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        Self {
            home: crate::paths::home(),
            xdg_data_home: var_path("XDG_DATA_HOME"),
            claude_config_dir: var_path("CLAUDE_CONFIG_DIR"),
            codex_home: var_path("CODEX_HOME"),
            agent_resume_dest: var_path("AGENT_RESUME_DEST"),
            path_dirs,
            no_auto_hooks: env_opt_out(),
        }
    }

    pub fn hook_dest(&self) -> PathBuf {
        if let Some(d) = &self.agent_resume_dest {
            return d.clone();
        }
        let data = self
            .xdg_data_home
            .clone()
            .unwrap_or_else(|| self.home.join(".local").join("share"));
        data.join("regina").join("agent-resume-hook")
    }

    pub fn claude_dir(&self) -> PathBuf {
        self.claude_config_dir
            .clone()
            .unwrap_or_else(|| self.home.join(".claude"))
    }

    pub fn codex_home(&self) -> PathBuf {
        self.codex_home
            .clone()
            .unwrap_or_else(|| self.home.join(".codex"))
    }

    fn has_binary(&self, name: &str) -> bool {
        let candidates: Vec<String> = if cfg!(windows) {
            vec![format!("{name}.exe"), format!("{name}.cmd"), format!("{name}.bat"), name.to_string()]
        } else {
            vec![name.to_string()]
        };
        self.path_dirs.iter().any(|dir| {
            candidates.iter().any(|c| {
                let p = dir.join(c);
                p.is_file()
            })
        })
    }

    fn claude_present(&self) -> bool {
        self.claude_dir().exists() || self.has_binary("claude")
    }

    fn codex_present(&self) -> bool {
        self.codex_home().exists() || self.has_binary("codex")
    }
}

/// True when `REGINA_NO_AUTO_HOOKS` explicitly opts out (`1`, `true`, `yes`, `on`).
pub fn env_opt_out() -> bool {
    std::env::var("REGINA_NO_AUTO_HOOKS")
        .ok()
        .is_some_and(|v| is_truthy(&v))
}

fn is_truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// Per-agent hook installation outcome.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentHookStatus {
    /// `installed`, `already`, `absent`, `disabled`, or `error`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features_hooks_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass_hook_trust: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_needed: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Summary of resume hooks exposed via `server.status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResumeHooksStatus {
    pub auto_enabled: bool,
    pub codex_trust_needed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codex_trust_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_digest: Option<String>,
    pub claude: AgentHookStatus,
    pub codex: AgentHookStatus,
}

impl ResumeHooksStatus {
    pub fn api(&self) -> Value {
        json!({
            "auto_enabled": self.auto_enabled,
            "codex_trust_needed": self.codex_trust_needed,
            "codex_trust_message": self.codex_trust_message,
            "hook_path": self.hook_path,
            "agents": {
                "claude": self.claude,
                "codex": self.codex,
            }
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TrustState {
    #[serde(default)]
    trusted_codex_digest: Option<String>,
}

fn load_trust_state(state_dir: Option<&Path>) -> TrustState {
    let Some(dir) = state_dir else { return TrustState::default() };
    let path = dir.join(TRUST_STATE_FILE);
    std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_trust_state(state_dir: &Path, state: &TrustState) {
    let path = state_dir.join(TRUST_STATE_FILE);
    if let Ok(bytes) = serde_json::to_vec(state) {
        let _ = crate::store::write_atomic(&path, &bytes);
    }
}

/// Marks the current Codex hook digest as trusted once a real Codex OSC 7577
/// report has been verified by the core.
pub fn mark_codex_trusted(state_dir: &Path, status: &mut ResumeHooksStatus) -> bool {
    if !status.codex_trust_needed {
        return false;
    }
    let Some(digest) = status.codex_digest.clone() else {
        return false;
    };
    save_trust_state(state_dir, &TrustState { trusted_codex_digest: Some(digest) });
    status.codex_trust_needed = false;
    status.codex_trust_message.clear();
    status.codex.trust_needed = Some(false);
    true
}

/// Idempotently installs or updates Claude Code and Codex resume hooks unless
/// explicitly opted out via `REGINA_NO_AUTO_HOOKS=1` or `config_enabled == false`.
pub fn ensure_installed(env: &Env, config_enabled: bool, state_dir: Option<&Path>) -> ResumeHooksStatus {
    let auto_enabled = config_enabled && !env.no_auto_hooks;
    if !auto_enabled {
        return ResumeHooksStatus {
            auto_enabled: false,
            codex_trust_needed: false,
            codex_trust_message: String::new(),
            hook_path: None,
            codex_digest: None,
            claude: AgentHookStatus {
                status: "disabled".into(),
                note: "auto resume hooks opted out".into(),
                ..Default::default()
            },
            codex: AgentHookStatus {
                status: "disabled".into(),
                note: "auto resume hooks opted out".into(),
                ..Default::default()
            },
        };
    }

    let claude_present = env.claude_present();
    let codex_present = env.codex_present();
    let dest = env.hook_dest();
    let dest_str = dest.to_string_lossy().into_owned();

    if dest_str.contains('\'') {
        let err = format!("hook install path cannot contain a single quote: {dest_str}");
        return ResumeHooksStatus {
            auto_enabled: true,
            codex_trust_needed: false,
            codex_trust_message: String::new(),
            hook_path: Some(dest_str),
            codex_digest: None,
            claude: AgentHookStatus { status: "error".into(), note: err.clone(), ..Default::default() },
            codex: AgentHookStatus { status: "error".into(), note: err, ..Default::default() },
        };
    }

    if (claude_present || codex_present)
        && let Err(e) = write_hook_script(&dest)
    {
        return ResumeHooksStatus {
            auto_enabled: true,
            codex_trust_needed: false,
            codex_trust_message: String::new(),
            hook_path: Some(dest_str),
            codex_digest: None,
            claude: AgentHookStatus { status: "error".into(), note: e.clone(), ..Default::default() },
            codex: AgentHookStatus { status: "error".into(), note: e, ..Default::default() },
        };
    }

    let stamp = backup_stamp();

    let claude = if claude_present {
        let file = env.claude_dir().join("settings.json");
        let cmd = format!("'{dest_str}' claude");
        install_json_hook(&file, &cmd, &stamp)
    } else {
        AgentHookStatus {
            status: "absent".into(),
            ..Default::default()
        }
    };

    let mut codex = if codex_present {
        let codex_home = env.codex_home();
        let hooks_file = codex_home.join("hooks.json");
        let config_file = codex_home.join("config.toml");
        let cmd = format!("'{dest_str}' codex");
        let mut st = install_json_hook(&hooks_file, &cmd, &stamp);
        if st.status != "error" {
            match ensure_codex_features_hooks(&config_file, &stamp) {
                Ok(cfg_res) => {
                    st.features_hooks_enabled = Some(true);
                    st.bypass_hook_trust = Some(cfg_res.bypass_hook_trust);
                    if cfg_res.modified && st.status == "already" {
                        st.status = "installed".into();
                    }
                    if st.backup.is_none() {
                        st.backup = cfg_res.backup;
                    }
                }
                Err(e) => {
                    st.status = "error".into();
                    st.features_hooks_enabled = Some(false);
                    st.note = e;
                }
            }
        }
        st
    } else {
        AgentHookStatus {
            status: "absent".into(),
            ..Default::default()
        }
    };

    let codex_active = matches!(codex.status.as_str(), "installed" | "already");
    let codex_digest = codex_active.then(|| {
        let cmd = format!("'{dest_str}' codex");
        let mut h = sha2::Sha256::new();
        h.update(cmd.as_bytes());
        h.update(b"\n");
        h.update(HOOK_SCRIPT.as_bytes());
        regina_proto::direct::hex(&h.finalize())
    });

    let trust_state = load_trust_state(state_dir);
    let bypass = codex.bypass_hook_trust.unwrap_or(false);
    let codex_trust_needed = codex_active
        && !bypass
        && trust_state.trusted_codex_digest.as_deref() != codex_digest.as_deref();

    if codex_active {
        codex.trust_needed = Some(codex_trust_needed);
    }
    let codex_trust_message = if codex_trust_needed {
        "Codex resume hook is installed. Open Codex and run /hooks to trust it so lost Codex sessions can resume.".into()
    } else {
        String::new()
    };

    ResumeHooksStatus {
        auto_enabled: true,
        codex_trust_needed,
        codex_trust_message,
        hook_path: (claude_present || codex_present).then_some(dest_str),
        codex_digest,
        claude,
        codex,
    }
}

fn backup_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}-{}", std::process::id())
}

fn write_hook_script(dest: &Path) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_to_string(dest)
        && existing == HOOK_SCRIPT
    {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755));
        }
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, HOOK_SCRIPT)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot chmod {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot install {}: {e}", dest.display())
    })
}

fn backup_file(path: &Path, stamp: &str) -> Result<String, String> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".bak-agent-resume-{stamp}"));
    let backup_path = PathBuf::from(name);
    std::fs::copy(path, &backup_path)
        .map_err(|e| format!("cannot back up {} to {}: {e}", path.display(), backup_path.display()))?;
    #[cfg(unix)]
    if let Ok(md) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&backup_path, md.permissions());
    }
    Ok(backup_path.to_string_lossy().into_owned())
}

fn write_preserving_mode(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let existing_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = PathBuf::from(tmp);
    std::fs::write(&tmp_path, bytes)
        .map_err(|e| format!("cannot write {}: {e}", tmp_path.display()))?;
    if let Some(perms) = existing_perms {
        let _ = std::fs::set_permissions(&tmp_path, perms);
    }
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("cannot replace {}: {e}", path.display())
    })
}

fn is_our_hook(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains("agent-resume-hook"))
}

fn install_json_hook(file: &Path, command: &str, stamp: &str) -> AgentHookStatus {
    let file_str = file.to_string_lossy().into_owned();
    let existed = file.exists();
    let current: Value = if existed {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) => {
                return AgentHookStatus {
                    status: "error".into(),
                    file: Some(file_str),
                    note: format!("cannot read: {e}"),
                    ..Default::default()
                };
            }
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return AgentHookStatus {
                    status: "error".into(),
                    file: Some(file_str),
                    note: "not a JSON object, left untouched".into(),
                    ..Default::default()
                };
            }
            Err(e) => {
                return AgentHookStatus {
                    status: "error".into(),
                    file: Some(file_str),
                    note: format!("invalid JSON, left untouched: {e}"),
                    ..Default::default()
                };
            }
        }
    } else {
        Value::Object(Map::new())
    };

    let mut updated = current.clone();
    let root = updated.as_object_mut().unwrap();
    let hooks_val = root
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks_obj) = hooks_val.as_object_mut() else {
        return AgentHookStatus {
            status: "error".into(),
            file: Some(file_str),
            note: "hooks field is not a JSON object, left untouched".into(),
            ..Default::default()
        };
    };

    let our_entry = json!({
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": 10
        }]
    });

    for &event in HOOK_EVENTS {
        let existing_list = hooks_obj
            .get(event)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut next_list = Vec::with_capacity(existing_list.len() + 1);
        for item in existing_list {
            let Some(mut obj) = item.as_object().cloned() else {
                next_list.push(item);
                continue;
            };
            if let Some(inner) = obj.get("hooks").and_then(Value::as_array) {
                let filtered: Vec<Value> = inner
                    .iter()
                    .filter(|h| !is_our_hook(h))
                    .cloned()
                    .collect();
                if filtered.is_empty() {
                    continue;
                }
                obj.insert("hooks".into(), Value::Array(filtered));
            }
            next_list.push(Value::Object(obj));
        }
        next_list.push(our_entry.clone());
        hooks_obj.insert(event.to_string(), Value::Array(next_list));
    }

    if updated == current {
        return AgentHookStatus {
            status: "already".into(),
            file: Some(file_str),
            ..Default::default()
        };
    }

    let backup = if existed {
        match backup_file(file, stamp) {
            Ok(b) => Some(b),
            Err(e) => {
                return AgentHookStatus {
                    status: "error".into(),
                    file: Some(file_str),
                    note: e,
                    ..Default::default()
                };
            }
        }
    } else {
        None
    };

    let mut out = match serde_json::to_string_pretty(&updated) {
        Ok(s) => s,
        Err(e) => {
            return AgentHookStatus {
                status: "error".into(),
                file: Some(file_str),
                backup,
                note: format!("cannot serialize JSON: {e}"),
                ..Default::default()
            };
        }
    };
    out.push('\n');
    if let Err(e) = write_preserving_mode(file, out.as_bytes()) {
        return AgentHookStatus {
            status: "error".into(),
            file: Some(file_str),
            backup,
            note: e,
            ..Default::default()
        };
    }

    AgentHookStatus {
        status: "installed".into(),
        file: Some(file_str),
        backup,
        ..Default::default()
    }
}

struct CodexConfigResult {
    modified: bool,
    bypass_hook_trust: bool,
    backup: Option<String>,
}

/// Ensures `[features]\nhooks = true` is enabled in `~/.codex/config.toml`
/// while preserving existing comments, formatting, and settings.
fn ensure_codex_features_hooks(file: &Path, stamp: &str) -> Result<CodexConfigResult, String> {
    let existed = file.exists();
    let original = if existed {
        std::fs::read_to_string(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?
    } else {
        String::new()
    };

    let parsed: toml::Table = original
        .parse()
        .map_err(|e| format!("{} is not valid TOML, left untouched: {e}", file.display()))?;

    let bypass_hook_trust = parsed
        .get("bypass_hook_trust")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);

    let already_enabled = parsed
        .get("features")
        .and_then(toml::Value::as_table)
        .and_then(|f| f.get("hooks"))
        .and_then(toml::Value::as_bool)
        == Some(true);

    if already_enabled {
        return Ok(CodexConfigResult {
            modified: false,
            bypass_hook_trust,
            backup: None,
        });
    }

    // If `features` exists and is not a table, refuse to corrupt the file.
    if let Some(f) = parsed.get("features")
        && !f.is_table()
    {
        return Err(format!("{} has a non-table features key, left untouched", file.display()));
    }

    let updated = set_toml_features_hooks_true(&original);
    // Verify the edited TOML parses cleanly and has features.hooks == true.
    let check: toml::Table = updated
        .parse()
        .map_err(|e| format!("edited {} failed TOML check: {e}", file.display()))?;
    if check
        .get("features")
        .and_then(toml::Value::as_table)
        .and_then(|f| f.get("hooks"))
        .and_then(toml::Value::as_bool)
        != Some(true)
    {
        return Err(format!("edited {} did not enable [features] hooks = true", file.display()));
    }

    let backup = if existed {
        Some(backup_file(file, stamp)?)
    } else {
        None
    };

    write_preserving_mode(file, updated.as_bytes())?;
    Ok(CodexConfigResult {
        modified: true,
        bypass_hook_trust,
        backup,
    })
}

/// Line-preserving edit that sets `hooks = true` under `[features]`.
pub fn set_toml_features_hooks_true(input: &str) -> String {
    if input.trim().is_empty() {
        return "[features]\nhooks = true\n".to_string();
    }

    let crlf = input.contains("\r\n");
    let nl = if crlf { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = input
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    let had_trailing_nl = input.ends_with('\n');
    if had_trailing_nl && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    let mut features_idx = None;
    for (i, line) in lines.iter().enumerate() {
        let t = strip_toml_comment(line).trim();
        if t == "[features]" {
            features_idx = Some(i);
            break;
        }
    }

    if let Some(start) = features_idx {
        let mut end = lines.len();
        let mut hooks_idx = None;
        for (i, line) in lines.iter().enumerate().skip(start + 1) {
            let t = strip_toml_comment(line).trim();
            if t.starts_with('[') && t.ends_with(']') {
                end = i;
                break;
            }
            if let Some((k, _)) = t.split_once('=')
                && k.trim() == "hooks"
            {
                hooks_idx = Some(i);
                break;
            }
        }
        if let Some(idx) = hooks_idx {
            let indent: String = lines[idx].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            lines[idx] = format!("{indent}hooks = true");
        } else {
            let insert_at = (start + 1).min(end);
            lines.insert(insert_at, "hooks = true".to_string());
        }
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[features]".to_string());
        lines.push("hooks = true".to_string());
    }

    let mut out = lines.join(nl);
    out.push_str(nl);
    out
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for (i, ch) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match ch {
            '\\' if in_double => escape = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..i],
            _ => {}
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_env(name: &str) -> (PathBuf, Env) {
        let root = std::env::temp_dir().join(format!(
            "regina-resume-hooks-{name}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let env = Env {
            home: root.clone(),
            xdg_data_home: Some(root.join("data")),
            claude_config_dir: None,
            codex_home: None,
            agent_resume_dest: None,
            path_dirs: Vec::new(),
            no_auto_hooks: false,
        };
        (root, env)
    }

    #[test]
    fn installs_idempotently_and_backs_up_existing_settings() {
        let (root, env) = temp_env("idempotent");
        let claude_dir = env.claude_dir();
        let codex_dir = env.codex_home();
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();

        let claude_settings = claude_dir.join("settings.json");
        std::fs::write(
            &claude_settings,
            r#"{"theme":"dark","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        )
        .unwrap();

        let codex_hooks = codex_dir.join("hooks.json");
        std::fs::write(&codex_hooks, r#"{"hooks":{"Notification":[{"hooks":[{"type":"command","command":"echo n"}]}]}}"#).unwrap();

        let codex_cfg = codex_dir.join("config.toml");
        std::fs::write(&codex_cfg, "# user comment\nmodel = \"gpt-5\"\n").unwrap();

        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        // First run installs hooks, enables [features] hooks = true, and creates backups.
        let first = ensure_installed(&env, true, Some(&state_dir));
        assert!(first.auto_enabled);
        assert_eq!(first.claude.status, "installed");
        assert!(first.claude.backup.as_ref().is_some_and(|b| Path::new(b).exists()));
        assert_eq!(first.codex.status, "installed");
        assert_eq!(first.codex.features_hooks_enabled, Some(true));
        assert!(first.codex_trust_needed);
        assert!(first.codex_trust_message.contains("/hooks"));

        // Existing Claude settings and hooks are preserved.
        let claude_json: Value = serde_json::from_str(&std::fs::read_to_string(&claude_settings).unwrap()).unwrap();
        assert_eq!(claude_json["theme"], "dark");
        let ss = claude_json["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0]["hooks"][0]["command"], "echo hi");
        assert!(ss[1]["hooks"][0]["command"].as_str().unwrap().contains("agent-resume-hook"));

        // Existing Codex hooks and config.toml comments/keys are preserved.
        let codex_json: Value = serde_json::from_str(&std::fs::read_to_string(&codex_hooks).unwrap()).unwrap();
        assert_eq!(codex_json["hooks"]["Notification"].as_array().unwrap().len(), 1);
        let cfg_text = std::fs::read_to_string(&codex_cfg).unwrap();
        assert!(cfg_text.contains("# user comment"));
        assert!(cfg_text.contains("model = \"gpt-5\""));
        assert!(cfg_text.contains("[features]"));
        assert!(cfg_text.contains("hooks = true"));

        // Second run is a clean no-op (no new backups).
        let second = ensure_installed(&env, true, Some(&state_dir));
        assert_eq!(second.claude.status, "already");
        assert!(second.claude.backup.is_none());
        assert_eq!(second.codex.status, "already");
        assert!(second.codex.backup.is_none());
        assert!(second.codex_trust_needed);

        // Once Codex reports a verified OSC 7577 record, trust notice clears.
        let mut status = second;
        assert!(mark_codex_trusted(&state_dir, &mut status));
        assert!(!status.codex_trust_needed);
        let third = ensure_installed(&env, true, Some(&state_dir));
        assert!(!third.codex_trust_needed);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_opt_out_skips_installation() {
        let (root, mut env) = temp_env("optout");
        std::fs::create_dir_all(env.claude_dir()).unwrap();
        std::fs::create_dir_all(env.codex_home()).unwrap();

        // Opt-out via config.
        let r1 = ensure_installed(&env, false, None);
        assert!(!r1.auto_enabled);
        assert_eq!(r1.claude.status, "disabled");
        assert_eq!(r1.codex.status, "disabled");
        assert!(!env.claude_dir().join("settings.json").exists());
        assert!(!env.codex_home().join("hooks.json").exists());

        // Opt-out via env var.
        env.no_auto_hooks = true;
        let r2 = ensure_installed(&env, true, None);
        assert!(!r2.auto_enabled);
        assert_eq!(r2.claude.status, "disabled");
        assert!(!env.hook_dest().exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_bypass_hook_trust_clears_trust_notice() {
        let (root, env) = temp_env("bypass");
        let codex_dir = env.codex_home();
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(codex_dir.join("config.toml"), "bypass_hook_trust = true\n[features]\nhooks = false\n").unwrap();

        let r = ensure_installed(&env, true, None);
        assert_eq!(r.codex.status, "installed");
        assert_eq!(r.codex.features_hooks_enabled, Some(true));
        assert_eq!(r.codex.bypass_hook_trust, Some(true));
        assert!(!r.codex_trust_needed);
        let cfg = std::fs::read_to_string(codex_dir.join("config.toml")).unwrap();
        assert!(cfg.contains("hooks = true"));
        assert!(!cfg.contains("hooks = false"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_agents_installed_after_regina_on_next_start() {
        let (root, env) = temp_env("later");
        // Neither agent exists yet.
        let r1 = ensure_installed(&env, true, None);
        assert_eq!(r1.claude.status, "absent");
        assert_eq!(r1.codex.status, "absent");
        assert!(!r1.codex_trust_needed);

        // User installs Claude Code later (binary appears on PATH).
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("claude"), "#!/bin/sh\n").unwrap();
        let mut env2 = env.clone();
        env2.path_dirs = vec![bin];
        let r2 = ensure_installed(&env2, true, None);
        assert_eq!(r2.claude.status, "installed");
        assert!(env2.claude_dir().join("settings.json").exists());
        assert_eq!(r2.codex.status, "absent");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toml_features_hooks_edit_preserves_existing_sections() {
        let src = "# top\nmodel = \"o3\"\n\n[features]\nfoo = true # keep\n\n[tui]\ntheme = \"dark\"\n";
        let out = set_toml_features_hooks_true(src);
        assert!(out.contains("foo = true # keep"));
        assert!(out.contains("[tui]\ntheme = \"dark\""));
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["features"]["hooks"].as_bool(), Some(true));
        assert_eq!(t["features"]["foo"].as_bool(), Some(true));
        assert_eq!(t["tui"]["theme"].as_str(), Some("dark"));
    }

    #[test]
    fn invalid_json_is_left_untouched() {
        let (root, env) = temp_env("badjson");
        std::fs::create_dir_all(env.claude_dir()).unwrap();
        let f = env.claude_dir().join("settings.json");
        std::fs::write(&f, "not json").unwrap();
        let r = ensure_installed(&env, true, None);
        assert_eq!(r.claude.status, "error");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "not json");
        let _ = std::fs::remove_dir_all(&root);
    }
}
