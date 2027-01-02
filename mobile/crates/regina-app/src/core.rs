//! The app's state: the paired hosts (with their persistence), the active
//! backend (the real one, or the mock in demo mode), what the screens show
//! (home, terminal, switcher, diagnostics) and the notifications a status
//! change raises. Pure: no clock, no I/O; the caller passes the time and
//! writes what [`AppCore::hosts_file`] and [`AppCore::secrets`] answer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::backend::{Backend, BackendError, BackendEvent, NewIn, Op, TermStream};
use crate::layout::{self, Op as LayoutOp};
use crate::machines::{self, MachineRow};
use crate::mock::{self, MockBackend};
use crate::model::{
    AppKind, ConnectionState, HostConfig, HostId, MachineKind, Status, TerminalKey, Transport, Workspace,
    relative_time, short_cwd,
};
use crate::pairing::{self, PairingInfo};
use crate::real::{RealBackend, UnlinkedClient};
use crate::screen::Screen;

mod pane_ops;
pub use pane_ops::{FloatView, PaneDivider, PaneLayoutView, PanePlace};
mod worktrees;
mod icons;
mod agent_theme;
mod telegram;
mod file_links;
pub use file_links::PathAnswer;
mod file_browser;
pub use file_browser::{Listing, Viewing};
mod blocks;
pub use blocks::BlocksSnapshot;
pub use worktrees::{WorktreeRow, WorktreeView};

/// A task goes to a new program this long after it started (it needs a moment to listen).
const TASK_DELAY_MS: f64 = 4000.0;
const LOG_LINES: usize = 400;
/// The generation of the previous (desktop) app's import this build knows. A
/// store marked with an older one is asked again once: the first import could
/// carry QUIC machines only, so this computer's socket and the ssh machines
/// were left out and have to be looked for. A newer one is never asked below.
pub const LEGACY_IMPORT_VERSION: u32 = 2;
/// The version the marker had while it was a boolean (`old_import_done`): that
/// import ran and carried the QUIC machines, and nothing else.
const LEGACY_IMPORT_V1: u32 = 1;
/// A core on this computer is imported under this name (the plan's and the
/// launch's own name for it).
const LOCAL_HOST_NAME: &str = "This computer";
/// Attached terminals' frames held for a caller that has not taken them
/// (`take_stream`). The app takes them after every tick; this only bounds a
/// caller that never does.
pub const MAX_STREAM: usize = 65_536;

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
    /// Terminals blocked waiting for the person, on every host: the app icon's badge.
    pub attention: usize,
    /// A message about the spaces and tabs (a failed save), numbered like the alert.
    pub note: String,
    pub note_seq: u64,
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
    /// The document space this section is (`""`: a plain folder group), and where it can move.
    pub space: String,
    /// The machine whose document holds it (`""`: this host core's own). A move
    /// never crosses documents, so `pos`, `can_up` and `can_down` count among the
    /// spaces of this machine only.
    pub machine: String,
    /// Its place among its machine's spaces (1 = first; 0 when not one).
    pub pos: usize,
    pub can_up: bool,
    pub can_down: bool,
    /// Its git as the desktop sidebar last read it (`None`: not a repo, not read yet, or not a space).
    pub git: Option<crate::git::GitInfo>,
    /// Its project's icon as the desktop sidebar last read it, a `data:` URL ("": none, not read
    /// yet, or not a space): drawn instead of the letter ([`crate::project_icons`]).
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    /// `host~terminal`, the terminal route's parameter.
    pub key: String,
    pub title: String,
    pub cwd: String,
    pub detail: String,
    /// Live status/permission/activity snippet (OSC 7501 status_message, else detail).
    pub status_detail: String,
    /// Human-readable blocked label (`Waiting for permission`, etc.) when blocked, else empty.
    pub blocked_label: String,
    pub app: AppKind,
    pub status: Status,
    pub ago: String,
    pub workspace: String,
    pub host_id: String,
    pub host_name: String,
    /// What it runs as 0.1.27 showed it (its logo), and whether the Agents panel lists it.
    pub program: crate::programs::Program,
    pub agent: bool,
    /// The icon of the project its folder is in, a `data:` URL ("": none, or not read): the
    /// desktop sidebar's folder groups draw it unless an agent runs there ([`crate::project_icons`]).
    pub project_icon: String,
}

/// One host's machines, as its core last listed them, and the calls in flight.
#[derive(Clone, Debug, Default)]
struct MachineBook {
    rows: Vec<MachineRow>,
    /// A list came at least once.
    listed: bool,
    /// Why the last list failed ("" when it did not).
    error: String,
    /// What the last add, rename or remove said.
    note: String,
    /// The `machine.list` call in flight.
    listing: Option<u64>,
    /// Add, rename and remove calls in flight, with what to say when they end.
    ops: BTreeMap<u64, (String, String)>,
    /// When the list was last asked for (ms; 0: never).
    asked_at: f64,
}

/// A host's core offering a previous server's state to import (COMPAT H9):
/// asked once per connection (`server.status.previous_state`), and again
/// every [`PREVIOUS_POLL_MS`] while an import it started runs (a failed one
/// leaves the core up, with `server.status.import_error`).
#[derive(Clone, Debug, Default)]
struct PreviousBook {
    /// Asked on this connection already.
    asked: bool,
    /// The `server.status` call in flight.
    status: Option<u64>,
    /// When `server.status` was last asked (ms).
    asked_at: f64,
    /// The previous state folder the core offers ("" when none).
    path: String,
    /// The `server.import_previous` call in flight.
    importing: Option<u64>,
    /// When the core said an import started (ms; 0: none running).
    started_at: f64,
    /// Why the last import failed, as the core says it ("" when it did not).
    error: String,
    /// What the last import said.
    note: String,
    /// Whether Codex on this host has an installed resume hook awaiting `/hooks` trust.
    codex_trust_needed: bool,
    /// Message explaining how to trust the Codex resume hook (`/hooks`).
    codex_trust_message: String,
}

/// How often a running import is asked after (ms), and how long at most.
const PREVIOUS_POLL_MS: f64 = 2_000.0;
const PREVIOUS_WAIT_MS: f64 = 120_000.0;
/// How often a host whose core lists another machine's terminals is asked for its machines
/// while the Machines screen is not open (ms).
const MIRROR_LIST_MS: f64 = 30_000.0;

/// The one-button import prompt for one host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreviousView {
    /// The host's core found a previous server's state and offers it.
    pub offered: bool,
    pub path: String,
    pub busy: bool,
    pub note: String,
    /// The last import failed: why ("" when it did not). The button tries again.
    pub error: String,
    /// Whether Codex on this host still requires `/hooks` trust for its resume hook.
    pub codex_trust_needed: bool,
    /// Clear user-facing notice telling the owner to run `/hooks` in Codex.
    pub codex_trust_message: String,
}

/// Whether `server.status` reports that Codex requires `/hooks` trust for its resume hook.
pub fn codex_trust_status(status_json: &str) -> (bool, String) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(status_json) else {
        return (false, String::new());
    };
    let needed = v["resume_hooks"]["codex_trust_needed"].as_bool().unwrap_or(false);
    let msg = if needed {
        v["resume_hooks"]["codex_trust_message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Codex resume hook is installed. Open Codex and run /hooks to trust it.")
            .to_string()
    } else {
        String::new()
    };
    (needed, msg)
}

/// The previous state folder a `server.status` answer offers, if any.
pub fn previous_path(status_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(status_json).ok()?;
    v.get("previous_state")?.get("path")?.as_str().filter(|p| !p.is_empty()).map(str::to_owned)
}

/// What a `server.status` answer says about an import: one running, and the
/// last one's failure ("" when it did not fail).
pub fn import_status(status_json: &str) -> (bool, String) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(status_json) else { return (false, String::new()) };
    let error = v.get("import_error").map_or(String::new(), |e| {
        let msg = e["message"].as_str().unwrap_or("the import failed");
        match e["hint"].as_str().filter(|h| !h.is_empty()) {
            Some(h) => format!("{msg} ({h})"),
            None => msg.to_string(),
        }
    });
    (v.get("importing").is_some_and(|i| !i.is_null()), error)
}

/// What the Machines screen shows for one host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachinesView {
    pub connected: bool,
    pub listed: bool,
    pub error: String,
    pub note: String,
    pub busy: bool,
    pub rows: Vec<MachineRow>,
}

/// A change to a host's machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineOp {
    Add { target: String, via: bool, name: String, temporary: bool },
    Rename { name: String, new_name: String },
    Remove { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    /// The notification's tag: a newer one for the same terminal replaces it.
    pub tag: String,
    pub title: String,
    pub body: String,
    /// The route a tap opens.
    pub url: String,
    /// `urgent`, `error`, `waiting`, `done`, `command` or `message` (crate::notify): which
    /// setting allows it and which attention sound it gets.
    pub kind: String,
    /// The agent it is about (`claude@regina`): what "turn these off" names, and how the toast says it.
    pub agent: String,
    pub agent_label: String,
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
    /// `pinned`: every paired host has its certificate pinned (no trust on first use).
    pub trust: String,
    pub state_kind: String,
    pub state_label: String,
    pub demo: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
    /// This computer's own core, reached over its socket.
    pub local: bool,
}

/// The terminal screen's header and canvas input.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalView {
    pub key: String,
    pub exists: bool,
    pub title: String,
    pub cwd: String,
    pub workspace: String,
    pub host: HostId,
    pub host_name: String,
    pub app: AppKind,
    pub status: Status,
    pub connected: bool,
    /// True while the host is actively connecting or auto-reconnecting (QUIC backoff):
    /// the UI shows a subtle non-blocking progress indicator instead of a Retry screen.
    pub reconnecting: bool,
    /// Why the host is not connected (`""` while it is): what the terminal
    /// screen shows with a Retry button instead of loading forever.
    pub offline: String,
    pub screen: Screen,
    pub echo_channel: bool,
    /// A request to the core is in flight: `Attaching…`, `Closing…`, `Renaming…`,
    /// or a failure's reason (the terminal screen shows it under the header).
    pub pending: String,
    /// The machine whose document holds the terminal's space (`""`: the host core's own).
    pub machine: String,
    /// The id of the document space the terminal is in (`""`: none), and that space's tabs.
    pub space: String,
    pub tabs: Vec<TabView>,
    /// Where Tab Next/Previous and Space Next/Previous go (a terminal key; `""` when nowhere), wrapping around.
    pub tab_prev: String,
    pub tab_next: String,
    pub space_prev: String,
    pub space_next: String,
}

/// A space of the workspace document, as the tab bar and the lists show it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceView {
    pub id: String,
    pub name: String,
    pub folder: String,
    /// The machine whose document holds it (`""`: this host core's own).
    pub machine: String,
    pub tabs: Vec<TabView>,
}

/// A tab with a live terminal, or a terminal no tab holds (`loose`, with no id).
#[derive(Clone, Debug, PartialEq)]
pub struct TabView {
    pub id: String,
    pub label: String,
    /// The name the person gave it (`""`: it is called by its number).
    pub name: String,
    /// `host~terminal` of the one a click opens (the tab's first).
    pub key: String,
    pub terminals: Vec<String>,
    pub loose: bool,
    /// Its place in the space's document (1 = first; 0 for a loose terminal) and where it can move.
    pub pos: usize,
    pub can_left: bool,
    pub can_right: bool,
    /// Put away on this screen ([`AppCore::set_settled`]): still running, out of
    /// the tab lists and the Tab Next/Previous walk. Never a loose terminal.
    pub settled: bool,
    /// A terminal of the tab is waiting for the person (`Status::Blocked`): the
    /// tab stays in the lists and the walk, whatever the person settled.
    pub blocked: bool,
    /// The most urgent status of its live terminals (blocked, then running, then
    /// done, else idle): the same per-terminal status the sidebar's Agents list
    /// draws, so a tab's spinner or dot matches the sidebar's.
    pub status: Status,
    /// Its lead terminal (the first agent among its live terminals, else the
    /// first): where it is (`~` for the home directory), its title, and how it shows.
    /// `title` and `detail` are the sidebar rows' own ([`SessionRow::title`] and
    /// [`SessionRow::status_detail`], the same functions), so Go to... says what the sidebar says.
    pub cwd: String,
    pub title: String,
    pub detail: String,
    pub app: AppKind,
    pub program: crate::programs::Program,
    /// The lead terminal runs an agent (Claude Code, Antigravity, ...).
    pub agent: bool,
}

impl TabView {
    /// What the tab strip and phone tab bar call this tab: an explicit tab name first; for an agent
    /// tab, its live sidebar status (`detail`), else its sidebar title (`title`), before falling
    /// back to `cwd` or `label`. Non-agent shell tabs keep showing their current path (`cwd`).
    pub fn tab_text(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else if self.agent {
            if !self.detail.is_empty() {
                &self.detail
            } else if !self.title.is_empty() {
                &self.title
            } else if !self.cwd.is_empty() {
                &self.cwd
            } else {
                &self.label
            }
        } else if !self.cwd.is_empty() {
            &self.cwd
        } else if !self.title.is_empty() {
            &self.title
        } else {
            &self.label
        }
    }
}

/// A space and its tabs as the desktop's Go to... dialog lists them: every
/// space of every host, the active host first.
#[derive(Clone, Debug, PartialEq)]
pub struct GotoSpace {
    /// `host~workspace`, the sidebar section's key (its avatar colour comes from it).
    pub key: String,
    pub name: String,
    pub host: HostId,
    pub host_name: String,
    pub tabs: Vec<TabView>,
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

/// One pane of a tab's picture: where it sits (fractions 0..1 of the tab) and its screen.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewTile {
    pub key: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub screen: Screen,
}

/// One tab (or a loose terminal no tab holds) of the overview.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewTab {
    /// The document tab id (`""` for a loose terminal).
    pub id: String,
    /// `host~terminal` the card opens (the [`TabView::key`]).
    pub key: String,
    /// The [`TabView::label`].
    pub label: String,
    /// The tab holding the active terminal.
    pub active: bool,
    /// The [`TabView::settled`] of the tab: put away on this screen.
    pub settled: bool,
    pub tiles: Vec<OverviewTile>,
    /// Keys of the neighbouring cards for the arrow keys (`""`: stay).
    pub left: String,
    pub right: String,
    pub up: String,
    pub down: String,
}

/// A space of the overview: the cards of its tabs in document order.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewSpace {
    pub id: String,
    pub name: String,
    pub tabs: Vec<OverviewTab>,
}

/// The overview of one host: every space of its document, every tab as a picture of its panes.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewView {
    pub host: HostId,
    pub host_name: String,
    pub spaces: Vec<OverviewSpace>,
}

/// Where the arrow keys go from card `index` of an overview: the cards laid out
/// in rows of `columns`, each space starting a new row, `groups` being the
/// number of cards of each space in order. `left` and `right` step one card,
/// `up` and `down` one visual row keeping the column (the last card of a shorter
/// row), across the border of two spaces too. The answer is the same index when
/// there is nowhere to go.
pub fn overview_step(groups: &[usize], columns: usize, index: usize, key: &str) -> usize {
    /// A row of cards: the index of its first card and how many it holds.
    struct Row {
        start: usize,
        len: usize,
    }
    let columns = columns.max(1);
    let mut rows: Vec<Row> = Vec::new();
    let mut start = 0;
    for &count in groups {
        let mut left = count;
        while left > 0 {
            let len = left.min(columns);
            rows.push(Row { start, len });
            start += len;
            left -= len;
        }
    }
    let total = start;
    let Some(here) = rows.iter().position(|r| index >= r.start && index < r.start + r.len) else { return index };
    let col = index - rows[here].start;
    let into = |row: &Row| row.start + col.min(row.len.saturating_sub(1));
    match key {
        "left" if index > 0 => index - 1,
        "right" if index + 1 < total => index + 1,
        // One row on screen, keeping the column (the old app's rule), across spaces too.
        "up" if here > 0 => into(&rows[here - 1]),
        "down" if here + 1 < rows.len() => into(&rows[here + 1]),
        _ => index,
    }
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

/// The hosts file as it is written; [`AppCore::load`] reads it as a
/// [`serde_json::Value`] so one damaged entry never drops the rest.
#[derive(Serialize)]
struct HostsFile {
    version: u32,
    next_id: u64,
    hosts: Vec<HostEntry>,
    /// Which generation of the previous (desktop) app's import ran on this
    /// computer (0: none, 1: the one that could carry QUIC machines only, 2:
    /// the one that also carries this computer's socket and the ssh machines).
    /// A launch asks while it is below [`LEGACY_IMPORT_VERSION`], or while the
    /// host list is empty again.
    old_import_version: u32,
    /// A core on this computer was removed by the person: it is not put back
    /// on the next launch (off the file until it is true).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_removed: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct HostEntry {
    id: String,
    name: String,
    address: String,
    port: u16,
    #[serde(default)]
    tcp_address: String,
    /// Every address the pairing code listed, best first. Absent in a file a
    /// build before this one wrote, which kept one address per transport.
    #[serde(default)]
    quic_candidates: Vec<String>,
    #[serde(default)]
    tcp_candidates: Vec<String>,
    /// The address and transport that last reached the core.
    #[serde(default)]
    last_good: Option<crate::model::LastGood>,
    #[serde(default)]
    core_id: String,
    /// A core on this computer, at its socket: no address and no secrets.
    #[serde(default)]
    local_socket: String,
    /// A core reached over ssh, and how (a target, or a `via` command line).
    #[serde(default)]
    ssh_target: String,
    #[serde(default)]
    ssh_via: bool,
    #[serde(default)]
    ssh_session: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct HostSecret {
    token: String,
    cert: String,
}

/// A paired host as a build before the integration stored it (one secret,
/// full records: the transport's own store). Read once, at load, so an
/// upgrade keeps every pairing; written nowhere.
#[derive(Clone, PartialEq, Default)]
pub struct LegacyHost {
    pub name: String,
    /// `host:port` (empty: an ssh-only or local host).
    pub address: String,
    pub tcp_address: Option<String>,
    pub cert_pin: String,
    pub token: String,
    pub core_id: Option<String>,
    /// A core on this computer, at its socket path.
    pub local_socket: Option<String>,
    /// A core reached over ssh: an ssh target, or (`ssh_via`) a command line.
    pub ssh_target: Option<String>,
    pub ssh_via: bool,
    pub ssh_session: Option<String>,
}

// Never the token, as `HostConfig` and `ClientHost` print it.
impl std::fmt::Debug for LegacyHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LegacyHost")
            .field("name", &self.name)
            .field("address", &self.address)
            .field("tcp_address", &self.tcp_address)
            .field("cert_pin", &self.cert_pin)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .field("core_id", &self.core_id)
            .field("local_socket", &self.local_socket)
            .field("ssh_target", &self.ssh_target)
            .field("ssh_via", &self.ssh_via)
            .field("ssh_session", &self.ssh_session)
            .finish()
    }
}

/// `host:port`, with an IPv6 literal in brackets, split into its parts.
fn split_endpoint(endpoint: &str) -> Option<(String, u16)> {
    let e = endpoint.trim();
    let (host, port) = if let Some(rest) = e.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        (host, rest.strip_prefix(':')?)
    } else {
        e.rsplit_once(':')?
    };
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port.parse().ok()?))
}

/// A pairing's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairOutcome {
    Added(HostId),
    /// Re-paired an address already known (new token or name).
    Updated(HostId),
    /// The address is paired already with this very code (pin, token, name,
    /// candidates): nothing was written and its connection was left alone.
    /// A screen that asks for the same pairing twice must not hang up the
    /// dial the first one started.
    Unchanged(HostId),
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

/// The stored host already holds everything this code would write: the same
/// certificate and token, and its name, candidates and core id where the code
/// names them (a code that leaves one out keeps the stored one, as a re-pair does).
fn pairing_unchanged(h: &HostConfig, info: &PairingInfo) -> bool {
    let name = info.name.trim();
    h.cert_sha256 == info.cert_sha256
        && h.token == info.token.trim()
        && (name.is_empty() || h.name == name)
        && (info.tcp_address.is_empty() || h.tcp_address == info.tcp_address)
        && (info.quic.is_empty() || h.quic_candidates == info.quic)
        && (info.tcp.is_empty() || h.tcp_candidates == info.tcp)
        && (info.core_id.is_empty() || h.core_id == info.core_id)
}

/// What [`AppCore::import_old_store`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// The hosts added by this import.
    pub imported: usize,
    /// Everything the import left out: the machines it could not use, this
    /// computer's listener when its socket is used instead, and hosts already
    /// paired.
    pub skipped: usize,
}

pub struct AppCore {
    hosts: Vec<HostConfig>,
    next_id: u64,
    pub loaded: bool,
    /// Which generation of the previous (desktop) app's import has run here
    /// ([`LEGACY_IMPORT_VERSION`]: this build's).
    old_import_version: u32,
    /// A core on this computer was removed by the person: the launch code adds
    /// it back only while this is false.
    local_removed: bool,
    demo: bool,
    mock: MockBackend,
    real: Box<dyn Backend>,
    /// Hosts the person disconnected: not dialled again until asked
    /// (Connect, Retry); a pull to refresh leaves them alone.
    held: BTreeSet<HostId>,
    /// Shells being opened, by workspace id.
    pending_create: BTreeSet<String>,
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
    /// Decides which status changes and notices become a notification (crate::notify).
    notifier: crate::notify::Notifier,
    /// What the person should be told about the workspace document (a write that failed), and its sequence number.
    note: String,
    note_seq: u64,
    note_at: f64,
    attached: BTreeMap<String, bool>,
    /// Requests sent to the core and not answered yet, by terminal key.
    pending_attach: BTreeSet<String>,
    pending_close: BTreeSet<String>,
    pending_rename: BTreeSet<String>,
    /// A request's failure, by terminal key, until the next successful one.
    failed: BTreeMap<String, String>,
    /// The attached terminals' streams, in order, for the canvas's sessions
    /// (`take_stream`).
    stream: Vec<(String, TermStream)>,
    /// The last row seen for a terminal key: what the terminal screen keeps
    /// showing while the host is away (a reconnect, a lost network), instead
    /// of claiming the session closed.
    last_rows: BTreeMap<String, SessionRow>,
    /// Last `Backend::workspaces_rev` incorporated into `last_rows` per host, so
    /// `tick` skips re-cloning `workspaces` and re-resolving every terminal row
    /// when nothing on that host changed.
    last_rows_rev: BTreeMap<HostId, u64>,
    /// Whether each host's cached `last_rows_rev` snapshot contains any remote-machine
    /// terminals (`name/tN`), so `poll_machines` avoids re-cloning `workspaces`.
    last_rows_has_machines: BTreeMap<HostId, bool>,
    /// The last terminal a create made (`host~terminal`), once its answer came.
    created: String,
    /// Tabs shown zoomed (`host/tab`): the focused pane fills the area. A view choice, not part of the document.
    zoomed: BTreeSet<String>,
    /// The tabs put away on this screen (document tab ids): out of the lists,
    /// still running. A view choice like `zoomed`, not part of the document; a
    /// tab whose agent needs the person comes back on its own.
    settled: BTreeSet<String>,
    /// What each host's core says about the machines it reaches, while the Machines screen is open.
    machine_books: BTreeMap<HostId, MachineBook>,
    /// What each host's core offers to import from a previous server.
    previous: BTreeMap<HostId, PreviousBook>,
    /// When the Machines screen last asked (ms), so the lists are only fetched while it is in use.
    machines_wanted: f64,
    now: f64,
    /// The hosts file or the secrets changed and must be written.
    pub hosts_dirty: bool,
    pub secrets_dirty: bool,
    /// Puts and downloads in flight, by (host, rpc token): [`crate::transfer`].
    transfers: BTreeMap<(HostId, u64), Transfer>,
    transfer_done: Vec<crate::transfer::Done>,
    transfer_seq: u64,
    /// What a script asked for with a new space or tab, in the order the creates were sent (a core answers in order).
    run_on_create: VecDeque<RunOnCreate>,
    /// Text to send to a terminal at a time (ms): a task for a program that needs a moment to start.
    sends_due: Vec<(f64, HostId, String, String)>,
    /// Calls made for [`Self::send_line`], waiting for nothing: their tokens.
    line_calls: BTreeSet<(HostId, u64)>,
    /// Each sidebar space's git (`host~space`), the `machine.exec` runs in flight for it and the
    /// worktree dialog, the spaces the sidebar shows, and the dialog's job ([`worktrees`]).
    git_book: BTreeMap<String, worktrees::GitSlot>,
    git_calls: BTreeMap<(HostId, u64), worktrees::GitCall>,
    git_visible: Vec<(HostId, String)>,
    git_polled_at: f64,
    /// Each sidebar place's project icon, the `project.icon` calls in flight, and the workspaces
    /// the sidebar shows ([`icons`]).
    icon_book: BTreeMap<icons::IconPlace, icons::IconSlot>,
    icon_calls: BTreeMap<(HostId, u64), icons::IconPlace>,
    icon_visible: Vec<(HostId, String)>,
    icons_polled_at: f64,
    /// Settings > Themes > Agents: what each host's core was asked for its agents' light or dark ([`agent_theme`]).
    agent_theme: agent_theme::AgentTheme,
    /// The Telegram bridge of each host's core ([`telegram`], docs/telegram-bridge.md).
    telegram: telegram::Telegram,
    /// File paths in a terminal: the `terminal.paths` calls in flight and their answers ([`file_links`]).
    file_links: file_links::FileLinks,
    /// The phone's file browser: the folders and files it has read, and its calls in flight ([`file_browser`]).
    file_browser: file_browser::FileBrowser,
    /// Custom blocks (TUI + GUI) state and in-flight `block.*` RPCs ([`blocks`]).
    blocks: blocks::BlocksBook,
    worktree: Option<worktrees::WorktreeJob>,
    worktree_seq: u64,
}

/// What to do when a new space or tab's terminal exists: start a program in it, send it a task, and whether to show it.
#[derive(Clone, Debug, Default)]
pub struct RunOnCreate {
    pub argv: Vec<String>,
    pub task: String,
    pub focus: bool,
}

/// One call of a put or a download waiting for its answer.
enum Transfer {
    Put { key: String, name: String },
    Download { key: String, host: HostId, machine: Option<String>, path: String, cwd: Option<String>, part: std::path::PathBuf, name: String, got: u64, paste: bool, keep: Option<Vec<u8>> },
}

impl Default for AppCore {
    fn default() -> Self {
        Self::new(Box::new(RealBackend::new(UnlinkedClient)))
    }
}

impl AppCore {
    /// An app whose real hosts go through `real` (the regina-client adapter).
    pub fn new(real: Box<dyn Backend>) -> Self {
        Self {
            hosts: vec![],
            next_id: 1,
            loaded: false,
            old_import_version: 0,
            local_removed: false,
            demo: false,
            mock: MockBackend::new(),
            real,
            held: BTreeSet::new(),
            pending_create: BTreeSet::new(),
            dropped: BTreeSet::new(),
            dialled: BTreeSet::new(),
            auto_reconnect: true,
            logs: VecDeque::new(),
            alert: None,
            alert_seq: 0,
            notifier: crate::notify::Notifier::default(),
            note: String::new(),
            note_seq: 0,
            note_at: f64::NEG_INFINITY,
            attached: BTreeMap::new(),
            pending_attach: BTreeSet::new(),
            pending_close: BTreeSet::new(),
            pending_rename: BTreeSet::new(),
            failed: BTreeMap::new(),
            stream: Vec::new(),
            last_rows: BTreeMap::new(),
            last_rows_rev: BTreeMap::new(),
            last_rows_has_machines: BTreeMap::new(),
            created: String::new(),
            zoomed: BTreeSet::new(),
            settled: BTreeSet::new(),
            machine_books: BTreeMap::new(),
            previous: BTreeMap::new(),
            machines_wanted: f64::NEG_INFINITY,
            now: 0.0,
            hosts_dirty: false,
            secrets_dirty: false,
            transfers: BTreeMap::new(),
            transfer_done: Vec::new(),
            transfer_seq: 0,
            run_on_create: VecDeque::new(),
            sends_due: Vec::new(),
            line_calls: BTreeSet::new(),
            git_book: BTreeMap::new(),
            git_calls: BTreeMap::new(),
            git_visible: Vec::new(),
            git_polled_at: f64::NEG_INFINITY,
            icon_book: BTreeMap::new(),
            icon_calls: BTreeMap::new(),
            icon_visible: Vec::new(),
            icons_polled_at: f64::NEG_INFINITY,
            agent_theme: agent_theme::AgentTheme::default(),
            telegram: telegram::Telegram::default(),
            file_links: file_links::FileLinks::default(),
            file_browser: file_browser::FileBrowser::default(),
            blocks: blocks::BlocksBook::default(),
            worktree: None,
            worktree_seq: 0,
        }
    }

    // ---- persistence -------------------------------------------------------

    /// Loads the hosts file (app storage) and the secrets (the keychain or
    /// keystore). Either may be absent or damaged: what can be read is kept.
    /// One damaged entry is skipped and logged; it never drops the others.
    pub fn load(&mut self, hosts_json: Option<&str>, secrets_json: Option<&str>) {
        let mut next_id = 0;
        let mut old_import_version = 0;
        let mut local_removed = false;
        let mut entries: Vec<serde_json::Value> = Vec::new();
        if let Some(json) = hosts_json {
            match serde_json::from_str::<serde_json::Value>(json) {
                Ok(serde_json::Value::Object(mut file)) => {
                    next_id = file.get("next_id").and_then(serde_json::Value::as_u64).unwrap_or(0);
                    old_import_version =
                        file.get("old_import_version").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32;
                    // A build before the ssh routes carried a boolean: it means
                    // the first import ran, which could not carry them.
                    if old_import_version == 0
                        && file.get("old_import_done").and_then(serde_json::Value::as_bool).unwrap_or(false)
                    {
                        old_import_version = LEGACY_IMPORT_V1;
                    }
                    local_removed = file.get("local_removed").and_then(serde_json::Value::as_bool).unwrap_or(false);
                    entries = match file.remove("hosts") {
                        Some(serde_json::Value::Array(hosts)) => hosts,
                        _ => Vec::new(),
                    };
                }
                Ok(_) => self.log("hosts file unreadable: no hosts list"),
                Err(e) => self.log(format!("hosts file unreadable: {e}")),
            }
        }
        let secrets: BTreeMap<String, HostSecret> = match secrets_json {
            None => BTreeMap::new(),
            // The parse error can quote the text it choked on: never log it.
            Some(json) => serde_json::from_str(json).unwrap_or_else(|_| {
                self.log("secrets unreadable");
                BTreeMap::new()
            }),
        };
        let mut hosts = Vec::with_capacity(entries.len());
        for entry in entries {
            let entry: HostEntry = match serde_json::from_value(entry) {
                Ok(entry) => entry,
                Err(e) => {
                    self.log(format!("skipped a damaged host: {e}"));
                    continue;
                }
            };
            if entry.id.is_empty() || entry.id.contains(crate::model::KEY_SEP) {
                continue;
            }
            let secret = secrets.get(&entry.id);
            // A socket and ssh authenticate themselves (the socket's own
            // permissions, the person's keys): a host reached that way has no
            // stored secret and nothing to pair again.
            let needs_secret = entry.local_socket.is_empty() && entry.ssh_target.is_empty();
            if secret.is_none() && needs_secret {
                self.log(format!("host {} has no stored credentials, pair it again", entry.id));
            }
            let kept = secret.cloned().unwrap_or_default();
            hosts.push(HostConfig {
                id: entry.id,
                name: entry.name,
                address: entry.address,
                port: entry.port,
                cert_sha256: kept.cert,
                token: kept.token,
                tcp_address: entry.tcp_address,
                quic_candidates: entry.quic_candidates,
                tcp_candidates: entry.tcp_candidates,
                last_good: entry.last_good,
                core_id: entry.core_id,
                local_socket: entry.local_socket,
                ssh_target: entry.ssh_target,
                ssh_via: entry.ssh_via,
                ssh_session: entry.ssh_session,
            });
        }
        self.hosts = hosts;
        self.old_import_version = old_import_version;
        self.local_removed = local_removed;
        let max_id = self.hosts.iter().filter_map(|h| h.id.strip_prefix('h')?.parse::<u64>().ok()).max().unwrap_or(0);
        self.next_id = next_id.max(max_id + 1).max(1);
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
                    quic_candidates: h.quic_candidates.clone(),
                    tcp_candidates: h.tcp_candidates.clone(),
                    last_good: h.last_good.clone(),
                    core_id: h.core_id.clone(),
                    local_socket: h.local_socket.clone(),
                    ssh_target: h.ssh_target.clone(),
                    ssh_via: h.ssh_via,
                    ssh_session: h.ssh_session.clone(),
                })
                .collect(),
            old_import_version: self.old_import_version,
            local_removed: self.local_removed,
        };
        serde_json::to_string(&file).expect("serializable")
    }

    /// Takes hosts from the one store a build before the integration kept
    /// (the transport's own `regina.hosts` secret, full `Host` records).
    /// A host already known — the same socket, the same ssh route, the same
    /// address and port, or the same core id — is left alone; every other one
    /// is added after the ones here, so an upgrade keeps what the person had.
    /// Answers how many were added.
    pub fn import_legacy(&mut self, hosts: &[LegacyHost]) -> usize {
        let mut added = 0;
        for h in hosts {
            let local_socket = h.local_socket.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let ssh_target = h.ssh_target.as_deref().map(str::trim).filter(|s| !s.is_empty());
            // The QUIC half is only usable whole: an address, a pin and a token.
            let quic = split_endpoint(&h.address)
                .filter(|(a, _)| !a.is_empty() && !h.cert_pin.is_empty() && !h.token.is_empty());
            // A host needs one way in. Without a socket, an ssh route, or the
            // whole QUIC record, there is nothing to dial.
            if local_socket.is_none() && ssh_target.is_none() && quic.is_none() {
                continue;
            }
            let core_id = h.core_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let known = self.hosts.iter().any(|o| {
                (local_socket.is_some() && o.local_socket == local_socket.unwrap_or_default())
                    || (ssh_target.is_some()
                        && o.ssh_target == ssh_target.unwrap_or_default()
                        && o.ssh_via == h.ssh_via)
                    || (quic.as_ref().is_some_and(|(a, p)| o.address.eq_ignore_ascii_case(a) && o.port == *p))
                    || (core_id.is_some() && o.core_id == core_id.unwrap_or_default())
            });
            if known {
                continue;
            }
            let (address, port) = quic.clone().unwrap_or_default();
            let id = format!("h{}", self.next_id);
            self.next_id += 1;
            let name = if !h.name.trim().is_empty() {
                h.name.trim().to_string()
            } else if !address.is_empty() {
                address.clone()
            } else if let Some(target) = ssh_target {
                target.to_string()
            } else {
                LOCAL_HOST_NAME.to_string()
            };
            self.hosts.push(HostConfig {
                id,
                name,
                address,
                port,
                cert_sha256: if quic.is_some() { h.cert_pin.to_ascii_lowercase() } else { String::new() },
                token: if quic.is_some() { h.token.clone() } else { String::new() },
                tcp_address: h.tcp_address.clone().unwrap_or_default(),
                // The old store had one address per transport: that is what it dials.
                quic_candidates: Vec::new(),
                tcp_candidates: Vec::new(),
                last_good: None,
                core_id: core_id.unwrap_or_default().to_string(),
                local_socket: local_socket.unwrap_or_default().to_string(),
                ssh_target: ssh_target.unwrap_or_default().to_string(),
                ssh_via: h.ssh_via && ssh_target.is_some(),
                ssh_session: h
                    .ssh_session
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default()
                    .to_string(),
            });
            added += 1;
        }
        if added > 0 {
            self.hosts_dirty = true;
            self.secrets_dirty = true;
            self.log(format!("kept {added} host(s) from the previous version"));
        }
        added
    }

    /// Whether this launch should look for the previous (desktop) app's
    /// machines: on a first launch, once more when a build before this one ran
    /// that import (it could not carry the ssh machines or this computer's
    /// socket), and again only while the host list is empty (the person
    /// removed every host). It never overwrites anything, so running it once
    /// more is safe.
    pub fn wants_old_import(&self) -> bool {
        self.loaded && (self.old_import_version < LEGACY_IMPORT_VERSION || self.hosts.is_empty())
    }

    /// Whether the person removed the core on this computer: the launch code
    /// does not add it back once they did.
    pub fn local_removed(&self) -> bool {
        self.local_removed
    }

    /// Adds this computer's own core as a host, on the socket it answers on.
    /// Called on every launch (the core is started by the old app's `rgn` and
    /// comes and goes), so a core that appears later is picked up without a
    /// relaunch. Never touches a host that is there: a host on this socket, or
    /// one with this core's id (an earlier import of it over the loopback),
    /// means this computer is already listed, and a host the person removed
    /// stays removed.
    pub fn ensure_local_core(&mut self, socket: &str, core_id: Option<&str>) -> bool {
        let socket = socket.trim();
        let core_id = core_id.map(str::trim).filter(|id| !id.is_empty());
        if socket.is_empty() || self.local_removed {
            return false;
        }
        if self.hosts.iter().any(|h| h.local_socket == socket) {
            return false;
        }
        if core_id.is_some_and(|id| self.hosts.iter().any(|h| !h.core_id.is_empty() && h.core_id == id)) {
            return false;
        }
        let id = format!("h{}", self.next_id);
        self.next_id += 1;
        self.hosts.push(HostConfig {
            id,
            name: LOCAL_HOST_NAME.to_string(),
            local_socket: socket.to_string(),
            // The core's id travels with the host: a later launch (another
            // socket path, the same core) and an old loopback import of this
            // core both see it as this computer, not as a second one.
            core_id: core_id.unwrap_or_default().to_string(),
            ..Default::default()
        });
        self.hosts_dirty = true;
        self.secrets_dirty = true;
        self.log(format!("this computer's core answers at {socket}"));
        true
    }

    /// Takes the machines of the previous (desktop) app that this app can
    /// reach, from what [`crate::legacy::OldStore::read`] found. A host is
    /// never overwritten or edited: one already paired by its socket, its ssh
    /// route, its address and port, or by its core id, is left as it is and
    /// counted as skipped. Everything left out is logged with its reason, and
    /// the import is marked done at this build's version when the old app had
    /// left anything at all, so a second launch is a no-op (unless the host
    /// list is empty again).
    pub fn import_old_store(&mut self, store: &crate::legacy::OldStore) -> ImportReport {
        let plan = crate::legacy::plan(store);
        let mut report = ImportReport { imported: 0, skipped: plan.skipped.len() };
        let mut take: Vec<LegacyHost> = Vec::new();
        for host in &plan.hosts {
            let name = if host.name.is_empty() { &host.address } else { &host.name };
            // A core on this computer that the person removed stays removed,
            // even on the launch that starts the import again over an empty
            // host list: `ensure_local_core` would not put it back either.
            let local_removed =
                self.local_removed && host.local_socket.as_deref().is_some_and(|path| !path.is_empty());
            if local_removed {
                report.skipped += 1;
                self.log(format!("old Regina: skipped {name}: it was removed on this computer"));
                continue;
            }
            let same_core = host
                .core_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .is_some_and(|id| self.hosts.iter().any(|h| h.core_id == id));
            let same_socket = host
                .local_socket
                .as_deref()
                .filter(|p| !p.is_empty())
                .is_some_and(|p| self.hosts.iter().any(|h| h.local_socket == p));
            if same_core || same_socket {
                report.skipped += 1;
                self.log(format!("old Regina: skipped {name}: already paired"));
                continue;
            }
            take.push(host.clone());
        }
        report.imported = self.import_legacy(&take);
        // A planned host `import_legacy` refused (nothing it can dial) is a
        // skip too, so the counts add up to what was planned.
        report.skipped += take.len() - report.imported;
        for skipped in &plan.skipped {
            self.log(format!("old Regina: skipped {}: {}", skipped.what, skipped.why));
        }
        if report.imported > 0 {
            self.log(format!("old Regina: imported {} machine(s)", report.imported));
        }
        if plan.found {
            self.old_import_version = LEGACY_IMPORT_VERSION;
            self.hosts_dirty = true;
        }
        report
    }

    /// Tokens and pins, for the platform's secret store.
    pub fn secrets(&self) -> String {
        let map: BTreeMap<&str, HostSecret> = self
            .hosts
            .iter()
            .map(|h| (h.id.as_str(), HostSecret { token: h.token.clone(), cert: h.cert_sha256.clone() }))
            .collect();
        serde_json::to_string(&map).expect("serializable")
    }

    // ---- hosts ------------------------------------------------------------------

    pub fn demo(&self) -> bool {
        self.demo
    }

    /// The backend in use: `mock` in Demo Mode, else the client's name.
    pub fn kind(&self) -> &'static str {
        self.backend().kind()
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

    /// Reconciles remote hosts with `regina-core`'s unified `machines.json`
    /// store: adds machines added via `rgn`, updates changed credentials/names,
    /// and removes remote hosts forgotten via `rgn machine rm` (keeping local
    /// socket hosts untouched).
    pub fn sync_from_core_machines(&mut self, machines: &[crate::core_hosts::CoreMachineRec]) -> bool {
        let report = crate::core_hosts::reconcile_app_hosts_from_core(&mut self.hosts, &mut self.next_id, machines);
        if !report.changed {
            return false;
        }
        for id in &report.removed_ids {
            self.backend_mut().forget(id);
            self.mock.forget(id);
            self.real.forget(id);
            self.held.remove(id);
            self.dropped.remove(id);
        }
        for id in &report.updated_ids {
            self.backend_mut().forget(id);
            self.held.remove(id);
            self.dropped.remove(id);
        }
        self.hosts_dirty = true;
        self.secrets_dirty = true;
        true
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
        // regina-core has no trust on first use and regina-client dials only a
        // pinned certificate: a host without a pin could never connect, and
        // its token would go to whoever answered first.
        if pairing::normalize_fingerprint(&info.cert_sha256).map_or(true, |f| f.is_empty() || f != info.cert_sha256) {
            return Err(PairError::Invalid("The pairing has no valid certificate fingerprint.".into()));
        }
        let same =
            self.hosts.iter().position(|h| h.address.eq_ignore_ascii_case(info.address.trim()) && h.port == info.port);
        if let Some(i) = same {
            let h = &self.hosts[i];
            if h.cert_sha256 != info.cert_sha256 && !replace {
                return Err(PairError::PinChanged { host: h.id.clone(), name: h.name.clone() });
            }
            if pairing_unchanged(h, &info) {
                let (id, endpoint) = (h.id.clone(), h.endpoint());
                self.log(format!("already paired {endpoint}"));
                return Ok(PairOutcome::Unchanged(id));
            }
            let id = h.id.clone();
            let name = if info.name.trim().is_empty() { h.name.clone() } else { info.name.trim().to_string() };
            self.backend_mut().forget(&id);
            let h = &mut self.hosts[i];
            h.name = name;
            if !info.tcp_address.is_empty() {
                h.tcp_address = info.tcp_address.clone();
            }
            // A code re-read names every candidate: keep them all, and forget
            // where the old one reached (that address may be gone).
            if !info.quic.is_empty() {
                h.quic_candidates = info.quic.clone();
            }
            if !info.tcp.is_empty() {
                h.tcp_candidates = info.tcp.clone();
            }
            h.last_good = None;
            h.token = info.token.trim().to_string();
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
            quic_candidates: info.quic,
            tcp_candidates: info.tcp,
            last_good: None,
            core_id: info.core_id,
            // A pairing code names addresses on the network: a socket or an
            // ssh route is never in one.
            ..Default::default()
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
        let Some(at) = self.hosts.iter().position(|h| h.id == id) else {
            return Err("That host is no longer paired.".into());
        };
        let removed = self.hosts.remove(at);
        crate::diag::line(&format!("app: removing host {id} ({}, {})", removed.name, removed.endpoint()));
        // The core on this computer is added back by the launch code whenever
        // it answers on its socket: a person who removed it must not see it
        // return on the next launch, so the removal is kept with the hosts.
        if !removed.local_socket.is_empty() {
            self.local_removed = true;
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
        crate::diag::line(&format!("app: connect {id} (state {:?})", self.backend().state(id)));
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

    /// Dials `id` unless its connection is up or on its way already (a
    /// pairing asked for again keeps the dial it started). True when it dialled.
    pub fn connect_unless_live(&mut self, id: &str) -> bool {
        match self.backend().state(id) {
            ConnectionState::Connecting | ConnectionState::Connected { .. } | ConnectionState::Reconnecting { .. } => {
                false
            }
            ConnectionState::Disconnected | ConnectionState::Failed { .. } => {
                self.connect(id);
                true
            }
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

    /// A gap between foreground ticks this long means the app was backgrounded,
    /// suspended, or frozen by the OS and just resumed.
    const RESUME_GAP_MS: f64 = 10_000.0;

    /// Wakes any host currently waiting in backoff/reconnecting (e.g. when the
    /// app returns to the foreground) so it dials immediately instead of
    /// waiting out its backoff timer. Leaves manually disconnected (`held`),
    /// `dropped`, `Failed`, and already-connected hosts untouched.
    pub fn wake_reconnecting(&mut self) {
        if !self.auto_reconnect {
            return;
        }
        // Drain any state transitions that arrived while the app was suspended
        // before inspecting each host's state.
        self.tick(self.now);
        self.wake_reconnecting_now();
    }

    fn wake_reconnecting_now(&mut self) {
        if !self.auto_reconnect {
            return;
        }
        let now = self.now;
        for c in self.all_configs() {
            if !self.held.contains(&c.id)
                && !self.dropped.contains(&c.id)
                && matches!(self.backend().state(&c.id), ConnectionState::Reconnecting { .. })
            {
                self.backend_mut().connect(&c, now);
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
        let prev = self.now;
        if now_ms.is_finite() {
            self.now = self.now.max(now_ms);
        }
        let now = self.now;
        let resumed = prev > 0.0 && now - prev >= Self::RESUME_GAP_MS;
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
        self.gather_notes();
        for e in events {
            match e {
                BackendEvent::Log { host, line } => self.log(format!("{host}: {line}")),
                BackendEvent::State { host, state } => {
                    // A core that comes back (after an import, a new one) is asked again.
                    if !state.is_connected() {
                        if let Some(b) = self.previous.get_mut(&host) {
                            b.asked = false;
                            b.status = None;
                            // A core that handed over for the import: the next one says how it went.
                            b.started_at = 0.0;
                        }
                    }
                    if matches!(state, ConnectionState::Reconnecting { .. }) && !self.auto_reconnect {
                        // The client would retry on its own: hang up instead, as asked.
                        self.log(format!("{host}: connection lost; not reconnecting (Reconnect Automatically is off)"));
                        self.backend_mut().disconnect(&host);
                        self.dropped.insert(host);
                    }
                    if !state.is_connected() {
                        // Attachments resume when the connection does.
                        self.attached.clear();
                    }
                }
                BackendEvent::Attached { key, echo_channel } => {
                    let text = key.encode();
                    self.pending_attach.remove(&text);
                    self.failed.remove(&text);
                    self.attached.insert(text, echo_channel);
                }
                BackendEvent::Created { key, workspace, .. } => {
                    self.pending_create.remove(&workspace);
                    let opts = self.run_on_create.pop_front();
                    // A script that asked not to move the person leaves the new terminal unshown.
                    if opts.as_ref().is_none_or(|o| o.focus) {
                        self.created = key.encode();
                    }
                    self.log(format!("opened {} in {workspace}", key.encode()));
                    if let Some(o) = opts {
                        if !o.argv.is_empty() {
                            let line = format!("exec {}", crate::transfer::shell_words(&o.argv));
                            self.send_line(&key.host, &key.terminal, &line);
                        }
                        if !o.task.is_empty() {
                            self.sends_due.push((now + TASK_DELAY_MS, key.host.clone(), key.terminal.clone(), o.task));
                        }
                    }
                }
                BackendEvent::Failed { key, op, error } => {
                    if let Some(key) = key {
                        let text = key.encode();
                        match op {
                            Op::Attach => {
                                self.pending_attach.remove(&text);
                            }
                            Op::Close => {
                                self.pending_close.remove(&text);
                            }
                            Op::Rename => {
                                self.pending_rename.remove(&text);
                            }
                            Op::Create => {}
                        }
                        self.log(format!("{} failed for {text}: {error}", op.word()));
                        self.failed.insert(text, format!("Could not {}: {error}", op.word()));
                    } else {
                        self.pending_create.clear();
                        self.log(format!("{} failed: {error}", op.word()));
                    }
                }
                BackendEvent::Term { key, event } => {
                    let text = key.encode();
                    if matches!(event, TermStream::Closed { .. } | TermStream::Suspended) {
                        self.attached.insert(text.clone(), false);
                    }
                    self.stream.push((text, event));
                }
                BackendEvent::StatusChanged { key, to, .. } => {
                    if let Some(t) = self.terminal_of(&key) {
                        self.notifier.on_status(&key.encode(), to, &t, now);
                    }
                }
                BackendEvent::Notice { key } => {
                    if let Some(t) = self.terminal_of(&key) {
                        self.notifier.on_notice(&key.encode(), &t, now);
                    }
                }
                BackendEvent::Rpc { host, token, result } => {
                    if self.transfers.contains_key(&(host.clone(), token)) {
                        self.transfer_answer(&host, token, result);
                    } else if self.git_calls.contains_key(&(host.clone(), token)) {
                        self.git_answer(&host, token, result);
                    } else if self.icon_answer(&host, token, &result) || self.agent_theme_answer(&host, token, &result) || self.telegram_answer(&host, token, &result) || self.paths_answer(&host, token, &result) || self.files_answer(&host, token, &result) || self.blocks_answer(&host, token, &result) {
                    } else if self.line_calls.remove(&(host.clone(), token)) {
                        self.line_answered(&host, token, result);
                    } else if self.previous_answer(&host, token, &result) {
                    } else {
                        self.machine_answer(&host, token, result);
                    }
                }
                _ => {}
            }
        }
        self.poll_machines(now);
        self.poll_previous(now);
        self.poll_git(now);
        self.poll_icons(now);
        self.poll_agent_theme(now);
        self.poll_telegram(now);
        self.send_due(now);
        self.tell_due(now);
        // Every frame is kept until `take_stream`: a dropped `Output` is a
        // screen the VT engine never draws right again, and a dropped
        // `PtyState` an acknowledgement echo prediction waits for. The data
        // crate takes them after every tick (and the network stops crediting
        // the core past MAX_QUEUED_OUTPUT while nothing drains it); the cap is
        // a guard for a caller that never takes them, not flow control.
        if self.stream.len() > MAX_STREAM {
            let cut = self.stream.len() - MAX_STREAM;
            self.stream.drain(..cut);
            self.log(format!("dropped {cut} terminal frames nobody took"));
        }
        // Where each host last reached its core (the address and transport that
        // worked), kept with the host in the app's store so the next launch
        // dials that first instead of whatever the link listed first (a LAN or
        // tailnet address an LTE phone cannot route).
        let goods: Vec<(HostId, String, Transport)> = self
            .hosts
            .iter()
            .filter_map(|h| self.backend().last_good(&h.id).map(|(a, t)| (h.id.clone(), a, t)))
            .collect();
        for (id, address, transport) in goods {
            if let Some(h) = self.hosts.iter_mut().find(|h| h.id == id) {
                let good = crate::model::LastGood { address, transport };
                if h.last_good.as_ref() != Some(&good) {
                    h.last_good = Some(good);
                    self.hosts_dirty = true;
                }
            }
        }
        // What each terminal last looked like, for the screen to keep while a
        // host is away. A connected host's list is the truth: a terminal it
        // no longer lists is gone, and must not come back as "disconnected"
        // the next time the host is away.
        for h in self.all_configs() {
            if !self.backend().state(&h.id).is_connected() {
                self.last_rows_rev.remove(&h.id);
                self.last_rows_has_machines.remove(&h.id);
                continue;
            }
            let rev = self.backend().workspaces_rev(&h.id);
            if rev.is_some() && self.last_rows_rev.get(&h.id).copied() == rev {
                continue;
            }
            let prefix = TerminalKey::new(h.id.clone(), "").encode();
            let mut seen = BTreeSet::new();
            let mut has_machines = false;
            for w in self.backend().workspaces(&h.id) {
                for t in &w.terminals {
                    if t.id.contains('/') {
                        has_machines = true;
                    }
                    let row = self.row(&h, &w.name, t, now);
                    seen.insert(row.key.clone());
                    self.last_rows.insert(row.key.clone(), row);
                }
            }
            self.last_rows.retain(|k, _| !k.starts_with(&prefix) || seen.contains(k));
            if let Some(r) = rev {
                self.last_rows_rev.insert(h.id.clone(), r);
                self.last_rows_has_machines.insert(h.id.clone(), has_machines);
            }
        }
        if resumed {
            self.wake_reconnecting_now();
        }
    }

    /// The attached terminals' stream since the last call, in order. The data
    /// crate feeds these to the canvas's sessions (`data/src/terminal.rs`).
    pub fn take_stream(&mut self) -> Vec<(String, TermStream)> {
        std::mem::take(&mut self.stream)
    }

    /// One event of `key`'s attach stream, as if its connection had just delivered it: a test of how the
    /// data crate schedules a stream against typing drives the stream with it.
    #[doc(hidden)]
    pub fn push_stream(&mut self, key: &str, event: TermStream) {
        self.stream.push((key.to_string(), event));
    }

    /// The terminal a create made, once its answer came (`host~terminal`).
    pub fn created(&self) -> &str {
        &self.created
    }

    // ---- machines -------------------------------------------------------------------

    /// The Machines screen's view of `host`, and a note that it is in use (the
    /// lists are fetched only while it is).
    pub fn machines(&mut self, host: &str) -> MachinesView {
        self.machines_wanted = self.now;
        let connected = self.backend().state(host).is_connected();
        match self.machine_books.get(host) {
            Some(b) => MachinesView {
                connected,
                listed: b.listed,
                error: b.error.clone(),
                note: b.note.clone(),
                busy: !b.ops.is_empty(),
                rows: b.rows.clone(),
            },
            None => MachinesView { connected, ..Default::default() },
        }
    }

    // ---- a previous server's state (COMPAT H9) --------------------------------------

    /// The import prompt for `host`: shown while its core offers a previous
    /// server's state (a core with no terminals of its own yet).
    pub fn previous_state(&self, host: &str) -> PreviousView {
        match self.previous.get(host) {
            Some(b) => PreviousView {
                offered: !b.path.is_empty(),
                path: b.path.clone(),
                busy: b.importing.is_some() || b.started_at > 0.0,
                note: b.note.clone(),
                error: b.error.clone(),
                codex_trust_needed: b.codex_trust_needed,
                codex_trust_message: b.codex_trust_message.clone(),
            },
            None => PreviousView::default(),
        }
    }

    /// The one button: `server.import_previous` on `host`'s core. Its core
    /// hands over to one on the imported state; the connection comes back to
    /// it. A failure leaves the core up: it is asked until it says.
    pub fn import_previous(&mut self, host: &str) -> Result<(), String> {
        if self.previous.get(host).is_none_or(|b| b.path.is_empty()) {
            return Err("Nothing to import on this host.".into());
        }
        if self.previous.get(host).is_some_and(|b| b.importing.is_some() || b.started_at > 0.0) {
            return Ok(());
        }
        let token = self.backend_mut().rpc(host, "server.import_previous", "{}".into()).map_err(|e| e.to_string())?;
        let b = self.previous.entry(host.to_string()).or_default();
        b.importing = Some(token);
        b.note.clear();
        b.error.clear();
        Ok(())
    }

    /// Asks each newly connected host's core once whether it offers a
    /// previous state, and a host whose import runs every few seconds.
    fn poll_previous(&mut self, now: f64) {
        for c in self.all_configs() {
            if !self.backend().state(&c.id).is_connected() {
                continue;
            }
            let b = self.previous.entry(c.id.clone()).or_default();
            if b.started_at > 0.0 && now - b.started_at > PREVIOUS_WAIT_MS {
                b.started_at = 0.0;
                b.note = "The import has not finished yet; its core says more (rgn server status).".into();
            }
            let again = b.started_at > 0.0 && now - b.asked_at >= PREVIOUS_POLL_MS;
            if b.status.is_some() || (b.asked && !again) {
                continue;
            }
            b.asked = true;
            b.asked_at = now;
            if let Ok(token) = self.backend_mut().rpc(&c.id, "server.status", "{}".into()) {
                if let Some(b) = self.previous.get_mut(&c.id) {
                    b.status = Some(token);
                }
            }
        }
    }

    /// A `server.status` or `server.import_previous` answer of this book (true when it was one).
    fn previous_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let now = self.now;
        let Some(b) = self.previous.get_mut(host) else { return false };
        if b.status == Some(token) {
            b.status = None;
            // An older core (or an error) offers nothing.
            let text = result.as_ref().ok();
            b.path = text.and_then(|t| previous_path(t)).unwrap_or_default();
            let (codex_trust_needed, codex_trust_message) = text.map(|t| codex_trust_status(t)).unwrap_or_default();
            b.codex_trust_needed = codex_trust_needed;
            b.codex_trust_message = codex_trust_message;
            let (running, error) = text.map(|t| import_status(t)).unwrap_or_default();
            b.error = error;
            if b.started_at > 0.0 && !running && !b.error.is_empty() {
                b.started_at = 0.0;
                b.note = format!("Could not import: {}", b.error);
                let note = b.note.clone();
                self.log(format!("{host}: {note}"));
            }
            return true;
        }
        if b.importing == Some(token) {
            b.importing = None;
            match result {
                Ok(_) => {
                    b.note = "Importing your previous server's state. Its terminals keep running.".into();
                    b.started_at = now.max(1.0);
                    b.asked_at = now;
                }
                Err(e) => b.note = format!("Could not import: {e}"),
            }
            let note = b.note.clone();
            self.log(format!("{host}: {note}"));
            return true;
        }
        false
    }

    /// Asks every connected host for its machines now and then while the
    /// screen is in use, one call at a time per host. A host whose core lists
    /// terminals of a machine it links to (`name/tN`) is asked as well, every
    /// [`MIRROR_LIST_MS`], screen or not: the machines' ids are how the sidebar
    /// knows such a terminal is a copy of a host the app reaches itself
    /// ([`Self::mirror_hosts`]).
    fn poll_machines(&mut self, now: f64) {
        let screen = now - self.machines_wanted <= 15_000.0;
        for c in self.all_configs() {
            if !self.backend().state(&c.id).is_connected() {
                continue;
            }
            let book = self.machine_books.entry(c.id.clone()).or_default();
            if book.listing.is_some() || (book.asked_at > 0.0 && now - book.asked_at < 4_000.0) {
                continue;
            }
            let stale = book.asked_at <= 0.0 || now - book.asked_at >= MIRROR_LIST_MS;
            if !screen {
                if !stale {
                    continue;
                }
                let rev = self.backend().workspaces_rev(&c.id);
                let has_machines = if rev.is_some() && self.last_rows_rev.get(&c.id).copied() == rev {
                    self.last_rows_has_machines.get(&c.id).copied().unwrap_or(false)
                } else {
                    self.backend().workspaces(&c.id).iter().any(|w| w.terminals.iter().any(|t| t.id.contains('/')))
                };
                if !has_machines {
                    continue;
                }
            }
            let book = self.machine_books.entry(c.id.clone()).or_default();
            book.asked_at = now.max(1.0);
            match self.backend_mut().rpc(&c.id, "machine.list", "{}".into()) {
                Ok(token) => {
                    if let Some(b) = self.machine_books.get_mut(&c.id) {
                        b.listing = Some(token);
                    }
                }
                Err(e) => {
                    if let Some(b) = self.machine_books.get_mut(&c.id) {
                        b.error = e.to_string();
                    }
                }
            }
        }
    }

    fn machine_answer(&mut self, host: &str, token: u64, result: Result<String, String>) {
        let Some(book) = self.machine_books.get_mut(host) else { return };
        if book.listing == Some(token) {
            book.listing = None;
            match result.and_then(|t| machines::parse_list(&t)) {
                Ok(rows) => {
                    book.rows = rows;
                    book.listed = true;
                    book.error.clear();
                }
                Err(e) => book.error = machines::explain(&e),
            }
        } else if let Some((done, failed)) = book.ops.remove(&token) {
            book.note = match result {
                Ok(_) => done,
                Err(e) => format!("{failed}: {}", machines::explain(&e)),
            };
            // The list is asked again at once.
            book.asked_at = 0.0;
            let note = book.note.clone();
            self.log(format!("{host}: {note}"));
        }
    }

    /// Adds, renames or removes a machine of `host`'s core; what happened is
    /// in the view's note once the core answered.
    pub fn machine_op(&mut self, host: &str, op: MachineOp) -> Result<(), String> {
        let (method, params, label) = match &op {
            MachineOp::Add { target, via, name, temporary } => {
                let shown = if name.trim().is_empty() { target.trim() } else { name.trim() };
                let label = (format!("Added {shown}."), format!("Could not add {shown}"));
                ("machine.add", machines::add_params(target, *via, name, *temporary)?, label)
            }
            MachineOp::Rename { name, new_name } => (
                "machine.rename",
                machines::rename_params(name, new_name)?,
                (format!("Renamed {name} to {}.", new_name.trim()), format!("Could not rename {name}")),
            ),
            MachineOp::Remove { name } => (
                "machine.rm",
                machines::machine_params(name),
                (format!("Removed {name}."), format!("Could not remove {name}")),
            ),
        };
        let token = self.backend_mut().rpc(host, method, params.to_string()).map_err(|e| e.to_string())?;
        let book = self.machine_books.entry(host.to_string()).or_default();
        book.ops.insert(token, label);
        book.note = String::new();
        Ok(())
    }


    // ---- one terminal, one row: copies through a core's link ------------------------

    /// The machines of `host`'s core that the app is also connected to as hosts of their own, by
    /// the name `host`'s core gives them, with that host's id. A core lists the terminals of every
    /// machine it links to as `name/tN` (COMPAT E2, M5), so a computer whose core links to a server
    /// the app also reaches directly lists that server's terminals a second time. The machine's id
    /// (`machine.list`, the other core's permanent id) is matched against each host's core id (its
    /// hello's, else the pairing code's). A host that is not connected right now matches nothing:
    /// its terminals then stay reachable through the copy.
    pub fn mirror_hosts(&self, host: &str) -> BTreeMap<String, HostId> {
        let mut out = BTreeMap::new();
        let Some(book) = self.machine_books.get(host) else { return out };
        if book.rows.iter().all(|m| m.id.trim().is_empty()) {
            return out;
        }
        let ids: Vec<(HostId, String)> = self
            .all_configs()
            .into_iter()
            .filter(|c| c.id != host && self.backend().state(&c.id).is_connected())
            .map(|c| {
                let id = self.backend().server_info(&c.id).map(|i| i.core_id).filter(|i| !i.trim().is_empty()).unwrap_or(c.core_id);
                (c.id, id.trim().to_string())
            })
            .filter(|(_, id)| !id.is_empty())
            .collect();
        for m in &book.rows {
            let id = m.id.trim();
            if id.is_empty() || m.name.is_empty() {
                continue;
            }
            if let Some((h, _)) = ids.iter().find(|(_, core)| core == id) {
                out.insert(m.name.clone(), h.clone());
            }
        }
        out
    }

    /// The host a terminal `host`'s core lists is a copy of (see [`Self::mirror_hosts`]), if it is one.
    pub fn mirror_origin(&self, host: &str, terminal: &str) -> Option<HostId> {
        let (machine, _) = terminal.split_once('/')?;
        self.mirror_hosts(host).remove(machine)
    }

    /// `host`'s workspaces as the lists show them: without the terminals that are copies of a
    /// connected host's own ([`Self::mirror_hosts`]), which that host lists. A copy `name/x` goes
    /// only while that host lists `x` itself (M5: its `t7` is `name/t7` here): a host that is
    /// connected but has not listed its terminals yet, or does not list that one, leaves the copy
    /// in place, so no terminal is ever listed nowhere. A folder group or a space left with none of
    /// its terminals goes too; one that had none to begin with stays.
    fn listed_workspaces(&self, host: &str) -> Vec<Workspace> {
        let mut all = self.backend().workspaces(host);
        let copies = self.mirror_hosts(host);
        if copies.is_empty() {
            return all;
        }
        let own: BTreeMap<&str, BTreeSet<String>> = copies
            .iter()
            .map(|(m, h)| (m.as_str(), self.backend().workspaces(h).into_iter().flat_map(|w| w.terminals).map(|t| t.id).collect()))
            .collect();
        let copy = |id: &str| id.split_once('/').is_some_and(|(m, x)| own.get(m).is_some_and(|ids| ids.contains(x)));
        all.retain_mut(|w| {
            let had = w.terminals.len();
            w.terminals.retain(|t| !copy(&t.id));
            had == 0 || !w.terminals.is_empty()
        });
        all
    }

    // ---- files to and from a terminal's machine (transfer.rs) ----------------

    /// Whether `key_text`'s program runs on another machine than this computer
    /// (it then cannot read this computer's clipboard or files).
    pub fn terminal_is_remote(&self, key_text: &str) -> bool {
        let Some(key) = TerminalKey::decode(key_text) else { return false };
        if self.demo {
            return false;
        }
        let local = self.all_configs().iter().any(|c| c.id == key.host && !c.local_socket.is_empty());
        crate::transfer::is_remote(local, &key.terminal)
    }

    /// Sends `bytes` as the file `name` beside terminal `key_text` (on its
    /// machine); [`Self::take_transfers`] later says where it landed, to paste.
    pub fn put_file(&mut self, key_text: &str, name: &str, bytes: &[u8]) -> Result<(), String> {
        let key = TerminalKey::decode(key_text).ok_or("no such terminal")?;
        if bytes.len() > crate::transfer::MAX_PUT {
            return Err(format!("{name} is over {} MB, more than a paste carries", crate::transfer::MAX_PUT >> 20));
        }
        let params = crate::transfer::put_params(&key.terminal, name, bytes);
        let token = self.backend_mut().rpc(&key.host, "terminal.put", params.to_string()).map_err(|e| e.to_string())?;
        self.transfers.insert((key.host.clone(), token), Transfer::Put { key: key_text.to_string(), name: name.to_string() });
        Ok(())
    }

    /// Saves `path` of the machine terminal `key_text` runs on into this
    /// computer's Downloads folder (a relative path starts in the terminal's
    /// folder); `paste`: its new path is then typed into the terminal.
    pub fn download_file(&mut self, key_text: &str, path: &str, paste: bool) -> Result<(), String> {
        let key = TerminalKey::decode(key_text).ok_or("no such terminal")?;
        let path = path.trim();
        if path.is_empty() || path.chars().any(char::is_control) {
            return Err("Name a file to download".into());
        }
        let dir = crate::transfer::downloads_folder();
        self.transfer_seq += 1;
        let part = crate::transfer::part_file(&dir, self.transfer_seq).map_err(|e| format!("Cannot write in {}: {e}", dir.display()))?;
        let machine = crate::transfer::machine_of(&key.terminal).map(str::to_string);
        let cwd = Some(self.terminal(key_text).cwd).filter(|c| !c.is_empty());
        let job = Transfer::Download {
            key: key_text.to_string(),
            host: key.host.clone(),
            machine,
            path: path.to_string(),
            cwd,
            part,
            name: crate::transfer::local_name(path),
            got: 0,
            paste,
            keep: None,
        };
        self.start_piece(job)
    }

    /// Reads `path` of the machine terminal `key_text` runs on into memory, not into a folder (a phone has no
    /// Downloads folder to write in): [`Self::take_transfers`] later gives its bytes, to be handed to the share sheet.
    /// A file over [`crate::transfer::MAX_KEEP`] is refused as it grows past it.
    pub fn download_to_memory(&mut self, key_text: &str, path: &str) -> Result<(), String> {
        let key = TerminalKey::decode(key_text).ok_or("no such terminal")?;
        let path = path.trim();
        if path.is_empty() || path.chars().any(char::is_control) {
            return Err("Name a file to download".into());
        }
        let machine = crate::transfer::machine_of(&key.terminal).map(str::to_string);
        let cwd = Some(self.terminal(key_text).cwd).filter(|c| !c.is_empty());
        self.start_piece(Transfer::Download {
            key: key_text.to_string(),
            host: key.host.clone(),
            machine,
            path: path.to_string(),
            cwd,
            part: std::path::PathBuf::new(),
            name: crate::transfer::local_name(path),
            got: 0,
            paste: false,
            keep: Some(Vec::new()),
        })
    }

    fn start_piece(&mut self, job: Transfer) -> Result<(), String> {
        let Transfer::Download { host, machine, path, cwd, got, part, .. } = &job else { return Ok(()) };
        let params = crate::transfer::read_params(machine.as_deref(), path, cwd.as_deref(), *got);
        let (host, part) = (host.clone(), part.clone());
        match self.backend_mut().rpc(&host, "file.read_bytes", params.to_string()) {
            Ok(token) => {
                self.transfers.insert((host, token), job);
                Ok(())
            }
            Err(e) => {
                if !part.as_os_str().is_empty() {
                    let _ = std::fs::remove_file(part);
                }
                Err(e.to_string())
            }
        }
    }

    fn line_answered(&mut self, host: &str, token: u64, result: Result<String, String>) {
        if let Err(e) = result {
            self.log(format!("{host}: a script's text was not sent: {e}"));
        }
        let _ = token;
    }

    fn transfer_answer(&mut self, host: &str, token: u64, result: Result<String, String>) {
        let Some(job) = self.transfers.remove(&(host.to_string(), token)) else { return };
        match job {
            Transfer::Put { key, name } => {
                let (paste, notice) = match crate::transfer::put_answer(result) {
                    Ok(path) => (vec![path], String::new()),
                    Err(why) => (vec![], format!("Couldn't send {name}: {}", machines::explain(&why))),
                };
                self.log(format!("put {name}: {}", if notice.is_empty() { "sent" } else { &notice }));
                self.transfer_done.push(crate::transfer::Done { key, paste, notice, file: None });
            }
            Transfer::Download { key, host, machine, path, cwd, part, name, got, paste, keep } => {
                let fail = |this: &mut Self, why: String| {
                    if !part.as_os_str().is_empty() {
                        let _ = std::fs::remove_file(&part);
                    }
                    let notice = format!("Couldn't download {}: {}", crate::transfer::name(&path), machines::explain(&why));
                    this.log(notice.clone());
                    this.transfer_done.push(crate::transfer::Done { key: key.clone(), paste: vec![], notice, file: None });
                };
                let (bytes, eof, _size) = match crate::transfer::read_answer(result) {
                    Ok(r) => r,
                    Err(why) => return fail(self, why),
                };
                // Kept in memory (a phone): the pieces add up to the file, up to a limit.
                let keep = match keep {
                    Some(mut held) => {
                        if held.len() + bytes.len() > crate::transfer::MAX_KEEP {
                            return fail(self, format!("{} is over {} MB, more than the phone keeps to share", crate::transfer::name(&path), crate::transfer::MAX_KEEP >> 20));
                        }
                        held.extend_from_slice(&bytes);
                        Some(held)
                    }
                    None => {
                        let wrote = std::fs::OpenOptions::new().append(true).open(&part).and_then(|mut f| std::io::Write::write_all(&mut f, &bytes));
                        if let Err(e) = wrote {
                            return fail(self, e.to_string());
                        }
                        None
                    }
                };
                let got = got + bytes.len() as u64;
                if eof || bytes.is_empty() {
                    if let Some(held) = keep {
                        self.log(format!("downloaded {path} ({} bytes) to share", held.len()));
                        self.transfer_done.push(crate::transfer::Done { key, paste: vec![], notice: String::new(), file: Some((name, held)) });
                        return;
                    }
                    let dir = crate::transfer::downloads_folder();
                    match crate::transfer::publish(&part, &dir, &name) {
                        Ok(landed) => {
                            let shown = landed.display().to_string();
                            self.log(format!("downloaded {path} to {shown}"));
                            self.transfer_done.push(crate::transfer::Done {
                                key,
                                paste: if paste { vec![shown.clone()] } else { vec![] },
                                notice: format!("Saved {shown}"),
                                file: None,
                            });
                        }
                        Err(e) => fail(self, e.to_string()),
                    }
                } else if let Err(why) = self.start_piece(Transfer::Download { key: key.clone(), host, machine, path: path.clone(), cwd, part: part.clone(), name, got, paste, keep }) {
                    fail(self, why);
                }
            }
        }
    }

    /// What puts and downloads finished since the last call.
    pub fn take_transfers(&mut self) -> Vec<crate::transfer::Done> {
        std::mem::take(&mut self.transfer_done)
    }


    // ---- what a script (the control socket) asks of the workspace ------------

    /// A new space, as `space.new` with its options: `folder` (default: the host's home), `machine`
    /// (default: the host core itself), and what to run in its first shell.
    pub fn create_space_with(&mut self, host: &str, name: &str, folder: Option<&str>, machine: Option<&str>, run: RunOnCreate) -> Result<(), BackendError> {
        let now = self.now;
        let machine = machine.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
        let folder = match (folder.map(str::trim).filter(|f| !f.is_empty()), &machine) {
            (Some(f), _) => f.to_string(),
            (None, None) => self.backend().server_info(host).map(|i| i.home).unwrap_or_default(),
            (None, Some(_)) => String::new(),
        };
        if self.backend().layout(host).filter(|l| l.loaded).is_none() {
            return Err(BackendError::Refused("This host's layout is not loaded yet.".into()));
        }
        let plan = NewIn::Space { space: layout::fresh_id("sp"), tab: layout::fresh_id("tb"), pane: layout::fresh_id("p"), name: name.trim().to_string(), folder, machine };
        self.create_plan(host, plan, now)?;
        self.run_on_create.push_back(run);
        Ok(())
    }

    /// A new tab of `space` (the first one when none is named).
    pub fn create_tab_with(&mut self, host: &str, space: &str, name: &str, folder: Option<&str>, run: RunOnCreate) -> Result<(), BackendError> {
        let now = self.now;
        let state = self.backend().layout(host).filter(|l| l.loaded).ok_or_else(|| BackendError::Refused("This host's layout is not loaded yet.".into()))?;
        let space = if space.is_empty() {
            state.doc.spaces.first().map(|s| s.id.clone())
        } else {
            state.doc.space(space).map(|s| s.id.clone())
        }
        .ok_or_else(|| BackendError::NotFound(if space.is_empty() { "a space".into() } else { format!("space {space}") }))?;
        let folder = match folder.map(str::trim).filter(|f| !f.is_empty()) {
            Some(f) => f.to_string(),
            None => self.backend().workspaces(host).into_iter().find(|w| w.id == space).map(|w| w.cwd).unwrap_or_default(),
        };
        let plan = NewIn::Tab { space, tab: layout::fresh_id("tb"), pane: layout::fresh_id("p"), name: name.trim().to_string(), folder, at: None };
        self.create_plan(host, plan, now)?;
        self.run_on_create.push_back(run);
        Ok(())
    }

    /// `text` typed into a terminal and Enter, by the core (`terminal.send`): a program started with `exec <line>`.
    fn send_line(&mut self, host: &str, terminal: &str, text: &str) {
        let params = serde_json::json!({"terminal": terminal, "text": text, "force": true});
        match self.backend_mut().rpc(host, "terminal.send", params.to_string()) {
            Ok(token) => {
                self.line_calls.insert((host.to_string(), token));
            }
            Err(e) => self.log(format!("{host}: could not send to {terminal}: {e}")),
        }
    }

    /// Texts whose time has come.
    fn send_due(&mut self, now: f64) {
        if self.sends_due.is_empty() {
            return;
        }
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.sends_due).into_iter().partition(|(at, ..)| *at <= now);
        self.sends_due = later;
        for (_, host, terminal, text) in due {
            self.send_line(&host, &terminal, &text);
        }
    }

    /// A terminal's address as a script gives it: `host~t7` as the app names it, or the core's `t7`
    /// (then on `host`).
    pub fn terminal_key_for(&self, host: &str, id: &str) -> String {
        if TerminalKey::decode(id).is_some_and(|k| !k.host.is_empty()) && id.contains('~') {
            id.to_string()
        } else {
            TerminalKey::new(host, id).encode()
        }
    }

    /// The tab id's space (a tab id is only known within its space's document).
    pub fn space_of_tab(&self, host: &str, tab: &str) -> Option<String> {
        self.spaces(host).into_iter().find(|s| s.tabs.iter().any(|t| t.id == tab)).map(|s| s.id)
    }

    /// Where a terminal sits for its theme ([`crate::theme_scope`]): its host, the space and the tab holding
    /// it (a loose terminal is its own tab, by its key), or a terminal no space lists: no space, its key as its tab.
    pub fn theme_place(&self, key_text: &str) -> crate::theme_scope::Place {
        let Some(key) = TerminalKey::decode(key_text) else { return crate::theme_scope::Place::default() };
        for s in self.spaces(&key.host) {
            if let Some(t) = s.tabs.iter().find(|t| t.terminals.iter().any(|k| k == key_text)) {
                // A loose terminal (no tab id) is its own tab, in the space that lists it.
                let tab = if t.loose || t.id.is_empty() { key_text.to_string() } else { t.id.clone() };
                return crate::theme_scope::Place { host: key.host.clone(), space: s.id.clone(), tab };
            }
        }
        crate::theme_scope::Place { host: key.host.clone(), space: String::new(), tab: key_text.to_string() }
    }

    /// A terminal as its core last reported it.
    fn terminal_of(&self, key: &TerminalKey) -> Option<crate::model::Terminal> {
        self.backend().workspaces(&key.host).into_iter().flat_map(|w| w.terminals).find(|t| t.id == key.terminal)
    }

    /// What a notification says a terminal is: its own name, else its project, else its program.
    fn subject(&self, key: &str) -> Option<crate::notify::Subject> {
        let key = TerminalKey::decode(key)?;
        let h = self.config(&key.host)?;
        let home = self.backend().server_info(&h.id).map(|s| s.home).unwrap_or_default();
        // A copy of a connected host's terminal: that host tells it, once.
        for w in self.listed_workspaces(&key.host) {
            if let Some(t) = w.terminals.iter().find(|t| t.id == key.terminal) {
                let name = [t.custom_title.trim(), w.name.trim()].into_iter().find(|n| !n.is_empty()).map(String::from).unwrap_or_else(|| t.display_title());
                return Some(crate::notify::Subject { terminal: t.clone(), name, cwd: short_cwd(&t.cwd, &home), host: h.name.clone() });
            }
        }
        None
    }

    /// Raises the next notification that is due (at most one a tick, crate::notify).
    fn tell_due(&mut self, now: f64) {
        let mut n = std::mem::take(&mut self.notifier);
        let told = n.next(now, |k| self.subject(k));
        self.notifier = n;
        let Some(t) = told else { return };
        self.alert_seq += 1;
        self.alert = Some(Alert {
            url: if t.focus { format!("/terminal/{}", t.key) } else { String::new() },
            tag: t.key,
            title: t.title,
            body: t.body,
            kind: t.kind,
            agent: t.agent,
            agent_label: t.agent_label,
        });
    }

    /// What the person chose about notifications: the kinds that may raise one, the
    /// `kind|agent` pairs turned off from a toast, and the terminal in front of the focused
    /// window (`""` when the window is not focused).
    pub fn set_notify_prefs(&mut self, kinds: &[String], opt_outs: &[String], focused: &str) {
        self.notifier.prefs = crate::notify::Prefs {
            kinds: kinds.iter().cloned().collect(),
            opt_outs: opt_outs.iter().cloned().collect(),
            focused: focused.to_string(),
        };
    }

    #[cfg(test)]
    fn raise(&mut self, key: &TerminalKey, to: Status) {
        let now = self.now;
        if let Some(t) = self.terminal_of(key) {
            let mut t = t;
            t.turn += 1;
            self.notifier.on_status(&key.encode(), to, &t, now);
        }
        self.now += 60_000.0;
        self.tell_due(self.now);
    }

    fn log(&mut self, line: impl Into<String>) {
        let secs = (self.now / 1000.0).floor();
        let line = line.into();
        crate::diag::line(&format!("app: {line}"));
        self.logs.push_back(format!("[{:>6.0}s] {}", secs, line));
        while self.logs.len() > LOG_LINES {
            self.logs.pop_front();
        }
    }

    /// Appends an external diagnostic line (for example drained embedded
    /// Headscale `tsnet` bridge logs) into the connection log ring buffer.
    pub fn push_log(&mut self, line: impl Into<String>) {
        self.log(line);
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
            status_detail: t.status_detail(),
            blocked_label: t.blocked_reason().to_string(),
            app: t.app(),
            status: t.status,
            ago: relative_time(now_epoch, t.last_activity_ms),
            workspace: ws_name.to_string(),
            host_id: h.id.clone(),
            host_name: h.name.clone(),
            program: t.shown(),
            agent: t.is_agent(),
            project_icon: String::new(),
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

    /// How many terminals are blocked waiting for the person, on every host that is connected.
    pub fn attention(&self) -> usize {
        self.all_configs()
            .iter()
            .filter(|h| self.backend().state(&h.id).is_connected())
            .map(|h| {
                self.listed_workspaces(&h.id).iter().flat_map(|w| w.terminals.iter()).filter(|t| t.status == Status::Blocked).count()
            })
            .sum()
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
            attention: self.attention(),
            note: self.note.clone(),
            note_seq: self.note_seq,
            ..Default::default()
        };
        let configs = self.all_configs();
        // Keep hosts in their added/reordered order rather than hoisting the active host to the top:
        // pairing a new host or switching hosts must not shift existing spaces or Ctrl+1..9 indices.
        for h in configs.iter().cloned() {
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
            // The document's spaces, each under its machine: a move never
            // crosses documents, so a space is placed among its machine's own.
            let doc = self.backend().layout(&h.id).filter(|l| l.loaded).map(|l| l.doc);
            for w in self.listed_workspaces(&h.id) {
                // A space on a machine the app also reaches as a host of its own is that host's: it is listed
                // there, from its own core, and not a second time here (the old app's import makes a host of
                // every machine the old core reached, while this core still places spaces on them).
                let on = doc.as_ref().and_then(|d| d.space(&w.id)).and_then(|s| s.machine()).unwrap_or_default();
                if machine_is_another_host(on, &h.id, &configs) {
                    continue;
                }
                let wkey = format!("{}{}{}", h.id, crate::model::KEY_SEP, w.id);
                let on = Some(on).filter(|m| !m.is_empty());
                let all_rows: Vec<SessionRow> = w
                    .terminals
                    .iter()
                    .map(|t| {
                        let mut r = self.row(&h, &w.name, t, clock);
                        if let Some((m, cwd)) = Self::terminal_place(on, t) {
                            r.project_icon = self.icon_at(&h.id, m.as_deref(), &cwd);
                        }
                        r
                    })
                    .collect();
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
                let machine = doc.as_ref().and_then(|d| d.space(&w.id)).and_then(|s| s.machine()).unwrap_or_default().to_string();
                let group: Vec<&str> = doc
                    .as_ref()
                    .map(|d| d.spaces.iter().filter(|s| s.machine().unwrap_or_default() == machine).map(|s| s.id.as_str()).collect())
                    .unwrap_or_default();
                let at = group.iter().position(|d| *d == w.id);
                let cwd = w.terminals.iter().map(|t| t.cwd.trim()).find(|c| !c.is_empty()).unwrap_or(&w.cwd);
                let git = self.git_at(&h.id, &w.id, Some(machine.as_str()).filter(|m| !m.is_empty()), cwd);
                let icon = self.icon_at(&h.id, Some(machine.as_str()), cwd);
                block.workspaces.push(WorkspaceSection {
                    collapsed: !filtering && q.collapsed.contains(&wkey),
                    key: wkey,
                    name: w.name.clone(),
                    status: w.status(),
                    count: rows.len(),
                    rows,
                    space: if doc.as_ref().is_some_and(|d| d.space(&w.id).is_some()) { w.id.clone() } else { String::new() },
                    machine,
                    pos: at.map_or(0, |i| i + 1),
                    can_up: at.is_some_and(|i| i > 0),
                    can_down: at.is_some_and(|i| i + 1 < group.len()),
                    git,
                    icon,
                });
            }
            let filtering = !needle.is_empty() || !statuses.is_empty();
            if filtering && block.workspaces.is_empty() {
                continue;
            }
            if block.active && view.banner_kind.is_empty() && !state.is_connected() {
                view.banner_kind = state.kind().into();
                // The reason, not only an attempt count: what the terminal
                // screen says too.
                view.banner_text = self.offline_of(&h.id);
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

    /// What the host list shows. The fingerprint is the certificate a paired
    /// host pins; a host reached over a socket or ssh has none to show and
    /// says what it trusts instead.
    pub fn host_rows(&self) -> Vec<HostRow> {
        let all = self.all_configs();
        let paired = self.hosts.len();
        all.iter()
            .enumerate()
            .map(|(i, h)| {
                let state = self.backend().state(&h.id);
                let demo = Self::is_demo_host(&h.id);
                let local = !h.local_socket.is_empty();
                let ssh_only = !local && !h.has_direct() && !h.ssh_target.is_empty();
                HostRow {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    endpoint: h.endpoint(),
                    fingerprint: if local {
                        "no certificate: local socket".into()
                    } else if ssh_only {
                        "no certificate: your ssh keys".into()
                    } else {
                        pairing::display_fingerprint(&h.cert_sha256)
                    },
                    trust: if local {
                        "local socket".into()
                    } else if ssh_only {
                        "ssh".into()
                    } else {
                        "pinned".into()
                    },
                    state_kind: state.kind().into(),
                    state_label: state.label(),
                    demo,
                    can_move_up: !demo && i > 0,
                    can_move_down: !demo && i + 1 < paired,
                    local,
                }
            })
            .collect()
    }

    pub fn terminal(&self, key_text: &str) -> TerminalView {
        let mut v = self.terminal_base(key_text);
        if let Some(key) = TerminalKey::decode(key_text) {
            let all = self.spaces(&key.host);
            if let Some(at) = all.iter().position(|s| s.tabs.iter().any(|t| t.terminals.iter().any(|k| k == key_text))) {
                // The neighbours wrap: the key after the last one is the first.
                let around = |keys: &[String], at: usize, by: isize| -> String {
                    if keys.len() < 2 {
                        return String::new();
                    }
                    keys[(at as isize + by).rem_euclid(keys.len() as isize) as usize].clone()
                };
                let tab_at = all[at].tabs.iter().position(|t| t.terminals.iter().any(|k| k == key_text)).unwrap_or(0);
                // The walk skips the tabs put away, but never the one the
                // terminal is in: a settled tab shown still has its neighbours.
                let tab_keys: Vec<String> = all[at]
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| !t.settled || *i == tab_at)
                    .map(|(_, t)| t.key.clone())
                    .collect();
                let here = tab_keys.iter().position(|k| *k == all[at].tabs[tab_at].key).unwrap_or(0);
                v.tab_prev = around(&tab_keys, here, -1);
                v.tab_next = around(&tab_keys, here, 1);
                let s = &all[at];
                v.machine = s.machine.clone();
                v.space = s.id.clone();
                v.tabs = s.tabs.clone();
            }
            (v.space_prev, v.space_next) = self.space_neighbours(&key.host, key_text);
        }
        v
    }

    /// Where Space Next and Previous go from `key_text` among its host's rows, as the sidebar lists them
    /// (`""` when nowhere), wrapping round: a space is one stop (its first terminal named), and each terminal
    /// of a folder group (one no space holds) a stop of its own, as a click on its row opens it. The app walks
    /// every host's rows; this is its walk for a terminal the sidebar does not show (a search hides it).
    fn space_neighbours(&self, host: &str, key_text: &str) -> (String, String) {
        let home = self.home(&HomeQuery { host: host.to_string(), ..Default::default() });
        let stops: Vec<Vec<String>> = home
            .hosts
            .iter()
            .flat_map(|h| &h.workspaces)
            .filter(|w| !w.rows.is_empty())
            .flat_map(|w| {
                if w.space.is_empty() {
                    w.rows.iter().map(|r| vec![r.key.clone()]).collect::<Vec<_>>()
                } else {
                    vec![w.rows.iter().map(|r| r.key.clone()).collect()]
                }
            })
            .collect();
        let n = stops.len() as isize;
        match stops.iter().position(|keys| keys.iter().any(|k| k == key_text)) {
            Some(at) if n > 1 => {
                let first = |by: isize| stops[(at as isize + by).rem_euclid(n) as usize][0].clone();
                (first(-1), first(1))
            }
            _ => (String::new(), String::new()),
        }
    }

    /// Base terminal view (existence, connection state, title, cwd, status, screen)
    /// without computing sidebar `spaces()` / `space_neighbours()`.
    pub fn terminal_base(&self, key_text: &str) -> TerminalView {
        let missing = |key: &str| TerminalView {
            key: key.to_string(),
            exists: false,
            title: "Terminal".into(),
            cwd: String::new(),
            workspace: String::new(),
            host: TerminalKey::decode(key).map(|k| k.host).unwrap_or_default(),
            host_name: String::new(),
            app: AppKind::Generic,
            status: Status::Idle,
            connected: false,
            reconnecting: false,
            offline: String::new(),
            screen: Screen::default(),
            echo_channel: false,
            pending: String::new(),
            machine: String::new(),
            space: String::new(),
            tabs: Vec::new(),
            tab_prev: String::new(),
            tab_next: String::new(),
            space_prev: String::new(),
            space_next: String::new(),
        };
        let Some(key) = TerminalKey::decode(key_text) else { return missing(key_text) };
        let state = self.backend().state(&key.host);
        let connected = state.is_connected();
        let reconnecting = matches!(state, ConnectionState::Connecting | ConnectionState::Reconnecting { .. });
        let offline = self.offline_of(&key.host);
        // While the host is away there is no attach to wait for: the screen
        // says why and offers Retry, rather than "Attaching…" for ever.
        let pending = if connected { self.pending_of(key_text) } else { String::new() };
        match self.find_row(&key) {
            Some((row, _)) => TerminalView {
                key: key_text.to_string(),
                exists: true,
                title: row.title,
                cwd: row.cwd,
                workspace: row.workspace,
                host: key.host.clone(),
                host_name: row.host_name,
                app: row.app,
                status: row.status,
                connected,
                reconnecting,
                offline,
                screen: self.backend().screen(&key).unwrap_or_default(),
                echo_channel: *self.attached.get(key_text).unwrap_or(&false),
                pending,
                machine: String::new(),
                space: String::new(),
                tabs: Vec::new(),
                tab_prev: String::new(),
                tab_next: String::new(),
                space_prev: String::new(),
                space_next: String::new(),
            },
            None => {
                // Not in the list. A host that is away (reconnecting, a lost
                // network) has no list at all: keep showing what it last said,
                // as the contract's "Disconnected: showing the last screen"
                // does, rather than claiming the session closed.
                if !connected {
                    if let Some(row) = self.last_rows.get(key_text) {
                        return TerminalView {
                            key: key_text.to_string(),
                            exists: true,
                            title: row.title.clone(),
                            cwd: row.cwd.clone(),
                            workspace: row.workspace.clone(),
                            host: key.host.clone(),
                            host_name: row.host_name.clone(),
                            app: row.app,
                            status: row.status,
                            connected,
                            reconnecting,
                            offline,
                            screen: self.backend().screen(&key).unwrap_or_default(),
                            echo_channel: *self.attached.get(key_text).unwrap_or(&false),
                            pending,
                            machine: String::new(),
                            space: String::new(),
                            tabs: Vec::new(),
                            tab_prev: String::new(),
                            tab_next: String::new(),
                            space_prev: String::new(),
                            space_next: String::new(),
                        };
                    }
                }
                let mut v = missing(key_text);
                v.connected = connected;
                v.reconnecting = reconnecting;
                v.offline = offline;
                v.host_name = self.config(&key.host).map(|h| h.name).unwrap_or_default();
                v.pending = pending;
                v
            }
        }
    }

    /// Why a host is not connected, in the words the banner and the terminal
    /// screen show (`""` while it is connected).
    pub fn offline_of(&self, host: &str) -> String {
        let name = self.config(host).map(|h| h.name).unwrap_or_default();
        match self.backend().state(host) {
            ConnectionState::Connected { .. } => String::new(),
            ConnectionState::Disconnected if name.is_empty() => "Not connected.".into(),
            ConnectionState::Disconnected => format!("{name} is offline."),
            ConnectionState::Failed { reason } => format!("Can’t reach {name}: {reason}"),
            other => format!("{name}: {}", other.label()),
        }
    }

    /// What the terminal screen says about a request in flight, or the last
    /// one that failed.
    fn pending_of(&self, key_text: &str) -> String {
        if self.pending_attach.contains(key_text) {
            "Attaching…".into()
        } else if self.pending_close.contains(key_text) {
            "Closing…".into()
        } else if self.pending_rename.contains(key_text) {
            "Renaming…".into()
        } else {
            self.failed.get(key_text).cloned().unwrap_or_default()
        }
    }

    /// Whether `id` names a host the person paired (not one of Demo Mode's).
    pub fn is_paired(&self, id: &str) -> bool {
        self.hosts.iter().any(|h| h.id == id)
    }

    /// The number of shells being opened right now.
    pub fn creating(&self) -> usize {
        self.pending_create.len()
    }

    pub fn switcher(&self, host: &str) -> SwitcherView {
        let configs = self.all_configs();
        let id = self.active_id(host);
        let h = configs.iter().find(|h| h.id == id).cloned();
        let mut cards = vec![];
        if let Some(h) = &h {
            for w in self.listed_workspaces(&h.id) {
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

    /// The overview of a host: a card per tab of every space of its document, with
    /// the picture of its panes ("tab overview", at tab granularity, reusing what
    /// the switcher does per terminal). `active_key` marks the tab holding it, and
    /// `columns` says how many cards a row of the arrows' grid holds.
    pub fn overview(&self, host: &str, active_key: &str, columns: usize) -> OverviewView {
        let configs = self.all_configs();
        let id = self.active_id(host);
        let h = configs.iter().find(|h| h.id == id).cloned();
        let spaces = self.spaces(&id);
        let groups: Vec<usize> = spaces.iter().map(|s| s.tabs.len()).collect();
        let columns = columns.max(1);
        let mut cards: Vec<Vec<OverviewTab>> = Vec::with_capacity(spaces.len());
        for space in &spaces {
            cards.push(
                space
                    .tabs
                    .iter()
                    .map(|tab| OverviewTab {
                        id: tab.id.clone(),
                        key: tab.key.clone(),
                        label: tab.label.clone(),
                        active: !active_key.is_empty() && tab.terminals.iter().any(|k| k == active_key),
                        settled: tab.settled,
                        tiles: self.tab_tiles(&id, space, tab),
                        left: String::new(),
                        right: String::new(),
                        up: String::new(),
                        down: String::new(),
                    })
                    .collect(),
            );
        }
        // The arrows: one index across every space's cards, the neighbours named by their keys ("" = stay).
        let keys: Vec<String> = cards.iter().flatten().map(|t| t.key.clone()).collect();
        let mut at = 0;
        for row in cards.iter_mut() {
            for card in row.iter_mut() {
                let near = |dir: &str| {
                    let to = overview_step(&groups, columns, at, dir);
                    if to == at { String::new() } else { keys.get(to).cloned().unwrap_or_default() }
                };
                card.left = near("left");
                card.right = near("right");
                card.up = near("up");
                card.down = near("down");
                at += 1;
            }
        }
        OverviewView {
            host: id.clone(),
            host_name: h.map(|h| h.name).unwrap_or_default(),
            spaces: spaces
                .into_iter()
                .zip(cards)
                .map(|(space, tabs)| OverviewSpace { id: space.id, name: space.name, tabs })
                .collect(),
        }
    }

    /// The overview card of the tab holding the terminal `key_text` (`host~terminal`),
    /// on its own: its picture of panes, marked active and with no neighbours.
    pub fn tab_picture(&self, key_text: &str) -> Option<OverviewTab> {
        let key = TerminalKey::decode(key_text)?;
        for space in self.spaces(&key.host) {
            if let Some(tab) = space.tabs.iter().find(|t| t.terminals.iter().any(|k| k == key_text)) {
                return Some(OverviewTab {
                    id: tab.id.clone(),
                    key: tab.key.clone(),
                    label: tab.label.clone(),
                    active: true,
                    settled: tab.settled,
                    tiles: self.tab_tiles(&key.host, &space, tab),
                    left: String::new(),
                    right: String::new(),
                    up: String::new(),
                    down: String::new(),
                });
            }
        }
        None
    }

    /// One tab's picture: a tile per pane of its tree that holds a live terminal of
    /// the tab, where the document places it. A loose terminal (no tab holds it), a
    /// tab the document does not have, or one whose tree shows none of its terminals
    /// is the whole card.
    fn tab_tiles(&self, host: &str, space: &SpaceView, tab: &TabView) -> Vec<OverviewTile> {
        let key = |t: &str| TerminalKey::new(host, t);
        let whole = || {
            let only = TerminalKey::decode(&tab.key).unwrap_or_else(|| key(""));
            let screen = self.backend().screen(&only).unwrap_or_default();
            vec![OverviewTile { key: tab.key.clone(), x: 0.0, y: 0.0, w: 1.0, h: 1.0, screen }]
        };
        if tab.loose {
            return whole();
        }
        let state = self.backend().layout(host).filter(|l| l.loaded);
        let doc_tab = state.as_ref().and_then(|s| s.doc.space(&space.id)).and_then(|s| s.tabs.iter().find(|t| t.id == tab.id));
        let Some(doc_tab) = doc_tab else { return whole() };
        let mut tiles = Vec::new();
        for leaf in crate::panes::layout(&doc_tab.root, None).leaves {
            let k = key(&leaf.terminal);
            if !tab.terminals.contains(&k.encode()) {
                continue;
            }
            tiles.push(OverviewTile {
                key: k.encode(),
                x: leaf.rect.x,
                y: leaf.rect.y,
                w: leaf.rect.w,
                h: leaf.rect.h,
                screen: self.backend().screen(&k).unwrap_or_default(),
            });
        }
        if tiles.is_empty() {
            return whole();
        }
        tiles
    }

    pub fn diagnostics(&self) -> Vec<HostDiagnostics> {
        self.all_configs()
            .into_iter()
            .map(|h| {
                let d = self.backend().diagnostics(&h.id);
                let state = self.backend().state(&h.id);
                let echo = d.server.features.iter().any(|f| f == "regina_echo");
                let local = !h.local_socket.is_empty();
                let ssh_only = !local && !h.has_direct() && !h.ssh_target.is_empty();
                HostDiagnostics {
                    endpoint: h.endpoint(),
                    state: state.label(),
                    transport: d.transport.map(|t| t.label().to_string()).unwrap_or_else(|| "—".into()),
                    fallback: if !d.fallback_reason.is_empty() {
                        d.fallback_reason.clone()
                    } else if local {
                        "Local core over its socket".into()
                    } else if ssh_only {
                        format!("ssh to {} using your ssh config, agent and known_hosts", h.ssh_target)
                    } else if !h.ssh_target.is_empty() {
                        // Both ways in: the direct path leads, ssh is behind it.
                        "QUIC over UDP first; pinned TCP+TLS if UDP is blocked or degraded (ssh if UDP and TCP fail)"
                            .into()
                    } else {
                        "QUIC over UDP first; pinned TCP+TLS if UDP is blocked or degraded".into()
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
        self.git_opened(&key);
        self.attach_key(key_text, &key, cols, rows)
    }

    /// Attaches a terminal nobody opened yet, so opening it later shows a screen that is already there (the
    /// desktop keeps its terminals attached, as 0.1.27 kept every tab's): [`AppCore::attach`] without the git
    /// look that opening a space asks for.
    pub fn attach_warm(&mut self, key_text: &str, cols: u16, rows: u16) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        self.attach_key(key_text, &key, cols, rows)
    }

    /// The terminals of every connected host the person paired (none in Demo Mode), most recently active
    /// first, each with the size its program has now: what [`AppCore::attach_warm`] attaches, at a size that
    /// changes nothing for the program.
    pub fn warm_candidates(&self) -> Vec<(String, u16, u16)> {
        if self.demo() {
            return Vec::new();
        }
        let mut all: Vec<(f64, String, u16, u16)> = Vec::new();
        for h in self.paired() {
            if !self.backend().state(&h.id).is_connected() {
                continue;
            }
            for w in self.listed_workspaces(&h.id) {
                for t in w.terminals {
                    all.push((t.last_activity_ms, TerminalKey::new(&h.id, t.id.clone()).encode(), t.cols, t.rows));
                }
            }
        }
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.into_iter().map(|(_, key, cols, rows)| (key, cols, rows)).collect()
    }

    fn attach_key(&mut self, key_text: &str, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError> {
        let key = key.clone();
        let a = self.backend_mut().attach(&key, cols, rows)?;
        self.failed.remove(key_text);
        if a.pending {
            self.pending_attach.insert(key_text.to_string());
        } else {
            self.pending_attach.remove(key_text);
            self.attached.insert(key_text.to_string(), a.echo_channel);
        }
        Ok(())
    }

    pub fn detach(&mut self, key_text: &str) {
        if let Some(key) = TerminalKey::decode(key_text) {
            self.backend_mut().detach(&key);
        }
        self.attached.remove(key_text);
        self.pending_attach.remove(key_text);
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
        self.backend_mut().rename_terminal(&key, title)?;
        self.pending_rename.insert(key_text.to_string());
        Ok(())
    }

    pub fn close_terminal(&mut self, key_text: &str) -> Result<(), BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        // A tab that held only this terminal goes with it, unless it is its space's last (the
        // space stays, empty, as it did before spaces had tabs).
        // One pane of a split goes out of the tab's tree and the others stay.
        let emptied = self.backend().layout(&key.host).filter(|l| l.loaded).and_then(|l| {
            let sole = |t: &layout::Tab| t.terminals() == [key.terminal.clone()];
            if let Some(s) = l.doc.spaces.iter().find(|s| s.tabs.len() > 1 && s.tabs.iter().any(sole)) {
                let t = s.tabs.iter().find(|t| sole(t))?;
                return Some(LayoutOp::CloseTab { space: s.id.clone(), tab: t.id.clone() });
            }
            l.doc.spaces.iter().find_map(|s| {
                s.tabs.iter().find_map(|t| {
                    let (pane, _) = crate::floats::all_panes(t).into_iter().find(|(_, term)| term == &key.terminal)?;
                    (t.terminals().len() > 1).then(|| LayoutOp::RemovePane { space: s.id.clone(), tab: t.id.clone(), pane })
                })
            })
        });
        if let Some(op) = emptied {
            let _ = self.backend_mut().layout_edit(&key.host, vec![op]);
        }
        self.detach(key_text);
        self.backend_mut().close_terminal(&key)?;
        self.pending_close.insert(key_text.to_string());
        Ok(())
    }

    /// Requests that a shell be opened in `workspace_key` (`host~workspace`),
    /// or in the host's first workspace; the new terminal's key arrives as
    /// [`AppCore::created`] once the core answers.
    pub fn new_terminal(&mut self, host: &str, workspace_key: &str) -> Result<(), BackendError> {
        // A workspace named by a section, else the host's first, else none at
        // all (the core opens a shell in its default folder).
        let ws = match TerminalKey::decode(workspace_key) {
            Some(k) if k.host == host => k.terminal,
            _ => self.backend().workspaces(host).first().map(|w| w.id.clone()).unwrap_or_default(),
        };
        let now = self.now;
        if self.pending_create.contains(&ws) {
            return Ok(());
        }
        // A space the document has: the shell becomes a tab of it, so the desktop shows it too.
        if self.backend().layout(host).is_some_and(|l| l.loaded && l.doc.space(&ws).is_some()) {
            let folder = self.backend().workspaces(host).into_iter().find(|w| w.id == ws).map(|w| w.cwd).unwrap_or_default();
            let plan = NewIn::Tab { space: ws.clone(), tab: layout::fresh_id("tb"), pane: layout::fresh_id("p"), name: String::new(), folder, at: None };
            return self.create_plan(host, plan, now);
        }
        self.backend_mut().create_terminal(host, &ws, now)?;
        self.pending_create.insert(ws);
        Ok(())
    }

    /// The tabs put away on this screen (document tab ids), replacing the set
    /// as the app has it. A view choice, kept here and never written to the
    /// host's document: the app's own record of what it settled.
    pub fn set_settled(&mut self, ids: &[String]) {
        self.settled = ids.iter().filter(|id| !id.is_empty()).cloned().collect();
    }

    /// The host's spaces with their tabs, from its workspace document: only spaces the
    /// document has, and per space the tabs that still have a live terminal, then the
    /// terminals no tab holds (made by the phone) one each. Empty while the document is
    /// not read (or the host has none): the lists then show plain workspaces.
    pub fn spaces(&self, host: &str) -> Vec<SpaceView> {
        let Some(state) = self.backend().layout(host).filter(|l| l.loaded) else { return Vec::new() };
        let workspaces = self.listed_workspaces(host);
        let live: BTreeSet<&str> = workspaces.iter().flat_map(|w| w.terminals.iter().map(|t| t.id.as_str())).collect();
        // The status the host last reported per terminal: a tab whose live
        // terminal is blocked has an agent waiting for the person.
        let statuses: BTreeMap<&str, Status> =
            workspaces.iter().flat_map(|w| w.terminals.iter().map(|t| (t.id.as_str(), t.status))).collect();
        let terms: BTreeMap<&str, &crate::model::Terminal> =
            workspaces.iter().flat_map(|w| w.terminals.iter().map(|t| (t.id.as_str(), t))).collect();
        let home = self.backend().server_info(host).map(|s| s.home).unwrap_or_default();
        // A tab's look: its most urgent status, and its lead terminal (the first agent, else the first).
        let look = |ids: &[&String]| {
            let ts: Vec<&crate::model::Terminal> = ids.iter().filter_map(|id| terms.get(id.as_str()).copied()).collect();
            let status = [Status::Blocked, Status::Running, Status::Done]
                .into_iter()
                .find(|s| ts.iter().any(|t| t.status == *s))
                .unwrap_or(Status::Idle);
            let lead = ts.iter().find(|t| t.is_agent()).or(ts.first()).copied();
            match lead {
                Some(t) => (status, short_cwd(&t.cwd, &home), t.display_title(), t.status_detail(), t.app(), t.shown(), t.is_agent()),
                None => (status, String::new(), String::new(), String::new(), AppKind::Generic, crate::programs::Program::default(), false),
            }
        };
        let key = |t: &str| TerminalKey::new(host, t).encode();
        let mut out = Vec::new();
        for w in &workspaces {
            let Some(space) = state.doc.space(&w.id) else { continue };
            let mut tabs = Vec::new();
            let mut held: BTreeSet<String> = BTreeSet::new();
            for (i, tab) in space.tabs.iter().enumerate() {
                let all = tab.terminals();
                held.extend(all.iter().cloned());
                let live_terms: Vec<&String> = all.iter().filter(|t| live.contains(t.as_str())).collect();
                if live_terms.is_empty() {
                    continue;
                }
                let blocked = live_terms.iter().any(|t| statuses.get(t.as_str()) == Some(&Status::Blocked));
                let (status, cwd, title, detail, app, program, agent) = look(&live_terms);
                tabs.push(TabView {
                    status,
                    cwd,
                    title,
                    detail,
                    app,
                    program,
                    agent,
                    id: tab.id.clone(),
                    label: tab.label(i),
                    name: tab.name.trim().to_string(),
                    key: key(live_terms[0]),
                    terminals: live_terms.iter().map(|t| key(t)).collect(),
                    loose: false,
                    pos: i + 1,
                    can_left: i > 0,
                    can_right: i + 1 < space.tabs.len(),
                    // An agent that needs the person brings the tab back.
                    settled: !blocked && self.settled.contains(&tab.id),
                    blocked,
                });
            }
            for t in &w.terminals {
                if !held.contains(&t.id) {
                    let (status, cwd, title, detail, app, program, agent) = look(&[&t.id]);
                    tabs.push(TabView {
                        status,
                        cwd,
                        title,
                        detail,
                        app,
                        program,
                        agent,
                        id: String::new(),
                        label: t.display_title(),
                        name: String::new(),
                        key: key(&t.id),
                        terminals: vec![key(&t.id)],
                        loose: true,
                        pos: 0,
                        can_left: false,
                        can_right: false,
                        settled: false,
                        blocked: t.status == Status::Blocked,
                    });
                }
            }
            out.push(SpaceView { id: space.id.clone(), name: w.name.clone(), folder: w.cwd.clone(), machine: space.machine().unwrap_or_default().to_string(), tabs });
        }
        out
    }

    /// Every space of every host with its tabs, the active host first (`active`
    /// as [`HomeQuery::active`]), for the desktop's Go to... dialog. A host whose
    /// document is not read lists its plain workspaces, each terminal a tab of
    /// its own; a space on a machine that is a host of its own is listed there
    /// only (as the sidebar does). Settled tabs are left out, as from the tab bar.
    pub fn goto_spaces(&self, active: &str) -> Vec<GotoSpace> {
        let configs = self.all_configs();
        let mut out = Vec::new();
        for h in self.ordered_hosts(active) {
            let spaces = self.spaces(&h.id);
            if spaces.is_empty() {
                let home = self.backend().server_info(&h.id).map(|s| s.home).unwrap_or_default();
                for w in self.listed_workspaces(&h.id) {
                    let tabs: Vec<TabView> = w
                        .terminals
                        .iter()
                        .map(|t| TabView {
                            id: String::new(),
                            label: t.display_title(),
                            name: String::new(),
                            key: TerminalKey::new(h.id.clone(), t.id.clone()).encode(),
                            terminals: vec![TerminalKey::new(h.id.clone(), t.id.clone()).encode()],
                            loose: true,
                            pos: 0,
                            can_left: false,
                            can_right: false,
                            settled: false,
                            blocked: t.status == Status::Blocked,
                            status: t.status,
                            cwd: short_cwd(&t.cwd, &home),
                            title: t.display_title(),
                            detail: t.status_detail(),
                            app: t.app(),
                            program: t.shown(),
                            agent: t.is_agent(),
                        })
                        .collect();
                    if !tabs.is_empty() {
                        out.push(GotoSpace { key: format!("{}{}{}", h.id, crate::model::KEY_SEP, w.id), name: w.name.clone(), host: h.id.clone(), host_name: h.name.clone(), tabs });
                    }
                }
                continue;
            }
            for s in spaces {
                if machine_is_another_host(&s.machine, &h.id, &configs) {
                    continue;
                }
                let tabs: Vec<TabView> = s.tabs.into_iter().filter(|t| !t.settled).collect();
                if tabs.is_empty() {
                    continue;
                }
                out.push(GotoSpace { key: format!("{}{}{}", h.id, crate::model::KEY_SEP, s.id), name: s.name, host: h.id.clone(), host_name: h.name.clone(), tabs });
            }
        }
        out
    }

    fn gather_notes(&mut self) {
        for h in self.all_configs() {
            let e = self.backend_mut().take_layout_error(&h.id);
            if !e.is_empty() {
                // Suppress repeating the exact same toast within 30 seconds.
                if e == self.note && self.now - self.note_at < 30_000.0 {
                    continue;
                }
                self.note = e;
                self.note_seq += 1;
                self.note_at = self.now;
            }
        }
    }

    /// One edit of the spaces and tabs, as a command or a menu asks for it. `op` is
    /// `space.new`, `space.new_on`, `space.rename`, `space.close`, `space.move`,
    /// `tab.new`, `tab.rename`, `tab.close` or `tab.move`; `space` and `tab` are
    /// document ids (`tab` empty: a terminal of the space no tab holds, then `arg` of
    /// `tab.close` is its key); `arg` is a name, or the position (1 = first) of a
    /// move. `space.new_on` reuses `space` for the MACHINE the new space is made on
    /// (its own document and core) and `arg` for its name; an empty machine name is
    /// exactly `space.new`.
    pub fn workspace_op(&mut self, op: &str, host: &str, space: &str, tab: &str, arg: &str) -> Result<(), BackendError> {
        let now = self.now;
        let state = self.backend().layout(host).filter(|l| l.loaded);
        let unread = || BackendError::Refused("This host's layout is not loaded yet.".into());
        match op {
            "space.new" | "space.new_on" => {
                // `space.new_on` names the machine in `space`; the machine's own
                // core picks the default folder, so none is passed.
                let machine = if op == "space.new_on" { space.trim().to_string() } else { String::new() };
                let plan = NewIn::Space {
                    space: layout::fresh_id("sp"),
                    tab: layout::fresh_id("tb"),
                    pane: layout::fresh_id("p"),
                    name: arg.trim().to_string(),
                    folder: if machine.is_empty() { self.backend().server_info(host).map(|i| i.home).unwrap_or_default() } else { String::new() },
                    machine: if machine.is_empty() { None } else { Some(machine) },
                };
                if state.is_none() {
                    // A space on a machine needs the layout to be read: a plain shell here instead would be the wrong place.
                    if matches!(&plan, NewIn::Space { machine: Some(_), .. }) {
                        return Err(unread());
                    }
                    return self.new_terminal(host, "");
                }
                self.create_plan(host, plan, now)
            }
            "tab.new" => {
                let Some(state) = state else { return self.new_terminal(host, "") };
                let space = if state.doc.space(space).is_some() { space.to_string() } else { state.doc.spaces.first().map(|s| s.id.clone()).ok_or_else(|| BackendError::NotFound("a space".into()))? };
                let folder = self.backend().workspaces(host).into_iter().find(|w| w.id == space).map(|w| w.cwd).unwrap_or_default();
                let plan = NewIn::Tab {
                    space,
                    tab: layout::fresh_id("tb"),
                    pane: layout::fresh_id("p"),
                    name: arg.trim().to_string(),
                    folder,
                    at: None,
                };
                self.create_plan(host, plan, now)
            }
            "space.rename" => {
                state.ok_or_else(unread)?;
                self.backend_mut().layout_edit(host, vec![LayoutOp::RenameSpace { id: space.into(), name: arg.into() }])
            }
            "tab.rename" => {
                state.ok_or_else(unread)?;
                self.backend_mut().layout_edit(host, vec![LayoutOp::RenameTab { space: space.into(), tab: tab.into(), name: arg.into() }])
            }
            "space.move" => {
                state.ok_or_else(unread)?;
                let to = arg.trim().parse::<usize>().unwrap_or(1).max(1) - 1;
                self.backend_mut().layout_edit(host, vec![LayoutOp::MoveSpace { id: space.into(), to }])
            }
            "tab.move" => {
                state.ok_or_else(unread)?;
                let to = arg.trim().parse::<usize>().unwrap_or(1).max(1) - 1;
                self.backend_mut().layout_edit(host, vec![LayoutOp::MoveTab { space: space.into(), tab: tab.into(), to }])
            }
            "space.close" => {
                let keys: Vec<String> = self.spaces(host).into_iter().filter(|s| s.id == space).flat_map(|s| s.tabs.into_iter().flat_map(|t| t.terminals)).collect();
                if state.is_some() {
                    self.backend_mut().layout_edit(host, vec![LayoutOp::CloseSpace { id: space.into() }])?;
                }
                for k in keys {
                    self.close_terminal(&k)?;
                }
                Ok(())
            }
            "tab.close" => {
                let keys: Vec<String> = self
                    .spaces(host)
                    .into_iter()
                    .filter(|s| s.id == space)
                    .flat_map(|s| s.tabs.into_iter().filter(|t| (tab.is_empty() && t.loose && t.key == arg) || (!tab.is_empty() && t.id == tab)).flat_map(|t| t.terminals))
                    .collect();
                if state.is_some() && !tab.is_empty() {
                    self.backend_mut().layout_edit(host, vec![LayoutOp::CloseTab { space: space.into(), tab: tab.into() }])?;
                }
                for k in keys {
                    self.close_terminal(&k)?;
                }
                Ok(())
            }
            other => Err(BackendError::Unsupported(format!("no workspace command {other}"))),
        }
    }

    fn create_plan(&mut self, host: &str, plan: NewIn, now: f64) -> Result<(), BackendError> {
        let key = match &plan {
            NewIn::Space { space, .. } | NewIn::Tab { space, .. } | NewIn::Pane { space, .. } => space.clone(),
        };
        if matches!(plan, NewIn::Tab { .. } | NewIn::Pane { .. }) && self.pending_create.contains(&key) {
            return Ok(());
        }
        self.backend_mut().create_in(host, plan, now)?;
        self.pending_create.insert(key);
        Ok(())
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

/// Whether `machine` (a space's machine in `host`'s document, "" for the host core's own) is another host the app
/// lists: one named so, or reached at that address. The old app's import names each host after the old core's
/// machine (`legacy::plan`), so the name is what the two share; a machine name is matched as written.
fn machine_is_another_host(machine: &str, host: &str, configs: &[HostConfig]) -> bool {
    let machine = machine.trim();
    !machine.is_empty() && configs.iter().any(|c| c.id != host && (c.name.trim() == machine || c.address.trim() == machine))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";
    const TOK: &str = "shared-test-token-0123456789";

    fn app() -> AppCore {
        let mut app = AppCore::default();
        app.load(None, None);
        app
    }

    fn logged(app: &AppCore, needle: &str) -> bool {
        app.logs().iter().any(|l| l.contains(needle))
    }

    fn demo_app() -> AppCore {
        let mut a = app();
        a.set_demo(true);
        for ms in [1_000.0, 4_000.0, 8_000.0] {
            a.tick(ms);
        }
        a
    }

    /// Every row key the sidebar lists, host by host.
    fn listed(a: &AppCore) -> Vec<String> {
        a.home(&HomeQuery::default()).hosts.iter().flat_map(|h| &h.workspaces).flat_map(|w| &w.rows).map(|r| r.key.clone()).collect()
    }

    /// Ticks the demo on until the machine lists asked on the last tick have come back.
    fn settle_machines(a: &mut AppCore, from: f64) -> f64 {
        let mut t = from;
        for _ in 0..4 {
            t += 500.0;
            a.tick(t);
        }
        t
    }

    // The owner's screenshot: this computer's core links to a server the app is also connected to, so the server's
    // agent was listed twice, once under the server and once as a folder group of this computer. The demo has the
    // same: MacBook Air's core lists `studio/1`, a copy of Studio's terminal 1.
    // The owner's screenshot: Next Space went from a host's last space straight to the next host and skipped the shell
    // listed under the grey folder group. A folder group's terminal is a stop of its own, in the sidebar's order.
    #[test]
    fn space_next_and_prev_stop_at_a_folder_groups_terminal() {
        let mut a = demo_app();
        settle_machines(&mut a, 8_000.0);
        // MacBook Air: the space marketing-site (terminals 1 and 2), then the folder group notes (its shell, 3).
        let air = a.terminal("demoair~1");
        assert_eq!((air.space_prev.as_str(), air.space_next.as_str()), ("demoair~3", "demoair~3"));
        let shell = a.terminal("demoair~3");
        assert_eq!((shell.space_prev.as_str(), shell.space_next.as_str()), ("demoair~1", "demoair~1"));
        assert_eq!(a.terminal("demoair~2").space_next, "demoair~3", "from any terminal of the space");
        // Studio has no folder group: its two spaces, round and round.
        let studio = a.terminal("demostudio~5");
        assert_eq!((studio.space_prev.as_str(), studio.space_next.as_str()), ("demostudio~1", "demostudio~1"));
    }

    #[test]
    fn a_copy_of_a_connected_hosts_terminal_is_listed_once_under_that_host() {
        let mut a = demo_app();
        settle_machines(&mut a, 8_000.0);
        assert_eq!(a.mirror_hosts("demoair"), BTreeMap::from([("studio".to_string(), "demostudio".to_string())]));
        assert_eq!(a.mirror_origin("demoair", "studio/1").as_deref(), Some("demostudio"));
        assert_eq!(a.mirror_origin("demoair", "3"), None, "a terminal of its own");
        let keys = listed(&a);
        assert!(keys.contains(&"demostudio~1".to_string()), "under its own host: {keys:?}");
        assert!(!keys.contains(&"demoair~studio/1".to_string()), "not again under MacBook Air: {keys:?}");
        assert_eq!(keys.iter().filter(|k| k.ends_with("~1") || k.ends_with("~studio/1")).filter(|k| k.contains("studio")).count(), 1);
        // The folder group that held only the copy goes; the shell's own group stays.
        let air = a.home(&HomeQuery::default()).hosts.into_iter().find(|h| h.id == "demoair").expect("MacBook Air");
        let groups: Vec<&str> = air.workspaces.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(groups, ["marketing-site", "notes"]);
        // Nor anywhere else that lists terminals: the switcher, Go to..., the wake-ups.
        assert!(!a.switcher("demoair").cards.iter().any(|c| c.key == "demoair~studio/1"));
        assert!(!a.goto_spaces("").iter().flat_map(|s| &s.tabs).any(|t| t.key == "demoair~studio/1"));
        assert!(a.subject("demoair~studio/1").is_none(), "its host tells about it, once");
        assert!(a.subject("demostudio~1").is_some());
    }

    #[test]
    fn the_copy_stays_reachable_while_its_own_host_is_not_connected() {
        let mut a = demo_app();
        let t = settle_machines(&mut a, 8_000.0);
        assert!(!listed(&a).contains(&"demoair~studio/1".to_string()));
        a.disconnect("demostudio");
        a.tick(t + 500.0);
        assert!(a.mirror_hosts("demoair").is_empty(), "Studio is not connected");
        let keys = listed(&a);
        assert!(keys.contains(&"demoair~studio/1".to_string()), "reachable through MacBook Air's core: {keys:?}");
        assert!(!keys.iter().any(|k| k.starts_with("demostudio~")));
    }

    // A host that is connected but does not list the terminal (its list not come yet, a slow or partial one, or one it
    // closed while the link still shows it): the copy is the only row of that terminal and stays.
    #[test]
    fn a_copy_stays_while_its_connected_host_does_not_list_that_terminal() {
        let mut a = demo_app();
        settle_machines(&mut a, 8_000.0);
        assert!(!listed(&a).contains(&"demoair~studio/1".to_string()));
        a.close_terminal("demostudio~1").unwrap();
        assert!(!a.terminal_keys("demostudio").contains(&"demostudio~1".to_string()));
        assert_eq!(a.mirror_hosts("demoair").len(), 1, "Studio is still connected");
        let keys = listed(&a);
        assert!(keys.contains(&"demoair~studio/1".to_string()), "listed nowhere else: {keys:?}");
        assert!(a.subject("demoair~studio/1").is_some());
    }

    #[test]
    fn a_copy_is_only_known_by_the_machines_id_and_other_terminals_are_never_hidden() {
        let mut a = demo_app();
        settle_machines(&mut a, 8_000.0);
        // A core that does not send machine ids (or a list not come yet): nothing can be told apart, nothing is hidden.
        for b in a.machine_books.values_mut() {
            for m in &mut b.rows {
                m.id.clear();
            }
        }
        assert!(a.mirror_hosts("demoair").is_empty());
        assert!(listed(&a).contains(&"demoair~studio/1".to_string()));
        // A machine whose id is no connected host's (build-box), or a host's own id (Studio listing itself), hides nothing.
        for b in a.machine_books.values_mut() {
            for m in &mut b.rows {
                m.id = format!("demo-{}", if m.name == "studio" { "demostudio" } else { m.name.as_str() });
            }
        }
        assert!(a.mirror_hosts("demostudio").is_empty(), "Studio's own id is not another host");
        assert_eq!(a.mirror_hosts("demoair").len(), 1);
        let keys = listed(&a);
        for k in ["demoair~1", "demoair~2", "demoair~3", "demostudio~1", "demostudio~6", "demostaging~1"] {
            assert!(keys.contains(&k.to_string()), "{k} stays: {keys:?}");
        }
    }

    #[test]
    fn a_hosts_spaces_come_from_its_document_with_a_tab_per_live_terminal() {
        let a = demo_app();
        let spaces = a.spaces("demostudio");
        assert!(!spaces.is_empty());
        for s in &spaces {
            assert!(!s.tabs.is_empty(), "{s:?}");
            for (i, t) in s.tabs.iter().enumerate() {
                assert!(t.key.starts_with("demostudio~"));
                assert_eq!(t.terminals.first(), Some(&t.key));
                assert_eq!((t.pos, t.can_left, t.can_right), (i + 1, i > 0, i + 1 < s.tabs.len()));
            }
        }
        // The open terminal knows its space, its tabs and where the next tab is.
        let first = &spaces[0];
        let v = a.terminal(&first.tabs[0].key);
        assert_eq!(v.space, first.id);
        assert_eq!(v.tabs.len(), first.tabs.len());
        if first.tabs.len() > 1 {
            assert_eq!(v.tab_next, first.tabs[1].key);
            assert_eq!(v.tab_prev, first.tabs.last().unwrap().key, "wraps around");
        }
        // A host without a document has none.
        assert!(a.spaces("nobody").is_empty());
    }

    #[test]
    fn a_tabs_status_and_look_are_its_terminals_as_the_sidebar_has_them() {
        let a = demo_app();
        for s in a.spaces("demostudio") {
            for t in &s.tabs {
                // The status is the most urgent of the tab's terminals, the very one the sidebar's rows carry.
                let rows: Vec<SessionRow> = t.terminals.iter().filter_map(|k| a.find_row(&TerminalKey::decode(k).unwrap()).map(|(r, _)| r)).collect();
                assert_eq!(rows.len(), t.terminals.len(), "{t:?}");
                let want = [Status::Blocked, Status::Running, Status::Done].into_iter().find(|s| rows.iter().any(|r| r.status == *s)).unwrap_or(Status::Idle);
                assert_eq!(t.status, want, "{t:?}");
                assert_eq!(t.blocked, want == Status::Blocked);
                // The look is the lead terminal's: the first agent, else the first terminal.
                let lead = rows.iter().find(|r| r.agent).unwrap_or(&rows[0]);
                assert_eq!((&t.cwd, &t.title, t.agent), (&lead.cwd, &lead.title, lead.agent), "{t:?}");
                // What it is doing is the sidebar row's second line, word for word (Go to... shows it).
                assert_eq!(t.detail, lead.status_detail, "{t:?}");
                assert_eq!(t.program, lead.program);
            }
        }
    }

    #[test]
    fn go_to_lists_every_hosts_spaces_with_their_unsettled_tabs_active_host_first() {
        let mut a = demo_app();
        let spaces = a.spaces("demostudio");
        let g = a.goto_spaces("demostudio");
        assert!(!g.is_empty());
        assert_eq!(g[0].host, "demostudio", "the active host comes first");
        let studio: Vec<&GotoSpace> = g.iter().filter(|s| s.host == "demostudio").collect();
        assert_eq!(studio.len(), spaces.len());
        for (gs, s) in studio.iter().zip(&spaces) {
            assert_eq!(gs.name, s.name);
            assert_eq!(gs.key, format!("demostudio{}{}", crate::model::KEY_SEP, s.id));
            assert_eq!(gs.tabs.iter().map(|t| &t.key).collect::<Vec<_>>(), s.tabs.iter().map(|t| &t.key).collect::<Vec<_>>());
            assert_eq!(gs.host_name, "Studio");
            // A row says what the sidebar's row for its terminal says.
            for (gt, st) in gs.tabs.iter().zip(&s.tabs) {
                assert_eq!((&gt.title, &gt.detail), (&st.title, &st.detail), "{gt:?}");
            }
        }
        assert!(studio.iter().flat_map(|s| s.tabs.iter()).any(|t| t.agent && !t.detail.is_empty()), "an agent says what it is doing");
        // A settled tab leaves the list, as it leaves the tab bar.
        let tab = spaces[0].tabs[0].id.clone();
        a.set_settled(std::slice::from_ref(&tab));
        let after = a.goto_spaces("demostudio");
        assert!(after.iter().flat_map(|s| s.tabs.iter()).all(|t| t.id != tab || t.blocked));
    }

    #[test]
    fn an_overview_has_a_card_per_tab_with_the_arrows_of_its_rows() {
        let a = demo_app();
        let spaces = a.spaces("demostudio");
        let active = spaces[0].tabs[0].key.clone();
        let v = a.overview("demostudio", &active, 3);
        assert_eq!(v.host, "demostudio");
        assert_eq!(v.host_name, "Studio");
        assert_eq!(v.spaces.len(), spaces.len());
        for (o, s) in v.spaces.iter().zip(&spaces) {
            assert_eq!((&o.id, &o.name), (&s.id, &s.name));
            assert_eq!(o.tabs.iter().map(|t| t.key.clone()).collect::<Vec<_>>(), s.tabs.iter().map(|t| t.key.clone()).collect::<Vec<_>>());
            for (t, tab) in o.tabs.iter().zip(&s.tabs) {
                assert_eq!(t.label, tab.label);
                assert!(!t.tiles.is_empty(), "{t:?}");
                for tile in &t.tiles {
                    assert!(tab.terminals.contains(&tile.key), "{tile:?}");
                    assert!((0.0..=1.0).contains(&tile.x) && (0.0..=1.0).contains(&tile.y));
                    assert!(tile.x + tile.w <= 1.0001 && tile.y + tile.h <= 1.0001, "{tile:?}");
                }
            }
        }
        let cards: Vec<&OverviewTab> = v.spaces.iter().flat_map(|s| s.tabs.iter()).collect();
        assert_eq!(cards.iter().filter(|t| t.active).map(|t| t.key.clone()).collect::<Vec<_>>(), vec![active.clone()]);
        // The ends of the grid stay, the arrows name the neighbouring cards.
        assert_eq!((cards[0].left.as_str(), cards[0].up.as_str()), ("", ""));
        assert_eq!(cards.last().unwrap().right.as_str(), "");
        assert_eq!(cards[1].right, cards[2].key);
        assert_eq!(cards[1].left, cards[0].key);
        // Active marks nothing when no terminal is given, and a host without a
        // document (or a host at all) has no spaces.
        assert!(a.overview("demostudio", "", 3).spaces.iter().flat_map(|s| s.tabs.iter()).all(|t| !t.active));
        let plain = app();
        assert!(plain.overview("nobody", "", 3).spaces.is_empty());
        // The tab holding a terminal, on its own.
        let picture = a.tab_picture(&active).unwrap();
        assert_eq!((picture.key.as_str(), picture.active), (active.as_str(), true));
        assert_eq!((picture.left.as_str(), picture.right.as_str(), picture.up.as_str(), picture.down.as_str()), ("", "", "", ""));
        assert_eq!(picture.tiles, v.spaces[0].tabs[0].tiles);
        assert!(a.tab_picture("demostudio~nobody").is_none());
        assert!(a.tab_picture("not a key").is_none());
    }

    #[test]
    fn overview_step_walks_the_rows_of_the_cards_and_stops_at_the_ends() {
        // Two spaces (5 and 2 cards) in rows of 3: [0 1 2] [3 4] and [5 6].
        let groups = [5, 2];
        assert_eq!(overview_step(&groups, 3, 1, "down"), 4, "the card under it");
        assert_eq!(overview_step(&groups, 3, 1, "up"), 1, "its row is the first");
        assert_eq!(overview_step(&groups, 3, 4, "down"), 6, "the next space's row, keeping the column");
        assert_eq!(overview_step(&groups, 3, 4, "up"), 1, "keeping its column");
        assert_eq!(overview_step(&groups, 3, 5, "up"), 3, "the row above, same column");
        assert_eq!(overview_step(&groups, 3, 3, "up"), 0);
        assert_eq!(overview_step(&groups, 3, 2, "down"), 4, "the last card of a shorter row");
        assert_eq!(overview_step(&groups, 3, 3, "right"), 4);
        assert_eq!(overview_step(&groups, 3, 4, "right"), 5, "the next card is in the next space");
        assert_eq!(overview_step(&groups, 3, 5, "left"), 4);
        assert_eq!(overview_step(&groups, 3, 0, "left"), 0, "the first card stays");
        assert_eq!(overview_step(&groups, 3, 0, "up"), 0);
        assert_eq!(overview_step(&groups, 3, 6, "right"), 6, "the last card stays");
        assert_eq!(overview_step(&groups, 3, 6, "down"), 6);
        assert_eq!(overview_step(&groups, 5, 2, "down"), 6, "a space of one row: the next space, column kept");
        assert_eq!(overview_step(&groups, 5, 5, "up"), 0);
        assert_eq!(overview_step(&[], 3, 0, "down"), 0);
    }

    #[test]
    fn a_new_space_and_a_new_tab_are_added_to_the_document_with_their_terminal() {
        let mut a = demo_app();
        let before = a.spaces("demostudio").len();
        a.workspace_op("space.new", "demostudio", "", "", "work").unwrap();
        a.tick(9_000.0);
        let spaces = a.spaces("demostudio");
        assert_eq!(spaces.len(), before + 1);
        let made = spaces.last().unwrap();
        assert_eq!(made.name, "work");
        assert_eq!(made.tabs.len(), 1);
        assert_eq!(a.created(), made.tabs[0].key, "the terminal the screen opens");
        a.workspace_op("tab.new", "demostudio", &made.id, "", "logs").unwrap();
        a.tick(10_000.0);
        let made = a.spaces("demostudio").pop().unwrap();
        assert_eq!(made.tabs.len(), 2);
        assert_eq!(made.tabs[1].label, "logs");
    }

    #[test]
    fn a_space_on_a_machine_knows_its_machine_and_is_placed_among_its_own() {
        let mut a = demo_app();
        let own = a.spaces("demostudio");
        assert!(own.iter().all(|s| s.machine.is_empty()), "a host without machines has its own spaces only");
        a.workspace_op("space.new_on", "demostudio", "buildbox", "", "build").unwrap();
        a.tick(9_000.0);
        let spaces = a.spaces("demostudio");
        let made = spaces.iter().find(|s| s.name == "build").expect("the new space is listed");
        assert_eq!(made.machine, "buildbox", "it lives on the machine named");
        assert_eq!(made.tabs.len(), 1, "with its terminal");
        assert!(spaces.iter().filter(|s| s.id != made.id).all(|s| s.machine.is_empty()), "the others are the host's own");
        let view = a.home(&HomeQuery::default());
        let block = view.hosts.iter().find(|h| h.id == "demostudio").expect("the demo host");
        let section = block.workspaces.iter().find(|w| w.space == made.id).expect("its section");
        assert_eq!(section.machine, "buildbox");
        assert_eq!((section.pos, section.can_up, section.can_down), (1, false, false), "alone in its machine's document");
        // The host's own spaces keep their places, counted among themselves.
        for (i, s) in own.iter().enumerate() {
            let section = block.workspaces.iter().find(|w| w.space == s.id).expect("an own section");
            assert_eq!(section.machine, "");
            assert_eq!((section.pos, section.can_up, section.can_down), (i + 1, i > 0, i + 1 < own.len()), "{s:?}");
        }
        // An empty machine name is exactly `space.new`: the host core's own.
        a.workspace_op("space.new_on", "demostudio", "", "", "plain").unwrap();
        a.tick(10_000.0);
        let spaces = a.spaces("demostudio");
        let plain = spaces.iter().find(|s| s.name == "plain").expect("the new space is listed");
        assert_eq!(plain.machine, "");
        let view = a.home(&HomeQuery::default());
        let block = view.hosts.iter().find(|h| h.id == "demostudio").expect("the demo host");
        let section = block.workspaces.iter().find(|w| w.space == plain.id).expect("its section");
        assert_eq!((section.machine.as_str(), section.pos, section.can_down), ("", own.len() + 1, false));
        assert!(section.can_up, "after the host's own spaces");
    }

    #[test]
    fn a_space_on_a_machine_that_is_also_a_host_is_listed_only_under_that_host() {
        // Pat's sidebar (v0.1.35): the old app's import made a host of every machine its core reached
        // ("100.64.0.3"), and this computer's core still placed spaces on them, so each such space showed under
        // its machine's host and again under "This computer", noted "100.64.0.3 · ...".
        let mut a = demo_app();
        a.workspace_op("space.new_on", "demostudio", "100.64.0.3", "", "FT Claude ftcl").unwrap();
        a.workspace_op("space.new_on", "demostudio", "buildbox", "", "build").unwrap();
        a.tick(9_000.0);
        let spaces = a.spaces("demostudio");
        let remote = spaces.iter().find(|s| s.name == "FT Claude ftcl").expect("made").id.clone();
        let build = spaces.iter().find(|s| s.name == "build").expect("made").id.clone();
        let names = |a: &AppCore| -> Vec<String> {
            let view = a.home(&HomeQuery::default());
            let block = view.hosts.iter().find(|h| h.id == "demostudio").expect("the demo host");
            block.workspaces.iter().map(|w| w.space.clone()).collect()
        };
        // No host of that name: the space is this host's, as before.
        assert!(names(&a).contains(&remote) && names(&a).contains(&build));
        let total = a.home(&HomeQuery::default()).total;
        // The machine is paired as a host of its own (by name, as the import names it): listed there only.
        a.hosts.push(HostConfig { id: "h-remote".into(), name: "100.64.0.3".into(), address: "100.64.0.3".into(), port: 4433, ..Default::default() });
        let listed = names(&a);
        assert!(!listed.contains(&remote), "not a second time under the host whose core places it");
        assert!(listed.contains(&build), "a machine that is no host stays");
        let view = a.home(&HomeQuery::default());
        assert!(view.hosts.iter().any(|h| h.id == "h-remote"), "its own host is listed");
        assert!(view.total < total, "its terminals are not counted twice");
        // A host reached at that address under another name is the same machine.
        a.hosts.last_mut().unwrap().name = "Laptop Infra".into();
        assert!(!names(&a).contains(&remote));
        // Matched as written: "Buildbox" is not the machine "buildbox".
        a.hosts.last_mut().unwrap().name = "Buildbox".into();
        a.hosts.last_mut().unwrap().address = "10.9.9.9".into();
        assert!(names(&a).contains(&remote) && names(&a).contains(&build));
        assert!(!super::machine_is_another_host("", "demostudio", &a.all_configs()), "the host core's own spaces stay");
        assert!(!super::machine_is_another_host("Studio", "demostudio", &a.all_configs()), "a host is never another host to itself");
    }

    #[test]
    fn a_terminal_says_which_machine_its_space_lives_on() {
        let mut a = demo_app();
        a.workspace_op("space.new_on", "demostudio", "buildbox", "", "build").unwrap();
        a.tick(9_000.0);
        let spaces = a.spaces("demostudio");
        let made = spaces.iter().find(|s| s.name == "build").expect("the new space is listed");
        assert_eq!(a.terminal(&made.tabs[0].key).machine, "buildbox", "the machine whose document holds its space");
        let own = spaces.iter().find(|s| s.machine.is_empty() && !s.tabs.is_empty()).expect("an own space with a terminal");
        assert_eq!(a.terminal(&own.tabs[0].key).machine, "", "the host core's own");
        // Nowhere in a space: no place is named.
        assert_eq!(a.terminal("demostudio~nope").machine, "");
    }

    #[test]
    fn rename_move_and_close_edit_the_document_and_closing_ends_the_terminals() {
        let mut a = demo_app();
        a.workspace_op("space.new", "demostudio", "", "", "").unwrap();
        a.tick(9_000.0);
        a.workspace_op("tab.new", "demostudio", &a.spaces("demostudio").last().unwrap().id, "", "").unwrap();
        a.tick(10_000.0);
        let s = a.spaces("demostudio").pop().unwrap();
        let (first, second) = (s.tabs[0].clone(), s.tabs[1].clone());
        a.workspace_op("tab.rename", "demostudio", &s.id, &first.id, " build ").unwrap();
        a.workspace_op("tab.move", "demostudio", &s.id, &second.id, "1").unwrap();
        let s = a.spaces("demostudio").pop().unwrap();
        assert_eq!(s.tabs[1].label, "build");
        assert_eq!(s.tabs[0].id, second.id);
        // Closing a tab ends its terminal and drops it from the document.
        a.workspace_op("tab.close", "demostudio", &s.id, &first.id, "").unwrap();
        a.tick(11_000.0);
        let s = a.spaces("demostudio").pop().unwrap();
        assert_eq!(s.tabs.len(), 1);
        assert!(!a.terminal_keys("demostudio").contains(&first.key));
        // Closing the space ends what is left.
        a.workspace_op("space.close", "demostudio", &s.id, "", "").unwrap();
        a.tick(12_000.0);
        assert!(a.spaces("demostudio").iter().all(|x| x.id != s.id));
        assert!(!a.terminal_keys("demostudio").contains(&s.tabs[0].key));
    }

    #[test]
    fn a_loose_terminal_is_its_own_tab_and_closing_the_last_terminal_of_a_tab_drops_the_tab() {
        let mut a = demo_app();
        let s = a.spaces("demostudio").remove(0);
        a.workspace_op("tab.new", "demostudio", &s.id, "", "").unwrap();
        a.tick(9_000.0);
        let s = a.spaces("demostudio").remove(0);
        let added = s.tabs.last().unwrap().clone();
        let n = s.tabs.len();
        // The phone's close button closes the terminal; its tab goes with it (the space has others).
        a.close_terminal(&added.key).unwrap();
        a.tick(10_000.0);
        assert_eq!(a.spaces("demostudio").remove(0).tabs.len(), n - 1);
    }

    // One damaged entry (a port that is not a number) drops only itself.
    #[test]
    fn a_damaged_host_is_skipped_and_the_rest_are_kept() {
        let file = r#"{"version":1,"next_id":3,"hosts":[
            {"id":"h1","name":"Lab","address":"lab.local","port":4433},
            {"id":"h2","name":"Broken","address":"box.local","port":"not a port"}
        ]}"#;
        let mut app = AppCore::default();
        app.load(Some(file), None);
        let hosts = app.paired();
        assert_eq!(hosts.len(), 1, "the good host stays");
        assert_eq!((hosts[0].id.as_str(), hosts[0].name.as_str()), ("h1", "Lab"));
        assert!(logged(&app, "skipped a damaged host"), "{:?}", app.logs());
        assert_eq!(app.next_id, 3, "the file's next id");
    }

    #[test]
    fn a_hosts_file_that_is_not_json_keeps_no_hosts_and_says_why() {
        let mut app = AppCore::default();
        app.load(Some("{not json"), None);
        assert!(app.paired().is_empty());
        assert!(logged(&app, "hosts file unreadable"), "{:?}", app.logs());
    }

    // Every field a relaunch needs comes back: the addresses, both transports'
    // candidates (IPv6 too), the name as it was, and the token from the secrets.
    #[test]
    fn the_hosts_file_and_the_secrets_round_trip_every_field() {
        let mut app = app();
        let info = PairingInfo {
            address: "lab.local".into(),
            port: 4433,
            cert_sha256: FP.into(),
            token: TOK.into(),
            name: "Lab \"north\" café".into(),
            tcp_address: "lab.local:4434".into(),
            quic: vec!["lab.local:4433".into(), "[fd7a:115c:a1e0::1]:4433".into()],
            tcp: vec!["lab.local:4434".into(), "[fd7a:115c:a1e0::1]:4434".into()],
            core_id: "c0ffee".into(),
        };
        app.pair(info.clone(), false).unwrap();
        let file = app.hosts_file();
        let secrets = app.secrets();
        assert!(!file.contains(TOK), "no token in the hosts file: {file}");
        let mut again = AppCore::default();
        again.load(Some(&file), Some(&secrets));
        let host = &again.paired()[0];
        assert_eq!(host.address, info.address);
        assert_eq!(host.port, info.port);
        assert_eq!(host.cert_sha256, info.cert_sha256);
        assert_eq!(host.token, info.token);
        assert_eq!(host.name, info.name);
        assert_eq!(host.tcp_address, info.tcp_address);
        assert_eq!(host.quic_candidates, info.quic);
        assert_eq!(host.tcp_candidates, info.tcp);
        assert_eq!(host.core_id, info.core_id);
        assert!(!logged(&again, "damaged"), "{:?}", again.logs());
    }

    // A secret store that lost a host: the host is kept (its name and address
    // still show) and the log says it must be paired again.
    #[test]
    fn a_host_missing_from_the_secrets_is_kept_and_logged() {
        let file = r#"{"version":1,"next_id":2,"hosts":[{"id":"h1","name":"Lab","address":"lab.local","port":4433}]}"#;
        let mut app = AppCore::default();
        app.load(Some(file), Some("{}"));
        let hosts = app.paired();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "Lab");
        assert!(hosts[0].token.is_empty() && hosts[0].cert_sha256.is_empty());
        assert!(logged(&app, "host h1 has no stored credentials, pair it again"), "{:?}", app.logs());
        // The same when the secrets cannot be read at all.
        let mut broken = AppCore::default();
        broken.load(Some(file), Some("{not json"));
        assert_eq!(broken.paired().len(), 1);
        assert!(logged(&broken, "host h1 has no stored credentials, pair it again"), "{:?}", broken.logs());
        assert!(!logged(&broken, "shared-test-token"), "no token in a log line");
    }

    #[test]
    fn the_machines_screen_lists_adds_renames_and_removes_over_the_hosts_core() {
        let mut a = demo_app();
        // Nothing is asked until the screen is in use.
        let first = a.machines("demostudio");
        assert!(first.connected && !first.listed, "{first:?}");
        for ms in [9_000.0, 10_000.0, 15_000.0] {
            a.tick(ms);
        }
        let v = a.machines("demostudio");
        assert!(v.listed && v.error.is_empty(), "{v:?}");
        assert_eq!(v.rows.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["studio", "build-box"]);
        assert_eq!(v.rows[0].state, "connected");
        assert!(v.rows[1].detail.starts_with("Needs a login"));
        // An add answers later, says so in the note, and the list is asked again at once.
        a.machine_op("demostudio", MachineOp::Add { target: "me@vps.example.com".into(), via: false, name: String::new(), temporary: false }).unwrap();
        assert!(a.machines("demostudio").busy);
        a.tick(16_000.0);
        let v = a.machines("demostudio");
        assert_eq!(v.note, "Added me@vps.example.com.");
        a.tick(17_000.0);
        assert!(a.machines("demostudio").rows.iter().any(|m| m.name == "vps.example.com"));
        a.machine_op("demostudio", MachineOp::Rename { name: "vps.example.com".into(), new_name: "vps".into() }).unwrap();
        a.tick(18_000.0);
        a.tick(23_000.0);
        assert!(a.machines("demostudio").rows.iter().any(|m| m.name == "vps"));
        a.machine_op("demostudio", MachineOp::Remove { name: "vps".into() }).unwrap();
        a.tick(24_000.0);
        a.tick(29_000.0);
        let v = a.machines("demostudio");
        assert!(v.rows.iter().all(|m| m.name != "vps"), "{v:?}");
        // A failure is said with what to do, and a bad form never reaches the core.
        a.machine_op("demostudio", MachineOp::Remove { name: "nobody".into() }).unwrap();
        a.tick(30_000.0);
        assert!(a.machines("demostudio").note.starts_with("Could not remove nobody"));
        assert!(a.machine_op("demostudio", MachineOp::Add { target: " ".into(), via: false, name: String::new(), temporary: false }).is_err());
        // A host that is not connected has no list.
        assert!(!a.machines("nohost").connected);
        assert!(a.machine_op("nohost", MachineOp::Remove { name: "x".into() }).is_err());
    }

    #[test]
    fn a_core_that_offers_a_previous_state_gets_the_one_import_button() {
        assert_eq!(previous_path(r#"{"live":0,"previous_state":{"path":"/s/prev-core/default","terminals":2}}"#).as_deref(), Some("/s/prev-core/default"));
        assert_eq!(previous_path(r#"{"live":0}"#), None, "a core with nothing to offer (or 0.1.39)");
        assert_eq!(previous_path("not json"), None);
        let mut a = demo_app();
        a.tick(1_000.0);
        a.tick(2_000.0);
        // The demo core is asked once and offers nothing.
        assert!(a.previous.get("demostudio").is_some_and(|b| b.asked && b.status.is_none()));
        assert!(!a.previous_state("demostudio").offered);
        assert!(a.import_previous("demostudio").is_err(), "no button without an offer");
        // A core that offers one: the button shows, a press calls the core, and its answer is the note.
        a.previous.insert("demostudio".into(), PreviousBook { asked: true, status: Some(7), ..Default::default() });
        assert!(a.previous_answer("demostudio", 7, &Ok(r#"{"previous_state":{"path":"/s/prev-core/default"}}"#.into())));
        let v = a.previous_state("demostudio");
        assert!(v.offered && v.path == "/s/prev-core/default" && !v.busy, "{v:?}");
        a.import_previous("demostudio").unwrap();
        assert!(a.previous_state("demostudio").busy);
        a.tick(3_000.0);
        let v = a.previous_state("demostudio");
        assert!(!v.busy && v.note.starts_with("Could not import"), "the demo core has no import: {v:?}");
        let token = 99;
        a.previous.get_mut("demostudio").unwrap().importing = Some(token);
        assert!(a.previous_answer("demostudio", token, &Ok(r#"{"importing":true}"#.into())));
        let v = a.previous_state("demostudio");
        assert!(v.busy && v.note.starts_with("Importing"), "{v:?}");
        assert!(!a.previous_answer("demostudio", 12345, &Ok(String::new())), "another call's answer is not ours");
    }

    #[test]
    fn a_failed_import_is_shown_with_a_retry_not_taken_for_success() {
        assert_eq!(import_status(r#"{"live":0}"#), (false, String::new()));
        assert_eq!(import_status(r#"{"importing":{"from":"/s/p"}}"#), (true, String::new()));
        assert_eq!(
            import_status(r#"{"import_error":{"kind":"io","message":"/s/p/terminals.json: writable by others","hint":"","from":"/s/p"}}"#),
            (false, "/s/p/terminals.json: writable by others".to_string())
        );
        assert_eq!(import_status(r#"{"import_error":{"message":"no","hint":"look"}}"#).1, "no (look)");
        let mut a = demo_app();
        a.tick(1_000.0);
        a.previous.insert("demostudio".into(), PreviousBook { asked: true, status: Some(7), ..Default::default() });
        assert!(a.previous_answer("demostudio", 7, &Ok(r#"{"previous_state":{"path":"/s/p"}}"#.into())));
        // The press: the core starts the import and answers at once.
        a.previous.get_mut("demostudio").unwrap().importing = Some(8);
        assert!(a.previous_answer("demostudio", 8, &Ok(r#"{"importing":true,"from":"/s/p"}"#.into())));
        assert!(a.previous_state("demostudio").busy, "still importing until the core says otherwise");
        // The core stays up (nothing handed over): it is asked again a few seconds on.
        let asked = a.previous["demostudio"].asked_at;
        a.tick(asked + PREVIOUS_POLL_MS + 10.0);
        assert!(a.previous["demostudio"].asked_at > asked, "asked again while the import runs");
        // It says the import failed: shown, with the button to try again.
        a.previous.get_mut("demostudio").unwrap().status = Some(9);
        let failed = r#"{"previous_state":{"path":"/s/p"},"import_error":{"message":"/s/p/terminals.json: writable by others","hint":""}}"#;
        assert!(a.previous_answer("demostudio", 9, &Ok(failed.into())));
        let v = a.previous_state("demostudio");
        assert!(!v.busy && v.offered, "{v:?}");
        assert_eq!(v.error, "/s/p/terminals.json: writable by others");
        assert!(v.note.starts_with("Could not import"), "{v:?}");
        // While it still runs, a status without a failure keeps it busy.
        a.previous.get_mut("demostudio").unwrap().started_at = 5.0;
        a.previous.get_mut("demostudio").unwrap().status = Some(10);
        assert!(a.previous_answer("demostudio", 10, &Ok(r#"{"previous_state":{"path":"/s/p"},"importing":{"from":"/s/p"}}"#.into())));
        assert!(a.previous_state("demostudio").busy);
    }

    #[test]
    fn server_status_surfaces_codex_hook_trust_notice() {
        let mut a = demo_app();
        a.previous.entry("demostudio".into()).or_default().status = Some(11);
        let resp = r#"{"resume_hooks":{"auto_enabled":true,"codex_trust_needed":true,"codex_trust_message":"Codex resume hook is installed. Open Codex and run /hooks to trust it."}}"#;
        assert!(a.previous_answer("demostudio", 11, &Ok(resp.into())));
        let v = a.previous_state("demostudio");
        assert!(v.codex_trust_needed);
        assert!(v.codex_trust_message.contains("/hooks"));

        a.previous.entry("demostudio".into()).or_default().status = Some(12);
        let trusted = r#"{"resume_hooks":{"auto_enabled":true,"codex_trust_needed":false,"codex_trust_message":""}}"#;
        assert!(a.previous_answer("demostudio", 12, &Ok(trusted.into())));
        let v = a.previous_state("demostudio");
        assert!(!v.codex_trust_needed);
        assert!(v.codex_trust_message.is_empty());
    }

    #[test]
    fn the_tab_walk_skips_the_tabs_put_away_and_a_blocked_one_comes_back() {
        // Ticked past the demo Codex terminal's first prompt: it is running, so
        // its tab can be settled (a blocked one never is).
        let mut a = demo_app();
        a.tick(30_000.0);
        let spaces = a.spaces("demostudio");
        let first = &spaces[0];
        assert!(first.tabs.len() > 2, "{first:?}");
        let second = first.tabs[1].id.clone();
        let second_key = first.tabs[1].key.clone();
        a.set_settled(std::slice::from_ref(&second));
        // Out of the Tab Next/Previous walk of the others: the first tab's next
        // is the third, the third's previous is the first, and the last tab's
        // next wraps to the first.
        let v = a.terminal(&first.tabs[0].key);
        assert_eq!(v.tab_next, first.tabs[2].key);
        assert_eq!(a.terminal(&first.tabs[2].key).tab_prev, first.tabs[0].key);
        assert_eq!(a.terminal(&first.tabs.last().unwrap().key).tab_next, first.tabs[0].key);
        // The tab itself says so, and so do the overview's card for it.
        let tabs = a.spaces("demostudio")[0].tabs.clone();
        assert!(tabs[1].settled && !tabs[1].blocked, "{:?}", tabs[1]);
        let settled: Vec<usize> = tabs.iter().enumerate().filter(|(_, t)| t.settled).map(|(i, _)| i).collect();
        assert_eq!(settled, vec![1], "{tabs:?}");
        assert!(a.tab_picture(&second_key).unwrap().settled);
        let ov = a.overview("demostudio", &second_key, 3);
        assert!(ov.spaces[0].tabs[1].settled && !ov.spaces[0].tabs[0].settled);
        // Shown anyway, it still has its neighbours around it.
        let v = a.terminal(&second_key);
        assert_eq!((v.tab_prev.as_str(), v.tab_next.as_str()), (first.tabs[0].key.as_str(), first.tabs[2].key.as_str()));
        // An agent that needs the person brings the tab back: the Codex terminal
        // of the second tab asks again, and the tab is settled no more, blocked.
        a.tick(50_000.0);
        let tabs = a.spaces("demostudio")[0].tabs.clone();
        assert!(tabs[1].blocked && !tabs[1].settled, "{:?}", tabs[1]);
        assert_eq!(a.terminal(&first.tabs[0].key).tab_next, second_key, "blocked: back in the walk");
        // Clearing the set puts every tab back.
        a.set_settled(&[]);
        let tabs = a.spaces("demostudio")[0].tabs.clone();
        assert!(tabs.iter().all(|t| !t.settled), "{tabs:?}");
        assert_eq!(a.terminal(&first.tabs[0].key).tab_next, first.tabs[1].key);
    }

    #[test]
    fn a_blocked_terminal_counts_for_the_badge_and_an_alert_says_which_sound() {
        let mut a = demo_app();
        let before = a.home(&HomeQuery::default()).attention;
        assert_eq!(before, a.attention());
        let key = a.all_configs().iter().find_map(|h| a.backend().workspaces(&h.id).into_iter().flat_map(|w| w.terminals).next().map(|t| TerminalKey::new(h.id.clone(), t.id)));
        let key = key.expect("the demo has a terminal");
        a.raise(&key, Status::Blocked);
        assert_eq!(a.alert.as_ref().map(|x| x.kind.as_str()), Some("waiting"));
        a.raise(&key, Status::Done);
        assert_eq!(a.alert.as_ref().map(|x| x.kind.as_str()), Some("done"));
    }

    // The phone's Home draws its attention row and its Agents list from these rows alone (app.contract
    // `waitingRows`, `agentRows`): the sessions it says wait are the badge's, each says what it waits for and
    // the prompt itself, and a working agent says what it is doing.
    #[test]
    fn the_rows_the_phone_lists_as_waiting_are_the_badges_and_say_what_they_wait_for() {
        let a = demo_app();
        let home = a.home(&HomeQuery::default());
        let rows: Vec<&SessionRow> = home.hosts.iter().flat_map(|h| h.workspaces.iter()).flat_map(|w| w.rows.iter()).collect();
        let waiting: Vec<&&SessionRow> = rows.iter().filter(|r| r.status == Status::Blocked).collect();
        assert!(!waiting.is_empty(), "the demo has a session waiting");
        assert_eq!(waiting.len(), home.attention, "the phone's waiting count is the badge's");
        for r in &waiting {
            assert!(!r.blocked_label.is_empty(), "{r:?}");
            assert!(!r.status_detail.is_empty(), "{r:?}");
        }
        let working: Vec<&&SessionRow> = rows.iter().filter(|r| r.agent && r.status == Status::Running).collect();
        assert!(!working.is_empty(), "the demo has an agent at work");
        assert!(working.iter().all(|r| !r.status_detail.is_empty()), "{working:?}");
        // Nothing else carries a waiting label.
        assert!(rows.iter().filter(|r| r.status != Status::Blocked).all(|r| r.blocked_label.is_empty()));
    }

    #[test]
    fn agent_tabs_use_sidebar_status_or_title_while_shell_tabs_keep_cwd() {
        let base = |agent: bool, name: &str, cwd: &str, title: &str, detail: &str, label: &str| TabView {
            id: "tab-1".into(),
            label: label.into(),
            name: name.into(),
            key: "h~1".into(),
            terminals: vec!["h~1".into()],
            loose: false,
            pos: 1,
            can_left: false,
            can_right: false,
            settled: false,
            blocked: false,
            status: Status::Idle,
            cwd: cwd.into(),
            title: title.into(),
            detail: detail.into(),
            app: AppKind::Generic,
            program: crate::programs::Program::default(),
            agent,
        };
        // Agent tab with live sidebar status uses status instead of cwd.
        let agent_status = base(true, "", "~/code/storefront", "Claude Code", "Adding Apple Pay to checkout", "Tab 1");
        assert_eq!(agent_status.tab_text(), "Adding Apple Pay to checkout");
        // Agent tab with no status falls back to sidebar title (not raw cwd).
        let agent_no_status = base(true, "", "~/code/storefront", "Claude Code", "", "Tab 1");
        assert_eq!(agent_no_status.tab_text(), "Claude Code");
        // Explicit user-given tab name always wins.
        let agent_named = base(true, "Checkout", "~/code/storefront", "Claude Code", "Adding Apple Pay to checkout", "Tab 1");
        assert_eq!(agent_named.tab_text(), "Checkout");
        // Plain non-agent shell tab keeps showing current path unchanged.
        let shell_tab = base(false, "", "~/code/storefront", "zsh", "Running tests", "Tab 2");
        assert_eq!(shell_tab.tab_text(), "~/code/storefront");
        // Shell tab without cwd falls back to title then label.
        let shell_no_cwd = base(false, "", "", "zsh", "", "Tab 2");
        assert_eq!(shell_no_cwd.tab_text(), "zsh");
    }

    #[test]
    fn home_keeps_hosts_in_added_order_without_hoisting_active_host() {
        let mut a = AppCore::new(Box::new(MockBackend::new()));
        let pin = "a".repeat(64);
        let mk = |name: &str, addr: &str| PairingInfo {
            name: name.into(),
            address: addr.into(),
            port: 4433,
            cert_sha256: pin.clone(),
            token: "secret-token-0123456789".into(),
            ..Default::default()
        };
        let PairOutcome::Added(h1) = a.pair(mk("Workstation", "100.64.0.1"), false).unwrap() else { panic!("h1") };
        let PairOutcome::Added(h2) = a.pair(mk("Laptop", "100.64.0.2"), false).unwrap() else { panic!("h2") };
        let PairOutcome::Added(h3) = a.pair(mk("Kids Laptop", "100.64.0.3"), false).unwrap() else { panic!("h3") };

        // Even when the newly paired third host is active, hosts stay in added order.
        let view = a.home(&HomeQuery { active: h3.clone(), ..Default::default() });
        let ids: Vec<&str> = view.hosts.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec![h1.as_str(), h2.as_str(), h3.as_str()]);
        assert_eq!(view.active_host, h3);
        assert!(view.hosts[2].active && !view.hosts[0].active);

        // Explicit host reordering moves the host to the new position and keeps it there.
        a.move_host(&h3, -2).unwrap();
        let reordered = a.home(&HomeQuery { active: h2.clone(), ..Default::default() });
        let ids: Vec<&str> = reordered.hosts.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec![h3.as_str(), h1.as_str(), h2.as_str()]);
    }

    #[test]
    fn new_space_appends_at_bottom_and_space_move_reorders() {
        let mut a = demo_app();
        let before: Vec<String> = a
            .home(&HomeQuery { host: "demostudio".into(), ..Default::default() })
            .hosts[0]
            .workspaces
            .iter()
            .map(|w| w.space.clone())
            .filter(|s| !s.is_empty())
            .collect();
        assert!(before.len() >= 2);

        a.workspace_op("space.new", "demostudio", "", "", "Kids Laptop").unwrap();
        a.tick(2000.0);
        let after: Vec<String> = a
            .home(&HomeQuery { host: "demostudio".into(), ..Default::default() })
            .hosts[0]
            .workspaces
            .iter()
            .map(|w| w.space.clone())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(&after[..before.len()], &before[..], "existing spaces must keep their positions");
        assert_eq!(after.len(), before.len() + 1);

        let moved = after.last().unwrap().clone();
        a.workspace_op("space.move", "demostudio", &moved, "", "1").unwrap();
        a.tick(2500.0);
        let reordered: Vec<String> = a
            .home(&HomeQuery { host: "demostudio".into(), ..Default::default() })
            .hosts[0]
            .workspaces
            .iter()
            .map(|w| w.space.clone())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(reordered[0], moved);
    }

    #[test]
    fn tick_resume_gap_wakes_reconnecting_hosts() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct ReconnectProbe {
            state: ConnectionState,
            connect_calls: Rc<RefCell<u32>>,
            transition_on_poll: bool,
        }
        impl Backend for ReconnectProbe {
            fn connect(&mut self, _host: &HostConfig, _now_ms: f64) {
                *self.connect_calls.borrow_mut() += 1;
            }
            fn disconnect(&mut self, _host: &str) {}
            fn forget(&mut self, _host: &str) {}
            fn state(&self, _host: &str) -> ConnectionState {
                self.state.clone()
            }
            fn workspaces(&self, _host: &str) -> Vec<Workspace> {
                Vec::new()
            }
            fn server_info(&self, _host: &str) -> Option<crate::backend::ServerInfo> {
                None
            }
            fn diagnostics(&self, _host: &str) -> crate::backend::Diagnostics {
                crate::backend::Diagnostics::default()
            }
            fn attach(
                &mut self,
                _key: &TerminalKey,
                _cols: u16,
                _rows: u16,
            ) -> Result<crate::backend::Attached, BackendError> {
                Err(BackendError::Unsupported("probe".into()))
            }
            fn detach(&mut self, _key: &TerminalKey) {}
            fn send_input(&mut self, _key: &TerminalKey, _bytes: &[u8], _now_ms: f64) -> Result<u64, BackendError> {
                Ok(0)
            }
            fn resize(&mut self, _key: &TerminalKey, _cols: u16, _rows: u16) -> Result<(), BackendError> {
                Ok(())
            }
            fn create_terminal(&mut self, _host: &str, _workspace: &str, _now_ms: f64) -> Result<(), BackendError> {
                Ok(())
            }
            fn close_terminal(&mut self, _key: &TerminalKey) -> Result<(), BackendError> {
                Ok(())
            }
            fn rename_terminal(&mut self, _key: &TerminalKey, _title: &str) -> Result<(), BackendError> {
                Ok(())
            }
            fn screen(&self, _key: &TerminalKey) -> Option<Screen> {
                None
            }
            fn poll(&mut self, _now_ms: f64) -> Vec<BackendEvent> {
                if self.transition_on_poll {
                    self.transition_on_poll = false;
                    self.state = ConnectionState::Reconnecting {
                        attempt: 7,
                        reason: "no address answered within 11 s".into(),
                    };
                }
                Vec::new()
            }
            fn kind(&self) -> &'static str {
                "probe"
            }
        }

        let make_cfg = || HostConfig {
            id: "fw".into(),
            name: "fw".into(),
            address: "100.64.0.7".into(),
            port: 4433,
            cert_sha256: "ab".repeat(32),
            token: "tok".into(),
            ..HostConfig::default()
        };

        let calls = Rc::new(RefCell::new(0u32));
        let backend = ReconnectProbe {
            state: ConnectionState::Reconnecting {
                attempt: 7,
                reason: "no address answered within 11 s".into(),
            },
            connect_calls: calls.clone(),
            transition_on_poll: false,
        };
        let mut app = AppCore::new(Box::new(backend));
        app.hosts.push(make_cfg());
        app.dialled.insert("fw".into());

        // Normal 1 s foreground ticks do not interrupt backoff.
        app.tick(1_000.0);
        app.tick(2_000.0);
        assert_eq!(*calls.borrow(), 0);

        // A >= 10 s gap (returning from Android background/Doze) wakes the host immediately.
        app.tick(25_000.0);
        assert_eq!(*calls.borrow(), 1);

        // `wake_reconnecting()` polls first so a state transition that arrived while
        // suspended is observed and woken immediately.
        let calls2 = Rc::new(RefCell::new(0u32));
        let backend2 = ReconnectProbe {
            state: ConnectionState::Connected { transport: Transport::Quic },
            connect_calls: calls2.clone(),
            transition_on_poll: true,
        };
        let mut app2 = AppCore::new(Box::new(backend2));
        app2.hosts.push(make_cfg());
        app2.dialled.insert("fw".into());
        app2.wake_reconnecting();
        assert_eq!(*calls2.borrow(), 1);
    }

    #[test]
    fn kept_terminal_without_saved_resume_does_not_render_no_saved_resume_in_ui_row() {
        let a = demo_app();
        let h = a.all_configs().into_iter().next().expect("demo host");
        let t = crate::model::Terminal {
            id: "kept-1".into(),
            title: "Codex".into(),
            custom_title: String::new(),
            program: "codex".into(),
            agent: "codex".into(),
            argv: vec!["codex".into()],
            cwd: "/home/dev/code/storefront".into(),
            status: Status::Idle,
            status_message: String::new(),
            status_kind: String::new(),
            activity: crate::model::Activity::default(),
            turn: 0,
            reported: true,
            state_word: "idle".into(),
            last_activity_ms: 1_000.0,
            cols: 80,
            rows: 24,
            keep: true,
            has_resume: false,
        };
        assert!(t.no_saved_resume());
        let row = a.row(&h, "storefront", &t, 2_000.0);
        for field in [&row.title, &row.cwd, &row.detail, &row.status_detail, &row.blocked_label] {
            assert!(
                !field.to_ascii_lowercase().contains("no saved resume"),
                "unexpected 'No saved resume' label in UI row field: {field:?}"
            );
        }
    }
}
