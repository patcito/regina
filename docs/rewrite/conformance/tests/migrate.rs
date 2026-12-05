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
