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

/// A loopback server that answers every connection: it echoes what it reads.
async fn echo_server() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = c.read(&mut buf).await {
                    if n == 0 || c.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

/// One round trip through a forward's local port.
async fn round_trip(local: u16, what: &[u8]) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.map_err(|e| e.to_string())?;
    c.write_all(what).await.map_err(|e| e.to_string())?;
    let mut back = vec![0u8; what.len()];
    tokio::time::timeout(T, c.read_exact(&mut back)).await.map_err(|_| "timeout".to_string())?.map_err(|e| e.to_string())?;
    (back == what).then_some(()).ok_or_else(|| "different bytes".into())
}

async fn forwards(p: &mut Plain) -> Vec<Value> {
    p.call("forward.list", json!({})).await["forwards"].as_array().cloned().unwrap_or_default()
}

/// Polls forward.list until the forward on `local` is in `state`.
async fn forward_state(s: &Server, local: u64, state: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        let mut p = Plain::unix(&s.socket()).await;
        if let Some(f) = forwards(&mut p).await.into_iter().find(|f| f["local"] == local) {
            if f["state"] == state {
                return f;
            }
            last = f;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("forward {local} never {state}: {last}");
}

/// M8 with `forward_persist`: a forward is saved (0600, loopback only), made again on the same local
/// port after a core restart, keeps listening while the line is down and serves again after the
/// redial (an open connection ends cleanly), waits as `failed` while its port is taken and binds
/// once it is free; `persist:false` forwards are not saved; a damaged, tampered or non-loopback
/// file restores nothing it should not; removing the machine drops its saved forwards.
#[tokio::test(flavor = "multi_thread")]
async fn m6_saved_forwards_come_back() {
    let (s, mut p) = two_cores().await;
    let h = p.call("hello", regina_conformance::hello_params()).await;
    assert!(h["features"].as_array().unwrap().iter().any(|f| f == "forward_persist"), "{h}");
    let (port, port2) = (echo_server().await, echo_server().await);
    // The temporary one first: the saved one's write must still leave it out.
    let tmp = p.call("forward.add", json!({"on": "loop", "port": port2, "persist": false})).await;
    assert_eq!(tmp["persist"], false);
    let tmp_local = tmp["local"].as_u64().unwrap();
    let fw = p.call("forward.add", json!({"on": "loop", "port": port})).await;
    assert_eq!((fw["persist"].clone(), fw["state"].clone()), (json!(true), json!("active")), "{fw}");
    let local = fw["local"].as_u64().unwrap();
    let file = s.state_dir().join("forwards.json");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["forwards"].as_array().unwrap().len(), 1, "only the saved one: {saved}");
    assert_eq!((saved["forwards"][0]["local"].clone(), saved["forwards"][0]["local_addr"].clone()), (json!(local), json!("127.0.0.1")));
    let e = p.call_raw("forward.add", json!({"on": "loop", "port": port, "persist": "yes"})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params");

    // A core restart: the saved one listens on the same port again, the other one is gone.
    drop(p);
    let out = s.cli(&["server", "restart"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    s.remember(&serde_json::from_slice(&out.stdout).unwrap());
    let f = forward_state(&s, local, "active").await;
    assert_eq!((f["persist"].clone(), f["port"].clone(), f["machine"].clone()), (json!(true), json!(port), json!("loop")), "{f}");
    let mut p = Plain::unix(&s.socket()).await;
    assert!(!forwards(&mut p).await.iter().any(|f| f["local"] == tmp_local), "a persist:false forward is not made again");
    round_trip(local as u16, b"after-restart").await.unwrap();

    // The line drops (the far core stops, as on a network change): an open connection ends, the
    // listener stays bound, and after the redial a new connection works.
    let mut open = tokio::net::TcpStream::connect(("127.0.0.1", local as u16)).await.unwrap();
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        open.write_all(b"x").await.unwrap();
        let mut b = [0u8; 1];
        open.read_exact(&mut b).await.unwrap();
        s.session("m2").stop();
        let r = tokio::time::timeout(T, open.read(&mut b)).await.expect("an open connection ends, it does not hang");
        assert!(matches!(r, Ok(0) | Err(_)), "{r:?}");
    }
    let mut ok = false;
    for _ in 0..100 {
        if round_trip(local as u16, b"after-redial").await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "the forward serves again after the redial");
    forward_state(&s, local, "active").await;

    // Its port is taken when the core starts: failed with the reason, then it binds once free.
    drop(p);
    s.stop();
    let squat = std::net::TcpListener::bind(("127.0.0.1", local as u16)).unwrap();
    s.start();
    let f = forward_state(&s, local, "failed").await;
    assert!(f["reason"].as_str().unwrap().contains("in use"), "{f}");
    drop(squat);
    forward_state(&s, local, "active").await;
    round_trip(local as u16, b"after-busy").await.unwrap();

    // A damaged file restores nothing and is set aside.
    s.stop();
    std::fs::write(&file, b"{not json").unwrap();
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    assert!(forwards(&mut p).await.is_empty());
    assert!(s.state_dir().join("forwards.json.bad").exists());

    // Writable by others: ignored. A non-loopback local address: dropped. A machine id that is
    // gone: dropped, even when a machine has its old name (entries without an id match by name).
    let entry = |addr: &str, l: u64| json!({"machine": "loop", "port": port, "local_addr": addr, "local": l, "created_ms": 1});
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port() as u64;
    for (mode, body, want) in [
        (0o666, json!({"version": 1, "forwards": [entry("127.0.0.1", free)]}), 0),
        (0o600, json!({"version": 1, "forwards": [entry("0.0.0.0", free), entry("127.0.0.1", free)]}), 1),
        // Saved for another machine (its id) that had this name: not given to "loop".
        (0o600, json!({"version": 1, "forwards": [{"machine": "loop", "machine_id": "m-gone", "port": port, "local_addr": "127.0.0.1", "local": free}]}), 0),
    ] {
        drop(p);
        s.stop();
        std::fs::write(&file, body.to_string()).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        s.start();
        p = Plain::unix(&s.socket()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let fs = forwards(&mut p).await;
        assert_eq!(fs.len(), want, "mode {mode:o} {body}: {fs:?}");
        for f in &fs {
            assert_eq!(f["url"], format!("http://127.0.0.1:{free}"), "{f}");
        }
    }
    assert!(s.core_log().contains("writable by others"), "the reason is logged");
    assert!(s.core_log().contains("is not loopback"), "the reason is logged");
    assert!(s.core_log().contains("is gone"), "the reason is logged");

    // Removing the machine drops its saved forwards.
    p.call("machine.rm", json!({"machine": "loop"})).await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["forwards"], json!([]), "{saved}");
}

/// W7a across a hop (M3, M7): the relay negotiates `size_policy`, forwards VIEW
/// and RESIZE, and the far core sizes the PTY for the viewer in use only.
#[tokio::test(flavor = "multi_thread")]
async fn m7a_viewer_size_policy_through_the_relay() {
    const VIEW: u8 = 15;
    let (s, mut p) = two_cores().await;
    p.call("terminal.run", json!({"on": "loop", "argv": ["sh"], "name": "vs", "env": {"PS1": "$ "}})).await;
    let attach = |cols: u16, rows: u16, view: &str| {
        json!({"terminal": "loop/vs", "cols": cols, "rows": rows, "size_policy": true, "view": view})
    };
    let desk = framed_unix(&s.socket(), json!({"framed": true})).await;
    let a = desk.call("terminal.attach", attach(190, 48, "focused")).await;
    assert_eq!(a["size_policy"], true, "confirmed for the whole path: {a}");
    let d = a["channel"].as_u64().unwrap() as u32;
    desk.data_until(d, b"$ ", T).await.expect("prompt through the relay");
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let b = phone.call("terminal.attach", attach(55, 40, "visible")).await;
    let ph = b["channel"].as_u64().unwrap() as u32;
    phone.send(ph, RESIZE, &resize(50, 30));
    phone.send(ph, FOCUS, &[1]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    desk.send(d, DATA, b"stty size\r");
    desk.data_until(d, b"48 190", T).await.expect("a viewer that only looks leaves the size");
    // The desktop only on screen, the phone in front and typed into: the
    // desktop keeps its size through the hop too.
    desk.send(d, VIEW, &[1]);
    phone.send(ph, VIEW, &[2]);
    phone.send(ph, DATA, b":\r");
    tokio::time::sleep(Duration::from_millis(700)).await;
    desk.send(d, DATA, b"stty size\r");
    desk.data_until(d, b"48 190", T).await.expect("the phone never takes it from a screen showing it");
    // The desktop closes: the phone in use lays it out.
    desk.send(d, CLOSE, b"");
    phone.send(ph, VIEW, &[2]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    phone.send(ph, DATA, b"stty size\r");
    phone.data_until(ph, b"30 50", T).await.expect("the phone's size once the desktop left");
    // The desktop opens it again: it is told the phone's grid through the relay.
    let a2 = desk.call("terminal.attach", attach(190, 48, "focused")).await;
    let d2 = a2["channel"].as_u64().unwrap() as u32;
    let got = desk.frame_where(T, |fr| fr.channel == d2 && fr.kind == RESIZE && fr.payload == resize(50, 30)).await;
    assert!(got.is_some(), "the desktop was told the phone's grid through the relay");
}
