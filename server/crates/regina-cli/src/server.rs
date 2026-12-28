//! `rgn server start|stop|status|restart [--fresh]` (C3).

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::autostart;
use crate::terminal::no_extra;
use regina_proto::RpcResult;
use serde_json::{Value, json};
use std::time::Duration;

pub fn human_status(v: &Value) -> String {
    let up = v["uptime_ms"].as_u64().unwrap_or(0) / 1000;
    let up = if up >= 3600 { format!("{}h{}m", up / 3600, (up % 3600) / 60) } else if up >= 60 { format!("{}m{}s", up / 60, up % 60) } else { format!("{up}s") };
    let id = v["core"]["id"].as_str().unwrap_or("");
    let mut s = format!(
        "core {} ({}) running, pid {}, up {up}\n{} live, {} finished",
        v["core"]["name"].as_str().unwrap_or(""),
        &id[..id.len().min(8)],
        v["pid"],
        v["live"],
        v["finished"]
    );
    if let Some(q) = v["quic_addr"].as_str() {
        s.push_str(&format!("\ndirect: {q} (pin {})", v["quic_cert_sha256"].as_str().unwrap_or("")));
    }
    if let Some(p) = v["previous_state"]["path"].as_str() {
        s.push_str(&format!("\nyour previous server's state is at {p}: rgn migrate --auto imports it (its programs keep running)"));
    }
    if v["resume_hooks"]["codex_trust_needed"].as_bool() == Some(true) {
        let msg = v["resume_hooks"]["codex_trust_message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("Codex resume hook is installed. Open Codex and run /hooks to trust it.");
        s.push_str(&format!("\nresume hooks: {msg}"));
    }
    s
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let p = args::parse(rest.get(1..).unwrap_or(&[]), &[("fresh", None, Flag)], false)?;
    no_extra(&p.pos, 0)?;
    if p.has("fresh") && sub != "restart" {
        return Err(usage("unexpected argument '--fresh' found"));
    }
    match sub {
        "start" | "status" => {
            if sub == "status" && cfg!(windows) {
                // Windows: status never starts a core (quirk 5).
                let paths = ctx.paths()?;
                let mut c = autostart::connect_existing(&paths).ok_or_else(|| crate::client::unavailable("no core is running"))?;
                let v = c.call("server.status", json!({}))?;
                ctx.print(&v, human_status);
                return Ok(0);
            }
            let v = ctx.call("server.status", json!({}))?;
            ctx.print(&v, human_status);
            Ok(0)
        }
        "stop" => {
            let paths = ctx.paths()?;
            let v = match autostart::connect_existing(&paths) {
                None => json!({"stopped": false}),
                Some(mut c) => {
                    let v = c.call("server.stop", json!({}))?;
                    drop(c);
                    autostart::wait_gone(&paths, Duration::from_secs(10));
                    v
                }
            };
            ctx.print(&v, |v| if v["stopped"] == true { "stopped".into() } else { "no core was running".into() });
            Ok(0)
        }
        "restart" => {
            let paths = ctx.paths()?;
            if let Some(mut c) = autostart::connect_existing(&paths) {
                let mut params = json!({});
                if p.has("fresh") {
                    let env: serde_json::Map<String, Value> = std::env::vars().map(|(k, v)| (k, Value::String(v))).collect();
                    params["environment"] = Value::Object(env);
                }
                c.call("server.restart", params)?;
                drop(c);
                if !autostart::wait_gone(&paths, Duration::from_secs(30)) {
                    return Err(crate::client::unavailable("the old core did not stop within 30 s"));
                }
            }
            let v = ctx.call("server.status", json!({}))?;
            ctx.print(&v, human_status);
            Ok(0)
        }
        "" => Err(usage("'rgn server' requires a subcommand: start, stop, status or restart")),
        s => Err(usage(format!("unrecognized subcommand '{s}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::human_status;
    use serde_json::json;

    #[test]
    fn human_status_surfaces_codex_hook_trust_notice() {
        let base = json!({
            "core": {"id": "abcdef1234", "name": "box"},
            "pid": 42,
            "uptime_ms": 5000,
            "live": 1,
            "finished": 0,
            "resume_hooks": {
                "auto_enabled": true,
                "codex_trust_needed": true,
                "codex_trust_message": "Codex resume hook is installed. Open Codex and run /hooks to trust it."
            }
        });
        let out = human_status(&base);
        assert!(out.contains("/hooks"), "{out}");

        let trusted = json!({
            "core": {"id": "abcdef1234", "name": "box"},
            "pid": 42,
            "uptime_ms": 5000,
            "live": 1,
            "finished": 0,
            "resume_hooks": {
                "auto_enabled": true,
                "codex_trust_needed": false,
                "codex_trust_message": ""
            }
        });
        assert!(!human_status(&trusted).contains("/hooks"));
    }
}
