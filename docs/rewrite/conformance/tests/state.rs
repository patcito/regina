//! COMPAT.md section S: on-disk state, identity, restart handover, kept
//! terminals, and starting on state written by the legacy server.

use regina_conformance::server::{Server, alive, eventually};
use regina_conformance::{Plain, golden};
use serde_json::{Value, json};
use std::time::Duration;

fn read_json(p: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn s1_identity_is_permanent() {
    let s = Server::new();
    let st = s.start();
    let core = read_json(&s.state_dir().join("core.json"));
    assert_eq!(core["id"], st["core"]["id"]);
    let id = core["id"].as_str().unwrap();
    assert_eq!(id.len(), 32, "32 lowercase hex");
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    s.stop();
    let st2 = s.start();
    assert_eq!(st2["core"]["id"], st["core"]["id"], "the id survives a restart");
    for f in ["core.json", "terminals.json"] {
        let m = std::fs::metadata(s.state_dir().join(f)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(m.permissions().mode() & 0o077, 0, "{f} is private");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn s2_a_cloned_disk_is_a_new_machine() {
    if std::fs::read_to_string("/etc/machine-id").map(|s| s.trim().is_empty()).unwrap_or(true) {
        eprintln!("skipped: no /etc/machine-id here");
        return;
    }
    let s = Server::new();
    s.start();
    s.cli_json(&["run", "--bg", "--", "sleep", "600"]);
    s.stop();
    let p = s.state_dir().join("core.json");
    let mut core = read_json(&p);
    let old = core["id"].clone();
    core["machine_id"] = json!("another-machine-entirely");
    std::fs::write(&p, core.to_string()).unwrap();
    let st = s.start();
    assert_ne!(st["core"]["id"], old, "a disk from another machine gets a new identity");
    let ls = s.cli_json(&["ls", "--all"]);
    assert_eq!(ls["terminals"], json!([]), "and none of its terminals");
    assert!(s.core_log().contains("this disk came from another machine"));
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_restart_keeps_programs_running() {
    let s = Server::new();
    let st = s.start();
    let row = s.cli_json(&["run", "--bg", "--name", "keepme", "--", "sh"]);
    let addr = row["address"].as_str().unwrap().to_string();
    s.cli_json(&["send", "keepme", "echo before-$((1+1))"]);
    eventually(15, "before-2", || String::from_utf8_lossy(&s.cli(&["read", "keepme"]).stdout).contains("before-2").then_some(()));
    let mut p = Plain::unix(&s.socket()).await;
    let pid = p.call("terminal.get", json!({"terminal": addr})).await["pid"].clone();
    drop(p);
    let out = s.cli(&["server", "restart"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let st2: Value = serde_json::from_slice(&out.stdout).unwrap();
    s.remember(&st2);
    assert_ne!(st2["pid"], st["pid"], "a new core process");
    assert_eq!(st2["core"]["id"], st["core"]["id"]);
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": addr})).await;
    golden::check("state.terminal_after_restart", &g);
    assert_eq!(g["state"], "live");
    assert_eq!(g["pid"], pid, "the same program, never restarted");
    assert_eq!(g["screen"], "exact", "a planned restart keeps the exact screen");
    let rd = p.call("terminal.read", json!({"terminal": addr})).await;
    assert!(rd["text"].as_str().unwrap().contains("before-2"), "screen kept: {rd}");
    s.cli_json(&["send", "keepme", "echo after-$((2+2))"]);
    eventually(15, "after-4", || String::from_utf8_lossy(&s.cli(&["read", "keepme"]).stdout).contains("after-4").then_some(()));
}

#[tokio::test(flavor = "multi_thread")]
async fn s4_sigterm_is_a_handover_not_a_stop() {
    let s = Server::new();
    let st = s.start();
    s.cli_json(&["run", "--bg", "--name", "survivor", "--", "sleep", "600"]);
    s.refresh_pids();
    let mut p = Plain::unix(&s.socket()).await;
    let pid = p.call("terminal.get", json!({"terminal": "survivor"})).await["pid"].clone();
    drop(p);
    let core = st["pid"].as_i64().unwrap() as i32;
    unsafe { libc::kill(core, libc::SIGTERM) };
    eventually(10, "core exit", || (!alive(core)).then_some(()));
    let ls = s.cli_json(&["ls"]); // autostarts the next core
    s.refresh_pids();
    let t = ls["terminals"].as_array().unwrap().iter().find(|t| t["name"] == "survivor").cloned();
    assert!(t.is_some(), "the terminal is still there: {ls}");
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": "survivor"})).await;
    assert_eq!(g["pid"], pid);
    assert_eq!(g["state"], "live");
}

#[tokio::test(flavor = "multi_thread")]
async fn s5_stop_ends_programs_but_parks_kept_terminals() {
    let s = Server::new();
    s.start();
    s.cli_json(&["run", "--bg", "--name", "plain", "--", "sleep", "600"]);
    s.cli_json(&["run", "--bg", "--keep", "--name", "kept", "--", "sleep", "600"]);
    let mut p = Plain::unix(&s.socket()).await;
    let kept_pid = p.call("terminal.get", json!({"terminal": "kept"})).await["pid"].clone();
    drop(p);
    s.stop();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let all = p.call("terminal.list", json!({"all": true})).await;
    let find = |n: &str| all["terminals"].as_array().unwrap().iter().find(|t| t["name"] == n).cloned().unwrap();
    let plain = find("plain");
    assert_eq!(plain["state"], "finished");
    assert_eq!(plain["reason"], "server_stop");
    let mut kept = find("kept");
    for _ in 0..100 {
        if kept["pid"].is_number() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        kept = p.call("terminal.get", json!({"terminal": "kept"})).await;
    }
    assert_eq!(kept["state"], "live", "a kept terminal stays live: {kept}");
    assert_eq!(kept["keep"], true);
    assert!(kept["pid"].is_number() && kept["pid"] != kept_pid, "it got a fresh shell: {kept}");
}

#[tokio::test(flavor = "multi_thread")]
async fn s6_a_broken_docs_file_is_set_aside() {
    let s = Server::new();
    s.start();
    s.stop();
    std::fs::write(s.state_dir().join("docs.json"), "{not json").unwrap();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    assert_eq!(p.call("doc.get", json!({"name": "x"})).await, json!({"value": null, "version": 0}));
    assert_eq!(std::fs::read_to_string(s.state_dir().join("docs.json.bad")).unwrap(), "{not json");
}

/// A state directory written by the legacy server (fixtures/state): a new
/// server must start on it and keep its identity, documents, machines and
/// finished terminals. `core.json` carries no machine id there, as files from
/// before machine ids do: it adopts this machine's.
#[tokio::test(flavor = "multi_thread")]
async fn s7_starts_on_legacy_state() {
    let fixture = golden::fixtures().join("state");
    if golden::capturing() {
        capture_state(&fixture).await;
        return;
    }
    let s = legacy_world(&fixture);
    let core = read_json(&fixture.join("core.json"));
    let st = s.start();
    assert_eq!(st["core"]["id"], core["id"], "identity kept");
    let mut p = Plain::unix(&s.socket()).await;
    assert_eq!(p.call("doc.get", json!({"name": "app-layout"})).await, json!({"value": {"spaces": []}, "version": 3}));
    let all = p.call("terminal.list", json!({"all": true})).await;
    let t = all["terminals"].as_array().unwrap().iter().find(|t| t["name"] == "old").cloned().expect("finished record kept");
    assert_eq!(t["state"], "finished");
    assert_eq!(t["exit_code"], 7);
    let m = p.call("machine.list", json!({})).await;
    assert!(m["machines"].as_array().unwrap().iter().any(|m| m["name"] == "box"), "{m}");
    let next = p.call("terminal.run", json!({"argv": ["sleep", "600"]})).await;
    let reg = read_json(&fixture.join("terminals.json"));
    let want = format!("t{}", reg["next_id"].as_u64().unwrap()); // next_id is the next id to hand out
    assert_eq!(next["address"], want.as_str(), "ids continue after the saved counter");
}

/// A scratch world whose state dir holds the legacy fixture (`*.snap` go in `screens/`).
fn legacy_world(fixture: &std::path::Path) -> Server {
    let s = Server::new();
    std::fs::create_dir_all(s.state_dir().join("screens")).unwrap();
    for e in std::fs::read_dir(fixture).unwrap().flatten() {
        let name = e.file_name();
        let to = if name.to_string_lossy().ends_with(".snap") { s.state_dir().join("screens").join(&name) } else { s.state_dir().join(&name) };
        std::fs::copy(e.path(), to).unwrap();
    }
    s
}

/// The finished terminal's last screen, saved by the legacy server as a
/// libghostty-vt snapshot (`screens/t1.snap`). See COMPAT.md S5 and open
/// question Q1: passing this needs the snapshot format.
#[tokio::test(flavor = "multi_thread")]
async fn s8_reads_a_legacy_saved_screen() {
    if golden::capturing() {
        return;
    }
    let s = legacy_world(&golden::fixtures().join("state"));
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let rd = p.call("terminal.read", json!({"terminal": "old"})).await;
    assert!(rd["text"].as_str().unwrap_or_default().contains("legacy-out"), "its last screen: {rd}");
}

async fn capture_state(dir: &std::path::Path) {
    let s = Server::new();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    for v in 0..3 {
        p.call("doc.set", json!({"name": "app-layout", "value": {"spaces": []}, "version": v})).await;
    }
    p.call("terminal.run", json!({"argv": ["sh", "-c", "echo legacy-out; exit 7"], "name": "old", "cwd": "/"})).await;
    p.call("terminal.wait", json!({"terminal": "old", "timeout": 10})).await;
    drop(p);
    s.stop();
    // A machine entry as `machine add` writes it (no line needed to load it).
    std::fs::write(
        s.state_dir().join("machines.json"),
        serde_json::to_string_pretty(&json!([{
            "name": "box", "target": "user@box.example", "id": "0123456789abcdef0123456789abcdef",
            "host": "box", "version": "0.1.39", "session": null, "via": false, "temporary": false
        }]))
        .unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    for f in ["core.json", "terminals.json", "docs.json", "machines.json"] {
        std::fs::copy(s.state_dir().join(f), dir.join(f)).unwrap();
    }
    let mut core = read_json(&dir.join("core.json"));
    core.as_object_mut().unwrap().remove("machine_id");
    core["name"] = json!("legacy-host");
    std::fs::write(dir.join("core.json"), serde_json::to_string_pretty(&core).unwrap()).unwrap();
    // The finished terminal's last screen.
    let reg = read_json(&dir.join("terminals.json"));
    for t in reg["terminals"].as_object().unwrap().values() {
        let a = t["address"].as_str().unwrap();
        let snap = s.state_dir().join("screens").join(format!("{a}.snap"));
        if snap.exists() {
            std::fs::copy(&snap, dir.join(format!("{a}.snap"))).unwrap();
        }
    }
}

/// What the agent-resume hook does, as shell the terminal's own shell
/// sources (so `$$` is the terminal's root, alive while the core checks it):
/// an OSC 7577 record naming `sh -c 'echo resumed-<tag> >> <log>'` in the
/// folder `$F` (tag `$T`), authenticated with the terminal's token.
const REPORT_SH: &str = r#"b64() { printf '%s' "$1" | base64 | tr -d '\n'; }
rcmd="echo resumed-$T >> $PWD/resumed.log"
body="pid=$$:time=$(date +%s):argv=$(b64 sh),$(b64 -c),$(b64 "$rcmd"):cwd=$(b64 "$F")"
mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | sha256sum | cut -c1-64)
printf '\033]7577;%s:mac=%s\033\\' "$body" "$mac"
echo reported-$T
"#;

fn saved_resume(s: &Server, name: &str) -> Value {
    let reg = read_json(&s.state_dir().join("terminals.json"));
    reg["terminals"].as_object().unwrap().values().find(|t| t["name"] == name).map(|t| t["resume"].clone()).unwrap_or(Value::Null)
}

fn report(s: &Server, name: &str, folder: &str, tag: &str) {
    s.cli_json(&["send", name, &format!("F={folder} T={tag}; . ./report.sh")]);
    eventually(15, "the record on disk", || {
        let argv = saved_resume(s, name)["argv"].clone();
        argv.to_string().contains(&format!("resumed-{tag}")).then_some(())
    });
}

/// Everything a reboot ends: the core, its holders and their programs, all
/// at once and without a word (SIGKILL), only processes this test started.
fn power_cut(s: &Server, pids: &[i64]) {
    for &p in pids {
        unsafe { libc::kill(p as i32, libc::SIGKILL) };
    }
    for &p in pids {
        eventually(10, "a killed process to go", || (!alive(p as i32)).then_some(()));
    }
    let _ = std::fs::remove_file(s.socket());
}

async fn status_pids(s: &Server, name: &str) -> Vec<i64> {
    let st = s.cli_json(&["server", "status"]);
    let mut pids: Vec<i64> = st["holders"].as_array().into_iter().flatten().filter_map(|h| h["pid"].as_i64()).collect();
    pids.extend(st["pid"].as_i64());
    let mut p = Plain::unix(&s.socket()).await;
    pids.extend(p.call("terminal.get", json!({"terminal": name})).await["pid"].as_i64());
    pids
}

/// T5/T8 across a core restart and a reboot: the OSC 7577 record and the
/// token live in `terminals.json`, so a program still running after a planned
/// restart can report again, and after a reboot the kept terminal starts the
/// recorded command, not a plain shell.
#[tokio::test(flavor = "multi_thread")]
async fn s9_a_resume_record_survives_a_restart_and_a_reboot() {
    let s = Server::new();
    s.start();
    std::fs::write(s.work().join("report.sh"), REPORT_SH).unwrap();
    let work = s.work().to_string_lossy().into_owned();
    s.cli_json(&["run", "--bg", "--keep", "--name", "agent", "--", "sh"]);
    report(&s, "agent", &work, "one");
    let token = saved_resume(&s, "agent")["token"].clone();
    assert!(token.as_str().is_some_and(|t| t.len() == 32), "the token is kept with the record");
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    assert!(g.get("resume").is_none() && !g.to_string().contains(token.as_str().unwrap()), "never in a reply: {g}");
    drop(p);

    // A planned restart: the program keeps running, with the same token.
    let out = s.cli(&["server", "restart"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    s.remember(&serde_json::from_slice(&out.stdout).unwrap());
    assert_eq!(saved_resume(&s, "agent")["argv"][2], format!("echo resumed-one >> {work}/resumed.log"), "kept across the restart");
    report(&s, "agent", &work, "two");
    assert_eq!(saved_resume(&s, "agent")["token"], token, "the running program's token still counts");

    // A reboot: nothing survives but the disk.
    let pids = status_pids(&s, "agent").await;
    power_cut(&s, &pids);
    s.start();
    let log = s.work().join("resumed.log");
    let text = eventually(20, "the recorded command to run", || std::fs::read_to_string(&log).ok().filter(|t| t.contains("resumed-")));
    assert_eq!(text.trim(), "resumed-two", "the latest record ran, once");
    let mut p = Plain::unix(&s.socket()).await;
    let g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    assert_eq!(g["state"], "live");
    assert_eq!(g["keep"], true);
    assert!(g["pid"].is_number(), "{g}");
    eventually(10, "the used record to go", || saved_resume(&s, "agent")["argv"].is_null().then_some(()));
    let fresh = saved_resume(&s, "agent")["token"].clone();
    assert!(fresh.is_string() && fresh != token, "the new program has its own token");
}

/// A recorded folder that is gone after the reboot: a shell there instead,
/// never a start that fails forever.
#[tokio::test(flavor = "multi_thread")]
async fn s10_a_resume_into_a_folder_gone_since_is_a_shell() {
    let s = Server::new();
    s.start();
    std::fs::write(s.work().join("report.sh"), REPORT_SH).unwrap();
    let gone = s.work().join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    s.cli_json(&["run", "--bg", "--keep", "--name", "agent", "--", "sh"]);
    report(&s, "agent", &gone.to_string_lossy(), "gone");
    let pids = status_pids(&s, "agent").await;
    power_cut(&s, &pids);
    std::fs::remove_dir(&gone).unwrap();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let mut g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    for _ in 0..200 {
        if g["pid"].is_number() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    }
    assert!(g["pid"].is_number(), "a new shell: {g}");
    assert_eq!(g["state"], "live");
    s.cli_json(&["send", "agent", "echo shell-$((20+1))"]);
    eventually(15, "the shell to answer", || String::from_utf8_lossy(&s.cli(&["read", "agent"]).stdout).contains("shell-21").then_some(()));
    assert!(!s.work().join("resumed.log").exists(), "the recorded command did not run");
}

/// An agent that exited while its terminal went on leaves nothing to resume:
/// its record is forgotten (after a short grace) and a later reboot gives
/// the terminal a shell, not the agent again.
#[tokio::test(flavor = "multi_thread")]
async fn s11_an_agent_that_exited_is_not_resumed() {
    let s = Server::new();
    s.start();
    std::fs::write(s.work().join("report.sh"), REPORT_SH).unwrap();
    let work = s.work().to_string_lossy().into_owned();
    s.cli_json(&["run", "--bg", "--keep", "--name", "agent", "--", "sh"]);
    // The reporter is a child that lives two seconds, as an agent would.
    s.cli_json(&["send", "agent", &format!("sh -c 'F={work} T=quit; . ./report.sh; sleep 2'")]);
    eventually(15, "the record on disk", || saved_resume(&s, "agent")["argv"].to_string().contains("resumed-quit").then_some(()));
    let mut n = 0;
    eventually(30, "the record of the exited agent to go", || {
        n += 1;
        if n % 10 == 0 {
            s.cli_json(&["send", "agent", "echo still-here"]);
        }
        saved_resume(&s, "agent")["argv"].is_null().then_some(())
    });
    let pids = status_pids(&s, "agent").await;
    power_cut(&s, &pids);
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let mut g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    for _ in 0..200 {
        if g["pid"].is_number() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        g = p.call("terminal.get", json!({"terminal": "agent"})).await;
    }
    assert!(g["pid"].is_number(), "a new shell: {g}");
    s.cli_json(&["send", "agent", "echo shell-$((30+1))"]);
    eventually(15, "the shell to answer", || String::from_utf8_lossy(&s.cli(&["read", "agent"]).stdout).contains("shell-31").then_some(()));
    assert!(!s.work().join("resumed.log").exists(), "the exited agent did not come back");
}
