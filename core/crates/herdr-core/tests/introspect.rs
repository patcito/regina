#![cfg(unix)]
//! A terminal's own API from outside: its methods and events, its processes,
//! and any method sent by name.
mod common;

use common::*;
use serde_json::json;

#[test]
fn a_terminal_describes_its_methods_and_events_and_shows_its_processes() {
    let s = Session::new();
    // A shell whose foreground is a child of its own, like nvim in a shell.
    let t = run(&s, &["sh", "-c", "sleep 60 & printf ready; wait"]);
    wait_until("ready", || text(&s, &t).contains("ready"));

    let api = s.json(&["get", &t, "--methods"]);
    assert_eq!((api["terminal"].as_str(), api["kind"].as_str()), (Some(t.as_str()), Some("terminal")));
    let names: Vec<&str> = api["methods"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
    for m in ["terminal.process", "terminal.send", "terminal.keys", "terminal.read", "terminal.kill"] {
        assert!(names.contains(&m), "{m} in {names:?}");
    }
    let events: Vec<&str> = api["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(events.contains(&"finished") && events.contains(&"size"), "{events:?}");

    let pid = get(&s, &t)["pid"].as_i64().unwrap();
    let wait_tree = || {
        let p = s.json(&["get", &t, "--process"]);
        let has_sleep = p["tree"].as_array().unwrap().iter().any(|n| n["name"] == "sleep");
        has_sleep.then_some(p)
    };
    let mut process = None;
    wait_until("the tree shows sleep", || {
        process = wait_tree();
        process.is_some()
    });
    let process = process.unwrap();
    assert_eq!(process["child"]["pid"], pid, "the child is what it started: {process}");
    assert_eq!(process["child"]["name"], "sh");
    assert_eq!(process["tree"][0]["pid"], pid, "parents first");
    let sleep = process["tree"].as_array().unwrap().iter().find(|n| n["name"] == "sleep").unwrap();
    assert_eq!(sleep["ppid"], pid);
    assert!(process["exit"].is_null());

    // Any method by name, one call per command.
    let called = s.json(&["call", "terminal.process", &json!({"terminal": t}).to_string()]);
    assert_eq!(called["child"]["pid"], pid);
    let status = s.json(&["call", "server.status"]);
    assert!(status["pid"].as_u64().is_some(), "{status}");
    let (code, err) = s.err(&["call", "no.such"]);
    assert_ne!(code, 0);
    assert_eq!(err["error"]["kind"], "unknown_method");
    let (_, err) = s.err(&["call", "terminal.get", "{not json"]);
    assert_eq!(err["error"]["kind"], "usage");

    s.json(&["kill", &t]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let ended = s.json(&["get", &t, "--process"]);
    assert!(ended["child"].is_null() && ended["tree"] == json!([]), "{ended}");
    assert_eq!(ended["exit"]["reason"], "killed");
}
