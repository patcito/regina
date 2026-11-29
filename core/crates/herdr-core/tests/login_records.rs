// macOS writes utmpx through libc (its unit tests); other Linux ABIs use only the helper.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", target_arch = "loongarch64")
))]

mod common;

use common::*;

/// glibc's `struct utmp`: 384 bytes with 32-bit time compat (x86-64), else 400.
const RECORD: usize = if cfg!(target_arch = "x86_64") { 384 } else { 400 };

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

#[tokio::test]
async fn a_direct_client_running_a_terminal_in_plain_mode_logs_in_from_its_ip() {
    use tokio::io::AsyncBufReadExt;
    const TOKEN: &str = "plain-mode-secret-token-01";
    let s = Session::new();
    let dir = login_files(&s);
    std::fs::create_dir_all(s.root.join("config/herdr-core")).unwrap();
    let config = format!("quic_listen = \"127.0.0.1:0\"\nquic_auth_token = \"{TOKEN}\"\n");
    std::fs::write(s.root.join("config/herdr-core/config.toml"), config).unwrap();
    s.json(&["ls"]);
    let hello = s.connect().call(1, "hello", serde_json::json!({}))["result"].clone();
    let (addr, pin) = (hello["quic_addr"].as_str().unwrap(), hello["quic_cert_sha256"].as_str().unwrap());

    // No framed mode: plain JSON lines after the hello.
    let mut direct = herdr_core::quic::client::dial(addr, pin, TOKEN, serde_json::json!({})).await.unwrap();
    let run = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "terminal.run",
        "params": {"argv": ["sh", "-c", "sleep 100"]}});
    direct.send.write_all(format!("{run}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    direct.recv.read_line(&mut line).await.unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    let t = reply["result"]["address"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string();

    let login = get(&s, &t)["login"].clone();
    assert_eq!((login["host"].as_str(), login["written"].as_bool()), (Some("127.0.0.1"), Some(true)), "{login}");
    assert_eq!(records(&dir.join("utmp"))[0].3, "127.0.0.1");
}
