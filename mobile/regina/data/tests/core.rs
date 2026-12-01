//! The app's data source against a real herdr-core: the screens' own sources
//! (pair, connect, list, create, attach, type, read) answered through
//! `Regina`, with the real client, the canvas's sessions and the one host
//! store. The Exact runtime is left out: the test asks the sources itself,
//! with a scratch store, driving the storage round trips the way the host does.

use exact_runner::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TOKEN: &str = "shared-test-token-0123456789abcdef";
const SENTINEL: &str = "\u{200B}";

fn core_bin() -> PathBuf {
    std::env::var_os("REGINA_CORE_BIN").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../core/target/debug/herdr-core")
    })
}

fn port() -> u16 {
    loop {
        let u = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let p = u.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

#[allow(dead_code)]
struct Core {
    root: PathBuf,
    quic: u16,
    tcp: u16,
}

impl Core {
    fn start() -> Core {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("rgd-core-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["state", "config/herdr-core", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        for d in ["", "state", "config", "config/herdr-core", "run"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (quic, tcp) = (port(), port());
        let cfg = root.join("config/herdr-core/config.toml");
        std::fs::write(
            &cfg,
            format!("quic_listen = \"127.0.0.1:{quic}\"\ntcp_listen = \"127.0.0.1:{tcp}\"\nquic_auth_token = \"{TOKEN}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
        let core = Core { root, quic, tcp };
        core.run(&["server", "start"]);
        let deadline = Instant::now() + Duration::from_secs(20);
        while core.run(&["server", "status"])["quic_cert_sha256"].is_null()
            || std::net::TcpStream::connect(("127.0.0.1", tcp)).is_err()
        {
            assert!(Instant::now() < deadline, "the core never listened");
            std::thread::sleep(Duration::from_millis(100));
        }
        core
    }

    fn run(&self, args: &[&str]) -> serde_json::Value {
        let out = Command::new(core_bin())
            .args(args)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("HC_SESSION", "data")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = Command::new(core_bin())
            .args(["server", "stop"])
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("HC_SESSION", "data")
            .output();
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

/// The app: the data source plus the store the host would give it. A source
/// that answers `Later` (a storage read or write) gets its outcome at once,
/// the way the host hands one back.
struct App {
    r: Regina,
    store: Store,
    /// Storage operations completed, in order.
    writes: Vec<String>,
    /// What the view would hold in the terminal's input field: the sentinel
    /// the last terminal answer asked it to write back (`TermFrame.reset`).
    field: String,
}

impl App {
    fn new(seed: Vec<(String, Vec<u8>)>) -> App {
        // A desktop development run: the canvas's frame answers here too.
        std::env::set_var("REGINA_NET_ON_HOST", "1");
        // This machine as it is, not as the app thinks it is: nothing of the
        // previous (desktop) app here, and no core on this computer picked up
        // from its socket (both are read on every launch of a desktop app).
        std::env::set_var("REGINA_NO_OLD_IMPORT", "1");
        let grants = Regina::default().grants().to_string();
        App { r: Regina::default(), store: Store::new(&grants, seed), writes: Vec::new(), field: SENTINEL.to_string() }
    }

    /// A first launch: no hosts file, no secrets.
    fn first_launch() -> App {
        App::new(Vec::new())
    }

    fn ask(&mut self, source: &str, args: &[Value]) -> Value {
        let mut answer = self.r.answer(&mut self.store, source, args).unwrap();
        for _ in 0..8 {
            match answer {
                Answer::Now(v) => {
                    if source.starts_with("terminal") && source != "terminal" {
                        if let Value::Record(items) = &v {
                            if let Some(r) = items.get(10).and_then(Value::as_str).filter(|r| !r.is_empty()) {
                                self.field = r.to_string();
                            }
                        }
                    }
                    return v;
                }
                Answer::Later(_) => {
                    // The file does not exist on a first launch; every write lands.
                    let outcome = if source == "home" || source == "hosts" || source == "diagnostics" {
                        Outcome::Storage(br#"{"error":"no such file"}"#.to_vec())
                    } else {
                        Outcome::Storage(b"{}".to_vec())
                    };
                    self.writes.push(source.to_string());
                    answer = self.r.parse(&mut self.store, source, args, outcome).unwrap();
                    if source == "home" || source == "hosts" {
                        // A read's outcome is only for the first call.
                        let _ = &self.writes;
                    }
                }
            }
        }
        panic!("{source} kept answering later");
    }

    /// Text typed into the terminal's input field, on top of what the view holds.
    fn type_text(&mut self, key: &str, text: &str) -> Value {
        let value = format!("{}{text}", self.field);
        self.ask("terminalField", &[s(key), s(&value), Value::Bool(false)])
    }

    fn home(&mut self, now: f64) -> Value {
        self.ask("home", &[Value::Number(now), Value::Bool(false), s(""), Value::list(vec![]), s(""), Value::list(vec![]), s("")])
    }

    /// The first session row in the home view, as (key, title).
    fn first_row(home: &Value) -> Option<(String, String)> {
        list(field(home, 1))
            .into_iter()
            .flat_map(|host| list(field(&host, 7)))
            .flat_map(|section| list(field(&section, 6)))
            .map(|row| (text(field(&row, 0)), text(field(&row, 1))))
            .next()
    }

    fn host_state(home: &Value) -> String {
        list(field(home, 1)).into_iter().map(|h| text(field(&h, 3))).next().unwrap_or_default()
    }

    fn host_id(home: &Value) -> String {
        list(field(home, 1)).into_iter().map(|h| text(field(&h, 0))).next().unwrap_or_default()
    }
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Every line of a terminal's frame as plain text.
fn frame_rows(frame: &Value) -> Vec<String> {
    let f = regina_terminal::regina_frame::Frame::decode(&text(field(frame, 0))).expect("a decodable frame");
    (0..f.rows).map(|r| f.row_text(r)).collect()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

#[test]
fn pair_connect_create_a_terminal_type_and_see_the_output() {
    let core = Core::start();
    let mut app = App::first_launch();

    // Pairing by the code `rgn pair` prints, as the camera or a link would.
    let code = core.run(&["pair", "--host", "127.0.0.1"]);
    let uri = code["uri"].as_str().expect("rgn pair prints a uri").to_string();
    let paired = app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
    assert_eq!(field(&paired, 0), &Value::Bool(true), "{paired:?}");
    let host = text(field(&paired, 3));
    assert!(!host.is_empty(), "the pairing answered the host's id");

    // It dials and connects over the real client.
    let home = until("connected", || {
        let h = app.home(now());
        (App::host_state(&h) == "online").then_some(h)
    });
    assert_eq!(App::host_id(&home), host);

    // The token went to the one store: the hosts file names the host, the
    // secret holds the token and the pin, and no other secret is written.
    let secrets = app.store.get("regina-hosts").expect("the secret was written").to_string();
    assert!(secrets.contains(TOKEN), "the token is in the secret store");
    assert!(app.store.get("regina.hosts").is_none());

    // A new shell, from the home screen's button. The host's workspaces may
    // still be on their way right after the connection: ask again.
    let created = until("a new shell", || {
        let v = app.ask("newSession", &[s(&host), s(""), Value::Bool(false)]);
        (field(&v, 0) == &Value::Bool(true)).then_some(v)
    });
    assert_eq!(field(&created, 0), &Value::Bool(true), "{created:?}");
    let (key, _) = until("a session", || App::first_row(&app.home(now())));
    assert!(key.starts_with(&format!("{host}~")), "{key}");

    // The canvas reports its size; the terminal attaches at it, not at a guess.
    let sized = app.ask("terminalMessage", &[s(&key), s("size 100 30 8 16")]);
    assert!(field(&sized, 0).as_str().is_some_and(|f| !f.is_empty()), "a frame was drawn");
    let pending = app.ask("terminal", &[s(&key), Value::Number(now()), Value::Bool(false), s("graphite")]);
    assert!(text(field(&pending, 13)).contains("Attaching"), "the request is pending: {pending:?}");
    until("attached", || {
        app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        app.r.core().terminal(&key).echo_channel.then_some(())
    });
    let after = app.ask("terminal", &[s(&key), Value::Number(now()), Value::Bool(false), s("graphite")]);
    assert_eq!(text(field(&after, 13)), "", "nothing pending once attached");

    // Typing reaches the core's shell, and what it prints is on the canvas.
    app.type_text(&key, "echo core-$((6*7))");
    app.ask("terminalKey", &[s(&key), s("Enter"), s("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)]);
    until("the shell's output", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "core-42").then_some(())
    });

    // The switcher's card shows that screen too (BUG-08: it was empty for a
    // paired host's terminal).
    let sw = app.ask("switcher", &[s(&host), Value::Number(now()), Value::Bool(false), s("graphite"), Value::list(vec![])]);
    let card_text: Vec<String> = list(field(&sw, 3))
        .into_iter()
        .filter(|c| text(field(c, 0)) == key)
        .flat_map(|c| list(field(&c, 8)))
        .map(|line| list(field(&line, 1)).iter().map(|span| text(field(span, 1))).collect::<String>())
        .collect();
    assert!(card_text.iter().any(|l| l.trim_end() == "core-42"), "the card shows the screen: {card_text:?}");

    // The canvas's resize is the PTY's size, and the core agrees.
    app.ask("terminalMessage", &[s(&key), s("size 60 20 8 16")]);
    app.type_text(&key, "stty size\n");
    until("the resized shell", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "20 60").then_some(())
    });

    // A word typed in two edits, the view writing back the sentinel each
    // answer asks for (the other one each time): one line, nothing erased.
    let before = app.field.clone();
    app.type_text(&key, "echo par");
    assert_ne!(app.field, before, "the answer asks for the other sentinel");
    app.type_text(&key, "tial\n");
    until("a word typed in two edits", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "partial").then_some(())
    });

    // A fast keyboard: the view's resets never land between the keys, so the
    // field holds the whole word each time (BUG-02). The shell gets it once.
    let base = app.field.clone();
    let mut word = String::new();
    for ch in "echo $((40+2))fast".chars() {
        word.push(ch);
        app.ask("terminalField", &[s(&key), s(&format!("{base}{word}")), Value::Bool(false)]);
    }
    app.ask("terminalKey", &[s(&key), s("Enter"), s("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)]);
    until("each key once", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "42fast").then_some(())
    });

    // A full-screen program and colours come through as the VT engine draws them.
    app.type_text(&key, "printf '\\033[31mred\\033[0m\\n'\n");
    until("coloured output", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "red").then_some(())
    });

    // Disconnect and connect again: a new connection, and the open terminal
    // attaches on it (its old link wrote to a connection that was hung up).
    app.ask("disconnectHost", &[s(&host), Value::Bool(false)]);
    until("offline", || (App::host_state(&app.home(now())) != "online").then_some(()));
    app.ask("connectHost", &[s(&host), Value::Bool(false)]);
    until("online again", || (App::host_state(&app.home(now())) == "online").then_some(()));
    until("attached again", || {
        app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        app.r.core().terminal(&key).echo_channel.then_some(())
    });
    app.type_text(&key, "echo again-$((3*3))\n");
    until("typing after the reconnect", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "again-9").then_some(())
    });

    // Close it: the list no longer has it.
    let closed = app.ask("closeSession", &[s(&key), Value::Bool(false)]);
    assert_eq!(field(&closed, 0), &Value::Bool(true), "{closed:?}");
    until("gone from the list", || App::first_row(&app.home(now())).is_none().then_some(()));
    regina_data::detach_terminal(&key);
}

#[test]
fn a_manual_host_needs_its_pin_and_a_wrong_token_is_reported() {
    let core = Core::start();
    let status = core.run(&["server", "status"]);
    let pin = status["quic_cert_sha256"].as_str().unwrap().to_string();
    let mut app = App::first_launch();
    // Asked before anything: the form's check.
    let without = app.ask(
        "checkManual",
        &[s("127.0.0.1"), s(&core.quic.to_string()), s(""), s(TOKEN), s("desk")],
    );
    assert_eq!(field(&without, 0), &Value::Bool(false), "no pin, no pairing: {without:?}");
    assert!(!text(field(&without, 3)).is_empty(), "the form says the fingerprint is needed");
    // Without the pin the pairing is refused and no host is kept.
    let refused = app.ask(
        "pairManual",
        &[s("127.0.0.1"), s(&core.quic.to_string()), s(""), s(TOKEN), s("desk"), Value::Bool(false), Value::Bool(false)],
    );
    assert_eq!(field(&refused, 0), &Value::Bool(false), "{refused:?}");
    assert!(App::first_row(&app.home(now())).is_none());

    // The right pin, the wrong token: the host fails and says why.
    let added = app.ask(
        "pairManual",
        &[s("127.0.0.1"), s(&core.quic.to_string()), s(&pin), s("not-the-core's-token"), s("desk"), Value::Bool(false), Value::Bool(false)],
    );
    assert_eq!(field(&added, 0), &Value::Bool(true), "{added:?}");
    let home = until("refused", || {
        let h = app.home(now());
        (App::host_state(&h) == "failed").then_some(h)
    });
    let banner = text(field(&home, 3));
    assert!(banner.to_lowercase().contains("token") || banner.to_lowercase().contains("refused"), "the banner says why: {banner}");

    // The terminal screen never loads for ever: while the host is away it
    // carries the reason (and the host id, for its Retry) instead of a pending
    // "Attaching…".
    let host = App::host_id(&home);
    let term = app.ask("terminal", &[s(&format!("{host}~gone")), Value::Number(now()), Value::Bool(false), s("graphite")]);
    assert_eq!(text(field(&term, 5)), host, "the view names its host");
    assert_eq!(field(&term, 1), &Value::Bool(false), "not in the list: {term:?}");
    let offline = text(field(&term, 11));
    assert!(!offline.is_empty() && offline.contains("Can’t reach"), "the screen says why: {offline:?}");
    assert_eq!(text(field(&term, 13)), "", "no endless Attaching…");
    // Retry dials the host again (the mutation answers at once).
    let retried = app.ask("connectHost", &[s(&host), Value::Bool(false)]);
    assert_eq!(field(&retried, 0), &Value::Bool(true), "{retried:?}");
}

#[test]
fn the_old_secret_is_folded_into_the_one_store() {
    // A build before the integration kept the transport's own `regina.hosts`:
    // a host there is taken over, and the old secret goes.
    let host = regina_client::Host {
        name: "Moved".into(),
        address: "127.0.0.1:4443".into(),
        tcp_address: Some("127.0.0.1:4444".into()),
        cert_pin: "ab".repeat(32),
        token: "a-token-from-the-old-build".into(),
        core_id: Some("c0ffee".into()),
        ..regina_client::Host::default()
    };
    let legacy = serde_json::to_vec(&vec![host]).unwrap();
    let mut app = App::new(vec![("regina.hosts".to_string(), legacy)]);
    let home = app.home(now());
    let rows = app.ask("hosts", &[Value::Number(now()), Value::Bool(false)]);
    let hosts = list(&rows);
    assert_eq!(hosts.len(), 1, "{rows:?}");
    assert_eq!(text(field(&hosts[0], 1)), "Moved");
    assert_eq!(text(field(&hosts[0], 2)), "127.0.0.1:4443");
    let secrets = app.store.get("regina-hosts").expect("the one store holds it").to_string();
    assert!(secrets.contains("a-token-from-the-old-build"), "{secrets}");
    assert!(app.store.get("regina.hosts").is_none(), "the old secret is gone");
    // The one store's list is what `home` shows.
    assert_eq!(App::host_id(&home), text(field(&hosts[0], 0)));
}

#[test]
fn an_old_secret_with_nothing_left_to_move_still_goes() {
    // Every host in the old store is unusable here (no pin: the client never
    // dials one) or already paired: nothing is added, and its tokens must not
    // stay behind in the old secret anyway.
    let host = regina_client::Host {
        name: "No pin".into(),
        address: "127.0.0.1:4443".into(),
        tcp_address: None,
        cert_pin: String::new(),
        token: "a-token-whose-host-has-no-pin".into(),
        core_id: None,
        ..regina_client::Host::default()
    };
    let legacy = serde_json::to_vec(&vec![host]).unwrap();
    let mut app = App::new(vec![("regina.hosts".to_string(), legacy)]);
    app.home(now());
    assert!(app.store.get("regina.hosts").is_none(), "the old secret is gone");
    let secrets = app.store.get("regina-hosts").unwrap_or_default().to_string();
    assert!(!secrets.contains("a-token-whose-host-has-no-pin"), "{secrets}");
    let rows = app.ask("hosts", &[Value::Number(now()), Value::Bool(false)]);
    assert!(list(&rows).is_empty(), "a host without its pin is not kept: {rows:?}");
}

#[test]
fn an_unreadable_old_secret_is_left_alone() {
    let mut app = App::new(vec![("regina.hosts".to_string(), b"not json".to_vec())]);
    app.home(now());
    assert_eq!(app.store.get("regina.hosts"), Some("not json"));
}
