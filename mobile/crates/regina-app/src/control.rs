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
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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
        if cmd.get("shot").is_some() {
            return json!({ "error": "shot is not available in the Exact app: its window is the host's, use the compositor's screenshot (grim, spectacle) or the OS's" });
        }
        json!({ "error": "expected { do }, { ls }, { commands } or { status }" })
    }

    /// Checks a command against the table, hands it to the window and waits for its answer.
    fn run(&self, name: &str, args: Value) -> Value {
        if let Err(e) = check_do(name, &args) {
            return json!({ "error": e });
        }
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
usage: regina-app ls | commands | status | do <command> [--arg value ... | json] | check [file or folder] | feedback <text> | shot [file.png] | --skill | --version

  ls                      spaces, their tabs and terminals, in the open window
  do <command> [args]     run a command: --name api --argv '[\"pi\"]', or one JSON object
  commands                every command, its arguments, what it does, and whether the Exact app runs it
  status                  what the window shows, and any errors
  check [path]            read keys.json, settings.json and the other files of the app's folder (or one file) and say what is wrong
  --skill                 the Agent Skill: driving the window, and where rgn fits

Home: ~/.config/regina-app (REGINA_APP_HOME picks another).";

/// The agent skill text.
pub const SKILL: &str = include_str!("../SKILL.md");

/// `regina-app <args>`; returns the exit code. Output goes to `out`, problems to `err`.
pub fn cli(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    cli_in(args, &crate::settings_file::app_dir(), out, err)
}

/// [`cli`] on a given app folder (its socket is in it).
pub fn cli_in(args: &[String], dir: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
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
}
