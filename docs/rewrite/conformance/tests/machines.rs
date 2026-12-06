//! COMPAT.md section M: core to core. A second core (session `m2` in the same
//! scratch world) is added as a machine through a `--via` line, so this core
//! dials `regina-core connect` exactly as it would over ssh.

use regina_conformance::client::contains;
use regina_conformance::wire::*;
use regina_conformance::{Plain, T, framed_unix, golden};
use regina_conformance::server::Server;
use serde_json::{Value, json};
use std::time::Duration;

async fn two_cores() -> (Server, Plain) {
    let s = Server::new();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let r = p
        .call_raw("machine.add", json!({"via": "sh -c", "name": "loop", "session": "m2"}))
        .await;
    assert!(r.get("error").is_none(), "machine.add over a via line: {r}");
    golden::check("machines.add", &r["result"]);
    (s, p)
}

#[tokio::test(flavor = "multi_thread")]
async fn m1_run_list_read_exec_doc_on_a_machine() {
    let (s, mut p) = two_cores().await;
    let ml = p.call("machine.list", json!({})).await;
    golden::check("machines.list", &ml);
    let m = &ml["machines"][0];
    assert_eq!(m["name"], "loop");
    let far = s.session("m2");
    let far_id: Value = serde_json::from_str(&std::fs::read_to_string(far.state_dir().join("core.json")).unwrap()).unwrap();
    assert_eq!(m["id"], far_id["id"], "the machine is known by its core id");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(s.state_dir().join("machines.json")).unwrap()).unwrap();
    assert_eq!(saved[0]["name"], "loop");
    assert_eq!(saved[0]["via"], true);

    let r = p.call("terminal.run", json!({"on": "loop", "argv": ["sh", "-c", "echo far-$((7*6)); exec sleep 600"], "name": "far"})).await;
    assert_eq!(r["address"], "loop/t1", "addresses on a machine are machine/tN");
    let list = p.call("terminal.list", json!({})).await;
    assert!(list["terminals"].as_array().unwrap().iter().any(|t| t["address"] == "loop/t1"), "{list}");
    let mut seen = false;
    for _ in 0..100 {
        let rd = p.call("terminal.read", json!({"terminal": "loop/far"})).await;
        if rd["text"].as_str().unwrap_or_default().contains("far-42") {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(seen, "read through the machine");
    let x = p.call("machine.exec", json!({"on": "loop", "line": "printf %s \"$REGINA_SESSION\""})).await;
    assert_eq!(x["code"], 0);
    let w = p.call("doc.set", json!({"on": "loop", "name": "app-layout", "value": {"spaces": []}, "version": 0})).await;
    assert_eq!(w["version"], 1);
    let g = p.call("doc.get", json!({"on": "loop", "name": "app-layout"})).await;
    assert_eq!(g["version"], 1);
    let mut fp = Plain::unix(&far.socket()).await;
    assert_eq!(fp.call("doc.get", json!({"name": "app-layout"})).await["version"], 1, "the document lives there");
    let cl = fp.call("server.clients", json!({})).await;
    assert!(cl.to_string().contains("\"core\""), "the dialing core shows as a core client: {cl}");

    let e = p.call_raw("terminal.get", json!({"terminal": "nowhere/t1"})).await;
    assert_eq!(e["error"]["data"]["kind"], "machine_unknown");
    let e = p.call_raw("terminal.run", json!({"on": "nowhere", "argv": ["true"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "machine_unknown");

    // Forgetting the machine leaves its terminals running there.
    p.call("machine.rm", json!({"machine": "loop"})).await;
    let there = fp.call("terminal.get", json!({"terminal": "t1"})).await;
    assert_eq!(there["state"], "live");
}

#[tokio::test(flavor = "multi_thread")]
async fn m2_relayed_attach_and_events() {
    let (s, mut p) = two_cores().await;
    let mut sub = Plain::unix(&s.socket()).await;
    sub.call("events.subscribe", json!({})).await;
    p.call("terminal.run", json!({"on": "loop", "argv": ["sh"], "name": "rel", "env": {"PS1": "$ "}})).await;
    let mut created = None;
    while created.is_none() {
        let n = sub.next_line(T).await.expect("events");
        if n["params"]["type"] == "created" && n["params"]["terminal"] == "loop/t1" {
            created = Some(n);
        }
    }
    let f = framed_unix(&s.socket(), json!({"framed": true, "client": "conformance"})).await;
    let a = f.call("terminal.attach", json!({"terminal": "loop/rel", "cols": 80, "rows": 24, "deferred_history": true})).await;
    golden::check("machines.attach_reply", &a);
    assert_eq!(a["terminal"]["address"], "loop/t1");
    let ch = a["channel"].as_u64().unwrap() as u32;
    f.data_until(ch, b"$ ", T).await.expect("prompt through the relay");
    f.send(ch, INPUT_SEQ, &input_seq(1, b"echo relay-$((9+9))\r"));
    let got = f.data_until(ch, b"relay-18", T).await.expect("relayed round trip");
    assert!(contains(&got, b"relay-18"));
    f.frame_where(T, |fr| fr.channel == ch && fr.kind == PTY_STATE && regina_conformance::wire::pty_state(&fr.payload).is_some_and(|(_, a)| a >= 1))
        .await
        .expect("acks are translated back to the client's numbers");
    f.send(ch, RESIZE, &resize(90, 30));
    f.send(ch, INPUT_SEQ, &input_seq(2, b"stty size\r"));
    f.data_until(ch, b"30 90", T).await.expect("resize through the relay");
    f.send(ch, INPUT_SEQ, &input_seq(3, b"exit 4\r"));
    let c = f.frame(ch, CLOSE, T).await.expect("CLOSE through the relay");
    let reason: Value = serde_json::from_slice(&c.payload).unwrap();
    assert_eq!(reason["reason"], "exited");
    assert_eq!(reason["exit_code"], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn m3_forward_reaches_a_port_on_the_machine() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_s, mut p) = two_cores().await;
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port();
    let fw = p.call("forward.add", json!({"on": "loop", "port": port, "host": "127.0.0.1"})).await;
    golden::check("machines.forward_add", &fw);
    let local = fw["local"].as_u64().unwrap() as u16;
    assert_ne!(local, port, "the same number is taken here, so another port");
    assert_eq!(fw["url"], format!("http://127.0.0.1:{local}"));
    let accept = tokio::spawn(async move {
        let (mut c, _) = target.accept().await.unwrap();
        let mut buf = [0u8; 5];
        c.read_exact(&mut buf).await.unwrap();
        c.write_all(b"pong!").await.unwrap();
        buf
    });
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.unwrap();
    c.write_all(b"ping!").await.unwrap();
    let mut back = [0u8; 5];
    tokio::time::timeout(T, c.read_exact(&mut back)).await.unwrap().unwrap();
    assert_eq!(&back, b"pong!");
    assert_eq!(&accept.await.unwrap(), b"ping!");
    let list = p.call("forward.list", json!({})).await;
    assert_eq!(list["forwards"][0]["local"], local);
    p.call("forward.rm", json!({"local": local})).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", local)).await.is_err(), "stopped listening");
}

/// M6 across releases: a machine still on 0.1.39 sends its notes in its own
/// older shape (several joined by newlines, with the program's last lines);
/// a parent here must still hear, as the one 0.1.40 sentence, that the child
/// it started there finished. Needs `REGINA_PREVIOUS_BIN` (a 0.1.39 binary).
#[tokio::test(flavor = "multi_thread")]
async fn m4_a_previous_release_machine_tells_a_parent_here_its_child_finished() {
    let Some(old) = std::env::var_os("REGINA_PREVIOUS_BIN").map(std::path::PathBuf::from) else {
        eprintln!("skipped: set REGINA_PREVIOUS_BIN to a 0.1.39 binary");
        return;
    };
    let s = Server::new();
    s.start();
    // The via line finds only the previous release: its `rgn` (and `sh`)
    // alone on PATH, and a HOME without this server's ~/.local/bin.
    let (bin, home) = (s.root.join("prevbin"), s.root.join("prevhome"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::os::unix::fs::symlink(&old, bin.join("rgn")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
    let via = format!("env HOME={} PATH={} /bin/sh -c", home.display(), bin.display());
    let mut p = Plain::unix(&s.socket()).await;
    let r = p.call_raw("machine.add", json!({"via": via, "name": "old", "session": "m2"})).await;
    assert!(r.get("error").is_none(), "machine.add of a 0.1.39 core: {r}");
    let parent = p.call("terminal.run", json!({"argv": ["cat"], "name": "boss"})).await;
    let boss = parent["address"].as_str().unwrap().to_string();
    let child = p
        .call("terminal.run", json!({"on": "old", "argv": ["/bin/sh", "-c", "echo last-words; exit 3"], "caller": boss}))
        .await;
    let child = child["address"].as_str().unwrap().strip_prefix("old/").expect("a terminal there").to_string();
    let want = format!("<regina from=\"old/{child}\">finished: exited 3</regina>");
    let mut text = String::new();
    for _ in 0..200 {
        text = p.call("terminal.read", json!({"terminal": boss})).await["text"].as_str().unwrap_or_default().to_string();
        if text.contains(&want) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(text.contains(&want), "the parent never heard: {text:?}\n{}", s.core_log());
    assert!(!text.contains("last-words"), "nothing of the other machine's own text is typed: {text:?}");
}

/// agent.theme with `on` runs on that machine's core, which edits the files there and remembers them in
/// its own state (docs/agent-theme.md): the app never edits a far machine's files itself.
#[tokio::test(flavor = "multi_thread")]
async fn m5_agent_theme_runs_on_the_machine() {
    let (s, mut p) = two_cores().await;
    let env: std::collections::HashMap<_, _> = s.env().into_iter().collect();
    let home = std::path::PathBuf::from(&env["HOME"]);
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::write(home.join(".grok/config.toml"), "theme = \"auto\"\n").unwrap();
    let r = p.call("agent.theme", json!({"on": "loop", "scheme": "light"})).await;
    let grok = r["agents"].as_array().unwrap().iter().find(|a| a["agent"] == "grok").cloned().unwrap();
    assert_eq!((grok["status"].as_str(), grok["value"].as_str()), (Some("set"), Some("grokday")), "{r}");
    let far = s.session("m2");
    assert!(far.state_dir().join("agent-theme.json").is_file(), "the far core remembers what it wrote");
    assert!(!s.state_dir().join("agent-theme.json").exists(), "this core wrote nothing");
    p.call("agent.theme", json!({"on": "loop", "restore": true})).await;
    assert_eq!(std::fs::read_to_string(home.join(".grok/config.toml")).unwrap(), "theme = \"auto\"\n");
    let e = p.call_raw("agent.theme", json!({"on": "nowhere", "scheme": "dark"})).await;
    assert_eq!(e["error"]["data"]["kind"], "machine_unknown");
}
