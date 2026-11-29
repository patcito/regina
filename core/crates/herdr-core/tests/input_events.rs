#![cfg(unix)]
//! Input a person's keyboard and mouse would send, simulated from the CLI:
//! key releases and mouse events reach a real program only in the modes it asked for.
mod common;

use common::*;

/// A program that sets `modes`, then writes every byte it receives to `log`.
fn recorder(s: &Session, modes: &str) -> (String, std::path::PathBuf) {
    let log = s.root.join(format!("input-{}", modes.len()));
    let program = format!(
        "stty raw -echo; printf '{modes}'; printf ready; exec dd bs=1 of={} </dev/tty 2>/dev/null",
        log.display()
    );
    let t = run(s, &["sh", "-c", &program]);
    wait_until("ready", || text(s, &t).contains("ready"));
    (t, log)
}

fn received(log: &std::path::Path, want: &[u8]) {
    wait_until(&format!("program received {:?}", String::from_utf8_lossy(want)), || {
        std::fs::read(log).unwrap_or_default().ends_with(want)
    });
}

#[test]
fn releases_and_mouse_events_reach_programs_that_asked_and_are_refused_otherwise() {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "0".into()));

    // Asked for nothing: no release, no mouse; a press still works.
    let (plain, plain_log) = recorder(&s, "");
    let (code, err) = s.err(&["keys", &plain, "a:up"]);
    assert_ne!(code, 0);
    assert_eq!(err["error"]["kind"], "refused", "{err}");
    let (_, err) = s.err(&["mouse", &plain, "down", "--at", "2,3"]);
    assert_eq!(err["error"]["kind"], "refused", "{err}");
    assert!(err["error"]["message"].as_str().unwrap().contains("not enabled mouse reporting"), "{err}");
    s.json(&["keys", &plain, "a"]);
    received(&plain_log, b"a");

    // Kitty keyboard with event types (CSI > 3 u): presses and releases, kitty-encoded.
    let (kitty, kitty_log) = recorder(&s, "\\033[>3u");
    s.json(&["keys", &kitty, "ctrl+c", "ctrl+c:up"]);
    received(&kitty_log, b"\x1b[99;5u\x1b[99;5:3u");

    // SGR mouse with button-event tracking: clicks, a drag, a scroll; bare motion refused.
    let (mouse, mouse_log) = recorder(&s, "\\033[?1002h\\033[?1006h");
    let r = s.json(&["mouse", &mouse, "down", "--at", "2,3"]);
    assert_eq!((r["mode"].as_str(), r["format"].as_str()), (Some("button"), Some("sgr")), "{r}");
    received(&mouse_log, b"\x1b[<0;3;2M");
    s.json(&["mouse", &mouse, "drag", "--at", "4,5", "--mods", "shift,ctrl"]);
    received(&mouse_log, b"\x1b[<52;5;4M");
    s.json(&["mouse", &mouse, "up", "--at", "4,5"]);
    received(&mouse_log, b"\x1b[<0;5;4m");
    s.json(&["mouse", &mouse, "scroll", "--at", "1,1", "--button", "up"]);
    received(&mouse_log, b"\x1b[<64;1;1M");
    let (_, err) = s.err(&["mouse", &mouse, "move", "--at", "1,1"]);
    assert_eq!(err["error"]["kind"], "refused");
    assert!(err["error"]["message"].as_str().unwrap().contains("(button) does not report move"), "{err}");
    let (_, err) = s.err(&["mouse", &mouse, "down", "--at", "9999,1"]);
    assert_eq!(err["error"]["kind"], "invalid_params", "{err}");
}

#[test]
fn a_program_that_switches_mouse_modes_gets_and_is_told_the_last_one() {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "0".into()));
    // Any-event SGR first, then normal urxvt, never resetting the earlier flags.
    let (t, log) = recorder(&s, "\\033[?1003h\\033[?1006h\\033[?1000h\\033[?1015h");
    let r = s.json(&["mouse", &t, "down", "--at", "2,3"]);
    assert_eq!((r["mode"].as_str(), r["format"].as_str()), (Some("normal"), Some("urxvt")), "{r}");
    received(&log, b"\x1b[32;3;2M");
    let (_, err) = s.err(&["mouse", &t, "move", "--at", "2,3"]);
    assert!(err["error"]["message"].as_str().unwrap().contains("(normal) does not report move"), "{err}");
}
