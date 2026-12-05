//! `__resume <file> [--first]`: what a kept terminal's new shell runs to
//! resume the command an OSC 7577 record named (COMPAT B5, T5). The file
//! (`{argv, cwd, shell}`, mode 0600, at most 128 KiB) is claimed by renaming
//! it, so it runs once. On any problem it just becomes the shell.

use serde_json::Value;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX: u64 = 128 * 1024;

fn claim(file: &Path) -> Option<Value> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::symlink_metadata(file).ok()?;
    if !md.is_file() || md.len() > MAX || md.mode() & 0o077 != 0 || md.uid() != unsafe { libc::getuid() } {
        return None;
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
    vec![std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())]
}

pub fn main(args: &[String]) -> i32 {
    let Some(file) = args.first() else {
        let sh = fallback_shell();
        let e = Command::new(&sh[0]).exec();
        eprintln!("rgn: cannot start {}: {e}", sh[0]);
        return 127;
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
                Ok(s) => s.code().unwrap_or_else(|| 128 + std::os::unix::process::ExitStatusExt::signal(&s).unwrap_or(0)),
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
    let e = Command::new(&shell[0]).args(&shell[1..]).exec();
    eprintln!("rgn: cannot start {}: {e}", shell[0]);
    code
}
