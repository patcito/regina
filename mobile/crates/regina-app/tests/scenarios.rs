//! Scenarios through AppCore and the mock backend: what the screens see as
//! hosts connect, fail, fall back and drop, as terminals change status, and as
//! the person pairs, searches, filters, renames and closes.

use regina_app::core::{AppCore, HomeQuery, PairError, PairOutcome};
use regina_app::mock::MOCK_CERT;
use regina_app::pairing::{self, ManualForm};
use regina_app::{AppKind, Status};

const T0: f64 = 1_800_000_000_000.0; // an epoch ms, as the view passes it
const TOKEN: &str = "shared-test-token-0123456789";

fn demo() -> AppCore {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    app
}

/// The demo once the machine lists asked at the start have come back: MacBook Air's copy of Studio's terminal
/// (`studio/1`, its core's link to the machine `studio`) is then known as one and listed under Studio only.
fn demo_settled() -> AppCore {
    let mut app = demo();
    app.tick(T0 + 1_500.0);
    app.tick(T0 + 2_000.0);
    app
}

/// A manual pairing as the form makes it, pinned to the mock cores' certificate.
fn manual(address: &str, token: &str) -> pairing::PairingInfo {
    pairing::validate(&ManualForm {
        address: address.into(),
        token: token.into(),
        fingerprint: MOCK_CERT.into(),
        ..Default::default()
    })
    .result
    .unwrap()
}

fn titles(app: &AppCore, q: &HomeQuery) -> Vec<String> {
    app.home(q)
        .hosts
        .iter()
        .flat_map(|h| h.workspaces.iter().flat_map(|w| w.rows.iter().map(|r| r.title.clone())))
        .collect()
}

#[test]
fn a_fresh_install_asks_to_pair() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.tick(T0);
    let home = app.home(&HomeQuery::default());
    assert_eq!(home.empty, "no-hosts");
    assert!(home.hosts.is_empty());
    assert_eq!(home.banner_kind, "");
}

#[test]
fn demo_mode_shows_three_hosts_grouped_by_workspace() {
    let app = demo_settled();
    let home = app.home(&HomeQuery::default());
    assert_eq!(home.empty, "");
    let names: Vec<_> = home.hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["Studio", "MacBook Air", "staging-1"]);
    let studio = &home.hosts[0];
    assert!(studio.active);
    assert_eq!(studio.state_kind, "online");
    assert_eq!(studio.symbol, "symbol:icon.host-desktop");
    assert_eq!(home.hosts[1].symbol, "symbol:icon.host-laptop");
    assert_eq!(home.hosts[2].symbol, "symbol:icon.host-server");
    let ws: Vec<_> = studio.workspaces.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(ws, ["storefront", "design-system"]);
    let rows = &studio.workspaces[0].rows;
    assert_eq!(rows[0].title, "Claude Code");
    assert_eq!(rows[0].cwd, "~/code/storefront");
    assert_eq!(rows[0].detail, "Adding Apple Pay to checkout");
    assert_eq!(rows[0].app, AppKind::ClaudeCode);
    assert_eq!(rows[1].app, AppKind::Codex);
    assert_eq!(rows[1].status, Status::Blocked);
    assert_eq!(rows[2].app, AppKind::Git);
    assert_eq!(rows[3].app, AppKind::Neovim);
    assert_eq!(rows[3].ago, "15m");
    assert_eq!(studio.workspaces[0].status, Status::Blocked, "a section shows its most urgent status");
    // MacBook Air's own shell in a folder group (no space holds it); its copy of Studio's agent is not listed again.
    let air: Vec<_> = home.hosts[1].workspaces.iter().map(|w| (w.name.as_str(), w.space.as_str())).collect();
    assert_eq!(air, [("marketing-site", "marketing-site"), ("notes", "")]);
    // Eleven sessions, a worktree's shell and the agent zoo on staging-1 (one agent of every program 0.1.27's table lists).
    assert_eq!(home.total, 34);
    assert_eq!(home.shown, 34);
}

#[test]
fn the_demo_has_an_agent_of_every_program_and_each_shows_its_own_logo() {
    let app = demo();
    let home = app.home(&HomeQuery::default());
    let rows: Vec<_> = home.hosts.iter().flat_map(|h| h.workspaces.iter().flat_map(|w| w.rows.iter())).collect();
    for key in regina_app::programs::agent_keys() {
        let row = rows.iter().find(|r| r.program.key == *key).unwrap_or_else(|| panic!("no demo agent shows as {key}"));
        assert!(row.agent, "{key} is in the Agents panel");
        assert!(!row.program.icon.is_empty(), "{key} has a logo");
    }
    let agy = rows.iter().find(|r| r.program.key == "antigravity").unwrap();
    assert_eq!((agy.title.as_str(), agy.program.icon.as_str(), agy.program.tint), ("Antigravity", "antigravity.svg", false));
    // A shell and an editor are not agents.
    assert!(rows.iter().filter(|r| r.program.key == "shell" || r.program.key == "nvim").all(|r| !r.agent));
}

#[test]
fn search_filter_collapse_and_host_choice() {
    let app = demo_settled();
    let q = |query: &str, statuses: &[&str], host: &str| HomeQuery {
        query: query.into(),
        statuses: statuses.iter().map(|s| s.to_string()).collect(),
        host: host.into(),
        ..Default::default()
    };
    assert_eq!(titles(&app, &q("pricing", &[], "")), ["Gemini"]);
    assert_eq!(titles(&app, &q("NEOVIM", &[], "")), ["Neovim"], "the program's name matches too");
    assert_eq!(titles(&app, &q("", &["blocked"], "")), ["Codex"]);
    let done = titles(&app, &q("", &["done"], ""));
    assert_eq!(done, ["Claude Code", "Claude Code"], "{done:?}");
    assert_eq!(titles(&app, &q("", &[], "demoair")), ["Gemini", "Shell", "Shell"]);
    let none = app.home(&q("no such thing", &[], ""));
    assert_eq!(none.empty, "no-match");
    assert!(none.hosts.is_empty());
    // Collapsing keeps the section and its count, flags it folded; a search unfolds it.
    let folded = HomeQuery { collapsed: vec!["demostudio~storefront".into()], ..Default::default() };
    let home = app.home(&folded);
    assert!(home.hosts[0].workspaces[0].collapsed);
    assert_eq!(home.hosts[0].workspaces[0].count, 4);
    let searching = HomeQuery { query: "codex".into(), ..folded };
    assert!(!app.home(&searching).hosts[0].workspaces[0].collapsed);
    // Choosing an active host marks it active without reordering the host list; a gone one falls back to the first.
    let air_active = app.home(&HomeQuery { active: "demoair".into(), ..Default::default() });
    assert_eq!(air_active.hosts[0].name, "Studio");
    assert!(air_active.hosts.iter().any(|h| h.id == "demoair" && h.active));
    assert_eq!(air_active.active_name, "MacBook Air");
    assert_eq!(app.home(&HomeQuery { active: "gone".into(), ..Default::default() }).active_host, "demostudio");
}

#[test]
fn statuses_change_over_time_and_raise_alerts() {
    let mut app = demo();
    assert_eq!(app.home(&HomeQuery::default()).alert_seq, 0);
    // The Turborepo build finishes after 20 s, the Claude Code session its turn after 40 s.
    // A finish waits a moment for its words (crate::notify::SETTLE_MS), then says who finished where.
    app.tick(T0 + 21_000.0);
    assert!(app.home(&HomeQuery::default()).alert.is_none());
    app.tick(T0 + 23_000.0);
    let alert = app.home(&HomeQuery::default()).alert.unwrap();
    assert_eq!(alert.title, "Turborepo in design-system finished");
    assert_eq!(alert.kind, "done");
    app.tick(T0 + 41_000.0);
    app.tick(T0 + 43_000.0);
    let home = app.home(&HomeQuery::default());
    let claude = &home.hosts[0].workspaces[0].rows[0];
    assert_eq!(claude.status, Status::Done);
    assert_eq!(claude.ago, "now");
    let alert = home.alert.expect("a Done raises a notification");
    // It says what finished, and the agent's own summary.
    assert_eq!(alert.title, "storefront finished: Adding Apple Pay to checkout");
    assert!(alert.body.starts_with("Apple Pay works in checkout"), "{}", alert.body);
    assert_eq!(alert.agent, "claude@storefront");
    assert_eq!(alert.url, "/terminal/demostudio~1");
    assert_eq!(alert.tag, "demostudio~1");
    let seq = home.alert_seq;
    assert!(seq >= 1);
    // Codex goes Blocked -> Running -> Blocked again: Running raises nothing.
    app.tick(T0 + 26_000.0 + 20_000.0);
    app.tick(T0 + 45_500.0 + 25_000.0);
    app.tick(T0 + 45_500.0 + 27_000.0);
    let home = app.home(&HomeQuery::default());
    assert!(home.alert_seq > seq);
    assert!(home.alert.unwrap().title.ends_with("needs you") || home.alert_seq > seq + 1);
}

#[test]
fn connection_failures_fallbacks_and_drops() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let form = |addr: &str| manual(addr, TOKEN);
    let PairOutcome::Added(dead) = app.pair(form("box.unreachable.example"), false).unwrap() else { panic!() };
    let PairOutcome::Added(tcp) = app.pair(form("office.udp-blocked.example"), false).unwrap() else { panic!() };
    app.tick(T0);
    let home = app.home(&HomeQuery { active: dead.clone(), ..Default::default() });
    assert_eq!(home.banner_kind, "connecting");
    app.tick(T0 + 2_000.0);
    let home = app.home(&HomeQuery { active: dead.clone(), ..Default::default() });
    assert_eq!(home.banner_kind, "failed");
    assert_eq!(home.banner_text, "Can’t reach box.unreachable.example: No route to host");
    assert_eq!(home.hosts[0].workspaces.len(), 0);
    let d = app.diagnostics().into_iter().find(|d| d.id == tcp).unwrap();
    assert_eq!(d.transport, "TCP+TLS");
    assert!(d.fallback.contains("UDP to the host is blocked"));
    assert_eq!(d.echo, "Available (regina_echo)");
    // The flaky sample host drops after 45 s and comes back 3 s later.
    app.tick(T0 + 48_000.0);
    let staging =
        |app: &AppCore| app.home(&HomeQuery::default()).hosts.into_iter().find(|h| h.id == "demostaging").unwrap();
    assert_eq!(staging(&app).state_kind, "reconnecting");
    app.tick(T0 + 52_000.0);
    assert_eq!(staging(&app).state_kind, "online");
    // Disconnect holds a host offline through ticks and refreshes; Connect dials it again.
    app.disconnect("demoair");
    app.tick(T0 + 53_000.0);
    assert_eq!(app.home(&HomeQuery::default()).hosts.iter().find(|h| h.id == "demoair").unwrap().state_kind, "offline");
    app.refresh();
    app.tick(T0 + 53_500.0);
    assert_eq!(app.home(&HomeQuery::default()).hosts.iter().find(|h| h.id == "demoair").unwrap().state_kind, "offline");
    app.connect("demoair");
    app.tick(T0 + 54_500.0);
    assert_eq!(app.home(&HomeQuery::default()).hosts.iter().find(|h| h.id == "demoair").unwrap().state_kind, "online");
    assert!(app.logs().iter().any(|l| l.contains("QUIC handshake timed out")));
}

#[test]
fn without_reconnect_a_dropped_host_stays_down_until_asked() {
    let mut app = demo();
    app.set_auto_reconnect(false);
    let staging =
        |app: &AppCore| app.home(&HomeQuery::default()).hosts.into_iter().find(|h| h.id == "demostaging").unwrap();
    assert_eq!(staging(&app).state_kind, "online");
    // The flaky host drops 45 s after it connected (T0 + 1 s).
    app.tick(T0 + 47_000.0);
    app.tick(T0 + 48_000.0);
    assert_eq!(staging(&app).state_kind, "offline");
    app.tick(T0 + 60_000.0);
    assert_eq!(staging(&app).state_kind, "offline", "nothing dials it again");
    assert!(app.logs().iter().any(|l| l.contains("not reconnecting")));
    // A pull to refresh does.
    app.refresh();
    app.tick(T0 + 61_000.0);
    assert_eq!(staging(&app).state_kind, "online");
}

#[test]
fn pairing_persists_pins_and_guards_changes() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let info = pairing::validate(&ManualForm {
        address: "studio.local".into(),
        token: "tok-1-0123456789abcdef".into(),
        name: "Studio".into(),
        fingerprint: format!("SHA256:{}", MOCK_CERT.to_uppercase()),
        ..Default::default()
    })
    .result
    .unwrap();
    let PairOutcome::Added(id) = app.pair(info, false).unwrap() else { panic!() };
    assert_eq!(id, "h1");
    let row = app.host_rows().into_iter().find(|r| r.id == id).unwrap();
    assert_eq!(row.trust, "pinned");
    assert!(row.fingerprint.starts_with("5C1B 7F0E"));
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    assert_eq!(app.host_rows()[0].state_kind, "online");
    // No trust on first use: a pairing without a pin is refused, whatever made it.
    let unpinned = pairing::PairingInfo { cert_sha256: String::new(), ..manual("air.local", TOKEN) };
    assert!(matches!(app.pair(unpinned, false), Err(PairError::Invalid(e)) if e.contains("fingerprint")));
    let malformed = pairing::PairingInfo { cert_sha256: "XYZ".into(), ..manual("air.local", TOKEN) };
    assert!(matches!(app.pair(malformed, false), Err(PairError::Invalid(_))));
    assert_eq!(app.paired().len(), 1);
    // The files split secrets from the rest.
    let hosts = app.hosts_file();
    let secrets = app.secrets();
    assert!(!hosts.contains("tok-1-0123456789abcdef") && !hosts.contains(MOCK_CERT));
    assert!(secrets.contains("tok-1-0123456789abcdef") && secrets.contains(MOCK_CERT));
    // A relaunch reads both back.
    let mut again = AppCore::default();
    again.load(Some(&hosts), Some(&secrets));
    assert_eq!(again.paired().len(), 1);
    assert_eq!(again.paired()[0].token, "tok-1-0123456789abcdef");
    assert_eq!(again.paired()[0].cert_sha256, MOCK_CERT);
    assert_eq!(again.host_rows()[0].trust, "pinned");
    // The next pairing never reuses an id.
    let next = again.pair(manual("air.local", TOKEN), false).unwrap();
    assert_eq!(next, PairOutcome::Added("h2".into()));
    // Same address with another certificate: refused unless replaced.
    let other = pairing::PairingInfo {
        cert_sha256: "ab".repeat(32),
        ..pairing::parse_payload(&format!(
            "regina://pair?v=1&q=studio.local%3A4433&pin={}&tok=tok-2-0123456789abcdef",
            "ab".repeat(32)
        ))
        .unwrap()
    };
    assert_eq!(
        again.pair(other.clone(), false),
        Err(PairError::PinChanged { host: "h1".into(), name: "Studio".into() })
    );
    assert_eq!(again.pair(other, true), Ok(PairOutcome::Updated("h1".into())));
    assert_eq!(again.paired()[0].token, "tok-2-0123456789abcdef");
    assert_eq!(again.host_rows()[0].trust, "pinned");
    // Damaged files load what they can.
    let mut broken = AppCore::default();
    broken.load(Some("{not json"), Some("[]"));
    assert!(broken.loaded && broken.paired().is_empty());
}

#[test]
fn a_changed_certificate_fails_the_connection() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let info = pairing::parse_payload(&format!(
        "regina://pair?v=1&n=Lab&q=lab.local%3A4433&pin={}&tok={TOKEN}",
        "cd".repeat(32)
    ))
    .unwrap();
    let PairOutcome::Added(id) = app.pair(info, false).unwrap() else { panic!() };
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    let lab = app.home(&HomeQuery { active: id, ..Default::default() });
    assert_eq!(lab.banner_kind, "failed");
    assert!(lab.banner_text.contains("does not match the pinned fingerprint"));
    // In Demo Mode a paired host meets the simulated core: the reason says so.
    assert!(lab.banner_text.contains("Turn Demo Mode off"), "{}", lab.banner_text);
}

/// The same code paired again (a screen that asked twice) must not hang up the
/// dial the first pairing started: 0.1.39 re-paired a scanned code in a loop and
/// every pairing hung up the connection before it could finish.
#[test]
fn the_same_code_paired_again_keeps_the_connection() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let code = format!("regina://pair?v=1&n=Lab&q=lab.local%3A4433&pin={MOCK_CERT}&tok={TOKEN}");
    let PairOutcome::Added(id) = app.pair(pairing::parse_payload(&code).unwrap(), false).unwrap() else { panic!() };
    app.connect(&id);
    let state = |app: &AppCore| app.host_rows().into_iter().find(|h| h.id == id).unwrap().state_kind;
    let dialling = state(&app);
    assert_eq!(dialling, "connecting");
    let logs = app.logs().len();
    // Asked again, as it was: nothing changes and the dial goes on.
    assert_eq!(app.pair(pairing::parse_payload(&code).unwrap(), false), Ok(PairOutcome::Unchanged(id.clone())));
    assert!(!app.connect_unless_live(&id), "a dial on its way is kept");
    assert_eq!(state(&app), dialling);
    assert!(app.logs().iter().skip(logs).all(|l| !l.contains("re-paired")), "{:?}", app.logs());
    assert_eq!(app.paired().len(), 1);
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    assert_eq!(state(&app), "online");
    assert_eq!(app.pair(pairing::parse_payload(&code).unwrap(), false), Ok(PairOutcome::Unchanged(id.clone())));
    assert!(!app.connect_unless_live(&id));
    assert_eq!(state(&app), "online");
    // A new token is a re-pair: the old connection goes and the new one is dialled.
    let fresh = format!("regina://pair?v=1&n=Lab&q=lab.local%3A4433&pin={MOCK_CERT}&tok=another-token-0123456789");
    assert_eq!(app.pair(pairing::parse_payload(&fresh).unwrap(), false), Ok(PairOutcome::Updated(id.clone())));
    assert_eq!(state(&app), "offline");
    assert!(app.connect_unless_live(&id), "a host not dialling is dialled");
    // Removed, then paired again with the same code: a new host, dialled anew.
    app.remove_host(&id).unwrap();
    let PairOutcome::Added(again) = app.pair(pairing::parse_payload(&fresh).unwrap(), false).unwrap() else { panic!() };
    assert_ne!(again, id);
    assert!(app.connect_unless_live(&again));
}

#[test]
fn hosts_rename_reorder_and_remove() {
    let mut app = AppCore::default();
    app.load(None, None);
    for a in ["a.local", "b.local", "c.local"] {
        app.pair(manual(a, TOKEN), false).unwrap();
    }
    assert_eq!(app.rename_host("h2", "  Bee "), Ok(()));
    assert!(app.rename_host("h2", " ").is_err());
    assert!(app.rename_host("h9", "x").is_err());
    app.move_host("h3", -5).unwrap();
    let order: Vec<_> = app.paired().iter().map(|h| h.name.as_str()).collect();
    assert_eq!(order, ["c.local", "a.local", "Bee"]);
    let rows = app.host_rows();
    assert!(!rows[0].can_move_up && rows[0].can_move_down && !rows[2].can_move_down);
    app.remove_host("h1").unwrap();
    assert!(app.remove_host("h1").is_err());
    assert_eq!(app.paired().len(), 2);
    assert!(!app.secrets().contains("\"h1\""));
}

#[test]
fn terminals_type_rename_close_and_create() {
    let mut app = demo();
    let key = "demoair~2";
    app.attach(key, 60, 20).unwrap();
    assert!(app.terminal(key).echo_channel);
    let seq = app.send_input(key, b"echo hello\r").unwrap();
    assert_eq!(seq, 1);
    let view = app.terminal(key);
    assert!(view.exists && view.connected);
    assert_eq!(view.title, "Shell");
    assert!(view.screen.text().contains("\nhello\n"), "{}", view.screen.text());
    app.rename_terminal(key, "deploy shell").unwrap();
    assert_eq!(app.terminal(key).title, "deploy shell");
    assert!(app.rename_terminal(key, &"x".repeat(81)).is_err());
    // A new shell lands in the workspace asked for and appears by its key.
    app.new_terminal("demoair", "demoair~marketing-site").unwrap();
    app.tick(app.now());
    let new_key = app.created().to_string();
    assert!(!new_key.is_empty(), "the create answered no key");
    assert!(app.terminal(&new_key).exists);
    // Its two, the folder group's shell, the copy its core lists of Studio's agent (`studio/1`), and the new one.
    assert_eq!(app.terminal_keys("demoair").len(), 5);
    app.close_terminal(&new_key).unwrap();
    assert!(!app.terminal(&new_key).exists);
    assert!(app.close_terminal(&new_key).is_err());
    // Typing `exit` closes a shell, as a real one would.
    app.send_input(key, b"exit\r").unwrap();
    assert!(!app.terminal(key).exists);
    // Unknown keys say so instead of panicking.
    assert!(!app.terminal("garbage").exists);
    assert!(app.send_input("garbage", b"x").is_err());
}

#[test]
fn the_switcher_pages_hosts_and_shows_screens() {
    let app = demo();
    let s = app.switcher("demostudio");
    assert_eq!(s.host_name, "Studio");
    assert_eq!(s.cards.len(), 6);
    assert!(s.cards[0].screen.text().contains("Welcome to the agent"));
    assert_eq!(s.hosts.len(), 3);
    assert_eq!(app.switcher("nope").host, "demostudio");
}

#[test]
fn the_diagnostics_report_never_holds_a_token() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    app.pair(manual("x.local", "super-secret-token"), false).unwrap();
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    let report = app.diagnostics_report("0.1.0 (1)");
    assert!(report.starts_with("Regina mobile 0.1.0 (1)\nbackend: mock\ndemo mode: on\npaired hosts: 1"));
    assert!(report.contains("[h1] x.local") && report.contains("transport: QUIC"));
    assert!(!report.contains("super-secret-token"));
    assert!(report.contains("log:"));
}

#[test]
fn without_a_linked_client_hosts_fail_saying_why() {
    // AppCore::default() has no network linked (the app's data source always
    // links regina-client); the screens still say why a dial fails.
    let mut app = AppCore::default();
    app.load(None, None);
    app.pair(manual("studio.local", TOKEN), false).unwrap();
    app.tick(T0);
    let home = app.home(&HomeQuery::default());
    assert_eq!(home.banner_kind, "failed");
    assert!(home.banner_text.contains("no network transport linked"), "{}", home.banner_text);
    // Turning demo mode on and off hands hosts between the backends cleanly.
    app.set_demo(true);
    app.tick(T0 + 1.0);
    app.tick(T0 + 1_000.0);
    assert_eq!(app.home(&HomeQuery::default()).hosts[0].state_kind, "online");
    app.set_demo(false);
    app.tick(T0 + 2_000.0);
    assert_eq!(app.home(&HomeQuery::default()).hosts.len(), 1);
}

#[test]
fn an_rgn_pair_code_keeps_its_fallback_and_core_id_and_its_token_only_as_a_secret() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    app.tick(T0);
    let code = pairing::parse_payload(&format!(
        "regina://pair?v=1&n=Mini&id=c0ffee&q=mini.local%3A4433&t=mini.local%3A4434&pin={MOCK_CERT}&tok={TOKEN}"
    ))
    .unwrap();
    let PairOutcome::Added(id) = app.pair(code, false).unwrap() else { panic!() };
    let h = &app.paired()[0];
    assert_eq!((h.core_id.as_str(), h.tcp_address.as_str(), h.token.as_str()), ("c0ffee", "mini.local:4434", TOKEN));
    let (hosts, secrets) = (app.hosts_file(), app.secrets());
    assert!(hosts.contains("c0ffee") && hosts.contains("mini.local:4434"));
    assert!(!hosts.contains(TOKEN) && secrets.contains(TOKEN));
    app.tick(T0 + 1_000.0);
    app.tick(T0 + 2_000.0);
    assert_eq!(app.host_rows().iter().find(|r| r.id == id).unwrap().state_kind, "online");
    assert!(!app.logs().iter().any(|l| l.contains(TOKEN)), "no token in the log");
    assert!(!format!("{:?}", app.paired()).contains(TOKEN), "nor in a printed host");
    // A relaunch keeps all of it.
    let mut again = AppCore::default();
    again.load(Some(&hosts), Some(&secrets));
    assert_eq!(again.paired()[0], app.paired()[0]);
}

#[test]
fn a_host_the_person_disconnected_stays_down_on_pull_to_refresh() {
    let mut app = demo();
    app.set_auto_reconnect(false);
    let state = |app: &AppCore, id: &str| {
        app.home(&HomeQuery::default()).hosts.into_iter().find(|h| h.id == id).unwrap().state_kind
    };
    app.disconnect("demoair");
    app.tick(T0 + 2_000.0);
    assert_eq!(state(&app, "demoair"), "offline");
    app.refresh();
    app.tick(T0 + 3_000.0);
    app.tick(T0 + 4_000.0);
    assert_eq!(state(&app, "demoair"), "offline", "a pull to refresh leaves a host the person hung up");
    // Turning Reconnect Automatically back on does not dial it either; Connect does.
    app.set_auto_reconnect(true);
    app.tick(T0 + 5_000.0);
    assert_eq!(state(&app, "demoair"), "offline");
    app.connect("demoair");
    app.tick(T0 + 6_000.0);
    assert_eq!(state(&app, "demoair"), "online");
}

#[test]
fn a_terminal_keeps_its_screen_while_the_host_is_away() {
    let mut app = demo();
    app.tick(T0 + 1_000.0);
    let key = app.terminal_keys("demoair").into_iter().next().expect("a demo terminal");
    let open = app.terminal(&key);
    assert!(open.exists && open.connected, "{open:?}");
    let title = open.title.clone();
    // The host goes away (a lost network, a core restart): the list empties,
    // but the screen keeps the terminal and says it is disconnected, instead
    // of claiming the session is gone.
    app.disconnect("demoair");
    app.tick(T0 + 2_000.0);
    let away = app.terminal(&key);
    assert!(away.exists, "the terminal disappeared with the connection: {away:?}");
    assert!(!away.connected);
    assert_eq!(away.title, title);
    // A terminal the core really closed, while connected, is gone.
    app.connect("demoair");
    app.tick(T0 + 3_000.0);
    app.close_terminal(&key).unwrap();
    app.tick(T0 + 4_000.0);
    assert!(!app.terminal(&key).exists);
    // ...and stays gone when the host is away later: its last row is not
    // kept for a terminal the host stopped listing.
    app.disconnect("demoair");
    app.tick(T0 + 5_000.0);
    assert!(!app.terminal(&key).exists, "a closed terminal came back as disconnected");
}

#[test]
fn a_host_from_the_old_store_never_prints_its_token() {
    let old = regina_app::LegacyHost {
        name: "Old".into(),
        address: "studio.local:4433".into(),
        cert_pin: MOCK_CERT.into(),
        token: TOKEN.into(),
        ..Default::default()
    };
    let shown = format!("{old:?}");
    assert!(!shown.contains(TOKEN) && shown.contains("bytes"), "{shown}");
    let mut app = AppCore::default();
    app.load(None, None);
    assert_eq!(app.import_legacy(&[old]), 1);
    assert!(!app.diagnostics_report("").contains(TOKEN));
}

/// A pairing code names several addresses (`rgn pair` ranks the tailnet
/// first, then the LAN): every one is kept, written with the host, and read
/// back, so a phone that cannot route the first still has the rest. A store a
/// build before this one wrote (one address per transport) still loads.
#[test]
fn a_pairing_code_keeps_every_address_it_names() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let code = pairing::parse_payload(&format!(
        "regina://pair?v=1&n=Box&q=100.64.0.7%3A4433&q=192.168.1.5%3A4433&q=box.tail.ts.net%3A4433\
         &t=100.64.0.7%3A4434&t=192.168.1.5%3A4434&pin={MOCK_CERT}&tok={TOKEN}"
    ))
    .unwrap();
    let PairOutcome::Added(_id) = app.pair(code, false).unwrap() else { panic!() };
    let h = &app.paired()[0];
    assert_eq!(h.quic_candidates(), ["100.64.0.7:4433", "192.168.1.5:4433", "box.tail.ts.net:4433"]);
    assert_eq!(h.tcp_candidates(), ["100.64.0.7:4434", "192.168.1.5:4434"]);
    assert!(h.last_good.is_none(), "nothing has connected yet");
    // Written with the host (no secret in it), and read back whole.
    let hosts = app.hosts_file();
    assert!(hosts.contains("box.tail.ts.net:4433") && !hosts.contains(TOKEN));
    let mut again = AppCore::default();
    again.load(Some(&hosts), Some(&app.secrets()));
    assert_eq!(again.paired()[0].quic_candidates(), h.quic_candidates());
    assert_eq!(again.paired()[0].tcp_candidates(), h.tcp_candidates());
    // Where the last handshake completed is kept too, and the next dial starts there.
    let mut file: serde_json::Value = serde_json::from_str(&hosts).unwrap();
    file["hosts"][0]["last_good"] = serde_json::json!({"address": "192.168.1.5:4434", "transport": "Tcp"});
    let mut with_good = AppCore::default();
    with_good.load(Some(&file.to_string()), Some(&app.secrets()));
    assert_eq!(
        with_good.paired()[0].last_good,
        Some(regina_app::model::LastGood { address: "192.168.1.5:4434".into(), transport: regina_app::model::Transport::Tcp })
    );

    // An older store: one address per transport, no candidate lists, no last-good.
    let old = r#"{"version":1,"next_id":2,"hosts":[{"id":"h1","name":"Old","address":"10.0.0.2","port":4433,"tcp_address":"10.0.0.2:4434","core_id":""}]}"#;
    let mut legacy = AppCore::default();
    legacy.load(Some(old), None);
    let o = &legacy.paired()[0];
    assert_eq!(o.quic_candidates(), ["10.0.0.2:4433"], "the one address an older store kept");
    assert_eq!(o.tcp_candidates(), ["10.0.0.2:4434"]);
    assert!(o.last_good.is_none());
}

/// A host that cannot be reached says why in the banner and on the terminal
/// screen, with Retry, instead of loading for ever.
#[test]
fn a_host_that_cannot_be_reached_says_why_on_the_home_and_terminal_screens() {
    let mut app = AppCore::default();
    app.load(None, None);
    let info = manual("box.unreachable.example", TOKEN);
    let PairOutcome::Added(id) = app.pair(info, false).unwrap() else { panic!() };
    app.tick(T0);
    let home = app.home(&HomeQuery { active: id.clone(), ..Default::default() });
    assert_eq!(home.banner_kind, "failed");
    assert!(home.banner_text.starts_with("Can’t reach box.unreachable.example: "), "{}", home.banner_text);
    // The terminal screen: the same reason, no endless "Attaching…", Retry offered.
    let key = regina_app::model::TerminalKey::new(id.clone(), "t1").encode();
    let t = app.terminal(&key);
    assert_eq!(t.host, id);
    assert!(!t.connected);
    assert!(t.offline.starts_with("Can’t reach box.unreachable.example: "), "{}", t.offline);
    assert_eq!(t.pending, "");
}

/// The phone has no Downloads folder: a file of the terminal's machine is read into memory, piece by
/// piece, and handed over whole for the share sheet; a file past the limit is refused as it grows.
#[test]
fn a_download_is_kept_in_memory_for_the_share_sheet() {
    let mut app = demo();
    let key = app.home(&HomeQuery::default()).hosts[0].workspaces[0].rows[0].key.clone();
    app.download_to_memory(&key, "demo.bin").unwrap();
    for i in 0..5 {
        app.tick(T0 + 2_000.0 + i as f64 * 1_000.0);
    }
    let done = app.take_transfers();
    assert_eq!(done.len(), 1, "{done:?}");
    let (name, bytes) = done[0].file.clone().expect("the file's bytes");
    assert_eq!(name, "demo.bin");
    assert_eq!(bytes.len(), 5 << 19);
    assert!(bytes.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8), "pieces in order");
    assert_eq!(done[0].notice, "");

    app.download_to_memory(&key, "huge.bin").unwrap();
    for i in 0..40 {
        app.tick(T0 + 10_000.0 + i as f64 * 1_000.0);
    }
    let done = app.take_transfers();
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].file.is_none());
    assert!(done[0].notice.starts_with("Couldn't download huge.bin") && done[0].notice.contains("24 MB"), "{}", done[0].notice);

    app.download_to_memory(&key, "missing.txt").unwrap();
    app.tick(T0 + 60_000.0);
    let done = app.take_transfers();
    assert!(done[0].file.is_none() && done[0].notice.contains("missing.txt"));
}

#[test]
fn reconnecting_terminal_sets_reconnecting_and_wake_skips_held_hosts() {
    let mut app = demo();
    let staging_key = app
        .home(&HomeQuery::default())
        .hosts
        .into_iter()
        .find(|h| h.id == "demostaging")
        .unwrap()
        .workspaces[0]
        .rows[0]
        .key
        .clone();
    // Manually disconnect demoair (held).
    app.disconnect("demoair");
    // The flaky sample host drops 45 s after connecting (T0 + 1 s) and comes back 3 s later.
    app.tick(T0 + 48_000.0);
    // Flaky demostaging is actively auto-reconnecting: terminal view reports reconnecting=true (non-blocking).
    let t = app.terminal(&staging_key);
    assert!(!t.connected);
    assert!(t.reconnecting, "reconnecting host must report reconnecting=true on TerminalView");
    // Foreground wake re-dials reconnecting hosts without touching manually disconnected (held) hosts.
    app.wake_reconnecting();
    app.tick(T0 + 49_000.0);
    let hosts = app.home(&HomeQuery::default()).hosts;
    assert_eq!(hosts.iter().find(|h| h.id == "demoair").unwrap().state_kind, "offline", "held host stays offline");
    // Once demostaging reconnects, reconnecting clears and connected is true.
    app.tick(T0 + 52_000.0);
    let t = app.terminal(&staging_key);
    assert!(t.connected);
    assert!(!t.reconnecting);
}
