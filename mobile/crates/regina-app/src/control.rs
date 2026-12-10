//! The control socket and its command line, 0.1.27's `regina-app do / ls /
//! commands / status / check` on `regina-app`: drive a running window from a
//! shell (agents, tests) over `$REGINA_APP_HOME/regina-app.sock`, one JSON line
//! each way. The names, the arguments and the replies are the old ones, so the
//! agent skill (`regina-app --skill`) and scripts written for `regina-app` keep
//! working.
//!
//! Three parts:
//! - [`Hub`], the window's side: the requests wait in its inbox for the app to
//!   run (the same command table as keys.json and the palette), `ls` and
//!   `status` answer from what the app last published.
//! - [`serve`], the socket in front of a hub (Unix).
//! - [`cli`], the client the `regina-app` binary runs.

use crate::commands;
use crate::model::HostConfig;
use crate::pairing::{self, PairingInfo};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Upper bound on pairing input read from stdin or `--file` (room for `rgn pair` output + QR).
const MAX_PAIR_INPUT_BYTES: u64 = 64 * 1024;

/// How long a `do` waits for the window to run it.
const DO_WAIT: Duration = Duration::from_secs(5);

/// The socket: `regina-app.sock` in the app's folder (`$REGINA_APP_HOME`).
pub fn socket_path() -> PathBuf {
    crate::settings_file::app_dir().join("regina-app.sock")
}

/// One command waiting for the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Cmd {
    pub seq: u64,
    pub name: String,
    pub args: Value,
}

#[derive(Default)]
struct Inner {
    next: u64,
    inbox: VecDeque<Cmd>,
    done: HashMap<u64, Value>,
    ls: Option<Value>,
    status: Option<Value>,
}

/// The window's end of the control socket.
#[derive(Default)]
pub struct Hub {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// How long a `do` waits (zero: the default).
    wait: Duration,
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        Arc::new(Hub::default())
    }

    /// A hub whose `do` gives up after `wait` (tests).
    pub fn with_wait(wait: Duration) -> Arc<Hub> {
        Arc::new(Hub { wait, ..Hub::default() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A command put back at the front of the inbox (the window takes one at a time).
    pub fn requeue(&self, cmd: Cmd) {
        self.lock().inbox.push_front(cmd);
    }

    /// The commands that arrived since the last call, in order.
    pub fn take(&self) -> Vec<Cmd> {
        self.lock().inbox.drain(..).collect()
    }

    /// What `seq` came to: the reply its caller is waiting for.
    pub fn ack(&self, seq: u64, reply: Value) {
        self.lock().done.insert(seq, reply);
        self.changed.notify_all();
    }

    /// What `ls` and `status` answer from now on.
    pub fn publish(&self, ls: Value, status: Value) {
        let mut inner = self.lock();
        inner.ls = Some(ls);
        inner.status = Some(status);
    }

    /// Whether anyone is waiting for the window (so it need not publish for nobody).
    pub fn pending(&self) -> bool {
        !self.lock().inbox.is_empty()
    }

    /// One request, as the socket hands it over.
    pub fn handle(&self, cmd: &Value) -> Value {
        if let Some(name) = cmd.get("do").and_then(Value::as_str) {
            return self.run(name, cmd.get("args").cloned().unwrap_or(Value::Null));
        }
        if cmd.get("commands").is_some() {
            return listing();
        }
        // A second launch asks the first to come forward: the window is the host's, it is there.
        if cmd.get("raise").is_some() {
            return json!({ "ok": true });
        }
        if cmd.get("ls").is_some() {
            return self.lock().ls.clone().unwrap_or_else(|| json!({ "error": "the window has not drawn yet" }));
        }
        if cmd.get("status").is_some() {
            return self.lock().status.clone().unwrap_or_else(|| json!({ "error": "the window has not drawn yet" }));
        }
        if cmd.get("hosts").is_some() {
            return self.run_raw("hosts.list", Value::Null);
        }
        if let Some(pair) = cmd.get("pair") {
            let Some(info_val) = pair.get("info") else {
                return json!({ "error": "pair: missing info" });
            };
            if serde_json::from_value::<PairingInfo>(info_val.clone()).is_err() {
                return json!({ "error": "pair: invalid pairing info" });
            }
            return self.run_raw("hosts.pair", pair.clone());
        }
        if let Some(remove) = cmd.get("remove_host") {
            let target = remove.get("target").and_then(Value::as_str).map(str::trim).unwrap_or("");
            if target.is_empty() {
                return json!({ "error": "remove_host: missing target" });
            }
            return self.run_raw("hosts.remove", json!({ "target": target }));
        }
        if cmd.get("shot").is_some() {
            return json!({ "error": "shot is not available in the Exact app: its window is the host's, use the compositor's screenshot (grim, spectacle) or the OS's" });
        }
        json!({ "error": "expected { do }, { ls }, { commands }, { status }, { hosts }, { pair } or { remove_host }" })
    }

    /// Checks a command against the table, hands it to the window and waits for its answer.
    fn run(&self, name: &str, args: Value) -> Value {
        if let Err(e) = check_do(name, &args) {
            return json!({ "error": e });
        }
        self.run_raw(name, args)
    }

    /// Hands an internal or pre-validated command to the window and waits for its answer.
    fn run_raw(&self, name: &str, args: Value) -> Value {
        let seq = {
            let mut inner = self.lock();
            inner.next += 1;
            let seq = inner.next;
            inner.inbox.push_back(Cmd { seq, name: name.to_string(), args });
            seq
        };
        let end = Instant::now() + if self.wait.is_zero() { DO_WAIT } else { self.wait };
        let mut inner = self.lock();
        loop {
            if let Some(reply) = inner.done.remove(&seq) {
                return reply;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // Never run late: a command nobody is waiting for any more is dropped.
                inner.inbox.retain(|c| c.seq != seq);
                return json!({ "error": "the window did not answer" });
            }
            inner = self.changed.wait_timeout(inner, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// A command the table knows, that runs, with arguments it has and its required ones.
/// Commands from a script never open a dialog for a missing argument.
pub fn check_do(name: &str, args: &Value) -> Result<(), String> {
    let Some(c) = commands::find(name) else {
        return Err(format!("unknown command {name:?}: `regina-app commands` lists them"));
    };
    if !commands::ready(name) {
        return Err(format!("{name} is not available in the Exact app (it is listed so keys.json that names it still loads)"));
    }
    commands::validate_args(c, args)?;
    if let Some(a) = commands::missing(c, args) {
        return Err(format!("{name}: missing required argument {a}"));
    }
    Ok(())
}

/// `commands`: the table, with whether the Exact app runs each.
pub fn listing() -> Value {
    let Value::Array(mut all) = commands::listing() else { return Value::Null };
    for c in &mut all {
        let ready = c.get("name").and_then(Value::as_str).is_some_and(commands::ready);
        c["ready"] = json!(ready);
    }
    Value::Array(all)
}

/// A command's arguments as the one string a key binding gives (`space.select:2`):
/// the first argument present, in the order the table lists them. More than one is
/// not something a key can say, and the caller decides whether that is an error.
pub fn single_arg(name: &str, args: &Value) -> (String, usize) {
    let Some(c) = commands::find(name) else { return (String::new(), 0) };
    let Some(obj) = args.as_object() else { return (String::new(), 0) };
    let given: Vec<&str> = c.args.iter().map(|a| a.name).filter(|n| obj.get(*n).is_some_and(|v| !v.is_null())).collect();
    let text = given.first().and_then(|n| obj.get(*n)).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
    (text, given.len())
}

// ---- the socket ------------------------------------------------------------

/// Serves `hub` on `path`. A live socket there means another window owns this home.
#[cfg(unix)]
pub fn serve(path: &Path, hub: Arc<Hub>) -> Result<(), String> {
    use std::os::unix::net::{UnixListener, UnixStream};
    if UnixStream::connect(path).is_ok() {
        return Err(format!("another Regina is serving {}; `regina-app do` goes there", path.display()));
    }
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = UnixListener::bind(path).map_err(|e| format!("cannot serve {}: {e}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    std::thread::Builder::new()
        .name("regina-control".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let hub = hub.clone();
                std::thread::spawn(move || answer(stream, &hub));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(unix))]
pub fn serve(_path: &Path, _hub: Arc<Hub>) -> Result<(), String> {
    Err("the control socket is Unix only for now".into())
}

#[cfg(unix)]
fn answer(stream: std::os::unix::net::UnixStream, hub: &Hub) {
    let mut line = String::new();
    if BufReader::new(&stream).take(1 << 20).read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(cmd) => hub.handle(&cmd),
        Err(e) => json!({ "error": format!("bad request: {e}") }),
    };
    let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
}

// ---- the client --------------------------------------------------------------

const USAGE: &str = "\
usage: regina-app <command> [args]

  pair [--file <path>] [--yes] [--replace] [--json]
                          pair a host from a regina://pair?... link read on stdin (or --file);
                          never pass the link on the command line (it carries the host token)
  hosts [list] [--json]   list paired hosts (id, name, address, fingerprint)
  hosts remove <name-or-id> [--json]
                          remove a paired host
  ls                      spaces, their tabs and terminals, in the open window
  do <command> [args]     run a command: --name api --argv '[\"pi\"]', or one JSON object
  commands                every command, its arguments, what it does, and whether the Exact app runs it
  status                  what the window shows, and any errors
  check [path]            read keys.json, settings.json and the other files of the app's folder (or one file) and say what is wrong
  --skill                 the Agent Skill: driving the window, and where rgn fits
  --version               show version

Home: ~/.config/regina-app (REGINA_APP_HOME picks another).";

const PAIR_USAGE: &str = "\
usage: regina-app pair [--file <path>] [--yes] [--replace] [--json]

Reads a regina://pair?... link (or full `rgn pair` output) from stdin by default,
or from --file <path>. Keep the link out of argv so the host token stays out of
process listings.

  -f, --file <path>   read the pairing link from a file instead of stdin
  -y, --yes           skip the interactive host and fingerprint confirmation prompt
  --replace           replace the pinned certificate if this host's certificate changed
  --json              print the result as JSON";

const HOSTS_USAGE: &str = "\
usage: regina-app hosts [list] [--json]
       regina-app hosts remove <name-or-id> [--json]

  list (default)            list paired hosts with id, name, address and fingerprint
  remove <name-or-id>       remove a paired host by id or name
  --json                    print the result as JSON";

/// The agent skill text.
pub const SKILL: &str = include_str!("../SKILL.md");

/// `regina-app <args>`; returns the exit code. Output goes to `out`, problems to `err`.
pub fn cli(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    cli_in(args, &crate::settings_file::app_dir(), out, err)
}

/// [`cli`] on a given app folder (its socket is in it), with empty non-interactive stdin.
pub fn cli_in(args: &[String], dir: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut empty = Cursor::new(Vec::<u8>::new());
    cli_in_io(args, dir, &mut empty, false, None, out, err)
}

/// [`cli_in`] with explicit input streams for pairing and interactive confirmation.
///
/// - `stdin`: link input when `pair` is called without `--file`.
/// - `stdin_is_tty`: whether `stdin` is an interactive terminal (when true, `pair` prompts
///   for the link and reads confirmation from `stdin` if `confirm` is `None`).
/// - `confirm`: optional separate stream for the `[y/N]` confirmation prompt (e.g. `/dev/tty`
///   when `stdin` is piped). When `None` and `!stdin_is_tty`, confirmation requires `--yes`.
pub fn cli_in_io(
    args: &[String],
    dir: &Path,
    stdin: &mut dyn BufRead,
    stdin_is_tty: bool,
    confirm: Option<&mut dyn BufRead>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut fail = |message: &str| {
        let _ = writeln!(err, "regina-app: {message}");
        2
    };
    let cmd = match args {
        [] => return fail(USAGE),
        [v] if v == "--help" || v == "-h" || v == "help" => {
            let _ = writeln!(out, "{USAGE}");
            return 0;
        }
        [v] if v == "--version" || v == "-V" => {
            let _ = writeln!(out, "regina-app {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        [v] if v == "--skill" => {
            let _ = write!(out, "{SKILL}");
            return 0;
        }
        [v] if v == "commands" => {
            let _ = writeln!(out, "{}", serde_json::to_string_pretty(&listing()).unwrap_or_default());
            return 0;
        }
        [v, rest @ ..] if v == "pair" => {
            return run_pair(rest, dir, stdin, stdin_is_tty, confirm, out, err);
        }
        [v, rest @ ..] if v == "hosts" || v == "host" => {
            return run_hosts(rest, dir, out, err);
        }
        [v, rest @ ..] if v == "check" && rest.len() <= 1 => {
            let problems = check(dir, rest.first().map(Path::new));
            if problems.is_empty() {
                let _ = writeln!(out, "check passed: {}", rest.first().map(String::as_str).map(str::to_string).unwrap_or_else(|| dir.display().to_string()));
                return 0;
            }
            for p in &problems {
                let _ = writeln!(err, "regina-app check: {p}");
            }
            return 1;
        }
        [v] if v == "status" => json!({ "status": true }),
        [v] if v == "ls" => json!({ "ls": true }),
        [v, rest @ ..] if v == "shot" && rest.len() <= 1 => json!({ "shot": rest.first().cloned().unwrap_or_else(|| "regina-shot.png".into()) }),
        [v, message] if v == "feedback" => json!({ "do": "app.feedback", "args": { "message": message, "from": "agent" } }),
        [v, command, rest @ ..] if v == "do" => match parse_args(rest) {
            Ok(a) => json!({ "do": command, "args": a }),
            Err(e) => return fail(&e),
        },
        _ => return fail(USAGE),
    };
    let path = dir.join("regina-app.sock");
    let reply = match send(&path, &cmd) {
        Ok(r) => r,
        Err(e) => return fail(&format!("no Regina window at {}: {e}", path.display())),
    };
    let _ = writeln!(out, "{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
    i32::from(reply.get("error").is_some())
}

/// Extracts a `regina://pair?...` (or `/pair?...`) link from raw text (either a bare link
/// or multi-line `rgn pair` output), falling back to the trimmed text.
pub fn extract_pairing_link(raw: &str) -> String {
    for token in raw.split_whitespace() {
        let cleaned = token.trim_matches(|c| matches!(c, '\'' | '"' | '<' | '>'));
        if cleaned.starts_with("regina://pair?") || cleaned.starts_with("/pair?") {
            return cleaned.to_string();
        }
    }
    raw.trim().to_string()
}

fn read_capped(reader: &mut dyn Read) -> Result<String, String> {
    let mut buf = Vec::new();
    reader
        .take(MAX_PAIR_INPUT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("could not read pairing input: {e}"))?;
    if buf.len() as u64 > MAX_PAIR_INPUT_BYTES {
        return Err("pairing input is too large".into());
    }
    String::from_utf8(buf).map_err(|_| "pairing input is not valid UTF-8".into())
}

fn run_pair(
    args: &[String],
    dir: &Path,
    stdin: &mut dyn BufRead,
    stdin_is_tty: bool,
    confirm: Option<&mut dyn BufRead>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut file: Option<PathBuf> = None;
    let mut yes = false;
    let mut replace = false;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" | "help" => {
                let _ = writeln!(out, "{PAIR_USAGE}");
                return 0;
            }
            "--yes" | "-y" => yes = true,
            "--replace" => replace = true,
            "--json" => as_json = true,
            "--file" | "-f" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    let _ = writeln!(err, "regina-app pair: --file needs a path");
                    return 2;
                };
                file = Some(PathBuf::from(p));
            }
            "-" => {}
            other => {
                if other.starts_with("regina://") || other.starts_with("/pair?") || other.contains("tok=") {
                    let _ = writeln!(
                        err,
                        "regina-app pair: refusing pairing link on the command line (the token would be visible in process listings); pipe it to stdin or pass --file <path>"
                    );
                } else {
                    let _ = writeln!(err, "regina-app pair: unexpected argument {other:?}\n\n{PAIR_USAGE}");
                }
                return 2;
            }
        }
        i += 1;
    }

    let raw = match &file {
        Some(path) => match std::fs::File::open(path) {
            Ok(mut f) => match read_capped(&mut f) {
                Ok(s) => s,
                Err(e) => {
                    let _ = writeln!(err, "regina-app pair: {}: {e}", path.display());
                    return 2;
                }
            },
            Err(e) => {
                let _ = writeln!(err, "regina-app pair: cannot open {}: {e}", path.display());
                return 2;
            }
        },
        None => {
            if stdin_is_tty {
                let _ = write!(err, "Paste pairing link: ");
                let _ = err.flush();
                let mut line = String::new();
                if let Err(e) = stdin.read_line(&mut line) {
                    let _ = writeln!(err, "regina-app pair: could not read stdin: {e}");
                    return 2;
                }
                line
            } else {
                match read_capped(stdin) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = writeln!(err, "regina-app pair: {e}");
                        return 2;
                    }
                }
            }
        }
    };

    let link = extract_pairing_link(&raw);
    if link.is_empty() {
        let _ = writeln!(err, "regina-app pair: no pairing link provided; pipe a regina://pair?... link on stdin or pass --file <path>");
        return 2;
    }

    let info = match pairing::parse_payload(&link) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err, "regina-app pair: {e}");
            return 2;
        }
    };

    let endpoint = HostConfig { address: info.address.clone(), port: info.port, ..Default::default() }.endpoint();
    let fp = pairing::display_fingerprint(&info.cert_sha256);

    if !yes {
        let _ = writeln!(err, "Host:        {}", info.name);
        let _ = writeln!(err, "Address:     {endpoint}");
        let mut fp_lines = fp.lines();
        if let Some(first) = fp_lines.next() {
            let _ = writeln!(err, "Fingerprint: {first}");
            for rest in fp_lines {
                let _ = writeln!(err, "             {rest}");
            }
        }
        if !info.core_id.is_empty() {
            let _ = writeln!(err, "Core ID:     {}", info.core_id);
        }
        let reader: Option<&mut dyn BufRead> = match confirm {
            Some(r) => Some(r),
            None if file.is_some() || stdin_is_tty => Some(stdin),
            None => None,
        };
        let Some(reader) = reader else {
            let _ = writeln!(err, "regina-app pair: cannot prompt for confirmation non-interactively; re-run with --yes to confirm");
            return 2;
        };
        let _ = write!(err, "Pair this host? [y/N] ");
        let _ = err.flush();
        let mut answer = String::new();
        if reader.read_line(&mut answer).is_err() {
            let _ = writeln!(err, "Cancelled.");
            return 1;
        }
        let accepted = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !accepted {
            let _ = writeln!(err, "Cancelled.");
            return 1;
        }
    }

    let path = dir.join("regina-app.sock");
    let reply = match send(&path, &json!({ "pair": { "info": info, "replace": replace } })) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "regina-app pair: no Regina window at {}: {e}", path.display());
            return 2;
        }
    };
    if as_json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
        return i32::from(reply.get("error").is_some());
    }
    if let Some(e) = reply.get("error").and_then(Value::as_str) {
        let _ = writeln!(err, "regina-app pair: {e}");
        return 1;
    }
    let id = reply.get("id").and_then(Value::as_str).unwrap_or("");
    let name = reply.get("name").and_then(Value::as_str).unwrap_or(&info.name);
    let addr = reply.get("address").and_then(Value::as_str).unwrap_or(&endpoint);
    let verb = match reply.get("outcome").and_then(Value::as_str) {
        Some("updated") => "Updated",
        Some("unchanged") => "Already paired",
        _ => "Paired",
    };
    let _ = writeln!(out, "{verb} {name} ({id}) at {addr}");
    0
}

fn run_hosts(args: &[String], dir: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut as_json = false;
    let mut positional: Vec<&str> = Vec::new();
    for a in args {
        match a.as_str() {
            "--help" | "-h" | "help" => {
                let _ = writeln!(out, "{HOSTS_USAGE}");
                return 0;
            }
            "--json" => as_json = true,
            other if other.starts_with('-') => {
                let _ = writeln!(err, "regina-app hosts: unknown flag {other:?}\n\n{HOSTS_USAGE}");
                return 2;
            }
            other => positional.push(other),
        }
    }

    let path = dir.join("regina-app.sock");
    match positional.as_slice() {
        [] | ["list"] | ["ls"] => {
            let reply = match send(&path, &json!({ "hosts": true })) {
                Ok(r) => r,
                Err(e) => {
                    let _ = writeln!(err, "regina-app hosts: no Regina window at {}: {e}", path.display());
                    return 2;
                }
            };
            if as_json {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
                return i32::from(reply.get("error").is_some());
            }
            if let Some(e) = reply.get("error").and_then(Value::as_str) {
                let _ = writeln!(err, "regina-app hosts: {e}");
                return 1;
            }
            let hosts = reply.get("hosts").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            if hosts.is_empty() {
                let _ = writeln!(out, "No paired hosts.");
                return 0;
            }
            for h in hosts {
                let id = h.get("id").and_then(Value::as_str).unwrap_or("");
                let name = h.get("name").and_then(Value::as_str).unwrap_or("");
                let address = h.get("address").and_then(Value::as_str).unwrap_or("");
                let state = h.get("state").and_then(Value::as_str).unwrap_or("");
                let fp = h.get("fingerprint").and_then(Value::as_str).unwrap_or("").replace('\n', " ");
                let _ = writeln!(out, "{id}\t{name}\t{address}\t{state}\t{fp}");
            }
            0
        }
        ["remove" | "rm", target] => {
            let reply = match send(&path, &json!({ "remove_host": { "target": target } })) {
                Ok(r) => r,
                Err(e) => {
                    let _ = writeln!(err, "regina-app hosts: no Regina window at {}: {e}", path.display());
                    return 2;
                }
            };
            if as_json {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
                return i32::from(reply.get("error").is_some());
            }
            if let Some(e) = reply.get("error").and_then(Value::as_str) {
                let _ = writeln!(err, "regina-app hosts: {e}");
                return 1;
            }
            let id = reply.get("id").and_then(Value::as_str).unwrap_or("");
            let name = reply.get("name").and_then(Value::as_str).unwrap_or("");
            let _ = writeln!(out, "Removed {name} ({id})");
            0
        }
        _ => {
            let _ = writeln!(err, "regina-app hosts: {HOSTS_USAGE}");
            2
        }
    }
}

/// One request to the socket at `path`, and its reply.
#[cfg(unix)]
pub fn send(path: &Path, cmd: &Value) -> Result<Value, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(35)));
    stream.write_all(format!("{cmd}\n").as_bytes()).map_err(|_| "the window hung up".to_string())?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).map_err(|_| "the window hung up".to_string())?;
    Ok(serde_json::from_str(&line).unwrap_or(Value::Null))
}

#[cfg(not(unix))]
pub fn send(_path: &Path, _cmd: &Value) -> Result<Value, String> {
    Err("the control socket is Unix only for now".into())
}

/// `--name api --argv '["pi"]'` (values that parse as JSON are JSON), or one JSON object.
pub fn parse_args(rest: &[String]) -> Result<Value, String> {
    match rest {
        [] => Ok(Value::Null),
        [raw] if raw.trim_start().starts_with('{') => serde_json::from_str(raw).map_err(|e| format!("args are not JSON: {e}")),
        _ => {
            let mut out = serde_json::Map::new();
            let mut it = rest.iter();
            while let Some(flag) = it.next() {
                let key = flag.strip_prefix("--").ok_or_else(|| format!("expected --<arg>, got {flag:?}"))?;
                let value = it.next().ok_or_else(|| format!("--{key} needs a value"))?;
                let v = serde_json::from_str::<Value>(value).ok().filter(|v| !v.is_string()).unwrap_or_else(|| Value::String(value.clone()));
                out.insert(key.to_owned(), v);
            }
            Ok(Value::Object(out))
        }
    }
}

// ---- check -------------------------------------------------------------------

/// What is wrong with the app's files: keys.json (every binding), settings.json,
/// and the JSON files of the folders the app reads. Reads only, never writes.
/// `only`: one file, or a folder, instead of the whole home.
pub fn check(home: &Path, only: Option<&Path>) -> Vec<String> {
    let mut problems = Vec::new();
    let json_file = |path: &Path, problems: &mut Vec<String>| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        match std::fs::read_to_string(path) {
            Err(e) => problems.push(format!("{}: {e}", path.display())),
            Ok(text) if name == "keys.json" => {
                for p in crate::keymap::Keymap::parse(&text).problems {
                    problems.push(format!("{}: {p}", path.display()));
                }
            }
            Ok(_) if name == "settings.json" => {}
            Ok(text) => {
                if let Err(e) = serde_json::from_str::<Value>(&text) {
                    problems.push(format!("{}: {e}", path.display()));
                }
            }
        }
    };
    match only {
        Some(p) if p.is_file() => json_file(p, &mut problems),
        Some(p) if !p.exists() => problems.push(format!("{}: no such file or folder", p.display())),
        _ => {
            let root = only.unwrap_or(home);
            for name in ["keys.json", "settings.json", "programs.json"] {
                if root.join(name).exists() {
                    json_file(&root.join(name), &mut problems);
                }
            }
            for folder in ["themes", "layouts"] {
                if let Ok(entries) = std::fs::read_dir(root.join(folder)) {
                    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
                    files.sort();
                    for f in files {
                        json_file(&f, &mut problems);
                    }
                }
            }
            // settings.json is read by the app itself (its own rules: a key of the wrong type counts as absent).
            if let Some(p) = crate::settings_file::load(root).problem.split('\n').find(|p| !p.is_empty()) {
                problems.push(format!("{}: {p}", crate::settings_file::path(root).display()));
            }
        }
    }
    problems.dedup();
    problems
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("regina-control-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn flag_values_that_parse_as_json_are_json() {
        let args: Vec<String> = ["--name", "eng-123", "--focus", "false", "--argv", r#"["claude"]"#].map(String::from).into();
        assert_eq!(parse_args(&args).unwrap(), json!({ "name": "eng-123", "focus": false, "argv": ["claude"] }));
        assert_eq!(parse_args(&[r#"{"direction":"right"}"#.to_string()]).unwrap(), json!({ "direction": "right" }));
        assert!(parse_args(&["name".to_string()]).is_err());
        assert!(parse_args(&["--name".to_string()]).is_err());
    }

    #[test]
    fn a_script_cannot_run_what_the_table_does_not_have_or_what_would_ask_a_question() {
        assert!(check_do("space.new", &json!({"name": "x"})).is_ok());
        assert!(check_do("nope.nope", &Value::Null).unwrap_err().contains("unknown command"));
        assert!(check_do("pane.split", &json!({})).unwrap_err().contains("missing required argument direction"));
        assert!(check_do("space.new", &json!({"typo": 1})).unwrap_err().contains("unknown argument"));
        assert!(check_do("mod.open", &json!({"name": "x"})).unwrap_err().contains("not available"));
    }

    #[test]
    fn the_first_argument_present_is_the_one_a_key_would_give() {
        assert_eq!(single_arg("space.select", &json!({"index": 2})), ("2".into(), 1));
        assert_eq!(single_arg("space.select", &json!({"id": "sp1"})), ("sp1".into(), 1));
        assert_eq!(single_arg("pane.split", &json!({"direction": "right", "pane": "p1"})), ("right".into(), 2));
        assert_eq!(single_arg("space.next", &Value::Null), (String::new(), 0));
    }

    #[test]
    fn a_command_goes_to_the_window_which_answers_and_ls_and_status_are_what_it_published() {
        let dir = scratch("serve");
        let sock = dir.join("regina-app.sock");
        let hub = Hub::new();
        serve(&sock, hub.clone()).unwrap();
        // Nothing drawn yet.
        assert!(send(&sock, &json!({"ls": true})).unwrap().get("error").is_some());
        hub.publish(json!({"spaces": []}), json!({"layout": "main", "errors": []}));
        assert_eq!(send(&sock, &json!({"ls": true})).unwrap(), json!({"spaces": []}));
        assert_eq!(send(&sock, &json!({"status": true})).unwrap()["layout"], "main");
        // The window: takes what arrives and answers it.
        let window = {
            let hub = hub.clone();
            std::thread::spawn(move || loop {
                if let Some(c) = hub.take().into_iter().next() {
                    hub.ack(c.seq, json!({"ok": true, "ran": c.name, "arg": c.args}));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let reply = send(&sock, &json!({"do": "space.new", "args": {"name": "api"}})).unwrap();
        assert_eq!(reply, json!({"ok": true, "ran": "space.new", "arg": {"name": "api"}}));
        window.join().unwrap();
        // A refused command never reaches the window.
        let refused = send(&sock, &json!({"do": "pane.split", "args": {}})).unwrap();
        assert!(refused["error"].as_str().unwrap().contains("direction"));
        assert!(!hub.pending());
        // The table is there with no window.
        let table = send(&sock, &json!({"commands": true})).unwrap();
        assert!(table.as_array().unwrap().iter().any(|c| c["name"] == "space.new" && c["ready"] == true));
        assert!(table.as_array().unwrap().iter().any(|c| c["name"] == "mod.open" && c["ready"] == false));
        // A bad line is answered, not hung up on.
        assert!(send(&sock, &Value::String("x".into())).unwrap()["error"].is_string());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_window_on_the_same_home_does_not_take_the_socket_and_a_stale_one_is_replaced() {
        let dir = scratch("twice");
        let sock = dir.join("regina-app.sock");
        serve(&sock, Hub::new()).unwrap();
        assert!(serve(&sock, Hub::new()).unwrap_err().contains("another Regina"));
        // A socket file nobody listens on (a crash) is replaced.
        let dead = dir.join("dead.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        assert!(dead.exists());
        serve(&dead, Hub::new()).unwrap();
        assert!(send(&dead, &json!({"raise": true})).unwrap()["ok"] == true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_window_that_never_answers_gives_an_error_and_the_command_is_not_left_to_run_late() {
        let hub = Hub::with_wait(Duration::from_millis(300));
        let h2 = hub.clone();
        let t = std::thread::spawn(move || h2.handle(&json!({"do": "space.next"})));
        // Let the wait begin, then see the command.
        let start = Instant::now();
        while !hub.pending() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(hub.pending());
        let reply = t.join().unwrap();
        assert_eq!(reply["error"], "the window did not answer");
        assert!(!hub.pending(), "dropped, not queued for later");
    }

    #[test]
    fn check_names_the_file_and_the_problem_and_never_writes() {
        let home = scratch("check");
        assert!(check(&home, None).is_empty(), "an empty home has nothing wrong");
        assert!(!home.join("keys.json").exists(), "check does not make the default file");
        std::fs::write(home.join("keys.json"), r#"{"global":{"ctrl-x":{"command":"no.such.command"}}}"#).unwrap();
        std::fs::write(home.join("settings.json"), "{ not json").unwrap();
        std::fs::create_dir_all(home.join("themes")).unwrap();
        std::fs::write(home.join("themes/odd.json"), "[1,").unwrap();
        let problems = check(&home, None);
        assert!(problems.iter().any(|p| p.contains("keys.json") && p.contains("no.such.command")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("settings.json")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("odd.json")), "{problems:?}");
        assert!(check(&home, Some(&home.join("themes/odd.json"))).len() == 1);
        assert!(check(&home, Some(&home.join("missing.json")))[0].contains("no such file"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_cli_prints_the_table_offline_and_says_when_there_is_no_window() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli(&["commands".into()], &mut out, &mut err), 0);
        assert!(String::from_utf8(out).unwrap().contains("\"space.new\""));
        let dir = scratch("cli");
        let (mut out, mut err2) = (Vec::new(), Vec::new());
        let code = cli_in(&["ls".into()], &dir, &mut out, &mut err2);
        assert_eq!(code, 2);
        assert!(String::from_utf8(err2).unwrap().contains("no Regina window"));
        assert_eq!(cli(&["bogus".into()], &mut Vec::new(), &mut err), 2);
        let mut out = Vec::new();
        assert_eq!(cli(&["--skill".into()], &mut out, &mut Vec::new()), 0);
        assert!(String::from_utf8(out).unwrap().contains("regina-app"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const TEST_TOKEN: &str = "super-secret-host-token-1234567890";
    const TEST_FP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sample_link() -> String {
        format!("regina://pair?v=1&n=studio&id=core-1&q=studio.example:4433&pin={TEST_FP}&tok={TEST_TOKEN}")
    }

    fn spawn_host_window(hub: Arc<Hub>, stop: Arc<std::sync::atomic::AtomicBool>) -> std::thread::JoinHandle<usize> {
        std::thread::spawn(move || {
            let mut core = crate::core::AppCore::default();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for c in hub.take() {
                    let reply = match c.name.as_str() {
                        "hosts.list" => {
                            let rows = core.host_rows();
                            let hosts: Vec<Value> = core
                                .paired()
                                .iter()
                                .map(|h| {
                                    let state = rows.iter().find(|r| r.id == h.id).map(|r| r.state_kind.as_str()).unwrap_or("offline");
                                    json!({
                                        "id": h.id,
                                        "name": h.name,
                                        "address": h.endpoint(),
                                        "fingerprint": pairing::display_fingerprint(&h.cert_sha256),
                                        "cert_sha256": h.cert_sha256,
                                        "state": state,
                                    })
                                })
                                .collect();
                            json!({ "hosts": hosts })
                        }
                        "hosts.pair" => {
                            let info: PairingInfo = serde_json::from_value(c.args["info"].clone()).unwrap();
                            let replace = c.args["replace"].as_bool().unwrap_or(false);
                            match core.pair(info, replace) {
                                Ok(outcome) => {
                                    let (kind, id) = match outcome {
                                        crate::core::PairOutcome::Added(id) => ("added", id),
                                        crate::core::PairOutcome::Updated(id) => ("updated", id),
                                        crate::core::PairOutcome::Unchanged(id) => ("unchanged", id),
                                    };
                                    let h = core.paired().iter().find(|h| h.id == id).unwrap();
                                    json!({ "ok": true, "outcome": kind, "id": id, "name": h.name, "address": h.endpoint() })
                                }
                                Err(crate::core::PairError::PinChanged { host, name }) => {
                                    json!({ "error": format!("{name} ({host}) has a different certificate"), "code": "pin-changed" })
                                }
                                Err(crate::core::PairError::Invalid(e)) => json!({ "error": e }),
                            }
                        }
                        "hosts.remove" => {
                            let target = c.args["target"].as_str().unwrap_or("");
                            let found = core.paired().iter().find(|h| h.id == target || h.name.eq_ignore_ascii_case(target)).map(|h| (h.id.clone(), h.name.clone()));
                            match found {
                                Some((id, name)) => match core.remove_host(&id) {
                                    Ok(()) => json!({ "ok": true, "id": id, "name": name }),
                                    Err(e) => json!({ "error": e }),
                                },
                                None => json!({ "error": format!("no paired host matches {target:?}") }),
                            }
                        }
                        _ => json!({ "error": "unexpected" }),
                    };
                    hub.ack(c.seq, reply);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            core.paired().len()
        })
    }

    #[test]
    fn help_documents_pair_and_hosts_subcommands() {
        for args in [vec!["--help"], vec!["pair", "--help"], vec!["hosts", "--help"]] {
            let a: Vec<String> = args.into_iter().map(String::from).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(cli(&a, &mut out, &mut err), 0);
            let stdout = String::from_utf8(out).unwrap();
            assert!(!stdout.is_empty());
            assert!(err.is_empty());
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli(&["--help".into()], &mut out, &mut err), 0);
        let help = String::from_utf8(out).unwrap();
        assert!(help.contains("pair [--file <path>]"));
        assert!(help.contains("hosts [list]"));
        assert!(help.contains("hosts remove <name-or-id>"));
    }

    #[test]
    fn pair_refuses_link_in_argv_and_never_leaks_token() {
        let dir = scratch("pair-argv");
        let link = sample_link();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = cli_in(&["pair".into(), link], &dir, &mut out, &mut err);
        assert_eq!(code, 2);
        let stdout = String::from_utf8(out).unwrap();
        let stderr = String::from_utf8(err).unwrap();
        assert!(stderr.contains("refusing pairing link on the command line"), "{stderr}");
        assert!(!stdout.contains(TEST_TOKEN));
        assert!(!stderr.contains(TEST_TOKEN));

        // Malformed link on stdin with a token-like payload must also never leak the token.
        let bad = format!("regina://pair?v=1&broken_{TEST_TOKEN}");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdin = Cursor::new(bad.into_bytes());
        let code = cli_in_io(&["pair".into(), "--yes".into()], &dir, &mut stdin, false, None, &mut out, &mut err);
        assert_eq!(code, 2);
        assert!(!String::from_utf8(out).unwrap().contains(TEST_TOKEN));
        assert!(!String::from_utf8(err).unwrap().contains(TEST_TOKEN));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pair_from_stdin_and_file_confirm_list_and_remove_without_leaking_token() {
        let dir = scratch("pair-flow");
        let sock = dir.join("regina-app.sock");
        let hub = Hub::new();
        serve(&sock, hub.clone()).unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let window = spawn_host_window(hub.clone(), stop.clone());

        let link = sample_link();

        // 1. Piped stdin without --yes and without a confirm stream refuses non-interactively
        //    after printing the host and fingerprint (never the token).
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdin = Cursor::new(format!("Scan or paste:\n  {link}\n").into_bytes());
        let code = cli_in_io(&["pair".into()], &dir, &mut stdin, false, None, &mut out, &mut err);
        assert_eq!(code, 2);
        let stderr = String::from_utf8(err).unwrap();
        assert!(stderr.contains("Host:        studio"), "{stderr}");
        assert!(stderr.contains("Address:     studio.example:4433"), "{stderr}");
        assert!(stderr.contains("0123 4567 89AB CDEF"), "{stderr}");
        assert!(stderr.contains("--yes"), "{stderr}");
        assert!(!stderr.contains(TEST_TOKEN));

        // 2. Interactive confirmation declined ("n") cancels cleanly without pairing.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdin = Cursor::new(link.as_bytes().to_vec());
        let mut confirm = Cursor::new(b"n\n".to_vec());
        let code = cli_in_io(&["pair".into()], &dir, &mut stdin, false, Some(&mut confirm), &mut out, &mut err);
        assert_eq!(code, 1);
        assert!(String::from_utf8(err).unwrap().contains("Cancelled."));

        // Confirm hosts list is still empty.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli_in(&["hosts".into(), "list".into()], &dir, &mut out, &mut err), 0);
        assert!(String::from_utf8(out).unwrap().contains("No paired hosts."));

        // 3. Interactive confirmation accepted ("y") from piped `rgn pair`-style output pairs the host.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdin = Cursor::new(format!("Run this on desktop:\n{link}\n").into_bytes());
        let mut confirm = Cursor::new(b"y\n".to_vec());
        let code = cli_in_io(&["pair".into()], &dir, &mut stdin, false, Some(&mut confirm), &mut out, &mut err);
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        let stdout = String::from_utf8(out).unwrap();
        let stderr = String::from_utf8(err).unwrap();
        assert!(stdout.contains("Paired studio (h1) at studio.example:4433"), "{stdout}");
        assert!(!stdout.contains(TEST_TOKEN) && !stderr.contains(TEST_TOKEN));

        // 4. `hosts list` (plain and --json) shows id, name, address, fingerprint, and never the token.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli_in(&["hosts".into(), "list".into()], &dir, &mut out, &mut err), 0);
        let listed = String::from_utf8(out).unwrap();
        assert!(listed.contains("h1") && listed.contains("studio") && listed.contains("studio.example:4433") && listed.contains("0123 4567"), "{listed}");
        assert!(!listed.contains(TEST_TOKEN));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli_in(&["hosts".into(), "--json".into()], &dir, &mut out, &mut err), 0);
        let listed_json = String::from_utf8(out).unwrap();
        assert!(!listed_json.contains(TEST_TOKEN));
        let parsed: Value = serde_json::from_str(&listed_json).unwrap();
        assert_eq!(parsed["hosts"][0]["id"], "h1");

        // 5. `--file <path> --yes --replace` updates a rotated certificate from a file.
        let link_file = dir.join("pair.txt");
        let fp2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let rotated = format!("regina://pair?v=1&n=studio&id=core-1&q=studio.example:4433&pin={fp2}&tok={TEST_TOKEN}\n");
        std::fs::write(&link_file, rotated).unwrap();

        // Without --replace: refused.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = cli_in(&["pair".into(), "--file".into(), link_file.display().to_string(), "--yes".into()], &dir, &mut out, &mut err);
        assert_eq!(code, 1);
        assert!(!String::from_utf8(err).unwrap().contains(TEST_TOKEN));

        // With --replace: succeeds.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = cli_in(&["pair".into(), "--file".into(), link_file.display().to_string(), "--yes".into(), "--replace".into()], &dir, &mut out, &mut err);
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        let stdout = String::from_utf8(out).unwrap();
        assert!(stdout.contains("Updated studio (h1)"), "{stdout}");
        assert!(!stdout.contains(TEST_TOKEN));

        // 6. `hosts remove` removes by name; second removal fails cleanly.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli_in(&["hosts".into(), "remove".into(), "studio".into()], &dir, &mut out, &mut err), 0);
        assert!(String::from_utf8(out).unwrap().contains("Removed studio (h1)"));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(cli_in(&["hosts".into(), "remove".into(), "studio".into()], &dir, &mut out, &mut err), 1);
        assert!(String::from_utf8(err).unwrap().contains("no paired host"));

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(window.join().unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
