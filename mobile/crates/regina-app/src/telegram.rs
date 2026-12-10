//! The Telegram bridge's app side (docs/telegram-bridge.md): the tab's Telegram dialog and Settings > General >
//! Telegram. The core of the machine a terminal runs on does every Telegram call; the app only reads
//! `telegram.status` / `telegram.link.get` and sends the changes. Everything here is pure: the params a
//! dialog's change becomes, and the core's answers read back. A token goes to the core and never comes
//! back: an answer says only where a tab's token comes from (`own`, `general`, `none`) and the bot's name.

use serde_json::{Value, json};

/// The feature a core lists in its hello when it answers `telegram.*`.
pub const FEATURE: &str = "telegram_bridge";
/// How often a connected host's status is asked again (the tab badges).
pub const POLL_MS: f64 = 30_000.0;

/// The kinds of message a tab sends, in the order the dialog lists them.
pub const KINDS: &[&str] = &["done", "waiting", "error", "urgent", "command", "message", "ended", "output"];

/// A kind in a few words (the dialog's "Turned off" list).
pub fn kind_words(kind: &str) -> &str {
    match kind {
        "done" => "Finished turns",
        "waiting" => "Permission and input requests",
        "error" => "Errors",
        "urgent" => "Urgent messages",
        "command" => "Long commands",
        "message" => "Other messages",
        "ended" => "Program ended",
        "output" => "Screen text",
        other => other,
    }
}

/// A bot as the app shows it: `bot @name` (never its token).
pub fn bot_words(username: &str, id: i64) -> String {
    match (username.is_empty(), id) {
        (false, _) => format!("bot @{username}"),
        (true, 0) => String::new(),
        (true, id) => format!("bot {id}"),
    }
}

/// A user id list as typed: numbers separated by commas, spaces or lines. Anything else is refused.
pub fn parse_ids(text: &str) -> Result<Vec<i64>, String> {
    let mut v = Vec::new();
    for w in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        match w.parse::<i64>() {
            Ok(n) if n > 0 => {
                if !v.contains(&n) {
                    v.push(n);
                }
            }
            _ => return Err(format!("“{w}” is not a Telegram user id (a positive number)")),
        }
    }
    if v.len() > 100 {
        return Err("at most 100 user ids".into());
    }
    Ok(v)
}

/// A chat id as typed: a whole number, not 0 (a group's is negative).
pub fn parse_chat(text: &str) -> Result<i64, String> {
    match text.trim().parse::<i64>() {
        Ok(n) if n != 0 => Ok(n),
        _ => Err("a chat id is a whole number (a group's is negative, such as -1001234567890)".into()),
    }
}

/// One change of a tab's link, from the dialog: `field` and its value as text. The `telegram.link.set`
/// params (with `terminal`), or why the value is refused.
pub fn link_set_params(terminal: &str, field: &str, value: &str) -> Result<String, String> {
    let mut p = json!({"terminal": terminal});
    match field {
        "output" | "screen" | "input" | "confirm" | "hear_agents" => p[field] = json!(value == "true"),
        "chat" => p["chat"] = json!(parse_chat(value)?),
        "allow" => p["allow"] = json!(parse_ids(value)?),
        "unaddressed" if matches!(value, "one" | "all" | "none") => p["unaddressed"] = json!(value),
        // The tab's own token; empty: use the general bot.
        "token" => {
            let t = value.trim();
            p["token"] = if t.is_empty() { Value::Null } else { json!(t) };
        }
        other => return Err(format!("unknown Telegram setting {other}")),
    }
    Ok(p.to_string())
}

/// The other link calls: `mute` (kind, "true"/"false"), `approve` (user, "true"/"false"), `test`, `clear`.
pub fn link_op(terminal: &str, op: &str, a: &str, b: &str) -> Result<(&'static str, String), String> {
    Ok(match op {
        "mute" if KINDS.contains(&a) => ("telegram.link.mute", json!({"terminal": terminal, "kind": a, "muted": b == "true"}).to_string()),
        "approve" => {
            let user = a.trim().parse::<i64>().ok().filter(|u| *u > 0).ok_or("not a Telegram user id")?;
            ("telegram.link.approve", json!({"terminal": terminal, "user": user, "allow": b == "true"}).to_string())
        }
        "test" => ("telegram.link.test", json!({"terminal": terminal}).to_string()),
        "clear" => ("telegram.link.clear", json!({"terminal": terminal}).to_string()),
        other => return Err(format!("unknown Telegram step {other}")),
    })
}

/// One change in Settings > General > Telegram: the `telegram.general.set` params.
pub fn general_set_params(field: &str, value: &str) -> Result<String, String> {
    let mut p = json!({});
    match field {
        "enabled" | "input" | "redact_defaults" => p[field] = json!(value == "true"),
        "token" => {
            let t = value.trim();
            p["token"] = if t.is_empty() { Value::Null } else { json!(t) };
        }
        "redact" => {
            let list: Vec<&str> = value.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if list.len() > 32 {
                return Err("at most 32 patterns".into());
            }
            p["redact"] = json!(list);
        }
        other => return Err(format!("unknown Telegram setting {other}")),
    }
    Ok(p.to_string())
}

/// A new sender waiting to be allowed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub user: i64,
    pub name: String,
    pub text: String,
}

/// A chat a bot saw (the chat picker).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub id: i64,
    pub title: String,
}

/// A tab's link as the core says (`telegram.link.get`, `telegram.link.set`, an entry of `telegram.status`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub terminal: String,
    pub linked: bool,
    /// `own`, `general` or `none`: where its token comes from.
    pub token: String,
    pub bot: String,
    pub bot_id: i64,
    pub chat: Option<i64>,
    pub output: bool,
    pub screen: bool,
    pub input: bool,
    pub allow: Vec<i64>,
    pub confirm: bool,
    pub hear_agents: bool,
    pub unaddressed: String,
    pub muted: Vec<String>,
    pub pending: Vec<Held>,
    pub state: String,
    pub error: String,
    pub live_input: bool,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn ids(v: &Value) -> Vec<i64> {
    v.as_array().into_iter().flatten().filter_map(Value::as_i64).collect()
}

impl Link {
    pub fn from_value(v: &Value) -> Link {
        Link {
            terminal: s(v, "terminal"),
            linked: b(v, "linked"),
            token: v.get("token").and_then(Value::as_str).unwrap_or("none").to_string(),
            bot: s(&v["bot"], "username"),
            bot_id: v["bot"]["id"].as_i64().unwrap_or(0),
            chat: v["chat"].as_i64(),
            output: b(v, "output"),
            screen: b(v, "screen"),
            input: b(v, "input"),
            allow: ids(&v["allow"]),
            confirm: b(v, "confirm"),
            hear_agents: b(v, "hear_agents"),
            unaddressed: v.get("unaddressed").and_then(Value::as_str).unwrap_or("one").to_string(),
            muted: v["muted"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect(),
            pending: v["pending"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some(Held { user: p["user"].as_i64()?, name: s(p, "name"), text: s(p, "text") }))
                .collect(),
            state: s(v, "state"),
            error: s(v, "error"),
            live_input: b(v, "live_input"),
        }
    }

    /// The state line under the dialog's title.
    pub fn state_words(&self) -> String {
        if !self.linked {
            return "Not linked".into();
        }
        let base = match self.state.as_str() {
            "ok" if self.live_input => "Linked, typing allowed messages".to_string(),
            "ok" => "Linked".to_string(),
            "starting" => "Starting".to_string(),
            "conflict" => "Another program reads this bot's messages (one reader per bot)".to_string(),
            "unauthorized" => "Telegram refused the bot's token".to_string(),
            "no_token" => "No bot: set the tab's own token or the general one".to_string(),
            "off" => "The Telegram bridge is turned off in Settings".to_string(),
            "error" => "Telegram could not be reached".to_string(),
            other => other.to_string(),
        };
        if self.error.is_empty() { base } else { format!("{base}: {}", self.error) }
    }
}

/// One core's bridge (`telegram.status`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    pub input: bool,
    pub redact_defaults: bool,
    pub redact: Vec<String>,
    pub general: bool,
    pub general_bot: String,
    pub general_bot_id: i64,
    pub links: Vec<Link>,
    /// Chats each bot saw, by bot id.
    pub seen: Vec<(i64, Vec<Seen>)>,
}

impl Status {
    pub fn from_answer(result: &str) -> Result<Status, String> {
        let v: Value = serde_json::from_str(result).map_err(|e| e.to_string())?;
        if !v.is_object() || v.get("links").is_none() {
            return Err("not a Telegram status".into());
        }
        Ok(Status {
            enabled: b(&v, "enabled"),
            input: b(&v, "input"),
            redact_defaults: b(&v, "redact_defaults"),
            redact: v["redact"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect(),
            general: b(&v["general"], "token"),
            general_bot: s(&v["general"]["bot"], "username"),
            general_bot_id: v["general"]["bot"]["id"].as_i64().unwrap_or(0),
            links: v["links"].as_array().into_iter().flatten().map(Link::from_value).collect(),
            seen: v["bots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|bot| {
                    let id = bot["id"].as_i64()?;
                    let chats = bot["chats_seen"].as_array().into_iter().flatten().filter_map(|c| Some(Seen { id: c["id"].as_i64()?, title: s(c, "title") })).collect();
                    Some((id, chats))
                })
                .collect(),
        })
    }

    pub fn link(&self, terminal: &str) -> Option<&Link> {
        self.links.iter().find(|l| l.terminal == terminal)
    }

    /// The chats the bot of `link` saw (else every bot's), newest first, once each.
    pub fn chats_for(&self, bot_id: i64) -> Vec<Seen> {
        let mut out: Vec<Seen> = Vec::new();
        for (id, chats) in &self.seen {
            if bot_id != 0 && *id != bot_id {
                continue;
            }
            for c in chats {
                if !out.iter().any(|o| o.id == c.id) {
                    out.push(c.clone());
                }
            }
        }
        out
    }
}

/// A link answer (`telegram.link.*` other than clear and test).
pub fn link_from_answer(result: &str) -> Result<Link, String> {
    let v: Value = serde_json::from_str(result).map_err(|e| e.to_string())?;
    if v.get("terminal").is_none() {
        return Err("not a Telegram link".into());
    }
    Ok(Link::from_value(&v))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "123456:FAKE-app-test-token-ABCDEFGHIJKLMN";

    #[test]
    fn dialog_changes_become_params() {
        assert_eq!(link_set_params("t3", "input", "true").unwrap(), r#"{"input":true,"terminal":"t3"}"#);
        assert_eq!(link_set_params("box/t3", "screen", "false").unwrap(), r#"{"screen":false,"terminal":"box/t3"}"#);
        assert_eq!(link_set_params("t3", "chat", " -1001234 ").unwrap(), r#"{"chat":-1001234,"terminal":"t3"}"#);
        assert!(link_set_params("t3", "chat", "0").is_err());
        assert!(link_set_params("t3", "chat", "my group").is_err());
        assert_eq!(link_set_params("t3", "allow", "42, 7\n42").unwrap(), r#"{"allow":[42,7],"terminal":"t3"}"#);
        assert_eq!(link_set_params("t3", "allow", "").unwrap(), r#"{"allow":[],"terminal":"t3"}"#);
        assert!(link_set_params("t3", "allow", "42 @pat").is_err(), "usernames are not ids");
        assert!(link_set_params("t3", "allow", "-5").is_err());
        assert_eq!(link_set_params("t3", "unaddressed", "all").unwrap(), r#"{"terminal":"t3","unaddressed":"all"}"#);
        assert!(link_set_params("t3", "unaddressed", "some").is_err());
        assert_eq!(link_set_params("t3", "token", "").unwrap(), r#"{"terminal":"t3","token":null}"#, "empty: the general bot");
        assert_eq!(link_set_params("t3", "token", &format!(" {TOKEN} ")).unwrap(), format!(r#"{{"terminal":"t3","token":"{TOKEN}"}}"#));
        assert!(link_set_params("t3", "rm -rf", "x").is_err());
    }

    #[test]
    fn other_steps_become_calls() {
        assert_eq!(link_op("t3", "mute", "output", "false").unwrap(), ("telegram.link.mute", r#"{"kind":"output","muted":false,"terminal":"t3"}"#.into()));
        assert!(link_op("t3", "mute", "everything", "true").is_err());
        assert_eq!(link_op("t3", "approve", "6666", "true").unwrap(), ("telegram.link.approve", r#"{"allow":true,"terminal":"t3","user":6666}"#.into()));
        assert_eq!(link_op("t3", "approve", "6666", "false").unwrap().1, r#"{"allow":false,"terminal":"t3","user":6666}"#);
        assert!(link_op("t3", "approve", "x", "true").is_err());
        assert_eq!(link_op("t3", "test", "", "").unwrap().0, "telegram.link.test");
        assert_eq!(link_op("t3", "clear", "", "").unwrap().0, "telegram.link.clear");
        assert_eq!(general_set_params("input", "false").unwrap(), r#"{"input":false}"#);
        assert_eq!(general_set_params("token", "").unwrap(), r#"{"token":null}"#);
        assert_eq!(general_set_params("redact", "a\n\n internal-[0-9]+ \n").unwrap(), r#"{"redact":["a","internal-[0-9]+"]}"#);
        assert!(general_set_params("redact", &"x\n".repeat(33)).is_err());
    }

    #[test]
    fn answers_are_read_and_never_hold_a_token() {
        let link = r#"{"terminal":"t3","linked":true,"token":"own","bot":{"id":111,"username":"a_claude_bot"},"chat":-100,"output":true,"screen":false,"input":true,"allow":[42],"refused":[],"confirm":true,"hear_agents":false,"unaddressed":"one","muted":["output"],"pending":[{"user":66,"name":"Eve","text":"ls","ms":1}],"state":"ok","error":null,"ignored":null,"live_input":true}"#;
        let l = link_from_answer(link).unwrap();
        assert_eq!(l.bot, "a_claude_bot");
        assert_eq!(l.token, "own");
        assert_eq!(l.chat, Some(-100));
        assert_eq!(l.allow, vec![42]);
        assert_eq!(l.muted, vec!["output".to_string()]);
        assert_eq!(l.pending, vec![Held { user: 66, name: "Eve".into(), text: "ls".into() }]);
        assert!(l.live_input);
        assert_eq!(l.state_words(), "Linked, typing allowed messages");
        let unlinked = link_from_answer(r#"{"terminal":"t4","linked":false,"token":"none","bot":null,"chat":null,"live_input":false}"#).unwrap();
        assert_eq!(unlinked.state_words(), "Not linked");
        assert!(link_from_answer("{}").is_err());
        let st = Status::from_answer(&format!(
            r#"{{"enabled":true,"input":true,"redact_defaults":true,"redact":["x"],"general":{{"token":true,"bot":{{"id":111,"username":"a_claude_bot"}}}},"links":[{link}],"bots":[{{"id":111,"username":"a_claude_bot","state":"ok","error":null,"chats_seen":[{{"id":-100,"title":"agents","type":"supergroup","ms":1}}]}},{{"id":222,"chats_seen":[{{"id":-100,"title":"agents"}},{{"id":-5,"title":"other"}}]}}]}}"#
        ))
        .unwrap();
        assert!(st.general && st.link("t3").is_some_and(|l| l.live_input));
        assert_eq!(st.chats_for(111), vec![Seen { id: -100, title: "agents".into() }]);
        assert_eq!(st.chats_for(0).len(), 2, "every bot's, once each");
        assert!(Status::from_answer("[]").is_err());
        assert_eq!(bot_words("a_claude_bot", 1), "bot @a_claude_bot");
        assert_eq!(bot_words("", 7), "bot 7");
        assert_eq!(bot_words("", 0), "");
    }
}
