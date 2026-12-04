//! A connection never sits in "Connecting" for ever: against stand-ins for a
//! core that never answers (a UDP path that swallows everything, a TCP port
//! that accepts and says nothing, a core that finishes TLS or QUIC and never
//! answers `hello`) the attempt ends with its reason and the client tries
//! again; against a core of an older protocol that answers `hello` and nothing
//! after it (no events, no PONG, no per-channel streams) the client is
//! connected at once and stays so.

mod common;

use common::*;
use regina_client::*;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "stall-test-token-0123456789abcdef";

/// A certificate of our own: its pin, and a TLS server config speaking regina/1.
fn tls_server() -> (String, rustls::ServerConfig) {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let cert = rcgen::CertificateParams::new(vec![regina_wire::SERVER_NAME.into()]).unwrap().self_signed(&key).unwrap();
    let pin = regina_wire::pin::cert_sha256_hex(cert.der());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    tls.alpn_protocols = vec![regina_wire::ALPN.to_vec()];
    (pin, tls)
}

/// What an old core answers to `hello`: framed, none of the newer features.
fn old_hello_reply() -> Vec<u8> {
    let reply = serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"framed": true, "version": "0.1.19", "core": {"id": "old-core", "name": "old"}, "features": ["framed", "attach"]}
    });
    format!("{reply}\n").into_bytes()
}

/// Reads the auth preamble and the hello line off a fresh stream.
async fn read_hello(r: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<Vec<u8>> {
    let mut head = [0u8; 16];
    r.read_exact(&mut head).await.ok()?;
    let len = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
    let mut token = vec![0u8; len];
    r.read_exact(&mut token).await.ok()?;
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while b[0] != b'\n' {
        r.read_exact(&mut b).await.ok()?;
        line.push(b[0]);
    }
    Some(line)
}

/// A TLS-over-TCP stand-in: `answer` says whether it answers hello (as an old core).
/// Either way it then reads and drops everything, answering nothing.
fn tls_core(answer: bool) -> (SocketAddr, String) {
    let (pin, tls) = tls_server();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    spawn_rt(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut s) = acceptor.accept(tcp).await else { return };
                if read_hello(&mut s).await.is_none() {
                    return;
                }
                if answer && s.write_all(&old_hello_reply()).await.is_err() {
                    return;
                }
                let _ = s.flush().await;
                let mut sink = vec![0u8; 64 * 1024];
                while matches!(s.read(&mut sink).await, Ok(n) if n > 0) {}
            });
        }
    });
    (addr, pin)
}

/// A QUIC stand-in on its own certificate: finishes the QUIC handshake, then
/// answers hello as an old core when `answer`, and nothing else ever.
fn quic_core(answer: bool) -> (SocketAddr, String) {
    let (pin, tls) = tls_server();
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
    let config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    spawn_rt(async move {
        let endpoint =
            quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(config), socket, Arc::new(quinn::TokioRuntime))
                .unwrap();
        while let Some(incoming) = endpoint.accept().await {
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                let Ok((mut send, mut recv)) = conn.accept_bi().await else { return };
                if read_hello(&mut recv).await.is_none() {
                    return;
                }
                if answer {
                    let _ = send.write_all(&old_hello_reply()).await;
                }
                let mut sink = vec![0u8; 64 * 1024];
                while matches!(recv.read(&mut sink).await, Ok(Some(_))) {}
                drop(conn);
            });
        }
    });
    (addr, pin)
}

fn host(quic: Option<SocketAddr>, tcp: Option<SocketAddr>, pin: &str) -> Host {
    Host {
        name: "stall".into(),
        address: quic.or(tcp).map(|a| a.to_string()).unwrap_or_default(),
        tcp_address: tcp.map(|a| a.to_string()),
        quic_candidates: quic.map(|a| vec![a.to_string()]).unwrap_or_default(),
        tcp_candidates: tcp.map(|a| vec![a.to_string()]).unwrap_or_default(),
        cert_pin: pin.into(),
        token: TOKEN.into(),
        ..Host::default()
    }
}

/// Waits for the first attempt to end and the second to begin: the client is
/// never left in its first "Connecting". Answers the first attempt's error.
fn ends_and_retries(client: &Client, within: Duration) -> Error {
    let started = Instant::now();
    let st = wait_for(client, "the first attempt ends", within, |s| matches!(s, ConnectionState::Backoff { .. }));
    let ConnectionState::Backoff { error, .. } = st else { unreachable!() };
    wait_for(
        client,
        "a second attempt",
        within,
        |s| matches!(s, ConnectionState::Connecting { attempt, .. } | ConnectionState::Backoff { attempt, .. } if *attempt >= 2),
    );
    assert!(started.elapsed() < within, "took {:?}", started.elapsed());
    error
}

fn options() -> Options {
    Options {
        connect_timeout: Duration::from_millis(1500),
        quic_budget: Duration::from_millis(1000),
        tcp_budget: Duration::from_millis(1500),
        backoff_initial: Duration::from_millis(100),
        backoff_max: Duration::from_millis(400),
        ..Options::default()
    }
}

#[test]
fn a_udp_path_that_swallows_everything_and_a_silent_tcp_port_end_the_attempt_with_a_reason() {
    // UDP: a socket that reads and never answers. TCP: accepts, never says a word.
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let quic = udp.local_addr().unwrap();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_addr = tcp.local_addr().unwrap();
    let held = std::thread::spawn(move || {
        let mut kept = Vec::new();
        for s in tcp.incoming().take(8).flatten() {
            kept.push(s);
        }
    });
    let client = Client::connect(host(Some(quic), Some(tcp_addr), &"ab".repeat(32)), options());
    let e = ends_and_retries(&client, Duration::from_secs(10));
    assert_eq!(e.kind, ErrorKind::Timeout, "{e:?}");
    assert!(e.message.contains("timed out"), "{e:?}");
    // The log names both ways in, with their reasons.
    let dials: Vec<String> = client
        .history()
        .iter()
        .filter_map(|l| match &l.event {
            Event::Dial { address, transport, error, .. } => Some(format!("{transport:?} {address} {error}")),
            _ => None,
        })
        .collect();
    assert!(dials.iter().any(|d| d.starts_with("Quic") && d.contains("timed out")), "{dials:?}");
    assert!(dials.iter().any(|d| d.starts_with("TcpTls") && d.contains("timed out")), "{dials:?}");
    drop(client);
    drop(udp);
    drop(held);
}

#[test]
fn a_core_that_finishes_tls_and_never_answers_hello_times_out() {
    let (tcp, pin) = tls_core(false);
    let client = Client::connect(host(None, Some(tcp), &pin), options());
    let e = ends_and_retries(&client, Duration::from_secs(10));
    assert_eq!(e.kind, ErrorKind::Timeout, "{e:?}");
}

#[test]
fn a_core_that_finishes_quic_and_never_answers_hello_times_out() {
    let (quic, pin) = quic_core(false);
    let client = Client::connect(host(Some(quic), None, &pin), options());
    let e = ends_and_retries(&client, Duration::from_secs(10));
    assert_eq!(e.kind, ErrorKind::Timeout, "{e:?}");
}

/// An older core: hello answered, then not a word (no events.subscribe reply,
/// no PONG, no per-channel streams). The client offered per_channel_streams and
/// key datagrams on QUIC; neither is confirmed, and nothing waits for them.
#[test]
fn an_old_core_that_answers_hello_and_nothing_else_is_connected_at_once_over_quic_and_tcp() {
    for quic_side in [true, false] {
        let (addr, pin) = if quic_side { quic_core(true) } else { tls_core(true) };
        let h = if quic_side { host(Some(addr), None, &pin) } else { host(None, Some(addr), &pin) };
        let started = Instant::now();
        let client = Client::connect(h, options());
        let st = wait_for(&client, "connected to the old core", Duration::from_secs(5), |s| {
            matches!(s, ConnectionState::Connected { .. })
        });
        let ConnectionState::Connected { features, transport, .. } = st else { unreachable!() };
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert_eq!(transport, if quic_side { Transport::Quic } else { Transport::TcpTls });
        assert!(!features.per_channel_streams && !features.key_datagrams, "{features:?}");
        // It stays connected while the old core answers nothing at all.
        std::thread::sleep(Duration::from_millis(2500));
        assert!(matches!(client.state(), ConnectionState::Connected { .. }), "{:?}", client.state());
    }
}
