//! regina-client's two zero-config transports against a real regina-core: its
//! unix socket (no pairing: the socket is the auth), and the ssh stdio proxy
//! (`regina-core connect` behind a command), here through a `via` command that
//! stands in for ssh and runs the remote line exactly as sshd's shell would.
//! `tests/ssh_real.rs` runs the same through a real sshd and the real ssh.

mod common;

use common::*;
use regina_client::*;
use std::path::PathBuf;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(20);

/// Where the scratch core listens (`$XDG_RUNTIME_DIR/regina-core/<session>.sock`,
/// the default `Paths::from_env` computes).
fn socket_of(core: &Core) -> PathBuf {
    core.root.join("run").join("regina-core").join(format!("{}.sock", core.session))
}

/// A shell on `client`, typing a command and reading it back.
fn run_a_command(client: &Client, word: &str) {
    let address = shell(client);
    until("the new terminal in the list", LONG, || client.terminals().into_iter().find(|t| t.address == address));
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    screen.pump(&att, Duration::from_millis(300));
    type_keys(&att, &format!("echo {word}-$((6*7))\r"));
    screen.until(&att, &format!("{word}-42"), LONG);
}

#[test]
fn a_local_socket_connects_with_no_pairing_and_runs_a_shell() {
    let core = Core::start();
    let socket = socket_of(&core);
    assert!(socket.exists(), "the scratch core's socket is at {}", socket.display());
    // No address, no pin, no token: only the socket path.
    let host = Host { name: "This computer".into(), local_socket: Some(socket.display().to_string()), ..Host::default() };
    let client = Client::connect(host, quick());
    let features = connected(&client);
    assert_eq!(transport(&client), Transport::Local);
    assert!(features.regina_echo && features.terminal_complete, "{features:?}");
    assert_eq!(features.core_id, core.core_id(), "the very core on that socket");
    // hello names the device.
    let who = client.call("server.clients", serde_json::json!({})).unwrap();
    assert!(who.to_string().contains("regina-mobile"), "{who}");
    run_a_command(&client, "local");
    // The connection log names the transport and the path.
    assert!(
        client.history().iter().any(|e| format!("{:?}", e.event).contains("Local")),
        "{:?}",
        client.history().iter().map(|e| format!("{:?}", e.event)).collect::<Vec<_>>()
    );
    client.disconnect();
    wait_for(&client, "disconnect", LONG, |s| *s == ConnectionState::Disconnected);
}

#[test]
fn a_local_socket_with_no_core_retries_and_says_so_then_connects_when_it_starts() {
    let core = Core::start();
    let socket = socket_of(&core);
    // Another path: nothing listens there.
    let missing = core.root.join("run").join("regina-core").join("nobody.sock");
    let host = Host { name: "gone".into(), local_socket: Some(missing.display().to_string()), ..Host::default() };
    let client = Client::connect(host, quick());
    let st = wait_for(&client, "a backoff", LONG, |s| matches!(s, ConnectionState::Backoff { .. }));
    match st {
        ConnectionState::Backoff { error, .. } => {
            assert_eq!(error.kind, ErrorKind::Unreachable);
            assert!(error.message.contains("no core is listening at"), "{error:?}");
        }
        other => panic!("{other:?}"),
    }
    // Pointing the host at the live socket (a person started their core) connects it.
    client.set_host(Host { name: "This computer".into(), local_socket: Some(socket.display().to_string()), ..Host::default() });
    client.reconnect();
    connected(&client);
    assert_eq!(transport(&client), Transport::Local);
}

#[test]
fn a_restarted_core_is_found_again_on_its_socket() {
    let core = Core::start();
    let host = Host { name: "This computer".into(), local_socket: Some(socket_of(&core).display().to_string()), ..Host::default() };
    let client = Client::connect(host, quick());
    connected(&client);
    core.restart();
    // The line drops, backs off and comes back over the same socket.
    until("a new connection", LONG, || {
        matches!(client.state(), ConnectionState::Connected { transport: Transport::Local, .. }).then_some(())
    });
    run_a_command(&client, "again");
}

/// A command that behaves like `ssh <host> <line>`: it runs the remote line in
/// a shell, with the environment of a login on the machine that runs `core`
/// (its runtime, state and config folders, `regina-core` on PATH). The session
/// is NOT in the script's environment: the route has to send it itself.
fn fake_ssh(core: &Core) -> PathBuf {
    let bin = core.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let _ = std::fs::remove_file(bin.join("regina-core"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&core.bin, bin.join("regina-core")).unwrap();
    let script = bin.join("fake-ssh");
    let text = format!(
        "#!/bin/sh\nexport XDG_STATE_HOME='{}' XDG_CONFIG_HOME='{}' XDG_RUNTIME_DIR='{}' PATH='{}':\"$PATH\"\nunset REGINA_SESSION REGINA_SOCKET\nexec sh -c \"$1\"\n",
        core.root.join("state").display(),
        core.root.join("config").display(),
        core.root.join("run").display(),
        bin.display(),
    );
    std::fs::write(&script, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    script
}

#[test]
fn a_via_machine_reaches_its_core_through_the_remote_line_and_runs_a_shell() {
    let core = Core::start();
    let script = fake_ssh(&core);
    // An ssh-only machine: no address, no pin, no token. The route is all there is.
    let host = Host {
        name: "rohan".into(),
        ssh: Some(SshRoute { target: script.display().to_string(), via: true, session: Some(core.session.clone()) }),
        ..Host::default()
    };
    let client = Client::connect(host, quick());
    let features = connected(&client);
    assert_eq!(transport(&client), Transport::Ssh);
    assert_eq!(features.core_id, core.core_id());
    assert!(features.regina_echo, "{features:?}");
    run_a_command(&client, "ssh");
    client.disconnect();
    wait_for(&client, "disconnect", LONG, |s| *s == ConnectionState::Disconnected);
}

#[test]
fn a_machine_with_quic_and_ssh_prefers_quic_and_falls_back_to_ssh() {
    let core = Core::start();
    let script = fake_ssh(&core);
    let route = SshRoute { target: script.display().to_string(), via: true, session: Some(core.session.clone()) };
    // QUIC is up: it wins, ssh never starts.
    let good = Host { ssh: Some(route.clone()), ..core.host() };
    let client = Client::connect(good, quick());
    connected(&client);
    assert_eq!(transport(&client), Transport::Quic);
    client.disconnect();
    // QUIC (and TCP) point at nothing: ssh gets in, after its head start.
    let dead = Host {
        address: "127.0.0.1:9".into(),
        tcp_address: Some("127.0.0.1:9".into()),
        ssh: Some(route),
        ..core.host()
    };
    let opts = Options { ssh_delay: Duration::from_millis(300), ..quick() };
    let client = Client::connect(dead, opts);
    connected(&client);
    assert_eq!(transport(&client), Transport::Ssh);
    run_a_command(&client, "fallback");
}

#[test]
fn an_ssh_machine_that_needs_a_login_fails_once_with_a_clear_reason() {
    // A command that behaves like ssh refused for want of a key.
    let dir = std::env::temp_dir().join(format!("rgc-nologin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("deny");
    std::fs::write(&script, "#!/bin/sh\necho 'user@box: Permission denied (publickey,password).' >&2\nexit 255\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let host = Host {
        name: "locked".into(),
        ssh: Some(SshRoute { target: script.display().to_string(), via: true, session: None }),
        ..Host::default()
    };
    let client = Client::connect(host, quick());
    let st = wait_for(&client, "failed", LONG, |s| matches!(s, ConnectionState::Failed { .. }));
    match st {
        ConnectionState::Failed { error } => {
            assert_eq!(error.kind, ErrorKind::NeedsLogin);
            assert!(error.message.contains("log in once"), "{error:?}");
        }
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
