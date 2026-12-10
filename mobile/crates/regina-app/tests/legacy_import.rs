//! The previous (desktop) app's machines and settings, imported from a real
//! copy of what it left on disk (`tests/fixtures/old-regina`): a first launch
//! takes the reachable machines (over QUIC and over ssh, and this computer's
//! core), never overwrites a host, says why it leaves the rest, and does it
//! once per generation.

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
const LAB_PIN: &str = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
const BUILD_CORE: &str = "a1b2c3d4e5f60718a1b2c3d4e5f60718";
const STUDIO_CORE: &str = "b2c3d4e5f6071829b2c3d4e5f6071829";
const LOCAL_CORE: &str = "b1946ac92492d2347c6235b4d2611184";

/// Every machine the fixture's old app could reach: the ones a first launch
/// takes, in the order the file lists them, then this computer.
const IMPORTED: [&str; 9] = [
    "build-01",
    "studio",
    "old-box",
    "lima",
    "bad-pin",
    "box-example",
    "codespace",
    "lab-ssh-quic",
    "anns-laptop",
];

/// What the fixture leaves out, one line each: two short-lived sandboxes, a
/// machine whose QUIC half is damaged and which has no target, and an entry a
/// newer core wrote.
const SKIPPED: usize = 4;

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
                // No core answers for this fixture: its config names a socket
                // that is not there, which is what a machine that is not
                // running leaves behind.
                env_socket: None,
                socket_candidates: vec![],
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

// A first launch with nothing paired takes every machine the old app could
// reach — over QUIC with the old core's own token, over ssh where that is all
// there was, and both where it had both — and this computer's core.
#[test]
fn an_empty_app_imports_the_machines_and_this_computer() {
    let fixture = Fixture::new("first");
    let mut app = app();
    assert!(app.wants_old_import());
    let report = app.import_old_store(&fixture.store());
    assert_eq!(names(&app), IMPORTED, "{:?}", app.logs());
    assert_eq!(report.imported, IMPORTED.len(), "{:?}", app.logs());

    // A machine with a QUIC record keeps it, and its ssh route beside it.
    let build = host(&app, "build-01");
    assert_eq!((build.address.as_str(), build.port), ("192.0.2.10", 4433));
    assert_eq!(build.cert_sha256, BUILD_PIN);
    assert_eq!(build.token, TOKEN);
    assert_eq!(build.core_id, BUILD_CORE);
    assert_eq!(build.tcp_address, "");
    assert_eq!((build.ssh_target.as_str(), build.ssh_session.as_str()), ("can@build-01.lan", ""));
    assert!(!build.ssh_via && build.route_kind() == "paired");
    assert_eq!(build.endpoint(), "192.0.2.10:4433");

    // The second machine's pin was written in upper case: it is a pin all the
    // same, kept in the form this app compares. Its ssh session is kept too.
    let studio = host(&app, "studio");
    assert_eq!((studio.address.as_str(), studio.port), ("192.0.2.11", 4433));
    assert_eq!(studio.cert_sha256, STUDIO_PIN);
    assert_eq!((studio.token.as_str(), studio.core_id.as_str()), (TOKEN, STUDIO_CORE));
    assert_eq!((studio.ssh_target.as_str(), studio.ssh_session.as_str()), ("192.0.2.11", "work"));

    // A machine the old core only ever reached over ssh: nothing to pin, no
    // token, and the session it ran there.
    let old_box = host(&app, "old-box");
    assert_eq!((old_box.address.as_str(), old_box.cert_sha256.as_str(), old_box.token.as_str()), ("", "", ""));
    assert_eq!(old_box.ssh_target, "can@old-box.lan");
    assert_eq!(old_box.route_kind(), "ssh");
    assert_eq!(old_box.endpoint(), "ssh can@old-box.lan");
    let example = host(&app, "box-example");
    assert_eq!((example.ssh_target.as_str(), example.ssh_session.as_str()), ("user@box.example", "work"));

    // A `via` machine is a command line, kept as one.
    let lima = host(&app, "lima");
    assert!(lima.ssh_via);
    assert_eq!(lima.ssh_target, "limactl shell sandbox --");
    assert_eq!(lima.endpoint(), "via limactl shell sandbox --");
    let codespace = host(&app, "codespace");
    assert!(codespace.ssh_via);
    assert_eq!(codespace.ssh_target, "gh codespace ssh -c abc --");

    // A machine whose QUIC pin is damaged is carried over ssh rather than lost.
    let bad = host(&app, "bad-pin");
    assert_eq!((bad.address.as_str(), bad.cert_sha256.as_str()), ("", ""));
    assert_eq!((bad.ssh_target.as_str(), bad.token.as_str()), ("can@198.51.100.7", ""));
    let lab = host(&app, "lab-ssh-quic");
    assert_eq!((lab.address.as_str(), lab.cert_sha256.as_str()), ("198.51.100.20", LAB_PIN));
    assert_eq!((lab.ssh_target.as_str(), lab.ssh_session.as_str()), ("user@lab.example", "main"));

    // This computer's own core: its listener is a wildcard bind, so it is
    // dialled on the loopback, over QUIC and over the TCP fallback, and its
    // certificate is pinned by the SHA-256 of its bytes.
    let local = host(&app, "anns-laptop");
    assert_eq!((local.address.as_str(), local.port), ("127.0.0.1", 4433));
    assert_eq!(local.tcp_address, "127.0.0.1:4434");
    assert_eq!(local.cert_sha256, CERT_PIN);
    assert_eq!((local.token.as_str(), local.core_id.as_str()), (TOKEN, LOCAL_CORE));

    // Both stores are to be written: the hosts file and the secrets.
    assert!(app.hosts_dirty && app.secrets_dirty);
    assert!(logged(&app, "old Regina: imported 9 machine(s)"), "{:?}", app.logs());
    assert_eq!(
        app.logs().iter().filter(|l| l.contains("old Regina: skipped")).count(),
        SKIPPED,
        "{:?}",
        app.logs()
    );
    assert!(!app.wants_old_import(), "the import is done and there are hosts");
}

/// The two routes, as the client is given them: a socket path is not a
/// `host:port`, and an ssh-only host has no address at all.
#[test]
fn ssh_and_socket_hosts_keep_their_route_in_the_hosts_file() {
    let fixture = Fixture::new("routes");
    let mut app = app();
    app.import_old_store(&fixture.store());
    let file = app.hosts_file();
    assert!(!file.contains(TOKEN), "no token in the hosts file: {file}");
    let mut again = AppCore::default();
    again.load(Some(&file), Some(&app.secrets()));
    let before: Vec<(String, String, bool, String, String)> = again
        .paired()
        .iter()
        .map(|h| (h.ssh_target.clone(), h.ssh_session.clone(), h.ssh_via, h.local_socket.clone(), h.address.clone()))
        .collect();
    let after: Vec<(String, String, bool, String, String)> = app
        .paired()
        .iter()
        .map(|h| (h.ssh_target.clone(), h.ssh_session.clone(), h.ssh_via, h.local_socket.clone(), h.address.clone()))
        .collect();
    assert_eq!(before, after, "every route survives a relaunch: {file}");
    // The rows say what each host trusts, and no host is shown as pinned
    // without a certificate.
    let rows = again.host_rows();
    let row = |name: &str| rows.iter().find(|r| r.name == name).unwrap();
    assert_eq!(row("build-01").trust, "pinned");
    assert_eq!(row("build-01").fingerprint, regina_app::pairing::display_fingerprint(BUILD_PIN));
    assert_eq!(row("old-box").trust, "ssh");
    assert_eq!(row("old-box").fingerprint, "no certificate: your ssh keys");
    assert_eq!(row("lima").trust, "ssh");
    assert_eq!(row("lab-ssh-quic").trust, "pinned");
    assert_eq!(row("lab-ssh-quic").fingerprint, regina_app::pairing::display_fingerprint(LAB_PIN));
    // Diagnostics name the way in, and a paired host with ssh says ssh is behind.
    let d = again.diagnostics();
    let diag = |name: &str| d.iter().find(|h| h.name == name).unwrap();
    assert_eq!(diag("old-box").fallback, "ssh to can@old-box.lan using your ssh config, agent and known_hosts");
    assert_eq!(
        diag("build-01").fallback,
        "QUIC over UDP first; pinned TCP+TLS if UDP is blocked or degraded (ssh if UDP and TCP fail)"
    );
    assert_eq!(diag("old-box").endpoint, "ssh can@old-box.lan");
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
    // Everything but build-01 (the same core, moved), the studio (the same
    // address, re-paired here) and lab-ssh-quic (the address build-01 moved
    // to). The rest is new.
    assert_eq!(report.imported, IMPORTED.len() - 3, "{:?}", app.logs());
    let dupes = ["build-01", "studio", "lab-ssh-quic"];
    let mut expected = vec!["My studio".to_string(), "build-01 (new)".to_string()];
    expected.extend(IMPORTED.iter().filter(|n| !dupes.contains(n)).map(|n| n.to_string()));
    assert_eq!(names(&app), expected, "{:?}", app.logs());
    let after: Vec<(String, String, String, String)> = app
        .paired()
        .iter()
        .take(2)
        .map(|h| (h.id.clone(), h.name.clone(), h.address.clone(), h.token.clone()))
        .collect();
    assert_eq!(before, after, "a paired host is never edited");
    assert!(logged(&app, "old Regina: skipped build-01: already paired"), "{:?}", app.logs());
    // The four machines left out, the one already paired by its core, and the
    // two whose address an existing host already has: 7.
    assert_eq!(report.skipped, SKIPPED + 3, "imported {}: {:?}", report.imported, app.logs());
}

// A damaged entry, a short-lived sandbox and a QUIC half that cannot be used
// are each left out with a line of their own; the rest still comes in, and no
// token is ever printed.
#[test]
fn what_cannot_be_imported_is_skipped_with_a_line_and_the_rest_comes_in() {
    let fixture = Fixture::new("skips");
    let store = fixture.store();
    let mut app = app();
    app.import_old_store(&store);
    assert_eq!(names(&app), IMPORTED);

    let skips: Vec<String> = app.logs().into_iter().filter(|l| l.contains("old Regina: skipped")).collect();
    assert_eq!(skips.len(), SKIPPED, "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("task-sandbox") && l.contains("short-lived")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("tmp-box") && l.contains("short-lived")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("damaged-pin") && l.contains("fingerprint")), "{skips:#?}");
    assert!(skips.iter().any(|l| l.contains("a machine") && l.contains("not a machine")), "{skips:#?}");

    // The token is in the config file, the hosts' secrets and nowhere else.
    let shown = format!("{:?} {:?} {:?}", store, app.paired(), app.logs());
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(!app.hosts_file().contains(TOKEN), "{}", app.hosts_file());
    assert!(!app.logs().iter().any(|l| l.contains(TOKEN)), "{:?}", app.logs());
    // The hosts file has the names and addresses, never a token.
    let file = app.hosts_file();
    assert!(file.contains("build-01") && file.contains("192.0.2.10"), "{file}");
    // An ssh-only host has nothing to keep in the secrets, and is not told to
    // pair again for it.
    let mut again = AppCore::default();
    again.load(Some(&file), Some(&app.secrets()));
    assert!(!logged(&again, "has no stored credentials"), "{:?}", again.logs());
    // And the secrets are where the tokens and pins went.
    let secrets = app.secrets();
    assert!(secrets.contains(TOKEN) && secrets.contains(CERT_PIN), "{secrets}");
}

// A second launch with the same files changes nothing.
#[test]
fn importing_twice_is_a_no_op() {
    let fixture = Fixture::new("twice");
    let mut app = app();
    assert_eq!(app.import_old_store(&fixture.store()).imported, IMPORTED.len());
    let (file, secrets) = (app.hosts_file(), app.secrets());
    let again = app.import_old_store(&fixture.store());
    assert_eq!((again.imported, again.skipped), (0, IMPORTED.len() + SKIPPED), "{:?}", app.logs());
    assert_eq!((app.hosts_file(), app.secrets()), (file, secrets));
    assert_eq!(app.paired().len(), IMPORTED.len());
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
    assert!(file.contains("\"old_import_version\":2"), "{file}");
    assert!(!app.wants_old_import());

    // The next launch reads the marker back and does not ask.
    let mut next = AppCore::default();
    next.load(Some(&file), Some(&secrets));
    assert!(!next.wants_old_import(), "{:?}", next.logs());
    assert_eq!(next.paired().len(), IMPORTED.len());
    // Every host removed: the machines are looked for again (nothing is
    // overwritten, and a second import adds what it can).
    let ids: Vec<String> = next.paired().iter().map(|h| h.id.clone()).collect();
    for id in &ids {
        next.remove_host(id).unwrap();
    }
    assert!(next.wants_old_import(), "an empty host list asks again");
    assert_eq!(next.import_old_store(&fixture.store()).imported, IMPORTED.len());
    assert!(!next.wants_old_import());
    // A launch that never imported keeps the marker at 0: nothing was looked for.
    let fresh = app.hosts_file();
    let mut untouched = AppCore::default();
    untouched.load(None, None);
    assert!(untouched.hosts_file().contains("\"old_import_version\":0"), "{}", untouched.hosts_file());
    assert!(fresh.contains("\"old_import_version\":2"));
}

// A build that ran the first importer (its marker was a boolean) could not
// carry the ssh machines or this computer's socket: the next launch looks
// again, adds only what is missing, and overwrites nothing.
#[test]
fn an_app_that_ran_the_first_import_takes_only_the_new_routes() {
    let fixture = Fixture::new("v1");
    let mut app = app();
    // What the first importer wrote: three QUIC hosts, and its boolean marker.
    app.pair(paired("192.0.2.10", 4433, "build-01", TOKEN, BUILD_CORE), false).unwrap();
    app.pair(paired("192.0.2.11", 4433, "studio", TOKEN, STUDIO_CORE), false).unwrap();
    app.pair(paired("127.0.0.1", 4433, "anns-laptop", TOKEN, LOCAL_CORE), false).unwrap();
    let mut file: serde_json::Value = serde_json::from_str(&app.hosts_file()).unwrap();
    let file = file.as_object_mut().unwrap();
    file.remove("old_import_version");
    file.insert("old_import_done".into(), serde_json::Value::Bool(true));
    // The file the first importer left: those three hosts and nothing else.
    let mut first = AppCore::default();
    first.load(Some(&serde_json::Value::Object(file.clone()).to_string()), Some(&app.secrets()));
    let before: Vec<regina_app::HostConfig> = first.paired().to_vec();
    assert_eq!(before.len(), 3);
    assert!(!before.iter().any(|h| !h.ssh_target.is_empty()), "the first importer carried no ssh route");
    assert!(first.wants_old_import(), "a store at the first import's generation is looked at once more");

    let report = first.import_old_store(&fixture.store());
    assert_eq!(report.imported, IMPORTED.len() - 3, "{:?}", first.logs());
    // The three the person already had are untouched: same ids, same records.
    assert_eq!(&first.paired()[..3], &before[..], "nothing is overwritten");
    // What is new: the ssh machines, and this computer over its loopback entry
    // is not added again (the same core id is there).
    let added: Vec<&str> = first.paired()[3..].iter().map(|h| h.name.as_str()).collect();
    assert_eq!(added, ["old-box", "lima", "bad-pin", "box-example", "codespace", "lab-ssh-quic"], "{:?}", first.logs());
    assert!(logged(&first, "old Regina: skipped build-01: already paired"), "{:?}", first.logs());
    // The marker moves to this build's generation: the launch after this one
    // does not ask again.
    assert!(first.hosts_file().contains("\"old_import_version\":2"), "{}", first.hosts_file());
    assert!(!first.wants_old_import());
    let after = first.hosts_file();
    let mut next = AppCore::default();
    next.load(Some(&after), Some(&first.secrets()));
    assert!(!next.wants_old_import());
    assert_eq!(next.paired().len(), IMPORTED.len());
    // A second pass adds nothing: no duplicates anywhere.
    assert_eq!(first.import_old_store(&fixture.store()).imported, 0, "{:?}", first.logs());
}

// This computer's core without a direct listener is left out, and the line
// says exactly which piece is missing.
#[test]
fn a_local_core_without_a_listener_is_skipped_with_the_reason() {
    let mut app = app();
    let store = OldStore {
        config_toml: Some(format!("socket = \"/run/user/1000/regina-core.sock\"\nquic_auth_token = \"{TOKEN}\"\n")),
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
    assert!(app.hosts_file().contains("\"old_import_version\":2"), "{}", app.hosts_file());
    // And a core with a listener but no token says that instead.
    let no_token = OldStore { config_toml: Some("quic_listen = \"0.0.0.0:4433\"\n".into()), ..store };
    let mut app = self::app();
    app.import_old_store(&no_token);
    assert!(logged(&app, "no quic_auth_token in this computer's config"), "{:?}", app.logs());
}

/// This computer's core, when something answers on its socket: the host the
/// launch code adds on every launch, with no certificate and no token, and the
/// loopback entry for the same core is not imported a second time.
#[cfg(unix)]
#[test]
fn a_live_local_socket_becomes_this_computer() {
    let fixture = Fixture::new("socket");
    let dir = std::env::temp_dir().join(format!("regina-sock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("a socket to answer on");
    let socket = path.to_string_lossy().into_owned();

    // The store reads the socket it finds: the config names a live one through
    // REGINA_SOCKET (the old core's own first choice).
    let mut at = fixture.at.clone();
    at.env_socket = Some(socket.clone());
    let store = OldStore::read(&at);
    assert_eq!(store.local_socket.as_deref(), Some(socket.as_str()), "a live socket is found: {store:?}");
    // A socket nobody answers on is not one.
    drop(listener);
    assert_eq!(OldStore::read(&at).local_socket, None, "a closed socket is not the core");

    // Another core, on the same path.
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("a socket to answer on");
    let mut app = app();
    let report = app.import_old_store(&store);
    // This computer is the socket, and its loopback entry was not imported too.
    let local = host(&app, "This computer");
    assert_eq!(local.local_socket, socket);
    assert_eq!((local.address.as_str(), local.cert_sha256.as_str(), local.token.as_str()), ("", "", ""));
    assert_eq!(local.route_kind(), "local");
    assert_eq!(local.endpoint(), socket);
    assert_eq!(report.imported, IMPORTED.len(), "the laptop is here, over its socket: {:?}", app.logs());
    assert!(!app.paired().iter().any(|h| h.name == "anns-laptop"), "{:?}", names(&app));
    assert!(
        logged(&app, "old Regina: skipped anns-laptop: reached over its local socket instead"),
        "{:?}",
        app.logs()
    );
    // The list and diagnostics say it has no certificate to show.
    let row = app.host_rows().into_iter().find(|r| r.name == "This computer").unwrap();
    assert_eq!(row.trust, "local socket");
    assert_eq!(row.fingerprint, "no certificate: local socket");
    assert_eq!(row.endpoint, socket);
    let diag = app.diagnostics().into_iter().find(|h| h.name == "This computer").unwrap();
    assert_eq!(diag.fallback, "Local core over its socket");

    // The launch code adds it on every launch, and does not add it twice.
    let core = legacy::local_core(&store).expect("the socket and this core's id");
    assert_eq!(core.1.as_deref(), Some(LOCAL_CORE));
    assert!(!app.ensure_local_core(&core.0, core.1.as_deref()), "already listed");
    assert_eq!(app.paired().iter().filter(|h| h.local_socket == socket).count(), 1);
    drop(listener);
    let _ = std::fs::remove_dir_all(&dir);
}

// With a socket alive anywhere else, this computer is still imported over its
// loopback listener, exactly as before.
#[test]
fn a_local_core_without_a_live_socket_keeps_its_loopback_entry() {
    let fixture = Fixture::new("no-socket");
    let store = fixture.store();
    assert_eq!(store.local_socket, None, "the config names a socket that is not there");
    let mut app = app();
    app.import_old_store(&store);
    let local = host(&app, "anns-laptop");
    assert_eq!((local.address.as_str(), local.port), ("127.0.0.1", 4433));
    assert_eq!((local.local_socket.as_str(), local.ssh_target.as_str()), ("", ""));
    // The launch code has nothing to add: no core answers.
    assert_eq!(legacy::local_core(&store), None);
    assert!(!app.ensure_local_core("", None), "an empty socket is no core");
}

// A host is considered twice: the socket it answers on, and this core's id.
#[test]
fn this_computer_is_added_once_and_stays_removed_once_removed() {
    let mut app = app();
    assert!(app.ensure_local_core("/run/user/1000/regina-core/default.sock", Some(LOCAL_CORE)));
    assert!(app.hosts_dirty && app.secrets_dirty);
    let id = app.paired()[0].id.clone();
    assert_eq!(
        (app.paired()[0].name.as_str(), app.paired()[0].local_socket.as_str()),
        ("This computer", "/run/user/1000/regina-core/default.sock")
    );
    // Idempotent: the same socket, and the same core at another path, add nothing.
    assert!(!app.ensure_local_core("/run/user/1000/regina-core/default.sock", Some(LOCAL_CORE)), "the same socket");
    assert!(
        !app.ensure_local_core("/run/user/1000/regina-core/work.sock", Some(LOCAL_CORE)),
        "the same core, another path"
    );
    assert!(app.ensure_local_core("/run/user/1000/regina-core/main.sock", None), "another core is another host");
    assert_eq!(app.paired().len(), 2);
    // Removed by the person: never added back, and the removal survives the file.
    let main = app.paired()[1].id.clone();
    app.remove_host(&main).unwrap();
    assert!(app.local_removed());
    assert!(!app.ensure_local_core("/run/user/1000/regina-core/main.sock", None), "removed");
    let file = app.hosts_file();
    assert!(file.contains("\"local_removed\":true"), "{file}");
    let mut next = AppCore::default();
    next.load(Some(&file), Some(&app.secrets()));
    assert!(next.local_removed());
    assert!(!next.ensure_local_core("/run/user/1000/regina-core/main.sock", None), "the removal is kept with the hosts");
    assert_eq!(next.paired().len(), 1);
    // The import over an empty host list does not bring it back either.
    let store = OldStore {
        local_socket: Some("/run/user/1000/regina-core/main.sock".into()),
        ..Default::default()
    };
    let report = next.import_old_store(&store);
    assert_eq!(report.imported, 0, "{:?}", next.logs());
    assert!(next.paired().iter().any(|h| h.id == id), "the one host here is still here");
    assert!(
        logged(&next, "old Regina: skipped This computer: it was removed on this computer"),
        "{:?}",
        next.logs()
    );
    // A pairing or a plain host removal does not set it.
    let mut plain = self::app();
    plain.pair(paired("10.0.0.2", 4433, "box", TOKEN, ""), false).unwrap();
    let id2 = plain.paired()[0].id.clone();
    plain.remove_host(&id2).unwrap();
    assert!(!plain.local_removed(), "a paired host is not this computer");
    // Nor does this host's own removal pass its socket on to someone else.
    assert!(app.paired().iter().any(|h| h.id == id));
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
        env_socket: None,
        socket_candidates: vec![],
    };
    let store = OldStore::read(&at);
    assert_eq!(
        format!("{store:?}"),
        "OldStore { machines: None, config_toml: None, core_json: None, cert_der: None, settings: None, \
         local_socket: None }"
    );
    assert!(!legacy::plan(&store).found);
    let mut app = app();
    let report = app.import_old_store(&store);
    assert_eq!((report.imported, report.skipped), (0, 0));
    assert!(app.paired().is_empty());
    assert!(app.hosts_file().contains("\"old_import_version\":0"), "{}", app.hosts_file());
    assert!(app.wants_old_import());
    // No socket either, so the launch code adds nothing.
    assert_eq!(legacy::local_core(&store), None);
}

// A name is a label: a host of the same name at another address stays, and
// the imported one is added beside it.
#[test]
fn the_same_name_at_another_address_stays_two_hosts() {
    let fixture = Fixture::new("names");
    let mut app = app();
    app.pair(paired("203.0.113.4", 4433, "anns-laptop", "another-token-0123456789", ""), false).unwrap();
    let report = app.import_old_store(&fixture.store());
    assert_eq!(report.imported, IMPORTED.len(), "{:?}", app.logs());
    let same: Vec<(&str, &str)> = app.paired().iter().map(|h| (h.name.as_str(), h.address.as_str())).collect();
    assert_eq!(
        same,
        vec![
            ("anns-laptop", "203.0.113.4"),
            ("build-01", "192.0.2.10"),
            ("studio", "192.0.2.11"),
            ("old-box", ""),
            ("lima", ""),
            ("bad-pin", ""),
            ("box-example", ""),
            ("codespace", ""),
            ("lab-ssh-quic", "198.51.100.20"),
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
