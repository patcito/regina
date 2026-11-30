//! `rgn server …`: starting, stopping and restarting the core; `rgn whoami`.

use super::*;

#[derive(Subcommand)]
pub(super) enum ServerCmd {
    Start,
    Stop,
    Status,
    /// Restart the core (e.g. after an update); programs keep running.
    Restart {
        /// Take this shell's environment for new terminals; run from a terminal outside Herdr.
        #[arg(long)]
        fresh: bool,
    },
}

pub(super) fn restart(paths: &Paths, fresh: bool) -> Result<(), RpcError> {
    if fresh && std::env::var_os("HC_TERMINAL_ID").is_some() {
        eprintln!(
            "rgn: this shell carries Herdr's environment; run --fresh from a terminal outside Herdr or unset unwanted variables first"
        );
    }
    let environment: std::collections::BTreeMap<_, _> =
        crate::platform::utf8_vars().filter(|(k, _)| !k.starts_with('=')).collect();
    let Some(stream) = client::connect_existing(paths) else {
        if fresh {
            crate::restart::prepare_start(paths, environment).map_err(|e| {
                RpcError::new("unavailable", e.to_string(), "retry rgn server restart --fresh once the core is running")
            })?;
        }
        return Ok(());
    };
    let params = if fresh {
        let hello = client::call(&stream, "hello", json!({}))?;
        if !hello["features"].as_array().is_some_and(|f| f.contains(&json!("restart_environment"))) {
            return Err(RpcError::new(
                "refused",
                "--fresh needs a newer running core",
                "run rgn update, then retry rgn server restart --fresh",
            ));
        }
        json!({"environment": environment})
    } else {
        json!({})
    };
    client::call(&stream, "server.restart", params)?;
    wait_closed(&stream);
    Ok(())
}

/// Stops the core and returns once it has exited (its connection closes).
pub(super) fn stop(paths: &Paths) -> Result<Out, RpcError> {
    let Some(stream) = client::connect_existing(paths) else {
        crate::restart::discard_if_stopped(paths);
        return Ok(Out { json: json!({"stopped": false}), human: "no core running".into() });
    };
    let r = client::call(&stream, "server.stop", json!({}))?;
    wait_closed(&stream);
    Ok(Out { json: r, human: "core stopped".into() })
}

/// The core closes every connection when its process exits.
pub(super) fn wait_closed(stream: &crate::platform::Stream) {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}

/// `rgn whoami`: the core's answer, with who runs this rgn and from where.
pub(super) fn whoami(mut r: Value) -> Out {
    let (name, uid) = crate::platform::user();
    let mut client = json!({"user": {"name": name, "uid": uid}, "host": crate::platform::hostname()});
    if let Some(t) = client::terminal_id() {
        client["terminal"] = t.into();
    }
    let ssh = std::env::var("SSH_CONNECTION").ok();
    if let Some(mut found) = ssh.as_deref().and_then(ssh_connection) {
        // Who you came from, when that is a tailnet device.
        let from = ssh.as_deref().and_then(|s| s.split_whitespace().next()).unwrap_or_default();
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build()
            && let Some(t) = runtime.block_on(crate::tailnet::whois(from))
        {
            found["tailnet"] = t;
        }
        client["ssh"] = found;
    }
    r["client"] = client;
    let account = |a: &Value| match (a["name"].as_str(), a["uid"].as_u64()) {
        (Some(n), Some(u)) => format!("{n} (uid {u})"),
        (Some(n), None) => n.to_string(),
        (None, Some(u)) => format!("uid {u}"),
        (None, None) => "unknown".into(),
    };
    let c = &r["client"];
    let mut you = format!("{} on {}", account(&c["user"]), c["host"].as_str().unwrap_or("?"));
    if let Some(t) = c["terminal"].as_str() {
        you.push_str(&format!(", in {t}"));
    }
    if let Some(ssh) = c.get("ssh") {
        you.push_str(&format!(
            ", over ssh from {} to {}",
            ssh["from"].as_str().unwrap_or("?"),
            ssh["to"].as_str().unwrap_or("?")
        ));
        you.push_str(&tailnet(&ssh["tailnet"]));
    }
    let id = r["core"]["id"].as_str().unwrap_or("?");
    let mut core = format!(
        "{} ({}) as {}",
        r["core"]["name"].as_str().unwrap_or("?"),
        id.get(..8).unwrap_or(id),
        account(&r["user"])
    );
    if let Some(host) = r["host"].as_str() {
        core.push_str(&format!(" on {host}"));
    }
    if let Some(pid) = r["pid"].as_u64() {
        core.push_str(&format!(", pid {pid}"));
    }
    core.push_str(&format!(", {} {}", crate::CLI, r["version"].as_str().unwrap_or("?")));
    if let Some(session) = r["session"].as_str() {
        core.push_str(&format!(", session {session}"));
    }
    let hops: Vec<String> = r["route"].as_array().into_iter().flatten().map(hop).collect();
    let human = format!("you    {you}\ncore   {core}\nroute  {}", hops.join("\n       then "));
    Out { json: r, human }
}

/// One step as a person reads it.
pub(super) fn hop(h: &Value) -> String {
    let text = |k: &str| h[k].as_str().unwrap_or("?");
    let session = h["session"].as_str().map(|s| format!(", session {s}")).unwrap_or_default();
    let direct = h["machine"].is_null();
    let step = match h["kind"].as_str().unwrap_or("?") {
        "local" => format!("this machine's socket {}", text("addr")),
        "quic" if direct => format!("QUIC from {}", text("addr")),
        "tls" => format!("TLS over TCP from {}", text("addr")),
        "ssh" => format!("ssh to {} ({}){session}", text("target"), text("machine")),
        "via" => format!("`{}` ({}){session}", text("target"), text("machine")),
        "quic" => format!(
            "QUIC to {} ({}), certificate sha256 {}{session}",
            text("addr"),
            text("machine"),
            text("cert_sha256")
        ),
        "peer" => format!("asked by the core {}", text("machine")),
        "" => format!("{}: not connected", text("machine")),
        kind => kind.to_string(),
    };
    step + &tailnet(&h["tailnet"])
}

/// `, tailnet can@example.com on vps.ts.net`, or nothing.
fn tailnet(t: &Value) -> String {
    match (t["user"].as_str(), t["node"].as_str()) {
        (Some(user), Some(node)) => format!(", tailnet {user} on {node}"),
        (Some(one), None) | (None, Some(one)) => format!(", tailnet {one}"),
        (None, None) => String::new(),
    }
}

/// `SSH_CONNECTION` (`client_ip client_port server_ip server_port`) as from/to addresses.
pub(super) fn ssh_connection(v: &str) -> Option<Value> {
    let addr = |ip: &str, port: &str| if ip.contains(':') { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") };
    match v.split_whitespace().collect::<Vec<_>>().as_slice() {
        [ip, port, server, server_port] => Some(json!({"from": addr(ip, port), "to": addr(server, server_port)})),
        _ => None,
    }
}
