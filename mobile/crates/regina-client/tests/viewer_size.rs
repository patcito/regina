//! COMPAT W7a through regina-client against a real regina-core: the desktop
//! and the phone (two clients) on one terminal. The size is the screen
//! focused last: the phone opening it without being focused on it, sizing
//! its canvas, its FOCUS frame, being hidden or shown never change the
//! desktop's size; the phone focused (or typed into) takes it, the desktop
//! focused again takes it back, one new grid per real change. Every viewer
//! is told the grid (RESIZE) to draw it.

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
fn the_phone_never_narrows_the_desktop_until_it_is_focused() {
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

    // The phone opens it in the background: attach at its size, its canvas's RESIZE and FOCUS frame.
    let phone = Client::connect(core.host(), quick());
    connected(&phone);
    let p = phone.attach_terminal(&address, opts(55, 40)).unwrap();
    p.view(VIEW_VISIBLE).unwrap();
    p.resize(55, 22).unwrap();
    p.focus(true).unwrap();
    let mut ps = Screen::new();
    ps.pump(&p, Duration::from_millis(800));
    assert_eq!(size_of(&desk, &address), (190, 48), "the screenshots' bug: the phone narrowed the desktop");
    assert_eq!(grid_told(&ps), Some((190, 48)), "the phone is told the desktop's grid and draws it");
    // The desktop's window behind another one, then covered: losing the focus hands nothing over.
    for view in [VIEW_VISIBLE, VIEW_HIDDEN] {
        d.view(view).unwrap();
        p.view(VIEW_HIDDEN).unwrap();
        p.view(VIEW_VISIBLE).unwrap();
        ps.pump(&p, Duration::from_millis(700));
        ds.pump(&d, Duration::from_millis(50));
        assert_eq!(size_of(&desk, &address), (190, 48), "view {view}: nothing focused the phone");
    }
    assert_eq!(grid_told(&ds), None, "the desktop was never told another grid");

    // The phone focused: its own size, and its keyboard moves it like a local terminal.
    p.view(VIEW_FOCUSED).unwrap();
    until("the phone's size", LONG, || {
        ps.pump(&p, Duration::from_millis(50));
        (size_of(&desk, &address) == (55, 22)).then_some(())
    });
    p.resize(55, 30).unwrap();
    until("the phone's keyboard", LONG, || {
        ps.pump(&p, Duration::from_millis(50));
        (size_of(&desk, &address) == (55, 30)).then_some(())
    });
    until("the desktop told the phone's grid", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (grid_told(&ds) == Some((55, 30))).then_some(())
    });
    // The desktop focused again: its own size back. The phone closing then changes nothing.
    d.view(VIEW_FOCUSED).unwrap();
    until("the desktop's size again", LONG, || {
        ds.pump(&d, Duration::from_millis(50));
        (size_of(&desk, &address) == (190, 48)).then_some(())
    });
    drop(p);
    ds.pump(&d, Duration::from_millis(700));
    assert_eq!(size_of(&desk, &address), (190, 48));
    type_keys(&d, "stty size\r");
    ds.until(&d, "48 190", LONG);
}

/// The desktop and the phone typed into in turn: a key is a focus, so the size follows the screen typed
/// into last, one new grid per switch (never more, never a storm), and every key reaches the shell from both.
#[test]
fn two_screens_typed_into_in_turn_follow_the_last_one_once_per_switch() {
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
    p.view(VIEW_VISIBLE).unwrap();
    let mut ps = Screen::new();
    ps.pump(&p, Duration::from_millis(500));
    ds.pump(&d, Duration::from_millis(50));
    ds.events.clear();
    for round in 0..3 {
        type_keys(&p, &format!("echo phone{round}\r"));
        ps.until(&p, &format!("\rphone{round}"), LONG);
        until("the phone's size", LONG, || (size_of(&desk, &address) == (45, 40)).then_some(()));
        type_keys(&d, &format!("echo desk{round}\r"));
        ds.until(&d, &format!("\rdesk{round}"), LONG);
        until("the desktop's size", LONG, || (size_of(&desk, &address) == (190, 48)).then_some(()));
    }
    ds.pump(&d, Duration::from_millis(300));
    let grids: Vec<_> = ds.events.iter().filter_map(|e| if let TermEvent::Resized { cols, rows } = e { Some((*cols, *rows)) } else { None }).collect();
    assert_eq!(grids, [(45, 40), (190, 48)].repeat(3), "one grid per switch");
    type_keys(&d, "stty size\r");
    ds.until(&d, "48 190", LONG);
}
