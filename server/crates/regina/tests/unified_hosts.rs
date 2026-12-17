//! End-to-end integration tests for the unified host store, `rgn machine add`
//! via stdin `regina://pair` links, QUIC + per-machine token auth, and legacy
//! `hosts.json` migration.

#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const REMOTE_TOKEN: &str = "e2e-quic-pair-token-0123456789abcdef";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_regina-core"))
}

struct Scratch {
    root: PathBuf,
    sessions: Vec<String>,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rgn-unified-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["home", "state", "config/regina-core", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["", "home", "state", "config", "config/regina-core", "run"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self { root, sessions: Vec::new() }
    }

    fn track(&mut self, session: &str) {
        if !self.sessions.iter().any(|s| s == session) {
            self.sessions.push(session.to_string());
        }
    }

    fn cmd(&self, session: &str, config_subdir: &str) -> Command {
        let cfg = self.root.join(config_subdir);
        let _ = std::fs::create_dir_all(&cfg);
        let _ = std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700));
        let mut c = Command::new(bin());
        c.env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", cfg)
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("REGINA_SESSION", session)
            .env_remove("REGINA_SOCKET");
        c
    }

    fn run_with_stdin(&self, session: &str, config_subdir: &str, args: &[&str], stdin_data: Option<&str>) -> Output {
        let mut c = self.cmd(session, config_subdir);
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin_data.is_some() {
            c.stdin(Stdio::piped());
        } else {
            c.stdin(Stdio::null());
        }
        let mut child = c.spawn().expect("spawn regina-core");
        if let Some(data) = stdin_data {
            let mut s = child.stdin.take().unwrap();
            s.write_all(data.as_bytes()).unwrap();
        }
        child.wait_with_output().expect("wait regina-core")
    }

    fn state_dir(&self, session: &str) -> PathBuf {
        self.root.join("state/regina-core").join(session)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for s in &self.sessions {
            let _ = self.cmd(s, "config").args(["server", "stop"]).output();
            let _ = self.cmd(s, "config-remote").args(["server", "stop"]).output();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn free_udp_port() -> u16 {
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.local_addr().unwrap().port()
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn write_private(path: &Path, text: &str) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn pair_via_stdin_and_exec_over_quic_with_token_auth() {
    let mut s = Scratch::new("quic-pair");
    s.track("remote");
    s.track("local");

    // 1. Start a remote core listening on loopback QUIC with its own bearer token.
    let port = free_udp_port();
    let remote_cfg = s.root.join("config-remote/regina-core/config.toml");
    write_private(
        &remote_cfg,
        &format!("quic_listen = \"127.0.0.1:{port}\"\nquic_auth_token = \"{REMOTE_TOKEN}\"\n"),
    );

    let start_remote = s.run_with_stdin("remote", "config-remote", &["server", "start"], None);
    assert!(
        start_remote.status.success(),
        "start remote failed: {}",
        String::from_utf8_lossy(&start_remote.stderr)
    );

    // Get a real regina://pair?... link from the remote core (piped JSON output, just like `rgn pair | rgn machine add --pair`).
    let pair_out = s.run_with_stdin("remote", "config-remote", &["pair", "--no-qr", "--host", "127.0.0.1"], None);
    assert!(
        pair_out.status.success(),
        "rgn pair failed: {}",
        String::from_utf8_lossy(&pair_out.stderr)
    );
    let pair_raw = String::from_utf8(pair_out.stdout).unwrap();
    let start = pair_raw.find("regina://pair?").expect("pair output should contain regina://pair?");
    let end = pair_raw[start..].find(|c: char| c.is_whitespace() || c == '"').unwrap_or(pair_raw.len() - start);
    let pair_link = pair_raw[start..start + end].to_string();
    assert!(pair_link.contains(REMOTE_TOKEN), "pair link should contain remote token");

    // 2. Start a local core with NO quic_auth_token of its own (proves per-machine token auth!).
    let start_local = s.run_with_stdin("local", "config", &["server", "start"], None);
    assert!(
        start_local.status.success(),
        "start local failed: {}",
        String::from_utf8_lossy(&start_local.stderr)
    );

    // 3. Passing regina://pair on argv MUST be refused and NEVER leak the token!
    let argv_refused = s.run_with_stdin("local", "config", &["machine", "add", &pair_link], None);
    assert!(!argv_refused.status.success(), "argv pairing link must be refused");
    let argv_out = String::from_utf8_lossy(&argv_refused.stdout);
    let argv_err = String::from_utf8_lossy(&argv_refused.stderr);
    assert!(argv_err.contains("stdin"), "error should tell user to pipe via stdin: {argv_err}");
    assert!(!argv_out.contains(REMOTE_TOKEN), "stdout leaked token: {argv_out}");
    assert!(!argv_err.contains(REMOTE_TOKEN), "stderr leaked token: {argv_err}");

    // 4. Pipe raw `rgn pair` JSON output via stdin into `rgn machine add --pair --name louisxivbien`.
    let add_out = s.run_with_stdin(
        "local",
        "config",
        &["machine", "add", "--pair", "--name", "louisxivbien"],
        Some(&pair_raw),
    );
    let add_stdout = String::from_utf8_lossy(&add_out.stdout);
    let add_stderr = String::from_utf8_lossy(&add_out.stderr);
    assert!(add_out.status.success(), "machine add --pair failed: stdout={add_stdout} stderr={add_stderr}");
    assert!(!add_stdout.contains(REMOTE_TOKEN), "add stdout leaked token: {add_stdout}");
    assert!(!add_stderr.contains(REMOTE_TOKEN), "add stderr leaked token: {add_stderr}");

    // 5. Verify machines.json is 0600 and contains louisxivbien with its QUIC addr and token.
    let machines_path = s.state_dir("local").join("machines.json");
    let mode = std::fs::metadata(&machines_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "machines.json must be mode 0600");
    let saved = std::fs::read_to_string(&machines_path).unwrap();
    assert!(saved.contains("louisxivbien"));
    assert!(saved.contains(&format!("127.0.0.1:{port}")));

    // 6. `rgn machine ls` shows louisxivbien connected with its QUIC address (and NEVER the token).
    let ls_out = s.run_with_stdin("local", "config", &["machine", "ls"], None);
    assert!(ls_out.status.success());
    let ls_text = String::from_utf8_lossy(&ls_out.stdout);
    assert!(ls_text.contains("louisxivbien"), "ls missing host: {ls_text}");
    assert!(ls_text.contains(&format!("127.0.0.1:{port}")), "ls missing quic addr: {ls_text}");
    assert!(!ls_text.contains(REMOTE_TOKEN), "ls leaked token: {ls_text}");

    let ls_json = s.run_with_stdin("local", "config", &["--json", "machine", "ls"], None);
    assert!(ls_json.status.success());
    let ls_json_text = String::from_utf8_lossy(&ls_json.stdout);
    assert!(!ls_json_text.contains(REMOTE_TOKEN), "--json machine ls leaked token: {ls_json_text}");

    // 7. `rgn exec --on louisxivbien` works seamlessly over QUIC + token auth!
    wait_until("louisxivbien connected", || {
        let out = s.run_with_stdin("local", "config", &["machine", "ls"], None);
        String::from_utf8_lossy(&out.stdout).contains("connected")
    });

    let exec_out = s.run_with_stdin("local", "config", &["exec", "--on", "louisxivbien", "echo", "hello-from-paired-quic"], None);
    let exec_stdout = String::from_utf8_lossy(&exec_out.stdout);
    let exec_stderr = String::from_utf8_lossy(&exec_out.stderr);
    assert!(exec_out.status.success(), "exec --on louisxivbien failed: stdout={exec_stdout} stderr={exec_stderr}");
    assert!(exec_stdout.contains("hello-from-paired-quic"), "unexpected exec output: {exec_stdout}");

    // 8. `rgn run --bg --on louisxivbien` + `rgn send` + `rgn read` work over QUIC!
    let run_out = s.run_with_stdin(
        "local",
        "config",
        &["run", "--bg", "--on", "louisxivbien", "--name", "qsh", "--", "sh"],
        None,
    );
    assert!(
        run_out.status.success(),
        "run --on louisxivbien failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let send_out = s.run_with_stdin(
        "local",
        "config",
        &["send", "louisxivbien/qsh", "echo quic-send-ok\n"],
        None,
    );
    assert!(
        send_out.status.success(),
        "send failed: {}",
        String::from_utf8_lossy(&send_out.stderr)
    );
    wait_until("read sees quic-send-ok", || {
        let rd = s.run_with_stdin("local", "config", &["read", "louisxivbien/qsh"], None);
        String::from_utf8_lossy(&rd.stdout).contains("quic-send-ok")
    });

    // 9. `rgn machine rm louisxivbien` removes it from machines.json.
    let rm_out = s.run_with_stdin("local", "config", &["machine", "rm", "louisxivbien"], None);
    assert!(rm_out.status.success());
    let saved_after = std::fs::read_to_string(&machines_path).unwrap();
    assert!(!saved_after.contains("louisxivbien"));
}

#[test]
fn app_migrated_hosts_json_is_visible_to_rgn_and_dials_over_quic() {
    let mut s = Scratch::new("app-migrated");
    s.track("remote2");
    s.track("local2");

    let port = free_udp_port();
    let remote_cfg = s.root.join("config-remote/regina-core/config.toml");
    write_private(
        &remote_cfg,
        &format!("quic_listen = \"127.0.0.1:{port}\"\nquic_auth_token = \"{REMOTE_TOKEN}\"\n"),
    );

    assert!(s.run_with_stdin("remote2", "config-remote", &["server", "start"], None).status.success());
    let pair_out = s.run_with_stdin("remote2", "config-remote", &["pair", "--no-qr", "--host", "127.0.0.1"], None);
    let pair_raw = String::from_utf8(pair_out.stdout).unwrap();
    let start = pair_raw.find("regina://pair?").expect("pair output should contain regina://pair?");
    let end = pair_raw[start..].find(|c: char| c.is_whitespace() || c == '"').unwrap_or(pair_raw.len() - start);
    let pair_link = pair_raw[start..start + end].to_string();

    // Extract pin and core id from the pairing link so we can write a legacy hosts.json
    // exactly as the desktop app stored paired hosts.
    let query = pair_link.strip_prefix("regina://pair?").unwrap();
    let mut pin = String::new();
    let mut core_id = String::new();
    for kv in query.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            if k == "pin" {
                pin = v.to_string();
            } else if k == "id" {
                core_id = v.to_string();
            }
        }
    }
    assert!(!pin.is_empty() && !core_id.is_empty());

    // Place a legacy hosts.json in local2's state dir before starting local2.
    let local_state = s.state_dir("local2");
    std::fs::create_dir_all(&local_state).unwrap();
    write_private(
        &local_state.join("hosts.json"),
        &format!(
            r#"{{
                "version": 1,
                "hosts": [
                    {{
                        "id": "h1",
                        "name": "louisxivbien",
                        "address": "127.0.0.1",
                        "port": {port},
                        "cert_sha256": "{pin}",
                        "token": "{REMOTE_TOKEN}",
                        "core_id": "{core_id}"
                    }}
                ]
            }}"#
        ),
    );

    assert!(s.run_with_stdin("local2", "config", &["server", "start"], None).status.success());

    wait_until("migrated louisxivbien connected", || {
        let out = s.run_with_stdin("local2", "config", &["machine", "ls"], None);
        let txt = String::from_utf8_lossy(&out.stdout);
        txt.contains("louisxivbien") && txt.contains("connected")
    });

    let exec_out = s.run_with_stdin("local2", "config", &["exec", "--on", "louisxivbien", "echo", "migrated-ok"], None);
    assert!(
        exec_out.status.success(),
        "exec on migrated host failed: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    assert!(String::from_utf8_lossy(&exec_out.stdout).contains("migrated-ok"));
}
