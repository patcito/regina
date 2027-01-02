//! Regina's data source: what app.contract's sources answer, from regina-app's
//! AppCore (the hosts, the backend, the screens' models).
//!
//! - **Live sources** (`home`, `hosts`, `terminal`, `switcher`, `diagnostics`,
//!   `logs`) take the view's clock (`now`, epoch ms, ticked once a second) and
//!   advance the backend to it. At `now == 0`, the state before the first tick
//!   and the one the build bakes, they answer a "not ready" placeholder and
//!   touch no storage, so nothing machine-specific is baked into the plan.
//! - **`legacySettings`** is the one live source without a clock: the previous
//!   (desktop) app's settings, read on this computer once at launch. It is
//!   deferred at the bake (the build machine's own must never reach the plan),
//!   and a phone answers "nothing found".
//! - **One host store.** The host list (names, addresses, order) is a JSON
//!   file in app storage, `app:/data/hosts.json`; tokens and certificate pins
//!   are one secret (`secret.keep regina-hosts`: the iOS Keychain, an Android
//!   Keystore-wrapped file), never in app storage. Both load on the first live
//!   request; a change is written by the request that made it. A build before
//!   the integration also kept the transport's own `regina.hosts` secret: it is
//!   read once and folded into this store (`AppCore::import_legacy`), then
//!   dropped. The previous (desktop) app's `machines.json`, core and
//!   certificate are read once too, on desktop launches (`regina_app::legacy`).
//! - **The network** is `regina_client::port::Network` (`wire.rs`), one
//!   connection per paired host: the screens' `ClientPort`, and the canvas's
//!   links to one attached terminal each.
//! - **Demo Mode** is the view's persisted switch; every request carries it and
//!   the core hands the hosts to the mock or the real backend accordingly.
//! - **The terminal canvas** (`terminalFrame` and its mutations, terminal.rs):
//!   one regina-terminal session per open terminal, drawn by the GPU module.
//!   A paired host's terminal is attached through the network at the size the
//!   canvas reports, and its stream runs through the session; a Demo Mode
//!   terminal is mirrored from AppCore (`sync_terminal`), and any other key is
//!   the local preview.

/// The binding `build.rs` generates from the app's plan (`contract::module_rust`): the native modules
/// the Contract names, here `@exact/clipboard`, whose `read` only data code may call.
pub mod modules {
    #![allow(missing_docs, clippy::all, dead_code)]
    include!(concat!(env!("OUT_DIR"), "/modules.rs"));
}

use exact_data::storage;
use exact_runner::{Answer, DataError, DataSource, Native, Outcome, Store, Value};

use regina_app::core::{AppCore, HomeQuery, LegacyHost, OverviewTab, PairError, PairOutcome, WorkspaceSection};
use regina_app::pairing::{self, ManualForm, PairingInfo, PayloadParser};
use regina_app::real::RealBackend;
use regina_app::screen::{paint_line, Screen};
use regina_app::{keys, settings, themes, AppKind, Status};
use serde_json::json;

pub mod wire;
pub mod network;
mod appearance;
mod background;
mod ctl;
mod window;
mod desk;
mod tray;
mod setup;
mod opener;
mod files;
mod blocks;
mod links_log;

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use shapes::{
    AgentRow, TgChat, TgGeneral, TgHeld, TgKind, TgLink, AppColors, About, AppUpdate, PreviousState, Card, Check, Choice, ContractValue, CoreStatus, Machine, MachineList, Diag, Hit, Home, HostBlock, HostRow, LegacySettings, License, Line,
    CtlCmd, FloatWin, NetworkState, Overview, OvSpace, OvTab, OvTile, Pairing, PaneDivider, PaneFrame, PaneLayout, PanePlace, Reply, Row, Section, Span, Switcher, TabItem, GoSpace, Term, TermFrame, Theme,
    Worktree, WtRow,
};

/// Pairing codes (scanned, or a `regina://pair` link) read by regina-client's own
/// parser, `regina_client::pairing::parse`: regina-core's format and limits
/// exactly (`rgn pair`), the version, the pin, the addresses and the token checked.
pub struct WireParser;

impl PayloadParser for WireParser {
    fn parse(&self, payload: &str) -> Result<PairingInfo, String> {
        let p = payload.trim();
        // A deep link arrives as its path (`/pair?...`, Exact's url scheme rule).
        let uri = match p.strip_prefix("/pair") {
            Some(rest) => format!("{}{rest}", regina_client::pairing::SCHEME),
            None => p.to_string(),
        };
        let code = regina_client::pairing::parse(&uri).map_err(|e| {
            let m = e.message;
            if m.is_empty() { "This is not a Regina pairing code.".into() } else { format!("This pairing code is refused: {m}.") }
        })?;
        let host = regina_client::pairing::host(&code);
        let (address, port) = match pairing::split_host_port(&host.address)? {
            (a, Some(port)) => (a, port),
            _ => return Err("The pairing code's address has no port.".into()),
        };
        Ok(PairingInfo {
            name: if code.name.trim().is_empty() { address.clone() } else { code.name.clone() },
            address,
            port,
            cert_sha256: host.cert_pin,
            token: host.token,
            tcp_address: host.tcp_address.unwrap_or_default(),
            // Every candidate the code named, so the phone tries them all.
            quic: host.quic_candidates,
            tcp: host.tcp_candidates,
            core_id: host.core_id.unwrap_or_default(),
        })
    }
}

// A libghostty-vt grid as a terminal's styled runs (the placeholder canvas).

const HOSTS_FILE: &str = "app:/data/hosts.json";
const REPORT_FILE: &str = "app:/cache/regina-diagnostics.txt";
/// Where a file downloaded for the share sheet is written (the share sheet takes an `app:/` path).
const DL_DIR: &str = "app:/cache/dl";
const SECRET: &str = "regina-hosts";
/// The store a build before the integration kept (the transport's own): read
/// once, folded into [`SECRET`] and the hosts file, then forgotten.
const LEGACY_SECRET: &str = "regina.hosts";
/// The previous (desktop) app's settings, read on the device once (the bake
/// must not put the build machine's in the plan).
const LEGACY_SETTINGS_SOURCE: &str = "legacySettings";
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (phase 2)");

/// The app's data source.
pub struct Regina {
    core: AppCore,
    /// The waker regina-client's network uses to ask the view again.
    native: Native,
    /// The network: one connection per paired host, and the canvas's links.
    wire: wire::Wire,
    /// Embedded Headscale + System Tailscale runtime controller and `MeshDialer`.
    network: network::NetworkController,
    /// The legacy store was looked for (once, with the hosts file).
    migrated: bool,
    /// The legacy secret is to be forgotten once the new one is written.
    legacy_forget: bool,
    /// Replies held while the hosts file their request changed is written,
    /// by the request they answer (two writes may be out at once).
    pending: Vec<(String, Value)>,
    /// This computer's core answered at the last look (so it was offered as a host once).
    local_seen: bool,
    /// Files dropped on a terminal, their `doc:` handles being turned into paths one at a time.
    drop_job: Option<DropJob>,
    /// Files a phone's picker chose, read from the app's temporary folder one at a time and sent to the terminal's machine.
    upload_job: Option<UploadJob>,
    /// A clipboard being pasted, until the clipboard's answer: the terminal it goes to, and whether its text
    /// comes first (Paste: text, else its image) or its image (Paste Image: the image, else its text).
    clip_job: Option<(String, bool)>,
    /// Files downloaded into memory for the share sheet, waiting to be written under `app:/cache/dl`.
    dl_ready: Vec<(String, Vec<u8>)>,
    /// File links (docs/file-links.md): the view's clock at its last tick, and a Ctrl+click or mobile
    /// tap on a path the core had not answered for yet (its terminal, the path, deadline, whether to
    /// open in the in-app file browser): it opens when the answer comes.
    links_now: f64,
    pending_open: Option<(String, String, std::time::Instant, bool)>,
    /// A secondary click on a path the core had not answered for yet (its terminal, the cell, the path,
    /// deadline): the menu's link is worked out again when the answer comes.
    pending_context: Option<(String, u16, u16, String, std::time::Instant)>,
    /// The file being written for the share sheet (a piece at a time).
    dl_out: Option<DlOut>,
    /// Names of downloads the file browser's Open asked for (docs/file-manager.md): handed to the system's opener.
    /// When `warm_terminals()` last ran, so repeated `live()` queries don't re-scan candidates on every tick/event.
    last_warm: Option<std::time::Instant>,
    dl_open: Vec<String>,
    /// Names of video downloads requested by the embedded media viewer: played inline from `app:/cache/dl/<name>`.
    dl_video: Vec<String>,
    /// The last file written under `app:/cache/dl` (removed when the next one is written).
    dl_last: Option<String>,
    /// The last pairing asked for and its answer (see [`RecentPair`]).
    recent_pair: Option<RecentPair>,
    /// The file browser's last answers, given again while nothing they show changed (docs/file-manager.md).
    files_memo: files::Memo,
    /// Last seen `(mtime, len)` of `regina-core`'s unified `machines.json` store on desktop.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    core_hosts_stamp: Option<(std::time::SystemTime, u64)>,
}

/// How long the same pairing asked for again is answered from [`RecentPair`].
const PAIR_REPEAT: std::time::Duration = std::time::Duration::from_secs(3);

/// The last pairing and its answer: the very same pairing asked for again
/// within [`PAIR_REPEAT`] gets that answer and is not run again (a loop that
/// re-sends one code must not hang up the dial each pairing starts).
/// Removing a host forgets it, so a host removed and paired again pairs.
struct RecentPair {
    key: String,
    at: std::time::Instant,
    answer: Value,
}

impl RecentPair {
    /// The answer to give again, when `key` is this pairing asked for again in time.
    fn repeat(&self, key: &str, now: std::time::Instant) -> Option<Value> {
        (self.key == key && now.saturating_duration_since(self.at) < PAIR_REPEAT).then(|| self.answer.clone())
    }
}

/// A pairing request's identity: its source and every argument (the code or
/// the form, `replace`, Demo Mode), so a Replace after a refusal is a new one.
fn pair_key(source: &str, args: &[Value]) -> String {
    let mut key = source.to_string();
    for a in args {
        key.push('\u{1f}');
        match (a.as_str(), a.as_bool()) {
            (Some(s), _) => key.push_str(s),
            (None, Some(b)) => key.push_str(if b { "true" } else { "false" }),
            _ => {}
        }
    }
    key
}

/// A downloaded file on its way to `app:/cache/dl/<name>`.
struct DlOut {
    name: String,
    bytes: Vec<u8>,
    sent: usize,
    /// The first request makes the folder; its answer is not looked at.
    made: bool,
    /// The first piece (or an empty file) is written, so the next ones are appended.
    started: bool,
    /// The file written before it, removed first: the cache holds one download at a time.
    stale: Option<String>,
    /// The file browser's Open asked for it: the system opens it rather than the share sheet.
    open: bool,
    /// The embedded media viewer asked for it: plays inline in `<video>` from `app:/cache/dl/<name>`.
    video: bool,
}

/// Bytes written to a file for the share sheet in one storage request (a JSON array of numbers).
const DL_PIECE: usize = 192 << 10;

/// Files a picker chose, waiting to be read: their names and the `app:/tmp/picked` copies.
struct UploadJob {
    key: String,
    todo: Vec<(String, String)>,
}

/// A drop waiting for its files' paths.
struct DropJob {
    key: String,
    todo: Vec<String>,
    paths: Vec<String>,
}

/// What Exact.s Linux window needs in its environment, set before the host reads it, for a run that did not
/// come through the `regina` launcher (which sets the same). Pure so a test can check it: given how the
/// environment answers, the variables to set.
///
/// - `EXACT_GPU_RENDER=1`: Exact's Windows window turns the GPU canvases on itself, its Linux window does
///   not, and without it no terminal canvas is ever made (the area stays blank: no size is reported, so
///   nothing attaches). Not under an Exact agent (`EXACT_AGENT`), which draws the text rows instead.
/// - `EXACT_ASSETS=<the host's folder>`: where the files the app names by path (the logo) are read from, when
///   an `assets/` folder is beside the host; Exact looks in the current directory otherwise.
#[cfg(target_os = "linux")]
fn window_env(has: &dyn Fn(&str) -> bool, exe_dir: Option<&std::path::Path>) -> Vec<(&'static str, String)> {
    let mut set = Vec::new();
    if !has("EXACT_GPU_RENDER") && !has("EXACT_AGENT") {
        set.push(("EXACT_GPU_RENDER", "1".to_string()));
    }
    if let Some(dir) = exe_dir.filter(|d| !has("EXACT_ASSETS") && d.join("assets").is_dir()) {
        set.push(("EXACT_ASSETS", dir.display().to_string()));
    }
    set
}

#[cfg(target_os = "linux")]
fn set_window_env() {
    let exe = std::env::current_exe().ok();
    for (k, v) in window_env(&|k| std::env::var_os(k).is_some(), exe.as_deref().and_then(std::path::Path::parent)) {
        std::env::set_var(k, v);
    }
}

#[cfg(not(target_os = "linux"))]
fn set_window_env() {}

impl Default for Regina {
    fn default() -> Self {
        set_window_env();
        // The app's lines join the client's in the device log (logcat, tag `regina`).
        regina_app::diag::set_sink(regina_client::logcat::info);
        regina_client::logcat::info(&format!(
            "regina start: version {}, git {}",
            option_env!("REGINA_APP_VERSION").unwrap_or("unknown"),
            option_env!("REGINA_GIT_SHA").unwrap_or("unknown"),
        ));
        let native = Native::default();
        let network = network::NetworkController::new(native.clone());
        let wire = wire::Wire::with_mesh(native.clone(), network.dialer());
        // The terminals' streams are applied off this thread (terminal::sync): each applied unit asks the
        // view for the frame again.
        let screen = native.clone();
        terminal::sync::set_announce(move || screen.changed(wire::TOPIC_SCREEN));
        let real: Box<dyn regina_app::Backend> = Box::new(RealBackend::new(wire.clone()));
        Regina {
            core: AppCore::new(real),
            native,
            wire,
            network,
            migrated: false,
            legacy_forget: false,
            pending: Vec::new(),
            local_seen: false,
            drop_job: None,
            upload_job: None,
            clip_job: None,
            dl_ready: Vec::new(),
            dl_out: None,
            dl_open: Vec::new(),
            dl_video: Vec::new(),
            dl_last: None,
            recent_pair: None,
            links_now: 0.0,
            pending_open: None,
            pending_context: None,
            files_memo: Default::default(),
            last_warm: None,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            core_hosts_stamp: None,
        }
    }
}

// ---- arguments --------------------------------------------------------------

fn text(args: &[Value], i: usize) -> String {
    args.get(i).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn number(args: &[Value], i: usize) -> f64 {
    args.get(i).and_then(Value::as_number).filter(|n| n.is_finite()).unwrap_or(0.0)
}

fn flag(args: &[Value], i: usize) -> bool {
    args.get(i).and_then(Value::as_bool).unwrap_or(false)
}

fn texts(args: &[Value], i: usize) -> Vec<String> {
    args.get(i).and_then(Vec::<String>::from_value).unwrap_or_default()
}

// ---- conversions --------------------------------------------------------------

/// A session's icon: an app.forma glyph (`symbol:icon.app-<id>`), or Claude Code's one logo, the
/// program picture (`assets/icons/programs/claude.svg`); `SessionIcon` draws either.
fn app_icon(app: AppKind) -> String {
    app.icon()
}

/// The six strong hues the old desktop app drew its space avatars in, one per space.
const SPACE_TINTS: [&str; 6] = ["#22a99a", "#e3814f", "#5b8def", "#8b7cf6", "#3fae6a", "#d9649a"];

/// A space's avatar colour: stable for its key (FNV-1a over its bytes), so it keeps its colour across runs.
fn space_tint(key: &str) -> &'static str {
    let mut h: u32 = 0x811c_9dc5;
    for b in key.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    SPACE_TINTS[(h as usize) % SPACE_TINTS.len()]
}

/// The avatar's letter: the name's first character upper-cased, or a leading emoji whole.
fn space_letter(name: &str) -> String {
    let mut chars = name.trim().chars();
    let Some(first) = chars.next() else { return "?".into() };
    if (first as u32) >= 0x1F000 || ('\u{2600}'..='\u{27BF}').contains(&first) {
        let mut out = first.to_string();
        if let Some(next) = chars.next().filter(|c| *c == '\u{FE0F}') {
            out.push(next);
        }
        return out;
    }
    first.to_uppercase().collect()
}

/// The grey text after a space's name: the machine it runs on, then the folder its first terminal is in
/// when that says more than the name does.
fn space_note(name: &str, machine: &str, cwd: &str) -> String {
    let folder = cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let folder = if folder.is_empty() || folder == "~" || folder.eq_ignore_ascii_case(name.trim()) { "" } else { folder };
    [machine, folder].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} ")
}

fn empty_worktree() -> Worktree {
    Worktree {
        seq: 0.0,
        mode: String::new(),
        title: String::new(),
        detail: String::new(),
        loading: false,
        busy: false,
        ready: false,
        error: String::new(),
        first: String::new(),
        rows: vec![],
        count: String::new(),
        finished: false,
        open_key: String::new(),
    }
}

/// settings.json's `worktrees.directory` (0.1.27's setting; "" when it is not set, or the file is off).
fn worktree_setting() -> String {
    if std::env::var("REGINA_SETTINGS_FILE").is_ok_and(|v| v == "off") {
        return String::new();
    }
    let path = regina_app::settings_file::app_dir().join("settings.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("worktrees")?.get("directory")?.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The spaces the desktop sidebar shows: those of every machine that is not folded (`host-<id>`).
fn git_visible(hosts: &[regina_app::core::HostBlock], collapsed: &[String]) -> Vec<(String, String)> {
    hosts
        .iter()
        .filter(|h| !collapsed.iter().any(|c| *c == format!("host-{}", h.id)))
        .flat_map(|h| h.workspaces.iter().filter(|w| !w.space.is_empty()).map(|w| (h.id.clone(), w.space.clone())))
        .collect()
}

/// The workspaces whose project icons the desktop sidebar reads: every space and folder group of every machine that is not folded.
fn icon_visible(hosts: &[regina_app::core::HostBlock], collapsed: &[String]) -> Vec<(String, String)> {
    hosts
        .iter()
        .filter(|h| !collapsed.iter().any(|c| *c == format!("host-{}", h.id)))
        .flat_map(|h| {
            h.workspaces.iter().filter_map(|w| {
                let id = w.key.split_once(regina_app::model::KEY_SEP).map(|(_, id)| id.to_string())?;
                Some((h.id.clone(), id))
            })
        })
        .collect()
}

/// A host's sections as the screens list them. On the desktop a worktree is drawn under its repo's
/// main checkout (0.1.27's sidebar), without moving anything in the document; the phone keeps the core's order.
fn sections(ws: Vec<WorkspaceSection>, desktop: bool) -> Vec<Section> {
    let order: Vec<(usize, &str)> = if desktop {
        regina_app::git::nest(&ws.iter().map(|w| (w.machine.clone(), w.git.clone())).collect::<Vec<_>>())
    } else {
        (0..ws.len()).map(|i| (i, "")).collect()
    };
    let mut slots: Vec<Option<WorkspaceSection>> = ws.into_iter().map(Some).collect();
    order.into_iter().filter_map(|(i, tree)| slots.get_mut(i)?.take().map(|w| section(w, tree))).collect()
}

fn section(w: WorkspaceSection, tree: &str) -> Section {
    let note = match &w.git {
        // In a repo: the machine, then what the name does not say of the repo and branch (0.1.27's tail).
        Some(g) => [w.machine.as_str(), &regina_app::git::tail(g, &w.name, !tree.is_empty())].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} "),
        None => space_note(&w.name, &w.machine, w.rows.first().map(|r| r.cwd.as_str()).unwrap_or("")),
    };
    Section {
        letter: space_letter(&w.name),
        tint: space_tint(&w.key).into(),
        icon: w.icon,
        note,
        ahead: w.git.as_ref().map_or(0.0, |g| f64::from(g.ahead)),
        behind: w.git.as_ref().map_or(0.0, |g| f64::from(g.behind)),
        tree: tree.to_string(),
        key: w.key,
        name: w.name,
        collapsed: w.collapsed,
        status: w.status.label().into(),
        status_symbol: format!("symbol:icon.status-{}", w.status.id()),
        count: w.count as f64,
        space: w.space,
        pos: w.pos as f64,
        can_up: w.can_up,
        can_down: w.can_down,
        machine: w.machine,
        rows: w
            .rows
            .into_iter()
            .map(|r| Row {
                key: r.key,
                title: r.title,
                cwd: r.cwd,
                detail: r.detail,
                status_detail: r.status_detail,
                blocked_label: r.blocked_label,
                app: r.app.id().into(),
                icon: app_icon(r.app),
                tile: r.app.tile().into(),
                status: r.status.id().into(),
                chip: chip(r.status),
                ago: r.ago,
                workspace: r.workspace,
                host_id: r.host_id,
                host_name: r.host_name,
                logo: r.program.icon,
                logo_tint: r.program.tint,
                agent: r.agent,
                project_icon: r.project_icon,
            })
            .collect(),
    }
}

fn chip(status: Status) -> String {
    match status {
        Status::Idle => String::new(),
        s => s.label().to_string(),
    }
}

fn lines(screen: &Screen, theme: &themes::TerminalTheme, last: usize) -> Vec<Line> {
    screen
        .tail(last)
        .iter()
        .enumerate()
        .map(|(row, l)| Line {
            row: row as f64,
            spans: paint_line(l, theme)
                .into_iter()
                .map(|p| Span { col: p.col as f64, text: p.text, fg: p.fg, bg: p.bg, bold: p.bold, underline: p.underline })
                .collect(),
        })
        .collect()
}

/// A paired host's terminal has no screen in the backend (the mock's do): the
/// rows the canvas session holds stand in for it, when it has any.
fn screen_or_session(key: &str, screen: Screen) -> Screen {
    if !screen.lines.is_empty() {
        return screen;
    }
    match terminal::screen_rows(key) {
        Some(rows) => Screen {
            cols: rows.iter().map(|r| r.chars().count()).max().unwrap_or(0) as u16,
            rows: rows.len() as u16,
            lines: rows.into_iter().map(|t| vec![regina_app::screen::Run::plain(t)]).collect(),
            cursor: None,
        },
        None => screen,
    }
}

/// One tab of the overview as the view draws it: its card and its panes' pictures.
fn ov_tab(t: OverviewTab, theme_of: &dyn Fn(&str) -> themes::TerminalTheme) -> OvTab {
    OvTab {
        id: t.id,
        key: t.key,
        label: t.label,
        active: t.active,
        settled: t.settled,
        left: t.left,
        right: t.right,
        up: t.up,
        down: t.down,
        tiles: t
            .tiles
            .into_iter()
            .map(|tile| {
                let key = tile.key;
                let theme = theme_of(&key);
                let theme = &theme;
                let screen = screen_or_session(&key, tile.screen);
                OvTile {
                    key,
                    x: tile.x,
                    y: tile.y,
                    w: tile.w,
                    h: tile.h,
                    background: theme.bg.clone(),
                    lines: lines(&screen, theme, 22),
                }
            })
            .collect(),
    }
}

/// A tab as the tab strip and the Go to... dialog draw it; `active` when it holds the terminal `open` (a key).
fn tab_item(t: regina_app::core::TabView, open: &str) -> TabItem {
    TabItem {
        active: !open.is_empty() && t.terminals.iter().any(|k| k == open),
        id: t.id,
        label: t.label,
        name: t.name,
        key: t.key,
        loose: t.loose,
        pos: t.pos as f64,
        can_left: t.can_left,
        can_right: t.can_right,
        settled: t.settled,
        blocked: t.blocked,
        status: t.status.id().into(),
        cwd: t.cwd,
        title: t.title,
        detail: t.detail,
        icon: app_icon(t.app),
        tile: t.app.tile().into(),
        // What it is called when it is not a plain shell (Claude Code, Antigravity, vim ...).
        program: if t.program.shell { String::new() } else { t.program.name.clone() },
        logo: t.program.icon,
        logo_tint: t.program.tint,
        agent: t.agent,
    }
}

/// Every host's spaces and their tabs for the desktop's Go to... dialog, the active host first.
fn goto_value(core: &AppCore, active: &str, open: &str) -> Vec<GoSpace> {
    core.goto_spaces(active)
        .into_iter()
        .map(|s| GoSpace {
            letter: space_letter(&s.name),
            tint: space_tint(&s.key).into(),
            key: s.key,
            name: s.name,
            host: s.host,
            host_name: s.host_name,
            tabs: s.tabs.into_iter().map(|t| tab_item(t, open)).collect(),
        })
        .collect()
}

/// The theme `key` is drawn in: its tab's, its space's or its host's (`scopes`, the view's `themeScopes`), else
/// the app's (`global`). See regina_app::theme_scope.
fn scoped_theme(core: &AppCore, key: &str, global: &str, scopes: &[String]) -> themes::TerminalTheme {
    if scopes.is_empty() || key.is_empty() {
        return themes::by_id(global);
    }
    themes::by_id(&regina_app::theme_scope::resolve(scopes, &core.theme_place(key), global, themes::exists))
}

/// [`scoped_theme`], and the canvas session of `key` told when it differs from the app's.
fn scoped_canvas_theme(core: &AppCore, key: &str, global: &themes::TerminalTheme, scopes: &[String]) -> themes::TerminalTheme {
    let theme = scoped_theme(core, key, global.id, scopes);
    terminal::set_key_theme(key, (theme.id != global.id).then_some(&theme));
    theme
}

/// The background image of the theme `id` among the view's `themeBgs` (`theme|path|opacity|fit|copy`): the
/// prepared copy the canvas draws (background.rs: the file again when it changed, else the copy made when it was
/// picked, which outlives a picker's temporary file; "" when none), its opacity and its fit.
fn theme_bg(id: &str, bgs: &[String]) -> (String, f64, String) {
    let prefix = format!("{id}|");
    let Some(e) = bgs.iter().rev().find_map(|e| e.strip_prefix(prefix.as_str())) else { return (String::new(), 0.0, String::new()) };
    let mut parts = e.split('|');
    let path = parts.next().unwrap_or_default();
    let opacity = parts.next().and_then(|o| o.parse::<f64>().ok()).unwrap_or(0.3).clamp(0.0, 1.0);
    let fit = match parts.next().unwrap_or_default() {
        f @ ("contain" | "stretch") => f.to_string(),
        _ => "cover".to_string(),
    };
    let copy = parts.next().unwrap_or_default();
    let dir = regina_app::settings_file::app_dir().join("backgrounds");
    match background::cached(path, &dir) {
        Some(p) => (p.to_string_lossy().into_owned(), opacity, fit),
        // Only a copy this app made (`backgrounds/<hex>.rgba`, not a path that merely starts there: `..` passed) is used as is.
        None if background::is_own_copy(std::path::Path::new(copy), &dir) && std::path::Path::new(copy).is_file() => (copy.to_string(), opacity, fit),
        None => (String::new(), 0.0, String::new()),
    }
}

/// An agent's name as Settings shows it.
fn agent_name(agent: &str) -> &str {
    match agent {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "opencode",
        "agy" => "Antigravity",
        "grok" => "Grok",
        other => other,
    }
}

/// What an agent does with the theme, in a few words (Settings > Themes > Agents).
fn agent_line(a: &regina_app::agent_theme::AgentState) -> String {
    let value = if a.value.is_empty() { String::new() } else { format!(" ({})", a.value) };
    match a.status.as_str() {
        "set" | "already" | "follows" if a.live => format!("Follows the theme{value}"),
        "set" | "already" | "follows" => format!("New sessions follow the theme{value}"),
        "kept" => format!("Left as you set it{value}"),
        "restored" | "unchanged" => format!("Its own setting{value}"),
        "error" => "Could not be changed".into(),
        other => other.into(),
    }
}

fn tg_link_empty(offered: bool) -> Value {
    TgLink {
        offered,
        linked: false,
        token: "none".into(),
        bot: String::new(),
        general_bot: String::new(),
        chat: String::new(),
        output: true,
        screen: true,
        input: false,
        confirm: true,
        hear_agents: false,
        allow: String::new(),
        unaddressed: "one".into(),
        muted: vec![],
        pending: vec![],
        chats: vec![],
        state: String::new(),
        note: String::new(),
        note_error: false,
        busy: false,
        live: false,
    }
    .to_value()
}

/// A tab's Telegram link for its dialog: the masked bot, never a token.
fn tg_link(core: &regina_app::core::AppCore, key: &regina_app::model::TerminalKey) -> Value {
    use regina_app::telegram::{bot_words, kind_words};
    if !core.telegram_offered(&key.host) {
        return tg_link_empty(false);
    }
    let st = core.telegram_status(&key.host).unwrap_or_default();
    let (note_error, note) = core.telegram_note(&key.encode());
    let busy = core.telegram_busy(&key.host, &key.encode());
    let general_bot = if st.general { bot_words(&st.general_bot, st.general_bot_id) } else { String::new() };
    let Some(l) = core.telegram_link(key) else {
        return TgLink {
            offered: true,
            linked: false,
            token: "none".into(),
            bot: String::new(),
            general_bot,
            chat: String::new(),
            output: true,
            screen: true,
            input: false,
            confirm: true,
            hear_agents: false,
            allow: String::new(),
            unaddressed: "one".into(),
            muted: vec![],
            pending: vec![],
            chats: st.chats_for(st.general_bot_id).into_iter().map(|c| TgChat { id: c.id.to_string(), title: c.title }).collect(),
            state: "Not linked".into(),
            note,
            note_error,
            busy,
            live: false,
        }
        .to_value();
    };
    TgLink {
        offered: true,
        linked: true,
        token: l.token.clone(),
        bot: bot_words(&l.bot, l.bot_id),
        general_bot,
        chat: l.chat.map(|c| c.to_string()).unwrap_or_default(),
        output: l.output,
        screen: l.screen,
        input: l.input,
        confirm: l.confirm,
        hear_agents: l.hear_agents,
        allow: l.allow.iter().map(i64::to_string).collect::<Vec<_>>().join(", "),
        unaddressed: l.unaddressed.clone(),
        muted: l.muted.iter().map(|k| TgKind { id: k.clone(), words: kind_words(k).into() }).collect(),
        pending: l.pending.iter().map(|h| TgHeld { user: h.user.to_string(), name: h.name.clone(), text: h.text.clone() }).collect(),
        chats: st.chats_for(l.bot_id).into_iter().map(|c| TgChat { id: c.id.to_string(), title: c.title }).collect(),
        state: l.state_words(),
        note,
        note_error,
        busy,
        live: l.live_input,
    }
    .to_value()
}

fn tg_general_empty(offered: bool) -> Value {
    TgGeneral { offered, enabled: true, input: true, redact_defaults: true, token: false, bot: String::new(), redact: String::new(), note: String::new(), note_error: false, busy: false }.to_value()
}

/// Settings > General > Telegram for one host's core.
fn tg_general(core: &regina_app::core::AppCore, host: &str) -> Value {
    if !core.telegram_offered(host) {
        return tg_general_empty(false);
    }
    let Some(st) = core.telegram_status(host) else { return tg_general_empty(true) };
    let (note_error, note) = core.telegram_note(host);
    TgGeneral {
        offered: true,
        enabled: st.enabled,
        input: st.input,
        redact_defaults: st.redact_defaults,
        token: st.general,
        bot: if st.general { regina_app::telegram::bot_words(&st.general_bot, st.general_bot_id) } else { String::new() },
        redact: st.redact.join("\n"),
        note,
        note_error,
        busy: core.telegram_busy(host, host),
    }
    .to_value()
}

/// `themeBackgroundPrune(themeBgs)`, sent each time the list changes: the copies the previous list drew and this one
/// does not are deleted from `backgrounds/` (background.rs `forget`). The first list seen (at launch) deletes nothing.
fn background_prune(bgs: &[String]) -> Value {
    static PREV: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);
    let dir = regina_app::settings_file::app_dir().join("backgrounds");
    let mut prev = PREV.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let gone = prev.as_deref().map_or(0, |old| background::forget(old, bgs, &dir));
    *prev = Some(bgs.to_vec());
    ok(gone.to_string())
}

/// `themeBackgroundCheck(path)`: whether the file can be a background image (read, checked and its copy
/// written now), and why not.
fn background_check(path: &str) -> Value {
    let dir = regina_app::settings_file::app_dir().join("backgrounds");
    match background::prepare(path, &dir) {
        Ok(p) => ok(p.to_string_lossy().into_owned()),
        Err(e) => refused(e),
    }
}

fn term_value(core: &AppCore, key: &str, theme: &themes::TerminalTheme) -> Term {
    let v = core.terminal(key);
    let key = key.to_string();
    let shown = v.screen.lines.len().min(200);
    let offset = v.screen.lines.len() - shown;
    let (cursor_col, cursor_row) = match v.screen.cursor {
        Some((c, r)) if (r as usize) >= offset => (c as f64, (r as usize - offset) as f64),
        _ => (-1.0, -1.0),
    };
    Term {
        key: v.key,
        exists: v.exists,
        title: v.title,
        cwd: v.cwd,
        workspace: v.workspace,
        host: v.host,
        host_name: v.host_name,
        icon: app_icon(v.app),
        tile: v.app.tile().into(),
        chip: chip(v.status),
        connected: v.connected,
        reconnecting: v.reconnecting,
        offline: v.offline,
        echo: v.echo_channel,
        background: theme.bg.clone(),
        foreground: theme.fg.clone(),
        cursor: theme.cursor.clone(),
        cursor_col,
        cursor_row,
        lines: lines(&v.screen, theme, shown),
        pending: v.pending,
        space: v.space,
        machine: v.machine,
        tabs: v.tabs.into_iter().map(|t| tab_item(t, &key)).collect(),
        tab_prev: v.tab_prev,
        tab_next: v.tab_next,
        space_prev: v.space_prev,
        space_next: v.space_next,
        theme: theme.id.into(),
        bg_image: String::new(),
        bg_opacity: 0.0,
        bg_fit: String::new(),
    }
}

/// A fraction of the area as a CSS percent (`33.33%`), never in exponent form.
fn percent(f: f64) -> String {
    let p = (f * 10000.0).round() / 100.0;
    format!("{p:.2}%")
}

/// The width of the strip a divider drag grabs, px.
const GRAB: f64 = 9.0;

fn empty_pane_layout() -> PaneLayout {
    PaneLayout { host: String::new(), space: String::new(), tab: String::new(), count: 0.0, zoomed: false, panes: vec![], dividers: vec![], floats: vec![], keys: vec![] }
}

/// The open terminal's tab as the view draws it: CSS places in percent of the area, and for each
/// divider a strip centred on the border.
fn pane_layout_value(core: &AppCore, key: &str) -> PaneLayout {
    let v = core.pane_layout(key);
    let place = |p: regina_app::core::PanePlace| PanePlace {
        key: p.key,
        pane: p.pane,
        left: percent(p.x),
        top: percent(p.y),
        width: percent(p.w),
        height: percent(p.h),
        name: p.name,
        label: p.label,
        icon: app_icon(p.app),
        tile: p.app.tile().into(),
    };
    let divide = |d: regina_app::core::PaneDivider| {
        let half = GRAB / 2.0;
        let (left, top, width, height) = if d.vertical {
            (format!("calc({} - {half}px)", percent(d.x)), percent(d.y), format!("{GRAB}px"), percent(d.h))
        } else {
            (percent(d.x), format!("calc({} - {half}px)", percent(d.y)), percent(d.w), format!("{GRAB}px"))
        };
        PaneDivider { id: d.id, container: d.container, index: d.index as f64, vertical: d.vertical, left, top, width, height, extent: d.extent }
    };
    PaneLayout {
        host: v.host,
        space: v.space,
        tab: v.tab,
        count: v.count as f64,
        zoomed: v.zoomed,
        panes: v.panes.into_iter().map(place).collect(),
        dividers: v.dividers.into_iter().map(divide).collect(),
        floats: v
            .floats
            .into_iter()
            .map(|f| FloatWin {
                key: f.panes.first().map(|p| p.key.clone()).unwrap_or_default(),
                id: f.id,
                left: percent(f.x),
                top: percent(f.y),
                width: percent(f.w),
                height: percent(f.h),
                x: f.x,
                y: f.y,
                w: f.w,
                h: f.h,
                minimized: f.minimized,
                hidden: f.hidden,
                title: f.title,
                panes: f.panes.into_iter().map(place).collect(),
                dividers: f.dividers.into_iter().map(divide).collect(),
            })
            .collect(),
        keys: v.keys,
    }
}

fn reply(ok: bool, error: impl Into<String>, code: &str, id: impl Into<String>) -> Value {
    Reply { ok, error: error.into(), code: code.into(), id: id.into() }.to_value()
}

fn ok(id: impl Into<String>) -> Value {
    reply(true, "", "", id)
}

fn refused(error: impl std::fmt::Display) -> Value {
    reply(false, error.to_string(), "refused", "")
}

fn network_state_value(v: network::NetworkView) -> Value {
    NetworkState {
        mode: v.mode,
        embedded_available: v.embedded_available,
        embedded_configured: v.embedded_configured,
        embedded_state: v.embedded_state,
        embedded_state_label: v.embedded_state_label,
        embedded_ipv4: v.embedded_ipv4,
        embedded_ipv6: v.embedded_ipv6,
        embedded_magic_dns: v.embedded_magic_dns,
        embedded_browse_url: v.embedded_browse_url,
        embedded_derp: v.embedded_derp,
        embedded_error: v.embedded_error,
        control_url: v.control_url,
        hostname: v.hostname,
        default_hostname: v.default_hostname,
        has_auth_key: v.has_auth_key,
        system_detected: v.system_detected,
        system_running: v.system_running,
        system_ipv4: v.system_ipv4,
        system_magic_dns: v.system_magic_dns,
        summary_label: v.summary_label,
        summary_short: v.summary_short,
        summary_tone: v.summary_tone,
        needs_setup: v.needs_setup,
        show_system_switch_hint: v.show_system_switch_hint,
        tailnet_unreachable: v.tailnet_unreachable,
        active_tailnet_ip: v.active_tailnet_ip,
    }
    .to_value()
}

/// The pure sources: no clock, no storage. The bake answers these too.
fn pure(source: &str, args: &[Value]) -> Option<Result<Value, DataError>> {
    Some(Ok(match source {
        "themes" => Value::list(
            themes::all()
                .into_iter()
                .map(|t| {
                    let mut swatches = vec![t.fg.clone()];
                    swatches.extend([1, 2, 3, 4, 5, 6].iter().map(|&i| t.palette[i].clone()));
                    Theme {
                        id: t.id.into(),
                        name: t.name.into(),
                        light: t.light,
                        background: t.bg.clone(),
                        foreground: t.fg.clone(),
                        swatches,
                    }
                    .to_value()
                })
                .collect(),
        ),
        // The app's own colours for a theme (regina-app chrome.rs): Settings > Themes' theme makes the whole app.
        "appColors" => {
            let c = regina_app::chrome::of(&themes::by_id(&text(args, 0)));
            AppColors {
                scheme: c.scheme.into(),
                bg: c.bg,
                raised: c.raised,
                fg: c.fg,
                muted: c.muted,
                faint: c.faint,
                border: c.border,
                fill: c.fill,
                selected: c.selected,
                accent: c.accent,
                on_accent: c.on_accent,
                danger: c.danger,
            }
            .to_value()
        }
        "themePreview" => {
            let theme = themes::by_id(&text(args, 0));
            let screen = themes::preview_screen();
            let (c, r) = screen.cursor.unwrap_or((0, 0));
            Term {
                key: "preview".into(),
                exists: true,
                title: theme.name.into(),
                cwd: String::new(),
                workspace: String::new(),
                host: String::new(),
                host_name: String::new(),
                icon: app_icon(AppKind::Shell),
                tile: AppKind::Shell.tile().into(),
                chip: String::new(),
                connected: true,
                reconnecting: false,
                offline: String::new(),
                echo: false,
                background: theme.bg.clone(),
                foreground: theme.fg.clone(),
                cursor: theme.cursor.clone(),
                cursor_col: c as f64,
                cursor_row: r as f64,
                lines: lines(&screen, &theme, screen.lines.len()),
                pending: String::new(),
                space: String::new(),
                machine: String::new(),
                tabs: vec![],
                tab_prev: String::new(),
                tab_next: String::new(),
                space_prev: String::new(),
                space_next: String::new(),
                theme: theme.id.into(),
                bg_image: String::new(),
                bg_opacity: 0.0,
                bg_fit: String::new(),
            }
            .to_value()
        }
        "settingsSearch" => Value::list(
            settings::search(&text(args, 0))
                .into_iter()
                .map(|s| {
                    Hit { id: s.id.into(), title: s.title.into(), page: s.page.into(), page_title: s.page_title.into() }
                        .to_value()
                })
                .collect(),
        ),
        "about" => About {
            version: VERSION.into(),
            engine: "libghostty-vt (ghostty)".into(),
            backend: "regina-client over QUIC, pinned TCP+TLS fallback".into(),
            licenses: [
                ("Regina", "Apache-2.0"),
                ("regina", "Apache-2.0"),
                ("ghostty (libghostty-vt)", "MIT"),
                ("Expo Exact", "MIT"),
                ("serde, serde_json", "MIT or Apache-2.0"),
                ("Solarized palette", "MIT"),
                ("Gruvbox palette", "MIT"),
                ("Nord palette", "MIT"),
                ("Dracula palette", "MIT"),
                ("Tokyo Night palette", "MIT"),
                ("One Light palette", "MIT"),
            ]
            .into_iter()
            .map(|(name, license)| License { name: name.into(), license: license.into() })
            .collect(),
        }
        .to_value(),
        "checkHeadscaleUrl" => Value::str(&network::check_control_url_inline(&text(args, 0))),
        "checkManual" => {
            let form = ManualForm {
                address: text(args, 0),
                port: text(args, 1),
                fingerprint: text(args, 2),
                token: text(args, 3),
                name: text(args, 4),
            };
            let c = pairing::validate(&form);
            Check {
                ok: c.result.is_some(),
                address: c.address,
                port: c.port,
                fingerprint: c.fingerprint,
                token: c.token,
                name: c.name,
            }
            .to_value()
        }
        "parsePairing" => {
            let payload = text(args, 0);
            match WireParser.parse(&payload) {
                Ok(p) => Pairing {
                    ok: true,
                    error: String::new(),
                    endpoint: regina_app::HostConfig { address: p.address.clone(), port: p.port, ..Default::default() }
                        .endpoint(),
                    address: p.address,
                    port: p.port as f64,
                    fingerprint: pairing::display_fingerprint(&p.cert_sha256),
                    name: p.name,
                }
                .to_value(),
                Err(e) => Pairing {
                    ok: false,
                    error: e,
                    address: String::new(),
                    port: 0.0,
                    endpoint: String::new(),
                    fingerprint: String::new(),
                    name: String::new(),
                }
                .to_value(),
            }
        }
        _ => return None,
    }))
}

/// A live source's "not ready yet" answer (the first frame, and the bake's).
fn placeholder(source: &str) -> Option<Value> {
    if let Some(v) = desk::placeholder(source).or_else(|| tray::placeholder(source)) {
        return Some(v);
    }
    Some(match source {
        "home" => Home {
            ready: false,
            hosts: vec![],
            banner_kind: String::new(),
            banner_text: String::new(),
            banner_host: String::new(),
            empty: String::new(),
            total: 0.0,
            shown: 0.0,
            active_host: String::new(),
            active_name: String::new(),
            alert_seq: 0.0,
            alert_tag: String::new(),
            alert_title: String::new(),
            alert_body: String::new(),
            alert_url: String::new(),
            alert_kind: String::new(),
            alert_agent: String::new(),
            alert_agent_label: String::new(),
            attention: 0.0,
            created: String::new(),
            note: String::new(),
            note_seq: 0.0,
        }
        .to_value(),
        "hosts" | "diagnostics" | "logs" | "downloadReady" => Value::list(vec![]),
        "networkStatus" => network_state_value(network::NetworkView::default()),
        "machines" => MachineList { connected: false, listed: false, error: String::new(), note: String::new(), busy: false, rows: vec![] }.to_value(),
        "previousState" => PreviousState { offered: false, path: String::new(), busy: false, note: String::new(), error: String::new(), codex_trust_needed: false, codex_trust_message: String::new() }.to_value(),
        "agentThemeRows" | "telegramLive" => Value::list(vec![]),
        "telegramLink" => tg_link_empty(false),
        "telegramGeneral" => tg_general_empty(false),
        "controlInbox" => Value::list(vec![]),
        "controlAck" => reply(true, String::new(), "", String::new()),
        "coreStatus" => CoreStatus {
            checked: false,
            found: false,
            bin: String::new(),
            version: String::new(),
            running: false,
            latest: String::new(),
            updatable: false,
            managed: false,
            hint: String::new(),
            busy: false,
            label: String::new(),
            error: String::new(),
            done: String::new(),
        }
        .to_value(),
        "appUpdate" => AppUpdate {
            available: false,
            current: String::new(),
            version: String::new(),
            url: String::new(),
            hint: String::new(),
            checking: false,
        }
        .to_value(),
        "terminal" => Term {
            key: String::new(),
            exists: true,
            title: "Terminal".into(),
            cwd: String::new(),
            workspace: String::new(),
            host: String::new(),
            host_name: String::new(),
            icon: app_icon(AppKind::Generic),
            tile: AppKind::Generic.tile().into(),
            chip: String::new(),
            connected: false,
            reconnecting: false,
            offline: String::new(),
            echo: false,
            background: themes::by_id(themes::DEFAULT).bg,
            foreground: themes::by_id(themes::DEFAULT).fg,
            cursor: themes::by_id(themes::DEFAULT).cursor,
            cursor_col: -1.0,
            cursor_row: -1.0,
            lines: vec![],
            pending: String::new(),
            space: String::new(),
            machine: String::new(),
            tabs: vec![],
            tab_prev: String::new(),
            tab_next: String::new(),
            space_prev: String::new(),
            space_next: String::new(),
            theme: themes::DEFAULT.into(),
            bg_image: String::new(),
            bg_opacity: 0.0,
            bg_fit: String::new(),
        }
        .to_value(),
        "switcher" => Switcher { host: String::new(), host_name: String::new(), hosts: vec![], cards: vec![] }.to_value(),
        "overview" => Overview { host: String::new(), host_name: String::new(), spaces: vec![] }.to_value(),
        "tabPicture" => OvTab {
            id: String::new(),
            key: String::new(),
            label: String::new(),
            active: false,
            settled: false,
            left: String::new(),
            right: String::new(),
            up: String::new(),
            down: String::new(),
            tiles: vec![],
        }
        .to_value(),
        "paneLayout" => empty_pane_layout().to_value(),
        "fileList" => files::empty_list("", ""),
        "fileView" => files::empty_view(),
        "blocksState" => blocks::empty_view(),
        "paneFrames" | "gotoList" => Value::list(vec![]),
        "worktreeView" => empty_worktree().to_value(),
        _ => return None,
    })
}

impl Regina {
    /// Answers a live source or a mutation once the hosts are loaded, then
    /// hands the attached terminals' streams to their sessions: a tick on any
    /// screen (home, the switcher) drains the network, and what it drained
    /// is drawn into the canvas's sessions at once, whether or not the
    /// terminal screen is open, so no output waits or is lost.
    fn live(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        self.network.ensure_booted(store);
        self.pump_network();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if matches!(source, "hosts" | "home" | "controlInbox") {
            self.poll_core_hosts();
        }
        let answer = self.live_source(store, source, args);
        self.pump_network();
        self.pump_terminals();
        self.warm_terminals();
        answer
    }

    fn pump_network(&mut self) {
        for line in self.network.drain_logs() {
            self.core.push_log(format!("tsnet: {line}"));
        }
        if self.network.take_became_running() {
            self.core.push_log("embedded Headscale connected: refreshing tailnet hosts");
            self.core.refresh();
            self.core.wake_reconnecting();
        }
    }

    fn reconnect_tailnet_hosts(&mut self) {
        let ids: Vec<String> = self
            .core
            .paired()
            .iter()
            .filter(|h| regina_app::network::host_uses_tailnet(h))
            .map(|h| h.id.clone())
            .collect();
        for id in ids {
            self.core.disconnect(&id);
            self.core.connect(&id);
        }
        self.core.refresh();
    }

    /// Answers a live source or a mutation once the hosts are loaded. `now`
    /// is the request's clock where it has one.
    fn live_source(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let core = &mut self.core;
        let value = match source {
            "home" => {
                core.set_demo(flag(args, 1));
                core.set_auto_reconnect(args.get(7).and_then(Value::as_bool).unwrap_or(true));
                // (…, notifyKinds, notifyOff `kind|agent|label`, the terminal in front of a focused window)
                if args.len() > 9 {
                    let off: Vec<String> = texts(args, 10).iter().map(|o| o.splitn(3, '|').take(2).collect::<Vec<_>>().join("|")).collect();
                    core.set_notify_prefs(&texts(args, 9), &off, &text(args, 11));
                }
                core.tick(number(args, 0));
                let q = HomeQuery {
                    query: text(args, 2),
                    statuses: texts(args, 3),
                    host: text(args, 4),
                    collapsed: texts(args, 5),
                    active: text(args, 6),
                };
                let v = core.home(&q);
                // The desktop sidebar reads the git of the spaces it shows (a folded machine's are not shown);
                // the phone's list shows none, and asks nothing.
                let desktop = flag(args, 8);
                core.set_git_visible(if desktop { git_visible(&v.hosts, &q.collapsed) } else { Vec::new() });
                core.set_icon_visible(if desktop { icon_visible(&v.hosts, &q.collapsed) } else { Vec::new() });
                let alert = v.alert.clone();
                Home {
                    ready: true,
                    hosts: v
                        .hosts
                        .into_iter()
                        .map(|h| HostBlock {
                            id: h.id,
                            name: h.name,
                            symbol: h.symbol,
                            state_kind: h.state_kind,
                            state_label: h.state_label,
                            active: h.active,
                            demo: h.demo,
                            sections: sections(h.workspaces, desktop),
                        })
                        .collect(),
                    banner_kind: v.banner_kind,
                    banner_text: v.banner_text,
                    banner_host: v.banner_host,
                    empty: v.empty,
                    total: v.total as f64,
                    shown: v.shown as f64,
                    active_host: v.active_host,
                    active_name: v.active_name,
                    alert_seq: v.alert_seq as f64,
                    alert_tag: alert.as_ref().map(|a| a.tag.clone()).unwrap_or_default(),
                    alert_title: alert.as_ref().map(|a| a.title.clone()).unwrap_or_default(),
                    alert_body: alert.as_ref().map(|a| a.body.clone()).unwrap_or_default(),
                    alert_url: alert.as_ref().map(|a| a.url.clone()).unwrap_or_default(),
                    alert_kind: alert.as_ref().map(|a| a.kind.clone()).unwrap_or_default(),
                    alert_agent: alert.as_ref().map(|a| a.agent.clone()).unwrap_or_default(),
                    alert_agent_label: alert.map(|a| a.agent_label).unwrap_or_default(),
                    attention: v.attention as f64,
                    note: v.note,
                    note_seq: v.note_seq as f64,
                    created: core.created().to_string(),
                }
                .to_value()
            }
            "machines" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let v = core.machines(&text(args, 0));
                MachineList {
                    connected: v.connected,
                    listed: v.listed,
                    error: v.error,
                    note: v.note,
                    busy: v.busy,
                    rows: v
                        .rows
                        .into_iter()
                        .map(|m| {
                            Machine {
                                warn: m.state != "connected" && m.state != "connecting",
                                name: m.name,
                                target: m.target,
                                state: m.state,
                                detail: m.detail,
                                version: m.version,
                                host: m.host,
                                via: m.via,
                                temporary: m.temporary,
                                stops_at_logout: m.stops_at_logout,
                            }
                        })
                        .collect(),
                }
                .to_value()
            }
            // A previous server's state the host's core offers (H9), and its one button.
            "previousState" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let v = core.previous_state(&text(args, 0));
                PreviousState { offered: v.offered, path: v.path, busy: v.busy, note: v.note, error: v.error, codex_trust_needed: v.codex_trust_needed, codex_trust_message: v.codex_trust_message }.to_value()
            }
            // Settings > Themes > Agents (docs/agent-theme.md): (on, themeNow, themeScopes). regina-app tells each
            // connected host's core the light or dark of that host's theme, or to put its agents back when off.
            // Settings > Terminal > File Manager Link (docs/file-links.md): (template, user, host, port).
            "fileLinkSet" => {
                terminal::set_file_link(regina_app::file_links::LinkSettings { template: text(args, 0), user: text(args, 1), host: text(args, 2), port: text(args, 3) });
                ok("")
            }
            "agentThemeSet" => {
                core.set_agent_theme(flag(args, 0), &text(args, 1), &texts(args, 2));
                ok("")
            }
            // What the active host's agents are set to after the app's last call: (host, now, demoMode).
            "agentThemeRows" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let rows: Vec<Value> = core
                    .agent_theme_agents(&text(args, 0))
                    .into_iter()
                    .filter(|a| a.status != "absent")
                    .map(|a| AgentRow { id: a.agent.clone(), name: agent_name(&a.agent).into(), line: agent_line(&a) }.to_value())
                    .collect();
                Value::list(rows)
            }
            // The tab's Telegram dialog (docs/telegram-bridge.md): (key, now, demoMode). What the terminal's host's
            // core says of its link, never a token.
            "telegramLink" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let k = text(args, 0);
                let Some(key) = regina_app::model::TerminalKey::decode(&k) else { return Ok(Answer::Now(tg_link_empty(false))) };
                tg_link(core, &key)
            }
            // Settings > General > Telegram for a host: (host, now, demoMode).
            "telegramGeneral" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                tg_general(core, &text(args, 0))
            }
            // The tabs whose link types messages now (their badge): (now, demoMode).
            "telegramLive" => {
                core.set_demo(flag(args, 1));
                core.tick(number(args, 0));
                Value::list(core.telegram_live().iter().map(|k| Value::str(k)).collect())
            }
            // A change from the dialog: (key, field, value, demoMode).
            "telegramLinkSet" => {
                core.set_demo(flag(args, 3));
                let Some(key) = regina_app::model::TerminalKey::decode(&text(args, 0)) else { return Ok(Answer::Now(refused("no terminal"))) };
                match core.telegram_link_set(&key, &text(args, 1), &text(args, 2)) {
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            // Mute, approve, test or clear: (key, op, a, b, demoMode).
            "telegramLinkOp" => {
                core.set_demo(flag(args, 4));
                let Some(key) = regina_app::model::TerminalKey::decode(&text(args, 0)) else { return Ok(Answer::Now(refused("no terminal"))) };
                match core.telegram_link_op(&key, &text(args, 1), &text(args, 2), &text(args, 3)) {
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            // Settings > General > Telegram: (host, field, value, demoMode).
            "telegramGeneralSet" => {
                core.set_demo(flag(args, 3));
                match core.telegram_general_set(&text(args, 0), &text(args, 1), &text(args, 2)) {
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            // The dialog opened or closed: the host's status is asked again. (host, demoMode).
            // The file browser (docs/file-manager.md): a folder of the machine a terminal runs on, (key, dir, pages,
            // generation, now, demoMode); a file of it for the viewer, (key, path, want, generation, now, demoMode).
            "fileList" => {
                core.set_demo(flag(args, 5));
                core.tick(number(args, 4));
                files::list(core, &mut self.files_memo, &text(args, 0), &text(args, 1), number(args, 2), number(args, 3), number(args, 4))
            }
            "fileView" => {
                core.set_demo(flag(args, 5));
                core.tick(number(args, 4));
                files::view(core, &mut self.files_memo, &text(args, 0), &text(args, 1), number(args, 2), number(args, 3))
            }
            // Share, Open, Copy Path, or the browser closed: (op, key, path, demoMode).
            "filesDo" => {
                core.set_demo(flag(args, 3));
                let (op, key, path) = (text(args, 0), text(args, 1), text(args, 2));
                return Ok(Answer::Now(self.files_do(&op, &key, &path)));
            }
            // Custom blocks (docs/blocks.md): (hostId, activeId, gen, now, demoMode).
            "blocksState" => {
                core.set_demo(flag(args, 4));
                core.tick(number(args, 3));
                blocks::state(core, &text(args, 0), &text(args, 1))
            }
            // Custom blocks mutations: (op, hostId, blockId, arg1, arg2, demoMode).
            "blocksDo" => {
                core.set_demo(flag(args, 5));
                match blocks::dispatch(
                    core,
                    &text(args, 0),
                    &text(args, 1),
                    &text(args, 2),
                    &text(args, 3),
                    &text(args, 4),
                ) {
                    Ok(code) => ok(code),
                    Err(e) => refused(e),
                }
            }
            "telegramRefresh" => {
                core.set_demo(flag(args, 1));
                core.telegram_refresh(&text(args, 0));
                ok("")
            }
            "importPrevious" => {
                core.set_demo(flag(args, 1));
                match core.import_previous(&text(args, 0)) {
                    Ok(()) => ok("Importing your previous server's state."),
                    Err(e) => refused(e),
                }
            }
            // Add, rename or remove a machine over the host's core (the answer is the list's note, later).
            "machineDo" => {
                core.set_demo(flag(args, 6));
                let (name, a, b, c) = (text(args, 2), text(args, 3), text(args, 4), text(args, 5));
                let op = match text(args, 1).as_str() {
                    "add" => regina_app::core::MachineOp::Add { target: a, via: b == "via", name, temporary: c == "temp" },
                    "rename" => regina_app::core::MachineOp::Rename { name, new_name: a },
                    "remove" => regina_app::core::MachineOp::Remove { name },
                    other => return Ok(Answer::Now(refused(format!("unknown machine step {other}")))),
                };
                match core.machine_op(&text(args, 0), op) {
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            // This computer's core: installed, running, updatable, and the step in progress.
            "coreStatus" => {
                let (info, job) = setup::status();
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    if !info.running {
                        self.local_seen = false;
                    } else if !self.local_seen && !core.local_removed() {
                        // It answers now (installed and started here, or from a shell): offer it as a host.
                        self.local_seen = true;
                        if let Some(at) = old_locations() {
                            let old = regina_app::legacy::OldStore::read(&at);
                            if let Some((socket, id)) = regina_app::legacy::local_core(&old) {
                                core.ensure_local_core(&socket, id.as_deref());
                            }
                        }
                    }
                }
                CoreStatus {
                    checked: info.checked,
                    found: info.found,
                    bin: info.bin,
                    version: info.version,
                    running: info.running,
                    latest: info.latest,
                    updatable: info.updatable,
                    managed: info.managed,
                    hint: info.hint,
                    busy: job.busy,
                    label: job.label,
                    error: job.error,
                    done: job.done,
                }
                .to_value()
            }
            "coreJob" => match setup::start_job(&text(args, 0), &text(args, 1), &text(args, 2), &text(args, 3), &text(args, 4)) {
                Ok(()) => ok(""),
                Err(e) => refused(e),
            },
            "appUpdate" => {
                let u = setup::update();
                AppUpdate {
                    available: u.available,
                    current: u.current,
                    version: u.version,
                    url: u.url,
                    hint: u.hint,
                    checking: u.checking,
                }
                .to_value()
            }
            "hosts" => {
                core.set_demo(flag(args, 1));
                core.tick(number(args, 0));
                Value::list(
                    core.host_rows()
                        .into_iter()
                        .map(|h| {
                            HostRow {
                                id: h.id,
                                name: h.name,
                                endpoint: h.endpoint,
                                fingerprint: h.fingerprint,
                                trust: h.trust,
                                state_kind: h.state_kind,
                                state_label: h.state_label,
                                demo: h.demo,
                                can_move_up: h.can_move_up,
                                can_move_down: h.can_move_down,
                                local: h.local,
                            }
                            .to_value()
                        })
                        .collect(),
                )
            }
            "terminal" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                // The tabs the app put away on this screen: its own record, passed with the request.
                core.set_settled(&texts(args, 4));
                let global = themes::by_id(&text(args, 3));
                terminal::set_theme(&global);
                // The tab's, its space's or its host's theme (themeScopes), else the app's.
                let key = text(args, 0);
                let theme = scoped_canvas_theme(core, &key, &global, &texts(args, 5));
                let mut t = term_value(core, &key, &theme);
                // Its theme's background image (themeBgs).
                (t.bg_image, t.bg_opacity, t.bg_fit) = theme_bg(theme.id, &texts(args, 6));
                t.to_value()
            }
            "gotoList" => {
                // (activeHost, now, demoMode, settledTabs, open terminal key)
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                core.set_settled(&texts(args, 3));
                Value::list(goto_value(core, &text(args, 0), &text(args, 4)).into_iter().map(|g| g.to_value()).collect())
            }
            "paneLayout" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let layout = pane_layout_value(core, &text(args, 0));
                if layout.count > 1.0 || !layout.floats.is_empty() {
                    terminal::sync::set_visible_panes(layout.keys.iter().cloned());
                } else {
                    terminal::sync::set_visible_panes(std::iter::empty());
                }
                layout.to_value()
            }
            "paneDo" => {
                core.set_demo(flag(args, 3));
                match core.pane_do(&text(args, 0), &text(args, 1), &text(args, 2)) {
                    // The key the focus moves to, or "".
                    Ok(next) => ok(next),
                    Err(e) => refused(e),
                }
            }
            "switcher" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let global = text(args, 3);
                let scopes = texts(args, 5);
                let order = texts(args, 4);
                let v = core.switcher(&text(args, 0));
                let mut cards: Vec<_> = v.cards;
                // The person's order first (Move Earlier/Later), new terminals after, as the core lists them.
                cards.sort_by_key(|c| order.iter().position(|k| k == &c.key).unwrap_or(usize::MAX));
                // A paired host's terminal has no screen in the backend (the
                // mock's do): its card shows the canvas session's rows.
                for c in cards.iter_mut() {
                    c.screen = screen_or_session(&c.key, std::mem::take(&mut c.screen));
                }
                Switcher {
                    host: v.host,
                    host_name: v.host_name,
                    hosts: v.hosts.into_iter().map(|(id, name)| Choice { id, name }).collect(),
                    cards: cards
                        .into_iter()
                        .map(|c| {
                            let theme = scoped_theme(core, &c.key, &global, &scopes);
                            Card {
                                key: c.key,
                                title: c.title,
                                cwd: c.cwd,
                                icon: app_icon(c.app),
                                tile: c.app.tile().into(),
                                chip: chip(c.status),
                                workspace: c.workspace,
                                background: theme.bg.clone(),
                                lines: lines(&c.screen, &theme, 28),
                            }
                        })
                        .collect(),
                }
                .to_value()
            }
            "overview" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                core.set_settled(&texts(args, 6));
                let global = text(args, 3);
                let scopes = texts(args, 7);
                let theme_of = |k: &str| scoped_theme(core, k, &global, &scopes);
                let v = core.overview(&text(args, 0), &text(args, 4), number(args, 5) as usize);
                Overview {
                    host: v.host,
                    host_name: v.host_name,
                    spaces: v
                        .spaces
                        .into_iter()
                        .map(|s| OvSpace {
                            id: s.id,
                            name: s.name,
                            tabs: s.tabs.into_iter().map(|t| ov_tab(t, &theme_of)).collect(),
                        })
                        .collect(),
                }
                .to_value()
            }
            "tabPicture" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let global = text(args, 3);
                let scopes = texts(args, 4);
                let theme_of = |k: &str| scoped_theme(core, k, &global, &scopes);
                match core.tab_picture(&text(args, 0)) {
                    Some(t) => ov_tab(t, &theme_of).to_value(),
                    // Nothing holds that terminal: an empty card.
                    None => OvTab {
                        id: String::new(),
                        key: String::new(),
                        label: String::new(),
                        active: false,
                        settled: false,
                        left: String::new(),
                        right: String::new(),
                        up: String::new(),
                        down: String::new(),
                        tiles: vec![],
                    }
                    .to_value(),
                }
            }
            "diagnostics" => {
                core.set_demo(flag(args, 1));
                core.tick(number(args, 0));
                Value::list(
                    core.diagnostics()
                        .into_iter()
                        .map(|d| {
                            Diag {
                                id: d.id,
                                name: d.name,
                                endpoint: d.endpoint,
                                state: d.state,
                                transport: d.transport,
                                fallback: d.fallback,
                                rtt: d.rtt,
                                traffic: d.traffic,
                                server_version: d.server_version,
                                features: d.features,
                                echo: d.echo,
                                last_error: d.last_error,
                            }
                            .to_value()
                        })
                        .collect(),
                )
            }
            "logs" => {
                core.tick(number(args, 0));
                Value::list(core.logs().iter().rev().map(|l| Value::str(l)).collect())
            }
            "networkStatus" => {
                core.tick(number(args, 0));
                let view = self.network.view(core.paired());
                network_state_value(view)
            }
            "networkSetMode" => {
                let mode = text(args, 0);
                match self.network.set_mode(store, &mode) {
                    Ok(outcome) => {
                        if outcome.reconnect_hosts {
                            self.reconnect_tailnet_hosts();
                        }
                        ok("")
                    }
                    Err(e) => refused(e),
                }
            }
            "networkConnect" => {
                let url = text(args, 0);
                let host = text(args, 1);
                let auth_key = text(args, 2);
                let clear_key = flag(args, 3);
                match self.network.connect(store, &url, &host, &auth_key, clear_key) {
                    Ok(outcome) => {
                        if outcome.reconnect_hosts {
                            self.reconnect_tailnet_hosts();
                        }
                        ok("")
                    }
                    Err(e) => refused(e),
                }
            }
            "networkReconnect" => match self.network.reconnect(store) {
                Ok(outcome) => {
                    if outcome.reconnect_hosts {
                        self.reconnect_tailnet_hosts();
                    }
                    ok("")
                }
                Err(e) => refused(e),
            },
            "networkLogout" => match self.network.logout(store) {
                Ok(outcome) => {
                    if outcome.reconnect_hosts {
                        self.reconnect_tailnet_hosts();
                    }
                    ok("")
                }
                Err(e) => refused(e),
            },
            "networkOpenLoginUrl" => match self.network.open_login_url() {
                Ok(outcome) => ok(outcome.open_url.unwrap_or_default()),
                Err(e) => refused(e),
            },
            "networkRefresh" => {
                self.network.refresh();
                ok("")
            }
            "networkCopy" => {
                let val = text(args, 0);
                if clipboard::copy(&val) {
                    ok("")
                } else {
                    ok(val)
                }
            }
            // ---- mutations ----
            "pairManual" | "pairPayload" => {
                // The very same pairing asked for again at once is answered as the
                // first one was and not run again: a screen that sends it in a loop
                // (0.1.39 re-sent a scanned code thousands of times a second) must
                // not hang up the dial each one starts.
                let key = pair_key(source, args);
                if let Some(answer) = self.recent_pair.as_ref().and_then(|r| r.repeat(&key, std::time::Instant::now())) {
                    regina_client::logcat::info("pair: ignored duplicate payload");
                    return Ok(Answer::Now(answer));
                }
                let (info, replace, demo) = if source == "pairManual" {
                    let form = ManualForm {
                        address: text(args, 0),
                        port: text(args, 1),
                        fingerprint: text(args, 2),
                        token: text(args, 3),
                        name: text(args, 4),
                    };
                    let c = pairing::validate(&form);
                    match c.result {
                        Some(info) => (info, flag(args, 5), flag(args, 6)),
                        None => return Ok(Answer::Now(refused(c.first_error().unwrap_or("Check the form.")))),
                    }
                } else {
                    match WireParser.parse(&text(args, 0)) {
                        Ok(info) => (info, flag(args, 1), flag(args, 2)),
                        Err(e) => return Ok(Answer::Now(refused(e))),
                    }
                };
                core.set_demo(demo);
                regina_client::logcat::info(&format!(
                    "pair: start ({source}, {} quic, {} tcp candidates, replace {replace}, demo {demo})",
                    info.quic.len(),
                    info.tcp.len()
                ));
                let value = match core.pair(info, replace) {
                    Ok(PairOutcome::Added(id) | PairOutcome::Updated(id)) => {
                        regina_client::logcat::info(&format!("pair: host {id} stored, connecting"));
                        core.connect(&id);
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        sync_host_upsert_desktop(core, &mut self.core_hosts_stamp, &id, replace);
                        ok(id)
                    }
                    Ok(PairOutcome::Unchanged(id)) => {
                        if core.connect_unless_live(&id) {
                            regina_client::logcat::info(&format!("pair: host {id} already paired, connecting"));
                        } else {
                            regina_client::logcat::info(&format!("pair: host {id} already paired, its connection kept"));
                        }
                        ok(id)
                    }
                    Err(PairError::PinChanged { host, name }) => {
                        regina_client::logcat::warn(&format!("pair: {host} ({name}) is paired with another certificate"));
                        reply(
                        false,
                        format!("{name} is paired with another certificate."),
                        "pin-changed",
                        host,
                    )
                    }
                    Err(PairError::Invalid(e)) => {
                        regina_client::logcat::warn(&format!("pair: refused: {e}"));
                        refused(e)
                    }
                };
                self.recent_pair = Some(RecentPair { key, at: std::time::Instant::now(), answer: value.clone() });
                value
            }
            "renameHost" => {
                let id = text(args, 0);
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let old_name = core.paired().iter().find(|h| h.id == id).map(|h| h.name.clone()).unwrap_or_default();
                match core.rename_host(&id, &text(args, 1)) {
                    Ok(()) => {
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        sync_host_rename_desktop(core, &mut self.core_hosts_stamp, &old_name, &id);
                        ok(id)
                    }
                    Err(e) => refused(e),
                }
            }
            "moveHost" => match core.move_host(&text(args, 0), number(args, 1) as i64) {
                Ok(()) => ok(text(args, 0)),
                Err(e) => refused(e),
            },
            "removeHost" => {
                let id = text(args, 0);
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let removed = core.paired().iter().find(|h| h.id == id).cloned();
                match core.remove_host(&id) {
                    Ok(()) => {
                        // A host removed and paired again with the same code is a new pairing.
                        self.recent_pair = None;
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if let Some(h) = &removed {
                            sync_host_remove_desktop(core, &mut self.core_hosts_stamp, h);
                        }
                        ok("")
                    }
                    Err(e) => refused(e),
                }
            }
            "connectHost" => {
                core.set_demo(flag(args, 1));
                core.connect(&text(args, 0));
                ok(text(args, 0))
            }
            "disconnectHost" => {
                core.set_demo(flag(args, 1));
                core.disconnect(&text(args, 0));
                ok(text(args, 0))
            }
            "refreshHosts" => {
                core.set_demo(flag(args, 0));
                core.refresh();
                ok("")
            }
            "wakeHosts" => {
                core.set_demo(flag(args, 0));
                core.wake_reconnecting();
                ok("")
            }
            "renameSession" => {
                core.set_demo(flag(args, 2));
                match core.rename_terminal(&text(args, 0), &text(args, 1)) {
                    Ok(()) => ok(text(args, 0)),
                    Err(e) => refused(e),
                }
            }
            "closeSession" => {
                core.set_demo(flag(args, 1));
                let key = text(args, 0);
                match core.close_terminal(&key) {
                    Ok(()) => {
                        terminal::detach(&key);
                        ok(key)
                    }
                    Err(e) => refused(e),
                }
            }
            "controlInbox" => {
                core.tick(number(args, 0));
                let Some(hub) = ctl::hub() else { return self.persist(store, request_key(source, args), Value::list(vec![])) };
                let view = ctl::View {
                    host: text(args, 1),
                    route: text(args, 2),
                    focus: text(args, 3),
                    tab: text(args, 4),
                    page: text(args, 5),
                    font_size: number(args, 6),
                };
                let dir = regina_app::settings_file::app_dir();
                let mut problems: Vec<String> = regina_app::keymap::Keymap::parse(&std::fs::read_to_string(dir.join("keys.json")).unwrap_or_default()).problems.into_iter().map(|p| format!("keys: {p}")).collect();
                problems.extend(Some(regina_app::settings_file::load(&dir).problem).filter(|p| !p.is_empty()).map(|p| format!("settings: {p}")));
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let before_hosts = core.paired().to_vec();
                let cmds = ctl::poll(core, &hub, &view, problems);
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                if core.hosts_dirty {
                    sync_hosts_diff_desktop(core, &mut self.core_hosts_stamp, &before_hosts);
                }
                Value::list(cmds.into_iter().map(|(seq, name, arg)| CtlCmd { seq: seq as f64, name, arg }.to_value()).collect())
            }
            "controlAck" => {
                if let Some(hub) = ctl::hub() {
                    let seq = number(args, 0) as u64;
                    let toast = text(args, 1);
                    hub.ack(seq, if toast.is_empty() { json!({ "ok": true }) } else { json!({ "ok": true, "toast": toast }) });
                }
                ok("")
            }
            // New Worktree and Open Worktree (regina_app::core::worktrees): (op, seq, host, space, arg, demo).
            "worktreeDo" => {
                core.set_demo(flag(args, 5));
                let seq = text(args, 1).parse::<u64>().unwrap_or(0);
                match text(args, 0).as_str() {
                    "start" => match core.worktree_start(&text(args, 2), &text(args, 3), text(args, 4) == "open", &worktree_setting()) {
                        Ok(n) => ok(n.to_string()),
                        Err(e) => refused(e),
                    },
                    "create" => match core.worktree_create(seq, &text(args, 4)) {
                        Ok(()) => ok(""),
                        Err(e) => refused(e),
                    },
                    "open" => match core.worktree_open(seq, &text(args, 4)) {
                        Ok(()) => ok(""),
                        Err(e) => refused(e),
                    },
                    "close" => {
                        core.worktree_close();
                        ok("")
                    }
                    other => refused(format!("no worktree step {other}")),
                }
            }
            // (seq, now, demo, filter): the dialog of job `seq` (empty for another one).
            "worktreeView" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let v = core.worktree_view(&text(args, 3));
                if v.seq.to_string() != text(args, 0) {
                    empty_worktree().to_value()
                } else {
                    Worktree {
                        seq: v.seq as f64,
                        mode: v.mode,
                        title: v.title,
                        detail: v.detail,
                        loading: v.loading,
                        busy: v.busy,
                        ready: v.ready,
                        error: v.error,
                        first: v.first,
                        rows: v.rows.into_iter().map(|r| WtRow { path: r.path, shown: r.shown, branch: r.branch, note: r.note, open: r.open }).collect(),
                        count: v.count,
                        finished: v.finished,
                        open_key: v.open_key,
                    }
                    .to_value()
                }
            }
            "workspaceDo" => {
                core.set_demo(flag(args, 5));
                match core.workspace_op(&text(args, 0), &text(args, 1), &text(args, 2), &text(args, 3), &text(args, 4)) {
                    // A new space or tab answers with its terminal later, as `AppCore::created`.
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            "newSession" => {
                core.set_demo(flag(args, 2));
                match core.new_terminal(&text(args, 0), &text(args, 1)) {
                    // The key comes with the core's answer (`AppCore::created`),
                    // as an event: the shell appears in the list a moment later.
                    Ok(()) => ok(""),
                    Err(e) => refused(e),
                }
            }
            "sendText" => {
                core.set_demo(flag(args, 5));
                let mut bytes = keys::text_bytes(&text(args, 1), flag(args, 2), flag(args, 3));
                if flag(args, 4) {
                    bytes.push(b'\r');
                }
                match core.send_input(&text(args, 0), &bytes) {
                    Ok(seq) => ok(seq.to_string()),
                    Err(e) => refused(e),
                }
            }
            "sendKey" => {
                core.set_demo(flag(args, 4));
                let Some(bytes) = keys::key_bytes(&text(args, 1), flag(args, 2), flag(args, 3)) else {
                    return Ok(Answer::Now(refused(format!("no key named {}", text(args, 1)))));
                };
                match core.send_input(&text(args, 0), &bytes) {
                    Ok(seq) => ok(seq.to_string()),
                    Err(e) => refused(e),
                }
            }
            "exportDiagnostics" => {
                core.set_demo(flag(args, 1));
                let mut report = core.diagnostics_report(&text(args, 0));
                report.push('\n');
                report.push_str(&self.network.diagnostics_lines());
                return Ok(Answer::Later(storage::request(
                    "fs.writeFile",
                    json!({"path": REPORT_FILE, "text": report}),
                )));
            }
            "clearLogs" => {
                core.clear_logs();
                ok("")
            }
            _ => return Err(DataError::UnknownSource(source.into())),
        };
        self.persist(store, request_key(source, args), value)
    }

    /// Writes what the request changed: the secrets at once (the store is
    /// synchronous), the hosts file as one more storage request.
    fn persist(&mut self, store: &mut Store, key: String, value: Value) -> Result<Answer, DataError> {
        if self.core.secrets_dirty {
            // A store that refuses (a drive with no secret store) keeps the flag, to try again.
            if store.set(SECRET, &self.core.secrets()).is_ok() {
                self.core.secrets_dirty = false;
                if self.legacy_forget {
                    // The hosts are in the one store now: the older secret goes.
                    _ = store.forget(LEGACY_SECRET);
                    self.legacy_forget = false;
                }
            }
        }
        if self.core.hosts_dirty {
            self.core.hosts_dirty = false;
            self.pending.push((key, value));
            return Ok(Answer::Later(storage::request(
                "fs.atomicWriteFile",
                json!({"path": HOSTS_FILE, "text": self.core.hosts_file()}),
            )));
        }
        Ok(Answer::Now(value))
    }
}

impl Regina {
    fn needs_hosts(source: &str) -> bool {
        !matches!(
            source,
            "logs"
                | "clearLogs"
                | "networkRefresh"
                | "networkCopy"
                | "networkOpenLoginUrl"
                | LEGACY_SETTINGS_SOURCE
        )
    }

    /// On desktop startup, merges any existing app hosts (from legacy `hosts.json`
    /// and secrets) into `regina-core`'s unified `machines.json` store without data
    /// loss, then reconciles `machines.json` back into `AppCore` so both `rgn` and
    /// the desktop app share the exact same host list.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn sync_core_hosts_on_load(&mut self, at: &regina_app::legacy::Locations) {
        let path = regina_app::core_hosts::store_path(&at.state);
        let existing = regina_app::core_hosts::read_store(&path).unwrap_or_default();
        let (merged, changed) = regina_app::core_hosts::merge_app_hosts_into_core(existing, self.core.paired());
        if changed {
            let local_sock = local_socket_of(&self.core);
            // Push any newly migrated remote hosts to a running regina-core, or
            // write machines.json atomically (0600) if no core is listening.
            let mut pushed_all = local_sock.is_some();
            if let Some(sock) = local_sock.as_deref() {
                for h in self.core.paired() {
                    if regina_app::core_hosts::sync_upsert_to_core(&at.state, Some(sock), h, false).is_err() {
                        pushed_all = false;
                    }
                }
            }
            if !pushed_all {
                let _ = regina_app::core_hosts::write_store_atomic(&path, &merged);
            }
        }
        let latest = regina_app::core_hosts::read_store(&path).unwrap_or(merged);
        self.core.sync_from_core_machines(&latest);
        self.core_hosts_stamp = regina_app::core_hosts::file_stamp(&path);
    }

    /// Cheap stat check on `machines.json`: when `rgn machine add/rm/rename`
    /// updates the store on disk, reconcile into `AppCore` immediately.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn poll_core_hosts(&mut self) {
        let Some(at) = old_locations() else { return };
        let path = regina_app::core_hosts::store_path(&at.state);
        let stamp = regina_app::core_hosts::file_stamp(&path);
        if stamp == self.core_hosts_stamp {
            return;
        }
        if let Ok(machines) = regina_app::core_hosts::read_store(&path) {
            self.core.sync_from_core_machines(&machines);
            self.core_hosts_stamp = stamp;
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn local_socket_of(core: &AppCore) -> Option<String> {
    core.paired()
        .iter()
        .find(|h| !h.local_socket.trim().is_empty())
        .map(|h| h.local_socket.clone())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_host_upsert_desktop(
    core: &AppCore,
    stamp: &mut Option<(std::time::SystemTime, u64)>,
    id: &str,
    replace: bool,
) {
    let Some(at) = old_locations() else { return };
    let Some(host) = core.paired().iter().find(|h| h.id == id) else { return };
    let sock = local_socket_of(core);
    let _ = regina_app::core_hosts::sync_upsert_to_core(&at.state, sock.as_deref(), host, replace);
    *stamp = regina_app::core_hosts::file_stamp(&regina_app::core_hosts::store_path(&at.state));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_host_remove_desktop(
    core: &AppCore,
    stamp: &mut Option<(std::time::SystemTime, u64)>,
    removed: &regina_app::HostConfig,
) {
    let Some(at) = old_locations() else { return };
    let sock = local_socket_of(core);
    let _ = regina_app::core_hosts::sync_remove_from_core(&at.state, sock.as_deref(), removed);
    *stamp = regina_app::core_hosts::file_stamp(&regina_app::core_hosts::store_path(&at.state));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_host_rename_desktop(
    core: &AppCore,
    stamp: &mut Option<(std::time::SystemTime, u64)>,
    old_name: &str,
    id: &str,
) {
    let Some(at) = old_locations() else { return };
    let Some(host) = core.paired().iter().find(|h| h.id == id) else { return };
    let sock = local_socket_of(core);
    let _ = regina_app::core_hosts::sync_rename_to_core(&at.state, sock.as_deref(), old_name, host);
    *stamp = regina_app::core_hosts::file_stamp(&regina_app::core_hosts::store_path(&at.state));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_hosts_diff_desktop(
    core: &AppCore,
    stamp: &mut Option<(std::time::SystemTime, u64)>,
    before: &[regina_app::HostConfig],
) {
    let after = core.paired();
    for h in after {
        let prev = before.iter().find(|b| b.id == h.id);
        if prev != Some(h) {
            sync_host_upsert_desktop(core, stamp, &h.id, true);
        }
    }
    for b in before {
        if !after.iter().any(|h| h.id == b.id) {
            sync_host_remove_desktop(core, stamp, b);
        }
    }
}

/// Starts this computer's core the way the old app did when nothing answered
/// on its socket: `regina-core server start`, the core's own idempotent start
/// (it takes the core's lock, detaches, and returns once the core listens).
/// Looks for `regina-core` on PATH, then in `~/.local/bin` (where its installer
/// puts it). Never installs anything and never waits long: a launch must not
/// hang on a core that will not start. `true` when the command succeeded.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn start_core() -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from).unwrap_or_default();
    match regina_app::core_local::locate(setup::configured_core().as_deref(), &home) {
        Some(found) => regina_app::core_local::start(&found.bin),
        None => false,
    }
}

/// Whether this computer's core answers on its socket right now.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn core_socket_live() -> bool {
    old_locations().is_some_and(|at| regina_app::legacy::OldStore::read(&at).local_socket.is_some())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn core_socket_live() -> bool {
    false
}

/// Where the previous (desktop) app left its files, from this process's
/// environment. `REGINA_NO_OLD_IMPORT` (any value) turns the import off: the
/// headless screen tests set it so a developer's own old files never change
/// what they drive or screenshot.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn old_locations() -> Option<regina_app::legacy::Locations> {
    if std::env::var_os("REGINA_NO_OLD_IMPORT").is_some() {
        return None;
    }
    regina_app::legacy::Locations::from_env(&|k| std::env::var(k).ok(), cfg!(windows))
}

/// The previous (desktop) app's settings, mapped onto this app's: on this
/// computer what it left is read (once, at launch); on a phone there is
/// nothing to read, so it says nothing was found. Never the token, never a
/// count of what the build machine happens to have.
fn legacy_settings() -> Value {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let carry = regina_app::legacy::LegacySettings::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let carry = old_locations()
        .map(|at| regina_app::legacy::settings_plan(&regina_app::legacy::OldStore::read(&at)))
        .unwrap_or_default();
    LegacySettings {
        found: carry.found,
        theme_id: carry.theme_id,
        appearance: carry.appearance,
        font_family: carry.font_family,
        font_size: carry.font_size,
        echo_prediction: carry.echo_prediction,
        prediction_underline: carry.prediction_underline,
        option_as_alt: carry.option_as_alt,
    }
    .to_value()
}

// ---- the terminal canvas (Lane B: data/src/terminal.rs) ----------------------

mod clipboard;
mod terminal;
pub use terminal::{attach as attach_terminal, detach as detach_terminal, ingest as terminal_ingest, screen_rows as terminal_rows, set_clock as terminal_set_clock, sync as terminal_sync, work as terminal_work};

// A running host (a phone, a desktop window) answers a terminal's frame; the
// bake (on the build machine) must not compile one into the plan, and the
// headless Linux host an agent drives draws `TerminalCanvas`'s text rows
// instead. A drive with `REGINA_NET_ON_HOST=1` answers it too (`answers_live`).

/// Sessions attached in all before more are warmed ([`Regina::warm_terminals`]); opening a terminal is never refused.
const WARM_MAX: usize = 24;
/// Terminals warmed per request, so a host with many does not attach them all in one go.
const WARM_PER_PASS: usize = 4;

/// Warming is on unless `REGINA_WARM=0` (a cold open, to measure it, and a way out).
fn warm_enabled() -> bool {
    std::env::var_os("REGINA_WARM").is_none_or(|v| v != "0")
}

/// The terminal canvas's sources: the frame (`terminalFrame(key, now)`) and
/// the mutations the canvas, the input field and the accessory bar send.
const TERMINAL_SOURCES: &[&str] =
    &["terminalFrame", "terminalMessage", "terminalField", "terminalAccessory", "terminalKey", "terminalPaste", "terminalSend", "terminalDrop", "terminalUpload", "terminalClipImage"];

fn arg_text(args: &[Value], i: usize, source: &str) -> Result<String, DataError> {
    args.get(i).and_then(Value::as_str).map(str::to_string).ok_or_else(|| DataError::BadArguments(source.into()))
}

/// A terminal view as the view's `TermFrame` record.
fn term_frame(v: terminal::View, open: Option<String>) -> Value {
    TermFrame {
        frame: v.frame,
        title: v.title,
        selection: v.selection,
        ended: v.ended,
        ctrl: v.ctrl,
        alt: v.alt,
        shift: v.shift,
        shift_lock: v.shift_lock,
        predicting: v.predicting,
        preview: v.preview,
        generation: v.generation,
        open: open.unwrap_or_default(),
        reset: v.reset,
        restock: v.restock,
        copy: v.copy,
        find_open: v.find_open,
        find_text: v.find_text,
        find_case: v.find_case,
        find_regex: v.find_regex,
        find_total: v.find_total,
        find_index: v.find_index,
        find_error: v.find_error,
        ctx_link: v.ctx_link,
        notice: v.notice,
        mouse: v.mouse,
        browse: v.browse,
    }
    .to_value()
}

/// A tap on a confirmed file path opens the app's own file browser rather than the system's file manager: a phone has
/// none that reaches another machine (docs/file-manager.md). The desktop keeps Ctrl+click to its file manager, and
/// reaches the browser through the terminal menu's Browse Files.
fn browse_in_app() -> bool {
    cfg!(any(target_os = "android", target_os = "ios"))
}

/// Whether `link` starts with a URL scheme (`https:`, `cursor:`, `mailto:`).
fn has_scheme(link: &str) -> bool {
    link.split_once(':').is_some_and(|(s, rest)| {
        s.len() > 1 && s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) && (rest.starts_with("//") || matches!(s, "mailto" | "tel" | "magnet" | "news"))
    })
}

/// The file a link names, when it exists here, and the line and column it points at.
/// `~` is the home folder, a relative path is the terminal's folder (`cwd`), and a `:line`,
/// `:line:col` or `:first-last` suffix is dropped when the whole text is no file.
fn link_file(cwd: &str, link: &str) -> Option<(std::path::PathBuf, Option<u32>, Option<u32>)> {
    let expand = |text: &str| -> Option<std::path::PathBuf> {
        let path = if let Some(rest) = text.strip_prefix("~/") {
            std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest)
        } else if text.starts_with('/') {
            std::path::PathBuf::from(text)
        } else if cwd.starts_with('/') {
            std::path::Path::new(cwd).join(text)
        } else {
            return None;
        };
        path.exists().then(|| std::fs::canonicalize(&path).unwrap_or(path))
    };
    // The whole text, then without the last `:number` and the one before it (the last one stripped first).
    let mut text = link;
    let mut stripped: Vec<u32> = Vec::new();
    for _ in 0..3 {
        if let Some(path) = expand(text) {
            let (line, column) = match stripped.as_slice() {
                [] => (None, None),
                [line] => (Some(*line), None),
                [column, line, ..] => (Some(*line), Some(*column)),
            };
            return Some((path, line, column));
        }
        match text.rsplit_once(':') {
            Some((head, tail)) if !head.is_empty() && tail.split('-').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) => {
                stripped.push(tail.split('-').next().and_then(|n| n.parse().ok()).unwrap_or(1));
                text = head;
            }
            _ => break,
        }
    }
    None
}

/// What a link a terminal printed opens. A URL (any scheme) opens as it is. A file path (the old
/// app's pattern also finds `src/main.rs:12:3`) opens only when the file exists here, as a
/// `file://` URL. Nothing otherwise.
fn resolve_link(cwd: &str, link: &str) -> String {
    if has_scheme(link) {
        return link.to_string();
    }
    match link_file(cwd, link) {
        Some((path, _, _)) => format!("file://{}", path.to_string_lossy().split('/').map(|part| part.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>()).collect::<Vec<_>>().join("/")),
        None => String::new(),
    }
}

/// The command line an `editor` setting makes for a file and a line: `code -g {path}:{line}:{column}`
/// becomes `["code", "-g", "/a/b.rs:12:1"]`. Split at spaces, `{path}`, `{line}` and `{column}` replaced
/// (the column is 1 when the link has none); no placeholder for the line means the template cannot jump.
fn editor_command(template: &str, path: &str, line: u32, column: u32) -> Option<Vec<String>> {
    if !template.contains("{line}") {
        return None;
    }
    let argv: Vec<String> = template
        .split_whitespace()
        .map(|a| a.replace("{path}", path).replace("{line}", &line.to_string()).replace("{column}", &column.to_string()))
        .collect();
    (!argv.is_empty()).then_some(argv)
}

/// A `file:line` link with an `editor` in settings.json opens in that editor at the line, as the old app's
/// link handlers were given the line (Exact runs no user scripts, so one setting stands for them).
/// `true` when it did, `false` when the link opens the usual way.
fn open_in_editor(cwd: &str, link: &str) -> bool {
    if has_scheme(link) {
        return false;
    }
    let Some((path, Some(line), column)) = link_file(cwd, link) else { return false };
    let dir = regina_app::settings_file::app_dir();
    let template = std::fs::read_to_string(regina_app::settings_file::path(&dir))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("editor")?.as_str().map(str::to_owned));
    let Some(argv) = template.and_then(|t| editor_command(&t, &path.to_string_lossy(), line, column.unwrap_or(1))) else { return false };
    let spawned = std::thread::Builder::new().name("regina-editor".into()).spawn(move || {
        let _ = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
    spawned.is_ok()
}

/// One of [`TERMINAL_SOURCES`], or `None` for any other name. `live`: asked by a
/// running host (`DataSource::answer`), not by the bake (`DataSource::query`, run
/// on the build machine, which must not compile a frame into the plan). A desktop
/// host (Linux, Windows) answers its frame live like a phone does.
fn terminal_source(source: &str, args: &[Value], live: bool) -> Option<Result<Value, DataError>> {
    let unavailable = |e: String| DataError::Unavailable(e);
    Some(match source {
        "terminalFrame" => {
            if !live && !answers_here() {
                return Some(Err(DataError::DeferredAtBake {
                    message: "a terminal's frame is answered on the device, never baked".into(),
                    warning: false,
                    fact: false,
                }));
            }
            arg_text(args, 0, source).and_then(|k| terminal::frame(&k).map(|v| term_frame(v, None)).map_err(unavailable))
        }
        "terminalMessage" => (|| {
            let (k, m) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?);
            terminal::message(&k, &m).map(|(v, open)| term_frame(v, open)).map_err(unavailable)
        })(),
        "terminalField" => (|| {
            let (k, v) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?);
            terminal::field(&k, &v, flag(args, 2)).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalAccessory" => (|| {
            let (k, n) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?);
            terminal::modifier(&k, &n, flag(args, 2)).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalKey" => (|| {
            let (k, code, name) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?, arg_text(args, 2, source)?);
            let bit = |i: usize, b: u16| if flag(args, i) { b } else { 0 };
            let mods = bit(3, 1) | bit(4, 2) | bit(5, 4) | bit(6, 8);
            terminal::key(&k, &code, &name, mods).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalSend" => (|| {
            let (k, t) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?);
            terminal::send(&k, &t).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalDrop" => Err(DataError::Unavailable("a drop is answered by the data source, after the host gave the paths".into())),
        "terminalUpload" => Err(DataError::Unavailable("an upload is answered by the data source, after the host copied the files".into())),
        "terminalClipImage" => Err(DataError::Unavailable("a clipboard image is answered by the data source, after the host read the clipboard".into())),
        "terminalPaste" => (|| {
            let (k, t) = (arg_text(args, 0, source)?, arg_text(args, 1, source)?);
            terminal::paste(&k, &t).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        _ => return None,
    })
}

/// The backend's screen as VT written from scratch: what a mirrored terminal
/// session (terminal.rs `mirror`) is painted with. Colours stay palette
/// references, so the canvas's theme draws them; control characters in the
/// text are dropped, so a screen can never carry an escape sequence.
fn screen_vt(screen: &Screen) -> Vec<u8> {
    use regina_app::screen::Color;
    use std::fmt::Write;
    fn colour(out: &mut String, c: Color, base: u8) {
        match c {
            Color::Default => {}
            Color::Palette(i) if i < 8 => _ = write!(out, ";{}", base + i),
            Color::Palette(i) if i < 16 => _ = write!(out, ";{}", base + 60 + i - 8),
            Color::Palette(i) => _ = write!(out, ";{};5;{i}", base + 8),
            Color::Rgb(rgb) => _ = write!(out, ";{};2;{};{};{}", base + 8, rgb >> 16, (rgb >> 8) & 0xff, rgb & 0xff),
        }
    }
    const LINES: usize = 2000;
    let lines = screen.tail(LINES);
    let mut out = String::from("\x1b[0m\x1b[H\x1b[2J\x1b[3J");
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        for r in line {
            out.push_str("\x1b[0");
            for (on, code) in [(r.bold, ";1"), (r.dim, ";2"), (r.underline, ";4")] {
                if on {
                    out.push_str(code);
                }
            }
            colour(&mut out, r.fg, 30);
            colour(&mut out, r.bg, 40);
            out.push('m');
            out.extend(r.text.chars().filter(|c| !c.is_control()));
        }
    }
    out.push_str("\x1b[0m");
    // The cursor: rows are counted from the last line written, where the
    // canvas's cursor now is.
    let offset = screen.lines.len() - lines.len();
    match screen.cursor {
        Some((col, row)) if (row as usize) >= offset && (row as usize) < screen.lines.len() => {
            let up = screen.lines.len() - 1 - row as usize;
            if up > 0 {
                _ = write!(out, "\x1b[{up}A");
            }
            out.push('\r');
            if col > 0 {
                _ = write!(out, "\x1b[{col}C");
            }
            out.push_str("\x1b[?25h");
        }
        _ => out.push_str("\x1b[?25l"),
    }
    out.into_bytes()
}

impl Regina {
    /// The app's own state, for a test or a development run that drives the
    /// sources itself (the view only ever asks them).
    pub fn core(&self) -> &AppCore {
        &self.core
    }

    /// [`Self::core`], to change: a test that feeds a terminal's stream through the backend
    /// (`AppCore::push_stream`).
    #[doc(hidden)]
    pub fn core_mut(&mut self) -> &mut AppCore {
        &mut self.core
    }

    /// Joins the canvas's session for `key` to the screens' backend.
    ///
    /// - A paired host's terminal gets a **link to its connection** at the size
    ///   the canvas reported: the session's stream is the attach stream (output,
    ///   PTY_STATE, history, resize notifications, loss and resume), and what
    ///   the canvas sends goes to the core through the link. The attach is a
    ///   request; `AppCore` tracks it and shows "Attaching…" until it answers.
    /// - A Demo Mode terminal is **mirrored**: its input is handed to AppCore
    ///   and AppCore's screen is painted into the session as VT.
    /// - A key AppCore does not know keeps the local preview.
    ///
    /// Runs before and after every terminal source.
    fn sync_terminal(&mut self, key: &str) {
        self.sync_terminal_with(key, true);
    }

    /// [`Self::sync_terminal`]; `pump`: feed the output the connections gathered to the sessions
    /// first. Typing does not: a key is sent and drawn before any output waiting to be parsed (a
    /// large frame, another terminal's flood, history), which goes in right after.
    fn sync_terminal_with(&mut self, key: &str, pump: bool) {
        if pump {
            self.pump_terminals();
        }
        if !self.core.loaded {
            return;
        }
        let Some(tk) = regina_app::TerminalKey::decode(key) else { return };
        let real = self.core.is_paired(&tk.host) && !self.core.demo();
        if real {
            if let Some(conn) = self.wire.connection(&tk.host) {
                if terminal::connection(key) == Some(conn) && !terminal::is_ended(key) {
                    if let Some((cols, rows)) = terminal::take_warm(key) {
                        _ = self.core.attach(key, cols, rows);
                    }
                    return;
                }
            }
        }
        let view = self.core.terminal_base(key);
        if !view.exists {
            return;
        }
        if real {
            if !view.connected {
                return;
            }
            let Some(conn) = self.wire.connection(&tk.host) else { return };
            match terminal::connection(key) {
                // Attached on the connection the host runs on now: its stream
                // (and the client's own resume after a loss) carries it — unless
                // the session ended (e.g. a daemon/session restart closed the
                // old stream while the terminal is live again), in which case
                // we must re-attach on a fresh link so typing resumes.
                Some(on) if on == conn && !terminal::is_ended(key) => {
                    if let Some((cols, rows)) = terminal::take_warm(key) {
                        _ = self.core.attach(key, cols, rows);
                    }
                    return;
                }
                // Attached on a connection that was hung up (the person's
                // Disconnect then Connect, Demo Mode on and off), or a stream
                // that ended before the session came back: re-attach cleanly.
                Some(_) => {}
                None if !terminal::is_local(key) => return,
                None => {}
            }
            // A paired host's terminal: the session attaches at the size its
            // canvas reported, or else at the one a canvas last reported (the
            // window's terminal area); with neither, it waits for its canvas.
            match terminal::size(key).or_else(terminal::last_size) {
                Some((cols, rows)) => {
                    if let Some(link) = self.wire.link(&tk.host, &tk.terminal) {
                        if terminal::attach_on(key, cols, rows, Box::new(link), conn).is_ok() {
                            _ = self.core.attach(key, cols, rows);
                        }
                    }
                }
                None => _ = terminal::waiting(key),
            }
            return;
        }
        // Demo Mode (and any other backend that draws its own screen).
        if terminal::mirror(key, 80, 24).is_err() {
            return;
        }
        for op in terminal::take(key) {
            // A refused write (the host went away) shows on the next paint.
            _ = match op {
                terminal::ToCore::Input(bytes) => self.core.send_input(key, &bytes).map(drop),
                terminal::ToCore::Resize(cols, rows) => self.core.resize(key, cols, rows),
            };
        }
        terminal::paint(key, &screen_vt(&self.core.terminal_base(key).screen));
    }

    /// Attaches the terminals of the connected hosts before anyone opens them, a few at a time, so a
    /// click shows a screen that is already drawn: 0.1.27 kept every tab's terminals attached, and its
    /// terminals opened at once. Each attaches at the size its program has (nothing is resized until
    /// it is shown), and stays attached: its output keeps its screen current. At most [`WARM_MAX`]
    /// sessions are attached in all (about 2 MB each with 1000 lines of history), the most recently
    /// active terminals first. The desktop only: a phone does not spend its data and battery on
    /// terminals it is not showing.
    fn warm_terminals(&mut self) {
        if cfg!(any(target_os = "android", target_os = "ios")) || !self.core.loaded || !answers_live() || !warm_enabled() {
            return;
        }
        let now = std::time::Instant::now();
        if self.last_warm.is_some_and(|t| now.saturating_duration_since(t) < std::time::Duration::from_secs(1)) {
            return;
        }
        self.last_warm = Some(now);
        let candidates = self.core.warm_candidates();
        // A warm terminal that is gone (it ended, or its host went away) is let go: it is not kept for ever.
        let live: std::collections::HashSet<&str> = candidates.iter().map(|(k, _, _)| k.as_str()).collect();
        for key in terminal::warm_keys() {
            let ours = regina_app::TerminalKey::decode(&key).is_some_and(|k| self.core.is_paired(&k.host));
            if ours && !live.contains(key.as_str()) {
                terminal::detach(&key);
                self.core.detach(&key);
            }
        }
        let mut attached = terminal::attached_count();
        let mut started = 0;
        for (key, cols, rows) in &candidates {
            if attached >= WARM_MAX || started >= WARM_PER_PASS {
                break;
            }
            let Some(tk) = regina_app::TerminalKey::decode(key) else { continue };
            let Some(conn) = self.wire.connection(&tk.host) else { continue };
            // Not attached yet, attached on a connection that was hung up since
            // (a reconnect), or its stream ended before the session came back:
            // re-attach so it never stays stuck on a dead screen.
            let stale = terminal::connection(key).is_some_and(|c| c != conn) || terminal::is_ended(key);
            if !terminal::is_local(key) && !stale {
                continue;
            }
            let (key, cols, rows) = (key.as_str(), *cols, *rows);
            let Some(link) = self.wire.link(&tk.host, &tk.terminal) else { continue };
            let (cols, rows) = if cols == 0 || rows == 0 { terminal::last_size().unwrap_or((80, 24)) } else { (cols, rows) };
            if terminal::attach_warm(key, cols, rows, Box::new(link), conn).is_ok() {
                _ = self.core.attach_warm(key, cols, rows);
                if !stale {
                    attached += 1;
                }
                started += 1;
            }
        }
    }

    /// Hands what the connections gathered to the canvas's sessions: one frame of an attached
    /// terminal's stream each, in the order the core sent them, queued. They are applied off this
    /// thread (terminal::sync), which draws typing: up to 0.1.47 they were parsed here, inside the
    /// answer of a key or a tick, and a key's frame waited for all of it.
    fn pump_terminals(&mut self) {
        for (key, event) in self.core.take_stream() {
            if let Some(event) = wire::stream_event(event) {
                terminal::enqueue(&key, event);
            }
        }
    }

    /// `paneFrames(keys, now, themeId)`: the frame of every pane of the open tab, in one answer, so a
    /// split draws all its canvases from one request a tick. Each key is synced to the backend like
    /// a single terminal's frame is. Where no GPU draws the frame (the headless host) each pane
    /// answers its text rows instead.
    fn pane_frames(&mut self, store: &mut Store, args: &[Value]) -> Result<Answer, DataError> {
        if number(args, 1) == 0.0 {
            return Ok(Answer::Now(Value::list(vec![])));
        }
        store.observe_topic(wire::TOPIC_SCREEN);
        store.observe_topic(wire::TOPIC_NET);
        self.core.tick(number(args, 1));
        let global = themes::by_id(&text(args, 2));
        let scopes = texts(args, 3);
        let bgs = texts(args, 4);
        let live = answers_live();
        let pane_keys = texts(args, 0);
        terminal::sync::set_visible_panes(pane_keys.iter().cloned());
        let mut out = Vec::new();
        for key in pane_keys {
            // Each pane in its tab's, space's or host's theme (themeScopes), else the app's.
            let theme = scoped_canvas_theme(&self.core, &key, &global, &scopes);
            self.sync_terminal(&key);
            let view = terminal::frame(&key).map_err(DataError::Unavailable)?;
            self.sync_terminal(&key);
            let rows = if live { None } else { Some(term_value(&self.core, &key, &theme)) };
            let (bg_image, bg_opacity, bg_fit) = theme_bg(theme.id, &bgs);
            out.push(
                PaneFrame {
                    key,
                    frame: if live { view.frame } else { String::new() },
                    background: theme.bg.clone(),
                    foreground: theme.fg.clone(),
                    cursor: theme.cursor.clone(),
                    cursor_col: rows.as_ref().map_or(-1.0, |t| t.cursor_col),
                    cursor_row: rows.as_ref().map_or(-1.0, |t| t.cursor_row),
                    lines: rows.map(|t| t.lines).unwrap_or_default(),
                    bg_image,
                    bg_opacity,
                    bg_fit,
                }
                .to_value(),
            );
        }
        Ok(Answer::Now(Value::list(out)))
    }

    /// What a paste, a drop or a download does that the terminal alone cannot:
    /// files and images on the clipboard, a file dropped, a file of the
    /// terminal's machine saved here. `None`: the terminal's own handling.
    fn files_message(&mut self, key: &str, m: &str) -> Option<Result<terminal::View, String>> {
        if terminal::is_paste_chord(m) || m == "paste" {
            // Copied files go as if dropped; text as a paste; an image alone as Ctrl+V pastes it.
            let files = clipboard::files();
            if !files.is_empty() {
                self.dropped(key, files);
                return Some(terminal::frame(key));
            }
            if clipboard::paste().is_none_or(|t| t.is_empty()) && clipboard::image().is_some() {
                self.paste_image(key);
                return Some(terminal::frame(key));
            }
            return None;
        }
        if m == "paste-image" {
            self.paste_image(key);
            return Some(terminal::frame(key));
        }
        if let Some(path) = m.strip_prefix("download-share ") {
            let note = match self.core.download_to_memory(key, path) {
                Ok(()) => format!("Downloading {}...", regina_app::transfer::name(path)),
                Err(why) => why,
            };
            terminal::set_notice(&note);
            return Some(terminal::frame(key));
        }
        if let Some(path) = m.strip_prefix("download ") {
            let note = match self.core.download_file(key, path, false) {
                Ok(()) => format!("Downloading {}...", regina_app::transfer::name(path)),
                Err(why) => why,
            };
            terminal::set_notice(&note);
            return Some(terminal::frame(key));
        }
        if let Some(paths) = m.strip_prefix("drop ") {
            let paths: Vec<String> = paths.split('\n').map(str::to_string).filter(|p| !p.is_empty()).collect();
            self.dropped(key, paths);
            return Some(terminal::frame(key));
        }
        None
    }

    /// Ctrl+V: a terminal on another machine gets the clipboard's image as a
    /// file there and its path pasted (an agent there cannot read this
    /// computer's clipboard); one on this computer gets the key itself, and
    /// reads the clipboard on its own.
    fn paste_image(&mut self, key: &str) {
        if self.core.terminal_is_remote(key) {
            // Copied files go over as a drop would send them.
            let files = clipboard::files();
            if !files.is_empty() {
                return self.dropped(key, files);
            }
            if let Some((ext, bytes)) = clipboard::image() {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
                let name = format!("paste-{stamp}.{ext}");
                match self.core.put_file(key, &name, &bytes) {
                    Ok(()) => terminal::set_notice("Sending image..."),
                    Err(why) => terminal::set_notice(&why),
                }
                return;
            }
            // No image: a text paste, as the desktop terminals do for Ctrl+V.
            if let Some(text) = clipboard::paste().filter(|t| !t.is_empty()) {
                let _ = terminal::paste(key, &text);
                return;
            }
        }
        let _ = terminal::ctrl_v(key);
    }

    /// Files dropped on, or copied into, a terminal: their paths typed in,
    /// quoted (agents read a dropped image that way). A terminal on another
    /// machine gets each file copied there first, and its path there.
    fn dropped(&mut self, key: &str, paths: Vec<String>) {
        if let Err(why) = regina_app::transfer::validate(&paths) {
            return terminal::set_notice(why);
        }
        if !self.core.terminal_is_remote(key) {
            if let Ok(text) = regina_app::transfer::quote_paths(&paths) {
                let _ = terminal::paste(key, &text);
            }
            return;
        }
        let (mut sent, mut refused) = (0, Vec::new());
        for p in &paths {
            let path = std::path::Path::new(p);
            let name = regina_app::transfer::name(p).to_string();
            if path.is_dir() {
                refused.push(format!("{name} is a folder: copying folders to another machine is not supported"));
                continue;
            }
            match std::fs::read(path) {
                Ok(bytes) => match self.core.put_file(key, &name, &bytes) {
                    Ok(()) => sent += 1,
                    Err(why) => refused.push(why),
                },
                Err(e) => refused.push(format!("Couldn't read {name}: {e}")),
            }
        }
        if let Some(why) = refused.first() {
            terminal::set_notice(why);
        } else if sent > 0 {
            terminal::set_notice(if sent == 1 { "Sending file..." } else { "Sending files..." });
        }
    }

    /// The next file of a drop: its handle's path is asked of the host, and
    /// once every one is known they are typed into the terminal.
    fn drop_next(&mut self) -> Result<Answer, DataError> {
        let Some(job) = self.drop_job.as_mut() else { return Ok(Answer::Now(Value::str(""))) };
        if let Some(handle) = job.todo.first().cloned() {
            return Ok(Answer::Later(storage::request("fs.realpath", json!({"path": handle}))));
        }
        let job = self.drop_job.take().expect("a job");
        self.dropped(&job.key, job.paths);
        terminal::frame(&job.key).map(|v| Answer::Now(term_frame(v, None))).map_err(DataError::Unavailable)
    }

    /// The next picked file: its copy in the app's temporary folder is read,
    /// then sent beside the terminal (`terminal.put`); the path it lands at is
    /// typed in by `finish_transfers`, as for a dropped file.
    fn upload_next(&mut self) -> Result<Answer, DataError> {
        let Some(job) = self.upload_job.as_ref() else { return Ok(Answer::Now(Value::str(""))) };
        if let Some((_, path)) = job.todo.first() {
            return Ok(Answer::Later(storage::request("fs.readFile", json!({"path": path}))));
        }
        let job = self.upload_job.take().expect("a job");
        terminal::frame(&job.key).map(|v| Answer::Now(term_frame(v, None))).map_err(DataError::Unavailable)
    }

    /// Polled while a terminal is open: nothing, or (once) a downloaded file written for the share sheet as
    /// `[path, name, stamp, "share" | "open"]` ("open": the file browser's Open, for the system's opener). The file is
    /// made in `DL_PIECE` pieces (storage takes the bytes as a JSON array), after the one written before it is removed.
    fn download_ready(&mut self) -> Result<Answer, DataError> {
        if self.dl_out.is_none() {
            let Some((name, bytes)) = self.dl_ready.pop() else { return Ok(Answer::Now(Value::list(vec![]))) };
            let video = match self.dl_video.iter().position(|n| *n == name) {
                Some(i) => {
                    self.dl_video.remove(i);
                    true
                }
                None => false,
            };
            let open = if video {
                false
            } else {
                match self.dl_open.iter().position(|n| *n == name) {
                    Some(i) => {
                        self.dl_open.remove(i);
                        // What the file holds is checked as well as its name: a program, an installer or a page goes to the
                        // share sheet instead (its refusal says "Share it instead"), never to the system's opener.
                        regina_app::file_browser::open_refusal_bytes(&bytes).is_none()
                    }
                    None => false,
                }
            };
            let path = format!("{DL_DIR}/{name}");
            let stale = self.dl_last.replace(path.clone()).filter(|p| *p != path);
            self.dl_out = Some(DlOut { name, bytes, sent: 0, made: false, started: false, stale, open, video });
        }
        self.download_next()
    }

    fn download_next(&mut self) -> Result<Answer, DataError> {
        let Some(out) = self.dl_out.as_mut() else { return Ok(Answer::Now(Value::list(vec![]))) };
        if !out.made {
            out.made = true;
            return Ok(Answer::Later(storage::request("fs.mkdir", json!({"path": DL_DIR}))));
        }
        // The previous download is let go (its share sheet or viewer is done with it); a refusal is not looked at.
        if let Some(stale) = out.stale.take() {
            return Ok(Answer::Later(storage::request("fs.rm", json!({"path": stale}))));
        }
        // An empty file is still written once.
        if !out.started || out.sent < out.bytes.len() {
            let end = (out.sent + DL_PIECE).min(out.bytes.len());
            let op = if out.started { "fs.appendFile" } else { "fs.writeFile" };
            out.started = true;
            let piece = out.bytes[out.sent..end].to_vec();
            out.sent = end;
            let path = format!("{DL_DIR}/{}", out.name);
            return Ok(Answer::Later(storage::request(op, json!({"path": path, "bytes": piece}))));
        }
        let out = self.dl_out.take().expect("a file");
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let mode = if out.video { "video" } else if out.open { "open" } else { "share" };
        Ok(Answer::Now(Value::list(vec![Value::str(&format!("{DL_DIR}/{}", out.name)), Value::str(&out.name), Value::str(&stamp.to_string()), Value::str(mode)])))
    }

    /// A request of the file being written was answered.
    fn download_written(&mut self, outcome: Outcome) -> Result<Answer, DataError> {
        if let (Some(out), Err(why)) = (self.dl_out.as_ref(), storage::response(outcome)) {
            // The folder may already exist (the first answer); any other refusal ends the file.
            if out.started {
                terminal::set_notice(&format!("Couldn't prepare {}: {why}", out.name));
                self.dl_out = None;
                return Ok(Answer::Now(Value::list(vec![])));
            }
        }
        self.download_next()
    }

    /// The clipboard answered a paste of an image: its PNG (a sanitized copy under `app:/tmp/`) is read and sent like a
    /// picked photo; a clipboard with text only is pasted as text.
    fn clipboard_read(&mut self, outcome: &Outcome) -> Result<Answer, DataError> {
        let (key, text_first) = self.clip_job.take().unwrap_or_default();
        let frame = || terminal::frame(&key).map(|v| Answer::Now(term_frame(v, None))).map_err(DataError::Unavailable);
        match modules::clipboard::read_reply(outcome) {
            Ok(items) => {
                let text = items.iter().find_map(|i| i.text_plain.clone().filter(|t| !t.is_empty()));
                match text.as_deref() {
                    Some(text) if text_first => {
                        if text.len() > regina_terminal::MAX_KEYBOARD_PASTE {
                            terminal::set_notice("The pasted text was too long and was not sent.");
                        } else {
                            _ = terminal::paste(&key, text);
                        }
                        return frame();
                    }
                    _ => {}
                }
                if let Some(path) = items.iter().find_map(|i| i.image_png.clone()) {
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
                    self.upload_job = Some(UploadJob { key: key.clone(), todo: vec![(format!("paste-{stamp}.png"), path)] });
                    return self.upload_next();
                }
                match text {
                    Some(text) => _ = terminal::paste(&key, &text),
                    None => terminal::set_notice(if text_first { "The clipboard is empty" } else { "The clipboard has no image" }),
                }
            }
            Err(e) => terminal::set_notice(&regina_app::transfer::clipboard_refusal(&e.code, &e.message)),
        }
        frame()
    }

    /// A picked file was read (or refused): send it, and go on to the next.
    fn uploaded(&mut self, result: Result<serde_json::Value, String>) -> Result<Answer, DataError> {
        if let Some(job) = self.upload_job.as_mut() {
            let (name, _) = job.todo.remove(0);
            let key = job.key.clone();
            let sent = regina_app::transfer::picked_bytes(result.map(|v| v.to_string())).and_then(|bytes| self.core.put_file(&key, &name, &bytes));
            match sent {
                Ok(()) => terminal::set_notice(&format!("Sending {name}...")),
                Err(why) => terminal::set_notice(&format!("Couldn't send {name}: {why}")),
            }
        }
        self.upload_next()
    }

    /// The file browser's Share, Open and Copy Path for `path` of `key`'s machine, and its close (docs/file-manager.md).
    /// Share hands the whole file to the share sheet (a phone) or saves it into Downloads (a desktop). Open hands it to the
    /// system's opener (a phone) or shows it in the file manager (a desktop), never a program, an installer or a page. A
    /// path that is not one the core gave is refused before anything is sent.
    fn files_do(&mut self, op: &str, key: &str, path: &str) -> Value {
        use regina_app::file_browser as fb;
        if op == "forget" {
            self.core.files_forget();
            self.files_memo = Default::default();
            return ok("");
        }
        if !fb::sendable(path) {
            return refused("This is not a path Regina can open.");
        }
        let name = regina_app::transfer::name(path).to_string();
        match op {
            // The data crate copies where Exact has no clipboard (Linux); elsewhere the view copies the path it is given.
            "copy" => reply(true, "", "copy", if clipboard::copy(path) { String::new() } else { path.to_string() }),
            "share" if browse_in_app() => match self.core.download_to_memory(key, path) {
                Ok(()) => ok(format!("Getting {name}...")),
                Err(why) => refused(why),
            },
            "share" => match self.core.download_file(key, path, false) {
                Ok(()) => ok(format!("Downloading {name}...")),
                Err(why) => refused(why),
            },
            "video" => match self.core.download_to_memory(key, path) {
                Ok(()) => {
                    self.dl_video.push(regina_app::transfer::local_name(path));
                    ok("")
                }
                Err(why) => refused(why),
            },
            "open" => {
                let exec = self.core.files_entry(key, path).is_some_and(|e| e.exec);
                if let Some(why) = fb::open_refusal(&name, exec) {
                    return refused(why);
                }
                if browse_in_app() {
                    match self.core.download_to_memory(key, path) {
                        Ok(()) => {
                            self.dl_open.push(regina_app::transfer::local_name(path));
                            ok(format!("Opening {name}..."))
                        }
                        Err(why) => refused(why),
                    }
                } else {
                    ok(self.open_file_link(key, &regina_terminal::paths::PathInfo { abs: path.to_string(), dir: false }))
                }
            }
            other => refused(format!("no file action {other}")),
        }
    }

    /// Puts and downloads that finished: their paths pasted, what happened said.
    /// File paths as links (docs/file-links.md), on the view's tick and never on a key: the answers
    /// that came back go to their sessions, and the paths of `key`'s screen, once it has been still a
    /// moment, are asked of its core. A desktop opens them in its file manager, a phone in the app's
    /// own file browser (docs/file-manager.md).
    fn poll_file_links(&mut self, key: &str, now: f64) {
        self.links_now = now;
        self.take_path_answers(now);
        let ask = terminal::path_queries(key, now);
        if !ask.is_empty() {
            links_log::line(|| format!("{key}: asking about {} paths on the screen", ask.len()));
            self.core.paths_ask(key, ask);
        }
    }

    /// The core's answers that came back go to their sessions; a Ctrl+click or mobile tap waiting for one opens.
    fn take_path_answers(&mut self, now: f64) -> Option<String> {
        for a in self.core.take_path_answers() {
            terminal::paths_answer(&a.key, &a.asked, a.result, now);
        }
        let clock = std::time::Instant::now();
        if let Some((key, col, row, path, until)) = self.pending_context.clone() {
            let answered = !matches!(terminal::path_state(&key, &path), None | Some(regina_terminal::paths::PathState::Unknown | regina_terminal::paths::PathState::Asked));
            if answered {
                let _ = terminal::message(&key, &format!("context {col} {row}"));
            }
            if answered || clock > until {
                self.pending_context = None;
            }
        }
        let (key, path, until, for_browse) = self.pending_open.clone()?;
        let state = terminal::path_state(&key, &path);
        if for_browse {
            match state {
                Some(regina_terminal::paths::PathState::Confirmed(info)) => {
                    self.pending_open = None;
                    if let Some(target) = terminal::browse_target_info(&info) {
                        terminal::set_pending_browse(&key, target);
                    }
                    return None;
                }
                Some(regina_terminal::paths::PathState::Missing) => {
                    self.pending_open = None;
                    return None;
                }
                _ => {
                    if clock > until {
                        self.pending_open = None;
                    }
                    return None;
                }
            }
        }
        let notice = match state {
            Some(regina_terminal::paths::PathState::Confirmed(info)) => self.open_file_link(&key, &info),
            Some(regina_terminal::paths::PathState::Missing) => format!("{path} is not there on the terminal's machine"),
            _ => {
                if clock > until {
                    self.pending_open = None;
                }
                return None;
            }
        };
        self.pending_open = None;
        terminal::set_notice(&notice);
        Some(notice)
    }

    /// A Ctrl+click on a path the core was not asked about yet (the screen had not been still, or typing
    /// had not paused): it is asked now, a click being no typing. A core without `terminal.paths` answers
    /// at once, and the click opens; a newer core's answer opens it when it comes (within five seconds).
    /// Answers what it said when the click is done (opened, or not there), `None` when the ordinary
    /// `open-at` goes on (a link, plain text, or a path whose answer is still to come).
    fn ask_clicked_path(&mut self, key: &str, m: &str) -> Option<String> {
        let context = m.starts_with("context ");
        let mut f = m.split(' ').skip(1).map(|n| n.parse::<u16>().ok());
        let (Some(Some(col)), Some(Some(row))) = (f.next(), f.next()) else { return None };
        let (path, state) = terminal::path_at(key, col, row)?;
        if !matches!(state, regina_terminal::paths::PathState::Unknown | regina_terminal::paths::PathState::Asked) {
            return None;
        }
        links_log::line(|| format!("{key}: {} on {path:?} before its answer: asked now", if context { "secondary click" } else { "ctrl+click" }));
        self.core.paths_ask(key, vec![path.clone()]);
        let now = self.links_now;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        if context {
            // The menu's link follows the answer (an older core's is immediate).
            self.pending_context = Some((key.to_string(), col, row, path, until));
            self.take_path_answers(now);
            return None;
        }
        self.pending_open = Some((key.to_string(), path, until, false));
        self.take_path_answers(now)
    }

    /// A mobile tap on a cell whose path was not yet confirmed in the frame (e.g. before the screen
    /// settled or while output was updating): if already confirmed in the session, returns its browse
    /// target right away; if unasked/in-flight, asks the core now and queues the file browser to open
    /// as soon as the core confirms it (cancelled if a double-tap/selection follows).
    fn tap_mobile_path(&mut self, key: &str, m: &str) -> Option<String> {
        let skip = if m.starts_with("mouse release left ") { 3 } else { 1 };
        let mut f = m.split(' ').skip(skip).map(|n| n.parse::<u16>().ok());
        let (Some(Some(col)), Some(Some(row))) = (f.next(), f.next()) else { return None };
        let (path, state) = terminal::path_at(key, col, row)?;
        match state {
            regina_terminal::paths::PathState::Confirmed(info) => terminal::browse_target_info(&info),
            regina_terminal::paths::PathState::Unknown | regina_terminal::paths::PathState::Asked => {
                links_log::line(|| format!("{key}: mobile tap on {path:?} before its answer: asked now"));
                self.core.paths_ask(key, vec![path.clone()]);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                self.pending_open = Some((key.to_string(), path, until, true));
                self.take_path_answers(self.links_now);
                None
            }
            regina_terminal::paths::PathState::Missing => None,
        }
    }

    /// Extracts a candidate file path from selected text (handling quotes, backticks, `:line:col`,
    /// and trailing punctuation with the same rules as terminal path detection).
    fn path_from_selection(text: &str) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
            return None;
        }
        let cells: Vec<String> = trimmed.chars().map(|c| if c == ' ' { String::new() } else { c.to_string() }).collect();
        let refs: Vec<&str> = cells.iter().map(String::as_str).collect();
        regina_terminal::paths::find(&refs).into_iter().next().map(|(_, _, p, _)| p)
    }

    /// Opens the currently selected text in the in-app file browser (`sel-bar` Open button on mobile):
    /// if the path is already confirmed, returns its browse target immediately; if not yet checked,
    /// asks the core right away and queues `pending_browse`; if missing, sets a notice explaining why.
    fn browse_selection(&mut self, key: &str) -> Result<terminal::View, String> {
        let sel = terminal::selection_text(key);
        let Some(candidate) = Self::path_from_selection(&sel) else {
            return terminal::message(key, "clear-selection").map(|(v, _)| v);
        };
        let mut browse = String::new();
        let mut notice = String::new();
        match terminal::path_state(key, &candidate) {
            Some(regina_terminal::paths::PathState::Confirmed(info)) => {
                browse = terminal::browse_target_info(&info).unwrap_or_default();
            }
            Some(regina_terminal::paths::PathState::Missing) => {
                notice = format!("{candidate} is not there on the terminal's machine");
            }
            _ => {
                links_log::line(|| format!("{key}: mobile selection Open on {candidate:?}: asked now"));
                self.core.paths_ask(key, vec![candidate.clone()]);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                self.pending_open = Some((key.to_string(), candidate, until, true));
                self.take_path_answers(self.links_now);
            }
        }
        let (mut v, _) = terminal::message(key, "clear-selection")?;
        if v.browse.is_empty() && !browse.is_empty() {
            v.browse = browse;
        }
        if !notice.is_empty() {
            terminal::set_notice(&notice);
            v.notice = notice;
        }
        Ok(v)
    }

    /// Opens a confirmed path of `key`'s terminal in the file manager: the path itself on this
    /// computer, the File Manager Link (`sftp://…`) for another machine. Answers what to tell the
    /// person.
    fn open_file_link(&self, key: &str, info: &regina_terminal::paths::PathInfo) -> String {
        let Some(machine) = self.core.file_link_machine(key) else { return "No host for this terminal".into() };
        let parent = regina_app::file_links::parent(&info.abs);
        let opened = if machine.local {
            opener::open(&info.abs, &parent, info.dir)
        } else {
            let settings = terminal::file_link();
            let remote_abs = if info.dir { format!("{}/", info.abs.trim_end_matches('/')) } else { info.abs.clone() };
            regina_app::file_links::link(&settings, &machine, &remote_abs).and_then(|url| {
                let folder = regina_app::file_links::link(&settings, &machine, &format!("{}/", parent.trim_end_matches('/')))?;
                opener::open(&url, &folder, info.dir)
            })
        };
        links_log::line(|| format!("{key}: path {:?} (dir {}) on {} -> {opened:?}", info.abs, info.dir, if machine.local { "this computer".to_string() } else { format!("{machine:?}") }));
        match opened {
            Ok(target) => format!("Opening {target} in the file manager"),
            Err(e) => e,
        }
    }

    fn finish_transfers(&mut self) {
        for done in self.core.take_transfers() {
            if !done.notice.is_empty() {
                terminal::set_notice(&done.notice);
            }
            if let Some(file) = done.file {
                self.dl_ready.push(file);
            }
            if let Ok(text) = regina_app::transfer::quote_paths(&done.paste) {
                let _ = terminal::paste(&done.key, &text);
            }
        }
    }

    fn terminal_answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let key = arg_text(args, 0, source)?;
        let mut spans = terminal::sync::Spans::new();
        let answer = self.terminal_answer_with(store, source, args, &key, &mut spans);
        // The frame in it reaches the view now: the typing trace's key to presented, and this answer's time.
        terminal::sync::presented(&key, source, &spans);
        answer
    }

    fn terminal_answer_with(&mut self, store: &mut Store, source: &str, args: &[Value], key: &str, spans: &mut terminal::sync::Spans) -> Result<Answer, DataError> {
        let key = key.to_string();
        if source == "terminalUpload" {
            let picked = regina_app::transfer::parse_picked(&arg_text(args, 1, source)?);
            if picked.is_empty() {
                terminal::set_notice("Nothing to send");
                return terminal::frame(&key).map(|v| Answer::Now(term_frame(v, None))).map_err(DataError::Unavailable);
            }
            self.upload_job = Some(UploadJob { key: key.clone(), todo: picked });
            return self.upload_next();
        }
        if source == "terminalClipImage" {
            // `text`: the Paste of a host whose clipboard is Exact's (a phone, Windows, macOS): the data crate reads
            // none there, and Paste did nothing (the long-press menu's Paste on Android).
            let text_first = args.get(1).and_then(Value::as_str) == Some("text");
            self.clip_job = Some((key, text_first));
            return Ok(Answer::Later(
                modules::clipboard::read(&modules::clipboard::ReadOptions::default())
                    .map_err(|e| DataError::Unavailable(e.to_string()))?,
            ));
        }
        if source == "terminalDrop" {
            let handles = arg_text(args, 1, source)?;
            self.drop_job = Some(DropJob { key: key.clone(), todo: handles.split('\n').filter(|h| !h.is_empty()).map(str::to_string).collect(), paths: Vec::new() });
            return self.drop_next();
        }
        if source == "terminalFrame" {
            // The frame is asked on every tick and on the network's wake-up:
            // advance the clock so a request's answer, or output, is in it.
            terminal::sync::set_visible_primary(Some(key.clone()));
            store.observe_topic(wire::TOPIC_SCREEN);
            store.observe_topic(wire::TOPIC_NET);
            if let Some(now) = args.get(1).and_then(Value::as_number) {
                self.core.tick(now);
            }
            spans.mark("network drain");
            self.finish_transfers();
            spans.mark("transfers");
            // Only on the tick (after the view's clock starts), never on a key's answer; the viewport's
            // scan for paths waits for typing to pause (terminal::path_queries), as the work that reads
            // the scrollback does.
            if let Some(now) = args.get(1).and_then(Value::as_number).filter(|n| *n > 0.0) {
                self.poll_file_links(&key, now);
            }
            spans.mark("file links");
        }
        // Input (a key, the field, a canvas message, a paste) is drawn from the session's own
        // state; the output waiting is only queued (terminal::sync), before or after, never parsed here.
        let input = matches!(source, "terminalMessage" | "terminalKey" | "terminalField" | "terminalAccessory" | "terminalSend" | "terminalPaste");
        self.sync_terminal_with(&key, !input);
        spans.mark("attach and queue");
        let answer = if source == "terminalMessage" {
            // A tap on a link answers the address to open: a file path is resolved against this terminal's folder.
            let cwd = self.core.terminal_base(&key).cwd;
            (|| {
                let m = arg_text(args, 1, source)?;
                if m == "browse-selection" {
                    return self.browse_selection(&key).map(|v| term_frame(v, None)).map_err(DataError::Unavailable);
                }
                if let Some(r) = self.files_message(&key, &m) {
                    return r.map(|v| term_frame(v, None)).map_err(DataError::Unavailable);
                }
                // A double-tap or long-press selects: cancel any pending tap-to-browse.
                if m.starts_with("select ") {
                    self.pending_open = None;
                }
                // A Ctrl+click on a path not answered yet asks for it now; one that opened (or was found not
                // there) as the answer came is done, and says so.
                // A secondary click asks the same way, for the menu's Open in File Manager.
                if m.starts_with("context ") && !cfg!(any(target_os = "android", target_os = "ios")) {
                    self.ask_clicked_path(&key, &m);
                }
                if m.starts_with("open-at ") && !cfg!(any(target_os = "android", target_os = "ios")) {
                    if let Some(notice) = self.ask_clicked_path(&key, &m) {
                        return terminal::frame(&key)
                            .map(|mut v| {
                                v.notice = notice;
                                term_frame(v, None)
                            })
                            .map_err(DataError::Unavailable);
                    }
                }
                // On mobile (or a text-only grid's `tap-link`), a tap on a path that was not yet confirmed
                // in the frame asks the core right away and opens the in-app file browser once confirmed.
                let mobile_browse = if m.starts_with("tap-link ")
                    || (browse_in_app() && (m.starts_with("tap ") || m.starts_with("mouse release left ")))
                {
                    self.tap_mobile_path(&key, &m)
                } else {
                    None
                };
                terminal::message(&key, &m).map(|(mut v, open)| {
                    if v.browse.is_empty() {
                        if let Some(b) = mobile_browse {
                            v.browse = b;
                        }
                    }
                    if let Some(o) = &open {
                        links_log::line(|| format!("{key}: {:?} opens {o:?}", m.split(' ').next().unwrap_or_default()));
                    }
                    // A file path the core confirmed opens in the file manager (docs/file-links.md); a local
                    // `file:line` with an `editor` in settings.json still opens there at its line. A phone has no file
                    // manager: a tap on one opens the app's own file browser (docs/file-manager.md).
                    // An OSC 8 `file://host/path` link on a remote host is also matched against paths the core confirmed
                    // on this screen, so it opens via sftp:// (desktop) or the file browser (mobile) instead of failing.
                    let confirmed = open.as_deref().and_then(|o| {
                        if let Some(i) = terminal::path_info(&key, o) {
                            return Some((o.to_string(), i));
                        }
                        let rest = o.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &o[7..])?;
                        let slash = rest.find('/')?;
                        let decoded = opener::percent_decode(&rest[slash..]);
                        terminal::path_info(&key, &decoded).map(|i| (decoded, i))
                    });
                    let open = match confirmed {
                        Some((_, info)) if browse_in_app() => {
                            v.browse = terminal::browse_target_info(&info).unwrap_or_default();
                            None
                        }
                        Some((o, info)) => {
                            let local = self.core.file_link_machine(&key).is_some_and(|m| m.local);
                            if !(local && open_in_editor(&cwd, &o)) {
                                v.notice = self.open_file_link(&key, &info);
                                terminal::set_notice(&v.notice);
                            }
                            None
                        }
                        None => open.and_then(|o| if open_in_editor(&cwd, &o) { None } else { Some(resolve_link(&cwd, &o)) }),
                    };
                    // Remote localhost link auto-forwarding: on a real click of a localhost URL
                    // (`127.0.0.1`, `localhost`, `[::1]`, `0.0.0.0` with a port) in a REMOTE
                    // machine's terminal, automatically forward that port on 127.0.0.1 only and
                    // rewrite the URL before opening in the browser. Links from "This computer"
                    // (local) are left untouched.
                    let open = match open.filter(|o| !o.is_empty()) {
                        Some(o) => {
                            if let Some(link) = regina_client::forward::parse_localhost_url(&o) {
                                if let Some(machine) = self.core.file_link_machine(&key) {
                                    if !machine.local {
                                        if let Some(tk) = regina_app::TerminalKey::decode(&key) {
                                            let host_is_local = self
                                                .core
                                                .all_configs()
                                                .iter()
                                                .any(|h| h.id == tk.host && !h.local_socket.is_empty());
                                            let fwd = if machine.routed && !machine.machine_name.is_empty() {
                                                self.wire.forward_routed_machine(
                                                    &tk.host,
                                                    host_is_local,
                                                    &machine.machine_name,
                                                    link.port,
                                                    link.remote_host.as_deref(),
                                                )
                                            } else {
                                                self.wire.forward_localhost(
                                                    &tk.host,
                                                    link.port,
                                                    link.remote_host.as_deref(),
                                                )
                                            };
                                            match fwd {
                                                Ok(f) => {
                                                    let rewritten = link.rewrite(f.local_port);
                                                    if f.local_port != link.port {
                                                        v.notice = format!(
                                                            "Forwarded remote :{} to 127.0.0.1:{}",
                                                            link.port, f.local_port
                                                        );
                                                        terminal::set_notice(&v.notice);
                                                    }
                                                    links_log::line(|| {
                                                        format!(
                                                            "{key}: localhost forward :{} -> 127.0.0.1:{} (reused={})",
                                                            link.port, f.local_port, f.reused
                                                        )
                                                    });
                                                    Some(rewritten)
                                                }
                                                Err(e) => {
                                                    v.notice = e.to_string();
                                                    links_log::line(|| format!("{key}: localhost forward failed: {}", v.notice));
                                                    terminal::set_notice(&v.notice);
                                                    None
                                                }
                                            }
                                        } else {
                                            Some(o)
                                        }
                                    } else {
                                        Some(o)
                                    }
                                } else {
                                    Some(o)
                                }
                            } else {
                                Some(o)
                            }
                        }
                        None => None,
                    };
                    // Exact's Linux host has no shell for openURL (it journals "unsupported" and opens nothing):
                    // the desktop opens the URL itself there, and says so, or why it could not.
                    let open = match open.filter(|o| !o.is_empty()) {
                        Some(o) => match opener::open_url(&o) {
                            Some(opened) => {
                                match opened {
                                    Ok(target) => {
                                        if v.notice.is_empty() {
                                            v.notice = format!("Opening {target}");
                                            terminal::set_notice(&v.notice);
                                        }
                                    }
                                    Err(e) => {
                                        v.notice = e;
                                        terminal::set_notice(&v.notice);
                                    }
                                }
                                links_log::line(|| format!("{key}: {}", v.notice));
                                None
                            }
                            None => Some(o),
                        },
                        None => None,
                    };
                    term_frame(v, open)
                }).map_err(DataError::Unavailable)
            })()
        } else {
            terminal_source(source, args, answers_live()).unwrap_or_else(|| Err(DataError::UnknownSource(source.into())))
        };
        spans.mark(if input { "input and frame" } else { "frame" });
        self.sync_terminal(&key);
        spans.mark("attach and queue");
        answer.map(Answer::Now)
    }
}

/// What a live source asks for: `now` is its first argument (or second, for a
/// terminal or the switcher, whose first is what they show).
fn clock_of(source: &str, args: &[Value]) -> Option<f64> {
    match source {
        "home" | "hosts" | "diagnostics" | "logs" | "networkStatus" | "coreStatus" | "appUpdate" | "controlInbox" => Some(number(args, 0)),
        "machines" | "worktreeView" | "previousState" | "agentThemeRows" | "telegramLink" | "telegramGeneral" => Some(number(args, 1)),
        "telegramLive" => Some(number(args, 0)),
        "terminal" | "switcher" | "overview" | "tabPicture" | "paneLayout" | "paneFrames" | "gotoList" => Some(number(args, 1)),
        "fileList" | "fileView" => Some(number(args, 4)),
        "blocksState" => Some(number(args, 3)),
        _ => None,
    }
}

/// The terminal canvas's frame is a phone's (or a desktop development run's,
/// with `REGINA_NET_ON_HOST=1`): the bake must not compile one into the plan.
fn answers_here() -> bool {
    cfg!(any(target_os = "android", target_os = "ios")) || std::env::var_os("REGINA_NET_ON_HOST").is_some_and(|v| v == "1")
}

/// A running host answers the terminal's frame: a phone, and a desktop window
/// (Linux, Windows) drawing the GPU canvas. Not an Exact agent's drive, the
/// headless host `mobile/tests/run.sh` runs the screens on, which has no GPU
/// to draw it and shows the text rows instead, unless it asks for the frame
/// with `REGINA_NET_ON_HOST=1`.
fn answers_live() -> bool {
    answers_here() || std::env::var_os("EXACT_AGENT").is_none()
}

impl DataSource for Regina {
    fn grants(&self) -> &str {
        static GRANTS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        GRANTS.get_or_init(|| {
            "fs.read doc:/\nfs.read app:/data\nfs.write app:/data\nfs.read app:/cache\nfs.write app:/cache\nfs.read app:/tmp\nclipboard.read\nsecret.keep regina-hosts\nsecret.keep regina.hosts\nsecret.keep regina-headscale-auth\ndevice.camera purpose.camera\ndevice.notifications purpose.notifications".into()
        })
    }

    fn native(&self) -> Option<Native> {
        Some(self.native.clone())
    }

    fn query(&mut self, source: &str, args: &[Value]) -> Result<Value, DataError> {
        if let Some(answer) = terminal_source(source, args, false) {
            return answer;
        }
        if let Some(answer) = pure(source, args) {
            return answer;
        }
        if source == ENGINE {
            return engine();
        }
        // The old app's settings are read on this computer, never on the
        // build machine whose plan this is.
        if source == LEGACY_SETTINGS_SOURCE {
            return Err(DataError::DeferredAtBake {
                message: "the previous version's settings are read on this computer".into(),
                warning: false,
                fact: false,
            });
        }
        // A live source asked without a host (the bake, a unit test): not ready.
        placeholder(source).ok_or_else(|| DataError::Unavailable(format!("{source} is answered at run time")))
    }

    fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        // No unit of the server's sync work starts while an answer runs: it waits for one at most.
        let _answering = terminal::sync::Answering::new();
        // Every answer runs on the thread that draws typing: one longer than a frame is in the typing trace.
        let _timed = terminal::sync::MainStall::new(source, !TERMINAL_SOURCES.contains(&source));
        if TERMINAL_SOURCES.contains(&source) {
            return self.terminal_answer(store, source, args);
        }
        if source == "paneFrames" {
            return self.pane_frames(store, args);
        }
        if source == "downloadReady" {
            return self.download_ready();
        }
        if source == "themeBackgroundPrune" {
            return Ok(Answer::Now(background_prune(&texts(args, 0))));
        }
        if source == "themeBackgroundCheck" {
            // A picked file is Exact's copy under app:/tmp, read through Exact's storage (`parse` checks its bytes).
            let path = text(args, 0);
            if path.starts_with("app:/") {
                return Ok(Answer::Later(storage::request("fs.readFile", json!({"path": path}))));
            }
            return Ok(Answer::Now(background_check(&path)));
        }
        if let Some(answer) = pure(source, args) {
            return answer.map(Answer::Now);
        }
        if desk::is_source(source) {
            return desk::answer(source, args).unwrap_or_else(|| Err(DataError::UnknownSource(source.into()))).map(Answer::Now);
        }
        if tray::is_source(source) {
            return tray::answer(source, args).unwrap_or_else(|| Err(DataError::UnknownSource(source.into()))).map(Answer::Now);
        }
        if source == ENGINE {
            return engine().map(Answer::Now);
        }
        if source == LEGACY_SETTINGS_SOURCE {
            return Ok(Answer::Now(legacy_settings()));
        }
        if clock_of(source, args) == Some(0.0) {
            return placeholder(source).map(Answer::Now).ok_or_else(|| DataError::UnknownSource(source.into()));
        }
        if !self.core.loaded && Self::needs_hosts(source) {
            return Ok(Answer::Later(storage::request("fs.readFile", json!({"path": HOSTS_FILE}))));
        }
        self.live(store, source, args)
    }

    fn parse(&mut self, store: &mut Store, source: &str, args: &[Value], outcome: Outcome) -> Result<Answer, DataError> {
        if source == "downloadReady" {
            return self.download_written(outcome);
        }
        // The clipboard's own reply (the first step of a pasted image); its file read, the second, answers like an upload.
        if source == "terminalClipImage" && self.upload_job.is_none() {
            return self.clipboard_read(&outcome);
        }
        let result = storage::response(outcome);
        if source == "terminalUpload" || source == "terminalClipImage" {
            return self.uploaded(result);
        }
        if source == "themeBackgroundCheck" {
            let dir = regina_app::settings_file::app_dir().join("backgrounds");
            return Ok(Answer::Now(match regina_app::transfer::picked_bytes(result.map(|v| v.to_string())) {
                Ok(b) => match background::prepare_bytes(&b, &dir) {
                    Ok(p) => ok(p.to_string_lossy().into_owned()),
                    Err(e) => refused(e),
                },
                Err(e) => refused(format!("Cannot read the picked file: {e}.")),
            }));
        }
        if source == "terminalDrop" {
            if let Some(job) = self.drop_job.as_mut() {
                let handle = if job.todo.is_empty() { String::new() } else { job.todo.remove(0) };
                match result.ok().and_then(|v| v.as_str().map(str::to_string)) {
                    Some(path) => job.paths.push(path),
                    None => terminal::set_notice(&format!("Couldn't read the dropped file {handle}")),
                }
            }
            return self.drop_next();
        }
        if source == "exportDiagnostics" {
            return Ok(Answer::Now(match result {
                Ok(_) => ok(REPORT_FILE),
                Err(e) => refused(format!("Could not write the report: {e}")),
            }));
        }
        let key = request_key(source, args);
        if let Some(i) = self.pending.iter().position(|(k, _)| *k == key) {
            let (_, value) = self.pending.remove(i);
            // The hosts file was written, or could not be (no storage in a
            // drive): the change stands in memory and the next change writes again.
            if result.is_err() {
                self.core.hosts_dirty = true;
            }
            return Ok(Answer::Now(value));
        }
        if !self.core.loaded {
            // The hosts file's read: absent on a first launch, unreadable in a drive without storage.
            let hosts = result.ok().and_then(|r| {
                let b64 = r.get("base64")?.as_str()?.to_string();
                decode_base64(&b64)
            });
            let secrets = store.get(SECRET).map(str::to_string);
            self.core.load(hosts.as_deref(), secrets.as_deref());
            // One host store now: what a build before the integration kept in
            // the transport's own secret moves here, then the old one goes.
            if !self.migrated {
                self.migrated = true;
                // An unreadable one is left as it is (never written, never
                // read again): nothing in it could be moved.
                let parsed = store.get(LEGACY_SECRET).and_then(|s| serde_json::from_str::<Vec<regina_client::Host>>(s).ok());
                if let Some(legacy) = parsed {
                    let hosts: Vec<LegacyHost> = legacy
                        .into_iter()
                        .map(|h| LegacyHost {
                            name: h.name,
                            address: h.address,
                            tcp_address: h.tcp_address,
                            cert_pin: h.cert_pin,
                            token: h.token,
                            core_id: h.core_id,
                            // A transport store kept the direct routes only.
                            ..Default::default()
                        })
                        .collect();
                    self.core.import_legacy(&hosts);
                    // The old secret goes once the one store is written
                    // (persist), even when every host in it was already
                    // paired here: its tokens must not outlive the move. A
                    // failed write keeps it for the next launch.
                    self.legacy_forget = true;
                    self.core.secrets_dirty = true;
                }
            }
            // The previous (desktop) app's machines, and its core on this
            // computer: this computer only (a phone has none of it). What is
            // left out is in the log with its reason; the counts are the report.
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Some(at) = old_locations() {
                let mut old = regina_app::legacy::OldStore::read(&at);
                // The old app started its core when none answered: so does this
                // one, when this computer has had a core (its state is there), a
                // `regina-core` is installed, and the person did not remove the
                // host. `regina-core server start` is the core's own idempotent
                // start (it takes its own lock and detaches).
                // A computer with no host at all and a core installed starts it too: it is
                // how a desktop works with nothing set up (Settings > General offers the
                // install when there is none).
                let fresh = self.core.all_configs().is_empty();
                if old.local_socket.is_none() && !self.core.local_removed() && (old.had_core() || fresh) && start_core() {
                    old = regina_app::legacy::OldStore::read(&at);
                }
                if self.core.wants_old_import() {
                    let report = self.core.import_old_store(&old);
                    if report.imported > 0 {
                        self.core.secrets_dirty = true;
                    }
                }
                // This computer's own core on every launch, not only the first:
                // `rgn` starts it and stops it, so a core that answers later is
                // picked up here. A person who removed it is not given it back
                // (`remove_host` remembers that), and a host already listed for
                // this core or this socket is never touched.
                if let Some((socket, id)) = regina_app::legacy::local_core(&old) {
                    self.core.ensure_local_core(&socket, id.as_deref());
                }
                self.sync_core_hosts_on_load(&at);
            }
        }
        self.live(store, source, args)
    }
}

const ENGINE: &str = "engine";

/// The terminal engine's proof of life, run by the libghostty-vt linked into
/// this binary. Only a phone answers it: the bake would otherwise compile the
/// build machine's answer into the plan (mobile/README.md), so off Android and
/// iOS it is deferred and About shows the engine's name alone.
fn engine() -> Result<Value, DataError> {
    if !cfg!(any(target_os = "android", target_os = "ios")) {
        return Err(DataError::DeferredAtBake {
            message: "the engine check runs on the device".into(),
            warning: false,
            fact: false,
        });
    }
    Ok(Value::str(&match regina_vt::proof_of_life(48, 12) {
        Ok(grid) => format!("libghostty-vt, {}x{} grid drawn on this device", grid.cols, grid.rows),
        Err(e) => format!("libghostty-vt failed on this device: {e}"),
    }))
}

/// Names a request, to find its held reply when its write lands.
fn request_key(source: &str, args: &[Value]) -> String {
    format!("{source}{args:?}")
}

/// Standard base64 (the storage reply's encoding of a file's bytes).
fn decode_base64(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    /// A downloaded file is written for the share sheet in pieces: the folder, a write, appends, then its path.
    #[test]
    fn a_downloaded_file_is_written_in_pieces_then_named_for_the_share_sheet() {
        use exact_runner::{Answer, DataSource, Outcome};
        let mut r = super::Regina::default();
        let reply = || Outcome::Storage(br#"{"version":1,"result":null}"#.to_vec());
        // Nothing waits: an empty list, and nothing is asked.
        assert!(matches!(r.download_ready(), Ok(Answer::Now(super::Value::List(l))) if l.is_empty()));
        r.dl_ready.push(("big.bin".into(), vec![7; (super::DL_PIECE * 2) + 5]));
        let mut asked = 0;
        let mut answer = r.download_ready().unwrap();
        while let Answer::Later(_) = answer {
            asked += 1;
            assert!(asked < 20, "the chain never ends");
            answer = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        }
        // The folder, then three pieces.
        assert_eq!(asked, 4);
        let super::Value::List(l) = (match answer { Answer::Now(v) => v, _ => unreachable!() }) else { panic!("a list") };
        assert_eq!(l.len(), 4);
        assert_eq!(l[0].as_str(), Some("app:/cache/dl/big.bin"));
        assert_eq!(l[1].as_str(), Some("big.bin"));
        assert_eq!(l[3].as_str(), Some("share"));
        // An empty file is written once, after the previous download is removed; the file browser's Open names it to open.
        r.dl_ready.push(("empty.txt".into(), vec![]));
        r.dl_open.push("empty.txt".into());
        let mut asked = Vec::new();
        let mut answer = r.download_ready().unwrap();
        while let Answer::Later(req) = answer {
            asked.push(String::from_utf8_lossy(req.storage.as_deref().unwrap_or_default()).into_owned());
            answer = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        }
        assert_eq!(asked.len(), 3);
        assert!(asked[1].contains("fs.rm") && asked[1].contains("big.bin"), "{asked:?}");
        let super::Value::List(l) = (match answer { Answer::Now(v) => v, _ => unreachable!() }) else { panic!("a list") };
        assert_eq!(l[3].as_str(), Some("open"));
        assert!(r.dl_open.is_empty());
        // Open of a file that holds a program (whatever its name) goes to the share sheet, never to the system's opener.
        r.dl_ready.push(("report.pdf".into(), b"\x7fELF\x02\x01".to_vec()));
        r.dl_open.push("report.pdf".into());
        let mut answer = r.download_ready().unwrap();
        while let Answer::Later(_) = answer {
            answer = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        }
        let super::Value::List(l) = (match answer { Answer::Now(v) => v, _ => unreachable!() }) else { panic!("a list") };
        assert_eq!(l[3].as_str(), Some("share"));
        assert!(r.dl_open.is_empty());
        // A video requested by the embedded media viewer is returned with mode "video" so `<video>` plays it inline.
        r.dl_ready.push(("clip.mp4".into(), b"\x00\x00\x00\x18ftypmp42".to_vec()));
        r.dl_video.push("clip.mp4".into());
        let mut answer = r.download_ready().unwrap();
        while let Answer::Later(_) = answer {
            answer = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        }
        let super::Value::List(l) = (match answer { Answer::Now(v) => v, _ => unreachable!() }) else { panic!("a list") };
        assert_eq!(l[0].as_str(), Some("app:/cache/dl/clip.mp4"));
        assert_eq!(l[3].as_str(), Some("video"));
        assert!(r.dl_video.is_empty());
        // A refused write ends the file with a notice, and nothing is shared.
        r.dl_ready.push(("nope.bin".into(), vec![1, 2, 3]));
        let _ = r.download_ready().unwrap();
        let _ = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        let _ = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], reply()).unwrap();
        let refused = Outcome::Storage(br#"{"version":1,"error":"disk full"}"#.to_vec());
        let end = DataSource::parse(&mut r, &mut exact_runner::Store::default(), "downloadReady", &[], refused).unwrap();
        assert!(matches!(end, Answer::Now(super::Value::List(l)) if l.is_empty()));
        assert!(r.dl_out.is_none());
    }

    #[test]
    fn the_desktop_sidebar_nests_worktrees_and_shows_branch_counts_and_logos_the_phone_keeps_its_order() {
        let mut core = super::AppCore::default();
        core.set_demo(true);
        let t0 = 1_800_007_200_000.0;
        core.tick(t0);
        core.tick(t0 + 1_000.0);
        let q = super::HomeQuery::default();
        // The desktop asks for the visible spaces' git; the answers land on the next ticks.
        let v = core.home(&q);
        core.set_git_visible(super::git_visible(&v.hosts, &q.collapsed));
        core.set_icon_visible(super::icon_visible(&v.hosts, &q.collapsed));
        for i in 2..8 {
            core.tick(t0 + 1_000.0 * f64::from(i));
        }
        let v = core.home(&q);
        let host = |id: &str| v.hosts.iter().find(|h| h.id == id).unwrap().workspaces.clone();
        // staging-1: the infra worktree is drawn under api (its main checkout), nothing moved in the document.
        let desk: Vec<(String, String)> = super::sections(host("demostaging"), true).into_iter().map(|s| (s.name, s.tree)).collect();
        assert_eq!(
            desk,
            [("api", ""), ("tls-rotation", "\u{2514}\u{2500}"), ("deploys", ""), ("agents", "")].map(|(a, b)| (a.to_string(), b.to_string()))
        );
        let phone: Vec<String> = super::sections(host("demostaging"), false).into_iter().map(|s| s.name).collect();
        assert_eq!(phone, ["api", "deploys", "tls-rotation", "agents"]);
        // The studio: the branch when it says more than the name, and the counts.
        let studio = super::sections(host("demostudio"), true);
        let sf = studio.iter().find(|s| s.name == "storefront").unwrap();
        assert_eq!((sf.note.as_str(), sf.ahead, sf.behind), ("checkout-v2", 2.0, 0.0));
        let ds = studio.iter().find(|s| s.name == "design-system").unwrap();
        assert_eq!((ds.note.as_str(), ds.behind), ("", 213.0));
        // Not a repo: the folder note as before.
        let deploys = super::sections(host("demostaging"), true).into_iter().find(|s| s.name == "deploys").unwrap();
        assert_eq!((deploys.ahead, deploys.behind), (0.0, 0.0));
        // The rows carry 0.1.27's logos: Antigravity a picture, OpenCode a glyph, a shell no agent.
        let rows: Vec<_> = super::sections(host("demostaging"), true).into_iter().flat_map(|s| s.rows).collect();
        let agy = rows.iter().find(|r| r.title == "Antigravity").unwrap();
        assert_eq!((agy.logo.as_str(), agy.logo_tint, agy.agent), ("antigravity.svg", false, true));
        let oc = rows.iter().find(|r| r.title == "OpenCode").unwrap();
        assert_eq!((oc.logo.as_str(), oc.logo_tint), ("opencode.svg", true));
        assert!(rows.iter().filter(|r| r.logo == "shell.svg").all(|r| !r.agent));
        // A folded machine's spaces are not read.
        let folded = super::git_visible(&v.hosts, &["host-demostudio".to_string()]);
        assert!(folded.iter().all(|(h, _)| h != "demostudio") && !folded.is_empty());
        // The project icons: storefront's in place of its letter, none for deploys (its letter stays);
        // a folded machine's are not read either.
        assert!(sf.icon.starts_with("data:image/svg+xml;base64,"), "{}", sf.icon);
        assert_eq!(deploys.icon, "");
        let folded = super::icon_visible(&v.hosts, &["host-demostudio".to_string()]);
        assert!(folded.iter().all(|(h, _)| h != "demostudio") && folded.iter().any(|(h, w)| h == "demostaging" && w == "deploys"));
    }

    #[test]
    fn a_space_avatar_has_a_stable_colour_a_letter_and_a_note_that_adds_to_its_name() {
        // One of the old app's six hues, the same every time for one key, and not one hue for every key.
        let tint = super::space_tint("demostudio~storefront");
        assert_eq!(tint, super::space_tint("demostudio~storefront"));
        assert!(super::SPACE_TINTS.contains(&tint));
        let tints: std::collections::HashSet<_> = (0..24).map(|i| super::space_tint(&format!("h~space-{i}"))).collect();
        assert!(tints.len() >= 4, "{tints:?}");
        // The letter is the name's first character upper-cased; an emoji stays whole.
        assert_eq!(super::space_letter("ft-claude"), "F");
        assert_eq!(super::space_letter("  work"), "W");
        assert_eq!(super::space_letter("\u{1F680} launch"), "\u{1F680}");
        assert_eq!(super::space_letter(""), "?");
        // The note: the folder when it says more than the name, the machine first when there is one.
        assert_eq!(super::space_note("FT Claude", "", "/home/pe/leverage-executor"), "leverage-executor");
        assert_eq!(super::space_note("leverage-executor", "", "/home/pe/leverage-executor/"), "");
        assert_eq!(super::space_note("api", "vps", "/srv/api"), "vps");
        assert_eq!(super::space_note("web", "vps", "/srv/site"), "vps \u{b7} site");
        assert_eq!(super::space_note("web", "", "~"), "");
        assert_eq!(super::space_note("web", "", ""), "");
    }

    #[test]
    fn a_link_a_terminal_printed_opens_as_a_url_or_a_file_that_exists() {
        let dir = std::env::temp_dir().join(format!("regina-links-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main rs.txt"), "x").unwrap();
        std::fs::write(dir.join("src/main.rs"), "x").unwrap();
        let cwd = std::fs::canonicalize(&dir).unwrap().to_string_lossy().to_string();
        // A URL, an editor link and an e-mail open as they are.
        assert_eq!(super::resolve_link(&cwd, "https://example.com/a?b=1"), "https://example.com/a?b=1");
        assert_eq!(super::resolve_link(&cwd, "cursor://vscode-remote/ssh/h/a.rs"), "cursor://vscode-remote/ssh/h/a.rs");
        assert_eq!(super::resolve_link(&cwd, "mailto:a@b.example"), "mailto:a@b.example");
        // A path that exists here: relative to the terminal's folder, with or without a line and column.
        let want = format!("file://{}/src/main.rs", cwd);
        assert_eq!(super::resolve_link(&cwd, "src/main.rs"), want);
        assert_eq!(super::resolve_link(&cwd, "src/main.rs:12"), want);
        assert_eq!(super::resolve_link(&cwd, "./src/main.rs:12:3"), want.clone());
        assert_eq!(super::resolve_link(&cwd, &format!("{cwd}/src/main.rs:7-9")), want);
        // The address is percent-encoded.
        assert!(super::resolve_link(&cwd, "src/main rs.txt").ends_with("/src/main%20rs.txt"));
        // A path that is not here, or a relative one with no folder to start from, opens nothing.
        assert_eq!(super::resolve_link(&cwd, "src/missing.rs:3"), "");
        assert_eq!(super::resolve_link("", "src/main.rs"), "");
        assert_eq!(super::resolve_link("remote:folder", "src/main.rs"), "");
        // The place a link points at: a line, a column, the first line of a range, none.
        let at = |link: &str| super::link_file(&cwd, link).map(|(_, l, c)| (l, c));
        assert_eq!(at("src/main.rs"), Some((None, None)));
        assert_eq!(at("src/main.rs:12"), Some((Some(12), None)));
        assert_eq!(at("./src/main.rs:12:3"), Some((Some(12), Some(3))));
        assert_eq!(at("src/main.rs:7-9"), Some((Some(7), None)));
        assert_eq!(at("src/missing.rs:3"), None);
        assert_eq!(super::editor_command("code -g {path}:{line}:{column}", "/a/b.rs", 12, 1), Some(vec!["code".into(), "-g".into(), "/a/b.rs:12:1".into()]));
        assert_eq!(super::editor_command("nvim +{line} {path}", "/a/b.rs", 7, 3), Some(vec!["nvim".into(), "+7".into(), "/a/b.rs".into()]));
        assert_eq!(super::editor_command("gedit {path}", "/a/b.rs", 7, 1), None, "no {{line}}: it cannot jump, the file opens as before");
        assert_eq!(super::editor_command("", "/a/b.rs", 7, 1), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(decode_base64("eyJhIjoxfQ==").as_deref(), Some("{\"a\":1}"));
        assert_eq!(decode_base64("").as_deref(), Some(""));
        assert_eq!(decode_base64("*"), None);
    }

    #[test]
    fn pure_sources_answer_and_live_ones_wait_for_the_clock() {
        let mut r = Regina::default();
        let Value::List(themes) = r.query("themes", &[]).unwrap() else { panic!() };
        assert!(themes.len() >= 8);
        let Value::List(hits) = r.query("settingsSearch", &[Value::str("quic")]).unwrap() else { panic!() };
        assert_eq!(hits.len(), 1);
        let fp = regina_app::mock::MOCK_CERT;
        let check = r
            .query("checkManual", &[Value::str("studio.local"), Value::str(""), Value::str(fp), Value::str("test-token-0123456789"), Value::str("")])
            .unwrap();
        assert!(Check::from_value(&check).unwrap().ok);
        // No trust on first use: the form wants the fingerprint.
        let unpinned = Check::from_value(
            &r.query("checkManual", &[Value::str("studio.local"), Value::str(""), Value::str(""), Value::str("test-token-0123456789"), Value::str("")])
                .unwrap(),
        )
        .unwrap();
        assert!(!unpinned.ok && unpinned.fingerprint == pairing::FINGERPRINT_NEEDED);
        let bad = Pairing::from_value(&r.query("parsePairing", &[Value::str("http://x")]).unwrap()).unwrap();
        assert!(!bad.ok && bad.error.contains("not a Regina pairing code"));
        // At now == 0 (the bake, the first frame) home is a placeholder and reads nothing.
        let home = Home::from_value(&r.query("home", &[Value::Number(0.0)]).unwrap()).unwrap();
        assert!(!home.ready);
        assert!(!r.core.loaded);
    }

    #[test]
    fn pairing_codes_are_read_by_regina_clients_own_parser() {
        let fp = regina_app::mock::MOCK_CERT;
        let tok = "shared-test-token-0123456789";
        let code = format!("regina://pair?v=1&n=Mini&id=c0ffee&q=mini.local%3A4433&t=mini.local%3A4434&pin={fp}&tok={tok}");
        let p = WireParser.parse(&code).unwrap();
        assert_eq!((p.address.as_str(), p.port, p.tcp_address.as_str()), ("mini.local", 4433, "mini.local:4434"));
        assert_eq!((p.name.as_str(), p.core_id.as_str(), p.cert_sha256.as_str(), p.token.as_str()), ("Mini", "c0ffee", fp, tok));
        // A deep link arrives as its path.
        let link = WireParser.parse(&code.replacen("regina://pair", "/pair", 1)).unwrap();
        assert_eq!(link, p);
        // The core's refusals: a one-time secret, no pin, a short token.
        assert!(WireParser.parse(&code.replacen("&tok=", "&s=", 1)).is_err());
        assert!(WireParser.parse(&code.replacen(&format!("&pin={fp}"), "", 1)).is_err());
        assert!(WireParser.parse(&code.replacen(tok, "short", 1)).is_err());
        assert!(WireParser.parse("https://example.com").is_err());
        // The parsePairing source shows no token.
        let shown = Regina::default().query("parsePairing", &[Value::str(&code)]).unwrap();
        assert!(!format!("{shown:?}").contains(tok));
        // The dependency-free parser in regina-app agrees with it.
        assert_eq!(pairing::parse_payload(&code).unwrap(), p);
    }

    /// 0.1.39 sent one scanned code to pairPayload thousands of times a second
    /// and each pairing hung up the dial the one before had started, so the
    /// host never connected. The same pairing asked again at once is answered
    /// as before and runs nothing; a removed host pairs again.
    #[test]
    fn the_same_pairing_asked_again_at_once_is_not_run_again() {
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        r.core.load(None, None);
        r.core.set_demo(true);
        let mut ask = |r: &mut Regina, source: &str, args: &[Value]| {
            let mut answer = r.answer(&mut store, source, args).unwrap();
            for _ in 0..4 {
                match answer {
                    Answer::Now(v) => return v,
                    // The hosts file is written, then the held reply lands.
                    Answer::Later(_) => {
                        answer = DataSource::parse(r, &mut store, source, args, Outcome::Storage(b"{}".to_vec())).unwrap()
                    }
                }
            }
            panic!("{source} kept answering later");
        };
        let fp = regina_app::mock::MOCK_CERT;
        let code = format!("regina://pair?v=1&n=Lab&q=lab.local%3A4433&pin={fp}&tok=shared-test-token-0123456789");
        let pair = [Value::str(&code), Value::Bool(false), Value::Bool(true)];
        let first = Reply::from_value(&ask(&mut r, "pairPayload", &pair)).unwrap();
        assert!(first.ok && first.id == "h1", "{first:?}");
        let state = |r: &Regina| r.core.host_rows().into_iter().find(|h| h.id == "h1").unwrap().state_kind;
        assert_eq!(state(&r), "connecting");
        let logs = r.core.logs().len();
        for _ in 0..50 {
            let again = Reply::from_value(&ask(&mut r, "pairPayload", &pair)).unwrap();
            assert_eq!((again.ok, again.id.as_str()), (true, "h1"));
        }
        // Nothing ran: no re-pair, no hang-up, the first dial goes on.
        assert_eq!(r.core.logs().len(), logs, "{:?}", r.core.logs());
        assert_eq!(state(&r), "connecting");
        assert_eq!(r.core.paired().len(), 1);
        // A Replace after a refusal is another request, and runs (the same pin: nothing to replace).
        let replace = [Value::str(&code), Value::Bool(true), Value::Bool(true)];
        assert!(Reply::from_value(&ask(&mut r, "pairPayload", &replace)).unwrap().ok);
        assert_eq!(state(&r), "connecting", "the same code replaced keeps the dial too");
        // Removed, then paired again with the same code: a new host.
        assert!(Reply::from_value(&ask(&mut r, "removeHost", &[Value::str("h1")])).unwrap().ok);
        let again = Reply::from_value(&ask(&mut r, "pairPayload", &pair)).unwrap();
        assert!(again.ok && again.id == "h2", "{again:?}");
        assert_eq!(r.core.paired().len(), 1);
        // The window: the same key later than PAIR_REPEAT runs again.
        let now = std::time::Instant::now();
        let recent = RecentPair { key: "k".into(), at: now, answer: ok("h1") };
        assert!(recent.repeat("k", now + PAIR_REPEAT / 2).is_some());
        assert!(recent.repeat("k", now + PAIR_REPEAT).is_none());
        assert!(recent.repeat("other", now).is_none());
        assert_ne!(pair_key("pairPayload", &pair), pair_key("pairPayload", &replace));
    }

    fn deferred(r: Result<Value, DataError>) -> bool {
        matches!(r, Err(DataError::DeferredAtBake { warning: false, .. }))
    }

    fn rows(v: &Value) -> Vec<String> {
        let f = regina_terminal::regina_frame::Frame::decode(&TermFrame::from_value(v).unwrap().frame).unwrap();
        (0..f.rows).map(|r| f.row_text(r)).collect()
    }

    /// The lanes' sources reach their own module through `query`, the only
    /// way the bake (on the build machine) asks them.
    #[test]
    fn every_source_reaches_its_own_module() {
        let mut r = Regina::default();
        // Off a phone the canvas's frame defers, never bakes...
        assert!(deferred(r.query("terminalFrame", &[Value::str("lib-test"), Value::Number(1.0)])));
        // ...while its mutations answer anywhere (a key nothing knows: the preview).
        let sent = r.query("terminalField", &[Value::str("lib-test"), Value::str("\u{200B}x"), Value::Bool(false)]).unwrap();
        assert!(TermFrame::from_value(&sent).unwrap().preview);
        terminal::detach("lib-test");
        assert!(matches!(r.query("terminalField", &[]), Err(DataError::BadArguments(_))));
        // The screens' own sources still answer as before.
        assert!(matches!(r.query("themes", &[]), Ok(Value::List(_))));
        assert!(matches!(r.query("nothing", &[]), Err(DataError::Unavailable(_))));
        // No name is claimed by two lanes, and the network module has none of
        // its own any more: the one host store and the client are AppCore's.
        for &s in TERMINAL_SOURCES {
            assert!(pure(s, &[]).is_none() && placeholder(s).is_none(), "{s}");
            assert!(terminal_source(s, &[], false).is_some(), "{s}");
        }
        for s in ["reginaNet", "reginaPair", "reginaInput", "reginaAddHost"] {
            assert!(
                terminal_source(s, &[], false).is_none() && pure(s, &[]).is_none() && placeholder(s).is_none(),
                "{s} is still a source"
            );
        }
    }

    /// The client is linked: a paired host dials the real network, and the
    /// framed terminal asks the canvas's session, not a stub.
    #[test]
    fn the_app_links_the_real_client() {
        let r = Regina::default();
        assert_eq!(r.core.kind(), "regina-client");
        let grants = r.grants();
        assert!(grants.contains("secret.keep regina-hosts"), "{grants}");
        // The old store is readable once, to move its hosts, and never written.
        assert!(grants.contains("secret.keep regina.hosts"), "{grants}");
        assert!(grants.contains("secret.keep regina-headscale-auth"), "{grants}");
    }

    #[test]
    fn network_sources_validate_urls_and_default_to_embedded() {
        let mut r = Regina::default();
        let ok_url = r.query("checkHeadscaleUrl", &[Value::str("https://hs.example.com")]).unwrap();
        assert_eq!(ok_url.as_str(), Some(""));
        let bad_url = r.query("checkHeadscaleUrl", &[Value::str("http://public.example.com")]).unwrap();
        assert!(!bad_url.as_str().unwrap_or_default().is_empty());

        let snap = r.query("networkStatus", &[Value::Number(0.0)]).unwrap();
        let state = NetworkState::from_value(&snap).unwrap();
        assert_eq!(state.mode, "embedded");
        assert_eq!(state.embedded_state, "unconfigured");
    }

    /// A Demo Mode terminal on the canvas: the field's typing reaches the
    /// mock shell through AppCore, and its screen comes back into the
    /// canvas's session (frame rows, not the local preview).
    #[test]
    fn a_backend_terminal_is_drawn_by_the_canvas_and_takes_its_typing() {
        let key = "demoair~2";
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        let mut ask = |r: &mut Regina, source: &str, args: &[Value]| match r.answer(&mut store, source, args).unwrap() {
            Answer::Now(v) => v,
            _ => panic!("{source} answered later"),
        };
        // Asked before the hosts are loaded (the first frame): the preview,
        // which the backend's terminal replaces once AppCore knows the key.
        let early = ask(&mut r, "terminalMessage", &[Value::str(key), Value::str("size 60 20 10 20")]);
        assert!(TermFrame::from_value(&early).unwrap().preview);
        r.core.load(None, None);
        r.core.set_demo(true);
        r.core.tick(1_800_000_000_000.0);
        r.core.tick(1_800_000_001_000.0);
        r.core.attach(key, 60, 20).unwrap();
        let frame = ask(&mut r, "terminalMessage", &[Value::str(key), Value::str("size 60 20 10 20")]);
        assert!(!TermFrame::from_value(&frame).unwrap().preview, "the preview, not the backend's terminal");
        let z = regina_terminal::field::SENTINEL;
        ask(&mut r, "terminalField", &[Value::str(key), Value::str(&format!("{z}echo merged-lanes")), Value::Bool(false)]);
        ask(&mut r, "terminalKey", &[Value::str(key), Value::str("Enter"), Value::str("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)]);
        // What AppCore's shell printed, as the canvas draws it.
        let text = r.core.terminal(key).screen.text();
        assert!(text.contains("\nmerged-lanes\n"), "the typing never reached the shell: {text}");
        let shown = rows(&terminal::frame(key).map(|v| term_frame(v, None)).unwrap());
        assert!(shown.iter().any(|l| l == "merged-lanes"), "{shown:#?}");
        assert!(shown.iter().any(|l| l.ends_with("echo merged-lanes")), "{shown:#?}");
        // A resize from the canvas reaches the backend.
        ask(&mut r, "terminalMessage", &[Value::str(key), Value::str("size 50 15 10 20")]);
        assert_eq!(r.core.terminal(key).screen.cols, 50);
        terminal::detach(key);
    }

    #[test]
    fn a_screen_is_written_as_vt_without_its_control_characters() {
        use regina_app::screen::Run;
        let s = Screen {
            cols: 20,
            rows: 3,
            lines: vec![vec![Run::fg("ok", 2).bold(), Run::plain(" \x1b]52;c;x\x07done")], vec![Run::plain("$ ")]],
            cursor: Some((2, 1)),
        };
        let vt = String::from_utf8(screen_vt(&s)).unwrap();
        assert!(vt.starts_with("\x1b[0m\x1b[H\x1b[2J\x1b[3J\x1b[0;1;32mok\x1b[0m ]52;c;xdone\r\n\x1b[0m$ "), "{vt:?}");
        assert!(!vt.contains('\x07') && vt.matches('\x1b').count() == 10, "{vt:?}");
        assert!(vt.ends_with("\r\x1b[2C\x1b[?25h"), "{vt:?}");
        let hidden = screen_vt(&Screen { cursor: None, ..s });
        assert!(hidden.ends_with(b"\x1b[?25l"));
    }
    /// The terminal is blank in a real Linux window unless `EXACT_GPU_RENDER=1` is in the environment (Exact's
    /// Windows window sets it, its Linux window does not): the headless drives that draw the text rows never
    /// showed it, so this checks what a window's run sets.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_window_turns_the_gpu_canvases_on_and_finds_the_assets_beside_the_host() {
        use std::path::Path;
        let none = |_: &str| false;
        let dir = std::env::temp_dir().join(format!("regina-window-env-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        let bare = std::env::temp_dir().join(format!("regina-window-bare-{}", std::process::id()));
        std::fs::create_dir_all(&bare).unwrap();
        // A window: the canvases on, and the assets folder beside the host.
        assert_eq!(
            super::window_env(&none, Some(dir.as_path())),
            vec![("EXACT_GPU_RENDER", "1".to_string()), ("EXACT_ASSETS", dir.display().to_string())]
        );
        // No assets folder beside the host: the canvases only.
        assert_eq!(super::window_env(&none, Some(bare.as_path())), vec![("EXACT_GPU_RENDER", "1".to_string())]);
        assert_eq!(super::window_env(&none, None), vec![("EXACT_GPU_RENDER", "1".to_string())]);
        // What the person (or the launcher) already set is kept.
        let has = |k: &str| k == "EXACT_GPU_RENDER" || k == "EXACT_ASSETS";
        assert!(super::window_env(&has, Some(dir.as_path())).is_empty());
        // An Exact agent draws the text rows: no canvases for it.
        let agent = |k: &str| k == "EXACT_AGENT";
        assert_eq!(super::window_env(&agent, Some(Path::new("/nonexistent"))), Vec::<(&str, String)>::new());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&bare).ok();
    }

    #[test]
    fn a_mobile_tap_on_an_unconfirmed_path_asks_and_opens_the_file_browser_once_confirmed() {
        let key = "demoair~3";
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        r.core.load(None, None);
        r.core.set_demo(true);
        let t0 = 1_800_000_000_000.0;
        r.core.tick(t0);
        r.core.tick(t0 + 1_000.0);
        r.core.attach(key, 60, 10).unwrap();
        let _ = r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("size 60 10 10 20")]).unwrap();
        let z = regina_terminal::field::SENTINEL;
        for cmd in ["clear", "echo /home/dev/code/marketing/README.md ~/notes"] {
            let _ = r.answer(&mut store, "terminalField", &[Value::str(key), Value::str(&format!("{z}{cmd}")), Value::Bool(false)]).unwrap();
            let _ = r.answer(&mut store, "terminalKey", &[Value::str(key), Value::str("Enter"), Value::str("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)]).unwrap();
        }
        // Row 1 holds `/home/dev/code/marketing/README.md ~/notes`.
        // Tap before any background poll has confirmed it: asks the core at once.
        let first = match r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("tap-link 5 1")]).unwrap() {
            Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
            _ => panic!("expected Answer::Now"),
        };
        assert_eq!(first.browse, "", "still waiting for the core's async answer");
        assert!(r.pending_open.is_some(), "pending_open armed for mobile browse");
        // The core answers on the next ticks: `terminalFrame` picks up `pending_browse`.
        let mut opened = String::new();
        for step in 1..=8 {
            let v = match r.answer(&mut store, "terminalFrame", &[Value::str(key), Value::Number(t0 + 1_000.0 + step as f64 * 100.0)]).unwrap() {
                Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
                _ => panic!("expected Answer::Now"),
            };
            if !v.browse.is_empty() {
                opened = v.browse;
                break;
            }
        }
        assert_eq!(opened, "/home/dev/code/marketing/README.md");
        // Pending browse survives back-to-back `terminalFrame` refreshes (e.g. keyboard resize / streaming output)
        // until the file browser opens (`fileList`), which clears it.
        let again = match r.answer(&mut store, "terminalFrame", &[Value::str(key), Value::Number(t0 + 2_000.0)]).unwrap() {
            Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
            _ => panic!("expected Answer::Now"),
        };
        assert_eq!(again.browse, "/home/dev/code/marketing/README.md", "pending browse must not vanish before browseShow runs");
        let _ = r.answer(&mut store, "fileList", &[Value::str(key), Value::str("/home/dev/code/marketing"), Value::Number(1.0), Value::Number(1.0), Value::Number(t0 + 2_100.0), Value::Bool(true)]).unwrap();
        let cleared = match r.answer(&mut store, "terminalFrame", &[Value::str(key), Value::Number(t0 + 2_200.0)]).unwrap() {
            Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
            _ => panic!("expected Answer::Now"),
        };
        assert_eq!(cleared.browse, "", "fileList clears pending browse once the browser opens");
        // Selecting a path and pressing Open (`browse-selection`) opens it in the file browser too.
        let _ = r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("select 38 1 word")]).unwrap();
        let _ = r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("select-done")]).unwrap();
        let sel_open = match r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("browse-selection")]).unwrap() {
            Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
            _ => panic!("expected Answer::Now"),
        };
        assert_eq!(sel_open.selection, "", "selection cleared after Open");
        let mut sel_opened = sel_open.browse;
        for step in 1..=8 {
            if !sel_opened.is_empty() {
                break;
            }
            let v = match r.answer(&mut store, "terminalFrame", &[Value::str(key), Value::Number(t0 + 2_200.0 + step as f64 * 100.0)]).unwrap() {
                Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
                _ => panic!("expected Answer::Now"),
            };
            if !v.browse.is_empty() {
                sel_opened = v.browse;
            }
        }
        assert_eq!(sel_opened, "/home/dev/notes/");
        // A double-tap (`select `) cancels a pending mobile tap-to-browse.
        let _ = r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("tap-link 38 1")]).unwrap();
        assert!(r.pending_open.is_none(), "~/notes is already confirmed so tap-link returns it immediately");
        terminal::detach(key);
    }

    #[test]
    fn remote_folder_and_osc8_file_links_open_over_sftp() {
        // SAFETY: only sets REGINA_NO_OPEN for this test process.
        unsafe { std::env::set_var("REGINA_NO_OPEN", "1") };
        let key = "demoair~1";
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        r.core.load(None, None);
        r.core.set_demo(true);
        let t0 = 1_800_000_000_000.0;
        r.core.tick(t0);
        r.core.tick(t0 + 1_000.0);
        terminal::mirror(key, 60, 10).unwrap();
        terminal::ingest(key, regina_terminal::StreamEvent::Data(b"dir ~/notes\r\n".to_vec()));
        let answer = regina_app::file_links::Answer {
            user: "dev".into(),
            host: "air".into(),
            entries: vec![("~/notes".into(), Some(("/home/dev/notes".into(), true)))],
            checked: true,
        };
        terminal::paths_answer(key, &["~/notes".into()], Ok(answer), t0 + 1_000.0);
        // Remote folder without a trailing slash in `abs` still opens with a trailing `/` over sftp.
        let notice = r.open_file_link(key, &regina_terminal::paths::PathInfo { abs: "/home/dev/notes".into(), dir: true });
        assert_eq!(notice, "Opening sftp://dev@air.local/home/dev/notes/ in the file manager");
        // An OSC 8 `file://air/home/dev/notes` link confirmed on this screen opens over sftp rather than being refused.
        let v = match r.answer(&mut store, "terminalMessage", &[Value::str(key), Value::str("open file%3A%2F%2Fair%2Fhome%2Fdev%2Fnotes")]).unwrap() {
            Answer::Now(v) => TermFrame::from_value(&v).unwrap(),
            _ => panic!("expected Answer::Now"),
        };
        assert_eq!(v.notice, "Opening sftp://dev@air.local/home/dev/notes/ in the file manager");
        assert_eq!(v.open, "");
        terminal::detach(key);
    }
}
