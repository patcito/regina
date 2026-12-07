//! COMPAT.md W7a: the viewer size policy. The PTY has one size; with
//! `size_policy` the screen that lays the terminal out keeps it while it shows
//! the terminal, whatever another screen does (opening it, coming to the
//! front, typing, resizing). Every other size-policy viewer is told the grid
//! and draws it at its own scale. Legacy attaches keep W7 (w15 in framed.rs).

use regina_conformance::wire::*;
use regina_conformance::{Framed, Server, T, framed_server, framed_unix, spawn_sh};
use serde_json::{Value, json};
use std::time::Duration;

/// Frame kind VIEW and its states (W2, W7a).
const VIEW: u8 = 15;
const HIDDEN: u8 = 0;
const VISIBLE: u8 = 1;
const FOCUSED: u8 = 2;

/// The desktop's and the phone's grids.
const DESK: (u64, u64) = (190, 48);
const PHONE: (u64, u64) = (55, 40);

/// Longer than the core's VIEW settle (200 ms), with room for a slow runner.
const SETTLE: Duration = Duration::from_millis(700);

async fn attach(f: &Framed, params: Value) -> (u32, Value) {
    let r = f.call("terminal.attach", params).await;
    let ch = r["channel"].as_u64().expect("channel") as u32;
    (ch, r)
}

async fn size(f: &Framed, t: &str) -> (u64, u64) {
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    (g["cols"].as_u64().unwrap(), g["rows"].as_u64().unwrap())
}

/// Polls until the terminal is `want`, or panics after `d`.
async fn wait_size(f: &Framed, t: &str, want: (u64, u64), d: Duration, why: &str) {
    let deadline = tokio::time::Instant::now() + d;
    loop {
        let now = size(f, t).await;
        if now == want {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("{why}: size {now:?}, wanted {want:?}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Stays `want` for all of `d` (a passive viewer must not move it).
async fn holds_size(f: &Framed, t: &str, want: (u64, u64), d: Duration, why: &str) {
    let deadline = tokio::time::Instant::now() + d;
    while tokio::time::Instant::now() < deadline {
        assert_eq!(size(f, t).await, want, "{why}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn policy(t: &str, (cols, rows): (u64, u64), view: &str) -> Value {
    json!({"terminal": t, "cols": cols, "rows": rows, "size_policy": true, "view": view})
}

fn resize(cols: u64, rows: u64) -> Vec<u8> {
    let mut p = (cols as u16).to_le_bytes().to_vec();
    p.extend((rows as u16).to_le_bytes());
    p
}

/// The RESIZE frames a viewer was told on `ch`, in order (draining the rest).
async fn told(f: &Framed, ch: u32) -> Vec<(u64, u64)> {
    f.drain()
        .await
        .into_iter()
        .filter(|fr| fr.channel == ch && fr.kind == RESIZE && fr.payload.len() == 4)
        .map(|fr| {
            let p = &fr.payload;
            (u16::from_le_bytes([p[0], p[1]]) as u64, u16::from_le_bytes([p[2], p[3]]) as u64)
        })
        .collect()
}

/// The desktop opens the terminal focused: it takes the size, as before.
async fn desk(f: &Framed, t: &str) -> u32 {
    let (ch, r) = attach(f, policy(t, DESK, "focused")).await;
    assert_eq!(r["size_policy"], true, "the core confirms the policy: {r}");
    wait_size(f, t, DESK, T, "a focused viewer opening the terminal sizes it").await;
    ch
}

#[tokio::test(flavor = "multi_thread")]
async fn w7a_hello_lists_size_policy_and_the_reply_confirms_only_when_asked() {
    let (_s, f) = framed_server().await;
    let features = f.hello["features"].as_array().unwrap();
    assert!(features.iter().any(|x| x == "size_policy"), "{features:?}");
    let t = spawn_sh(&f, "ask").await;
    let (_, legacy) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24})).await;
    assert!(legacy.get("size_policy").is_none(), "a legacy attach reply keeps its shape: {legacy}");
    let (_, asked) = attach(&f, policy(&t, (80, 24), "visible")).await;
    assert_eq!(asked["size_policy"], true);
    let (_, observer) = attach(&f, json!({"terminal": t, "cols": 80, "rows": 24, "observe": true, "size_policy": true})).await;
    assert_eq!(observer["size_policy"], false, "an observer never takes part");
    let bad = f.call_raw("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24, "size_policy": true, "view": "dim"})).await;
    assert_eq!(bad["error"]["data"]["kind"], "invalid_params", "{bad}");
}

/// The bug report: a phone opening the desktop's terminal (attach, its own
/// RESIZE, FOCUS) narrowed the desktop to the phone's width. A viewer that is
/// not the one in use never sets the size, and is told the grid to draw.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_viewer_that_only_looks_never_sets_the_size() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "look").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    phone.send(p, RESIZE, &resize(50, 30));
    phone.send(p, FOCUS, &[1]);
    holds_size(&f, &t, DESK, SETTLE, "attach, RESIZE and FOCUS of a viewer not in use").await;
    // It draws the desktop's grid: RESIZE with it comes before its first paint.
    let first = phone.frame_where(T, |fr| fr.channel == p && (fr.kind == RESIZE || fr.kind == DATA)).await.unwrap();
    assert_eq!(first.kind, RESIZE, "the grid comes before the paint");
    assert_eq!(first.payload, resize(DESK.0, DESK.1));
    // A hidden viewer (an app in the background, a headless bridge) never
    // does either, even when it types.
    let (h, _) = attach(&phone, policy(&t, (20, 10), "hidden")).await;
    phone.send(h, DATA, b"\x1b");
    holds_size(&f, &t, DESK, SETTLE, "a hidden viewer").await;
    let g = f.call("terminal.get", json!({"terminal": t})).await;
    let views: Vec<Value> = g["viewers"].as_array().unwrap().iter().map(|v| v["view"].clone()).collect();
    assert!(views.contains(&json!("focused")) && views.contains(&json!("hidden")), "{g}");
    let _ = d;
}

/// A core whose screens that have the size keep it while hidden for `away`
/// seconds (config `size_away`, default 300).
async fn server_away(away: f64) -> (Server, Framed) {
    let s = Server::new();
    s.write_config(&format!("size_away = {away}\n"));
    s.start();
    let f = framed_unix(&s.socket(), json!({"generation": 1, "framed": true, "client": "conformance"})).await;
    (s, f)
}

/// The 0.1.46 report: the desktop shows the terminal (its window focused,
/// then not: the person picked up the phone), the phone opens the same space
/// in front and is used (VIEW focused, keys, its keyboard's RESIZE). The
/// desktop keeps its grid all along and is never told another one: opening
/// a second screen never changes what the first one shows. The phone draws
/// the desktop's grid fitted to its own canvas.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_second_screen_never_changes_the_first_ones_grid() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "first").await;
    let d = desk(&f, &t).await;
    let _ = told(&f, d).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone opened in front, the desktop in front").await;
    for (desk_view, why) in [(VISIBLE, "the desktop's window not focused"), (HIDDEN, "the desktop's window covered or minimised")] {
        f.send(d, VIEW, &[desk_view]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
        phone.send(p, VIEW, &[FOCUSED]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
        phone.send(p, DATA, b"\x1b");
        phone.send(p, RESIZE, &resize(55, 22));
        holds_size(&f, &t, DESK, SETTLE, why).await;
        phone.send(p, FOCUS, &[1]);
        phone.send(p, VIEW, &[HIDDEN]);
        phone.send(p, VIEW, &[FOCUSED]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
    }
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop back in front").await;
    assert!(told(&f, d).await.is_empty(), "the desktop was never told another grid");
    assert_eq!(told(&phone, p).await.last().copied().unwrap_or(DESK), DESK, "the phone draws the desktop's grid");
    // A second phone viewer, and the first one leaving: still nothing.
    let (p2, _) = attach(&phone, policy(&t, (40, 30), "visible")).await;
    phone.send(p2, DATA, b"\x1b");
    phone.send(p, CLOSE, b"");
    phone.send(p2, CLOSE, b"");
    holds_size(&f, &t, DESK, SETTLE, "phone viewers come and go").await;
    assert!(told(&f, d).await.is_empty(), "the desktop was never told another grid");
    // The shell itself never saw another size (a line of its own: the
    // phone's ESC keys are still in the line editor).
    f.send(d, DATA, b"\x03");
    f.data_until(d, b"$ ", T).await.expect("a fresh prompt");
    f.send(d, DATA, b"stty size\r");
    f.data_until(d, b"48 190", T).await.expect("the program's size is the desktop's");
}

/// The screen that has the size leaves (it detaches, or stays hidden past
/// `size_away`): the screen in use then lays the terminal out, the phone's
/// keyboard moves it as on a local terminal, and the first screen, back, draws
/// that grid until the phone in turn goes away.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_the_size_moves_only_when_its_screen_goes_away() {
    let (s, f) = server_away(0.6).await;
    let t = spawn_sh(&f, "away").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    // Hidden for less than size_away: kept.
    f.send(d, VIEW, &[HIDDEN]);
    phone.send(p, DATA, b"\x1b");
    holds_size(&f, &t, DESK, Duration::from_millis(300), "the desktop hidden for a moment").await;
    // Past it: the phone's next use takes it.
    tokio::time::sleep(Duration::from_millis(600)).await;
    holds_size(&f, &t, DESK, Duration::from_millis(100), "nothing used since").await;
    let _ = told(&f, d).await;
    phone.send(p, VIEW, &[FOCUSED]);
    wait_size(&f, &t, PHONE, T, "the phone in use, the desktop away").await;
    phone.send(p, RESIZE, &resize(55, 22));
    wait_size(&f, &t, (55, 22), T, "the phone's keyboard: its own size, at once").await;
    // The desktop back in front draws the phone's grid; the phone keeps it.
    f.send(d, VIEW, &[FOCUSED]);
    f.send(d, DATA, b"\x1b");
    holds_size(&f, &t, (55, 22), SETTLE, "the phone on screen keeps it").await;
    assert_eq!(told(&f, d).await.last(), Some(&(55, 22)), "the desktop is told the grid it draws");
    // The phone put away past size_away: the desktop's next use.
    phone.send(p, VIEW, &[HIDDEN]);
    tokio::time::sleep(Duration::from_millis(900)).await;
    f.send(d, VIEW, &[FOCUSED]);
    wait_size(&f, &t, DESK, T, "the desktop used, the phone away").await;
    // The holder detaching hands it over at once.
    let (p2, _) = attach(&phone, policy(&t, (40, 30), "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the desktop keeps it").await;
    f.send(d, CLOSE, b"");
    wait_size(&f, &t, (40, 30), T, "the desktop closed").await;
    let _ = p2;
}

/// The phone was in front all along and its keyboard comes up only after the
/// desktop has been hidden past `size_away`: its RESIZE moves the program to
/// the phone, and the phone then has the size for good. The desktop coming
/// back on screen draws the phone's grid and never takes it back while the
/// phone shows it (no flap back to the desktop's grid under the phone).
#[tokio::test(flavor = "multi_thread")]
async fn w7a_the_owners_resize_makes_it_the_holder() {
    let (s, f) = server_away(0.4).await;
    let t = spawn_sh(&f, "resize-holder").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone opened in front").await;
    f.send(d, VIEW, &[HIDDEN]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop hidden, nothing used since").await;
    phone.send(p, RESIZE, &resize(55, 22));
    wait_size(&f, &t, (55, 22), T, "the phone's keyboard, the desktop away").await;
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, (55, 22), SETTLE, "the desktop back: the phone keeps it").await;
    assert_eq!(told(&f, d).await.last(), Some(&(55, 22)), "the desktop draws the phone's grid");
}

/// Two windows (or a pane next to the focused one) showing one terminal: the
/// one that has the size keeps it, and a click or keys in the other change
/// nothing, in front or not. With no screen keeping it, the first one that
/// shows the terminal lays it out, focused or only visible.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_the_first_screen_that_shows_it_lays_it_out() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "panes").await;
    let (a, _) = attach(&f, policy(&t, DESK, "visible")).await;
    wait_size(&f, &t, DESK, T, "a pane shown, nobody else").await;
    let _ = told(&f, a).await;
    let other = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (b, _) = attach(&other, policy(&t, (120, 30), "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "a second window in front").await;
    other.send(b, DATA, b"\x1b");
    other.send(b, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "used in the second window").await;
    f.send(a, VIEW, &[FOCUSED]);
    f.send(a, VIEW, &[VISIBLE]);
    other.send(b, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "the first one clicked and left").await;
    assert!(told(&f, a).await.is_empty(), "the first one is never told another grid");
    // A hidden attach never lays it out, even with nobody keeping the size.
    f.send(a, CLOSE, b"");
    wait_size(&f, &t, (120, 30), T, "the one left").await;
    let (h, _) = attach(&f, policy(&t, (20, 10), "hidden")).await;
    f.send(h, DATA, b"\x1b");
    holds_size(&f, &t, (120, 30), SETTLE, "a hidden viewer").await;
}

/// A phone woken for a moment reports its canvas as it comes to the front
/// (VIEW focused, its RESIZE) and is locked again within the settle: the
/// program never reflows, the RESIZE waits for the settle like the VIEW. A
/// flood of VIEW frames settles once, on the last one.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_resize_during_the_settle_waits_for_it() {
    let (s, f) = server_away(0.3).await;
    let t = spawn_sh(&f, "wake").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "opened in the background").await;
    // The desktop away past size_away (else the phone never takes it).
    f.send(d, VIEW, &[HIDDEN]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop away").await;
    let _ = told(&f, d).await;
    phone.send(p, VIEW, &[FOCUSED]);
    phone.send(p, RESIZE, &resize(55, 22));
    phone.send(p, VIEW, &[HIDDEN]);
    holds_size(&f, &t, DESK, SETTLE, "woken and locked within the settle").await;
    assert!(told(&f, d).await.is_empty(), "the desktop is told no grid at all");
    // Kept in front this time: the settle takes the size it reported last.
    for _ in 0..200 {
        phone.send(p, VIEW, &[VISIBLE]);
        phone.send(p, VIEW, &[FOCUSED]);
    }
    phone.send(p, RESIZE, &resize(56, 21));
    wait_size(&f, &t, (56, 21), T, "the phone in front, at its latest size").await;
}

/// The desktop that has the size blurs and comes back within the settle (a
/// notification takes the focus for a moment) while the phone, in front too,
/// is typed into: nothing moves, and the desktop is never told another grid.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_key_during_the_holders_focus_bounce_moves_nothing() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "bounce").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone opened in front while the desktop is in use").await;
    let _ = told(&f, d).await;
    f.send(d, VIEW, &[HIDDEN]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    phone.send(p, DATA, b"\x1b");
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "a key in the bounce").await;
    assert!(told(&f, d).await.is_empty(), "the desktop never reflowed");
}

/// A legacy viewer next to size-policy ones keeps W7 exactly: it claims on
/// attach, RESIZE, FOCUS and input.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_legacy_viewers_keep_the_last_active_rule() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "old").await;
    let _d = desk(&f, &t).await;
    let old = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (o, _) = attach(&old, json!({"terminal": t, "cols": 60, "rows": 20})).await;
    wait_size(&f, &t, (60, 20), T, "an old app attaching still sizes it").await;
    old.send(o, RESIZE, &resize(70, 21));
    wait_size(&f, &t, (70, 21), T, "an old app's RESIZE").await;
    // An old app gets no RESIZE frames (it is not an observer).
    assert!(told(&old, o).await.is_empty(), "legacy viewers are never told the grid");
}
