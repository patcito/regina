//! Scenarios through AppCore and the mock backend: what the screens see as
//! hosts connect, fail, fall back and drop, as terminals change status, and as
//! the person pairs, searches, filters, renames and closes.

use regina_app::core::{AppCore, HomeQuery, PairError, PairOutcome};
use regina_app::mock::MOCK_CERT;
use regina_app::pairing::{self, ManualForm};
use regina_app::{AppKind, Status};

const T0: f64 = 1_800_000_000_000.0; // an epoch ms, as the view passes it

fn demo() -> AppCore {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    app.tick(T0);
    app.tick(T0 + 1_000.0);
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
    let app = demo();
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
    assert_eq!(home.total, 10);
    assert_eq!(home.shown, 10);
}

#[test]
fn search_filter_collapse_and_host_choice() {
    let app = demo();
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
    assert_eq!(titles(&app, &q("", &[], "demoair")), ["Gemini", "Shell"]);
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
    // The chosen host comes first; a gone one falls back to the first.
    let air_first = app.home(&HomeQuery { active: "demoair".into(), ..Default::default() });
    assert_eq!(air_first.hosts[0].name, "MacBook Air");
    assert_eq!(air_first.active_name, "MacBook Air");
    assert_eq!(app.home(&HomeQuery { active: "gone".into(), ..Default::default() }).active_host, "demostudio");
}

#[test]
fn statuses_change_over_time_and_raise_alerts() {
    let mut app = demo();
    assert_eq!(app.home(&HomeQuery::default()).alert_seq, 0);
    // The Turborepo build finishes after 20 s, the Claude Code session its turn after 40 s.
    app.tick(T0 + 21_000.0);
    assert_eq!(app.home(&HomeQuery::default()).alert.unwrap().title, "Turborepo is done");
    app.tick(T0 + 41_000.0);
    let home = app.home(&HomeQuery::default());
    let claude = &home.hosts[0].workspaces[0].rows[0];
    assert_eq!(claude.status, Status::Done);
    assert_eq!(claude.ago, "now");
    let alert = home.alert.expect("a Done raises a notification");
    assert_eq!(alert.title, "Claude Code is done");
    assert_eq!(alert.url, "/terminal/demostudio~1");
    assert_eq!(alert.tag, "demostudio~1");
    let seq = home.alert_seq;
    assert!(seq >= 1);
    // Codex goes Blocked -> Running -> Blocked again: Running raises nothing.
    app.tick(T0 + 26_000.0 + 20_000.0);
    app.tick(T0 + 45_500.0 + 25_000.0);
    let home = app.home(&HomeQuery::default());
    assert!(home.alert_seq > seq);
    assert!(home.alert.unwrap().title.ends_with("needs you") || home.alert_seq > seq + 1);
}

#[test]
fn connection_failures_fallbacks_and_drops() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    let form = |addr: &str| manual(addr, "t");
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
        token: "tok-1".into(),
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
    let unpinned = pairing::PairingInfo { cert_sha256: String::new(), ..manual("air.local", "t") };
    assert!(matches!(app.pair(unpinned, false), Err(PairError::Invalid(e)) if e.contains("fingerprint")));
    let malformed = pairing::PairingInfo { cert_sha256: "XYZ".into(), ..manual("air.local", "t") };
    assert!(matches!(app.pair(malformed, false), Err(PairError::Invalid(_))));
    assert_eq!(app.paired().len(), 1);
    // The files split secrets from the rest.
    let hosts = app.hosts_file();
    let secrets = app.secrets();
    assert!(!hosts.contains("tok-1") && !hosts.contains(MOCK_CERT));
    assert!(secrets.contains("tok-1") && secrets.contains(MOCK_CERT));
    // A relaunch reads both back.
    let mut again = AppCore::default();
    again.load(Some(&hosts), Some(&secrets));
    assert_eq!(again.paired().len(), 1);
    assert_eq!(again.paired()[0].token, "tok-1");
    assert_eq!(again.paired()[0].cert_sha256, MOCK_CERT);
    assert_eq!(again.host_rows()[0].trust, "pinned");
    // The next pairing never reuses an id.
    let next = again.pair(manual("air.local", "t"), false).unwrap();
    assert_eq!(next, PairOutcome::Added("h2".into()));
    // Same address with another certificate: refused unless replaced.
    let other = pairing::PairingInfo {
        cert_sha256: "ab".repeat(32),
        ..pairing::parse_payload(&format!(
            "regina://pair?host=studio.local&port=4433&fp={}&token=tok-2",
            "ab".repeat(32)
        ))
        .unwrap()
    };
    assert_eq!(
        again.pair(other.clone(), false),
        Err(PairError::PinChanged { host: "h1".into(), name: "Studio".into() })
    );
    assert_eq!(again.pair(other, true), Ok(PairOutcome::Updated("h1".into())));
    assert_eq!(again.paired()[0].token, "tok-2");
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
        "regina://pair?host=lab.local&port=4433&fp={}&token=t&name=Lab",
        "cd".repeat(32)
    ))
    .unwrap();
    let PairOutcome::Added(id) = app.pair(info, false).unwrap() else { panic!() };
    app.tick(T0);
    app.tick(T0 + 1_000.0);
    let lab = app.home(&HomeQuery { active: id, ..Default::default() });
    assert_eq!(lab.banner_kind, "failed");
    assert!(lab.banner_text.contains("does not match the pinned fingerprint"));
}

#[test]
fn hosts_rename_reorder_and_remove() {
    let mut app = AppCore::default();
    app.load(None, None);
    for a in ["a.local", "b.local", "c.local"] {
        app.pair(manual(a, "t"), false).unwrap();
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
    // A new shell lands in the workspace asked for and opens by its key.
    let new_key = app.new_terminal("demoair", "demoair~marketing-site").unwrap();
    assert!(app.terminal(&new_key).exists);
    assert_eq!(app.terminal_keys("demoair").len(), 3);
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
fn without_a_transport_hosts_fail_saying_why() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.pair(manual("studio.local", "t"), false).unwrap();
    app.tick(T0);
    let home = app.home(&HomeQuery::default());
    assert_eq!(home.banner_kind, "failed");
    assert!(home.banner_text.contains("no network transport yet"), "{}", home.banner_text);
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
fn an_expired_one_time_code_is_refused_before_dialling() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.tick(T0);
    let fp = "ab".repeat(32);
    // Expired a minute before T0.
    let old = pairing::parse_payload(&format!(
        "regina://pair?v=1&q=a.local%3A1&pin={fp}&s=x&exp={}",
        (T0 / 1000.0) as u64 - 60
    ))
    .unwrap();
    assert!(matches!(app.pair(old, false), Err(PairError::Invalid(e)) if e.contains("expired")));
    let fresh = pairing::parse_payload(&format!(
        "regina://pair?v=1&q=a.local%3A1&t=a.local%3A2&pin={fp}&s=x&exp={}",
        (T0 / 1000.0) as u64 + 600
    ))
    .unwrap();
    assert_eq!(app.pair(fresh, false), Ok(PairOutcome::Added("h1".into())));
    assert_eq!(app.paired()[0].tcp_address, "a.local:2");
    assert!(app.hosts_file().contains("a.local:2"), "the fallback address is kept");
}

#[test]
fn a_one_time_secret_is_traded_for_the_devices_token_and_never_kept_after() {
    let mut app = AppCore::default();
    app.load(None, None);
    app.set_demo(true);
    app.tick(T0);
    let code = pairing::parse_payload(&format!(
        "regina://pair?v=1&n=Mini&id=c0ffee&q=mini.local%3A4433&pin={MOCK_CERT}&s=one-time-secret&exp={}",
        (T0 / 1000.0) as u64 + 600
    ))
    .unwrap();
    let PairOutcome::Added(id) = app.pair(code, false).unwrap() else { panic!() };
    // Until the client redeems it, the secret is kept marked as one-time.
    assert!(app.paired()[0].one_time);
    assert_eq!(app.paired()[0].core_id, "c0ffee");
    assert_eq!(app.host_rows().iter().find(|r| r.id == id).unwrap().trust, "redeeming");
    let before = app.secrets();
    assert!(before.contains("one-time-secret") && before.contains("\"one_time\":true"));
    assert!(app.hosts_file().contains("c0ffee") && !app.hosts_file().contains("one-time-secret"));
    app.secrets_dirty = false;
    app.tick(T0 + 1_000.0); // dialled
    assert!(app.paired()[0].one_time, "not before the core answered");
    app.tick(T0 + 2_000.0); // connected
    // Connected: the device's token replaces the secret, and is saved.
    let h = &app.paired()[0];
    assert!(!h.one_time);
    assert_eq!(h.token, format!("demo-device-token-{id}"));
    assert!(app.secrets_dirty, "the device token must be written to the secret store");
    let after = app.secrets();
    assert!(!after.contains("one-time-secret"), "the spent secret is dropped");
    assert!(after.contains("demo-device-token-h1"));
    assert_eq!(app.host_rows().iter().find(|r| r.id == id).unwrap().trust, "pinned");
    assert!(!app.logs().iter().any(|l| l.contains("demo-device-token")), "no token in the log");
    // A relaunch dials with the device token, not the secret.
    let mut again = AppCore::default();
    again.load(Some(&app.hosts_file()), Some(&after));
    assert!(!again.paired()[0].one_time);
    assert_eq!(again.paired()[0].core_id, "c0ffee");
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
