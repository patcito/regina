//! COMPAT.md section D: direct connections (QUIC and TLS over TCP): ALPN,
//! certificate pinning, the auth preamble, named and read-only keys, key
//! datagrams, per-channel streams.

use regina_conformance::client::{self, T, quic_connect, quic_framed, sha256_hex, timeout, tls_framed, tls_plain};
use regina_conformance::server::{Server, free_port, set_mode};
use regina_conformance::wire::{self, *};
use regina_conformance::{golden, spawn_sh};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::AsyncBufReadExt;

const TOKEN: &str = "conformance-shared-token-0123456789";
const NAMED: &str = "named-client-token-abcdefghijklmnop";
const READER: &str = "read-only-client-token-qrstuvwxyz";

struct Direct {
    s: Server,
    quic: String,
    tcp: String,
    pin: String,
}

fn direct_with(extra: &str, mode: u32) -> Direct {
    let s = Server::new();
    let (q, t) = (free_port(), free_port());
    s.write_config(&format!(
        "quic_listen = \"127.0.0.1:{q}\"\ntcp_listen = \"127.0.0.1:{t}\"\nquic_auth_token = \"{TOKEN}\"\n{extra}"
    ));
    set_mode(&s.config_path(), mode);
    let st = s.start();
    let pin = st["quic_cert_sha256"].as_str().expect("status names the certificate pin").to_string();
    assert_eq!(st["quic_addr"], format!("127.0.0.1:{q}"));
    Direct { s, quic: format!("127.0.0.1:{q}"), tcp: format!("127.0.0.1:{t}"), pin }
}

fn direct() -> Direct {
    direct_with("", 0o600)
}

fn keys() -> String {
    format!(
        "[[quic_clients]]\nname = \"laptop\"\ntoken_sha256 = \"{}\"\n\n[[quic_clients]]\nname = \"dash\"\ntoken_sha256 = \"{}\"\nread_only = true\n",
        sha256_hex(NAMED.as_bytes()),
        sha256_hex(READER.as_bytes())
    )
}

fn framed_hello(features: &[&str]) -> Value {
    json!({"generation": 1, "framed": true, "client": "conformance", "features": features})
}

#[tokio::test(flavor = "multi_thread")]
async fn d1_certificate_is_persisted_and_pinned() {
    let d = direct();
    let der = std::fs::read(d.s.state_dir().join("quic-cert.der")).expect("quic-cert.der in the state dir");
    assert!(d.s.state_dir().join("quic-key.der").exists());
    assert_eq!(sha256_hex(&der), d.pin, "the pin is the SHA-256 of the DER certificate");
    // Ed25519 subject key (OID 1.3.101.112).
    assert!(der.windows(5).any(|w| w == [0x06, 0x03, 0x2b, 0x65, 0x70]), "an Ed25519 certificate");
    let (f, _ep) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&[])).await.expect("dial");
    golden::check("direct.quic_hello", &f.hello);
    assert_eq!(f.hello["quic_cert_sha256"], d.pin.as_str());
    assert_eq!(f.hello["quic_addr"], d.quic.as_str());
    // Same certificate after a restart.
    d.s.stop();
    let st = d.s.start();
    assert_eq!(st["quic_cert_sha256"], d.pin.as_str());
}

#[tokio::test(flavor = "multi_thread")]
async fn d2_alpn_and_pin_are_enforced() {
    let d = direct();
    assert!(quic_connect(&d.quic, &d.pin, b"h3").await.is_err(), "QUIC with another ALPN fails");
    let wrong = "00".repeat(32);
    assert!(quic_connect(&d.quic, &wrong, wire::ALPN).await.is_err(), "a pin mismatch fails");
    assert!(client::tls_connect(&d.tcp, &d.pin, b"http/1.1").await.is_err(), "TLS with another ALPN fails");
    let tls = client::tls_connect(&d.tcp, &d.pin, wire::ALPN).await.expect("TLS 1.3 with regina/1");
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(wire::ALPN));
    assert_eq!(tls.get_ref().1.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
}

#[tokio::test(flavor = "multi_thread")]
async fn d3_quic_wrong_token_closes_unauthorized() {
    let d = direct();
    let mut q = client::quic_dial(&d.quic, &d.pin, "wrong-token-but-long-enough").await.unwrap();
    // The server may already have closed: a failed write is its correct answer too.
    let _ = q.send.write_all(format!("{}\n", client::request(json!(1), "hello", json!({}))).as_bytes()).await;
    let why = timeout(T, "close", q.conn.closed()).await;
    match why {
        quinn::ConnectionError::ApplicationClosed(c) => {
            assert_eq!(c.reason.as_ref(), b"unauthorized");
            assert_eq!(c.error_code, quinn::VarInt::from_u32(1));
        }
        other => panic!("expected an application close, got {other}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn d3_quic_datagram_before_auth_closes() {
    let d = direct();
    let (_ep, conn) = quic_connect(&d.quic, &d.pin, wire::ALPN).await.unwrap();
    conn.send_datagram(bytes::Bytes::from(key_datagram(1, 1, b"x"))).unwrap();
    let why = timeout(T, "close", conn.closed()).await;
    assert!(matches!(why, quinn::ConnectionError::ApplicationClosed(_)), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn d4_quic_plain_mode_and_route() {
    let d = direct();
    let q = client::quic_dial(&d.quic, &d.pin, TOKEN).await.unwrap();
    let mut p = client::Plain::new(Box::new(q.recv), Box::new(q.send));
    let who = p.call("server.whoami", json!({})).await;
    assert_eq!(who["route"][0]["kind"], "quic");
    let h = p.call("hello", json!({"generation": 1})).await;
    assert_eq!(h["framed"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn d5_tcp_framed_route_ping_and_refusal() {
    let d = direct();
    let f = tls_framed(&d.tcp, &d.pin, TOKEN, framed_hello(&["stream_input_only"])).await.expect("tls framed");
    golden::check("direct.tcp_hello", &f.hello);
    let feats = f.hello["features"].as_array().unwrap();
    assert!(!feats.iter().any(|x| x == "ordered_key_datagrams" || x == "per_channel_streams"), "never on TCP");
    let who = f.call("server.whoami", json!({})).await;
    assert_eq!(who["route"][0]["kind"], "tls");
    f.frame(0, PING, Duration::from_secs(6)).await.expect("the core probes TCP connections with PING");
    // A wrong token: the TLS stream ends with no reply.
    // Preamble and hello in one write; the server may close before reading
    // the hello, so a failed write or a reset read count as "no reply".
    let mut p = tls_plain(&d.tcp, &d.pin, "wrong-token-but-long-enough", &client::request(json!(1), "hello", json!({}))).await;
    let mut line = String::new();
    let n = timeout(T, "refusal", p.read.read_line(&mut line)).await.unwrap_or(0);
    assert_eq!(n, 0, "no reply to a refused token: {line:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn d6_ordered_key_datagrams() {
    let d = direct();
    let (f, _ep) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&["per_channel_streams", "ordered_key_datagrams"]))
        .await
        .unwrap();
    let feats = f.hello["features"].as_array().unwrap();
    assert!(feats.iter().any(|x| x == "ordered_key_datagrams"), "offer confirmed");
    assert!(feats.iter().any(|x| x == "per_channel_streams"), "offer confirmed");
    let t = spawn_sh(&f, "dg").await;
    let r = f.call("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    let ch = r["channel"].as_u64().unwrap() as u32;
    f.data_until(ch, b"$ ", T).await.expect("prompt");
    let conn = f.quic.clone().unwrap();
    let keys = b"echo dg-$((5*5))\r";
    for (i, k) in keys.iter().enumerate() {
        conn.send_datagram(bytes::Bytes::from(key_datagram(ch, i as u64 + 1, &[*k]))).unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let last = keys.len() as u64;
    let mut acked = 0;
    let deadline = tokio::time::Instant::now() + T;
    while acked < last && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(dg)) = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram()).await
            && let Some((c, ack, flags, _)) = wire::echo_sync(&dg)
        {
            assert_eq!(c, ch);
            assert_eq!(flags & !(PTY_ECHO | PTY_ICANON), 0);
            acked = acked.max(ack);
        }
    }
    assert_eq!(acked, last, "EchoSync datagrams acknowledge every key");
    f.data_until(ch, b"dg-25", T).await.expect("keys reached the program in order");
}

#[tokio::test(flavor = "multi_thread")]
async fn d7_per_channel_streams_carry_whole_frames() {
    let d = direct();
    let (f, _ep) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&["per_channel_streams", "stream_input_only"]))
        .await
        .unwrap();
    assert!(f.hello["features"].as_array().unwrap().iter().any(|x| x == "per_channel_streams"));
    assert!(!f.hello["features"].as_array().unwrap().iter().any(|x| x == "ordered_key_datagrams"));
    let t = spawn_sh(&f, "uni").await;
    let r = f.call("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    let ch = r["channel"].as_u64().unwrap() as u32;
    let first = f.frame(ch, DATA, T).await.expect("stream output");
    assert_ne!(first.stream, 0, "terminal output comes on its own unidirectional stream");
    f.send(ch, INPUT_SEQ, &input_seq(1, b"exit 3\r"));
    let close = f.frame(ch, CLOSE, T).await.expect("CLOSE");
    assert_eq!(close.stream, first.stream, "CLOSE ends that channel's stream");
    let reason: Value = serde_json::from_slice(&close.payload).unwrap();
    assert_eq!(reason["exit_code"], 3);
    // Without the offer everything stays on stream 0.
    let (g, _ep2) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&["stream_input_only"])).await.unwrap();
    assert!(!g.hello["features"].as_array().unwrap().iter().any(|x| x == "per_channel_streams"));
    let t = spawn_sh(&g, "one").await;
    let r = g.call("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    let ch = r["channel"].as_u64().unwrap() as u32;
    let fr = g.frame(ch, DATA, T).await.unwrap();
    assert_eq!(fr.stream, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn d8_named_and_read_only_keys() {
    let d = direct_with(&keys(), 0o600);
    let (f, _ep) = quic_framed(&d.quic, &d.pin, NAMED, framed_hello(&[])).await.expect("named key");
    assert_eq!(f.hello["client"], json!({"name": "laptop", "read_only": false}));
    let t = spawn_sh(&f, "ro").await;
    let (r, _ep2) = quic_framed(&d.quic, &d.pin, READER, framed_hello(&[])).await.expect("read-only key");
    assert_eq!(r.hello["client"], json!({"name": "dash", "read_only": true}));
    let e = r.call_raw("terminal.run", json!({"argv": ["true"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "forbidden");
    let e = r.call_raw("file.read", json!({"path": "/etc/hostname"})).await;
    assert_eq!(e["error"]["data"]["kind"], "forbidden", "files can hold secrets");
    // The Telegram bridge types into terminals and holds bot tokens: none of it for a read-only key.
    for (m, params) in [
        ("telegram.status", json!({})),
        ("telegram.general.set", json!({"input": true})),
        ("telegram.link.set", json!({"terminal": t, "chat": -1, "input": true, "allow": [1]})),
        ("telegram.link.approve", json!({"terminal": t, "user": 1})),
    ] {
        let e = r.call_raw(m, params).await;
        assert_eq!(e["error"]["data"]["kind"], "forbidden", "{m}: {e}");
    }
    let e = r.call_raw("terminal.command", json!({"terminal": t, "command": "true"})).await;
    assert_eq!(e["error"]["data"]["kind"], "forbidden", "typing a command is input: {e}");
    // Whether a path exists on the core's machine (and the core's user and host) is not for a read-only key.
    let e = r.call_raw("terminal.paths", json!({"terminal": t, "paths": ["/etc/hostname"]})).await;
    assert_eq!(e["error"]["data"]["kind"], "forbidden", "terminal.paths: {e}");
    // Neither is a folder's listing (the phone's file browser, file.list), here or on a machine.
    for params in [json!({"path": "/etc"}), json!({"path": "~"}), json!({"path": "/etc", "on": "nowhere"})] {
        let e = r.call_raw("file.list", params).await;
        assert_eq!(e["error"]["data"]["kind"], "forbidden", "file.list: {e}");
    }
    // Waiting is reading: allowed (this sh sends no command marks, so it says that).
    let e = r.call_raw("terminal.wait", json!({"terminal": t, "until": "command", "timeout": 0.2})).await;
    assert_eq!(e["error"]["data"]["kind"], "no_shell_integration", "{e}");
    r.call("terminal.list", json!({})).await;
    let a = r.call("terminal.attach", json!({"terminal": t, "cols": 20, "rows": 5})).await;
    let ch = a["channel"].as_u64().unwrap() as u32;
    r.send(ch, DATA, b"echo NOPE\r");
    r.send(ch, RESIZE, &resize(20, 5));
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    let v = g["viewers"].as_array().unwrap();
    assert!(v.iter().any(|v| v["mode"] == "observe"), "a read-only attach is forced to observe: {g}");
    let tls_ro = tls_framed(&d.tcp, &d.pin, READER, json!({"framed": true, "core": {"id": "x", "name": "y"}})).await;
    assert!(tls_ro.is_err(), "a read-only key cannot dial in as a core");
    let log = d.s.core_log();
    assert!(log.contains("core: quic client \"laptop\" connected from 127.0.0.1:"), "{log}");
    assert!(!log.contains(NAMED) && !log.contains(TOKEN), "tokens are never logged");
}

#[tokio::test(flavor = "multi_thread")]
async fn d9_named_keys_ignored_when_config_is_writable_by_others() {
    let d = direct_with(&keys(), 0o664);
    let e = quic_framed(&d.quic, &d.pin, NAMED, framed_hello(&[])).await;
    assert!(e.is_err(), "a group-writable config.toml cannot grant keys");
    quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&[])).await.expect("the shared token still works");
    assert!(d.s.core_log().contains("ignoring quic_clients"));
}

#[tokio::test(flavor = "multi_thread")]
async fn d10_no_listener_without_a_valid_token() {
    let s = Server::new();
    let q = free_port();
    s.write_config(&format!("quic_listen = \"127.0.0.1:{q}\"\nquic_auth_token = \"short\"\n"));
    let st = s.start();
    assert_eq!(st["quic_cert_sha256"], Value::Null, "{st}");
    assert!(s.core_log().contains("refusing"), "{}", s.core_log());
}

#[tokio::test(flavor = "multi_thread")]
async fn d11_quic_clients_told_when_the_core_stops() {
    let d = direct();
    let (f, _ep) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&[])).await.unwrap();
    let conn = f.quic.clone().unwrap();
    d.s.stop();
    let why = timeout(Duration::from_secs(5), "close on stop", conn.closed()).await;
    match why {
        quinn::ConnectionError::ApplicationClosed(c) => assert_eq!(c.error_code, quinn::VarInt::from_u32(0)),
        other => panic!("expected an application close, got {other}"),
    }
}

/// A second `hello` on a framed connection changes nothing: the input
/// contract the first one settled (stream-only here) stays, so key
/// datagrams stay ignored and the features answered stay the same.
#[tokio::test(flavor = "multi_thread")]
async fn d12_a_second_hello_does_not_change_the_contract() {
    let d = direct();
    let (f, _ep) = quic_framed(&d.quic, &d.pin, TOKEN, framed_hello(&["stream_input_only"])).await.unwrap();
    assert!(!f.hello["features"].as_array().unwrap().iter().any(|x| x == "ordered_key_datagrams"));
    let again = f.call("hello", framed_hello(&["per_channel_streams", "ordered_key_datagrams"])).await;
    let feats = again["features"].as_array().unwrap();
    assert!(!feats.iter().any(|x| x == "ordered_key_datagrams" || x == "per_channel_streams"), "{again}");
    assert_eq!(again["framed"], true);
    let t = spawn_sh(&f, "two").await;
    let r = f.call("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})).await;
    let ch = r["channel"].as_u64().unwrap() as u32;
    f.data_until(ch, b"$ ", T).await.expect("prompt");
    let conn = f.quic.clone().unwrap();
    conn.send_datagram(bytes::Bytes::from(key_datagram(ch, 1, b"x"))).unwrap();
    let echo = tokio::time::timeout(Duration::from_millis(800), conn.read_datagram()).await;
    assert!(echo.is_err(), "a stream-only connection takes no key datagrams after a second hello");
    f.send(ch, INPUT_SEQ, &input_seq(1, b"echo second-$((2*21))\r"));
    f.data_until(ch, b"second-42", T).await.expect("stream input still flows");
}
