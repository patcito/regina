//! COMPAT.md W7a: the viewer size policy. The PTY has one size; with
//! `size_policy` it follows the viewer the person is using (focused, typing),
//! never one that only looks (an unfocused pane, a phone in the background, a
//! headless bridge). Every size-policy viewer is told the grid and draws it
//! at its own scale. Legacy attaches keep W7 (w15 in framed.rs).

use regina_conformance::wire::*;
use regina_conformance::{Framed, T, framed_server, framed_unix, spawn_sh};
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

/// The owner's correction: picking the phone up (its app in front, showing
/// the terminal) once the desktop is no longer in front (its window lost the
/// focus, the screen locked) fits the PTY to the phone like a local
/// terminal; putting it away returns the desktop's size at once. Nothing to
/// press.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_the_phone_in_front_takes_the_size_and_gives_it_back() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "front").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "opened in the background").await;
    f.send(d, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop only on screen, nothing else used").await;
    let _ = told(&f, d).await;
    phone.send(p, VIEW, &[FOCUSED]);
    wait_size(&f, &t, PHONE, T, "the phone in front").await;
    // The desktop is told the phone's grid: it draws it, it never re-sizes it.
    assert_eq!(told(&f, d).await.last(), Some(&PHONE), "the desktop hears the new grid");
    // The phone's keyboard comes up: its own RESIZE applies at once (it is in use).
    phone.send(p, RESIZE, &resize(55, 22));
    wait_size(&f, &t, (55, 22), T, "the viewer in use resizes like a local terminal").await;
    // The phone goes to the background: back to the desktop.
    phone.send(p, VIEW, &[HIDDEN]);
    wait_size(&f, &t, DESK, T, "the phone put away").await;
    assert_eq!(told(&f, d).await.last(), Some(&DESK), "the desktop draws its own size again");
    // Opened focused (the app in front when it attaches): at once.
    let (p2, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    wait_size(&f, &t, PHONE, T, "attached focused").await;
    // Detaching the viewer in use gives the size back at once.
    phone.send(p2, CLOSE, b"");
    wait_size(&f, &t, DESK, T, "the phone closed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn w7a_typing_takes_the_size_and_a_detach_falls_back() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "type").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    // Typing on the phone while the desktop is in front types, nothing more.
    phone.send(p, DATA, b"\x1b");
    holds_size(&f, &t, DESK, SETTLE, "the desktop in front keeps its size").await;
    // The desktop leaves the front: the next key on the phone takes it, at once.
    f.send(d, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "nothing used since").await;
    phone.send(p, DATA, b"\x1b");
    wait_size(&f, &t, PHONE, T, "typing is use").await;
    // The desktop types back while the phone is in front: it types, no reflow.
    f.send(d, DATA, b"\x1b");
    holds_size(&f, &t, PHONE, SETTLE, "the phone in front keeps its size").await;
    phone.send(p, CLOSE, b"");
    wait_size(&f, &t, DESK, T, "the most recently used viewer still attached").await;
}

/// Two viewers in front at once (two desktops, a phone on the desk): the one
/// that has the size keeps it, presses in the other change nothing, and
/// nothing moves while both only display. When the first leaves the front
/// the other takes it on its next use, not before.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_two_viewers_in_front_never_ping_pong() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "two").await;
    let a = desk(&f, &t).await;
    let other = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (b, _) = attach(&other, policy(&t, (120, 30), "focused")).await;
    // Both keep displaying, both keep being told grids: nothing changes.
    holds_size(&f, &t, DESK, Duration::from_millis(1200), "no ping-pong").await;
    // A press in the second one (VIEW focused again) is use, but the first
    // one is in front.
    other.send(b, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "a press in the other").await;
    // The first one's window loses the focus: the press made before that is
    // not a reason to move; the next one is.
    f.send(a, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "used before the first left the front").await;
    other.send(b, VIEW, &[FOCUSED]);
    wait_size(&f, &t, (120, 30), T, "a press in the other after").await;
    // Focus bouncing faster than the settle (a phone woken and locked again)
    // never resizes, not even briefly: the first is told no grid at all.
    holds_size(&f, &t, (120, 30), SETTLE, "settled").await;
    let _ = told(&f, a).await;
    f.send(a, VIEW, &[FOCUSED]);
    other.send(b, VIEW, &[HIDDEN]);
    other.send(b, VIEW, &[FOCUSED]);
    holds_size(&f, &t, (120, 30), SETTLE, "a bounce within the settle").await;
    assert!(told(&f, a).await.is_empty(), "no reflow back and forth");
    // Only on screen (an unfocused window): kept until the one in front is
    // used, then that one's.
    other.send(b, VIEW, &[VISIBLE]);
    holds_size(&f, &t, (120, 30), SETTLE, "the first one not used since").await;
    f.send(a, VIEW, &[FOCUSED]);
    wait_size(&f, &t, DESK, T, "the one in front used, over a visible one").await;
}

/// A phone woken for a moment reports its canvas as it comes to the front
/// (VIEW focused, its RESIZE) and is locked again within the settle: the
/// program never reflows, the RESIZE waits for the settle like the VIEW. A
/// flood of VIEW frames settles once, on the last one.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_resize_during_the_settle_waits_for_it() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "wake").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "opened in the background").await;
    // The desktop's window is not in front (else the phone never takes it).
    f.send(d, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop only on screen").await;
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

/// The 0.1.44 report: the desktop and the phone in front at once, used in
/// turn (typing, presses). Each keystroke on the other one used to move the
/// PTY to it, so every screen kept reflowing to the other's ratio. The viewer
/// that has the size keeps it while it stays in front; the other one types
/// into the terminal without taking it (no take-over tap) and draws the grid
/// fitted to its own canvas. The size moves only when the screen that has it
/// leaves the front and another one is used after that.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_two_screens_used_in_turn_keep_each_ones_ratio() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "turns").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    // The phone opens it in front (focused), with another aspect ratio.
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone opened in front while the desktop is in use").await;
    let _ = told(&f, d).await;
    for _ in 0..3 {
        phone.send(p, DATA, b"\x1b");
        phone.send(p, VIEW, &[FOCUSED]);
        holds_size(&f, &t, DESK, SETTLE, "the phone used while the desktop is in front").await;
        f.send(d, DATA, b"\x1b");
        f.send(d, VIEW, &[FOCUSED]);
        holds_size(&f, &t, DESK, SETTLE, "the desktop used again").await;
    }
    assert!(told(&f, d).await.is_empty(), "the desktop never reflowed while both were used");
    assert_eq!(told(&phone, p).await.last().copied().unwrap_or(DESK), DESK, "the phone draws the desktop's grid");
    // The desktop leaves the front (its window lost the focus, the screen
    // locked): nothing moves until the phone is used after that.
    f.send(d, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop only on screen, the phone used before").await;
    phone.send(p, DATA, b"\x1b");
    wait_size(&f, &t, PHONE, T, "the phone used while the desktop is not in front").await;
    // Now the phone has it and stays in front: the desktop used again types
    // into the terminal and draws the phone's grid, without taking it back.
    let _ = told(&f, d).await;
    for _ in 0..3 {
        f.send(d, VIEW, &[FOCUSED]);
        f.send(d, DATA, b"\x1b");
        holds_size(&f, &t, PHONE, SETTLE, "the desktop used while the phone is in front").await;
        phone.send(p, DATA, b"\x1b");
        holds_size(&f, &t, PHONE, SETTLE, "the phone used again").await;
    }
    assert!(told(&phone, p).await.iter().all(|&g| g == PHONE), "the phone never reflowed");
    // The phone goes to the background: the desktop, in front, has it back.
    phone.send(p, VIEW, &[HIDDEN]);
    wait_size(&f, &t, DESK, T, "the phone put away").await;
}

/// Two windows on one desktop: a click in the second one comes just before
/// the first one's blur. A use up to the settle (200 ms) before the holder
/// leaves the front counts as after it: the size follows the click.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_click_just_before_the_holders_blur_takes_the_size() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "click").await;
    let a = desk(&f, &t).await;
    let other = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (b, _) = attach(&other, policy(&t, (120, 30), "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "opened behind").await;
    other.send(b, VIEW, &[FOCUSED]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    f.send(a, VIEW, &[VISIBLE]);
    wait_size(&f, &t, (120, 30), T, "the window clicked into").await;
}

/// The desktop that has the size blurs and comes back within the settle (a
/// notification takes the focus for a moment) while the phone, in front too,
/// is typed into: the key waits for the settle like the VIEW, and the
/// desktop, back in front, keeps its size.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_key_during_the_holders_focus_bounce_moves_nothing() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "bounce").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "focused")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone opened in front while the desktop is in use").await;
    let _ = told(&f, d).await;
    f.send(d, VIEW, &[VISIBLE]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    phone.send(p, DATA, b"\x1b");
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "a key in the bounce").await;
    assert!(told(&f, d).await.is_empty(), "the desktop never reflowed");
    // Once settled, the same key with the desktop behind takes it at once.
    f.send(d, VIEW, &[VISIBLE]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop behind, nothing used since").await;
    phone.send(p, DATA, b"\x1b");
    wait_size(&f, &t, PHONE, T, "a key with the desktop behind").await;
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
