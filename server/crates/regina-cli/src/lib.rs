//! The command line (COMPAT C): `rgn`.
//!
//! Every command is a thin client of the API: it resolves the session's
//! paths, connects (starting a core when none answers, C4), calls, and prints
//! one JSON line (piped or `--json`) or text for people.

mod agent;
pub mod args;
mod attach;
pub mod autostart;
mod block;
pub mod client;
mod connect;
mod files;
mod help;
mod listener;
mod machine;
mod migrate;
pub mod out;
mod pair;
mod pairsetup;
mod resume;
mod script;
mod server;
#[cfg(windows)]
mod setup;
mod telegram;
mod terminal;
mod tty;
mod update;

use client::Client;
use regina_core::config::{self, Config};
use regina_core::paths::Paths;
use regina_proto::{RpcError, RpcResult};
use serde_json::Value;
use std::io::IsTerminal;

/// What every command gets: output mode, config, paths.
pub struct Ctx {
    /// One JSON line on stdout (piped, or `--json` without `--table`).
    pub json: bool,
    /// The program name people type: `rgn`.
    pub prog: &'static str,
    pub config: Config,
    pub config_err: Option<RpcError>,
    paths: Option<Result<Paths, RpcError>>,
}

impl Ctx {
    pub fn paths(&mut self) -> RpcResult<Paths> {
        if self.paths.is_none() {
            self.paths = Some(Paths::resolve(self.config.socket.as_deref()));
        }
        self.paths.clone().unwrap()
    }

    /// A connection to the core, starting one when none answers.
    pub fn client(&mut self) -> RpcResult<Client> {
        let p = self.paths()?;
        autostart::connect(&p)
    }

    /// One call on a fresh connection.
    pub fn call(&mut self, method: &str, params: Value) -> RpcResult<Value> {
        self.client()?.call(method, params)
    }

    /// The `caller` to name in calls (A5): this terminal when its socket is ours.
    pub fn caller(&mut self) -> String {
        let id = std::env::var("REGINA_TERMINAL_ID").unwrap_or_default();
        let sock = std::env::var("REGINA_TERMINAL_SOCKET").unwrap_or_default();
        if !id.is_empty()
            && let Ok(p) = self.paths()
            && std::path::Path::new(&sock) == p.socket
        {
            return id;
        }
        format!("ppid:{}", parent_pid())
    }

    /// Prints a result: compact JSON, or `human` for people.
    pub fn print(&self, v: &Value, human: impl FnOnce(&Value) -> String) {
        if self.json {
            println!("{}", serde_json::to_string(v).unwrap());
        } else {
            let s = human(v);
            if !s.is_empty() {
                println!("{}", s.trim_end_matches('\n'));
            }
        }
    }
}

/// Prints an error the way the mode asks and returns its exit code (C1, C2).
pub fn fail(json: bool, e: &RpcError) -> i32 {
    if e.kind == "cancelled" {
        return regina_proto::rpc::exit_code_of(&e.kind);
    }
    if json {
        let v = serde_json::json!({"error": {"kind": e.kind, "message": e.message, "hint": e.hint}});
        eprintln!("{v}");
    } else {
        eprintln!("error: {}", e.message);
        if !e.hint.is_empty() {
            eprintln!("hint: {}", e.hint);
        }
    }
    regina_proto::rpc::exit_code_of(&e.kind)
}

/// Runs the CLI for `argv` (argv[0] included); returns the exit code.
pub fn main(argv: Vec<std::ffi::OsString>) -> i32 {
    let prog = "rgn";
    let args: Vec<String> = argv.iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let piped = !std::io::stdout().is_terminal();
    let json_word = json_errors(false, &args);
    // Words that never start a core.
    match args.first().map(String::as_str) {
        Some("-V" | "--version") => {
            println!("{prog} {}", regina_proto::VERSION);
            return 0;
        }
        Some("--help" | "-h" | "help") if args.len() == 1 || args.get(1).is_some_and(|a| a == "--json") => {
            print!("{}", help::main_help(prog));
            return 0;
        }
        Some("--skill") => {
            print!("{}", help::SKILL);
            return 0;
        }
        Some("--licenses") => {
            print!("{}", help::LICENSES);
            return 0;
        }
        Some("__resume") => return resume::main(&args[1..]),
        Some("__hook") => return regina_core::resume_hooks::run_hook_cli(&args[1..]),
        Some("__install-hooks") => return install_hooks_cmd(),
        #[cfg(windows)]
        Some("__setup") => return setup::main(&args[1..]),
        #[cfg(windows)]
        None if setup::is_setup_exe() => return setup::main(&[]),
        #[cfg(target_os = "macos")]
        Some("--regina-launchd") => return autostart::launchd::job_main(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("--regina-install-bundle") => {
            // The `Regina Core.app` bundle needs a signing identity (H4, PORTING.md):
            // the plain binary from install.sh runs instead.
            eprintln!("rgn: --regina-install-bundle is not part of this build: install with install.sh");
            return 1;
        }
        _ => {}
    }
    let (config, config_err) = config::load_lenient(&config_path());
    let mut ctx = Ctx {
        json: piped || json_word,
        prog,
        config,
        config_err,
        paths: None,
    };
    match dispatch(&mut ctx, &args) {
        Ok(code) => code,
        Err(e) if e.kind == "usage" && !(piped || json_word) && e.hint == "see `rgn --help`" => {
            // Argument mistakes, for people: the usage line too.
            eprintln!("error: {}\n\nUsage: {prog} {} [OPTIONS]\n\nFor more information, try '--help'.", e.message, args.first().map(String::as_str).unwrap_or(""));
            2
        }
        Err(e) => fail(ctx.json || json_word, &e),
    }
}

/// Whether errors (argument mistakes included, quirk 3) are one JSON line:
/// stdout is piped, or the word `--json` appears anywhere.
pub fn json_errors(piped: bool, args: &[String]) -> bool {
    piped || args.iter().any(|a| a == "--json")
}

fn install_hooks_cmd() -> i32 {
    let (config, _) = config::load_lenient(&config_path());
    let state_dir = Paths::resolve(config.socket.as_deref()).ok().map(|p| p.state);
    let env = regina_core::resume_hooks::Env::from_process();
    let status = regina_core::resume_hooks::ensure_installed(&env, config.auto_resume_hooks, state_dir.as_deref());
    if status.codex_trust_needed {
        eprintln!("rgn: {}", status.codex_trust_message);
    }
    0
}

fn config_path() -> std::path::PathBuf {
    regina_core::paths::config_home().join("regina-core").join("config.toml")
}

fn dispatch(ctx: &mut Ctx, args: &[String]) -> RpcResult<i32> {
    // `--json` may come first (B6).
    let mut args = args.to_vec();
    while args.first().is_some_and(|a| a == "--json") {
        args.remove(0);
    }
    let Some(cmd) = args.first().cloned() else {
        return terminal::bare(ctx);
    };
    let rest = &args[1..];
    if rest.iter().any(|a| a == "--help" || a == "-h") && cmd != "call" && cmd != "script" {
        print!("{}", help::command_help(ctx.prog, &cmd, rest.first().map(String::as_str)));
        return Ok(0);
    }
    match cmd.as_str() {
        "run" | "ls" | "get" | "read" | "kill" | "rm" | "label" | "rename" | "keep" | "send" | "keys" | "mouse" | "interrupt"
        | "wait" | "put" | "ports" | "templates" | "clients" | "whoami" | "schema" | "call" | "events" => {
            terminal::run_command(ctx, &cmd, rest)
        }
        "attach" => attach::main(ctx, rest),
        "block" => block::main(ctx, rest),
        "agent" => agent::main(ctx, rest),
        "telegram" => telegram::main(ctx, rest),
        "exec" | "file" | "cp" | "forward" => files::main(ctx, &cmd, rest),
        "server" => server::main(ctx, rest),
        "machine" => machine::main(ctx, rest),
        "migrate" => migrate::main(ctx, rest),
        "pair" => pair::main(ctx, rest),
        "update" => update::main(ctx, rest),
        "connect" => connect::main(ctx, rest),
        "script" => script::main(ctx, rest),
        "shell-integration" => shell_integration(rest),
        "help" => {
            print!("{}", help::command_help(ctx.prog, rest.first().map(String::as_str).unwrap_or(""), rest.get(1).map(String::as_str)));
            Ok(0)
        }
        other => Err(args::usage(format!("unrecognized subcommand '{other}'"))),
    }
}
/// Regina's OSC 133 shell integration (scripts/shell-integration), for a
/// shell's rc file: `eval "$(rgn shell-integration bash)"`.
fn shell_integration(rest: &[String]) -> RpcResult<i32> {
    let text = match rest.first().map(String::as_str) {
        Some("bash") if rest.len() == 1 => include_str!("../../../../scripts/shell-integration/regina.bash"),
        Some("zsh") if rest.len() == 1 => include_str!("../../../../scripts/shell-integration/regina.zsh"),
        Some("fish") if rest.len() == 1 => include_str!("../../../../scripts/shell-integration/regina.fish"),
        _ => return Err(args::usage("shell-integration bash|zsh|fish")),
    };
    print!("{text}");
    Ok(0)
}

/// This process's parent.
fn parent_pid() -> i64 {
    #[cfg(unix)]
    {
        i64::from(unsafe { libc::getppid() })
    }
    #[cfg(windows)]
    {
        regina_core::platform::parent_pid(std::process::id() as i32).map(i64::from).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_error_switch() {
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(super::json_errors(true, &w(&["ls"])));
        assert!(super::json_errors(false, &w(&["run", "--", "x", "--json"])));
        assert!(!super::json_errors(false, &w(&["ls", "--table"])));
    }
}

