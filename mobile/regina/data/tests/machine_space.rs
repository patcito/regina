//! A space made on ANOTHER machine lives in that machine's document: the
//! app's own core (this computer) only keeps the line to it.
//!
//! End to end against real cores: core A is this computer (its own folders,
//! its session, a listener the app pairs with), core B is another machine,
//! reached the way ssh reaches one: a `--via` command that is handed the
//! remote shell line and runs it with B's own HOME and XDG folders (so
//! `regina-core connect` starts B's core there, on demand, in its own
//! session). Nothing of the person's own machine is touched: both cores are
//! scratch ones under the temp folder, and the app runs with A's environment,
//! never a real one.
//!
//! What it proves, step by step: `machine add` connects over that line;
//! `space.new_on` puts the space and its terminal in B's `regina-app` document
//! (A's has no such space, and A only mirrors the terminal) and home shows it
//! as a section of its own under the machine; the overview lists it; and a
//! brand new app (a new store, re-paired) finds it again, because the
//! document, not the app, holds it.

use exact_data_seam::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The space the test makes on the machine, and the machine's name here.
const SPACE: &str = "remote work";
const MACHINE: &str = "box";
/// Core A is this computer, as the old desktop app's default session.
const SESSION_A: &str = "main";
/// Core B is another machine, its own session there.
const SESSION_B: &str = "other";
const TOKEN: &str = "shared-test-token-0123456789abcdef";

fn core_bin() -> PathBuf {
    std::env::var_os("REGINA_CORE_BIN").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/target/debug/regina-core")
    })
}

/// A free port that nothing else holds, for the app's own line to core A.
fn port() -> u16 {
    loop {
        let u = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let p = u.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

/// One scratch core: its own HOME, its own XDG folders, its own session. Its
/// `bin/regina-core` is the build under test, so a `--via` line that says
/// `regina-core` finds it on the remote PATH, as an installed rgn would.
struct Node {
    root: PathBuf,
    session: &'static str,
}

impl Node {
    fn new(tag: &str, session: &'static str) -> Node {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rgd-machine-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["", "home", "state", "config/regina-core", "run", "bin"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::os::unix::fs::symlink(core_bin(), root.join("bin/regina-core")).unwrap();
        let node = Node { root, session };
        // Nothing in the config: no direct listener unless a test asks for one.
        std::fs::write(node.path("config/regina-core/config.toml"), "").unwrap();
        node
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.root.join(rest)
    }

    /// The core's own folders as this node's core and CLI see them.
    fn command(&self, bin: &Path) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("REGINA_SESSION", self.session)
            .env_remove("REGINA_SOCKET");
        cmd
    }

    fn run(&self, args: &[&str]) -> Json {
        let out = self.command(&core_bin()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "regina-core {args:?} (session {}): {}",
            self.session,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Json::Null)
    }

    fn stop(&self) {
        let _ = self.command(&core_bin()).args(["server", "stop"]).output();
    }

    /// A core that answers the app itself: a certificate, a pin, a token.
    fn listen(&self) {
        use std::os::unix::fs::PermissionsExt;
        let (quic, tcp) = (port(), port());
        let cfg = self.path("config/regina-core/config.toml");
        std::fs::write(
            &cfg,
            format!("quic_listen = \"127.0.0.1:{quic}\"\ntcp_listen = \"127.0.0.1:{tcp}\"\nquic_auth_token = \"{TOKEN}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
        self.run(&["server", "start"]);
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.run(&["server", "status"])["quic_cert_sha256"].is_null()
            || std::net::TcpStream::connect(("127.0.0.1", tcp)).is_err()
        {
            assert!(Instant::now() < deadline, "core {} never listened", self.session);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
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

fn accepted(v: &Value) -> bool {
    field(v, 0) == &Value::Bool(true)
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

/// The app: the data source and the store the host would give it. A source
/// that answers `Later` (a storage read or write) gets its outcome at once.
struct App {
    r: Regina,
    store: Store,
}

impl App {
    /// A launch of the app alone: no old desktop app's files, no pairing yet.
    fn new() -> App {
        // A desktop development run: the canvas's frame is answered here too.
        std::env::set_var("REGINA_NET_ON_HOST", "1");
        // This app's own store only: nothing of a previous desktop app.
        std::env::set_var("REGINA_NO_OLD_IMPORT", "1");
        std::env::set_var("REGINA_SETTINGS_FILE", "off");
        let grants = Regina::default().grants().to_string();
        App { r: Regina::default(), store: Store::new(&grants, Vec::new()) }
    }

    fn ask(&mut self, source: &str, args: &[Value]) -> Value {
        let mut answer = self.r.answer(&mut self.store, source, args).unwrap();
        for _ in 0..8 {
            match answer {
                Answer::Now(v) => return v,
                Answer::Later(_) => {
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

    /// Pairs core A by the code `regina-core pair` prints (what a link or the
    /// camera gives the app), and answers A's host id.
    fn pair(&mut self, uri: &str) -> String {
        let paired = self.ask("pairPayload", &[s(uri), Value::Bool(false), Value::Bool(false)]);
        assert!(accepted(&paired), "the pairing was refused: {paired:?}");
        let host = text(field(&paired, 3));
        assert!(!host.is_empty(), "the pairing answered the host's id");
        host
    }

    /// The one host, connected.
    fn online(&mut self) -> String {
        until("the host to come online", || {
            let hosts = self.hosts();
            (hosts.len() == 1 && hosts[0].2 == "online").then(|| hosts[0].0.clone())
        })
    }
}

/// The section named `name` in home, with its host's id: (host, section).
fn section(app: &mut App, name: &str) -> Option<(String, Value)> {
    let home = app.home();
    list(field(&home, 1)).into_iter().find_map(|host| {
        list(field(&host, 7))
            .into_iter()
            .find(|sec| text(field(sec, 1)) == name)
            .map(|sec| (text(field(&host, 0)), sec))
    })
}

/// (key, title) of a section's rows.
fn rows_of(sec: &Value) -> Vec<(String, String)> {
    list(field(sec, 6)).iter().map(|row| (text(field(row, 0)), text(field(row, 1)))).collect()
}

/// What a core says its machines are, as `machine ls` lists them.
fn machine_state(node: &Node, name: &str) -> String {
    let listed = node.run(&["machine", "ls"]);
    listed["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["name"] == name)
        .map(|m| m["state"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default()
}

/// The terminals a core lists itself (its own, and its machines' under their name).
fn addresses(node: &Node) -> Vec<String> {
    node.run(&["ls"])["terminals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["address"].as_str().map(str::to_string))
        .collect()
}

/// A core's `regina-app` document (the spaces and tabs the app keeps there).
fn doc(node: &Node) -> Json {
    node.run(&["call", "doc.get", r#"{"name":"regina-app"}"#])
}

fn space_names(doc: &Json) -> Vec<String> {
    doc["value"]["spaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect()
}

/// Every `terminal` a JSON value names, wherever it sits in the pane tree.
fn terminals_in(v: &Json, out: &mut Vec<String>) {
    match v {
        Json::Object(map) => {
            if let Some(t) = map.get("terminal").and_then(Json::as_str) {
                out.push(t.to_string());
            }
            for v in map.values() {
                terminals_in(v, out);
            }
        }
        Json::Array(items) => items.iter().for_each(|v| terminals_in(v, out)),
        _ => {}
    }
}

/// The terminals of the space named `name` in a core's document.
fn terminals_of(doc: &Json, name: &str) -> Option<Vec<String>> {
    let space = doc["value"]["spaces"].as_array()?.iter().find(|s| s["name"] == name)?;
    let mut out = Vec::new();
    terminals_in(space, &mut out);
    out.dedup();
    Some(out)
}

#[test]
fn a_space_made_on_another_machine_lives_in_that_machines_document() {
    let a = Node::new("a", SESSION_A);
    let b = Node::new("b", SESSION_B);
    a.listen();

    // ---- 2. The machine, added through core A's own CLI over a `--via` line.
    // The command stands in for ssh: it gets the remote shell line as its last
    // argument and runs it there, with B's own folders and session exported,
    // so `regina-core connect` starts B's core on demand.
    let script = b.path("bin/fake-ssh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nexport HOME='{home}' XDG_STATE_HOME='{state}' XDG_CONFIG_HOME='{config}' \
             XDG_RUNTIME_DIR='{run}' REGINA_SESSION='{session}' PATH='{bin}':\"$PATH\"\n\
             unset REGINA_SOCKET\nexec sh -c \"$1\"\n",
            home = b.path("home").display(),
            state = b.path("state").display(),
            config = b.path("config").display(),
            run = b.path("run").display(),
            session = SESSION_B,
            bin = b.path("bin").display(),
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let via = script.display().to_string();
    let added = a.run(&["machine", "add", "--name", MACHINE, "--via", via.as_str(), "--install"]);
    assert_eq!(added["name"].as_str(), Some(MACHINE), "machine add: {added}");
    assert_eq!(added["via"].as_bool(), Some(true), "reached through the command, not ssh: {added}");
    let connected = until("the machine to connect", || {
        (machine_state(&a, MACHINE) == "connected").then_some(machine_state(&a, MACHINE))
    });
    assert_eq!(connected, "connected");
    // B's core really is up there, started by that line, in its own session
    // and folders: its socket is B's alone, and it is a different core.
    let socket_b = b.path("run/regina-core").join(format!("{SESSION_B}.sock"));
    assert!(socket_b.exists(), "B's core runs in its own folders at {}", socket_b.display());
    let (b_core, a_core) = (b.run(&["server", "status"]), a.run(&["server", "status"]));
    assert!(!b_core["core"]["id"].as_str().unwrap_or_default().is_empty(), "core B answers: {b_core}");
    assert_ne!(b_core["core"]["id"], a_core["core"]["id"], "two cores, not one");

    // ---- 3. The app, on this computer, with this computer's env.
    // SAFETY: this file's only test; nothing else reads the environment now.
    unsafe {
        for (k, v) in [
            ("HOME", a.path("home")),
            ("XDG_STATE_HOME", a.path("state")),
            ("XDG_CONFIG_HOME", a.path("config")),
            ("XDG_RUNTIME_DIR", a.path("run")),
        ] {
            std::env::set_var(k, v);
        }
        std::env::set_var("REGINA_SESSION", SESSION_A);
        std::env::remove_var("REGINA_SOCKET");
    }
    let mut app = App::new();
    let uri = a.run(&["pair", "--host", "127.0.0.1"])["uri"].as_str().expect("rgn pair prints a uri").to_string();
    let host = app.pair(&uri);
    assert_eq!(app.online(), host, "the app lists this computer online");

    // ---- 4. A space made ON the machine, through the host's own line.
    // The host's layout document is read a moment after the connection, on a
    // tick (`home` drains the answers), and `space.new_on` while it is still
    // unread is refused ("not loaded yet"). Waiting on an edit of a space that
    // is not there, which is refused the same way until the document has been
    // read and changes nothing after, tells which side of that line we are on.
    until("the host's layout document to read", || {
        app.home(); // a tick: reads the documents and drains their answers
        let v = app.ask("workspaceDo", &[s("space.rename"), s(&host), s("no-such-space"), s(""), s("")]);
        (!text(field(&v, 1)).contains("not loaded")).then_some(())
    });
    let created =
        app.ask("workspaceDo", &[s("space.new_on"), s(&host), s(MACHINE), s(""), s(SPACE), Value::Bool(false)]);
    assert!(accepted(&created), "space.new_on on {MACHINE}: {created:?}");
    let (section_host, sec) = until("the machine's space in home", || section(&mut app, SPACE));
    assert_eq!(section_host, host, "the section is under this host");
    assert_eq!(text(field(&sec, 11)), MACHINE, "the section names the machine that holds it: {sec:?}");
    let rows = rows_of(&sec);
    assert_eq!(rows.len(), 1, "one terminal, its own row: {rows:?}");
    let key = rows[0].0.clone();
    let prefix = format!("{host}~{MACHINE}/t");
    assert!(key.starts_with(&prefix), "the row's key is the machine's terminal ({prefix}…): {key}");
    let local = key.trim_start_matches(&format!("{host}~")).trim_start_matches(&format!("{MACHINE}/")).to_string();
    let qualified = format!("{MACHINE}/{local}");
    assert_eq!(key, format!("{host}~{qualified}"), "the row's key is the machine's own terminal id");

    // The space, and its terminal, are in B's document: A's has no such space,
    // and B is the core that runs the terminal, not A.
    let b_doc = until("the machine's document to hold the space", || {
        let d = doc(&b);
        terminals_of(&d, SPACE).map(|t| (d, t))
    });
    assert!(b_doc.1.contains(&local), "B's document holds {}: {:?}", local, b_doc.1);
    let held = space_names(&b_doc.0);
    assert_eq!(held.iter().filter(|n| *n == SPACE).count(), 1, "B's regina-app holds the space, once: {held:?}");
    let space_id = b_doc.0["value"]["spaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|sp| sp["name"] == SPACE)
        .and_then(|sp| sp["id"].as_str())
        .unwrap_or_default()
        .to_string();
    assert!(!space_id.is_empty(), "the space is the document's own, with its id");
    let a_doc = doc(&a);
    assert!(
        !space_names(&a_doc).iter().any(|n| n == SPACE),
        "this computer's document has no such space: {}",
        space_names(&a_doc).join(", ")
    );
    let b_terminals = addresses(&b);
    assert!(b_terminals.contains(&local), "B lists the terminal itself ({local}): {b_terminals:?}");
    assert!(b_terminals.iter().all(|t| !t.contains('/')), "B's own list is unqualified: {b_terminals:?}");
    let a_terminals = addresses(&a);
    assert!(a_terminals.contains(&qualified), "A only mirrors it as {qualified}: {a_terminals:?}");
    assert!(!a_terminals.contains(&local), "A does not hold it: {a_terminals:?}");

    // ---- 5. The overview: the machine's space, its tab, its one pane.
    let (space_name, tab_key) = until("the overview to list the space", || {
        let v = app.ask("overview", &[s(&host), Value::Number(now()), Value::Bool(false), s("graphite"), s(&key), Value::Number(3.0)]);
        let spaces = list(field(&v, 2));
        let space = spaces.into_iter().find(|sp| text(field(sp, 1)) == SPACE)?;
        let tabs = list(field(&space, 2));
        if tabs.len() != 1 {
            return None;
        }
        // OvTab: id, key, label, active, settled, left, right, up, down, tiles.
        let tiles = list(field(&tabs[0], 9));
        (tiles.first().map(|t| text(field(t, 0))) == Some(key.clone())).then(|| (text(field(&space, 1)), text(field(&tabs[0], 1))))
    });
    assert_eq!(space_name, SPACE);
    assert_eq!(tab_key, key, "the tab opens the machine's terminal");

    // ---- 6. A restart: a new app with a new store (nothing in memory, no
    // pairing remembered) while both cores keep running. The space comes back
    // because the machine's document holds it, not the app.
    drop(app);
    let mut app = App::new();
    let uri = a.run(&["pair", "--host", "127.0.0.1"])["uri"].as_str().unwrap().to_string();
    let host2 = app.pair(&uri);
    assert_eq!(host2, host, "the same host, paired again");
    assert_eq!(app.online(), host);
    let (again_host, again) = until("the machine's space after the restart", || section(&mut app, SPACE));
    assert_eq!(again_host, host);
    assert_eq!(text(field(&again, 11)), MACHINE);
    let rows = rows_of(&again);
    assert_eq!(rows.len(), 1, "the same one row: {rows:?}");
    assert_eq!(rows[0].0, key, "the same row key, restored from the machine's document");
    let listed = until("the overview again", || {
        let v = app.ask("overview", &[s(&host), Value::Number(now()), Value::Bool(false), s("graphite"), s(&key), Value::Number(3.0)]);
        list(field(&v, 2)).into_iter().find(|sp| text(field(sp, 1)) == SPACE)
    });
    let tabs = list(field(&listed, 2));
    assert_eq!(tabs.len(), 1, "one tab");
    let tiles = list(field(&tabs[0], 9));
    assert_eq!(tiles.first().map(|t| text(field(t, 0))).as_deref(), Some(key.as_str()), "its tile is the same terminal");

    // ---- 7. Cleanup is the nodes' Drop: both cores stop, both roots go.
    drop(app);
    eprintln!("done: the space lives in {MACHINE}'s document only ({key})");
}
