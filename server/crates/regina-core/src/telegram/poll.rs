//! Input: one long poll per bot (`getUpdates`, message and reaction updates
//! only), each update decided by [`super::route`], and the messages it lets
//! through typed into their tab the way `rgn send` types.

use super::route::{self, Action};
use super::{http, out, store};
use crate::core::Core;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Telegram holds a getUpdates this long when there is nothing.
const LONG_POLL_SECS: u64 = 25;
/// Typing per tab: at most this many a minute, this far apart.
pub const TYPED_PER_MINUTE: usize = 20;
pub const TYPED_GAP: Duration = Duration::from_millis(500);

/// Who a delivery is from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Who {
    /// A person on Telegram: it counts as typing (the turn it starts is told).
    Person,
    /// Another agent (relayed): like a note between agents, it does not.
    Agent,
}

fn set_state(core: &Core, bot: i64, state: &str, error: String) {
    let mut i = core.telegram.lock();
    if let Some(r) = i.bots.get_mut(&bot) {
        r.state = state.to_string();
        r.error = error;
    }
}

/// One bot's long poll, until the core stops or the bot is no longer wanted
/// (the manager aborts it).
pub async fn poller(core: Arc<Core>, bot: i64) {
    let api = core.telegram.api();
    let mut backoff = Duration::from_secs(1);
    // The username, for mentions (a token set through rgn on an older run may lack it).
    let need_name = core.telegram.lock().username(bot).is_empty();
    let token = core.telegram.lock().token_of(bot);
    if need_name && let Some(token) = token && let Ok(me) = api.get_me(&token).await {
        let name = crate::activity::clean(me["username"].as_str().unwrap_or(""), 64);
        let mut i = core.telegram.lock();
        i.saved.bots.entry(bot.to_string()).or_default().username = name;
        i.dirty = true;
    }
    // A core handing over (`rgn server restart`) may have moved the offset on
    // disk after this one loaded it: start from whichever is further.
    let on_disk = store::load(&core.paths.state).0.bots.get(&bot.to_string()).map_or(0, |b| b.offset);
    {
        let mut i = core.telegram.lock();
        let b = i.saved.bots.entry(bot.to_string()).or_default();
        b.offset = b.offset.max(on_disk);
    }
    loop {
        if core.stopping() {
            return;
        }
        let Some(token) = core.telegram.lock().token_of(bot) else { return };
        let offset = core.telegram.lock().saved.bots.get(&bot.to_string()).map_or(0, |b| b.offset);
        let params = json!({"offset": offset, "timeout": LONG_POLL_SECS, "limit": 100, "allowed_updates": ["message", "message_reaction"]});
        match api.call(&token, "getUpdates", &params, Duration::from_secs(LONG_POLL_SECS + 15)).await {
            Ok(updates) => {
                // Stopping (a restart hands over): the next core takes these, unacted.
                if core.stopping() {
                    return;
                }
                set_state(&core, bot, "ok", String::new());
                backoff = Duration::from_secs(1);
                let list = updates.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    continue;
                }
                let next = list.iter().filter_map(|u| u["update_id"].as_i64()).max().map(|m| m + 1).unwrap_or(offset);
                // The offset is on disk before anything is acted on: at most once.
                core.telegram.lock().saved.bots.entry(bot.to_string()).or_default().offset = next;
                if super::persist(&core).await.is_err() {
                    set_state(&core, bot, "error", "cannot save the update offset: nothing is acted on".into());
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    continue;
                }
                for u in &list {
                    handle(&core, bot, u);
                }
            }
            Err(e) => {
                let (state, wait) = if e.unauthorized() {
                    ("unauthorized", Duration::from_secs(60))
                } else if e.conflict() {
                    ("conflict", Duration::from_secs(5))
                } else if let http::ApiError::Telegram { code: 429, retry_after, .. } = &e {
                    ("error", Duration::from_secs(retry_after.unwrap_or(5).clamp(1, 300)))
                } else {
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                    ("error", backoff)
                };
                set_state(&core, bot, state, e.reason());
                tokio::time::sleep(wait).await;
            }
        }
    }
}

/// Decides one update and does what it says.
pub fn handle(core: &Arc<Core>, bot: i64, u: &serde_json::Value) {
    let live = super::live_set(core);
    let actions = {
        let i = core.telegram.lock();
        let bot_of = i.bot_of();
        let usernames = i.usernames();
        let master = core.config.telegram && i.saved.enabled && i.saved.input;
        let v = route::View { saved: &i.saved, bot_of: &bot_of, usernames: &usernames, live: &live, input: master };
        route::decide(&v, bot, u, crate::store::now_ms())
    };
    for a in actions {
        match a {
            Action::Seen(c) => {
                let mut i = core.telegram.lock();
                i.saved.bots.entry(bot.to_string()).or_default().saw(c);
                i.dirty = true;
            }
            Action::HumanSpoke { chat } => out::human_spoke(&core.telegram, chat),
            Action::Deliver { addr, text, user, from_bot } => {
                if from_bot {
                    // An agent on another machine (its bot is allowed and heard): the
                    // local relay's limits apply to it too, or two machines' agents
                    // could keep each other busy without a person.
                    let Some(chat) = u["message"]["chat"]["id"].as_i64() else { continue };
                    let ok = {
                        let mut i = core.telegram.lock();
                        let r = i.relay.entry(chat).or_default();
                        out::relay_allowed(r, &format!("bot {user}"), &addr, Instant::now())
                    };
                    if !ok {
                        let mut i = core.telegram.lock();
                        let r = i.links.entry(addr).or_default();
                        r.ignored = "another agent, past the relay's limits (a person writes to start again)".into();
                        r.ignored_count += 1;
                        continue;
                    }
                }
                type_into(core, &addr, text, if from_bot { Who::Agent } else { Who::Person });
            }
            Action::Hold { addr, pending } => {
                let mut i = core.telegram.lock();
                let now = crate::store::now_ms();
                if let Some(l) = i.saved.links.get_mut(&addr) {
                    l.expire(now);
                    // One held message per sender: the newest.
                    l.pending.retain(|p| p.user != pending.user);
                    if l.pending.len() >= store::PENDING_MAX {
                        l.pending.remove(0);
                    }
                    l.pending.push(pending);
                    i.dirty = true;
                }
                let r = i.links.entry(addr).or_default();
                r.ignored = "held: a new sender waits to be allowed".into();
                r.ignored_count += 1;
            }
            Action::Mute { addr, kind, message, .. } => out::mute(core, &addr, &kind, message),
            Action::Ignore(why) => {
                // Counted on every link of this bot in the update's chat (no text kept).
                let chat = u["message"]["chat"]["id"].as_i64().or_else(|| u["message_reaction"]["chat"]["id"].as_i64());
                let mut i = core.telegram.lock();
                let bot_of = i.bot_of();
                let addrs: Vec<String> = i.saved.links.iter().filter(|(a, l)| l.chat == chat && chat.is_some() && bot_of.get(*a) == Some(&bot)).map(|(a, _)| a.clone()).collect();
                for a in addrs {
                    let r = i.links.entry(a).or_default();
                    r.ignored = why.to_string();
                    r.ignored_count += 1;
                }
            }
        }
    }
}

/// Whether anything from Telegram may be typed into `addr` now: every
/// switch on (config.toml, Settings, the tab's input) and, for another
/// agent's words, the tab hears the other agents. Checked when a message is
/// let through and again right before it is typed (a held message allowed
/// later, a delivery that waited for a draft).
pub fn may_type(core: &Core, i: &super::Inner, addr: &str, who: Who) -> bool {
    core.config.telegram && i.saved.enabled && i.saved.input && i.saved.links.get(addr).is_some_and(|l| l.input && (who == Who::Person || l.hear_agents))
}

/// Types `text` into a tab (rate limited, one at a time per tab), as
/// `rgn send` does: after a person's draft, bracketed paste when asked for,
/// then Enter unless the text ends with `\`.
pub fn type_into(core: &Arc<Core>, addr: &str, text: String, who: Who) {
    let lock = {
        let mut i = core.telegram.lock();
        if !may_type(core, &i, addr, who) {
            let r = i.links.entry(addr.to_string()).or_default();
            r.ignored = "input is off for this tab".into();
            r.ignored_count += 1;
            return;
        }
        let r = i.links.entry(addr.to_string()).or_default();
        let now = Instant::now();
        while r.typed.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
            r.typed.pop_front();
        }
        if r.typed.len() >= TYPED_PER_MINUTE || r.typed.back().is_some_and(|t| now.duration_since(*t) < TYPED_GAP) {
            r.ignored = "too many messages: slow down".into();
            r.ignored_count += 1;
            return;
        }
        r.typed.push_back(now);
        r.typing.clone()
    };
    let Ok(t) = core.find(addr) else { return };
    let core = core.clone();
    let addr = addr.to_string();
    tokio::spawn(async move {
        let _one = lock.lock().await;
        if let Err(e) = crate::api::agent::gate(None, &core, &t).await {
            core.telegram.lock().links.entry(addr).or_default().error = format!("typing: {}", e.message);
            return;
        }
        // The wait for a draft can be long: a switch turned off meanwhile wins.
        if !may_type(&core, &core.telegram.lock(), &addr, who) {
            return;
        }
        if who == Who::Person {
            t.lock().rec.touch();
        }
        let (body, enter) = route::submit_form(&text);
        if let Err(e) = crate::api::agent::deliver_with(&t, &body, enter).await {
            core.telegram.lock().links.entry(addr).or_default().error = format!("typing: {}", e.message);
        }
    });
}
