//! COMPAT.md section A: the JSON-RPC API in plain mode on the local socket
//! (handshake, errors, terminals, documents, events, discovery).

use regina_conformance::server::{Server, expected_version};
use regina_conformance::{Plain, golden, hello_params};
use serde_json::{Value, json};
use std::time::Duration;

const FEATURES: &[&str] = &[
    "framed",
    "attach",
    "events",
    "status",
    "shell",
    "resize_notifications",
    "automatic_input",
    "restart_environment",
    "put_chunks",
    "regina_echo",
    "regina_seq_v2",
    "deferred_history",
    "terminal_complete",
    "forward_loopback_host",
];

async fn plain() -> (Server, Plain) {
    let s = Server::new();
    s.start();
    let p = Plain::unix(&s.socket()).await;
    (s, p)
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_hello_says_who_and_what() {
    let (s, mut p) = plain().await;
    let h = p.call("hello", hello_params()).await;
    golden::check("api.hello", &h);
    assert_eq!(h["generation"], 1);
    assert_eq!(h["framed"], false);
    assert_eq!(h["version"], expected_version());
    let id = std::fs::read_to_string(s.state_dir().join("core.json")).unwrap();
    let id: Value = serde_json::from_str(&id).unwrap();
    assert_eq!(h["core"]["id"], id["id"], "hello names the core.json identity");
    let feats: Vec<&str> = h["features"].as_array().unwrap().iter().filter_map(|f| f.as_str()).collect();
    for f in FEATURES {
        assert!(feats.contains(f), "feature {f} missing: {feats:?}");
    }
    let golden_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(golden::fixtures().join("openrpc.json")).unwrap()).unwrap();
    let methods: Vec<&str> = h["methods"].as_array().unwrap().iter().filter_map(|m| m.as_str()).collect();
    for m in golden_doc["methods"].as_array().unwrap() {
        assert!(methods.contains(&m["name"].as_str().unwrap()), "method {} not listed", m["name"]);
    }
    // No hello is needed before other calls.
    let mut q = Plain::unix(&s.socket()).await;
    q.call("terminal.list", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a2_errors_have_codes_and_stable_kinds() {
    let (_s, mut p) = plain().await;
    p.send_line("this is not json").await;
    let e = p.next_line(Duration::from_secs(5)).await.unwrap();
    assert_eq!(e["id"], Value::Null);
    assert_eq!(e["error"]["code"], -32700);
    assert_eq!(e["error"]["data"]["kind"], "parse_error");
    assert_eq!(e["jsonrpc"], "2.0");

    let e = p.call_raw("no.such", json!({})).await;
    assert_eq!(e["error"]["code"], -32601);
    assert_eq!(e["error"]["data"]["kind"], "unknown_method");
    golden::check("api.error", &e);

    p.send_line(r#"{"jsonrpc":"2.0","id":77,"params":{}}"#).await;
    let e = p.next_line(Duration::from_secs(5)).await.unwrap();
    assert_eq!((e["id"].clone(), e["error"]["code"].clone()), (json!(77), json!(-32600)));
    assert_eq!(e["error"]["data"]["kind"], "invalid_request");

    let e = p.call_raw("terminal.get", json!({})).await;
    assert_eq!(e["error"]["code"], -32602, "{e}");
    assert_eq!(e["error"]["data"]["kind"], "invalid_params");

    let e = p.call_raw("terminal.get", json!({"terminal": "t999"})).await;
    assert_eq!(e["error"]["code"], -32000);
    assert_eq!(e["error"]["data"]["kind"], "not_found");
    assert!(e["error"]["data"]["hint"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn a3_ids_echo_and_notifications_get_no_reply() {
    let (_s, mut p) = plain().await;
    p.send_line(r#"{"jsonrpc":"2.0","method":"terminal.list","params":{}}"#).await;
    p.send_line("").await;
    p.send_line(r#"{"jsonrpc":"2.0","id":"s-1","method":"terminal.list","params":{}}"#).await;
    let r = p.next_line(Duration::from_secs(5)).await.unwrap();
    assert_eq!(r["id"], "s-1", "the first reply is the call's: {r}");
    p.send_line(r#"{"jsonrpc":"2.0","id":{"x":[1]},"method":"terminal.list"}"#).await;
    let r = p.next_line(Duration::from_secs(5)).await.unwrap();
    assert_eq!(r["id"], json!({"x": [1]}), "any JSON id is echoed, params may be absent");
}

#[tokio::test(flavor = "multi_thread")]
async fn a4_status_whoami_clients() {
    let (s, mut p) = plain().await;
    let st = p.call("server.status", json!({})).await;
    golden::check("api.server_status", &st);
    let who = p.call("server.whoami", json!({})).await;
    golden::check("api.whoami", &who);
    assert_eq!(who["session"], "c");
    assert_eq!(who["route"][0]["kind"], "local");
    assert_eq!(who["route"][0]["addr"], s.socket().to_str().unwrap());
    p.call("hello", json!({"client": "app"})).await;
    let cl = p.call("server.clients", json!({})).await;
    golden::check("api.clients", &cl);
}

#[tokio::test(flavor = "multi_thread")]
async fn a5_terminal_lifecycle() {
    let (s, mut p) = plain().await;
    let r = p
        .call(
            "terminal.run",
            json!({"argv": ["sh", "-c", "echo life-$((3*3)); exec sleep 600"], "name": "life",
                   "labels": {"role": "x"}, "size": {"cols": 100, "rows": 30}, "cwd": s.work()}),
        )
        .await;
    golden::check("api.terminal_run", &r);
    assert_eq!(r["address"], "t1", "the first terminal is t1");
    assert_eq!((r["cols"].clone(), r["rows"].clone()), (json!(100), json!(30)));
    assert_eq!(r["state"], "live");
    assert_eq!(r["labels"], json!({"role": "x"}));
    let list = p.call("terminal.list", json!({})).await;
    golden::check("api.terminal_list", &list);
    let filtered = p.call("terminal.list", json!({"labels": {"role": "y"}})).await;
    assert_eq!(filtered["terminals"], json!([]));
    let mut text = String::new();
    for _ in 0..100 {
        let read = p.call("terminal.read", json!({"terminal": "life"})).await;
        text = read["text"].as_str().unwrap_or_default().to_string();
        if text.contains("life-9") {
            golden::check("api.terminal_read", &read);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(text.contains("life-9"), "{text}");
    let get = p.call("terminal.get", json!({"terminal": "t1"})).await;
    golden::check("api.terminal_get", &get);
    let k = p.call("terminal.kill", json!({"terminal": "life"})).await;
    golden::check("api.terminal_kill", &k);
    assert_eq!(k["state"], "finished");
    assert_eq!(k["reason"], "killed");
    let e = p.call_raw("terminal.run", json!({"argv": ["true"], "name": "T1"})).await;
    assert!(e.get("error").is_some(), "names are lowercase: {e}");
    let rm = p.call("terminal.rm", json!({"terminal": "t1"})).await;
    assert_eq!(rm["removed"], "t1");
    // Ids are not reused while the core lives.
    let r2 = p.call("terminal.run", json!({"argv": ["sleep", "600"]})).await;
    assert_eq!(r2["address"], "t2");
}

#[tokio::test(flavor = "multi_thread")]
async fn a6_exit_code_and_wait() {
    let (_s, mut p) = plain().await;
    p.call("terminal.run", json!({"argv": ["sh", "-c", "sleep 0.3; exit 4"], "name": "ex"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "ex", "timeout": 20})).await;
    golden::check("api.terminal_wait", &w);
    assert_eq!(w["reason"], "exit", "{w}");
    assert_eq!(w["exit_code"], 4);
    let g = p.call("terminal.get", json!({"terminal": "ex"})).await;
    assert_eq!(g["state"], "finished");
    assert_eq!(g["reason"], "exited");
    assert_eq!(g["exit_code"], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a7_documents_are_versioned() {
    let (s, mut p) = plain().await;
    let g = p.call("doc.get", json!({"name": "app-layout"})).await;
    assert_eq!(g, json!({"value": null, "version": 0}));
    let w = p.call("doc.set", json!({"name": "app-layout", "value": {"a": 1}, "version": 0})).await;
    assert_eq!(w["version"], 1);
    golden::check("api.doc_set", &w);
    let e = p.call_raw("doc.set", json!({"name": "app-layout", "value": {"a": 2}, "version": 0})).await;
    assert_eq!(e["error"]["data"]["kind"], "conflict", "{e}");
    let w = p.call("doc.set", json!({"name": "app-layout", "value": null, "version": 1})).await;
    assert_eq!(w["version"], 2);
    assert_eq!(p.call("doc.get", json!({"name": "app-layout"})).await, json!({"value": null, "version": 2}));
    let big = "x".repeat(1024 * 1024 + 10);
    let e = p.call_raw("doc.set", json!({"name": "big", "value": big, "version": 0})).await;
    assert!(e.get("error").is_some(), "values over 1 MiB are refused");
    p.call("doc.set", json!({"name": "keep.me", "value": [1, 2], "version": 0})).await;
    // Persisted in docs.json across a restart.
    s.stop();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    assert_eq!(p.call("doc.get", json!({"name": "keep.me"})).await, json!({"value": [1, 2], "version": 1}));
    assert_eq!(p.call("doc.get", json!({"name": "app-layout"})).await["version"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a8_events_snapshot_then_changes_in_order() {
    let (s, mut p) = plain().await;
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "pre"})).await;
    let mut sub = Plain::unix(&s.socket()).await;
    let snap = sub.call("events.subscribe", json!({})).await;
    golden::check("api.events_subscribe", &snap);
    let seq0 = snap["seq"].as_u64().unwrap();
    assert_eq!(snap["terminals"].as_array().unwrap().len(), 1);
    p.call("terminal.run", json!({"argv": ["sh", "-c", "sleep 0.2; exit 2"], "name": "ev"})).await;
    p.call("doc.set", json!({"name": "d1", "value": 1, "version": 0})).await;
    let mut seen = Vec::new();
    let mut last = seq0;
    while !seen.iter().any(|(t, _): &(String, Value)| t == "finished") {
        let n = sub.next_line(Duration::from_secs(10)).await.expect("event stream open");
        assert_eq!(n["jsonrpc"], "2.0");
        assert!(n.get("id").is_none(), "notifications carry no id");
        if n["method"] == "event" {
            let seq = n["params"]["seq"].as_u64().unwrap();
            assert_eq!(seq, last + 1, "seq rises by one per event");
            last = seq;
            let ty = n["params"]["type"].as_str().unwrap().to_string();
            if ["created", "doc", "finished"].contains(&ty.as_str()) {
                golden::check(&format!("api.event_{ty}"), &n);
            }
            seen.push((ty, n["params"].clone()));
        }
    }
    let types: Vec<&str> = seen.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(types.first(), Some(&"created"), "{types:?}");
    let created = &seen[0].1;
    assert_eq!(created["terminal"], "t2");
    assert_eq!(created["data"]["name"], "ev");
    assert!(types.contains(&"doc"), "{types:?}");
    let doc = &seen.iter().find(|(t, _)| t == "doc").unwrap().1;
    assert_eq!(doc["data"], json!({"name": "d1", "version": 1}));
    let fin = &seen.iter().find(|(t, _)| t == "finished").unwrap().1;
    assert_eq!(fin["data"]["exit_code"], 2);
    assert_eq!(fin["data"]["reason"], "exited");
}

#[tokio::test(flavor = "multi_thread")]
async fn a9_events_filter_by_terminal() {
    let (s, mut p) = plain().await;
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "a"})).await;
    let mut sub = Plain::unix(&s.socket()).await;
    let snap = sub.call("events.subscribe", json!({"terminal": "a"})).await;
    assert_eq!(snap["terminals"].as_array().unwrap().len(), 1);
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "b"})).await;
    p.call("terminal.label", json!({"terminal": "a", "labels": {"k": "v"}})).await;
    let n = sub.next_line(Duration::from_secs(10)).await.unwrap();
    assert_eq!(n["params"]["terminal"], "t1", "b's creation is filtered out: {n}");
    assert_eq!(n["params"]["type"], "labels");
    assert_eq!(n["params"]["data"]["labels"], json!({"k": "v"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a10_events_heartbeat_every_15s() {
    let (_s, mut p) = plain().await;
    let snap = p.call("events.subscribe", json!({})).await;
    let n = p.next_line(Duration::from_secs(20)).await.unwrap();
    assert_eq!(n["method"], "heartbeat", "{n}");
    assert_eq!(n["params"]["seq"], snap["seq"]);
    golden::check("api.heartbeat", &n);
}

#[tokio::test(flavor = "multi_thread")]
async fn a11_rpc_discover_only_grows() {
    let (_s, mut p) = plain().await;
    let doc = p.call("rpc.discover", json!({})).await;
    let golden_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(golden::fixtures().join("openrpc.json")).unwrap()).unwrap();
    let breaks = regina_conformance::openrpc::breaks(&golden_doc, &doc);
    assert!(breaks.is_empty(), "the API shrank:\n  {}", breaks.join("\n  "));
    assert_eq!(doc["info"]["version"], expected_version());
}

#[tokio::test(flavor = "multi_thread")]
async fn a12_templates_and_describe() {
    let s = Server::new();
    std::fs::create_dir_all(s.config_dir().join("templates")).unwrap();
    std::fs::write(
        s.config_dir().join("templates/echoer.md"),
        "---\ncommand: cat\ndescription: echoes its task\nready: quiet\n---\nYou echo.\n",
    )
    .unwrap();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let t = p.call("templates.list", json!({})).await;
    golden::check("api.templates_list", &t);
    assert_eq!(t["templates"][0]["name"], "echoer");
    assert_eq!(t["templates"][0]["description"], "echoes its task");
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "e"})).await;
    let d = p.call("terminal.describe", json!({"terminal": "e"})).await;
    golden::check("api.terminal_describe", &d);
}

#[tokio::test(flavor = "multi_thread")]
async fn a13_exec_and_files_without_a_terminal() {
    let (s, mut p) = plain().await;
    let x = p.call("machine.exec", json!({"argv": ["sh", "-c", "cat; printf e >&2; exit 6"], "input": "aGk="})).await;
    assert_eq!(x["code"], 6);
    assert_eq!(x["stdout"], "aGk=");
    assert_eq!(x["stderr"], "ZQ==");
    let path = s.work().join("f.txt");
    let w = p.call("file.write", json!({"path": path, "data": "YQpiCmMK"})).await;
    golden::check("api.file_write", &w);
    let r = p.call("file.read", json!({"path": path, "offset": 2, "limit": 1})).await;
    golden::check("api.file_read", &r);
    assert_eq!(r["text"], "b\n");
    let e = p.call("file.edit", json!({"path": path, "edits": [{"old": "c", "new": "C"}]})).await;
    golden::check("api.file_edit", &e);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nb\nC\n");
    let b = p.call("file.read_bytes", json!({"path": path, "offset": 0})).await;
    golden::check("api.file_read_bytes", &b);
    assert_eq!(b["eof"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a14_put_lands_beside_the_terminal() {
    let (s, mut p) = plain().await;
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "pt"})).await;
    // 8 MiB exactly is accepted (the apps send 8 << 20 raw bytes at most).
    let r = p.call("terminal.put", json!({"terminal": "pt", "name": "../we ird/.na me.txt", "data": "aGVsbG8="})).await;
    golden::check("api.terminal_put", &r);
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.starts_with(s.state_dir().join("files/t1/").to_str().unwrap()), "{path}");
    assert!(path.ends_with("/na_me.txt"), "basename, unsafe characters to _, leading dots stripped: {path}");
    assert_eq!(std::fs::read(&path).unwrap(), b"hello");
    let r2 = p.call("terminal.put", json!({"terminal": "pt", "name": "na_me.txt", "data": "eA=="})).await;
    assert!(r2["path"].as_str().unwrap().ends_with("/na_me-2.txt"), "never replaces: {r2}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a15_complete_lists_for_a_shell_in_the_foreground() {
    let (s, mut p) = plain().await;
    for f in ["alpha.txt", "alps", ".hidden"] {
        std::fs::write(s.work().join(f), "").unwrap();
    }
    std::fs::create_dir(s.work().join("aldir")).unwrap();
    p.call("terminal.run", json!({"argv": ["sh"], "name": "sh", "cwd": s.work()})).await;
    let mut r = Value::Null;
    for _ in 0..60 {
        r = p.call_raw("terminal.complete", json!({"terminal": "sh", "word": "al"})).await;
        if r.get("result").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let r = r["result"].clone();
    golden::check("api.terminal_complete", &r);
    // macOS's /bin/sh is a trampoline that execs bash (or the shell
    // /private/var/select/sh names): the shell in the foreground is that one.
    if cfg!(target_os = "macos") {
        assert!(r["shell"] == "sh" || r["shell"] == "bash", "{r}");
    } else {
        assert_eq!(r["shell"], "sh");
    }
    let names: Vec<(String, String)> = r["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["name"].as_str().unwrap().into(), e["kind"].as_str().unwrap().into()))
        .collect();
    assert_eq!(
        names,
        [("aldir".into(), "dir".into()), ("alpha.txt".into(), "file".into()), ("alps".into(), "file".into())]
    );
    let hidden = p.call("terminal.complete", json!({"terminal": "sh", "word": "."})).await;
    assert!(hidden["entries"].as_array().unwrap().iter().any(|e| e["name"] == ".hidden"));
    let e = p.call_raw("terminal.complete", json!({"terminal": "sh", "word": "~/x"})).await;
    assert_eq!(e["error"]["data"]["kind"], "unavailable");
    p.call("terminal.run", json!({"argv": ["sleep", "600"], "name": "notashell"})).await;
    let e = p.call_raw("terminal.complete", json!({"terminal": "notashell", "word": "a"})).await;
    assert_eq!(e["error"]["data"]["kind"], "unavailable", "only while a shell is in the foreground");
}

/// project.icon (additive, feature `project_icon`): the project's root and its icon, found where the
/// files are. The home folder is nobody's project, an unsafe SVG is passed over, and a link out of the
/// project is never followed.
#[tokio::test(flavor = "multi_thread")]
async fn a16_project_icon_from_the_folder() {
    let (s, mut p) = plain().await;
    let h = p.call("hello", hello_params()).await;
    assert!(h["features"].as_array().unwrap().iter().any(|f| f == "project_icon"), "{h}");
    let proj = s.work().join("proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::create_dir_all(proj.join("src/deep")).unwrap();
    std::fs::create_dir_all(proj.join("public")).unwrap();
    std::fs::write(proj.join("favicon.svg"), "<svg onload=\"x()\"/>").unwrap();
    std::fs::write(proj.join("public/logo.svg"), "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\"><rect width=\"8\" height=\"8\"/></svg>").unwrap();
    let outside = s.work().join("outside.svg");
    std::fs::write(&outside, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
    std::os::unix::fs::symlink(&outside, proj.join("favicon.png")).unwrap();
    let r = p.call("project.icon", json!({"cwd": proj.join("src/deep")})).await;
    golden::check("api.project_icon", &r);
    assert_eq!(r["root"], json!(std::fs::canonicalize(&proj).unwrap()));
    assert_eq!(r["icon"]["mime"], "image/svg+xml");
    assert_eq!(r["icon"]["name"], "logo.svg");
    let svg = std::fs::read(proj.join("public/logo.svg")).unwrap();
    assert_eq!(r["icon"]["bytes"], svg.len());
    // The file's bytes as they are, base64.
    assert_eq!(r["icon"]["data"], "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCA4IDgiPjxyZWN0IHdpZHRoPSI4IiBoZWlnaHQ9IjgiLz48L3N2Zz4=");
    // The home folder (and `~`) is nobody's project; a missing folder has no root.
    let home = p.call("project.icon", json!({"cwd": "~"})).await;
    assert_eq!(home, json!({"root": null, "icon": null}));
    let gone = p.call("project.icon", json!({"cwd": s.work().join("nope")})).await;
    assert_eq!(gone["root"], Value::Null);
    let bad = p.call_raw("project.icon", json!({"cwd": "relative/dir"})).await;
    assert_eq!(bad["error"]["data"]["kind"], "invalid_params");
}

/// T8 activity (0.1.41, additive): what a program says it does, finished or waits
/// for, from structured signals only (titles, OSC 777 / 99 / 9, OSC 9;4), and from
/// an agent's hook through `terminal.notify`. A spinner in the title is paced.
#[tokio::test(flavor = "multi_thread")]
async fn a13_activity_from_structured_signals_and_hooks() {
    let (s, mut p) = plain().await;
    let mut sub = Plain::unix(&s.socket()).await;
    sub.call("events.subscribe", json!({})).await;
    // A glyph in front of the title, Claude Code's OSC 777 notification and its progress.
    let script = r#"printf '\033]0;\342\234\263 Fix the login bug\007'; printf '\033]9;4;3;\007'; printf '\033]777;notify;Claude Code;Claude needs your permission\007'; printf 'plain text that is never read\n'; sleep 600"#;
    let t = p.call("terminal.run", json!({"argv": ["sh", "-c", script], "name": "ag"})).await;
    let addr = t["address"].as_str().unwrap().to_string();
    let mut got = Value::Null;
    for _ in 0..100 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["activity"]["notice"]["body"].is_string() && got["activity"]["doing"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let a = &got["activity"];
    assert_eq!(a["doing"], "Fix the login bug", "{got}");
    assert_eq!(a["doing_from"], "title");
    assert_eq!(a["progress"], json!({"state": "indeterminate"}));
    assert_eq!(a["notice"]["title"], "Claude Code");
    assert_eq!(a["notice"]["body"], "Claude needs your permission");
    assert_eq!(a["notice"]["source"], "osc777");
    assert_eq!(a["notice"]["seq"], 1);
    // The change came as an `activity` event with the whole object.
    let mut seen = false;
    while let Some(n) = sub.next_line(Duration::from_secs(2)).await {
        if n["params"]["type"] == "activity" && n["params"]["terminal"] == addr.as_str() {
            assert!(n["params"]["data"]["activity"].is_object(), "{n}");
            seen = true;
        }
        if seen && n["params"]["data"]["activity"]["notice"]["seq"] == 1 {
            break;
        }
    }
    assert!(seen, "an activity event");
    // A hook's push: the summary, a done notice; a bad event is refused.
    let r = p
        .call("terminal.notify", json!({"terminal": addr, "event": "done", "body": "Fixed it.\n\nAll tests pass.", "doing": "fix the login bug"}))
        .await;
    assert_eq!(r["activity"]["summary"], "Fixed it. All tests pass.");
    assert_eq!(r["activity"]["doing"], "fix the login bug");
    assert_eq!(r["activity"]["doing_from"], "hook");
    assert_eq!(r["activity"]["notice"]["kind"], "done");
    assert_eq!(r["activity"]["notice"]["seq"], 2);
    let e = p.call_raw("terminal.notify", json!({"terminal": addr, "event": "shout"})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params");
    // A process that names a terminal as its caller but does not run in it (an agent's shared
    // daemon carrying another terminal's environment) is refused.
    let e = p.call_raw("terminal.notify", json!({"caller": addr, "pid": 1, "event": "done", "body": "not mine"})).await;
    assert_eq!(e["error"]["data"]["kind"], "not_inside", "{e}");
    // From inside the terminal, the CLI names its own terminal (the hook path never starts a core).
    let hook = r#"echo '{"hook_event_name":"Notification","message":"Claude needs your permission to use Bash","notification_type":"permission_prompt"}' | rgn agent notify --from claude; echo rc=$?; sleep 600"#;
    let h = p.call("terminal.run", json!({"argv": ["sh", "-c", hook], "name": "hk"})).await;
    let haddr = h["address"].as_str().unwrap().to_string();
    let mut hg = Value::Null;
    for _ in 0..100 {
        hg = p.call("terminal.get", json!({"terminal": haddr})).await;
        if hg["activity"]["waiting"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(hg["activity"]["waiting"], "Claude needs your permission to use Bash", "{hg}");
    assert_eq!(hg["activity"]["notice"]["kind"], "waiting");
    // A hook whose stdin stays open without its JSON gives up within its two seconds, exit 0.
    let open = r#"cd "$(mktemp -d)" && mkfifo f && exec 3<>f && rgn agent notify --from claude < f; exit $(($? + 40))"#;
    let t0 = std::time::Instant::now();
    p.call("terminal.run", json!({"argv": ["sh", "-c", open], "name": "hk-open"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "hk-open", "timeout": 20})).await;
    assert_eq!((w["reason"].as_str(), w["exit_code"].as_i64()), (Some("exit"), Some(40)), "{w}");
    assert!(t0.elapsed() < Duration::from_secs(10), "the hook waited {:?}", t0.elapsed());

    // 400 spinner frames in about two seconds: the title changes 400 times,
    // its events are paced to four a second, and `activity` never changes.
    let mut sub = Plain::unix(&s.socket()).await;
    sub.call("events.subscribe", json!({})).await;
    let spin = r#"i=0; while [ $i -lt 400 ]; do case $((i % 4)) in 0) g='⠋';; 1) g='⠙';; 2) g='⠹';; *) g='⠸';; esac; printf '\033]0;%s work\007' "$g"; i=$((i+1)); sleep 0.005; done; printf '\033]0;spun\007'; sleep 600"#;
    let sp = p.call("terminal.run", json!({"argv": ["sh", "-c", spin], "name": "spin"})).await;
    let saddr = sp["address"].as_str().unwrap().to_string();
    let t0 = std::time::Instant::now();
    let (mut titles, mut activities, mut last) = (0, 0, String::new());
    while let Some(n) = sub.next_line(Duration::from_secs(3)).await {
        if n["params"]["terminal"] != saddr.as_str() {
            continue;
        }
        match n["params"]["type"].as_str() {
            Some("title") => {
                titles += 1;
                last = n["params"]["data"]["title"].as_str().unwrap_or_default().to_string();
            }
            Some("activity") => activities += 1,
            _ => {}
        }
        if last == "spun" {
            break;
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    assert_eq!(last, "spun", "the newest title always follows");
    assert!(f64::from(titles) <= secs * 4.0 + 3.0, "{titles} title events in {secs:.1} s");
    assert!(activities <= 2, "{activities} activity events for a spinner over the folder's name");
}

/// T8 activity (additive): a finish nobody asked for. A new terminal's first turn is the
/// person's; a turn the program then starts on its own (no typing since the last finish) is
/// marked `unasked_turn`; `terminal.send` makes the next one asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a17_a_finish_nobody_asked_for_is_marked() {
    let (_s, mut p) = plain().await;
    let turn = |n: &str| format!(r#"printf '\033]7501;state=working\007'; sleep 0.3; printf '\033]7501;state=done\007'; echo {n}; "#);
    let script = format!("{}sleep 0.3; {}read l; {}sleep 600", turn("one"), turn("two"), turn("three"));
    let t = p.call("terminal.run", json!({"argv": ["sh", "-c", script], "name": "wakes"})).await;
    let addr = t["address"].as_str().unwrap().to_string();
    let mut got = Value::Null;
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 2 && got["activity"]["unasked_turn"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["turn"], 2, "{got}");
    assert_eq!(got["activity"]["unasked_turn"], 2, "the program's own second turn: {got}");
    p.call("terminal.send", json!({"terminal": addr, "text": "go"})).await;
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["turn"], 3, "{got}");
    assert_eq!(got["activity"]["unasked_turn"], 2, "the turn `terminal.send` started is asked for: {got}");
    p.call("terminal.kill", json!({"terminal": addr})).await;
}

/// T8 activity (additive): a prompt sent while the program runs a turn of its own may be queued
/// behind it, so the turn after that one is asked for too; a note from another agent (`terminal.send`
/// with a `caller` that reports its status) is not a person asking.
#[tokio::test(flavor = "multi_thread")]
async fn a18_a_prompt_sent_mid_turn_and_notes_between_agents() {
    let (_s, mut p) = plain().await;
    let w = r"printf '\033]7501;state=working\007'; ";
    let d = r"printf '\033]7501;state=done\007'; ";
    let turn = |n: &str| format!("{w}sleep 0.3; {d}echo {n}; ");
    let script = format!("{}{w}read l; sleep 0.3; {d}echo two; {}sleep 1.5; {}read m; {}sleep 600", turn("one"), turn("three"), turn("four"), turn("five"));
    let t = p.call("terminal.run", json!({"argv": ["sh", "-c", script], "name": "wakes"})).await;
    let addr = t["address"].as_str().unwrap().to_string();
    let boss = p.call("terminal.run", json!({"argv": ["sh", "-c", r"printf '\033]7501;state=idle\007'; sleep 600"], "name": "boss"})).await;
    let boss = boss["address"].as_str().unwrap().to_string();
    let mut got = Value::Null;
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 1 && got["status"]["state"] == "working" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["status"]["state"], "working", "{got}");
    // A person's prompt while it works: this turn and the queued one after it are theirs.
    p.call("terminal.send", json!({"terminal": addr, "text": "go"})).await;
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["turn"], 3, "{got}");
    assert!(got["activity"]["unasked_turn"].is_null(), "turns two and three were asked for: {got}");
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 4 && got["activity"]["unasked_turn"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["activity"]["unasked_turn"], 4, "then its own turn: {got}");
    // Another agent's note starts turn five: not asked for by a person.
    let r = p.call("terminal.send", json!({"terminal": addr, "text": "status?", "caller": boss})).await;
    assert!(r.get("turn").is_some(), "{r}");
    for _ in 0..200 {
        got = p.call("terminal.get", json!({"terminal": addr})).await;
        if got["turn"] == 5 && got["activity"]["unasked_turn"] == 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["activity"]["unasked_turn"], 5, "a note between agents is not a person: {got}");
    p.call("terminal.kill", json!({"terminal": addr})).await;
    p.call("terminal.kill", json!({"terminal": boss})).await;
}

/// agent.theme (additive, feature `agent_theme`, docs/agent-theme.md): one theme key per installed agent,
/// in the user's own files of the core's machine, every other byte kept; nothing for an agent that is
/// not installed; `restore` puts every value back.
#[tokio::test(flavor = "multi_thread")]
async fn a19_agent_theme_changes_one_key_per_agent_and_back() {
    let (s, mut p) = plain().await;
    let h = p.call("hello", hello_params()).await;
    assert!(h["features"].as_array().unwrap().iter().any(|f| f == "agent_theme"), "{h}");
    let env: std::collections::HashMap<_, _> = s.env().into_iter().collect();
    let home = std::path::PathBuf::from(&env["HOME"]);
    let xdg = std::path::PathBuf::from(&env["XDG_CONFIG_HOME"]);
    let claude = "{\n  \"numStartups\": 2,\n  \"theme\": \"light\"\n}\n";
    let opencode = "{\n  // mine\n  \"theme\": { \"mode\": \"dark\", },\n}\n";
    let grok = "model = \"x\"\n";
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude.json"), claude).unwrap();
    std::fs::create_dir_all(xdg.join("opencode")).unwrap();
    std::fs::write(xdg.join("opencode/cli.json"), opencode).unwrap();
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::write(home.join(".grok/config.toml"), grok).unwrap();

    let r = p.call("agent.theme", json!({"scheme": "dark"})).await;
    golden::check("api.agent_theme", &r);
    let st: Vec<(&str, &str)> =
        r["agents"].as_array().unwrap().iter().map(|a| (a["agent"].as_str().unwrap(), a["status"].as_str().unwrap())).collect();
    assert_eq!(st, [("claude", "set"), ("codex", "absent"), ("opencode", "set"), ("agy", "absent"), ("grok", "set")], "{r}");
    assert_eq!(std::fs::read_to_string(home.join(".claude.json")).unwrap(), claude.replace("\"light\"", "\"auto\""));
    assert_eq!(std::fs::read_to_string(xdg.join("opencode/cli.json")).unwrap(), opencode.replace("\"dark\"", "\"system\""));
    assert_eq!(std::fs::read_to_string(home.join(".grok/config.toml")).unwrap(), "theme = \"groknight\"\nmodel = \"x\"\n");
    assert!(!home.join(".codex").exists() && !home.join(".gemini").exists(), "nothing made for agents that are not installed");
    assert!(s.state_dir().join("agent-theme.json").is_file(), "what was replaced is remembered");

    let r = p.call("agent.theme", json!({"scheme": "light"})).await;
    assert_eq!(r["agents"][0]["status"], "already", "Claude Code's auto follows the terminal: {r}");
    assert_eq!(r["agents"][4]["value"], "grokday");

    let r = p.call("agent.theme", json!({"restore": true})).await;
    assert_eq!(r["agents"][0]["status"], "restored", "{r}");
    assert_eq!(std::fs::read_to_string(home.join(".claude.json")).unwrap(), claude);
    assert_eq!(std::fs::read_to_string(xdg.join("opencode/cli.json")).unwrap(), opencode);
    assert_eq!(std::fs::read_to_string(home.join(".grok/config.toml")).unwrap(), grok);

    for bad in [json!({}), json!({"scheme": "blue"}), json!({"scheme": "dark", "restore": true})] {
        let e = p.call_raw("agent.theme", bad.clone()).await;
        assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{bad}: {e}");
    }
}

/// The bash integration this repo ships (scripts/shell-integration/regina.bash).
fn bash_integration() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/shell-integration/regina.bash")
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Starts an interactive bash with the integration loaded and waits for its first prompt's marks.
async fn integrated_bash(p: &mut Plain, name: &str) {
    let rc = bash_integration();
    p.call("terminal.run", json!({"argv": ["bash", "--noprofile", "--rcfile", rc, "-i"], "name": name})).await;
    for _ in 0..100 {
        if p.call("terminal.get", json!({"terminal": name})).await["shell_marks"] == true {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{name}: no OSC 133 marks from bash with {rc}");
}

/// terminal.command and terminal.wait {until: "command"} (feature `wait_command`): a command typed
/// into an interactive shell that stays open is waited for by its OSC 133 marks, with its exit code
/// and duration; several waiters, an id that already ended, signals (128+n), timeouts, a busy shell,
/// unknown ids, no integration, and the shell itself ending first.
#[tokio::test(flavor = "multi_thread")]
async fn a20_wait_for_a_command_in_a_shell_that_stays_open() {
    let (s, mut p) = plain().await;
    let h = p.call("hello", hello_params()).await;
    assert!(h["features"].as_array().unwrap().iter().any(|f| f == "wait_command"), "{h}");

    // Without the integration: a clear error and how to turn it on.
    p.call("terminal.run", json!({"argv": ["bash", "--norc", "--noprofile", "-i"], "name": "bare"})).await;
    for (m, params) in [
        ("terminal.wait", json!({"terminal": "bare", "until": "command", "timeout": 1})),
        ("terminal.command", json!({"terminal": "bare", "command": "true"})),
    ] {
        let e = p.call_raw(m, params).await;
        assert_eq!(e["error"]["data"]["kind"], "no_shell_integration", "{m}: {e}");
        assert!(e["error"]["data"]["hint"].as_str().unwrap().contains("rgn shell-integration bash"), "{e}");
    }

    integrated_bash(&mut p, "sh").await;
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "sleep 0.5; (exit 3)"})).await;
    assert_eq!(c, json!({"terminal": "t2", "command": 1}));
    // Two waiters, one by id, one on "the command in flight", both see it end.
    let mut p2 = Plain::unix(&s.socket()).await;
    let (w1, w2) = tokio::join!(
        p.call("terminal.wait", json!({"terminal": "sh", "command": 1, "timeout": 20})),
        p2.call("terminal.wait", json!({"terminal": "sh", "until": "command", "timeout": 20})),
    );
    for w in [&w1, &w2] {
        golden::check("api.terminal_wait", w);
        assert_eq!((w["reason"].clone(), w["finished"].clone(), w["command"].clone(), w["exit_code"].clone()), (json!("command"), json!(true), json!(1), json!(3)), "{w}");
        assert!(w["duration_ms"].as_u64().unwrap() >= 400, "{w}");
        assert_eq!(w["end"], "exit");
    }
    // Already ended: answered at once, as often as asked.
    let again = p.call("terminal.wait", json!({"terminal": "sh", "command": 1, "timeout": 0})).await;
    assert_eq!((again["finished"].clone(), again["exit_code"].clone()), (json!(true), json!(3)), "{again}");
    let g = p.call("terminal.get", json!({"terminal": "sh"})).await;
    assert_eq!(g["last_command"]["id"], 1, "{g}");
    assert_eq!(g["last_command"]["exit_code"], 3);
    assert!(g.get("running_command").is_none(), "{g}");

    // A command killed by a signal: 128 + n, as the shell reports it.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "sh -c 'kill -TERM $$'"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!(w["exit_code"], 143, "{w}");

    // A long one: the timeout checks in, a second command is refused while it runs, Ctrl+C ends it.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "sleep 60"})).await;
    let n = c["command"].as_u64().unwrap();
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": n, "timeout": 0.5})).await;
    assert_eq!((w["reason"].clone(), w["ended"].clone(), w["finished"].clone()), (json!("timeout"), json!(false), json!(false)), "{w}");
    for _ in 0..50 {
        if p.call("terminal.get", json!({"terminal": "sh"})).await["running_command"]["id"] == n {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let e = p.call_raw("terminal.command", json!({"terminal": "sh", "command": "true"})).await;
    assert_eq!(e["error"]["data"]["kind"], "busy", "{e}");
    assert!(e["error"]["data"]["hint"].as_str().unwrap().contains(&format!("rgn wait t2#{n}")), "{e}");
    p.call("terminal.keys", json!({"terminal": "sh", "keys": ["ctrl+c"]})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": n, "timeout": 20})).await;
    assert_eq!((w["reason"].clone(), w["exit_code"].clone()), (json!("command"), json!(130)), "{w}");

    // Ids it never gave or no longer remembers; bad params.
    for (params, kind) in [
        (json!({"terminal": "sh", "command": 99}), "not_found"),
        (json!({"terminal": "sh", "command": 0}), "invalid_params"),
        (json!({"terminal": "sh", "until": "later"}), "invalid_params"),
        (json!({"terminal": "sh", "until": "command", "output": "x"}), "invalid_params"),
    ] {
        let e = p.call_raw("terminal.wait", params.clone()).await;
        assert_eq!(e["error"]["data"]["kind"], kind, "{params}: {e}");
    }
    let e = p.call_raw("terminal.command", json!({"terminal": "sh", "command": "echo a\necho b"})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
    // A tab completes when typed without bracketed paste: refused like every control character.
    let e = p.call_raw("terminal.command", json!({"terminal": "sh", "command": "echo a\tb"})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");

    // A line the shell does not start (a syntax error): its id ends as not_run with the shell's $?,
    // instead of a wait catching the next command.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "if then fi"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!((w["reason"].clone(), w["finished"].clone(), w["end"].clone(), w["exit_code"].clone()), (json!("command"), json!(false), json!("not_run"), json!(2)), "{w}");
    // A line left at a continuation prompt (an open quote): the next line is refused, not appended.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "echo 'open"})).await;
    let e = p.call_raw("terminal.command", json!({"terminal": "sh", "command": "true"})).await;
    assert_eq!(e["error"]["data"]["kind"], "busy", "{e}");
    p.call("terminal.keys", json!({"terminal": "sh", "keys": ["ctrl+c"]})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!((w["end"].clone(), w["exit_code"].clone()), (json!("not_run"), json!(130)), "{w}");

    // Forged marks (a program printing D and A while it runs) make the shell look idle; the
    // foreground check still refuses to type into the program in front.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "printf '\\033]133;D;0\\007\\033]133;A\\007'; sleep 30"})).await;
    let forged = c["command"].as_u64().unwrap();
    let mut e = Value::Null;
    for _ in 0..50 {
        let g = p.call("terminal.get", json!({"terminal": "sh"})).await;
        if g.get("running_command").is_none() && g["last_command"]["id"] == forged {
            e = p.call_raw("terminal.command", json!({"terminal": "sh", "command": "true"})).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(e["error"]["data"]["kind"], "busy", "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("in front of its shell"), "{e}");
    p.call("terminal.keys", json!({"terminal": "sh", "keys": ["ctrl+c"]})).await;

    // The shell itself ends first: reason exit, with the shell's own code.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "exit 7"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!((w["reason"].clone(), w["finished"].clone(), w["exit_code"].clone()), (json!("exit"), json!(false), json!(7)), "{w}");

    // The CLI: rgn run --in waits for the command and exits with its code; --bg prints a run id
    // rgn wait takes.
    integrated_bash(&mut p, "cli").await;
    let o = s.cli(&["run", "--in", "cli", "--", "sh", "-c", "exit 5"]);
    assert_eq!(o.status.code(), Some(5), "{}", String::from_utf8_lossy(&o.stderr));
    let o = s.cli(&["run", "--in", "cli", "--bg", "--", "sleep", "0.3"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let started: Value = serde_json::from_slice(&o.stdout).unwrap();
    let id = started["run"].as_str().unwrap().to_string();
    assert!(id.ends_with("#2"), "{started}");
    let o = s.cli(&["wait", &id, "--exit-code", "--timeout", "20"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stdout));
    let w: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((w["reason"].clone(), w["finished"].clone(), w["command"].clone()), (json!("command"), json!(true), json!(2)), "{w}");
    p.call("terminal.command", json!({"terminal": "cli", "command": "sleep 0.5; false"})).await;
    let o = s.cli(&["wait", "cli", "--command", "--exit-code", "--timeout", "20"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stdout));
}

/// Command marks are read with agent signals off too (they are not an agent signal), and a command
/// in flight is still waited for after a core restart.
#[tokio::test(flavor = "multi_thread")]
async fn a21_command_marks_without_agent_signals_and_across_a_restart() {
    let s = Server::new();
    s.write_config("agent_signals = false\n");
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    integrated_bash(&mut p, "sh").await;
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "(exit 4)"})).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!((w["reason"].clone(), w["exit_code"].clone()), (json!("command"), json!(4)), "{w}");
    // A command in flight across a core restart: the new core still knows its id and sees it end.
    let c = p.call("terminal.command", json!({"terminal": "sh", "command": "sleep 2; (exit 6)"})).await;
    for _ in 0..50 {
        if p.call("terminal.get", json!({"terminal": "sh"})).await["running_command"]["id"] == c["command"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(p);
    let out = s.cli(&["server", "restart"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    s.remember(&serde_json::from_slice(&out.stdout).unwrap());
    let mut p = Plain::unix(&s.socket()).await;
    let w = p.call("terminal.wait", json!({"terminal": "sh", "command": c["command"], "timeout": 20})).await;
    assert_eq!((w["reason"].clone(), w["exit_code"].clone(), w["command"].clone()), (json!("command"), json!(6), json!(2)), "{w}");
}

/// terminal.paths (additive, feature `terminal_paths`, docs/file-links.md): whether paths a terminal
/// printed exist where it runs. Relative paths follow the foreground shell's folder, `~` is the core's
/// home, `..` is cleaned; a missing path, one the core's user cannot reach and one that cannot be
/// resolved all answer "missing"; the call's size is capped and its rate limited.
#[tokio::test(flavor = "multi_thread")]
async fn a22_paths_say_what_exists_where_the_terminal_runs() {
    let (s, mut p) = plain().await;
    let hello = p.call("hello", hello_params()).await;
    assert!(hello["features"].as_array().unwrap().iter().any(|f| f == "terminal_paths"), "{hello}");
    let work = s.work();
    std::fs::create_dir_all(work.join("dir with space/sub")).unwrap();
    std::fs::write(work.join("dir with space/a.txt"), "x").unwrap();
    std::fs::create_dir_all(work.join("locked/inner")).unwrap();
    std::fs::write(work.join("locked/inner/f"), "x").unwrap();
    let home = s.root.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    p.call("terminal.run", json!({"argv": ["sh"], "name": "sh", "cwd": work.join("dir with space")})).await;
    let asked = json!(["a.txt", "./sub", "../dir with space/a.txt", "~/notes", "/nope/x", "~nobody/x", "a.txt/../a.txt", "locked/inner/f"]);
    let mut r = Value::Null;
    for _ in 0..60 {
        r = p.call_raw("terminal.paths", json!({"terminal": "sh", "paths": asked})).await;
        if r["result"]["cwd"].as_str().is_some_and(|c| c.ends_with("dir with space")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let r = r["result"].clone();
    assert!(r["user"].as_str().is_some_and(|u| !u.is_empty()), "{r}");
    assert!(r["host"].as_str().is_some_and(|h| !h.is_empty()), "{r}");
    let e = r["entries"].as_array().unwrap();
    assert_eq!(e.len(), 8, "{r}");
    let dir = work.join("dir with space");
    let at = |i: usize| (e[i]["path"].clone(), e[i]["abs"].clone(), e[i]["exists"].clone(), e[i]["kind"].clone());
    assert_eq!(at(0), (json!("a.txt"), json!(dir.join("a.txt")), json!(true), json!("file")));
    assert_eq!(at(1), (json!("./sub"), json!(dir.join("sub")), json!(true), json!("dir")));
    assert_eq!(at(2), (json!("../dir with space/a.txt"), json!(dir.join("a.txt")), json!(true), json!("file")));
    assert_eq!(at(3), (json!("~/notes"), json!(home.join("notes")), json!(true), json!("dir")));
    assert_eq!(at(4), (json!("/nope/x"), json!("/nope/x"), json!(false), json!("")));
    assert_eq!(at(5), (json!("~nobody/x"), json!(""), json!(false), json!("")));
    assert_eq!(at(6).2, json!(true), "`..` after a file is cleaned like a shell's cd: {r}");
    assert_eq!(at(7).2, json!(false), "relative to the shell's folder, not the start of the work tree: {r}");
    // A folder the core's user cannot enter hides what is inside it (root reads everything: skipped).
    let locked = work.join("locked");
    std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    let readable = std::fs::metadata(locked.join("inner/f")).is_ok();
    let r = p.call("terminal.paths", json!({"terminal": "sh", "paths": [locked.join("inner/f")]})).await;
    std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    if !readable {
        assert_eq!(r["entries"][0]["exists"], false, "{r}");
    }
    // Limits: too many paths, an empty one, and a NUL are refused as invalid; an unknown terminal is not found.
    let many: Vec<String> = (0..65).map(|i| format!("/{i}")).collect();
    let e = p.call_raw("terminal.paths", json!({"terminal": "sh", "paths": many})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
    let e = p.call_raw("terminal.paths", json!({"terminal": "sh", "paths": [""]})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
    let e = p.call_raw("terminal.paths", json!({"terminal": "sh", "paths": ["a\u{0}b"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
    let e = p.call_raw("terminal.paths", json!({"terminal": "t999", "paths": ["/"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "not_found", "{e}");
    // The rate limit: a burst past 20 calls in a second is told to wait (`unavailable`).
    let mut refused = 0;
    for _ in 0..40 {
        let e = p.call_raw("terminal.paths", json!({"terminal": "sh", "paths": ["/"]})).await;
        if e["error"]["data"]["kind"] == "unavailable" {
            refused += 1;
        }
    }
    assert!(refused > 0, "40 calls at once are not all answered");
}

/// file.list (docs/file-manager.md): a folder's entries as the core's user sees them, folders first, paged,
/// links described by what they point to, and the limits refused.
#[tokio::test(flavor = "multi_thread")]
async fn a23_file_list_pages_a_folder_where_the_core_runs() {
    use std::os::unix::fs::PermissionsExt;
    let (s, mut p) = plain().await;
    let hello = p.call("hello", hello_params()).await;
    assert!(hello["features"].as_array().unwrap().iter().any(|f| f == "file_list"), "{hello}");
    let work = s.work().join("browse");
    std::fs::create_dir_all(work.join("Sub dir")).unwrap();
    std::fs::create_dir_all(work.join("alpha")).unwrap();
    std::fs::write(work.join("b.txt"), "hello").unwrap();
    std::fs::write(work.join("A.md"), "# a").unwrap();
    std::fs::write(work.join("run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(work.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(work.join("tab\there"), "").unwrap();
    std::os::unix::fs::symlink(work.join("alpha"), work.join("to-alpha")).unwrap();
    std::os::unix::fs::symlink("/nonexistent/secret/path", work.join("dangling")).unwrap();
    let fifo = std::ffi::CString::new(work.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let r = p.call("file.list", json!({"path": work})).await;
    assert_eq!(r["path"], json!(work), "{r}");
    assert_eq!(r["parent"], json!(s.work()), "{r}");
    assert_eq!(r["truncated"], false);
    assert_eq!(r["next"], Value::Null, "one page: {r}");
    let names: Vec<&str> = r["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "Sub dir", "to-alpha", "A.md", "b.txt", "dangling", "pipe", "run.sh", "tab\there"], "folders first, then names ignoring case");
    let get = |n: &str| r["entries"].as_array().unwrap().iter().find(|e| e["name"] == n).unwrap().clone();
    assert_eq!((get("b.txt")["kind"].clone(), get("b.txt")["size"].clone()), (json!("file"), json!(5)));
    assert!(get("b.txt")["mtime_ms"].as_u64().unwrap() > 1_600_000_000_000);
    assert_eq!(get("b.txt")["exec"], false);
    assert_eq!((get("run.sh")["exec"].clone(), get("run.sh")["mode"].clone()), (json!(true), json!("rwxr-xr-x")));
    assert_eq!((get("to-alpha")["kind"].clone(), get("to-alpha")["target"].clone()), (json!("symlink"), json!("dir")));
    // A link is described by what it points to, never by its text.
    assert_eq!((get("dangling")["kind"].clone(), get("dangling")["target"].clone()), (json!("symlink"), json!("")));
    assert!(!r.to_string().contains("nonexistent"), "a link's text is not given: {r}");
    assert_eq!(get("pipe")["kind"], "other", "a FIFO is listed, never opened");
    // `~` is the core's home; `.` and `..` are cleaned.
    let home = s.root.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    let r = p.call("file.list", json!({"path": "~"})).await;
    assert_eq!(r["path"], json!(home), "{r}");
    assert!(r["entries"].as_array().unwrap().iter().any(|e| e["name"] == "notes"), "{r}");
    let r = p.call("file.list", json!({"path": format!("{}/alpha/../.", work.display())})).await;
    assert_eq!(r["path"], json!(work));
    // Pages: 1200 entries, 500 a page at most, continued after the cursor with nothing twice or missed.
    let big = s.work().join("big");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..1200 {
        std::fs::write(big.join(format!("f{i:04}")), "").unwrap();
    }
    let mut seen = Vec::new();
    let mut cursor = Value::Null;
    let mut pages = 0;
    loop {
        let r = p.call("file.list", json!({"path": big, "cursor": cursor, "limit": 1000})).await;
        let e = r["entries"].as_array().unwrap();
        assert!(e.len() <= 500, "a page is at most 500 entries");
        assert_eq!(r["total"], 1200);
        seen.extend(e.iter().map(|e| e["name"].as_str().unwrap().to_string()));
        pages += 1;
        cursor = r["next"].clone();
        if cursor.is_null() {
            break;
        }
        assert!(pages < 10);
    }
    assert_eq!(pages, 3);
    assert_eq!(seen.len(), 1200);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "in order, nothing twice");
    let r = p.call("file.list", json!({"path": big})).await;
    assert_eq!(r["entries"].as_array().unwrap().len(), 200, "the default page");
    // Errors: missing, a file, a folder the core's user cannot read (root reads everything: skipped).
    let e = p.call_raw("file.list", json!({"path": work.join("nope")})).await;
    assert_eq!(e["error"]["data"]["kind"], "not_found", "{e}");
    let e = p.call_raw("file.list", json!({"path": work.join("b.txt")})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{e}");
    let locked = s.work().join("locked");
    std::fs::create_dir_all(locked.join("inner")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let e = p.call_raw("file.list", json!({"path": locked})).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !readable {
        assert_eq!(e["error"]["data"]["kind"], "denied", "{e}");
    }
    // Limits: a relative path, an empty one, a NUL, one too long, a bad cursor, a zero limit.
    for bad in [json!({"path": "rel/x"}), json!({"path": ""}), json!({"path": "/a\u{0}b"}), json!({"path": format!("/{}", "x".repeat(4096))}),
        json!({"path": work, "cursor": "nope"}), json!({"path": work, "limit": 0}), json!({})] {
        let e = p.call_raw("file.list", bad.clone()).await;
        assert_eq!(e["error"]["data"]["kind"], "invalid_params", "{bad}: {e}");
    }
    let e = p.call_raw("file.list", json!({"path": "/", "on": "no-such-machine"})).await;
    assert_eq!(e["error"]["data"]["kind"], "machine_unknown", "{e}");
    // The rate limit: a burst past 20 calls in a second is told to wait (`unavailable`).
    let mut refused = 0;
    for _ in 0..40 {
        let e = p.call_raw("file.list", json!({"path": work})).await;
        if e["error"]["data"]["kind"] == "unavailable" {
            refused += 1;
        }
    }
    assert!(refused > 0, "40 calls at once are not all answered");
}
