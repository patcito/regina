//! The previous (desktop) app's machines and settings, imported from a real
//! copy of what it left on disk (`tests/fixtures/old-regina`): a first launch
//! takes the reachable machines and this computer's core, never overwrites a
//! host, says why it leaves the rest, and does it once.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use regina_app::core::AppCore;
use regina_app::legacy::{self, Locations, OldStore};
use regina_app::pairing::PairingInfo;

const TOKEN: &str = "fixture-token-0123456789abcdef";
/// `sha256sum` of the fixture's `quic-cert.der`, computed once by hand.
const CERT_PIN: &str = "6079d42600633962105f3017dff3c3274ec0502035308c69ed40ae0ed78eeea6";
const BUILD_PIN: &str = "596c156c5152a7e9b4793b5fdf94f78b5c560df5af5933a0e56f9856f0a20882";
const STUDIO_PIN: &str = "01b9c3e52607c88929dcfb0a86c4d35196e6f12c7a7af37be65dcb205c1f145e";
const BUILD_CORE: &str = "a1b2c3d4e5f60718a1b2c3d4e5f60718";
const STUDIO_CORE: &str = "b2c3d4e5f6071829b2c3d4e5f6071829";

/// A throwaway copy of the fixture tree, and where the old app would have
/// kept it (`state/`, `config/config.toml`, `app/settings.json`).
struct Fixture {
    dir: PathBuf,
    at: Locations,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old-regina");
        let dir = std::env::temp_dir().join(format!(
            "regina-old-{}-{name}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let files = [
            "state/machines.json",
            "state/core.json",
            "state/quic-cert.der",
            "config/config.toml",
            "app/settings.json",
        ];
        for file in files {
            let to = dir.join(file);
            std::fs::create_dir_all(to.parent().expect("a parent")).unwrap();
            std::fs::copy(source.join(file), &to).unwrap();
        }
        Fixture {
            at: Locations {
                state: dir.join("state"),
                config_file: dir.join("config").join("config.toml"),
                app_settings: dir.join("app").join("settings.json"),
            },
            dir,
        }
    }

    fn store(&self) -> OldStore {
        OldStore::read(&self.at)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn app() -> AppCore {
    let mut app = AppCore::default();
    app.load(None, None);
    app
}

fn host<'a>(app: &'a AppCore, name: &str) -> &'a regina_app::HostConfig {
    app.paired().iter().find(|h| h.name == name).unwrap_or_else(|| panic!("no host named {name}: {:?}", names(app)))
}

fn names(app: &AppCore) -> Vec<String> {
    app.paired().iter().map(|h| h.name.clone()).collect()
}

fn logged(app: &AppCore, needle: &str) -> bool {
    app.logs().iter().any(|l| l.contains(needle))
}

/// A host paired before the upgrade, as the app has it now.
fn paired(address: &str, port: u16, name: &str, token: &str, core_id: &str) -> PairingInfo {
    PairingInfo {
        address: address.into(),
        port,
        cert_sha256: "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060".into(),
        token: token.into(),
        name: name.into(),
        core_id: core_id.into(),
        ..Default::default()
    }
}

// A first launch with nothing paired takes every machine the old app reached
// over QUIC, with the old core's own token, and this computer's core.
#[test]
fn an_empty_app_imports_the_machines_and_this_computer() {
    let fixture = Fixture::new("first");
    let mut app = app();
    assert!(app.wants_old_import());
    let report = app.import_old_store(&fixture.store());
    assert_eq!(names(&app), vec!["build-01", "studio", "anns-laptop"], "{:?}", app.logs());
    assert_eq!(report.imported, 3, "{:?}", app.logs());

    let build = host(&app, "build-01");
    assert_eq!((build.address.as_str(), build.port), ("192.0.2.10", 4433));
    assert_eq!(build.cert_sha256, BUILD_PIN);
    assert_eq!(build.token, TOKEN);
    assert_eq!(build.core_id, BUILD_CORE);
    assert_eq!(build.tcp_address, "");

    // The second machine's pin was written in upper case: it is a pin all the
    // same, kept in the form this app compares.
    let studio = host(&app, "studio");
    assert_eq!((studio.address.as_str(), studio.port), ("192.0.2.11", 4433));
    assert_eq!(studio.cert_sha256, STUDIO_PIN);
    assert_eq!((studio.token.as_str(), studio.core_id.as_str()), (TOKEN, STUDIO_CORE));

    // This computer's own core: its listener is a wildcard bind, so it is
    // dialled on the loopback, over QUIC and over the TCP fallback, and its
    // certificate is pinned by the SHA-256 of its bytes.
    let local = host(&app, "anns-laptop");
    assert_eq!((local.address.as_str(), local.port), ("127.0.0.1", 4433));
    assert_eq!(local.tcp_address, "127.0.0.1:4434");
    assert_eq!(local.cert_sha256, CERT_PIN);
    assert_eq!((local.token.as_str(), local.core_id.as_str()), (TOKEN, "b1946ac92492d2347c6235b4d2611184"));

    // Both stores are to be written: the hosts file and the secrets.
    assert!(app.hosts_dirty && app.secrets_dirty);
    assert!(logged(&app, "old Regina: imported 3 machine(s)"), "{:?}", app.logs());
    assert!(!app.wants_old_import(), "the import is done and there are hosts");
}

// An upgrade with hosts already paired edits none of them, and adds none of
// theirs again: the same address and port, or the same core, is the host.
#[test]
fn existing_hosts_are_untouched_and_their_duplicates_are_not_added() {
    let fixture = Fixture::new("existing");
    let mut app = app();
    // The studio, paired here under another name and with another token.
    app.pair(paired("192.0.2.11", 4433, "My studio", "another-token-0123456789", ""), false).unwrap();
    // build-01, moved to another address since: the same core, so still here.
    app.pair(paired("198.51.100.20", 4433, "build-01 (new)", "yet-another-token-0123", BUILD_CORE), false).unwrap();
    let before: Vec<(String, String, String, String)> =
        app.paired().iter().map(|h| (h.id.clone(), h.name.clone(), h.address.clone(), h.token.clone())).collect();

    let report = app.import_old_store(&fixture.store());
    // Only this computer's core is new.
    assert_eq!(report.imported, 1, "{:?}", app.logs());
    assert_eq!(names(&app), vec!["My studio", "build-01 (new)", "anns-laptop"], "{:?}", app.logs());
    let after: Vec<(String, String, String, String)> = app
        .paired()
        .iter()
        .take(2)
        .map(|h| (h.id.clone(), h.name.clone(), h.address.clone(), h.token.clone()))
        .collect();
    assert_eq!(before, after, "a paired host is never edited");
    assert!(logged(&app, "old Regina: skipped build-01: already paired"), "{:?}", app.logs());
    assert_eq!(report.skipped, 7, "five machines left out plus the two duplicates: {:?}", app.logs());
}

// A damaged entry, an ssh-only machine and a bad pin are each left out with a
// line of their own; the rest still comes in, and no token is ever printed.
#[test]
fn what_cannot_be_imported_is_skipped_with_a_line_and_the_rest_comes_in() {
    let fixture = Fixture::new("skips");
    let store = fixture.store();
    let mut app = app();
    app.import_old_store(&store);
    assert_eq!(names(&app), vec!["build-01", "studio", "anns-laptop"]);

    let skips: Vec<String> = app.logs().into_iter().filter(|l| l.contains("old Regina: skipped")).collect();
    assert_eq!(skips.len(), 5, "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("old-box") && l.contains("rgn pair")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("lima") && l.contains("rgn pair")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("task-sandbox") && l.contains("short-lived")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("bad-pin") && l.contains("fingerprint")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("a machine") && l.contains("not a machine")), "{skips:#?}");

    // The token is in the config file, the hosts' secrets and nowhere else.
    let shown = format!("{:?} {:?} {:?}", store, app.paired(), app.logs());
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(!app.hosts_file().contains(TOKEN), "{}", app.hosts_file());
    assert!(!app.logs().iter().any(|l| l.contains(TOKEN)), "{:?}", app.logs());
    // The hosts file has the names and addresses, never a token.
    let file = app.hosts_file();
    assert!(file.contains("build-01") && file.contains("192.0.2.10"), "{file}");
    // And the secrets are where the tokens and pins went.
    let secrets = app.secrets();
    assert!(secrets.contains(TOKEN) && secrets.contains(CERT_PIN), "{secrets}");
}

// A second launch with the same files changes nothing.
#[test]
fn importing_twice_is_a_no_op() {
    let fixture = Fixture::new("twice");
    let mut app = app();
    assert_eq!(app.import_old_store(&fixture.store()).imported, 3);
    let (file, secrets) = (app.hosts_file(), app.secrets());
    let again = app.import_old_store(&fixture.store());
    assert_eq!((again.imported, again.skipped), (0, 8), "{:?}", app.logs());
    assert_eq!((app.hosts_file(), app.secrets()), (file, secrets));
    assert_eq!(app.paired().len(), 3);
}

// The marker: a done import keeps a launch from asking again, until the host
// list is empty (the person removed every host).
#[test]
fn the_import_is_asked_for_until_it_is_done_and_the_hosts_are_gone() {
    let fixture = Fixture::new("marker");
    let mut app = app();
    assert!(app.wants_old_import(), "a first launch asks");
    app.import_old_store(&fixture.store());
    let file = app.hosts_file();
    let secrets = app.secrets();
    assert!(file.contains("old_import_done"), "{file}");
    assert!(!app.wants_old_import());

    // The next launch reads the marker back and does not ask.
    let mut next = AppCore::default();
    next.load(Some(&file), Some(&secrets));
    assert!(!next.wants_old_import(), "{:?}", next.logs());
    assert_eq!(next.paired().len(), 3);
    // Every host removed: the machines are looked for again (nothing is
    // overwritten, and a second import adds what it can).
    next.remove_host("h1").unwrap();
    next.remove_host("h2").unwrap();
    next.remove_host("h3").unwrap();
    assert!(next.wants_old_import(), "an empty host list asks again");
    assert_eq!(next.import_old_store(&fixture.store()).imported, 3);
    assert!(!next.wants_old_import());
    // A launch that never imported keeps the marker out of its file.
    let fresh = app.hosts_file();
    let mut untouched = AppCore::default();
    untouched.load(None, None);
    assert!(!untouched.hosts_file().contains("old_import_done"), "{}", untouched.hosts_file());
    assert!(fresh.contains("old_import_done"));
}

// This computer's core without a direct listener is left out, and the line
// says exactly which piece is missing.
#[test]
fn a_local_core_without_a_listener_is_skipped_with_the_reason() {
    let mut app = app();
    let store = OldStore {
        config_toml: Some(format!("socket = \"/run/user/1000/herdr-core.sock\"\nquic_auth_token = \"{TOKEN}\"\n")),
        core_json: Some("{\"id\":\"0123456789abcdef\",\"name\":\"anns-laptop\"}".into()),
        cert_der: Some(vec![1u8; 100]),
        ..Default::default()
    };
    let report = app.import_old_store(&store);
    assert_eq!((report.imported, report.skipped), (0, 1));
    assert!(app.paired().is_empty());
    assert!(
        logged(&app, "old Regina: skipped This computer: no direct listener in this computer's config"),
        "{:?}",
        app.logs()
    );
    // The old app left a core: the import is still done, so it is not tried again.
    assert!(app.hosts_file().contains("old_import_done"), "{}", app.hosts_file());
    // And a core with a listener but no token says that instead.
    let no_token = OldStore { config_toml: Some("quic_listen = \"0.0.0.0:4433\"\n".into()), ..store };
    let mut app = self::app();
    app.import_old_store(&no_token);
    assert!(logged(&app, "no quic_auth_token in this computer's config"), "{:?}", app.logs());
}

// Nothing of the old app on this computer: nothing is imported and nothing is
// marked done, so a later launch (with the old app still there) still tries.
#[test]
fn no_old_store_is_not_found_and_marks_nothing_done() {
    let dir = std::env::temp_dir().join(format!("regina-old-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let at = Locations {
        state: dir.join("state"),
        config_file: dir.join("config").join("config.toml"),
        app_settings: dir.join("app").join("settings.json"),
    };
    let store = OldStore::read(&at);
    assert_eq!(
        format!("{store:?}"),
        "OldStore { machines: None, config_toml: None, core_json: None, cert_der: None, settings: None }"
    );
    assert!(!legacy::plan(&store).found);
    let mut app = app();
    let report = app.import_old_store(&store);
    assert_eq!((report.imported, report.skipped), (0, 0));
    assert!(app.paired().is_empty());
    assert!(!app.hosts_file().contains("old_import_done"), "{}", app.hosts_file());
    assert!(app.wants_old_import());
}

// A name is a label: a host of the same name at another address stays, and
// the imported one is added beside it.
#[test]
fn the_same_name_at_another_address_stays_two_hosts() {
    let fixture = Fixture::new("names");
    let mut app = app();
    app.pair(paired("203.0.113.4", 4433, "anns-laptop", "another-token-0123456789", ""), false).unwrap();
    let report = app.import_old_store(&fixture.store());
    assert_eq!(report.imported, 3, "{:?}", app.logs());
    let same: Vec<(&str, &str)> = app.paired().iter().map(|h| (h.name.as_str(), h.address.as_str())).collect();
    assert_eq!(
        same,
        vec![
            ("anns-laptop", "203.0.113.4"),
            ("build-01", "192.0.2.10"),
            ("studio", "192.0.2.11"),
            ("anns-laptop", "127.0.0.1"),
        ]
    );
}

// The old app's settings, mapped onto this app's: the theme and the
// appearance, the font and its size, and the three switches; what the old
// file did not say is not carried.
#[test]
fn the_old_settings_map_onto_this_apps() {
    let fixture = Fixture::new("settings");
    let carry = legacy::settings_plan(&fixture.store());
    assert!(carry.found);
    // "ink" was one of the old app's dark presets.
    assert_eq!(carry.theme_id, "regina-dark");
    assert_eq!(carry.appearance, "dark");
    assert_eq!(carry.font_family, "JetBrains Mono");
    assert_eq!(carry.font_size, 15.0);
    // The old app wrote `echo_prediction` only when it was off (on was its
    // default), and the underline only when it was on: neither is here.
    assert_eq!(carry.echo_prediction, "");
    assert_eq!(carry.prediction_underline, "");
    // "left" is Option-as-Alt on, and this app has it on or off.
    assert_eq!(carry.option_as_alt, "on");
    // A theme pair takes the dark one; a theme this app does not have is not carried.
    let settings = |text: &str| legacy::settings_plan(&OldStore { settings: Some(text.into()), ..Default::default() });
    assert_eq!(settings("{\"theme\":{\"light\":\"paper\",\"dark\":\"ink\"}}").theme_id, "regina-dark");
    assert_eq!(
        settings("{\"theme\":{\"light\":\"paper\",\"dark\":\"ink\"},\"appearance\":\"light\"}").theme_id,
        "regina-light"
    );
    assert_eq!(settings("{\"theme\":\"win98\"}").theme_id, "");
    assert_eq!(settings("{\"appearance\":\"system\"}").appearance, "auto");
    assert_eq!(settings("{\"font\":\"Fira Code\",\"font_size\":99}").font_size, 28.0);
    assert_eq!(settings("{\"echo_prediction\":false}").echo_prediction, "off");
    assert_eq!(settings("{\"echo_prediction_underline\":true}").prediction_underline, "on");
    assert_eq!(settings("{\"option_as_alt\":\"off\"}").option_as_alt, "off");
    // No settings file at all: nothing found, nothing carried.
    assert!(!legacy::settings_plan(&OldStore::default()).found);
}
