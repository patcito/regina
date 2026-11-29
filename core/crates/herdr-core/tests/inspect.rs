#![cfg(unix)]
//! Inspecting a terminal from outside: who views it, and what it can do.
mod common;

use common::framed::{Framed, Viewer};
use common::*;
use serde_json::{Value, json};

fn viewers(s: &Session, t: &str) -> Vec<Value> {
    get(s, t)["viewers"].as_array().cloned().unwrap()
}

#[test]
fn get_and_clients_show_who_is_attached_and_events_say_when_they_come_and_go() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "printf ready; exec sleep 60"]);
    let mut events = s.connect();
    assert!(events.call(1, "hello", json!({"client": "cli"}))["result"].is_object());
    let snapshot = events.call(2, "events.subscribe", json!({"terminal": t}));
    assert!(snapshot["result"]["terminals"].is_array(), "{snapshot}");
    assert!(viewers(&s, &t).is_empty(), "nobody looks yet");

    let mut app =
        Viewer::attach_on(Framed::open_with(&s, json!({"framed": true, "client": "app"})), &t, 100, 30, json!({}));
    app.shows("ready");
    let mut observer = Viewer::attach(&s, &t, 80, 24, json!({"observe": true}));
    observer.shows("ready");

    let attached = next_event(&mut events, |m| m["params"]["type"] == "attached");
    assert_eq!(attached["params"]["terminal"], t.as_str());
    assert_eq!(attached["params"]["data"]["viewer"]["kind"], "app");
    let second = next_event(&mut events, |m| m["params"]["type"] == "attached");
    assert_eq!(second["params"]["data"]["viewer"]["mode"], "observe");

    let vs = viewers(&s, &t);
    assert_eq!(vs.len(), 2, "{vs:?}");
    let (a, o) = (&vs[0], &vs[1]);
    assert_eq!(
        (a["kind"].as_str(), a["mode"].as_str(), a["input"].as_bool()),
        (Some("app"), Some("attach"), Some(true))
    );
    assert_eq!(a["size"], json!([100, 30]));
    assert_eq!(a["owns_size"], true, "the only typing viewer sets the size");
    assert_eq!(
        (o["mode"].as_str(), o["input"].as_bool(), o["owns_size"].as_bool()),
        (Some("observe"), Some(false), Some(false))
    );
    assert!(o["kind"].is_null(), "it said nothing");
    assert!(a["since_ms"].as_u64().unwrap() > 0 && a["relay"].is_null());

    let clients = s.json(&["clients"])["clients"].as_array().cloned().unwrap();
    let kinds: Vec<Value> = clients.iter().map(|c| c["kind"].clone()).collect();
    assert_eq!(kinds, [json!("cli"), json!("app"), Value::Null], "oldest first: {clients:?}");
    assert_eq!(clients[0]["subscriptions"], 1, "the event follower");
    assert_eq!(clients[1]["viewers"][0]["terminal"], t.as_str());
    assert_eq!(clients[1]["id"], a["client"], "viewers name their client");
    assert!(clients.iter().all(|c| c["transport"] == "local" && c["machine"].is_null()));

    drop(observer);
    let detached = next_event(&mut events, |m| m["params"]["type"] == "detached");
    assert_eq!(detached["params"]["data"]["viewer"]["mode"], "observe");
    wait_until("the observer is gone", || viewers(&s, &t).len() == 1);
    assert_eq!(s.json(&["clients"])["clients"].as_array().unwrap().len(), 2, "its client went with it");

    s.json(&["kill", &t]);
    let finished = next_event(&mut events, |m| m["params"]["type"] == "finished");
    assert_eq!(finished["params"]["data"]["reason"], "killed");
    // The end closes the app's stream too, and says so after `finished`.
    let gone = next_event(&mut events, |m| m["params"]["type"] == "detached");
    assert_eq!(gone["params"]["data"]["viewer"]["kind"], "app");
    assert!(gone["params"]["seq"].as_u64() > finished["params"]["seq"].as_u64());
    assert!(viewers(&s, &t).is_empty(), "a finished terminal has no viewers");
    drop(app);
}

#[test]
fn clients_here_list_their_viewers_of_terminals_on_other_machines() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let there = run(&rohan, &["sh", "-c", "printf ready; exec sleep 60"]);
    let address = format!("rohan/{there}");
    let mut app =
        Viewer::attach_on(Framed::open_with(&s, json!({"framed": true, "client": "app"})), &address, 90, 20, json!({}));
    app.shows("ready");

    let clients = s.json(&["clients"])["clients"].as_array().cloned().unwrap();
    let mine = clients.iter().find(|c| c["kind"] == "app").expect("the app is a client here");
    let v = &mine["viewers"][0];
    assert_eq!(v["terminal"], address.as_str(), "{mine}");
    assert_eq!((v["mode"].as_str(), v["size"].clone()), (Some("attach"), json!([90, 20])));
    assert!(v["owns_size"].is_null(), "rohan decides that");
    assert_eq!(v["client"], mine["id"]);
    // Over there the stream is this core's, relayed.
    let far = get(&rohan, &there)["viewers"].as_array().cloned().unwrap();
    assert_eq!((far.len(), far[0]["kind"].as_str()), (1, Some("core")), "{far:?}");
    drop(app);
    wait_until("the relayed viewer is gone", || {
        let clients = s.json(&["clients"])["clients"].as_array().cloned().unwrap();
        clients.iter().all(|c| c["viewers"].as_array().unwrap().is_empty())
    });
}
