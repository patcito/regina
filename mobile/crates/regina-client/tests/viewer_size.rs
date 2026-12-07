//! COMPAT W7a through regina-client against a real regina-core: the desktop
//! and the phone (two clients) on one terminal. The phone opening it, sizing
//! its canvas, coming to the front and typing never changes the desktop's
//! size while the desktop shows the terminal (in front, behind another
//! window, or covered for less than the core's `size_away`). Once the
//! desktop closes it, the phone in use lays it out like a local terminal.
//! Every viewer is told the grid (RESIZE) to draw it.

mod common;

use common::*;
use regina_client::*;
use regina_wire::frame::{VIEW_FOCUSED, VIEW_HIDDEN, VIEW_VISIBLE};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(20);

fn opts(cols: u16, rows: u16) -> AttachOptions {
    AttachOptions { cols, rows, history: 100, observe: false }
}

fn size_of(client: &Client, address: &str) -> (u16, u16) {
    let t = client.call("terminal.get", serde_json::json!({"terminal": address})).unwrap();
    (t["cols"].as_u64().unwrap() as u16, t["rows"].as_u64().unwrap() as u16)
}

fn grid_told(screen: &Screen) -> Option<(u16, u16)> {
    screen.events.iter().rev().find_map(|e| match e {
        TermEvent::Resized { cols, rows } => Some((*cols, *rows)),
        _ => None,
    })
}

#[test]
fn the_phone_never_narrows_the_desktop_and_takes_the_size_once_it_is_gone() {
    let core = Core::start();
    let desk = Client::connect(core.host(), quick());
    assert!(connected(&desk).size_policy, "the core lists size_policy");
    let address = shell(&desk);
    until("the new terminal", LONG, || desk.terminals().into_iter().find(|t| t.address == address));
    let d = desk.attach_terminal(&address, opts(190, 48)).unwrap();
    d.view(VIEW_FOCUSED).unwrap();
    let mut ds = Screen::new();
    until("the desktop's size", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (size_of(&desk, &address) == (190, 48)).then_some(())
    });
    ds.events.clear();

    // The phone opens it: attach at its size, its canvas's RESIZE and FOCUS.
    let phone = Client::connect(core.host(), quick());
    connected(&phone);
    let p = phone.attach_terminal(&address, opts(55, 40)).unwrap();
    p.resize(55, 22).unwrap();
    p.focus(true).unwrap();
    let mut ps = Screen::new();
    ps.pump(&p, Duration::from_millis(800));
    assert_eq!(size_of(&desk, &address), (190, 48), "the screenshots' bug: the phone narrowed the desktop");
    assert_eq!(grid_told(&ps), Some((190, 48)), "the phone is told the desktop's grid and draws it");

    // The person picks the phone up: the desktop's window behind another one,
    // then covered; the phone in front and typed into. The desktop keeps it.
    for view in [VIEW_VISIBLE, VIEW_HIDDEN] {
        d.view(view).unwrap();
        p.view(VIEW_FOCUSED).unwrap();
        type_keys(&p, ":\r");
        ps.pump(&p, Duration::from_millis(700));
        ds.pump(&d, Duration::from_millis(50));
        assert_eq!(size_of(&desk, &address), (190, 48), "view {view}: the phone in use leaves the desktop's size");
    }
    assert_eq!(grid_told(&ds), None, "the desktop was never told another grid");

    // The desktop closes it: the phone in use lays it out at once, and its
    // keyboard moves it like a local terminal.
    drop(d);
    until("the phone's size", LONG, || {
        ps.pump(&p, Duration::from_millis(50));
        (size_of(&desk, &address) == (55, 22)).then_some(())
    });
    p.resize(55, 30).unwrap();
    until("the phone's keyboard", LONG, || {
        ps.pump(&p, Duration::from_millis(50));
        (size_of(&desk, &address) == (55, 30)).then_some(())
    });
    // The desktop opens it again: it draws the phone's grid, fitted.
    let d = desk.attach_terminal(&address, opts(190, 48)).unwrap();
    d.view(VIEW_FOCUSED).unwrap();
    let mut ds = Screen::new();
    until("the desktop told the phone's grid", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (grid_told(&ds) == Some((55, 30))).then_some(())
    });
    type_keys(&d, "stty size\r");
    ds.until(&d, "30 55", LONG);
}

/// The 0.1.44 report: the desktop and the phone attached and in front at the
/// same time, with different aspect ratios, typed into in turn. Every key
/// reaches the shell from both, and the PTY never leaves the size of the
/// screen that had it, so neither screen is told the other's grid (it would
/// reflow to the other one's ratio).
#[test]
fn two_screens_in_front_typed_into_in_turn_keep_one_size() {
    let core = Core::start();
    let desk = Client::connect(core.host(), quick());
    connected(&desk);
    let address = shell(&desk);
    until("the new terminal", LONG, || desk.terminals().into_iter().find(|t| t.address == address));
    let d = desk.attach_terminal(&address, opts(190, 48)).unwrap();
    d.view(VIEW_FOCUSED).unwrap();
    let mut ds = Screen::new();
    until("the desktop's size", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (size_of(&desk, &address) == (190, 48)).then_some(())
    });
    let phone = Client::connect(core.host(), quick());
    connected(&phone);
    let p = phone.attach_terminal(&address, opts(45, 40)).unwrap();
    p.view(VIEW_FOCUSED).unwrap();
    let mut ps = Screen::new();
    ps.pump(&p, Duration::from_millis(500));
    ds.pump(&d, Duration::from_millis(50));
    ds.events.clear();
    for round in 0..3 {
        type_keys(&p, &format!("echo phone{round}\r"));
        p.view(VIEW_FOCUSED).unwrap();
        ps.until(&p, &format!("\rphone{round}"), LONG);
        type_keys(&d, &format!("echo desk{round}\r"));
        d.view(VIEW_FOCUSED).unwrap();
        ds.until(&d, &format!("\rdesk{round}"), LONG);
        ps.pump(&p, Duration::from_millis(300));
        assert_eq!(size_of(&desk, &address), (190, 48), "round {round}: the desktop's size");
    }
    assert_eq!(grid_told(&ds), None, "the desktop was never told another grid");
    assert_eq!(grid_told(&ps), Some((190, 48)), "the phone draws the desktop's grid");
    type_keys(&p, "stty size\r");
    ps.until(&p, "48 190", LONG);
}
