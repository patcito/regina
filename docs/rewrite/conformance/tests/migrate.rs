//! COMPAT.md H9: importing a previous server's state (`rgn migrate`,
//! `server.status.previous_state`, `server.import_previous`).
//!
//! `fixtures/previous/` is a state folder written by the 0.1.39 release (its
//! layout, registry, documents and saved screen), with the previous app's
//! prefix replaced by `prev`: the import finds folders by their layout, so the
//! prefix is whatever the folder is called. `machines.json` is written by hand
//! (adding a machine needs a line), with one `via` machine that must not be
//! imported. Set `REGINA_PREVIOUS_BIN` to a 0.1.39 binary to also run the live
//! upgrade test (its programs keep running across the import).

use regina_conformance::Plain;
use regina_conformance::golden;
use regina_conformance::server::{Server, eventually, free_port, set_mode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const TOKEN: &str = "migrate-test-token-0123456789";

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// Copies the fixture into `dir`, private as a core leaves it.
fn place_fixture(dir: &Path) {
    let fixture = golden::fixtures().join("previous");
    std::fs::create_dir_all(dir.join("screens")).unwrap();
    for (from, to) in [(fixture.clone(), dir.to_path_buf()), (fixture.join("screens"), dir.join("screens"))] {
        for e in std::fs::read_dir(&from).unwrap().flatten() {
            if e.file_type().unwrap().is_file() {
                std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
                set_mode(&to.join(e.file_name()), 0o600);
            }
        }
    }
    for d in [dir.to_path_buf(), dir.join("screens"), dir.parent().unwrap().to_path_buf()] {
        set_mode(&d, 0o700);
    }
}

/// The previous state folder of a world: `<state home>/prev-core/<session>`.
fn previous_dir(s: &Server) -> PathBuf {
    s.root.join("state/prev-core").join(&s.session)
}

/// A certificate and key as a core writes them (`quic-cert.der`, `quic-key.der`),
/// made by the binary under test in a world of its own; returns their pin.
fn make_identity(into: &Path) -> String {
    let s = Server::new();
    s.write_config(&format!("quic_listen = \"127.0.0.1:{}\"\nquic_auth_token = \"{TOKEN}\"\n", free_port()));
    let st = s.start();
    let pin = st["quic_cert_sha256"].as_str().expect("a pinned certificate").to_string();
    for f in ["quic-cert.der", "quic-key.der"] {
        std::fs::copy(s.state_dir().join(f), into.join(f)).unwrap();
        set_mode(&into.join(f), 0o600);
    }
    pin
}

/// A world with a previous server's state folder, its config and its app's
/// settings: returns the pin of its certificate.
fn previous_world(s: &Server) -> String {
    let dir = previous_dir(s);
    place_fixture(&dir);
    let pin = make_identity(&dir);
    let cfg = s.root.join("config/prev-core");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("config.toml"), format!("quic_listen = \"127.0.0.1:{}\"\nquic_auth_token = \"{TOKEN}\"\n", free_port())).unwrap();
    set_mode(&cfg.join("config.toml"), 0o600);
    let app = s.root.join("config/prev-app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("settings.json"), r#"{"theme":"previous"}"#).unwrap();
    set_mode(&app, 0o700);
    set_mode(&app.join("settings.json"), 0o600);
    pin
}

fn status(s: &Server) -> Value {
    s.cli_json(&["server", "status"])
}

/// What the imported state must look like (H9 plus the app key renames).
async fn check_imported(s: &Server, pin: &str) {
    let st = status(s);
    s.remember(&st);
    let fixture = read_json(&golden::fixtures().join("previous/core.json"));
    assert_eq!(st["core"]["id"], fixture["id"], "the previous identity: paired apps know this core");
    assert!(st.get("previous_state").is_none(), "nothing offered once imported: {st}");
    assert_eq!(st["quic_cert_sha256"], pin, "the same certificate: pinned phones keep working");
    assert!(s.state_dir().join("imported.json").exists());
    let mut p = Plain::unix(&s.socket()).await;
    let doc = p.call("doc.get", json!({"name": "regina-app"})).await;
    assert_eq!(doc["version"], 1, "the layout document, under the current app's name: {doc}");
    assert_eq!(doc["value"]["spaces"][0]["id"], "s1");
    assert_eq!(p.call("doc.get", json!({"name": "prev-app"})).await["version"], 0, "renamed, not copied");
    let all = p.call("terminal.list", json!({"all": true})).await;
    let t = all["terminals"].as_array().unwrap().iter().find(|t| t["name"] == "old").cloned().expect("the finished terminal came along");
    assert_eq!(t["labels"], json!({"mine": "x", "regina.space": "s1", "regina.tab": "t1"}));
    let rd = p.call("terminal.read", json!({"terminal": "old"})).await;
    assert!(rd["text"].as_str().unwrap_or_default().contains("previous-out"), "its saved screen: {rd}");
    let m = p.call("machine.list", json!({})).await;
    let names: Vec<&str> = m["machines"].as_array().unwrap().iter().filter_map(|m| m["name"].as_str()).collect();
    assert!(names.contains(&"box"), "{m}");
    assert!(!names.contains(&"jump"), "a via command line is never imported: {m}");
    let cfg = std::fs::read_to_string(s.config_path()).expect("the previous config.toml came along");
    assert!(cfg.contains(TOKEN), "the pairing token with it");
    let settings = std::fs::read_to_string(s.root.join("config/regina-app/settings.json")).expect("the app's settings came along");
    assert!(settings.contains("previous"));
}

#[tokio::test(flavor = "multi_thread")]
async fn h9a_auto_finds_the_previous_state_and_imports_it() {
    let s = Server::new();
    let pin = previous_world(&s);
    // A fresh core offers it once (H9 notice).
    s.start();
    let st = eventually(10, "previous_state in server.status", || status(&s).get("previous_state").cloned());
    assert_eq!(st["path"], previous_dir(&s).to_string_lossy().as_ref());
    assert_eq!((st["terminals"].as_u64(), st["live"].as_u64()), (Some(1), Some(0)));
    assert!(s.core_log().contains("a previous server's state is at"), "{}", s.core_log());
    let check = s.cli_json(&["migrate", "--auto", "--check"]);
    assert_eq!(check["previous_state"]["path"], st["path"]);
    // A core that never had a terminal is replaced without --force.
    let out = s.cli_json(&["migrate", "--auto"]);
    s.remember(&out);
    let m = &out["migrated"];
    assert_eq!(m["layout_renamed"], true, "{out}");
    assert_eq!(m["labels_renamed"], 2);
    assert_eq!(m["config"], "copied");
    assert!(m["left_out"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().starts_with("jump:")), "{out}");
    check_imported(&s, &pin).await;
    // And not offered again: the check says nothing, a second import needs --force.
    assert_eq!(s.cli_json(&["migrate", "--auto", "--check"])["previous_state"], Value::Null);
    let again = s.cli(&["migrate", "--auto"]);
    assert!(!again.status.success(), "already imported: {}", String::from_utf8_lossy(&again.stderr));
}

#[tokio::test(flavor = "multi_thread")]
async fn h9b_the_apps_button_imports_through_the_api() {
    let s = Server::new();
    let pin = previous_world(&s);
    let st = s.start();
    eventually(10, "previous_state", || status(&s).get("previous_state").cloned());
    let mut p = Plain::unix(&s.socket()).await;
    let r = p.call("server.import_previous", json!({})).await;
    assert_eq!(r["importing"], true, "{r}");
    drop(p);
    let fixture = read_json(&golden::fixtures().join("previous/core.json"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let out = s.cli(&["server", "status"]);
        if serde_json::from_slice::<Value>(&out.stdout).is_ok_and(|v| v["core"]["id"] == fixture["id"]) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no core on the imported state in 30 s; core.log:\n{}", s.core_log());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_ne!(status(&s)["pid"], st["pid"], "a new core process");
    check_imported(&s, &pin).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn h9c_nothing_found_nothing_offered() {
    let s = Server::new();
    let st = s.start();
    assert!(st.get("previous_state").is_none());
    assert_eq!(s.cli_json(&["migrate", "--auto", "--check"])["previous_state"], Value::Null);
    let out = s.cli(&["migrate", "--auto"]);
    assert_eq!(out.status.code(), Some(3), "not_found: {}", String::from_utf8_lossy(&out.stderr));
    let mut p = Plain::unix(&s.socket()).await;
    let e = p.call_raw("server.import_previous", json!({})).await;
    assert_eq!(e["error"]["data"]["kind"], "not_found", "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn h9d_a_previous_state_others_could_write_is_refused() {
    let s = Server::new();
    let dir = previous_dir(&s);
    place_fixture(&dir);
    set_mode(&dir.join("terminals.json"), 0o666);
    assert_eq!(s.cli_json(&["migrate", "--auto", "--check"])["previous_state"], Value::Null, "not found by --auto");
    let out = s.cli(&["migrate", "--from", &dir.to_string_lossy()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a server's state folder"), "{}", String::from_utf8_lossy(&out.stderr));
    // A symlinked registry is not followed.
    set_mode(&dir.join("terminals.json"), 0o600);
    std::fs::rename(dir.join("terminals.json"), s.root.join("work/elsewhere.json")).unwrap();
    std::os::unix::fs::symlink(s.root.join("work/elsewhere.json"), dir.join("terminals.json")).unwrap();
    let out = s.cli(&["migrate", "--from", &dir.to_string_lossy()]);
    assert!(!out.status.success(), "a symlink is refused");
    assert!(!s.state_dir().join("core.json").exists(), "nothing was written");
    // adopt.json naming something that is not a socket of this user is ignored.
    std::fs::create_dir_all(s.state_dir()).unwrap();
    std::fs::write(s.state_dir().join("adopt.json"), json!({"holders": [s.root.join("work/elsewhere.json")]}).to_string()).unwrap();
    s.start();
    assert!(s.core_log().contains("adopt.json: not adopting"), "{}", s.core_log());
}

/// The real upgrade: a 0.1.39 core runs a program, `rgn migrate --auto`
/// moves it here and the program never stops.
#[tokio::test(flavor = "multi_thread")]
async fn h9e_a_running_previous_release_is_adopted() {
    let Some(old) = std::env::var_os("REGINA_PREVIOUS_BIN").map(PathBuf::from) else {
        eprintln!("skipped: set REGINA_PREVIOUS_BIN to a 0.1.39 binary");
        return;
    };
    let mut s = Server::new();
    // The previous release's default session.
    s.session = "default".into();
    let old_cli = |args: &[&str]| {
        let mut c = std::process::Command::new(&old);
        c.env_clear().envs(s.env().into_iter().filter(|(k, _)| k != "REGINA_SESSION")).args(args).current_dir(s.work());
        let out = c.output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null)
    };
    let run = old_cli(&["run", "--bg", "--name", "kept", "--", "sh"]);
    assert_eq!(run["state"], "live", "{run}");
    // The app's label, with the prefix the previous release's folders carry.
    let prefix = std::fs::read_dir(s.root.join("state"))
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().strip_suffix("-core").map(String::from))
        .find(|p| p != "regina")
        .expect("the previous release's state folder");
    old_cli(&["label", "kept", &format!("{prefix}.space=s9")]);
    old_cli(&["send", "kept", "echo before-$((40+2))"]);
    let pid = eventually(10, "the program's pid", || {
        let v = old_cli(&["get", "kept"]);
        v["pid"].as_i64().or(v["terminal"]["pid"].as_i64())
    });
    let out = s.cli_json(&["migrate", "--auto"]);
    s.remember(&out);
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": "kept"})).await;
    assert_eq!(g["pid"], pid, "the same program, never restarted: {g}");
    assert_eq!(g["state"], "live");
    assert_eq!(g["screen"], "exact", "a planned handover: {g}");
    assert_eq!(g["labels"]["regina.space"], "s9", "{g}");
    let rd = p.call("terminal.read", json!({"terminal": "kept"})).await;
    assert!(rd["text"].as_str().unwrap().contains("before-42"), "{rd}");
    s.refresh_pids();
}

fn alive(pid: i64) -> bool {
    // kill(pid, 0): every Unix has it, not only Linux's /proc.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// The core looks for a previous state before it answers anyone, so the very
/// first `server.status` already offers it (an app asks once per
/// connection). A state home crowded with other folders makes a scan that
/// runs after the core started answering lose that race.
#[tokio::test(flavor = "multi_thread")]
async fn h9f_the_first_status_already_offers_the_previous_state() {
    let s = Server::new();
    previous_world(&s);
    for i in 0..4000 {
        let d = s.root.join(format!("state/other-{i}")).join(&s.session);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("core.json"), r#"{"id":"0123456789abcdef0123456789abcdef"}"#).unwrap();
    }
    let st = s.start();
    assert_eq!(st["previous_state"]["path"], previous_dir(&s).to_string_lossy().as_ref(), "the first status offers it: {st}");
}

/// Two presses of the import button start one import: the second call
/// answers the running one's status.
#[tokio::test(flavor = "multi_thread")]
async fn h9g_two_import_calls_start_one_import() {
    let s = Server::new();
    previous_world(&s);
    s.start();
    eventually(10, "previous_state", || status(&s).get("previous_state").cloned());
    let mut p = Plain::unix(&s.socket()).await;
    let first = p.call_raw("server.import_previous", json!({})).await;
    let second = p.call_raw("server.import_previous", json!({})).await;
    assert_eq!(first["result"]["importing"], true, "{first}");
    assert_eq!(second["result"], first["result"], "the running import's status, not a second import: {second}");
    drop(p);
    let fixture = read_json(&golden::fixtures().join("previous/core.json"));
    let st = eventually(30, "a core on the imported state", || {
        let out = s.cli(&["server", "status"]);
        serde_json::from_slice::<Value>(&out.stdout).ok().filter(|v| v["core"]["id"] == fixture["id"])
    });
    s.remember(&st);
    // A second import would hand this core over again and import again.
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let now = status(&s);
        s.remember(&now);
        assert_eq!(now["pid"], st["pid"], "the imported core was handed over again:\n{}", s.core_log());
    }
    let log = s.core_log();
    assert_eq!(log.matches("\"migrated\"").count(), 1, "one import ran:\n{log}");
    assert!(!log.contains("{\"error\":"), "and nothing failed:\n{log}");
    assert!(st.get("import_error").is_none(), "{st}");
}

/// An import that fails is said in `server.status.import_error` (an app must
/// not take it for success), and the core that was asked stays up: a folder
/// that would fail is checked before any core hands over.
#[tokio::test(flavor = "multi_thread")]
async fn h9h_a_failed_import_is_reported() {
    let s = Server::new();
    previous_world(&s);
    let st0 = s.start();
    eventually(10, "previous_state", || status(&s).get("previous_state").cloned());
    // The registry becomes writable by others after the core offered it.
    set_mode(&previous_dir(&s).join("terminals.json"), 0o666);
    let mut p = Plain::unix(&s.socket()).await;
    let r = p.call("server.import_previous", json!({})).await;
    assert_eq!(r["importing"], true, "{r}");
    let st = eventually(30, "the import's failure in server.status", || {
        let v = status(&s);
        (v.get("import_error").is_some() && v.get("importing").is_none()).then_some(v)
    });
    assert_eq!(st["pid"], st0["pid"], "the same core: nothing was handed over");
    let e = &st["import_error"];
    assert!(e["message"].as_str().unwrap().contains("terminals.json"), "{e}");
    assert_eq!(e["from"], previous_dir(&s).to_string_lossy().as_ref());
    assert!(st.get("previous_state").is_some(), "still offered, to try again: {st}");
    // Fixed and pressed again: the failure is gone, the import runs.
    set_mode(&previous_dir(&s).join("terminals.json"), 0o600);
    let r = p.call("server.import_previous", json!({})).await;
    assert_eq!(r["importing"], true, "{r}");
    drop(p);
    let fixture = read_json(&golden::fixtures().join("previous/core.json"));
    let st = eventually(30, "a core on the imported state", || {
        let out = s.cli(&["server", "status"]);
        serde_json::from_slice::<Value>(&out.stdout).ok().filter(|v| v["core"]["id"] == fixture["id"])
    });
    s.remember(&st);
    assert!(st.get("import_error").is_none(), "{st}");
}

/// While an import replaces this session's state no terminal starts here
/// (it would be lost with it), and the core agrees to hand over for an
/// import only with no live terminals, in one step.
#[tokio::test(flavor = "multi_thread")]
async fn h9i_no_terminal_starts_while_an_import_replaces_the_session() {
    let s = Server::new();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let t = p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "busy"})).await;
    let e = p.call_raw("server.restart", json!({"for_import": true})).await;
    assert_eq!(e["error"]["data"]["kind"], "refused", "a core with a live terminal does not hand over for an import: {e}");
    assert_eq!(p.call("terminal.get", json!({"terminal": "busy"})).await["state"], "live");
    p.call("terminal.kill", json!({"terminal": t["address"]})).await;
    // An import from a shell holds the marker: no terminal starts meanwhile.
    std::fs::write(s.state_dir().join("importing.pid"), std::process::id().to_string()).unwrap();
    let e = p.call_raw("terminal.run", json!({"argv": ["true"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "unavailable", "{e}");
    std::fs::remove_file(s.state_dir().join("importing.pid")).unwrap();
    let r = p.call_raw("terminal.run", json!({"argv": ["true"]})).await;
    assert!(r.get("error").is_none(), "{r}");
}

/// The first start on an imported state never kills a program a holder here
/// runs that the imported registry does not list: it is left running.
#[tokio::test(flavor = "multi_thread")]
async fn h9j_a_program_the_imported_registry_does_not_list_is_left_running() {
    let mut s = Server::new();
    // The holder must not start a core of its own while this one is down.
    s.extra_env.push(("REGINA_HOLDER_GRACE_MS".into(), "60000".into()));
    let st = s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let t = p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "stray"})).await;
    let pid = eventually(10, "its pid", || {
        let st = status(&s);
        s.remember(&st);
        let v = s.cli_json(&["get", "stray"]);
        v["pid"].as_i64().or(v["terminal"]["pid"].as_i64())
    });
    assert_eq!(t["address"], "t1");
    drop(p);
    // The core goes away at once (its holder keeps the program), and the
    // session's state is replaced as `rgn migrate` leaves it.
    let core = st["pid"].as_i64().unwrap();
    assert!(std::process::Command::new("kill").args(["-9", &core.to_string()]).status().unwrap().success());
    eventually(10, "the core gone", || (!alive(core)).then_some(()));
    std::fs::copy(golden::fixtures().join("previous/terminals.json"), s.state_dir().join("terminals.json")).unwrap();
    std::fs::write(s.state_dir().join("adopt.json"), r#"{"holders":[]}"#).unwrap();
    std::fs::write(s.state_dir().join("imported.json"), r#"{"from":"/elsewhere","ms":1}"#).unwrap();
    s.start();
    eventually(10, "the start logged", || s.core_log().contains("left running").then_some(()));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(alive(pid), "the program was killed:\n{}", s.core_log());
    assert!(s.core_log().contains("does not list: left running"), "{}", s.core_log());
}

/// A program left running after the import keeps its id to itself: a new
/// terminal never gets that id (a holder answers a SPAWN of an id it holds
/// with the program it runs, so the new terminal would be that program).
#[tokio::test(flavor = "multi_thread")]
async fn h9l_a_new_terminal_never_takes_the_id_of_one_left_running() {
    let mut s = Server::new();
    s.extra_env.push(("REGINA_HOLDER_GRACE_MS".into(), "60000".into()));
    let st = s.start();
    let mut p = Plain::unix(&s.socket()).await;
    p.call("terminal.run", json!({"argv": ["true"], "name": "first"})).await;
    // t2: newer than the imported registry's next id (2), as a terminal a
    // previous core started and never saved would be.
    let t = p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "stray"})).await;
    assert_eq!(t["address"], "t2");
    let stray = eventually(10, "its pid", || {
        let v = s.cli_json(&["get", "stray"]);
        v["pid"].as_i64().or(v["terminal"]["pid"].as_i64())
    });
    drop(p);
    let core = st["pid"].as_i64().unwrap();
    assert!(std::process::Command::new("kill").args(["-9", &core.to_string()]).status().unwrap().success());
    eventually(10, "the core gone", || (!alive(core)).then_some(()));
    std::fs::copy(golden::fixtures().join("previous/terminals.json"), s.state_dir().join("terminals.json")).unwrap();
    std::fs::write(s.state_dir().join("adopt.json"), r#"{"holders":[]}"#).unwrap();
    std::fs::write(s.state_dir().join("imported.json"), r#"{"from":"/elsewhere","ms":1}"#).unwrap();
    let st = s.start();
    s.remember(&st);
    eventually(10, "the start logged", || s.core_log().contains("left running").then_some(()));
    let mut p = Plain::unix(&s.socket()).await;
    let n = p.call("terminal.run", json!({"argv": ["sleep", "601"], "name": "new"})).await;
    assert_ne!(n["address"], "t2", "the id of the program left running: {n}");
    let pid = eventually(10, "the new pid", || {
        let v = s.cli_json(&["get", "new"]);
        v["pid"].as_i64().or(v["terminal"]["pid"].as_i64())
    });
    assert_ne!(pid, stray, "the new terminal is the program left running:\n{}", s.core_log());
    assert!(alive(stray), "left running");
    let st = status(&s);
    s.remember(&st);
}

/// `rgn migrate --auto` replaces a session without --force only while
/// nothing can depend on its identity: once a direct listener made the
/// certificate paired devices pin, it needs --force.
#[tokio::test(flavor = "multi_thread")]
async fn h9k_a_fresh_core_with_an_identity_in_use_needs_force() {
    let s = Server::new();
    previous_world(&s);
    s.write_config(&format!("quic_listen = \"127.0.0.1:{}\"\nquic_auth_token = \"{TOKEN}\"\n", free_port()));
    set_mode(&s.config_path(), 0o600);
    let st = s.start();
    assert!(st["quic_cert_sha256"].is_string());
    let out = s.cli(&["migrate", "--auto"]);
    assert!(!out.status.success(), "replaced without --force");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("certificate"), "{err}");
    assert_eq!(status(&s)["core"]["id"], st["core"]["id"], "untouched");
    assert!(!s.state_dir().join("import-error.json").exists(), "a refusal before the import is not an import's failure");
    let out = s.cli_json(&["migrate", "--auto", "--force"]);
    s.remember(&out);
    let fixture = read_json(&golden::fixtures().join("previous/core.json"));
    assert_eq!(out["core"]["id"], fixture["id"]);
}

/// The app's host list (Exact's app storage for the Regina app, under HOME).
fn app_hosts(s: &Server) -> PathBuf {
    s.root.join("home/.local/share/exact/com.patcito.regina/data/hosts.json")
}

/// The app's host list as the laptop migration left it: "This computer" on
/// the previous core's socket (a folder named like the previous state's),
/// and a paired remote host.
fn write_app_hosts(s: &Server) -> String {
    let stale = s.root.join("run/prev-core").join(format!("{}.sock", s.session)).to_string_lossy().into_owned();
    let file = app_hosts(s);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let v = json!({
        "version": 1, "next_id": 3, "old_import_version": 2,
        "hosts": [
            {"id": "h1", "name": "This computer", "address": "", "port": 0, "local_socket": stale, "core_id": read_json(&golden::fixtures().join("previous/core.json"))["id"]},
            {"id": "h2", "name": "the remote host", "address": "100.64.0.3", "port": 7300, "quic_candidates": ["100.64.0.3:7300"], "tcp_address": "100.64.0.3:7301", "local_socket": "", "core_id": "fedcba9876543210fedcba9876543210"},
        ]
    });
    std::fs::write(&file, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    set_mode(&file, 0o600);
    stale
}

/// `rgn migrate` removes the app's stale "This computer" (the previous
/// core's old socket) and leaves the remote host exactly as it was; run again
/// after the import, it removes one an app wrote back in between.
#[tokio::test(flavor = "multi_thread")]
async fn h9m_the_apps_stale_local_host_is_removed() {
    let s = Server::new();
    previous_world(&s);
    let stale = write_app_hosts(&s);
    let before = read_json(&app_hosts(&s));
    let out = s.cli_json(&["migrate", "--auto"]);
    s.remember(&out);
    assert_eq!(out["migrated"]["stale_hosts_removed"], json!([format!("This computer ({stale})")]), "{out}");
    let after = read_json(&app_hosts(&s));
    assert_eq!(after["hosts"], json!([before["hosts"][1]]), "only the stale host goes: {after}");
    for k in ["version", "next_id", "old_import_version"] {
        assert_eq!(after[k], before[k]);
    }
    // The stale host is back (an app that was running wrote its list): a
    // second run still refuses to import again, and removes it.
    write_app_hosts(&s);
    let again = s.cli(&["migrate", "--auto"]);
    assert!(!again.status.success(), "already imported: {}", String::from_utf8_lossy(&again.stderr));
    assert!(String::from_utf8_lossy(&again.stderr).contains("removed the app's host for the previous core"), "{}", String::from_utf8_lossy(&again.stderr));
    // Piped, the error is still one JSON line, and says what was removed.
    let err: Value = serde_json::from_slice(again.stderr.trim_ascii()).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&again.stderr)));
    assert!(err["error"]["hint"].as_str().unwrap().contains(&stale), "{err}");
    assert_eq!(read_json(&app_hosts(&s))["hosts"], json!([before["hosts"][1]]));
}

/// A host list with no stale host is not rewritten, and one this user does
/// not own alone (writable by others) is not touched at all.
#[tokio::test(flavor = "multi_thread")]
async fn h9n_other_app_hosts_are_left_alone() {
    let s = Server::new();
    previous_world(&s);
    write_app_hosts(&s);
    set_mode(&app_hosts(&s), 0o666);
    let before = std::fs::read(app_hosts(&s)).unwrap();
    let out = s.cli_json(&["migrate", "--auto"]);
    s.remember(&out);
    assert_eq!(out["migrated"]["stale_hosts_removed"], json!([]), "{out}");
    assert!(out["migrated"]["left_out"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("hosts.json")), "{out}");
    assert_eq!(std::fs::read(app_hosts(&s)).unwrap(), before, "untouched");
}

/// The previous config's quic_listen (previous_world picks a free port).
fn previous_listen(s: &Server) -> String {
    let text = std::fs::read_to_string(s.root.join("config/prev-core/config.toml")).unwrap();
    let line = text.lines().find(|l| l.starts_with("quic_listen = ")).unwrap();
    line.trim_start_matches("quic_listen = \"").trim_end_matches('"').to_string()
}

fn write_previous_config(s: &Server, text: &str) {
    let f = s.root.join("config/prev-core/config.toml");
    std::fs::write(&f, text).unwrap();
    set_mode(&f, 0o600);
}

fn file_mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn no_token(what: &str, bytes: &[u8]) {
    assert!(!String::from_utf8_lossy(bytes).contains(TOKEN), "{what} shows the token: {}", String::from_utf8_lossy(bytes));
}

/// This computer already has a config.toml without a listener (the case
/// that left `rgn pair` with "no direct listener is bound"): the previous
/// config's quic_listen and quic_auth_token are added to it, its own lines
/// kept, mode 0600; the new core binds the listener and `rgn pair` works. The
/// token is never printed (`--check`, the report, errors, core.log).
#[tokio::test(flavor = "multi_thread")]
async fn h9o_the_direct_listener_is_carried_into_an_existing_config() {
    let s = Server::new();
    previous_world(&s);
    let listen = previous_listen(&s);
    let mine = "# this computer's own settings\nhistory_mb = 9\n\n[[resume_rules]]\nprogram = \"x\"\nallow = false\n";
    s.write_config(mine);
    set_mode(&s.config_path(), 0o644);
    let check = s.cli(&["migrate", "--auto", "--check"]);
    assert!(check.status.success());
    no_token("--check", &check.stdout);
    let c: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(c["listener"], json!({"quic_listen": "would be carried", "quic_auth_token": "would be carried (redacted)"}), "{c}");
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), mine, "--check writes nothing");
    let out = s.cli(&["migrate", "--auto"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    no_token("the report", &out.stdout);
    no_token("stderr", &out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    s.remember(&v);
    assert_eq!(v["migrated"]["config"], "kept");
    assert_eq!(v["migrated"]["listener"], json!({"quic_listen": "carried", "quic_auth_token": "carried (redacted)"}), "{v}");
    let text = std::fs::read_to_string(s.config_path()).unwrap();
    assert!(text.starts_with("# this computer's own settings\nhistory_mb = 9\n"), "{text}");
    assert!(text.contains("[[resume_rules]]\nprogram = \"x\"\nallow = false\n"), "{text}");
    assert!(text.contains(TOKEN) && text.contains(&listen), "{text}");
    assert_eq!(file_mode(&s.config_path()), 0o600, "it holds the token");
    // The new core bound the listener: rgn pair works.
    eventually(10, "the listener bound", || (status(&s)["quic_addr"] == listen.as_str()).then_some(()));
    let p = s.cli_json(&["pair", "--json"]);
    assert!(p["uri"].as_str().unwrap().contains(&format!("tok={TOKEN}")));
    no_token("core.log", s.core_log().as_bytes());
    // Run again: refused (already imported), nothing more added or printed.
    let again = s.cli(&["migrate", "--auto"]);
    assert!(!again.status.success());
    no_token("a second run", &again.stderr);
    assert!(!String::from_utf8_lossy(&again.stderr).contains("added from the previous config.toml"));
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), text, "idempotent");
}

/// A key this computer's config already has is kept (never overwritten); a
/// previous token the core would refuse (under 16 characters) is never
/// written, neither added nor copied.
#[tokio::test(flavor = "multi_thread")]
async fn h9p_existing_keys_are_kept_and_a_short_token_is_left_out() {
    let s = Server::new();
    previous_world(&s);
    let own = format!("quic_listen = \"127.0.0.1:{}\"\nquic_auth_token = \"this-computers-token-0123456789\"\n", free_port());
    s.write_config(&own);
    let v = s.cli_json(&["migrate", "--auto"]);
    s.remember(&v);
    assert_eq!(v["migrated"]["listener"], json!({"quic_listen": "kept existing", "quic_auth_token": "kept existing"}), "{v}");
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), own, "untouched");
    drop(s);

    for existing in [true, false] {
        let s = Server::new();
        previous_world(&s);
        let listen = previous_listen(&s);
        write_previous_config(&s, &format!("shell = [\"/bin/sh\"]\nquic_listen = \"{listen}\"\nquic_auth_token = \"short-token-1\"\n"));
        if existing {
            s.write_config("history_mb = 9\n");
        }
        let v = s.cli_json(&["migrate", "--auto"]);
        s.remember(&v);
        assert_eq!(v["migrated"]["config"], if existing { "kept" } else { "copied" });
        assert_eq!(v["migrated"]["listener"]["quic_listen"], "carried", "{v}");
        assert!(v["migrated"]["listener"]["quic_auth_token"].as_str().unwrap().starts_with("left out: shorter than 16"), "{v}");
        let text = std::fs::read_to_string(s.config_path()).unwrap();
        assert!(!text.contains("short-token-1"), "existing={existing}: {text}");
        assert!(text.contains(&listen));
        assert!(v["quic_addr"].is_null(), "no token, no listener: {v}");
    }
}

/// A config.toml another tool manages is not written: the report says where
/// it is and the lines to add (no token). Once it can be written, running
/// `rgn migrate` again adds the keys (a machine imported before this fix is
/// repaired the same way); a third run changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn h9q_a_managed_config_is_left_alone_and_a_rerun_carries_the_keys() {
    let s = Server::new();
    previous_world(&s);
    let listen = previous_listen(&s);
    let managed = "# managed by agent-infra\nhistory_mb = 9\n";
    s.write_config(managed);
    let out = s.cli(&["migrate", "--auto"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    no_token("the report", &out.stdout);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    s.remember(&v);
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), managed, "untouched");
    assert_eq!(v["migrated"]["listener"]["quic_auth_token"], "not carried (see left_out)", "{v}");
    let said = v["migrated"]["left_out"].to_string();
    for w in [s.config_path().to_str().unwrap(), "managed", "agent-infra", &format!("quic_listen = \\\"{listen}\\\"")] {
        assert!(said.contains(w), "{w}: {said}");
    }
    // The owner frees the file; a second run (already imported) adds the keys.
    s.write_config("history_mb = 9\n");
    let again = s.cli(&["migrate", "--auto"]);
    assert!(!again.status.success(), "already imported");
    no_token("a rerun", &again.stderr);
    let e: Value = serde_json::from_slice(again.stderr.trim_ascii()).unwrap();
    let hint = e["error"]["hint"].as_str().unwrap();
    assert!(hint.contains("added from the previous config.toml") && hint.contains("quic_auth_token (redacted)") && hint.contains("rgn server restart"), "{hint}");
    assert!(std::fs::read_to_string(s.config_path()).unwrap().contains(TOKEN));
    assert_eq!(file_mode(&s.config_path()), 0o600);
    let st = s.cli_json(&["server", "restart"]);
    s.remember(&st);
    assert_eq!(st["quic_addr"], listen.as_str(), "{st}");
    assert!(s.cli_json(&["pair", "--json"])["uri"].as_str().unwrap().contains(TOKEN));
    let text = std::fs::read_to_string(s.config_path()).unwrap();
    let third = s.cli(&["migrate", "--auto"]);
    assert!(!String::from_utf8_lossy(&third.stderr).contains("added from the previous config.toml"));
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), text);
}

/// The app's button (`server.import_previous`, which runs `rgn migrate` with
/// its output into core.log) carries the listener the same way, and core.log
/// never shows the token.
#[tokio::test(flavor = "multi_thread")]
async fn h9r_the_apps_import_carries_the_listener_too() {
    let s = Server::new();
    previous_world(&s);
    let listen = previous_listen(&s);
    s.write_config("history_mb = 9\n");
    s.start();
    eventually(10, "previous_state", || status(&s).get("previous_state").cloned());
    let mut p = Plain::unix(&s.socket()).await;
    assert_eq!(p.call("server.import_previous", json!({})).await["importing"], true);
    drop(p);
    let st = eventually(30, "a core on the imported state with the listener", || {
        let out = s.cli(&["server", "status"]);
        serde_json::from_slice::<Value>(&out.stdout).ok().filter(|v| v["quic_addr"] == listen.as_str())
    });
    s.remember(&st);
    assert!(s.core_log().contains("\"migrated\""), "the report went to core.log");
    no_token("core.log", s.core_log().as_bytes());
    assert!(std::fs::read_to_string(s.config_path()).unwrap().contains(TOKEN));
}
