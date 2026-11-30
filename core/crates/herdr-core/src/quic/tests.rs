use super::cert;
use super::client::{self, DatagramClient, RetransmitQueue};
use super::proto::{Datagram, EchoSyncDatagram, KeyDatagram, MAX_DATAGRAM_BYTES, MAX_OOO_SEQS, SeqDeduper};
use super::server::QuicServer;
use crate::api::CoreInfo;
use crate::paths::Paths;
use crate::runtime::Core;
use crate::wire;
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TEST_AUTH_TOKEN: &str = "regina-test-secret-token-1234";

fn test_core(name: &str) -> (std::path::PathBuf, Arc<Core>) {
    let root = crate::test_tmp().join(format!("regina-quic-{name}-{}", crate::platform::random_hex()));
    let paths = Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "quic-test".into(), name: "quic-test".into() }).unwrap();
    (root, core)
}

#[test]
fn direct_clients_speak_this_cores_generation() {
    // Direct clients (the mobile app) send regina-wire's generation in hello.
    assert_eq!(crate::api::GENERATION, regina_wire::GENERATION);
}

#[tokio::test]
async fn framed_hello_selects_input_order_before_attach() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (root, core) = test_core("input-mode");
    for (quic, mut params, mixed) in [
        (true, json!({}), false),
        (true, json!({"features":["regina_echo"]}), false),
        (true, json!({"features":["ordered_key_datagrams"]}), true),
        (true, json!({"features":["ordered_key_datagrams", "stream_input_only"]}), false),
        (true, json!({"features":["stream_input_only"]}), false),
        (true, json!({"core":{"id":"peer","name":"peer"}}), false),
        (true, json!({"core":{"id":"peer","name":"peer"},"features":["ordered_key_datagrams"]}), false),
        (false, json!({"features":["ordered_key_datagrams"]}), false),
        // Malformed feature lists never opt in: a bare string, or non-string entries.
        (true, json!({"features":"ordered_key_datagrams"}), false),
        (true, json!({"features":[1, null, {"ordered_key_datagrams": true}]}), false),
        (true, json!({"features":{"ordered_key_datagrams": true}}), false),
    ] {
        let conn = Arc::new(wire::Conn::default());
        let (client, server) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(server);
        let serving = tokio::spawn(crate::server::serve_framed_io(core.clone(), conn.clone(), read, write, quic));
        let mut client = BufReader::new(client);
        params["framed"] = true.into();
        let request = json!({"id":1, "jsonrpc":"2.0", "method":"hello", "params":params});
        client.get_mut().write_all(format!("{request}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        client.read_line(&mut line).await.unwrap();
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        match reply["result"]["features"].as_array() {
            Some(features) => assert_eq!(features.iter().any(|f| f == "ordered_key_datagrams"), mixed),
            // A feature list that is not a list of strings is refused before anything is
            // negotiated: no framed mode, no opt-in.
            None => {
                assert!(!mixed);
                assert_eq!(reply["error"]["code"].as_i64(), Some(-32602), "{reply}");
            }
        }
        assert_eq!(conn.mixed_input.load(std::sync::atomic::Ordering::Acquire), mixed);
        drop(client);
        serving.await.unwrap().unwrap();
    }
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn datagram_client_dial_negotiates_mixed_input_on_loopback() {
    let (root, core) = test_core("datagram-dial");
    let server = QuicServer::bind_with_identity(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        cert::generate().unwrap(),
        TEST_AUTH_TOKEN,
    )
    .unwrap();
    let addr = server.local_addr().to_string();
    let pin = server.cert_sha256().to_owned();
    let endpoint = server.endpoint().clone();
    let serving = tokio::spawn(server.run(core));

    let plain = client::dial(&addr, &pin, TEST_AUTH_TOKEN, json!({"framed":true})).await.unwrap();
    assert!(DatagramClient::from_dialed(&plain).is_none());
    let (mixed, keys) = DatagramClient::dial(&addr, &pin, TEST_AUTH_TOKEN).await.unwrap();
    assert!(keys.is_some());
    assert!(DatagramClient::from_dialed(&mixed).is_some());

    drop((plain, mixed, keys));
    endpoint.close(0u32.into(), b"done");
    serving.await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn datagram_client_dial_keeps_stream_when_only_one_peer_offers() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let id = cert::generate().unwrap();
    let endpoint =
        quinn::Endpoint::server(cert::server_config(&id).unwrap(), SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
    let addr = endpoint.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        for client_offers in [false, true] {
            let conn = endpoint.accept().await.unwrap().await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            cert::read_and_verify_auth_preamble(&mut recv, &cert::Auth::shared(TEST_AUTH_TOKEN).unwrap())
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(recv).read_line(&mut line).await.unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let expected = if client_offers { "ordered_key_datagrams" } else { "stream_input_only" };
            assert_eq!(req["params"]["features"], json!([expected]));
            let features = if client_offers { json!([]) } else { json!(["ordered_key_datagrams"]) };
            let reply = json!({"id":1,"result":{"framed":true,"features":features}});
            send.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            conn.closed().await;
        }
    });
    let plain = client::dial(&addr, &id.sha256, TEST_AUTH_TOKEN, json!({"framed":true})).await.unwrap();
    assert!(DatagramClient::from_dialed(&plain).is_none());
    plain.connection.close(0u32.into(), b"done");
    let (peer, keys) = DatagramClient::dial(&addr, &id.sha256, TEST_AUTH_TOKEN).await.unwrap();
    assert!(keys.is_none());
    assert_eq!(peer.hello["framed"], true);
    peer.connection.close(0u32.into(), b"done");
    server.await.unwrap();
}

#[test]
fn cert_generation_persists_and_pins_deterministically() {
    let dir = crate::test_tmp().join(format!("regina-quic-cert-{}", crate::platform::random_hex()));
    let _ = std::fs::remove_dir_all(&dir);
    let first = cert::load_or_generate(&dir).unwrap();
    assert_eq!(first.sha256.len(), 64);
    assert_eq!(cert::cert_sha256_hex(&first.cert_der), first.sha256);

    // Reloading from the same state dir returns the exact same cert & fingerprint.
    let second = cert::load_or_generate(&dir).unwrap();
    assert_eq!(second.cert_der, first.cert_der);
    assert_eq!(second.key_der, first.key_der);
    assert_eq!(second.sha256, first.sha256);

    // Fingerprint parser accepts raw hex, sha256: prefix, and colon-separated hex.
    let parsed = cert::parse_sha256_hex(&first.sha256).unwrap();
    assert_eq!(cert::parse_sha256_hex(&format!("sha256:{}", first.sha256)).unwrap(), parsed);
    assert!(cert::parse_sha256_hex("deadbeef").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn datagram_codec_round_trips_and_enforces_mtu_cap() {
    let key = KeyDatagram { channel: 42, seq: 99, bytes: b"hello".to_vec() };
    let encoded = Datagram::Key(key.clone()).encode().unwrap();
    assert_eq!(Datagram::decode(&encoded).unwrap(), Datagram::Key(key));

    let sync = EchoSyncDatagram { channel: 42, ack_seq: 99, flags: 3, payload: b"ok".to_vec() };
    let encoded_sync = Datagram::EchoSync(sync.clone()).encode().unwrap();
    assert_eq!(Datagram::decode(&encoded_sync).unwrap(), Datagram::EchoSync(sync));

    // Reject oversized datagrams (> 1150B).
    let too_big = KeyDatagram { channel: 1, seq: 1, bytes: vec![b'x'; MAX_DATAGRAM_BYTES] };
    assert!(too_big.encode().is_err());

    let too_big_sync = EchoSyncDatagram { channel: 1, ack_seq: 1, flags: 1, payload: vec![b'y'; MAX_DATAGRAM_BYTES] };
    assert!(too_big_sync.encode().is_err());

    // Reject empty, truncated, or unknown kind.
    assert!(Datagram::decode(&[]).is_err());
    assert!(Datagram::decode(&[1, 0, 0]).is_err());
    assert!(Datagram::decode(&[99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
}

#[test]
fn seq_deduper_and_retransmit_queue_handle_duplicates_and_acks() {
    let mut deduper = SeqDeduper::default();
    assert!(deduper.accept_ordered(1, 0, b"x").is_empty(), "seq 0 is rejected");
    assert_eq!(deduper.accept_ordered(1, 1, b"a"), vec![(1, b"a".to_vec())]);
    assert!(deduper.accept_ordered(1, 1, b"a").is_empty(), "duplicate seq rejected");
    assert_eq!(deduper.last(1), 1);
    assert_eq!(deduper.next_expected(1), 2);

    // Out-of-order seq 3 is buffered without advancing applied_seq across the gap.
    assert!(deduper.accept_ordered(1, 3, b"c").is_empty());
    assert_eq!(deduper.last(1), 1, "applied_seq must not jump across gap");
    assert_eq!(deduper.next_expected(1), 2);
    // Duplicate of buffered seq 3 is ignored.
    assert!(deduper.accept_ordered(1, 3, b"c").is_empty());

    // Closing the gap with seq 2 drains 2 and 3 in strict order.
    assert_eq!(
        deduper.accept_ordered(1, 2, b"b"),
        vec![(2, b"b".to_vec()), (3, b"c".to_vec())]
    );
    assert_eq!(deduper.last(1), 3);
    assert_eq!(deduper.next_expected(1), 4);
    assert!(deduper.accept_ordered(1, 2, b"b").is_empty(), "already applied seq rejected");
    assert!(deduper.accept(2, 1), "independent channel starts fresh");

    // Out-of-order buffering is bounded to MAX_OOO_SEQS (64) and drains in order.
    for seq in 2..=(MAX_OOO_SEQS as u64 + 1) {
        assert!(deduper.accept_ordered(3, seq, &[seq as u8]).is_empty());
    }
    assert_eq!(deduper.last(3), 0);
    // Entry beyond capacity (seq 66) is dropped instead of growing unboundedly.
    assert!(deduper.accept_ordered(3, MAX_OOO_SEQS as u64 + 2, b"overflow").is_empty());
    let drained = deduper.accept_ordered(3, 1, &[1]);
    assert_eq!(drained.len(), MAX_OOO_SEQS + 1);
    assert_eq!(drained.first().unwrap().0, 1);
    assert_eq!(drained.last().unwrap().0, MAX_OOO_SEQS as u64 + 1);
    assert_eq!(deduper.last(3), MAX_OOO_SEQS as u64 + 1);

    let mut q = RetransmitQueue::default();
    let t0 = Instant::now();
    q.push(KeyDatagram { channel: 7, seq: 1, bytes: b"a".to_vec() }, t0);
    q.push(KeyDatagram { channel: 7, seq: 2, bytes: b"b".to_vec() }, t0);
    assert_eq!(q.len(), 2);

    // Not due yet at t0 + 10ms.
    assert!(q.due(t0 + Duration::from_millis(10), Duration::from_millis(50)).is_empty());
    // Both due at t0 + 60ms.
    let due = q.due(t0 + Duration::from_millis(60), Duration::from_millis(50));
    assert_eq!(due.len(), 2);

    // Exhausted retries move into ordered fallback instead of silently dropping.
    for step in 2..=10 {
        let _ = q.due(t0 + Duration::from_millis(60 * step), Duration::from_millis(50));
    }
    assert!(q.is_empty());
    let exhausted = q.take_exhausted(7);
    assert_eq!(exhausted.len(), 2);

    // Ack seq 1 leaves only seq 2.
    q.push(KeyDatagram { channel: 8, seq: 1, bytes: b"a".to_vec() }, t0);
    q.push(KeyDatagram { channel: 8, seq: 2, bytes: b"b".to_vec() }, t0);
    q.ack(8, 1);
    assert_eq!(q.len(), 1);
    // Ack seq 2 empties queue.
    q.ack(8, 2);
    assert!(q.is_empty());
}

#[tokio::test]
async fn loopback_quic_cert_pinning_accepts_match_and_rejects_mismatch() {
    let id = cert::generate().unwrap();
    let server = QuicServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        id.clone(),
        TEST_AUTH_TOKEN,
    )
    .unwrap();
    let addr = server.local_addr();
    let endpoint = server.endpoint().clone();

    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            if let Some(inc) = endpoint.accept().await {
                let _ = inc.await;
            }
        }
    });

    // Wrong fingerprint must be rejected during TLS handshake.
    let bad_pin = "0".repeat(64);
    let bad_cfg = cert::client_config(&bad_pin).unwrap();
    let mut bad_client = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    bad_client.set_default_client_config(bad_cfg);
    let bad_res = bad_client.connect(addr, "regina.local").unwrap().await;
    assert!(bad_res.is_err(), "mismatched SHA-256 pin must fail handshake");

    // Matching fingerprint must succeed.
    let good_cfg = cert::client_config(&id.sha256).unwrap();
    let mut good_client = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    good_client.set_default_client_config(good_cfg);
    let good_conn = good_client.connect(addr, "regina.local").unwrap().await.unwrap();
    good_conn.close(0u32.into(), b"done");

    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
}

#[tokio::test]
async fn loopback_quic_stream_frames_and_datagrams_end_to_end() {
    let id = cert::generate().unwrap();
    let server = QuicServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        id.clone(),
        TEST_AUTH_TOKEN,
    )
    .unwrap();
    let addr = server.local_addr();
    let server_ep = server.endpoint().clone();

    // Server accepts 1 connection, echoes framed stream 0 messages and acks KeyDatagrams.
    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap().await.unwrap();
        let dg_conn = conn.clone();
        let dg_loop = tokio::spawn(async move {
            let mut deduper = SeqDeduper::default();
            let mut received = Vec::new();
            while let Ok(raw) = dg_conn.read_datagram().await {
                if let Ok(Datagram::Key(k)) = Datagram::decode(&raw) {
                    for (seq, bytes) in deduper.accept_ordered(k.channel, k.seq, &k.bytes) {
                        received.push((k.channel, seq, bytes));
                    }
                    let ack = EchoSyncDatagram {
                        channel: k.channel,
                        ack_seq: deduper.last(k.channel),
                        flags: 3, // ECHO | ICANON
                        payload: k.bytes,
                    };
                    dg_conn.send_datagram(ack.encode().unwrap().into()).unwrap();
                    if received.len() == 2 {
                        break;
                    }
                }
            }
            received
        });

        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let (ch, kind, payload) = wire::read_frame(&mut recv).await.unwrap().unwrap();
        assert_eq!((ch, kind, payload.as_slice()), (5, wire::INPUT_SEQ, wire::encode_input_seq(1, b"ls").as_slice()));
        let pty_state = wire::encode(5, wire::PTY_STATE, &wire::encode_pty_state(3, 1));
        send.write_all(&pty_state).await.unwrap();
        send.finish().unwrap();

        dg_loop.await.unwrap()
    });

    // Client connects with pinned cert.
    let client_cfg = cert::client_config(&id.sha256).unwrap();
    let mut client_ep = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    client_ep.set_default_client_config(client_cfg);
    let conn = client_ep.connect(addr, "regina.local").unwrap().await.unwrap();

    // 1. Test 9-byte framed stream 0 round-trip.
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let frame = wire::encode(5, wire::INPUT_SEQ, &wire::encode_input_seq(1, b"ls"));
    send.write_all(&frame).await.unwrap();
    let (ch, kind, payload) = wire::read_frame(&mut recv).await.unwrap().unwrap();
    assert_eq!(ch, 5);
    assert_eq!(kind, wire::PTY_STATE);
    assert_eq!(wire::decode_pty_state(&payload), Some((3, 1)));

    // 2. Test KeyDatagram -> EchoSyncDatagram with duplicate suppression.
    let dg_client = DatagramClient::new(conn.clone());
    assert!(dg_client.send_key(KeyDatagram { channel: 5, seq: 1, bytes: b"a".to_vec() }));
    // Send duplicate seq=1 directly to verify server dedupes it.
    let dup = KeyDatagram { channel: 5, seq: 1, bytes: b"a".to_vec() }.encode().unwrap();
    conn.send_datagram(dup.into()).unwrap();
    assert!(dg_client.send_key(KeyDatagram { channel: 5, seq: 2, bytes: b"b".to_vec() }));

    let mut highest_ack = 0u64;
    while highest_ack < 2 {
        let raw = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram()).await.unwrap().unwrap();
        if let Datagram::EchoSync(ack) = Datagram::decode(&raw).unwrap() {
            assert_eq!(ack.channel, 5);
            assert_eq!(ack.flags, 3);
            dg_client.on_ack(&ack);
            highest_ack = highest_ack.max(ack.ack_seq);
        }
    }

    let received = tokio::time::timeout(Duration::from_secs(2), server_task).await.unwrap().unwrap();
    assert_eq!(received, vec![(5, 1, b"a".to_vec()), (5, 2, b"b".to_vec())]);
    conn.close(0u32.into(), b"ok");
}

#[tokio::test]
async fn quic_server_refuses_missing_or_short_auth_token() {
    let id = cert::generate().unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    for bad in ["", "   ", "too-short-15chr"] {
        assert!(QuicServer::bind_with_identity(addr, id.clone(), bad).is_err(), "token {bad:?} must be refused");
    }
    assert!(QuicServer::bind_with_identity(addr, id, TEST_AUTH_TOKEN).is_ok());
}

#[tokio::test]
async fn quic_server_rejects_unauthenticated_clients_and_pre_auth_datagrams_and_accepts_valid_auth() {
    let (root, core) = test_core("auth");
    let id = cert::generate().unwrap();
    let server = QuicServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        id.clone(),
        TEST_AUTH_TOKEN,
    )
    .unwrap();
    let addr = server.local_addr();
    let srv_task = tokio::spawn(server.run(core));

    // 1. Raw client sending hello JSON-RPC without REGINA-AUTH preamble is immediately closed.
    let mut raw_ep = quinn::Endpoint::client(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    raw_ep.set_default_client_config(cert::client_config(&id.sha256).unwrap());
    let conn = raw_ep.connect(addr, "regina.local").unwrap().await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
        .await
        .unwrap();
    let read_res = tokio::time::timeout(Duration::from_secs(2), recv.read_to_end(1024)).await.unwrap();
    assert!(
        read_res.as_ref().is_err() || read_res.as_ref().is_ok_and(|b| b.is_empty()),
        "unauthenticated RPC must be rejected: {read_res:?}"
    );
    conn.close(0u32.into(), b"done");

    // 2. Client with wrong auth token via client::dial is rejected.
    let bad_dial = client::dial(&addr.to_string(), &id.sha256, "wrong-token-1234567890", json!({})).await;
    assert!(bad_dial.is_err(), "wrong auth token must be rejected");

    // 3. Client sending a KeyDatagram before authenticating is rejected and receives no EchoSyncDatagram.
    let dg_conn = raw_ep.connect(addr, "regina.local").unwrap().await.unwrap();
    let (_dg_send, _dg_recv) = dg_conn.open_bi().await.unwrap();
    let dg = KeyDatagram { channel: 1, seq: 1, bytes: b"ls\r".to_vec() }.encode().unwrap();
    dg_conn.send_datagram(dg.into()).unwrap();
    let closed_or_err = tokio::time::timeout(Duration::from_secs(2), dg_conn.read_datagram()).await.unwrap();
    assert!(closed_or_err.is_err(), "pre-auth datagram must close connection without ack");

    // 4. Authenticated client succeeds.
    let dialed = client::dial(&addr.to_string(), &id.sha256, TEST_AUTH_TOKEN, json!({"framed": true}))
        .await
        .expect("valid auth token must succeed");
    assert_eq!(dialed.hello["core"]["id"], "quic-test");
    dialed.connection.close(0u32.into(), b"ok");

    srv_task.abort();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_direct_connection_logs_in_from_its_peer_ip() {
    let (root, core) = test_core("login-host");
    let local = Arc::new(wire::Conn::default());
    assert_eq!(crate::remote::login_host(&core, Some(&local)), None, "this machine");
    assert_eq!(crate::remote::login_host(&core, None), None);
    let direct = Arc::new(wire::Conn::default());
    let mapped = Ipv4Addr::new(100, 64, 0, 7).to_ipv6_mapped();
    direct.peer_addr.set(SocketAddr::new(IpAddr::V6(mapped), 4433)).unwrap();
    assert_eq!(crate::remote::login_host(&core, Some(&direct)).as_deref(), Some("100.64.0.7"));
    let _ = std::fs::remove_dir_all(root);
}

fn client(name: &str, token: &str, read_only: bool) -> crate::config::QuicClient {
    let token_sha256 = cert::cert_sha256_hex(token.as_bytes());
    crate::config::QuicClient { name: name.into(), token_sha256, read_only }
}

#[test]
fn client_keys_map_tokens_to_names_and_bad_entries_are_left_out() {
    const LAPTOP: &str = "laptop-secret-token-0001";
    let short = "0".repeat(10);
    let clients = [
        client("laptop", LAPTOP, false),
        client("phone", "phone-secret-token-00002", true),
        client("", "nameless-secret-token-003", false),
        client("laptop", "twin-secret-token-000004", false),
        crate::config::QuicClient { name: "typo".into(), token_sha256: short.clone(), read_only: false },
    ];
    let (auth, warnings) = cert::Auth::new(None, &clients).unwrap();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert!(warnings.iter().all(|w| !w.contains(LAPTOP)), "no secret in a warning");
    let laptop = auth.verify(LAPTOP.as_bytes()).unwrap().unwrap();
    assert_eq!((laptop.name.as_str(), laptop.read_only), ("laptop", false));
    assert!(auth.verify(b"phone-secret-token-00002").unwrap().unwrap().read_only);
    assert!(auth.verify(b"twin-secret-token-000004").is_none(), "a left-out entry admits nobody");
    assert!(auth.verify(TEST_AUTH_TOKEN.as_bytes()).is_none(), "no shared token configured");

    let (both, _) = cert::Auth::new(Some(TEST_AUTH_TOKEN), &clients[..1]).unwrap();
    assert_eq!(both.verify(TEST_AUTH_TOKEN.as_bytes()), Some(None), "the shared token names nobody");
    assert!(both.verify(LAPTOP.as_bytes()).unwrap().is_some());

    let none = cert::Auth::new(Some(&short), &clients[2..3]).err().unwrap().to_string();
    assert!(none.contains("quic_clients must be configured") && !none.contains(&short), "{none}");
}

#[test]
fn a_read_only_call_may_only_watch() {
    let call = |method: &str, params: serde_json::Value| {
        let mut request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        super::read_only_call(&mut request).map(|()| request["params"].clone()).map_err(|e| e.kind)
    };
    for method in ["terminal.run", "terminal.send", "terminal.keys", "terminal.kill", "file.write", "doc.set"] {
        assert_eq!(call(method, json!({})), Err("forbidden".into()), "{method}");
    }
    assert_eq!(call("machine.exec", json!({"argv": ["id"]})), Err("forbidden".into()));
    // Files hold secrets (config.toml may hold the shared full-access token).
    assert_eq!(call("file.read", json!({"path": "config.toml"})), Err("forbidden".into()));
    assert_eq!(call("file.read", json!({"path": "x", "on": "box"})), Err("forbidden".into()));
    // Not a peer core: that would take over the line and queued messages of the core it names.
    assert_eq!(call("hello", json!({"framed": true, "core": {"id": "c1", "name": "box"}})), Err("forbidden".into()));
    assert!(call("hello", json!({"framed": true})).is_ok());
    assert_eq!(call("terminal.read", json!({"terminal": "t1"})), Ok(json!({"terminal": "t1"})));
    assert_eq!(call("terminal.attach", json!({"terminal": "t1"})).unwrap()["observe"], true, "attach only observes");
    assert_eq!(call("terminal.attach", serde_json::Value::Null).unwrap()["observe"], true);
    assert_eq!(call("terminal.attach", json!([])), Err("invalid_params".into()));
}

async fn framed_call(
    dialed: &mut client::QuicDialed,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    dialed.send.write_all(&wire::encode(0, wire::DATA, request.to_string().as_bytes())).await.unwrap();
    loop {
        let (channel, kind, payload) = wire::read_frame(&mut dialed.recv).await.unwrap().unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&payload).unwrap_or_default();
        if channel == 0 && kind == wire::DATA && reply["id"] == id {
            return reply;
        }
    }
}

#[tokio::test]
async fn direct_clients_are_named_in_hello_and_read_only_ones_cannot_change_anything() {
    const LAPTOP: &str = "laptop-secret-token-0001";
    const WATCHER: &str = "watcher-secret-token-002";
    let (root, core) = test_core("clients");
    let (auth, _) =
        cert::Auth::new(None, &[client("laptop", LAPTOP, false), client("watcher", WATCHER, true)]).unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = QuicServer::bind_with_auth(addr, cert::generate().unwrap(), Arc::new(auth)).unwrap();
    let (addr, pin) = (server.local_addr().to_string(), server.cert_sha256().to_owned());
    let endpoint = server.endpoint().clone();
    let serving = tokio::spawn(server.run(core.clone()));

    assert!(client::dial(&addr, &pin, TEST_AUTH_TOKEN, json!({"framed": true})).await.is_err(), "unknown key");
    let as_core = json!({"framed": true, "core": {"id": "laptop-core", "name": "laptop"}});
    assert!(client::dial(&addr, &pin, WATCHER, as_core).await.is_err(), "a read-only key is no peer core");
    assert!(core.lock().peers.is_empty() && core.lock().peer_lines.is_empty());
    let mut watcher = client::dial(&addr, &pin, WATCHER, json!({"framed": true})).await.unwrap();
    assert_eq!(watcher.hello["client"], json!({"name": "watcher", "read_only": true}));
    let mut laptop = client::dial(&addr, &pin, LAPTOP, json!({"framed": true})).await.unwrap();
    assert_eq!(laptop.hello["client"], json!({"name": "laptop", "read_only": false}));

    let doc = json!({"name": "notes", "value": {"a": 1}, "version": 0});
    let refused = framed_call(&mut watcher, 2, "doc.set", doc.clone()).await;
    assert_eq!(refused["error"]["data"]["kind"], "forbidden", "{refused}");
    assert_eq!(
        framed_call(&mut watcher, 3, "terminal.run", json!({"argv": ["sh"]})).await["error"]["data"]["kind"],
        "forbidden"
    );
    assert!(framed_call(&mut laptop, 4, "doc.set", doc).await["result"].is_object(), "a full key may write");
    let read = framed_call(&mut watcher, 5, "doc.get", json!({"name": "notes"})).await;
    assert_eq!(read["result"]["value"], json!({"a": 1}), "{read}");
    assert!(framed_call(&mut watcher, 6, "terminal.list", json!({})).await["result"].is_object());

    drop((watcher, laptop));
    endpoint.close(0u32.into(), b"done");
    serving.await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
