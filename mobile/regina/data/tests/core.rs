//! The app's data source against a real regina-core: the screens' own sources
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
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/target/debug/regina-core")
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
        for d in ["state", "config/regina-core", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        for d in ["", "state", "config", "config/regina-core", "run"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (quic, tcp) = (port(), port());
        let cfg = root.join("config/regina-core/config.toml");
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
            .env("REGINA_SESSION", "data")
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
            .env("REGINA_SESSION", "data")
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
        // And not this person's settings.json: the defaults (copy on select on).
        std::env::set_var("REGINA_SETTINGS_FILE", "off");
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
                            assert_eq!(items.len(), TERM_FRAME.len(), "the TermFrame shape changed: update TERM_FRAME");
                            if let Some(r) = items.get(term_index("reset")).and_then(Value::as_str).filter(|r| !r.is_empty()) {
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

    /// Text typed into the terminal's input field, on top of what the view holds. A line break at its end is
    /// the person's Enter, a key of its own: text and a line break in one edit is a paste
    /// (`regina_terminal::field::is_paste`), which a shell with bracketed paste holds without running it.
    fn type_text(&mut self, key: &str, text: &str) -> Value {
        let (line, enter) = match text.strip_suffix('\n') {
            Some(line) => (line, true),
            None => (text, false),
        };
        let value = format!("{}{line}", self.field);
        let typed = self.ask("terminalField", &[s(key), s(&value), Value::Bool(false)]);
        if !enter {
            return typed;
        }
        self.ask("terminalKey", &[s(key), s("Enter"), s("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)])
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

/// The tests here take turns: the app keeps one registry of terminal sessions per process, keyed by host
/// and terminal (`h1~t1`), and every test's first host is `h1`, so two at once would share sessions.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

#[test]
fn pair_connect_create_a_terminal_type_and_see_the_output() {
    let _one = one_at_a_time();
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
    // The attach is asked for here, so it shows as pending unless the core already answered (a fast attach
    // lands before this look, which is not a failure: the next step waits for it either way).
    let shown = text(field(&pending, 13));
    assert!(shown.contains("Attaching") || shown.is_empty(), "the request is pending or done: {pending:?}");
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
    let _one = one_at_a_time();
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

type PanePlaces = Vec<(String, String, String, String)>;

/// The keys of the panes the layout source answers for `key`'s tab, in tree order, and the places:
/// (left, top, width, height) as CSS percents.
fn pane_layout(app: &mut App, key: &str) -> (Vec<String>, PanePlaces, usize) {
    let l = app.ask("paneLayout", &[s(key), Value::Number(now()), Value::Bool(false)]);
    let keys = list(field(&l, 8)).iter().map(text).collect();
    let places = list(field(&l, 5))
        .iter()
        .map(|p| (text(field(p, 2)), text(field(p, 3)), text(field(p, 4)), text(field(p, 5))))
        .collect();
    (keys, places, list(field(&l, 6)).len())
}

/// A pane's screen rows, from the one answer that carries every pane's frame.
fn pane_rows(app: &mut App, keys: &[String], key: &str) -> Vec<String> {
    let all = app.ask("paneFrames", &[Value::list(keys.iter().map(|k| s(k)).collect()), Value::Number(now()), s("graphite")]);
    let mine = list(&all).into_iter().find(|f| text(field(f, 0)) == key).expect("a frame for the pane");
    frame_rows(&Value::Record(vec![field(&mine, 1).clone()].into()))
}

#[test]
fn a_tab_split_twice_takes_typing_in_each_pane_and_comes_back_after_a_restart() {
    let _one = one_at_a_time();
    let core = Core::start();
    let mut app = App::first_launch();
    let uri = core.run(&["pair", "--host", "127.0.0.1"])["uri"].as_str().unwrap().to_string();
    let paired = app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
    let host = text(field(&paired, 3));
    until("connected", || (App::host_state(&app.home(now())) == "online").then_some(()));

    // The host's layout document is read a moment after it connects: a space made before is a plain shell.
    let loaded = Instant::now() + Duration::from_secs(2);
    while Instant::now() < loaded {
        app.home(now());
        std::thread::sleep(Duration::from_millis(100));
    }
    // A space with its first tab and terminal, in the host's layout document.
    until("a space", || {
        let v = app.ask("workspaceDo", &[s("space.new"), s(&host), s(""), s(""), s("work"), Value::Bool(false)]);
        (field(&v, 0) == &Value::Bool(true)).then_some(())
    });
    let (first, _) = until("its terminal", || App::first_row(&app.home(now())));
    until("the document", || (pane_layout(&mut app, &first).0.len() == 1).then_some(()));

    // Split right, then the new pane down: three panes, two borders.
    let r = app.ask("paneDo", &[s("split"), s(&first), s("right"), Value::Bool(false)]);
    assert_eq!(field(&r, 0), &Value::Bool(true), "{r:?}");
    let keys = until("two panes", || {
        app.home(now());
        let (k, _, _) = pane_layout(&mut app, &first);
        (k.len() == 2).then_some(k)
    });
    let second = keys[1].clone();
    let r = app.ask("paneDo", &[s("split"), s(&second), s("down"), Value::Bool(false)]);
    assert_eq!(field(&r, 0), &Value::Bool(true), "{r:?}");
    let (keys, places, borders) = until("three panes", || {
        app.home(now());
        let l = pane_layout(&mut app, &first);
        (l.0.len() == 3).then_some(l)
    });
    assert_eq!(borders, 2);
    assert_eq!((places[0].2.as_str(), places[1].2.as_str(), places[2].2.as_str()), ("50.00%", "50.00%", "50.00%"));
    assert_eq!((places[1].1.as_str(), places[2].1.as_str(), places[2].3.as_str()), ("0.00%", "50.00%", "50.00%"));

    // Each pane is its own terminal: it reports its own size, attaches, and takes its own typing.
    for (i, k) in keys.iter().enumerate() {
        app.ask("terminalMessage", &[s(k), s(&format!("size {} 20 8 16", 40 + i))]);
        until("attached", || {
            app.ask("paneFrames", &[Value::list(keys.iter().map(|k| s(k)).collect()), Value::Number(now()), s("graphite")]);
            app.r.core().terminal(k).echo_channel.then_some(())
        });
        app.type_text(k, &format!("echo pane-{i}-$((6*7))"));
        app.ask("terminalKey", &[s(k), s("Enter"), s("Enter"), Value::Bool(false), Value::Bool(false), Value::Bool(false), Value::Bool(false)]);
    }
    for (i, k) in keys.iter().enumerate() {
        until("each pane's own output", || {
            let rows = pane_rows(&mut app, &keys, k);
            rows.iter().any(|l| l.trim_end() == format!("pane-{i}-42")).then_some(())
        });
        // and none of the others'
        let rows = pane_rows(&mut app, &keys, k);
        assert!(!rows.iter().any(|l| l.contains(&format!("pane-{}-42", (i + 1) % 3)) && !l.contains("echo")), "{rows:?}");
        // Each canvas's size reached its own terminal. The core resizes the PTY and says so (the frame's
        // grid follows its RESIZE) a moment after the attach: asked before that, `stty` reads the old size.
        until("the core sized the pane", || {
            let f = app.ask("terminalFrame", &[s(k), Value::Number(now())]);
            let f = regina_terminal::regina_frame::Frame::decode(&text(field(&f, 0))).expect("a decodable frame");
            ((f.cols, f.rows) == (40 + i as u16, 20)).then_some(())
        });
        app.type_text(k, "stty size\n");
        until("its own size reached its terminal", || {
            let rows = pane_rows(&mut app, &keys, k);
            rows.iter().any(|l| l.trim_end() == format!("20 {}", 40 + i)).then_some(())
        });
    }
    // Several live canvases at once stay cheap: one answer carries every pane's frame, and the answer
    // for three panes costs about what one terminal's frame does, times three, never more.
    let all: Vec<Value> = keys.iter().map(|k| s(k)).collect();
    let time = |app: &mut App, f: &dyn Fn(&mut App)| {
        let t = Instant::now();
        for _ in 0..100 {
            f(app);
        }
        t.elapsed().as_secs_f64() * 1000.0 / 100.0
    };
    let one = time(&mut app, &|a| {
        a.ask("terminalFrame", &[s(&keys[0]), Value::Number(now())]);
    });
    let three = time(&mut app, &|a| {
        a.ask("paneFrames", &[Value::list(all.clone()), Value::Number(now()), s("graphite")]);
    });
    eprintln!("frame answer: one terminal {one:.3} ms, three panes {three:.3} ms");
    assert!(three < one * 6.0 + 2.0 && three < 16.0, "three panes {three:.3} ms against one {one:.3} ms");

    // The layout is the core's: the borders move there too.
    let id = {
        let l = app.ask("paneLayout", &[s(&first), Value::Number(now()), Value::Bool(false)]);
        let d = list(field(&l, 6)).remove(0);
        format!("{}:{}", text(field(&d, 1)), field(&d, 2).as_number().unwrap() as usize)
    };
    app.ask("paneDo", &[s("drag"), s(&first), s(&format!("{id}:0.1")), Value::Bool(false)]);
    let (_, moved, _) = until("the border moved", || {
        let l = pane_layout(&mut app, &first);
        (l.1[0].2 != "50.00%").then_some(l)
    });
    assert_eq!(moved[0].2, "60.00%");
    // Let the document reach the core before the app goes.
    let settled = Instant::now() + Duration::from_secs(3);
    while Instant::now() < settled {
        app.home(now());
        std::thread::sleep(Duration::from_millis(100));
    }

    // A restart: a new app (nothing in memory) pairs again with the same core. The terminals ran on, and the
    // arrangement is the document's.
    // (The canvases' sessions are this process's, so a restart forgets them by hand.)
    for k in &keys {
        regina_data::detach_terminal(k);
    }
    drop(app);
    let mut app = App::first_launch();
    let uri = core.run(&["pair", "--host", "127.0.0.1"])["uri"].as_str().unwrap().to_string();
    app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
    until("connected again", || (App::host_state(&app.home(now())) == "online").then_some(()));
    let (again, _) = until("its terminals", || App::first_row(&app.home(now())));
    let (keys2, places2, borders2) = until("the layout again", || {
        app.home(now());
        let l = pane_layout(&mut app, &again);
        (l.0.len() == 3).then_some(l)
    });
    assert_eq!(borders2, 2);
    assert_eq!(places2[0].2, "60.00%", "the dragged border is where it was left");
    assert_eq!((places2[1].1.as_str(), places2[2].1.as_str()), ("0.00%", "50.00%"));
    // The terminals kept their screens: each pane still shows what was typed in it.
    for (i, k) in keys2.iter().enumerate() {
        app.ask("terminalMessage", &[s(k), s("size 80 24 8 16")]);
        until("attached after the restart", || {
            app.ask("paneFrames", &[Value::list(keys2.iter().map(|k| s(k)).collect()), Value::Number(now()), s("graphite")]);
            app.r.core().terminal(k).echo_channel.then_some(())
        });
        until("the screen came back", || {
            let rows = pane_rows(&mut app, &keys2, k);
            rows.iter().any(|l| l.trim_end() == format!("pane-{i}-42")).then_some(())
        });
    }
}

/// The `TermFrame` record's fields, in terminal.contract's order (a field added there moves the ones after it).
const TERM_FRAME: &[&str] = &[
    "frame", "title", "selection", "ended", "ctrl", "alt", "shift", "shiftLock", "predicting", "preview", "generation", "open", "reset", "restock",
    "copy", "findOpen", "findText", "findCase", "findRegex", "findTotal", "findIndex", "findError", "notice", "ctxLink", "mouse", "browse",
];

/// Where a `TermFrame` field is in the record.
fn term_index(name: &str) -> usize {
    TERM_FRAME.iter().position(|f| *f == name).unwrap_or_else(|| panic!("no TermFrame field {name}"))
}

/// A terminal view's field by name (the `TermFrame` record).
fn term_field(v: &Value, name: &str) -> Value {
    field(v, term_index(name)).clone()
}

/// The columns of a frame row whose background is one of the find colours.
fn lit_columns(frame: &Value, row: usize) -> Vec<u16> {
    let f = regina_terminal::regina_frame::Frame::decode(&text(field(frame, 0))).expect("a decodable frame");
    let (m, c) = (regina_terminal::regina_frame::Rgb::new(0xf2, 0xcc, 0x60), regina_terminal::regina_frame::Rgb::new(0xff, 0x96, 0x32));
    (0..f.cols).filter(|col| f.cell(*col, row as u16).is_some_and(|cell| cell.bg == m || cell.bg == c)).collect()
}

#[test]
fn find_lights_what_a_real_shell_printed_and_a_selection_copies_by_itself() {
    let _one = one_at_a_time();
    let core = Core::start();
    let mut app = App::first_launch();
    let code = core.run(&["pair", "--host", "127.0.0.1"]);
    let uri = code["uri"].as_str().unwrap().to_string();
    let paired = app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
    let host = text(field(&paired, 3));
    until("connected", || (App::host_state(&app.home(now())) == "online").then_some(()));
    until("a new shell", || {
        let v = app.ask("newSession", &[s(&host), s(""), Value::Bool(false)]);
        (field(&v, 0) == &Value::Bool(true)).then_some(())
    });
    let (key, _) = until("a session", || App::first_row(&app.home(now())));
    app.ask("terminalMessage", &[s(&key), s("size 100 30 8 16")]);
    until("attached", || {
        app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        app.r.core().terminal(&key).echo_channel.then_some(())
    });

    // The shell prints three lines; two of them hold the word, so does the command that printed them.
    app.type_text(&key, "printf 'alpha needle\\nzeta-77\\nneedle again see https://example.com/x\\n'\n");
    until("the output", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end().starts_with("needle again")).then_some(())
    });

    // Find: the bar opens, the query is searched on the screen, every match is lit on its own cells.
    let opened = app.ask("terminalMessage", &[s(&key), s("find-open")]);
    assert_eq!(term_field(&opened, "findOpen"), Value::Bool(true));
    let found = app.ask("terminalMessage", &[s(&key), s("find 00 needle")]);
    // The command's own text holds the word twice, and so do the two lines it printed.
    assert_eq!(term_field(&found, "findTotal"), Value::Number(4.0));
    assert_eq!(term_field(&found, "findError"), s(""));
    let rows = frame_rows(&found);
    let mut lit_rows = 0;
    for (r, line) in rows.iter().enumerate() {
        let at: Vec<usize> = line.match_indices("needle").map(|(i, _)| i).collect();
        if !at.is_empty() {
            let want: Vec<u16> = at.iter().flat_map(|i| *i as u16..*i as u16 + 6).collect();
            assert_eq!(lit_columns(&found, r), want, "row {r}: {line:?}");
            lit_rows += 1;
        } else {
            assert!(lit_columns(&found, r).is_empty(), "row {r} is lit but has no match: {line:?}");
        }
    }
    assert_eq!(lit_rows, 3, "the command's row (two matches) and the two output rows");
    // Next and previous step through them and wrap.
    let index = |v: &Value| term_field(v, "findIndex").as_number().unwrap();
    let stepped = app.ask("terminalMessage", &[s(&key), s("find-next")]);
    let back = app.ask("terminalMessage", &[s(&key), s("find-prev")]);
    assert_ne!(index(&stepped), index(&back), "the bar moved");
    assert!((1.0..=4.0).contains(&index(&stepped)) && (1.0..=4.0).contains(&index(&back)));
    // The case and regex toggles, and a pattern that does not parse.
    let cased = app.ask("terminalMessage", &[s(&key), s("find 10 NEEDLE")]);
    assert_eq!(term_field(&cased, "findTotal"), Value::Number(0.0));
    let regex = app.ask("terminalMessage", &[s(&key), s("find 01 nee+dle|zeta-\\d+")]);
    assert_eq!(term_field(&regex, "findTotal"), Value::Number(6.0), "four needles and the two zetas");
    let bad = app.ask("terminalMessage", &[s(&key), s("find 01 (")]);
    assert_ne!(term_field(&bad, "findError"), s(""));
    // Closing the bar takes the highlights away, the query stays.
    let closed = app.ask("terminalMessage", &[s(&key), s("find-close")]);
    assert_eq!(term_field(&closed, "findOpen"), Value::Bool(false));
    assert_eq!(term_field(&closed, "findText"), s("("));
    assert!((0..30).all(|r| lit_columns(&closed, r).is_empty()));

    // A secondary click on the link notes it for the menu; plain text is none.
    let rows = frame_rows(&closed);
    let (r, line) = rows.iter().enumerate().find(|(_, l)| l.trim_end().starts_with("needle again")).unwrap();
    let at = line.find("https").unwrap() as u16 + 3;
    let ctx = app.ask("terminalMessage", &[s(&key), s(&format!("context {at} {r}"))]);
    assert_eq!(term_field(&ctx, "ctxLink"), s("https://example.com/x"));
    let plain = app.ask("terminalMessage", &[s(&key), s(&format!("context 1 {r}"))]);
    assert_eq!(term_field(&plain, "ctxLink"), s(""));

    // A double click on a word selects it, and (copy on select is on by default) the clipboard has it
    // before anything asks: pasting types it at the prompt.
    let (zr, _) = rows.iter().enumerate().find(|(_, l)| l.trim_end() == "zeta-77").unwrap();
    app.ask("terminalMessage", &[s(&key), s(&format!("select 2 {zr} word"))]);
    let done = app.ask("terminalMessage", &[s(&key), s("select-done")]);
    assert_eq!(term_field(&done, "selection"), s("zeta-77"));
    app.ask("terminalMessage", &[s(&key), s("clear-selection")]);
    app.ask("terminalMessage", &[s(&key), s("paste")]);
    until("the copied word typed at the prompt", || {
        let frame = app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
        (frame_rows(&frame).iter().filter(|l| l.trim_end().ends_with("zeta-77")).count() == 2).then_some(())
    });
    // Select all takes the screen and the scrollback.
    let all = app.ask("terminalMessage", &[s(&key), s("select-all")]);
    let selected = text(&term_field(&all, "selection"));
    assert!(selected.contains("alpha needle") && selected.contains("zeta-77"), "{selected:?}");
    regina_data::detach_terminal(&key);
}

/// Every session key in the home view.
fn row_keys(home: &Value) -> Vec<String> {
    list(field(home, 1))
        .into_iter()
        .flat_map(|host| list(field(&host, 7)))
        .flat_map(|section| list(field(&section, 6)))
        .map(|row| text(field(&row, 0)))
        .collect()
}

/// Opening a terminal is a view swap, as in 0.1.27: the desktop attaches a connected host's terminals
/// before anyone opens them, so the first frame asked for already shows the screen; and a terminal
/// whose canvas has not reported a size (a new canvas is a round trip away, and a kept one tells
/// none) attaches at once at the size a canvas last reported instead of waiting for it.
#[test]
fn terminals_open_at_once_warm_or_at_the_last_canvas_size() {
    let _one = one_at_a_time();
    let core = Core::start();
    let mut app = App::first_launch();
    let code = core.run(&["pair", "--host", "127.0.0.1"]);
    let paired = app.ask("pairPayload", &[s(code["uri"].as_str().unwrap()), Value::Bool(false), Value::Bool(false)]);
    let host = text(field(&paired, 3));
    // Cold first: nothing is warmed, so the open path itself is what is tested.
    std::env::set_var("REGINA_WARM", "0");
    until("connected", || (App::host_state(&app.home(now())) == "online").then_some(()));
    for n in 0..2 {
        until("a new shell", || {
            let v = app.ask("newSession", &[s(&host), s(""), Value::Bool(false)]);
            (field(&v, 0) == &Value::Bool(true)).then_some(())
        });
        until("listed", || (row_keys(&app.home(now())).len() == n + 1).then_some(()));
    }
    let keys = row_keys(&app.home(now()));
    let (first, second) = (keys[0].clone(), keys[1].clone());
    assert!(!app.r.core().terminal(&first).echo_channel && !app.r.core().terminal(&second).echo_channel, "nothing attached while cold");
    // The first terminal's canvas reports its size, and it attaches.
    app.ask("terminalMessage", &[s(&first), s("size 90 26 8 16")]);
    until("the first attached", || {
        app.ask("terminalFrame", &[s(&first), Value::Number(now())]);
        app.r.core().terminal(&first).echo_channel.then_some(())
    });
    // The second is opened in the same canvas: only its frame is asked, no size comes. It attaches all the same.
    until("the second attached without a size of its own", || {
        app.ask("terminalFrame", &[s(&second), Value::Number(now())]);
        app.r.core().terminal(&second).echo_channel.then_some(())
    });
    app.type_text(&second, "echo second-$((5*5))\n");
    until("the second takes typing", || {
        let frame = app.ask("terminalFrame", &[s(&second), Value::Number(now())]);
        frame_rows(&frame).iter().any(|l| l.trim_end() == "second-25").then_some(())
    });

    // Warm: a third terminal, never opened, is attached by the app's own requests (the home view's ticks).
    std::env::remove_var("REGINA_WARM");
    until("a new shell", || {
        let v = app.ask("newSession", &[s(&host), s(""), Value::Bool(false)]);
        (field(&v, 0) == &Value::Bool(true)).then_some(())
    });
    let third = until("listed", || row_keys(&app.home(now())).into_iter().find(|k| *k != first && *k != second));
    let third_screen = core.run(&["get", third.split('~').nth(1).unwrap(), "--json"]);
    until("the third attached before it is opened", || {
        app.home(now());
        app.r.core().terminal(&third).echo_channel.then_some(())
    });
    // Its output reaches it while nobody looks...
    core.run(&["send", third.split('~').nth(1).unwrap(), "echo warm-$((7*6))"]);
    std::thread::sleep(Duration::from_millis(300));
    until("the output gathered in the background", || {
        app.home(now());
        let rows = regina_data::terminal_rows(&third).unwrap_or_default();
        rows.iter().any(|l| l.trim_end() == "warm-42").then_some(())
    });
    // Nobody looks at it: the core hears it is not focused (focused streams drain first).
    let third_id = third.split('~').nth(1).unwrap().to_string();
    let focused = |core: &Core| -> Option<bool> {
        core.run(&["get", &third_id, "--json"])["viewers"].as_array()?.first()?["focused"].as_bool()
    };
    until("unfocused while warm", || {
        app.home(now());
        (focused(&core) == Some(false)).then_some(())
    });
    // ...so the very first frame asked for when it is opened shows it, at the size its program has.
    let opened = app.ask("terminalFrame", &[s(&third), Value::Number(now())]);
    assert!(frame_rows(&opened).iter().any(|l| l.trim_end() == "warm-42"), "{:?}", frame_rows(&opened));
    let f = regina_terminal::regina_frame::Frame::decode(&text(field(&opened, 0))).unwrap();
    assert_eq!((f.cols as u64, f.rows as u64), (third_screen["cols"].as_u64().unwrap(), third_screen["rows"].as_u64().unwrap()), "warmed at its own size");
    // Opened, it is focused again.
    until("focused once opened", || {
        app.ask("terminalFrame", &[s(&third), Value::Number(now())]);
        (focused(&core) == Some(true)).then_some(())
    });
    // A warm terminal that ends is let go.
    app.ask("closeSession", &[s(&third), Value::Bool(false)]);
    until("let go", || {
        app.home(now());
        regina_data::terminal_rows(&third).is_none().then_some(())
    });
    for k in [first, second] {
        regina_data::detach_terminal(&k);
    }
}

/// The hosts the home view lists, as (id, state kind).
fn host_states(home: &Value) -> Vec<(String, String)> {
    list(field(home, 1)).into_iter().map(|h| (text(field(&h, 0)), text(field(&h, 3)))).collect()
}

#[test]
fn a_host_removed_and_paired_again_in_the_same_run_connects() {
    let _one = one_at_a_time();
    let core = Core::start();
    let mut app = App::first_launch();
    let uri = core.run(&["pair", "--host", "127.0.0.1"])["uri"].as_str().expect("a pairing uri").to_string();

    for round in 0..3 {
        let paired = app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
        assert_eq!(field(&paired, 0), &Value::Bool(true), "round {round}: {paired:?}");
        let host = text(field(&paired, 3));
        until(&format!("round {round}: {host} online"), || {
            let h = app.home(now());
            host_states(&h).iter().any(|(id, state)| *id == host && state == "online").then_some(())
        });
        let removed = app.ask("removeHost", &[s(&host)]);
        assert_eq!(field(&removed, 0), &Value::Bool(true), "round {round}: {removed:?}");
        until(&format!("round {round}: {host} gone"), || {
            let h = app.home(now());
            host_states(&h).iter().all(|(id, _)| *id != host).then_some(())
        });
    }
}

#[test]
fn a_host_with_a_dead_first_address_removed_while_dialling_and_paired_again_connects() {
    let _one = one_at_a_time();
    let core = Core::start();
    let mut app = App::first_launch();
    // A pairing code whose first address goes nowhere (an interface the phone cannot reach).
    let uri = core.run(&["pair", "--host", "10.255.255.1", "--host", "127.0.0.1"])["uri"].as_str().expect("a pairing uri").to_string();
    for round in 0..3 {
        let paired = app.ask("pairPayload", &[s(&uri), Value::Bool(false), Value::Bool(false)]);
        assert_eq!(field(&paired, 0), &Value::Bool(true), "round {round}: {paired:?}");
        let host = text(field(&paired, 3));
        if round == 1 {
            // Removed while its first attempt is still dialling.
            app.home(now());
            app.ask("removeHost", &[s(&host)]);
            continue;
        }
        until(&format!("round {round}: {host} online"), || {
            let h = app.home(now());
            host_states(&h).iter().any(|(id, state)| *id == host && state == "online").then_some(())
        });
        app.ask("removeHost", &[s(&host)]);
    }
}
