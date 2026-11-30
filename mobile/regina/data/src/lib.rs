//! Regina's data source: what app.contract's sources answer, from regina-app's
//! AppCore (the hosts, the backend, the screens' models).
//!
//! - **Live sources** (`home`, `hosts`, `terminal`, `switcher`, `diagnostics`,
//!   `logs`) take the view's clock (`now`, epoch ms, ticked once a second) and
//!   advance the backend to it. At `now == 0`, the state before the first tick
//!   and the one the build bakes, they answer a "not ready" placeholder and
//!   touch no storage, so nothing machine-specific is baked into the plan.
//! - **Persistence.** The host list (names, addresses, order) is a JSON file in
//!   app storage, `app:/data/hosts.json`; tokens and certificate pins are a
//!   secret (`secret.keep regina-hosts`: the iOS Keychain, an Android
//!   Keystore-wrapped file), never in app storage. Both load on the first live
//!   request; a change is written by the request that made it.
//! - **Demo Mode** is the view's persisted switch; every request carries it and
//!   the core hands the hosts to the mock or the real backend accordingly.
//! - **The terminal canvas** (`terminalFrame` and its mutations, terminal.rs):
//!   one regina-terminal session per open terminal, drawn by the GPU module.
//!   A terminal AppCore knows is mirrored into its session (`sync_terminal`):
//!   what the canvas, the field and the accessory bar send goes to AppCore,
//!   and AppCore's screen is painted back. Any other key is the local preview.

use exact_data::storage;
use exact_runner::{Answer, DataError, DataSource, Native, Outcome, Store, Value};
use regina_app::core::{AppCore, HomeQuery, PairError, PairOutcome};
use regina_app::pairing::{self, ManualForm, PairingInfo, PayloadParser};
use regina_app::screen::{paint_line, Screen};
use regina_app::{keys, settings, themes, AppKind, Status};
use serde_json::json;

pub mod net;

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use shapes::{
    About, Card, Check, Choice, ContractValue, Diag, Hit, Home, HostBlock, HostRow, License, Line, Pairing, Reply,
    Row, Section, Span, Switcher, Term, TermFrame, Theme,
};

/// Pairing codes (scanned, or a `regina://pair` link) read by regina-client's own
/// parser, `regina_client::pairing::parse`: herdr-core's format and limits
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
            core_id: host.core_id.unwrap_or_default(),
        })
    }
}

/// A libghostty-vt grid as net.contract's `Screen` record (net.rs's live terminals).
pub fn grid_screen(grid: &regina_vt::Grid, engine: &str) -> shapes::Screen {
    let lines = (0..grid.rows)
        .map(|row| Line {
            row: row as f64,
            spans: grid
                .runs(row)
                .into_iter()
                .map(|r| Span { col: r.col as f64, text: r.text, fg: r.fg.hex(), bg: r.bg.hex(), bold: r.bold, underline: r.underline })
                .collect(),
        })
        .collect();
    let (cursor_col, cursor_row) = grid.cursor.map_or((-1.0, -1.0), |(c, r)| (c as f64, r as f64));
    shapes::Screen {
        engine: engine.into(),
        cols: grid.cols as f64,
        rows: grid.rows as f64,
        background: grid.bg.hex(),
        cursor_col,
        cursor_row,
        lines,
    }
}

const HOSTS_FILE: &str = "app:/data/hosts.json";
const REPORT_FILE: &str = "app:/cache/regina-diagnostics.txt";
const SECRET: &str = "regina-hosts";
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (phase 1)");

/// The app's data source.
#[derive(Default)]
pub struct Regina {
    core: AppCore,
    /// The waker regina-client's network module (`net`) uses to ask the view again.
    native: Native,
    /// Lane A's network module (net.rs, net.contract): its own paired hosts and
    /// live sources, started on the device at its first answer. The screens
    /// use AppCore; joining the two host stores is the integration step.
    net: Option<net::Net>,
    /// Replies held while the hosts file their request changed is written,
    /// by the request they answer (two writes may be out at once).
    pending: Vec<(String, Value)>,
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

fn app_icon(app: AppKind) -> String {
    format!("symbol:icon.app-{}", app.id())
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

fn term_value(core: &AppCore, key: &str, theme: &themes::TerminalTheme) -> Term {
    let v = core.terminal(key);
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
        host_name: v.host_name,
        icon: app_icon(v.app),
        tile: v.app.tile().into(),
        chip: chip(v.status),
        connected: v.connected,
        echo: v.echo_channel,
        background: theme.bg.clone(),
        foreground: theme.fg.clone(),
        cursor: theme.cursor.clone(),
        cursor_col,
        cursor_row,
        lines: lines(&v.screen, theme, shown),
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
                host_name: String::new(),
                icon: app_icon(AppKind::Shell),
                tile: AppKind::Shell.tile().into(),
                chip: String::new(),
                connected: true,
                echo: false,
                background: theme.bg.clone(),
                foreground: theme.fg.clone(),
                cursor: theme.cursor.clone(),
                cursor_col: c as f64,
                cursor_row: r as f64,
                lines: lines(&screen, &theme, screen.lines.len()),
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
                ("herdr", "Apache-2.0"),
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
        }
        .to_value(),
        "hosts" | "diagnostics" | "logs" => Value::list(vec![]),
        "terminal" => Term {
            key: String::new(),
            exists: true,
            title: "Terminal".into(),
            cwd: String::new(),
            workspace: String::new(),
            host_name: String::new(),
            icon: app_icon(AppKind::Generic),
            tile: AppKind::Generic.tile().into(),
            chip: String::new(),
            connected: false,
            echo: false,
            background: themes::by_id(themes::DEFAULT).bg,
            foreground: themes::by_id(themes::DEFAULT).fg,
            cursor: themes::by_id(themes::DEFAULT).cursor,
            cursor_col: -1.0,
            cursor_row: -1.0,
            lines: vec![],
        }
        .to_value(),
        "switcher" => Switcher { host: String::new(), host_name: String::new(), hosts: vec![], cards: vec![] }.to_value(),
        _ => return None,
    })
}

impl Regina {
    /// Answers a live source or a mutation once the hosts are loaded. `now`
    /// is the request's clock where it has one.
    fn live(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let core = &mut self.core;
        let value = match source {
            "home" => {
                core.set_demo(flag(args, 1));
                core.set_auto_reconnect(args.get(7).and_then(Value::as_bool).unwrap_or(true));
                core.tick(number(args, 0));
                let q = HomeQuery {
                    query: text(args, 2),
                    statuses: texts(args, 3),
                    host: text(args, 4),
                    collapsed: texts(args, 5),
                    active: text(args, 6),
                };
                let v = core.home(&q);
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
                            sections: h
                                .workspaces
                                .into_iter()
                                .map(|w| Section {
                                    key: w.key,
                                    name: w.name,
                                    collapsed: w.collapsed,
                                    status: w.status.label().into(),
                                    status_symbol: format!("symbol:icon.status-{}", w.status.id()),
                                    count: w.count as f64,
                                    rows: w
                                        .rows
                                        .into_iter()
                                        .map(|r| Row {
                                            key: r.key,
                                            title: r.title,
                                            cwd: r.cwd,
                                            detail: r.detail,
                                            app: r.app.id().into(),
                                            icon: app_icon(r.app),
                                            tile: r.app.tile().into(),
                                            status: r.status.id().into(),
                                            chip: chip(r.status),
                                            ago: r.ago,
                                            workspace: r.workspace,
                                            host_name: r.host_name,
                                        })
                                        .collect(),
                                })
                                .collect(),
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
                    alert_url: alert.map(|a| a.url).unwrap_or_default(),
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
                            }
                            .to_value()
                        })
                        .collect(),
                )
            }
            "terminal" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                term_value(core, &text(args, 0), &themes::by_id(&text(args, 3))).to_value()
            }
            "switcher" => {
                core.set_demo(flag(args, 2));
                core.tick(number(args, 1));
                let theme = themes::by_id(&text(args, 3));
                let order = texts(args, 4);
                let v = core.switcher(&text(args, 0));
                let mut cards: Vec<_> = v.cards;
                // The person's order first (Move Earlier/Later), new terminals after, as the core lists them.
                cards.sort_by_key(|c| order.iter().position(|k| k == &c.key).unwrap_or(usize::MAX));
                Switcher {
                    host: v.host,
                    host_name: v.host_name,
                    hosts: v.hosts.into_iter().map(|(id, name)| Choice { id, name }).collect(),
                    cards: cards
                        .into_iter()
                        .map(|c| Card {
                            key: c.key,
                            title: c.title,
                            cwd: c.cwd,
                            icon: app_icon(c.app),
                            tile: c.app.tile().into(),
                            chip: chip(c.status),
                            workspace: c.workspace,
                            background: theme.bg.clone(),
                            lines: lines(&c.screen, &theme, 28),
                        })
                        .collect(),
                }
                .to_value()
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
            // ---- mutations ----
            "pairManual" | "pairPayload" => {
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
                match core.pair(info, replace) {
                    Ok(PairOutcome::Added(id) | PairOutcome::Updated(id)) => {
                        core.connect(&id);
                        ok(id)
                    }
                    Err(PairError::PinChanged { host, name }) => reply(
                        false,
                        format!("{name} is paired with another certificate."),
                        "pin-changed",
                        host,
                    ),
                    Err(PairError::Invalid(e)) => refused(e),
                }
            }
            "renameHost" => match core.rename_host(&text(args, 0), &text(args, 1)) {
                Ok(()) => ok(text(args, 0)),
                Err(e) => refused(e),
            },
            "moveHost" => match core.move_host(&text(args, 0), number(args, 1) as i64) {
                Ok(()) => ok(text(args, 0)),
                Err(e) => refused(e),
            },
            "removeHost" => match core.remove_host(&text(args, 0)) {
                Ok(()) => ok(""),
                Err(e) => refused(e),
            },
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
            "renameSession" => {
                core.set_demo(flag(args, 2));
                match core.rename_terminal(&text(args, 0), &text(args, 1)) {
                    Ok(()) => ok(text(args, 0)),
                    Err(e) => refused(e),
                }
            }
            "closeSession" => {
                core.set_demo(flag(args, 1));
                match core.close_terminal(&text(args, 0)) {
                    Ok(()) => ok(text(args, 0)),
                    Err(e) => refused(e),
                }
            }
            "newSession" => {
                core.set_demo(flag(args, 2));
                match core.new_terminal(&text(args, 0), &text(args, 1)) {
                    Ok(key) => ok(key),
                    Err(e) => refused(e),
                }
            }
            "attachTerminal" => {
                core.set_demo(flag(args, 3));
                let (cols, rows) = (number(args, 1).clamp(2.0, 500.0) as u16, number(args, 2).clamp(2.0, 500.0) as u16);
                match core.attach(&text(args, 0), cols, rows) {
                    Ok(()) => ok(text(args, 0)),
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
                let report = core.diagnostics_report(&text(args, 0));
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
        !matches!(source, "logs" | "clearLogs")
    }
}

// ---- the terminal canvas (Lane B: data/src/terminal.rs) ----------------------

mod terminal;
pub use terminal::{attach as attach_terminal, detach as detach_terminal, ingest as terminal_ingest};

/// Only a phone binary answers a terminal's frame: the bake (on the build
/// machine) would otherwise compile one into the plan, and the headless
/// Linux host draws `TerminalCanvas`'s text rows instead.
const ANSWERS_ON_THIS_TARGET: bool = cfg!(any(target_os = "android", target_os = "ios"));

/// The terminal canvas's sources: the frame (`terminalFrame(key, now)`) and
/// the mutations the canvas, the input field and the accessory bar send.
const TERMINAL_SOURCES: &[&str] =
    &["terminalFrame", "terminalMessage", "terminalField", "terminalAccessory", "terminalKey", "terminalPaste"];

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
        predicting: v.predicting,
        preview: v.preview,
        generation: v.generation,
        open: open.unwrap_or_default(),
    }
    .to_value()
}

/// One of [`TERMINAL_SOURCES`], or `None` for any other name.
fn terminal_source(source: &str, args: &[Value]) -> Option<Result<Value, DataError>> {
    let unavailable = |e: String| DataError::Unavailable(e);
    Some(match source {
        "terminalFrame" => {
            if !ANSWERS_ON_THIS_TARGET {
                return Some(Err(DataError::DeferredAtBake {
                    message: "a terminal's frame is answered on the device, never baked".into(),
                    warning: false,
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
    /// Joins the canvas's session for `key` to the screens' backend: a
    /// terminal AppCore knows (Demo Mode's, or a paired host's once the
    /// client is bound) is mirrored, its input handed to AppCore and its
    /// screen painted into the session. A key AppCore does not know keeps the
    /// local preview. Runs before and after every terminal source.
    fn sync_terminal(&mut self, key: &str) {
        if !self.core.loaded || !self.core.terminal(key).exists {
            return;
        }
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
        terminal::paint(key, &screen_vt(&self.core.terminal(key).screen));
    }

    fn terminal_answer(&mut self, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        let key = arg_text(args, 0, source)?;
        self.sync_terminal(&key);
        let answer = terminal_source(source, args).unwrap_or_else(|| Err(DataError::UnknownSource(source.into())));
        self.sync_terminal(&key);
        answer.map(Answer::Now)
    }
}

/// What a live source asks for: `now` is its first argument (or second, for a
/// terminal or the switcher, whose first is what they show).
fn clock_of(source: &str, args: &[Value]) -> Option<f64> {
    match source {
        "home" | "hosts" | "diagnostics" | "logs" => Some(number(args, 0)),
        "terminal" | "switcher" => Some(number(args, 1)),
        _ => None,
    }
}

/// Network answers are the device's: the bake (on the build machine, with no
/// paired host and no secret store) must not compile them into the plan.
/// `REGINA_NET_ON_HOST=1` lets a desktop development run answer them too.
fn net_answers_here() -> bool {
    cfg!(any(target_os = "android", target_os = "ios")) || std::env::var_os("REGINA_NET_ON_HOST").is_some_and(|v| v == "1")
}

impl DataSource for Regina {
    fn grants(&self) -> &str {
        static GRANTS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        GRANTS.get_or_init(|| format!("{}\n{}", "fs.read app:/data\nfs.write app:/data\nfs.read app:/cache\nfs.write app:/cache\nsecret.keep regina-hosts\ndevice.camera purpose.camera\ndevice.notifications purpose.notifications", net::Net::grants()))
    }

    fn native(&self) -> Option<Native> {
        Some(self.native.clone())
    }

    fn query(&mut self, source: &str, args: &[Value]) -> Result<Value, DataError> {
        if net::SOURCES.contains(&source) {
            return Err(DataError::DeferredAtBake {
                message: format!("{source} is the network's, answered on the device"),
                warning: false,
            });
        }
        if let Some(answer) = terminal_source(source, args) {
            return answer;
        }
        if let Some(answer) = pure(source, args) {
            return answer;
        }
        if source == ENGINE {
            return engine();
        }
        // A live source asked without a host (the bake, a unit test): not ready.
        placeholder(source).ok_or_else(|| DataError::Unavailable(format!("{source} is answered at run time")))
    }

    fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        if net::SOURCES.contains(&source) {
            if !net_answers_here() {
                return self.query(source, args).map(Answer::Now);
            }
            let native = self.native.clone();
            return self.net.get_or_insert_with(|| net::Net::new(native)).answer(store, source, args);
        }
        if TERMINAL_SOURCES.contains(&source) {
            return self.terminal_answer(source, args);
        }
        if let Some(answer) = pure(source, args) {
            return answer.map(Answer::Now);
        }
        if source == ENGINE {
            return engine().map(Answer::Now);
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
        let result = storage::response(outcome);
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
        assert_eq!(Check::from_value(&check).unwrap().ok, true);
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

    fn deferred(r: Result<Value, DataError>) -> bool {
        matches!(r, Err(DataError::DeferredAtBake { warning: false, .. }))
    }

    fn rows(v: &Value) -> Vec<String> {
        let f = regina_terminal::regina_frame::Frame::decode(&TermFrame::from_value(v).unwrap().frame).unwrap();
        (0..f.rows).map(|r| f.row_text(r)).collect()
    }

    /// The three lanes' sources reach their own module through `query`, the
    /// only way the bake (on the build machine) asks them.
    #[test]
    fn every_source_reaches_its_own_module() {
        let mut r = Regina::default();
        // Off a phone the device's sources defer, never bake: the network's...
        for &s in net::SOURCES {
            assert!(deferred(r.query(s, &[])), "{s}");
        }
        // ...and the terminal canvas's frame...
        assert!(deferred(r.query("terminalFrame", &[Value::str("lib-test"), Value::Number(1.0)])));
        // ...while its mutations answer anywhere (a key nothing knows: the preview).
        let sent = r.query("terminalField", &[Value::str("lib-test"), Value::str("\u{200B}x"), Value::Bool(false)]).unwrap();
        assert!(TermFrame::from_value(&sent).unwrap().preview);
        terminal::detach("lib-test");
        assert!(matches!(r.query("terminalField", &[]), Err(DataError::BadArguments(_))));
        // The screens' own sources still answer as before.
        assert!(matches!(r.query("themes", &[]), Ok(Value::List(_))));
        assert!(matches!(r.query("nothing", &[]), Err(DataError::Unavailable(_))));
        // No name is claimed by two lanes.
        for &s in TERMINAL_SOURCES {
            assert!(!net::SOURCES.contains(&s) && pure(s, &[]).is_none() && placeholder(s).is_none(), "{s}");
            assert!(terminal_source(s, &[]).is_some(), "{s}");
        }
        for &s in net::SOURCES {
            assert!(terminal_source(s, &[]).is_none() && pure(s, &[]).is_none() && placeholder(s).is_none(), "{s}");
        }
    }

    /// The network is started only where it answers: a bake gets the
    /// deferral, and no client thread.
    #[test]
    fn the_bake_starts_no_network() {
        if net_answers_here() {
            return; // REGINA_NET_ON_HOST=1: a development run that answers them
        }
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        assert!(deferred(match r.answer(&mut store, "reginaNet", &[]) {
            Ok(Answer::Now(v)) => Ok(v),
            Ok(_) => panic!("answered later"),
            Err(e) => Err(e),
        }));
        assert!(r.net.is_none());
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
}
