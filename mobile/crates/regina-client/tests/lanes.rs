//! The port's request lanes against a real regina-core: an attach never waits
//! behind slow requests. A click on a terminal used to queue its attach behind
//! every `machine.exec` the desktop sidebar's git had in flight (and the git
//! look the click itself asks for), on one worker thread: six local
//! `git rev-parse` runs put an attach at 550 ms instead of 15 ms, and a machine
//! that answers in 300 ms at 2.3 s.

mod common;

use common::*;
use regina_client::ConnectionState;
use regina_client::exec::ExecCall;
use regina_client::port::{Network, PortEvent, Request};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);

fn connected(net: &Network, conn: u64) {
    until("connected", LONG, || {
        net.drain().into_iter().any(|(c, e)| c == conn && matches!(e, PortEvent::State(ConnectionState::Connected { .. }))).then_some(())
    });
}

/// A slow `machine.exec` (a git on a slow machine) in flight, then an attach: the
/// attach answers, and its screen arrives, long before the exec does.
#[test]
fn an_attach_does_not_wait_behind_slow_execs() {
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    connected(&net, conn);
    let create =
        net.request(conn, Request::Create { cwd: Some("/tmp".into()), space: None, tab: None, cols: 80, rows: 24, on: None }).unwrap();
    let address = until("created", LONG, || {
        net.drain().into_iter().find_map(|(_, e)| match e {
            PortEvent::Reply { request, result } if request == create => Some(result.expect("create")),
            _ => None,
        })
    });
    // Three execs that each take 1.5 s: on one worker they held an attach for 4.5 s.
    let slow = Duration::from_millis(1500);
    let execs: Vec<u64> = (0..3)
        .map(|_| {
            let call = ExecCall { line: Some(format!("sleep {}", slow.as_secs_f32())), timeout_secs: Some(30), ..Default::default() };
            net.request(conn, Request::Exec(call)).unwrap()
        })
        .collect();
    let asked = Instant::now();
    let attach = net.request(conn, Request::Attach { terminal: address.clone(), cols: 80, rows: 24, history: 100 }).unwrap();
    let (mut replied, mut streamed, mut execs_done) = (None, None, 0);
    until("the attach, its stream and the execs", Duration::from_secs(30), || {
        for (_, e) in net.drain() {
            match e {
                PortEvent::Reply { request, result } if request == attach => {
                    result.expect("attach");
                    replied.get_or_insert(asked.elapsed());
                }
                PortEvent::Reply { request, .. } if execs.contains(&request) => execs_done += 1,
                PortEvent::Term { terminal, .. } if terminal == address => {
                    streamed.get_or_insert(asked.elapsed());
                }
                _ => {}
            }
        }
        (replied.is_some() && streamed.is_some() && execs_done == execs.len()).then_some(())
    });
    let (replied, streamed) = (replied.unwrap(), streamed.unwrap());
    assert!(replied < slow, "the attach waited for an exec: answered after {replied:?}");
    assert!(streamed < slow, "the screen waited for an exec: first stream event after {streamed:?}");
    // The execs still ran, in order, on their own lane.
    assert!(asked.elapsed() >= slow * 3, "the execs ran side by side, not one after another");
    net.hang_up(conn);
}

/// Attaches run side by side: when one terminal is attached twice, the later
/// attach is the one whose stream is kept, and a detach while an attach is in
/// flight leaves nothing attached.
#[test]
fn the_latest_attach_of_a_terminal_wins_and_a_detach_cancels_one_in_flight() {
    let core = Core::start();
    let net = Network::new(quick());
    let conn = net.dial(core.host());
    connected(&net, conn);
    let create =
        net.request(conn, Request::Create { cwd: Some("/tmp".into()), space: None, tab: None, cols: 80, rows: 24, on: None }).unwrap();
    let address = until("created", LONG, || {
        net.drain().into_iter().find_map(|(_, e)| match e {
            PortEvent::Reply { request, result } if request == create => Some(result.expect("create")),
            _ => None,
        })
    });
    let first = net.request(conn, Request::Attach { terminal: address.clone(), cols: 80, rows: 24, history: 0 }).unwrap();
    let second = net.request(conn, Request::Attach { terminal: address.clone(), cols: 100, rows: 30, history: 0 }).unwrap();
    let mut answered = std::collections::HashSet::new();
    until("both attaches answered", LONG, || {
        for (_, e) in net.drain() {
            if let PortEvent::Reply { request, result } = e {
                result.expect("attach");
                answered.insert(request);
            }
        }
        (answered.contains(&first) && answered.contains(&second)).then_some(())
    });
    // One attachment is installed: input goes through, and the core sees one viewer of this app.
    net.request(conn, Request::Input { terminal: address.clone(), bytes: b"echo lanes-$((6*7))\r".to_vec() }).unwrap();
    let mut text = String::new();
    until("output", LONG, || {
        for (_, e) in net.drain() {
            if let PortEvent::Term { event: regina_client::TermEvent::Output(b), .. } = e {
                text.push_str(&String::from_utf8_lossy(&b));
            }
        }
        text.contains("lanes-42").then_some(())
    });
    let viewers = |core: &Core| -> usize {
        let v = core.ok(&["get", &address, "--json"]);
        v["viewers"].as_array().map_or(0, Vec::len)
    };
    until("one viewer", LONG, || (viewers(&core) == 1).then_some(()));
    // Detached right after asking: the attach in flight does not install itself afterwards.
    net.request(conn, Request::Detach { terminal: address.clone() }).unwrap();
    let again = net.request(conn, Request::Attach { terminal: address.clone(), cols: 80, rows: 24, history: 0 }).unwrap();
    net.request(conn, Request::Detach { terminal: address.clone() }).unwrap();
    until("the attach answered", LONG, || {
        net.drain().into_iter().any(|(_, e)| matches!(e, PortEvent::Reply { request, .. } if request == again)).then_some(())
    });
    assert!(net.request(conn, Request::Input { terminal: address.clone(), bytes: b"x".to_vec() }).is_err(), "nothing is attached");
    until("no viewer", LONG, || (viewers(&core) == 0).then_some(()));
    net.hang_up(conn);
}
