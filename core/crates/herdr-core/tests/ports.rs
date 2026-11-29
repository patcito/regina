#![cfg(unix)] // Windows: unsupported, see platform/ports.rs

mod common;

use common::*;
use serde_json::{Value, json};

/// argv for a terminal that listens on a free TCP port until `<dir>/close`
/// exists, writing the port to `<dir>/port`: this test binary, running
/// `listen_helper` (no python or nc needed).
fn listener(dir: &std::path::Path) -> Vec<String> {
    let me = std::env::current_exe().unwrap().display().to_string();
    let dir = format!("HC_TEST_LISTEN_DIR={}", dir.display());
    ["env", &dir, &me, "listen_helper", "--exact", "--ignored", "--nocapture"].map(String::from).to_vec()
}

#[test]
#[ignore = "started inside a terminal by the tests below"]
fn listen_helper() {
    let dir = std::path::PathBuf::from(std::env::var("HC_TEST_LISTEN_DIR").unwrap());
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(dir.join("port.tmp"), socket.local_addr().unwrap().port().to_string()).unwrap();
    std::fs::rename(dir.join("port.tmp"), dir.join("port")).unwrap();
    wait_until_for("close", std::time::Duration::from_secs(60), || dir.join("close").exists());
    drop(socket);
    if !dir.join("exit").exists() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn port_in(dir: &std::path::Path) -> u64 {
    wait_until("the listener's port", || dir.join("port").exists());
    std::fs::read_to_string(dir.join("port")).unwrap().parse().unwrap()
}

fn has(list: &Value, port: u64) -> bool {
    list.as_array().is_some_and(|l| l.iter().any(|p| p["port"] == port && p["proto"] == "tcp"))
}

#[test]
fn ports_lists_what_a_terminals_programs_listen_on_and_events_each_change() {
    let mut s = Session::new();
    s.env.push(("HC_PORTS_MS".into(), "50".into()));
    s.json(&["server", "status"]);
    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({}));
    let argv = listener(&s.root);
    let t = run(&s, &argv.iter().map(String::as_str).collect::<Vec<_>>());
    let port = port_in(&s.root);
    let pid = get(&s, &t)["pid"].clone();

    let listed = s.json(&["ports", &t]);
    let found = listed["ports"].as_array().unwrap().iter().find(|p| p["port"] == port).cloned();
    let found = found.unwrap_or_else(|| panic!("{listed}"));
    assert_eq!((found["address"].as_str(), &found["pid"]), (Some("127.0.0.1"), &pid), "{found}");
    assert!(!found["process"].as_str().unwrap().is_empty(), "{found}");

    let opened = next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["added"], port));
    assert_eq!(opened["params"]["terminal"], t.as_str());
    assert_eq!(opened["params"]["data"]["added"][0]["pid"], pid, "the process that opened it");
    assert!(has(&opened["params"]["data"]["ports"], port), "and the whole set now");

    touch(&s, "close");
    let closed =
        next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["removed"], port));
    assert_eq!(closed["params"]["data"]["removed"][0]["pid"], pid);
    assert!(!has(&s.json(&["ports", &t])["ports"], port));
}

#[test]
fn ports_of_a_terminal_on_another_machine_come_through_its_line() {
    let mut rohan = Session::new();
    rohan.env.push(("HC_PORTS_MS".into(), "50".into()));
    rohan.json(&["server", "status"]); // started with the env above
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({}));
    let argv = listener(&rohan.root);
    let t = run(&rohan, &argv.iter().map(String::as_str).collect::<Vec<_>>());
    let port = port_in(&rohan.root);
    let remote = format!("rohan/{t}");
    wait_until("rohan's terminal mirrored", || s.json(&["ls"])["terminals"].to_string().contains(&remote));
    assert!(has(&s.json(&["ports", &remote])["ports"], port));
    let event = next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["added"], port));
    assert_eq!(event["params"]["terminal"], remote.as_str());
}

#[test]
fn ports_of_a_finished_terminal_is_an_error() {
    let s = Session::new();
    let t = run(&s, &["true"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let (_, err) = s.err(&["ports", &t]);
    assert_eq!(err["error"]["kind"], "finished", "{err}");
}

#[test]
fn a_terminal_that_ends_reports_its_ports_as_removed() {
    let mut s = Session::new();
    s.env.push(("HC_PORTS_MS".into(), "300".into()));
    s.json(&["server", "status"]);
    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({}));
    let argv = listener(&s.root);
    let t = run(&s, &argv.iter().map(String::as_str).collect::<Vec<_>>());
    let port = port_in(&s.root);
    next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["added"], port));
    s.json(&["kill", &t]); // well inside one look: the terminal is gone by the next
    let gone = next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["removed"], port));
    assert_eq!(gone["params"]["terminal"], t.as_str());
}

#[test]
fn a_terminal_removed_on_exit_reports_its_last_listeners() {
    let mut s = Session::new();
    s.env.push(("HC_PORTS_MS".into(), "1000".into()));
    s.json(&["server", "status"]);
    let mut conn = s.connect();
    conn.call(1, "events.subscribe", json!({}));
    let argv = listener(&s.root);
    let args: Vec<_> = std::iter::once("--rm").chain(argv.iter().map(String::as_str)).collect();
    let terminal = run(&s, &args);
    let port = port_in(&s.root);
    next_event(&mut conn, |m| m["params"]["type"] == "ports" && has(&m["params"]["data"]["added"], port));

    touch(&s, "exit");
    touch(&s, "close");
    let before_removal = next_event(&mut conn, |m| {
        let p = &m["params"];
        p["terminal"] == terminal.as_str()
            && (p["type"] == "removed" || (p["type"] == "ports" && has(&p["data"]["removed"], port)))
    });
    assert_eq!(before_removal["params"]["type"], "ports", "{before_removal}");
    next_event(&mut conn, |m| m["params"]["type"] == "removed" && m["params"]["terminal"] == terminal.as_str());
}
