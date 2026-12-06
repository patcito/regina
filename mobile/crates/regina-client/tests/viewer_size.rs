//! COMPAT W7a through regina-client against a real regina-core: the desktop
//! and the phone (two clients) on one terminal. The phone opening it, sizing
//! its canvas and focusing it never narrows the desktop; the phone in front
//! (VIEW focused) takes the size like a local terminal, and the phone put
//! away (VIEW hidden) gives the desktop its size back. Every viewer is told
//! the grid (RESIZE) to draw it.

mod common;

use common::*;
use regina_client::*;
use regina_wire::frame::{VIEW_FOCUSED, VIEW_HIDDEN};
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
fn the_phone_never_narrows_the_desktop_and_takes_the_size_only_in_front() {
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

    // Picked up: its app in front, showing the terminal.
    p.view(VIEW_FOCUSED).unwrap();
    until("the phone's size", LONG, || {
        ps.pump(&p, Duration::from_millis(50));
        (size_of(&desk, &address) == (55, 22)).then_some(())
    });
    until("the desktop told the phone's grid", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (grid_told(&ds) == Some((55, 22))).then_some(())
    });

    // Put away: the desktop's size again, and the desktop draws it.
    p.view(VIEW_HIDDEN).unwrap();
    until("the desktop's size back", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (size_of(&desk, &address) == (190, 48) && grid_told(&ds) == Some((190, 48))).then_some(())
    });
    // The shell sees it.
    type_keys(&d, "stty size\r");
    ds.until(&d, "48 190", LONG);
}
