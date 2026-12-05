//! The holder process (`regina-core hold --socket <path>`).
//!
//! One thread, one `poll` loop over its listening socket, the core's
//! connection and every PTY master. It keeps the last 1 MiB of each
//! terminal's output, so a core that starts later (after a restart or a
//! crash) can rebuild the screens. The protocol is COMPAT H2.

#[cfg(unix)]
mod login;
#[cfg(unix)]
mod poller;
#[cfg(unix)]
pub mod pty;
#[cfg(windows)]
mod conpty;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::run;

use regina_proto::holder as h;
#[cfg(unix)]
use regina_proto::holder::Msg;
#[cfg(unix)]
use serde_json::{Value, json};
#[cfg(unix)]
use std::collections::{BTreeMap, VecDeque};
#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// A core that stops reading this far behind makes the holder stop reading PTYs.
#[cfg(unix)]
const BACKLOG: usize = 4 << 20;

#[cfg(unix)]
struct Term {
    master: OwnedFd,
    pid: i32,
    cols: u16,
    rows: u16,
    /// (code, signal) once reaped.
    exit: Option<(Option<i32>, Option<i32>)>,
    /// EXITED sent to the current owner.
    exit_told: bool,
    tail: VecDeque<u8>,
    /// Absolute output offset of the tail's first byte, and of its end.
    raw_offset: u64,
    total: u64,
    saved_offset: u64,
    termios: u8,
    input: VecDeque<u8>,
    login: Option<(String, bool)>,
    /// The master hung up (all slave ends closed).
    hup: bool,
}

#[cfg(unix)]
impl Term {
    fn push_output(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        self.tail.extend(bytes);
        let over = self.tail.len().saturating_sub(h::TAIL_BYTES);
        if over > 0 {
            self.tail.drain(..over);
            self.raw_offset += over as u64;
        }
    }
}

#[cfg(unix)]
struct Conn {
    sock: UnixStream,
    dec: h::Decoder,
    out: Vec<u8>,
    hello: bool,
    dead: bool,
}

#[cfg(unix)]
impl Conn {
    fn send(&mut self, kind: u8, terminal: u32, payload: &[u8]) {
        h::encode_into(&mut self.out, kind, terminal, payload);
    }
    fn flush(&mut self) {
        while !self.out.is_empty() {
            match self.sock.write(&self.out) {
                Ok(0) => {
                    self.dead = true;
                    return;
                }
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.dead = true;
                    return;
                }
            }
        }
    }
}

#[cfg(unix)]
struct Holder {
    socket: PathBuf,
    instance: String,
    build: String,
    exe: PathBuf,
    terms: BTreeMap<u32, Term>,
    owner: Option<Conn>,
    pending: Vec<Conn>,
    previous: &'static str,
    draining: bool,
    /// When the owner left (for the 3 s no-core timer) and the next restart attempt.
    orphaned_at: Option<Instant>,
    next_serve: Option<Instant>,
    serve_backoff: Duration,
    shutdown: bool,
}

#[cfg(unix)]
static mut SIGCHLD_PIPE: RawFd = -1;

#[cfg(unix)]
extern "C" fn on_sigchld(_: libc::c_int) {
    unsafe {
        let b = 1u8;
        libc::write(SIGCHLD_PIPE, (&b as *const u8).cast(), 1);
    }
}

fn now_ms_hex8() -> String {
    let mut b = [0u8; 4];
    random(&mut b);
    regina_proto::direct::hex(&b)
}

/// Whether the process at the other end of a Unix socket runs as this
/// user. The socket's folder is private already; this holds even when a
/// socket path is placed somewhere shared (`socket` in config.toml).
#[cfg(unix)]
pub fn peer_is_same_user(fd: RawFd) -> bool {
    let me = unsafe { libc::geteuid() };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) == 0 && c.uid == me
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    unsafe {
        let (mut uid, mut gid) = (0, 0);
        libc::getpeereid(fd, &mut uid, &mut gid) == 0 && uid == me
    }
}

/// A listening socket only its owner may open (mode 0600).
#[cfg(unix)]
pub fn make_socket_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

/// Random bytes from the OS, or the error why there are none.
pub fn try_random(buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if windows::random(buf) {
            Ok(())
        } else {
            Err(std::io::Error::other("BCryptGenRandom failed"))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut at = 0;
        while at < buf.len() {
            let n = unsafe { libc::getrandom(buf[at..].as_mut_ptr().cast(), buf.len() - at, 0) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    // No getrandom(2) (seccomp, old kernel): the device below.
                    Some(libc::ENOSYS) | Some(libc::EPERM) => break,
                    _ => return Err(e),
                }
            }
            at += n as usize;
        }
        if at == buf.len() {
            return Ok(());
        }
    }
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }
}

/// Random bytes from the OS. These become tokens, ids and nonces, so there
/// is no weaker fallback: without the OS's randomness the process stops
/// with an error instead of handing out guessable values.
pub fn random(buf: &mut [u8]) {
    if let Err(e) = try_random(buf) {
        eprintln!("regina-core: cannot read random bytes from the OS: {e}");
        std::process::abort();
    }
}

/// The build identity: holders of another build are drained by a core.
pub fn build_id() -> String {
    let exe = std::env::current_exe().ok();
    let md = exe.as_ref().and_then(|e| std::fs::metadata(e).ok());
    let (size, mtime) = md
        .map(|m| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                (m.size(), m.mtime_nsec() as u64 ^ (m.mtime() as u64).wrapping_mul(1_000_000_007))
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                (m.file_size(), m.last_write_time())
            }
        })
        .unwrap_or((0, 0));
    format!("regina:{}:{size:x}:{mtime:x}", regina_proto::VERSION)
}

/// The holder socket for a new holder beside `base` (`<session>.holder.sock`).
pub fn new_socket_path(base: &Path) -> PathBuf {
    PathBuf::from(h::holder_socket(&base.to_string_lossy(), &now_ms_hex8()))
}

#[cfg(unix)]
fn json_payload(m: &Msg) -> Value {
    serde_json::from_slice(&m.payload).unwrap_or(Value::Null)
}

#[cfg(unix)]
impl Holder {
    fn welcome(&self) -> Vec<u8> {
        let terminals: Vec<Value> = self
            .terms
            .iter()
            .map(|(id, t)| {
                json!({
                    "id": id, "pid": t.pid, "cols": t.cols, "rows": t.rows,
                    "exit": t.exit.map(|(c, s)| json!({"code": c, "signal": s})),
                    "raw_offset": t.raw_offset, "saved_offset": t.saved_offset, "termios_flags": t.termios,
                })
            })
            .collect();
        serde_json::to_vec(&json!({
            "version": h::VERSION, "instance": self.instance, "pid": std::process::id(), "build": self.build,
            "draining": self.draining, "previous": self.previous, "terminals": terminals,
        }))
        .unwrap()
    }

    fn send(&mut self, kind: u8, terminal: u32, payload: &[u8]) {
        if let Some(o) = self.owner.as_mut() {
            o.send(kind, terminal, payload);
        }
    }

    fn adopt(&mut self, mut c: Conn) {
        if let Some(old) = self.owner.take() {
            drop(old);
            self.previous = "crash";
        }
        c.send(h::WELCOME, 0, &self.welcome());
        for (id, t) in &mut self.terms {
            let (a, b) = t.tail.as_slices();
            let mut tail = Vec::with_capacity(t.tail.len());
            tail.extend_from_slice(a);
            tail.extend_from_slice(b);
            c.send(h::TAIL, *id, &tail);
            t.exit_told = false;
        }
        // WELCOME already carries the exits it knows; EXITED is for later ones.
        for t in self.terms.values_mut() {
            t.exit_told = t.exit.is_some();
        }
        self.owner = Some(c);
        self.orphaned_at = None;
        self.next_serve = None;
        self.serve_backoff = Duration::from_secs(3);
    }

    fn handle(&mut self, m: Msg) {
        match m.kind {
            h::SPAWN => self.spawn(m),
            h::INPUT => {
                if let Some(t) = self.terms.get_mut(&m.terminal) {
                    t.input.extend(&m.payload);
                    write_input(t);
                    self.sample_termios(m.terminal);
                }
            }
            h::RESIZE => {
                let v = json_payload(&m);
                if let Some(t) = self.terms.get_mut(&m.terminal) {
                    let cols = v["cols"].as_u64().unwrap_or(u64::from(t.cols)) as u16;
                    let rows = v["rows"].as_u64().unwrap_or(u64::from(t.rows)) as u16;
                    if cols > 0 && rows > 0 {
                        t.cols = cols;
                        t.rows = rows;
                        pty::resize(t.master.as_raw_fd(), cols, rows);
                    }
                }
            }
            h::SIGNAL => {
                let sig = json_payload(&m)["signal"].as_i64().unwrap_or(15) as i32;
                if let Some(t) = self.terms.get(&m.terminal)
                    && t.exit.is_none()
                {
                    signal_groups(t, sig);
                }
            }
            h::RELEASE => {
                if let Some(t) = self.terms.remove(&m.terminal) {
                    if t.exit.is_none() {
                        signal_groups(&t, libc::SIGHUP);
                    }
                    if let Some((line, helper)) = &t.login {
                        login::clear(t.master.as_raw_fd(), t.pid, line, *helper);
                    }
                }
            }
            h::GOODBYE => {
                let how: String = serde_json::from_slice(&m.payload).unwrap_or_default();
                if how == "shutdown" {
                    for t in self.terms.values() {
                        if t.exit.is_none() {
                            unsafe { libc::kill(-t.pid, libc::SIGKILL) };
                            if let fg @ 1.. = pty::foreground(t.master.as_raw_fd()) {
                                unsafe { libc::kill(-fg, libc::SIGKILL) };
                            }
                        }
                    }
                    self.shutdown = true;
                } else {
                    for t in self.terms.values_mut() {
                        t.saved_offset = t.total;
                    }
                    self.previous = "handover";
                }
                self.send(h::BYE, 0, b"");
                if let Some(mut o) = self.owner.take() {
                    let _ = o.sock.set_nonblocking(false);
                    let _ = o.sock.set_write_timeout(Some(Duration::from_secs(5)));
                    let _ = o.sock.write_all(&o.out);
                }
                self.orphaned_at = Some(Instant::now());
            }
            h::FOREGROUND => {
                let pgid = self.terms.get(&m.terminal).map(|t| pty::foreground(t.master.as_raw_fd())).unwrap_or(-1);
                self.send(h::FOREGROUND_IS, m.terminal, &serde_json::to_vec(&json!({"pgid": pgid})).unwrap());
            }
            h::DRAIN => self.draining = true,
            h::HELLO => {}
            _ => {}
        }
    }

    fn spawn(&mut self, m: Msg) {
        let id = m.terminal;
        if let Some(t) = self.terms.get(&id) {
            let pid = t.pid;
            self.send(h::SPAWNED, id, &serde_json::to_vec(&json!({"pid": pid})).unwrap());
            return;
        }
        let v = json_payload(&m);
        if self.draining {
            self.send(h::SPAWN_FAILED, id, &serde_json::to_vec(&json!({"error": "this holder is draining"})).unwrap());
            return;
        }
        let argv: Vec<String> = v["argv"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect();
        let env: Vec<(String, String)> = v["env"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
            .collect();
        let cwd = v["cwd"].as_str().unwrap_or("/");
        let cols = v["cols"].as_u64().unwrap_or(80) as u16;
        let rows = v["rows"].as_u64().unwrap_or(24) as u16;
        match pty::spawn(&argv, &env, cwd, cols, rows) {
            Ok(s) => {
                let fd = s.master.as_raw_fd();
                let mut reply = json!({"pid": s.pid});
                let mut login_state = None;
                if let Some(host) = v["login"]["host"].as_str() {
                    let (l, how) = login::record(fd, s.pid, &s.line, host);
                    login_state = how.map(|helper| (s.line.clone(), helper));
                    reply["login"] = l;
                }
                let termios = pty::termios_flags(fd);
                self.terms.insert(
                    id,
                    Term {
                        master: s.master,
                        pid: s.pid,
                        cols,
                        rows,
                        exit: None,
                        exit_told: false,
                        tail: VecDeque::new(),
                        raw_offset: 0,
                        total: 0,
                        saved_offset: 0,
                        termios,
                        input: VecDeque::new(),
                        login: login_state,
                        hup: false,
                    },
                );
                self.send(h::SPAWNED, id, &serde_json::to_vec(&reply).unwrap());
                self.send(h::TERMIOS, id, &[termios]);
            }
            Err(e) => {
                self.send(h::SPAWN_FAILED, id, &serde_json::to_vec(&json!({"error": e.to_string()})).unwrap());
            }
        }
    }

    fn sample_termios(&mut self, id: u32) {
        let Some(t) = self.terms.get_mut(&id) else { return };
        if t.exit.is_some() {
            return;
        }
        let f = pty::termios_flags(t.master.as_raw_fd());
        if f != t.termios {
            t.termios = f;
            self.send(h::TERMIOS, id, &[f]);
        }
    }

    fn read_pty(&mut self, id: u32) {
        let mut buf = [0u8; 64 * 1024];
        let mut got = false;
        loop {
            let Some(t) = self.terms.get_mut(&id) else { return };
            let n = unsafe { libc::read(t.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let n = n as usize;
                t.push_output(&buf[..n]);
                got = true;
                if let Some(o) = self.owner.as_mut() {
                    o.send(h::OUTPUT, id, &buf[..n]);
                    if o.out.len() > BACKLOG {
                        break;
                    }
                }
                if n < buf.len() {
                    break;
                }
                continue;
            }
            let err = io::Error::last_os_error();
            if n < 0 && err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if n == 0 || (n < 0 && err.kind() != io::ErrorKind::WouldBlock) {
                t.hup = true;
            }
            break;
        }
        if got {
            self.sample_termios(id);
        }
    }

    fn reap(&mut self) {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                break;
            }
            let ids: Vec<u32> = self.terms.iter().filter(|(_, t)| t.pid == pid).map(|(id, _)| *id).collect();
            for id in ids {
                let exit = if libc::WIFEXITED(status) {
                    (Some(libc::WEXITSTATUS(status)), None)
                } else if libc::WIFSIGNALED(status) {
                    (None, Some(libc::WTERMSIG(status)))
                } else {
                    continue;
                };
                // Output first: drain what the program left.
                self.read_pty(id);
                if let Some(t) = self.terms.get_mut(&id) {
                    t.exit = Some(exit);
                    t.exit_told = false;
                }
            }
        }
        let mut told = Vec::new();
        for (id, t) in &mut self.terms {
            if let Some((code, signal)) = t.exit
                && !t.exit_told
                && self.owner.is_some()
            {
                t.exit_told = true;
                told.push((*id, json!({"code": code, "signal": signal})));
            }
        }
        for (id, v) in told {
            self.send(h::EXITED, id, &serde_json::to_vec(&v).unwrap());
        }
    }

    fn start_core(&mut self) {
        let exe = self.exe.clone();
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("serve").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(mut child) => {
                // Reaped by the SIGCHLD loop; never waited on here.
                let _ = child.try_wait();
                std::mem::forget(child);
            }
            Err(e) => eprintln!("holder: cannot start a core ({}): {e}", exe.display()),
        }
    }

    fn live_terms(&self) -> usize {
        self.terms.values().filter(|t| t.exit.is_none()).count()
    }
}

#[cfg(unix)]
fn write_input(t: &mut Term) {
    while !t.input.is_empty() {
        let (a, _) = t.input.as_slices();
        let n = unsafe { libc::write(t.master.as_raw_fd(), a.as_ptr().cast(), a.len()) };
        if n > 0 {
            t.input.drain(..n as usize);
        } else {
            let e = io::Error::last_os_error();
            if n < 0 && e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if n < 0 && e.kind() != io::ErrorKind::WouldBlock {
                t.input.clear();
            }
            return;
        }
    }
}

#[cfg(unix)]
fn signal_groups(t: &Term, sig: i32) {
    unsafe { libc::kill(-t.pid, sig) };
    let fg = pty::foreground(t.master.as_raw_fd());
    if fg > 0 && fg != t.pid {
        unsafe { libc::kill(-fg, sig) };
    }
}

/// Runs the holder until it has nothing left to hold. Returns the exit code.
#[cfg(unix)]
pub fn run(socket: &Path) -> i32 {
    let _ = std::fs::remove_file(socket);
    let listener = match UnixListener::bind(socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("holder: cannot listen at {}: {e}", socket.display());
            return 1;
        }
    };
    make_socket_private(socket);
    let _ = listener.set_nonblocking(true);
    pty::set_cloexec(listener.as_raw_fd());
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let mut fds = [0; 2];
        libc::pipe(fds.as_mut_ptr());
        pty::set_nonblocking(fds[0]);
        pty::set_nonblocking(fds[1]);
        pty::set_cloexec(fds[0]);
        pty::set_cloexec(fds[1]);
        SIGCHLD_PIPE = fds[1];
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigchld as *const () as usize;
        sa.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
        libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
        SIGCHLD_READ = fds[0];
    }
    let mut instance = [0u8; 16];
    random(&mut instance);
    let exe = std::env::current_exe().map(|p| {
        let s = p.to_string_lossy();
        PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s).to_string())
    });
    let mut hd = Holder {
        socket: socket.to_path_buf(),
        instance: regina_proto::direct::hex(&instance),
        build: build_id(),
        exe: exe.unwrap_or_else(|_| PathBuf::from("regina-core")),
        terms: BTreeMap::new(),
        owner: None,
        pending: Vec::new(),
        previous: "none",
        draining: false,
        orphaned_at: Some(Instant::now()),
        next_serve: None,
        serve_backoff: Duration::from_secs(3),
        shutdown: false,
    };
    let grace = Duration::from_millis(env_ms("REGINA_HOLDER_GRACE_MS", 3000));
    let mut poller = poller::Poller::new();
    let mut reaped = true;
    loop {
        if reaped || hd.terms.values().any(|t| t.exit.is_none() && t.hup) {
            hd.reap();
            reaped = false;
        }
        if hd.shutdown {
            break;
        }
        if hd.owner.is_none() && hd.terms.is_empty() && hd.pending.is_empty() {
            // Nothing to hold and nobody to tell: done (after a moment for a
            // core that is just connecting).
            if hd.orphaned_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                break;
            }
        }
        if hd.draining && hd.terms.is_empty() {
            break;
        }
        // No core for a while and programs to keep: start one.
        if hd.owner.is_none() && hd.live_terms() > 0 {
            let since = *hd.orphaned_at.get_or_insert_with(Instant::now);
            if since.elapsed() >= grace && hd.next_serve.is_none_or(|t| Instant::now() >= t) {
                hd.start_core();
                hd.next_serve = Some(Instant::now() + hd.serve_backoff);
                hd.serve_backoff = (hd.serve_backoff * 2).min(Duration::from_secs(60));
            }
        }

        let owner_backlogged = hd.owner.as_ref().is_some_and(|o| o.out.len() > BACKLOG);
        poller.want(listener.as_raw_fd(), libc::POLLIN);
        poller.want(unsafe { SIGCHLD_READ }, libc::POLLIN);
        if let Some(o) = &hd.owner {
            poller.want(o.sock.as_raw_fd(), libc::POLLIN | if o.out.is_empty() { 0 } else { libc::POLLOUT });
        }
        for c in &hd.pending {
            poller.want(c.sock.as_raw_fd(), libc::POLLIN | if c.out.is_empty() { 0 } else { libc::POLLOUT });
        }
        let mut by_fd: std::collections::HashMap<RawFd, u32> = std::collections::HashMap::with_capacity(hd.terms.len());
        for (id, t) in &hd.terms {
            let mut ev = 0;
            if !t.hup && !owner_backlogged {
                ev |= libc::POLLIN;
            }
            if !t.input.is_empty() {
                ev |= libc::POLLOUT;
            }
            poller.want(t.master.as_raw_fd(), ev);
            by_fd.insert(t.master.as_raw_fd(), *id);
        }
        let timeout = if hd.owner.is_none() { 250 } else if hd.terms.values().any(|t| t.exit.is_none() && t.hup) { 100 } else { 1000 };
        let ready = poller.wait(timeout);
        let owner_fd = hd.owner.as_ref().map(|o| o.sock.as_raw_fd());
        let mut owner_ready = false;
        let mut pending_ready: Vec<RawFd> = Vec::new();
        for (fd, re) in ready {
            if fd == unsafe { SIGCHLD_READ } {
                let mut b = [0u8; 64];
                while unsafe { libc::read(SIGCHLD_READ, b.as_mut_ptr().cast(), b.len()) } > 0 {}
                reaped = true;
            } else if fd == listener.as_raw_fd() {
                while let Ok((s, _)) = listener.accept() {
                    if !peer_is_same_user(s.as_raw_fd()) {
                        // Another user: never a core of ours.
                        continue;
                    }
                    let _ = s.set_nonblocking(true);
                    pty::set_cloexec(s.as_raw_fd());
                    pending_ready.push(s.as_raw_fd());
                    hd.pending.push(Conn { sock: s, dec: h::Decoder::default(), out: Vec::new(), hello: false, dead: false });
                }
            } else if Some(fd) == owner_fd {
                owner_ready = true;
            } else if let Some(id) = by_fd.get(&fd) {
                if re & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    hd.read_pty(*id);
                }
                if re & libc::POLLOUT != 0
                    && let Some(t) = hd.terms.get_mut(id)
                {
                    write_input(t);
                }
            } else {
                pending_ready.push(fd);
            }
        }
        // Pending connections: wait for HELLO.
        let mut adopted = None;
        for (i, c) in hd.pending.iter_mut().enumerate() {
            if pending_ready.contains(&c.sock.as_raw_fd()) {
                read_conn(c);
                while let Ok(Some(m)) = c.dec.next_msg() {
                    if m.kind == h::HELLO {
                        c.hello = true;
                        break;
                    }
                }
            }
            if c.hello && adopted.is_none() {
                adopted = Some(i);
            }
        }
        hd.pending.retain(|c| !c.dead || c.hello);
        if let Some(i) = adopted {
            let c = hd.pending.remove(i);
            hd.adopt(c);
            owner_ready = true;
        }
        // The owner.
        let mut msgs = Vec::new();
        let mut lost = false;
        if let Some(o) = hd.owner.as_mut()
            && owner_ready
        {
            read_conn(o);
            loop {
                match o.dec.next_msg() {
                    Ok(Some(m)) => msgs.push(m),
                    Ok(None) => break,
                    Err(_) => {
                        o.dead = true;
                        break;
                    }
                }
            }
            lost = o.dead;
        }
        for m in msgs {
            hd.handle(m);
            if hd.owner.is_none() {
                break;
            }
        }
        if let Some(o) = hd.owner.as_mut() {
            o.flush();
            lost |= o.dead;
        }
        if lost && hd.owner.is_some() {
            hd.owner = None;
            hd.previous = "crash";
            hd.orphaned_at = Some(Instant::now());
        }
        // Exited terminals whose output is drained stay until RELEASE.
    }
    let _ = std::fs::remove_file(&hd.socket);
    0
}

#[cfg(unix)]
static mut SIGCHLD_READ: RawFd = -1;

#[cfg(unix)]
fn read_conn(c: &mut Conn) {
    let mut buf = [0u8; 64 * 1024];
    loop {
        match c.sock.read(&mut buf) {
            Ok(0) => {
                c.dead = true;
                return;
            }
            Ok(n) => c.dec.push(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                c.dead = true;
                return;
            }
        }
    }
}

#[cfg(unix)]
fn env_ms(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn sockets_are_private_and_peers_are_checked() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rgh-sock-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("t.sock");
        let _ = std::fs::remove_file(&p);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        super::make_socket_private(&p);
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let c = std::os::unix::net::UnixStream::connect(&p).unwrap();
        let (s, _) = l.accept().unwrap();
        assert!(super::peer_is_same_user(s.as_raw_fd()));
        assert!(super::peer_is_same_user(c.as_raw_fd()));
        assert!(!super::peer_is_same_user(-1), "no socket, no trust");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn random_bytes_come_from_the_os() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        super::try_random(&mut a).expect("the OS gives random bytes");
        super::try_random(&mut b).expect("the OS gives random bytes");
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 32]);
    }
}
