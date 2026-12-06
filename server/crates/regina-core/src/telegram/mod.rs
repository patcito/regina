//! The Telegram bridge (docs/telegram-bridge.md): a tab's agent output to a
//! Telegram chat, and allowed people's messages from that chat typed into
//! the tab.
//!
//! - [`route`] decides what an update means (pure: every security check).
//! - [`text`] redaction, splitting, screen text (pure).
//! - [`store`] the two state files (tokens apart, 0600).
//! - [`http`] the Bot API over HTTPS.
//! - [`out`] what a linked tab says, batched and paced, and the local relay.
//! - [`poll`] one long poll per bot, and typing what it lets through.
//!
//! Locks: [`Bridge::inner`] is a std mutex held for bookkeeping only, never
//! across an await, and never while a terminal's lock is taken (terminal
//! facts are read first, then the bridge is locked). The event tap, which
//! runs under a terminal's lock, reads only [`Bridge::linked`].
//! Message texts and tokens are never logged.

pub mod http;
pub mod out;
pub mod poll;
pub mod route;
pub mod store;
pub mod text;

use crate::core::Core;
use regina_proto::RpcError;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use store::{Link, Saved, Tokens};
use tokio::sync::Notify;

/// What runs for one bot (by its numeric id).
#[derive(Default)]
pub struct BotRun {
    /// `starting`, `ok`, `conflict`, `unauthorized`, `error`.
    pub state: String,
    pub error: String,
    pub poller: Option<tokio::task::JoinHandle<()>>,
    pub sender: Option<tokio::task::JoinHandle<()>>,
    /// The token the tasks were started with (restarted when it changes).
    pub token: String,
    pub queue: VecDeque<out::Outgoing>,
    pub wake: Arc<Notify>,
}

/// One link's runtime, not kept on disk.
#[derive(Default)]
pub struct LinkRun {
    /// The last reason an update for this tab was not typed (no text).
    pub ignored: String,
    pub ignored_count: u64,
    pub error: String,
    /// When messages were typed in the last minute (rate limit).
    pub typed: VecDeque<Instant>,
    /// Messages dropped from the send queue since the last one sent.
    pub dropped: u64,
    /// One delivery at a time per tab.
    pub typing: Arc<tokio::sync::Mutex<()>>,
}

/// The relay's budget in one chat.
#[derive(Default)]
pub struct Relay {
    pub human_at: Option<Instant>,
    pub since_human: u32,
    /// Last relay per (from, to) pair.
    pub pairs: HashMap<(String, String), Instant>,
}

pub struct Inner {
    pub saved: Saved,
    pub tokens: Tokens,
    pub bots: HashMap<i64, BotRun>,
    pub links: HashMap<String, LinkRun>,
    pub relay: HashMap<i64, Relay>,
    pub redactor: Arc<text::Redactor>,
    pub dirty: bool,
}

impl Default for Inner {
    fn default() -> Inner {
        Inner {
            saved: Saved::default(),
            tokens: Tokens::default(),
            bots: HashMap::new(),
            links: HashMap::new(),
            relay: HashMap::new(),
            redactor: Arc::new(text::Redactor::new(true, &[], Vec::new())),
            dirty: false,
        }
    }
}

impl Inner {
    /// Each link's bot, for links whose token is set.
    pub fn bot_of(&self) -> BTreeMap<String, i64> {
        self.saved
            .links
            .iter()
            .filter_map(|(a, l)| self.tokens.for_link(a, l).and_then(http::bot_id).map(|b| (a.clone(), b)))
            .collect()
    }

    /// The token of one bot, from whichever link (or the general one) uses it.
    pub fn token_of(&self, bot: i64) -> Option<String> {
        self.tokens.general.iter().chain(self.tokens.links.values()).find(|t| http::bot_id(t) == Some(bot)).cloned()
    }

    /// Bots that should run: every distinct token while the bridge is on.
    pub fn wanted_bots(&self) -> BTreeMap<i64, String> {
        if !self.saved.enabled {
            return BTreeMap::new();
        }
        let mut m = BTreeMap::new();
        if let Some(t) = &self.tokens.general
            && let Some(b) = http::bot_id(t)
        {
            m.insert(b, t.clone());
        }
        for (a, t) in &self.tokens.links {
            if self.saved.links.get(a).is_some_and(|l| l.own_token)
                && let Some(b) = http::bot_id(t)
            {
                m.insert(b, t.clone());
            }
        }
        m
    }

    pub fn usernames(&self) -> HashMap<i64, String> {
        self.saved.bots.iter().filter_map(|(id, b)| Some((id.parse().ok()?, b.username.to_lowercase()))).filter(|(_, u): &(i64, String)| !u.is_empty()).collect()
    }

    pub fn rebuild_redactor(&mut self) {
        self.redactor = Arc::new(text::Redactor::new(self.saved.redact_defaults, &self.saved.redact, self.tokens.all()));
    }

    pub fn username(&self, bot: i64) -> String {
        self.saved.bots.get(&bot.to_string()).map(|b| b.username.clone()).unwrap_or_default()
    }
}

/// The bridge, a field of the core.
#[derive(Default)]
pub struct Bridge {
    pub inner: Mutex<Inner>,
    /// Addresses of linked tabs (the event tap's quick filter).
    pub linked: RwLock<HashSet<String>>,
    /// Something changed: start or stop bots, look at links again.
    pub wake: Notify,
    pub started: std::sync::atomic::AtomicBool,
    pub api: std::sync::OnceLock<http::Api>,
    /// One save at a time ([`persist`]).
    pub save_lock: Mutex<()>,
}

impl Bridge {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn api(&self) -> http::Api {
        self.api.get_or_init(|| http::Api::new(http::Base::from_env())).clone()
    }

    pub fn refresh_linked(&self) {
        let set: HashSet<String> = self.lock().saved.links.keys().cloned().collect();
        *self.linked.write().unwrap_or_else(|e| e.into_inner()) = set;
    }

    pub fn is_linked(&self, addr: &str) -> bool {
        self.linked.read().unwrap_or_else(|e| e.into_inner()).contains(addr)
    }
}

/// `telegram = false` in config.toml.
pub fn disabled_error() -> RpcError {
    RpcError::new("disabled", "the Telegram bridge is turned off on this machine (telegram = false in config.toml)")
}

/// Starts the bridge (at core start): loads its state, hooks the events,
/// and runs the manager that starts each bot's poller and sender.
pub fn start(core: &Arc<Core>) {
    if !core.config.telegram {
        return;
    }
    let b = &core.telegram;
    {
        let (saved, tokens) = store::load(&core.paths.state);
        let mut i = b.lock();
        i.saved = saved;
        i.tokens = tokens;
        let now = crate::store::now_ms();
        for l in i.saved.links.values_mut() {
            l.expire(now);
        }
        i.rebuild_redactor();
    }
    b.refresh_linked();
    b.started.store(true, std::sync::atomic::Ordering::SeqCst);
    let (tx, rx) = tokio::sync::mpsc::channel::<out::Tapped>(1024);
    let weak = Arc::downgrade(core);
    core.events.set_tap(Box::new(move |ty, terminal, data| {
        let Some(addr) = terminal else { return };
        if !matches!(ty, "turn" | "status" | "activity" | "finished" | "removed") {
            return;
        }
        let Some(core) = weak.upgrade() else { return };
        if !core.telegram.is_linked(addr) {
            return;
        }
        let _ = tx.try_send(out::Tapped { ty: ty.to_string(), addr: addr.to_string(), data: data.clone() });
    }));
    tokio::spawn(out::manager(core.clone(), rx));
}

// ------------------------------------------------------------ the views

/// A tab's display name: its name, else its program at its folder, and its address.
pub fn tab_name(core: &Core, addr: &str) -> String {
    let Ok(t) = core.find(addr) else { return addr.to_string() };
    let st = t.lock();
    let base = |p: &str| p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
    let name = match &st.rec.name {
        Some(n) => n.clone(),
        None => {
            let prog = st.rec.foreground.as_ref().and_then(|f| f["name"].as_str()).map(String::from).or_else(|| st.rec.argv.first().map(|a| base(a))).unwrap_or_default();
            let dir = base(st.rec.last_cwd.as_deref().unwrap_or(&st.rec.cwd));
            match (prog.is_empty(), dir.is_empty()) {
                (false, false) => format!("{prog}@{dir}"),
                (false, true) => prog,
                _ => dir,
            }
        }
    };
    crate::activity::clean(&format!("{name} ({addr})"), 120)
}

/// Live terminals (they take input).
pub fn live_set(core: &Core) -> BTreeSet<String> {
    core.terms()
        .into_iter()
        .filter(|t| {
            let st = t.lock();
            st.rec.live() && st.rec.pid.is_some()
        })
        .map(|t| t.addr.clone())
        .collect()
}

/// One link as the API shows it (never its token).
pub fn link_view(core: &Core, addr: &str) -> Value {
    let live = live_set(core).contains(addr);
    let b = &core.telegram;
    let i = b.lock();
    let Some(l) = i.saved.links.get(addr) else {
        return json!({"terminal": addr, "linked": false, "token": "none", "bot": null, "chat": null, "live_input": false});
    };
    let token = i.tokens.for_link(addr, l);
    let bot = token.and_then(http::bot_id);
    let run = i.links.get(addr);
    let bot_run = bot.and_then(|id| i.bots.get(&id));
    let polling = bot_run.is_some_and(|r| r.state == "ok");
    let master = core.config.telegram && i.saved.enabled && i.saved.input;
    let live_input = master && l.input && l.chat.is_some() && live && (!l.allow.is_empty() || l.confirm) && polling;
    let mut v = json!({
        "terminal": addr,
        "linked": true,
        "token": match (l.own_token, token.is_some()) { (_, false) => "none", (true, true) => "own", (false, true) => "general" },
        "bot": bot.map(|id| json!({"id": id, "username": i.username(id)})),
        "chat": l.chat,
        "output": l.output,
        "screen": l.screen,
        "input": l.input,
        "allow": l.allow,
        "refused": l.refused,
        "confirm": l.confirm,
        "hear_agents": l.hear_agents,
        "unaddressed": l.chat.map(|c| i.saved.unaddressed(c).to_string()),
        "muted": l.muted,
        "pending": l.pending.iter().map(|p| json!({"user": p.user, "name": p.name, "text": crate::activity::clean(&p.text, 200), "ms": p.ms})).collect::<Vec<_>>(),
        "state": bot_run.map(|r| r.state.clone()).unwrap_or_else(|| if token.is_none() { "no_token".into() } else if !i.saved.enabled { "off".into() } else { "starting".into() }),
        "error": run.map(|r| r.error.clone()).filter(|e| !e.is_empty()).or_else(|| bot_run.map(|r| r.error.clone()).filter(|e| !e.is_empty())),
        "ignored": run.map(|r| json!({"reason": r.ignored, "count": r.ignored_count})),
        "live_input": live_input,
    });
    if !live {
        v["error"] = json!(v["error"].as_str().map(String::from).unwrap_or_else(|| "the terminal is not running".into()));
    }
    v
}

pub fn status_view(core: &Core) -> Value {
    let addrs: Vec<String> = core.telegram.lock().saved.links.keys().cloned().collect();
    let links: Vec<Value> = addrs.iter().map(|a| link_view(core, a)).collect();
    let i = core.telegram.lock();
    let general = i.tokens.general.as_deref().and_then(http::bot_id);
    let bots: Vec<Value> = i
        .wanted_bots()
        .keys()
        .map(|id| {
            let run = i.bots.get(id);
            let rec = i.saved.bots.get(&id.to_string());
            json!({
                "id": id,
                "username": rec.map(|r| r.username.clone()).unwrap_or_default(),
                "state": run.map(|r| r.state.clone()).unwrap_or_else(|| "starting".into()),
                "error": run.map(|r| r.error.clone()).filter(|e| !e.is_empty()),
                "chats_seen": rec.map(|r| r.chats_seen.iter().map(|c| json!({"id": c.id, "title": c.title, "type": c.kind, "ms": c.ms})).collect::<Vec<_>>()).unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "enabled": i.saved.enabled,
        "input": i.saved.input,
        "redact_defaults": i.saved.redact_defaults,
        "redact": i.saved.redact,
        "general": {"token": general.is_some(), "bot": general.map(|id| json!({"id": id, "username": i.username(id)}))},
        "links": links,
        "bots": bots,
    })
}

/// Saves both files now (after an API change).
pub async fn save_now(core: &Arc<Core>) -> Result<(), RpcError> {
    persist(core)
        .await
        .map_err(|e| RpcError::unavailable(format!("cannot save the Telegram settings: {}", e.kind())))
}

/// Writes what is in memory now to both files. Saves are one at a time, and
/// each takes its copy only once it holds the turn, so the last write is
/// always the newest state: an older copy (an allowed sender since removed,
/// a token since cleared) can never land on disk after a newer one.
pub async fn persist(core: &Arc<Core>) -> std::io::Result<()> {
    let c = core.clone();
    tokio::task::spawn_blocking(move || {
        let _turn = c.telegram.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (saved, tokens) = {
            let mut i = c.telegram.lock();
            i.dirty = false;
            (i.saved.clone(), i.tokens.clone())
        };
        let dir = &c.paths.state;
        let r = store::save_tokens(dir, &tokens).and_then(|_| store::save_state(dir, &saved));
        if r.is_err() {
            c.telegram.lock().dirty = true;
        }
        r
    })
    .await
    .map_err(|_| std::io::Error::other("the save task failed"))?
}

/// Checks a token with Telegram (`getMe`); its bot id and username. The
/// error never holds the token.
pub async fn verify_token(core: &Core, token: &str) -> Result<(i64, String), RpcError> {
    let id = http::bot_id(token).ok_or_else(|| RpcError::invalid("that is not a bot token (BotFather gives one like 123456789:AA…)"))?;
    let me = core.telegram.api().get_me(token).await.map_err(|e| {
        let kind = if e.unauthorized() { "refused" } else { "unavailable" };
        RpcError::new(kind, format!("Telegram did not accept the token of bot {id}: {}", e.reason()))
    })?;
    if me["id"].as_i64() != Some(id) || me["is_bot"] != true {
        return Err(RpcError::new("refused", format!("the token of bot {id} answered for another account")));
    }
    let username = crate::activity::clean(me["username"].as_str().unwrap_or(""), 64);
    Ok((id, username))
}

/// Forgets a tab's link and its token (the terminal is gone, or unlinked).
pub fn forget(b: &Bridge, addr: &str) -> bool {
    let had = {
        let mut i = b.lock();
        let had = i.saved.links.remove(addr).is_some();
        let had_token = i.tokens.links.remove(addr).is_some();
        i.links.remove(addr);
        if had || had_token {
            i.rebuild_redactor();
            i.dirty = true;
        }
        had
    };
    b.refresh_linked();
    b.wake.notify_one();
    had
}

/// A link to change, made when missing.
pub fn with_link<R>(b: &Bridge, addr: &str, f: impl FnOnce(&mut Link) -> R) -> R {
    let r = {
        let mut i = b.lock();
        let l = i.saved.links.entry(addr.to_string()).or_default();
        let r = f(l);
        i.dirty = true;
        r
    };
    b.refresh_linked();
    b.wake.notify_one();
    r
}
