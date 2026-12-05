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
