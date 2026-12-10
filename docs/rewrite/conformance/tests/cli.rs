//! COMPAT.md section C: the command line (binary names, output, exit codes, autostart).

use regina_conformance::server::{Server, bin, expected_version};
use regina_conformance::{golden, server};
use serde_json::{Value, json};

fn stderr_json(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stderr)
        .unwrap_or_else(|e| panic!("stderr is not one JSON line ({e}): {}", String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn c1_version_line_and_argv0() {
    let s = Server::new();
    let out = s.cli(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("rgn {}\n", expected_version()));
    // Invoked as `rgn` (a link), the prefix follows the name.
    let link = s.root.join("rgn");
    std::os::unix::fs::symlink(bin().canonicalize().unwrap(), &link).unwrap();
    let out = std::process::Command::new(&link).env_clear().envs(s.env()).arg("-V").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("rgn {}\n", expected_version()));
}

#[test]
fn c1_help_skill_exit_zero() {
    let s = Server::new();
    for arg in ["--help", "--skill"] {
        let out = s.cli(&[arg]);
        assert_eq!(out.status.code(), Some(0), "{arg}");
        assert!(!out.stdout.is_empty(), "{arg} printed nothing");
    }
    assert!(!s.socket().exists(), "--help must not start a core");
}

#[test]
fn c2_server_start_status_stop() {
    let s = Server::new();
    let first = s.start();
    golden::check("cli.server_status", &first);
    assert_eq!(first["version"], expected_version());
    // Idempotent: the same core answers.
    let again = s.cli_json(&["server", "start"]);
    assert_eq!(again["pid"], first["pid"]);
    assert_eq!(again["core"]["id"], first["core"]["id"]);
    let stopped = s.cli_json(&["server", "stop"]);
    assert_eq!(stopped, json!({"stopped": true}));
    server::eventually(10, "core exit", || (!server::alive(first["pid"].as_i64().unwrap() as i32)).then_some(()));
    let none = s.cli_json(&["server", "stop"]);
    assert_eq!(none, json!({"stopped": false}));
}

#[test]
fn c3_errors_are_one_json_line_with_stable_exit_codes() {
    let s = Server::new();
    s.start();
    let out = s.cli(&["get", "t999"]);
    assert_eq!(out.status.code(), Some(3), "not_found exits 3");
    let e = stderr_json(&out);
    assert_eq!(e["error"]["kind"], "not_found");
    assert!(e["error"]["message"].is_string() && e["error"]["hint"].is_string());
    golden::check("cli.error", &e);

    // No terminal given and none can be picked (not interactive): needs_target, 7.
    let out = s.cli(&["get"]);
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(stderr_json(&out)["error"]["kind"], "needs_target");

    // Usage errors exit 2.
    let out = s.cli(&["ls", "--table", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(stderr_json(&out)["error"]["kind"], "usage");
    let out = s.cli(&["no-such-command"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(stderr_json(&out)["error"]["kind"], "usage");

    // An unknown method through `call` is an error exit 1.
    let out = s.cli(&["call", "no.such_method"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_json(&out)["error"]["kind"], "unknown_method");
}

#[test]
fn c3_bad_session_and_bad_config() {
    let mut s = Server::new();
    s.session = "a/b".into();
    let out = s.cli(&["ls"]);
    assert_eq!(out.status.code(), Some(2), "a session with / is a usage error");
    let s = Server::new();
    s.write_config("this is = = not toml [");
    // Listing still works on defaults; starting a terminal reports the broken file.
    assert_eq!(s.cli(&["ls"]).status.code(), Some(0));
    let out = s.cli(&["run", "--bg", "--", "true"]);
    assert_eq!(out.status.code(), Some(8), "a broken config.toml is kind config, exit 8");
    assert_eq!(stderr_json(&out)["error"]["kind"], "config");
}

#[test]
fn c4_autostart_from_any_call() {
    let s = Server::new();
    assert!(!s.socket().exists());
    let ls = s.cli_json(&["ls"]);
    s.refresh_pids();
    assert_eq!(ls["terminals"], json!([]));
    assert_eq!(ls["hidden_finished"], 0);
    assert!(s.socket().exists(), "ls started a core");
    assert!(s.state_dir().join("core.log").exists(), "the started core logs to core.log in its state dir");
}

#[test]
fn c5_run_bg_ls_read_kill_rm() {
    let s = Server::new();
    s.start();
    let row = s.cli_json(&["run", "--bg", "--name", "w", "--", "sh", "-c", "echo mark-$((6*7)); exec sleep 600"]);
    golden::check("cli.run_bg", &row);
    assert_eq!(row["name"], "w");
    assert_eq!(row["state"], "live");
    let addr = row["address"].as_str().unwrap().to_string();
    assert!(addr.starts_with('t'), "{addr}");
    let ls = s.cli_json(&["ls"]);
    golden::check("cli.ls", &ls);
    assert!(ls["terminals"].as_array().unwrap().iter().any(|t| t["address"] == addr.as_str()));
    let text = server::eventually(10, "marker on screen", || {
        let out = s.cli(&["read", "w"]);
        let t = String::from_utf8_lossy(&out.stdout).into_owned();
        t.contains("mark-42").then_some(t)
    });
    assert!(text.contains("mark-42"));
    let read = s.cli_json(&["read", "w", "--json"]);
    golden::check("cli.read_json", &read);
    let killed = s.cli_json(&["kill", "w"]);
    assert_eq!(killed["state"], "finished");
    golden::check("cli.kill", &killed);
    let rm = s.cli_json(&["rm", &addr]);
    assert_eq!(rm["removed"], addr.as_str());
    let all = s.cli_json(&["ls", "--all"]);
    assert!(!all["terminals"].as_array().unwrap().iter().any(|t| t["address"] == addr.as_str()));
}

#[test]
fn c6_run_waits_and_passes_the_exit_code_through() {
    let s = Server::new();
    s.start();
    let out = s.cli(&["run", "--", "sh", "-c", "echo out-1; exit 5"]);
    assert_eq!(out.status.code(), Some(5));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("out-1"), "{stdout}");
    assert!(stdout.contains("[rgn] "), "the note line: {stdout}");
    let out = s.cli(&["run", "--timeout", "1", "--", "sleep", "30"]);
    assert_eq!(out.status.code(), Some(124), "still running at the timeout");
}

#[test]
fn c7_exec_prints_exactly_and_exits_with_the_code() {
    let s = Server::new();
    s.start();
    let out = s.cli(&["exec", "--", "sh", "-c", "printf out; printf err >&2; exit 7"]);
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(out.stdout, b"out");
    assert_eq!(out.stderr, b"err");
    let out = s.cli_in(&["exec", "-i", "--", "cat"], b"piped\x00bytes\n");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"piped\x00bytes\n");
    let j = s.cli_json(&["exec", "--json", "--", "sh", "-c", "printf x; exit 3"]);
    golden::check("cli.exec_json", &j);
    assert_eq!(j["code"], 3);
    assert_eq!(j["stdout"], "eA==", "stdout is base64");
}

#[test]
fn c8_connect_speaks_the_api_on_stdio() {
    let s = Server::new();
    s.start();
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"client":"cli"}}"#,
        r#"{"jsonrpc":"2.0","method":"terminal.list","params":{}}"#,
        "",
        r#"{"jsonrpc":"2.0","id":"two","method":"server.status","params":{}}"#,
    ]
    .join("\n")
        + "\n";
    let out = s.cli_in(&["connect"], input.as_bytes());
    assert_eq!(out.status.code(), Some(0));
    let lines: Vec<Value> =
        String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2, "a notification and a blank line get no reply: {lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["generation"], 1);
    assert_eq!(lines[1]["id"], "two");
}

#[test]
fn c9_schema_is_rpc_discover() {
    let s = Server::new();
    s.start();
    let schema = s.cli_json(&["schema", "--json"]);
    assert_eq!(schema["openrpc"].as_str().map(|v| v.starts_with("1.")), Some(true));
    let golden_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(golden::fixtures().join("openrpc.json")).unwrap()).unwrap();
    let breaks = regina_conformance::openrpc::breaks(&golden_doc, &schema);
    assert!(breaks.is_empty(), "the API shrank:\n  {}", breaks.join("\n  "));
}

#[test]
fn c10_file_write_read_edit_cp() {
    let s = Server::new();
    s.start();
    let p = s.work().join("sub/dir/f.txt");
    let p = p.to_str().unwrap();
    let w = s.cli_in(&["file", "write", "--json", p], b"port=3000\nx\n");
    assert!(w.status.success(), "{}", String::from_utf8_lossy(&w.stderr));
    assert_eq!(std::fs::read_to_string(p).unwrap(), "port=3000\nx\n", "missing folders are made");
    let e = s.cli(&["file", "edit", p, "--old", "port=3000", "--new", "port=4000"]);
    assert!(e.status.success());
    let r = s.cli(&["file", "read", p]);
    assert_eq!(String::from_utf8_lossy(&r.stdout), "port=4000\nx\n");
    let missing = s.cli(&["file", "edit", p, "--old", "nope", "--new", "y"]);
    assert_eq!(missing.status.code(), Some(1), "old text not found is an error");
    let dest = s.work().join("copy.txt");
    let c = s.cli(&["cp", p, dest.to_str().unwrap()]);
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    assert_eq!(std::fs::read(&dest).unwrap(), b"port=4000\nx\n");
}

#[test]
fn c11_send_and_keys_reach_the_program() {
    let s = Server::new();
    s.start();
    s.cli_json(&["run", "--bg", "--name", "sh", "--", "sh"]);
    let sent = s.cli_json(&["send", "sh", "echo sent-$((2+3))"]);
    golden::check("cli.send", &sent);
    server::eventually(15, "sent text ran", || {
        String::from_utf8_lossy(&s.cli(&["read", "sh"]).stdout).contains("sent-5").then_some(())
    });
    let k = s.cli_json(&["keys", "sh", "e", "c", "h", "o", "space", "k", "e", "y", "s", "enter"]);
    golden::check("cli.keys", &k);
    server::eventually(15, "keys ran", || {
        String::from_utf8_lossy(&s.cli(&["read", "sh"]).stdout).lines().any(|l| l.trim() == "keys").then_some(())
    });
}

#[test]
fn c12_pair_prints_the_link() {
    let s = Server::new();
    s.start();
    let out = s.cli(&["pair", "--json"]);
    assert_eq!(out.status.code(), Some(5), "no listener: unavailable");
    s.stop();
    drop(s);

    let s = Server::new();
    let (q, t) = (server::free_port(), server::free_port());
    let token = "pair-token-0123456789abcdef";
    s.write_config(&format!(
        "quic_listen = \"127.0.0.1:{q}\"\ntcp_listen = \"127.0.0.1:{t}\"\nquic_auth_token = \"{token}\"\n"
    ));
    let st = s.start();
    let p = s.cli_json(&["pair", "--host", "127.0.0.1", "--json"]);
    golden::check("cli.pair", &p);
    let uri = p["uri"].as_str().unwrap();
    assert!(uri.starts_with("regina://pair?v=1&"), "{uri}");
    let fields: Vec<(&str, &str)> = uri.split_once('?').unwrap().1.split('&').filter_map(|kv| kv.split_once('=')).collect();
    let get = |k: &str| fields.iter().filter(|(a, _)| *a == k).map(|(_, v)| *v).collect::<Vec<_>>();
    assert_eq!(get("id"), [st["core"]["id"].as_str().unwrap()]);
    assert_eq!(get("q"), [format!("127.0.0.1%3A{q}")]);
    assert_eq!(get("t"), [format!("127.0.0.1%3A{t}")]);
    assert_eq!(get("tok"), [token]);
    let der = std::fs::read(s.state_dir().join("quic-cert.der")).unwrap();
    assert_eq!(get("pin"), [regina_conformance::client::sha256_hex(&der)]);
    assert_eq!(p["quic"], json!([format!("127.0.0.1:{q}")]));
    assert_eq!(p["tcp"], json!([format!("127.0.0.1:{t}")]));
}

/// The token `rgn pair --setup` wrote into config.toml.
fn written_token(s: &Server) -> String {
    let text = std::fs::read_to_string(s.config_path()).unwrap();
    let line = text.lines().find(|l| l.starts_with("quic_auth_token = \"")).unwrap_or_else(|| panic!("no token written: {text}"));
    line.trim_start_matches("quic_auth_token = \"").trim_end_matches('"').to_string()
}

fn mode(p: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn pid_of(s: &Server, name: &str) -> i64 {
    server::eventually(10, "a pid", || {
        let v = s.cli_json(&["get", name]);
        v["pid"].as_i64().or(v["terminal"]["pid"].as_i64())
    })
}

/// R: with no listener and no terminal, `rgn pair` stays the `unavailable`
/// error; its hint says where config.toml is (XDG_CONFIG_HOME honoured), that
/// a managed setup may own it, the keys to set and `rgn pair --setup`.
/// Nothing is written.
#[test]
fn c13_pair_without_a_listener_says_where_the_config_is() {
    let s = Server::new();
    s.start();
    for args in [&["pair"][..], &["pair", "--listen", "127.0.0.1:4433"][..]] {
        let out = s.cli(args);
        assert_eq!(out.status.code(), Some(5), "{args:?}: unavailable");
        let e = stderr_json(&out);
        assert_eq!(e["error"]["kind"], "unavailable");
        assert_eq!(e["error"]["message"], "no direct listener is bound");
        let hint = e["error"]["hint"].as_str().unwrap();
        let path = s.config_path();
        for w in [path.to_str().unwrap(), "quic_listen", "quic_auth_token", "tcp_listen", "managed setup", "rgn server restart", "rgn pair --setup"] {
            assert!(hint.contains(w), "{w}: {hint}");
        }
    }
    assert!(!s.config_path().exists(), "nothing written");
}

/// R: `rgn pair --setup` adds quic_listen and a new random quic_auth_token to
/// config.toml (mode 0600, every other line kept), restarts the core (its
/// programs keep running), waits for the listener and pairs. The token shows
/// only in the link. `--dry-run` writes nothing. Run again, it only pairs.
#[test]
fn c14_pair_setup_writes_the_config_restarts_and_pairs() {
    let s = Server::new();
    let mine = "# my own settings\nhistory_mb = 7\n\n# resume rules\n[[resume_rules]]\nprogram = \"x\"\nallow = false\n";
    s.write_config(mine);
    server::set_mode(&s.config_path(), 0o644);
    let st0 = s.start();
    s.cli_json(&["run", "--bg", "--name", "kept", "--", "sleep", "600"]);
    let pid = pid_of(&s, "kept");
    let listen = format!("127.0.0.1:{}", server::free_port());
    let dry = s.cli_json(&["pair", "--dry-run", "--listen", &listen]);
    assert_eq!(dry["dry_run"], true, "{dry}");
    assert_eq!(dry["changes"]["quic_listen"], listen.as_str());
    assert!(dry["changes"]["quic_auth_token"].as_str().unwrap().contains("redacted"), "{dry}");
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), mine, "a dry run writes nothing");
    let out = s.cli(&["pair", "--setup", "--listen", &listen, "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = std::fs::read_to_string(s.config_path()).unwrap();
    assert!(text.starts_with("# my own settings\nhistory_mb = 7\n"), "{text}");
    assert!(text.contains("# resume rules\n[[resume_rules]]\nprogram = \"x\"\nallow = false\n"), "{text}");
    assert!(text.contains(&format!("quic_listen = \"{listen}\"")), "{text}");
    assert_eq!(mode(&s.config_path()), 0o600, "it holds the token");
    let token = written_token(&s);
    assert!(token.len() >= 32, "a long random token");
    assert!(v["uri"].as_str().unwrap().contains(&format!("tok={token}")), "{v}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains(&token), "never on stderr");
    assert!(!s.core_log().contains(&token), "never in the log");
    let st = s.cli_json(&["server", "status"]);
    s.remember(&st);
    assert_eq!(st["quic_addr"], listen.as_str());
    assert_ne!(st["pid"], st0["pid"], "the core restarted");
    assert_eq!(pid_of(&s, "kept"), pid, "its program kept running");
    // Bound now: it only pairs, the file stays as it is.
    let again = s.cli_json(&["pair", "--setup", "--json"]);
    assert_eq!(again["uri"], v["uri"]);
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap(), text);
}

/// R: a world with no config folder gets one (0700) and a private file
/// (0600); a quic_auth_token the file already has is kept (never replaced).
#[test]
fn c15_pair_setup_creates_a_private_config_and_keeps_a_token() {
    let s = Server::new();
    s.start();
    let listen = format!("127.0.0.1:{}", server::free_port());
    let out = s.cli(&["pair", "--yes", "--listen", &listen, "--no-qr", "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(mode(&s.config_dir()), 0o700);
    assert_eq!(mode(&s.config_path()), 0o600);
    s.refresh_pids();
    drop(s);

    let s = Server::new();
    let mine = "quic_auth_token = \"this-computers-own-token-0123\"\n";
    s.write_config(mine);
    s.start();
    let listen = format!("127.0.0.1:{}", server::free_port());
    let dry = s.cli(&["pair", "--dry-run", "--listen", &listen]);
    assert!(dry.status.success());
    assert!(!String::from_utf8_lossy(&dry.stdout).contains("this-computers-own-token"), "redacted in a dry run");
    let out = s.cli(&["pair", "--setup", "--listen", &listen, "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["uri"].as_str().unwrap().contains("tok=this-computers-own-token-0123"), "{v}");
    assert_eq!(std::fs::read_to_string(s.config_path()).unwrap().lines().filter(|l| l.starts_with("quic_auth_token")).count(), 1, "kept, not added again");
    s.refresh_pids();
}

/// R: a config.toml another tool manages (a "managed by" comment, read-only,
/// a symlink) is never written: the hint names the file, says a managed
/// setup may own it and gives the lines to add (the token as a placeholder).
#[test]
fn c16_pair_setup_never_writes_a_managed_config() {
    let s = Server::new();
    s.start();
    let listen = format!("127.0.0.1:{}", server::free_port());
    let real = s.root.join("work/real.toml");
    for (case, why) in [("marker", "managed by"), ("read-only", "read-only"), ("symlink", "symlink")] {
        let _ = std::fs::remove_file(s.config_path());
        match case {
            "marker" => s.write_config("# Managed by agent-infra: edits are overwritten\nhistory_mb = 7\n"),
            "read-only" => {
                s.write_config("history_mb = 7\n");
                server::set_mode(&s.config_path(), 0o400);
            }
            _ => {
                std::fs::write(&real, "history_mb = 7\n").unwrap();
                std::os::unix::fs::symlink(&real, s.config_path()).unwrap();
            }
        }
        let before = std::fs::read(s.config_path()).unwrap();
        let out = s.cli(&["pair", "--setup", "--listen", &listen]);
        assert_eq!(out.status.code(), Some(5), "{case}");
        let e = stderr_json(&out);
        assert_eq!(e["error"]["message"], "no direct listener is bound");
        let hint = e["error"]["hint"].as_str().unwrap();
        for w in [s.config_path().to_str().unwrap(), why, "agent-infra", &format!("quic_listen = \"{listen}\""), "quic_auth_token = \"<a random secret"] {
            assert!(hint.to_lowercase().contains(&w.to_lowercase()), "{case}: {w}: {hint}");
        }
        assert_eq!(std::fs::read(s.config_path()).unwrap(), before, "{case}: untouched");
        server::set_mode(&s.config_path(), 0o600);
    }
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "history_mb = 7\n");
}

/// R: at a terminal, `rgn pair` asks before it sets anything up, saying it
/// writes config.toml, restarts the core and binds a port: "n" changes
/// nothing (still the error), "y" sets it up and prints the link, the only
/// place the token shows.
#[test]
fn c17_pair_at_a_terminal_asks_first() {
    let s = Server::new();
    s.start();
    let listen = format!("127.0.0.1:{}", server::free_port());
    let (code, text) = s.cli_tty(&["pair", "--listen", &listen], "[y/N]", "n\n");
    assert_eq!(code, Some(5), "{text}");
    for w in [&format!("write to {}", s.config_path().display())[..], "restart the core", "programs keep running", "bind UDP port"] {
        assert!(text.contains(w), "{w}: {text}");
    }
    assert!(!s.config_path().exists(), "no means nothing written: {text}");
    let (code, text) = s.cli_tty(&["pair", "--listen", &listen, "--no-qr"], "[y/N]", "y\n");
    assert_eq!(code, Some(0), "{text}");
    let token = written_token(&s);
    assert_eq!(mode(&s.config_path()), 0o600);
    assert_eq!(text.matches(&token).count(), 1, "the token only in the link: {text}");
    let link = text.lines().find(|l| l.contains(&token)).unwrap();
    assert!(link.trim_start().starts_with("regina://pair?"), "{link}");
    s.refresh_pids();
}
