#![cfg(target_os = "linux")] // macOS writes utmpx through libc; covered by the unit tests there.

mod common;

use common::*;

const RECORD: usize = 384;

/// Scratch utmp and wtmp for `s` (`HC_LOGIN_FILES`), as a system has them.
fn login_files(s: &Session) -> std::path::PathBuf {
    let dir = s.root.join("login");
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["utmp", "wtmp"] {
        std::fs::write(dir.join(file), b"").unwrap();
    }
    dir
}

/// (type, line, user, host) of each record.
fn records(path: &std::path::Path) -> Vec<(i16, String, String, String)> {
    let text = |r: &[u8], at: std::ops::Range<usize>| {
        let f = &r[at];
        String::from_utf8_lossy(&f[..f.iter().position(|b| *b == 0).unwrap_or(f.len())]).into_owned()
    };
    std::fs::read(path)
        .unwrap()
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map(|r| (i16::from_ne_bytes([r[0], r[1]]), text(r, 8..40), text(r, 44..76), text(r, 76..332)))
        .collect()
}

#[test]
fn a_terminal_another_machine_starts_is_a_login_like_ssh() {
    let rohan = Session::new();
    let dir = login_files(&rohan);
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let local = run(&s, &["sh", "-c", "sleep 100"]);
    assert!(get(&s, &local).get("login").is_none(), "a local terminal is no login by default");

    let t = run(&s, &["--on", "rohan", "sh", "-c", "sleep 100"]);
    let login = get(&rohan, "t1")["login"].clone();
    assert_eq!((login["written"].as_bool(), login["how"].as_str()), (Some(true), Some("utmp")), "{login}");
    // Routed over ssh: the dialing core's name, or its id when rohan has that name too (as here).
    let me = s.json(&["server", "status"])["core"].clone();
    let host = login["host"].as_str().unwrap().to_string();
    assert!(host == me["name"] || host == me["id"], "{login} vs {me}");
    let line = login["line"].as_str().unwrap().to_string();
    assert!(line.starts_with("pts/"), "{line}");
    assert_eq!(get(&s, &t)["login"], login, "the caller sees it too");

    let live = records(&dir.join("utmp"));
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].0, &live[0].1, &live[0].3), (7, &line, &host));
    assert!(!live[0].2.is_empty(), "the core's user");
    // The real `who` reads it like any other login.
    if let Ok(who) = std::process::Command::new("who").arg(dir.join("utmp")).output() {
        let who = String::from_utf8_lossy(&who.stdout);
        assert!(who.contains(&line) && who.contains(&host), "{who}");
    }

    s.json(&["kill", &t]);
    wait_until("logged out", || records(&dir.join("utmp"))[0].0 == 8);
    let history: Vec<i16> = records(&dir.join("wtmp")).iter().map(|r| r.0).collect();
    assert_eq!(history, [7, 8]);
}

#[test]
fn every_terminal_can_be_a_login_and_a_refused_one_says_why() {
    let s = Session::new();
    let dir = login_files(&s);
    std::fs::create_dir_all(s.root.join("config/herdr-core")).unwrap();
    std::fs::write(s.root.join("config/herdr-core/config.toml"), "login_records = \"all\"\n").unwrap();
    let t = run(&s, &["sh", "-c", "sleep 100"]);
    let login = get(&s, &t)["login"].clone();
    assert_eq!((login["written"].as_bool(), login["host"].as_str()), (Some(true), Some("")), "{login}");
    assert_eq!(records(&dir.join("utmp")).len(), 1);

    // utmp the core may not write: nothing written, and `get` says why.
    std::fs::remove_file(dir.join("utmp")).unwrap();
    let t = run(&s, &["sh", "-c", "sleep 100"]);
    let login = get(&s, &t)["login"].clone();
    assert_eq!(login["written"], false, "{login}");
    assert!(login["reason"].as_str().unwrap().contains("utmp"), "{login}");
}
