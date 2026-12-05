//! Starting a core when none answers (COMPAT C4) and the Linux service
//! integration it uses when a systemd user manager runs (H3).

use crate::client::{Client, unavailable};
use regina_core::paths::{Paths, mkdir_private};
use regina_proto::RpcResult;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const START_LIMIT: Duration = Duration::from_secs(15);
const STEP: Duration = Duration::from_millis(10);

/// Polls fast at first (a core starts in a few ms), then every 10 ms.
fn pause(n: &mut u32) {
    *n += 1;
    std::thread::sleep(if *n <= 100 { Duration::from_millis(1) } else { STEP });
}

/// Whether some process holds the session's core.lock.
pub fn lock_held(lock: &Path) -> bool {
    let Ok(f) = std::fs::File::open(lock) else { return false };
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if r == 0 {
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
            false
        } else {
            true
        }
    }
    // Closing the file releases a lock taken here.
    #[cfg(windows)]
    {
        !regina_core::platform::lock_exclusive(&f)
    }
}

/// Connects to the core, starting one when none answers.
pub fn connect(paths: &Paths) -> RpcResult<Client> {
    if let Ok(c) = Client::connect(&paths.socket) {
        return Ok(c);
    }
    // Another core of this session may listen elsewhere (another REGINA_SOCKET).
    if let Ok(named) = std::fs::read_to_string(paths.lock()) {
        let named = PathBuf::from(named.trim());
        if !named.as_os_str().is_empty() && named != paths.socket && Client::connect(&named).is_ok() {
            return Err(unavailable(format!(
                "the core listens at {}, but this shell looks at {}",
                named.display(),
                paths.socket.display()
            )));
        }
    }
    // A Windows socket is a pipe: `\\.\pipe\` is no folder to create.
    for dir in [Some(paths.state.as_path()), paths.socket.parent().filter(|_| cfg!(unix))].into_iter().flatten() {
        mkdir_private(dir).map_err(|e| unavailable(format!("cannot create {}: {e}", dir.display())))?;
    }
    let deadline = Instant::now() + START_LIMIT;
    let mut spawned = false;
    let mut polls = 0;
    loop {
        if let Ok(c) = Client::connect(&paths.socket) {
            return Ok(c);
        }
        if !spawned && !lock_held(&paths.lock()) {
            spawn_core(paths)?;
            spawned = true;
        }
        if Instant::now() > deadline {
            return Err(unavailable("core did not start within 15 s"));
        }
        pause(&mut polls);
    }
}

/// Connects only if a core answers.
pub fn connect_existing(paths: &Paths) -> Option<Client> {
    Client::connect(&paths.socket).ok()
}

fn exe() -> PathBuf {
    let p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("regina-core"));
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s).to_string())
}

/// The environment a new core gets: ours (or the SSH login's), minus the
/// per-program variables, plus REGINA_RUNTIME=1.
fn core_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = if ssh_login() { login_env().unwrap_or_else(own_env) } else { own_env() };
    env.retain(|(k, _)| k != "REGINA_SCOPE" && k != "OSC7577_TOKEN" && k != "REGINA_RUNTIME" && k != "REGINA_TERMINAL_ID" && k != "REGINA_TERMINAL_SOCKET");
    env.push(("REGINA_RUNTIME".into(), "1".into()));
    env
}

fn own_env() -> Vec<(String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect()
}

fn ssh_login() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].iter().any(|k| std::env::var_os(k).is_some())
}

/// An SSH session's environment is thin: take the login shell's (Linux), then
/// put back the variables that locate this session.
fn login_env() -> Option<Vec<(String, String)>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty())?;
    let mut child = Command::new(&shell)
        .args(["-l", "-c", "env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(STEP),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take()?, &mut out).ok()?;
    let mut env: Vec<(String, String)> = out
        .split(|b| *b == 0)
        .filter_map(|kv| {
            let s = std::str::from_utf8(kv).ok()?;
            let (k, v) = s.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect();
    if env.is_empty() {
        return None;
    }
    let local = |k: &str| k == "HOME" || k.starts_with("XDG_") || k == "REGINA_SESSION" || k == "REGINA_SOCKET" || k.starts_with("SSH_");
    env.retain(|(k, _)| !local(k));
    env.extend(own_env().into_iter().filter(|(k, _)| local(k)));
    Some(env)
}

/// `/run/user/<uid>` when it is the runtime dir and a user manager listens.
#[cfg(windows)]
fn user_manager() -> Option<PathBuf> {
    None
}

/// `/run/user/<uid>` when it is the runtime dir and a user manager listens.
#[cfg(unix)]
fn user_manager() -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let run = PathBuf::from(format!("/run/user/{uid}"));
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if rt.as_deref() != Some(run.as_path()) {
        return None;
    }
    if !run.join("systemd/private").exists() {
        eprintln!("rgn: no systemd user manager here: the core ends with whatever started it");
        return None;
    }
    Some(run)
}

fn hex8() -> String {
    regina_core::store::random_hex(4)
}

/// FNV-1a 64 of the state path: names the shutdown ordering guard (H3).
pub fn fnv1a64(s: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn systemd_quote(v: &str) -> String {
    let mut s = String::from("\"");
    for c in v.chars() {
        match c {
            '"' | '\\' | '$' | '`' => {
                s.push('\\');
                s.push(c);
            }
            '\n' => s.push_str("\\n"),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

fn systemd_version() -> u32 {
    Command::new("systemd-run")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

fn spawn_systemd(run: &Path, paths: &Paths, env: &[(String, String)]) -> bool {
    let unit = format!("regina-serve-{}", hex8());
    let dir = run.join(&unit);
    if mkdir_private(&dir).is_err() {
        return false;
    }
    let file = dir.join("environment");
    let text: String = env.iter().map(|(k, v)| format!("{k}={}\n", systemd_quote(v))).collect();
    if regina_core::store::write_atomic(&file, text.as_bytes()).is_err() {
        return false;
    }
    let guard = format!("regina-shutdown-{:016x}", fnv1a64(paths.state.as_os_str().as_encoded_bytes()));
    let _ = Command::new("systemd-run")
        .args(["--user", "--quiet", "--collect", "--unit", &guard, "-p", "RemainAfterExit=yes", "--service-type=oneshot", "/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let v = systemd_version();
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into());
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--quiet", "--collect"]);
    c.arg(if v >= 240 { "--service-type=exec" } else { "--service-type=simple" });
    c.args(["--unit", &unit]);
    let props = [
        format!("EnvironmentFile={}", file.display()),
        format!("RuntimeDirectory={unit}"),
        "RuntimeDirectoryMode=0700".into(),
        "RuntimeDirectoryPreserve=restart".into(),
        format!("WorkingDirectory={cwd}"),
        "KillMode=process".into(),
        "StandardOutput=null".into(),
        format!("StandardError=append:{}", paths.core_log().display()),
        format!("After={guard}.service"),
    ];
    for p in props {
        c.args(["-p", &p]);
    }
    if v >= 243 {
        c.args(["-p", "OOMPolicy=continue"]);
    }
    c.arg(exe()).arg("serve");
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.status().is_ok_and(|s| s.success())
}

fn spawn_core(paths: &Paths) -> RpcResult<()> {
    let env = core_env();
    if let Some(run) = user_manager()
        && spawn_systemd(&run, paths, &env)
    {
        return Ok(());
    }
    // TODO(macos): a one-shot launchd job in gui/<uid> (H4, PORTING.md).
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths.core_log());
    let mut c = Command::new(exe());
    c.arg("serve").env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::null());
    c.stderr(match log {
        Ok(f) => Stdio::from(f),
        Err(_) => Stdio::null(),
    });
    if let Ok(cwd) = std::env::current_dir() {
        c.current_dir(cwd);
    }
    regina_core::platform::spawn_new_session(&mut c).map(drop).map_err(|e| unavailable(format!("cannot start the core: {e}")))
}

/// Waits until no core answers on the socket and none holds the lock.
pub fn wait_gone(paths: &Paths, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    let mut polls = 0;
    while Instant::now() < deadline {
        if Client::connect(&paths.socket).is_err() && !lock_held(&paths.lock()) {
            return true;
        }
        pause(&mut polls);
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoting_and_names() {
        assert_eq!(super::systemd_quote("a\"b$c\nd"), "\"a\\\"b\\$c\\nd\"");
        assert_eq!(super::fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(super::fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
