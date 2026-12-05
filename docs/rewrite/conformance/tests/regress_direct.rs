//! Regression tests for direct connections under hostile load (COMPAT D3
//! server limits, D4 refusals): a flood of unauthenticated QUIC connections
//! must not grow the core without bound or keep real clients out, and an
//! address that keeps presenting wrong tokens is refused for a while (QUIC
//! and TLS over TCP) while every other address still gets in.
//!
//! Attackers use other loopback addresses (127.0.0.2 and up) so the real
//! client on 127.0.0.1 is a different source address.

use regina_conformance::client::{self, Plain, T, timeout};
use regina_conformance::server::{Server, free_port, set_mode};
use regina_conformance::wire;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "conformance-shared-token-0123456789";
const WRONG: &str = "wrong-token-but-long-enough-0000";

struct Direct {
    s: Server,
    pid: i32,
    quic: String,
    tcp: String,
    pin: String,
}

fn direct() -> Direct {
    let s = Server::new();
    let (q, t) = (free_port(), free_port());
    s.write_config(&format!("quic_listen = \"127.0.0.1:{q}\"\ntcp_listen = \"127.0.0.1:{t}\"\nquic_auth_token = \"{TOKEN}\"\n"));
    set_mode(&s.config_path(), 0o600);
    let st = s.start();
    let pin = st["quic_cert_sha256"].as_str().expect("status names the certificate pin").to_string();
    let pid = st["pid"].as_i64().expect("status names the core pid") as i32;
    Direct { s, pid, quic: format!("127.0.0.1:{q}"), tcp: format!("127.0.0.1:{t}"), pin }
}

/// VmRSS of a process in KiB.
fn rss_kib(pid: i32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = s.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// A QUIC client endpoint bound to one source address.
fn endpoint_from(src: &str, pin: &str) -> quinn::Endpoint {
    let mut ep = quinn::Endpoint::client(format!("{src}:0").parse().unwrap()).unwrap();
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(client::tls_config(pin, wire::ALPN)).unwrap();
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    let mut tc = quinn::TransportConfig::default();
    tc.initial_mtu(1200);
    tc.min_mtu(1200);
    tc.mtu_discovery_config(None);
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
    tc.datagram_receive_buffer_size(Some(65536));
    cfg.transport_config(Arc::new(tc));
    ep.set_default_client_config(cfg);
    ep
}

async fn connect(ep: &quinn::Endpoint, addr: &str) -> Result<quinn::Connection, String> {
    let addr: SocketAddr = addr.parse().unwrap();
    tokio::time::timeout(T, ep.connect(addr, wire::SERVER_NAME).map_err(|e| e.to_string())?)
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|e| e.to_string())
}

/// A plain-mode client over QUIC from `src` with `token`.
async fn quic_plain(src: &str, d: &Direct, token: &str) -> Result<(quinn::Endpoint, quinn::Connection, Plain), String> {
    let ep = endpoint_from(src, &d.pin);
    let conn = connect(&ep, &d.quic).await?;
    let (mut send, recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    send.write_all(&wire::preamble(token)).await.map_err(|e| e.to_string())?;
    Ok((ep, conn, Plain::new(Box::new(recv), Box::new(send))))
}

/// A QUIC client from `src` that presents `token` and says hello: how the
/// connection ended, or None when it was answered.
async fn quic_try(src: &str, d: &Direct, token: &str) -> Option<String> {
    let ep = endpoint_from(src, &d.pin);
    let conn = match connect(&ep, &d.quic).await {
        Ok(c) => c,
        Err(e) => return Some(format!("handshake: {e}")),
    };
    let answered = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        let mut msg = wire::preamble(token);
        msg.extend_from_slice(format!("{}\n", client::request(json!(1), "hello", json!({"generation": 1}))).as_bytes());
        send.write_all(&msg).await.ok()?;
        let mut b = [0u8; 1];
        (recv.read(&mut b).await.ok()?? > 0).then_some(())
    };
    if tokio::time::timeout(T, answered).await.ok().flatten().is_some() {
        return None;
    }
    let why = timeout(T, "the close", conn.closed()).await;
    Some(match why {
        quinn::ConnectionError::ApplicationClosed(c) => format!("{}:{}", c.error_code, String::from_utf8_lossy(&c.reason)),
        other => format!("{other}"),
    })
}

/// A plain-mode client over TLS from `src`: the hello reply, or None when the
/// stream ended before any reply (D4's TCP refusal).
async fn tls_try(src: &str, d: &Direct, token: &str) -> Option<Value> {
    let sock = tokio::net::TcpSocket::new_v4().unwrap();
    sock.bind(format!("{src}:0").parse().unwrap()).unwrap();
    let tcp = timeout(T, "tcp connect", sock.connect(d.tcp.parse().unwrap())).await.unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client::tls_config(&d.pin, wire::ALPN)));
    let name = rustls::pki_types::ServerName::try_from(wire::SERVER_NAME).unwrap();
    let mut tls = timeout(T, "tls handshake", connector.connect(name, tcp)).await.ok()?;
    let mut msg = wire::preamble(token);
    msg.extend_from_slice(format!("{}\n", client::request(json!(1), "hello", json!({"generation": 1}))).as_bytes());
    tls.write_all(&msg).await.ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match timeout(T, "a TLS reply or EOF", tls.read(&mut chunk)).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
                    return serde_json::from_slice(&buf[..nl]).ok();
                }
            }
        }
    }
}

/// One attacking connection: handshake, start a preamble it never finishes,
/// then try to park data on more streams. Returns the connection and its
/// streams (held open) when the handshake was accepted.
async fn attacker(ep: quinn::Endpoint, addr: String) -> Option<(quinn::Connection, Vec<quinn::SendStream>)> {
    let conn = connect(&ep, &addr).await.ok()?;
    let mut streams = Vec::new();
    let Ok(Ok((mut s0, _))) = tokio::time::timeout(Duration::from_secs(2), conn.open_bi()).await else { return Some((conn, streams)) };
    // Magic, a 4096-byte token length, and only part of the token.
    let mut pre = wire::AUTH_MAGIC.to_vec();
    pre.extend_from_slice(&4096u32.to_le_bytes());
    pre.extend_from_slice(&[b'x'; 4000]);
    let _ = tokio::time::timeout(Duration::from_secs(2), s0.write_all(&pre)).await;
    streams.push(s0);
    let junk = vec![0u8; 128 << 10];
    for _ in 0..3 {
        let Ok(Ok((mut s, _))) = tokio::time::timeout(Duration::from_secs(1), conn.open_bi()).await else { break };
        let _ = tokio::time::timeout(Duration::from_secs(1), s.write_all(&junk)).await;
        streams.push(s);
    }
    Some((conn, streams))
}

#[tokio::test(flavor = "multi_thread")]
async fn r1_quic_flood_keeps_the_core_small_and_real_clients_in() {
    let d = direct();
    // A real client connected before the flood.
    let (_ep0, _c0, mut before) = quic_plain("127.0.0.1", &d, TOKEN).await.expect("authed client");
    assert!(before.call("server.whoami", json!({})).await["route"][0]["kind"] == "quic");
    let rss0 = rss_kib(d.pid);

    // 25 source addresses x 10 connections, all at once.
    let (ips, per_ip) = (25u8, 10usize);
    let mut tasks = Vec::new();
    for i in 0..ips {
        let ep = endpoint_from(&format!("127.0.0.{}", 10 + i), &d.pin);
        for _ in 0..per_ip {
            tasks.push(tokio::spawn(attacker(ep.clone(), d.quic.clone())));
        }
    }
    let mut held = Vec::new();
    for t in tasks {
        if let Some(c) = t.await.unwrap() {
            held.push(c);
        }
    }
    let attempted = ips as usize * per_ip;
    let accepted = held.iter().filter(|(c, _)| c.close_reason().is_none()).count();
    let mut why: std::collections::BTreeMap<String, usize> = Default::default();
    for (c, _) in &held {
        *why.entry(c.close_reason().map(|r| r.to_string()).unwrap_or_else(|| "open".into())).or_default() += 1;
    }
    eprintln!("flood: handshakes completed {}, by state {why:?}", held.len());
    let rss1 = rss_kib(d.pid);
    eprintln!(
        "flood: {attempted} unauthenticated connections attempted, {accepted} still open; core RSS {} KiB -> {} KiB (+{} KiB)",
        rss0,
        rss1,
        rss1.saturating_sub(rss0)
    );

    // While the flood holds its connections: the connected client still
    // works, and a new real client still gets in.
    assert!(before.call("server.whoami", json!({})).await["route"][0]["kind"] == "quic");
    let (_ep1, _c1, mut during) = quic_plain("127.0.0.1", &d, TOKEN).await.expect("a new real client gets in during the flood");
    assert!(during.call("server.whoami", json!({})).await["route"][0]["kind"] == "quic");

    assert!(accepted <= 128, "at most 128 connections wait for authentication at once, {accepted} did");
    assert!(
        rss1.saturating_sub(rss0) < 48 * 1024,
        "the core grew {} KiB under {attempted} unauthenticated connections",
        rss1.saturating_sub(rss0)
    );
    drop(held);
}

#[tokio::test(flavor = "multi_thread")]
async fn r2_wrong_tokens_get_an_address_refused_for_a_while() {
    let d = direct();
    // QUIC: every wrong token is refused as D4 says.
    for i in 0..10 {
        let why = quic_try("127.0.0.2", &d, WRONG).await;
        assert_eq!(why.as_deref(), Some("1:unauthorized"), "wrong token {i}");
    }
    // Now even the right token from that address is refused the same way.
    assert_eq!(quic_try("127.0.0.2", &d, TOKEN).await.as_deref(), Some("1:unauthorized"), "a banned address");
    // Another address is not affected.
    assert_eq!(quic_try("127.0.0.1", &d, TOKEN).await, None, "a good client elsewhere still gets in");

    // TLS over TCP: refused by closing before any reply; then banned too.
    for i in 0..10 {
        assert!(tls_try("127.0.0.3", &d, WRONG).await.is_none(), "wrong token {i}");
    }
    assert!(tls_try("127.0.0.3", &d, TOKEN).await.is_none(), "a banned address gets no reply");
    let ok = tls_try("127.0.0.1", &d, TOKEN).await.expect("a good TLS client elsewhere still gets in");
    assert_eq!(ok["id"], 1, "{ok}");
    assert!(d.s.core_log().contains("presented 10 wrong tokens"), "the ban is logged");
    assert!(!d.s.core_log().contains(WRONG), "tokens are never logged");
}
