//! Who is connected: every framed connection and plain event subscriber is a
//! client, and each attach stream it holds is a viewer of one terminal.

use super::Viewer;
use crate::runtime::{Core, State};
use schemars::JsonSchema;
use serde::Serialize;

/// A connection as the core saw it arrive.
#[derive(Clone, Debug)]
pub struct Client {
    pub id: u64,
    pub kind: Option<String>,
    pub transport: &'static str,
    /// The core id when another core dialed in.
    pub peer: Option<String>,
    pub since_ms: u64,
    /// A plain connection that subscribed to events.
    pub plain_events: bool,
}

/// One connected client.
#[derive(Serialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct ClientView {
    /// Its number on this core, as viewers name it (`client`).
    pub id: u64,
    /// What it said it is in its hello (`app`, `cli`), or `core` for another
    /// core dialing in; null when it did not say.
    pub kind: Option<String>,
    /// `local` (this machine's socket, also `ssh box rgn connect`), `quic` or `tcp`.
    pub transport: String,
    /// The machine it speaks for: another core's name here; null for one on this machine.
    pub machine: Option<String>,
    /// When it connected, ms since the epoch.
    pub since_ms: u64,
    /// Its attach streams.
    pub viewers: Vec<ViewerView>,
    /// How many event subscriptions it holds.
    pub subscriptions: usize,
}

/// One attach stream on a terminal.
#[derive(Serialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct ViewerView {
    /// The terminal it views.
    pub terminal: String,
    /// The client holding it (see `server.clients`).
    pub client: u64,
    /// Its channel on that client's connection.
    pub channel: u32,
    /// The client's kind (`app`, `cli`, `core`), null when it did not say.
    pub kind: Option<String>,
    /// `attach` (may type and size) or `observe` (watches only).
    pub mode: String,
    /// Through another core (that core's name here): its own viewer is over there.
    pub relay: Option<String>,
    /// The size it asked for: `[cols, rows]`.
    pub size: [u16; 2],
    /// Its size is the terminal's: the most recently active typing viewer. Null for
    /// a terminal on another machine: that machine decides (`rgn get` there).
    pub owns_size: Option<bool>,
    /// It can type (attach, not observe).
    pub input: bool,
    pub focused: bool,
    /// When it attached, ms since the epoch.
    pub since_ms: u64,
}

/// What `kind` a client is, from its hello: another core is `core`, else what it
/// said, kept to letters, digits and `-_.` (it is printed to people as is).
pub fn kind_from_hello(hello: &serde_json::Value) -> (Option<String>, Option<String>) {
    let peer = hello["core"]["id"].as_str().map(String::from);
    let word = |k: &str| k.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(32).collect();
    let said = hello["client"].as_str().map(word).filter(|k: &String| !k.is_empty());
    (if peer.is_some() { Some("core".into()) } else { said }, peer)
}

/// The viewer whose size counts: as `apply_size` picks it.
fn leader(vs: &[Viewer]) -> Option<usize> {
    vs.iter().enumerate().filter(|(_, v)| !v.observe).max_by_key(|(_, v)| v.active_at).map(|(i, _)| i)
}

impl Core {
    /// A connection became a client (`key`: `remote::conn_key`, or a plain subscriber's token).
    pub fn client_joined(
        &self,
        key: usize,
        hello: &serde_json::Value,
        transport: &'static str,
        plain_events: bool,
    ) -> u64 {
        let (kind, peer) = kind_from_hello(hello);
        let mut st = self.lock();
        st.next_client += 1;
        let id = st.next_client;
        let since_ms = crate::runtime::now_ms();
        st.clients.insert(key, Client { id, kind, transport, peer, since_ms, plain_events });
        id
    }

    pub fn client_left(&self, key: usize) {
        self.lock().clients.remove(&key);
    }

    /// Every viewer of terminal `id`, in attach order.
    pub fn viewers_of(&self, st: &State, id: u32) -> Vec<ViewerView> {
        let vs = st.viewers.get(&id).map(Vec::as_slice).unwrap_or_default();
        let leader = leader(vs);
        vs.iter().enumerate().map(|(i, v)| self.viewer_view(st, id, v, leader == Some(i))).collect()
    }

    pub(super) fn viewer_view(&self, st: &State, id: u32, v: &Viewer, owns_size: bool) -> ViewerView {
        let client = st.clients.get(&crate::remote::conn_key(&v.conn));
        let relay = client.and_then(|c| c.peer.as_ref()).map(|p| st.peers.get(p).map_or(p.clone(), |p| p.name.clone()));
        ViewerView {
            terminal: crate::terminals::address(id),
            client: client.map_or(0, |c| c.id),
            channel: v.channel,
            kind: client.and_then(|c| c.kind.clone()),
            mode: if v.observe { "observe" } else { "attach" }.into(),
            relay,
            size: [v.size.0, v.size.1],
            owns_size: Some(owns_size),
            input: !v.observe,
            focused: v.focused,
            since_ms: v.since_ms,
        }
    }

    /// Every connected client, oldest first, with its viewers and subscriptions.
    pub fn clients(&self, st: &State) -> Vec<ClientView> {
        let mut clients: Vec<(&usize, &Client)> = st.clients.iter().collect();
        clients.sort_by_key(|(_, c)| c.id);
        let mut viewers: Vec<ViewerView> = st.viewers.keys().flat_map(|id| self.viewers_of(st, *id)).collect();
        viewers.extend(st.relayed.iter().map(|((key, here), r)| relayed_view(st, *key, *here, r)));
        viewers.sort_by_key(|v| (v.client, v.channel));
        clients
            .into_iter()
            .map(|(key, c)| ClientView {
                id: c.id,
                kind: c.kind.clone(),
                transport: c.transport.into(),
                machine: c.peer.as_ref().map(|p| st.peers.get(p).map_or(p.clone(), |p| p.name.clone())),
                since_ms: c.since_ms,
                viewers: viewers.iter().filter(|v| v.client == c.id).cloned().collect(),
                subscriptions: if c.plain_events { 1 } else { self.subscriptions_of(st, *key) },
            })
            .collect()
    }
}

/// A viewer here on a terminal on another machine, through our line there.
fn relayed_view(st: &State, key: usize, here: u32, r: &crate::remote::Relayed) -> ViewerView {
    let client = st.clients.get(&key);
    let machine = st.machines.iter().find(|m| m.id == r.machine).map_or(r.machine.as_str(), |m| m.name.as_str());
    let terminal = r.terminal.rsplit('/').next().unwrap_or_default();
    let size = |k: &str| r.params[k].as_u64().unwrap_or(0) as u16;
    let observe = r.params["observe"] == true;
    ViewerView {
        terminal: format!("{machine}/{terminal}"),
        client: client.map_or(0, |c| c.id),
        channel: here,
        kind: client.and_then(|c| c.kind.clone()),
        mode: if observe { "observe" } else { "attach" }.into(),
        relay: None,
        size: [size("cols"), size("rows")],
        owns_size: None,
        input: !observe,
        focused: r.conn.outbox().is_focused(here),
        since_ms: r.since_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_client_is_what_its_hello_said_and_another_core_is_a_core() {
        assert_eq!(kind_from_hello(&json!({"framed": true, "client": "app"})), (Some("app".into()), None));
        assert_eq!(kind_from_hello(&json!({"framed": true})), (None, None));
        assert_eq!(kind_from_hello(&json!({"client": ""})), (None, None), "empty says nothing");
        let peer = json!({"client": "app", "core": {"id": "c1", "name": "rohan"}});
        assert_eq!(kind_from_hello(&peer), (Some("core".into()), Some("c1".into())), "a core cannot pose as an app");
        let long = json!({"client": "x".repeat(100)});
        assert_eq!(kind_from_hello(&long).0.unwrap().len(), 32, "kept short");
        let sneaky = json!({"client": "\u{1b}[2J\u{1b}]0;owned\u{7}app"});
        assert_eq!(kind_from_hello(&sneaky).0.as_deref(), Some("2J0ownedapp"), "no control sequences reach a screen");
        assert_eq!(kind_from_hello(&json!({"client": "\u{1b}\u{7}"})).0, None, "nothing printable left");
    }
}
