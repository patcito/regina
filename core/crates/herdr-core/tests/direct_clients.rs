#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use herdr_core::quic::client::{QuicDialed, dial};
use herdr_core::wire;
use serde_json::{Value, json};

const WATCHER: &str = "watcher-secret-token-002";
const LAPTOP: &str = "laptop-secret-token-0001";
const SHARED: &str = "shared-full-access-token-03";

fn sha256(token: &str) -> String {
    herdr_core::quic::cert::cert_sha256_hex(token.as_bytes())
}

async fn call(dialed: &mut QuicDialed, id: u64, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    dialed.send.write_all(&wire::encode(0, wire::DATA, request.to_string().as_bytes())).await.unwrap();
    loop {
        let (channel, kind, payload) = wire::read_frame(&mut dialed.recv).await.unwrap().unwrap();
        let reply: Value = serde_json::from_slice(&payload).unwrap_or_default();
        if channel == 0 && kind == wire::DATA && reply["id"] == id {
            return reply;
        }
    }
}

#[tokio::test]
async fn a_read_only_key_watches_a_terminal_but_never_types_in_it() {
    let s = Session::new();
    std::fs::create_dir_all(s.root.join("config/herdr-core")).unwrap();
    std::fs::write(
        s.root.join("config/herdr-core/config.toml"),
        format!(
            "quic_listen = \"127.0.0.1:0\"\nquic_auth_token = \"{SHARED}\"\n\
             [[quic_clients]]\nname = \"watcher\"\ntoken_sha256 = \"{}\"\nread_only = true\n\
             [[quic_clients]]\nname = \"laptop\"\ntoken_sha256 = \"{}\"\n",
            sha256(WATCHER),
            sha256(LAPTOP)
        ),
    )
    .unwrap();
    let t = run(&s, &["sh", "-c", "while read l; do echo got-$l; done"]);
    let hello = s.connect().call(1, "hello", json!({}))["result"].clone();
    assert!(hello.get("client").is_none(), "a local connection is no direct client: {hello}");
    let (addr, pin) = (hello["quic_addr"].as_str().unwrap(), hello["quic_cert_sha256"].as_str().unwrap());

    let mut watcher = dial(addr, pin, WATCHER, json!({"framed": true})).await.unwrap();
    assert_eq!(watcher.hello["client"], json!({"name": "watcher", "read_only": true}));
    let attached = call(&mut watcher, 2, "terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    let channel = attached["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{attached}")) as u32;
    watcher.send.write_all(&wire::encode(channel, wire::DATA, b"typed\r")).await.unwrap();
    let sent = call(&mut watcher, 3, "terminal.send", json!({"terminal": t, "text": "sent"})).await;
    assert_eq!(sent["error"]["data"]["kind"], "forbidden", "{sent}");
    let exec = call(&mut watcher, 4, "machine.exec", json!({"argv": ["true"]})).await;
    assert_eq!(exec["error"]["data"]["kind"], "forbidden", "{exec}");
    // The shared full-access token sits in config.toml: a watcher must not read it.
    let config = s.root.join("config/herdr-core/config.toml").display().to_string();
    let read = call(&mut watcher, 5, "file.read", json!({"path": config})).await;
    assert_eq!(read["error"]["data"]["kind"], "forbidden", "{read}");
    assert!(!read.to_string().contains(SHARED));

    let mut laptop = dial(addr, pin, LAPTOP, json!({"framed": true})).await.unwrap();
    assert_eq!(laptop.hello["client"], json!({"name": "laptop", "read_only": false}));
    let sent = call(&mut laptop, 2, "terminal.send", json!({"terminal": t, "text": "hello"})).await;
    assert!(sent["result"].is_object(), "{sent}");
    let mut screen = String::new();
    for _ in 0..100 {
        screen = text(&s, &t);
        if screen.contains("got-hello") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(screen.contains("got-hello"), "{screen}");
    assert!(!screen.contains("typed") && !screen.contains("sent"), "the watcher typed: {screen}");
    assert!(dial(addr, pin, "an-unknown-token-00000003", json!({"framed": true})).await.is_err());
}
