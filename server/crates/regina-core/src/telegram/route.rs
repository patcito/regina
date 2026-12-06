//! What one Telegram update means, decided without I/O: which tab it is for,
//! whether its sender may type there, a held new sender, a ⛔. Every check of
//! docs/telegram-bridge.md, "Who can type into your terminal", lives here so
//! that it can be tested update by update. Anything not positively allowed is
//! ignored.

use super::store::{Link, Pending, Saved, SeenChat};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The longest message typed (Telegram's own limit).
pub const TEXT_MAX: usize = 4096;

/// What the router needs to know about this core's links.
pub struct View<'a> {
    pub saved: &'a Saved,
    /// Each link's bot (the id of the token it uses), for links with a token.
    pub bot_of: &'a BTreeMap<String, i64>,
    /// This core's bots: id → username (lowercase, without `@`).
    pub usernames: &'a HashMap<i64, String>,
    /// Live terminals (only they take input).
    pub live: &'a BTreeSet<String>,
    /// Input allowed at all (config.toml and Settings).
    pub input: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// A chat this bot saw (for the picker).
    Seen(SeenChat),
    /// Type `text` into the tab.
    Deliver { addr: String, text: String, user: i64, from_bot: bool },
    /// A new sender: hold the message until allowed.
    Hold { addr: String, pending: Pending },
    /// ⛔ on (or in reply to) the tab's message: turn its kind off.
    Mute { addr: String, kind: String, chat: i64, message: i64 },
    /// An allowed person wrote in this chat (the relay's budget starts again).
    HumanSpoke { chat: i64 },
    /// Nothing, and why (counted in the status, never logged with text).
    Ignore(&'static str),
}

/// The emoji that mean "don't send this kind again", as a reaction or a reply.
pub fn is_stop(s: &str) -> bool {
    let t = s.trim().trim_end_matches('\u{fe0f}');
    t == "⛔" || t == "👎"
}

fn i(v: &Value) -> Option<i64> {
    v.as_i64()
}

/// Bot usernames a message mentions (`@…bot`, also a command meant for one,
/// `/cmd@…bot`), lowercase, without `@`.
fn mentioned_bots(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || ",;:!?()[]".contains(c))
        .filter_map(|w| w.strip_prefix('@').or_else(|| w.strip_prefix('/').and_then(|c| c.split_once('@')).map(|(_, b)| b)))
        .map(|w| w.trim_end_matches(['.', '\'', '"']).to_lowercase())
        .filter(|w| w.len() >= 4 && w.ends_with("bot") && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .collect()
}

/// Takes every `@username` out of the text (any case), and the space around it.
fn strip_mention(text: &str, username: &str) -> String {
    let needle = format!("@{username}");
    let lower = text.to_lowercase();
    // Lowercasing keeps byte offsets only for ASCII: fall back to the text as is.
    if lower.len() != text.len() {
        return text.trim().to_string();
    }
    let mut out = String::new();
    let mut at = 0;
    while let Some(p) = lower[at..].find(&needle) {
        let s = at + p;
        let e = s + needle.len();
        let boundary = lower[e..].chars().next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        out.push_str(&text[at..s]);
        if !boundary {
            out.push_str(&text[s..e]);
        }
        at = e;
    }
    out.push_str(&text[at..]);
    let out = out.trim().trim_start_matches([',', ':']).trim();
    out.to_string()
}

/// A message's text as typed: control characters other than newline and tab
/// taken out (a message is text, never keys), and a trailing `\` means no
/// Enter (`\\` is one `\` and Enter).
pub fn submit_form(text: &str) -> (String, bool) {
    let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
    let text = text.as_str();
    if let Some(t) = text.strip_suffix("\\\\") {
        return (format!("{t}\\"), true);
    }
    match text.strip_suffix('\\') {
        Some(t) => (t.to_string(), false),
        None => (text.to_string(), true),
    }
}

fn name_of(from: &Value) -> String {
    let first = from["first_name"].as_str().unwrap_or("");
    let last = from["last_name"].as_str().unwrap_or("");
    let user = from["username"].as_str().map(|u| format!(" @{u}")).unwrap_or_default();
    crate::activity::clean(&format!("{first} {last}{user}"), 80)
}

/// The links this bot serves in this chat.
fn links_in<'a>(v: &'a View, bot: i64, chat: i64) -> Vec<(&'a String, &'a Link)> {
    v.saved.links.iter().filter(|(a, l)| l.chat == Some(chat) && v.bot_of.get(*a) == Some(&bot)).collect()
}

fn takes_input(v: &View, addr: &str, l: &Link) -> bool {
    v.input && l.input && v.live.contains(addr) && (!l.allow.is_empty() || l.confirm)
}

/// The tab that sent message `id` in `chat`, among these links.
fn sender_of<'a>(links: &[(&'a String, &'a Link)], chat: i64, id: i64) -> Option<(&'a String, String)> {
    links.iter().find_map(|(a, l)| l.sent_kind(chat, id).map(|k| (*a, k.to_string())))
}

/// Decides one update seen by `bot`.
pub fn decide(v: &View, bot: i64, u: &Value, now: u64) -> Vec<Action> {
    if let Some(r) = u.get("message_reaction") {
        return reaction(v, bot, r);
    }
    let Some(m) = u.get("message") else {
        // Edits, channel posts, business messages, anything else.
        return vec![Action::Ignore("not a new message")];
    };
    let Some(chat) = i(&m["chat"]["id"]) else { return vec![Action::Ignore("no chat")] };
    let mut out = vec![Action::Seen(SeenChat {
        id: chat,
        title: crate::activity::clean(m["chat"]["title"].as_str().or(m["chat"]["first_name"].as_str()).unwrap_or(""), 120),
        kind: crate::activity::clean(m["chat"]["type"].as_str().unwrap_or(""), 20),
        ms: now,
    })];
    let links = links_in(v, bot, chat);
    if links.is_empty() {
        out.push(Action::Ignore("not a linked chat"));
        return out;
    }
    let from = &m["from"];
    let Some(user) = i(&from["id"]) else {
        out.push(Action::Ignore("no sender"));
        return out;
    };
    if m.get("sender_chat").is_some_and(|c| !c.is_null())
        || m.get("forward_origin").is_some_and(|c| !c.is_null())
        || m.get("forward_from").is_some_and(|c| !c.is_null())
        || m.get("forward_date").is_some_and(|c| !c.is_null())
        || m.get("via_bot").is_some_and(|c| !c.is_null())
        || m["is_automatic_forward"] == true
        || m.get("sender_business_bot").is_some_and(|c| !c.is_null())
    {
        out.push(Action::Ignore("forwarded or not sent by a person"));
        return out;
    }
    let from_bot = from["is_bot"] == true;
    if from_bot && v.usernames.contains_key(&user) {
        out.push(Action::Ignore("a bot of this core (relayed locally)"));
        return out;
    }
    let Some(text) = m["text"].as_str() else {
        out.push(Action::Ignore("not text"));
        return out;
    };
    if text.trim().is_empty() || text.chars().map(char::len_utf16).sum::<usize>() > TEXT_MAX {
        out.push(Action::Ignore("empty or too long"));
        return out;
    }
    let allowed_anywhere = links.iter().any(|(_, l)| l.allow.contains(&user));
    if allowed_anywhere && !from_bot {
        out.push(Action::HumanSpoke { chat });
    }
    let reply = &m["reply_to_message"];
    let reply_id = i(&reply["message_id"]);
    let reply_to_us = reply_id.is_some() && i(&reply["from"]["id"]) == Some(bot);

    // ⛔ in reply to one of our messages.
    if is_stop(text) && reply_to_us {
        let id = reply_id.unwrap_or_default();
        match sender_of(&links, chat, id) {
            Some((addr, kind)) if v.saved.links[addr].allow.contains(&user) => {
                out.push(Action::Mute { addr: addr.clone(), kind, chat, message: id });
            }
            Some(_) => out.push(Action::Ignore("⛔ from someone not allowed")),
            None => out.push(Action::Ignore("⛔ on a message this core no longer knows")),
        }
        return out;
    }

    // Who it is for.
    let ours = v.usernames.get(&bot).cloned().unwrap_or_default();
    let mentions = mentioned_bots(text);
    let (targets, text): (Vec<&String>, String) = if !mentions.is_empty() {
        if ours.is_empty() || !mentions.contains(&ours) {
            out.push(Action::Ignore("for another bot"));
            return out;
        }
        if links.len() > 1 {
            out.push(Action::Ignore("this bot serves several tabs here: reply to the tab's message"));
            return out;
        }
        (vec![links[0].0], strip_mention(text, &ours))
    } else if reply_id.is_some() && i(&reply["from"]["id"]).is_some() && reply["from"]["is_bot"] == true {
        if !reply_to_us {
            out.push(Action::Ignore("a reply to another bot"));
            return out;
        }
        match sender_of(&links, chat, reply_id.unwrap_or_default()) {
            Some((a, _)) => (vec![a], text.to_string()),
            None if links.len() == 1 => (vec![links[0].0], text.to_string()),
            None => {
                out.push(Action::Ignore("a reply to a message this core no longer knows"));
                return out;
            }
        }
    } else {
        match v.saved.unaddressed(chat) {
            "all" => (links.iter().filter(|(a, l)| takes_input(v, a, l)).map(|(a, _)| *a).collect(), text.to_string()),
            "none" => {
                out.push(Action::Ignore("not addressed (mention a bot or reply to it)"));
                return out;
            }
            _ => {
                // Every tab of this core that takes input in this chat, whatever its bot.
                let all: Vec<&String> = v.saved.links.iter().filter(|(a, l)| l.chat == Some(chat) && v.bot_of.contains_key(*a) && takes_input(v, a, l)).map(|(a, _)| a).collect();
                match all[..] {
                    [] => {
                        out.push(Action::Ignore("no tab takes input here"));
                        return out;
                    }
                    [only] if links.iter().any(|(a, _)| *a == only) => (vec![only], text.to_string()),
                    [_] => {
                        out.push(Action::Ignore("for another bot's tab"));
                        return out;
                    }
                    _ => {
                        out.push(Action::Ignore("not addressed, and several tabs take input here"));
                        return out;
                    }
                }
            }
        }
    };
    if text.trim().is_empty() {
        out.push(Action::Ignore("only a mention"));
        return out;
    }
    for addr in targets {
        let l = &v.saved.links[addr];
        if !takes_input(v, addr, l) {
            out.push(Action::Ignore("input is off for this tab"));
            continue;
        }
        if from_bot {
            if l.hear_agents && l.allow.contains(&user) {
                out.push(Action::Deliver { addr: addr.clone(), text: text.clone(), user, from_bot: true });
            } else {
                out.push(Action::Ignore("a bot (not heard by this tab)"));
            }
            continue;
        }
        if l.allow.contains(&user) {
            out.push(Action::Deliver { addr: addr.clone(), text: text.clone(), user, from_bot: false });
        } else if l.refused.contains(&user) {
            out.push(Action::Ignore("a refused sender"));
        } else if l.confirm {
            out.push(Action::Hold { addr: addr.clone(), pending: Pending { user, name: name_of(from), text: text.clone(), ms: now } });
        } else {
            out.push(Action::Ignore("a sender who is not allowed"));
        }
    }
    out
}

/// A reaction update: ⛔ (or 👎) newly set on one of our messages, by an allowed person.
fn reaction(v: &View, bot: i64, r: &Value) -> Vec<Action> {
    let (Some(chat), Some(id)) = (i(&r["chat"]["id"]), i(&r["message_id"])) else { return vec![Action::Ignore("no chat")] };
    let Some(user) = i(&r["user"]["id"]) else { return vec![Action::Ignore("an anonymous reaction")] };
    let has = |k: &str| r[k].as_array().into_iter().flatten().any(|x| x["type"] == "emoji" && x["emoji"].as_str().is_some_and(is_stop));
    if !has("new_reaction") || has("old_reaction") {
        return vec![Action::Ignore("not a new ⛔")];
    }
    let links = links_in(v, bot, chat);
    match sender_of(&links, chat, id) {
        Some((addr, kind)) if v.saved.links[addr].allow.contains(&user) => vec![Action::Mute { addr: addr.clone(), kind, chat, message: id }],
        Some(_) => vec![Action::Ignore("⛔ from someone not allowed")],
        None => vec![Action::Ignore("a reaction to a message this core does not know")],
    }
}

#[cfg(test)]
mod tests;
