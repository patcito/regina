use super::cert;
use super::client::{DatagramClient, RetransmitQueue};
use super::proto::{Datagram, EchoSyncDatagram, KeyDatagram, MAX_DATAGRAM_BYTES, SeqDeduper};
use super::server::QuicServer;
use crate::wire;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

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
    assert!(!deduper.accept(1, 0), "seq 0 is rejected");
    assert!(deduper.accept(1, 1));
    assert!(!deduper.accept(1, 1), "duplicate seq rejected");
    assert!(deduper.accept(1, 3));
    assert!(!deduper.accept(1, 2), "out-of-order older seq rejected");
    assert_eq!(deduper.last(1), 3);
    assert!(deduper.accept(2, 1), "independent channel starts fresh");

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

    // Ack seq 1 leaves only seq 2.
    q.ack(7, 1);
    assert_eq!(q.len(), 1);
    // Ack seq 2 empties queue.
    q.ack(7, 2);
    assert!(q.is_empty());
}

#[tokio::test]
async fn loopback_quic_cert_pinning_accepts_match_and_rejects_mismatch() {
    let id = cert::generate().unwrap();
    let server = QuicServer::bind_with_identity(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), id.clone()).unwrap();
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
    let server = QuicServer::bind_with_identity(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), id.clone()).unwrap();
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
                    if deduper.accept(k.channel, k.seq) {
                        received.push((k.channel, k.seq, k.bytes.clone()));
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
