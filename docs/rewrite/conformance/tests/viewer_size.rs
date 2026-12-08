//! COMPAT.md W7a: the viewer size policy. The PTY has one size; with
//! `size_policy` it is the size of the screen focused last (VIEW `focused`, a
//! key, attaching `focused`), whatever another screen does short of a focus
//! (opening it, losing the focus, being covered, resizing, reconnecting).
//! Every other size-policy viewer is told the grid and draws it at its own
//! scale. Legacy attaches keep W7 (w15 in framed.rs).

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

/// The program's own idea of its size (`stty size` in the shell), asked until it answers `want`.
/// A Ctrl-C first clears the line; a prompt seen in the repaint is no sign the shell is ready
/// for the next line yet, so a line lost to that race is asked again.
async fn program_size(f: &Framed, ch: u32, want: &[u8], why: &str) {
    for _ in 0..5 {
        f.send(ch, DATA, b"\x03");
        let _ = f.data_until(ch, b"$ ", Duration::from_secs(2)).await;
        f.send(ch, DATA, b"stty size\r");
        if f.data_until(ch, want, Duration::from_secs(3)).await.is_ok() {
            return;
        }
    }
    panic!("{why}: stty size never said {}", String::from_utf8_lossy(want));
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

/// The 0.1.46 report: the desktop shows the terminal (its window focused,
/// then not: the person picked up the phone, then covered), and the phone
/// opens the same space without being focused on it, reports its size (its
/// keyboard), flaps (woken and locked again within the settle). Attaching,
/// resizing, FOCUS and VIEW `visible`/`hidden` are not a focus: the desktop
/// keeps its grid all along and is never told another one.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_second_screen_never_changes_the_first_ones_grid() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "first").await;
    let d = desk(&f, &t).await;
    let _ = told(&f, d).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "the phone attached, not focused").await;
    for (desk_view, why) in [(VISIBLE, "the desktop's window not focused"), (HIDDEN, "the desktop's window covered or minimised")] {
        f.send(d, VIEW, &[desk_view]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
        phone.send(p, RESIZE, &resize(55, 22));
        phone.send(p, FOCUS, &[1]);
        phone.send(p, VIEW, &[HIDDEN]);
        phone.send(p, VIEW, &[VISIBLE]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
        // Woken and locked again within the settle: a focus that did not last.
        phone.send(p, VIEW, &[FOCUSED]);
        phone.send(p, VIEW, &[HIDDEN]);
        holds_size(&f, &t, DESK, SETTLE, why).await;
    }
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "the desktop back in front").await;
    let got = told(&f, d).await;
    assert!(got.is_empty(), "the desktop was never told another grid: {got:?}");
    assert_eq!(told(&phone, p).await.last().copied().unwrap_or(DESK), DESK, "the phone draws the desktop's grid");
    // A hidden viewer typing (a headless bridge) is not a focus either, and viewers leaving change nothing.
    let (h, _) = attach(&phone, policy(&t, (40, 30), "hidden")).await;
    phone.send(h, DATA, b"\x1b");
    phone.send(p, CLOSE, b"");
    phone.send(h, CLOSE, b"");
    holds_size(&f, &t, DESK, SETTLE, "phone viewers come and go").await;
    assert!(told(&f, d).await.is_empty(), "the desktop was never told another grid");
    program_size(&f, d, b"48 190", "the program's size is the desktop's").await;
}

/// The size is the last focused screen's: the phone focused takes it (the
/// desktop is told the phone's grid exactly once), keeps it while the desktop
/// is unfocused, covered or typed into from behind nothing, follows the
/// phone's keyboard, and goes back when the desktop is focused again. A
/// screen put away keeps it; a tap or a key is a focus; the owner detaching
/// hands it to the screen focused before it.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_the_last_screen_focused_has_the_size() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "last").await;
    let d = desk(&f, &t).await;
    let _ = told(&f, d).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    holds_size(&f, &t, DESK, SETTLE, "attached, not focused").await;
    phone.send(p, VIEW, &[FOCUSED]);
    wait_size(&f, &t, PHONE, T, "the phone focused").await;
    holds_size(&f, &t, PHONE, SETTLE, "and kept").await;
    assert_eq!(told(&f, d).await, vec![PHONE], "the desktop told the phone's grid exactly once");
    // Losing the focus hands nothing over.
    f.send(d, VIEW, &[VISIBLE]);
    phone.send(p, VIEW, &[HIDDEN]);
    holds_size(&f, &t, PHONE, SETTLE, "the phone put away, the desktop not focused").await;
    phone.send(p, VIEW, &[FOCUSED]);
    phone.send(p, RESIZE, &resize(55, 22));
    wait_size(&f, &t, (55, 22), T, "the phone's keyboard: its own size").await;
    // The desktop focused again: back to it, at once after the settle.
    f.send(d, VIEW, &[FOCUSED]);
    wait_size(&f, &t, DESK, T, "the desktop focused again").await;
    holds_size(&f, &t, DESK, SETTLE, "kept").await;
    phone.send(p, RESIZE, &resize(55, 40));
    holds_size(&f, &t, DESK, SETTLE, "a resize is not a focus").await;
    // A key on the phone (on screen) is a focus.
    phone.send(p, VIEW, &[VISIBLE]);
    phone.send(p, DATA, b"x");
    wait_size(&f, &t, (55, 40), T, "a key on the phone").await;
    // The owner detaching: the screen focused before it.
    phone.send(p, CLOSE, b"");
    wait_size(&f, &t, DESK, T, "the phone closed").await;
    program_size(&f, d, b"48 190", "the program's size is the desktop's again").await;
    let _ = s;
}

/// Attaching is not a focus: a viewer attaching `visible` (a pane next to the
/// focused one) or `hidden` lays nothing out; one attaching `focused` has just
/// been focused, and does. A flood of VIEW frames settles once, on the last.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_attaching_is_not_a_focus() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "panes").await;
    let first = size(&f, &t).await;
    let (a, _) = attach(&f, policy(&t, DESK, "visible")).await;
    holds_size(&f, &t, first, SETTLE, "a pane shown, not focused").await;
    let other = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (b, _) = attach(&other, policy(&t, (120, 30), "focused")).await;
    wait_size(&f, &t, (120, 30), T, "a window opening it in front").await;
    let (h, _) = attach(&f, policy(&t, (20, 10), "hidden")).await;
    f.send(h, DATA, b"\x1b");
    holds_size(&f, &t, (120, 30), SETTLE, "a hidden viewer").await;
    for _ in 0..200 {
        f.send(a, VIEW, &[VISIBLE]);
        f.send(a, VIEW, &[FOCUSED]);
    }
    f.send(a, RESIZE, &resize(150, 40));
    wait_size(&f, &t, (150, 40), T, "the pane clicked, at its latest size").await;
    let _ = b;
}

/// The desktop that has the size blurs and comes back within the settle (a
/// notification takes the focus for a moment): nothing moves, and the
/// desktop is never told another grid.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_a_focus_bounce_moves_nothing() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "bounce").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (_p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    let _ = told(&f, d).await;
    f.send(d, VIEW, &[HIDDEN]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.send(d, VIEW, &[FOCUSED]);
    holds_size(&f, &t, DESK, SETTLE, "a bounce").await;
    assert!(told(&f, d).await.is_empty(), "the desktop never reflowed");
}

/// Two screens flapping within one settle (both woken and locked again) are
/// both undone: the desktop keeps its grid and is never told another. A key
/// confirms a focus: the phone locked right after typing keeps the size.
#[tokio::test(flavor = "multi_thread")]
async fn w7a_flaps_are_undone_on_every_screen_and_a_key_confirms_a_focus() {
    let (s, f) = framed_server().await;
    let t = spawn_sh(&f, "flaps").await;
    let d = desk(&f, &t).await;
    let phone = framed_unix(&s.socket(), json!({"framed": true})).await;
    let tablet = framed_unix(&s.socket(), json!({"framed": true})).await;
    let (p, _) = attach(&phone, policy(&t, PHONE, "visible")).await;
    let (b, _) = attach(&tablet, policy(&t, (100, 35), "visible")).await;
    let _ = told(&f, d).await;
    phone.send(p, VIEW, &[FOCUSED]);
    tablet.send(b, VIEW, &[FOCUSED]);
    tablet.send(b, VIEW, &[HIDDEN]);
    phone.send(p, VIEW, &[HIDDEN]);
    holds_size(&f, &t, DESK, SETTLE, "two screens flapping at once").await;
    assert!(told(&f, d).await.is_empty(), "the desktop never reflowed");
    phone.send(p, VIEW, &[FOCUSED]);
    phone.send(p, DATA, b"x");
    phone.send(p, VIEW, &[HIDDEN]);
    wait_size(&f, &t, PHONE, T, "a focus a key confirmed").await;
    holds_size(&f, &t, PHONE, SETTLE, "and kept").await;
    let _ = s;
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
