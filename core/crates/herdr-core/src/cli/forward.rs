//! `rgn forward …`: a port on a machine, reachable here.

use super::*;
use crate::forward::{ForwardAddParams, ForwardRmParams};

#[derive(Subcommand)]
pub(super) enum ForwardCmd {
    /// Reach --on <machine>'s <port> here on 127.0.0.1 (--local to choose the port); prints the URL.
    Add(ForwardAddParams),
    /// Forwards: local port, machine:port, connections now.
    Ls,
    /// Stop the forward on this local port.
    Rm(ForwardRmParams),
}

fn line(f: &Value) -> String {
    let n = f["connections"].as_u64().unwrap_or(0);
    let s = if n == 1 { "" } else { "s" };
    format!(
        "{} -> {}:{}  {n} connection{s}",
        f["url"].as_str().unwrap_or("?"),
        f["machine"].as_str().unwrap_or("?"),
        f["port"]
    )
}

pub(super) fn forwards(
    action: ForwardCmd,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Out, RpcError> {
    Ok(match action {
        ForwardCmd::Add(p) => {
            let r = call("forward.add", to(&p))?;
            let human = line(&r);
            Out { json: r, human }
        }
        ForwardCmd::Ls => {
            let r = call("forward.list", json!({}))?;
            let lines: Vec<String> = r["forwards"].as_array().into_iter().flatten().map(line).collect();
            let human = if lines.is_empty() { "no forwards".into() } else { lines.join("\n") };
            Out { json: r, human }
        }
        ForwardCmd::Rm(p) => {
            let r = call("forward.rm", to(&p))?;
            let human = format!("removed {}", line(&r));
            Out { json: r, human }
        }
    })
}
