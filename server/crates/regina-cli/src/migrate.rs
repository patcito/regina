//! `rgn migrate --from <state dir> [--force]`: moves a previous server's
//! session here without ending its programs. The previous core hands over
//! (a planned restart), its state files are copied into this session's state
//! folder, its holder sockets are listed in `adopt.json`, and a core starts
//! at once so it adopts those holders before they look for a core of their own.

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::client::{Client, unavailable};
use crate::terminal::no_extra;
use regina_core::paths::mkdir_private;
use regina_proto::{RpcError, RpcResult};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FILES: &[&str] = &[
    "core.json",
    "terminals.json",
    "docs.json",
    "machines.json",
    "peers.json",
    "quic-cert.der",
    "quic-key.der",
    "restart-env.json",
];

fn io(what: &Path, e: std::io::Error) -> RpcError {
    RpcError::new("io", format!("{}: {e}", what.display()))
}

fn copy_private(from: &Path, to: &Path) -> RpcResult<()> {
    let bytes = std::fs::read(from).map_err(|e| io(from, e))?;
    regina_core::store::write_atomic(to, &bytes).map_err(|e| io(to, e))
}

/// Holder sockets beside `socket`: `<stem>.holder.<8 or 32 hex>.sock` and `<stem>.holder.sock`.
pub fn holder_sockets(socket: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (socket.parent(), socket.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let stem = name.strip_suffix(".sock").unwrap_or(name);
    let base = format!("{stem}.holder.sock");
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            regina_proto::holder::is_holder_socket(&base, &n).then(|| dir.join(n))
        })
        .collect();
    out.sort();
    out
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("from", None, Value), ("force", None, Flag)], false)?;
    no_extra(&p.pos, 0)?;
    let from = PathBuf::from(p.value("from").ok_or_else(|| usage("the following required arguments were not provided: --from <STATE DIR>"))?);
    if !from.join("core.json").is_file() {
        return Err(usage(format!("{} holds no core.json: not a server's state folder", from.display())));
    }
    let paths = ctx.paths()?;
    if paths.state.join("core.json").exists() && !p.has("force") {
        return Err(usage(format!("{} already has a core's state", paths.state.display())).hint("--force replaces it"));
    }
    if Client::connect(&paths.socket).is_ok() {
        return Err(usage("a core already runs in this session").hint("stop it first (rgn server stop) or use another REGINA_SESSION"));
    }
    // The previous core: a planned handover, so its programs keep running.
    let old_socket = std::fs::read_to_string(from.join("core.lock")).map(|s| PathBuf::from(s.trim())).ok().filter(|p| !p.as_os_str().is_empty());
    if let Some(old) = &old_socket
        && let Ok(mut c) = Client::connect(old)
    {
        c.call("server.restart", json!({}))?;
        drop(c);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Client::connect(old).is_ok() {
            if Instant::now() > deadline {
                return Err(unavailable(format!("the previous core at {} did not stop within 30 s", old.display())));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    mkdir_private(&paths.state).map_err(|e| io(&paths.state, e))?;
    for f in FILES {
        let src = from.join(f);
        if src.is_file() {
            copy_private(&src, &paths.state.join(f))?;
        }
    }
    let screens = from.join("screens");
    if screens.is_dir() {
        let dest = paths.state.join("screens");
        mkdir_private(&dest).map_err(|e| io(&dest, e))?;
        for e in std::fs::read_dir(&screens).map_err(|e| io(&screens, e))?.flatten() {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                copy_private(&e.path(), &dest.join(e.file_name()))?;
            }
        }
    }
    let holders: Vec<String> = old_socket.as_deref().map(holder_sockets).unwrap_or_default().iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let adopt = paths.state.join("adopt.json");
    regina_core::store::write_atomic(&adopt, json!({"holders": holders}).to_string().as_bytes()).map_err(|e| io(&adopt, e))?;
    let v = ctx.call("server.status", json!({}))?;
    ctx.print(&v, crate::server::human_status);
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_holder_sockets() {
        let d = std::env::temp_dir().join(format!("rgn-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in ["c.sock", "c.holder.0011aabb.sock", "c.holder.sock", "c.holder.zz.sock", "d.holder.0011aabb.sock"] {
            std::fs::write(d.join(n), "").unwrap();
        }
        let got: Vec<String> = super::holder_sockets(&d.join("c.sock")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(got, vec!["c.holder.0011aabb.sock", "c.holder.sock"]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
