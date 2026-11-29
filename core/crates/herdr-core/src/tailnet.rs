//! Who a peer is on the tailnet, as this machine's tailscaled says
//! (`tailscale whois`). Nothing when Tailscale isn't here or the peer isn't on it.

use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The host part of an ssh target (`can@rohan:22`, `ssh://can@rohan:2222`) or
/// an address (`100.64.0.7:7777`, `[fd7a::1]:22`).
pub fn host(target: &str) -> Option<&str> {
    let t = target.strip_prefix("ssh://").unwrap_or(target);
    let t = t.rsplit_once('@').map_or(t, |(_, host)| host);
    if let Some(rest) = t.strip_prefix('[') {
        return rest.split_once(']').map(|(ip, _)| ip);
    }
    // One colon: host:port. More: a bare IPv6 address.
    let host = if t.matches(':').count() == 1 { t.split(':').next()? } else { t };
    (!host.is_empty()).then_some(host)
}

/// `{node, user, addr}` for `host` (resolved here) when tailscaled knows it.
/// Blocking, at most about two seconds.
pub fn whois(host: &str) -> Option<Value> {
    use std::net::ToSocketAddrs;
    let ip = (host, 0).to_socket_addrs().ok()?.next()?.ip();
    let mut child = std::process::Command::new("tailscale")
        .args(["whois", "--json", &ip.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take()?, &mut out).ok()?;
    status.success().then_some(())?;
    parse(&out, &ip.to_string())
}

/// The parts of `tailscale whois --json` that say who it is.
fn parse(out: &[u8], addr: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(out).ok()?;
    let node = v["Node"]["Name"].as_str().map(|n| n.trim_end_matches('.').to_string());
    let user = v["UserProfile"]["LoginName"].as_str().map(String::from);
    (node.is_some() || user.is_some()).then(|| json!({"node": node, "user": user, "addr": addr}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_come_out_of_targets_and_whois_answers_are_read() {
        for (target, want) in [
            ("can@rohan", "rohan"),
            ("ssh://can@rohan:2222", "rohan"),
            ("100.64.0.7:7777", "100.64.0.7"),
            ("[fd7a:115c::1]:22", "fd7a:115c::1"),
            ("fd7a:115c::1", "fd7a:115c::1"),
        ] {
            assert_eq!(host(target), Some(want), "{target}");
        }
        let out = br#"{"Node":{"Name":"vps.tail1234.ts.net."},"UserProfile":{"LoginName":"can@example.com"}}"#;
        assert_eq!(
            parse(out, "100.64.0.7"),
            Some(json!({"node": "vps.tail1234.ts.net", "user": "can@example.com", "addr": "100.64.0.7"}))
        );
        assert_eq!(parse(b"{}", "1.2.3.4"), None);
        assert_eq!(parse(b"not json", "1.2.3.4"), None);
    }
}
