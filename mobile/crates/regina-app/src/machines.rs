//! The machines a core reaches (`machine.list`, `machine.add`, `machine.rename`,
//! `machine.rm`), as the old desktop app's Settings > Machines showed them:
//! a name, how it is reached, what its line is doing now, the rgn it runs.
//!
//! This is the parsing and the request bodies. The core answers each call as
//! JSON text through [`crate::Backend::rpc`], so nothing here touches a
//! network and all of it is tested on canned replies.

use serde_json::{json, Value};

/// One machine of a core, ready for a list row.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MachineRow {
    pub name: String,
    /// How it is reached: an ssh target, or the command for a `via` machine.
    pub target: String,
    pub via: bool,
    pub temporary: bool,
    /// `connected`, `connecting`, `needs_login`, `needs_update` or `unreachable`.
    pub state: String,
    /// What to tell a person about the state, one short line.
    pub detail: String,
    /// The rgn version it last reported.
    pub version: String,
    /// The hostname the other core calls itself.
    pub host: String,
    /// The other core's permanent id (`""` before its first hello, or from a core that does not send it):
    /// what tells the app that a terminal this core lists as `name/tN` is a copy of a host it also reaches
    /// itself (the sidebar lists such a terminal once, under that host).
    pub id: String,
    /// Stops running programs when the last login ends (the core's own check).
    pub stops_at_logout: bool,
}

/// What a state means for the person, in a line.
pub fn state_detail(state: &str, why: &str) -> String {
    match state {
        "connected" => "Connected".into(),
        "connecting" => "Connecting".into(),
        "needs_login" => "Needs a login: run rgn machine login in a terminal".into(),
        "needs_update" => "Its rgn is too old: add the machine again to copy a new one".into(),
        "unreachable" if !why.is_empty() => format!("Unreachable: {why}"),
        "unreachable" => "Unreachable".into(),
        "" => String::new(),
        other => other.replace('_', " "),
    }
}

/// The rows of a `machine.list` answer (`{"machines": [...]}`), in the core's order.
pub fn parse_list(json_text: &str) -> Result<Vec<MachineRow>, String> {
    let v: Value = serde_json::from_str(json_text).map_err(|e| format!("the machine list is not JSON: {e}"))?;
    let list = v.get("machines").and_then(Value::as_array).ok_or("the core's answer has no machines")?;
    let s = |m: &Value, k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    Ok(list
        .iter()
        .filter(|m| m.get("name").and_then(Value::as_str).is_some_and(|n| !n.is_empty()))
        .map(|m| {
            let state = s(m, "state");
            let why = s(m, "why");
            MachineRow {
                name: s(m, "name"),
                target: s(m, "target"),
                via: m.get("via").and_then(Value::as_bool).unwrap_or(false),
                temporary: m.get("temporary").and_then(Value::as_bool).unwrap_or(false),
                detail: state_detail(&state, &why),
                state,
                version: s(m, "version"),
                host: s(m, "host"),
                id: s(m, "id"),
                stops_at_logout: m.get("keeps_running_after_logout").and_then(Value::as_bool) == Some(false),
            }
        })
        .collect())
}

/// The body of `machine.add`: an ssh target, or (`via`) the command that
/// reaches it. `name` empty means the core's own default (the target's host).
pub fn add_params(target: &str, via: bool, name: &str, temporary: bool) -> Result<Value, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("Say where the machine is: an ssh name or user@address.".into());
    }
    if target.starts_with('-') {
        return Err("A machine's address cannot start with a dash.".into());
    }
    let name = name.trim();
    if via && name.is_empty() {
        return Err("A machine reached by a command needs a name.".into());
    }
    let mut p = serde_json::Map::new();
    p.insert(if via { "via" } else { "target" }.into(), json!(target));
    if !name.is_empty() {
        p.insert("name".into(), json!(name));
    }
    if temporary {
        p.insert("temporary".into(), json!(true));
    }
    Ok(Value::Object(p))
}

/// The body of `machine.rename`.
pub fn rename_params(name: &str, new_name: &str) -> Result<Value, String> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("A machine needs a name.".into());
    }
    if new_name.contains(['/', ' ']) {
        return Err("A machine's name cannot have a slash or a space.".into());
    }
    Ok(json!({"machine": name, "new_name": new_name}))
}

/// The body of `machine.rm` and `machine.connect`.
pub fn machine_params(name: &str) -> Value {
    json!({"machine": name})
}

/// What a person reads for a failed call: the core's message, and for the
/// kinds an add commonly fails with, what to do about it.
pub fn explain(error: &str) -> String {
    let e = error.trim();
    let lower = e.to_ascii_lowercase();
    if lower.contains("core_missing") || lower.contains("has no rgn") || lower.contains("not found") && lower.contains("rgn") {
        return format!("{e}. The machine has no rgn: add it from this computer's own core to copy one there.");
    }
    if lower.contains("incompatible") || lower.contains("too old") {
        return format!("{e}. Add it from this computer's own core to copy a newer rgn there.");
    }
    if lower.contains("permission denied") || lower.contains("needs_login") || lower.contains("login") {
        return format!("{e}. Log in once in a terminal with rgn machine login, then try again.");
    }
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{"machines":[
        {"name":"vps","target":"can@10.0.0.7","via":false,"temporary":false,"session":null,"id":"c1","host":"vps01","version":"0.1.31","state":"connected"},
        {"name":"box","target":"ssh -p 22 u@h","via":true,"temporary":true,"id":"c2","host":"","version":"","state":"unreachable","why":"timed out","keeps_running_after_logout":false},
        {"name":"","target":"x","state":"connected"},
        {"name":"old","target":"o","state":"needs_login"}
    ]}"#;

    #[test]
    fn the_list_has_a_row_per_named_machine() {
        let rows = parse_list(LIST).unwrap();
        assert_eq!(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["vps", "box", "old"]);
        assert_eq!((rows[0].state.as_str(), rows[0].detail.as_str(), rows[0].version.as_str()), ("connected", "Connected", "0.1.31"));
        assert!(rows[1].via && rows[1].temporary && rows[1].stops_at_logout);
        assert_eq!(rows[1].detail, "Unreachable: timed out");
        assert!(rows[2].detail.starts_with("Needs a login"));
        assert_eq!((rows[0].id.as_str(), rows[1].id.as_str(), rows[2].id.as_str()), ("c1", "c2", ""));
    }

    #[test]
    fn a_reply_that_is_not_a_list_says_so() {
        assert!(parse_list("nope").unwrap_err().contains("not JSON"));
        assert!(parse_list("{}").unwrap_err().contains("no machines"));
        assert_eq!(parse_list(r#"{"machines":[]}"#).unwrap(), vec![]);
    }

    #[test]
    fn an_add_names_its_target_or_its_command() {
        assert_eq!(add_params(" vps ", false, "", false).unwrap(), json!({"target": "vps"}));
        assert_eq!(add_params("fly ssh console -a app", true, "app", true).unwrap(), json!({"via": "fly ssh console -a app", "name": "app", "temporary": true}));
        assert!(add_params("", false, "", false).is_err());
        assert!(add_params("-oProxyCommand=x", false, "", false).is_err(), "an option is not a host");
        assert!(add_params("cmd", true, "", false).is_err(), "a command needs a name");
    }

    #[test]
    fn a_rename_keeps_names_addressable() {
        assert_eq!(rename_params("vps", " prod ").unwrap(), json!({"machine": "vps", "new_name": "prod"}));
        assert!(rename_params("vps", "a/b").is_err() && rename_params("vps", "a b").is_err() && rename_params("vps", " ").is_err());
        assert_eq!(machine_params("vps"), json!({"machine": "vps"}));
    }

    #[test]
    fn a_failure_says_what_to_do() {
        assert!(explain("core_missing: vps has no rgn").contains("copy one"));
        assert!(explain("Permission denied (publickey)").contains("rgn machine login"));
        assert_eq!(explain(" plain "), "plain");
    }
}
