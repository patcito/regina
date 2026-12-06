//! Agents follow the light or dark theme (docs/agent-theme.md, Settings > Themes > Agents): what the app
//! asks each host's core with `agent.theme`. Everything here is pure; the calls are made and answered by
//! [`crate::core::AppCore`].
//!
//! A terminal's own colours reach its programs whatever this says (the attachment's FACTS, per tab).
//! This is the other half: the core of each host sets one theme key in the configuration of the
//! agents installed there, for the light or dark of that host's theme (its own, else the app's). A
//! tab's or a space's theme cannot be one value of a machine-wide file, so it counts only through
//! the terminal's colours.

use crate::theme_scope::{self, Kind};
use crate::themes;

/// The feature a core lists in its hello when it answers `agent.theme`.
pub const FEATURE: &str = "agent_theme";
/// The method.
pub const METHOD: &str = "agent.theme";
/// How long a host whose call failed waits before it is asked again.
pub const RETRY_MS: f64 = 60_000.0;

/// What a host's core is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Light,
    Dark,
    /// The switch is off: put back what was changed.
    Restore,
}

impl Want {
    /// The call's params.
    pub fn params(self) -> String {
        match self {
            Want::Light => r#"{"scheme":"light"}"#.into(),
            Want::Dark => r#"{"scheme":"dark"}"#.into(),
            Want::Restore => r#"{"restore":true}"#.into(),
        }
    }
}

/// Light or dark as the core tells programs (`CSI ?997;2n` / `;1n`): dark when the background's luma
/// (299r+587g+114b)/1000 is below 128. Anything that is not `#rrggbb` is dark, as the core's default.
pub fn scheme_of_bg(bg: &str) -> Want {
    let h = bg.trim().trim_start_matches('#');
    let c = |i: usize| h.get(i..i + 2).and_then(|s| u8::from_str_radix(s, 16).ok()).map(u32::from);
    match (h.len(), c(0), c(2), c(4)) {
        (6, Some(r), Some(g), Some(b)) if (299 * r + 587 * g + 114 * b) / 1000 >= 128 => Want::Light,
        _ => Want::Dark,
    }
}

/// What `host`'s core is asked for: its own theme's light or dark (Theme for This Host), else the app's
/// theme's (`global`, Settings > Themes as it shows now); Restore when the switch is off.
pub fn host_want(on: bool, global: &str, scopes: &[String], host: &str) -> Want {
    if !on {
        return Want::Restore;
    }
    let own = theme_scope::get(scopes, Kind::Host, host, "", "");
    let id = if !own.is_empty() && themes::exists(own) { own } else { global };
    scheme_of_bg(&themes::by_id(id).bg)
}

/// One agent in a core's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentState {
    pub agent: String,
    pub status: String,
    pub value: String,
    pub live: bool,
}

/// The agents of an `agent.theme` answer, or an error for an answer that is not one.
pub fn from_answer(result: &str) -> Result<Vec<AgentState>, String> {
    let v: serde_json::Value = serde_json::from_str(result).map_err(|e| e.to_string())?;
    let list = v.get("agents").and_then(|a| a.as_array()).ok_or("no agents in the answer")?;
    Ok(list
        .iter()
        .map(|a| {
            let s = |k: &str| a.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            AgentState { agent: s("agent"), status: s("status"), value: s("value"), live: a.get("live").and_then(|x| x.as_bool()).unwrap_or(false) }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_and_dark_are_the_cores_split() {
        assert_eq!(scheme_of_bg("#ffffff"), Want::Light);
        assert_eq!(scheme_of_bg("#282c34"), Want::Dark);
        // (299*128 + 587*128 + 114*128) / 1000 = 128: light, as the core's `< 128` is dark.
        assert_eq!(scheme_of_bg("#808080"), Want::Light);
        assert_eq!(scheme_of_bg("#7f7f7f"), Want::Dark);
        assert_eq!(scheme_of_bg("nonsense"), Want::Dark);
        assert_eq!(scheme_of_bg("#fff"), Want::Dark, "only #rrggbb");
    }

    #[test]
    fn a_hosts_own_theme_wins_and_off_is_restore() {
        let light = themes::all().into_iter().find(|t| t.light).expect("a light theme").id;
        let dark = themes::DEFAULT;
        assert_eq!(host_want(true, dark, &[], "h1"), Want::Dark);
        assert_eq!(host_want(true, light, &[], "h1"), Want::Light);
        let scopes = theme_scope::set(&[], Kind::Host, "h1", "", "", light);
        assert_eq!(host_want(true, dark, &scopes, "h1"), Want::Light, "Theme for This Host");
        assert_eq!(host_want(true, dark, &scopes, "h2"), Want::Dark, "another host keeps the app's");
        // A space's or a tab's theme is not a machine's: only the terminal's colours carry it.
        let scopes = theme_scope::set(&[], Kind::Space, "h1", "s1", "", light);
        assert_eq!(host_want(true, dark, &scopes, "h1"), Want::Dark);
        assert_eq!(host_want(false, light, &[], "h1"), Want::Restore);
        // A host theme that no longer exists falls back to the app's.
        let scopes = theme_scope::set(&[], Kind::Host, "h1", "", "", "gone-theme");
        assert_eq!(host_want(true, light, &scopes, "h1"), Want::Light);
    }

    #[test]
    fn answers_are_read_and_bad_ones_refused() {
        let a = from_answer(r#"{"agents":[{"agent":"claude","file":"/h/.claude.json","status":"set","value":"auto","live":true,"note":""},{"agent":"codex","file":null,"status":"absent","value":null,"live":false,"note":"x"}]}"#).unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0], AgentState { agent: "claude".into(), status: "set".into(), value: "auto".into(), live: true });
        assert_eq!(a[1].value, "");
        assert!(from_answer("{}").is_err());
        assert!(from_answer("nope").is_err());
        assert_eq!(Want::Restore.params(), r#"{"restore":true}"#);
    }
}
