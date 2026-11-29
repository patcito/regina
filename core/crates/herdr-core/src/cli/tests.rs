use super::*;
use clap::CommandFactory;

fn parsed(args: &[&str]) -> Cmd {
    Cli::try_parse_from([&["hc"], args].concat()).unwrap().cmd.unwrap()
}

#[test]
fn the_picker_orders_by_last_change_by_what_needs_you_and_by_name() {
    let t = |address: &str, name: &str, state: Option<&str>, ms: u64| {
        let status = state.map(|s| serde_json::json!({"state": s}));
        serde_json::json!({"address": address, "name": name, "state": "live", "created_ms": 1,
            "status": status, "status_ms": state.map(|_| ms)})
    };
    let all = [
        t("t1", "web", Some("working"), 30),
        t("t2", "api", Some("done"), 20),
        t("t3", "shell", None, 0),
        t("t4", "Docs", Some("blocked"), 10),
        t("t5", "cli", Some("idle"), 40),
    ];
    let orders: Vec<(&str, String)> = orders(&all)
        .into_iter()
        .map(|(name, ts)| (name, ts.iter().map(|t| t["address"].as_str().unwrap()).collect::<Vec<_>>().join(" ")))
        .collect();
    assert_eq!(
        orders,
        [("recent", "t5 t1 t2 t4 t3".into()), ("status", "t4 t1 t5 t2 t3".into()), ("name", "t2 t5 t4 t3 t1".into())]
    );
}

#[test]
fn picker_rows_narrower_than_the_headings_list_without_a_header() {
    let t = serde_json::json!({"address": "t1", "argv": ["pi"], "cwd": "/a"});
    assert_eq!(items(&[t], false).len(), 1);
}

#[test]
fn rows_say_where_a_terminal_lives_else_its_folder_and_no_other_labels() {
    let t = |extra: Value| {
        let mut t = serde_json::json!({"address": "t1", "argv": ["pi"], "cwd": "/a/bliss", "state": "live"});
        t.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let item = items(&[t], false).remove(0);
        (picker::plain(&item.rest), item.short)
    };
    let labels = serde_json::json!({"where": "herdr-core / review", "herdr.tab": "tab3", "ws": "x9"});
    let (rest, short) = t(serde_json::json!({"labels": labels, "name": "rev"}));
    assert_eq!(short, "rev \u{b7} herdr-core / review");
    assert!(
        rest.contains("herdr-core / review")
            && !rest.contains("bliss")
            && !rest.contains("x9")
            && !rest.contains("tab3"),
        "{rest}"
    );
    assert_eq!(t(serde_json::json!({"labels": {"ws": "x9"}})).1, "pi \u{b7} bliss");
}

#[test]
fn human_folders_follow_the_foreground_but_json_keeps_the_launch_folder() {
    for foreground in [json!({"cwd": "/current/work"}), json!({"cwd": null}), Value::Null] {
        let t = json!({"address": "t1", "argv": ["bash"], "cwd": "/launch/start", "foreground": foreground});
        let original = t.clone();
        let cwd = if foreground["cwd"].is_string() { "/current/work" } else { "/launch/start" };
        assert_eq!(folder(&t), cwd.rsplit('/').next().unwrap());
        assert!(picker::plain(&items(std::slice::from_ref(&t), false)[0].rest).contains(&folder(&t)));
        assert!(describe(&t).contains(&format!("  cwd: {cwd}\n")));
        assert_eq!(short(&t), json!({"address": "t1", "cwd": "/launch/start", "agent": "bash"}));
        assert_eq!(t, original, "formatting must not change the full get record");
    }
}

#[test]
fn get_keeps_an_unsent_first_message_visible_to_people() {
    let mut t = json!({"address": "t1", "argv": ["pi"], "state": "live"});
    assert!(!describe(&t).contains("first message"));
    t["first_message"] = json!({"sent": false, "reason": "output did not settle"});
    assert!(describe(&t).contains("first message NOT sent: output did not settle"));
}

#[test]
fn get_and_clients_name_each_viewer_for_people() {
    let viewer = json!({"terminal": "t1", "client": 2, "channel": 1, "kind": "app", "mode": "attach", "relay": "rohan",
        "size": [100, 30], "owns_size": true, "input": true, "focused": true, "since_ms": crate::runtime::now_ms()});
    let mut t = json!({"address": "t1", "argv": ["sh"], "state": "live", "viewers": []});
    assert!(describe(&t).ends_with("\n  viewers: -"), "{}", describe(&t));
    t["viewers"] = json!([viewer]);
    let line = "\n    client 2 (app) attach 100x30, owns size, focused, via rohan for 0s";
    assert!(describe(&t).ends_with(line), "{}", describe(&t));
    assert!(!describe(&json!({"address": "t1"})).contains("viewers"), "an older core says nothing about them");
    let clients = json!({"clients": [{"id": 2, "kind": "app", "transport": "local", "machine": null,
        "subscriptions": 1, "viewers": [viewer]}, {"id": 3, "kind": null, "transport": "quic", "machine": "rohan",
        "subscriptions": 0, "viewers": []}]});
    let table = clients_table(&clients);
    assert_eq!(
        table,
        "client 2 app over local, 1 event subscription\n  t1 client 2 (app) attach 100x30, owns size, focused, via rohan for 0s\nclient 3 (unnamed) over quic from rohan"
    );
    assert_eq!(clients_table(&json!({"clients": []})), "no clients connected");
    // What a client or another machine said is printed without its control characters.
    let hostile = json!({"clients": [{"id": 4, "kind": "\u{1b}]0;x\u{7}", "transport": "tcp", "machine": "m\u{1b}[2J",
        "subscriptions": 0, "viewers": [{"terminal": "t\u{9b}1", "client": 4, "channel": 1, "kind": "a\u{1b}b",
        "mode": "attach", "relay": "r\u{7}", "size": [1, 1], "owns_size": null, "focused": false}]}]});
    let table = clients_table(&hostile);
    assert!(!table.chars().any(|c| c.is_control() && c != '\n'), "{table:?}");
    assert!(
        table.contains("client 4 ?]0;x? over tcp from m?[2J")
            && table.contains("  t?1 client 4 (a?b) attach 1x1, via r?"),
        "{table}"
    );
}

#[test]
fn get_methods_and_process_read_for_people() {
    let api = json!({"terminal": "t1", "kind": "terminal",
        "methods": [{"name": "terminal.process", "description": "What runs in it."}],
        "events": [{"type": "size", "description": "its size changed"}]});
    assert_eq!(
        describe_api(&api),
        "t1 (terminal)\nmethods (rgn call <method> '{\"terminal\":\"t1\"}'):\n  terminal.process     What runs in it.\nevents (rgn events --terminal t1):\n  size                 its size changed"
    );
    let live = json!({"child": {"pid": 7, "name": "zsh", "cwd": "/w"}, "foreground": {"pid": 9, "name": "nvim", "cwd": "/w"},
        "tree": [{"pid": 7, "ppid": 1, "name": "zsh"}, {"pid": 9, "ppid": 7, "name": "nvim"}], "exit": null});
    assert_eq!(
        describe_process(&live),
        "child: zsh (pid 7) in /w\nforeground: nvim (pid 9) in /w\ntree:\n  7 zsh (parent 1)\n  9 nvim (parent 7)"
    );
    let ended = json!({"child": null, "tree": [], "exit": {"reason": "exited", "exit_code": 3, "signal": null}});
    assert_eq!(describe_process(&ended), "ended: exited (exit 3)");
}

#[test]
fn every_api_method_has_a_command_or_is_api_only() {
    Cli::command().debug_assert();
    for method in crate::api::METHOD_NAMES {
        let covered = COMMANDS.iter().any(|(_, m)| m == method) || API_ONLY.contains(method);
        assert!(covered, "{method} has no command and is not marked API-only");
    }
    for (command, _) in COMMANDS {
        let mut cmd = Cli::command();
        for word in command.split(' ') {
            cmd = cmd.find_subcommand(word).unwrap_or_else(|| panic!("no command `{command}`")).clone();
        }
    }
}

#[test]
fn a_command_line_becomes_the_api_request() {
    let Cmd::Send(p) = parsed(&["send", "t3", "hi there", "--if", "idle", "--wait", "--timeout", "2.5"]) else {
        panic!()
    };
    let want = json!({"terminal": "t3", "text": "hi there", "if": "idle", "force": false, "wait": true, "timeout": 2.5, "caller": null});
    assert_eq!(to(&p), want);
    assert!(serde_json::from_value::<SendParams>(want).is_ok(), "and the API reads it back");

    let Cmd::Wait(p) = parsed(&["wait", "t3", "--output", "ready"]) else { panic!() };
    assert_eq!(to(&p)["output"], "ready");

    let Cmd::Run(p) = parsed(&["run", "--label", "a=1", "--label", "b=x=y", "--label", "a=2", "sh", "-c", "true"])
    else {
        panic!()
    };
    assert_eq!(to(&p)["labels"], json!({"a": "2", "b": "x=y"}), "an object; values may hold =; the last repeat wins");
    assert_eq!(to(&p)["argv"], json!(["sh", "-c", "true"]));
}

#[test]
fn a_wait_prints_what_happened() {
    let one = |reason: &str| json!({"terminal": "t1", "ended": reason != "timeout", "reason": reason, "status": "working", "turn": 2, "exit_code": 42, "children": []});
    assert!(describe_wait(&one("timeout")).starts_with("t1 still running: working"));
    assert!(describe_wait(&one("exit")).starts_with("t1 exited (exit 42"));
    let all = json!({"terminal": "t0", "reason": "children", "children": [one("exit")]});
    assert!(describe_wait(&all).starts_with("t1 exited"));
    let none = json!({"terminal": "t0", "reason": "children", "children": []});
    assert_eq!(describe_wait(&none), "no children are working");
    let message = json!({"terminal": "t0", "reason": "message", "from": "t2", "children": []});
    assert!(describe_wait(&message).contains("t2"), "{}", describe_wait(&message));
    let mut interrupted = one("message");
    interrupted["ended"] = false.into();
    interrupted["from"] = "t1".into();
    assert_eq!(
        describe_wait(&interrupted),
        "a message from t1 (already in your input)\nt1 still running: working, turn 2 (wait again to keep waiting)"
    );
}

#[test]
fn older_compares_versions_as_numbers() {
    assert!(older("hc 0.1.9", "hc 0.2.0") && older("hc 0.2.0", "hc 0.10.0"));
    assert!(!older("hc 0.2.0", "hc 0.2.0") && !older("hc 0.10.0", "hc 0.9.9") && !older("hc dev", "hc 0.2.0"));
}

#[test]
fn labels_need_a_key() {
    assert!(Cli::try_parse_from(["hc", "label", "t1", "nokey"]).is_err());
    assert!(Cli::try_parse_from(["hc", "label", "t1", "=v"]).is_err());
    let Cmd::Label(p) = parsed(&["label", "t1", "gone="]) else { panic!() };
    assert_eq!(to(&p)["labels"], json!({"gone": ""}), "an empty value removes it");
}

#[test]
fn connect_counts_the_plain_lines_the_core_answers() {
    for (line, answered, last) in [
        (r#"{"jsonrpc":"2.0","id":1,"method":"doc.get"}"#, true, false),
        (r#"{"jsonrpc":"2.0","id":null,"method":"doc.get"}"#, true, false),
        (r#"{"jsonrpc":"2.0","method":"doc.get"}"#, false, false),
        (r#"{"foo":1}"#, true, false),
        ("[1,2]", true, false),
        ("not json", true, false),
        (" \r", false, false),
        (r#"{"id":1,"method":"events.subscribe","params":{}}"#, true, true),
        (r#"{"id":1,"method":"hello","params":{"framed":true}}"#, true, true),
        (r#"{"id":1,"method":"hello","params":{"framed":false}}"#, true, false),
    ] {
        assert_eq!(plain_line(format!("{line}\n").as_bytes()), (answered, last), "{line}");
    }
}

#[test]
fn an_html_read_from_a_core_without_format_is_escaped_here() {
    use crate::api::ReadFormat;
    let old = || serde_json::json!({"text": "<script>alert(1)</script> & \x1b]0;x\x07", "complete": true});
    let mut r = old();
    assert!(from_older_core(&mut r, ReadFormat::Html));
    assert_eq!(r["format"], "html");
    let html = r["text"].as_str().unwrap();
    assert!(html.starts_with("<pre") && !html.contains("<script>"), "{html}");
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; "), "{html}");
    let mut r = old();
    assert!(from_older_core(&mut r, ReadFormat::Ansi) && r["text"] == old()["text"], "plain text is ANSI already");
    let mut r = old();
    assert!(!from_older_core(&mut r, ReadFormat::Text) && r["format"].is_null(), "text reads unchanged");
    let mut new = serde_json::json!({"text": "<pre>ok</pre>", "format": "html"});
    assert!(!from_older_core(&mut new, ReadFormat::Html) && new["text"] == "<pre>ok</pre>");
}

#[test]
fn whoami_reads_ssh_connection_and_names_each_hop() {
    assert_eq!(
        server::ssh_connection("10.0.0.9 5555 fe80::1 22"),
        Some(serde_json::json!({"from": "10.0.0.9:5555", "to": "[fe80::1]:22"}))
    );
    assert_eq!(server::ssh_connection("garbage"), None);
    let hop = |v: serde_json::Value| server::hop(&v);
    assert_eq!(hop(serde_json::json!({"kind": "local", "addr": "/run/x.sock"})), "this machine's socket /run/x.sock");
    assert_eq!(
        hop(serde_json::json!({"kind": "ssh", "machine": "vps", "target": "can@vps", "session": "w"})),
        "ssh to can@vps (vps), session w"
    );
    assert_eq!(
        hop(serde_json::json!({"kind": "quic", "machine": "vps", "addr": "100.64.0.7:7777", "cert_sha256": "ab"})),
        "QUIC to 100.64.0.7:7777 (vps), certificate sha256 ab"
    );
}

#[test]
fn cp_sides_name_machines_as_scp_and_drives_only_where_there_are_drives() {
    let none = |_: &str| false;
    let r = |m: &str| m == "r";
    let on = |text: &str, drives: bool, known: &dyn Fn(&str) -> bool| {
        let at = side(text, drives, known);
        (at.on, at.path)
    };
    assert_eq!(on("r:/srv/x", false, &none), (Some("r".into()), "/srv/x".into()), "a one-letter alias");
    assert_eq!(on("vps:x", false, &none), (Some("vps".into()), "x".into()));
    assert_eq!(on("./a:b", false, &none), (None, "./a:b".into()));
    assert_eq!(on("C:\\x", true, &none), (None, "C:\\x".into()), "a drive");
    assert_eq!(on("r:/srv/x", true, &r), (Some("r".into()), "/srv/x".into()), "a machine called r beats the drive");
}
