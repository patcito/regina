//! `__resume <file> [--first]`: what a kept terminal's new shell runs to
//! resume the command an OSC 7577 record named (COMPAT B5, T5). The file
//! (`{argv, cwd, shell}`, mode 0600, at most 128 KiB) is claimed by renaming
//! it, so it runs once. On any problem it just becomes the shell.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX: u64 = 128 * 1024;

fn claim(file: &Path) -> Option<Value> {
    let md = std::fs::symlink_metadata(file).ok()?;
    if !md.is_file() || md.len() > MAX {
        return None;
    }
    // Windows: the file is in this user's private state folder (no modes).
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if md.mode() & 0o077 != 0 || md.uid() != unsafe { libc::getuid() } {
            return None;
        }
    }
    let claimed: PathBuf = file.with_extension("claim");
    std::fs::rename(file, &claimed).ok()?;
    let v = serde_json::from_slice(&std::fs::read(&claimed).ok()?).ok();
    let _ = std::fs::remove_file(&claimed);
    v
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn fallback_shell() -> Vec<String> {
    let fallback = if cfg!(windows) { std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into()) } else { "/bin/sh".into() };
    vec![std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or(fallback)]
}

/// Becomes `c` (exec); returns only on failure. Windows has no exec: there
/// `c` runs to its end and its exit code is returned.
fn become_(c: &mut Command) -> Result<i32, std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(c.exec())
    }
    #[cfg(windows)]
    {
        c.status().map(|s| exit_code(&s))
    }
}

fn exit_code(s: &std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        s.code().unwrap_or_else(|| 128 + std::os::unix::process::ExitStatusExt::signal(s).unwrap_or(0))
    }
    #[cfg(not(unix))]
    {
        s.code().unwrap_or(1)
    }
}

pub fn main(args: &[String]) -> i32 {
    let Some(file) = args.first() else {
        let sh = fallback_shell();
        return match become_(&mut Command::new(&sh[0])) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("rgn: cannot start {}: {e}", sh[0]);
                127
            }
        };
    };
    let rec = claim(Path::new(file));
    let shell = rec.as_ref().map(|r| strings(&r["shell"])).filter(|s| !s.is_empty()).unwrap_or_else(fallback_shell);
    let mut code = 0;
    if let Some(r) = &rec {
        let argv = strings(&r["argv"]);
        if let Some((prog, rest)) = argv.split_first() {
            let mut c = Command::new(prog);
            c.args(rest);
            if let Some(cwd) = r["cwd"].as_str().filter(|c| Path::new(c).is_dir()) {
                c.current_dir(cwd);
            }
            code = match c.status() {
                Ok(s) => exit_code(&s),
                Err(e) => {
                    eprintln!("rgn: cannot resume {prog}: {e}");
                    127
                }
            };
        }
        if let Some(cwd) = r["cwd"].as_str().filter(|c| Path::new(c).is_dir()) {
            let _ = std::env::set_current_dir(cwd);
        }
    }
    match become_(Command::new(&shell[0]).args(&shell[1..])) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rgn: cannot start {}: {e}", shell[0]);
            code
        }
    }
}
