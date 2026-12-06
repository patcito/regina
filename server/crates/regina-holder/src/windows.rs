//! The holder on Windows (`regina-core hold --socket \\.\pipe\...`).
//!
//! The protocol and the rules are the Unix holder's (COMPAT H1, H2); the
//! machinery differs: a pipe listener instead of a Unix socket, ConPTY
//! instead of PTYs, a job object per terminal instead of process groups, and
//! threads feeding one event loop instead of `poll`. Windows has no signals,
//! so SIGNAL 2 types Ctrl+C and any other ends the terminal's job; FOREGROUND
//! answers -1 and the termios flags are always 0 (no line discipline).

use crate::conpty::{self, Pty};
use crate::pipe::{Listener, PipeStream};
use regina_proto::holder::{self as h, Msg};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

/// A core that stops reading this far behind makes the holder stop reading consoles.
const BACKLOG: usize = 4 << 20;

/// Random bytes from the OS; false when it has none to give.
pub fn random(buf: &mut [u8]) -> bool {
    buf.chunks_mut(u32::MAX as usize)
        .all(|c| unsafe { BCryptGenRandom(std::ptr::null_mut(), c.as_mut_ptr(), c.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } >= 0)
}

enum Ev {
    Accepted(PipeStream),
    Data(u64, Vec<u8>),
    Gone(u64),
    Output(u32, u64, Vec<u8>),
    /// The console's output ended and the program with it (exit code).
    Ended(u32, u64, u32),
}

/// Pauses every console reader while the owner is backlogged.
#[derive(Default)]
struct Gate {
    paused: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn set(&self, paused: bool) {
        let mut p = self.paused.lock().unwrap();
        if *p != paused {
            *p = paused;
            self.cv.notify_all();
        }
    }
    fn wait_open(&self) {
        let mut p = self.paused.lock().unwrap();
        while *p {
            p = self.cv.wait(p).unwrap();
        }
    }
}

struct Term {
    serial: u64,
    pty: Arc<Pty>,
    input: Sender<Vec<u8>>,
    cols: u16,
    rows: u16,
    /// (code, signal) once ended.
    exit: Option<(Option<i32>, Option<i32>)>,
    exit_told: bool,
    /// The signal this holder ended it with (reported instead of the code).
    killed: Option<i32>,
    tail: VecDeque<u8>,
    raw_offset: u64,
    total: u64,
    saved_offset: u64,
}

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

    fn kill(&mut self, sig: i32) {
        if self.exit.is_none() && self.killed.is_none() {
            self.killed = Some(sig);
            self.pty.terminate(128 + sig as u32);
        }
    }
}

enum Out {
    Bytes(Vec<u8>),
    Flush(SyncSender<()>),
}

struct Conn {
    id: u64,
    stream: PipeStream,
    out: Sender<Out>,
    queued: Arc<AtomicUsize>,
    dec: h::Decoder,
    hello: bool,
}

impl Conn {
    fn new(id: u64, stream: PipeStream, events: Sender<Ev>) -> Conn {
        let (out, rx) = mpsc::channel::<Out>();
        let queued = Arc::new(AtomicUsize::new(0));
        let (w, q, ev) = (stream.clone(), queued.clone(), events.clone());
        std::thread::spawn(move || {
            for o in rx {
                match o {
                    Out::Bytes(b) => {
                        let ok = (&w).write_all(&b).is_ok();
                        q.fetch_sub(b.len(), Ordering::SeqCst);
                        if !ok {
                            let _ = ev.send(Ev::Gone(id));
                            return;
                        }
                    }
                    Out::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        let r = stream.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match (&r).read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = events.send(Ev::Gone(id));
                        return;
                    }
                    Ok(n) => {
                        if events.send(Ev::Data(id, buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Conn { id, stream, out, queued, dec: h::Decoder::default(), hello: false }
    }

    fn send(&mut self, kind: u8, terminal: u32, payload: &[u8]) {
        let msg = h::encode(kind, terminal, payload);
        self.queued.fetch_add(msg.len(), Ordering::SeqCst);
        let _ = self.out.send(Out::Bytes(msg));
    }

    fn backlog(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// Waits (up to `wait`) for what was sent to be written.
    fn flush(&self, wait: Duration) {
        let (tx, rx) = mpsc::sync_channel(1);
        if self.out.send(Out::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(wait);
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Unblocks this connection's reader.
        self.stream.disconnect();
    }
}

struct Holder {
    instance: String,
    build: String,
    exe: PathBuf,
    events: Sender<Ev>,
    gate: Arc<Gate>,
    terms: BTreeMap<u32, Term>,
    next_serial: u64,
    owner: Option<Conn>,
    pending: Vec<Conn>,
    previous: &'static str,
    draining: bool,
    orphaned_at: Option<Instant>,
    next_serve: Option<Instant>,
    serve_backoff: Duration,
    shutdown: bool,
}

fn json_payload(m: &Msg) -> Value {
    serde_json::from_slice(&m.payload).unwrap_or(Value::Null)
}

impl Holder {
    fn welcome(&self) -> Vec<u8> {
        let terminals: Vec<Value> = self
            .terms
            .iter()
            .map(|(id, t)| {
                json!({
                    "id": id, "pid": t.pty.pid, "cols": t.cols, "rows": t.rows,
                    "exit": t.exit.map(|(c, s)| json!({"code": c, "signal": s})),
                    "raw_offset": t.raw_offset, "saved_offset": t.saved_offset, "termios_flags": 0,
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
        if self.owner.take().is_some() {
            self.previous = "crash";
        }
        c.send(h::WELCOME, 0, &self.welcome());
        for (id, t) in &mut self.terms {
            let (a, b) = t.tail.as_slices();
            let mut tail = Vec::with_capacity(t.tail.len());
            tail.extend_from_slice(a);
            tail.extend_from_slice(b);
            c.send(h::TAIL, *id, &tail);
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
                if let Some(t) = self.terms.get(&m.terminal)
                    && t.exit.is_none()
                {
                    let _ = t.input.send(m.payload);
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
                        t.pty.resize(cols, rows);
                    }
                }
            }
            h::SIGNAL => {
                let sig = json_payload(&m)["signal"].as_i64().unwrap_or(15) as i32;
                if let Some(t) = self.terms.get_mut(&m.terminal)
                    && t.exit.is_none()
                {
                    if sig == h::SIGINT {
                        let _ = t.input.send(vec![0x03]);
                    } else {
                        t.kill(sig);
                    }
                }
            }
            h::RELEASE => {
                if let Some(mut t) = self.terms.remove(&m.terminal) {
                    t.kill(h::SIGHUP);
                    close_later(t.pty);
                }
            }
            h::GOODBYE => {
                let how: String = serde_json::from_slice(&m.payload).unwrap_or_default();
                if how == "shutdown" {
                    for t in self.terms.values_mut() {
                        t.kill(h::SIGKILL);
                    }
                    self.shutdown = true;
                } else {
                    for t in self.terms.values_mut() {
                        t.saved_offset = t.total;
                    }
                    self.previous = "handover";
                }
                self.send(h::BYE, 0, b"");
                if let Some(o) = self.owner.take() {
                    o.flush(Duration::from_secs(5));
                }
                self.orphaned_at = Some(Instant::now());
            }
            h::FOREGROUND => self.send(h::FOREGROUND_IS, m.terminal, br#"{"pgid":-1}"#),
            h::DRAIN => self.draining = true,
            _ => {}
        }
    }

    fn spawn(&mut self, m: Msg) {
        let id = m.terminal;
        if let Some(t) = self.terms.get(&id) {
            let pid = t.pty.pid;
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
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\".into());
        let cwd = v["cwd"].as_str().filter(|c| !c.is_empty()).map(String::from).unwrap_or(home);
        let cols = v["cols"].as_u64().unwrap_or(80) as u16;
        let rows = v["rows"].as_u64().unwrap_or(24) as u16;
        match conpty::spawn(&argv, &env, &cwd, cols, rows) {
            Ok((pty, ends)) => {
                let serial = self.next_serial;
                self.next_serial += 1;
                let pty = Arc::new(pty);
                let input = start_io(id, serial, &pty, ends, self.events.clone(), self.gate.clone());
                let mut reply = json!({"pid": pty.pid});
                if let Some(host) = v["login"]["host"].as_str() {
                    reply["login"] = json!({"host": host, "line": "", "written": false, "reason": "Windows keeps no login records"});
                }
                self.terms.insert(
                    id,
                    Term {
                        serial,
                        pty,
                        input,
                        cols,
                        rows,
                        exit: None,
                        exit_told: false,
                        killed: None,
                        tail: VecDeque::new(),
                        raw_offset: 0,
                        total: 0,
                        saved_offset: 0,
                    },
                );
                self.send(h::SPAWNED, id, &serde_json::to_vec(&reply).unwrap());
                self.send(h::TERMIOS, id, &[0]);
            }
            Err(e) => self.send(h::SPAWN_FAILED, id, &serde_json::to_vec(&json!({"error": e.to_string()})).unwrap()),
        }
    }

    fn output(&mut self, id: u32, serial: u64, bytes: Vec<u8>) {
        let Some(t) = self.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
        t.push_output(&bytes);
        if let Some(o) = self.owner.as_mut() {
            o.send(h::OUTPUT, id, &bytes);
        }
    }

    fn ended(&mut self, id: u32, serial: u64, code: u32) {
        let Some(t) = self.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
        t.exit = Some(match t.killed {
            Some(sig) => (None, Some(sig)),
            None => (Some(code as i32), None),
        });
        t.exit_told = false;
        self.tell_exits();
    }

    fn tell_exits(&mut self) {
        if self.owner.is_none() {
            return;
        }
        let mut told = Vec::new();
        for (id, t) in &mut self.terms {
            if let Some((code, signal)) = t.exit
                && !t.exit_told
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
        if let Err(e) = spawn_detached(&self.exe, &["serve"]) {
            eprintln!("holder: cannot start a core ({}): {e}", self.exe.display());
        }
    }

    fn live_terms(&self) -> usize {
        self.terms.values().filter(|t| t.exit.is_none()).count()
    }

    fn on_data(&mut self, conn: u64, bytes: &[u8]) {
        if let Some(o) = self.owner.as_mut().filter(|o| o.id == conn) {
            o.dec.push(bytes);
            let mut msgs = Vec::new();
            let mut broken = false;
            loop {
                match o.dec.next_msg() {
                    Ok(Some(m)) => msgs.push(m),
                    Ok(None) => break,
                    Err(_) => {
                        broken = true;
                        break;
                    }
                }
            }
            for m in msgs {
                self.handle(m);
                if self.owner.as_ref().is_none_or(|o| o.id != conn) {
                    return;
                }
            }
            if broken {
                self.lose_owner();
            }
            return;
        }
        let Some(i) = self.pending.iter().position(|c| c.id == conn) else { return };
        let c = &mut self.pending[i];
        c.dec.push(bytes);
        while let Ok(Some(m)) = c.dec.next_msg() {
            if m.kind == h::HELLO {
                c.hello = true;
                break;
            }
        }
        if c.hello {
            let c = self.pending.remove(i);
            self.adopt(c);
        }
    }

    fn on_gone(&mut self, conn: u64) {
        if self.owner.as_ref().is_some_and(|o| o.id == conn) {
            self.lose_owner();
        }
        self.pending.retain(|c| c.id != conn);
    }

    fn lose_owner(&mut self) {
        if self.owner.take().is_some() {
            self.previous = "crash";
            self.orphaned_at = Some(Instant::now());
        }
    }
}

/// Closes a terminal's console off the event loop (closing waits for its
/// output to drain on older Windows).
fn close_later(pty: Arc<Pty>) {
    std::thread::spawn(move || pty.close_console());
}

/// The threads of one terminal: input writer, output reader, exit watcher.
fn start_io(id: u32, serial: u64, pty: &Arc<Pty>, ends: conpty::Ends, events: Sender<Ev>, gate: Arc<Gate>) -> Sender<Vec<u8>> {
    let (input, rx) = mpsc::channel::<Vec<u8>>();
    let w = std::fs::File::from(ends.input);
    std::thread::spawn(move || {
        let mut w = w;
        for b in rx {
            if w.write_all(&b).is_err() {
                return;
            }
        }
    });
    // The program's end closes the console, whose output then ends.
    let p = pty.clone();
    std::thread::spawn(move || {
        p.wait();
        p.close_console();
    });
    let p = pty.clone();
    let out: OwnedHandle = ends.output;
    std::thread::spawn(move || {
        let mut r = std::fs::File::from(out);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            gate.wait_open();
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if events.send(Ev::Output(id, serial, buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let code = p.wait();
        let _ = events.send(Ev::Ended(id, serial, code));
    });
    input
}

/// Starts `exe args` outside this process's console and job, so it lives on.
pub(crate) fn spawn_detached(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let run = |flags: u32| {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .env("REGINA_RUNTIME", "1")
            .creation_flags(flags);
        cmd.spawn()
    };
    // A job that forbids breaking away refuses the flag: then stay in it.
    let child = run(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| run(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW))?;
    drop(child);
    Ok(())
}

fn env_ms(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Runs the holder until it has nothing left to hold. Returns the exit code.
pub fn run(socket: &Path) -> i32 {
    let mut listener = match Listener::bind(socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("holder: cannot listen at {}: {e}", socket.display());
            return 1;
        }
    };
    let (events, rx): (Sender<Ev>, Receiver<Ev>) = mpsc::channel();
    let accepting = Arc::new(AtomicBool::new(true));
    {
        let (events, accepting) = (events.clone(), accepting.clone());
        std::thread::spawn(move || {
            while accepting.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok(s) => {
                        if events.send(Ev::Accepted(s)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        eprintln!("holder: accept failed: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
    }
    let mut instance = [0u8; 16];
    crate::random(&mut instance);
    let mut hd = Holder {
        instance: regina_proto::direct::hex(&instance),
        build: crate::build_id(),
        exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("regina-core.exe")),
        events: events.clone(),
        gate: Arc::new(Gate::default()),
        terms: BTreeMap::new(),
        next_serial: 1,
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
    let mut next_conn = 1u64;
    loop {
        if hd.shutdown {
            break;
        }
        if hd.owner.is_none() && hd.terms.is_empty() && hd.pending.is_empty() && hd.orphaned_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
            break;
        }
        if hd.draining && hd.terms.is_empty() {
            break;
        }
        if hd.owner.is_none() && hd.live_terms() > 0 {
            let since = *hd.orphaned_at.get_or_insert_with(Instant::now);
            if since.elapsed() >= grace && hd.next_serve.is_none_or(|t| Instant::now() >= t) {
                hd.start_core();
                hd.next_serve = Some(Instant::now() + hd.serve_backoff);
                hd.serve_backoff = (hd.serve_backoff * 2).min(Duration::from_secs(60));
            }
        }
        let timeout = Duration::from_millis(if hd.owner.is_none() { 250 } else { 1000 });
        let first = match rx.recv_timeout(timeout) {
            Ok(ev) => Some(ev),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        // Everything already queued, a bounded batch at a time.
        let batch = first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok()).take(1024));
        for ev in batch {
            match ev {
                Ev::Accepted(s) => {
                    let id = next_conn;
                    next_conn += 1;
                    hd.pending.push(Conn::new(id, s, events.clone()));
                }
                Ev::Data(c, b) => hd.on_data(c, &b),
                Ev::Gone(c) => hd.on_gone(c),
                Ev::Output(id, serial, b) => hd.output(id, serial, b),
                Ev::Ended(id, serial, code) => hd.ended(id, serial, code),
            }
            if hd.shutdown {
                break;
            }
        }
        hd.tell_exits();
        hd.gate.set(hd.owner.as_ref().is_some_and(|o| o.backlog() > BACKLOG));
    }
    accepting.store(false, Ordering::SeqCst);
    // Ending the process ends every job: KILL_ON_JOB_CLOSE (H4).
    for t in hd.terms.values_mut() {
        t.kill(h::SIGKILL);
    }
    0
}
