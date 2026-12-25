//! regina-client against a real regina-core: pairing, QUIC and the TCP
//! fallback, a shell's input and output, resize, lists, completion, restart,
//! refusals. `mobile/tests/run.sh client` builds the core and runs these.

mod common;

use common::*;
use regina_client::*;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(20);

#[test]
fn pair_then_run_a_shell_over_quic() {
    let core = Core::start();
    // What `rgn pair` prints is the core's address, pin and own token.
    let code = core.pairing();
    assert_eq!(code.core_id, core.core_id());
    assert_eq!(code.cert_pin, core.pin());
    assert_eq!(code.token, TOKEN, "the code carries quic_auth_token itself");
    assert_eq!(code.quic, [format!("127.0.0.1:{}", core.quic)]);
    assert_eq!(code.tcp, [format!("127.0.0.1:{}", core.tcp)]);
    let host = pairing::host(&code);
    assert_eq!(host.core_id.as_deref(), Some(core.core_id().as_str()));
    // Making a code changes nothing on the core: no file, nothing to list.
    let before = core.state_files();
    core.pairing();
    assert_eq!(core.state_files(), before, "pair is stateless");

    let client = Client::connect(host, quick());
    let features = connected(&client);
    assert_eq!(transport(&client), Transport::Quic);
    assert!(features.regina_echo && features.terminal_complete && features.automatic_input, "{features:?}");
    assert!(features.key_datagrams, "a direct QUIC client gets ordered key datagrams");
    assert_eq!(regina_wire_version(&features.version), env_version());
    // hello names the device (its own key).
    let whoami = client.call("server.clients", serde_json::json!({})).unwrap();
    assert!(whoami.to_string().contains("regina-mobile"), "{whoami}");

    let address = shell(&client);
    until("the new terminal in the list", LONG, || client.terminals().into_iter().find(|t| t.address == address));
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    screen.pump(&att, Duration::from_millis(300));
    let seqs = type_keys(&att, "echo hello-$((6*7))\r");
    assert_eq!(seqs.first(), Some(&1), "sequenced input starts at 1");
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    screen.until(&att, "hello-42", LONG);
    // The core acknowledges the input (PTY_STATE or the echo-sync datagram).
    let last = *seqs.last().unwrap();
    let acked = |s: &Screen| s.saw(|e| matches!(e, TermEvent::PtyState { ack_seq, .. } if *ack_seq >= last));
    let deadline = std::time::Instant::now() + LONG;
    while !acked(&screen) {
        assert!(std::time::Instant::now() < deadline, "no input ACK");
        screen.pump(&att, Duration::from_millis(100));
    }

    // Resize, as the shell sees it.
    att.resize(100, 30).unwrap();
    type_keys(&att, "stty size\r");
    screen.until(&att, "30 100", LONG);

    // Lists and workspaces follow the core's events.
    let info = until("size in the list", LONG, || {
        client.terminals().into_iter().find(|t| t.address == address && t.cols == 100)
    });
    assert!(info.live);
    assert_eq!(info.cwd, "/");
    assert!(client.workspaces().iter().any(|w| w.folder == "/" && w.sessions.iter().any(|s| s.address == address)));

    // terminal.complete, while bash is in the foreground.
    let c = until("completion", LONG, || client.complete(&address, "/et").ok().filter(|c| !c.entries.is_empty()));
    assert!(c.entries.iter().any(|(n, k)| n == "etc" && k == "dir"), "{c:?}");
    assert_eq!(c.shell, "bash");

    // A big paste goes on the stream, in order with the keys.
    let paste = format!("echo {}\r", "x".repeat(3000));
    att.send_input(paste.as_bytes()).unwrap();
    type_keys(&att, "echo after-paste\r");
    screen.until(&att, "after-paste\r\n", LONG);
    assert!(screen.text.contains(&"x".repeat(3000)));

    // History of events.
    assert!(client.history().iter().any(|e| matches!(e.event, Event::State(ConnectionState::Connected { .. }))));
    assert!(client.history().iter().any(|e| matches!(&e.event, Event::Core { kind, .. } if kind == "created")));

    // Close: the stream ends with the reason.
    client.close_terminal(&address).unwrap();
    let deadline = std::time::Instant::now() + LONG;
    while !screen.saw(|e| matches!(e, TermEvent::Closed { .. })) {
        assert!(std::time::Instant::now() < deadline, "no close");
        screen.pump(&att, Duration::from_millis(100));
    }
    assert!(att.send_input(b"x").is_err(), "a closed stream takes no input");
    client.disconnect();
    wait_for(&client, "disconnect", LONG, |s| *s == ConnectionState::Disconnected);
}

fn regina_wire_version(v: &str) -> (u64, u64, u64) {
    // The client reads `0.1.27` and `rgn 0.1.27` alike.
    let words: Vec<&str> = v.split_whitespace().collect();
    let last = words.last().copied().unwrap_or_default();
    let mut p = last.split('.').map(|n| n.parse::<u64>().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

fn env_version() -> (u64, u64, u64) {
    let out = std::process::Command::new(core_bin()).arg("--version").output().unwrap();
    regina_wire_version(String::from_utf8_lossy(&out.stdout).trim())
}

#[test]
fn the_tcp_fallback_carries_everything_when_udp_does_not_get_through() {
    let core = Core::start();
    let mut host = core.host();
    // Nothing answers QUIC there: the client falls back to TLS over TCP.
    host.address = format!("127.0.0.1:{}", free_port());
    let client = Client::connect(host, quick());
    let features = connected(&client);
    assert_eq!(transport(&client), Transport::TcpTls);
    assert!(features.regina_echo && !features.key_datagrams, "no datagrams over TCP: {features:?}");
    let address = shell(&client);
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    let seqs = type_keys(&att, "echo tcp-$((40+2))\r");
    assert_eq!(seqs[0], 1, "stream INPUT_SEQ is numbered too");
    screen.until(&att, "tcp-42", LONG);
    let last = *seqs.last().unwrap();
    let deadline = std::time::Instant::now() + LONG;
    while !screen.saw(|e| matches!(e, TermEvent::PtyState { ack_seq, .. } if *ack_seq >= last)) {
        assert!(std::time::Instant::now() < deadline, "no ACK over TCP");
        screen.pump(&att, Duration::from_millis(100));
    }
    // QUIC was tried first, and TCP in that same first attempt: the fallback
    // does not wait for a backoff (no "Waiting" state between them).
    let log: Vec<String> = client.history().iter().map(|e| e.event.to_string()).collect();
    assert!(log.iter().any(|l| l == "state: Connecting (attempt 1) over QUIC"), "{log:#?}");
    assert!(
        log.iter().any(|l| l.starts_with("dial: TCP+TLS") && l.contains("connected in")),
        "TCP came up in the first attempt: {log:#?}"
    );
    assert!(!log.iter().any(|l| l.starts_with("state: Waiting")), "no backoff between QUIC and TCP: {log:#?}");
}

#[test]
fn a_core_restart_is_resumed_with_the_same_terminal() {
    let core = Core::start();
    let client = Client::connect(core.host(), quick());
    connected(&client);
    let address = shell(&client);
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    type_keys(&att, "X=kept-across; echo before-$X\r");
    screen.until(&att, "before-kept-across", LONG);

    core.restart();
    let deadline = std::time::Instant::now() + LONG;
    while !screen.saw(|e| matches!(e, TermEvent::Resumed)) {
        assert!(
            std::time::Instant::now() < deadline,
            "never resumed: {:?}\n{:?}\n{:?}",
            client.state(),
            screen.events.iter().filter(|e| !matches!(e, TermEvent::Output(_))).collect::<Vec<_>>(),
            client
                .history()
                .iter()
                .map(|e| format!("{:?}", e.event).chars().take(120).collect::<String>())
                .collect::<Vec<_>>()
        );
        screen.pump(&att, Duration::from_millis(100));
    }
    assert!(screen.saw(|e| matches!(e, TermEvent::Suspended)), "the drop was reported first");
    connected(&client);
    // The same shell (its variable survived), input numbered from 1 again.
    let seqs = type_keys(&att, "echo after-$X\r");
    assert_eq!(seqs[0], 1);
    screen.until(&att, "after-kept-across", LONG);
}

#[test]
fn a_wrong_token_or_pin_stops_for_good() {
    let core = Core::start();
    // QUIC says "unauthorized": refused at once.
    let mut bad = core.host();
    bad.token = "not-the-token-0123456789".into();
    let client = Client::connect(bad.clone(), quick());
    let st = wait_for(&client, "refusal", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
    assert!(
        matches!(st, ConnectionState::Failed { error } if error.kind == ErrorKind::AuthRejected),
        "{:?}",
        client.state()
    );
    assert_eq!(client.call("terminal.list", serde_json::json!({})).unwrap_err().kind, ErrorKind::NotConnected);
    // TCP only: the core closes the stream; twice in a row is a refusal.
    bad.address = format!("127.0.0.1:{}", free_port());
    let client = Client::connect(bad, quick());
    let st = wait_for(&client, "TCP refusal", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
    assert!(matches!(st, ConnectionState::Failed { error } if error.kind == ErrorKind::AuthRejected));

    // Another certificate than the pinned one, on both transports.
    for quic in [true, false] {
        let mut pinned = core.host();
        pinned.cert_pin = "00".repeat(32);
        if !quic {
            pinned.address = format!("127.0.0.1:{}", free_port());
        }
        let client = Client::connect(pinned, quick());
        let st = wait_for(&client, "pin refusal", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
        assert!(matches!(&st, ConnectionState::Failed { error } if error.kind == ErrorKind::CertMismatch), "{st:?}");
    }

    // A core with another id at the paired address.
    let mut other = core.host();
    other.core_id = Some("someone-else".into());
    let client = Client::connect(other, quick());
    let st = wait_for(&client, "wrong core", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
    assert!(matches!(&st, ConnectionState::Failed { error } if error.kind == ErrorKind::WrongCore), "{st:?}");
    // reconnect() tries again (and fails again the same way).
    client.reconnect();
    wait_for(&client, "retry", LONG, |s| {
        matches!(s, ConnectionState::Connecting { .. } | ConnectionState::Failed { .. })
    });
}

/// Another device behind this device's address keeps presenting a wrong
/// token, so the core throttles that address (COMPAT D3): one token check a
/// second, the other connections refused as busy before the handshake. This
/// device, with the right token, must keep retrying with backoff and get in,
/// never stop as if its own token were refused. Over QUIC and over TCP.
#[test]
fn a_device_behind_a_throttled_address_still_gets_in() {
    let core = Core::start();
    let failed = |c: &Client| c.history().iter().any(|e| matches!(e.event, Event::State(ConnectionState::Failed { .. })));
    // A refusal as busy was seen, and retried as a reachability problem.
    let busy = |c: &Client| {
        c.history().iter().any(|e| {
            matches!(&e.event, Event::State(ConnectionState::Backoff { error, .. })
                if error.kind == ErrorKind::Unreachable && error.retryable())
        })
    };
    // QUIC: one refusal per wrong-token client; ten start the throttle.
    let mut bad = core.host();
    bad.token = "not-the-token-0123456789".into();
    bad.tcp_address = None;
    for _ in 0..10 {
        let c = Client::connect(bad.clone(), quick());
        wait_for(&c, "a wrong token refused", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
        c.disconnect();
    }
    // This device, QUIC only, right away: refused as busy, retried, then in.
    let mut quic = core.host();
    quic.tcp_address = None;
    let good = Client::connect(quic, quick());
    connected(&good);
    assert_eq!(transport(&good), Transport::Quic);
    assert!(busy(&good), "the throttled address was refused as busy first: {:?}", good.history());
    assert!(!failed(&good), "never stopped as refused: {:?}", good.history());
    good.disconnect();

    // TCP only (a QUIC address that fails at once, so TCP is dialled at once):
    // a wrong token is two refusals in a row; five clients are ten.
    bad.address = "127.0.0.1:0".into();
    bad.tcp_address = core.host().tcp_address;
    for _ in 0..5 {
        let c = Client::connect(bad.clone(), quick());
        wait_for(&c, "a wrong TCP token refused", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
        c.disconnect();
    }
    let mut tcp = core.host();
    tcp.address = bad.address.clone();
    let good = Client::connect(tcp, quick());
    connected(&good);
    assert_eq!(transport(&good), Transport::TcpTls);
    assert!(busy(&good), "refused as busy first: {:?}", good.history());
    assert!(!failed(&good), "never stopped as refused: {:?}", good.history());
    let log = std::fs::read_to_string(core.root.join("state/regina-core").join(&core.session).join("core.log")).unwrap_or_default();
    assert_eq!(log.matches("presented 10 wrong tokens").count(), 2, "both transports throttled the address: {log}");
}

/// A code edited to name another token, pin or core is refused by the
/// connection (the code itself carries no signature to check), on QUIC and on
/// the TCP fallback alike; one with neither address works over TCP alone.
#[test]
fn an_edited_pairing_code_does_not_connect() {
    let core = Core::start();
    let code = core.pairing();
    let refused = |edit: &dyn Fn(&mut Pairing), tcp_only: bool| {
        let mut p = code.clone();
        edit(&mut p);
        if tcp_only {
            p.quic = vec![format!("127.0.0.1:{}", free_port())];
        }
        let host = pairing::host_from_uri(&p.to_uri()).unwrap();
        let client = Client::connect(host, quick());
        match wait_for(&client, "refusal", LONG, |s| matches!(s, ConnectionState::Failed { .. })) {
            ConnectionState::Failed { error } => error.kind,
            _ => unreachable!(),
        }
    };
    for tcp_only in [false, true] {
        assert_eq!(refused(&|p| p.token = "not-the-token-0123456789".into(), tcp_only), ErrorKind::AuthRejected);
        assert_eq!(refused(&|p| p.cert_pin = "00".repeat(32), tcp_only), ErrorKind::CertMismatch);
        assert_eq!(refused(&|p| p.core_id = "someone-else".into(), tcp_only), ErrorKind::WrongCore);
    }
    // TCP only, as `pair` writes it for a core without quic_listen.
    let tcp = Pairing { quic: vec![], ..code.clone() };
    let client = Client::connect(pairing::host_from_uri(&tcp.to_uri()).unwrap(), quick());
    connected(&client);
    assert_eq!(transport(&client), Transport::TcpTls);
    assert!(client.call("terminal.list", serde_json::json!({})).is_ok());
}

#[test]
fn the_polled_port_carries_a_session_without_blocking_its_caller() {
    use regina_client::port::{Network, PortEvent, Request};
    let core = Core::start();
    let net = Network::new(quick());
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = woken.clone();
    net.set_waker(move |_| {
        w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&PortEvent) -> bool| -> PortEvent {
        until(what, LONG, || {
            seen.extend(net.drain().into_iter().map(|(c, e)| {
                assert_eq!(c, conn);
                e
            }));
            let at = seen.iter().position(pred)?;
            Some(seen.remove(at))
        })
    };
    wait("connected", &|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })));
    let create =
        net.request(conn, Request::Create { cwd: Some("/tmp".into()), space: None, tab: None, cols: 80, rows: 24, on: None }).unwrap();
    let PortEvent::Reply { result: Ok(address), .. } =
        wait("created", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == create))
    else {
        panic!("create failed")
    };
    wait(
        "listed",
        &|e| matches!(e, PortEvent::Topology { workspaces } if workspaces.iter().any(|w| w.sessions.iter().any(|s| s.address == address))),
    );
    let attach =
        net.request(conn, Request::Attach { terminal: address.clone(), cols: 80, rows: 24, history: 0 }).unwrap();
    let PortEvent::Reply { result, .. } =
        wait("attached", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == attach))
    else {
        unreachable!()
    };
    result.unwrap();
    let seq = net
        .request(conn, Request::Input { terminal: address.clone(), bytes: b"echo port-$((2*21))\r".to_vec() })
        .unwrap();
    assert_eq!(seq, 1);
    let mut text = String::new();
    until("output", LONG, || {
        for (_, e) in net.drain() {
            if let PortEvent::Term { event: TermEvent::Output(b), .. } = e {
                text.push_str(&String::from_utf8_lossy(&b));
            }
        }
        text.contains("port-42").then_some(())
    });
    assert!(woken.load(std::sync::atomic::Ordering::Relaxed) > 0, "the waker ran");
    let rename = net.request(conn, Request::Rename { terminal: address.clone(), name: "renamed".into() }).unwrap();
    let close = net.request(conn, Request::Close { terminal: address.clone() }).unwrap();
    let mut replies = std::collections::HashMap::new();
    let mut closed = false;
    until("rename, close and the stream's end", LONG, || {
        for (_, e) in net.drain() {
            match e {
                PortEvent::Reply { request, result } => {
                    replies.insert(request, result);
                }
                PortEvent::Term { event: TermEvent::Closed { .. }, .. } => closed = true,
                _ => {}
            }
        }
        (replies.contains_key(&rename) && replies.contains_key(&close) && closed).then_some(())
    });
    assert!(replies[&rename].is_ok() && replies[&close].is_ok(), "{replies:?}");
    assert!(net.request(conn, Request::Input { terminal: address, bytes: b"x".to_vec() }).is_err());
    net.hang_up(conn);
    assert!(net.state(conn).is_none());
}

/// A UI that stops draining (the app in the background) does not make the
/// phone buffer a busy terminal's output without end: the port stops taking
/// from the stream, so the core stops sending. Draining again resumes it.
#[test]
fn an_undrained_port_holds_a_bounded_amount_of_output() {
    use regina_client::port::{MAX_QUEUED_OUTPUT, Network, PortEvent, Request};
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let reply = |number: u64| {
        until("reply", LONG, || {
            net.drain().into_iter().find_map(|(_, e)| match e {
                PortEvent::Reply { request, result } if request == number => Some(result),
                _ => None,
            })
        })
    };
    until("connected", LONG, || matches!(net.state(conn), Some(ConnectionState::Connected { .. })).then_some(()));
    let create = net.request(conn, Request::Create { cwd: Some("/".into()), space: None, tab: None, cols: 80, rows: 24, on: None }).unwrap();
    let address = reply(create).unwrap();
    let attach =
        net.request(conn, Request::Attach { terminal: address.clone(), cols: 80, rows: 24, history: 0 }).unwrap();
    reply(attach).unwrap();
    // About 16 MB of output (past the core's own 4 MiB per viewer), and nobody draining for a while.
    net.request(
        conn,
        Request::Input {
            terminal: address.clone(),
            bytes: b"yes 0123456789abcdef | head -c 16000000; echo end-$((6*7))\r".to_vec(),
        },
    )
    .unwrap();
    std::thread::sleep(Duration::from_secs(4));
    let held: usize = net
        .drain()
        .into_iter()
        .map(|(_, e)| match e {
            PortEvent::Term { event: TermEvent::Output(b), .. } => b.len(),
            _ => 0,
        })
        .sum();
    // The limit, plus what one stream window let through before the port stopped.
    assert!(held > 0, "some output arrived");
    assert!(held <= MAX_QUEUED_OUTPUT + (1 << 20), "{held} bytes held for a UI that was not draining");
    // Draining again: the stream goes on to its end.
    let mut tail = String::new();
    until("the end of the output", Duration::from_secs(60), || {
        for (_, e) in net.drain() {
            if let PortEvent::Term { event: TermEvent::Output(b), .. } = e {
                tail.push_str(&String::from_utf8_lossy(&b));
                if tail.len() > 4096 {
                    tail.drain(..tail.len() - 4096);
                }
            }
        }
        tail.contains("end-42").then_some(())
    });
    net.hang_up(conn);
}

/// A link whose addresses a real phone cannot use, the way LTE behind a VPN
/// meets a core that ranked its tailnet and LAN candidates first: the first
/// address of the list drops packets and its UDP port is black-holed, the
/// first TCP address accepts and never speaks. The connection still comes up
/// over TCP+TLS on a later address, quickly, and the log says which attempt
/// timed out and which one won.
#[test]
fn a_dead_first_address_and_a_black_holed_udp_path_still_connect_over_tcp() {
    let core = Core::start();
    // A UDP socket nobody reads: no reply, no ICMP, the carrier's black hole.
    let holed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead_udp: std::net::SocketAddr = holed.local_addr().unwrap();
    let dead_udp2 = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead_udp2 = dead_udp2.local_addr().unwrap();
    // A TCP listener that accepts and never answers the TLS handshake.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_addr = silent.local_addr().unwrap().to_string();
    let code = Pairing {
        quic: vec![dead_udp.to_string(), dead_udp2.to_string()],
        tcp: vec![silent_addr, format!("127.0.0.1:{}", core.tcp)],
        ..core.pairing()
    };
    let host = pairing::host(&code);
    assert_eq!(host.quic().len(), 2, "every QUIC candidate the link named is kept");
    let started = std::time::Instant::now();
    let client = Client::connect(host, Options::default());
    let features = connected(&client);
    let elapsed = started.elapsed();
    assert_eq!(transport(&client), Transport::TcpTls, "QUIC was black-holed, TCP came up");
    assert!(elapsed < Duration::from_secs(5), "connected in {elapsed:?}, not after a long QUIC wait");
    assert!(features.regina_echo);
    // The connection log names each attempt (with its transport and reason)
    // and the winner, with the time-to-connect. The QUIC attempt that lost the
    // race reports when its own budget runs out, which is why this waits.
    let dials = || -> Vec<String> { client.history().iter().map(|e| e.event.to_string()).collect() };
    until("the QUIC timeout in the log", Duration::from_secs(6), || {
        dials().into_iter().find(|l| l.starts_with("dial: QUIC") && l.contains(&dead_udp.to_string()) && l.contains("timed out"))
    });
    let log = dials();
    assert!(
        log.iter().any(|l| l.contains(&format!("TCP+TLS 127.0.0.1:{}", core.tcp)) && l.contains("connected in")),
        "no winner in the log: {log:#?}"
    );
    // And it is a working connection, not only a handshake.
    let address = shell(&client);
    assert!(!address.is_empty());
    // The host remembers where it got through, so the next attempt starts there.
    assert_eq!(
        client.host().last_good,
        Some(LastGood { address: format!("127.0.0.1:{}", core.tcp), transport: Transport::TcpTls })
    );
    client.disconnect();
}

/// Nothing answers on either transport: the state gives the reason (a timeout
/// naming the transport), and attempts back off instead of spinning, so the
/// app can say why rather than showing an attempt count for ever.
#[test]
fn nothing_answering_says_timed_out_and_backs_off() {
    let holed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead_udp: std::net::SocketAddr = holed.local_addr().unwrap();
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = Host {
        name: "silent".into(),
        address: dead_udp.to_string(),
        tcp_address: Some(silent.local_addr().unwrap().to_string()),
        cert_pin: "ab".repeat(32),
        token: TOKEN.into(),
        ..Host::default()
    };
    let options = Options { connect_timeout: Duration::from_secs(6), ..quick() };
    let started = std::time::Instant::now();
    let client = Client::connect(host, options);
    let st = wait_for(&client, "a backoff", LONG, |s| matches!(s, ConnectionState::Backoff { .. }));
    assert!(started.elapsed() < Duration::from_secs(10), "gave a reason in {:?}", started.elapsed());
    let ConnectionState::Backoff { attempt, retry_in_ms, error } = &st else { unreachable!() };
    assert_eq!(error.kind, ErrorKind::Timeout, "{error:?}");
    assert!(error.message.contains("timed out"), "{error:?}");
    assert!(*retry_in_ms > 0, "it waits before trying again");
    assert!(*attempt >= 1);
    // A second attempt happens (the loop is alive), and the wait grows.
    let next = wait_for(&client, "a second attempt", LONG, |s| {
        matches!(s, ConnectionState::Backoff { attempt, .. } if *attempt > 1)
    });
    let ConnectionState::Backoff { retry_in_ms: later, .. } = next else { unreachable!() };
    assert!(later >= *retry_in_ms, "{later} waits less than {retry_in_ms}");
    // Nothing is logged as a connection attempt that never went out.
    let log: Vec<String> = client.history().iter().map(|e| e.event.to_string()).collect();
    assert!(log.iter().any(|l| l.starts_with("dial: QUIC") && l.contains("timed out")), "{log:#?}");
    assert!(log.iter().any(|l| l.starts_with("dial: TCP+TLS")), "{log:#?}");
}

/// Dropping a client (or disconnecting it) while it dials does not wait for
/// the dial's handshake budget: the UI thread that drops it is never held.
#[test]
fn dropping_a_client_mid_dial_returns_at_once() {
    // TCP that accepts and never speaks TLS, QUIC that never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = Host {
        name: "silent".into(),
        address: format!("127.0.0.1:{}", free_port()),
        tcp_address: Some(silent.local_addr().unwrap().to_string()),
        cert_pin: "ab".repeat(32),
        token: TOKEN.into(),
        core_id: None,
        ..Host::default()
    };
    let options = Options { connect_timeout: Duration::from_secs(8), ..quick() };
    for disconnect_first in [false, true] {
        let client = Client::connect(host.clone(), options.clone());
        wait_for(&client, "dialing", LONG, |s| matches!(s, ConnectionState::Connecting { .. }));
        std::thread::sleep(Duration::from_millis(200));
        let t = std::time::Instant::now();
        if disconnect_first {
            client.disconnect();
            wait_for(&client, "disconnected", Duration::from_secs(2), |s| matches!(s, ConnectionState::Disconnected));
        }
        drop(client);
        assert!(t.elapsed() < Duration::from_secs(2), "drop waited {:?} for a dial", t.elapsed());
    }
}

/// The workspace document the port reads and writes with a version: a write against an old
/// version comes back as the conflict with what the core holds, and a space's terminal carries
/// the `regina.space` and `regina.tab` labels it was made with.
#[test]
fn the_port_reads_and_writes_the_workspace_document_with_a_version() {
    use regina_client::port::{Network, PortEvent, Request};
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&PortEvent) -> bool| -> PortEvent {
        until(what, LONG, || {
            seen.extend(net.drain().into_iter().map(|(_, e)| e));
            let at = seen.iter().position(pred)?;
            Some(seen.remove(at))
        })
    };
    wait("connected", &|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })));
    let mut reply = |request: Request| -> serde_json::Value {
        let n = net.request(conn, request).unwrap();
        let PortEvent::Reply { result, .. } = wait("reply", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == n)) else {
            unreachable!()
        };
        serde_json::from_str(&result.unwrap()).unwrap()
    };
    let name = "regina-app".to_string();
    let first = reply(Request::DocGet { name: name.clone(), on: None });
    assert!(first["value"].is_null());
    let v0 = first["version"].as_u64().unwrap();
    let doc = serde_json::json!({"spaces": [{"id": "sp1", "name": "work", "folder": "/w", "tabs": [], "color": "teal"}]});
    let written = reply(Request::DocSet { name: name.clone(), version: v0, value: doc.to_string(), on: None });
    let v1 = written["version"].as_u64().unwrap();
    assert!(v1 > v0 && written["conflict"].is_null());
    // The same old version again: refused, with what the core holds.
    let other = serde_json::json!({"spaces": [{"id": "sp2", "tabs": []}]});
    let refused = reply(Request::DocSet { name: name.clone(), version: v0, value: other.to_string(), on: None });
    assert_eq!(refused["conflict"], true);
    assert_eq!(refused["version"].as_u64(), Some(v1));
    assert_eq!(refused["value"], doc, "nothing of ours was written, and nothing of theirs lost");
    // A shell made for that space and tab carries both labels.
    let created = net
        .request(conn, Request::Create { cwd: Some("/tmp".into()), space: Some("sp1".into()), tab: Some("tb1".into()), cols: 80, rows: 24, on: None })
        .unwrap();
    let PortEvent::Reply { result: Ok(address), .. } =
        wait("created", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == created))
    else {
        panic!("create failed")
    };
    let got = core.ok(&["get", &address, "--json"]);
    let labels = got.to_string();
    assert!(labels.contains("regina.space") && labels.contains("sp1") && labels.contains("regina.tab") && labels.contains("tb1"), "{labels}");
}

/// A call the port has no typed request for (`machine.list`, `machine.add`, ...) goes to the core as
/// it is and comes back as JSON text, or as the core's own refusal.
#[test]
fn the_port_passes_a_machine_call_to_the_core_and_returns_its_answer_or_its_refusal() {
    use regina_client::port::{Network, PortEvent, Request};
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&PortEvent) -> bool| -> PortEvent {
        until(what, LONG, || {
            seen.extend(net.drain().into_iter().map(|(_, e)| e));
            let at = seen.iter().position(pred)?;
            Some(seen.remove(at))
        })
    };
    wait("connected", &|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })));
    let mut call = |method: &str, params: serde_json::Value| -> std::result::Result<serde_json::Value, String> {
        let n = net.request(conn, Request::Rpc { method: method.into(), params: params.to_string() }).unwrap();
        let PortEvent::Reply { result, .. } = wait("reply", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == n)) else {
            unreachable!()
        };
        result.map(|text| serde_json::from_str(&text).unwrap()).map_err(|e| e.message)
    };
    // A new core reaches no machine.
    let listed = call("machine.list", serde_json::json!({})).unwrap();
    assert_eq!(listed["machines"], serde_json::json!([]));
    // Unknown names are the core's own refusal, with its words.
    let missing = call("machine.rm", serde_json::json!({"machine": "nobody"})).unwrap_err();
    assert!(missing.contains("nobody"), "{missing}");
    let renamed = call("machine.rename", serde_json::json!({"machine": "nobody", "new_name": "x"})).unwrap_err();
    assert!(renamed.contains("nobody"), "{renamed}");
    // An address ssh cannot reach is refused and nothing is added.
    let added = call("machine.add", serde_json::json!({"target": "no-such-host.invalid", "name": "ghost"}));
    assert!(added.is_err(), "{added:?}");
    assert_eq!(call("machine.list", serde_json::json!({})).unwrap()["machines"], serde_json::json!([]));
    assert!(call("machine.nope", serde_json::json!({})).is_err());
}

/// project.icon over the polled port, the way the app's sidebar asks it: the core lists the
/// feature, finds the icon where the files are and sends it base64; the ALPN, the hello and every
/// other call are as before (an app that does not know the feature ignores it).
#[test]
fn the_port_asks_a_projects_icon_of_a_core_that_lists_project_icon() {
    use regina_client::port::{Network, PortEvent, Request};
    let core = Core::start();
    let proj = core.root.join("proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::create_dir_all(proj.join("public")).unwrap();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4"/></svg>"#;
    std::fs::write(proj.join("public/favicon.svg"), svg).unwrap();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&PortEvent) -> bool| -> PortEvent {
        until(what, LONG, || {
            seen.extend(net.drain().into_iter().map(|(_, e)| e));
            let at = seen.iter().position(pred)?;
            Some(seen.remove(at))
        })
    };
    let PortEvent::State(ConnectionState::Connected { features, .. }) =
        wait("connected", &|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })))
    else {
        unreachable!()
    };
    assert!(features.all.iter().any(|f| f == "project_icon"), "{features:?}");
    let mut call = |params: serde_json::Value| -> std::result::Result<serde_json::Value, String> {
        let n = net.request(conn, Request::Rpc { method: "project.icon".into(), params: params.to_string() }).unwrap();
        let PortEvent::Reply { result, .. } = wait("reply", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == n)) else {
            unreachable!()
        };
        result.map(|text| serde_json::from_str(&text).unwrap()).map_err(|e| e.message)
    };
    let r = call(serde_json::json!({"cwd": proj.join("src")})).unwrap();
    assert_eq!(r["root"], serde_json::json!(std::fs::canonicalize(&proj).unwrap()));
    assert_eq!(r["icon"]["mime"], "image/svg+xml");
    assert_eq!(r["icon"]["name"], "favicon.svg");
    assert_eq!(r["icon"]["bytes"], svg.len());
    let none = call(serde_json::json!({"cwd": core.root.join("state")})).unwrap();
    assert_eq!(none["icon"], serde_json::Value::Null);
    assert!(call(serde_json::json!({})).is_err(), "cwd is required");
}

#[test]
fn the_port_runs_a_typed_exec_on_the_core_and_answers_its_output_decoded() {
    use regina_client::exec::ExecCall;
    use regina_client::port::{Network, PortEvent, Request};
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&PortEvent) -> bool| -> PortEvent {
        until(what, LONG, || {
            seen.extend(net.drain().into_iter().map(|(_, e)| e));
            let at = seen.iter().position(pred)?;
            Some(seen.remove(at))
        })
    };
    wait("connected", &|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })));
    let mut run = |call: ExecCall| -> std::result::Result<serde_json::Value, String> {
        let n = net.request(conn, Request::Exec(call)).unwrap();
        let PortEvent::Reply { result, .. } = wait("reply", &|e| matches!(e, PortEvent::Reply { request, .. } if *request == n)) else {
            unreachable!()
        };
        result.map(|text| serde_json::from_str(&text).unwrap()).map_err(|e| e.message)
    };
    // argv in a folder: its output comes back as text, its exit code with it.
    let dir = std::env::temp_dir().join(format!("regina-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = run(ExecCall { argv: vec!["pwd".into()], cwd: Some(dir.display().to_string()), ..Default::default() }).unwrap();
    assert_eq!(out["code"], 0, "{out}");
    assert_eq!(out["stdout"].as_str().unwrap().trim_end(), std::fs::canonicalize(&dir).unwrap().display().to_string());
    // A shell line with stdin and an environment; a failing one keeps its code and stderr.
    let out = run(ExecCall {
        line: Some("cat; printf ' %s' \"$REGINA_X\"; echo oops >&2; exit 3".into()),
        env: vec![("REGINA_X".into(), "y".into())],
        input: Some(b"in".to_vec()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(out["stdout"], "in y");
    assert_eq!(out["stderr"], "oops\n");
    assert_eq!(out["code"], 3);
    // A machine the core does not know is the core's refusal, named.
    let refused = run(ExecCall { argv: vec!["true".into()], on: Some("nobody".into()), ..Default::default() }).unwrap_err();
    assert!(refused.contains("nobody"), "{refused}");
    // Nothing to run never reaches the core.
    assert!(run(ExecCall::default()).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Clicking a localhost link on a remote core forwards it on 127.0.0.1 over `tunnel.open`,
/// reuses the forward on repeat clicks, falls back when the port is already taken locally,
/// and reports `NothingListening` when nothing answers on the remote port.
#[test]
fn the_port_forwards_remote_localhost_and_reuses_it() {
    use regina_client::forward::ForwardError;
    use regina_client::port::{Network, PortEvent};
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};

    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    let mut seen = Vec::new();
    until("connected", LONG, || {
        seen.extend(net.drain().into_iter().map(|(_, e)| e));
        seen.iter()
            .position(|e| matches!(e, PortEvent::State(ConnectionState::Connected { .. })))
    });

    // Start a real TCP echo service on loopback (simulating a dev server on the remote core).
    let srv = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let remote_port = srv.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for incoming in srv.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = incoming;
                let mut buf = [0u8; 1024];
                if let Ok(n) = s.read(&mut buf)
                    && n > 0
                {
                    let _ = s.write_all(&buf[..n]);
                }
            });
        }
    });

    // 1. Nothing listening on an unused port -> NothingListening.
    let dead_port = free_port();
    let err = net.forward_localhost(conn, dead_port, Some("127.0.0.1")).unwrap_err();
    assert!(matches!(err, ForwardError::NothingListening { port, .. } if port == dead_port), "{err:?}");

    // 2. Forward the live service: local port falls back (since `srv` already holds `remote_port`).
    let first = net.forward_localhost(conn, remote_port, Some("127.0.0.1")).unwrap();
    assert!(!first.reused);
    assert_ne!(first.local_port, remote_port);

    // Real TCP bytes flow through 127.0.0.1:<local_port> -> regina-client -> tunnel.open -> regina-core -> srv!
    let mut sock = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, first.local_port))).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    sock.write_all(b"ping-over-tunnel").unwrap();
    let mut got = [0u8; 32];
    let n = sock.read(&mut got).unwrap();
    assert_eq!(&got[..n], b"ping-over-tunnel");

    // 3. Second call reuses the exact same local port.
    let second = net.forward_localhost(conn, remote_port, Some("127.0.0.1")).unwrap();
    assert!(second.reused);
    assert_eq!(second.local_port, first.local_port);

    net.hang_up(conn);
}
