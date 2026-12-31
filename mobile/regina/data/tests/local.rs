//! Zero config: the app's data source on a computer that has the old app's
//! files and a running core, and nothing else. No pairing code, no token, no
//! certificate, and the core has NO direct listener at all (only its unix
//! socket). A first launch must show "This computer" over the socket and the
//! old app's ssh machine, both online, and a shell on each must take typing.
//!
//! The scratch "other machine" is the same scratch core reached through a
//! `via` command that stands in for ssh and runs the remote line in a shell
//! (the real ssh and a real sshd are covered in regina-client's tests).

use exact_data_seam::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SESSION: &str = "zero";

fn core_bin() -> PathBuf {
    std::env::var_os("REGINA_CORE_BIN").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/target/debug/regina-core")
    })
}

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        let root = std::env::temp_dir().join(format!("rgd-zero-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        use std::os::unix::fs::PermissionsExt;
        for d in ["home", "state", "config/regina-core", "run", "bin"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["", "home", "state", "config", "config/regina-core", "run"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Scratch { root }
    }

    fn command(&self, bin: &Path) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("REGINA_SESSION", SESSION)
            .env_remove("REGINA_SOCKET");
        cmd
    }

    fn run(&self, args: &[&str]) -> serde_json::Value {
        let out = self.command(&core_bin()).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.command(&core_bin()).args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn s(v: &str) -> Value {
    Value::str(v)
}

fn field(v: &Value, i: usize) -> &Value {
    match v {
        Value::Record(items) => &items[i],
        other => panic!("not a record: {other:?}"),
    }
}

fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::List(items) => items.iter().cloned().collect(),
        other => panic!("not a list: {other:?}"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct App {
    r: Regina,
    store: Store,
}

impl App {
    fn ask(&mut self, source: &str, args: &[Value]) -> Value {
        let mut answer = self.r.answer(&mut self.store, source, args).unwrap();
        for _ in 0..8 {
            match answer {
                Answer::Now(v) => return v,
                Answer::Later(_) => {
                    // No hosts file on a first launch; every write lands.
                    let outcome = if source == "home" || source == "hosts" || source == "diagnostics" {
                        Outcome::Storage(br#"{"error":"no such file"}"#.to_vec())
                    } else {
                        Outcome::Storage(b"{}".to_vec())
                    };
                    answer = self.r.parse(&mut self.store, source, args, outcome).unwrap();
                }
            }
        }
        panic!("{source} kept answering later");
    }

    fn home(&mut self) -> Value {
        self.ask("home", &[Value::Number(now()), Value::Bool(false), s(""), Value::list(vec![]), s(""), Value::list(vec![]), s("")])
    }

    /// (id, name, state) of every host the home screen lists.
    fn hosts(&mut self) -> Vec<(String, String, String)> {
        let home = self.home();
        list(field(&home, 1)).iter().map(|h| (text(field(h, 0)), text(field(h, 1)), text(field(h, 3)))).collect()
    }
}

#[test]
fn a_first_launch_shows_this_computer_and_the_old_ssh_machine_online_with_no_config() {
    let scratch = Scratch::new();
    // The core: NO quic_listen, NO tcp_listen, NO token. Its socket only.
    std::fs::write(scratch.root.join("config/regina-core/config.toml"), "").unwrap();
    scratch.run(&["server", "start"]);
    let socket = scratch.root.join("run/regina-core").join(format!("{SESSION}.sock"));
    assert!(socket.exists(), "the core's socket is at {}", socket.display());
    let status = scratch.run(&["server", "status"]);
    assert!(status["quic_cert_sha256"].is_null(), "no direct listener: {status}");

    // The old app's state: what the core itself kept (core.json is written by
    // the running core), and a machines.json with one machine reached over
    // ssh. The machine's "ssh" is a command that runs the remote line in a
    // shell with this scratch core's folders, as sshd's shell would.
    let state = scratch.root.join("state/regina-core").join(SESSION);
    assert!(state.join("core.json").exists(), "the running core wrote its identity");
    std::os::unix::fs::symlink(core_bin(), scratch.root.join("bin/regina-core")).unwrap();
    let script = scratch.root.join("bin/fake-ssh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nexport XDG_STATE_HOME='{}' XDG_CONFIG_HOME='{}' XDG_RUNTIME_DIR='{}' PATH='{}':\"$PATH\"\nunset REGINA_SESSION REGINA_SOCKET\nexec sh -c \"$1\"\n",
            scratch.root.join("state").display(),
            scratch.root.join("config").display(),
            scratch.root.join("run").display(),
            scratch.root.join("bin").display(),
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let machines = serde_json::json!([{
        "name": "rohan", "target": script.display().to_string(), "via": true, "temporary": false,
        "session": SESSION, "id": "aaaabbbbccccdddd", "host": "rohan", "version": "rgn 0.1.27",
        "keeps_running_after_logout": null, "logout_linger_user": null
    }]);
    std::fs::write(state.join("machines.json"), serde_json::to_vec_pretty(&machines).unwrap()).unwrap();

    // The app's own process sees what the old app and its core saw.
    // SAFETY: this file's only test; nothing else reads the environment now.
    unsafe {
        for (k, v) in [
            ("HOME", scratch.root.join("home")),
            ("XDG_STATE_HOME", scratch.root.join("state")),
            ("XDG_CONFIG_HOME", scratch.root.join("config")),
            ("XDG_RUNTIME_DIR", scratch.root.join("run")),
        ] {
            std::env::set_var(k, v);
        }
        std::env::set_var("REGINA_SESSION", SESSION);
        std::env::remove_var("REGINA_SOCKET");
        std::env::remove_var("REGINA_NO_OLD_IMPORT");
        std::env::set_var("REGINA_NET_ON_HOST", "1");
    }
    let grants = Regina::default().grants().to_string();
    let mut app = App { r: Regina::default(), store: Store::new(&grants, Vec::new()) };

    // First launch, nothing paired: both machines are there, and they connect.
    let hosts = until("two online hosts", || {
        let hosts = app.hosts();
        (hosts.len() == 2 && hosts.iter().all(|(_, _, state)| state == "online")).then_some(hosts)
    });
    let names: Vec<&str> = hosts.iter().map(|(_, n, _)| n.as_str()).collect();
    assert!(names.contains(&"This computer") && names.contains(&"rohan"), "{names:?}");
    // No secret was needed: whatever the secret store holds is empty.
    let secrets = app.store.get("regina-hosts").map(|s| s.to_string()).unwrap_or_else(|| "{}".into());
    let held: serde_json::Value = serde_json::from_str(&secrets).unwrap();
    for (host, secret) in held.as_object().expect("a map of host secrets") {
        assert_eq!((secret["token"].as_str(), secret["cert"].as_str()), (Some(""), Some("")), "{host}");
    }

    // A shell on each takes typing.
    for (id, name, _) in &hosts {
        let created = until("a new shell", || {
            let v = app.ask("newSession", &[s(id), s(""), Value::Bool(false)]);
            (field(&v, 0) == &Value::Bool(true)).then_some(v)
        });
        assert_eq!(field(&created, 0), &Value::Bool(true), "{name}: {created:?}");
    }
    // Each host lists its shell, and typing in it reaches the core behind it:
    // over the socket for This computer, over ssh for rohan.
    for (id, name, _) in &hosts {
        let key = until("the host's session", || {
            let home = app.home();
            list(field(&home, 1))
                .iter()
                .filter(|h| text(field(h, 0)) == *id)
                .flat_map(|h| list(field(h, 7)))
                .flat_map(|sec| list(field(&sec, 6)))
                .map(|row| text(field(&row, 0)))
                .next()
        });
        assert!(key.starts_with(&format!("{id}~")), "{key}");
        app.ask("terminalMessage", &[s(&key), s("size 100 30 8 16")]);
        app.ask("terminal", &[s(&key), Value::Number(now()), Value::Bool(false), s("graphite")]);
        until("attached", || {
            app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
            app.r.core().terminal(&key).echo_channel.then_some(())
        });
        let word = format!("zero-{}", id.trim_start_matches('h'));
        // The field starts at the sentinel the view holds (first answer of a terminal).
        let typed = format!("\u{200B}echo {word}-$((6*7))");
        app.ask("terminalField", &[s(&key), s(&typed), Value::Bool(false)]);
        app.ask(
            "terminalKey",
            &[s(&key), s("Enter"), s("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)],
        );
        until(&format!("{name}'s shell output"), || {
            let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
            let f = regina_terminal::regina_frame::Frame::decode(&text(field(&frame, 0))).expect("a frame");
            (0..f.rows).any(|r| f.row_text(r).trim_end() == format!("{word}-42")).then_some(())
        });
        regina_data::detach_terminal(&key);
    }
}
