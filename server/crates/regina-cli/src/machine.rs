//! `rgn machine add|ls|login|update|rename|rm` (C3, M1, M9).

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::terminal::no_extra;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn ssh_bin() -> String {
    std::env::var("REGINA_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into())
}

/// `user@host:PORT` as ssh takes it.
pub fn ssh_target(t: &str) -> String {
    if let Some((left, port)) = t.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && !left.contains(':')
        && !t.starts_with("ssh://")
    {
        return format!("ssh://{t}");
    }
    t.to_string()
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The command that runs `line` there (ssh or the machine's `via`).
fn remote(m: &Value, line: &str, ctl: Option<&std::path::Path>) -> Command {
    let target = m["target"].as_str().unwrap_or("");
    if m["via"] == true {
        let mut c = Command::new("sh");
        c.args(["-c", &format!("{target} \"$1\""), "sh", line]);
        c
    } else {
        let mut c = Command::new(ssh_bin());
        if let Some(p) = ctl.filter(|p| p.exists()) {
            c.arg("-S").arg(p).args(["-o", "ControlMaster=no"]);
        }
        c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4", "-T"]);
        c.arg(ssh_target(target)).arg(line);
        c
    }
}

fn run_remote(m: &Value, line: &str, input: &[u8], ctl: Option<&std::path::Path>) -> RpcResult<(i32, String, String)> {
    let mut c = remote(m, line, ctl);
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RpcError::new("unreachable", format!("cannot run {:?}: {e}", c.get_program())))?;
    let mut stdin = child.stdin.take().unwrap();
    let data = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let o = child.wait_with_output().map_err(|e| RpcError::new("unreachable", e.to_string()))?;
    let _ = writer.join();
    Ok((o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned()))
}

/// Puts this rgn (or this version's release for its OS and CPU) at
/// `~/.local/bin/regina-core` there and restarts its core (M9).
fn install(m: &Value, ctl: Option<&std::path::Path>) -> RpcResult<String> {
    let fail = |msg: String| RpcError::new("install_failed", msg);
    let (code, out, err) = run_remote(m, "uname -sm", b"", ctl)?;
    if code != 0 {
        return Err(fail(format!("cannot probe the machine: {}", err.trim())));
    }
    let mut it = out.split_whitespace();
    let (os, arch) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let target = crate::update::target_name(os, arch);
    if target.starts_with("windows") {
        // TODO(windows): scp the zip and run install.ps1 (M9, PORTING.md).
        return Err(RpcError::new("unsupported", "installing on Windows machines is not done by this build yet"));
    }
    let tmp = std::env::temp_dir().join(format!("rgn-install-{}", std::process::id()));
    let bin = if target == crate::update::this_target() {
        std::env::current_exe().map_err(|e| fail(e.to_string()))?
    } else {
        std::fs::create_dir_all(&tmp).map_err(|e| fail(e.to_string()))?;
        let mf = crate::update::manifest(Some(regina_proto::VERSION))?;
        crate::update::fetch_binary(&mf, &target, &tmp)?
    };
    let bytes = std::fs::read(&bin).map_err(|e| fail(e.to_string()))?;
    let _ = std::fs::remove_dir_all(&tmp);
    let n = bytes.len();
    let session = m["session"].as_str().map(|s| format!("REGINA_SESSION={} ", sh_quote(s))).unwrap_or_default();
    let line = format!(
        "d=\"$HOME/.local/bin\"; mkdir -p \"$d\" || exit 2; f=\"$d/.regina-core.new.$$\"; head -c {n} > \"$f\"; \
         [ \"$(wc -c < \"$f\" | tr -d ' ')\" = {n} ] || {{ rm -f \"$f\"; exit 3; }}; chmod 755 \"$f\"; \
         \"$f\" --version >/dev/null 2>&1 || {{ rm -f \"$f\"; exit 4; }}; mv -f \"$f\" \"$d/regina-core\" || exit 5; \
         for l in rgn; do command -v \"$l\" >/dev/null 2>&1 || ln -sf regina-core \"$d/$l\"; done; \
         {session}\"$d/regina-core\" server restart >/dev/null 2>&1; \"$d/regina-core\" --version"
    );
    let (code, out, err) = run_remote(m, &format!("sh -c {}", sh_quote(&line)), &bytes, ctl)?;
    match code {
        0 => Ok(out.trim().to_string()),
        3 => Err(fail("the upload arrived incomplete".into())),
        4 => Err(fail(format!("the copied regina-core does not run there ({os} {arch})"))),
        _ => Err(fail(format!("installing failed: {}", err.trim()))),
    }
}

fn machine_record(ctx: &mut Ctx, name: &str) -> RpcResult<Value> {
    let l = ctx.call("machine.list", json!({}))?;
    l["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["name"] == name)
        .cloned()
        .ok_or_else(|| RpcError::new("machine_unknown", format!("unknown machine {name:?}")).hint("see `rgn machine ls`"))
}

fn line(m: &Value) -> String {
    format!(
        "{}  {}  {}{}",
        m["name"].as_str().unwrap_or(""),
        m["state"].as_str().unwrap_or(""),
        m["target"].as_str().unwrap_or(""),
        m["why"].as_str().map(|w| format!("  ({w})")).unwrap_or_default()
    )
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let rest = rest.get(1..).unwrap_or(&[]);
    match sub {
        "add" => {
            let p = args::parse(
                rest,
                &[
                    ("via", None, Value),
                    ("temp", None, Flag),
                    ("install", None, Flag),
                    ("name", None, Value),
                    ("session", None, Value),
                    ("quic-addr", None, Value),
                    ("quic-cert-sha256", None, Value),
                ],
                false,
            )?;
            no_extra(&p.pos, 1)?;
            let mut params = json!({"temporary": p.has("temp")});
            match (p.value("via"), p.pos(0)) {
                (Some(_), Some(_)) => return Err(usage("give a target or --via, not both")),
                (Some(v), None) => {
                    if p.value("name").is_none() {
                        return Err(usage("--via needs --name"));
                    }
                    params["via"] = v.into();
                }
                (None, Some(t)) => params["target"] = t.into(),
                (None, None) => return Err(usage("the following required arguments were not provided: <TARGET> (or --via)")),
            }
            for (flag, key) in [("name", "name"), ("session", "session"), ("quic-addr", "quic_addr"), ("quic-cert-sha256", "quic_cert_sha256")] {
                if let Some(v) = p.value(flag) {
                    params[key] = v.into();
                }
            }
            let r = match ctx.call("machine.add", params.clone()) {
                Err(e) if (e.kind == "needs_update" || e.kind == "not_installed" || e.kind.ends_with("_missing")) && p.has("install") => {
                    let m = json!({"target": params["via"].as_str().or(params["target"].as_str()), "via": params.get("via").is_some(), "session": params["session"]});
                    let paths = ctx.paths()?;
                    let ctl = paths.ssh_control(m["target"].as_str().unwrap_or(""));
                    install(&m, Some(&ctl))?;
                    ctx.call("machine.add", params)?
                }
                other => other?,
            };
            ctx.print(&r, |r| format!("added {} ({} {})", r["name"].as_str().unwrap_or(""), r["host"].as_str().unwrap_or(""), r["version"].as_str().unwrap_or("")));
        }
        "ls" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 0)?;
            let v = ctx.call("machine.list", json!({}))?;
            ctx.print(&v, |v| v["machines"].as_array().into_iter().flatten().map(line).collect::<Vec<_>>().join("\n"));
        }
        "login" | "update" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 1)?;
            let name = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <MACHINE>"))?;
            let m = machine_record(ctx, name)?;
            let paths = ctx.paths()?;
            let target = m["target"].as_str().unwrap_or("").to_string();
            let ctl = paths.ssh_control(&target);
            if sub == "login" {
                if m["via"] == true {
                    return Err(RpcError::refused(format!("{name} is reached with a command, not ssh: nothing to log in to")));
                }
                let st = Command::new(ssh_bin())
                    .args(["-o", "BatchMode=no", "-o", "ControlMaster=yes", "-o", "ControlPersist=600", "-S"])
                    .arg(&ctl)
                    .arg(ssh_target(&target))
                    .arg("exit")
                    .status()
                    .map_err(|e| RpcError::new("unreachable", format!("cannot run ssh: {e}")))?;
                if !st.success() {
                    return Err(RpcError::new("needs_login", format!("ssh to {target} did not log in")));
                }
                let v = ctx.call("machine.connect", json!({"machine": name}))?;
                ctx.print(&v, line);
            } else {
                let version = install(&m, Some(&ctl))?;
                let _ = ctx.call("machine.connect", json!({"machine": name}));
                let v = json!({"machine": name, "now": version});
                ctx.print(&v, |v| format!("{name}: {}", v["now"].as_str().unwrap_or("")));
            }
        }
        "rename" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 2)?;
            let (Some(m), Some(n)) = (p.pos(0), p.pos(1)) else {
                return Err(usage("the following required arguments were not provided: <MACHINE> <NEW_NAME>"));
            };
            let v = ctx.call("machine.rename", json!({"machine": m, "new_name": n}))?;
            ctx.print(&v, |v| format!("renamed to {}", v["name"].as_str().unwrap_or("")));
        }
        "rm" => {
            let p = args::parse(rest, &[], false)?;
            no_extra(&p.pos, 1)?;
            let m = p.pos(0).ok_or_else(|| usage("the following required arguments were not provided: <MACHINE>"))?;
            let v = ctx.call("machine.rm", json!({"machine": m}))?;
            ctx.print(&v, |_| format!("forgot {m} (its terminals keep running there)"));
        }
        "" => return Err(usage("'rgn machine' requires a subcommand: add, ls, login, update, rename or rm")),
        s => return Err(usage(format!("unrecognized subcommand '{s}'"))),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(ssh_target("can@10.0.0.7:2222"), "ssh://can@10.0.0.7:2222");
        assert_eq!(ssh_target("vps"), "vps");
        assert_eq!(ssh_target("can@10.0.0.7"), "can@10.0.0.7");
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
    }
}
