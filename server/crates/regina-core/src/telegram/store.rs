//! The bridge's two files in the core's state folder, both 0600 and written
//! atomically: `telegram.json` (switches, links, offsets, sent message ids,
//! held messages) and `telegram-tokens.json` (bot tokens, nothing else, never
//! sent to a client).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

pub const STATE_FILE: &str = "telegram.json";
pub const TOKENS_FILE: &str = "telegram-tokens.json";

/// Message ids kept per tab (replies and ⛔ find their tab by them).
pub const SENT_KEPT: usize = 500;
/// New senders' messages held per tab, and for how long.
pub const PENDING_MAX: usize = 5;
pub const PENDING_MS: u64 = 10 * 60 * 1000;
/// Chats a bot saw, remembered for the chat picker.
pub const CHATS_SEEN: usize = 20;

/// The kinds of message (docs/telegram-bridge.md, "Output").
pub const KINDS: &[&str] = &["done", "waiting", "error", "urgent", "command", "message", "ended", "output"];

fn yes() -> bool {
    true
}

/// One tab's link to a chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    /// The chat (group) id.
    #[serde(default)]
    pub chat: Option<i64>,
    /// The tab has a token of its own (in the tokens file); else it uses the general one.
    #[serde(default)]
    pub own_token: bool,
    #[serde(default = "yes")]
    pub output: bool,
    /// Send screen text (`output` kind).
    #[serde(default = "yes")]
    pub screen: bool,
    #[serde(default)]
    pub input: bool,
    /// Telegram user ids whose messages are typed.
    #[serde(default)]
    pub allow: Vec<i64>,
    /// Ids refused from the held list: ignored, not asked about again.
    #[serde(default)]
    pub refused: Vec<i64>,
    /// Hold a new sender's message until allowed in the app.
    #[serde(default = "yes")]
    pub confirm: bool,
    /// Take the other agents' words as input (local relay).
    #[serde(default)]
    pub hear_agents: bool,
    /// Kinds turned off (⛔).
    #[serde(default)]
    pub muted: Vec<String>,
    #[serde(default)]
    pub pending: Vec<Pending>,
    #[serde(default)]
    pub sent: VecDeque<Sent>,
}

impl Default for Link {
    fn default() -> Link {
        Link {
            chat: None,
            own_token: false,
            output: true,
            screen: true,
            input: false,
            allow: Vec::new(),
            refused: Vec::new(),
            confirm: true,
            hear_agents: false,
            muted: Vec::new(),
            pending: Vec::new(),
            sent: VecDeque::new(),
        }
    }
}

impl Link {
    pub fn remember_sent(&mut self, chat: i64, id: i64, kind: &str) {
        if self.sent.len() >= SENT_KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent { chat, id, kind: kind.to_string() });
    }

    pub fn sent_kind(&self, chat: i64, id: i64) -> Option<&str> {
        self.sent.iter().rev().find(|s| s.chat == chat && s.id == id).map(|s| s.kind.as_str())
    }

    pub fn muted(&self, kind: &str) -> bool {
        self.muted.iter().any(|k| k == kind)
    }

    /// Drops held messages past their time.
    pub fn expire(&mut self, now: u64) -> bool {
        let n = self.pending.len();
        self.pending.retain(|p| now.saturating_sub(p.ms) < PENDING_MS);
        n != self.pending.len()
    }
}

/// A message the bot sent: its chat, its id, its kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    pub chat: i64,
    pub id: i64,
    pub kind: String,
}

/// A new sender's message, held until allowed or refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub user: i64,
    pub name: String,
    pub text: String,
    pub ms: u64,
}

/// A chat a bot saw (for the chat picker).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeenChat {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: String,
    pub ms: u64,
}

/// What the core knows of one bot (by its numeric id).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BotRec {
    #[serde(default)]
    pub username: String,
    /// The next getUpdates offset.
    #[serde(default)]
    pub offset: i64,
    #[serde(default)]
    pub chats_seen: Vec<SeenChat>,
}

impl BotRec {
    pub fn saw(&mut self, chat: SeenChat) {
        self.chats_seen.retain(|c| c.id != chat.id);
        self.chats_seen.insert(0, chat);
        self.chats_seen.truncate(CHATS_SEEN);
    }
}

/// `telegram.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// The whole bridge (Settings > General > Telegram).
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Input from Telegram, for every tab.
    #[serde(default = "yes")]
    pub input: bool,
    #[serde(default = "yes")]
    pub redact_defaults: bool,
    #[serde(default)]
    pub redact: Vec<String>,
    /// By terminal address (`t3`).
    #[serde(default)]
    pub links: BTreeMap<String, Link>,
    /// Per chat id: `one`, `all` or `none` for unaddressed messages.
    #[serde(default)]
    pub unaddressed: BTreeMap<String, String>,
    /// By bot id.
    #[serde(default)]
    pub bots: BTreeMap<String, BotRec>,
}

impl Default for Saved {
    fn default() -> Saved {
        Saved {
            enabled: true,
            input: true,
            redact_defaults: true,
            redact: Vec::new(),
            links: BTreeMap::new(),
            unaddressed: BTreeMap::new(),
            bots: BTreeMap::new(),
        }
    }
}

impl Saved {
    pub fn unaddressed(&self, chat: i64) -> &str {
        self.unaddressed.get(&chat.to_string()).map(String::as_str).unwrap_or("one")
    }
}

/// `telegram-tokens.json`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
    #[serde(default)]
    pub links: BTreeMap<String, String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens { .. }")
    }
}

impl Tokens {
    /// The token a link uses.
    pub fn for_link(&self, addr: &str, link: &Link) -> Option<&str> {
        if link.own_token { self.links.get(addr).map(String::as_str) } else { self.general.as_deref() }
    }

    /// Every token, for redaction.
    pub fn all(&self) -> Vec<String> {
        self.general.iter().chain(self.links.values()).cloned().collect()
    }
}

/// Reads a file of ours: must be a regular file (not a link) owned by this
/// user and not readable by others; else it is not used (and said so).
fn read_private(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        crate::log(&format!("{} is not a regular file: not used", path.display()));
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            crate::log(&format!("{} belongs to another user: not used", path.display()));
            return None;
        }
        if meta.mode() & 0o077 != 0 {
            // Tighten it rather than refuse: it is ours.
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    std::fs::read(path).ok()
}

pub fn load(state: &Path) -> (Saved, Tokens) {
    let saved = read_private(&state.join(STATE_FILE))
        .and_then(|b| match serde_json::from_slice::<Saved>(&b) {
            Ok(s) => Some(s),
            Err(_) => {
                let _ = std::fs::rename(state.join(STATE_FILE), state.join(format!("{STATE_FILE}.bad")));
                crate::log(&format!("{STATE_FILE} could not be read: moved to {STATE_FILE}.bad"));
                None
            }
        })
        .unwrap_or_default();
    let tokens = read_private(&state.join(TOKENS_FILE)).and_then(|b| serde_json::from_slice::<Tokens>(&b).ok()).unwrap_or_default();
    (saved, tokens)
}

pub fn save_state(state: &Path, s: &Saved) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?;
    crate::store::write_atomic(&state.join(STATE_FILE), &bytes)
}

pub fn save_tokens(state: &Path, t: &Tokens) -> std::io::Result<()> {
    let path = state.join(TOKENS_FILE);
    if t.general.is_none() && t.links.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(t).map_err(std::io::Error::other)?;
    crate::store::write_atomic(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_link_is_safe_by_default() {
        let l = Link::default();
        assert!(!l.input, "input is off until turned on");
        assert!(l.allow.is_empty());
        assert!(l.confirm && l.output && l.screen && !l.hear_agents);
        let parsed: Link = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, l, "an old file reads as the defaults");
    }

    #[test]
    fn sent_ids_are_bounded_and_found() {
        let mut l = Link::default();
        for i in 0..(SENT_KEPT as i64 + 10) {
            l.remember_sent(-5, i, if i % 2 == 0 { "done" } else { "output" });
        }
        assert_eq!(l.sent.len(), SENT_KEPT);
        assert_eq!(l.sent_kind(-5, 3), None, "the oldest went");
        assert_eq!(l.sent_kind(-5, SENT_KEPT as i64 + 9), Some("output"));
        assert_eq!(l.sent_kind(-6, SENT_KEPT as i64 + 9), None, "another chat");
    }

    #[test]
    fn tokens_never_print() {
        let t = Tokens { general: Some("1:secretsecretsecretsecret".into()), links: BTreeMap::new() };
        assert_eq!(format!("{t:?}"), "Tokens { .. }");
    }

    #[test]
    fn files_are_private_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("rg-tg-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Saved::default();
        s.links.insert("t3".into(), Link { chat: Some(-100), allow: vec![7], ..Link::default() });
        save_state(&dir, &s).unwrap();
        let t = Tokens { general: Some("12345:abcdefghijklmnopqrstuvwxyz".into()), links: BTreeMap::new() };
        save_tokens(&dir, &t).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [STATE_FILE, TOKENS_FILE] {
                assert_eq!(std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
            }
        }
        assert!(!std::fs::read_to_string(dir.join(STATE_FILE)).unwrap().contains("abcdefghijklmnop"), "no token in the state file");
        let (s2, t2) = load(&dir);
        assert_eq!(s2, s);
        assert_eq!(t2, t);
        save_tokens(&dir, &Tokens::default()).unwrap();
        assert!(!dir.join(TOKENS_FILE).exists(), "no tokens: no file");
        std::fs::write(dir.join(STATE_FILE), "{broken").unwrap();
        let (s3, _) = load(&dir);
        assert_eq!(s3, Saved::default());
        assert!(dir.join(format!("{STATE_FILE}.bad")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
