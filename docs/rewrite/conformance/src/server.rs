//! Runs the server under test in a scratch world: its own HOME, XDG state,
//! config and runtime dirs, its own session. Nothing here touches the real
//! user's core. Every process it may have to end is one it started (the pid
//! the server reports for itself and its holders).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The binary under test: `REGINA_BIN` (run.sh sets it from its argument).
pub fn bin() -> PathBuf {
    PathBuf::from(std::env::var_os("REGINA_BIN").expect("set REGINA_BIN to the server binary under test (see run.sh)"))
}

/// The version the binary must report (`REGINA_EXPECT_VERSION`, default the legacy one).
pub fn expected_version() -> String {
    std::env::var("REGINA_EXPECT_VERSION").unwrap_or_else(|_| "0.1.39".into())
}

static SEQ: AtomicU32 = AtomicU32::new(0);

pub struct Server {
    pub root: PathBuf,
    pub session: String,
    pids: std::sync::Mutex<Vec<i32>>,
    /// Extra environment for the server and CLI (on top of the isolated base).
    pub extra_env: Vec<(String, String)>,
    keep_root: bool,
    /// False for a second session handle sharing this world (it never cleans up the world).
    primary: bool,
}

impl Server {
    /// A scratch world (short path: Unix socket paths are limited to ~107 bytes).
    #[allow(
        clippy::new_without_default,
        reason = "new() creates directories and links on disk and Drop deletes them; a Default doing that would surprise"
    )]
    pub fn new() -> Server {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let root = PathBuf::from(format!("/tmp/rgc-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["home", "state", "config", "run", "work", "bin", "home/.local/bin"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // The binary under test, under every name, first on PATH: a core that
        // dials `regina-core connect` (machines over a `--via` line) reaches it,
        // never another installed copy.
        let target = std::fs::canonicalize(bin()).unwrap_or_else(|_| bin());
        for name in ["regina-core", "rgn"] {
            let _ = std::os::unix::fs::symlink(&target, root.join("bin").join(name));
        }
        let _ = std::os::unix::fs::symlink(&target, root.join("home/.local/bin/regina-core"));
        set_mode(&root.join("run"), 0o700);
        set_mode(&root, 0o700);
        Server {
            root,
            session: "c".into(),
            pids: Default::default(),
            extra_env: Vec::new(),
            keep_root: std::env::var_os("REGINA_KEEP").is_some(),
            primary: true,
        }
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config/regina-core")
    }
    pub fn config_path(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }
    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state/regina-core").join(&self.session)
    }
    pub fn socket(&self) -> PathBuf {
        self.root.join("run/regina-core").join(format!("{}.sock", self.session))
    }
    pub fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    /// Writes config.toml (mode 0600, as an owner would).
    pub fn write_config(&self, toml: &str) {
        std::fs::create_dir_all(self.config_dir()).unwrap();
        std::fs::write(self.config_path(), toml).unwrap();
        set_mode(&self.config_path(), 0o600);
    }

    pub fn env(&self) -> Vec<(String, String)> {
        let r = |p: &str| self.root.join(p).to_string_lossy().into_owned();
        let mut env = vec![
            ("PATH".into(), format!("{}:/usr/bin:/bin", r("bin"))),
            ("HOME".into(), r("home")),
            ("XDG_STATE_HOME".into(), r("state")),
            ("XDG_CONFIG_HOME".into(), r("config")),
            ("XDG_RUNTIME_DIR".into(), r("run")),
            ("REGINA_SESSION".into(), self.session.clone()),
            ("SHELL".into(), "/bin/sh".into()),
            ("LANG".into(), "C.UTF-8".into()),
        ];
        env.extend(self.extra_env.iter().cloned());
        env
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(bin());
        c.env_clear().envs(self.env()).args(args).current_dir(self.work());
        c
    }

    /// Runs the CLI with stdin closed, output captured (so not a terminal: JSON by default).
    pub fn cli(&self, args: &[&str]) -> Output {
        self.cli_in(args, b"")
    }

    pub fn cli_in(&self, args: &[&str], stdin: &[u8]) -> Output {
        use std::io::Write;
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("cannot run {}: {e}", bin().display()));
        let mut input = child.stdin.take().unwrap();
        let stdin = stdin.to_vec();
        std::thread::spawn(move || {
            let _ = input.write_all(&stdin);
        });
        let pid = child.id() as i32;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(out) => out.unwrap(),
            Err(_) => {
                unsafe { libc::kill(pid, libc::SIGKILL) };
                panic!("rgn {args:?} did not finish in 60 s");
            }
        }
    }

    /// Runs the CLI on a pseudo-terminal (its stdin, stdout and stderr), as a
    /// person at a terminal would: once the output shows `prompt`, types
    /// `answer`. Returns the exit code and everything it printed.
    pub fn cli_tty(&self, args: &[&str], prompt: &str, answer: &str) -> (Option<i32>, String) {
        use std::io::{Read, Write};
        use std::os::fd::{FromRawFd, OwnedFd};
        let (master, slave) = unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(m >= 0, "posix_openpt");
            assert_eq!(libc::grantpt(m), 0);
            assert_eq!(libc::unlockpt(m), 0);
            let name = std::ffi::CStr::from_ptr(libc::ptsname(m)).to_owned();
            let s = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
            assert!(s >= 0, "open the pty slave");
            (std::fs::File::from_raw_fd(m), OwnedFd::from_raw_fd(s))
        };
        let mut child = self
            .command(args)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .unwrap_or_else(|e| panic!("cannot run {}: {e}", bin().display()));
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut reader = master.try_clone().unwrap();
        let sink = out.clone();
        // Ends at EIO once the child (the last holder of the slave) is gone.
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n) = reader.read(&mut b) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&b[..n]);
            }
        });
        let mut writer = master;
        let mut answered = false;
        let deadline = Instant::now() + Duration::from_secs(60);
        let code = loop {
            if !answered && String::from_utf8_lossy(&out.lock().unwrap()).contains(prompt) {
                writer.write_all(answer.as_bytes()).unwrap();
                answered = true;
            }
            if let Some(st) = child.try_wait().unwrap() {
                break st.code();
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("rgn {args:?} on a terminal did not finish in 60 s: {}", String::from_utf8_lossy(&out.lock().unwrap()));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // What it printed last is still on its way through the pty.
        let settle = Instant::now() + Duration::from_millis(500);
        while Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
        (code, text)
    }

    /// The CLI's stdout as JSON (asserting exit 0).
    pub fn cli_json(&self, args: &[&str]) -> Value {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "rgn {args:?} exited {:?}: {} {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("rgn {args:?}: not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
    }

    /// `rgn server start`, then remembers the pids it must clean up.
    pub fn start(&self) -> Value {
        let status = self.cli_json(&["server", "start"]);
        self.remember(&status);
        assert!(self.socket().exists(), "no socket at {}", self.socket().display());
        status
    }

    /// Records the core's and its holders' pids from a status reply.
    pub fn remember(&self, status: &Value) {
        let mut pids = self.pids.lock().unwrap();
        if let Some(p) = status["pid"].as_i64() {
            pids.push(p as i32);
        }
        for h in status["holders"].as_array().into_iter().flatten() {
            if let Some(p) = h["pid"].as_i64() {
                pids.push(p as i32);
            }
        }
        if let Some(p) = status["holder"]["pid"].as_i64() {
            pids.push(p as i32);
        }
    }

    pub fn refresh_pids(&self) {
        let out = self.cli(&["server", "status"]);
        if out.status.success()
            && let Ok(v) = serde_json::from_slice::<Value>(&out.stdout)
        {
            self.remember(&v);
        }
    }

    /// The same world under another session (a second core).
    pub fn session(&self, name: &str) -> Server {
        Server {
            root: self.root.clone(),
            session: name.into(),
            pids: Default::default(),
            extra_env: self.extra_env.clone(),
            keep_root: true,
            primary: false,
        }
    }

    pub fn stop(&self) {
        if self.socket().exists() {
            self.refresh_pids();
            let _ = self.cli(&["server", "stop"]);
        }
        // Other sessions started in this world (machines dialed over --via).
        if self.primary
            && let Ok(dir) = std::fs::read_dir(self.root.join("run/regina-core"))
        {
            for e in dir.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(sess) = name.strip_suffix(".sock")
                    && !sess.contains(".holder")
                    && sess != self.session
                {
                    let other = self.session(sess);
                    other.refresh_pids();
                    let _ = other.cli(&["server", "stop"]);
                    self.pids.lock().unwrap().extend(other.pids.lock().unwrap().iter());
                }
            }
        }
        // Whatever it left behind of ours.
        let pids = self.pids.lock().unwrap().clone();
        let deadline = Instant::now() + Duration::from_secs(5);
        for pid in pids {
            while alive(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if alive(pid) && is_ours(pid) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    pub fn core_log(&self) -> String {
        std::fs::read_to_string(self.state_dir().join("core.log")).unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
        if self.primary && !self.keep_root {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

pub fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Only processes running our binary are ever signalled.
fn is_ours(pid: i32) -> bool {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let want = std::fs::canonicalize(bin()).ok();
    exe.is_some() && exe == want
}

pub fn set_mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}

/// A free local port (TCP and UDP both bindable right now).
pub fn free_port() -> u16 {
    for _ in 0..50 {
        let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = t.local_addr().unwrap().port();
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port");
}

/// Polls `f` until it returns Some, or panics after `secs`.
pub fn eventually<T>(secs: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        if Instant::now() > deadline {
            panic!("timed out after {secs} s waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
