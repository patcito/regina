#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};

/// A local core with `rohan` added over a fake ssh: the line is ssh's stdio.
fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

/// A server "on rohan" (the same host): echoes what it reads until the end,
/// then closes. Returns its port.
fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut sock = sock;
                let mut buf = [0; 8192];
                while let Ok(n) = sock.read(&mut buf) {
                    if n == 0 || sock.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

fn connections(s: &Session, local: u64) -> u64 {
    let list = s.json(&["forward", "ls"]);
    let found = list["forwards"].as_array().unwrap().iter().find(|f| f["local"] == local).cloned();
    found.map_or(u64::MAX, |f| f["connections"].as_u64().unwrap())
}

#[test]
fn a_forward_carries_connections_both_ways_with_flow_control_and_counts_them() {
    let (_rohan, s) = with_rohan();
    let port = echo_server();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({}));

    let added = s.json(&["forward", "add", "--on", "rohan", &port.to_string()]);
    let local = added["local"].as_u64().unwrap();
    assert_eq!(added["created"], true);
    assert_eq!(added["url"], format!("http://127.0.0.1:{local}"));
    assert_eq!((added["machine"].as_str(), added["port"].as_u64()), (Some("rohan"), Some(port as u64)));
    let again = s.json(&["forward", "add", "--on", "rohan", &port.to_string()]);
    assert_eq!((again["created"].as_bool(), again["local"].as_u64()), (Some(false), Some(local)), "idempotent");
    let event = next_event(&mut events, |m| m["params"]["type"] == "forward");
    assert_eq!(
        (event["params"]["data"]["change"].as_str(), &event["params"]["data"]["local"]),
        (Some("added"), &json!(local))
    );

    // Far more than one credit window each way, and our end closing first.
    let sent: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let mut sock = TcpStream::connect(("127.0.0.1", local as u16)).unwrap();
    let mut writer = sock.try_clone().unwrap();
    let to_send = sent.clone();
    let writing = std::thread::spawn(move || {
        writer.write_all(&to_send).unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
    });
    let mut got = Vec::new();
    sock.read_to_end(&mut got).unwrap();
    writing.join().unwrap();
    assert!(got == sent, "echoed {} of {} bytes, intact: {}", got.len(), sent.len(), got[..] == sent[..got.len()]);

    let mut open = TcpStream::connect(("127.0.0.1", local as u16)).unwrap();
    open.write_all(b"hi").unwrap();
    let mut two = [0; 2];
    open.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"hi");
    wait_until("one connection carried", || connections(&s, local) == 1);
    next_event(&mut events, |m| {
        m["params"]["data"]["change"] == "connections" && m["params"]["data"]["connections"] == 1
    });

    let removed = s.json(&["forward", "rm", &local.to_string()]);
    assert_eq!(removed["local"], local);
    next_event(&mut events, |m| m["params"]["data"]["change"] == "removed");
    assert_eq!(open.read(&mut two).unwrap_or(0), 0, "its connections close");
    assert!(TcpStream::connect(("127.0.0.1", local as u16)).is_err(), "nothing listens any more");
    assert_eq!(s.json(&["forward", "ls"])["forwards"], json!([]));
}

#[test]
fn a_forward_to_nothing_closes_its_connections_and_ports_are_checked() {
    let (_rohan, s) = with_rohan();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let nothing = free.local_addr().unwrap().port();
    drop(free);
    let local = s.json(&["forward", "add", "--on", "rohan", &nothing.to_string()])["local"].as_u64().unwrap();
    let mut sock = TcpStream::connect(("127.0.0.1", local as u16)).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    assert_eq!(sock.read(&mut [0; 8]).unwrap_or(0), 0, "closed: nothing answers there");
    wait_until("no connections left", || connections(&s, local) == 0);

    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port().to_string();
    let (_, err) = s.err(&["forward", "add", "--on", "rohan", "9", "--local", &busy_port]);
    assert_eq!(err["error"]["kind"], "taken", "{err}");
    let (_, err) = s.err(&["forward", "add", "--on", "gondor", "9"]);
    assert_eq!(err["error"]["kind"], "machine_unknown", "{err}");
    let (_, err) = s.err(&["forward", "rm", "1"]);
    assert_eq!(err["error"]["kind"], "not_found", "{err}");
}

#[test]
fn a_forward_that_reaches_itself_is_refused_instead_of_looping() {
    let (_rohan, s) = with_rohan();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    // rohan is this host: its 127.0.0.1:<port> is the forward itself.
    s.json(&["forward", "add", "--on", "rohan", &port, "--local", &port]);
    let mut sock = TcpStream::connect(("127.0.0.1", port.parse().unwrap())).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    assert_eq!(sock.read(&mut [0; 8]).unwrap(), 0, "its end: nothing there but itself");
    drop(sock); // ours too: a half-closed connection lives until both ends are done
    wait_until("no connections left", || connections(&s, port.parse().unwrap()) == 0);
}

#[test]
fn a_forward_keeps_the_port_number_when_free_on_another_host() {
    let rohan = Session::new();
    let state = rohan.root.join("state/herdr-core/test");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("core.json"), r#"{"id":"0123456789abcdef","name":"elsewhere"}"#).unwrap();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let added = s.json(&["forward", "add", "--on", "rohan", &port.to_string()]);
    assert_eq!(added["local"], port, "{added}");
}

/// rohan, on this host, with a core named otherwise (made before a rename).
fn with_renamed_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let state = rohan.root.join("state/herdr-core/test");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("core.json"), r#"{"id":"0123456789abcdef","name":"elsewhere"}"#).unwrap();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

/// A service that tells, over the returned channel, what it read before its end.
fn service(serve: impl Fn(TcpStream) + Send + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            serve(sock);
        }
    });
    port
}

#[test]
fn removing_a_forward_closes_the_connection_at_the_service_too() {
    let (_rohan, s) = with_rohan();
    let (tx, rx) = std::sync::mpsc::channel();
    let port = service(move |mut sock| {
        let mut byte = [0; 1];
        sock.read_exact(&mut byte).unwrap();
        sock.write_all(&byte).unwrap(); // confirm the remote socket is established before removal
        let _ = tx.send(sock.read(&mut byte));
    });
    let local = s.json(&["forward", "add", "--on", "rohan", &port.to_string()])["local"].as_u64().unwrap();
    let mut sock = TcpStream::connect(("127.0.0.1", local as u16)).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    sock.write_all(b"x").unwrap();
    let mut reply = [0; 1];
    sock.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"x");
    s.json(&["forward", "rm", &local.to_string()]);
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the service saw its end").unwrap(), 0);
}

#[test]
fn a_service_that_finishes_writing_still_hears_the_client() {
    let (_rohan, s) = with_rohan();
    let (tx, rx) = std::sync::mpsc::channel();
    let port = service(move |mut sock| {
        sock.write_all(b"a").unwrap();
        sock.shutdown(Shutdown::Write).unwrap(); // its last word; it still listens
        let mut b = [0; 1];
        let _ = tx.send(sock.read_exact(&mut b).map(|()| b[0]));
    });
    let local = s.json(&["forward", "add", "--on", "rohan", &port.to_string()])["local"].as_u64().unwrap();
    let mut sock = TcpStream::connect(("127.0.0.1", local as u16)).unwrap();
    let mut got = Vec::new();
    sock.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"a");
    sock.write_all(b"b").unwrap();
    let heard = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert_eq!(heard.unwrap(), b'b', "the client's byte after the service's end");
}

#[test]
fn a_forward_that_reaches_itself_is_refused_even_when_the_names_differ() {
    let (_rohan, s) = with_renamed_rohan();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    s.json(&["forward", "add", "--on", "rohan", &port.to_string(), "--local", &port.to_string()]);
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    assert_eq!(sock.read(&mut [0; 8]).unwrap(), 0, "its end: nothing there but itself");
    drop(sock); // ours too: a half-closed connection lives until both ends are done
    wait_until("no connections left", || connections(&s, port as u64) == 0);
}

/// One port with a different program on each loopback: `--host ::1` (what an
/// `http://[::1]:<port>` link names) reaches the IPv6 one; without it, the
/// IPv4 one, as before. Forwards are told apart by their loopback.
#[test]
fn a_forward_to_the_ipv6_loopback_reaches_the_program_listening_there() {
    let Ok(v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback here: skipped");
        return;
    };
    let port = v6.local_addr().unwrap().port();
    let Ok(v4) = TcpListener::bind(("127.0.0.1", port)) else {
        eprintln!("port {port} is taken on 127.0.0.1: skipped");
        return;
    };
    for (listener, name) in [(v6, b"six"), (v4, b"for")] {
        std::thread::spawn(move || {
            for mut sock in listener.incoming().flatten() {
                let _ = sock.write_all(name);
            }
        });
    }
    let (_rohan, s) = with_rohan();
    let read = |host, local: u64| {
        let mut sock = TcpStream::connect((host, local as u16)).unwrap();
        sock.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut got = [0; 3];
        sock.read_exact(&mut got).unwrap();
        got
    };
    let six = s.json(&["forward", "add", "--on", "rohan", &port.to_string(), "--host", "::1"]);
    assert_eq!(six["host"], "::1");
    let plain = s.json(&["forward", "add", "--on", "rohan", &port.to_string()]);
    assert_ne!(six["local"], plain["local"], "two forwards: one per loopback");
    assert!(plain.get("host").is_none());
    assert_eq!(six["url"], format!("http://[::1]:{}", six["local"]));
    assert_eq!(&read("::1", six["local"].as_u64().unwrap()), b"six");
    assert_eq!(&read("127.0.0.1", plain["local"].as_u64().unwrap()), b"for");
    let localhost = s.json(&["forward", "add", "--on", "rohan", &port.to_string(), "--host", "localhost"]);
    let local = localhost["local"].as_u64().unwrap();
    assert_eq!(localhost["url"], format!("http://localhost:{local}"));
    assert_eq!(&read("127.0.0.1", local), b"for");
    assert_eq!(&read("::1", local), b"for");
    let again = s.json(&["forward", "add", "--on", "rohan", &port.to_string(), "--host", "[::1]"]);
    assert_eq!((again["created"].as_bool(), &again["local"]), (Some(false), &six["local"]), "idempotent per loopback");
    let (code, bad) = s.err(&["forward", "add", "--on", "rohan", &port.to_string(), "--host", "10.0.0.1"]);
    assert_ne!(code, 0, "{bad}");
}

#[test]
fn a_localhost_forward_carries_tls_for_the_original_hostname() {
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned};
    use std::sync::Arc;
    use std::time::Duration;

    let rcgen::CertifiedKey { cert, key_pair } = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into())
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let service = std::thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(Arc::new(server)).unwrap(), sock);
        let mut request = [0; 2];
        tls.read_exact(&mut request).unwrap();
        assert_eq!(tls.conn.server_name(), Some("localhost"));
        assert_eq!(&request, b"go");
        tls.write_all(b"ok").unwrap();
        tls.flush().unwrap();
    });

    let (_rohan, s) = with_rohan();
    let forward = s.json(&["forward", "add", "--on", "rohan", &port.to_string(), "--host", "localhost"]);
    let local = forward["local"].as_u64().unwrap() as u16;
    let authority = forward["url"].as_str().unwrap().strip_prefix("http://").unwrap();
    let (host, _) = authority.split_once(':').unwrap();
    let config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let conn = ClientConnection::new(Arc::new(config), host.to_owned().try_into().unwrap()).unwrap();
    let sock = TcpStream::connect((host, local)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut tls = StreamOwned::new(conn, sock);
    tls.write_all(b"go").unwrap();
    tls.flush().unwrap();
    let mut response = [0; 2];
    tls.read_exact(&mut response).unwrap();
    assert_eq!(&response, b"ok");
    service.join().unwrap();
}
