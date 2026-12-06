//! Settings > Themes > Agents ([`crate::agent_theme`], docs/agent-theme.md): each connected host whose core
//! lists `agent_theme` is asked to set its agents to the light or dark of that host's theme, again whenever
//! that changes and once per connection; with the switch off it is asked, once per connection, to put back
//! what it changed. The calls are asynchronous requests answered on a later tick, so nothing waits for
//! them. A failed call is asked again after [`agent_theme::RETRY_MS`]; a core without the feature never is.

use super::*;
use crate::agent_theme::{self, Want};

/// What the view says (the switch, the app's theme now, the scoped themes) and what follows from it.
#[derive(Clone, Debug, Default)]
pub(super) struct AgentTheme {
    /// None until the view first says: nothing is sent before.
    view: Option<(bool, String, Vec<String>)>,
    /// Each host's want, worked out once per change of the view (reading the theme files is not free).
    wants: BTreeMap<HostId, Want>,
    /// What each host's core was last told, on this connection.
    told: BTreeMap<HostId, Want>,
    /// The calls in flight, and when each was sent.
    calls: BTreeMap<(HostId, u64), (Want, f64)>,
    /// A host whose call failed: when it may be asked again.
    retry: BTreeMap<HostId, f64>,
    /// Each host's agents as its core last said (for Settings).
    agents: BTreeMap<HostId, Vec<agent_theme::AgentState>>,
    now: f64,
}

impl AppCore {
    /// The view's switch (Settings > Themes > Agents), its theme now (`themeNow`) and its scoped themes
    /// (`themeScopes`). The same again changes nothing.
    pub fn set_agent_theme(&mut self, on: bool, global: &str, scopes: &[String]) {
        let view = Some((on, global.to_string(), scopes.to_vec()));
        if self.agent_theme.view == view {
            return;
        }
        self.agent_theme.view = view;
        self.agent_theme.wants.clear();
    }

    /// The agents of `host` as its core last said, after the app's last call ([] before, or with a core
    /// that does not offer it).
    pub fn agent_theme_agents(&self, host: &str) -> Vec<agent_theme::AgentState> {
        self.agent_theme.agents.get(host).cloned().unwrap_or_default()
    }

    fn agent_theme_offered(&self, host: &str) -> bool {
        self.backend().server_info(host).is_some_and(|s| s.features.iter().any(|f| f == agent_theme::FEATURE))
    }

    pub(super) fn poll_agent_theme(&mut self, now: f64) {
        self.agent_theme.now = now;
        let Some((on, global, scopes)) = self.agent_theme.view.clone() else { return };
        for h in self.all_configs() {
            let host = h.id;
            if !self.backend().state(&host).is_connected() {
                // A new connection is told again (the theme may have changed meanwhile). A call in flight
                // on the old one is never answered (the backend drops it with the line).
                self.agent_theme.told.remove(&host);
                self.agent_theme.retry.remove(&host);
                self.agent_theme.calls.retain(|(h, _), _| *h != host);
                continue;
            }
            if !self.agent_theme_offered(&host) {
                continue;
            }
            let want = *self.agent_theme.wants.entry(host.clone()).or_insert_with(|| agent_theme::host_want(on, &global, &scopes, &host));
            // A call unanswered for RETRY_MS is lost (a line re-dialled under it): asked again.
            self.agent_theme.calls.retain(|(h, _), (_, at)| *h != host || now < *at + agent_theme::RETRY_MS);
            let busy = self.agent_theme.calls.keys().any(|(h, _)| *h == host);
            let waiting = self.agent_theme.retry.get(&host).is_some_and(|at| now < *at);
            if busy || waiting || self.agent_theme.told.get(&host) == Some(&want) {
                continue;
            }
            if let Ok(token) = self.backend_mut().rpc(&host, agent_theme::METHOD, want.params()) {
                self.agent_theme.calls.insert((host, token), (want, now));
            }
        }
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn agent_theme_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some((want, _)) = self.agent_theme.calls.remove(&(host.to_string(), token)) else { return false };
        match result.as_deref().map_err(|e| e.to_string()).and_then(agent_theme::from_answer) {
            Ok(agents) => {
                self.agent_theme.told.insert(host.to_string(), want);
                self.agent_theme.retry.remove(host);
                self.agent_theme.agents.insert(host.to_string(), agents);
            }
            // A lost line, a machine that refused: asked again in a while.
            Err(_) => {
                let at = self.agent_theme.now + agent_theme::RETRY_MS;
                self.agent_theme.retry.insert(host.to_string(), at);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: f64 = 1_800_007_200_000.0;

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

    fn light() -> &'static str {
        crate::themes::all().into_iter().find(|t| t.light).expect("a light theme").id
    }

    /// The last call each host got (scheme or restore).
    fn told(app: &AppCore) -> Vec<(String, String)> {
        app.mock.agent_theme_calls.clone()
    }

    #[test]
    fn each_connected_host_is_told_once_and_again_when_its_scheme_changes() {
        let mut app = demo(false);
        let t = settle(&mut app, T0 + 1_000.0);
        assert!(told(&app).is_empty(), "nothing before the view says");
        app.set_agent_theme(true, crate::themes::DEFAULT, &[]);
        let t = settle(&mut app, t);
        let first = told(&app);
        assert!(!first.is_empty());
        assert!(first.iter().all(|(_, p)| p == r#"{"scheme":"dark"}"#), "{first:?}");
        let hosts: Vec<&String> = first.iter().map(|(h, _)| h).collect();
        assert!(hosts.windows(2).all(|w| w[0] != w[1]) && hosts.len() == first.len(), "one call per host: {first:?}");
        assert!(!app.agent_theme_agents(&first[0].0).is_empty(), "the answer is kept for Settings");
        // The same view again, or ticks: nothing more.
        app.set_agent_theme(true, crate::themes::DEFAULT, &[]);
        let t = settle(&mut app, t);
        assert_eq!(told(&app).len(), first.len());
        // A light app theme: every host is told light.
        app.set_agent_theme(true, light(), &[]);
        let t = settle(&mut app, t);
        let after = told(&app);
        assert_eq!(after.len(), first.len() * 2);
        assert!(after[first.len()..].iter().all(|(_, p)| p == r#"{"scheme":"light"}"#));
        // A host's own dark theme: only that host is told dark.
        let host = first[0].0.clone();
        let scopes = crate::theme_scope::set(&[], crate::theme_scope::Kind::Host, &host, "", "", crate::themes::DEFAULT);
        app.set_agent_theme(true, light(), &scopes);
        let t = settle(&mut app, t);
        let more = &told(&app)[after.len()..];
        assert_eq!(more, &[(host.clone(), r#"{"scheme":"dark"}"#.to_string())]);
        // Off: every host is asked to put back what it changed, once.
        app.set_agent_theme(false, light(), &scopes);
        let t = settle(&mut app, t);
        let n = told(&app).len();
        assert!(told(&app)[after.len() + 1..].iter().all(|(_, p)| p == r#"{"restore":true}"#));
        assert_eq!(n, after.len() + 1 + first.len());
        settle(&mut app, t + agent_theme::RETRY_MS * 2.0);
        assert_eq!(told(&app).len(), n);
    }

    #[test]
    fn a_core_without_agent_theme_is_never_asked() {
        let mut app = demo(true);
        app.set_agent_theme(true, light(), &[]);
        settle(&mut app, T0 + 1_000.0);
        assert!(told(&app).is_empty());
    }

    #[test]
    fn a_failed_call_is_asked_again_later_and_an_answer_to_another_call_is_not_ours() {
        let mut app = demo(false);
        app.set_agent_theme(true, light(), &[]);
        let t = settle(&mut app, T0 + 1_000.0);
        let host = told(&app)[0].0.clone();
        // The core refused: told nothing, asked again after RETRY_MS, not before.
        app.agent_theme.told.remove(&host);
        app.agent_theme.calls.insert((host.clone(), 999), (Want::Light, t));
        assert!(app.agent_theme_answer(&host, 999, &Err("unavailable: lost the line".into())));
        let n = told(&app).len();
        let t = settle(&mut app, t);
        assert_eq!(told(&app).len(), n, "not before its time");
        settle(&mut app, t + agent_theme::RETRY_MS);
        assert_eq!(told(&app).len(), n + 1);
        assert!(!app.agent_theme_answer(&host, 12345, &Ok("{}".into())));
    }

    #[test]
    fn a_call_the_line_dropped_does_not_stop_the_host_being_told() {
        let mut app = demo(false);
        app.set_agent_theme(true, light(), &[]);
        let t = settle(&mut app, T0 + 1_000.0);
        let host = told(&app)[0].0.clone();
        // A call whose line was re-dialled under it: never answered.
        app.agent_theme.told.remove(&host);
        app.agent_theme.calls.insert((host.clone(), 999), (Want::Light, t));
        let n = told(&app).len();
        let t = settle(&mut app, t);
        assert_eq!(told(&app).len(), n, "still waiting for it");
        settle(&mut app, t + agent_theme::RETRY_MS);
        assert_eq!(told(&app).len(), n + 1, "given up on and asked again");
        // A host that went away: its call in flight is forgotten with the connection.
        app.agent_theme.calls.insert((host.clone(), 998), (Want::Light, t));
        app.mock.disconnect(&host);
        app.poll_agent_theme(t + 1.0);
        assert!(!app.agent_theme.calls.keys().any(|(h, _)| *h == host));
    }
}
