//! The app's state: the paired hosts (with their persistence), the active
//! backend (the real one, or the mock in demo mode), what the screens show
//! (home, terminal, switcher, diagnostics) and the notifications a status
//! change raises. Pure: no clock, no I/O; the caller passes the time and
//! writes what [`AppCore::hosts_file`] and [`AppCore::secrets`] answer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::backend::{Backend, BackendError, BackendEvent};
use crate::mock::{self, MockBackend};
use crate::model::{
    AppKind, ConnectionState, HostConfig, HostId, MachineKind, Status, TerminalKey, relative_time, short_cwd,
};
use crate::pairing::{self, PairingInfo};
use crate::real::{RealBackend, UnboundClient};
use crate::screen::Screen;

const LOG_LINES: usize = 400;

/// What the home screen shows.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HomeView {
    pub hosts: Vec<HostBlock>,
    /// The connection banner over the list: `""` (none), `offline`, `connecting`, `reconnecting`, `failed`.
    pub banner_kind: String,
    pub banner_text: String,
    pub banner_host: String,
    /// `no-hosts` (pair one), `no-match` (search or filter hides everything), or `""`.
    pub empty: String,
    pub total: usize,
    pub shown: usize,
    pub active_host: String,
    pub active_name: String,
    /// The newest notification, and its sequence number (0: none yet).
    pub alert: Option<Alert>,
    pub alert_seq: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostBlock {
    pub id: HostId,
    pub name: String,
    pub symbol: String,
    pub state_kind: String,
    pub state_label: String,
    pub active: bool,
    pub demo: bool,
    pub workspaces: Vec<WorkspaceSection>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSection {
    /// `host~workspace`, the key collapsing remembers.
    pub key: String,
    pub name: String,
    pub collapsed: bool,
    pub status: Status,
    pub count: usize,
    pub rows: Vec<SessionRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    /// `host~terminal`, the terminal route's parameter.
    pub key: String,
    pub title: String,
    pub cwd: String,
    pub detail: String,
    pub app: AppKind,
    pub status: Status,
    pub ago: String,
    pub workspace: String,
    pub host_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    /// The notification's tag: a newer one for the same terminal replaces it.
    pub tag: String,
    pub title: String,
    pub body: String,
    /// The route a tap opens.
    pub url: String,
}

/// What the home screen asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeQuery {
    pub query: String,
    /// Status ids to show; empty shows all.
    pub statuses: Vec<String>,
    /// A host id to show alone; empty shows all.
    pub host: String,
    pub collapsed: Vec<String>,
    /// The host the person chose; the first paired one when empty or gone.
    pub active: String,
}

/// A paired host as the host list and its editor show it.
#[derive(Clone, Debug, PartialEq)]
pub struct HostRow {
    pub id: HostId,
    pub name: String,
    pub endpoint: String,
    pub fingerprint: String,
    /// `pinned` (the device's token is kept), or `redeeming` (the pairing
    /// code's one-time secret is kept until the client trades it for a token).
    pub trust: String,
    pub state_kind: String,
    pub state_label: String,
    pub demo: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
}

/// The terminal screen's header and canvas input.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalView {
    pub key: String,
    pub exists: bool,
    pub title: String,
    pub cwd: String,
    pub workspace: String,
    pub host_name: String,
    pub app: AppKind,
    pub status: Status,
    pub connected: bool,
    pub screen: Screen,
    pub echo_channel: bool,
}

/// One card of the switcher.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherCard {
    pub key: String,
    pub title: String,
    pub cwd: String,
    pub app: AppKind,
    pub status: Status,
    pub workspace: String,
    pub screen: Screen,
}

/// The switcher's host: its cards and the hosts to page to.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherView {
    pub host: HostId,
    pub host_name: String,
    pub hosts: Vec<(HostId, String)>,
    pub cards: Vec<SwitcherCard>,
}

/// A host's connection details for Settings › Developer.
#[derive(Clone, Debug, PartialEq)]
pub struct HostDiagnostics {
    pub id: HostId,
    pub name: String,
    pub endpoint: String,
    pub state: String,
    pub transport: String,
    pub fallback: String,
    pub rtt: String,
    pub traffic: String,
    pub server_version: String,
    pub features: String,
    pub echo: String,
    pub last_error: String,
}

#[derive(Serialize, Deserialize, Default)]
struct HostsFile {
    version: u32,
    next_id: u64,
    hosts: Vec<HostEntry>,
}

#[derive(Serialize, Deserialize, Clone)]
struct HostEntry {
    id: String,
    name: String,
    address: String,
    port: u16,
    #[serde(default)]
    tcp_address: String,
    #[serde(default)]
    core_id: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct HostSecret {
    token: String,
    cert: String,
    /// `token` is still the pairing code's one-time secret.
    #[serde(default)]
    one_time: bool,
}

/// A pairing's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairOutcome {
    Added(HostId),
    /// Re-paired an address already known (new token or name).
    Updated(HostId),
}

/// Why a pairing was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairError {
    Invalid(String),
    /// The address is paired already with another certificate: replacing it
    /// needs the person's say-so (a changed certificate can be an attack).
    PinChanged {
        host: HostId,
        name: String,
    },
}

pub struct AppCore {
    hosts: Vec<HostConfig>,
    next_id: u64,
    pub loaded: bool,
    demo: bool,
    mock: MockBackend,
    real: Box<dyn Backend>,
    /// Hosts the person disconnected: not dialled again until asked
    /// (Connect, Retry); a pull to refresh leaves them alone.
    held: BTreeSet<HostId>,
    /// Hosts whose connection dropped while Reconnect Automatically was off:
    /// held down too, but a pull to refresh dials them again.
    dropped: BTreeSet<HostId>,
    /// Hosts dialled since launch (or since Demo Mode changed).
    dialled: BTreeSet<HostId>,
    /// Settings › General › Reconnect Automatically.
    auto_reconnect: bool,
    logs: VecDeque<String>,
    alert: Option<Alert>,
    alert_seq: u64,
    attached: BTreeMap<String, bool>,
    now: f64,
    /// The hosts file or the secrets changed and must be written.
    pub hosts_dirty: bool,
    pub secrets_dirty: bool,
}

impl Default for AppCore {
    fn default() -> Self {
        Self::new(Box::new(RealBackend::new(UnboundClient)))
    }
}

impl AppCore {
    /// An app whose real hosts go through `real` (the regina-client adapter).
    pub fn new(real: Box<dyn Backend>) -> Self {
        Self {
            hosts: vec![],
            next_id: 1,
            loaded: false,
            demo: false,
            mock: MockBackend::new(),
            real,
            held: BTreeSet::new(),
            dropped: BTreeSet::new(),
            dialled: BTreeSet::new(),
            auto_reconnect: true,
            logs: VecDeque::new(),
            alert: None,
            alert_seq: 0,
            attached: BTreeMap::new(),
            now: 0.0,
            hosts_dirty: false,
            secrets_dirty: false,
        }
    }

    // ---- persistence -------------------------------------------------------

    /// Loads the hosts file (app storage) and the secrets (the keychain or
    /// keystore). Either may be absent or damaged: what can be read is kept.
    pub fn load(&mut self, hosts_json: Option<&str>, secrets_json: Option<&str>) {
        let file: HostsFile = hosts_json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
        let secrets: BTreeMap<String, HostSecret> =
            secrets_json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
        self.hosts = file
            .hosts
            .into_iter()
            .filter(|h| !h.id.is_empty() && !h.id.contains(crate::model::KEY_SEP))
            .map(|h| {
                let s = secrets.get(&h.id).cloned().unwrap_or_default();
                HostConfig {
                    id: h.id,
                    name: h.name,
                    address: h.address,
                    port: h.port,
                    cert_sha256: s.cert,
                    token: s.token,
                    tcp_address: h.tcp_address,
                    one_time: s.one_time,
                    core_id: h.core_id,
                }
            })
            .collect();
        let max_id = self.hosts.iter().filter_map(|h| h.id.strip_prefix('h')?.parse::<u64>().ok()).max().unwrap_or(0);
        self.next_id = file.next_id.max(max_id + 1).max(1);
        self.loaded = true;
    }

    /// The hosts file: names, addresses, order. No secret is in it.
    pub fn hosts_file(&self) -> String {
        let file = HostsFile {
            version: 1,
            next_id: self.next_id,
            hosts: self
                .hosts
                .iter()
                .map(|h| HostEntry {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    address: h.address.clone(),
                    port: h.port,
                    tcp_address: h.tcp_address.clone(),
                    core_id: h.core_id.clone(),
                })
                .collect(),
        };
        serde_json::to_string(&file).expect("serializable")
    }

    /// Tokens and pins, for the platform's secret store.
    pub fn secrets(&self) -> String {
        let map: BTreeMap<&str, HostSecret> = self
            .hosts
            .iter()
            .map(|h| {
                (
                    h.id.as_str(),
                    HostSecret { token: h.token.clone(), cert: h.cert_sha256.clone(), one_time: h.one_time },
                )
            })
            .collect();
        serde_json::to_string(&map).expect("serializable")
    }

    // ---- hosts ------------------------------------------------------------------

    pub fn demo(&self) -> bool {
        self.demo
    }

    /// Switches between the mock and the real backend, hanging up the other.
    pub fn set_demo(&mut self, on: bool) {
        if on == self.demo {
            return;
        }
        let ids: Vec<HostId> = self.all_configs().into_iter().map(|h| h.id).collect();
        for id in &ids {
            self.backend_mut().disconnect(id);
        }
        self.demo = on;
        self.held.clear();
        self.dropped.clear();
        self.dialled.clear();
        self.attached.clear();
        self.log(if on { "demo mode on: hosts are simulated" } else { "demo mode off" });
    }

    fn backend(&self) -> &dyn Backend {
        if self.demo { &self.mock } else { self.real.as_ref() }
    }

    fn backend_mut(&mut self) -> &mut dyn Backend {
        if self.demo { &mut self.mock } else { self.real.as_mut() }
    }

    /// Every host the screens list: the paired ones, then demo mode's samples.
    pub fn all_configs(&self) -> Vec<HostConfig> {
        let mut all = self.hosts.clone();
        if self.demo {
            all.extend(mock::demo_hosts());
        }
        all
    }

    pub fn paired(&self) -> &[HostConfig] {
        &self.hosts
    }

    fn config(&self, id: &str) -> Option<HostConfig> {
        self.all_configs().into_iter().find(|h| h.id == id)
    }

    fn is_demo_host(id: &str) -> bool {
        mock::demo_hosts().iter().any(|h| h.id == id)
    }

    /// Pairs a host. `replace` allows a known address with another certificate.
    pub fn pair(&mut self, info: PairingInfo, replace: bool) -> Result<PairOutcome, PairError> {
        if info.address.trim().is_empty() || info.token.trim().is_empty() || info.port == 0 {
            return Err(PairError::Invalid("The pairing is incomplete.".into()));
        }
        // herdr-core has no trust on first use and regina-client dials only a
        // pinned certificate: a host without a pin could never connect, and
        // its token would go to whoever answered first.
        if pairing::normalize_fingerprint(&info.cert_sha256).map_or(true, |f| f.is_empty() || f != info.cert_sha256) {
            return Err(PairError::Invalid("The pairing has no valid certificate fingerprint.".into()));
        }
        // A one-time code past its expiry would be refused by the core: say so now.
        if info.one_time && info.expires_at > 0 && self.now > 0.0 && (info.expires_at as f64) * 1000.0 < self.now {
            return Err(PairError::Invalid(
                "This pairing code has expired. Show a new one on the host (`rgn pair`).".into(),
            ));
        }
        let same =
            self.hosts.iter().position(|h| h.address.eq_ignore_ascii_case(info.address.trim()) && h.port == info.port);
        if let Some(i) = same {
            let h = &self.hosts[i];
            if h.cert_sha256 != info.cert_sha256 && !replace {
                return Err(PairError::PinChanged { host: h.id.clone(), name: h.name.clone() });
            }
            let id = h.id.clone();
            let name = if info.name.trim().is_empty() { h.name.clone() } else { info.name.trim().to_string() };
            self.backend_mut().forget(&id);
            let h = &mut self.hosts[i];
            h.name = name;
            if !info.tcp_address.is_empty() {
                h.tcp_address = info.tcp_address;
            }
            h.token = info.token.trim().to_string();
            h.one_time = info.one_time;
            if !info.core_id.is_empty() {
                h.core_id = info.core_id;
            }
            h.cert_sha256 = info.cert_sha256;
            self.held.remove(&id);
            self.dropped.remove(&id);
            self.hosts_dirty = true;
            self.secrets_dirty = true;
            self.log(format!("re-paired {}", self.hosts[i].endpoint()));
            return Ok(PairOutcome::Updated(id));
        }
        let id = format!("h{}", self.next_id);
        self.next_id += 1;
        let name =
            if info.name.trim().is_empty() { info.address.trim().to_string() } else { info.name.trim().to_string() };
        let config = HostConfig {
            id: id.clone(),
            name,
            address: info.address.trim().to_string(),
            port: info.port,
            cert_sha256: info.cert_sha256,
            token: info.token.trim().to_string(),
            tcp_address: info.tcp_address,
            one_time: info.one_time,
            core_id: info.core_id,
        };
        self.log(format!("paired {} as {}", config.endpoint(), config.name));
        self.hosts.push(config);
        self.hosts_dirty = true;
        self.secrets_dirty = true;
        Ok(PairOutcome::Added(id))
    }

    pub fn rename_host(&mut self, id: &str, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A host needs a name.".into());
        }
        if name.chars().count() > 64 {
            return Err("Keep the name under 64 characters.".into());
        }
        let h = self.hosts.iter_mut().find(|h| h.id == id).ok_or("That host is no longer paired.")?;
        h.name = name.to_string();
        self.hosts_dirty = true;
        Ok(())
    }

    pub fn remove_host(&mut self, id: &str) -> Result<(), String> {
        let before = self.hosts.len();
        self.hosts.retain(|h| h.id != id);
        if self.hosts.len() == before {
            return Err("That host is no longer paired.".into());
        }
        self.backend_mut().forget(id);
        self.mock.forget(id);
        self.real.forget(id);
        self.held.remove(id);
        self.dropped.remove(id);
        self.hosts_dirty = true;
        self.secrets_dirty = true;
        self.log(format!("removed host {id}"));
        Ok(())
    }

    /// Moves a paired host `delta` places in the list (negative is up).
    pub fn move_host(&mut self, id: &str, delta: i64) -> Result<(), String> {
        let i = self.hosts.iter().position(|h| h.id == id).ok_or("That host is no longer paired.")?;
        let j = (i as i64 + delta).clamp(0, self.hosts.len() as i64 - 1) as usize;
        if i != j {
            let h = self.hosts.remove(i);
            self.hosts.insert(j, h);
            self.hosts_dirty = true;
        }
        Ok(())
    }

    pub fn connect(&mut self, id: &str) {
        self.held.remove(id);
        self.dropped.remove(id);
        self.dialled.insert(id.to_string());
        if let Some(c) = self.config(id) {
            let now = self.now;
            // A failed host is dialled anew.
            if matches!(self.backend().state(id), ConnectionState::Failed { .. }) {
                self.backend_mut().disconnect(id);
            }
            self.backend_mut().connect(&c, now);
        }
    }

    pub fn disconnect(&mut self, id: &str) {
        self.held.insert(id.to_string());
        self.dropped.remove(id);
        self.backend_mut().disconnect(id);
    }

    /// Pull to refresh: dial again every host that is not connected, except
    /// the ones the person disconnected (a connection that dropped while
    /// Reconnect Automatically was off is dialled again).
    pub fn refresh(&mut self) {
        for c in self.all_configs() {
            if !self.backend().state(&c.id).is_connected() && !self.held.contains(&c.id) {
                self.connect(&c.id);
            }
        }
    }

    /// With it off, a host whose connection drops stays down until Retry,
    /// Connect or a pull to refresh; every host is still dialled once at launch.
    pub fn set_auto_reconnect(&mut self, on: bool) {
        if on && !self.auto_reconnect {
            // Turned back on: what dropped meanwhile is dialled again.
            self.dropped.clear();
        }
        self.auto_reconnect = on;
    }

    // ---- time ----------------------------------------------------------------------

    /// Advances to `now_ms`: dials hosts never dialled, drains the backend's
    /// events into the log, alerts and learned pins.
    pub fn tick(&mut self, now_ms: f64) {
        if now_ms.is_finite() {
            self.now = self.now.max(now_ms);
        }
        let now = self.now;
        for c in self.all_configs() {
            let first = !self.dialled.contains(&c.id);
            if self.backend().state(&c.id) == ConnectionState::Disconnected
                && !self.held.contains(&c.id)
                && !self.dropped.contains(&c.id)
                && (first || self.auto_reconnect)
            {
                self.dialled.insert(c.id.clone());
                self.backend_mut().connect(&c, now);
            }
        }
        let events = self.backend_mut().poll(now);
        for e in events {
            match e {
                BackendEvent::Log { host, line } => self.log(format!("{host}: {line}")),
                BackendEvent::State { host, state } => {
                    if matches!(state, ConnectionState::Reconnecting { .. }) && !self.auto_reconnect {
                        // The client would retry on its own: hang up instead, as asked.
                        self.log(format!("{host}: connection lost; not reconnecting (Reconnect Automatically is off)"));
                        self.backend_mut().disconnect(&host);
                        self.dropped.insert(host);
                    }
                }
                BackendEvent::StatusChanged { key, to, .. } if to.notifies() => self.raise(&key, to),
                BackendEvent::TokenIssued { host, token } => self.keep_device_token(&host, token.0),
                _ => {}
            }
        }
    }

    /// The one-time secret was redeemed: keep the device's token in its place.
    fn keep_device_token(&mut self, host: &str, token: String) {
        let Some(h) = self.hosts.iter_mut().find(|h| h.id == host) else { return };
        if token.trim().is_empty() {
            return;
        }
        h.token = token;
        h.one_time = false;
        self.secrets_dirty = true;
        self.log(format!("{host}: paired; this device's own token replaces the one-time secret"));
    }

    fn raise(&mut self, key: &TerminalKey, to: Status) {
        let Some((row, _)) = self.find_row(key) else { return };
        self.alert_seq += 1;
        self.alert = Some(Alert {
            tag: key.encode(),
            title: match to {
                Status::Blocked => format!("{} needs you", row.title),
                _ => format!("{} is done", row.title),
            },
            body: if row.detail.is_empty() { format!("{} on {}", row.cwd, row.host_name) } else { row.detail.clone() },
            url: format!("/terminal/{}", key.encode()),
        });
    }

    fn log(&mut self, line: impl Into<String>) {
        let secs = (self.now / 1000.0).floor();
        self.logs.push_back(format!("[{:>6.0}s] {}", secs, line.into()));
        while self.logs.len() > LOG_LINES {
            self.logs.pop_front();
        }
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs.iter().cloned().collect()
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    // ---- views ----------------------------------------------------------------------

    fn row(&self, h: &HostConfig, ws_name: &str, t: &crate::model::Terminal, now_epoch: f64) -> SessionRow {
        let home = self.backend().server_info(&h.id).map(|s| s.home).unwrap_or_default();
        SessionRow {
            key: TerminalKey::new(h.id.clone(), t.id.clone()).encode(),
            title: t.display_title(),
            cwd: short_cwd(&t.cwd, &home),
            detail: t.detail(),
            app: t.app(),
            status: t.status,
            ago: relative_time(now_epoch, t.last_activity_ms),
            workspace: ws_name.to_string(),
            host_name: h.name.clone(),
        }
    }

    fn find_row(&self, key: &TerminalKey) -> Option<(SessionRow, String)> {
        let h = self.config(&key.host)?;
        for w in self.backend().workspaces(&key.host) {
            if let Some(t) = w.terminals.iter().find(|t| t.id == key.terminal) {
                return Some((self.row(&h, &w.name, t, self.now), w.id.clone()));
            }
        }
        None
    }

    fn ordered_hosts(&self, active: &str) -> Vec<HostConfig> {
        let all = self.all_configs();
        let active_id = self.active_id(active);
        let mut ordered: Vec<HostConfig> = all.iter().filter(|h| h.id == active_id).cloned().collect();
        ordered.extend(all.into_iter().filter(|h| h.id != active_id));
        ordered
    }

    /// The active host: the chosen one while it is listed, else the first.
    pub fn active_id(&self, chosen: &str) -> String {
        let all = self.all_configs();
        if all.iter().any(|h| h.id == chosen) {
            chosen.to_string()
        } else {
            all.first().map(|h| h.id.clone()).unwrap_or_default()
        }
    }

    /// Ages are relative to the last `tick`, whose time is the wall clock in
    /// epoch milliseconds (a core reports activity on that clock too).
    pub fn home(&self, q: &HomeQuery) -> HomeView {
        let needle = q.query.trim().to_lowercase();
        let statuses: Vec<Status> = q.statuses.iter().filter_map(|s| Status::from_id(s)).collect();
        let active = self.active_id(&q.active);
        let clock = self.now;
        let mut view = HomeView {
            active_host: active.clone(),
            active_name: self.config(&active).map(|h| h.name).unwrap_or_default(),
            alert: self.alert.clone(),
            alert_seq: self.alert_seq,
            ..Default::default()
        };
        for h in self.ordered_hosts(&active) {
            if !q.host.is_empty() && q.host != h.id {
                continue;
            }
            let state = self.backend().state(&h.id);
            let mut block = HostBlock {
                id: h.id.clone(),
                name: h.name.clone(),
                symbol: MachineKind::guess(&h.name).symbol().into(),
                state_kind: state.kind().into(),
                state_label: state.label(),
                active: h.id == active,
                demo: Self::is_demo_host(&h.id),
                workspaces: vec![],
            };
            for w in self.backend().workspaces(&h.id) {
                let wkey = format!("{}{}{}", h.id, crate::model::KEY_SEP, w.id);
                let all_rows: Vec<SessionRow> = w.terminals.iter().map(|t| self.row(&h, &w.name, t, clock)).collect();
                view.total += all_rows.len();
                let rows: Vec<SessionRow> = all_rows
                    .into_iter()
                    .filter(|r| statuses.is_empty() || statuses.contains(&r.status))
                    .filter(|r| {
                        needle.is_empty()
                            || [&r.title, &r.cwd, &r.detail, &r.workspace]
                                .iter()
                                .any(|f| f.to_lowercase().contains(&needle))
                            || r.app.display().to_lowercase().contains(&needle)
                    })
                    .collect();
                view.shown += rows.len();
                let filtering = !needle.is_empty() || !statuses.is_empty();
                if filtering && rows.is_empty() {
                    continue;
                }
                block.workspaces.push(WorkspaceSection {
                    collapsed: !filtering && q.collapsed.contains(&wkey),
                    key: wkey,
                    name: w.name.clone(),
                    status: w.status(),
                    count: rows.len(),
                    rows,
                });
            }
            let filtering = !needle.is_empty() || !statuses.is_empty();
            if filtering && block.workspaces.is_empty() {
                continue;
            }
            if block.active && view.banner_kind.is_empty() && !state.is_connected() {
                view.banner_kind = state.kind().into();
                view.banner_text = match &state {
                    ConnectionState::Disconnected => format!("{} is offline.", h.name),
                    ConnectionState::Failed { reason } => format!("Can’t reach {}: {}", h.name, reason),
                    other => format!("{}: {}", h.name, other.label()),
                };
                view.banner_host = h.id.clone();
            }
            view.hosts.push(block);
        }
        if self.all_configs().is_empty() {
            view.empty = "no-hosts".into();
        } else if view.shown == 0 && (!needle.is_empty() || !statuses.is_empty() || !q.host.is_empty()) {
            view.empty = "no-match".into();
        }
        view
    }

    pub fn host_rows(&self) -> Vec<HostRow> {
        let all = self.all_configs();
        let paired = self.hosts.len();
        all.iter()
            .enumerate()
            .map(|(i, h)| {
                let state = self.backend().state(&h.id);
                let demo = Self::is_demo_host(&h.id);
                HostRow {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    endpoint: h.endpoint(),
                    fingerprint: pairing::display_fingerprint(&h.cert_sha256),
                    trust: if h.one_time { "redeeming".into() } else { "pinned".into() },
                    state_kind: state.kind().into(),
                    state_label: state.label(),
                    demo,
                    can_move_up: !demo && i > 0,
                    can_move_down: !demo && i + 1 < paired,
                }
            })
            .collect()
    }

    pub fn terminal(&self, key_text: &str) -> TerminalView {
        let missing = |key: &str| TerminalView {
            key: key.to_string(),
            exists: false,
            title: "Terminal".into(),
            cwd: String::new(),
            workspace: String::new(),
            host_name: String::new(),
            app: AppKind::Generic,
            status: Status::Idle,
            connected: false,
            screen: Screen::default(),
            echo_channel: false,
        };
        let Some(key) = TerminalKey::decode(key_text) else { return missing(key_text) };
        let connected = self.backend().state(&key.host).is_connected();
        match self.find_row(&key) {
            Some((row, _)) => TerminalView {
                key: key_text.to_string(),
                exists: true,
                title: row.title,
                cwd: row.cwd,
                workspace: row.workspace,
                host_name: row.host_name,
                app: row.app,
                status: row.status,
                connected,
                screen: self.backend().screen(&key).unwrap_or_default(),
                echo_channel: *self.attached.get(key_text).unwrap_or(&false),
            },
            None => {
                let mut v = missing(key_text);
                v.connected = connected;
                v.host_name = self.config(&key.host).map(|h| h.name).unwrap_or_default();
                v
            }
        }
    }

    pub fn switcher(&self, host: &str) -> SwitcherView {
        let configs = self.all_configs();
        let id = self.active_id(host);
        let h = configs.iter().find(|h| h.id == id).cloned();
        let mut cards = vec![];
        if let Some(h) = &h {
            for w in self.backend().workspaces(&h.id) {
                for t in &w.terminals {
                    let row = self.row(h, &w.name, t, self.now);
                    let key = TerminalKey::new(h.id.clone(), t.id.clone());
                    cards.push(SwitcherCard {
                        key: row.key,
                        title: row.title,
                        cwd: row.cwd,
                        app: row.app,
                        status: row.status,
                        workspace: w.name.clone(),
                        screen: self.backend().screen(&key).unwrap_or_default(),
                    });
                }
            }
        }
        SwitcherView {
            host: id,
            host_name: h.map(|h| h.name).unwrap_or_default(),
            hosts: configs.into_iter().map(|h| (h.id, h.name)).collect(),
            cards,
        }
    }

    pub fn diagnostics(&self) -> Vec<HostDiagnostics> {
        self.all_configs()
            .into_iter()
            .map(|h| {
                let d = self.backend().diagnostics(&h.id);
                let state = self.backend().state(&h.id);
                let echo = d.server.features.iter().any(|f| f == "regina_echo");
                HostDiagnostics {
                    endpoint: h.endpoint(),
                    state: state.label(),
                    transport: d.transport.map(|t| t.label().to_string()).unwrap_or_else(|| "—".into()),
                    fallback: if d.fallback_reason.is_empty() {
                        "QUIC over UDP first; pinned TCP+TLS if UDP is blocked or degraded".into()
                    } else {
                        d.fallback_reason.clone()
                    },
                    rtt: d.rtt_ms.map(|r| format!("{r:.0} ms")).unwrap_or_else(|| "—".into()),
                    traffic: format!("{} in, {} out", bytes(d.bytes_in), bytes(d.bytes_out)),
                    server_version: if d.server.version.is_empty() { "—".into() } else { d.server.version.clone() },
                    features: if d.server.features.is_empty() { "—".into() } else { d.server.features.join(", ") },
                    echo: if !state.is_connected() {
                        "—".into()
                    } else if echo {
                        "Available (regina_echo)".into()
                    } else {
                        "Unavailable: this core predates regina_echo".into()
                    },
                    last_error: d.last_error,
                    id: h.id,
                    name: h.name,
                }
            })
            .collect()
    }

    /// A plain-text report for support: app state, each host's connection and
    /// the log. Holds no token; fingerprints are public.
    pub fn diagnostics_report(&self, version: &str) -> String {
        let mut out = format!(
            "Regina mobile {version}\nbackend: {}\ndemo mode: {}\npaired hosts: {}\n\n",
            self.backend().kind(),
            if self.demo { "on" } else { "off" },
            self.hosts.len()
        );
        for d in self.diagnostics() {
            out.push_str(&format!(
                "[{}] {}\n  endpoint: {}\n  state: {}\n  transport: {}\n  fallback: {}\n  rtt: {}\n  traffic: {}\n  core: {}\n  features: {}\n  echo prediction: {}\n  last error: {}\n",
                d.id,
                d.name,
                d.endpoint,
                d.state,
                d.transport,
                d.fallback,
                d.rtt,
                d.traffic,
                d.server_version,
                d.features,
                d.echo,
                if d.last_error.is_empty() { "—" } else { &d.last_error }
            ));
        }
        out.push_str("\nlog:\n");
        for l in &self.logs {
            out.push_str(l);
            out.push('\n');
        }
        out
    }

    // ---- terminals ----------------------------------------------------------------

    pub fn attach(&mut self, key_text: &str, cols: u16, rows: u16) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        let a = self.backend_mut().attach(&key, cols, rows)?;
        self.attached.insert(key_text.to_string(), a.echo_channel);
        Ok(())
    }

    pub fn detach(&mut self, key_text: &str) {
        if let Some(key) = TerminalKey::decode(key_text) {
            self.backend_mut().detach(&key);
        }
        self.attached.remove(key_text);
    }

    pub fn send_input(&mut self, key_text: &str, bytes: &[u8]) -> Result<u64, BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        let now = self.now;
        self.backend_mut().send_input(&key, bytes, now)
    }

    pub fn resize(&mut self, key_text: &str, cols: u16, rows: u16) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        self.backend_mut().resize(&key, cols, rows)
    }

    pub fn rename_terminal(&mut self, key_text: &str, title: &str) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        if title.chars().count() > 80 {
            return Err(BackendError::Refused("Keep the name under 80 characters.".into()));
        }
        self.backend_mut().rename_terminal(&key, title)
    }

    pub fn close_terminal(&mut self, key_text: &str) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        self.detach(key_text);
        self.backend_mut().close_terminal(&key)
    }

    /// Opens a shell in `workspace_key` (`host~workspace`), or in the host's first workspace.
    pub fn new_terminal(&mut self, host: &str, workspace_key: &str) -> Result<String, BackendError> {
        let ws = match TerminalKey::decode(workspace_key) {
            Some(k) if k.host == host => k.terminal,
            _ => self
                .backend()
                .workspaces(host)
                .first()
                .map(|w| w.id.clone())
                .ok_or_else(|| BackendError::NotFound("a workspace on this host".into()))?,
        };
        let now = self.now;
        self.backend_mut().create_terminal(host, &ws, now).map(|k| k.encode())
    }

    /// Every terminal key on a host, in order (the switcher's pages).
    pub fn terminal_keys(&self, host: &str) -> Vec<String> {
        self.backend()
            .workspaces(host)
            .iter()
            .flat_map(|w| w.terminals.iter().map(|t| TerminalKey::new(host, t.id.clone()).encode()))
            .collect()
    }
}

fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}
