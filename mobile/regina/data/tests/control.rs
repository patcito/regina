//! The control socket against a real scratch core: `regina-app do / ls` over
//! `$REGINA_APP_HOME/regina-app.sock`, the window answering them from its own
//! polls (`controlInbox`). A space is made, listed, renamed and closed by
//! name, a tab made in it, a view command (`space.next`) reaches the view
//! with its argument, one with two arguments is refused, and a program asked
//! for with `argv` is started in the new space's shell.

//! (the real ssh and a real sshd are covered in regina-client's tests).

use exact_data_seam::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SESSION: &str = "ctl";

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
        let root = std::env::temp_dir().join(format!("rgd-ctl-{}", std::process::id()));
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
/// A request to the socket made on its own thread, so the window can keep polling.
fn call(sock: &Path, cmd: serde_json::Value) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let sock = sock.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(regina_app::control::send(&sock, &cmd).unwrap_or_else(|e| serde_json::json!({"error": e})));
    });
    rx
}

#[test]
fn a_script_makes_lists_renames_and_closes_spaces_and_the_view_hears_its_own_commands() {
    let scratch = Scratch::new();
    std::fs::write(scratch.root.join("config/regina-core/config.toml"), "").unwrap();
    scratch.run(&["server", "start"]);
    let apphome = scratch.root.join("apphome");
    std::fs::create_dir_all(&apphome).unwrap();
    // SAFETY: this file's only test; nothing else reads the environment now.
    unsafe {
        for (k, v) in [
            ("HOME", scratch.root.join("home")),
            ("XDG_STATE_HOME", scratch.root.join("state")),
            ("XDG_CONFIG_HOME", scratch.root.join("config")),
            ("XDG_RUNTIME_DIR", scratch.root.join("run")),
            ("REGINA_APP_HOME", apphome.clone()),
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
    let hosts = until("the local host online", || {
        let hosts = app.hosts();
        (hosts.len() == 1 && hosts[0].2 == "online").then_some(hosts)
    });
    let host = hosts[0].0.clone();
    let sock = apphome.join("regina-app.sock");
    let poll = |app: &mut App, tab: &str| -> Vec<(f64, String, String)> {
        let v = app.ask("controlInbox", &[Value::Number(now()), s(&host), s(""), s(""), s(tab), s("home"), Value::Number(13.0)]);
        list(&v).iter().map(|c| (c_num(field(c, 0)), text(field(c, 1)), text(field(c, 2)))).collect()
    };
    fn c_num(v: &Value) -> f64 {
        v.as_number().unwrap_or_default()
    }
    // The first poll starts the socket; `ls` is answered once the window has published.
    poll(&mut app, "");
    until("the socket", || sock.exists().then_some(()));
    let ls = |app: &mut App| -> serde_json::Value {
        let rx = call(&sock, serde_json::json!({"ls": true}));
        until("ls answered", || {
            poll(app, "");
            rx.try_recv().ok()
        })
    };
    let do_ = |app: &mut App, name: &str, args: serde_json::Value| -> serde_json::Value {
        let rx = call(&sock, serde_json::json!({"do": name, "args": args}));
        until(&format!("{name} answered"), || {
            // A command for the view is answered by the view: here, the test's own `controlAck`.
            for (seq, _, _) in poll(app, "") {
                app.ask("controlAck", &[Value::Number(seq), s("")]);
            }
            rx.try_recv().ok()
        })
    };
    // A space, by name and folder, with a program in its first shell.
    let made = until("the layout is loaded and a space is made", || {
        let r = do_(&mut app, "space.new", serde_json::json!({"name": "api", "folder": "/tmp", "argv": ["sh", "-c", "echo started-by-argv; sleep 30"]}));
        (r.get("error").is_none()).then_some(r)
    });
    assert_eq!(made["ok"], true, "{made}");
    let listing = until("the space in ls", || {
        let l = ls(&mut app);
        l["spaces"].as_array().filter(|a| a.iter().any(|sp| sp["name"] == "api")).map(|_| l.clone())
    });
    let space = listing["spaces"].as_array().unwrap().iter().find(|sp| sp["name"] == "api").unwrap().clone();
    let id = space["id"].as_str().unwrap().to_string();
    assert_eq!(space["folder"], "/tmp");
    let terminal = space["tabs"][0]["terminals"][0]["terminal"].as_str().unwrap().to_string();
    // The program asked for is running there (the shell's `exec`).
    until("argv ran", || {
        let out = scratch.command(&core_bin()).args(["read", &terminal]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains("started-by-argv").then_some(())
    });
    // A tab in it, a rename, and the tab seen by id.
    assert_eq!(do_(&mut app, "tab.new", serde_json::json!({"name": "second", "space": id}))["ok"], true);
    let tabs = until("two tabs", || {
        let l = ls(&mut app);
        let sp = l["spaces"].as_array()?.iter().find(|sp| sp["id"] == id.as_str())?.clone();
        (sp["tabs"].as_array()?.len() == 2).then_some(sp)
    });
    assert!(tabs["tabs"].as_array().unwrap().iter().any(|t| t["name"] == "second"));
    assert_eq!(do_(&mut app, "space.rename", serde_json::json!({"id": id, "name": "renamed"}))["ok"], true);
    until("renamed", || ls(&mut app)["spaces"].as_array()?.iter().any(|sp| sp["name"] == "renamed").then_some(()));
    // A command that is the view's: it reaches the view as a key binding's name:value, and the view's answer comes back.
    let view_side = {
        let rx = call(&sock, serde_json::json!({"do": "space.select", "args": {"index": 2}}));
        let mut got = None;
        let reply = until("the view answered", || {
            for (seq, name, arg) in poll(&mut app, "") {
                got = Some((name, arg));
                app.ask("controlAck", &[Value::Number(seq), s("")]);
            }
            rx.try_recv().ok()
        });
        (got, reply)
    };
    assert_eq!(view_side.0, Some(("space.select".to_string(), "2".to_string())));
    assert_eq!(view_side.1["ok"], true);
    // Two arguments for a view command, a command the app does not run, an unknown one, and a missing argument.
    let two = do_(&mut app, "pane.split", serde_json::json!({"direction": "right", "pane": "p1"}));
    assert!(two["error"].as_str().unwrap().contains("one argument"), "{two}");
    let nope = do_(&mut app, "mod.open", serde_json::json!({"name": "x"}));
    assert!(nope["error"].as_str().unwrap().contains("not available"), "{nope}");
    assert!(do_(&mut app, "no.such", serde_json::json!({}))["error"].as_str().unwrap().contains("unknown command"));
    assert!(do_(&mut app, "pane.split", serde_json::json!({}))["error"].as_str().unwrap().contains("direction"));
    // status says what the window is on.
    poll(&mut app, "tab1");
    let rx = call(&sock, serde_json::json!({"status": true}));
    let status = until("status", || {
        poll(&mut app, "tab1");
        rx.try_recv().ok()
    });
    assert_eq!((status["page"].as_str(), status["tab"].as_str(), status["host"].as_str()), (Some("home"), Some("tab1"), Some(host.as_str())));
    // The layout commands: the sidebar hidden through the socket is a click on the layout, not an edit of its file.
    let hid = do_(&mut app, "layout.hide", serde_json::json!({"id": "sidebar"}));
    assert_eq!(hid["layout"], "main", "{hid}");
    let view = app.ask("layoutView", &[Value::Number(now())]);
    assert_eq!(field(&view, 1), &Value::Bool(false), "the sidebar is hidden: {view:?}");
    assert!(std::fs::read_to_string(apphome.join("layouts/.state/main.json")).unwrap().contains("\"hidden\": true"));
    assert_eq!(do_(&mut app, "layout.toggle", serde_json::json!({"id": "sidebar"}))["ok"], true);
    assert_eq!(field(&app.ask("layoutView", &[Value::Number(now())]), 1), &Value::Bool(true));
    let bad = do_(&mut app, "layout.hide", serde_json::json!({"id": "nope"}));
    assert!(bad["error"].as_str().unwrap().contains("no node"), "{bad}");
    // And the space is closed by id, its terminal ended.
    assert_eq!(do_(&mut app, "space.close", serde_json::json!({"id": id}))["ok"], true);
    until("the space is gone", || {
        ls(&mut app)["spaces"].as_array().filter(|a| !a.iter().any(|sp| sp["id"] == id.as_str())).map(|_| ())
    });
}
