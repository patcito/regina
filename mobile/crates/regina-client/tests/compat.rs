//! regina-client against what it meets in the field, built in front of a real
//! regina-core: an older core (no regina_echo, terminal_complete,
//! automatic_input, deferred history or key datagrams, and so no PTY_STATE),
//! and a lossy, slow UDP path.

mod common;

use common::*;
use regina_client::*;
use regina_wire::frame::{self, Decoder};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const LONG: Duration = Duration::from_secs(20);

/// What the old-core shim takes out of the core's hello.
const NEWER: &[&str] = &[
    "regina_echo",
    "regina_seq_v2",
    "terminal_complete",
    "automatic_input",
    "deferred_history",
    "resize_notifications",
    "ordered_key_datagrams",
    "per_channel_streams",
];

async fn read_preamble_and_line(r: &mut (impl AsyncRead + Unpin)) -> (Vec<u8>, Vec<u8>) {
    let mut head = [0u8; 16];
    r.read_exact(&mut head).await.unwrap();
    let len = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
    let mut token = vec![0u8; len];
    r.read_exact(&mut token).await.unwrap();
    let mut preamble = head.to_vec();
    preamble.extend(token);
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while b[0] != b'\n' {
        r.read_exact(&mut b).await.unwrap();
        line.push(b[0]);
    }
    (preamble, line)
}

/// Copies frames one way, dropping the kinds in `drop`, noting every kind seen.
async fn pump(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    drop: &'static [u8],
    seen: Arc<Mutex<HashSet<u8>>>,
) {
    let mut d = Decoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        d.push(&buf[..n]);
        while let Ok(Some(f)) = d.next_frame() {
            seen.lock().unwrap().insert(f.kind);
            if !drop.contains(&f.kind) && to.write_all(&frame::encode(f.channel, f.kind, &f.payload)).await.is_err() {
                return;
            }
        }
        let _ = to.flush().await;
    }
    let _ = to.shutdown().await;
}

/// A TLS-over-TCP listener with a certificate of its own that relays to the
/// real core and makes it look like a core that predates the Regina features.
struct OldCore {
    addr: SocketAddr,
    pin: String,
    /// Frame kinds the client sent.
    from_client: Arc<Mutex<HashSet<u8>>>,
}

fn old_core(core_tcp: u16, core_pin: String) -> OldCore {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["regina.local".into()]).unwrap().self_signed(&key).unwrap();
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
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let from_client = Arc::new(Mutex::new(HashSet::new()));
    let seen = from_client.clone();
    spawn_rt(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let core_pin = core_pin.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                let Ok(client) = acceptor.accept(tcp).await else { return };
                let (mut cr, mut cw) = tokio::io::split(client);
                let (preamble, hello) = read_preamble_and_line(&mut cr).await;
                let connector =
                    tokio_rustls::TlsConnector::from(Arc::new(regina_wire::pin::tls_client_config(&core_pin).unwrap()));
                let up = tokio::net::TcpStream::connect(("127.0.0.1", core_tcp)).await.unwrap();
                let name = rustls::pki_types::ServerName::try_from("regina.local").unwrap();
                let up = connector.connect(name, up).await.unwrap();
                let (mut ur, mut uw) = tokio::io::split(up);
                uw.write_all(&preamble).await.unwrap();
                uw.write_all(&hello).await.unwrap();
                uw.flush().await.unwrap();
                let (_, line) = read_preamble_and_line_reply(&mut ur).await;
                let mut reply: serde_json::Value = serde_json::from_slice(&line).unwrap();
                if let Some(features) = reply["result"]["features"].as_array_mut() {
                    features.retain(|f| !NEWER.contains(&f.as_str().unwrap_or_default()));
                }
                reply["result"]["version"] = "0.1.19".into();
                cw.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                cw.flush().await.unwrap();
                let up_seen = Arc::new(Mutex::new(HashSet::new()));
                // An old core never sends PTY_STATE.
                tokio::join!(pump(cr, uw, &[], seen), pump(ur, cw, &[frame::PTY_STATE], up_seen));
            });
        }
    });
    OldCore { addr, pin, from_client }
}

/// The hello reply is a line with no preamble in front of it.
async fn read_preamble_and_line_reply(r: &mut (impl AsyncRead + Unpin)) -> ((), Vec<u8>) {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while b[0] != b'\n' {
        r.read_exact(&mut b).await.unwrap();
        line.push(b[0]);
    }
    ((), line)
}

#[test]
fn an_older_core_works_without_the_newer_features() {
    let core = Core::start();
    let old = old_core(core.tcp, core.pin());
    let host = Host {
        name: "old".into(),
        address: format!("127.0.0.1:{}", free_port()),
        tcp_address: Some(old.addr.to_string()),
        cert_pin: old.pin.clone(),
        token: TOKEN.into(),
        core_id: None,
        ..Host::default()
    };
    let client = Client::connect(host, quick());
    let f = connected(&client);
    assert_eq!(f.version, "0.1.19");
    assert!(
        !f.regina_echo && !f.terminal_complete && !f.automatic_input && !f.deferred_history && !f.key_datagrams,
        "{f:?}"
    );
    let address = shell(&client);
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    // No regina_echo: input goes unsequenced, as DATA.
    let seqs = type_keys(&att, "echo old-$((40+2))\r");
    assert!(seqs.iter().all(|s| *s == 0), "{seqs:?}");
    att.send_automatic(b"\x1b[?62;c").unwrap();
    screen.until(&att, "old-42", LONG);
    screen.pump(&att, Duration::from_millis(300));
    assert!(!screen.saw(|e| matches!(e, TermEvent::PtyState { .. })), "an old core sends no PTY_STATE");
    assert!(!screen.saw(|e| matches!(e, TermEvent::Ready { .. })), "no deferred history without the feature");
    let kinds = old.from_client.lock().unwrap().clone();
    assert!(kinds.contains(&frame::DATA));
    assert!(!kinds.contains(&frame::INPUT_SEQ), "never INPUT_SEQ to a core without regina_echo: {kinds:?}");
    assert!(!kinds.contains(&frame::AUTOMATIC_INPUT), "never kind 6 without automatic_input: {kinds:?}");
    let e = client.complete(&address, "/et").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported("terminal_complete".into()));
}

/// A UDP relay between the client and the core that drops a share of the
/// packets each way and delays the rest.
/// Packets the relay dropped, client to core.
static DROPPED_UP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn lossy_udp(to: SocketAddr, loss_per_mille: u64, delay: Duration) -> SocketAddr {
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_nonblocking(true).unwrap();
    let addr = sock.local_addr().unwrap();
    spawn_rt(async move {
        let front = Arc::new(tokio::net::UdpSocket::from_std(sock).unwrap());
        let back = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        back.connect(to).await.unwrap();
        let client: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut keep = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % 1000 >= loss_per_mille
        };
        let mut keep2 = keep; // a copy: each direction draws its own losses
        let (f2, b2, c2) = (front.clone(), back.clone(), client.clone());
        let up = async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                if !keep() {
                    DROPPED_UP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                } else {
                    let (back, pkt) = (back.clone(), buf[..n].to_vec());
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        let _ = back.send(&pkt).await;
                    });
                }
            }
        };
        let down = async move {
            let mut buf = vec![0u8; 2048];
            while let Ok(n) = b2.recv(&mut buf).await {
                let Some(dest) = *c2.lock().unwrap() else { continue };
                if keep2() {
                    let (front, pkt) = (f2.clone(), buf[..n].to_vec());
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        let _ = front.send_to(&pkt, dest).await;
                    });
                }
            }
        };
        tokio::join!(up, down);
    });
    addr
}

#[test]
fn typing_over_a_lossy_slow_quic_path_arrives_whole_and_in_order() {
    let core = Core::start();
    let relay = lossy_udp(format!("127.0.0.1:{}", core.quic).parse().unwrap(), 150, Duration::from_millis(40));
    let mut host = core.host();
    host.address = relay.to_string();
    host.tcp_address = None; // stay on QUIC whatever the loss
    let client = Client::connect(host, Options { connect_timeout: Duration::from_secs(8), ..quick() });
    let f = connected(&client);
    assert!(f.key_datagrams, "keys go as datagrams on this path");
    let address = shell(&client);
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    let word = "abcdefghijklmnopqrstuvwxyz0123456789";
    let dropped_before = DROPPED_UP.load(std::sync::atomic::Ordering::Relaxed);
    // At a person's pace, so each key is a packet of its own (keys typed in
    // one burst share a packet, and the relay would have little to drop).
    let seqs: Vec<u64> = format!("echo {word}-$((1+1))\r")
        .chars()
        .map(|c| {
            std::thread::sleep(Duration::from_millis(15));
            att.send_input(c.to_string().as_bytes()).unwrap()
        })
        .collect();
    screen.until(&att, &format!("{word}-2"), Duration::from_secs(40));
    // Exactly once: lost keys were retransmitted (or sent again on the
    // stream), never delivered twice.
    let echoed = format!("echo {word}-$((1+1))");
    assert_eq!(screen.text.matches(&format!("{word}-2")).count(), 1, "{}", screen.text);
    assert!(screen.text.contains(&echoed), "the line arrived in order: {}", screen.text);
    assert!(
        DROPPED_UP.load(std::sync::atomic::Ordering::Relaxed) > dropped_before,
        "the relay must have dropped some of the typing, or this proves nothing"
    );
    let last = *seqs.last().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    while !screen.saw(|e| matches!(e, TermEvent::PtyState { ack_seq, .. } if *ack_seq >= last)) {
        assert!(std::time::Instant::now() < deadline, "the last key was never acknowledged");
        screen.pump(&att, Duration::from_millis(100));
    }
}

/// A real older release (REGINA_OLD_CORE_BIN, e.g. v0.1.22: regina_echo but
/// no terminal_complete), when one is given; run.sh downloads one.
#[test]
fn a_released_older_core_works_with_what_it_has() {
    let Some(bin) = std::env::var_os("REGINA_OLD_CORE_BIN") else {
        eprintln!("SKIP: set REGINA_OLD_CORE_BIN to an older regina-core release");
        return;
    };
    let core = Core::start_bin(bin.into(), "");
    for tcp in [false, true] {
        let mut host = core.host();
        if tcp {
            host.address = format!("127.0.0.1:{}", free_port());
        }
        let client = Client::connect(host, quick());
        let f = connected(&client);
        assert_eq!(transport(&client), if tcp { Transport::TcpTls } else { Transport::Quic });
        assert!(!f.terminal_complete, "this release predates terminal.complete: {f:?}");
        let address = shell(&client);
        let att = client.attach_terminal(&address, attach_opts()).unwrap();
        let mut screen = Screen::new();
        let seqs = type_keys(&att, "echo released-$((40+2))\r");
        assert_eq!(seqs[0] > 0, f.regina_echo);
        screen.until(&att, "released-42", LONG);
        let e = client.complete(&address, "/et").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported("terminal_complete".into()));
        client.close_terminal(&address).unwrap();
    }
}
