//! Operating-system glue: detached processes (systemd user units, H3),
//! process inspection (/proc; Windows: the Tool Help snapshot), sweeps,
//! linger. Linux first; macOS keeps compiling with reduced behaviour and
//! Windows does what docs/rewrite/PORTING.md lists.

use crate::core::Core;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// Environment variables a detached core/holder does not inherit.
const DROP_ENV: &[&str] = &["REGINA_SCOPE", "OSC7577_TOKEN", "REGINA_TERMINAL_ID", "REGINA_TERMINAL_SOCKET"];

fn user_manager() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let uid = unsafe { libc::getuid() };
        let rt = format!("/run/user/{uid}");
        let xdg = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        if (xdg.is_empty() || xdg == rt) && Path::new(&format!("{rt}/systemd/private")).exists() {
            return Some(rt);
        }
    }
    None
}

/// FNV-1a 64 of the state path: the per-state-dir shutdown ordering unit.
fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Starts `exe args` so it outlives this process: a transient systemd user
/// unit when there is a user manager, else a new session.
pub fn spawn_detached(exe: &Path, args: &[&str], log: std::fs::File, prefix: &str, core: &Arc<Core>) -> std::io::Result<()> {
    if let Some(rt) = user_manager()
        && systemd_run(exe, args, prefix, &rt, &core.paths.state, if prefix == "regina-hold" { "holder.log" } else { "core.log" }).is_ok()
    {
        return Ok(());
    }
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(log)).env("REGINA_RUNTIME", "1");
    for k in DROP_ENV {
        cmd.env_remove(k);
    }
    let mut child = spawn_new_session(&mut cmd)?;
    // Reap it if it ends while we live.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Starts `cmd` apart from this process: in a new session (Unix), or with
/// no console window, in its own process group and, when the job this
/// process runs in allows it, outside that job (Windows, H4).
pub fn spawn_new_session(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        win::spawn_detached(cmd)
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
    }
}

fn systemd_run(exe: &Path, args: &[&str], prefix: &str, rt: &str, state: &Path, log: &str) -> std::io::Result<()> {
    let unit = format!("{prefix}-{}", crate::store::random_hex(4));
    let guard = format!("regina-shutdown-{:016x}.service", fnv1a(&state.to_string_lossy()));
    let env_dir = format!("{rt}/{unit}");
    crate::paths::mkdir_private(Path::new(&env_dir))?;
    let mut env = String::new();
    for (k, v) in std::env::vars() {
        if DROP_ENV.contains(&k.as_str()) || v.contains('\n') {
            continue;
        }
        env.push_str(&format!("{k}={}\n", shell_quote(&v)));
    }
    env.push_str("REGINA_RUNTIME=1\n");
    crate::store::write_atomic(&Path::new(&env_dir).join("environment"), env.as_bytes())?;
    let order = if prefix == "regina-hold" { "Before" } else { "After" };
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into());
    let status = Command::new("systemd-run")
        .args(["--user", "--quiet", "--collect", "--service-type=exec", "--unit", &unit])
        .arg(format!("-pEnvironmentFile={env_dir}/environment"))
        .arg(format!("-pRuntimeDirectory={unit}"))
        .arg("-pRuntimeDirectoryMode=0700")
        .arg("-pRuntimeDirectoryPreserve=restart")
        .arg(format!("-pWorkingDirectory={cwd}"))
        .arg("-pKillMode=process")
        .arg("-pStandardOutput=null")
        .arg(format!("-pStandardError=append:{}", state.join(log).display()))
        .arg("-pOOMPolicy=continue")
        .arg(format!("-p{order}={guard}"))
        .arg("--")
        .arg(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() { Ok(()) } else { Err(std::io::Error::other("systemd-run failed")) }
}

fn shell_quote(v: &str) -> String {
    if v.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:=@,+".contains(c)) {
        v.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$"))
    }
}

/// Who installed this binary when a package manager owns it (H7).
pub fn installed_by() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let s = exe.to_string_lossy();
    for (needle, who) in [("/Cellar/", "homebrew"), ("/nix/store/", "nix"), ("/mise/installs/", "mise")] {
        if s.contains(needle) {
            return Some(who.into());
        }
    }
    let dir = exe.parent()?;
    #[cfg(unix)]
    {
        let c = std::ffi::CString::new(dir.to_string_lossy().as_bytes()).ok()?;
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return Some("package manager".into());
        }
    }
    #[cfg(windows)]
    if !win::writable_dir(dir) {
        return Some("package manager".into());
    }
    None
}

// ------------------------------------------------------------- /proc

#[cfg(target_os = "linux")]
fn read_environ(pid: i32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

/// Ends the processes that carry one of these `REGINA_SCOPE` tokens (H6): HUP,
/// TERM, KILL; never the core or holders (`REGINA_RUNTIME=1`).
pub fn sweep_scopes(scopes: &[String]) {
    #[cfg(target_os = "linux")]
    {
        let me = std::process::id() as i32;
        let find = || -> Vec<i32> {
            let mut out = Vec::new();
            for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
                let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
                if pid == me {
                    continue;
                }
                let Some(env) = read_environ(pid) else { continue };
                let vars: Vec<&[u8]> = env.split(|b| *b == 0).collect();
                if vars.iter().any(|v| *v == b"REGINA_RUNTIME=1") {
                    continue;
                }
                if vars.iter().any(|v| v.strip_prefix(b"REGINA_SCOPE=").is_some_and(|s| scopes.iter().any(|x| x.as_bytes() == s))) {
                    out.push(pid);
                }
            }
            out
        };
        for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGKILL] {
            let pids = find();
            if pids.is_empty() {
                return;
            }
            for p in pids {
                unsafe { libc::kill(p, sig) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = scopes;
}

/// Ends a program's process group (Unix), or its process tree (Windows,
/// which has neither groups nor signals: every signal terminates).
pub fn signal_group(pid: i32, sig: i32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-pid, sig);
    }
    #[cfg(windows)]
    {
        let _ = sig;
        win::terminate_tree(pid as u32);
    }
}

/// The program line runner: `sh -c <line>`, on Windows `%COMSPEC% /d /s /c <line>`.
pub fn line_argv(line: &str) -> Vec<String> {
    if cfg!(windows) {
        let comspec = std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into());
        vec![comspec, "/d".into(), "/s".into(), "/c".into(), line.into()]
    } else {
        vec!["sh".into(), "-c".into(), line.into()]
    }
}

/// A process's name, argv and cwd.
pub fn process_facts(pid: i32) -> Option<Value> {
    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim().to_string();
        let argv: Vec<String> = std::fs::read(format!("/proc/{pid}/cmdline"))
            .ok()?
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        Some(json!({"pid": pid, "name": comm, "argv": argv, "cwd": cwd}))
    }
    #[cfg(windows)]
    {
        // The image name only: another process's argv and cwd live in its PEB.
        let p = win::processes().into_iter().find(|p| p.pid == pid as u32)?;
        Some(json!({"pid": pid, "name": p.name, "argv": [p.name], "cwd": ""}))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        // TODO(macos): proc_pidinfo / libproc (PORTING.md).
        let _ = pid;
        None
    }
}

/// Children of a process (Linux: /proc/<pid>/task/*/children).
pub fn children(pid: i32) -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        for t in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
            if let Ok(s) = std::fs::read_to_string(t.path().join("children")) {
                out.extend(s.split_whitespace().filter_map(|x| x.parse::<i32>().ok()));
            }
        }
        out
    }
    #[cfg(windows)]
    {
        win::processes().into_iter().filter(|p| p.parent == pid as u32 && p.pid != p.parent).map(|p| p.pid as i32).collect()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = pid;
        Vec::new()
    }
}

/// A process's parent (Windows; the Tool Help snapshot).
#[cfg(windows)]
pub fn parent_pid(pid: i32) -> Option<i32> {
    win::processes().into_iter().find(|p| p.pid == pid as u32).map(|p| p.parent as i32)
}

/// `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid` (S2).
#[cfg(windows)]
pub fn machine_guid() -> Option<String> {
    win::machine_guid()
}

/// An exclusive, non-blocking lock on a whole file (P8's flock on Windows).
#[cfg(windows)]
pub fn lock_exclusive(f: &std::fs::File) -> bool {
    win::lock_exclusive(f)
}

/// The process tree under `pid` as nested `{pid, name, argv, children}`.
pub fn tree(pid: i32, depth: usize) -> Value {
    let mut v = process_facts(pid).unwrap_or_else(|| json!({"pid": pid}));
    if depth < 16 {
        v["children"] = Value::Array(children(pid).into_iter().map(|c| tree(c, depth + 1)).collect());
    }
    v
}

/// Listening sockets of a set of processes (`terminal.ports`).
pub fn ports(pids: &[i32], udp: bool) -> Vec<Value> {
    #[cfg(target_os = "linux")]
    {
        use std::collections::HashMap;
        // inode -> pid
        let mut inodes: HashMap<u64, i32> = HashMap::new();
        for &pid in pids {
            for e in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
                if let Ok(l) = std::fs::read_link(e.path()) {
                    let l = l.to_string_lossy();
                    if let Some(n) = l.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')).and_then(|n| n.parse().ok()) {
                        inodes.insert(n, pid);
                    }
                }
            }
        }
        let mut out = Vec::new();
        let mut files = vec![("tcp", "/proc/net/tcp", false), ("tcp", "/proc/net/tcp6", true)];
        if udp {
            files.push(("udp", "/proc/net/udp", false));
            files.push(("udp", "/proc/net/udp6", true));
        }
        for (proto, f, v6) in files {
            let Some(&pid) = pids.first() else { break };
            let path = format!("/proc/{pid}/net/{}", Path::new(f).file_name().unwrap().to_string_lossy());
            let Ok(text) = std::fs::read_to_string(&path).or_else(|_| std::fs::read_to_string(f)) else { continue };
            for line in text.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 10 {
                    continue;
                }
                // TCP LISTEN is 0A; UDP sockets are "listening" when unconnected (07).
                if (proto == "tcp" && cols[3] != "0A") || (proto == "udp" && cols[3] != "07") {
                    continue;
                }
                let Ok(inode) = cols[9].parse::<u64>() else { continue };
                let Some(&owner) = inodes.get(&inode) else { continue };
                let Some((addr, port)) = parse_addr(cols[1], v6) else { continue };
                let process = process_facts(owner).and_then(|v| v["name"].as_str().map(String::from)).unwrap_or_default();
                out.push(json!({"proto": proto, "address": addr, "port": port, "pid": owner, "process": process}));
            }
        }
        out.sort_by_key(|v| (v["port"].as_u64(), v["proto"].as_str().map(String::from)));
        out.dedup();
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pids, udp);
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn parse_addr(s: &str, v6: bool) -> Option<(String, u16)> {
    let (a, p) = s.split_once(':')?;
    let port = u16::from_str_radix(p, 16).ok()?;
    let bytes: Vec<u8> = (0..a.len()).step_by(2).filter_map(|i| u8::from_str_radix(&a[i..i + 2], 16).ok()).collect();
    if !v6 && bytes.len() == 4 {
        return Some((format!("{}.{}.{}.{}", bytes[3], bytes[2], bytes[1], bytes[0]), port));
    }
    if bytes.len() == 16 {
        let mut b = [0u8; 16];
        for w in 0..4 {
            for i in 0..4 {
                b[w * 4 + i] = bytes[w * 4 + 3 - i];
            }
        }
        return Some((std::net::Ipv6Addr::from(b).to_string(), port));
    }
    None
}

/// Every process whose environment carries `REGINA_SCOPE=scope`.
pub fn scope_pids(scope: &str) -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        let want = format!("REGINA_SCOPE={scope}");
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().parse::<i32>().ok())
            .filter(|pid| read_environ(*pid).is_some_and(|env| env.split(|b| *b == 0).any(|v| v == want.as_bytes())))
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = scope;
        Vec::new()
    }
}

/// `keeps_running_after_logout` and the linger user (H3); rechecked by the caller.
pub fn linger() -> (Option<bool>, Option<String>) {
    #[cfg(target_os = "linux")]
    {
        let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).ok();
        let Some(u) = user else { return (None, None) };
        if Path::new(&format!("/var/lib/systemd/linger/{u}")).exists() {
            return (Some(true), Some(u));
        }
        (None, None)
    }
    #[cfg(not(target_os = "linux"))]
    (None, None)
}

#[cfg(windows)]
mod win {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    /// Starts a process with no console window, in its own process group and,
    /// when the job this one runs in allows it, outside that job (H4).
    pub fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
        cmd.spawn().or_else(|_| {
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
            cmd.spawn()
        })
    }

    pub struct Proc {
        pub pid: u32,
        pub parent: u32,
        pub name: String,
    }

    /// Every process now.
    pub fn processes() -> Vec<Proc> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let _snap = unsafe { OwnedHandle::from_raw_handle(snap) };
        let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut out = Vec::new();
        let mut ok = unsafe { Process32FirstW(snap, &mut e) } != 0;
        while ok {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.push(Proc { pid: e.th32ProcessID, parent: e.th32ParentProcessID, name: String::from_utf16_lossy(&e.szExeFile[..n]) });
            ok = unsafe { Process32NextW(snap, &mut e) } != 0;
        }
        out
    }

    /// Terminates `pid` and every process under it, leaves first.
    pub fn terminate_tree(pid: u32) {
        let all = processes();
        let mut tree = vec![pid];
        let mut i = 0;
        while i < tree.len() {
            let p = tree[i];
            let kids: Vec<u32> = all.iter().filter(|c| c.parent == p && c.pid != p && !tree.contains(&c.pid)).map(|c| c.pid).collect();
            tree.extend(kids);
            i += 1;
        }
        for p in tree.into_iter().rev() {
            let h = unsafe { OpenProcess(PROCESS_TERMINATE, 0, p) };
            if !h.is_null() {
                let h = unsafe { OwnedHandle::from_raw_handle(h) };
                unsafe { TerminateProcess(h.as_raw_handle(), 1) };
            }
        }
    }

    pub fn machine_guid() -> Option<String> {
        let key: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0".encode_utf16().collect();
        let name: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]).trim().to_lowercase()).filter(|s| !s.is_empty())
    }

    pub fn lock_exclusive(f: &std::fs::File) -> bool {
        let mut ov = unsafe { std::mem::zeroed() };
        unsafe { LockFileEx(f.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, u32::MAX, u32::MAX, &mut ov) != 0 }
    }

    /// Whether this user may create files in `dir`.
    pub fn writable_dir(dir: &Path) -> bool {
        let probe = dir.join(format!(".regina-core.probe.{}", std::process::id()));
        let ok = std::fs::File::create(&probe).is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    }
}
