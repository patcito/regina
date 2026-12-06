//! The Telegram bridge ([`crate::telegram`], docs/telegram-bridge.md): each connected host whose core lists
//! `telegram_bridge` is asked for its `telegram.status` once per connection, every [`telegram::POLL_MS`] and
//! when the tab's Telegram dialog opens or closes; the dialog's and Settings' changes are sent to the core of
//! the terminal's host (a machine's terminal by its `machine/tN` address, which that core routes). Calls are
//! asynchronous: an answer updates what the view reads on a later tick. A core without the feature is never
//! called.

use super::*;
use crate::telegram::{self, Link, Status};

#[derive(Clone, Debug)]
enum Call {
    Status,
    /// An answer that is a link of this host (`telegram.link.set`, `mute`, `approve`).
    Link(String),
    Clear(String),
    Test(String),
    General,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Telegram {
    status: BTreeMap<HostId, Status>,
    /// When each host's status was last asked for.
    asked: BTreeMap<HostId, f64>,
    /// Hosts to ask again at the next tick (the dialog opened or closed).
    again: BTreeSet<HostId>,
    calls: BTreeMap<(HostId, u64), Call>,
    /// The last word for a dialog (by its terminal key) or a host's Settings (by host): (is an error, text).
    notes: BTreeMap<String, (bool, String)>,
}

impl AppCore {
    /// Whether `host`'s core has the Telegram bridge.
    pub fn telegram_offered(&self, host: &str) -> bool {
        self.backend().state(host).is_connected() && self.backend().server_info(host).is_some_and(|s| s.features.iter().any(|f| f == telegram::FEATURE))
    }

    /// `host`'s bridge as its core last said.
    pub fn telegram_status(&self, host: &str) -> Option<Status> {
        self.telegram.status.get(host).cloned()
    }

    /// A terminal's link as its core last said (an unlinked terminal: none).
    pub fn telegram_link(&self, key: &TerminalKey) -> Option<Link> {
        self.telegram.status.get(&key.host)?.link(&key.terminal).cloned()
    }

    /// The terminals whose link types messages now (`host~terminal`): the tabs' badge.
    pub fn telegram_live(&self) -> Vec<String> {
        self.telegram
            .status
            .iter()
            .flat_map(|(h, s)| s.links.iter().filter(|l| l.live_input).map(move |l| TerminalKey::new(h.clone(), l.terminal.clone()).encode()))
            .collect()
    }

    /// The last word for a dialog (a terminal key) or for a host's Settings (a host id).
    pub fn telegram_note(&self, scope: &str) -> (bool, String) {
        self.telegram.notes.get(scope).cloned().unwrap_or_default()
    }

    /// A call for `scope` (its key or host) is on its way.
    pub fn telegram_busy(&self, host: &str, scope: &str) -> bool {
        self.telegram.calls.iter().any(|((h, _), c)| {
            h == host
                && match c {
                    Call::Link(k) | Call::Clear(k) | Call::Test(k) => *k == scope,
                    Call::General => scope == host,
                    Call::Status => false,
                }
        })
    }

    /// Asks `host` for its status at the next tick (the dialog opened or closed).
    pub fn telegram_refresh(&mut self, host: &str) {
        self.telegram.again.insert(host.to_string());
    }

    fn telegram_send(&mut self, host: &str, method: &str, params: String, call: Call, scope: &str) -> Result<(), String> {
        if !self.telegram_offered(host) {
            return Err("This host's core has no Telegram bridge: update it (rgn update).".into());
        }
        let token = self.backend_mut().rpc(host, method, params).map_err(|e| e.to_string())?;
        self.telegram.calls.insert((host.to_string(), token), call);
        self.telegram.notes.remove(scope);
        Ok(())
    }

    /// One change from the tab's dialog (`telegram.link.set`).
    pub fn telegram_link_set(&mut self, key: &TerminalKey, field: &str, value: &str) -> Result<(), String> {
        let params = telegram::link_set_params(&key.terminal, field, value).inspect_err(|e| {
            self.telegram.notes.insert(key.encode(), (true, e.clone()));
        })?;
        self.telegram_send(&key.host, "telegram.link.set", params, Call::Link(key.encode()), &key.encode())
    }

    /// Mute, approve, test or clear, from the tab's dialog.
    pub fn telegram_link_op(&mut self, key: &TerminalKey, op: &str, a: &str, b: &str) -> Result<(), String> {
        let (method, params) = telegram::link_op(&key.terminal, op, a, b)?;
        let call = match op {
            "clear" => Call::Clear(key.encode()),
            "test" => Call::Test(key.encode()),
            _ => Call::Link(key.encode()),
        };
        self.telegram_send(&key.host, method, params, call, &key.encode())
    }

    /// One change in Settings > General > Telegram, on `host`'s core.
    pub fn telegram_general_set(&mut self, host: &str, field: &str, value: &str) -> Result<(), String> {
        let params = telegram::general_set_params(field, value).inspect_err(|e| {
            self.telegram.notes.insert(host.to_string(), (true, e.clone()));
        })?;
        self.telegram_send(host, "telegram.general.set", params, Call::General, host)
    }

    pub(super) fn poll_telegram(&mut self, now: f64) {
        for h in self.all_configs() {
            let host = h.id;
            if !self.telegram_offered(&host) {
                // A new connection is asked again; a call on the old one is never answered.
                self.telegram.status.remove(&host);
                self.telegram.asked.remove(&host);
                self.telegram.calls.retain(|(x, _), _| *x != host);
                continue;
            }
            let pending = self.telegram.calls.iter().any(|((x, _), c)| *x == host && matches!(c, Call::Status));
            let due = self.telegram.asked.get(&host).is_none_or(|at| now >= at + telegram::POLL_MS) || self.telegram.again.contains(&host);
            if pending || !due {
                continue;
            }
            if let Ok(token) = self.backend_mut().rpc(&host, "telegram.status", "{}".into()) {
                self.telegram.calls.insert((host.clone(), token), Call::Status);
                self.telegram.asked.insert(host.clone(), now);
                self.telegram.again.remove(&host);
            }
        }
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn telegram_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some(call) = self.telegram.calls.remove(&(host.to_string(), token)) else { return false };
        let t = &mut self.telegram;
        // After a change, what the core says now (a new token starts its bot, input goes live a moment later).
        if !matches!(call, Call::Status | Call::General) {
            t.again.insert(host.to_string());
        }
        match (call, result) {
            (Call::Status | Call::General, Ok(r)) => match Status::from_answer(r) {
                Ok(s) => {
                    t.status.insert(host.to_string(), s);
                }
                Err(e) => {
                    t.notes.insert(host.to_string(), (true, e));
                }
            },
            (Call::Link(k), Ok(r)) => match telegram::link_from_answer(r) {
                Ok(l) => {
                    let st = t.status.entry(host.to_string()).or_default();
                    st.links.retain(|x| x.terminal != l.terminal);
                    if l.linked {
                        st.links.push(l);
                    }
                }
                Err(e) => {
                    t.notes.insert(k, (true, e));
                }
            },
            (Call::Clear(k), Ok(_)) => {
                if let (Some(term), Some(st)) = (TerminalKey::decode(&k), t.status.get_mut(host)) {
                    st.links.retain(|x| x.terminal != term.terminal);
                }
                t.notes.insert(k, (false, "Unlinked.".into()));
            }
            (Call::Test(k), Ok(_)) => {
                t.notes.insert(k, (false, "A test message was sent to the chat.".into()));
            }
            (Call::Status, Err(_)) => {}
            (Call::Link(k) | Call::Clear(k) | Call::Test(k), Err(e)) => {
                t.notes.insert(k, (true, e.clone()));
            }
            (Call::General, Err(e)) => {
                t.notes.insert(host.to_string(), (true, e.clone()));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: f64 = 1_800_007_200_000.0;
    const TOKEN: &str = "123456:FAKE-app-test-token-ABCDEFGHIJKLMN";

    fn demo(old_core: bool) -> AppCore {
        let mut app = AppCore::default();
        app.mock.old_core = old_core;
        app.set_demo(true);
        app.tick(T0);
        app.tick(T0 + 1_000.0);
        app
    }

    fn settle(app: &mut AppCore, from: f64) -> f64 {
        let mut t = from;
        for _ in 0..6 {
            t += 100.0;
            app.tick(t);
        }
        t
    }

    fn methods(app: &AppCore) -> Vec<String> {
        app.mock.telegram_calls.iter().map(|(_, m, _)| m.clone()).collect()
    }

    fn a_terminal(app: &AppCore) -> TerminalKey {
        let host = app.all_configs()[0].id.clone();
        TerminalKey::new(host, "1")
    }

    #[test]
    fn a_core_without_the_bridge_is_never_called() {
        let mut app = demo(true);
        let t = settle(&mut app, T0 + 1_000.0);
        settle(&mut app, t + telegram::POLL_MS * 2.0);
        assert!(methods(&app).is_empty());
        let key = a_terminal(&app);
        assert!(app.telegram_link_set(&key, "input", "true").is_err());
        assert!(methods(&app).is_empty());
    }

    #[test]
    fn status_is_asked_on_connect_then_every_30_s() {
        let mut app = demo(false);
        let t = settle(&mut app, T0 + 1_000.0);
        let n = methods(&app).iter().filter(|m| *m == "telegram.status").count();
        assert!(n >= 1, "asked on connect");
        let t = settle(&mut app, t);
        assert_eq!(methods(&app).iter().filter(|m| *m == "telegram.status").count(), n, "not again before its time");
        settle(&mut app, t + telegram::POLL_MS);
        assert!(methods(&app).iter().filter(|m| *m == "telegram.status").count() > n);
    }

    #[test]
    fn the_dialog_links_a_tab_and_the_token_never_comes_back() {
        let mut app = demo(false);
        let t = settle(&mut app, T0 + 1_000.0);
        let key = a_terminal(&app);
        assert!(app.telegram_link(&key).is_none());
        app.telegram_link_set(&key, "token", TOKEN).unwrap();
        app.telegram_link_set(&key, "chat", "-1001").unwrap();
        app.telegram_link_set(&key, "allow", "42").unwrap();
        app.telegram_link_set(&key, "input", "true").unwrap();
        let t = settle(&mut app, t);
        let l = app.telegram_link(&key).expect("linked");
        assert_eq!((l.token.as_str(), l.bot.as_str(), l.chat, l.input), ("own", "demo_regina_bot", Some(-1001), true));
        assert!(app.telegram_live().contains(&key.encode()), "the badge");
        assert!(!format!("{:?}", app.telegram_status(&key.host)).contains("FAKE-app"), "no token in what the app keeps");
        // A bad value is refused here, with a word for the dialog, and nothing is sent.
        let n = methods(&app).len();
        assert!(app.telegram_link_set(&key, "allow", "@pat").is_err());
        assert!(app.telegram_note(&key.encode()).0);
        assert_eq!(methods(&app).len(), n);
        // Mute, approve, test, clear.
        app.telegram_link_op(&key, "mute", "output", "true").unwrap();
        let t = settle(&mut app, t);
        assert_eq!(app.telegram_link(&key).unwrap().muted, vec!["output".to_string()]);
        app.telegram_link_op(&key, "test", "", "").unwrap();
        let t = settle(&mut app, t);
        assert_eq!(app.telegram_note(&key.encode()), (false, "A test message was sent to the chat.".into()));
        app.telegram_link_op(&key, "clear", "", "").unwrap();
        settle(&mut app, t);
        assert!(app.telegram_link(&key).is_none());
        assert!(!app.telegram_live().contains(&key.encode()));
    }

    #[test]
    fn settings_change_the_hosts_bridge() {
        let mut app = demo(false);
        let t = settle(&mut app, T0 + 1_000.0);
        let host = app.all_configs()[0].id.clone();
        app.telegram_general_set(&host, "token", TOKEN).unwrap();
        app.telegram_general_set(&host, "input", "false").unwrap();
        let t = settle(&mut app, t);
        let s = app.telegram_status(&host).unwrap();
        assert!(s.general && !s.input);
        assert_eq!(s.general_bot, "demo_regina_bot");
        app.telegram_general_set(&host, "token", "").unwrap();
        settle(&mut app, t);
        assert!(!app.telegram_status(&host).unwrap().general, "cleared");
        assert!(app.telegram_general_set(&host, "nonsense", "1").is_err());
    }
}
