//! A real regina-core for the integration tests: built from server/ (or named by
//! REGINA_CORE_BIN), started with scratch XDG directories, a QUIC and a
//! TLS-over-TCP listener on loopback, stopped when dropped.

#![allow(dead_code)]

use regina_client::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const TOKEN: &str = "shared-test-token-0123456789abcdef";

pub fn core_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("REGINA_CORE_BIN") {
        return PathBuf::from(bin);
    }
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/target/debug/regina-core");
    assert!(
        bin.exists(),
        "no regina-core at {}: build it (cargo build --manifest-path server/Cargo.toml -p regina) or set REGINA_CORE_BIN",
        bin.display()
    );
    bin
}

pub fn free_port() -> u16 {
    // A port free for both UDP and TCP right now.
    loop {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = udp.local_addr().unwrap().port();
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

static NEXT: AtomicU32 = AtomicU32::new(0);

pub struct Core {
    pub bin: PathBuf,
    pub root: PathBuf,
    pub session: String,
    pub quic: u16,
    pub tcp: u16,
}

impl Core {
    pub fn start() -> Core {
        Core::start_with("")
    }

    pub fn start_with(extra: &str) -> Core {
        Core::start_bin(core_bin(), extra)
    }

    /// Another build of the core (an older release).
    pub fn start_bin(bin: PathBuf, extra: &str) -> Core {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("rgc-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["state", "config/regina-core", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for d in ["", "state", "config", "config/regina-core", "run"] {
                std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let (quic, tcp) = (free_port(), free_port());
        let config = format!(
            "quic_listen = \"127.0.0.1:{quic}\"\ntcp_listen = \"127.0.0.1:{tcp}\"\nquic_auth_token = \"{TOKEN}\"\n{extra}"
        );
        let path = root.join("config/regina-core/config.toml");
        std::fs::write(&path, config).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let core = Core { bin, root, session: format!("t{n}"), quic, tcp };
        core.ok(&["server", "start"]);
        core.wait_listening();
        core
    }

    pub fn cmd(&self, args: &[&str]) -> Output {
        Command::new(&self.bin)
            .args(args)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("REGINA_SESSION", &self.session)
            .env_remove("REGINA_SOCKET")
            .output()
            .unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    pub fn wait_listening(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let st = self.ok(&["server", "status"]);
            let tcp = std::net::TcpStream::connect(("127.0.0.1", self.tcp)).is_ok();
            if st["quic_cert_sha256"].is_string() && tcp {
                return;
            }
            assert!(Instant::now() < deadline, "the core's listeners never came up: {st}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn pin(&self) -> String {
        self.ok(&["server", "status"])["quic_cert_sha256"].as_str().unwrap().to_string()
    }

    pub fn core_id(&self) -> String {
        self.ok(&["server", "status"])["core"]["id"].as_str().unwrap().to_string()
    }

    /// The shared token, both transports.
    pub fn host(&self) -> Host {
        Host {
            name: "test".into(),
            address: format!("127.0.0.1:{}", self.quic),
            tcp_address: Some(format!("127.0.0.1:{}", self.tcp)),
            cert_pin: self.pin(),
            token: TOKEN.into(),
            core_id: None,
            ..Host::default()
        }
    }

    /// The pairing code, as `pair` prints it.
    pub fn pairing(&self) -> Pairing {
        let r = self.ok(&["pair", "--host", "127.0.0.1", "--json"]);
        assert!(r["warning"].as_str().is_some_and(|w| w.contains("password")), "{r}");
        pairing::parse(r["uri"].as_str().unwrap()).unwrap()
    }

    /// Every file under the core's state and config directories, with its size.
    pub fn state_files(&self) -> Vec<(PathBuf, u64)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = e.path();
                match e.metadata() {
                    Ok(m) if m.is_dir() => walk(&path, out),
                    // The registry and logs change on their own; pairing must add nothing.
                    Ok(m) => out.push((path, m.len())),
                    Err(_) => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root.join("state"), &mut out);
        walk(&self.root.join("config"), &mut out);
        let mut names: Vec<(PathBuf, u64)> = out.into_iter().map(|(p, _)| (p, 0)).collect();
        names.sort();
        names
    }

    pub fn restart(&self) {
        self.ok(&["server", "restart"]);
        self.wait_listening();
    }

    pub fn stop(&self) {
        let _ = self.cmd(&["server", "stop"]);
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn quick() -> Options {
    Options {
        connect_timeout: Duration::from_millis(1500),
        backoff_initial: Duration::from_millis(100),
        backoff_max: Duration::from_millis(800),
        ..Options::default()
    }
}

pub fn wait_for(
    client: &Client,
    what: &str,
    timeout: Duration,
    pred: impl Fn(&ConnectionState) -> bool,
) -> ConnectionState {
    let deadline = Instant::now() + timeout;
    loop {
        let st = client.state();
        if pred(&st) {
            return st;
        }
        assert!(Instant::now() < deadline, "{what}: still {st:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn connected(client: &Client) -> Features {
    match wait_for(client, "connect", Duration::from_secs(20), |s| matches!(s, ConnectionState::Connected { .. })) {
        ConnectionState::Connected { features, .. } => features,
        _ => unreachable!(),
    }
}

pub fn transport(client: &Client) -> Transport {
    match client.state() {
        ConnectionState::Connected { transport, .. } => transport,
        other => panic!("not connected: {other:?}"),
    }
}

pub fn until<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// What an attachment printed, until `needle` shows (or the time runs out).
pub struct Screen {
    pub text: String,
    pub events: Vec<TermEvent>,
}

impl Screen {
    pub fn new() -> Screen {
        Screen { text: String::new(), events: Vec::new() }
    }

    pub fn pump(&mut self, att: &dyn Attachment, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Some(e) =
            att.recv_timeout(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
        {
            if let TermEvent::Output(b) = &e {
                self.text.push_str(&String::from_utf8_lossy(b));
            }
            self.events.push(e);
            if Instant::now() >= deadline {
                break;
            }
        }
    }

    pub fn until(&mut self, att: &dyn Attachment, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !self.text.contains(needle) {
            assert!(Instant::now() < deadline, "never saw {needle:?}; got:\n{}", self.text);
            self.pump(att, Duration::from_millis(100));
        }
    }

    pub fn saw(&self, pred: impl Fn(&TermEvent) -> bool) -> bool {
        self.events.iter().any(pred)
    }
}

pub fn shell(client: &Client) -> String {
    client
        .create_terminal(NewTerminal {
            argv: vec!["bash".into(), "--norc".into(), "--noprofile".into()],
            cwd: Some("/".into()),
            cols: 80,
            rows: 24,
            space: None,
            tab: None,
            on: None,
        })
        .unwrap()
}

pub fn attach_opts() -> AttachOptions {
    AttachOptions { cols: 80, rows: 24, history: 100, observe: false }
}

/// Types `text` one key at a time, as a person would.
pub fn type_keys(att: &dyn Attachment, text: &str) -> Vec<u64> {
    text.chars()
        .map(|c| {
            let mut b = [0u8; 4];
            att.send_input(c.encode_utf8(&mut b).as_bytes()).unwrap()
        })
        .collect()
}

/// Runs a future on a runtime of its own, on its own thread.
pub fn spawn_rt<F>(f: F) -> std::thread::JoinHandle<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f);
    })
}
