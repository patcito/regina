//! The data crate's network module against a real herdr-core: the sources the
//! view asks (net.contract), answered from real connections. The Exact runtime
//! is left out: the test asks the sources itself, with a scratch store.

use exact_runner::{Native, Store, Value};
use regina_data::net::{HOSTS_SECRET, Net};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TOKEN: &str = "shared-test-token-0123456789abcdef";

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

struct Core {
    root: PathBuf,
    quic: u16,
    tcp: u16,
}

impl Core {
    fn start() -> Core {
        let root = std::env::temp_dir().join(format!("rgd-{}", std::process::id()));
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
        std::fs::write(&cfg, format!("quic_listen = \"127.0.0.1:{quic}\"\ntcp_listen = \"127.0.0.1:{tcp}\"\nquic_auth_token = \"{TOKEN}\"\n")).unwrap();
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

fn ask(net: &mut Net, store: &mut Store, source: &str, args: &[Value]) -> Value {
    match net.answer(store, source, args).unwrap() {
        exact_runner::Answer::Now(v) => v,
        other => panic!("{source} answered later: {other:?}"),
    }
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Every line of a `Screen` record as plain text.
fn screen_text(screen: &Value) -> String {
    list(field(screen, 6))
        .iter()
        .map(|line| list(field(line, 1)).iter().map(|span| text(field(span, 1))).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_view_sources_answer_from_a_real_core() {
    let core = Core::start();
    let pin = core.run(&["server", "status"])["quic_cert_sha256"].as_str().unwrap().to_string();
    let mut store = Store::new(&Net::grants(), Vec::new());
    let mut net = Net::new(Native::default());

    // A host set up by hand.
    let added = ask(&mut net, &mut store, "reginaAddHost", &[s("desk"), s(&format!("127.0.0.1:{}", core.quic)), s(&format!("127.0.0.1:{}", core.tcp)), s(&pin), s(TOKEN)]);
    assert_eq!(field(&added, 0), &Value::Bool(true), "{added:?}");
    let host_id = text(field(&added, 2));
    let host = until("connected", || {
        let state = ask(&mut net, &mut store, "reginaNet", &[]);
        let hosts = list(field(&state, 0));
        hosts.into_iter().find(|h| text(field(h, 3)) == "connected")
    });
    assert_eq!(text(field(&host, 4)), "quic");
    assert_eq!(field(&host, 7), &Value::Bool(true), "the core speaks regina_echo");
    // The host is kept in the secret store, token included.
    let kept = store.get(HOSTS_SECRET).expect("the host was saved").to_string();
    assert!(kept.contains(TOKEN) && kept.contains(&pin));

    // A new shell, then it shows in the lists.
    let created = ask(&mut net, &mut store, "reginaCreate", &[s(&host_id), s("none")]);
    assert_eq!(field(&created, 0), &Value::Bool(true), "{created:?}");
    let session = until("a session", || {
        let state = ask(&mut net, &mut store, "reginaNet", &[]);
        let host = list(field(&state, 0)).into_iter().find(|h| text(field(h, 0)) == host_id)?;
        list(field(&host, 9)).into_iter().flat_map(|w| list(field(&w, 3))).next()
    });
    let id = text(field(&session, 0));
    assert!(id.starts_with(&format!("{host_id}~")));

    // The live screen: attach on first ask, type, see the output drawn by libghostty-vt.
    until("attached", || {
        let screen = ask(&mut net, &mut store, "reginaScreen", &[s(&id), Value::Number(80.0), Value::Number(24.0)]);
        (text(field(&screen, 0)) == "libghostty-vt").then_some(())
    });
    let typed = ask(&mut net, &mut store, "reginaInput", &[s(&id), s("echo net-$((6*7))\r")]);
    assert_eq!(field(&typed, 0), &Value::Bool(true));
    assert_eq!(field(&typed, 1), &Value::Number(1.0), "the first input sequence number");
    until("output on the screen", || {
        let screen = ask(&mut net, &mut store, "reginaScreen", &[s(&id), Value::Number(80.0), Value::Number(24.0)]);
        screen_text(&screen).lines().any(|l| l.trim_end() == "net-42").then_some(())
    });
    let keys = ask(&mut net, &mut store, "reginaKeys", &[s(&id), Value::list(vec![Value::Number(3.0)])]);
    assert_eq!(field(&keys, 0), &Value::Bool(true), "ctrl+c as bytes");
    let resized = ask(&mut net, &mut store, "reginaResize", &[s(&id), Value::Number(100.0), Value::Number(30.0)]);
    assert_eq!(field(&resized, 0), &Value::Bool(true));

    // Pairing from a code, as the camera would read it.
    let code = core.run(&["pair", "--host", "127.0.0.1"]);
    let paired = ask(&mut net, &mut store, "reginaPair", &[s(code["uri"].as_str().unwrap())]);
    assert_eq!(field(&paired, 0), &Value::Bool(true), "{paired:?}");
    until("the paired host connects", || {
        let state = ask(&mut net, &mut store, "reginaNet", &[]);
        let hosts = list(field(&state, 0));
        (hosts.len() == 2 && hosts.iter().all(|h| text(field(h, 3)) == "connected")).then_some(())
    });
    let bad = ask(&mut net, &mut store, "reginaPair", &[s("regina://pair?v=1&q=x")]);
    assert_eq!(field(&bad, 0), &Value::Bool(false));

    // Close the session, forget the hand-made host.
    let closed = ask(&mut net, &mut store, "reginaClose", &[s(&id)]);
    assert_eq!(field(&closed, 0), &Value::Bool(true));
    until("ended", || {
        let screen = ask(&mut net, &mut store, "reginaScreen", &[s(&id), Value::Number(100.0), Value::Number(30.0)]);
        text(field(&screen, 0)).starts_with("ended").then_some(())
    });
    let forgot = ask(&mut net, &mut store, "reginaForget", &[s(&host_id)]);
    assert_eq!(field(&forgot, 0), &Value::Bool(true));
    let kept: serde_json::Value = serde_json::from_str(store.get(HOSTS_SECRET).unwrap()).unwrap();
    let kept = kept.as_array().unwrap();
    assert_eq!(kept.len(), 1, "only the paired host is kept: {kept:?}");
    // The paired one (it knows its core id); the hand-made "desk" (no id) is gone.
    assert!(kept[0]["core_id"].is_string() && kept[0]["name"] != "desk", "{kept:?}");
    // A fresh Net reads the kept host back and connects to it.
    let mut again = Net::new(Native::default());
    until("the kept host reconnects", || {
        let state = ask(&mut again, &mut store, "reginaNet", &[]);
        let hosts = list(field(&state, 0));
        (hosts.len() == 1 && text(field(&hosts[0], 3)) == "connected").then_some(())
    });
}
