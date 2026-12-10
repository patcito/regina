//! Output: what a linked tab says, from the core's own events (the same
//! structured signals the notifications read) and, with Screen text on, the
//! terminal's new lines once it goes quiet; queued per bot and paced to
//! Telegram's limits. Also the local relay between two tabs' agents.

use super::text::{self, Body};
use super::{Bridge, http, poll, store};
use crate::core::Core;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A finish waits this long for its words (a hook's Stop comes after the status).
const DONE_WAIT: Duration = Duration::from_millis(1500);
const WAIT_WAIT: Duration = Duration::from_millis(700);
/// Screen text goes once output stopped this long, or after this much steady output.
const QUIET: Duration = Duration::from_secs(2);
const STEADY: Duration = Duration::from_secs(30);
/// Scrollback rows looked at, on top of the screen.
const HISTORY_ROWS: u32 = 300;
/// Messages waiting per tab.
const QUEUE_PER_LINK: usize = 50;
/// Pacing per chat: Telegram's group limits.
const CHAT_GAP: Duration = Duration::from_millis(1050);
const CHAT_PER_MINUTE: usize = 20;
/// The relay's limits (docs/telegram-bridge.md, "Two agents in one group").
pub const RELAY_AFTER_HUMAN: Duration = Duration::from_secs(600);
pub const RELAY_MAX: u32 = 8;
pub const RELAY_PAIR_GAP: Duration = Duration::from_secs(10);
/// The kinds the relay carries (an agent's own words, never screen text).
const RELAYED: &[&str] = &["done", "waiting", "error", "message"];

/// An event about a linked tab.
pub struct Tapped {
    pub ty: String,
    pub addr: String,
    pub data: Value,
}

/// A message waiting to go.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub addr: String,
    pub chat: i64,
    pub kind: String,
    pub body: Body,
    /// The agent's words, for the relay (when the kind is relayed).
    pub words: Option<String>,
    pub reply_to: Option<i64>,
    pub tries: u32,
}

/// What the manager remembers of one linked tab.
#[derive(Default)]
struct Watch {
    notice_seq: u64,
    blocked: bool,
    waiting_told: bool,
    done_at: Option<(Instant, u64)>,
    error_at: Option<(Instant, u64)>,
    wait_at: Option<Instant>,
    told_turn: u64,
    screen_prev: Option<Vec<String>>,
    seen_output: Option<Instant>,
    dirty_since: Option<Instant>,
}

/// The manager: events in, messages out; starts and stops each bot's tasks.
pub async fn manager(core: Arc<Core>, mut rx: tokio::sync::mpsc::Receiver<Tapped>) {
    let mut watches: HashMap<String, Watch> = HashMap::new();
    let mut last_save = Instant::now();
    reconcile(&core);
    loop {
        if core.stopping() {
            return;
        }
        // Timers and screen text need a look 4 times a second, only while a tab is linked.
        let tick = if core.telegram.lock().saved.links.is_empty() { Duration::from_secs(3600) } else { Duration::from_millis(250) };
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(ev) => on_event(&core, &mut watches, ev),
                None => return,
            },
            _ = core.telegram.wake.notified() => reconcile(&core),
            _ = tokio::time::sleep(tick) => {}
        }
        timers(&core, &mut watches);
        let dirty = core.telegram.lock().dirty;
        if dirty && last_save.elapsed() >= Duration::from_secs(1) {
            last_save = Instant::now();
            let _ = super::save_now(&core).await;
        }
    }
}

/// Starts the bots that should run, stops the others (and restarts one whose token changed).
pub fn reconcile(core: &Arc<Core>) {
    let b = &core.telegram;
    let mut i = b.lock();
    let wanted = i.wanted_bots();
    let stale: Vec<i64> = i.bots.iter().filter(|(id, r)| wanted.get(id) != Some(&r.token)).map(|(id, _)| *id).collect();
    for id in stale {
        if let Some(r) = i.bots.remove(&id) {
            if let Some(h) = r.poller {
                h.abort();
            }
            if let Some(h) = r.sender {
                h.abort();
            }
        }
    }
    for (id, token) in wanted {
        if i.bots.contains_key(&id) {
            continue;
        }
        let run = super::BotRun { state: "starting".into(), token, ..Default::default() };
        let wake = run.wake.clone();
        i.bots.insert(id, run);
        let poller = tokio::spawn(poll::poller(core.clone(), id));
        let sender = tokio::spawn(sender(core.clone(), id, wake));
        if let Some(r) = i.bots.get_mut(&id) {
            r.poller = Some(poller);
            r.sender = Some(sender);
        }
    }
}

fn notice_seq(core: &Core, addr: &str) -> u64 {
    core.find(addr).map(|t| t.lock().rec.activity.notice.as_ref().map_or(0, |n| n.seq)).unwrap_or(0)
}

fn on_event(core: &Arc<Core>, watches: &mut HashMap<String, Watch>, ev: Tapped) {
    if ev.ty == "removed" {
        watches.remove(&ev.addr);
        super::forget(&core.telegram, &ev.addr);
        return;
    }
    let now = Instant::now();
    let w = watches.entry(ev.addr.clone()).or_insert_with(|| Watch { notice_seq: notice_seq(core, &ev.addr), ..Watch::default() });
    match ev.ty.as_str() {
        "turn" => {
            let turn = ev.data["turn"].as_u64().unwrap_or(0);
            match ev.data["state"].as_str() {
                Some("done") if turn > w.told_turn => w.done_at = Some((now + DONE_WAIT, turn)),
                Some("error") if turn > w.told_turn => w.error_at = Some((now + DONE_WAIT, turn)),
                _ => {}
            }
        }
        "status" => {
            let blocked = ev.data["status"]["state"] == "blocked";
            if blocked && !w.blocked {
                w.blocked = true;
                w.waiting_told = false;
                w.wait_at = Some(now + WAIT_WAIT);
            } else if !blocked {
                w.blocked = false;
                w.wait_at = None;
            }
        }
        "activity" => {
            let n = &ev.data["activity"]["notice"];
            let seq = n["seq"].as_u64().unwrap_or(0);
            if seq <= w.notice_seq {
                return;
            }
            w.notice_seq = seq;
            let (title, body) = (n["title"].as_str().unwrap_or(""), n["body"].as_str().unwrap_or(""));
            let words = [title, body].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(": ");
            let tab = super::tab_name(core, &ev.addr);
            match n["kind"].as_str().unwrap_or("") {
                "done" => {
                    // A hook's finish counts only where no status is reported (else the status told it).
                    let (reported, turn) = core
                        .find(&ev.addr)
                        .map(|t| {
                            let st = t.lock();
                            (st.rec.reported, st.rec.turn)
                        })
                        .unwrap_or((true, 0));
                    if !reported && n["unasked"] != true && w.done_at.is_none() {
                        w.done_at = Some((now + DONE_WAIT, turn.max(w.told_turn + 1)));
                    }
                }
                "waiting" => {
                    if w.blocked && w.waiting_told {
                        return;
                    }
                    if w.blocked {
                        w.waiting_told = true;
                        w.wait_at = None;
                    }
                    let why = if body.is_empty() { title } else { body };
                    queue(core, &ev.addr, "waiting", &format!("✋ {tab} needs you{}", if why.is_empty() { String::new() } else { format!(": {why}") }), Some(why.to_string()));
                }
                "error" => queue(core, &ev.addr, "error", &format!("❌ {tab}{}", if words.is_empty() { ": failed".to_string() } else { format!(": {words}") }), Some(words)),
                "command" => {
                    let exit = n["exit"].as_i64().map(|c| format!(" (exit {c})")).unwrap_or_default();
                    let secs = n["secs"].as_u64().map(|s| format!(" after {s} s")).unwrap_or_default();
                    queue(core, &ev.addr, "command", &format!("⏱ {tab}: command ended{exit}{secs}"), None);
                }
                _ => match n["urgency"].as_u64() {
                    Some(0) => {}
                    Some(2) => queue(core, &ev.addr, "urgent", &format!("🚨 {tab}: {words}"), Some(words)),
                    _ => queue(core, &ev.addr, "message", &format!("💬 {tab}: {words}"), Some(words)),
                },
            }
        }
        "finished" => {
            flush_screen(core, &ev.addr, w, true);
            let how = match (ev.data["exit_code"].as_i64(), ev.data["signal"].as_i64()) {
                (Some(c), _) => format!("exit {c}"),
                (_, Some(s)) => format!("signal {s}"),
                _ => ev.data["reason"].as_str().unwrap_or("ended").to_string(),
            };
            let tab = super::tab_name(core, &ev.addr);
            queue(core, &ev.addr, "ended", &format!("⏹ {tab} ended ({how})"), None);
        }
        _ => {}
    }
}

fn timers(core: &Arc<Core>, watches: &mut HashMap<String, Watch>) {
    let now = Instant::now();
    let linked: Vec<String> = core.telegram.lock().saved.links.keys().cloned().collect();
    watches.retain(|a, _| linked.contains(a));
    for addr in linked {
        let w = watches.entry(addr.clone()).or_insert_with(|| Watch { notice_seq: notice_seq(core, &addr), ..Watch::default() });
        if let Some((at, turn)) = w.done_at
            && now >= at
        {
            w.done_at = None;
            w.told_turn = w.told_turn.max(turn);
            flush_screen(core, &addr, w, true);
            let (unasked, summary) = core.find(&addr).map(|t| {
                let st = t.lock();
                (st.rec.activity.unasked_turn == turn && turn > 0, st.rec.activity.summary.clone())
            }).unwrap_or((false, String::new()));
            if !unasked {
                let tab = super::tab_name(core, &addr);
                let line = if summary.is_empty() { format!("✅ {tab} finished") } else { format!("✅ {tab} finished: {summary}") };
                queue(core, &addr, "done", &line, Some(summary));
            }
        }
        if let Some((at, turn)) = w.error_at
            && now >= at
        {
            w.error_at = None;
            w.told_turn = w.told_turn.max(turn);
            flush_screen(core, &addr, w, true);
            let summary = core.find(&addr).map(|t| t.lock().rec.activity.summary.clone()).unwrap_or_default();
            let tab = super::tab_name(core, &addr);
            queue(core, &addr, "error", &format!("❌ {tab} failed{}", if summary.is_empty() { String::new() } else { format!(": {summary}") }), Some(summary));
        }
        if let Some(at) = w.wait_at
            && now >= at
        {
            w.wait_at = None;
            if w.blocked && !w.waiting_told {
                w.waiting_told = true;
                let why = core.find(&addr).map(|t| t.lock().rec.activity.waiting.clone()).unwrap_or_default();
                let tab = super::tab_name(core, &addr);
                queue(core, &addr, "waiting", &format!("✋ {tab} needs you{}", if why.is_empty() { String::new() } else { format!(": {why}") }), Some(why));
            }
        }
        flush_screen(core, &addr, w, false);
    }
}

/// Screen text: when the output went quiet (or ran steadily for a while, or
/// `now` at a turn's end), the new lines since the last look go out. The
/// first look is the baseline and sends nothing.
fn flush_screen(core: &Arc<Core>, addr: &str, w: &mut Watch, now_too: bool) {
    let wants = {
        let i = core.telegram.lock();
        i.saved.enabled && i.saved.links.get(addr).is_some_and(|l| l.output && l.screen && l.chat.is_some() && !l.muted("output"))
    };
    if !wants {
        w.screen_prev = None;
        return;
    }
    let Ok(t) = core.find(addr) else { return };
    let last = t.lock().last_output;
    let now = Instant::now();
    if w.screen_prev.is_some() {
        if w.seen_output != Some(last) {
            w.seen_output = Some(last);
            w.dirty_since.get_or_insert(now);
        }
        let Some(since) = w.dirty_since else { return };
        if !now_too && now.duration_since(last) < QUIET && now.duration_since(since) < STEADY {
            return;
        }
    }
    let lines = t.lock().screen.as_ref().map(|s| s.tail_text(HISTORY_ROWS)).unwrap_or_default();
    w.dirty_since = None;
    w.seen_output = Some(last);
    let Some(prev) = w.screen_prev.replace(lines.clone()) else { return };
    let new = text::new_lines(&prev, &lines);
    if new.is_empty() {
        return;
    }
    let tab = super::tab_name(core, addr);
    let redactor = core.telegram.lock().redactor.clone();
    let body = redactor.apply(&new.join("\n"));
    for m in text::screen_messages(&format!("🖥 {tab}"), &body) {
        push(core, addr, "output", m, None, None);
    }
}

/// Queues a plain message of `kind` for the tab (redacted, unless muted or off).
pub fn queue(core: &Arc<Core>, addr: &str, kind: &str, line: &str, words: Option<String>) {
    let redactor = core.telegram.lock().redactor.clone();
    let line = redactor.apply(line);
    let words = words.map(|w| redactor.apply(&w)).filter(|w| !w.is_empty());
    push(core, addr, kind, text::plain(&line), words, None);
}

/// Puts one message on its bot's queue, if the tab sends this kind.
pub fn push(core: &Arc<Core>, addr: &str, kind: &str, body: Body, words: Option<String>, reply_to: Option<i64>) {
    let mut i = core.telegram.lock();
    if !i.saved.enabled {
        return;
    }
    let Some(l) = i.saved.links.get(addr) else { return };
    let Some(chat) = l.chat else { return };
    let notice = kind == "notice";
    if !notice && (!l.output || l.muted(kind)) {
        return;
    }
    let Some(bot) = i.tokens.for_link(addr, l).and_then(http::bot_id) else { return };
    let words = words.filter(|_| RELAYED.contains(&kind));
    let Some(run) = i.bots.get_mut(&bot) else { return };
    let mine = run.queue.iter().filter(|o| o.addr == addr).count();
    let mut dropped = 0;
    if mine >= QUEUE_PER_LINK {
        // Screen text goes first, then the oldest.
        let pos = run.queue.iter().position(|o| o.addr == addr && o.kind == "output").or_else(|| run.queue.iter().position(|o| o.addr == addr));
        if let Some(p) = pos {
            run.queue.remove(p);
            dropped = 1;
        }
    }
    run.queue.push_back(Outgoing { addr: addr.to_string(), chat, kind: kind.to_string(), body, words, reply_to, tries: 0 });
    run.wake.notify_one();
    if dropped > 0 {
        i.links.entry(addr.to_string()).or_default().dropped += dropped;
    }
}

/// One bot's sender: takes its queue in order, paced per chat.
pub async fn sender(core: Arc<Core>, bot: i64, wake: Arc<tokio::sync::Notify>) {
    let api = core.telegram.api();
    let mut sent_at: HashMap<i64, VecDeque<Instant>> = HashMap::new();
    loop {
        if core.stopping() {
            return;
        }
        let next = {
            let mut i = core.telegram.lock();
            i.bots.get_mut(&bot).and_then(|r| r.queue.pop_front())
        };
        let Some(mut o) = next else {
            wake.notified().await;
            continue;
        };
        // Pace: one a second per chat, 20 a minute.
        let times = sent_at.entry(o.chat).or_default();
        while times.front().is_some_and(|t| t.elapsed() >= Duration::from_secs(60)) {
            times.pop_front();
        }
        let mut wait = Duration::ZERO;
        if let Some(last) = times.back() {
            wait = wait.max(CHAT_GAP.saturating_sub(last.elapsed()));
        }
        if times.len() >= CHAT_PER_MINUTE
            && let Some(first) = times.front()
        {
            wait = wait.max(Duration::from_secs(60).saturating_sub(first.elapsed()));
        }
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        // Looked at again now, not when it was queued: a switch turned off, a
        // kind muted, a link cleared or moved to another chat, or another bot
        // since, and it never goes.
        let token = {
            let i = core.telegram.lock();
            if !still_wanted(&i, bot, &o) {
                continue;
            }
            i.token_of(bot)
        };
        let Some(token) = token else { continue };
        // A note about dropped messages rides on the next one.
        let dropped = std::mem::take(&mut core.telegram.lock().links.entry(o.addr.clone()).or_default().dropped);
        if dropped > 0 {
            o.body = match o.body {
                Body::Plain(t) => text::plain(&format!("({dropped} earlier messages dropped)\n{t}")),
                Body::Html(h) => Body::Html(format!("<i>({dropped} earlier messages dropped)</i>\n{h}")),
                f => f,
            };
        }
        let reply = o.reply_to.map(|r| json!({"message_id": r, "allow_sending_without_reply": true}));
        let r = match &o.body {
            Body::Plain(t) => {
                let mut p = json!({"chat_id": o.chat, "text": t, "link_preview_options": {"is_disabled": true}});
                if let Some(r) = &reply {
                    p["reply_parameters"] = r.clone();
                }
                api.call(&token, "sendMessage", &p, Duration::from_secs(30)).await
            }
            Body::Html(h) => {
                let mut p = json!({"chat_id": o.chat, "text": h, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}});
                if let Some(r) = &reply {
                    p["reply_parameters"] = r.clone();
                }
                api.call(&token, "sendMessage", &p, Duration::from_secs(30)).await
            }
            Body::File { name, bytes, caption } => api.send_document(&token, o.chat, name, bytes, caption, o.reply_to).await,
        };
        sent_at.entry(o.chat).or_default().push_back(Instant::now());
        match r {
            Ok(m) => {
                let id = m["message_id"].as_i64();
                {
                    let mut i = core.telegram.lock();
                    if let (Some(id), Some(l)) = (id, i.saved.links.get_mut(&o.addr)) {
                        l.remember_sent(o.chat, id, &o.kind);
                        i.dirty = true;
                    }
                    if let Some(lr) = i.links.get_mut(&o.addr) {
                        lr.error.clear();
                    }
                }
                if let Some(words) = &o.words {
                    relay(&core, &o.addr, o.chat, bot, words);
                }
            }
            Err(e) => {
                let retry = match &e {
                    http::ApiError::Telegram { code: 429, retry_after, .. } => Some(Duration::from_secs(retry_after.unwrap_or(5).clamp(1, 300))),
                    http::ApiError::Network(_) if o.tries < 3 => Some(Duration::from_secs(2u64 << o.tries)),
                    _ => None,
                };
                {
                    let mut i = core.telegram.lock();
                    i.links.entry(o.addr.clone()).or_default().error = format!("sending: {}", e.reason());
                }
                if let Some(d) = retry {
                    o.tries += 1;
                    tokio::time::sleep(d).await;
                    if let Some(r) = core.telegram.lock().bots.get_mut(&bot) {
                        r.queue.push_front(o);
                    }
                }
            }
        }
    }
}

/// Whether a queued message may still go to its chat through `bot`: the
/// bridge on, the tab still linked to that chat with that bot, and its kind
/// still sent (a notice answers the user, it is never muted).
pub fn still_wanted(i: &super::Inner, bot: i64, o: &Outgoing) -> bool {
    if !i.saved.enabled {
        return false;
    }
    let Some(l) = i.saved.links.get(&o.addr) else { return false };
    if l.chat != Some(o.chat) || i.tokens.for_link(&o.addr, l).and_then(http::bot_id) != Some(bot) {
        return false;
    }
    o.kind == "notice" || (l.output && !l.muted(&o.kind))
}

/// The local relay: what `from` said goes to the other tabs of this core in
/// that chat that hear the other agents, within the loop limits.
pub fn relay(core: &Arc<Core>, from: &str, chat: i64, from_bot: i64, words: &str) {
    let live = super::live_set(core);
    let targets: Vec<String> = {
        let mut i = core.telegram.lock();
        let master = core.config.telegram && i.saved.enabled && i.saved.input;
        let bot_of = i.bot_of();
        let cands: Vec<String> = i
            .saved
            .links
            .iter()
            .filter(|(a, l)| {
                a.as_str() != from
                    && l.chat == Some(chat)
                    && l.hear_agents
                    && l.input
                    && master
                    && live.contains(a.as_str())
                    && bot_of.get(a.as_str()).is_some_and(|b| *b != from_bot)
            })
            .map(|(a, _)| a.clone())
            .collect();
        let now = Instant::now();
        let r = i.relay.entry(chat).or_default();
        cands.into_iter().filter(|to| relay_allowed(r, from, to, now)).collect::<Vec<_>>()
    };
    if targets.is_empty() {
        return;
    }
    let username = core.telegram.lock().username(from_bot);
    let who = if username.is_empty() { format!("bot {from_bot}") } else { format!("@{username}") };
    let text = format!("<regina from=\"telegram {who}\">{}</regina>", strip_closing(words));
    for to in targets {
        poll::type_into(core, &to, text.clone(), poll::Who::Agent);
    }
}

/// The words without any `</regina>`, also one that taking another out would
/// leave behind (`</reg</regina>ina>`): relayed words cannot close the wrapper.
fn strip_closing(words: &str) -> String {
    let mut s = words.to_string();
    while s.contains("</regina>") {
        s = s.replace("</regina>", "");
    }
    s
}

/// Whether one relay `from` → `to` may go now, counting it when it does: a
/// person wrote in the chat within [`RELAY_AFTER_HUMAN`], fewer than
/// [`RELAY_MAX`] relays since, and none for this pair in [`RELAY_PAIR_GAP`].
pub fn relay_allowed(r: &mut super::Relay, from: &str, to: &str, now: Instant) -> bool {
    if r.human_at.is_none_or(|h| now.saturating_duration_since(h) > RELAY_AFTER_HUMAN) || r.since_human >= RELAY_MAX {
        return false;
    }
    let key = (from.to_string(), to.to_string());
    if r.pairs.get(&key).is_some_and(|t| now.saturating_duration_since(*t) < RELAY_PAIR_GAP) {
        return false;
    }
    r.pairs.insert(key, now);
    r.since_human += 1;
    true
}

/// A person wrote in `chat`: the relay may go on.
pub fn human_spoke(b: &Bridge, chat: i64) {
    let mut i = b.lock();
    let r = i.relay.entry(chat).or_default();
    r.human_at = Some(Instant::now());
    r.since_human = 0;
}

/// Telegram's reply to a ⛔: one line naming what was turned off.
pub fn mute(core: &Arc<Core>, addr: &str, kind: &str, message: i64) {
    if !store::KINDS.contains(&kind) {
        return;
    }
    let changed = super::with_link(&core.telegram, addr, |l| {
        if l.muted(kind) {
            false
        } else {
            l.muted.push(kind.to_string());
            true
        }
    });
    if changed {
        let tab = super::tab_name(core, addr);
        push(core, addr, "notice", text::plain(&format!("⛔ {tab} will not send \"{kind}\" messages any more. Turn them back on in Regina: right-click the tab, Telegram…")), None, Some(message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_message_is_looked_at_again_before_it_goes() {
        const TOKEN: &str = "111111:FAKE-token-for-tests-AAAAAAAAAAAAAAAA";
        let mut i = super::super::Inner::default();
        i.tokens.general = Some(TOKEN.into());
        i.saved.links.insert("t1".into(), store::Link { chat: Some(-100), ..store::Link::default() });
        let o = |kind: &str, chat: i64| Outgoing { addr: "t1".into(), chat, kind: kind.into(), body: text::plain("x"), words: None, reply_to: None, tries: 0 };
        assert!(still_wanted(&i, 111111, &o("done", -100)));
        assert!(!still_wanted(&i, 222222, &o("done", -100)), "another bot");
        assert!(!still_wanted(&i, 111111, &o("done", -200)), "the link moved to another chat");
        i.saved.links.get_mut("t1").unwrap().muted.push("done".into());
        assert!(!still_wanted(&i, 111111, &o("done", -100)), "muted since");
        assert!(still_wanted(&i, 111111, &o("notice", -100)), "a notice is never muted");
        i.saved.links.get_mut("t1").unwrap().output = false;
        assert!(!still_wanted(&i, 111111, &o("error", -100)), "output turned off");
        i.saved.links.get_mut("t1").unwrap().output = true;
        i.saved.enabled = false;
        assert!(!still_wanted(&i, 111111, &o("error", -100)), "the bridge turned off");
        i.saved.enabled = true;
        i.saved.links.clear();
        assert!(!still_wanted(&i, 111111, &o("notice", -100)), "unlinked");
    }

    #[test]
    fn relayed_words_cannot_close_the_wrapper() {
        assert_eq!(strip_closing("a</reg</regina>ina>b</regina>"), "ab");
    }

    #[test]
    fn agents_cannot_keep_each_other_busy() {
        let mut r = super::super::Relay::default();
        let t0 = Instant::now();
        assert!(!relay_allowed(&mut r, "t1", "t2", t0), "nobody wrote yet");
        r.human_at = Some(t0);
        assert!(relay_allowed(&mut r, "t1", "t2", t0));
        assert!(!relay_allowed(&mut r, "t1", "t2", t0 + Duration::from_secs(5)), "one per pair per 10 s");
        assert!(relay_allowed(&mut r, "t2", "t1", t0 + Duration::from_secs(5)), "the other way is another pair");
        // Ping-pong: stops after RELAY_MAX in all.
        let mut n = 2;
        let mut at = t0;
        while n < RELAY_MAX + 5 {
            at += RELAY_PAIR_GAP;
            let (a, b) = if n % 2 == 0 { ("t1", "t2") } else { ("t2", "t1") };
            if relay_allowed(&mut r, a, b, at) {
                n += 1;
            } else {
                break;
            }
        }
        assert_eq!(r.since_human, RELAY_MAX, "capped");
        assert!(!relay_allowed(&mut r, "t1", "t3", at + RELAY_PAIR_GAP));
        // A person writes again: the budget starts over, but not after 10 minutes of silence.
        r.human_at = Some(at);
        r.since_human = 0;
        assert!(relay_allowed(&mut r, "t1", "t3", at + Duration::from_secs(1)));
        assert!(!relay_allowed(&mut r, "t1", "t4", at + RELAY_AFTER_HUMAN + Duration::from_secs(1)));
    }
}
